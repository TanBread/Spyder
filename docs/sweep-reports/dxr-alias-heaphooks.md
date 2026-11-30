# victory-gpu: dxr.rs / alias_rt.rs / heap_hooks.rs — bug & performance report

Source root: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Scope (exclusive ownership): `crates\victory-gpu\src\dxr.rs`, `alias_rt.rs`, `heap_hooks.rs`.
Read first: `docs\fork-ray-tracing.md`, `docs\bug-journal.md`. Contracts cross-checked
against `shadow.rs::put_changed`, `host.rs::write_mapped`, `descriptor.rs` heap sync,
`inplace.rs` (beside views, `aliased_section_pages`), `watch.rs` (guards/`writing`/`landing`),
`resource.rs` (`HostTexture`), `apps\victory\src\run.rs` (dxr hook wiring).

Verification: `cargo check -p victory-gpu` **exit 0** (17–19 warnings, none in the three
files). `cargo test -p victory-gpu --lib`: **923 passed, 0 failed, 60 ignored**. The three
modules' own tests: **18/18** (dxr 7, alias_rt 6, heap_hooks 5).

---

## Fixes applied

### 1. BUGFIX dxr.rs:191 — `Geometry::Boxes.count` read 4 bytes of struct padding (high)

`D3D12_RAYTRACING_GEOMETRY_AABBS_DESC.AABBCount` is a 4-byte `UINT` at offset 8; bytes
12–15 are union padding. `Geometry::parse` read a **qword** there, so whatever garbage sat
in the padding became part of `Inputs::key`'s hash. Two parses of the same *logical*
inputs (prebuild-time record vs. batched-time lookup) with different padding produced
different keys → no "told" match → `max_size` fell through to "asked again" or `None` →
no answer in the slot → exactly the neighbour-overwrite race this module exists to fix
(`memory.rs:844-851` class). Now `u64::from(dword(bytes, 8))` (count only).

### 2. BUGFIX dxr.rs:382 — `keep_answers` could restore stale bytes over a fresh answer (high)

