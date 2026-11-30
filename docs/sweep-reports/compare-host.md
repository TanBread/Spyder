# compare-host.md — `crates/victory-gpu/src/host.rs` three-way review

**Read-only review. No code was changed.**
Trees:

- **PRISTINE .02** — `C:\Users\green\Desktop\New folder\victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02\crates\victory-gpu\src\host.rs` (806,557 B, 17,478 lines)
- **OURS** — `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02\crates\victory-gpu\src\host.rs`
- **THEIRS .05** — `C:\Users\green\Desktop\New folder\victory-source-2905\VIctory-NVIDIA-2026.11.29.05\crates\victory-gpu\src\host.rs` (806,575 B, +18 B vs pristine)

Diff method: exact line-level Myers diff (no git/python on this box; a compiled diff
tool was used). Completeness verified by changed-line counts:

- PRISTINE→THEIRS: **+3 / −3 = 6 changed lines** (matches the stated 6).
- PRISTINE→OURS: **+73 / −8 = 81 changed lines** at first snapshot (matches the
  stated 81).
- **CAUTION — OURS is a moving target.** The frames-in-flight agent edited the file
  during this review: 810,305 B (17:35) → 811,594 B → 813,968 B (17:46:55). At the
  17:46:55 snapshot the PRISTINE→OURS diff had grown to **+141 / −12 = 153 changed
  lines**. Both states are inventoried below. Line numbers for OURS are from the
  17:46:55 snapshot unless marked; they will drift as the agent works — use the
  quoted code as anchors.

---

## 1. THEIR changes inventory (.05, 6 lines)

Three hunks, all in `Host::submit`'s submission loop, all the same one-token edit:
`timing()` → **`self::timing()`** at the diagnostics-gated call sites.

| # | Pristine lines | Line (exact) | Change |
|---|---|---|---|
| T1 | 9220–9236 | 9228 | `let groups: Vec<&[Option<ID3D12CommandList>]> = if timing() {` → `… = if self::timing() {` |
| T2 | 9262–9289 | 9270 | `if timing() {` → `if self::timing() {` (the `runs[i].slowest(frequency, usize::MAX)` → `copystat::command_took` block) |
| T3 | 9262–9289 | 9281 | `if timing() && started.elapsed() > …from_millis(50) {` → `if self::timing() && …` (the "slow host list" warn block) |

**What it is: a fix for the E0618 shadow bug.** Pristine has, at line 8774, inside
the same function:

```rust
let mut timing = (late && submission_timing()).then(|| SubmissionTiming::new(…));
```

That local binding shadows the free function `fn timing() -> bool` (pristine line
2728) in the value namespace, so every bare `timing()` call inside the binding's
scope is "expected function, found `Option<SubmissionTiming>`" — **E0618, breaking
all `diagnostics`-feature builds of pristine.** THEIR fix qualifies the three
affected calls with `self::` (module path), which bypasses the shadow.

**Completeness check (verified):** the only bare `timing()` calls inside the
shadow's scope are exactly 9228 / 9270 / 9281 — the three they fixed. The other
bare calls (9680 `HostList::stamps`, 9994, 10677) live in different functions
(`impl HostList` starts at 9676) outside the shadow's scope and are untouched by
necessity. **Their fix is complete for pristine as-is.** (`relay_timing()` at
5955/6027/7934 and the `let timing` at 873 are unrelated identifiers.)

## 2. OURS changes inventory

### 2a. Baseline (the stated 81 lines, 7 hunks)

| # | Pristine lines | What | Summary |
|---|---|---|---|
| O1 | 4015–4040 | `late_stage()` | BUGFIX warn: `VICTORY_GPU_TIMING` set silently forces `VICTORY_LATE_WAIT=0` (measures the synchronous pipeline while claiming to measure late/relay). Now warns once instead of mis-measuring. |
| O2 | 4372–4430 | frames-in-flight gate groundwork | `pub(crate) fn frames_in_flight() -> u32` (`VICTORY_FRAMES_IN_FLIGHT`, default 1, clamped 1..=2, logged once), private `frames_asked()`, unit test `frames_in_flight_is_one_unless_two_is_asked_for`. Doc + `// PERF (confidence: high)` note: ported from VIctory-NVIDIA-2026.11.28.03 `impl-frames-in-flight.md` §1–3; swap-chain half already here ([`BUFFERS`] 8), framegen tagging already per present frame; "only the gate, the per-flight waits and `frames_most`'s default move" remain. |
| O3 | 4917–4921 | `blame()` (diagnostics) | `to - from` → `to.saturating_sub(from)` — written-range underflow hardening. |
| O4 | 6481–6500 | declared-range push (hand_back prep) | `(*address, *address + *len)` → `(*address, (*address).saturating_add(*len))` — wrapped end would make `hand_back` compute an underflowed `to - from` and hand `copy_back` an out-of-bounds copy. |
| O5 | 6577–6600 | `copy_back_with` loop | `to - from` → `to.saturating_sub(*from)` (twice: the copy and `copystat::compared`). |
| O6 | 6609–6635 | `copy_back` loop | `to - from` → `to.saturating_sub(from)` (twice). |
| O7 | 8766–8790 | `Host::submit` | **SubmissionTiming shadow fix (root cause)**: the binding is renamed `timing` → `timing_run` (plus its use in the `next` closure), with a BUGFIX comment naming the E0618. Fixes every shadowed call at once. |

