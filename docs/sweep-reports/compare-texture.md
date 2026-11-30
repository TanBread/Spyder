# File comparison review — `crates\victory-gpu\src\texture.rs`

**Read-only review. No source files were modified.**

| Tree | Path |
|---|---|
| PRISTINE .02 | `C:\Users\green\Desktop\New folder\victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02` |
| OURS | `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02` |
| THEIRS .05 | `C:\Users\green\Desktop\New folder\victory-source-2905\VIctory-NVIDIA-2026.11.29.05` |

File sizes: pristine 3936 lines / 178,640 B · OURS 3962 lines / 180,106 B · THEIRS 3936 lines / 178,602 B.
Method: full LCS diff (no git/python on this box; custom diff tool). Diff read in full, both directions.
Note: an agent is **actively editing OUR texture.rs** (texture-ceiling work). OUR line numbers below are a snapshot and will drift — apply everything by content, not line number.

---

## 1. THEIR changes inventory (.29.05 vs pristine — 4 changed lines, 8 with pairs)

Both hunks are inside **`Staging::refresh_timed`** (per-frame texture change detection), nowhere else in the file.

| # | Location (their file) | Change | Bug class | Confidence |
|---|---|---|---|---|
| T1 | 2158–2159 (non-guarded fast path) | `crate::watch::writes(start, end, false)` + `written.iter().all(\|&(_, w)\| w <= last.asked)` → `crate::watch::writes_since(start, end, false, last.asked)` + `!changed` | **Hot-path perf / allocation avoidance** | HIGH |
| T2 | 2190, 2193 (guarded/hash path) | Same substitution with `guarded=true` | **Hot-path perf / allocation avoidance** | HIGH |

- **Semantics are preserved by construction**: `!any(w > since)` ≡ `all(w <= since)`, including the empty-record case (both report "unchanged"). `last.asked` is still read/written under the `last` mutex, so the `since` argument is race-free. Their own doc on `writes_since`: *"Texture refreshes avoid collecting the page records."* This kills a `Vec<(usize, u64)>` allocation + full journal-range collection per texture per frame — this area of the code has documented multi-ms/frame costs (see in-file comments quoting 6,664 askings / 456 ms a frame, 229 MB / 51 ms a frame).
- **Not a correctness fix.** No observable behavior change is intended or found.
- **Hard dependency (do not cherry-pick blind):** their texture.rs calls `crate::watch::writes_since`, which exists only in **their watch.rs** (line 1407), built on a generic `writes_with<T>(…, project)` extraction of `writes` (their watch.rs 1401–1451+). Their watch.rs diverges from pristine by **484+ / 52− lines across 38 hunks** (`asked`, `owned_snapshot`, `published_after_tell`, `heap_hooks::tell_watch`, `ask_once` single-pass rewrite removing `ask_rest`, `KEPT` mirror stores, …). **Their 4 texture.rs lines do not compile against our watch.rs** (ours has `writes` at 1165 only; no `writes_since`).

## 2. OURS (vs pristine — ~37 changed lines, 3 hunks)

All three hunks are inside **`fn staging(resource, copy, first) -> Option<Arc<Staging>>`** (construction of the host-copy staging state), OUR lines ~2991–3061.

| # | Location (our file) | Change | Bug class | Confidence |
|---|---|---|---|---|
| O1 | 2991, 2999–3015 | XOR garbage-upload fix: `let Some(mut layout)`; on `layout.desc.swizzle.xor()` → if title memory is block-aligned (`(memory as usize).is_multiple_of(layout.alignment)`), call `layout.configure_xor(crate::console::current().pipes())`; then refuse via `if !layout.addressable()` (covers misaligned and `SW_4KB_R_X`) | **Correctness — garbage/black texture contents** | HIGH (self-annotated) |
| O2 | 3020–3024 | `let mips = level0 + u32::from(d.MipLevels).max(1)` | **Correctness — integer underflow** (debug panic; release `footprints` vec of ~2^32 entries when a full-chain host copy reports `MipLevels == 0`) | MEDIUM (self-annotated) |
| O3 | 3051–3061 | GPU-detile gate gains `&& !layout.desc.swizzle.xor()` (the "detile_params footgun") | **Correctness — wrong-address texel scatter on GPU path** | HIGH (self-annotated) |

