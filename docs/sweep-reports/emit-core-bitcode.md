# Victory emit core + bitcode audit — 2902

Scope owned exclusively: `crates/victory-shader/src/emit/mod.rs`, `emit/shader.rs`,
`emit/lds.rs`, `emit/bitcode/` (opt.rs + the LLVM-3.7 writer in `emit/bitcode.rs`),
and the emit test files (read for invariants). One necessary edit outside the list:
`crates/victory-gpu/src/shader_cache.rs` (the `KEYED`/`NOT_TRANSLATION` name tables of
the failing test — see Fix 1).

## Fixes

### 1. BUGFIX (high confidence): `every_switch_of_the_translator_is_in_the_key` — 5 stale names made it fail

The failing assertion is the reverse check: *"`{name}` is not read by the translator any
 more"*. `build.rs` gathers every `"VICTORY_*"` literal in `victory-shader/src` into
`SWITCHES`; the test requires each name in `KEYED`/`ELSEWHERE`/`NOT_TRANSLATION` to
still appear there. Five names no longer appear anywhere in the translator:

- `VICTORY_SCALAR_SPLITS` (was in `KEYED`) — read **nowhere in the tree at all**
  (only its own entry in `shader_cache.rs`). Removed from `KEYED` (`[&str; 46]` → `[&str; 45]`).
- `VICTORY_ORACLE_RUNS/SEED/AVOID/OUT` (were in `NOT_TRANSLATION`) — the differential
  fuzzer (`oracle_tests.rs`) they belonged to is gone from the tree. Removed.

The other direction (a switch the translator reads that no list covers) is currently
**clean**: all 71 gathered names are classified. Removing a never-read name from `KEYED`
only merges cache entries whose translations are identical (the name cannot change
output); the key bytes change once, so existing caches miss once — safe direction.

Verified classifications while auditing (each switch that changes translation output is
in the key): `ELSEWHERE` members are all folded into `shader_cache::build()` via
`loop_limit()`, `group_sync()`, `early_depth()`, `shader_opt()`, `bvh_no_hit()` /
`bvh_miss()`, `host_settings()` (RDNA bits), `constants_raw()`. `host_settings() =
[host_max_wave, view_heap_limit, raw_views, host_rdna]` covers the host facts.
`VICTORY_REF_VS/REF_PS` are read only inside `#[test] fn stub_pipeline_is_created`
(test-only substitution), correctly NOT_TRANSLATION.

### 2. PERF (high confidence): wave64→32 retry ladder no longer re-runs the full lowering
   in the wave-wide last-resort retry (`emit/mod.rs`, `emit_strict`)

`emit_once` runs `emit_strict` up to three times: plain, then
`with_wide_fallback(|| emit_strict(..))`, then `with_last_resort(|| emit_strict(..))`.
`WIDE_FALLBACK` is read in exactly one place (`wide_on`, mod.rs ~920) — so the second
run answers *identically* to the first in every phase except the wave-wide `widen`
forms it turns on. The retry only ever runs because run 1 ended in
`Err(NO_WAVE32_LOWERING)`, and `emit_once` discards the retry's failure value
(`if wide.is_ok() { wide } else { strict }`). Therefore every *attempt* in run 2 that
cannot see the flag is provably redundant:

- `folded` (a full alternative translation), the 2 form attempts, the `deep` attempt,
  the local-waves attempts (up to 3), the any-mask attempts (up to 3), the LANE_MASK
  `widen` redo and the threading retry (~1 full lowering + 3 analysis stages each)
  are now skipped when `WIDE_FALLBACK` is set — everything except the wave-wide
  `widen` section (and the form *rewrites* its base is picked from).
- Worst case drops from ~12 full `emit_program` lowerings in the retry to 1–3;
  typical stuck-shader cost roughly halves-to-quarters (the retry runs for the
  wave-wide fallback class — the 77-of-79 scene kernels the comments name).
- The third run (`with_last_resort`) and the loop/write-only retries run with the flag
  clear and keep every phase: their thread-locals *can* change outcomes.

`// PERF:` + rationale comment at the `wide_retry` flag in `emit_strict`.

### 3. PERF (high confidence): the `deep` form (`without skips, scalars followed`) is made once

It was computed twice for a program no form takes: once in the `!exact` pass and again
in the pair-meetings section at the end (each = `ir::without_skips(p, true)` +
`structure` + `io::raise` + `resource::track`). Now stored in a `deep_made` slot and
shared. Pure recomputation elimination; both consumers take the same base preference.

## Audited, no bug found (with the evidence trail)

