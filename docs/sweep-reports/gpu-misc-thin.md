# victory-gpu misc/thin — bug & perf report (2902)

Owner scope (exclusive): `crates\victory-gpu\src\ambient.rs`, `copystat.rs`, `query.rs`,
`fence.rs`, `timeline\` (hooks/record/report + `timeline.rs`), `list\thin.rs`.
Everything else below is report-only (not touched).

## FIXES MADE (in my files)

### 1. BUGFIX `ambient.rs` — pass-creation failure cached forever (CONFIRMED, fixed, high confidence)
`static PASS: OnceLock<Option<Pass>>` + `pass()` cached a *failed* build (`None`) for the
whole session: one transient VRAM refusal in `host.uav_buffer` (or a `host()` miss) meant
"no stand-in for the indirect light" forever. Same class in `neutral_after`
(`OnceLock<Option<NeutralPass>>`).
Fix: new `Made<T>` helper (kept-once, retried-on-failure):
- success is kept for good (`OnceLock<T>`);
- a failure is retried with backoff (first at once, then 2s/4s/…, capped 60s), at most
  `TRIES = 8` attempts, then given up on — so a *transient* refusal recovers, and a
  deterministic failure (bad shader) does not hammer the driver forever;
- the making runs outside the gate lock and only one thread makes at a time (no convoy:
  concurrent callers return `None` and run without the stand-in that frame, as
  `VICTORY_AMBIENT_ASIDE` intends);
- aside-mode worker thread loops `Made::get` until made or given up (previously it built
  once and cached the failure). Spawn failure marks give-up (previous behaviour).
Applied to both `PASS` (the indirect-light/reflections passes) and the `NEUTRAL` probe
replacement pass.

### 2. PERF `ambient.rs` — per-CS_RayMiss dispatch gather multiplier (CONFIRMED, fixed, high confidence)
`after()` ran `place` + `gather` for **every** `CS_RayMiss` dispatch. `gather` is
160x90 points x 2304 cells = **33.2M cell reads per gather**, and a frame has a handful
of miss dispatches (all but the first are provably redundant: `place`/`gather` read only
the depth and the cells' light).
Fix: `points_gathered(role, views)` — gather runs once per
`(frame::current(), role, cells-generation, depth descriptor, depth size)`; the
cells-generation (`LIT`) bumps whenever `Role::Radiance`'s keep writes the cells' light,
so a mid-frame keep still forces a fresh gather. Per-**role** keying keeps the miss phase
and the later diffuse-resolve phase gathering exactly once each, as today. Saves K-1
gathers/frame (K = miss dispatches), each 33M cell reads, plus the `place` dispatch.
Caveat (accepted, negligible for a stand-in): if the title rewrites the *contents* of the
same depth descriptor mid-frame (e.g. a mirror sub-view bound at the same handle), the
second dispatch sees points from the first depth; a second miss dispatch straddling a
Radiance keep is handled correctly by the generation key.

### 3. BUGFIX `list\thin.rs` — upload/work box leak when a recording is abandoned (CONFIRMED, fixed, high confidence)
Class named in the brief: *"a recording the title resets or releases without submitting
it"*. `translate()` takes the `UPLOAD` blocks (`Box<Upload>`) and `EXTERNAL` work boxes
(`Box<External>`) out of every stream it runs; but streams that are **never translated**
dropped their words raw:
- `Front::leave` (Reset/Drop of an unsubmitted list) did `self.words.clear()` — leaking
  every `Upload` block (upload memory!) and every `External` closure recorded but not
  handed over;
- `Drop for Recording` recycled untranslated chunks via `give_back` without taking the
  boxes (reachable when a translate thread panics, or a recording is dropped mid-flight).
Fix: `take_boxes(stream)` walks a stream and drops the boxes exactly once; called from
`Front::leave` (on `self.words`) and `Drop for Recording` (on untranslated `chunks` only —
`kept` chunks are translated and their boxes are already taken, so no double free; the
panic-path chunk is unwound and never reaches either walker). Matches the documented
intent in `translate`: "(A recording let go of drops it unrun.)"

### 4. BUGFIX `copystat.rs` — diagnostics build did not compile (pre-existing, fixed)
`log_heap_elsewhere` used `mb(...)` (lines 1349-1352) but `mb` only existed as local
closures in *other* functions (`log_console_private`, `log_memory`, `log`). Since
`mod copystat` is cfg'd to `feature = "diagnostics"` and the default build never compiles
it, this was invisible until a `--features diagnostics` build. Added the missing local
(`|v: u64| v as f64 / (1 << 20) as f64`, matching the `{:.0} MB` format and
`window_trim() -> [u64; 5]`).

## VERIFIED CLEAN (suspects checked, no change needed)

- **copystat.rs overhead when off: zero.** `mod copystat` is `#[cfg(all(windows,
  feature = "diagnostics"))]` (lib.rs:37) — without `diagnostics` the module and every
  `add()` call site compile out entirely. With diagnostics on, `add()` is one relaxed
  `fetch_add` on a per-thread cache-line-padded bank (32 banks), and the per-call paths
  (`recorded`, `by_method`) batch to a mutex every ~2 ms / 1024 calls. Counters are
  reset per log line (`taken()`), maps `.take()`n per line: no leak found. Only loss:
  `by_method`'s thread-local tail (<1024 calls) is dropped at thread exit — diagnostics
  drift only.
- **fence.rs wrap/ordering.** All reachability comparisons are `>=`/`<=` on absolute
  values (`current >= value`, `wanted <= value`); no subtract-and-compare wrap patterns.
  Check-and-push of waiters is atomic against `set`/`written` (same `waiters` mutex);
  `Drop for Fence` and `written()` serialize on `LIVE`; lock order LIVE→waiters is
  consistent (no deadlock). `WaitOnAddress` blocking waits are woken by
  `Written::write`'s `WakeByAddressAll` (queue.rs:1178) — verified, not missing.
- **timeline\*.** `record.rs` ring writes are safe against `end()` via the
  `written` flag Release/Acquire pairing (an unfinished slot is skipped, never torn-read).
  All time math is on QPC deltas (no absolute-micros overflow). `report.rs` chain
  building is bounded (200k), waits/wakes sorted consistently. Theoretical-only:
  a >20 ms straggler racing a *restart* could double-write one slot (next recording shows
  one stale event) — diagnostics-only, not fixed.
- **query.rs itself is clean** (heap plumbing only: create/query/release, refcounts,
  tests). The fabrication lives in `list.rs::resolve_queries` (not my file): occlusion
  1<<20, binary 1, timestamps plausible, bounds-checked — conservative, does not cull.

## FINDINGS OUTSIDE MY SCOPE (report-only — files owned by others)

1. **`queue.rs` `Written::write`, `Written::From` arm (queue.rs:1146-1157): fence
   notification skipped.** The arm `return`s before the `crate::fence::written(...)`
   call (queue.rs:1181) and before the `WakeByAddressAll` at :1178. If a bottom-of-pipe
   copy (`host::place::late_size_copy`, e.g. a ResolveQueryData-style copy) lands on a
   fence's GPU VA (the console hands that address out), the fence value moves but
   **no waiter's event is ever set** → an event-based `SetEventOnCompletion` wait hangs
   for good. (`Value`/timestamps are fine.) Fix would be one line: also call
   `crate::fence::written(at as usize, bytes)` (and wake) in the From arm, or drop the
   early `return`.
2. **`list.rs::resolve_queries` fake values that can mislead:** `PIPELINE_STATISTICS`
   writes 88 bytes of zeros and unknown kinds 16 bytes of zeros. A title using pipeline
   stats / SO statistics for adaptive quality, LOD or tessellation sees "nothing drawn"
   and can make visibly wrong decisions (occlusion/binary/timestamp fakes are
   conservative). Consider plausible non-zero values, or at least document.
3. **thin.rs bake ordering — residual window (design-level, not fixed):** `Front::bound`
   (`VICTORY_THIN_BAKE=2`) waits for the chunks other recordings have *handed over*;
   words still sitting in another Front's buffer (up to `CHUNK`-1 words, recorded before
   the bake bind) translate after the bake's at-call draws. Also, lists recording
   concurrently between the bake bind and the bake draw can still translate in that
   window. Closing this needs a cross-Front flush handshake (each Front hands over at a
   bumped epoch); too invasive to add safely here. Symptom remains possible in a narrow
   race; the 256-entry `LIVE` weak list is otherwise correct.
4. **`timeline\record::end()` restart race:** a thread stalled >20 ms inside `put_of`
   can write a slot after `end()` collected it; on a restart (multi-recording timeline)
   that slot double-writes (one stale/torn event possible). Diagnostics-only.
5. **`copystat::by_method`** tail loss at thread exit (<1024 calls per thread per
   session) — cosmetic under-count in `VICTORY_CALL_STATS` lines.

## VERIFICATION (final)

- `cargo check -p victory-gpu` (default): **PASS** ("Finished `dev` profile", warnings
  only). Ran 4x: runs 1-3 were blocked by concurrent subagent edits mid-flight in
  `memory.rs`, `streamline.rs`, `streamline\probe\fg.rs`, `host\menu.rs` (none of them
  mine; rustc reported zero errors in my files even then).
- `cargo test -p victory-gpu` (default): **983 tests — 923 passed, 0 failed, 60
  ignored** (final run). An earlier run showed 1 failure
  (`host::card_steps::tests::places_written_after_sending_are_learned`) in a file another
  subagent was editing at that minute (card_steps.rs mtime 12:04:59, during the run);
  it passes on the final run. Per-module (mine): ambient 14/14 (incl. the WARP/hardware
  chroma-scrub test and pass compile/build), list::thin 33/33, fence 10/10, query 3/3.
- `cargo check -p victory-gpu --features diagnostics`: my files (incl. `timeline\` and
  the fixed `copystat.rs`) compile clean; still blocked by 5 foreign errors in
  `host.rs` (another subagent's in-flight `SubmissionTiming`/`slowest` work:
  `timing()` shadowed by a local, `slowest` yielding unsized `str`). So the
  diagnostics-only tests (timeline report/record, copystat groups) could not be run yet;
  they compile-clean up to the foreign blockage.

## SUMMARY OF CHANGED LINES

- `ambient.rs`: `Made<T>` + retry (replaces `OnceLock<Option<Pass>>`), `pass()` aside
  loop retries, `NEUTRAL` pass retry; `LIT`/`GATHERING`/`points_gathered` and the
  `after()` Resolve/Miss arms gather once per (frame, role, generation, depth).
- `list\thin.rs`: `take_boxes` + calls from `Front::leave` and `Drop for Recording`.
- `copystat.rs`: missing `mb` closure in `log_heap_elsewhere` (diagnostics build fix).
- `query.rs`, `fence.rs`, `timeline\`: unchanged (verified clean; findings above are in
  others' files).