O1 rationale (from the code's own annotation): .29.02's victory-formats XOR fold (`configure_xor`/`walk_xor`) covers pipe/bank XOR modes, so block-aligned XOR textures can now be uploaded instead of being refused wholesale (refusal left host copies black / showing stale pool-block data). Misaligned ones stay refused (every texel would land wrong). O3 rationale: the shader's `DetileParams::address` folds only the pattern tables, which are **empty** for XOR modes (only `walk_xor` folds those); the PC detile (`Staging::detile`) folds them correctly, so the GPU path must exclude XOR.

## 3. Overlaps

- **texture.rs: none.** OURS = `staging()` construction (pristine ~2991–3051); THEIRS = `Staging::refresh_timed` (pristine ~2158–2193). Disjoint regions, disjoint functions (construction vs. per-frame refresh), disjoint themes (upload correctness vs. change-detection perf).
- **watch.rs (cross-file): convergent work.** Both trees independently adopted the lock-free `is_kept()` mirror:
  - `ask_ahead_done`: OUR watch.rs 826–832 adds `if is_kept() { return; }` **with a PERF comment**; THEIR watch.rs 987–989 adds the **same early return, uncommented**. Duplicate fix — keep ours (comment preserved).
  - `ask_ahead`: OUR watch.rs changes `if journal().kept` → `if is_kept()` (pristine 648); THEIRS adds a top-of-function `is_kept()` early return (their 792–794) but leaves `if journal().kept` at their 812. Adjacent to the same function, ~15 lines apart: low-risk textual conflict, semantically compatible.

## 4. Conflicts per hunk (texture.rs)

| | T1 (2158–59) | T2 (2190, 2193) |
|---|---|---|
| **O1** (XOR upload, `staging()`) | ✅ none — different functions | ✅ none |
| **O2** (MipLevels.max(1), `staging()`) | ✅ none | ✅ none |
| **O3** (!xor GPU gate, `staging()`) | ✅ none | ✅ none |

Semantic interaction: none. T1/T2 only read `self.read` / `self.memory` / `last.asked`; O1–O3 only change what `staging()` puts into `Staging { layout, mips, first, footprints, rows, … }` and which textures are refused — the refresh path consumes those fields unchanged. The only practical conflict risk is **the concurrent ceiling agent's edits** moving lines in OUR file.

## 5. THEIR WINS

1. **T1+T2 (`writes_since`) is a real win worth taking** — behavior-preserving hot-path perf; per-texture-per-frame allocation and journal collection removed with short-circuit `any`. Supersedes the old `writes`-based check outright.
2. **Nothing else.** Their texture.rs is **byte-identical to pristine** apart from those 4 lines (same 3936-line count, 38 bytes shorter). No mip, staging, or upload-path improvements exist in their texture.rs (see §7).
3. *(watch.rs, out of scope but noted: `writes_with` extraction, `asked`, `would_wait`, `ask_once` single-pass rewrite — the last is a behavior change and needs its own review before porting.)*

## 6. VERDICT + merged keep-list

**VERDICT: COMPLEMENTARY. Zero textual conflicts in texture.rs. Keep both sides in full.** The only merge cost is a hard dependency: THEIR 4 lines require `writes_since` + `writes_with<T>` in watch.rs, which our tree lacks. Port shape is small and clean: our `writes` body (watch.rs 1165–1247) is **structurally identical** to their pre-refactor `writes`; extract it as `writes_with(start, end, guarded, project)`, re-express `writes` as the `Vec` projection, add `writes_since` as the `any(|(_, &w)| w > since)` projection. No other hunks from their watch.rs are required for texture.rs to build.

**Merged keep-list (apply by content):**
1. **KEEP O1** verbatim — XOR configure + `addressable()` refusal in `staging()`.
2. **KEEP O2** verbatim — `u32::from(d.MipLevels).max(1)`.
3. **KEEP O3** verbatim — `!layout.desc.swizzle.xor()` in the GPU-detile gate.
4. **KEEP T1+T2** — bundled with a watch.rs port of `writes_with` + `writes_since` (additive; does not disturb our `is_kept()` PERF hunks or the `soft_runs` re-read BUGFIX at watch.rs 2833–2839).
5. **watch.rs duplicates:** keep OUR commented `ask_ahead_done` early return (drop theirs). When their `ask_ahead` refactor is merged, keep our `is_kept()` at the kept-check on top of (or instead of) their top-of-function early return.
6. Rebase the ceiling work on top of 1–3 (it is editing the same function).

---

## 7. FLAGS FOR THE TEXTURE-CEILING WORK

**Headline: .2905's texture.rs has NO ceiling-relevant improvements.** It differs from our base only in `refresh_timed` (change detection). Mip handling, staging, and upload paths in their tree are exactly what pristine has — and what we have, plus OUR fixes below. Specifically:

**Do not clobber OUR three hunks — the ceiling will edit the same function (`staging()`):**
- Keep `let Some(mut layout)` and the `configure_xor(pipes)` call **before** `read_from` / `bytes_from` are used, and keep the `!layout.addressable()` refusal. If the ceiling rewrites `desc` (resolution/mip clamp), do it **before** `texture_layout(&desc)`, or re-derive the layout; re-validate the XOR alignment check against the new layout.
- Keep `.max(1)` on `d.MipLevels` and the `.min(mips - 1)` clamp on `first`. Everything downstream keys off `mips`: `count = (mips - first) [* DepthOrArraySize]`, `GetCopyableFootprints(&d, first - level0, count, …)`, and the `footprints`/`rows` vec sizes. A mip clamp must move `mips` and `count` together or the vecs will mismatch the host desc.
- Keep `!layout.desc.swizzle.xor()` in the GPU-detile gate. The gate also requires full chains starting at mip 0 ("*so `footprints` matches `0..mips` per slice and the upload buffer begins at GPU offset 0*") — a ceiling that produces partial chains or nonzero `first` must not fall into the GPU path (`gpudetile::jobs`) without reworking `jobs`.

**Staging cache invalidation:** `STAGING` reuses a cached `Arc<Staging>` when `s.first <= first.max(copy.base) && s.serial == copy.serial`. If the ceiling changes `first`, mip counts, or buffer sizes per texture, cached entries (footprints, rows, layout, `bytes`, `read`) go stale **unless `copy.serial` changes too** — make the ceiling part of the cache key or bump the serial.

**Upload sizing:** `upload_bytes = gpu.as_ref().map_or(total, |g| g.raw.bytes)` sizes both `crate::pool::staging` and `host.upload_buffer`; `write_tables` must stay consistent with `raw.bytes`. Ceiling-induced resizes flow through here automatically — but the GPU-path branch computes `raw`/`jobs` from `layout` + `footprints`, so a clamped desc must recompute both.

**`movie_plane()` gate (~line 2075):** matches `desc.mips == 1`, `desc.depth == 1`, `desc.samples == 1`, `swizzle == 0`, R8_UNORM at footprint `Offset == 0`, plus a "near" gate (`element_bytes == 1 && block == 1`). If the ceiling forces mips → 1 or rewrites `desc`, ordinary UI textures can be pulled into the movie-plane upload, which renews the four-present lease and the Bink idle lease and holds frame generation retired (see the in-file comment on the 2026-11-27 near-miss). Evaluate the gate on the **original** desc, or exclude ceiling-clamped textures. Its `once!` logs also print `desc.width/height` — clamped values would make them lie.

**Mip-major streaming assumption:** `mapped_bytes` (doc at ~2906) — "*its smaller mips lie at the start of its memory, and their pages are mapped first*". Partial-upload logic (`read_from`, `bytes_from`, `first`) assumes this ordering. A mip ceiling must not assume whole textures are mapped; keep clamping `first` to what is actually resident.

**XOR in any new path:** PC detile (`Staging::detile`) folds XOR via `walk_xor`; the shader's `DetileParams::address` does **not** (empty pattern tables — O3's rationale). Any new ceiling-driven copy/detile path must fold XOR itself or refuse XOR layouts.

**Refresh path is safe:** `refresh_timed` (theirs) consumes `self.read` / `self.memory` set at construction; ceiling changes to what's constructed propagate automatically, and T1/T2's `last.asked` bookkeeping is orthogonal to dimensions.
