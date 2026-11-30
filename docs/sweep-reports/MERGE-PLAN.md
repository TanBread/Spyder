# MERGE-PLAN.md — Victory NVIDIA: our tree (.02 + our fixes) × upstream drop (.05)

**Deliverable of the grand collation.** Trees:
- PRISTINE `.02` = `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02`
- OURS = `Desktop\VIctory-NVIDIA-2026.11.29.02` (pristine + ~200 of our fixes across 72 ours-only files + 11 shared files)
- THEIRS `.05` = `victory-source-2905\VIctory-NVIDIA-2026.11.29.05` (pristine + 15 changed files; no new files)

**Change map (verified):** .05 touches exactly 15 files — 4 untouched-by-us (send.rs, safecopy.rs,
fold.rs, warm.rs) + 11 that both sides changed. Everything else in .05 is byte-identical to
pristine, so our 72 ours-only files are safe in any merge direction.

> **MOVING-TARGET WARNING.** Two of our agents were still editing our tree during collation
> (frames-in-flight in `host.rs`, texture-ceiling in `texture.rs`). Every "ours" line reference
> below is a snapshot; merge by content anchors, not line numbers, and re-verify those two files
> at merge time. All 13 judge reports landed and are folded in below.

---

## 1. MASTER VERDICT TABLE

Per file: who wins, why, what the merged file keeps.

