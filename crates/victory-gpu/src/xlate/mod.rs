//! GPU TRANSLATION SPIKE — scaffolding (steps 16-17 of the user's plan).
//!
//! THE GAME MUST ALWAYS BOOT: every capability here sits behind
//! `VICTORY_XLATE` (default OFF). Nothing in this module starts a thread,
//! creates a device, or touches the title's memory unless a caller asks for
//! it explicitly AND the switch is on. Merged code boots GTA6 with this
//! subsystem dormant. `cargo check/test -p victory-gpu` stays green.
//!
//! # THE 5-STEP ARCHITECTURE (user's design, CURRENT-STATE.md
//! "GPU TRANSLATION ARCHITECTURE")
//!
//! 1. GATEKEEPER COPY: the CPU does one guarded sequential memcpy of each
//!    CLOSED recording's chunk bytes into a provably-resident staging buffer
//!    ([`staged`]). The GPU reads ONLY the staging buffer — never title
//!    memory (the fault-safety wall is defused: a title page can vanish under
//!    the GPU only if it vanished under our own guarded copy first, which
//!    fails soft instead of faulting).
//! 2. STREAMING DISPATCH: chunk-closed -> dispatch immediately; no
//!    frame-boundary batching.
//! 3. GPU COMPUTE translates; emit via prefix-scan for order.
//! 4. CPU CONSUMES the translated stream and submits the list normally.
//!
//! Volume: ~435 chunks / 63,757 calls a frame; target total GPU time
//! <= ~10 ms in idle slices. RTX 5070 Ti Laptop ~8k cores. Measured
//! (xlate-bench): a full frame of 63,757 lookups = 0.093 ms — launch-bound,
//! so capacity is PROVEN and the 8 ms budget is generous (could run at
//! 1 ms and still eat the whole frame).
//!
//! # SCHEDULING RULES (all part of the highway, not add-ons)
//!
//! - IDLE-GATED DISPATCH: translation dispatches ONLY while the render
//!   queue is idle/near-empty (`host::gaps` Change::Empty/Work events, or
//!   queue depth at dispatch time — awake.rs's "wanted" idea for emptiness).
//! - EXPLICIT BUDGET: hard per-frame GPU-time budget, 8 ms default
//!   (`VICTORY_XLATE_BUDGET_MS`, 0 = off). Used-vs-budget is reported. If
//!   idle provides less than the budget needs the dispatcher may NOT exceed
//!   it — it reports "starved of idle" (a counter) so the shortfall is
//!   honest.
//! - YIELD RULE: as soon as the render queue gains work (Change::Work /
//!   queue non-empty), no NEW translation dispatches until it drains again.
//!   In-flight kernels (a couple at most) may finish; never queue a backlog
//!   onto a busy card.
//! - RELEASE VALVE (design note, ladder step 2, not yet code): if idle is
//!   chronically insufficient (starvation counter high), the fallback per
//!   the user is "make time": bounded OVERLAP — translation may run DURING
//!   rendering up to the same budget (the driver time-slices the compute
//!   queue against rendering). Idle-first, budget-bounded overlap second.
//!   Steps 1-3 (idle gate, budget, yield) are what is implemented.
//!
//! # THE DEADLINE RULE (project #1 invariant: every frame, every chunk, on
//! time — or the CPU catches it)
//!
//! The CPU translator (`list.rs` / `list\thin.rs`, read-only reference) is
//! the GUARANTEE; the GPU is the accelerator. Demotion ladder per
//! chunk-deadline: GPU-idle path -> GPU-forced-overlap -> CPU fallback.
//! A frame NEVER misses its submit because the slowest case = today's
//! behaviour (full CPU).
//!
//! - Deadline tracker: per-frame set of open chunks + the publish
//!   deadline. When the deadline approaches (>50% of budget-time elapsed
//!   with >X% chunks open), force-dispatch regardless of idle AND/OR divert
//!   the remainder to CPU. Never wait for idle past the safety margin.
//! - Failure containment: GPU kernel failure/hang -> bounded fence wait ->
//!   divert ALL open chunks to CPU -> log a counter. A GPU fault degrades
//!   to slow, never to crashed/stuck.
//! - Per-frame accounting (the pass/fail line): chunks_total, gpu_idle,
//!   gpu_forced, cpu_fallback, LATE (missed deadline count). Success bar =
//!   late == 0 forever; any nonzero = design bug.
//!
//! # RUN-TO-COMPLETION RULE (user: "start it and finish it")
//!
//! - QUANTUM BATCHING: a translation run processes a CONTIGUOUS BATCH of
//!   open chunks (up to a cap, 32-64) in as few kernel dispatches as
//!   possible — one dispatch per idle window normally. No start/stop per
//!   chunk.
//! - A started quantum finishes completely; the yield rule fires BETWEEN
//!   quanta only.
//! - QUANTUM = BOUNDED (~1-3 ms of GPU work): D3D12 compute kernels are
//!   not preemptible — a long kernel would block rendering.
//! - Dedicated-lane alternative (user's option B), honestly: D3D12 has no
//!   GPU-side SM pinning (that is a CUDA concept). Our equivalents:
//!   (a) a dedicated compute QUEUE — translation's own lane (the awake.rs
//!   pattern), (b) the CPU-side lanes agent's dedicated CORES for the CPU
//!   remainder. Dedicated-lane on GPU + dedicated-cores on CPU = "allocate
//!   cores specifically"; scheduling inside the lane uses the rules above.
//!
//! # PLACEMENT RULE (explicit slot inside the 33.3 ms frame)
//!
//! - TRANSLATION TERRITORY = frame start through a CUT-LINE at ~80% of
//!   frame elapsed (~26 ms at 33.3 ms). Earliest-possible scheduling:
//!   dispatch at the FIRST idle window after each chunk arrives (early
//!   bias = maximum deadline margin), as bounded run-to-completion quanta.
//! - PROTECTED ZONE = the last ~20% (~7 ms): NO translation dispatches
//!   ever. Reserved for submit, present, deadline margin, the pacer. The
//!   deadline ladder's forced-run may enter only as its final step; the
//!   CPU fallback covers anything still open there (late stays 0).
//! - CUT-LINE: if chunks remain open -> forced budgeted run immediately.
//!   Still open when the protected zone begins -> CPU fallback.
//! - WHY: deadline for frame N+1's chunks = end of frame N; last-slot
//!   placement = zero margin (rejected); rigid first-slot = input not yet
//!   born (rejected); earliest-possible + cut-line maximizes margin both
//!   ways.
//!
//! # THE ADDRESS-TABLE BUDGET RULE (constraint 7, amended)
//!
//! The translation address map + slot map MUST stay L2-resident. "Huge" =
//! working set beyond the GPU's L2 (~48-64 MB on the RTX 5070 Ti Laptop
//! class; 4 MB on Ampere-class cards like the 3060 Ti). RULE:
//! - PER-CARD budget computed at startup from the adapter's L2 size,
//!   half-L2 headroom: 64 MB L2 -> ~32 MB; 4 MB L2 -> ~2 MB.
//! - L2 size is not exposed by DXGI adapter DESC; v1 = conservative
//!   DEFAULT TO THE SMALLEST GUARANTEED L2 (design to ~2 MB class unless
//!   told otherwise, so a 4 MB-L2 card never thrashes) with an override
//!   switch `VICTORY_XLATE_TABLE_MB`.
//! - Sized by TITLES' ACTUALLY-USED pages only — never a map of all
//!   possible address space. If the used set would exceed the budget:
//!   sparse/two-level design (small resident directory + paged leaves
//!   fetched on demand), never a giant flat table.
//! - Thrash consequence: every lookup becomes a VRAM fetch (10-15x slower
//!   + stolen bandwidth with rendering) — SLOW NEVER WRONG: corruption is
//!   impossible; correctness unaffected, pure perf.
//!
//! Sizing math for our real workloads (page map estimate): title VA
//! footprint actually referenced per frame / 4 KB pages x 8 bytes per
//! entry. A 2 GB actively-referenced title footprint = 524,288 pages x 8 B
//! = 4 MB — at the 2 MB-class budget this already demands the two-level
//! design on small-L2 cards; on the 5070 Ti's 64 MB L2 the same map at
//! 32 MB budget covers 16 GB of footprint flat. The bench
//! (`New folder\xlate-bench`) measured 63,757 requests = 0.093 ms on this
//! card at 1M-entry table — launch-bound, i.e. table size was NOT the
//! limiter at that scale.
//!
//! # WHAT EXISTS (scaffolding map)
//!
//! - [`staged`]: the staging ring — gatekeeper guarded memcpy of closed
//!   chunk bytes into provably-resident (host-visible) buffers; byte-
//!   identical capture tests.
//! - [`highway`]: the no-op GPU round trip — staging -> compute (identity
//!   kernel) -> fence -> readback, byte-identical assert; the physical
//!   proof of steps 1-3 before any translating exists.
//! - THIS FILE: the dispatch gate ([`decide`]) — idle/budget/cut-line/
//!   quantum decisions, pure and unit-tested — plus the per-frame
//!   [`Counters`] (the `late=0` contract lives here).