`keep_answers` (called from `shadow.rs::put_changed`) preserved the slot's bytes from
`title` — the snapshot of title memory taken when the writeback *read* it. If
`put_answer` landed between that read and the write (the title thread calls `batched`
concurrently with the submit thread's writeback), the writeback put the snapshot's old
garbage back over our answer, and the title read another structure's size one or two
frames later — the exact race described in `fork-ray-tracing.md` ("our submissions land
up to two frames late... the title read what the slot held before").

Fix: `SLOTS` is now `Mutex<BTreeMap<u64, u64>>` (slot → the answer we wrote),
`put_answer` records the value, and `keep_answers` keeps **the recorded answer** (falling
back to `title`'s bytes for a slot held but not yet answered, as before). This is
independent of snapshot timing. Both existing tests pass unchanged (their `title` bytes
already equal the recorded answers).

### 3. PERF dxr.rs:401 — `put_answer` wrote through the kernel with guards shut (medium)

`host::write_mapped` documents its precondition: *"the caller opened its guards:
`crate::watch::writing`"* (the kernel write does not fault into the watch's handler).
`put_answer` was the only caller that skipped it (`put_changed` complies via `landing`).
On a guarded block the write failed, fell into the 64 KiB/4 KiB piece loops, opened
guards and retried — once per compacted-size slot per batched call. Now `writing(slot, 8)`
precedes the write. (End state was already correct; this removes the failed syscall +
fallback per slot and the reliance on the safecopy fault path.)

### 4. BUGFIX alias_rt.rs:412,509 — overflow (pitch-padding) tiles leaked without bound (high)

`take_overflow_tiles` bumped a process-wide pool cursor per texture and nothing ever gave
tiles back: `section_gone` released only the 16 MiB chunk heaps. Every transient RT with
PC-vs-console pitch padding (≤ 32 tiles each) permanently grew a 4 MiB-heap pool — a
monotonic VRAM leak over level/texture churn (mission's "leaks of RT arenas"). Fixes:

- Overflow pools are now **per section** (`State.overflow: HashMap<section, OverflowPool>`)
  and released at `section_gone` exactly like the chunk heaps (keeps the design's
  no-tile-reuse invariant: freed tiles are destroyed, never re-handed to another texture).
- A live budget `MAX_OVERFLOW_LIVE = 4096` tiles (256 MiB) bounds what can pile up from
  textures that die inside a long-lived section (there is no per-texture drop hook into
  alias_rt — `HostTexture::Drop` lives in `resource.rs`, outside my scope). Past the
  budget, `take_overflow_tiles` returns `None` and `try_create` falls back cleanly to a
  committed resource (its documented fallback), with a one-time warning.
- `ST_PHYSICAL` is decremented for the section's overflow heaps at `section_gone`.

### 5. BUGFIX heap_hooks.rs:244,359,375 — heap-generation swap could write out of bounds / poison deltas (bounds: high, likelihood: low)

The hooked heap can go (`let_go`) and another be adopted in its place while a title
thread is inside a hooked `memcpy`/`note`/`way`. The tables are intentionally leaked, but
a *new* generation could allocate **smaller** tables while a stale computation used the
old generation's bounds → `slots.add(slot)` / `marks.add(block*LINE)` out of bounds (heap
corruption), and a stale `way()` delta of the old view could be recorded into the new
heap's table (later used by `ours()` as `at + delta` → wild write). Fixes:

- `KEPT: Mutex<(count, blocks)>` — `adopt_now` allocates every table at least as large as
  any generation before (initialisation and `Tables` still use the real count/blocks, so
  `take` semantics are unchanged). Stale writes stay inside the tables; a stale note is at
  worst one extra slot read.
- `way()` re-checks `heap() == (base, len)` before recording the delta.
- `ours()` bounds-checks `at` against the freshly read `(base, len)` and falls back to the
  title's address instead of indexing by a fabricated block.

---

## Found, not fixed (out of scope or design-encoded) — for the owners

1. **alias_rt `record_touch`: read-A-then-write-A with a foreign global owner emits no
   barrier at all.** If a list first *reads* alias A and then writes A, `had_same`
   suppresses both the inline and the prelude barrier; if another alias B globally owns
   those pages, B→A gets no `D3D12_RESOURCE_BARRIER_TYPE_ALIASING`. The module's stated
   rule ("read-only uses never emit an aliasing barrier", because a barrier before a read
   discards contents/metadata) makes the correct fix an *inline* barrier at the write,
   which needs owner knowledge at record time (`record_touch` is owner-blind by
   construction and generic over `T` in its tests). Left as-is; may matter when
   `VICTORY_ALIAS_TARGETS=1` is turned on. Medium likelihood, hardware-cache-flush-class
   hazard.
2. **dxr held slots protect their address until re-asked as another kind.** If the title
   ever frees/reuses the small slot buffer (the code assumes a long-lived ring),
   `keep_answers` would preserve stale answers over legitimate writes at those addresses
   (up to `SLOTS_MOST` = 65 536). No free signal exists in the hook surface. Low
   likelihood; worth a periodic span reset if the buffer is ever recreated.
3. **heap_hooks stub-side window.** The store stubs (in `victory_loader`, not mine) pair
   `CELLS` pointers with the mirror's base/len without a single atomic snapshot; the Rust
   side is now bounds-safe and `way()` re-validates, but a stub racing the exact swap
   could still write by the old delta (the stub's compare-before-save narrows this to a
   few instructions). Fully closing it needs a loader-side generation handshake.
4. **`OwnerTable`/`resolve_prelude` assume submission order == queue execution order**
   across concurrently recorded lists (it is updated at prelude-build time). Fine for the
   current single submission thread; would need care if submission is ever parallelised.
5. **`Inputs::key` is a `DefaultHasher` u64** — a hash collision would answer one shape's
   size for another. Astronomically unlikely; a 128-bit key would remove the class.
6. **`Geometry::Boxes.count` type** is kept `u64` with the value zero-extended from the
   4-byte `UINT`; if a future Xbox desc variant really carries a 64-bit count, revisit.

## Checked and cleared (suspects that turned out correct)

- **Packed-mip placement for arrayed textures** (`alias_rt::try_create`'s `cursor`): the
  heuristic equals the documented layout — per `D3D12_PACKED_MIP_INFO`, each array
  slice's tiles form a contiguous `total/slices` range with its packed tail at
  `StartTileIndexInOverallResource` past the slice start, i.e. right after the slice's
  standard mips, which is what `cursor` computes (and `slices == 1` uses the
  authoritative value). Not a bug.
- **`dxr` hook wiring** is live: `apps\victory\src\run.rs:1072` binds
  `victory_hle::dxr::hook` for `XboxBvhBuilder.dll` imports; the builder-off path binds
  the real methods untouched (fallback correct).
- `Told::put` eviction bookkeeping, `insert_range`/`coalesce_runs` invariants,
  `OwnerTable` bounds, `keep_answers` slicing arithmetic, `heap_hooks::take` run-building
  and `note` bound arithmetic — all hand-traced against their tests and correct.
- `heap()`/`beside_page` semantics confirmed shared-physical-pages (whole second mapping
  of the section), so `heap_hooks::copy`'s compare-at-title-address is sound.

## Performance notes (beyond fix 3)

- `answer_sizes` costs ~3 `texture::committed` probes (each `QueryWorkingSetEx` +
  `materialize`) per batched element — hundreds of syscalls per batched call. At the
  builder's ~40 ms/frame budget this is noise; batching the slot checks is a candidate if
  `VICTORY_BVH_SIZE_ANSWER` ever shows up in a profile.
- `alias_rt::insert_range` rebuilds the touched-span Vec per touch: O(n²) per list in the
  span count, but n is the number of aliased transitions per list (dozens) — fine.
- `keep_answers` fast path is two relaxed atomic loads when no slot is in range — no cost
  on the writeback hot path.

## Notes on the run

- `cargo check -p victory-gpu` initially showed 6 errors in `Binds`/`streamline::Noted`
  (another worker's in-flight edits to files outside my scope); they were gone on the next
  run and the final check is exit 0. None of the errors were in my files.
- Full-suite runs raced other workers for the build lock (retried); one parallel-run flake
  was observed in `host::uav_pool::tests::host_list_uav_pool_lifecycle_retire_trim_and_info_queue`
  (fails in a full run, passes in isolation and on re-run; not my file and not touched by
  these changes). Final suite: 923 passed / 0 failed / 60 ignored.
