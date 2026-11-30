# victory-gpu `src\host.rs` — bug + perf hunt (Victory, Xbox→Windows GPU translation layer)

Scope: **only** `crates\victory-gpu\src\host.rs` (~16,750 lines / 806 KB). No other file edited.
Work section-by-section with grep + skip-reads. Verified the five suspects carried over from the prior
version and hunted new ones (panics, deadlocks/lock-ordering, integer overflow, unwakeable waits,
dropped-but-not-counted).

Build/test at end:
- `cargo check -p victory-gpu` → **exit 0** (only pre-existing dead-code/unused warnings; none in host.rs from these edits).
- `cargo test -p victory-gpu` → **913 passed, 2 failed, 60 ignored** (lib). The 2 failures are
  `pipeline::make::tests::a_pipeline_made_ready_is_the_one_the_title_gets` (pipeline/make.rs:1860) and
  `shader_cache::tests::every_switch_of_the_translator_is_in_the_key` (shader_cache.rs:982) — **other agents' files**,
  untouched by and unreachable from these host.rs edits. Not fixed (outside my ownership).

All fixes carry a `// BUGFIX:` / `// PERF:` comment at the site.

---

## Findings

| # | kind | file:line | what | fix applied / proposal | confidence |
|---|------|-----------|------|------------------------|------------|
| 1 | **bug** (memory safety) | host.rs:6489 → sinks 6585 / 6623 | `declared_writes` built a declared range end as `*address + *len`. If that wraps, the range becomes `to < from`; `hand_back` then computes `to - from` (usize underflow → huge length) and hands it to `shadow.copy_back`/`copy_back_with` as an **out-of-bounds copy**. | **FIXED**: source now `(*address).saturating_add(*len)` (keeps `to >= from`); the two `copy_back*` call sites and the `blame` size now `saturating_sub`. No behavior change when the invariant holds. | med — latent; unreachable with valid user-space VAs (≤48-bit), but a real OOB write vector if any range is ever malformed |
| 2 | **bug** (measurement corruption) | host.rs:4022 (`late_stage`) | Setting `VICTORY_GPU_TIMING` **silently forces `VICTORY_LATE_WAIT=0`**, i.e. turns the late/relay pipeline off. A run begun to measure the late pipeline actually measures the synchronous one (suspect #5). | **FIXED** (observability): one-time `tracing::warn!` stating the forced downgrade. Behavior unchanged (timing genuinely needs the per-list sync-wait path); deeper fix (decouple GPU timing from the pipeline) is a proposal. | high that the trap is real; warn is safe/no-op for tests |
| 3 | **bug** (diagnostics) | host.rs:4925 (`blame`) | `to - from` underflow → wrong huge `size` recorded in the wait-blame log. | **FIXED**: `to.saturating_sub(from)`. | low-med (diagnostics only) |
| 4 | **perf** | host.rs:8781 (lock) + 8908–8931 (`sweep`) | **Suspect #1 — CONFIRMED PRESENT.** `sweep()` runs *inside* the `self.submitted` submission lock. Under pressure `sweep_every_ms` drops to 1.5 s and each sweep walks every host copy / staging buffer / host texture / resource (`trim_idle`, `let_go_idle`, residency refresh, pool room) — the reported 52.6 ms/frame stall. | **PROPOSAL (risky, not applied)**: move the sweep to a quiescent point *outside* the lock, or split cheap (counter/log) vs. expensive (walk-all) halves and do the expensive part on a helper. Not applied: the "nothing runs + no list names the object" invariant that prevents GPU page-fault device hangs is exactly what holding the lock provides (see the 2026-11-25 loss comments). | high (it is real); fix is high-risk |
| 5 | **perf** | host.rs:822 `retire` / 839 `retire_resource` | **Suspect #4.** The immediate-drop fast path (`bury_lag()==0 && started<=FINISHED`) is **dead by default** because `bury_lag` = 64 (or 16 under RAM pressure), never 0. So all ~20k retires/frame take a thread-shard mutex + `VecDeque::push_back` and are only dropped later by `bury()`. Already sharded (16) and unboxed for resources. | **PROPOSAL (not applied)**: per-thread push batch flushed to the shard (tag the batch with `min(started)` so drops never happen early), or a lock-free freelist. Untouched: drop-timing is safety-critical (early drop = page-fault hang). | high that the cost is real; it is an intentional safety tradeoff |
| 6 | **perf** (legacy path) | host.rs:~8646 (`settle`, non-relay) | Copy-back dedup does `back.iter_mut().find(\|..Arc::ptr_eq..\|)` per flight → O(flights × shadows × back) linear scans when merging declared ranges. | **PROPOSAL**: HashMap keyed by `Arc::as_ptr(shadow)`. Only reached with `VICTORY_RELAY=0` (relay is on by default), so low default-path impact. | med |
| 7 | **info** (suspect #2) | host.rs: `send_late`/`execute_own`/`cut_waiting`/`free_cut`/`split` | **Suspect #2 (37 vs 4 submissions/frame).** One host submission (one `Signal`, one flight) = one `send_late`/`execute_own` call. `cut_waiting` (VICTORY_CUT_WAITING, off by default) and `free_cut`/`send_free_first` (off by default) are the only things that *split a submission in two* (doubling count); `parts`/`cuts` (submit 9172–9191) only fragment `ExecuteCommandLists` within one Signal (extra `before_send` overhead, same submission count). So on defaults the host forwards the title's submission granularity ~1:1 with **no coalescing** of back-to-back non-waiting submissions — the likeliest source of 37 vs a healthy 4. | **PROPOSAL**: coalesce consecutive submissions that neither wait nor block reads; audit `late_most` and measure `LATE_STATS[19]` (cuts) / `FREE_FIRST` to see whether the split switches are on in the noisy runs. Needs one deeper trace to pin the exact fragmenter. | med |
| 8 | **info** (suspect #3) | host.rs:4869 `fill_is_titles` / 2972 `scratch_shared` / 10832 `fill_scratch_shared` | The "fill of upload memory waits under a 174 MB GPU-declared range" is mitigated two ways: (a) **shared-scratch + card_steps** fills root-constant buffers *on the card* behind the flights — `VICTORY_SCRATCH_SHARED` is **ON by default** (`toggled!` = on unless `=0`), so this is active; (b) `fill_is_titles`/`VICTORY_FILL_TITLE` (OFF by default) skips the wait for small title-written fills. The shared fix is **best-effort**: when shared-memory alloc fails, `fill_scratch_shared` returns `None` and the code falls back to the CPU fill that *does* wait. | **PROPOSAL**: default `VICTORY_FILL_TITLE=1`, and/or on the degrade path retry the shared alloc (or count the degradations so "waits came back" is visible). Otherwise the fix is essentially complete for the on-card path. | high (analysis) |

---

## Other checks done (clean)

- **Panics**: the `parts[0]`/`parts[i]` index sites (3492, 3604) are **HLSL shader strings**, not Rust — no panic. `expect("need_buffer")` (scratch_at 11030, fill_scratch_shared 10834) is safe: `need_buffer=true` is passed so `buffer` is always `Some`. Test-only `expect("D3D12 adapter")`/`.unwrap()` (1755–1789) are `#[cfg(test)]`.
- **Scratch chunk sizing** (`scratch_alloc_from` 11039–11082): `take_chunk_kind`/`take_kept` always return a chunk of exactly the requested size or a larger `SCRATCH_CHUNK`; the chunk-advance loop + `SCRATCH_FIRST`-only-when-first rule guarantees `len` fits. No undersized-chunk overflow.
- **Lock ordering** (submission lock vs sweep vs relay vs helper): `self.submitted` is the outermost lock everywhere; the relay worker "never takes the submission lock" and `late_helper` takes `submitted` without holding module locks. `sweep()` (under `submitted`) only takes module locks. No inversion found → no deadlock.
- **Unwakeable waits**: `relay_wait` (5696) has the empty-line give-up fallback (5718) so a lost wakeup can't hang forever (counted in `RELAY_IDLE_WAITS`). `settle`/`late_helper` re-check `line().target`/`settling` before waiting. `LINE_MOVED`/`RELAY_MOVED` notified on every push/signal/landing.
- **`retire`/`bury` drop-ordering**: out-of-order `started` within a shard can only delay a drop by one round (never early). Safe.
- **`read_back_buffer` refcount pooling** (13276–13374): `idle()` AddRef/Release check + handout under the pool lock is correct; no double-handout.
- **f64 `/ frames` divisions** (frame-line stats): f64 division-by-zero → inf/NaN, no panic. Not touched.
- **Diagnostics index safety**: `LATE_STATS[20]`, `READ_WAITED[5]`, `LATE_WAITED[..why.min(10)]` all in-bounds.

## Files changed
- `crates\victory-gpu\src\host.rs` — 4 edits (findings 1, 2, 3), each with a `// BUGFIX:` comment. No behavior change in correct cases; no test-pinned behavior altered.
