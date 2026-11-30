# 29.02 texture upload / detile / staging hunt — texture.rs, texture/, tiles.rs, texback.rs

Source: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Owned: `crates\victory-gpu\src\texture.rs`, `src\texture\ahead.rs`, `src\tiles.rs`, `src\texback.rs`
(`gpudetile.rs`, `resource.rs`, `draw.rs`, `host.rs`, `victory-formats` read-only.)

---

## 1. KNOWN SUSPECTS — verification

### (1) Whole-texture detile per change vs gpudetile
- Verified: the CPU path (`Staging::detile`) still detiles **the whole texture every change**
  (documented `shortcut` in the module header). The GPU path exists and is wired:
  `staging()` builds `Gpu{linear, jobs}` when `first == 0 && level0 == 0`, `gpudetile::on()`
  (`VICTORY_GPU_DETILE`), the detiler made, `jobs()` and `linear_buffer()` succeed. Its
  staging buffer then holds the title bytes as they lie (`write_tables`/`write_mask`), the
  prelude dispatches `record_detile` once per submission, and the copies read the device-local
  `linear` buffer.
- Even the GPU path pays a full CPU `copy_nonoverlapping` of `layout.size` into the staging
  mapping per change (`gpudetile::STATS[2]` counts it), so "copy whole per change" survives.
- **BUG found + fixed here**: the GPU shader's `DetileParams::address` folds the *pattern
  tables*, which are **empty for XOR modes** — only `Layout::walk_xor` folds those. `jobs()`
  does **not** reject XOR layouts (`detile_params` returns `Some` for them once
  `configure_xor` ran) and would have produced dispatches scattering texels at wrong
  addresses. Previously saved only by texture.rs refusing XOR outright; now gated
  explicitly (`!layout.desc.swizzle.xor()` in the gpu condition).
- Non-XOR modes: `tiles.rs`/`texback.rs` reviewed for footprints overflow and mip/subresource
  math; `land()`'s `(mip, slice) = (i % mips, i / mips)` and `record_upload`'s
  `SubresourceIndex: first - level0 + i` are consistent with `GetCopyableFootprints` order.

### (2) Per-frame whole-texture digest as the "textures X ms" cost
- Verified as the dominant cost for **view-memory (guarded) textures**: `refresh_timed`
  digests the whole texture in place (`digest(tiled)`) on its turn. It is already throttled:
  `HASH_EVERY = 8` spread by `turn_phase`, `HOT_FRAMES = 64` at every check from first check
  and after a blind change (this is the flicker fix, run 1441), `partial_due` = every 30th
  frame for partly mapped. Write-watched textures pay **no** digest (the watch says
  changed; the buffer is copied and detiled directly).
- Hashing "only changed parts" was **not** done: nothing in the guard/watch API identifies
  which bytes changed for view memory (writes through other views are exactly what the full
  hash catches), and sampling would reintroduce the boot-logo/loading flicker this machinery
  exists to fix. Left as a recommendation only.
- Small gap noted (no bug, missed win): the write-watched path never updates `Last::hash`,
  so `note_held` records no hash and `unchanged()` can never skip byte-equal re-uploads for
  watched textures (the 398/787 savings only land for hash-tracked, view-memory textures).
  Setting `last.hash` there would cost a digest per changed texture to enable the skip;
  measured tradeoff needed before doing it.

### (3) Staging buffers: REST reuse, allocation churn
- `let_go_staging` sweep is correct: keeps any staging an `Arc` besides the table still holds
  (a list recorded an upload/check) or used within `ram_idle_ms`/4 frames; `STAGED`/`LET_GO`
  counters match `Drop`. `forget`/`unstage` remove cleanly; no leak found.
- Allocation churn is mitigated by `crate::pool::staging` block pieces (returned via
  `StagingPiece` in Drop) and `SPARE_LINEAR` for the GPU-path device buffers (bounded
  256 MiB). Remaining churn is per-texture `host.upload_buffer` when no piece fits —
  host.rs-side pooling, out of scope.
- `linear_buffer` rounds to the next power of two (a 33 MiB texture takes a 64 MiB buffer);
  cosmetic waste, left alone.

