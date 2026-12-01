//! Step B, piece 1 — THE WIRE: what the translator walks is the feed's
//! answer.
//!
//! With `VICTORY_XLATE=1`, a closed chunk goes two ways at once: into the
//! feed queue here (the GPU rewrites it, the CPU reference [`rewrite_cpu`]
//! checks it) and into the translator's queue as a [`Pending`] — and the
//! TRANSLATING thread takes the answer back through it:
//!
//! * **oracle passed (byte-identical)** → the GPU's words are what the
//!   translator walks — the GPU translates for real, from this commit on;
//! * **mismatch / GPU error / no feeder** → the ORIGINAL words (the
//!   per-chunk fallback): a wrong answer can only ever become the chunk
//!   the old path would have translated anyway.
//!
//! Contracts (the user's rules, executable):
//! * **never blocks the title** — [`offer`] only enqueues (`try_send`); a
//!   full queue = fallback to the original + a counted `dropped`; the wait
//!   happens on OUR translating thread, never the recording thread;
//! * **fail-soft** — no `unwrap`/`expect` anywhere: a dead device fills
//!   every pending with the original and counts `errors`; the worker keeps
//!   draining;
//! * **off the frame's cores** — the worker is bulk work, placed by
//!   [`crate::cores::keep_off_the_frames_cores`] (core doctrine);
//! * **switch** — everything behind `VICTORY_XLATE=1` (default OFF); off,
//!   every chunk is `Fed::Plain` and nothing in this file runs.
//!
//! A1 (now): the address table is EMPTY on both sides — every address a
//! miss, untouched — so the wire carries the IDENTITY payload while the
//! plumbing proves itself live. A2 swaps in the real table and the GPU's
//! words start differing from the originals — through this same wire.

use super::rewrite::{real_masks, rewrite_cpu, Rewriter};
use crate::list::thin::{Fed, Pending};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// Chunks the feed may queue before it falls behind (the pending is then
/// filled with the original right here — counted `dropped`, never a wait
/// on the title's thread; one frame of chunks is ~435, so this is a frame
/// of slack).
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
    /// The GPU's words walked the translator (the wire doing its job).
    fed: AtomicU64,
    /// Chunks whose side stream became a consultable map (2B).
    maps: AtomicU64,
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
            fed: AtomicU64::new(0),
            maps: AtomicU64::new(0),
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

/// The hook (`list\thin.rs`, chunk closed): the chunk enters the feed and
/// the translator's queue at once. NEVER blocks, NEVER panics — the caller
/// is the title's recording thread. Any refusal (no worker, full queue)
/// fills the pending with the original HERE, so the translator's wait is
/// answered before it begins.
pub(crate) fn offer(words: Vec<u64>) -> Fed {
    let pending = Arc::new(Pending::new(words));
    let Some(tx) = sender() else {
        // Switch on but the worker could not be made (spawn failed once —
        // counted at init); every chunk after is an error, not silence.
        TALLY.errors.fetch_add(1, Ordering::Relaxed);
        pending.give_original();
        return Fed::Waiting(pending);
    };
    match tx.try_send(pending.clone()) {
        Ok(()) => Fed::Waiting(pending),
        Err(TrySendError::Full(_)) => {
            TALLY.dropped.fetch_add(1, Ordering::Relaxed);
            pending.give_original();
            Fed::Waiting(pending)
        }
        Err(TrySendError::Disconnected(_)) => {
            TALLY.errors.fetch_add(1, Ordering::Relaxed);
            pending.give_original();
            Fed::Waiting(pending)
        }
    }
}

/// The worker's channel, created (and the thread spawned) on first use.
fn sender() -> &'static Option<SyncSender<Arc<Pending>>> {
    static S: OnceLock<Option<SyncSender<Arc<Pending>>>> = OnceLock::new();
    S.get_or_init(|| {
        if !super::on() {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(QUEUE);
        match std::thread::Builder::new()
            .name("xlate-feed".into())
            .spawn(move || worker(rx))
        {
            Ok(_) => Some(tx),
            Err(e) => {
                tracing::error!("xlate: feed thread spawn failed: {e}");
                None
            }
        }
    })
}

