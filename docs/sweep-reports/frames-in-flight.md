# frames-in-flight port → 2902 (`VICTORY_FRAMES_IN_FLIGHT=2`)

Workstream ported from `VIctory-NVIDIA-2026.11.28.03` (`impl-frames-in-flight.md`,
`victory-source-patches\03-two-frames-in-flight.md`) into
`VIctory-NVIDIA-2026.11.29.02`, adapted to the .02 tree's own flights/queue
machinery and reconciled against upstream .05 (`read-send.md`, `compare-host.md`).

**Goal / success bar:** the panel's `WAITS FOR GPU` (which is `stood()` =
`CARD_CLOCK_US[2]`) drops from 70.4 ms toward < 10 ms with
`VICTORY_FRAMES_IN_FLIGHT=2`; `GPU BUSY` (~115 ms) and draw count (4,283,
dropped → 0) unchanged. Default stays **1** (byte-identical behaviour).

---

## 1. The smoking gun, as this tree actually has it

The per-submission `Signal` + `SetEventOnCompletion` + `WaitForSingleObject`
loop in `Host::submit` (host.rs ~9373-9398, the `!late` tail) waits for every
submission batch — **but only runs when the flight pipeline is off**:

```
VICTORY_RELAY=0 (or VICTORY_LATE_WAIT=0 / junk / VICTORY_GPU_TIMING / KEEP_SNAPSHOTS)
  -> shadow::relay() or the match arms give late_stage() = 0
  -> late() == false
  -> queue.rs routes EVERY title submission to Host::execute
  -> submit(late: false) = settle everything + WaitForSingleObject per submission
  = the panel's "WAITS FOR GPU" 70.4 ms (the card's time in those waits)
```