use std::sync::atomic::{AtomicU64, Ordering};

/// The whole subsystem is off unless `VICTORY_XLATE=1` (default OFF — the
/// game boots with translation dormant). Read once.
pub(crate) fn on() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_XLATE").is_some_and(|v| v == "1"))
}

/// The hard per-frame GPU-time budget in microseconds (`VICTORY_XLATE_BUDGET_MS`,
/// default 8 ms; 0 = budget off — dispatch is then never forced by budget).
pub(crate) fn budget_us() -> u64 {
    use std::sync::OnceLock;
    static US: OnceLock<u64> = OnceLock::new();
    *US.get_or_init(|| {
        std::env::var("VICTORY_XLATE_BUDGET_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(8)
            .saturating_mul(1000)
    })
}

/// The address/slot table budget in megabytes (`VICTORY_XLATE_TABLE_MB`;
/// default 2 = the conservative smallest-guaranteed-L2 class — see the
/// module docs' L2 rule).
pub(crate) fn table_mb() -> u64 {
    use std::sync::OnceLock;
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| {
        std::env::var("VICTORY_XLATE_TABLE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(2)
    })
}

// ── THE DISPATCH GATE (steps 1-3 decision layer) ──────────────────────────

/// Chunks per dispatch quantum (run-to-completion: a started quantum
/// finishes; no start/stop thrash — user rule #5).
const CHUNKS_PER_QUANTUM: usize = 64;

/// The cut-line: translation territory ends at 80% of the frame; the tail
/// is protected for submit/present/deadline margin (placement rule #6).
const CUT_LINE_PERMILLE: u64 = 800;

/// Per-frame counters, printed beside the frame line. The project's
/// success bar: `late` never leaves 0.
pub(crate) struct Counters {
    pub captured: AtomicU64,
    pub capture_failed: AtomicU64, // fell back to the CPU translator
    pub dispatched: AtomicU64,     // quanta
    pub forced: AtomicU64,         // dispatched past the cut-line (backlog)
    pub budget_out: AtomicU64,     // frames where the budget closed early
    pub late: AtomicU64,           // chunks that missed — THE contract, must stay 0
}

impl Counters {
    pub(crate) const fn new() -> Counters {
        Counters {
            captured: AtomicU64::new(0),
            capture_failed: AtomicU64::new(0),
            dispatched: AtomicU64::new(0),
            forced: AtomicU64::new(0),
            budget_out: AtomicU64::new(0),
            late: AtomicU64::new(0),
        }
    }

    /// Swap-and-print for the frame line.
    pub(crate) fn take_line(&self, frames: f64) -> String {
        let c = |a: &AtomicU64| a.swap(0, Ordering::Relaxed) as f64 / frames.max(1.0);
        format!(
            "xlate: {:.0} chunks captured/s, {:.0} fell back, {:.0} quanta dispatched, {:.0} forced past cut, {:.0} budget-closed, late={:.0}",
            c(&self.captured),
            c(&self.capture_failed),
            c(&self.dispatched),
            c(&self.forced),
            c(&self.budget_out),
            c(&self.late),
        )
    }
}

pub(crate) static COUNTERS: Counters = Counters::new();

/// Step ② — the dispatch decision. PURE (no GPU, no clock reads beyond its
/// arguments) so every branch is unit-tested:
/// * busy queue            -> `WaitForIdle`   (yield rule)
/// * past the 80% cut-line -> `Force` (backlog) — allowed into the tail ONLY
///   as the ladder's emergency step; the protected final zone still
///   refuses via the caller's own checks.
/// * budget spent          -> `Starved` (the honest counter — starvation as
///   the system improves = expected convergence)
/// * otherwise             -> `Dispatch` with a bounded run-to-completion
///   quantum of open chunks (rule #5).
pub(crate) enum Decision {
    WaitForIdle,
    Force(usize),
    Starved,
    Dispatch(usize),
}

pub(crate) fn decide(
    frame_elapsed_us: u64,
    frame_budget_us: u64,
    queue_empty: bool,
    budget_used_us: u64,
    open_chunks: usize,
) -> Decision {
    if open_chunks == 0 {
        return Decision::WaitForIdle;
    }
    if !queue_empty {
        return Decision::WaitForIdle;
    }
    let quantum = open_chunks.min(CHUNKS_PER_QUANTUM);
    if budget_used_us >= budget_us() {
        return Decision::Starved;
    }
    let past_cut =
        frame_budget_us > 0 && frame_elapsed_us * 1000 >= frame_budget_us * CUT_LINE_PERMILLE;
    if past_cut {
        return Decision::Force(quantum);
    }
    Decision::Dispatch(quantum)
}

// ── THE PROOF RING (the highway's slot state machine) ────────────────────
//
// NOTE: this is the state machine the no-op highway drives through
// (Free -> Ready -> InFlight -> consume). `staged::Ring` is the real
// host-visible staging allocator the dispatcher will use; these two merge
// when integration lands (sorting later — both are tested today).

/// A ring slot's life: `Free -> Ready (bytes staged, resident) -> InFlight
/// (the GPU owns it) -> back to Free only after `take_ready` consumed it`.
/// Overwriting a non-Free slot is a bug, not a race — the state machine
/// refuses it (classic ring-buffer UAF, caught here by construction).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum State {
    Free,
    Ready,
    InFlight,
}

