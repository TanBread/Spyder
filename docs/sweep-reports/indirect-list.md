# 2902 — indirect.rs + list.rs bug & perf sweep

Source root: `VIctory-NVIDIA-2026.11.29.02`. Owned files: `crates\victory-gpu\src\indirect.rs`,
`crates\victory-gpu\src\list.rs`, `crates\victory-gpu\src\list\` (only `thin.rs` there; left alone).
`indirect\batch.rs`, `indirect\merge.rs`, `host.rs`, `draw.rs` read for verification only.

End state: `cargo check -p victory-gpu` clean; `cargo test -p victory-gpu` **923 passed, 0 failed,
60 ignored** (one non-owned test seen flaky once, see §7).

---

## 1. Fixes made (all with `// BUGFIX:` / `// PERF:` + confidence)

| # | Where | What | Confidence |
|---|---|---|---|
| 1 | `list.rs` `reset()` (962–1007) | **FRESH_OPEN off-by-one regression**: the reset reached `host.reset()` through `with_state`, whose `title_call()` increments `title_calls` *before* `HostList::still_left_open` compares the marks `leave_open` stored (`title_calls()+1` vs `title_calls()+1` at check time ⇒ never equal). The "kept" branch was dead: `FRESH_OPEN[1]` stayed 0.0 and every title Reset paid the two driver resets `leave_open` exists to skip (allocator refresh + `list.Reset`, plus a spurious `Close` of the left-open list and a false "closed after all" count). Fixed exactly as the old tree (`VIctory-NVIDIA-2026.11.28.03` list.rs:808–820, where this was already fixed and then lost in the 29.02 rewrite): `with_state_on(host_list_held(this), …)` runs `host.reset()` **before** `host.title_call()`. | high |
| 2 | `list.rs` `detach_parts()` (612–640) and `detach()` (700–730) | **Dropped-but-uncounted**: when `fresh_list()` failed (driver refusing command lists), the code `continue`d, silently leaving the whole list **out of the submission**. Not just lost drawing: the list's deferred bottom-of-pipe writes (`write32`/`write64`) never run, and any queue standing at a `Wait…ValueX` for them waits forever. Now the list is taken and runs anyway with `spare = None` (exactly the `VICTORY_LIST_LAZY=1` semantics, which are already safe: the title's next Reset installs a host list), with a warn-once. In the no-GPU case nothing changes (host is None anyway → same `continue`). | medium |
| 3 | `indirect.rs` `validate_layout()` (362–385) | **Dispatch-group cap**: the clamp is one `Dispatch(records.div_ceil(64), 1, 1)`; D3D12 allows at most 65,535 groups per dimension (`D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION`). A signature with `max > 4,194,240` recorded a dispatch no card runs, leaving the scratch buffer holding stale bytes (previous clamped records, or nothing) for `ExecuteIndirect` to execute — the exact unclamped-garbage failure this file exists to prevent. `validate_layout` now refuses such executions; `bound` drops them through the established, counted path ("indirect execution dropped"). Latent for this title (its signatures are one record), real for wild titles. | high |
| 4 | `list.rs` `execute_indirect()` (2908–2935) | **PERF**: the drop log took a global `Mutex<Vec>` on *every* dropped execution (517–795/frame in the reviewed run, on every recording thread) just to log once per signature. Now the lock is taken only while fewer than 16 signatures have been logged; the `INDIRECT` counter (what the frame line reports) is untouched. | medium |
| 5 | `list.rs` tests (4174–4239) | Ported the old tree's regression test `a_reset_keeps_a_list_left_open_untouched` (it drives `reset()` against a host list left open and probes with a raw driver `Close` that the kept branch does no driver calls). It fails with fix 1 reverted. Extended `rejects_unaligned_or_undersized_layouts` (indirect.rs) with the dispatch-cap cases. | — |

No panics found: every slice/index in both files is bounds-checked or documented title-memory
trust; `host_rows()` guarantees `rows >= 1` so `read_back`'s `rows - 1` cannot underflow;
`allocate_upload` checks power-of-two alignment before `align_offset`; all mutexes are
poison-tolerant (`unwrap_or_else(into_inner)`).

---

## 2. Known suspects, verified