- **opt.rs folding (`simplify`) — silent-miscompile suspect.** Constant folding masks to
  width (`int_k`), leaves shifts ≥ width / div-by-0 / signed MIN ÷ −1 unfolded; the
  re-association rules (Add/Sub chains, shift-of-shift with the AShr saturation case,
  pow2 strength reductions) checked case-by-case — all exact. Float arithmetic is never
  folded. **FCmp predicate encoding**: the local `pred` enum (UNO=8..UNE=14) differs
  from modern LLVM's numbering but matches **LLVM 3.7's `CmpInst::Predicate` exactly**
  (verified against `llvm/include/llvm/IR/InstrTypes.h` release/3.7.x: outcome-bit
  "U L G E" encoding, ICMP 32–41 identical). The writer (bitcode.rs `record(28, ...)`
  = INST_CMP2) emits the predicate raw — correct for the DXIL wire format. The
  constant-fold rule for float compares agrees with the same bit layout. The
  `pred::ONE` avoidance note (AMD driver reads it as une) is a driver quirk, not a
  numbering bug.
- **opt.rs `merge` (REUSE/LOADS/FACTS/DSE).** REUSE keys include operands and (where
  needed) the type; `V` identity implies type (constants are interned per
  `(ty, value)`). Store→load forwarding never crosses `space == 3` (intra-wave LDS
  race) — deliberately conservative. Overwritten-store DSE on shared memory is killed
  by any barrier touching LDS (`WriteKind::Barrier` retains only `space == 0`
  pending), by block boundaries, and by any observing load. Resource reads
  (`read_mem`) are not invalidated by pointer stores, which is sound because DXIL
  pointers can never alias resource memory (no pointer-to-resource in SM6.6).
  FACTS (`learn`) propagates only and/or/xor truths and canonicalised compares with
  the opposite — correct per predicate. LICM excludes variable-rhs division and
  non-speculatable calls, only hoists pure non-trapping ops.
  *Semantics caveat (unchanged, noted):* shared-memory DSE / load-reuse is exact for
  intra-wave behavior; cross-wave LDS access without barriers is racy by HLSL rules
  and outside the rewrite contract — the passes intentionally treat it as unordered.
- **shader.rs `heap_handle_at` (view-index clamping).** Emits `UMin(index, null_slot)`
  as `dx.op.binary.i32` (opcode 40) tagged `Tag::Clamp`, skips the clamp only for
  pre-bounded raw-twin indices (`raw_views`), and clamps sampler indices to 2047
  (host-independent constant). `view_heap_limit()` + `raw_views()` are in both
  `host_settings()` (the live cache key) and `translation_fingerprint()` — a
  translation made with one limit is never served under another. Fingerprints cover
  the clamp. ✔
- **LDS sizing bounds (lower.rs accounting; lds.rs is access analysis).** Every
  allocation is checked against `HOST_LDS_DWORDS` (8192 dwords = 32 KiB): exchange
  dwords, half/pair meeting areas, ticket (skipped for 1-D groups at the limit,
  over-limit refusal for 2-D), the half-meet table (`cap = spare / (2·waves)`,
  saturating), and `exchange_storage`'s private `wave_exchange_*` globals
  (`lds_dwords + private + words ≤ 8192` invariant maintained). Anything past 32 KiB
  is refused, never declared. No overflow in the u32 arithmetic (thread counts ≤ 1024).
- **Panic-on-malformed-input**: `translate` paths checked (`Container::parse` errors
  flow out as `ShaderError`); opt.rs has `out_of_range_value_indices_do_not_panic`;
  the writer asserts are on the translation's own output, not on input.

## Test results

- `cargo check -p victory-shader`: clean (exit 0).
- `cargo test -p victory-shader --release`: **463 passed, 0 failed, 9 ignored**
  (ignored = hardware/`VICTORY_REQUIRE_HW_GPU`-gated). Suite includes the opt.rs
  differential/random-program tests, the wave64 retry-ladder tests and the emit tests.
- `cargo test -p victory-gpu --release every_switch_of_the_translator_is_in_the_key`:
  **1 passed, 0 failed** (the previously failing fingerprint test now passes).
- Fix 1 additionally validated by replaying the test's exact set logic out-of-band:
  0 unkeyed switches (translator reads → key/list), 0 stale names (lists → translator),
  `KEYED` length matches its array type.

## Notes for other owners

- `structure.rs` was transiently broken mid-run (`E0382 use of moved value: frame`,
  line ~404) by a concurrent edit; it resolved during the session and the final
  `cargo check -p victory-shader` is clean.
- `translation_fingerprint()` (mod.rs:458) has **no in-tree callers**; the live cache
  key is `victory-gpu`'s `shader_cache::build()`. It is kept as the exhaustive
  contract (its value covers every switch's value + host facts). If both keys are ever
  meant to agree, `build()`'s selective table is the one the test guards.
- Removing the stale names changes `build()`'s key bytes once (full one-time cache
  miss). Accepted; correctness direction is safe (the names can change no translation).