pub(crate) struct Slot {
    pub state: State,
    pub bytes: Vec<u8>,
    pub len: usize,
}

/// The proof ring: slot count from `VICTORY_XLATE_SLOTS` (default 4).
pub(crate) struct Ring {
    slots: Vec<Slot>,
}

impl Ring {
    pub(crate) fn new() -> Ring {
        let n = std::env::var("VICTORY_XLATE_SLOTS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(4)
            .max(1);
        Ring::with_slots(n)
    }

    /// A ring with exactly `n` slots (the sim benchmarks quantum sizing
    /// with it; production reads the env via [`Ring::new`]).
    pub(crate) fn with_slots(n: usize) -> Ring {
        Ring {
            slots: (0..n.max(1))
                .map(|_| Slot {
                    state: State::Free,
                    bytes: Vec::new(),
                    len: 0,
                })
                .collect(),
        }
    }

    /// Step ① — the gatekeeper: guarded copy of `len` bytes at `src` into
    /// a FREE slot. `Ok(index)` = staged resident and byte-identical by
    /// construction of `read_into` (it returns false on any fault — nothing
    /// half-copied is ever marked Ready).
    /// `Err(Capture)` says which failure: the caller falls back to the CPU
    /// translator for this chunk (the guarantee, deadline rule).
    pub(crate) fn capture(&mut self, src: *const u8, len: usize) -> Result<usize, Capture> {
        if len == 0 || src.is_null() {
            return Err(Capture::Empty);
        }
        let Some(index) = self.slots.iter().position(|s| s.state == State::Free) else {
            return Err(Capture::RingFull);
        };
        let slot = &mut self.slots[index];
        slot.bytes.resize(len, 0);
        // SAFETY CONTRACT: read_into guards the read (VEH); false = fault.
        // The slot stays Free then — nothing Ready that isn't whole.
        let ok = unsafe { crate::host::read_into(src, &mut slot.bytes) };
        if !ok {
            slot.bytes.clear();
            COUNTERS.capture_failed.fetch_add(1, Ordering::Relaxed);
            return Err(Capture::Unreadable);
        }
        slot.len = len;
        slot.state = State::Ready;
        COUNTERS.captured.fetch_add(1, Ordering::Relaxed);
        Ok(index)
    }

    /// The GPU finished with the slot (the caller has PROVEN it — fence
    /// observed). Consumed bytes handed back; slot recycles.
    ///
    /// `gpu_done: false` returns `None` WITHOUT consuming: the invariant
    /// "never read unfinished GPU output" is enforced by this signature —
    /// step ③ cannot be called wrong. With the fence proven, both staged
    /// (`Ready`, never dispatched) and `InFlight` (dispatched, GPU done)
    /// slots hand their bytes back; only a freed slot refuses.
    pub(crate) fn take_ready(&mut self, index: usize, gpu_done: bool) -> Option<&[u8]> {
        let slot = self.slots.get_mut(index)?;
        if slot.state == State::Free || !gpu_done {
            return None;
        }
        slot.state = State::Free;
        Some(&slot.bytes[..slot.len])
    }

    /// The GPU claims a ready slot for work (dispatch time).
    pub(crate) fn mark_in_flight(&mut self, index: usize) -> bool {
        match self.slots.get_mut(index) {
            Some(slot) if slot.state == State::Ready => {
                slot.state = State::InFlight;
                true
            }
            _ => false,
        }
    }

    /// A dispatch failed/never ran: the slot returns to Ready (retry) or
    /// the caller falls back — never silently lost (deadline rule).
    pub(crate) fn release_unflown(&mut self, index: usize) {
        if let Some(slot) = self.slots.get_mut(index) {
            if slot.state == State::InFlight {
                slot.state = State::Ready;
            }
        }
    }

    pub(crate) fn ready_count(&self) -> usize {
        self.slots.iter().filter(|s| s.state == State::Ready).count()
    }

    pub(crate) fn busy_count(&self) -> usize {
        self.slots.iter().filter(|s| s.state == State::InFlight).count()
    }

    /// Byte length of a staged slot (the highway stages from it while it
    /// is `InFlight` — reads here never mutate; consumption is `take_ready`).
    pub(crate) fn slot_len(&self, index: usize) -> usize {
        self.slots.get(index).map(|s| s.len).unwrap_or(0)
    }

    /// The staged bytes themselves (only valid pre-consumption).
    pub(crate) fn slot_bytes(&self, index: usize) -> &[u8] {
        match self.slots.get(index) {
            Some(s) if s.state != State::Free => &s.bytes[..s.len],
            _ => &[],
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Capture {
    Empty,
    RingFull,
    Unreadable,
}

pub(crate) mod staged;

// The no-op GPU round trip (steps 1-3 physical proof): staging -> compute
// -> fence -> readback, byte-identical. Written first; keep it wired.
#[cfg(windows)]
pub(crate) mod highway;

// Step 3 — THE CALCULATION: the GPU rewrites every address in the title's
// word stream through the (title VA -> our VA) table, byte-identical to
// [`rewrite::rewrite_cpu`] — the oracle kernel the whole pipeline exists for.
#[cfg(windows)]
pub(crate) mod rewrite;

// Step B piece 1 — THE WIRE: every closed chunk (VICTORY_XLATE=1) goes to
// the feed (GPU rewrite + oracle) and the translator walks the feed's
// answer — the GPU's words when the oracle passed, the original when it
// did not (per-chunk fallback). Default OFF: every chunk is Fed::Plain.
#[cfg(windows)]
pub(crate) mod shadow;

#[cfg(test)]
mod tests {
    use super::*;

    /// The switch reads the environment once: off by default (the game
    /// boots with the subsystem dormant), on only when asked for.
    #[test]
    fn the_subsystem_is_off_unless_asked_for() {
        if std::env::var_os("VICTORY_XLATE").is_none() {
            assert!(!crate::xlate::on(), "VICTORY_XLATE unset must mean OFF");
        }
        if std::env::var_os("VICTORY_XLATE_BUDGET_MS").is_none() {
            assert_eq!(crate::xlate::budget_us(), 8_000);
        }
        if std::env::var_os("VICTORY_XLATE_TABLE_MB").is_none() {
            assert_eq!(crate::xlate::table_mb(), 2);
        }
    }

    /// The gate's decision matrix — the user's rules as executable checks.
    #[test]
    fn the_gate_obeys_idle_budget_and_cut_line() {
        let frame = 33_333u64; // 33.3ms
        // busy queue: yield, always.
        assert!(matches!(
            decide(0, frame, false, 0, 10),
            Decision::WaitForIdle
        ));
        // idle + budget left + early: dispatch a bounded quantum.
        assert!(matches!(
            decide(1_000, frame, true, 0, 100),
            Decision::Dispatch(64)
        ));
        assert!(matches!(
            decide(1_000, frame, true, 0, 60),
            Decision::Dispatch(60)
        ));
        // budget spent: the honest starved verdict (convergence, not failure).
        assert!(matches!(
            decide(1_000, frame, true, budget_us(), 100),
            Decision::Starved
        ));
        // past the 80% cut-line with backlog: the forced ladder step.
        assert!(matches!(
            decide(frame * 801 / 1000, frame, true, 0, 100),
            Decision::Force(64)
        ));
        // nothing open: nothing to do.
        assert!(matches!(
            decide(frame / 2, frame, true, 0, 0),
            Decision::WaitForIdle
        ));
    }

    /// Capture: byte-identical by construction + the ring refuses a
    /// non-Free slot (no overwrite while in flight — the classic ring UAF).
    #[test]
    fn capture_is_byte_identical_and_the_ring_never_overwrites() {
        let mut ring = Ring::new();
        let src: Vec<u8> = (0..2048u32).map(|i| (i % 251) as u8).collect();
        let index = ring.capture(src.as_ptr(), src.len()).expect("staged");
        assert_eq!(
            ring.take_ready(index, false),
            None,
            "fence not proven: refuse to hand out"
        );
        assert!(ring.mark_in_flight(index), "claim for dispatch");
        // Full ring refuses further captures (no overwrite, no silent loss).
        let junk: Vec<u8> = vec![7u8; 64];
        for _ in 1..ring.slots.len() {
            assert!(ring.capture(junk.as_ptr(), junk.len()).is_ok());
        }
        assert_eq!(ring.capture(junk.as_ptr(), junk.len()), Err(Capture::RingFull));
        // Still no fence proof: refuse.
        assert!(ring.take_ready(index, false).is_none(), "still no fence proof");
        // Dispatch-aborted path: in-flight -> ready -> consume after fence.
        ring.release_unflown(index);
        let got = ring.take_ready(index, true).expect("gpu_done unlocks");
        assert_eq!(got, &src[..], "byte-identical round trip through the ring");
    }

    /// The failure path: an unreadable source is refused without touching
    /// memory, and nothing phantom is ever staged (it falls back — the
    /// deadline rule's guarantee that no chunk is silently lost).
    #[test]
    fn capture_failure_falls_back() {
        let mut ring = Ring::new();
        assert_eq!(ring.capture(std::ptr::null(), 16), Err(Capture::Empty));
        assert_eq!(ring.capture(std::ptr::null(), 0), Err(Capture::Empty));
        assert_eq!(ring.ready_count(), 0, "nothing staged, nothing counted");
        // A full ring is a refusal, never an overwrite (the failure channel
        // a starved pipeline reports home).
        let junk: Vec<u8> = vec![7u8; 64];
        while ring.ready_count() + ring.busy_count() < ring.slots.len() {
            assert!(ring.capture(junk.as_ptr(), junk.len()).is_ok());
        }
        assert_eq!(ring.capture(junk.as_ptr(), junk.len()), Err(Capture::RingFull));
    }
}
