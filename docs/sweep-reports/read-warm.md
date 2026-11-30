# Deep read: `apps/victory/src/warm.rs` — upstream .05 vs pristine .02 (41 changed lines)

Read in full: warm.rs .02 (554 lines) and .05 (575 lines), plus main.rs call sites in all
three trees, and our tree's make.rs / pipeline.rs / library.rs diffs vs pristine for context.

Trees compared:

- PRISTINE .02: `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02`
- THEIRS .05:   `victory-source-2905\VIctory-NVIDIA-2026.11.29.05`
- OURS:         `Desktop\VIctory-NVIDIA-2026.11.29.02` (warm.rs byte-identical to pristine .02;
  our fixes live in main.rs / make.rs / pipeline.rs / library.rs)

---

## 1. Exactly what their 41 lines change

The whole diff is one thing: **a minimum-size gate on the "used pipelines" list before it is
allowed to drive a default warm-up.** Nothing else in warm.rs changed — `run`, `fill_library`,
`into_library`, `child`, `make`, fingerprints, shared marks are all byte-identical to .02.

Changed surface (all in warm.rs, plus a one-line message in main.rs):

1. **New constant + doc** (`warm.rs` .05 L70–76):
   ```rust
   /// The fewest pipelines an earlier run's list must hold for `preload` to warm
   /// only those (`VICTORY_PRELOAD_USED_MIN`). A run that reached the world
   /// leaves 2,000 to 4,000; one that ended at the menu or crashed at the start
   /// leaves a few, and warming only those left every other pipeline to be made
   /// while playing (v2026.11.29.01 to .04: "1 to make" of 60,672, discussion #3156).
   const USED_LIST_MIN: usize = 1000;
   ```

2. **Env override** (`used_list_min()`, L78–80): `VICTORY_PRELOAD_USED_MIN` replaces the
   1000. Note `.max(1)` in the counter below: setting it to 0 restores the old "any non-empty
   line counts" behavior.

3. **Thresholded predicate** (L82–84): `used_list_has_pipelines(list, at_least)` replaces the
   old `list.lines().any(|l| !l.trim().is_empty())`. Counts non-empty lines lazily
   (`filter(...).take(at_least.max(1)).count() >= at_least.max(1)`) — short-circuits, so a
   60k-line file is not scanned when the list is a stub.

4. **`used_pipelines_recorded()` now passes the threshold** (L93). Semantics change: a
   `early-pipelines.txt` with **1..999 keys now answers `false`** ("nothing recorded") instead
   of `true`. Missing file still answers `false`; other read errors still propagate (that
   comment block was reworded but the behavior is unchanged).

5. **Tests**: `used_list_ignores_empty_lines` updated to the 2-arg calls (with `at_least = 1`),
   and a new boundary test `a_short_used_list_does_not_replace_the_full_warm_up` (999 lines →
   false, 1000 → true).

6. **main.rs message string only** (their tree): `"no earlier-run list found"` →
   `"no earlier run left a list of enough pipelines"` in the Preload "Pipeline warm-up:" line.
   (main.rs .05 also carries one unrelated xmem `reserve_title_spare()` line.)