/// Whether the flip runs (`VICTORY_XLATE_TABLE=1`): the kernel searches
/// the REAL window table — real hits, real shadow indices, the maps go
/// live and `find` leaves the hot path. Off (default): the empty table,
/// identity payload — exactly the path as it was. Read once.
fn flip_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_XLATE_TABLE"))
}

/// 2C's PAYLOAD FORM: the window table with the GPU field set to the
/// window's own start. The kernel's rewrite then computes `g + (w - s)`
/// with `g == s` — words come out TITLE-SHAPED (what every handler
/// needs: `write32` casts them to host pointers, views resolve through
/// `find`, copies/waits/syncs read title memory) while the search and
/// the shadow-index side stream are completely real. True title->GPU
/// redirection of the payload is a later emit redesign, not this flip.
fn payload_table(windows: crate::shadow::RangeTable) -> crate::shadow::RangeTable {
    crate::shadow::RangeTable {
        entries: windows
            .entries
            .into_iter()
            .map(|(lo, hi, _, idx)| (lo, hi, lo, idx))
            .collect(),
        shadows: windows.shadows,
    }
}

/// The feed worker: bulk work, off the frame's cores. Batches arriving
/// chunks (fixed cost is per dispatch), runs GPU + CPU reference over the
/// batch, and fills every pending with the answer. A dead GPU fills with
/// the original and counts — a translator is never left waiting (the
/// ten-second fallback in `Pending::take` is the backstop, not the path).
fn worker(rx: Receiver<Arc<Pending>>) {
    crate::cores::keep_off_the_frames_cores("xlate-feed");
    let masks = real_masks();
    // 2C — THE FLIP (`VICTORY_XLATE_TABLE=1`): the kernel searches the
    // REAL window table. Off (default): the empty table, identity
    // payload — exactly the path as it was.
    let flipped = flip_on();
    // The generation the UPLOADED table corresponds to — read BEFORE
    // the snapshot, so a change during the build refuses the maps
    // rather than ever serving them (2B's contract: the label is never
    // newer than the content it names).
    let gen_before = crate::shadow::changes();
    let real = crate::shadow::range_table();
    tracing::info!(
        "xlate: range table {} windows ({} KB) - {}",
        real.entries.len(),
        real.entries.len() * 32 / 1024,
        if flipped {
            "FLIPPED: real resolution, payload stays title-shaped (VICTORY_XLATE_TABLE=1)"
        } else {
            "payload stays identity until VICTORY_XLATE_TABLE=1"
        }
    );
    // What check() must use — THE UPLOADED PAIR, exactly: empty when
    // the flip is off (identity, as before), the real windows in
    // payload form when it is on. Words, side stream, and maps all read
    // this one pair, so they can never disagree with each other.
    let mut windows = if flipped {
        payload_table(real)
    } else {
        crate::shadow::RangeTable::default()
    };
    let mut table_gen = gen_before;
    let mut rw: Option<Rewriter> = match Rewriter::new() {
        Ok(mut r) => match r.set_table(&windows.entries, &masks) {
            Ok(()) => Some(r),
            Err(e) => {
                tracing::error!("xlate: table upload failed: {e:?}");
                None
            }
        },
        Err(e) => {
            tracing::error!("xlate: no device: {e:?}");
            None
        }
    };
    if rw.is_none() {
        TALLY.errors.fetch_add(1, Ordering::Relaxed);
    }

    let mut batch: Vec<Arc<Pending>> = Vec::with_capacity(MAX_BATCH);
    loop {
        // Block for the first chunk, then take whatever else has piled up:
        // one dispatch per batch, not per chunk.
        let first = match rx.recv() {
            Ok(p) => p,
            Err(_) => break, // all senders gone: process lifetime ended
        };
        batch.push(first);
        while batch.len() < MAX_BATCH {
            match rx.try_recv() {
                Ok(p) => batch.push(p),
                Err(_) => break,
            }
        }
        match &mut rw {
            Some(r) => {
                // 2C: follow the map's movement — one atomic load per
                // batch, rebuild + re-upload only when it moved. The
                // (table, generation) pair travels together: a failed
                // upload keeps the OLD pair, so words (payload form is
                // identity either way) and maps (the generation refuses
                // any table that cannot back them) always agree.
                if flipped && crate::shadow::changes() != table_gen {
                    let at = crate::shadow::changes();
                    let next = payload_table(crate::shadow::range_table());
                    match r.set_table(&next.entries, &masks) {
                        Ok(()) => {
                            // 2C's sight: how big the table actually is —
                            // logged on steps of 128 windows (refreshes
                            // can run every batch while copies are made).
                            static LOGGED: AtomicU64 = AtomicU64::new(u64::MAX);
                            let len = next.entries.len() as u64;
                            let last = LOGGED.load(Ordering::Relaxed);
                            if last == u64::MAX || (len as i64 - last as i64).abs() >= 128 {
                                LOGGED.store(len, Ordering::Relaxed);
                                tracing::info!(
                                    "xlate: table refreshed - {} windows ({} KB), generation {}",
                                    len,
                                    len * 32 / 1024,
                                    at
                                );
                            }
                            windows = next;
                            table_gen = at;
                        }
                        Err(e) => {
                            TALLY.errors.fetch_add(1, Ordering::Relaxed);
                            report(&format!("table refresh failed, keeping the uploaded pair: {e:?}"));
                        }
                    }
                }
                check(r, &masks, &windows, table_gen, &batch);
            }
            None => {
                for p in &batch {
                    p.give_original();
                }
                TALLY.errors.fetch_add(batch.len() as u64, Ordering::Relaxed);
            }
        }
        batch.clear();
    }
}