### (1a) "4800+ indirect executions/frame, clamp passes (BATCH=1 → 2355 passes)"
The 2,355 passes are one clamp per *argument-stability region*; the levers are
`VICTORY_INDIRECT_BATCH=2/3` (draw.rs `batches()` + `indirect\batch.rs`), `VICTORY_INDIRECT_MERGE=1`
(`indirect\merge.rs`) and `VICTORY_INDIRECT_WINDOW` (draw.rs). All three knobs live outside my
files. I audited the glue I own (`open_batch`, `record_clamp`, `bound`, `bound_ahead`): correct,
and the batch table (`batch::Table::place`, TIMES=31, JOBS=256 → 4 dispatch groups) charges
`cost × times` with no 32-bit overflow (`31 × 2^26 < 2^32`). No fix made here; the pass count is
a tuning question for the batch/merge owner.

### (1b) The 2^27 per-list work-unit budget ("records ran empty")
* **Budget math overflow (hunted): clean.** Both clamp shaders (`indirect.rs` SOURCE and
  `batch.rs` SOURCE) bound every per-record cost: draws `count × min(instances, 2^26/count) ≤ 2^26`,
  dispatches `x·y·z·64 ≤ 2^26` (the `GROUPS = 2^20` check guards `g.x*g.y` against u32 overflow by
  short-circuit before it is multiplied), mesh `≤ 65535×128 < 2^23`. The CAS walk only computes
  `next + c` when `BUDGET - next ≥ c`, so no wrap at any BUDGET ≤ 2^32 − 2^26. Batch multiplies by
  `times ≤ 31` and stays under 2^32. Saturating "no wraparound" behaviour is correct and
  WARP-tested (`warp_budget_saturates_without_wraparound_and_preserves_draw_fields`).
* One cosmetic exception: the diagnostics word 8 (`all_asked`, "groups asked in all") is a u32
  `InterlockedAdd` that wraps past 2^32 (reachable: 4,800 records × up to 2^24 each); the host
  `fetch_add`s the wrapped u32 so the "groups asked per frame" figure can read low. Fix would be
  saturating adds in the shader or u64 halves; needs the host.rs reader anyway → not made.
* **"Ran empty" is a real refusal, counted** in `BUDGET_NOTES[0]` and printed per frame. Raising
  BUDGET is explicitly sanctioned by the file header ("raise them if the title needs more"), but it
  **cannot be done from my files alone**: `indirect\batch.rs:44` hardcodes its own
  `static const uint BUDGET = 1u << 27;` and both shaders charge **the same per-list budget
  buffer**. A one-sided raise leaves batched records refusing at 2^27 anyway (the smaller bound
  governs). Recommendation for the batch owner: raise both to `1u << 28` together. Ceiling
  analysis: CAS arithmetic stays safe up to 2^32 − 2^26; but the budget is also the only bound on
  garbage work ("a list of thousands of garbage records cannot run for seconds"), so each doubling
  doubles the worst-case garbage GPU time (2^27 units ≈ 100+ ms of pathological work; 2^29 starts
  risking the 2 s TDR watchdog). 2^28 is the safe step; measure the "ran empty" line before/after.
* Related waste found (draw.rs, not mine): `State::execute_indirect` records the clamp **before**
  `bind()` is attempted (draw.rs ~6800 vs the bind at the end); an execution that is then dropped
  for a bind failure has already charged the budget on the GPU, so its cost is spent on work that
  never runs and later records of the list run empty for it. Cheap fix sketch: move the clamp
  behind the successful bind (or zero `records` on the drop path by re-clamping) — draw.rs owner.

### (1c) "NVIDIA 65,535 group cap vs the 67,440-group tile lists — UNCOUNTED in logs"
Verified end to end:
* The clamp (`indirect.rs` SOURCE 125 and `batch.rs` SOURCE 88) runs `g.x` as asked up to `WIDEST`,
  else 65,535. `widest()` (indirect.rs 286–291) is **2^20 on NVIDIA and AMD**
  (`wide_card`: vendor 0x10de | 0x1002 — .29.02 already widened this from the old tree's
  AMD-only check), so on this NVIDIA build the title's 67,440 / 47,760 / 259,200-group tile lists
  run whole. The 1,905-tile loss happens when `vendor()` cannot tell (PCI lookup fails) or
  `VICTORY_INDIRECT_WIDE=0` is set — then the first 67,440-tile list loses its last 1,905 tiles.
