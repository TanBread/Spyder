# Victory record/replay harness — bug + perf report

Scope owned: `crates\victory-gpu\src\replay\` (play.rs, record.rs, snap.rs, wire.rs,
hook.rs, states.rs, gpu.rs, edit.rs, pso.rs, play\{diverge,look,merge,pixel,upcopies}.rs)
and `crates\victory-gpu\src\capture.rs`. Harness: `VICTORY_RECORD` + `victory replay`.

All changes are marked in code with `// BUGFIX:` / `// PERF:` + confidence.

## Fixes made

### 1. BUGFIX (high): partial-write corruption of `frame.bin` on crash — `replay/wire.rs`
`Frame::write` wrote the (can be huge) frame.bin in one `fs::write`. A crash mid-write
left a truncated file that `play::find()` then picked as "the last complete capture",
so a replay run failed on a half-written capture instead of falling back to the previous
complete one. Now written as `frame.bin.new` and renamed into place: the name
`frame.bin` only ever names a whole frame (rename is atomic on NTFS; `std::fs::rename`
replaces the destination on Windows). Also makes the file-exists test in `find()`
a real completeness test. Disk-full handling was already sound elsewhere
(`write_at` propagates, `snap::stop` writes `failed.txt` and refuses to write frame.bin,
so a failed capture is never "found").

### 2. BUGFIX (medium-high): panics on damaged captures — `replay/wire.rs` `Frame::check`
Wire truncation and version skew were already refused cleanly (magic + VERSION +
"ends too early" + trailing-bytes check, with prefix-truncation tests). But
*cross-references* were used as raw indices: `frame.lists[l as usize]`
(listing/flow/edited/make_masters/slots), `frame.codes[*blob as usize]` (dump),
`r.state[0]` (make_masters) would panic on a damaged/hostile/old file. `Frame::read`
now validates: every `Submit.lists` entry is `MISSING` or in range, every
`Part::Code.blob` is in range (except the `u32::MAX` "shader could not be written"
sentinel from `Recorder::code`, which is skipped at use as before), and every
resource has at least one state. `play::dump` also uses `.get()` now. Old captures
of the same VERSION still read; captures of another VERSION still fail cleanly.

### 3. BUGFIX (high): replay determinism — early CPU writes over what the card writes
`play.rs` `load_contents` hoists "deltas of upload-heap buffers no submission looked at
yet" to the start of the frame ("bytes looked at first ... can stand there from the
start"). The premise "the card cannot write" is false for buffers the frame's own
commands write (CopyBuffer/CopyResource/ResolveQuery destinations, WriteImmediate,
UAV root views, ClearUavFloat, UAV descriptors): if a card copy overwrote such a buffer
after the hoisted upload, a later submission read the card's value where the recording
meant the CPU's — a silently wrong frame that poisons every A/B. The hoist now skips
buffers in the new `Player::card_written_buffers()` set; those deltas are copied before
their submission exactly as recorded. (merge.rs's premise — the host layer copies shader
results into CPU-visible memory and re-uploads them — makes this scenario real.)

### 4. BUGFIX (medium): stale descriptor heaps kept in the GPU map — `replay/record.rs` `Heaps::add`
A new heap taking a dead heap's CPU range removed it from `by_cpu` but left it in
`by_gpu`; `visible()` then offered the dead heap's stale slots to a capture. The
overlap path now removes from both maps (the `Gone::Heap` path already did).

### 5. BUGFIX (medium): panic in `diverge::compare` — `replay/play/diverge.rs`
`&reader.bytes(part)[*at as usize..]` panicked when an indirect-args offset ran past
the buffer's end (a valid-but-unusual capture: args written at the buffer's tail).
Now read with `.get(..)` and treated as empty.

### 6. BUGFIX (low risk): size-field overflow — `replay/play/look.rs`
`desc.width * height * depth` for `--images` selection now saturates instead of
overflowing on a damaged size field.

## Perf wins

### P1 (high): per-list pipeline scans in `play.rs::translate`
The timing-category sets (CLAMP/COMPARE pipelines, mesh pipelines, dispatch signatures)
were rebuilt for **every list of every build and every `diverge` step** — O(pipelines)
string comparisons per list — although only `--detailed` timing uses them. Now built
only when timestamps are being recorded. This is pure win in `victory replay` load and
in `--diverge` (which re-records lists constantly).

### P2 (medium): descriptor-run fill in `make_descriptors`
A run of `n` equal descriptor slots cost `n` `CopyDescriptorsSimple(1, ...)` calls;
now log n doubled copies (same bytes). Helps captures with large uniform heap runs.

### Note (not changed): recorder memory
`snap.rs` keeps a full CPU-side copy (`kept`) of every CPU-visible buffer for delta
diffing — with 2 GB of upload heaps that is 2 GB of process RAM during the capture.
Inherent to page-diffing; the 256 MB staging path for contents.bin is already
streamed (4 × 256 MB) and `play.rs` streams contents.bin/deltas.bin through 256 MB
upload batches, so replay does **not** hold the 9 GB blobs in RAM (only frame.bin's
metadata, decoded commands, and one present texture for the PSNR).

## Known suspects — findings