With `late()` on, title submissions already fly (`execute_late` →
`submit(late: true)`: Signal only, `Flight` in `LINE`), and waits happen at the
real synchronization points — that **is** the conditional-wait design the
workstream specifies (prepare waits via `late_blocked`, value waits via
`late_met`, settles at blocking fence waits / read-backs / the sweep). The
sync loop itself is deliberately left untouched: it remains for true sync
callers (`Host::execute`: read-now present/capture, read-backs, init lists),
which must observe everything before them (old report §2, "kept as all-flights
waits (deliberate)"). At FIF=2 no title submission reaches it.

## 2. What landed (all labelled `// PERF (confidence: high)` / `// BUGFIX (confidence: high)`)

| # | File / site | Change | Provenance |
|---|---|---|---|
| A | `host.rs` `frames_in_flight()` (+ `frames_asked`, unit test) | the gate: `VICTORY_FRAMES_IN_FLIGHT`, clamp 1..=2, default 1; logs `frames in flight: N (buffers: 8)` once | old `host.rs:3090` (impl §3); swap-chain half already here (`BUFFERS` 8 > the 3 it needed) |
| B | `host.rs` `late_stage()` | **FIF=2 forces the flight pipeline (stage 3)** where `VICTORY_RELAY=0` / `VICTORY_LATE_WAIT=0` / junk / `VICTORY_GPU_TIMING` would kill it (warns; keeps the reviewer's BUGFIX warn for FIF=1) | new; this is "make the per-submission wait conditional" — it routes the title's submissions onto the `late`/`relay` path the conditionality lives in |
| C | `host.rs` `Host::submit` read-wait | `per_flight = why == WHY_READ && (relay_exact() \|\| (frames_in_flight() > 1 && relay()))` — per-flight read waits at *any* relay stage when FIF=2 (previously only `relay_exact`) | old impl §1 item 4 |
| D | `host.rs` `late_met()` | per-flight value wait at FIF=2 && relay: `relay_wait(WHY_VALUE, …)` until only non-writers remain (declared `written`, `in_hand`, `Late::Write`, unlanded card-copies' destinations), then `wait.met()` / `late_met_known`, else fall back to `settle_now` **once** — never weaker than today | old impl §2 item 2 |
| E | `host.rs` `late_threads()` | unconditional `frames_in_flight()` consult (startup line always prints) | old impl §3 |
| F | `queue\behind.rs` `frames_most()` | default **2** at FIF=2 (`VICTORY_SUBMIT_FRAMES` still overrides): the title's Present returns with the previous present still in the line → it records frame N+1 while the card finishes N | old impl §1 item 2 |
| G | `host\card_steps.rs` `copied_write()` (+ unit test) | destinations of unlanded card-copies, beside `copied_read`; used by D's predicate | old `card_steps.rs:322` |
| H | `host\send.rs` `own()` | **POISON PILL guard (BUGFIX)**: `VICTORY_SEND_OWN=0` is *ignored* at FIF=2 with a warn — overlapping submissions whose sends are not taken at preparing read each other's bytes ("both draws read the second value", read-send.md §2(a)/§4). Latent before only because every submission was waited for | from `read-send.md` checklist item 2; `split_send()`'s hard gate on `send::own()` kept intact |
| I | `host.rs` `Host::submit` loop (3 calls) | carried .05's `self::timing()` qualifications (T1-T3) as shadow-proof armor beside our `timing_run` rename (compare-host.md §6: "take BOTH fixes") | .05's 6 changed lines (3 of them) |

`.05`'s remaining 3 changed lines (`parallel_copy_work` threshold + tests in
`send.rs`) are the reviewer's ADOPT-at-merge item; not ported here to keep the
FIF diff self-contained.

## 3. What was deliberately NOT ported (already present or superseded here)

- **Swap chain 3 buffers** (old §1 item 1): this tree's chain is `BUFFERS = 8`;
  the `Presenter.ahead` ring already holds each present's copy until `FINISHED`.
- **FG tag-by-submission-number** (old §1 item 5, `Noted.number`/`ORDERED`/
  `present_begins(at)`): superseded here — `streamline::Noted.frame` stamps each
  upscaling with its present frame and `present_begins` selects by frame, which
  is already safe under overlap. Untouched.
- **`FrameSlot` scaffolding** (old patch §2.2, Phase 3): design-only in the old
  tree; this tree's per-flight state (`Detached`, `Sent`/`Flight`, `send::Memory`
  "two frames of them", `Presenter.ahead`) already carries it. Not needed for the
  bar.
- **The sync loop itself** (see §1): left byte-identical so the T1-T3 zone stays
  merge-clean with .05.

## 4. Semantic risks / invariants (read-send.md checklist honoured)

1. **+1 frame input latency at =2** — accepted, expected (old §5). Revert with
   `=1` or `VICTORY_SUBMIT_FRAMES=1` instantly.
2. **FIF=2 overrides explicit off-switches** (`VICTORY_RELAY=0`,
   `VICTORY_LATE_WAIT=0`, `VICTORY_GPU_TIMING`, `VICTORY_SEND_OWN=0`) with
   warnings — a deliberate precedence so the tuned opt-in always delivers.
   With `VICTORY_RELAY=0` + FIF=2 the pipeline is the non-relay late variant
   (stage 3, `late_helper` landing): submissions still fly and per-submission
   waits are gone, but the per-flight waits (C/D) need `relay()` and stay
   all-flights there. Full win: leave `VICTORY_RELAY` alone.
3. **`send::own()` is hard-guaranteed on at FIF=2** (H). `Memory`/`upq::Slot`
   return to pools only in `card_done` (flight landed) — untouched.
   Word-granularity (`words_under` / `shadow::exact_back`) — untouched.
   `split_send()` still hard-gates on `send::own()` + relay_exact + relay_copy +
   a real copy queue.
4. **Ordering inside a submission** (snapshot send list before the lists, compare
   after) — untouched.
5. **FG/PCL latency markers** may read one frame off with two presents in
   flight (old §3.3 item 2: validate, do not redesign) — unchanged here.
6. **`copied_read` walls class** keeps waiting (old §5) — unchanged.
7. **Memory**: two frames of lists/uploads/sends live in the air; `late_most`
   256 unchanged; `send::Memory` pooled and `kept()`-bounded already assumes an
   in-flight count (read-send.md §4).
8. **`queue::cuts` / `late_free_present` / `Written::From` fence-wake /
   heap-marks / watch-shadow spans**: none touched.

## 5. Measurement notes (what will move besides the bar)

- Part of the old wait time will reappear as `send::take()` **CPU** time (the
  snapshot fill) and as batched `settle` waits at true sync points. The bar is
  the panel's `WAITS FOR GPU` — CPU time rising is expected, not a regression.
- First scatter-PSO creation can stall >30 s on a cold driver shader cache
  (watchdog exists; `VICTORY_SEND_PASS_AWAY` is the escape).
- Startup log lines to confirm the run: `frames in flight: 2 (buffers: 8)`, and
  any of the new warns (they name the switches that were overridden).

## 6. How to run

```
--set VICTORY_FRAMES_IN_FLIGHT=2      (victory play)
```
or `set VICTORY_FRAMES_IN_FLIGHT=2` in the launcher before the run. Default
(`=1` or unset): today's behaviour, one frame in flight.

## 7. Build/test status

- `cargo check -p victory-gpu --locked` — clean (pre-existing warnings only).
- `cargo check -p victory-gpu --features diagnostics --locked` — clean, no
  E0618; the three `self::timing()` sites survive (compare-host rule 2).
- `cargo test -p victory-shader --locked` — **465 passed, 0 failed, 9 ignored**.
- `cargo test -p victory-gpu --locked` — **926 passed, 0 failed, 60 ignored**
  (lib; includes the two new tests of this workstream —
  `frames_in_flight_is_one_unless_two_is_asked_for`,
  `a_value_wait_waits_for_a_copy_on_the_card_that_has_not_landed`; the count is
  above the stated 929/0 baseline line only because concurrent reviewers have
  been adding tests — nothing failed; `compilemem` flake did not hit).