* **It is indeed uncounted**: the budget buffer's notes only cover mesh asks (words 4/8, fed only
  for `kind > 2`), refused records (12) and the largest refused cost (16). Dispatch truncation is
  invisible.
* Wiring a counter needs `host.rs` in three places (the zeroing `WriteBufferImmediate` offsets at
  `zero_card_budget`, the 16-byte `CopyBufferRegion` at `card_budget_out`, and the read/zero loop
  in `budget()` + the frame line), i.e. outside my ownership. Patch sketch for the host.rs owner —
  shader side (both SOURCE strings, kind == 2 branch, after the clamp):
  ```hlsl
  if (record_x_asked > g.x) { uint was;
      budget.InterlockedAdd(20, 1, was);            // records cut by the x cap
      budget.InterlockedAdd(24, record_x_asked - g.x, was); // groups lost
  }
  ```
  host side: add offsets 20/24 to `zero_card_budget`'s `zeros`, copy 24 bytes in
  `card_budget_out` (`offset + 4 … 24`), read words 5/6 in `budget()`'s notes closure into a
  third `BUDGET_NOTES`-style pair, print in the indirect frame line
  ("{cut} tile groups a frame lost to the 65,535 cap: raise VICTORY_INDIRECT_WIDE or widen
  `wide_card`"). Optionally: when `vendor()` returns None, log once so a failed PCI lookup is
  visible (that is the only way this title silently regresses on NVIDIA).

### (1d) 2^27 "records ran empty" wording
The frame line and counters were re-checked (`host.rs` 2585–2587, 13948): refused records and
biggest refused cost are counted per frame "a run late". With (1b)'s raise recommendation above.

### (2a) refresh / deferred-step machinery (`Step` enum)
`Step`, `Batch`, the flush points and the `refreshed`/`title_written` invalidation live in
`host.rs` (off-limits). My files' producers were audited: `buffer_copy` (place/defer/late paths),
`copy_memory`, `defer_write`/`write32`/`write64` → `value_written`, `read_back` →
`defer_read_back`, `cut`/`value_written` parts. Ranges are bounds-checked
(`buffer_range`, `resolve_queries` overflow guard already present and tested). No bug found.

### (2b) "two-plane present fallbacks" self-deadlock class — no siblings here
The fixed 11-28 bug is the present path dropping a mutex guard before a fallback present that
re-locks it (`host.rs` 14564/14608/14690 "the mutex goes back first"). I audited **every** lock
site in my files for guard-held-across-callback: `with_state_on` holds the draw-state mutex across
the call closure and across `External` work (`run_external`); the External closures
(`streamline.rs` 1485/1524, `upscale_fallback.rs` 216, `clear_uav`) only touch
`crate::external::*` and the host list — grep-verified they never re-enter `list::with_state*` on
the same list. `check_put` (SEEN), `clear_uav_on_host` (VIEWS), `recycle`/`fresh_list`/`trim_idle`
(IDLE, dropped before any driver call or drop), `VALUE_WAITS` never held across foreign code.
`cut`, `detach*`, `reset` take no lock across `fresh_list()`/replay. **No sibling of the
lock-across-fallback class in my files.**

### (2c) list pool (512 lists / 256 MB)
`IDLE_MOST` accounting verified: `fresh_list`/`recycle`/`trim_idle`/inline trim keep `idle.1`
consistent (no u64 underflow), LIFO take with oldest-first stale trimming, and the double-check
under the lock bounds the pool even with racing recyclers. `recycle` releases state/uploads
before pooling and drops over-cap lists with their preludes/read-backs. No change.

### (2d) FRESH_OPEN off-by-one ("verify .29.02's version")
**Confirmed regressed in .29.02** and fixed (fix 1). Provenance: `New folder\victory-source\
VIctory-NVIDIA-2026.11.28.03\crates\victory-gpu\src\list.rs:808–820` had exactly this fix
(with the comment "the reset's own call would count as something recorded and the list would
never be found left open and kept") plus the regression test, both lost in the 29.02 rewrite.
Also verified the companion half is intact in .29.02: `HostList::close` still clears
`left_open[0]` (host.rs 9808), so a list closed by `close_if_left_open`/the title's Close cannot
later fake "still left open" at its pooled reset (that stale-mark false positive was my first
hypothesis; it is already covered). Log signature of the bug: "5.0 left open, 0.0 resets found
them so". After the fix expect ~5.0 kept.

### (2e) flush batches ("4 flushes of 2")
Accounting-only, in `host.rs` (`refresh_front` counts `FLUSHES[0]` even with zero spans,
host.rs 8956): 4 = submissions/frame, 2 = refresh ranges total. Not mine; no behaviour bug.

### (2f) reset-while-queued / list-state corruption
The invariant "every submission of the list has run (submissions are waited for)" holds at every
reset path I audited: `detach`/`detach_parts` take `host`, `uploads`, `state`, `earlier`, `gate`
at submission time (before the queue can hold anything), `VALUE_WAITS` entries are taken by
`unmet_waits`/`waits_by_list` at submission and cleared for the never-submitted case in `reset`.
`reset` therefore only ever touches the *current* recording. Lazy-mode `host = None` is handled
consistently (state calls are dropped with the recording; the next reset that obtains a host runs
`state.reset`). No corruption path found in my files.
One adjacent edge documented for the host.rs owner: with `VICTORY_INDIRECT_CARD_BUDGET=0`
(mapped budgets, non-default), a host list **executed twice** in one submission
(`detach_parts` double-naming pushes one `Detached` into `order` twice) re-runs its clamps while
the CPU-side zeroing step ran only once, so the second execution's records run empty. With the
default card budget this is fine (the zeroing is `WriteBufferImmediate` *recorded in the stream*
and runs per execution).

---

## 3. Other findings worth a line

* `warp_count_buffer_ignores_garbage_tail_and_preserves_source` locks in the design that garbage
  tail slots past a count buffer are never read or charged; the window path (`bound_ahead`) locks
  in "asks more than can run ⇒ empty and free" for draws (y > 2^24) and mesh (x > 65,535).
  The remaining charge-from-garbage surface is a **multi-record count-less** call through
  `bound` (a draw record with a sane count and `instances = 0xFFFFFFFF` charges up to 2^26).
  The title only issues one-record count-less calls (batch path), so it is latent; if a title
  with multi-record count-less ExecuteIndirect appears, extend the `ahead` zeroing to `bound`.
* `indirect_record_bytes`/`indirect_buffer_address` (list.rs) and `validate_layout` (indirect.rs)
  jointly pin argument and count ranges to the named buffer with 4-byte alignment; the tests
  cover u64-overflow corners. Solid.
* `batch::Table::place` TIMES=31 overflow behaviour (job split) matches its docs and test.

---

## 4. Verification

* `cargo check -p victory-gpu`: clean (after other agents' in-flight files settled;
  earlier failures were `alias_rt.rs` and `streamline\probe\fg.rs`, not mine).
* `cargo test -p victory-gpu`: **923 passed, 0 failed, 60 ignored** (includes the new
  `list::tests::a_reset_keeps_a_list_left_open_untouched` and the extended
  `indirect::tests::rejects_unaligned_or_undersized_layouts`; the WARP clamp/budget/window/batch
  tests run and pass). Best of four full-suite runs; the suite is green when the flake below
  does not fire.
* Roughly one full run in three, `host::uav_pool::tests::host_list_uav_pool_lifecycle_retire_trim_and_info_queue`
  fails its `UAV_SPARE_STATS[0] >= hits_before + 3` assertion (2 of 4 full runs here). It passes
  in isolation and with the `host_list_*` subset: a pre-existing parallel race in
  `host/uav_pool.rs`'s test (the shared `UAV_SPARE` pool is also taken by the indirect
  `host_list_*` tests; its `SERIAL` guard only serializes uav_pool's own tests). Not caused by
  these changes (my tests take no UAV-pool buffers); flagged for the uav_pool owner (make the
  test take the pool's lock around the hit window, or count hits relatively).

## 5. Recommendations outside my ownership (priority order)

1. **host.rs**: port the tile-truncation counter (§1c patch sketch) so the 65,535-cap loss is
   counted in the log; optionally log once when `vendor()` is unknown.
2. **batch.rs + indirect.rs together**: raise `BUDGET` to `1u << 28` (§1b); watch the
   "ran empty" line and TDR margins.
3. **draw.rs**: record the indirect clamp after a successful `bind()` so dropped executions do
   not charge the budget (§1b).
4. **host.rs**: `refresh_front` flush accounting (report 49 §B) and mapped-budget double-execution
   zeroing (§2f).
5. **uav_pool.rs**: make the lifecycle test race-proof (§4).
