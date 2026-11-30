# Changed-file deep read: `crates/victory-shader/src/fold.rs` (.02 → .05)

Read-only analysis. PRISTINE .02 = `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02`,
THEIRS .05 = `victory-source-2905\VIctory-NVIDIA-2026.11.29.05`.

## The delta

Exactly 8 lines changed in fold.rs, all of them **purely additive**, inserted between the
existing `enabled()` gate (line ~55) and `enum Half` (line ~73). No other line in the
67 KB module differs (line-for-line comparison; file grows 67,360 → 67,777 bytes).

Added in .05:

```rust
/// Whether, with folding off, a program is still folded where its next form would
/// be one that costs group barriers (deep skips, wave-wide branches), an approximate
/// one, or none: yes unless `VICTORY_WAVE_FOLDED=0`.
pub fn last_resort() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WAVE_FOLDED").is_none_or(|v| v != "0"))
}
```

A third env gate alongside `enabled()` (`VICTORY_WAVE_FOLDED=1` to turn folding on):

| gate | default | meaning |
|---|---|---|
| `fold::enabled()` (.02 & .05) | **off** | fold wave64 compute programs at all (costs card time; off since the perf regression) |
| `fold::last_resort()` (.05 new) | **on** | even with folding off, fold when the next form would be barrier-costing, approximate, or nonexistent; opt out with `VICTORY_WAVE_FOLDED=0` |

## What the change does (in its full context)

The function is inert on its own; its two consumers in `emit/mod.rs` (also new in .05,
lines 964 and 1096) define the behavior:

```rust
if !crate::fold::enabled() && crate::fold::last_resort() && fold_named(c) { ... folded(c, ...) ... }
```

1. **Before the barrier/approximate forms** (first call site, in the `!exact` pass,
   ahead of "without skips" and "wave-wide branches"): upstream's own comment says
   *"foliage flickered from an empty shader cache with folding off and those forms
   taken (v2026.11.29.02)"*.
2. **At the very end of the ladder** (second call site, after the pair/wave-wide
   forms): *"a program no other form takes was left untranslated and its dispatches
   dropped (three compute programs in v2026.11.29.02, and foliage flickered from an
   empty shader cache). Those few are folded after all."*

In .02, folding was reachable only via `fold::enabled() && fold_named(c)` at line 805.
With the default (`VICTORY_WAVE_FOLDED` unset), any program no other form translated
was **left untranslated and its dispatches dropped**, and some programs that *were*
translated took approximate forms with visible corruption.

**Class:** correctness / robustness **fallback-policy bug fix** (a translation-selection
bug manifesting as dropped dispatches + visual flicker), not a perf change and not a
change to the folding rewrite itself. It deliberately trades card time (the slow-but-exact
folded form) for correctness on the small tail of programs nothing else covers, keeping
an env escape hatch (`VICTORY_WAVE_FOLDED=0`) to restore the .02 policy.
**Confidence: high** — the in-tree comments name the symptom, the affected version
(v2026.11.29.02), and the exact policy.

Note: the `enabled()` doc says the shader cache keys on the folding setting. Since
`last_resort()` changes which translation some programs get even with folding "off",
adopting it may warrant including its value in the cache key the same way — worth
checking when integrating.

## Overlap with our shader-side work

- **structure.rs stack-overflow fixes** — `structure.rs` is **byte-identical** between
  .02 and .05 (both 76,009 bytes). No overlap; orthogonal files.
- **opt.rs audited clean** — untouched by this delta. No overlap.
- **vgpr_base saturating fix (ours)** — our shader-ir agent fixed the per-instruction
  `vgpr_base` values wrapping via `*reg += by` in `Fields::move_vgprs`
  (`gfx10/fields.rs:634`, the twin-VGPR relabeling used by the fold rewrite) by making
  the arithmetic saturating. **Upstream .05 still has the wrapping version**:
  `gfx10/fields.rs` is byte-identical between the trees, `*reg += by;` unguarded at
  line 634 in both. The .05 fold.rs delta does not touch register arithmetic or
  `vgpr_bases()` at all (that code merely shifted +8 lines: 215→223, 228→236,
  1679→1687).

**Same bug fixed differently, or a different bug?** **Different bug.** Ours is an
arithmetic-overflow correctness bug *inside* the folding rewrite's register relabeling
(could corrupt folded encodings for >127-VGPR programs). Theirs is a *policy* bug in
which translation form gets selected when folding is off (dropped dispatches /
wrong-form visuals). Zero code overlap; our fix remains necessary after adopting theirs,
and theirs does not supersede any of our work.

## VERDICT: **ADOPT** (fold.rs `last_resort()` + the two `emit/mod.rs` call sites)

- Small (8 lines), additive, self-contained, default-on with an env opt-out — low risk.
- Fixes real user-visible breakage (dropped compute dispatches, foliage flicker) that
  our tree still has, since our tree descends from .02 semantics.
- Composes cleanly with our fixes (different code paths). Our saturating `vgpr_base`
  fix is complementary: with `last_resort()` folding more programs by default, the
  >127-VGPR wrapping path our fix hardens is now *more* likely to be exercised — the
  two changes reinforce each other.
- Adaptation needed: take the call sites from `emit/mod.rs` too (the function alone is
  inert), and consider extending the shader-cache key to cover `last_resort()` as it
  already covers `enabled()`.