| # | File | Winner | Why (bug classes) | The merged file keeps |
|---|------|--------|-------------------|------------------------|
| 1 | `crates\victory-gpu\src\host\send.rs` (theirs-only) | **THEIRS, whole file** | Perf: parallel-copy fan-out threshold (`parallel_copy_work`: ≥64 runs && >128 KiB now parallelizes; ≥2-task guard) + 2 tests. Module already exists in .02 (submission-owned send snapshots); the delta is 45 lines of heuristic | Theirs verbatim |
| 2 | `crates\victory-gpu\src\safecopy.rs` (theirs-only) | **THEIRS, whole file** | Perf: SSE2 32/8/1-byte fast path under `VICTORY_SMALL_COPY` (1024; Zen 2 `rep movsb` runs 256-B pieces at 3.9–6.0 GB/s vs 15–16 memcpy), fault semantics preserved (`failing_exit` bracket covers it), broader fault tests. Everything else byte-equal | Theirs verbatim |
| 3 | `crates\victory-shader\src\fold.rs` (theirs-only) | **THEIRS, whole file** | Wrong-code/crash-class: `last_resort()` policy — with folding off, programs no form takes were left untranslated → **dropped compute dispatches**, and barrier/approximate forms caused foliage flicker from an empty cache (their comments cite v2026.11.29.02). Env opt-out `VICTORY_WAVE_FOLDED=0` | Theirs verbatim, **plus** their 2 `emit\mod.rs` call sites (see #12) |
| 4 | `apps\victory\src\warm.rs` (theirs-only) | **THEIRS, whole file** | Perf/correctness of the warm flow: `USED_LIST_MIN = 1000` gate — a crashed/menu-only run's stub used-list made preload warm "1 to make" of 60,672 (#3156). `VICTORY_PRELOAD_USED_MIN` knob, lazy count, boundary tests | Theirs verbatim (our main.rs defaulting rides on it — see #14) |
| 5 | `crates\victory-gpu\src\descriptor\host.rs` | **BOTH — union** | Ours: Scheme B wrong-descriptor band (alias band read live per-draw descriptors → corrupted draws), `queue_texture_inner`/`QueueBatch` flicker race (2 layers), DueBuckets parity ×3, `VICTORY_QUEUE_HOST_TEXTURES` default inversion (28k no-op queue entries). Theirs: `RemapQueue` overflow churn → **spurious full-heap rescan storms**, `refresh_remapped` cursor stall, `record(0)` panic + 2 tests | Ours H1–H26 + theirs T1–T4 verbatim (zero collisions; theirs' tests compile against ours — verified) |
| 6 | `crates\victory-gpu\src\host\menu.rs` | **BOTH — ours base, theirs on top** | Ours: 3 input bugs (edge-memory clobber on focus flicker, double-toggle race, binding quick-tap loss) + test-stability. Theirs: zero input fixes; feature + maintainability (SAVE AND CLOSE GAME, named action consts, reordering) | Everything of both (hunks 62+ lines apart in `frame()`; drop nothing) |
| 7 | `crates\victory-gpu\src\copystat.rs` | **OURS (dedupe)** | Same bug both sides: pristine calls `mb(...)` with no binding in scope (diagnostics builds don't compile). Both add the identical `let mb` closure; ours has the BUGFIX comment | Ours only — **do not take both** (double definition) |
| 8 | `crates\victory-gpu\src\host.rs` | **BOTH — ours base + 3 of their lines** | Same E0618 bug fixed differently: ours renames the shadowing `timing` binding to `timing_run` (root cause); theirs qualifies `self::timing()` at 3 call sites (armor). Ours also has the FIF port (frames gate, per-flight `late_met`, read-wait), saturating range math (OOB copy_back class), `late_stage` warn | Our `timing_run` rename **and** their 3 `self::timing()` lines (defense-in-depth; both compile together) |
| 9 | `crates\victory-gpu\src\shadow.rs` | **BOTH — union** | Ours: sweep UAF/storm rework (`let_go_idle`), `refresh` underflow → OOB (theirs still ships this bug), 676 MB phantom card-room reserve (textures squeezed out), late-window stamp inheritance. Theirs: `wide_each_scoped` soundness (removes latent dangling-`&Shadow` UAF in parallel `take`), `changed_runs`/SEND/ECHO batching storms, `part_runs`, `has_pending` gate, +1 test | All 5 ours + all 9 theirs + the `watch::part_runs` port (see caveat C2) |
| 10 | `crates\victory-gpu\src\texture.rs` | **BOTH — union** | Ours: XOR garbage-upload fix, `MipLevels` underflow, GPU-detile XOR gate (all correctness, in `staging()`). Theirs: `writes_since` (per-texture-per-frame Vec alloc killed) — 4 lines in `refresh_timed`, **hard-depends on their watch.rs API** | All 3 ours + their 2 call-site hunks + the watch.rs `writes_with`/`writes_since` port |
| 11 | `crates\victory-gpu\src\watch.rs` | **THEIRS as base + our `guard()` fix only** (compare-watch verdict) | Ours: `guard()` stale soft-snapshot TOCTOU (the **only** memory-freshness correctness fix in either diff; theirs still has the bug). Theirs: refusal cache (65 refused askings/frame → 2.6 ms/frame kernel time), `ask_once` single-pass (lone ranges now cached per submission, not re-asked per flush), `wait_open_done` QPC-free fault spin, `writes_since`/`writes_with`, `part_runs`, `owned_snapshot`/`published_after_tell` lock reduction, O(n) `ask_rest`, `wrote()`/`ask_once_end` short-circuits, +4 tests | **Their 536 lines + our O3 re-applied (2 lines + comment).** Deltas resolved by the watch judge: `ask_ahead` — take THEIRS shape (top `is_kept()` early-out **plus** the authoritative `journal().kept` check); **drop our O1** (our mirror-replacement loses the authoritative check — mild regression risk theirs avoids). `ask_ahead_done` — theirs' version identical to ours; take theirs |
| 12 | `crates\victory-shader\src\emit\mod.rs` | **BOTH — ours base + theirs adapted** | Ours: `wide_retry` ladder skip + `deep_made` memoization (translate perf), `view_heap_sentinel` fingerprint key (Scheme B cache completeness). Theirs: 2 `fold::last_resort()` attempt sites (dropped dispatches — correctness ours lacks) | Ours O1–O10 + theirs T1/T2 **re-anchored** to our ladder and wrapped `!wide_retry` (their raw hunks collide with our restructure; no semantic conflict) |
| 13 | `crates\victory-hle\src\modules\xmem.rs` | **BOTH — ours base + theirs T1/T2** | Ours: working-set stats model ("27 GB of 13.5 GB" → title throttled its streaming), spare-page pool (34 GiB commit growth class), overflow guards (abort across `extern` boundary), ranged alias lock (550 ms/frame readers). Theirs: `TITLE_SPARE` (6.5 GB heap refused in the title window → **crash at +0x1e6c284** — a class we don't touch), `largest_free_gap` diagnostics, refusal test hook | Everything of ours + their `TITLE_SPARE` block + their `XMemVirtualAlloc` retry (non-overlapping hunks in the only shared function; merge trivial) |
| 14 | `apps\victory\src\main.rs` | **BOTH — ours base + theirs 2 hunks** | Ours: `play::apply_switches()` BUGFIX ×3 (warm/preload/translate-warm keyed wrong → run compiled cold), Warm `--all`/used-default/`into_library` restructure. Theirs: `reserve_title_spare()` call (T1 is dead code without it), help-string wording for the new threshold | All ours + their call + their wording in **both** copies of the string |
| 15 | `apps\victory\src\native_1440p.rs` | **BOTH — split, theirs wins tests** | Same crash class from opposite ends: ours fixes measurement (DPI-scaled `GetSystemMetrics` → wrong output shape, #2055) via `EnumDisplaySettingsW`; theirs fixes policy (`for_monitor` clamp — sub-2560x1440 output → smaller UI targets → UI-pool assert `int3 0x247AF2D` **every start**). Neither alone complete | Our `monitor_size()` + their `for_monitor()` guard + their test expectations + our 2 new tests (our stale expectations assert the crashing shapes — drop them) |

**Our 72 ours-only files: untouched by .05 — keep as-is.**

**Net scorecard:** theirs-only wins: 4 whole files (rows 1–4). Same-bug dedupe: 2 (copystat `mb`; host.rs `timing` — take both halves there). Union merges: 9. Ours-wins-out: 0 files — .05 carries no change we should refuse except the duplicate copystat line.

---

## 2. THEIR BUG-CLASS INVENTORY (.05 delta, all 15 files)

| Class | Their changes | Confidence |
|---|---|---|
| **CRASH** | `native_1440p` startup assert (int3 0x247AF2D) on non-1440p-shape monitors; `xmem` 6.5 GB heap refusal → title crash +0x1e6c284; `descriptor\host` `record(0)` `pop_front().unwrap()` panic; `shadow` `wide_each_scoped` removes latent dangling-`&Shadow` (UAF-family) | High (each names its symptom/mechanism in-code) |
| **WRONG-CODE / dropped work** | `fold.rs`+`emit`: programs left untranslated → dropped compute dispatches + foliage flicker (translation-policy bug) | High (comments cite version + symptom) |
| **STALL / storm** | `descriptor\host` RemapQueue eviction → spurious full-heap rescan storms + cursor stall; `watch` refusal cache (2.6 ms/frame kernel asks) and `ask_once` single-pass (fewer kernel calls); `watch` `wait_open_done` fault-path spin (QPC-free) | High (in-tree measurements + tests) |
| **PERF** | `safecopy` SSE2 small-copy; `send` parallel-copy threshold; `shadow` ECHO/SEND/`kept` batching; `texture` `writes_since` alloc kill; `warm` USED_LIST_MIN (avoids 60k mid-game compiles); `watch` `owned_snapshot`/`published_after_tell` lock reduction | High |
| **UX / feature** | `menu` SAVE AND CLOSE GAME + named action consts; `main`/`warm` help wording | High |
| **BUILD** | `host.rs` `self::timing()` — pristine's diagnostics builds **do not compile** (E0618); `copystat` missing `mb` binding — same class (both sides fixed) | High |

Not in their delta (our wins they still carry): input bugs, texture queue race, wrong-descriptor band,
working-set stats, commit growth, sweep UAF, refresh underflow, DPI monitor size, warm switch skew,
FIF machinery, translate-ladder perf, cache-key sentinel.

---

## 3. CROSS-FILE INTERACTIONS (collated — the per-file judges could not see these)

**X1 — FIF (our host.rs) ↔ their send.rs — PREREQUISITE, not competitor.** send.rs (submission-owned
copy snapshots) is what makes overlapping submissions *legal*; without it (`VICTORY_SEND_OWN=0`) the
relay/FIF path silently corrupts data ("both draws read the second value"). Pristine .02 already
contains send.rs, so our FIF port is legal on our base; their delta only improves the CPU-side fill.
**Resolution:** adopt their send.rs; our FIF port keeps the invariants: `give_back`/`upq::give_back`
strictly after `card_done` (flight landed), never at publish/signal; keep the word-ownership invariant
if touching `merge_under_writes`/`exact_back`; never enable relay/FIF with `VICTORY_SEND_OWN=0`;
keep `own.list()` prepended before the submission's lists. Their T1–T3 `self::timing()` sit **inside
the loop the FIF agent is about to rewrite** — preserve the three diagnostics call sites (or the
`timing_run` rename) when conditioning the per-group `WaitForSingleObject`.

**X2 — The staleness pipeline (the question "same problem at different layers?"): NO collision —
four layers compose.** (detect) watch.rs: theirs refusals/part_runs/wait_open_done + our guard TOCTOU
→ (bookkeep) descriptor heap: theirs RemapQueue + our Scheme B → (schedule) texture queue: our queue
race/DueBuckets + their `writes_since` → (copy) shadow refresh: our sweep rework + their batching.
Their layer reduces cost/latency of detection; ours fixes correctness at each stage. Two sytheses:
(a) Scheme B pushes more traffic onto the remap path, making their RemapQueue fix **more** valuable
under our layout (their rescan storms would bite harder post-Scheme-B); (b) the "foliage flicker" they
fix in fold/emit can also be produced by our queue race and by rescan storms — all three fixes are
needed to kill the symptom for good.

**X3 — their safecopy.rs ↔ our safety fixes — complementary layers.** read-safecopy verified overlap
against our `queue.rs` fence-wake fix, texture XOR fixes, watch BUG-1, loader TLS fixes, and `dxr.rs`
`keep_answers`: what is written (our dxr fix) vs how it is written (safecopy) vs never issuing wild
writes (loader) — distinct. Adopting their SSE2 path speeds every one of those callers; our watch BUG-1
hardens the bookkeeping safecopy's landing trusts. Keep all of ours.

**X4 — their fold/emit ↔ our emit rework + Scheme B fingerprint.** Their T1/T2 do not read
`WIDE_FALLBACK`; under our `wide_retry` invariant the retry pass would re-run them for an identical
answer. **Resolution (from compare-emit-mod):** re-anchor T1 above our "Before anything approximate"
comment and T2 between our pair-section close and the stuck-block close, both gated `!wide_retry`.
Their fix's success in run 1 prevents the retry entirely when it fires. Cache safety:
`VICTORY_WAVE_FOLDED` is a source literal → covered by the SWITCHES fingerprint + source hash; our
`view_heap_sentinel` key addition covers Scheme B. One full cache retranslation is expected post-merge
(source hash changes) — acceptable.

**X5 — their warm.rs ↔ our main.rs warm restructure — theirs is OUR missing precondition.** Our
`preload_used(used, all, recorded)` defaulting inherits the #3156 disaster ("1 to make" of 60,672)
from `warm` whenever a stub list exists — their `USED_LIST_MIN` gate is exactly the guard that makes
our defaulting safe. Theirs alone leaves our two bugs (switch skew → cold compiles; empty library).
**Resolution:** theirs' warm.rs verbatim + ours' main.rs; propagate their message wording to both
string copies; contract: `early-pipelines.txt` keeps one-key-per-line semantics (the 1000 threshold is
calibrated to it — retune `USED_LIST_MIN` if the producer ever changes).

**X6 — their xmem ↔ our xmem — complementary halves.** Theirs rescues *address space* (window full at
the 6.5 GB ask); ours rescues *commit* (spare-page pool) and *figures* (stats model). Their retry runs
before our `title_block` hook — a rescued allocation is counted correctly. **Resolution:** ours base +
their T1/T2 + the `reserve_title_spare()` call in main.rs. Doc housekeeping: `VICTORY_TITLE_SPARE_MB`
(address space) vs `VICTORY_XMEM_SPARE_MB` (kept commit) are confusably named — cross-reference.

**X7 — their native_1440p ↔ our native_1440p — measurement + policy.** Ours feeds `for_monitor` real
pixels; theirs makes every accepted shape start-safe. Union covers scaled ultrawides (ours) and
short/tall monitors (theirs). Theirs wins the shared test block; ours' expectations assert crashing
behavior and must go.

**X8 — dedupe cluster (both sides, same fixes).** (a) watch.rs `ask_ahead` kept-check: ours
replaced the authoritative `journal().kept` read with the `is_kept()` mirror; theirs adds a top
early-out **and keeps** the authoritative check — the watch judge proved ours is a mild regression
risk (stale-mirror clobbers a standing asking's `ahead`) and theirs strictly better: **take theirs,
drop our O1**. (b) watch.rs `ask_ahead_done` early return: identical both sides — take theirs for
consistency with their `ask_once_end`/`wrote()` coverage. (c) copystat `mb` closure — keep ours
(comment), drop theirs. (d) host.rs `timing` — keep both fixes (rename + qualifications).

**X9 — their send.rs ↔ shadow.rs batching ↔ `land::each_under` workers.** Their send threshold
parallelizes CPU fills onto the same worker pool their shadow batching feeds; thresholds stack without
conflict. No action.

**X10 — menu SAVE_QUIT ↔ our toggle guard.** Their one-shot destructive Enter path is not behind our
`toggled` edge-guard; double-Enter runs save+terminate twice — idempotent. No action (optional:
confirm note per their own nit).

---

## 4. SCENARIO TABLE — "which one performs better in which scenario"

| Scenario | Better tree | Why (evidence) |
|---|---|---|
| **Texture streaming** | **OURS** for correctness; THEIRS for overhead — **merged strictly best** | Ours fixes what you *see*: Scheme B wrong-descriptor band (a shader reading slot ~610k–720k got another draw's live descriptor), 2-layer queue race (a genuine write dropped → texture never uploaded until rewritten = flicker), DueBuckets serve-order parity, XOR/Mip staging corruption, 676 MB phantom reserve squeezing textures from the card. Theirs fixes what it *costs*: RemapQueue rescan storms (thousands of slots spuriously re-marked due → hitches), `writes_since` per-texture alloc, refusal cache. Their win is smoother frame pacing; ours is wrong/missing pixels. Single-tree choice: ours. |
| **Shader translation** | **THEIRS** for completeness, OURS for speed/validity — merged best | Theirs alone translates *every* program (ours still drops 3 compute programs' dispatches + flicker from empty cache — visible breakage). Ours alone translates faster (`wide_retry` skip ladder, `deep_made`) and clamps heap indices correctly (Scheme B two-tier clamp + fingerprint). Theirs has zero translate-perf work; ours has zero coverage-tail work. |
| **Pipeline library loading** | **Tie — each owns half; merged is the only fully-correct flow** | Theirs prevents the worst single outcome (stub used-list → 60,671 cold pipeline compiles mid-game). Ours prevents keyed-wrong warms (switch skew → run compiles cold anyway) and fills the library (`into_library`). Theirs alone: warm still keyed wrong + library empty. Ours alone: `warm --used` defaults into the #3156 trap. |
| **Input** | **OURS, strictly** | 3 real input bugs fixed (held-key clobber on focus flicker, double-toggle "picked up and did nothing", quick-tap binding loss). Theirs fixed **zero** input bugs (feature work only). |
| **Memory management** | **OURS** for steady-state; THEIRS owns the worst-case crash | Ours: streaming-throttle livelock fix (title told "27 GB of 13.5 GB" → throttled), 34 GiB commit-growth pool, overflow aborts, 550 ms lock scope, sweep storm, and the only freshness-correctness fix in watch (`guard()` soft TOCTOU). Theirs: the 6.5 GB heap refusal crash (no fix of ours touches address-space exhaustion — a real gap), and the whole ask-pipeline cost reduction (refusal cache 2.6 ms/frame, lone-range asks 2,300/frame, fault-wait QPC). Merged covers both failure modes. |
| **Submission / frames-in-flight** | **OURS, decisively** | Only our tree has frames-in-flight at all (gate, per-flight waits, late_met, read-wait) — theirs is the synchronous per-submission wait world. Theirs contributes supporting perf: send.rs fill parallelism, fault-path spin, shadow take-batching, and the diagnostics build fix. Their send.rs is the *prerequisite* that keeps FIF legal (X1) — take it as part of the FIF package. |

---

## 5. CONFLICT RESOLUTIONS — the 11 shared files, area by area

| File / area | Both sides attacked? | Who wins | Why |
|---|---|---|---|
| host.rs `Host::submit` timing shadow (E0618) | **YES — same bug, different fix** | **Keep BOTH** | Ours removes the shadow at the root (`timing_run`); theirs immunizes the 3 call sites (`self::timing()`). Together they survive future refactors of the heavily-edited function. Neither reverts. |
| copystat.rs `mb` closure | **YES — same bug, identical fix** | **OURS** | Same `let mb`; ours carries the BUGFIX comment. Take exactly one. |
| menu.rs `frame()` toggle vs SAVE_QUIT | No (62 lines apart) | Both | Feature composes with our input fixes. |
| native_1440p `for_monitor` tests | **YES — same test block, contradictory expectations** | **THEIRS** | Our expectations assert the crashing shapes; merged `for_monitor` (theirs) invalidates them. Keep ours' 2 *new* tests (pool math, monitor smoke). |
| native_1440p monitor policy | Same crash class, opposite ends | **BOTH** | Measurement (ours) + policy (theirs) — each incomplete alone (compare-apps proved both failure cases). |
| xmem `XMemVirtualAlloc` | No (adjacent hunks) | Both | Their retry slots in before the pristine `watch_placement` fallback; our `title_block` counts post-retry. Order: theirs' retry → ours' count. |
| emit/mod.rs WAVE64 ladder | Adjacent, one textual collision | **OURS as base, theirs re-anchored** | Their T1 collides with our `deep_made` restructure; re-insert at our anchor, gate `!wide_retry`. Zero semantic conflict. |
| watch.rs `ask_ahead`/`ask_ahead_done` | **YES — convergent is_kept() work** | **THEIRS at the seams** | Watch judge: theirs' `ask_ahead` keeps the authoritative `journal().kept` check our O1 replaced (stale-mirror clobber risk); theirs also covers `ask_once_end`/`wrote()` we missed. Drop our O1; O2 is duplicated by theirs. |
| watch.rs `guard()` soft snapshot | No | OURS (keep, re-apply on their base) | Theirs still has the stale-soft bug — the one true freshness-correctness fix in either diff. 2 lines + comment; applies cleanly to their loop body. |
| shadow.rs `refresh` underflow | No | OURS (keep) | Theirs still ships the OOB bug. |
| shadow.rs `take*`/`by_parts` | No | THEIRS (take) | Batching + `wide_each_scoped` soundness we lack. Caveat C2 below. |
| texture.rs `staging()` vs `refresh_timed` | No (different functions) | Both | Plus the writes_since→watch.rs dependency (port `writes_with`). |
| descriptor/host.rs queue race vs RemapQueue | No (zero shared functions) | Both | Two roots of the same hitch family, independently fixed. |
| host.rs FIF regions vs their 3 lines | Same loop, future collision | Both now; **FIF agent must preserve the diagnostics sites** | See X1. |
| main.rs warm flow | Complementary (their threshold gates our defaulting) | Both | See X5. |

---

## 6. THE MERGE PLAN

**Recommendation: (a)-direction with (c)-mechanics — port .05 into OUR tree, per-file buckets.
Do NOT rebase our 83 files onto .05.**

Why not (b): .05's value is 15 files; ours is 83 (72 untouched-by-them + 11). Rebasing would
re-litigate 72 files that apply cleanly onto us, churn two actively-edited files (host.rs,
texture.rs) under live agents, and strand our in-flight work. Why not pure (a) as blanket
file-copies: 10 of the 11 shared files need hand-merges (unions), one is ours-only. The direction
(port theirs→ours) preserves every one of our fixes by construction; every judge confirmed theirs
supersedes nothing of ours except the two dedupe lines.

### Buckets

- **B1 — whole-file take (4):** `host\send.rs`, `safecopy.rs`, `fold.rs` (+ its `emit` call sites
  go with B3.12), `warm.rs`. Ours is pristine in all four → no risk.
- **B2 — ours-wins (1):** `copystat.rs` — already correct in ours; verify their `mb` line is NOT
  applied.
- **B3 — union hand-merges (10):** `descriptor\host.rs`, `host\menu.rs`, `host.rs`, `shadow.rs`,
  `texture.rs`, `watch.rs`, `xmem.rs`, `emit\mod.rs`, `main.rs`, `native_1440p.rs` — per §1/§5
  keep-lists. All judges: zero *semantic* conflicts; textual collisions only in
  emit (T1 vs our ladder), watch (two seams), native_1440p (test block).
- **B4 — untouched:** our 72 ours-only files.

### Step order (each step leaves the tree building)

1. **Freeze/coordinate** the FIF agent (host.rs) and the ceiling agent (texture.rs); snapshot the
   tree; `cargo check` baseline. (Everything after assumes their edits are quiesced.)
2. **B1 files** (4 whole-file takes) + copystat verification (B2). `fold.rs`'s `last_resort()` is
   inert until step 9 → at most a dead-code warning. **Check.**
3. **xmem.rs** T1/T2 onto ours (trivial hunks). **Check.**
4. **main.rs**: add `reserve_title_spare()` + both message-wording copies (depends on step 3). **Check.**
5. **native_1440p.rs**: ours `monitor_size` + their `for_monitor`/doc/tests. **Check** (tests run).
6. **menu.rs**: layer their action-list restructure on ours. **Check.**
7. **host.rs**: add their 3 `self::timing()` lines over our `timing_run`. Run
   `cargo check --features diagnostics` (the E0618 class is diagnostics-only). **Check.**
8. **watch.rs** (now the *easiest* big one): take their file as the base (536 lines over pristine),
   re-apply our O3 `guard()` `mut soft` re-read (2 lines + comment), drop our O1 (their `ask_ahead`
   shape is strictly better) and our O2 (theirs identical). Verify our callers still match
   (`writes` signature unchanged; `writes_since`/`part_runs` are additive). **Check** + their 4 new
   tests + our guard() soft-view regression family (`a_view_in_the_books_alone_is_guarded_there`,
   `faults_that_take_no_lock_tell_the_same`).
9. **shadow.rs** (needs 8 for `part_runs`): ours 5 + their 9 sites + their test. **Check** + tests.
10. **texture.rs** (needs 8 for `writes_since`): ours 3 + their 2 hunks. **Check** + tests
    (then re-land the ceiling work on top).
11. **descriptor\host.rs**: drop in their T1–T4 over ours. **Check** + their 2 tests + our queue-race
    tests + `audit_shared_copy_table`.
12. **emit\mod.rs**: ours ladder + their T1/T2 re-anchored with `!wide_retry` (fold.rs from step 2).
    **Check** + tests. Expect one full shader-cache retranslation on first run (source hash +
    fingerprint change) — accepted, log it.
13. **Full pass**: `cargo check` (all targets), `cargo check --features diagnostics`, `cargo test`
    per crate (victory-gpu ~922-test suite, victory-hle 431, victory-shader, victory-formats),
    A/B smoke: `VICTORY_WAVE_FOLDED=0`, `VICTORY_SMALL_COPY=0`, `VICTORY_SAFE_COPY=0`,
    `VICTORY_REFUSED_KEEP=0` restore pre-merge behavior for bisects.
14. Re-land the FIF continuation and texture-ceiling work on the merged tree (their edits in
    steps 1-10 windows must be reconciled if they progressed meanwhile).

### Invariants to preserve (from the judges' checklists)

- **I1 (FIF/send):** `give_back`/`upq::give_back` only after `card_done`; `own.list()` prepended
  before the submission's lists; never relay/FIF with `VICTORY_SEND_OWN=0`; keep word-ownership in
  `merge_under_writes`/`exact_back`.
- **I2 (emit/cache):** `translation_fingerprint()` keeps `view_heap_sentinel` after
  `view_heap_limit` (ours) — theirs needs no key change (`VICTORY_WAVE_FOLDED` covered by SWITCHES +
  source hash); `VIEW_SENTINEL_GAP == PORTABLE_DYNAMIC_CAP` assert stays.
- **I3 (warm):** `early-pipelines.txt` = one key per line, accumulating; threshold calibrated to
  2,000–4,000 per full run — retune `USED_LIST_MIN` if the producer changes; route every consumer
  through `used_pipelines_recorded()` (never bypass the gate).
- **I4 (watch/safecopy):** `failing_exit` ranges cover every asm path (theirs' SSE2 sits inside the
  bracket — verified); resume semantics tolerate partial copies (verified); our guard() soft re-read
  survives (theirs lacks it).
- **I5 (scheme B):** `dynamic()` = `first_dynamic + first`; `mirror_inner` drops writes ≥ fitted;
  two-tier clamp: Title→sentinel, Host→heap-limit, Bounded→raw.

### Caveats carried (no blockers)

- **C1** shadow T8/T9 widen a one-block invalidation window (deferred `changed()` until run end):
  confirm `writing()` and `take` of one Shadow are never concurrent per copy (thread-model check);
  then it is a non-issue.
- **C2** shadow T4 `has_pending` gate moves marginally against busy-veto hardening — accept, and if
  the veto is ever strengthened, harden the flag in all five sites at once.
- **C3** xmem residual: `TITLE_SPARE` is spent on the first refused constrained allocation of any
  size (a small ask could burn the 8 GiB rescue) — optional: retry only when the ask fits the gap.
- **C4** menu: add `ABOUT_SAVE_QUIT` to the fits-check array; optional confirm for `SAVE_QUIT`.
- **C5** their xmem `VICTORY_TEST_REFUSE_MB` hook is currently testless — wire one or document.
- **C6** `warm --used` explicitly against a stub list still warms only the stub (gate steers
  defaults only) — optional warning.

---

## 7. JUDGE-DIVERGENCE NOTE + PENDING

- **All 13 judge reports landed and are folded in.** One inter-judge divergence is resolved in the
  watch specialist's favor: `compare-texture` recommended keeping our `ask_ahead` kept-check; the
  deeper `compare-watch` analysis shows our O1 *replaced* the authoritative locked read with the
  mirror (stale-mirror can clobber a standing asking's `ahead`) while theirs keeps both early-out
  and authoritative check. Merged shape follows compare-watch: **their watch.rs base + our
  `guard()` O3 only**.
- Line numbers throughout are snapshot anchors; the two live agents (FIF, texture-ceiling) shift
  host.rs/texture.rs coordinates. Merge by content. Re-verify those two files at merge time (step 1).

*Collated from all 13 judge reports: read-fold, read-send, read-safecopy, read-warm, compare-menu,
compare-host, compare-texture, compare-shadow, compare-xmem, compare-emit-mod,
compare-descriptor-host, compare-apps, compare-watch (+ own three-way diff analysis for
watch.rs/copystat.rs/send.rs/safecopy.rs).*