### (4) texback "could not be tiled e=Unsupported" / XOR modes 24/27
- **Verified: .29.02 DID add the XOR fold** — `victory-formats::texture` has `XOR_PATTERNS`
  (Series S/X), `configure_xor`, `walk_xor`, `xor_address`, and tests
  (`xor_modes_tile_where_offset_points`). `resource::title_texture` (used by texback) calls
  `configure_xor` when the texture's memory starts on a block boundary; `land()` then tiles
  XOR textures (e.g. the ocean's `SW_64KB_R_X` height map) correctly.
- Remaining `e=Unsupported` sources (not fixable in owned files):
  - memory not block-aligned: `configure_xor` is deliberately skipped (the fold would use
    wrong base-address bits) → `tile` returns `Unsupported` → the landing is skipped whole
    (stale CPU texels). Formats-level feature needed: fold the base address's low bits.
  - `SW_4KB_R_X` (mode 23): GFX10 has no pattern (`xor_family` returns None).
- **BUG found + fixed here (the real stale-guard)**: `texture.rs::staging()` refused **every**
  XOR mode (`Swizzle::xor()` = mode >= 16, i.e. 17/18/21–27) with "texture contents in an
  XOR mode not uploaded", predating the fold: any title-written XOR-mode texture sampled
  through a table never received texels at all (black / whatever the pool block held).
  Now: `configure_xor` when memory is block-aligned, upload via `walk_xor`; refuse only when
  still not addressable (unaligned start, mode 23) — same policy as `title_texture`.
  Note `layout_swizzle` maps layout-0 depth/stencil to `SW_64KB_Z_X` (24) and render
  targets to `SW_64KB_R_X` (27), so XOR modes are common, not exotic.

### (5) 30–236 "uploaded again" blind re-uploads
- The re-upload decision lives in `draw.rs`/`descriptor\host.rs` (not owned). Owned side
  reviewed: `claim_upload` (test-covered ring semantics), the `uploaded`/`dirty` defer_host
  ordering, `unchanged()` (its `holds` vs `bytes_from(from)` level/byte math is consistent;
  `read_there` zeroes unread tails so digests can't see stale scratch bytes). Only gap is
  the `Last::hash` note under (2).

### (6) Recheck machinery (RECHECK_FRAMES 4/12/40/120/400, 3×16 KiB fingerprints)
- Lives in `draw.rs` (not owned). `texture::fingerprint` itself verified: thread-local
  3×16 KiB buffer zero-filled before each kernel copy, middle window page-aligned,
  `len > 3*WINDOW` bounds hold, result forced non-zero (`| 1`). No overflow, no OOB.

---

## 2. FIXES MADE (all in owned files)

| # | File | Fix | Confidence |
|---|------|-----|-----------|
| 1 | `texture.rs` `staging()` | BUGFIX: XOR-mode textures are uploaded now when their title memory starts on a block boundary (`Layout::configure_xor` + `walk_xor`); only truly unaddressable ones (unaligned start, `SW_4KB_R_X`) stay refused. Was: every mode ≥ 16 refused → zero/stale host copies. | high |
| 2 | `texture.rs` `staging()` | BUGFIX: GPU-detile path is never taken for XOR layouts — `gpudetile::jobs`/`DetileParams` cannot fold the XOR (empty pattern tables) and would silently mis-detile once fix #1 let XOR layouts through. | high |
| 3 | `texture.rs` `staging()` | BUGFIX: `mips - 1` underflow when a host copy reports `MipLevels == 0` (full-chain request): panic in debug, ~2^32-entry footprints vec in release. Now `MipLevels.max(1)`. | medium (defensive; GetDesc likely resolves 0) |
| 4 | `texback.rs` `footprints_of` | BUGFIX: footprint cache key lacked `Dimension` and `SampleDesc.Count`; a 3D texture and a same-shaped 2D array (or an MSAA one) shared one entry → wrong subresource indices in the readback copies and wrong `(mip, slice)` in `land()`. | high (latent today only because `texture_kind` gates on 2D/1-sample, but one line from breaking) |

## 3. PANIC / OVERFLOW / OFF-BY-ONE SWEEP (owned files)
- `digest`, `fingerprint`, `readable`, `mapped_bytes`, `committed*`, `wholly_unmapped`,
  `held_levels`, `part()`, `upload_key`, `alias`, `zeros`, `card_writes`, `fill_plane`,
  `movie_plane` (its `.expect` is guarded by `first.is_some()`), `tiles::take/give_back/
  give_locked/without_locked/show_from`, `texback::land` diff-range math: checked, sound
  (bounds and `u32` bit ranges hold; `readable(len - 1)` only behind `len > 0` guards).
- `tiles::take`'s mid-way `?` cannot leak runs: the free-run sum ≥ count invariant holds
  while draining.

## 4. TESTS / BUILD
- `cargo check -p victory-gpu`: **clean** (only pre-existing dead-code/unused warnings in
  other agents' files).
- `cargo test -p victory-gpu -p victory-formats` (with `--no-fail-fast`):
  - **victory-formats**: 80 passed / **3 failed** / 7 ignored. Failures:
    `bcpack::tests::oracle_parity_{all_bc7_modes_rotations_subsets, errors_and_noise,
    all_formats_and_strip_boundaries}` — pre-existing, `bcpack.rs` untouched by me.
  - **victory-gpu (lib)**: 913–915 passed / 1–3 failed / 60 ignored, run-dependent:
    `shader_cache::tests::every_switch_of_the_translator_is_in_the_key` (failing every run),
    `host::card_steps::tests::places_written_after_sending_are_learned` and
    `pipeline::host::tests::shared_root_signatures_load_from_library_and_execute_across_pso_switches`
    (flaky). **None in owned files**; all in concurrently edited areas.
  - **Owned modules** (`texture`, `texture::ahead`, `tiles`, `texback`):
    **73 passed / 0 failed / 8 ignored** (the 8 are `--ignored` measurements).
  - Doctests could not run on the last pass: another agent's in-progress edit breaks
    `crates\victory-shader\src\structure.rs:345` (E0571 `break false` in a `for` loop);
    not fixed per ownership. Earlier passes (before that break) ran everything above.

## 5. PERF WINS — considered
- Done: none beyond the correctness fixes (fix #1 also removes a whole class of
  never-uploaded textures, which was pure waste when they were fetched by the pass).
- Rejected as too risky for this pass: sampling the change-digest ("hash only changed
  parts") — would reintroduce the ring-of-three video flicker (run 1441) the hot/turn
  machinery exists to fix.
- Worth measuring later:
  1. Set `Last::hash` on the write-watched path (one digest per changed texture) to unlock
     `unchanged()` byte-equal upload skipping for watched textures (see (2)).
  2. Partial re-detile of only the written mips (needs per-mip change info the write-watch
     API does not currently return; the staging buffer keeps unchanged mips valid).
  3. `linear_buffer` exact sizing instead of `next_power_of_two` for the 33–64 MiB band.
  4. `texback::land` `same()` allocates a full `to_vec()` per landing (off by default;
     fine).
