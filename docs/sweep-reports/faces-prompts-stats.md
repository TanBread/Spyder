# faces / prompts / stats — bug & perf hunt (2902)

Source root: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Owned files: `crates\victory-gpu\src\facewatch.rs`, `crates\victory-game\src\prompts.rs`,
`crates\victory-game\src\prompts\{font.rs,hook.rs}`, `crates\victory-gpu\src\barstat.rs`,
`crates\victory-gpu\src\cardmeter.rs`.

Intent sources read: `docs\bug-journal.md` 16:50–18:20 (facial deformation & wrapped meshes,
`d16` + table strides, `SLOT_TABLE_STRIDES = 252`, typed integer lowering restricted to
`buffer_*_format_d16_*`); `PLAY_FACES_FIX.cmd` (→ `scripts\play-gta6-framegen.ps1 -FaceMeshFix`,
hash `02384a60fda6f2d0` = `CS_DefragHeap_ComputeRelocations`, "facial mesh relocation").

Note on scope: the mesh-relocation address/stride math itself lives in `draw.rs`,
`descriptor\host.rs`, `victory-shader` (not owned). Within the owned files the relocation's
footprint is `facewatch.rs`, which watches the face programs' buffers; its callers in
`shadow.rs` were checked to pin the units of every value it computes (`wrote`/`asked`/`looked`
receive absolute title addresses; `landed`'s `ranges` are `(address, end)` absolute, "as
declared" — consistent with the `Written` spans). The prompts hook is a function-pointer swap
in the title's data (no code patching, no INT3 anywhere in the owned code; the byte patches are
`CodePatch` in `victory-game\src\lib.rs`, not owned).

All fixes below carry `// BUGFIX:` or `// PERF:` with confidence in the code.

## Fixed

### facewatch.rs (the face buffers' watch)

1. **`Binding` guard destroyed the thread-local writer on nested bindings** (BUGFIX, high).
   `binding()` set `FACE` (the face program whose draw is binding views) and its `Drop` cleared
   it to `""` whenever the guard was a face binding. A draw whose `bind()` nests another face
   draw's `bind()` on the same thread left the outer draw's later writes attributed to no
   shader (watch stops), and the nesting order was otherwise invisible. Now the guard stores
   the previous value and restores it on drop — identical behaviour in the flat case, correct
   in the nested one.

2. **`address + len` overflow in `wrote`/`asked`/`looked`** (BUGFIX, medium).
   Ranges arrive from title-controlled descriptor data (`Shadow::gpu_writes`, `refresh`,
   `update`). `address + len` near the top of the address space panics a debug build and wraps
   to `to < from` in a release one, corrupting the watched range and the `LOW`/`HIGH` bounds.
   All three sites now use `saturating_add` (an overflowing range clamps to the address-space
   end and then overlaps nothing — same intent, no panic).

### cardmeter.rs (the card's time by kind of list — on by default)

3. **Read-back buffer starts undefined: never-run pairs counted as up to 10 s of card time**
   (BUGFIX, high). `collect()` decides "the card has not written this pair" by comparing the
   buffer to what was read before, seeded `(0, 0)`. But a D3D12 read-back heap is *undefined*
   until resolved: a pair whose list never ran (a list reset without closing — the code itself
   says "any other has lost the timestamp it was begun with") read garbage on its first read,
   differed from the seed, and was counted with `micros`'s 10 s cap — one poisoned pair drags
   the per-frame card figure into seconds. The buffer is now zeroed once at `Map` time (before
   any query can resolve), so "unwritten" reliably reads `(0, 0)`.

4. **`micros` dropped every pair spanning a 2^32 tick wrap of the card clock**
   (BUGFIX, medium-high). `end <= begin ⇒ 0` threw away the pair; on a clock that wraps at
   2^32 ticks (~4.3 s at 1 GHz) that silently loses one list's measurement every few seconds —
   and a wrapped pair is exactly the long one worth having. Over the wrap the delta
   `end + 2^32 - begin` is now accepted *only* when it is under one wrap **and** under the
   10 s cap — a pair the card never wrote (wrong way round by more than a wrap, or a stale
   second stamp) still measures 0, and `micros(9, 5, 1_000) == 0` / `micros(5, 5, _) == 0` /
   the 10 s cap tests all keep passing. If the hardware clock is really 64-bit this adds
   nothing and changes nothing (a 2^64 wrap never happens).