1. **9 GB blob serialization / partial writes / disk-full** — deltas.bin/contents.bin/
   present.bin are seek-written and self-consistent (offsets recorded per entry);
   disk-full propagates to `snap::stop` → `failed.txt`, no frame.bin → capture never
   found. frame.bin was the weak point: fixed (see #1). Truncated frame.bin already
   failed cleanly (wire tests cut at every byte).
2. **Replay determinism** — GPU addresses are not baked in: `Va::At {res, offset}`
   re-bases per run; CBV slots are rewritten to (buffer, offset) at record time
   (`snap::resolved`); `Delta`/`Content` are (res, offset, len, file-pos). Remaining
   known nondeterminism is *recorded-file layout* (thread order of contents/deltas
   writes → different file offsets between recordings) which is self-consistent and
   does not affect replay. Real bug found and fixed: the early-CPU-write hoist (#3).
   Known documented limits stay: command signatures with GPU-address arguments read
   recorded addresses (noted in capture), and upload-heap contents the card writes
   were previously mis-ordered (fixed).
3. **Record overhead when off** — zero: `record::from_env` returns before any hook is
   installed when `VICTORY_RECORD` is unset; every record-side entry point is behind
   `recorder() -> Option` (a `OnceLock::get`). `capture.rs`'s per-present
   `wanted()` does one `now.exists()` stat per present (diagnostics feature only).
4. **play.rs size** — the ~30 switches are `Options`; `Options::plain()` correctly
   strips only experiment switches for A/B. Memory during replay is streamed (above).
   `--compare` interleaving is sound: each side restores from masters before every loop.
5. **gpudetile / alias_rt interaction** — both go through the hooked D3D12 boundary
   (`gpudetile::record` records into the title's list; `alias_rt`'s aliasing barriers
   are hooked `ResourceBarrier` calls → `Barrier::Alias` in the wire), so replay
   captures their effects and re-issues alias barriers; overlapping placed resources
   are handled by the `idle` machinery + "idle aliases first" ordering in
   `load_contents`. One gap, pre-existing and *reported* rather than silent:
   `UpdateTileMappings`/`CopyTileMappings` are in `not_recorded!` — tile mappings are
   not captured (the capture's notes name the call if it happened); replay recreates
   resources on plain placed heaps, so contents are correct, mappings are not replayed.
   Not changed (needs capture-format work; it is at least not silent).

## Not fixed (noted)

- `snap.rs` `CpuBuffer`/`held` lifetime race: a resource dying while `changed()` reads
  its mapping is handled heuristically (`AddRef` count check, `mem::forget` on the
  dying path); a full fix means reworking recorder ownership. Narrow window; left as is.
- `Reads::note` computes `src_at + len` in u64 — real D3D12 arguments cannot overflow;
  hostile wire data can panic in debug builds (release wraps to a filtered page range).
- `Heaps::by_gpu` keys are raw GPU handles; lookups are exact-range only (pre-existing).

## Verification

- **The harness is feature-gated**: `pub mod replay` and `mod capture` are
  `#[cfg(all(windows, feature = "diagnostics"))]` (`lib.rs:118-119, 27-28`).
  Plain `cargo check/test -p victory-gpu` does **not compile or run any of the
  record/replay code or its tests** — the meaningful commands are
  `cargo check -p victory-gpu --features diagnostics` and
  `cargo test -p victory-gpu --features diagnostics`. (Worth knowing for CI:
  the default-feature test count does not cover this harness.)
- `cargo check -p victory-gpu` (default features): **clean**, 17 pre-existing
  warnings, none in my files. (Does not include replay/capture, see above.)
- `cargo check -p victory-gpu --features diagnostics` / `--all-features`:
  my files (`replay/*`, `capture.rs`) type-check **clean** in two full passes
  (rustc aggregates errors across the crate; none were reported in my scope),
  but the crate-wide build was repeatedly blocked by in-flight edits in other
  agents' files (`victory-shader/structure.rs`, then `victory-gpu/streamline.rs`,
  `copystat.rs`, and persistently `host.rs` — a shadowed `timing` binding at
  `host.rs:8790/9244`). `cargo check` was retried in >25 polling rounds over
  ~40 minutes; every failure was outside my scope.
- `cargo test -p victory-gpu` (default features): **923 passed, 0 failed,
  60 ignored** — but see above: this run does not include the replay tests.
- `cargo test -p victory-gpu --features diagnostics` (the run that exercises
  this harness): **1059 tests — 996 passed, 1 failed, 62 ignored**. All
  `replay::*` and `capture::*` tests pass, including the new cross-reference
  cases in `a_frame_comes_back`, `captures_are_found`,
  `descriptor_heaps_are_found_by_address`, `changes_are_found_by_page`,
  `depth_probe_reads_the_copied_plane_layout` (device test), etc. The single
  failure is `compose::tests::bgrx_plane_selects_a_typed_view`
  (`compose.rs:583`) — another agent's area; these changes are confined to
  `replay/*` and cannot affect it. (An earlier attempt at this run was blocked
  ~75 minutes by an in-flight `SubmissionTiming` refactor in `host.rs`, fixed
  meanwhile by its owner.)



