# gpudetile.rs / compilemem.rs / fetchmem.rs — deep bug hunt + perf hunt

Source root: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Owned files: `crates\victory-gpu\src\gpudetile.rs`, `compilemem.rs`, `fetchmem.rs`
Read for context (not modified): `texture.rs`, `host.rs`, `pipeline/{library,make,host}.rs`, `memguard.rs`, `residency.rs`, `pool.rs`, `crates\victory-formats\src\texture.rs`.

## Summary

| Module | Verdict | Changes |
|---|---|---|
| `gpudetile.rs` | Core shader + addressing **proven correct**; 3 guard gaps in `jobs()` fixed | 1 BUGFIX block |
| `compilemem.rs` | Learner math audited line by line: **no div-by-zero, no overflow, admission invariants hold**; policy weaknesses documented, tests pin them | none |
| `fetchmem.rs` | Step-down logic correct; one counter-rule contradiction fixed | 1 BUGFIX block |

---

## Fixes applied

### 1. `gpudetile.rs` — `jobs()` guard gaps (BUGFIX, confidence: high)

The guard block that decides "can this subresource be detiled on the card?" was
incomplete in three ways. All three end in **GPU-side corruption or device
removal** rather than the module's documented graceful fallback (`None` →
CPU detile). Real footprints from `GetCopyableFootprints` happen to pass every
new check, so nothing regresses; the guards restore the function's contract.

a) **`rows` shorter than `footprints` silently dropped subresources.**
   `footprints.iter().zip(rows)` truncates at the shorter slice, so a missing
   row count produced *fewer jobs than subresources*. Because the pooled
   `Gpu::linear` buffer deliberately carries "whatever the last texture left"
   (`texture.rs`: *"the card writes every row's own bytes anew"*), rows with no
   dispatch would keep **another texture's pixels**, which the upload then
   copies into this texture. Now: `rows.len() < footprints.len() → None`.

b) **No dispatch-group limit in X.** `p.height > 65535 || p.depth > 65535`
   guard Y/Z against `D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION`, but
   `groups[0] = words.div_ceil(64)` was unchecked. A row of more than
   4,194,240 words would be an illegal dispatch (device removal on real
   hardware). Now checked; falls back to the PC.

c) **Word stores could run past a row / land unaligned.** The shader stores a
   full 32-bit word per thread (`out_buf.Store`), so a row needs
   `ceil(bytes/4)*4 ≤ RowPitch` and 4-byte-aligned row starts. The old check
   (`bytes > RowPitch`) leaves the corner: a row exactly `bytes` long with
   `bytes % 4 != 0`, or a hand-made footprint with unaligned pitch/offset —
   the last word of each row then writes over the first word of the next row
   (two threads, one address) or an unaligned UAV store (debug-layer error).
   Now: `bytes.next_multiple_of(4) > RowPitch`, `Offset % 4`, `RowPitch % 4`
   all fall back to the CPU path.

### 2. `fetchmem.rs` — `buffer()` counter rule contradicted on the retry path (BUGFIX, confidence: high)

"Fetch buffers made smaller than usual" (`COUNTS[2]`) was counted by
`size < usual` on the step-down path but **unconditionally** after the
pause-and-retry of the least size. When the steps dedupe to a single entry
(a fetch of exactly 16 MiB, or the one remaining step under pressure
`sizes(1<<20, true) == [1<<20]`), the retry counted a buffer that is *not*
smaller than the usual size — same allocation, counted or not depending on
which path made it. Now both sites use `size < usual`. Counter only; no
allocation behavior changes. (Telemetry note left as-is: under `tight` the
first tried step is `tries[0]` and is never counted "smaller than usual" even
though it is smaller than the 16 MiB standard; two readings of "usual" exist
and the pre-existing loop rule was kept.)

---

## Deep-dive results per module

### gpudetile.rs (GPU detile via compute, `VICTORY_GPU_DETILE`)

**Proven correct (checked term by term):**

- **Shader addressing ≡ `DetileParams::address`** (which is itself
  property-tested against `Layout::offset` in victory-formats):
  `s = (first+z)/slab`, `inner = (first+z)%slab`, `base = s*slice_size +
  mip_offset`, linear branch `(y*pitch+x)*n`, tiled branch
  `((y/bh)*(pitch/bw))<<log2 + (x/bw)<<log2 + (py|pz) + px` with tail shifts
  `x+=tx; y+=ty` — identical, including the thin/thick split (`Layout::split`
  is `(z, 0)` thin / `(z/bd, z%bd)` thick, matching `slab = 1 | block[2]`).
  The u32 shader arithmetic cannot wrap: `detile_params` refuses layouts over
  `u32::MAX >> 1`, leaving headroom for the summed terms.
