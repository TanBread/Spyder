# victory-shader: IR + control-flow structurizer deep review

Source root: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Owned files reviewed: `crates\victory-shader\src\{ir.rs, resource.rs, structure.rs, io.rs, lib.rs, dxbc.rs, dxil.rs, spill.rs, bvh.rs, gfx10\*}` (everything outside `emit\` / `bitcode\`).

Scope: bug hunt (silent wrong-code, panics on malformed input, exponential blowup,
integer overflow) + performance hunt in the shader IR and the lane-condition
structurizer (the BDD fixpoint), plus the descriptor/waterfall proof layer.

---

## Fixes made (all in owned files)

### 1. BUGFIX — `structure.rs`: `Bools::forget` / `Bools::restrict` recursed to
the decision diagram's depth (crash on large shaders). Confidence: high.

`ite` was already rewritten to avoid "native recursion proportional to the
ordered decision diagram's depth" (upstream #1103), but `forget` (called on
every back edge of the lane-condition fixpoint) and `restrict` (called per
variable of every `given`, i.e. per guard and per phi join) were still native
recursions whose depth is the number of variables a condition depends on —
thousands on big compute shaders, and unbounded for malformed input. On a
1 MiB thread stack that is a stack overflow (process abort — worse than a
panic; a corrupt container must error, not crash).

Both are now explicit post-order walks over the node DAG (nodes only ever
point at lower node ids, so the memo lookups after the children are exact).
Added test `diagram_walks_match_their_recursive_definition`: compares the
walks with their recursive definition on random diagrams, and walks a
300,000-deep chain that would overflow the recursion.

### 2. BUGFIX — `structure.rs`: `Bools::meet_in` recursion depth was bounded by
the split *budget* (65,536), not by anything small (crash risk). Confidence: high.

The case-split search of `meet`/`meet_seen` (used by every waterfall and
descriptor proof in `resource.rs`) recursed once per split variable; its depth
is the number of variables the conditions share, and the budget alone allows
65,536 levels — several MiB of stack in the worst case. Rewritten as the same
search on an explicit frame stack (same order of splits, same `seen`
bookkeeping, same answers). The existing randomized equivalence test
`a_search_that_remembers_answers_as_one_made_anew` (1,500 condition sets x 11
budgets, asserting both the answer and the remaining budget equal the
reference search) validates the rewrite.

### 3. PERF — `structure.rs`: `Bools::vars` was quadratic in the diagram's
size. Confidence: high.

It walked every reachable node with `Vec::contains` for both the visited set
and the variable set. It runs twice per `given` (once per guard emitted in
`finish`, once per phi-join edge), i.e. hundreds of times per program on top
of the fixpoint — on big shaders this alone could dominate the reported
0.4 s structurizer time. Now uses the module's Fx-hashed `Map` for the
visited set and sort+dedup for the variables (callers don't depend on order:
`support` sorts, `given` restricts each variable independently).

### 4. PERF — `structure.rs`: the `forget` memo was thrown away after every
call. Confidence: high.

`paths` ran `forget` with a fresh `Map` per incoming edge per fixpoint round
(back edges of every loop header, up to 256 rounds). The function is purely
`(node, from) -> node`, so one memo keyed `(node, from)`, shared by the whole
fixpoint (and discarded when `reset()` rebuilds the diagram), removes the
redundant re-derivation of the same subfunctions. This is the "re-running the
fixpoint 10-20x" hot path: each retry ladder step re-runs `structure_wide_host`
from scratch, so every per-run saving multiplies.

### 5. BUGFIX — `dxil.rs`: corrupt bitcode offset/size could wrap and panic.
Confidence: high (crash-safety), platform: 32-bit / debug arithmetic.

`DxilProgram::parse` computed `8 + offset` and `start + len` in plain `usize`
before slicing. On a 32-bit target (or a debug build where overflow panics) a
container with `offset = u32::MAX` crashes instead of returning
`Malformed`. Both sums are now `checked_add`.

### 6. BUGFIX — `spill.rs`: `at + n` over a corrupt layout's dword count could
wrap (debug panic). Confidence: high.

The spilled user-data-table index check `index >= at && index < at + n` adds
untrusted `sgprs` (a `u32` straight out of the FSSM/FSPX records) to `at`.
Now `index.checked_sub(at).is_some_and(|d| d < n)` — overflow-free and
equivalent.

### 7. BUGFIX — `gfx10/fields.rs` + `ir.rs`: untrusted `vgpr_base` wrapped
silent wrong-code. Confidence: high.

A folded program's code tail (`fold::vgpr_bases`, `BASES_MAGIC`) carries
per-instruction VGPR bases as raw u16 pairs; `Instruction::fields` adds them
to every VGPR operand with `*reg += by` — a corrupt base wraps (release:
the operand silently names a *different* VGPR; debug: overflow panic).
`move_vgprs` now saturates, and `ir::add_regs` widened its bounds sum to u32
so a saturated register fails the existing "register range out of bounds"
check instead of wrapping past it. Malformed input now errors, and there is
no silent aliasing.

---

## Residual risks / deliberate refusals (not changed: "keep refusals when unsure")

- **VCC stale bits (structure.rs `branch`, `sop`, `step`).** A `v_cmp` under
  partial EXEC models VCC as `exec & lane`; the `s_cbranch_vccz/nz` model
  tests `vcc & exec_at_branch`. This equals the hardware (which keeps stale
  VCC bits in lanes outside EXEC) only while EXEC at the branch is a subset of
  EXEC at the compare. If EXEC is widened in between (e.g. `s_or_b64 exec,
  exec, saved` between a divergent `v_cmp` and a branch on the VCC it wrote),
  hardware sees stale bits and the model does not. Compiled code as documented
  does not do this ("compiled code only skips work that lanes outside the mask
  would not change"), and detecting it would refuse large classes of working
  shaders. Flagged for awareness — if a title ever shows wrong branching near
  divergent compares, this is the first place to look.
- **Waterfall proof refusals (resource.rs).** The single-block
  `s_cbranch_execnz` loop shape and the `waterfall_shape` fallback cover the
  compiler forms seen in the field; nested waterfalls (per-lane image AND
  per-lane sampler, LLVM SelectionDAG style) are refused by name ("a waterfall
  loop nested in another or split over blocks", test
  `a_waterfall_nested_in_another_is_refused_by_name`) — a known limitation
  ("refused for now"), not a false negative in the proof. Extending it is a
  feature, not a bug fix.
- **"a descriptor partly read from the first lane"** (classify step 4) also
  catches a per-lane descriptor with shared-constant dwords. Both routes
  (direct classify and `per_lane`) refuse mixed loaded/computed/constant
  dwords by design ("partial or mixed load"); nothing wrong-code, but it is
  the other named refusal bucket besides the waterfall one.
- **`s_movrels_b32` and friends** (`ir.rs` `effects`) are refused with the
  opcode name (test `reports_what_it_cannot_express`). M0-relative scalar
  reads have no safe model here; the clean refusal is intentional.
- **`carried` / `leaves` (resource.rs)** recurse along `s_addc`/`s_add` chains
  (depth = chain length). Real chains are short; a pathological few-10k
  instruction add chain could overflow a small stack. Left as is (no field
  case; converting needs the same treatment as fix #1 if it ever shows up).

## Things checked and found sound

- `dxbc.rs` container parser: bounded part count, checked slices, offset-table
  validated before any part is interpreted; fuzz-style tests already present.
- `gfx10::decode`: every offset is visited once, branch targets bounds-checked
  and multiple-of-4, `instruction` errors instead of panicking on truncated
  words; far-jump resolution bounded (4 instructions back).
- `ir::build`/`rename`/`liveness`/`remove_trivial_phis`: SSA construction
  order-sound (preds and `incoming` both in ascending block order, so phi args
  line up with edges in `structure.rs` and `resource.rs`); union-find phi
  removal is path-compressed and step-bounded (test asserts < 100k steps).
- `split_irreducible`: block copies bounded by `4 * n + 64`; `idoms`/`irreducible_edge`
  cannot index `usize::MAX` for reachable blocks (assignment invariant).
- `structure.rs` outer fixpoint (`structure_wide_host`) terminates: each round
  adds at least one id to the monotonically growing `unresolved` /
  `derived_phis` sets (`join` refuses to re-create joins for unresolved ids).
- `resource.rs` proofs: `waterfall`'s obligation set (selected ⇔ the accepted
  compares, retry ⇔ remaining ∧ ¬selected) is logically complete for the
  single-block form; `meet == true` is the conservative direction at every
  call site (checked each one: refusal or narrower proof, never wrong-code).
- `native.rs` FSSM/FSPX parsing: untrusted 64-bit bounds go through the
  checked `bytes()` helper; `le32` only on `as_chunks`-sized entries
  (constants verified ≥ the largest offset used).

## Performance summary

| Item | Where | Effect |
|---|---|---|
| `Bools::vars` quadratic scans | every guard, every phi join | O(nodes) per call instead of O(nodes²) — the fixpoint's per-call floor |
| `forget` memo churn | `paths` back edges x ≤256 rounds | one memo per fixpoint instead of per edge per round |
| `meet_in` explicit stack | waterfall/descriptor proofs | no behavior change; removes deep-recursion stalls/overflow |
| `ite` was already iterative (upstream #1103), `Meets` memo already shared across a program's proofs — left alone |

The retry ladder itself lives in `emit\` (not owned): each ladder step still
re-runs `structure_wide_host` + `resource::track` from scratch; the fixes above
cut the per-run cost, they do not dedupe the ladder. Noted worst case left
alone: `ir::unspill`'s parking analysis scans per save to the end of its block
(O(saves × block) on one huge straight-line block with many parks) — not seen
in the field and correctness-sensitive to rewrite.

## Test results

- `cargo check -p victory-shader`: clean (`Finished dev profile in 0.72s`;
  the only warnings in the tree are two pre-existing `unused import`s in
  `emit\lower\*`, not owned files).
- `cargo test -p victory-shader --lib`: **463 passed, 0 failed, 9 ignored**
  (734 s; run after all edits). This includes the two new regression tests in
  `structure.rs` (`diagram_walks_match_their_recursive_definition` for the
  iterative `forget`/`restrict`, and the existing randomized
  `a_search_that_remembers_answers_as_one_made_anew` validating the
  iterative `meet_in` against the reference search, answer *and* remaining
  budget).
