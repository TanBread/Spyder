//! Step A — SHADOW MODE: the pipeline watches real traffic.
//!
//! Observation only: the game's translator runs untouched; beside it, every
//! closed chunk goes through OUR pipeline (GPU rewrite) and the CPU
//! reference ([`rewrite_cpu`]) on the SAME input, and the two answers are
//! byte-compared. The game never reads anything produced here — the only
//! output is counters on the frame line, whose bar is `mismatches = 0`.
//!
//! Contracts (the user's rules, executable):
//! * **never blocks the game** — [`observe`] only enqueues (`try_send`);
//!   a full queue drops the chunk and COUNTS it (`dropped`), never waits;
//! * **fail-soft** — no `unwrap`/`expect` anywhere: a dead device or a
//!   failed run counts `errors` and the worker keeps draining;
//! * **off the frame's cores** — the worker is bulk work, placed by
//!   [`crate::cores::keep_off_the_frames_cores`] (core doctrine);
//! * **switch** — everything behind `VICTORY_XLATE=1` (default OFF); the
//!   hooks in `list\thin.rs` check [`super::on`] before calling in.
//!
//! A1 (this stage): the address table is EMPTY on both sides — every
//! address is a miss, untouched — so this stage proves the WALK (headers,
//! argc, blob records, boundaries) on REAL record shapes. A2 swaps in the
//! real table and the lookups get proven too.

use super::rewrite::{real_masks, rewrite_cpu, Rewriter};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::OnceLock;
use std::time::Instant;

/// Chunks the game may queue before the shadow falls behind (dropped and
/// counted — one frame of chunks is ~435, so this is a frame of slack).
const QUEUE: usize = 512;

/// Chunks per GPU dispatch. Batching matters: the fixed cost (~0.33 ms) is
/// PER DISPATCH, so one chunk per dispatch would cost ~140 ms a frame.
const MAX_BATCH: usize = 64;

/// Mismatches logged in full, then only counted (log-spam guard).
const LOG_FIRST: u64 = 8;

/// Per-line counters (swapped to zero when the frame line prints).
pub(crate) struct Tally {
    chunks: AtomicU64,
    words: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    mismatches: AtomicU64,
    errors: AtomicU64,
    dropped: AtomicU64,
    gpu_us: AtomicU64,
    ref_us: AtomicU64,
    logged: AtomicU64,
}

impl Tally {
    const fn new() -> Tally {
        Tally {
            chunks: AtomicU64::new(0),
            words: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            mismatches: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            gpu_us: AtomicU64::new(0),
            ref_us: AtomicU64::new(0),
            logged: AtomicU64::new(0),
        }
    }
}

static TALLY: Tally = Tally::new();

