# emit/lower.rs + emit/lower/ — DXIL lowering audit (29.02)

Scope: `crates\victory-shader\src\emit\lower.rs` (625 KB) and `crates\victory-shader\src\emit\lower\`
(analysis.rs, pair.rs, minmax.rs, round16.rs, memory.rs, amd.rs, tests.rs). Bug hunt + perf hunt in
console-RDNA2 → PC-DXIL lowering. Baseline test run (pre-change tree, release): **462 passed, 0
failed, 9 ignored**, including the on-hardware wave64 tests (this machine has an SM 6.6 device).

---

## 1. Changes made

### BUGFIX: `Lower::half_meet_at` — bounded meeting wait (GPU hang → clean drop), medium-high confidence

`lower.rs` (half-meet wait block). The half-meet rendezvous (`HALF_MEETS`, used only by the
triangle-clip defrag kernel's widen path) spun **unbounded** on its partner's LDS counter:

```
ready = seen >= generation
CondBr(ready, done, wait)          // no poll limit
```

A partner that never comes is a real shape: lanes cut out of a loop at `LOOP_LIMIT` leave through
`abort_block` without meeting (the pair form's own doc names this: *"A partner that never comes
(lanes cut out of a loop at `LOOP_LIMIT`) costs wrong values, not a hung card"* — and gives
`MEETING_POLLS` as the guard). `meet_pair` (pair.rs) is bounded; `half_meet_at` was not. If every
lane of one half is cut or has left while its partner reaches another meeting, the partner hangs
the GPU (TDR / device removal) — strictly worse than any wrong value.

Fix mirrors pair.rs policy exactly: the polls are bounded at `MEETING_POLLS` (4096; a partner in
the same group is at most a memory fetch behind, so the bound fires only where a partner is never
coming), and on the bound the **whole host wave leaves the program together** through the existing
`abort_block` (the decision is wave-uniform: `ready`/`more` derive from `waveReadLaneFirst`). The
group's output is missing for the frame — never stale, never hung — same contract as a pair that
runs out. When the partner arrives (the normal case) the emitted code is one extra uniform branch;
behavior unchanged.

### Cleanup (zero behavior change)

- `lower.rs`: removed stale re-export `pub(in crate::emit) use analysis::lane_regions;` (unused
  anywhere; silenced an `unused_imports` warning).
- `lower/analysis.rs`: removed unused `PAIR_MEETINGS` import (its uses moved to `lower.rs` long
  ago; the LdsOrder gating at `Lower::new` reads the thread-local directly). Both were the only
  build warnings.
- `lower.rs`: two stray Chinese doc comments (the `MEET_SITES` counter and `half_meet_at`'s header)
  rewritten in English to match the codebase.

### Perf: nothing safe to change in-file today (see §4)

Every hot loop I audited is already gated/memoized (`handles`, `strides`, `ballots`, `bools`,
`meeting`, `pair_base`, `clane`, `wave_base` are cached per site/block). The real retry-ladder cost
lives in `emit/mod.rs` (not owned); §4 gives the precise wins there.

---

## 2. Wave64 → wave32 gap ("no wave32 lowering for this wave64 program")

**What is covered (`wave64_tests.rs`, 146 KB, all passing incl. hardware):** sums/reductions bit-for-bit
across halves (f16 tree, f64), lane-mask-as-number (`s_bcnt1`, `s_ff1`, `v_mbcnt`, 64-bit masks past
lane 32), SCC-of-mask joins, divergent per-lane loops with cross-half LDS/`v_readfirstlane`/ballots
(1- and 2-block loops), `CS_SortRayTiles`-style looped LDS atomics, the builder prefix-sum programs,
the thread-ticket bijection for 2-D groups, pair-meeting loops (two console waves of 128 walking
their own heap counts), first-lane ballot before a skip (whole-group exchange), refusal cases
(mask-as-data in half-waves, shared returning atomics, unresolved dynamic WAW) and the widen
"wanted 64 lanes" retry regression.

**What still fails (22 programs at `VICTORY_HOST_WAVE=32`, `docs/findings.md`):** 198 non-program
containers + 22 wave64 programs with no wave32 lowering + 5 "descriptor read only as data". Two of
the 22 are new in .29.02: **6b82bc7d22016cb5** and **a10179ab7eda0dc3** (both compute). No capture
of either exists in this tree (checked by filename across the repo), so their exact missing shape
cannot be identified here: they cannot be implemented from this source drop. Precise status:

- The lowering asks 64 lanes when cross-lane code (`v_mbcnt`, lane reads/writes, `ds_permute`,
  mask-as-data, `lane_constant_masks`, DPP) sits where not every lane runs and no form of the retry
  ladder (folded / local waves / widen / pair-widen / early-out- and skip-less forms) can give it
  code every lane runs. The two new programs reach the end of that ladder.
- To characterise them at runtime: `VICTORY_WAVE_WHY=1` prints one line per reason
  (`v_mbcnt`, `v_readlane`, `ds_permute`, `mask as data`, `lane-constant mask`, "LDS in a group
  over 32" + the lds::Refusal reason) plus each retry's outcome. Capture those two lines per
  program and the missing lowering is named exactly.
- Implementing a new lowering (e.g. a further generalisation of `with_local_waves_any` or of the
  pair form) without those programs in hand risks silent wrong-code; per policy the clean
  Unsupported error stays.

The known error classes all have homes and tests: "irreducible control flow" is refused by
`ir::split_irreducible`/`structure` (not this module); "lane conditions do not settle/too large" is
`structure.rs:1492` + `mod.rs`'s `wide_exec` fallback; "wave-wide branches in a thread group of
several console waves" is `widen`'s NOT, resolved by the pair form (pair.rs) which is in good shape
(see §3).

---

## 3. Correctness audit — what was checked and is sound

- **Fingerprint / cache key**: every `VICTORY_*` switch read in these files is a plain string
  literal, so `build.rs`'s scanner puts all of them in `VICTORY_SHADER_SWITCHES` →
  `translation_fingerprint`. `host_max_wave`, `host_rdna`, `view_heap_limit` (the null-slot clamp),
  `raw_views`, `loop_limit`, `group_sync`, `shader_opt` and the source hash are all in the key.
  `cost.rs` has a test enforcing this for its switches. **No gap found.** (The
  `VICTORY_CODE_TABLE_AFTER`, `VICTORY_LDS_BOUNDS*`, `VICTORY_WAVE_PAIR_NOT` etc. all verified.)
- **Descriptor tracking / `heap_handle_at` clamp**: `heap_handle_at` UMin-clamps non-bounded
  indices to the null slot and sampler indices to 2047; `raw_twin`'s UMin(x, raw_views-1) | raw_views
  is correct because `set_raw_views` documents and debug-asserts a power of two. `size_view_handle`
  (amd.rs) decrements `nonuniform_handles` exactly once per the unconditional increment in
  `heap_handle_at` — no underflow. Waterfall paths (`fetched_index`, `lane_heap_index`, per-lane
  handles) are consistent; descriptor phis (`descriptor_phi`, depth-bounded) are fine.
- **`fill_phis` preds[n]/args[n] pairing**: `ir::rename` builds `phi.args` by mapping
  `block.preds` in order, and every transform (`thread_edges`, `without_early_outs`,
  `without_skips`) clears phis and re-runs `rename`; the pairing invariant cannot break, so no
  index panic or mis-join.
- **BFE**: `v_bfe` masks width to 5 bits at its call site (`m31`), `s_bfe` decodes the 7-bit width;
  the shared `bfe()` matches both (tested against RDNA2 incl. width 32/0 edges in `valu_tests`).
- **Format/normalised-load math** (`format_load`, `norm_quotient`, `exact_norm`, `d16_channels`):
  recomputed by hand — Q = a·K + ⌊a·r/d⌋ identities, round-to-nearest with sticky (no ties since
  a/d is never exact for 0<a<d), the 2^24 carry, exponent assembly, SNORM two-codes-at-−1, UNORM
  ends pinned to ±1.0 — all exact; widths 11/12 correctly routed to the integer-only form.
- **`round16` fixpoint** (`block_entries`): terminates (≤2 transitions per block) and merges
  conflicts to `Unknown` conservatively.
- **pair.rs `meet_pair`**: counter parity, `gone_before`/`gone`/`quit` marks, run-out note +
  wave-leave, exchange-buffer rotation (`met & 1`) — traced through interleavings (partner leaves
  before/during/after a meeting, both run out, odd-counter resync). Sound under its stated
  invariant (both halves meet as often; guaranteed by wave-wide branches of `widen`).
- **`minmax.rs`**: -0/+0 ordering, NaN→min-of-three for med3, `med3_clamp` excludes zeros,
  denormals, NaN bounds — exact on every host as documented.
- **Panics**: the `unreachable!()`/`unwrap()` sites are all guarded by earlier matches; `inline_f16`
  indexing is guarded by `240..=248` patterns; `dead()` is cycle-guarded; `boolean()` recursion is
  memoised per (block, Bool). No reachable panic found.

---

## 4. Perf findings (for whoever owns `emit/mod.rs`)

1. **`widen`'s retry loop re-raises IO needlessly (easy win).** `mod.rs` ~1545–1548: every loop
   iteration re-runs `io::raise(p, native)` although `p` and `native` are loop-invariant
   (`structure_wide` and `resource::track` genuinely depend on the growing `wide` set). Hoist
   `io::raise` above the loop: one full IR raise saved per widened branch iteration.
2. **The ladder's structure/resource/io rebuilds** (`emit_strict`'s two `forms` + `deep` + each
   `widen` iteration + the pair re-run + `thread_edges` re-raise at the end) are the "10–20x per
   stuck program" cost. The forms are already cached per emit; the widen loop's per-iteration
   `structure_wide` + `resource::track` could be incrementalised, but that is a large change;
   item 1 is the safe 80 %.
3. In-file (small, not worth the risk today): `lds_order` runs for every compute lowering even
   without DS instructions (its cost is proportional to DS access pieces, so only DS-heavy
   programs pay; skipping non-DS programs saves a few allocations only);
   `exchange_first` clones the `NEEDS` vec per mask-reading instruction in the pair form (small);
   `uniform_test`'s writer lookup is linear per `s_bcnt1` (mesh only).

---

## 5. Test status

- Baseline (pre-change, release): 462 passed / 0 failed / 9 ignored (862 s, hardware tests ran).
- After changes (debug, `cargo test -p victory-shader`): **462 passed / 0 failed / 9 ignored**
  (629 s). The 9 ignored are pre-existing opt-in items (GPU benchmarks, tools, known-open
  experiments). `cargo check -p victory-shader`: clean, no warnings. (Note: a concurrent agent's
  in-flight `structure.rs` edit briefly broke the crate build during this audit — unrelated to
  these files, fixed by its author.)