- **Root constants**: `CONSTANTS = 22` matches the 22-member cbuffer exactly,
  field order included; `words`, `dst`, `row_pitch`, `depth_pitch` as
  produced by `jobs()` match the shader's use.
- **Word packing**: n ≥ 4 splits elements across words (`per = n>>2`);
  n < 4 packs `per = 4/n` elements with the right keep-mask and
  `a & ~3u` unaligned-word read + shift; partial trailing words write only
  within the row's pitch (pitches are 256-aligned; enforced by new guard (c)).
- **Mask semantics** identical to the CPU path: `mip < 32` bit test,
  levels ≥ 32 always held (`write_mask` doc), on-demand zero-fill written by
  the shader per word.
- **Tables**: `raw_layout` places mask at `size.next_multiple_of(16)` and the
  x/y/z tables contiguously after; the shader's table indices
  (`x%bw`, `bw + y%bh`, `bw+bh+inner`) match `pattern_tables()` order and
  lengths (`spread()` gives ≥ bw/bh/slab entries; z-table is `[0]` for thin
  modes, `slab = 1` ✓). All SRV loads are 4-byte aligned and inside
  `raw.bytes`; the one over-read of a partial final word is masked away and
  stays inside the staging buffer (mask/tables region follows).
- **`record()` barriers**: `COMMON → UAV → COMMON` on `linear` is sound —
  buffers decay to COMMON at `ExecuteCommandLists` boundaries, the upload-heap
  staging read as SRV is legal in GENERIC_READ, and the copy in the title's
  list promotes COMMON → COPY_SOURCE implicitly.
- **Submission race** (`Gpu::recorded`, texture.rs): swap-based once-per-
  submission dedupe is correct even with interleaved submissions (duplicate
  detile is idempotent; a missed one cannot happen). Submission IDs start at 1
  (`STARTED.fetch_add(1) + 1`), so the `AtomicU64::new(0)` sentinel never
  collides with a real submission.
- **Pool lifetime / UAF**: `Gpu::linear` returns to `SPARE_LINEAR` in
  `Staging::drop`; `Arc<Staging>` is held by every list that names it
  (`deferred.detiles`, `PreludeUpload`) and cleared at list reset, which the
  codebase does only after the fence retires the list. Pool take/return is
  exact-key (power-of-two `size`), totals can't underflow, no double-take.
- **Fallbacks**: XOR swizzles and un-addressable layouts are refused before
  `jobs()`; `jobs() == None`, `detiler() == None`, and
  `linear_buffer() == None` each land in the CPU detile path with a stat
  (`STATS[5]`). `raw_layout`/`jobs` refuse > u32 offsets.

**Reported, not fixed (caller-side files, outside ownership):**

- `texture.rs` (staging creation, ~line 3075) documents the GPU-path staging
  as *"all zeros: the texture reads as zeros until its first detiling"*, but
  `host::upload_buffer` may return a **cut from a pooled block**
  (`pool::cpu_buffer`) whose contents are a previous texture's. The tables and
  mask are rewritten at creation and the first detile overwrites the tiled
  region, so the exposure is the window before the first detile (and short
  `tiled` reads, below). Zeroing the tiled region on creation for the GPU path
  would make the comment true. Owner: texture.rs/host.rs.
- `Staging::detile` copies `min(layout.size, tiled.len())` bytes on the GPU
  path where the CPU path would return `Error::TooSmall` from `Layout::walk`;
  a short read leaves the tail stale instead of erroring. Edge case.

### compilemem.rs (learning admission gate for driver compiles)

Audited against the mission's specific suspects:

- **Division by zero on empty sets: none exists.** The only division is
  `peak.saturating_sub(start) / r.overlap.max(1)` (guarded; `overlap ≥ 1` by
  construction). Empty estimator (`samples == 0`), empty `running`, empty
  `biggest` all take defined paths.
- **Overflow/underflow: none.** `admit` uses `saturating_mul`, `finish`
  `saturating_sub`, `memguard::decide` `saturating_sub` on both floors, and
  the f64→u64 casts saturate. `waited_ms`, counters are u64 adds of wall
  times.