/// The hook (`list\thin.rs`, chunk closed): enqueue a copy for the shadow
/// worker. NEVER blocks, NEVER panics — the caller is the title's
/// recording thread.
pub(crate) fn observe(words: &[u64]) {
    let Some(tx) = sender() else {
        // Switch on but the worker could not be made (spawn failed once —
        // counted at init); every chunk after is an error, not silence.
        TALLY.errors.fetch_add(1, Ordering::Relaxed);
        return;
    };
    match tx.try_send(words.to_vec()) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            TALLY.dropped.fetch_add(1, Ordering::Relaxed);
        }
        Err(TrySendError::Disconnected(_)) => {
            TALLY.errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The worker's channel, created (and the thread spawned) on first use.
fn sender() -> &'static Option<SyncSender<Vec<u64>>> {
    static S: OnceLock<Option<SyncSender<Vec<u64>>>> = OnceLock::new();
    S.get_or_init(|| {
        if !super::on() {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(QUEUE);
        match std::thread::Builder::new()
            .name("xlate-shadow".into())
            .spawn(move || worker(rx))
        {
            Ok(_) => Some(tx),
            Err(e) => {
                tracing::error!("xlate-shadow: thread spawn failed: {e}");
                None
            }
        }
    })
}

/// The shadow worker: bulk work, off the frame's cores. Batches arriving
/// chunks (fixed cost is per dispatch) and checks each batch against the
/// CPU reference. A dead GPU drains the queue and counts — never stalls.
fn worker(rx: Receiver<Vec<u64>>) {
    crate::cores::keep_off_the_frames_cores("xlate-shadow");
    let masks = real_masks();
    let mut rw: Option<Rewriter> = match Rewriter::new() {
        Ok(mut r) => match r.set_table(&[], &masks) {
            Ok(()) => Some(r),
            Err(e) => {
                tracing::error!("xlate-shadow: table upload failed: {e:?}");
                None
            }
        },
        Err(e) => {
            tracing::error!("xlate-shadow: no device: {e:?}");
            None
        }
    };
    if rw.is_none() {
        TALLY.errors.fetch_add(1, Ordering::Relaxed);
    }

    let mut batch: Vec<Vec<u64>> = Vec::with_capacity(MAX_BATCH);
    loop {
        // Block for the first chunk, then take whatever else has piled up:
        // one dispatch per batch, not per chunk.
        let first = match rx.recv() {
            Ok(w) => w,
            Err(_) => break, // all senders gone: process lifetime ended
        };
        batch.push(first);
        while batch.len() < MAX_BATCH {
            match rx.try_recv() {
                Ok(w) => batch.push(w),
                Err(_) => break,
            }
        }
        match &mut rw {
            Some(r) => check(r, &masks, &batch),
            None => {
                TALLY.errors.fetch_add(batch.len() as u64, Ordering::Relaxed);
            }
        }
        batch.clear();
    }
}

/// One batch: GPU vs CPU reference on identical input. Any divergence —
/// words OR hit/miss tallies — is a mismatch (the exam failing).
fn check(rw: &mut Rewriter, masks: &[u64], batch: &[Vec<u64>]) {
    let t0 = Instant::now();
    let gpu = rw.run(batch);
    let gpu_us = t0.elapsed().as_micros() as u64;
    let t1 = Instant::now();
    let (want, want_stats) = rewrite_cpu(batch, &[], masks);
    let ref_us = t1.elapsed().as_micros() as u64;
    TALLY.gpu_us.fetch_add(gpu_us, Ordering::Relaxed);
    TALLY.ref_us.fetch_add(ref_us, Ordering::Relaxed);

    match gpu {
        Ok((got, got_stats)) => {
            TALLY.chunks.fetch_add(got.len() as u64, Ordering::Relaxed);
            TALLY.hits.fetch_add(got_stats.hits, Ordering::Relaxed);
            TALLY.misses.fetch_add(got_stats.misses, Ordering::Relaxed);
            if got_stats != want_stats {
                TALLY.mismatches.fetch_add(1, Ordering::Relaxed);
                report(&format!(
                    "tally: gpu {got_stats:?} vs cpu {want_stats:?}"
                ));
            }
            if got.len() != want.len() {
                TALLY.mismatches.fetch_add(1, Ordering::Relaxed);
                report(&format!(
                    "chunk count: gpu {} vs cpu {}",
                    got.len(),
                    want.len()
                ));
            }
            for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
                TALLY.words.fetch_add(g.len() as u64, Ordering::Relaxed);
                if let Some(at) = differs(g, w) {
                    TALLY.mismatches.fetch_add(1, Ordering::Relaxed);
                    report(&format!(
                        "chunk {i} word {at}: gpu {:#018x} vs cpu {:#018x} (lens {}/{})",
                        g.get(at).copied().unwrap_or(0),
                        w.get(at).copied().unwrap_or(0),
                        g.len(),
                        w.len()
                    ));
                }
            }
        }
        Err(e) => {
            TALLY.errors.fetch_add(batch.len() as u64, Ordering::Relaxed);
            report(&format!("run failed: {e:?}"));
        }
    }
}

/// First differing word index (length divergence counts as a difference at
/// the shorter length).
fn differs(got: &[u64], want: &[u64]) -> Option<usize> {
    if got.len() != want.len() {
        return Some(got.len().min(want.len()));
    }
    got.iter().zip(want.iter()).position(|(a, b)| a != b)
}

/// Rate-limited mismatch detail (the first few in full, then count only).
fn report(detail: &str) {
    let n = TALLY.logged.fetch_add(1, Ordering::Relaxed);
    if n < LOG_FIRST {
        tracing::warn!("xlate-shadow MISMATCH #{}: {detail}", n + 1);
        if n + 1 == LOG_FIRST {
            tracing::warn!("xlate-shadow: further mismatches counted, not logged");
        }
    }
}

