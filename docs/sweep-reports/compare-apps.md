# File comparison review — apps/victory + crates/victory-gpu (read-only)

Trees:

- **PRISTINE .02** = `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02`
- **OURS** = `Desktop\VIctory-NVIDIA-2026.11.29.02`
- **THEIRS .05** = `victory-source-2905\VIctory-NVIDIA-2026.11.29.05`

Files: `apps\victory\src\native_1440p.rs` (ours ~36 lines changed / theirs ~32),
`apps\victory\src\main.rs` (ours ~40 / theirs ~4), `crates\victory-gpu\src\copystat.rs`
(ours 3 / theirs 1 — **not** a byte-phantom, see §3).

All three versions of all three files read completely.

---

## 1. `apps\victory\src\native_1440p.rs`  (445 / 477 / 461 lines)

### 1.1 THEIR changes inventory (.05 vs pristine)

| # | Hunk | Bug class | Confidence |
|---|------|-----------|------------|
| T1 | `for_monitor` (l.72–93): new guard `if h < DEFAULT.1 \|\| w*9 < h*16 { return DEFAULT; }` — only a monitor **wider than 16:9 with ≥1440 lines** keeps its shape (X×1440, 2560 ≤ X ≤ 7680); every other shape (2560x1080, 1920x1200, 2560x1600, 3840x2400, scaled-ultrawide 4096x1152…) gets 2560x1440 | **UI_POOL startup-crash class**: their new comment documents the mechanism exactly — with a smaller output the title makes **smaller UI targets than the 2560x1440 ones the patched `mov ecx` pool is sized for**, leaves > 0x1FFFFF over and stops at the allocator assert `int3 0x247AF2D` **every start**. The guard guarantees the pool math in `prepare()` always sees 2560x1440 targets | **High** (comment + new tests both encode "2560x1440 starts"; arithmetic verified) |
| T2 | `size()` doc comment (l.43–49): rewritten to describe the clamp policy ("Any other monitor (fewer lines, or taller than 16:9) gets 2560x1440") | docs | High |
| T3 | test `the_output_follows_the_monitor_shape`: expectations rewritten to the clamped policy — `(2560,1080)/(3840,1080)/(4096,1152)/(2752,1152)/(1920,1200)/(2560,1600)/(3840,2400) → (2560,1440)`, new wide cases `(5120,2160)→(3408,1440)`, `(3840,1820)→(3032,1440)` (rounding verified: 1440·3840/1820 = 3038 → /8\*8 = 3032) | tests for T1 | High |

Note: theirs does **not** touch `monitor_size()` — still `GetSystemMetrics` only (DPI-scaled desktops report the scaled size).

### 1.2 OURS changes inventory (vs pristine), labeled