- **Out-of-sample behavior** (the "expected to take 256 MB ... learned from 86:
  mean 54 MB" line): 256 MB is the `LEAST` clamp of
  `max(mean*1.5, peak*0.5)` — i.e. the learner is already **over**-reserving
  relative to the measured mean (safe direction). Pre-trust it reserves
  `FIRST_GUESS` 1 GB or the biggest seen (ceiling `MOST` = 6 GB).
- **Admission invariants** match the doc and all module tests: one compile
  always runs (`Throttle → Allow` with none running), hard `Commit` with none
  running defers immediately (never blocks a draw thread), non-workers give up
  after 1 s and are retried by `pipeline::make` after `RETRY_AFTER_MS`, the
  `upload_refused` half-second window blocks a second compile, and every
  deferral is told to its maker through `memguard::take_deferred` on the same
  thread — the E_OUTOFMEMORY (0x8007000E) surface is a retryable `Err`, never
  a title-ending failure.
- **Permit/fence bookkeeping**: ids unique; `Drop` always measures and wakes
  waiters (including on panic inside `create()`); the sampler thread's
  `call_once` re-entry is a brief block, not a deadlock; `line()` releases the
  mutex before tracing.

**Analyzed weaknesses (NOT changed — pinned by the module's tests or policy):**

1. **Trust cliff**: at the 4th measured sample the expectation can drop 4× in
   one step (1 GB → 256 MB), quadrupling admitted concurrency at once. Pinned
   by `the_first_guess_is_one_gb_until_four_are_measured`.
2. **Decayed-peak under-reservation**: the peak falls 5 %/sample, so after a
   quiet stretch a sudden multi-GB program is admitted at ≥ 256 MB each while
   N workers run; the commit floor is the backstop. A non-decaying max or tail
   quantile would change pinned policy.
3. **Staggered-overlap attribution**: `finish` divides peak growth by the *max*
   concurrency during the compile, under-measuring compiles that only briefly
   overlapped another (bias low → over-admission). Pinned by
   `a_finished_compile_is_measured_by_its_peak_shared_among_the_overlapping`.
4. **One-compile slack**: `admit` subtracts `running × expected` only for the
   compiles already running, so the floor may be undercut by up to one expected
   compile after admission — exactly what `the_cost_of_the_running_ones_...`
   codifies ("the eighth sees seven running").
5. Cosmetic: `deferred` counts compiles put off even when they never waited,
   while the log says "put off after waiting".

### fetchmem.rs (fetch/readback buffers that give way instead of ending the run)

- `sizes()`: steps are monotonically non-increasing (dedup correct), every
  step is ≥ `total` (a step-down never truncates a fetch), floor 64 KiB.
  `next_multiple_of` overflow only at absurd totals (piece sums bound by the
  title's address space).
- `buffer()`: tries in order, retries the least once after `pause()`, returns
  `None` only when every size failed — the caller (`host.rs` relay / card
  back) then skips the fetch loudly (`skipped()`), and `resize_fetch`
  self-heals by retrying growth next time. With `VICTORY_FETCH_STEPDOWN=0`
  the callers take their fatal path (`fetchmem::on()` gate) exactly as
  documented.
- `skipped()`: power-of-two log dedup and byte accounting correct.
- Caller reuse is fence-safe by contract (host.rs: the previous fetch and its
  CPU readers finished on the relay thread before reuse).
- Perf: one small `Vec` per resize; nothing worth changing.

## Perf scan (all three)

- `gpudetile.rs`: the per-texture CPU cost is already one memcpy + one mask
  store (the module's reason for existing). The dispatch loop is one
  `SetComputeRoot32BitConstants` + `Dispatch` per subresource; batching
  subresources into a job table in the SRV would be a redesign, not a win
  worth the risk. Considered and rejected: skipping dispatches for masked
  mips — the pooled linear buffer's rows must be zero-filled by the shader or
  they hold a previous texture's bytes, so skipping is unsafe.
- `compilemem.rs`: 4 `K32GetProcessMemoryInfo` calls/sec from the sampler and
  one syscall per compile attempt; the micro-opt of skipping the sampler's
  idle call is below measurement and adds lock churn. Rejected.
- `fetchmem.rs`: allocation-free on the steady path (only on resize).

## Checks

- `cargo check -p victory-gpu`: **OK** (retried until the tree converged;
  intermediate attempts failed only inside other owners' in-flight edits —
  `victory-shader/structure.rs` E0571/E0382, `list/thin.rs`, `streamline.rs`,
  `list.rs` — untouched by this work; no check run ever flagged
  `gpudetile.rs`, `compilemem.rs` or `fetchmem.rs`).
- `cargo test -p victory-gpu`: **920 passed, 3 failed, 60 ignored**
  (pre-change baseline of the same suite: 912 passed, 3 failed, 60 ignored;
  the +8 are tests other owners added meanwhile). The 3 failures are
  pre-existing and in other owners' files, moving between runs as those files
  are edited concurrently; not touched by this work:
  - `host::menu::tests::a_change_is_saved_at_once_however_the_game_was_started`
  - `host::menu::tests::gray_shadow_lift_is_live_and_saved_as_a_percentage`
  - `watch::rangelock::tests::a_writer_waits_for_readers_that_meet_it_and_not_for_others`
- My modules' tests all pass (in both baseline and final runs):
  `gpudetile::tests::the_card_detiles_as_the_cpu_does` (byte-for-byte GPU vs
  CPU on WARP across 19 texture cases + on-demand masks),
  `fetchmem` 4 tests, `compilemem` 7 tests.