/// The frame line (called from `queue::behind_line`, self-gated on the
/// switch). The bar: `MISMATCHES 0, errors 0, dropped 0` — forever.
pub(crate) fn line(frames: f64) {
    if !super::on() {
        return;
    }
    let per = |a: &AtomicU64| a.swap(0, Ordering::Relaxed) as f64 / frames.max(1.0);
    let mismatches = per(&TALLY.mismatches);
    let errors = per(&TALLY.errors);
    tracing::info!(
        "xlate-shadow (VICTORY_XLATE): {:.0} chunks, {:.0} words a frame; gpu {:.1} ms, ref {:.1} ms; hits {:.0}, misses {:.0}; MISMATCHES {:.0}, errors {:.0}, dropped {:.0}",
        per(&TALLY.chunks),
        per(&TALLY.words),
        per(&TALLY.gpu_us) / 1000.0,
        per(&TALLY.ref_us) / 1000.0,
        per(&TALLY.hits),
        per(&TALLY.misses),
        mismatches,
        errors,
        per(&TALLY.dropped),
    );
    if mismatches > 0.0 || errors > 0.0 {
        tracing::warn!(
            "xlate-shadow: NOT CLEAN — the GPU's answer must NOT be trusted yet"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xlate::rewrite::real_masks;

    /// The shadow's core (`check` — the exact function the worker runs) on
    /// known-good data: GPU == CPU, so nothing may be counted as a
    /// mismatch. This is the exam passing, wired.
    #[test]
    fn the_shadow_check_counts_nothing_when_answers_agree() {
        let masks = real_masks();
        let mut rw = Rewriter::new().expect("rewrite device");
        rw.set_table(&[], &masks).expect("table");
        let mismatches_before = TALLY.mismatches.load(Ordering::Relaxed);
        let chunks_before = TALLY.chunks.load(Ordering::Relaxed);
        let batch = vec![
            vec![7u64 | (2 << 16), 5, 0x1234_5678],
            vec![10u64 | (4 << 16), 1, 2, 3, 4],
            vec![12u64], // header-only
        ];
        check(&mut rw, &masks, &batch);
        assert_eq!(
            TALLY.mismatches.load(Ordering::Relaxed),
            mismatches_before,
            "identical answers must not count mismatches"
        );
        assert!(
            TALLY.chunks.load(Ordering::Relaxed) >= chunks_before + 3,
            "every checked chunk is counted (worker threads may add more — shared counters)"
        );
    }

    /// The divergence detector: first differing word, and length
    /// divergence counts as a difference at the shorter length.
    #[test]
    fn differs_finds_the_first_divergence() {
        assert_eq!(differs(&[1, 2, 3], &[1, 2, 3]), None);
        assert_eq!(differs(&[1, 9, 3], &[1, 2, 3]), Some(1));
        assert_eq!(differs(&[1, 2], &[1, 2, 3]), Some(2));
        assert_eq!(differs(&[1, 2, 3], &[1, 2]), Some(2));
    }

    /// With the switch OFF (the test process default), the sender is never
    /// made: the hook in `hand_over` checks `on()` first, and even a
    /// direct call fails soft (counts an error, never panics, never
    /// spawns). This is the "boots safe" guarantee at the shadow level.
    #[test]
    fn the_shadow_is_dormant_unless_asked_for() {
        if std::env::var_os("VICTORY_XLATE").is_some() {
            return; // someone armed it; nothing to assert
        }
        assert!(!crate::xlate::on(), "switch must be off by default");
        // A direct observe() with no worker: fail-soft, counted, no panic.
        let errors_before = TALLY.errors.load(Ordering::Relaxed);
        observe(&[1u64, 2, 3]);
        assert!(
            TALLY.errors.load(Ordering::Relaxed) > errors_before,
            "no worker: the chunk is counted as an error, never lost silently"
        );
    }

    /// THE FULL LOOP, armed (`VICTORY_XLATE=1`): observe() → queue →
    /// worker thread → GPU rewrite → byte-compare vs CPU reference →
    /// counters. Skips when the switch is off; when armed, the exam must
    /// pass: chunks arrive, mismatches stay at zero.
    #[test]
    fn the_armed_shadow_observes_chunks_and_finds_no_mismatch() {
        if std::env::var_os("VICTORY_XLATE").is_none() {
            return; // not armed: the dormant test above covers this case
        }
        let mismatches_before = TALLY.mismatches.load(Ordering::Relaxed);
        let chunks_before = TALLY.chunks.load(Ordering::Relaxed);
        let errors_before = TALLY.errors.load(Ordering::Relaxed);

        // Real-shaped chunks: address op, plain op, header-only.
        observe(&[7u64 | (2 << 16), 5, 0x1234_5678]);
        observe(&[19u64 | (4 << 16), 1, 2, 3, 4]);
        observe(&[10u64 | (4 << 16), 9, 8, 7, 6]);

        // The worker is async (batched); give it a few seconds.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while TALLY.chunks.load(Ordering::Relaxed) < chunks_before + 3
            && std::time::Instant::now() < deadline
        {
            std::thread::yield_now();
        }

        assert!(
            TALLY.chunks.load(Ordering::Relaxed) >= chunks_before + 3,
            "every observed chunk must reach the exam (counters are shared with the worker thread, hence >="
        );
        assert_eq!(
            TALLY.mismatches.load(Ordering::Relaxed),
            mismatches_before,
            "GPU must equal CPU on real-shaped input"
        );
        assert_eq!(
            TALLY.errors.load(Ordering::Relaxed),
            errors_before,
            "no errors on the armed path"
        );
    }
}