/// One batch: GPU vs CPU reference on identical input — then THE WIRE:
/// each pending gets the GPU's words when the two answers are byte-equal
/// (`fed`), the original when they are not (the fallback). Counters move
/// BEFORE the give, so a translator waking on `give` sees a true count.
///
/// 2B added the SIDESTREAM ORACLE (the shadow indices must equal the CPU
/// reference's word for word — a wrong index would be a wrong shadow)
/// and THE MAP (the side stream plus the same-generation registry,
/// built without one search of `BUFFERS`, carried by the pending to the
/// walker). 2C points the reference at `table` — THE UPLOADED PAIR — so
/// with the flip on it checks the real resolution, and with it off it
/// checks identity, exactly as before.
fn check(
    rw: &mut Rewriter,
    masks: &[u64],
    table: &crate::shadow::RangeTable,
    table_gen: u64,
    batch: &[Arc<Pending>],
) {
    let words: Vec<Vec<u64>> = batch.iter().map(|p| p.words.clone()).collect();
    let t0 = Instant::now();
    let gpu = rw.run(&words);
    let gpu_us = t0.elapsed().as_micros() as u64;
    let t1 = Instant::now();
    let (want, want_shadows, want_stats) = rewrite_cpu(&words, &table.entries, masks);
    let ref_us = t1.elapsed().as_micros() as u64;
    TALLY.gpu_us.fetch_add(gpu_us, Ordering::Relaxed);
    TALLY.ref_us.fetch_add(ref_us, Ordering::Relaxed);

    match gpu {
        Ok((got, got_shadows, got_stats)) => {
            TALLY.chunks.fetch_add(got.len() as u64, Ordering::Relaxed);
            TALLY.hits.fetch_add(got_stats.hits, Ordering::Relaxed);
            TALLY.misses.fetch_add(got_stats.misses, Ordering::Relaxed);
            if got_stats != want_stats {
                // The tallies disagree: the two sides did not do the same
                // calculation — nothing from this batch may be fed.
                TALLY.mismatches.fetch_add(1, Ordering::Relaxed);
                report(&format!(
                    "tally: gpu {got_stats:?} vs cpu {want_stats:?}"
                ));
                for p in batch {
                    p.give_original();
                }
                return;
            }
            if got.len() != want.len() {
                TALLY.mismatches.fetch_add(1, Ordering::Relaxed);
                report(&format!(
                    "chunk count: gpu {} vs cpu {}",
                    got.len(),
                    want.len()
                ));
                for p in batch {
                    p.give_original();
                }
                return;
            }
            for (i, p) in batch.iter().enumerate() {
                let (g, w) = (&got[i], &want[i]);
                TALLY.words.fetch_add(g.len() as u64, Ordering::Relaxed);
                // The sidestream oracle: the shadow indices are GPU
                // output too. A divergence means nothing from this chunk
                // ships — words included (the map would be built from
                // indices the CPU reference does not agree with).
                if got_shadows[i] != want_shadows[i] {
                    let at = got_shadows[i]
                        .iter()
                        .zip(&want_shadows[i])
                        .position(|(a, b)| a != b)
                        .unwrap_or_else(|| got_shadows[i].len().min(want_shadows[i].len()));
                    TALLY.mismatches.fetch_add(1, Ordering::Relaxed);
                    report(&format!(
                        "chunk {i} side word {at}: gpu {} vs cpu {} (lens {}/{})",
                        got_shadows[i].get(at).copied().unwrap_or(u32::MAX),
                        want_shadows[i].get(at).copied().unwrap_or(u32::MAX),
                        got_shadows[i].len(),
                        want_shadows[i].len(),
                    ));
                    p.give_original();
                    continue;
                }
                match differs(g, w) {
                    None => {
                        TALLY.fed.fetch_add(1, Ordering::Relaxed);
                        // THE MAP: the side stream + the same-generation
                        // registry. Empty table -> no indices -> None ->
                        // nothing to consult (full fallback, as always).
                        let map = crate::shadow::ChunkMap::build(
                            table_gen,
                            &p.words,
                            &got_shadows[i],
                            table,
                        )
                        .map(Arc::new);
                        if map.is_some() {
                            TALLY.maps.fetch_add(1, Ordering::Relaxed);
                        }
                        p.give(g.clone(), map);
                    }
                    Some(at) => {
                        TALLY.mismatches.fetch_add(1, Ordering::Relaxed);
                        report(&format!(
                            "chunk {i} word {at}: gpu {:#018x} vs cpu {:#018x} (lens {}/{})",
                            g.get(at).copied().unwrap_or(0),
                            w.get(at).copied().unwrap_or(0),
                            g.len(),
                            w.len()
                        ));
                        p.give_original();
                    }
                }
            }
        }
        Err(e) => {
            TALLY.errors.fetch_add(batch.len() as u64, Ordering::Relaxed);
            report(&format!("run failed: {e:?}"));
            for p in batch {
                p.give_original();
            }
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
        tracing::warn!("xlate MISMATCH #{}: {detail}", n + 1);
        if n + 1 == LOG_FIRST {
            tracing::warn!("xlate: further mismatches counted, not logged");
        }
    }
}

/// A translator's wait timed out (the feeder stuck): counted — that chunk
/// already fell back to its original words in `Pending::take`.
#[cfg(windows)]
pub(crate) fn note_timeout() {
    TALLY.errors.fetch_add(1, Ordering::Relaxed);
    tracing::error!("xlate: feed wait timed out - the chunk fell back to its original words");
}

/// The frame line (called from `queue::behind_line`, self-gated on the
/// switch). The bar: `FED = chunks` (everything the GPU's answer drove),
/// `fell back 0, errors 0, dropped 0` — forever.
pub(crate) fn line(frames: f64) {
    if !super::on() {
        return;
    }
    let per = |a: &AtomicU64| a.swap(0, Ordering::Relaxed) as f64 / frames.max(1.0);
    let chunks = per(&TALLY.chunks);
    let mismatches = per(&TALLY.mismatches);
    let errors = per(&TALLY.errors);
    let fed = per(&TALLY.fed);
    let maps = per(&TALLY.maps);
    tracing::info!(
        "xlate (VICTORY_XLATE): {:.0} chunks, {:.0} words a frame; gpu {:.1} ms, ref {:.1} ms; hits {:.0}, misses {:.0}; FED {:.0}, maps {:.0}, fell back {:.0}, errors {:.0}, dropped {:.0}",
        chunks,
        per(&TALLY.words),
        per(&TALLY.gpu_us) / 1000.0,
        per(&TALLY.ref_us) / 1000.0,
        per(&TALLY.hits),
        per(&TALLY.misses),
        fed,
        maps,
        mismatches,
        errors,
        per(&TALLY.dropped),
    );
    if chunks > 0.0 && fed < chunks {
        tracing::warn!(
            "xlate: NOT CLEAN - {:.0} of {:.0} chunks fell back; the GPU's answer is not trusted yet",
            chunks - fed,
            chunks
        );
    }
    if mismatches > 0.0 || errors > 0.0 {
        tracing::warn!("xlate: mismatches/errors above - the fallback carried those chunks");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::thin::{Fed, Pending, feed};
    use crate::xlate::rewrite::real_masks;

    /// The feed's core (`check` — the exact function the worker runs) on
    /// known-good data: GPU == CPU, so every pending is FED the GPU's
    /// words (which, with the identity payload, are the chunk itself) and
    /// nothing counts as a mismatch.
    #[test]
    fn the_feed_check_feds_and_counts_nothing_wrong() {
        let masks = real_masks();
        let mut rw = Rewriter::new().expect("rewrite device");
        rw.set_table(&[], &masks).expect("table");
        let mismatches_before = TALLY.mismatches.load(Ordering::Relaxed);
        let fed_before = TALLY.fed.load(Ordering::Relaxed);
        let originals = vec![
            vec![7u64 | (2 << 16), 5, 0x1234_5678],
            vec![10u64 | (4 << 16), 1, 2, 3, 4],
            vec![12u64], // header-only
        ];
        let batch: Vec<Arc<Pending>> = originals
            .iter()
            .map(|w| Arc::new(Pending::new(w.clone())))
            .collect();
        check(
            &mut rw,
            &masks,
            &crate::shadow::RangeTable::default(),
            crate::shadow::changes(),
            &batch,
        );
        for (p, orig) in batch.iter().zip(&originals) {
            assert_eq!(
                &p.result_or_original(),
                orig,
                "identity payload: the fed answer is the chunk itself"
            );
        }
        assert!(
            TALLY.fed.load(Ordering::Relaxed) >= fed_before + 3,
            "every agreeing chunk is FED (counters are shared with the worker thread, hence >="
        );
        assert_eq!(
            TALLY.mismatches.load(Ordering::Relaxed),
            mismatches_before,
            "identical answers must not count mismatches"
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

    /// With the switch OFF (the test process default), a closed chunk goes
    /// to the translator itself — `Plain`, no queue, no worker, no
    /// counters. This is the "boots safe" guarantee at the wire level.
    #[test]
    fn the_wire_is_dormant_unless_asked_for() {
        if std::env::var_os("VICTORY_XLATE").is_some() {
            return; // someone armed it; nothing to assert
        }
        assert!(!crate::xlate::on(), "switch must be off by default");
        match feed(vec![1u64, 2, 3]) {
            Fed::Plain(words) => assert_eq!(words, vec![1u64, 2, 3]),
            Fed::Waiting(_) => panic!("the switch is off: no feed, no waiting"),
        }
        assert_eq!(
            TALLY.chunks.load(Ordering::Relaxed),
            0,
            "nothing was fed with the switch off"
        );
    }

    /// THE WIRE, armed (`VICTORY_XLATE=1`): offer -> queue -> worker ->
    /// GPU + reference -> the rendezvous answer. The identity payload
    /// means every answer equals the original — and every chunk counts as
    /// FED. Skips when the switch is off (the dormant test covers that).
    #[test]
    fn the_armed_wire_feds_every_chunk_with_no_mismatch() {
        if std::env::var_os("VICTORY_XLATE").is_none() {
            return; // not armed: the dormant test above covers this case
        }
        let mismatches_before = TALLY.mismatches.load(Ordering::Relaxed);
        let fed_before = TALLY.fed.load(Ordering::Relaxed);
        let errors_before = TALLY.errors.load(Ordering::Relaxed);

        let originals = vec![
            vec![7u64 | (2 << 16), 5, 0x1234_5678],
            vec![19u64 | (4 << 16), 1, 2, 3, 4],
            vec![10u64 | (4 << 16), 9, 8, 7, 6],
        ];
        let feds: Vec<Fed> = originals.iter().map(|w| feed(w.clone())).collect();
        for (fed, orig) in feds.into_iter().zip(&originals) {
            // The rendezvous: this waits for the feeder's answer.
            assert_eq!(
                fed.take(|| false),
                *orig,
                "identity payload: the fed words are the chunk itself"
            );
        }
        assert!(
            TALLY.fed.load(Ordering::Relaxed) >= fed_before + 3,
            "every chunk fed (counters are shared with the worker thread, hence >="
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

    /// The rendezvous itself: the answer arrives from another thread and
    /// the translator takes it; an abandoned recording never waits — the
    /// original comes back at once.
    #[test]
    fn the_feed_rendezvous_delivers_and_abandonment_falls_back() {
        let p = Arc::new(Pending::new(vec![1u64, 2, 3]));
        let q = p.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            q.give(vec![4u64, 5, 6], None);
        });
        assert_eq!(p.take(|| false), vec![4u64, 5, 6], "the feed's answer wins");

        let abandoned = Arc::new(Pending::new(vec![7u64]));
        assert_eq!(
            abandoned.take(|| true),
            vec![7u64],
            "abandoned: no wait, the original back at once"
        );
    }

    /// A2's source: the range table builds from the real title map, comes
    /// back sorted and non-overlapping (exactly what the kernel's binary
    /// search needs), and is stable while the map does not move (the
    /// generation cache). Empty map in tests: the structure still runs.
    /// Other tests share the real map and may register buffers while this
    /// runs — so the stability claim is asserted exactly when the
    /// generation stood still, which is what the cache promises.
    #[test]
    fn the_range_table_is_sorted_non_overlapping_and_cached() {
        let g0 = crate::shadow::changes();
        let a = crate::shadow::range_table();
        let b = crate::shadow::range_table();
        let g1 = crate::shadow::changes();
        if g1 == g0 {
            assert_eq!(a.entries, b.entries, "same generation: the same windows back");
            assert_eq!(a.shadows.len(), b.shadows.len(), "the registry rides along");
        }
        for w in a.entries.windows(2) {
            assert!(w[0].0 < w[0].1, "windows are real: {w:?}");
            assert!(
                w[0].1 <= w[1].0,
                "kept windows never touch or overlap: {w:?}"
            );
        }
        // Every index the table names must exist in the registry.
        for &(_, _, _, at) in a.entries.iter() {
            assert!((at as usize) < a.shadows.len(), "index in registry: {at}");
        }
    }

    /// 2B's map: the side stream plus the same-generation registry
    /// become consultable answers WITHOUT searching `BUFFERS` — sorted
    /// by the title's address, deduped, carrying the window's end (what
    /// bounds a consult) and the copy itself. Empty side = no map (the
    /// empty table's full fallback); an index outside the registry = no
    /// map (a table/registry mismatch never becomes a wrong answer).
    #[test]
    fn the_chunk_map_builds_from_the_side_stream() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 64 << 10;
        // SAFETY: private committed test pages kept alive for the registered Shadow.
        let start = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(start, 0);
        crate::shadow::register(0xBEEF, start as u64, LEN as u64);
        let shadow = crate::shadow::find(start as u64, 64).expect("registered shadow");

        let lo = start as u64;
        let hi = lo + LEN as u64;
        let table = crate::shadow::RangeTable {
            entries: vec![(lo, hi, 0x9000_0000, 0u32)],
            shadows: vec![shadow.clone()],
        };
        // The chunk: a hit out of order, a non-address arg, a miss, and
        // a repeat of the first address (it must dedup).
        let words = vec![lo + 8, 7u64, 0xDEAD_BEEF, lo, lo];
        let side = vec![0u32, u32::MAX, u32::MAX, 0, 0];
        let map = crate::shadow::ChunkMap::build(42, &words, &side, &table)
            .expect("the hits become a map");
        assert_eq!(map.generation, 42, "the generation rides along");
        let addrs: Vec<u64> = map.entries.iter().map(|e| e.0).collect();
        assert_eq!(addrs, vec![lo, lo + 8], "sorted by the title's address, deduped");
        assert!(map.entries.iter().all(|e| e.1 == hi), "the window's end bounds a consult");
        assert!(
            map.entries.iter().all(|e| Arc::ptr_eq(&e.2, &shadow)),
            "the copy itself rides along"
        );

        // Nothing resolved (the empty table): no map, full fallback.
        let none = vec![u32::MAX; words.len()];
        assert!(
            crate::shadow::ChunkMap::build(42, &words, &none, &table).is_none(),
            "empty side stream: no map"
        );
        // An index outside the registry: never a map.
        let bad = vec![7u32, u32::MAX, u32::MAX, 0, 0];
        assert!(
            crate::shadow::ChunkMap::build(42, &words, &bad, &table).is_none(),
            "an index the registry does not know: no map"
        );
    }

    /// 2C's flip, end to end through check(): a real copy in the real
    /// range table, uploaded in PAYLOAD FORM — the chunk is FED with
    /// its words title-shaped (handlers unchanged), the side stream
    /// resolves for real, and the map builds naming THE copy (2B's
    /// machinery, switched on by the table alone).
    #[test]
    fn the_flip_feeds_a_chunk_and_builds_its_map() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 64 << 10;
        // SAFETY: private committed test pages kept alive for the registered Shadow.
        let start = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(start, 0);
        crate::shadow::register(0xF110, start as u64, LEN as u64);
        let shadow = crate::shadow::find(start as u64, 64).expect("a copy");
        let generation = crate::shadow::changes();
        let real = crate::shadow::range_table();
        let at = start as u64 + 16;
        assert!(
            real.entries.iter().any(|&(lo, hi, _, _)| lo <= at && at < hi),
            "the copy's window is in the real table"
        );
        let payload = payload_table(real);
        let masks = real_masks();
        let mut rw = Rewriter::new().expect("rewrite device");
        rw.set_table(&payload.entries, &masks).expect("payload table");

        let chunk = vec![7u64 | (2 << 16), 5, at];
        let fed_before = TALLY.fed.load(Ordering::Relaxed);
        let maps_before = TALLY.maps.load(Ordering::Relaxed);
        let batch: Vec<Arc<Pending>> = vec![Arc::new(Pending::new(chunk.clone()))];
        check(&mut rw, &masks, &payload, generation, &batch);

        // FED, and the words are the input — title-shaped payload.
        assert_eq!(
            batch[0].result_or_original(),
            chunk,
            "payload form: the fed words are the chunk itself"
        );
        assert!(TALLY.fed.load(Ordering::Relaxed) >= fed_before + 1, "the chunk was fed");
        // The side stream resolved, so the map built.
        assert!(TALLY.maps.load(Ordering::Relaxed) >= maps_before + 1, "the map built");
        // And the map names THE copy, at the uploaded generation.
        let fed = Fed::Waiting(batch[0].clone());
        let map = fed.chunk_map().expect("the pending carries the map");
        assert_eq!(map.generation, generation, "built at the uploaded generation");
        let entry = map
            .entries
            .iter()
            .find(|e| e.0 == at)
            .expect("the address is in the map");
        assert!(Arc::ptr_eq(&entry.2, &shadow), "the map names THE copy");
        assert!(at < entry.1, "the window's end bounds a consult");

        crate::shadow::unregister(0xF110, start as u64);
    }
}