(O3–O6 are the "written / let-go" hunks: the written-range accounting and the
ranges let go back to `copy_back`.)

### 2b. Added since the prompt (agent active; +72 changed lines by 17:46:55)

| # | Ours lines (17:46 snapshot) | What | Summary |
|---|---|---|---|
| O8 | 4018–4070 | `late_stage()` reworked | `frames_in_flight()` consulted first. With `frames > 1`, `VICTORY_FRAMES_IN_FLIGHT=2` **wins over** `VICTORY_GPU_TIMING`'s forcing and `VICTORY_LATE_WAIT=0`: warns and `return 3` ("two frames cannot be in flight while every submission is waited for"). The O1 warn is now nested under `if frames == 1`. |
| O9 | 5443–5485 | `late_met()` per-flight wait | `if frames_in_flight() > 1 && relay()`: `relay_wait(WHY_VALUE, …)` until the flights that may write the value are accounted for (`line.written` touches, `card_steps::copied_write`, `line.in_hand`, `Late::Write`), then `wait.met()` / `late_met_known`, falling back to `settle_now` (never weaker than before). Doc updated. |
| O10 | 5772–5785 | `late_threads()` | Unconditional `frames_in_flight();` call so the "frames in flight" startup line appears whatever the switches say. |
| O11 | 8964–8990 | `Host::submit` read-wait | New `per_flight = why == WHY_READ && (relay_exact() \|\| (frames_in_flight() > 1 && relay()))`; the `else if` that was `relay_exact() && why == WHY_READ` now uses `per_flight`, so the per-flight `relay_wait(… blocked_by … copied_read …)` applies at every relay stage when frames > 1. |

---

## 3. Overlaps

**Exactly one: the E0618 `timing()` shadow bug. Both trees fix it, differently.**

- OURS (O7): removes the shadow at its source (`timing` → `timing_run` binding).
- THEIRS (T1–T3): keeps the shadow, but routes the three calls around it
  (`self::timing()`).

Textually the two fixes are **disjoint**: O7 is at pristine 8766–8790, T1–T3 at
pristine 9220–9289. No other overlap of any kind: OURS' other hunks (late_stage,
frames gate, late_met, late_threads, read-wait, saturating arithmetic) have no
counterpart in THEIRS' 3 lines, and THEIRS' 3 lines have no counterpart in OURS
(OUR tree still calls bare `timing()` at snapshot lines 9293 / 9335 / 9346 — which
compiles fine there because OUR binding is `timing_run`).

## 4. Conflicts per hunk

**No textual conflicts anywhere.** Verified against complete diffs of both trees to
pristine (81/153 changed lines ours, 6 theirs; pristine-coordinate ranges do not
overlap). Semantic analysis per zone the frames-in-flight work touches:

| Zone (ours @17:46) | OURS state | THEIRS state | Conflict? |
|---|---|---|---|
| `late_stage()` (4018+) | O1+O8 rework | untouched | none |
| frames gate (4408+) | O2 | untouched | none |
| `late_met()` (5443+) | O9 per-flight waits | untouched | none |
| `late_threads()` (5772+) | O10 | untouched | none |
| copy_back / written ranges (6595–6745) | O3–O6 | untouched | none |
| `Host::submit` top / `let mut timing` (8888) | O7 rename to `timing_run` | shadow still named `timing`, calls qualified | **semantic overlap, compatible** — see below |
| submit read-wait (`waited_for_flights`, 8964+) | O11 `per_flight` | untouched | none |
| **submission loop `for (i, group) in groups` (9305–9356), incl. `WaitForSingleObject(self.event, INFINITE)` at 9324** | **untouched so far — but this is where the frames-in-flight work must go next** | **T1 at 9293 (groups split), T2 at 9335, T3 at 9346 — inside this very loop** | **no conflict yet; high future-collision risk** |

Details:

1. **O7 × T1–T3 (the double-fix).** If both land: `timing_run` binding + three
   `self::timing()` calls. Compiles, behavior identical (both resolve to
   `fn timing()`). Redundant but harmless — no conflict, no double-revert hazard.