| # | Hunk | Label | Notes |
|---|------|-------|-------|
| O1 | `monitor_size()` (l.86–103): query `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)` first (real display-mode pixels), `GetSystemMetrics` fallback | **BUGFIX** (#2055) | "at 150% a 3840x2160 monitor said 2560x1440, a 2560x1600 one said 2048x1280 and got a 1536x960 output". Fixes the *measurement*: the output follows the monitor's true shape on a scaled desktop. DEVMODEW handled correctly (`dmSize` set, non-zero check) |
| O2 | two new tests: `the_ui_pool_holds_the_four_ui_surfaces` (pool = 2 legacy 3840x2160 + 2 UI 2560x1440, /2 MiB = 0x05E0_0000, leftover ≤ 0x1FFFFF) and `the_monitor_size_is_answered` (smoke) | **BUGFIX** (test) | Runs without the retail image; pins the pool math and the #2055 contract. Keep |
| O3 | comment updates around `monitor_size` | BUGFIX (docs) | |

Ours does **not** touch `for_monitor` and keeps the pristine test expectations.

### 1.3 Overlaps (same bug on both sides)

- Both sides act on the same failure family: *wrong output size → wrong UI-target size → UI_POOL `int3 0x247AF2D` assert at every start*, but from **different ends**:
  - OURS fixes the **measurement** (DPI-scaled `GetSystemMetrics` readings, #2055).
  - THEIRS fixes the **policy** (never return an output below 2560x1440 in either dimension).
- **Neither alone is complete.** Ours alone: a real 2560x1600 monitor still yields 2304x1440 → smaller UI targets → assert every start (theirs' comment names this exact case). Theirs alone: a scaled 5120x1440 at 125% reads 4096x1152 and silently boxes to 2560x1440 (safe but wrong shape), a scaled 3440x1440 reads 2752x1152 → same. **Winner: keep both** — union covers every case (real pixels *and* the clamp).
- Test hunk `the_output_follows_the_monitor_shape` is a direct **conflict** (below).

### 1.4 Conflicts per hunk

| Hunk | Ours | Theirs | Whose fix wins |
|------|------|--------|----------------|
| `the_output_follows_the_monitor_shape` expectations | pristine's: `(2560,1080)→(2560,1080)`, `(1920,1200)→(1920,1200)`, `(2560,1600)→(2304,1440)`, `(5120,1440)→(5120,1440)` | clamped: all → `(2560,1440)`, plus new wide cases | **THEIRS.** Ours' expectations assert the *crashing* shapes; the merged `for_monitor` (theirs) makes them fail. Theirs' body must replace ours' |
| `size()` doc | pristine's ("2304x1440 on a 2560x1600 one (1920x1200 on a 1920x1200 one)") | clamped-policy doc | **THEIRS.** Optionally append one line noting the scaled-desktop case is handled in `monitor_size` (ours) |
| `for_monitor` body | pristine's | guard | **THEIRS** (the UI_POOL crash fix) |
| `monitor_size` | DPI fix | pristine's | **OURS** (#2055) |

Minor doc nit on merge: theirs' comment "5120x1440 at 125% reads 4096x1152" presumes `GetSystemMetrics`; with ours' fix that case is solved upstream. Harmless; optionally reword to "an un-DPI-corrected reading".

### 1.5 THEIR WINS

- T1 `for_monitor` guard (the UI_POOL assert fix) — must be taken.
- T2 `size()` doc.
- T3 test expectations.

### 1.6 VERDICT — merged keep-list (`native_1440p.rs`)

**Merge = OURS + THEIRS, no code dropped except our stale test expectations.**

1. Keep OURS `monitor_size()` (EnumDisplaySettingsW + fallback, #2055).
2. Take THEIRS `for_monitor()` guard and its doc comment in `size()`.
3. Take THEIRS `the_output_follows_the_monitor_shape` body (drop ours/pristine's).
4. Keep OURS `the_ui_pool_holds_the_four_ui_surfaces` and `the_monitor_size_is_answered`.
5. Everything else (prepare/prepare_temporal/prepare_upscaler/prepare_native_scene, cave bytes, pool math) is identical on both sides.

---

## 2. `apps\victory\src\main.rs`  (1076 / 1104 / 1078 lines)

### 2.1 THEIR changes inventory (.05 vs pristine) — 2 hunks

| # | Hunk | Bug class | Confidence |
|---|------|-----------|------------|
| T1 | `main()` l.602–603: adds `#[cfg(windows)] victory_hle::modules::xmem::reserve_title_spare();` immediately after `victory_hle::reserve_upload_space()` ("Before anything else can take the address space it needs") | **Startup address-space reservation** (title XMem heap spare reserved before anything fragments the address space) — same class as `reserve_upload_space`; prevents later heap-spare allocation failure / fragmentation under the translated title | **Medium-high** (placement + sibling call are unambiguous; exact failure symptom lives in `victory_hle::modules::xmem`, outside this file) |
| T2 | Preload's warm-up help string (l.715): `"no earlier-run list found"` → `"no earlier run left a list of enough pipelines"` | Copy/UX — but the wording "of enough pipelines" implies `warm::used_pipelines_recorded()` semantics changed upstream (a recorded list now counts only when *large enough*) | High (text); cross-file hint flagged below |

### 2.2 OURS changes inventory (vs pristine) — 3 areas

| # | Hunk | Label | Notes |
|---|------|-------|-------|
| O1 | `Translate --warm` path (l.690–695): `play::apply_switches();` before `translate::warm(...)` | **BUGFIX** (high, self-labeled) | "the run's switches, so what is warmed into the cache is keyed as the run keys it" — without it the warmed shader-cache entries are keyed differently than the run's and the run re-translates cold |
| O2 | `Command::Warm` handler (l.702–717): `play::apply_switches()` first; `warm::used_pipelines_recorded()` + `preload_used(used, all, recorded)` (used-list is now the **default** when one exists); `warm::run(...)?; warm::into_library(jobs)` — warm's output is now stored in the pipeline library as `preload` stores it | **BUGFIX** (high) + **PERF** | BUGFIX: switches applied first so warm's children translate/make the run's own pipelines. PERF/UX: `--all` flag added (with `conflicts_with` on `used`), `into_library` closes the "run loads the library at its start, not the driver cache" gap the new comment documents |
| O3 | `Command::Preload` handler (l.720–722): `play::apply_switches();` first | **BUGFIX** (high, self-labeled) | "the run's switches first, so the translations and pipelines made here are the run's own" |
| O4 | `Warm` enum doc + `used`/`all` help rewrite (l.419–448) | docs/UX for O2 | Consistent with O2 behavior |

Caveat (pre-existing, not a regression): `play::apply_switches()` in the `Translate` arm is not `#[cfg(windows)]`-gated, but pristine already calls `play::load_mods()` ungated in the `Run` arm while `mod play` is `#[cfg(windows)]` — the crate is Windows-only in practice either way.

### 2.3 Overlaps

- No same-bug overlap. T2's help string touches text ours also carries (and duplicates into the new Warm handler), see conflicts.
- T1 has no counterpart in ours.

### 2.4 Conflicts per hunk

| Hunk | Ours | Theirs | Whose fix wins |
|------|------|--------|----------------|
| Preload warm-up message | pristine wording kept ("no earlier-run list found"), duplicated verbatim into the new Warm handler | reworded ("no earlier run left a list of enough pipelines") | **THEIRS** wording — more accurate and apparently mirrors a changed `used_pipelines_recorded()` threshold; apply to **both** occurrences (Preload + our new Warm handler) |
| T1 `reserve_title_spare` | absent | present | **THEIRS** — no conflict, just take it |

Cross-file dependencies of OURS (must exist in any merged tree; not verified in this read-only pass): `play::apply_switches()` in `apps\victory\src\play.rs`. Cross-file hint from THEIRS: "of enough pipelines" suggests `warm::used_pipelines_recorded()` in `apps\victory\src\warm.rs` gained a sufficiency threshold — check that file when comparing it.

### 2.5 THEIR WINS

- T1 `victory_hle::modules::xmem::reserve_title_spare()` at startup — take unconditionally.
- T2 help-string wording — take, propagate to our second copy.

### 2.6 VERDICT — merged keep-list (`main.rs`)

1. OURS O1–O4 (all three `play::apply_switches()` BUGFIXes, Warm `--all`/used-default/`into_library` restructure, doc) — keep.
2. THEIRS `reserve_title_spare()` — add right after `reserve_upload_space()`.
3. THEIRS help wording — replace both copies of the string.
4. Everything else identical.

---

## 3. `crates\victory-gpu\src\copystat.rs`  (1982 / 1985 / 1983 lines) — **NOT a byte-phantom**

Verified: pristine does **not** contain the line either side adds. Pristine's `log_heap_elsewhere()`
(l.1310–1354) calls `mb(not_made) / mb(below) / mb(below_unsized) / mb(above)` in its
`tracing::info!` at l.1349–1352 while `mb` is defined only in *other* functions
(l.892 `let mb = |v: u64| v >> 20;`, l.998, l.1653) — **no `mb` binding in scope: a compile
break** (yours noted: "a diagnostics build of the crate did not compile").

- **OURS** (3 lines): adds the binding at l.1315–1317 with a `// BUGFIX` comment explaining the missing scope.
- **THEIRS** (1 line): adds the identical binding `let mb = |v: u64| v as f64 / (1 << 20) as f64;` at l.1343 (just before the trace), no comment.

| Item | Verdict |
|------|---------|
| Overlap | Same bug, same fix, byte-identical binding; only placement (after the `use` vs before the trace) and the comment differ |
| Conflicts | None (a merge taking either compiles; taking both would double-define `mb` — take one) |
| Winner | **OURS** — identical code plus the explanatory comment |

---

## Overall verdicts

| File | Verdict |
|------|---------|
| `native_1440p.rs` | **MERGE BOTH.** Theirs fixes the UI_POOL startup-crash policy (`for_monitor` clamp + tests + doc — theirs wins those hunks); ours fixes the #2055 DPI measurement and adds the pool/monitor tests. Theirs alone leaves scaled-desktop ultrawides boxed; ours alone leaves short/tall monitors crashing every start |
| `main.rs` | **MERGE BOTH.** Keep our Warm/Preload/Translate `apply_switches` BUGFIX set and Warm restructure; take their `reserve_title_spare()` startup reservation and their help wording (both copies) |
| `copystat.rs` | **OURS** (their line is a duplicate of our binding; keep ours for the comment) |

### Top-3 findings

1. **native_1440p — the two sides fix the UI_POOL crash class from opposite ends and both are needed.** Theirs' `for_monitor` clamp is the direct fix for the `int3 0x247AF2D` every-start assert (its comment proves the mechanism: sub-2560x1440 output → smaller UI targets → >0x1FFFFF pool leftover), ours' DPI fix (#2055) stops scaled-desktop readings from producing those sub-2560x1440 shapes in the first place. Theirs wins the test/`size()` doc conflict; ours' stale expectations (`(2560,1600)→(2304,1440)` etc.) assert the crashing behavior and must go.
2. **main.rs — theirs has one fix we lack entirely: `victory_hle::modules::xmem::reserve_title_spare()` at startup** (address-space reservation beside `reserve_upload_space`, before anything else allocates). Also their "…a list of enough pipelines" wording signals a semantic change in `warm::used_pipelines_recorded()` worth checking in `apps\victory\src\warm.rs` when it is compared.
3. **copystat.rs is a genuine shared compile fix, not a byte-phantom:** pristine's `log_heap_elsewhere` uses `mb` with no binding in scope; both sides add the same `let mb`, ours with a BUGFIX comment. Take ours; do not take both (double definition).
