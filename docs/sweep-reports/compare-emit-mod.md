# compare-emit-mod.md — `crates\victory-shader\src\emit\mod.rs`

- **PRISTINE .02**: `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02` (4717 lines)
- **OURS**: `Desktop\VIctory-NVIDIA-2026.11.29.02` (4749 lines, net +32)
- **THEIRS .05**: `victory-source-2905\VIctory-NVIDIA-2026.11.29.05` (4750 lines, net +33)

Both diffs read completely and every hunk spot-checked against raw file contents
(a concurrent agent clobbered shared temp diff files mid-review; all findings below
were re-verified against session-scoped diffs and direct line reads — see "Method").

---

## 1. THEIR changes inventory (.05 vs pristine — 33 lines, 2 hunks, pure insertion)

Both hunks land inside the **WAVE64-RETRY ladder** (`emit_with_loop_retry`, the
`stuck && Cs && wave64 && host_max_wave()==32` block). No deletions, no edits to
existing lines.

| # | Where (pristine) | What | Bug class | Confidence |
|---|---|---|---|---|
| T1 | ~957–962, top of `if !exact {` in the `for exact in [true,false]` loop, **before** the deep-skip / wave-wide forms | New attempt: `if !crate::fold::enabled() && crate::fold::last_resort() && fold_named(c) { folded(...) }`, returning early on `Ok`. Labeled `WAVE64-RETRY folded (before wave-wide)`. | **Correctness — dropped dispatches / missing shaders.** With folding off (the default, for its card-time cost), a program no other form takes was left untranslated and its dispatches dropped; three compute programs in v2026.11.29.02, foliage flickered from an empty shader cache. Folding now runs as a last resort *before* the barrier-costing forms ("before the forms that cost group barriers … and the approximate ones"). | High |
| T2 | ~1072–1077, end of the ladder block (after the `lower::pair` section, before the LANE_MASK match at `// SCC of a mask operation…`) | Same folded attempt as absolute last resort, `WAVE64-RETRY folded (last resort)`. | Same bug class — the tail of the same fix for programs nothing else translates. | High |

Supporting facts (checked):

- `crate::fold::last_resort()` is a **new API in their `fold.rs`** (line 68): a
  `OnceLock` env read — `VICTORY_WAVE_FOLDED` unset or anything but `"0"` → true.
  Stateless and pure. `VICTORY_WAVE_FOLDED=0` opts out entirely.
- They changed the existing fold attempt (pristine ~803) **not at all**; their two
  blocks are strictly additive.
- **No cache-key work on their side.** `translation_fingerprint()` is byte-identical
  to pristine in .05 (no `view_heap_sentinel`, no key-shape change).
- **No retry-skip / perf work on their side.** Their retry-ladder work is the
  opposite kind: *adding* attempts, not removing redundant re-runs.
- Cache safety of their new policy input is implicit but adequate: `build.rs`
  scans sources for `"VICTORY_*"` string literals into `SWITCHES`, and the
  fingerprint hashes each switch name **and its runtime value**, plus
  `VICTORY_SHADER_SOURCE_HASH` over all source text. `VICTORY_WAVE_FOLDED`
  appears as a literal in their `fold.rs`, so unset / `=0` / `=1` produce
  distinct keys. No action needed.

## 2. OURS (ours vs pristine — "66 changed lines"; raw diff 242−/274+ because one
large block is *reordered* and counted as delete+insert; net +32)

| # | Where (ours) | What | Bug class | Confidence |
|---|---|---|---|---|
| O1 | 137–143 | `pub use shader::{…}` gains `VIEW_SENTINEL_GAP`, `set_view_heap_sentinel`, `view_heap_sentinel` | Support plumbing for the clamp scheme B sentinel | High |
| O2 | 475–479 | **`translation_fingerprint()` key-shape change**: appends `shader::view_heap_sentinel().to_le_bytes()` right after `view_heap_limit()`, with a comment documenting that clamp scheme B splits both ways (null sentinel for title-computed indices, heap end for host-written ones) | **Cache-key completeness** — the sentinel changes every clamp in every translation and is a runtime-set value the env-based `SWITCHES` mechanism cannot see | High |
| O3 | 794–803 | `let wide_retry = WIDE_FALLBACK.get();` + rationale comment | **PERF — retry ladder**: the wave-wide last-resort retry run differs from the run before it only in `WIDE_FALLBACK` (read solely in `wide_on`), so every attempt the flag cannot change is provably re-run for nothing | High |
| O4 | 820–822 | early `folded` attempt gated `!wide_retry && crate::fold::enabled() && …` | PERF (skip identical re-run) | High |
| O5 | 898–908 | exact-forms loop (`without early-outs` / `without skips`) wrapped in `if !wide_retry` | PERF | High |
| O6 | 988–999 | `deep_made: Option<Option<(Program, Structured, Io, Resources)>>` memoizes the "without skips, scalars followed" form (was built **twice** for programs no form takes) + its attempt gated `!wide_retry` | PERF | High |
| O7 | 1033 | `if wide_retry \|\| !local_on \|\| exact_only { continue; }` — local-wave attempts skipped in the retry | PERF | High |
| O8 | 1055 | `if local_on && !exact_only && !wide_retry` — any-mask attempts skipped | PERF | High |
| O9 | 1085–1089 | pair section reuses `deep_made` instead of rebuilding the deep form | PERF | High |
| O10 | 1110–1113, 1138 | LANE_MASK widen-retry arm gated `!wide_retry`; `if wide_retry \|\| !matches!(original, Err(Unsupported))` returns early — threading retry skipped in the retry run | PERF | High |