2. **The live danger zone.** T1–T3 sit in the exact block the frames-in-flight
   agent has not yet rewritten: the per-group submission loop that contains the
   synchronous `WaitForSingleObject(self.event, INFINITE)` (ours 9324) and
   `stood(started)` — i.e. the "every submission is waited for, one by one" wait
   that O2/O9/O11's design says must become per-flight when `frames > 1`. The
   moment the agent conditions/removes that wait, they will be editing lines
   9293–9356 and will brush shoulders with T1–T3. They must not silently drop the
   three `timing()` call sites' *fix* (see §6).
3. **`late_met` / `late_stage`.** Fully ours; theirs never touches them. No risk.
4. Line drift: our tree already differs from pristine by 80–110 lines in the submit
   region (and growing). Anchor by code text, not numbers.

## 5. THEIR WINS

1. **`self::timing()` is shadow-proof, ours is not.** The qualified call resolves
   via the module path and is immune to *any* local binding named `timing` in
   `Host::submit`, now or introduced later (e.g. if the SubmissionTiming refactor
   is "finished" and someone renames `timing_run` back to `timing`, or adds another
   `timing` local). Our rename fixes today's shadow only; a future re-shadow
   re-breaks every bare `timing()` call in the function. Their three lines are
   permanent armor at zero cost.
2. **Their fix is build-config robust in a subtle way:** it does not depend on
   catching every call site in review — each fixed site stays fixed regardless of
   what else the (very large, actively edited) function gains. Given how much this
   function is being rewritten right now, that locality is worth something.

Weakness of theirs (for balance): it is site-by-site. A fourth bare `timing()` call
added later inside the shadow's scope would break diagnostics builds again, and
pristine keeps a latent shadowing binding that is a standing E0618 trap.

## 6. VERDICT + what the frames-in-flight agent must know

**VERDICT: MERGE CLEAN — no conflicts; take BOTH fixes.** Their 6 lines are a
correct, complete, alternative fix to the same E0618 that our O7 fixes at the root.
Textually disjoint (verified over complete diffs), semantically compatible (both
applied still compiles and behaves identically). Recommended end state: keep our
`timing_run` rename (root cause) **and** port their three `self::timing()`
qualifications as defense-in-depth. Nothing in THEIRS needs to win a merge contest;
nothing in OURS needs reverting. Their tree has no other changes to reconcile.

**What the frames-in-flight agent must know:**

1. **Same bug, two fixes — don't be confused when porting .05.** If you diff
   against .05 you will see `self::timing()` where our tree has bare `timing()`
   with a renamed binding. Both are valid; applying their three lines on top of our
   `timing_run` rename is safe and recommended. Do NOT "fix" one toward the other
   by reverting `timing_run` back to `timing` — that re-breaks any bare call.
2. **The three lines they own are inside your next target.** T1–T3 (ours ≈ 9293,
   9335, 9346 at 17:46) are in the `for (i, group) in groups.iter().enumerate()`
   loop — the same loop as the per-group `WaitForSingleObject(self.event, INFINITE)`
   (ours ≈ 9324) and `stood(started)` that two-frames-in-flight must relax or make
   per-flight. When you rewrite that loop, preserve the three diagnostics call
   sites and their shadow-safety (keep them as `self::timing()` or keep the binding
   named `timing_run`; if you restructure the `groups` split at 9293, keep the
   `timing()`-vs-not grouping semantics or update all three together).
3. **If the shadow ever comes back, the bare calls break only in diagnostics
   builds.** `#[cfg(feature = "diagnostics")]` gating means a plain build won't
   catch it. If you touch `SubmissionTiming`, `let mut timing*`, or the `next`
   closure, run a `--features diagnostics` check.
4. **Their fix assumes the local is named `timing`** (their `self::` qualification
   exists *because* of it). With our rename the qualification is redundant — keep it
   anyway; it costs nothing and survives future refactors of this function (which
   is under active, heavy edit — file grew 3.7 KB during this review alone).
5. **`late_stage` precedence you added is yours alone** — no upstream counterpart;
   the only upstream overlap in the whole file is the E0618 fix above.
6. Use text anchors, not line numbers: our file moves under you, and the .05
   coordinates (9228/9270/9281) map to ours 9293/9335/9346 only at the 17:46:55
   snapshot.

---

*Generated by read-only review. Diff artifacts:*
`C:\Users\green\AppData\Local\Temp\opencode\host-theirs.diff` (complete, 3 hunks),
`host-ours.diff` (complete, 81-line baseline snapshot),
`host-ours-2.diff` (complete, 153-line snapshot 17:46:55).