5. **A pair read before its list closed or before its resolve landed was lost unmeasured**
   (BUGFIX, medium). `collect()` popped each pair exactly once, 1 s after it was *begun*. A
   list left open over a hitch (shader-compile stall on the recording thread) had no resolve
   yet at read time, and a card more than 1 s behind had not landed it either: `seen` matched,
   the pair was dropped, and precisely the long frames the meter exists for went uncounted.
   The pair is now re-looked-at 1 s later, up to twice (max 3 s), before being left out; the
   deque stays FIFO (the retry refreshes the head's clock and stops the pass), so the ring
   guard ("must not come round to pairs not read yet") still holds.

6. **`end_named` could name a pair from a stale earlier round** (BUGFIX, medium-low).
   It called `end()` (which takes and drops the `Meter` lock) and only *then* inserted the
   list's name. A `collect()` running in between counted the pair with whatever name a pair of
   an earlier round of the same ring place had left in `names` — wrong name in the "card time
   by what they bind" table. The name is now inserted first, in its own critical section,
   before the pair can be resolved or read.

7. **`begin` now clears the ring place's stale name** (BUGFIX, low, closes the rest of 6).
   A pair dropped unmeasured left its name keyed by ring index; if a later plain-ended pair
   reused the index and was read before it named itself, the stale name was attributed to it.
   Cleared at slot allocation.

### docs

- Module doc said a pair is read "a second and a half" after recording; `AFTER` is 1000 ms.
  Doc corrected to describe the retry window.

## Checked, no change (findings noted)

- **`prompts\hook.rs` `install` failure order** (left as is, careful-with-hooks policy).
  `TITLE.set(...)` runs before `image.write_pointer(slot, hook)`; if the write fails, the
  `OnceLock` cannot be unset and a retry reports `AlreadyPlaced` although nothing was
  installed. The reverse order is worse (hook live before the title functions are kept ⇒
  `movie_address`'s `TITLE.get()` guard would drop the title's movie loads on the floor), and
  the write only fails on an image that already failed validation. Noted for whoever owns the
  install call site.
- **`prompts\hook.rs` redraw race**: two loading threads may both redraw the same original;
  the second's result is discarded on re-check under the lock (no leak, no double-serve).
  Benign; cost bounded by `MOST_DRAWN`.
- **`prompts.rs`**: if two known icon numbers name the same sprite class, the first wins
  (`wanted.entry(sprite).or_insert`). Pathological movie; no title symptom known.
- **`prompts\font.rs` `contours`**: TTPOLYGONHEADER/TTPOLYCURVE sizes, 16.16 fixed point,
  QSPLINE mid-point rule and end point, record/curve bounds all verified against the GDI
  layout and the module's tests; `Edge::points()[1]` confirmed to be an edge's end
  (`victory-formats\src\gfx.rs`), so contour closing is correct. No change.
- **`barstat.rs`**: the redundancy model is conservative exactly as documented (reads and
  writes both count as hazards; unknown ⇒ needed). `settle`'s `BACK_TO_BACK = n - 1` is only
  reached with `n ≥ 1`; bucket indices 18..31 are inside `SLOTS = 32`. Every caller of
  `Track::{wait,dispatch,other_work}` gates on `barstat::on()` (draw.rs 4763/6417/6452/6831,
  list.rs 1073), so the off-by-default cost is one cached `OnceLock` read per barrier call
  and per dispatch, as documented. No change.
- **facewatch perf**: compiled only under `windows + diagnostics` and inert unless
  `VICTORY_FACE_WATCH=1`; the per-frame cost is bounded (`MOST = 512` ranges, `LOOK = 64 KiB`
  per compare, `LOW`/`HIGH` bounds reject most calls before the book lock). The detail dump
  is O(ranges × readers) but only every 300th frame. No perf change warranted.
- **cardmeter perf** (on by default): per list one lock + deque push + two `EndQuery` + one
  `ResolveQueryData`; `collect()` is O(pending ≈ lists/second) per frame; `name_of` allocates
  one short `String` per list close. Nothing hot enough to change.
- **facewatch ring of `Written`/`reads`**: `wrote` keys on `(from, to, side.id)` with a linear
  scan, capped at 512; `reads` keys on `(range index, side.id)` — bounded by 512 × live sides.
  Fine for a diagnostics path.

## Verification

- `cargo check -p victory-gpu -p victory-game`: **clean** (`Finished dev profile`, exit 0).
  During the hunt a *concurrent* subagent's in-progress edits broke shared crates in turn
  (`victory-shader` E0571/E0382, `victory-loader` a syntax error, `victory-gpu`'s
  `streamline\probe\fg.rs` E0063/E0308) — none in my files; per fix policy I did not touch
  them and retried until they settled. One warning my edits introduced (redundant inner
  `unsafe` in `cardmeter::make`) was fixed.
- `cargo test -p victory-game`: **43 passed, 0 failed** (prompts, prompts\font, prompts\hook,
  sgd5, lib tests).
- `cargo test -p victory-gpu`: **923 passed, 0 failed, 60 ignored** (983 running; includes
  `cardmeter`'s tests — `name_of`, `micros`, and the new `micros` 2^32-wrap test — and
  `barstat`'s redundancy test) and the 0 doc-tests.
- `cargo test -p victory-game`: **43 passed, 0 failed** (includes `prompts`, `prompts\font`,
  `prompts\hook`).

Final status: check clean, both suites green, nothing outstanding in the owned files.