Correctness of the skip claim (audited): `WIDE_FALLBACK` is read only via
`wide_on`; it feeds the widen section (mode `All` vs `SafeSingleWave` /
`DriverLoop`, and `widen(..., wide_on)`), which is **kept running** in the retry.
Everything skipped is untouched by the flag and by any state the first run
mutates (`folded`/`fold_named` are pure; forms are rebuilt from `p`). The claim
holds; no behavior change expected.

## 3. Overlaps — same bug on both sides?

**No same-bug overlap.** The two sides fix *different* bugs in the *same*
function:

- THEIRS: correctness (programs left untranslated with folding off) — ours has
  **nothing** for this bug; our tree still drops those three compute programs.
- OURS: perf (the wide retry re-runs the whole ladder) + cache-key completeness —
  theirs has **nothing** for either.

The one semantic *interplay*: T1/T2 do not read `WIDE_FALLBACK`, so under our
invariant ("the run before answered for it") the wide-retry run would re-run
both folded attempts for a guaranteed-identical answer — harmless but it breaks
the letter of our PERF claim. Resolution: wrap T1/T2 in `!wide_retry` in the
merged tree (see keep-list). Their functional fix does not depend on running in
the retry pass: if the folded attempt succeeds, it succeeds in run 1 and the
wave-wide retry never happens at all.

## 4. Conflicts per hunk (fingerprint / cache-key notes)

| Theirs hunk | Overlapping ours hunks | Nature | Resolution |
|---|---|---|---|
| T1 (top of `if !exact {`) | O3–O7 restructure of the same block (comment line + `deep_made` block immediately below the insertion anchor) | **Textual conflict likely** in a naive 3-way merge; **no semantic conflict** | Re-insert T1 above `// Before anything approximate, the exact forms that cost group barriers…` (our line ~985), i.e. *before* `if deep_made.is_none()`. Add `!wide_retry` to its condition. Keep their ordering: folded must run before the barrier-costing forms in run 1. |
| T2 (end of ladder block) | nearest is O9 (pair section, ends our line 1103) | **No conflict** — lands between our 1103 `}` and 1104 `}` closing the stuck block | Insert as-is; add `!wide_retry`. |

**Cache-key / fingerprint shape:** only **OURS changes the key shape** — the
fingerprint byte stream gains `view_heap_sentinel` (u64 le bytes) after
`view_heap_limit`. This reshapes **every** cache key (full invalidation on
first run with the new binary) — intended and correct, since the sentinel
changes every clamp in every translation. THEIRS introduces no key change; its
new `last_resort()` policy is covered by the `SWITCHES` mechanism (raw
`VICTORY_WAVE_FOLDED` value) plus the source hash. After a merge the source
hash changes anyway, so cross-tree cache sharing is a non-issue; what matters
is that within the merged binary each distinct translation input maps to a
distinct key — true for both sides independently.

## 5. THEIR WINS

1. **T1 + T2 (fold-as-last-resort) — outright win, must keep.** A correctness
   bug ours does not fix (dropped compute dispatches, flickering foliage from
   an empty shader cache). Their placement is deliberate and better than the
   alternative: folded (exact where it covers the program) is attempted *before*
   the barrier-costing deep-skip/wave-wide forms and before anything
   approximate, and once more as the final fallback. `VICTORY_WAVE_FOLDED=0`
   preserves the old refusal for A/B runs.
2. **`fold::last_resort()` in `fold.rs`** — required dependency; take it with T1/T2.

Nothing else in their file beats ours: no fingerprint work, no retry-skip work.

## 6. VERDICT + merged keep-list

**VERDICT: MERGE BOTH — complementary, low friction.** One textual conflict
(T1 vs our ladder restructure), zero semantic conflicts, one shared invariant
to respect (`wide_retry` skip). Their correctness fix wins unconditionally;
our perf fix and cache-key change win unconditionally.

Merged keep-list (in application order):

1. **OURS, all of it**: O1 exports, O2 fingerprint `view_heap_sentinel` key
   (+ comment), O3–O10 `wide_retry` skip ladder + `deep_made` memoization.
2. **THEIRS T1**, transplanted to our anchor (top of `if !exact {`, above the
   "Before anything approximate" comment, ahead of `if deep_made.is_none()`),
   condition extended to `if !wide_retry && !crate::fold::enabled() && crate::fold::last_resort() && fold_named(c)`.
3. **THEIRS T2**, transplanted between our lines 1103–1104 (after the pair
   section, before the stuck block closes), same `!wide_retry` extension.
4. **THEIRS `fold.rs::last_resort()`** (outside this file — hard dependency of
   2 and 3).
5. Keep their `eprintln!("WAVE64-RETRY folded (before wave-wide)…")` /
   `(last resort)` diagnostics verbatim (they slot into the existing `why`
   logging style).

Drop nothing from either side. Do **not** take their pristine-anchored hunks
literally (T1 collides with our restructure); re-apply at the anchors above.

---

### Method note

No `git`/`python` on the box; diffs produced with a PowerShell resync differ
(`diff2.ps1`, 17 hunks ours / 2 hunks theirs) and every hunk re-verified by
direct line reads of all three files (exports block, `translation_fingerprint`,
`wide_retry` gates at 822/898/993/1033/1055/1110/1138, `deep_made` at
988–999/1085–1089, `back_edges` region 1196–1224 — an apparent duplicated push
in the raw diff was resync noise, actual code is clean). Shared temp filenames
were found clobbered by a concurrent agent mid-review (their content referenced
symbols absent from `emit/mod.rs`); all conclusions here come from the
session-scoped re-diff and direct verification, not those files.