**The bug it fixes (their discussion #3156):** `early-pipelines.txt` is written by the runs
(victory-gpu `pipeline/library.rs`, `note_used`/`save`, `EARLY_FILE`). A run that reached the
world leaves 2,000–4,000 keys; a menu-only or crashed run leaves a handful. Old
`used_pipelines_recorded()` treated *any* non-empty list as "recorded", so the preload default
became used-only and warmed **"1 to make" of 60,672** pipelines — everything else was compiled
cold while playing. Their gate says: fewer than 1000 keys = the list is a stub, fall back to
the full warm-up.

## 2. Did upstream solve the same problems we hit tonight? Whose solution is better?

We hit three problems. Upstream touched **one** of the three, and it is a *different facet* of
one of ours. Problem by problem:

### (a) Warm not applying the run's play switches — **NOT solved upstream; ours is the fix**

.05's `Command::Warm` arm is still a one-liner — `warm::run(jobs, limit, again, used, these)` —
with no `play::apply_switches()`, and warm.rs's `make()`/children never apply switches either.
.05's `Preload` arm doesn't apply them either. play.rs is byte-identical across trees. Upstream's
only answer to switch skew is the pre-existing (also in .02) marking rule at warm.rs L196–200:
a pipeline `there == false` under the current switches is **not marked done**, "so that a warm
with other switches still makes it."

- Their rule: prevents *wrongly permanent* done-marks. Complementary mitigation.
- Our fix (main.rs): `play::apply_switches()` before `warm`, `preload`, and `translate --warm`,
  so the warm translates/makes **exactly the run's pipelines** and the keys match what the run
  draws. **Ours is the real fix; theirs alone still leaves the run compiling cold.** Keep both.

### (b) Warm not filling the host pipeline library — **NOT solved upstream; ours is the fix**

.05's `Command::Warm` does **not** call `warm::into_library`. Only `Preload` ends in
`into_library` (true in pristine .02 as well). The only library-fill from `warm` upstream is the
opt-in `VICTORY_WARM_SHARED=1` + `--used` path (`fill_library`, present already in .02) which is
about *shared marks across worktrees*, not about the default flow. Our fix — `warm` ends with
`warm::into_library(jobs)` (early ∪ slow, same as preload stores it) — is the one that closes
"warmed but the run's library is empty". **Keep ours.**

### (c) `--used` defaults — **same problem family, different failure mode; solutions are complementary**

- **Ours** widened the defaulting surface: `warm` gained `--all` and now defaults to used-only
  via `preload_used(used, all, recorded)` exactly like `preload`
  (`!all && (requested || recorded)`).
- **Theirs** hardened the *input* to that default: `recorded` is only true when the list has
  ≥1000 keys (`USED_LIST_MIN`, tunable via `VICTORY_PRELOAD_USED_MIN`).

These do not compete — ours without theirs is actually **dangerous**: our plain `victory warm`
defaulting to used-only inherits the exact #3156 disaster ("1 to make" of 60,672) whenever a
crashed/menu-only run left a stub list, and our change makes it reachable from `warm`, not just
`preload`. Their gate is the missing precondition for our defaulting.

**Verdict on "whose is better": ours solves more of tonight's problems (a, b, and half of c);
theirs solves the other half of c — a correctness gate ours needs. Neither is complete alone;
together they are.** Their implementation quality is good: short-circuit counting, env
override, boundary tests, honest docs citing #3156.

## 3. Overlaps with our library.rs / make.rs work — must their warm changes be kept?

**No code overlap at all; yes, keep them.**

- Their change is **consumer-side only**: it lives entirely in `apps/victory/src/warm.rs`
  (`USED_LIST_MIN`, `used_list_min()`, `used_list_has_pipelines()`, the one call site in
  `used_pipelines_recorded()`) + a main.rs message string. It touches **nothing** in
  `crates/victory-gpu`: not `pipeline/library.rs`, not `pipeline/make.rs`, not the
  `known_pipelines` API (`keys`/`make`/`use_library`/`keep_library`), not the
  `host-pipelines.bin` load path, not fingerprints/done-mark format.
- Our make.rs fixes (frame-budget reset, `making_workers` shares, stale `KEEP_FREE` clamp) and
  the library.rs load/store work are orthogonal — zero shared lines, zero merge risk.
- **But the gate makes one assumption about the load-path rewrite's domain:**
  `early-pipelines.txt` must keep being the run-written used/early list — one 32-hex key per
  line, produced by `pipeline/library.rs` (`note_used` → `save()`, `EARLY_FILE`), accumulating
  across runs (cap `EARLY_MAX = 100_000`). Their calibration: a full run leaves 2,000–4,000
  keys, a stub leaves a few. **If the rewrite changes what lands in that file** (e.g. truncates
  per session, writes only loading-phase keys with different volume, or moves the file), the
  1000 threshold silently breaks and must be retuned (`USED_LIST_MIN` /
  `VICTORY_PRELOAD_USED_MIN` is the knob). With the current producer the threshold is
  correctly calibrated for our tree too.

## 4. VERDICT: **ADAPT** (take it nearly verbatim, on top of our fixes)

Take, into OUR warm.rs (currently pristine .02 content) and main.rs:

1. `USED_LIST_MIN = 1000` + doc, `used_list_min()` (env `VICTORY_PRELOAD_USED_MIN`), the
   2-arg lazy `used_list_has_pipelines`, and the `used_pipelines_recorded()` call change.
   The logic is self-contained and correct — verbatim is fine.
2. Their two tests (updated `used_list_ignores_empty_lines`, new
   `a_short_used_list_does_not_replace_the_full_warm_up`) — verbatim.
3. Their main.rs message: `"no earlier run left a list of enough pipelines; --used skips the
   full warm-up"` (replaces our "no earlier-run list found").

Keep ours (upstream has none of these): `play::apply_switches()` on warm/preload/
translate-warm; `warm` ending in `warm::into_library(jobs)`; `warm --used/--all` defaulting via
`preload_used`; the make.rs/library.rs bugfixes. Also keep their pre-existing
`there == false ⇒ not marked done` rule (it is the right complement to apply_switches).

### What the library agent must know

- **No conflict, no co-change needed**: their patch is a read-side gate in the app binary.
  The rewrite of the load path does not have to (and should not) port any of it.
- **Contract to preserve**: `early-pipelines.txt` = one pipeline key per line, written by
  `library.rs::save()`, grows across runs, full run ≈ 2,000–4,000 lines, stub ≈ handful. The
  1000-key threshold is calibrated to exactly this. Change the file's semantics ⇒ retune
  `USED_LIST_MIN` or expose `VICTORY_PRELOAD_USED_MIN` in docs.
- **Interaction with our defaulting**: our `preload_used(used, all, recorded)` in both the
  `Warm` and `Preload` arms consumes `recorded`; the new gate flows into both automatically
  (both call `used_pipelines_recorded()`). Do not bypass `used_pipelines_recorded()` with a
  direct file read anywhere, or the gate is lost.
- **Known remaining gap (optional follow-up)**: the gate only steers *defaults*. An explicit
  `warm --used` against a stub list still warms only the stub — and
  `scripts/play-foxhound.ps1` (their tree L383) calls `warm --used` explicitly. Consider
  warning when `requested && !recorded` ("the earlier run's list has only N pipelines;
  continuing anyway").
- Explicit `--used` semantics in `warm::run` (filter `early.contains(key)`, early-first sort)
  are unchanged by their patch; `into_library` (early ∪ slow) likewise.

### Line-count accounting (their 41)

warm.rs: +5 doc lines, +1 const, +3 `used_list_min()`, +3 new predicate (−2 old), +3 reworded
doc, 1 changed call line, +4 updated test calls, +7 new test = ~26 added / ~15 removed.
main.rs: 1 changed message string (plus one unrelated xmem line).
