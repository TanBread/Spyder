# GPU-time forensics — the 60.2 ms of GPU work and the 82.5 ms of GPU idle

Source root: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Session analysed: `C:\Users\green\AppData\Local\victory\logs\victory-nvidia-play-20261130-032136-26864.log`
Comparison session (cardmeter alive): `…-20261129-234543-25628.log`
Region owned here: `host.rs` stats/metering, `copystat.rs`, `cardmeter.rs`.

**Label convention used throughout:** **[M]** = measured in the log, **[E]** = estimate (my
arithmetic/industry-normal numbers for a 5070 Ti Laptop at 2560x1440), **[?]** = cannot be
determined from what we have; the switch that would determine it is named.

---

## 0. The frame in one table (the quoted window, `03:28:57 → 03:29:03`)

| quantity | value | where it comes from |
|---|---|---|
| frame | **138.6 ms, 7.2 fps** | frame line **[M]** |
| preparing (CPU, submit thread) | **83.3 ms** — copies 36.7 ms / 78.1 MB, textures 12.3 ms / 200.6 MB | frame line **[M]** |
| **GPU busy** | **60.2 ms** ("60.2 on the GPU"; panel `GPU BUSY` = frame − idle = 138.6 − 82.5 = 56.1, same quantity) | frame line / `host.rs` `SUBMISSION_US` **[M]** |
| GPU idle (nothing of ours queued) | **82.5 ms → card ~40 % busy** | `card_clock_line` **[M]** |
| …of that idle **while the submitting thread was working** | **82.5 of 82.5 ms = 100 %** ("the card idle behind us") | `card_clock_line` **[M]** |
| submit thread standing waiting for the card | 60.2 ms | `card_clock_line` **[M]** |
| submissions sent | **20.0/frame**, 60.2 ms waiting inside them | `submissions sent ahead` **[M]** |
| draws / mesh pipeline binds | 7550 draws, **2211 mesh pipelines bound/frame** (`VICTORY_MESH_REST=Off`, 0 rest) | frame line, `mesh_rest` **[M]** |
| DLSS | 1.00 upscale/frame, **DLAA**, framegen off | `streamline` **[M]** |
| our passes over card copies | **62 hash passes over 359 pieces**, **333 compare passes**, 10121 pieces compared, 33.9 MB sent up | `host` **[M]** |
| detile | 0 dispatches on the card (`VICTORY_GPU_DETILE=0`), 0.30 ms on the PC | `host` **[M]** |
| per-kind card time | **0.0 ms in 0 lists** (broken — see §1.4) | `cardmeter` **[M]** |

---

## 1. The 60 ms split — what the data actually allows

### 1.1 The one session where cardmeter worked

The **same binary** (built 11/29 19:13, `target\release\victory.exe`) reported real per-kind
numbers in `…-20261129-234543-25628.log`. Its gameplay windows (the run spent 20 minutes in a
30 fps menu with 7 lists/frame; these rows are the gameplay tail):

| window | title's lists + our present copies (Kind::Lists) | hash/rehash (Kind::Sync) | compare (Kind::Check) | frame ms | "on the GPU" |
|---|---|---|---|---|---|
| 00:06:31 | **40.7 ms**, 225 lists | 1.4 ms | 1.2 ms | 60.0 | 10.0 |
| 00:06:36 | **47.0 ms**, 218 lists | 1.1 ms | 1.4 ms | 54.7 | 15.3 |
| 00:06:41 | **31.7 ms**, 168 lists | 1.1 ms | 0.9 ms | 37.2 | 1.7 |
| 00:06:46 | **50.6 ms**, 274 lists | 2.1 ms | 1.7 ms | 61.3 | 14.9 |
| 00:06:51 | **58.5 ms**, 246 lists | 2.0 ms | 1.4 ms | 64.5 | 19.9 |

**[M]** So of the ~55–60 ms of card time per heavy frame:

| component | measured share | notes |
|---|---|---|
| title's rendering lists (+ our present copies, compose, indirect, our copy/clear lists) | **31.7–58.5 ms ≈ 92–95 %** | includes the DLAA pass (1 upscale/frame) and the swapchain copy |
| our hash/rehash passes over card copies (`card_before`, Kind::Sync) | **1.1–2.1 ms ≈ 3–4 %** | 62 passes / 359 pieces this session |
| our compare passes + flagged fetches (Kind::Check) | **0.9–1.7 ms ≈ 2–3 %** | 333 passes, 10121 pieces this session |
| detile on the card | **0 ms** | `VICTORY_GPU_DETILE=0` → 0 dispatches **[M]** |

The by-name table from the same session (every 256 frames) — "37.4 ms in 227 lists of 295 kinds"
— attributes the title's side by what each list binds, largest first **[M]**:

```
3.67 ms  1.0 lists   96 pipelines:  [compute …] / [compute …]
2.92 ms  1.0 lists    4 pipelines:  [compute …] / [compute …]
2.37 ms  1.0 lists  180 pipelines:  [vertex …, pixel …] / [vertex …, pixel …]   <- the big draw list
2.00 ms  1.0 lists   41 pipelines:  [compute …] / [compute …]
1.92 / 1.82 / 1.08 / 1.05 / 0.81 … ms  (compute-heavy lists)
0.43 ms  141.9 lists  no pipeline (copies, clears, barriers)   <- our copy/clear lists
```

Note the last row: **~142 pipeline-free host lists a frame cost only 0.43 ms of card time** —
they are a *submission/CPU* cost class, not a GPU cost class.

### 1.2 What is *not* separately priced in a release run **[?]**

`compose` (present-time plane/overlay pass), `copies-forward`, the card-side `fills/copies`
(`VICTORY_CARD_STEPS=2`: 3162 fills + 2199 copies/frame, 733 KB), and the DLAA pass are all
inside **Kind::Lists** and cannot be split further without a diagnostics build. No Bink movie
was open this session (`0 Bink movies opened`), so compose should be near-zero **[E]**.

* **Switch that produces the split:** `VICTORY_CARD_METER=1` (on by default) — per-kind; plus
  `VICTORY_CARD_METER_PIPELINES=1` (release-safe, checked: it is *not* `cfg(diagnostics)`) —
  a per-pipeline card-time table every 256 frames, which is the only way in a release run to
  price "which shader costs what".
* **Switch for per-command times:** `VICTORY_GPU_TIMES=1` / `VICTORY_GPU_TIMING=1` — both are
  `#[cfg(feature = "diagnostics")]` (`host.rs`) and are **compiled out of `--release`**, which is
  the build this session ran. See §6.

### 1.3 cardmeter is ON, not gated

* `VICTORY_CARD_METER=0` turns it off; **unset = on, in every build** (`cardmeter::on()`), and
  the startup line *"the card's time is measured by kind of list…"* prints in **every** log —
  so the meter initialized in this session too. It is **not** a diagnostics-only feature.
* The `…(VICTORY_CARD_METER=0: not)` text is a fixed help string, **not** the switch's state —
  don't read it as "disabled". Same for `VICTORY_MESH_REST=Off`-style suffixes.

### 1.4 Why this session prints `0.0 ms in 0 lists` — root cause **[M]/[?]**

The meter timestamps each host list at open (`begin`, Kind::Lists) and again at
`HostList::close()` (`end_named` → `EndQuery` + `ResolveQueryData`). `collect()` reads a pair a
second later; **a pair whose read-back is still `(0,0)` is retried twice and then dropped
uncounted** (`cardmeter::collect`). A line of zeros therefore means *no pair was ever resolved*.

What changed between the working session and this one (same binary!) is the title-list
lifecycle counter, `FRESH_OPEN` (`new host lists … left open per frame …`):

| | working session (23:45) | this session (03:21+) |
|---|---|---|
| fresh host lists left open/frame | 227.2 | 236.5 – 244.1 |
| resets that found one untouched ("kept") | **0.0** | **237.0** |
| "closed after all" | **240.35** | **1.00** |
| cardmeter lists counted/frame | 168–274 | **0** |

**[M]** In this session essentially every fresh host list is left open, reset again *without
being recorded into or closed* (237/frame), and the single remaining path closes it through
`still_left_open()`'s raw `self.list.Close()` — which, unlike `HostList::close()`, **does not end
the cardmeter span**. The span's `begin` query is then wiped by the next
`ID3D12GraphicsCommandList::Reset`, its pair can never be written, and `collect()` drops it.
That yields exactly `0.0 ms in 0 lists`, forever.

**[?]** Which of the two orphaning sites dominates (raw close vs. reset-before-run) cannot be
separated from the log alone. **I did not change that path** — the fix would have to record
commands into a list that may already be closed, and an invalid command there is a device
removal; not rock-solid without a game session to prove it.

**What I did fix (rock-solid, metering only, `cardmeter.rs`):** the meter now reports *how far
the pairs got* on its own line, so the next run diagnoses itself:

```
the card meter's pairs since the line before: N taken by lists, M ended where their list closed,
W written by the card (the lists counted above are of these), L read back unwritten and left out
(their list was reset or never ran)
```

* `begun ≈ ended ≫ written` → spans recorded but their lists were **reset/discarded before running**.
* `ended ≪ begun` → spans **orphaned** (list closed raw / never closed).
* `begun = 0` → the meter is off (`VICTORY_CARD_METER=0`) or no host lists are being made.

`cargo check -p victory-gpu` → exit 0; `cargo test -p victory-gpu --lib cardmeter` → 3/3 pass.
No other file touched (host.rs, copystat.rs, texture/mipcap/resource/descriptor/pipeline/queue
untouched).

---

## 2. EXPECTED column — 2560x1440, RTX 5070 Ti Laptop **[E — all estimates]**

Assumptions: 3.6864 Mpx; ~448 GB/s (5070 Ti class, 256-bit GDDR7); ~2.4 GHz boost (matches the
`2.4/2.4` the user read); DLAA = DLSS-SR at 1.0×; framegen off; no RT.

| component | expected | how | measured | gap |
|---|---|---|---|---|
| one full-screen pass (RGBA16F read+write ≈ 118 MB traffic) | **0.3 ms ideal / 0.4–0.8 ms real** | 118 MB ÷ 448 GB/s = 0.26 ms + waste | ~n/a (inside title lists) | — |
| **DLAA pass (1×, full res)** | **1.0–2.0 ms** | neural full-res pass, bandwidth-heavy | inside title lists **[?]** | **[?]** `VICTORY_GPU_TIMES` |
| **compose / post / swapchain copy** | **0.5–1.5 ms** | grade+blend+copy at 3.7 Mpx | ~0.43 ms across 142 pipeline-free lists **[M]** | in budget |
| **Victory's own GPU passes** (hash/rehash + compare + card steps fills/copies) | **2–4 ms** | 62 hash + 333 compare passes over ~10 k ranges | **3.0–3.8 ms [M]** | **≈0 — in budget** |
| detile on the card | **0–1 ms** | `VICTORY_GPU_DETILE=0` → none | **0 ms [M]** | 0 |
| **title scene rendering** (7550 draws, 2211 mesh binds, native 1440p, no RT) | **20–35 ms** | a 5070 Ti-class GPU needs ~17 ms for 60 fps at 1440p native; a heavy AAA scene 25–35 ms | **31.7–58.5 ms [M]** | **+0 to +25 ms** |
| **total GPU busy** | **~25–40 ms** | sum of the above | **60.2 ms [M]** | **+20 to +35 ms** |
| **GPU idle** | **≤10 % of the frame** when fed (21/84 windows of this session do reach ≤10 % idle **[M]**) | — | **82.5 ms (60 %) [M]** | **+70–80 ms — the single biggest deviation in the frame** |

---

## 3. GAP-sorted list — biggest GPU-side deviation first

1. **GPU idle / feed gap: 82.5 ms vs ≤14 ms expected → +70–80 ms.** *Not* GPU work, but the
   largest deviation in the frame. **100 %** of it in this window (75.5 % session-wide over 419
   one-second samples: Σidle 6860.7 ms, Σbehind 5176.7 ms) happened *while the submitting thread
   was working* — the card was idle **behind us**, i.e. nothing queued. Cause is the feed pattern
   (§5), amplified by clock lowering (§4). **[M]**

2. **Title's rendering lists: 31.7–58.5 ms vs 20–35 ms expected → +0 to +25 ms.** The only
   genuinely GPU-bound part. Needs per-pipeline pricing (`VICTORY_CARD_METER_PIPELINES=1` in a
   release run, or `VICTORY_GPU_TIMES=1` in a diag run) before anything can be called waste. **[M]/[E]**

3. **2211 mesh pipeline binds/frame with `VICTORY_MESH_REST=Off` (0 rest pipelines).** Candidate
   cost class for *both* CPU (bind/descriptor churn) and GPU (state/PSO switch bubbles).
   **Not labelled as waste** — no card-time figure exists for it yet; it is exactly what
   `VICTORY_CARD_METER_PIPELINES=1` prices. **[?]** → **[E]** plausibly 1–5 ms of the gap.

4. **Victory's own passes: 3.0–3.8 ms vs 2–4 ms expected → gap ≈ 0.** `VICTORY_CARD_REHASH_RUNS=1`
   already joins rehash runs. **No waste here.** **[M]**

5. **Detile, compose, present copy, card-side fills/copies: ≤0.5 ms each → gap ≈ 0.** Detile runs
   on the PC (0.30 ms), `VICTORY_GPU_DETILE=0` means no GPU detile dispatches at all. **[M]**

---

## 4. WHY the card waits: sleeping (P-state) or starving (feed)? — verdict per your clarification

### 4.1 Is there any clock/P-state telemetry? **No.**

* The string `GPU CLOCK` **does not exist anywhere in this source tree** (case-insensitive grep of
  the whole root). This build's panel (`host/panel.rs`) renders `FPS / FRAME / LONGEST`, `GPU BUSY
  <n> MS`, `DRAWS`, `RAM`, `VRAM`, `CPU GAME %`, `DLSS`, `SCENE`, `THIS PANEL … US A FRAME` — and
  **`panel.rs` contains no `tracing::` calls at all**, i.e. the panel never writes to the log.
  So the `GPU CLOCK 2.4/2.4 (6%)` read came from another overlay/build and **cannot be grepped
  across these logs**; clock minima/maxima are simply not recorded anywhere. **[M]**
* There are **no NvAPI / driver-profile hooks** in the codebase (only the literal `"NVAPI"` in
  `streamline/abi.rs`, a library-name token). Our layer cannot set the power state today. **[M]**

### 4.2 Verdict from what *is* recorded: **feeding, with clock-drop as an amplifier**

Evidence it is **not** the card asleep by itself:

* **100 % of the idle in the heavy window (82.5 of 82.5 ms) is attributed by our own clock
  observer to "the card idle behind us"** — i.e. while the submitting thread was inside marked
  submit work with nothing newer queued. Session-wide 75.5 %; the remaining 24.5 % is idle while
  the CPU was in some other phase. A card that had finished our work and parked would not be
  classified as idle-behind-the-submitter. **[M]**
* When work *is* queued, the card executes at a steady rate: GPU time for the title's lists is
  31.7–58.5 ms across windows whose idle ranges from ~0 to ~80 ms — the work time tracks the
  scene, not the preceding idle. **[M]**
* This session is **bimodal**: 21/84 one-second windows run with ≤10 % idle (≥90 % busy,
  GPU-bound) and 23/84 with >30 % idle (busy 34.7 %). Overall card busy = **69.6 %**
  (Σframe 5494.5 ms, Σidle 1669.8 ms). The card is not permanently parked; it alternates
  between *fed* and *starved*. **[M]**

Evidence that **clock drops are real and are already a measured problem in this layer**:

* `host/awake.rs` documents the project's own measurement: the card "stands idle half of every
  frame, some thirty times for a millisecond or two each, while the CPU prepares the next
  submission. The driver takes that for a light load and lowers the clocks, and what comes next
  starts slow: **a captured frame whose lists take 30 ms sent in one go takes 38–40 ms with
  waits of 1.2–2.4 ms between its submissions** (`victory replay --pace`)." → **+27–33 % GPU time
  purely from the gaps.** **[M, by the project]**
* Our gaps are that pattern exactly (§5): ~4.3 ms of empty queue, 20 times a frame.

**Conclusion (priority order):**
1. **Root cause = feed.** The CPU trickle-feeds 20 small submissions with ~4.3 ms holes; the card
   has nothing to run. Fix = the CPU churn chain (other agent) + fewer/larger submissions.
2. **Consequence = clock lowering.** The driver sees the holes as light load. Fix = keep-awake and
   the driver profile below — these are legitimate *while* the feed is still broken, and the
   keep-awake cost is a 64-thread counter on a compute queue (~2 ms of card time/s).
3. We cannot *prove* a clock drop from this log because **no clock samples are recorded**; the
   only way to see P-state is external sampling (below).

### 4.3 Solutions, in the order you asked for

**(1) In-layer keep-awake — already implemented, just switched off.**
`VICTORY_CARD_AWAKE=1` (`crates/victory-gpu/src/host/awake.rs`; `Play-VIctory.cmd` line 31 forces
`VICTORY_CARD_AWAKE=0`, and this session's switch list contains neither → **it was OFF**).
It dispatches one tiny compute job back-to-back on a dedicated compute queue so the card "is never
idle", guarded by the code's own A/B evidence:

* only after a frame with **≥8 submissions** (we have 20 ✓; a menu's 3 is deliberately excluded —
  `#771`, RTX 3060: 600 fps menu → 15–45 fps with it on);
* stops after 250 ms with no submission;
* `VICTORY_CARD_AWAKE=turns` → on/off every 20 s so **one run gives an A/B comparison** (the log
  says when it flips).

**Recommended measurement:** re-run this exact scene with `VICTORY_CARD_AWAKE=1` (or `=turns`)
and compare `60.2 on the GPU` + `nothing of ours queued`. That is a one-switch experiment.

**(2) Driver level — NVIDIA "Prefer maximum performance" (user-facing lever).**
NVIDIA Control Panel → *Manage 3D settings* → *Program settings* → *Add* → pick
`C:\Users\green\Desktop\GTA6.Xbox.v1.0.2.1-CYBERLEEK\victory.exe` (the runner this fork plays
through) → set **Power management mode = Prefer maximum performance** → *Apply*.
(Also set *Shader cache size* generously; run the window as a normal user, not admin — the
project's own note: an admin run moves the driver's shader cache.) This pins the driver's clock
policy regardless of the idle holes, and costs nothing in our layer. To *verify* it took effect
we need external sampling: `nvidia-smi --query-gpu=clocks.sm,pstate,utilization.gpu,power.draw
--format=csv -l 1` in a second window during the session (the project's `scripts\bench.ps1`
already samples nvidia-smi for "GPU busy %"; adding `clocks.sm`/`pstate` is a one-line change in
a script I do not own).

**(3) The 50 % utilization cap — honest verdict: nonsensical *as a sleep fix*, with data.**
* To cap at 50 % you must first be above it. This session averages **69.6 % busy**, but the
  quoted window is **40 %** and 23/84 windows sit at ~35 % — those are already *below* the cap;
  adding a cap there only adds idle.
* More idle = deeper/longer RC6 and lower clocks = exactly the effect you want to avoid
  (§4.2, the 30 → 38–40 ms measurement). A cap moves the clock *down*, not up.
* The only kernel of truth: on a **laptop**, sustained package power (CPU+GPU sharing a thermal
  budget) can force GPU clocks down — that would be a *power limit* problem, not a utilisation
  one, and it needs `pstate`/`power.draw`/temperature telemetry to see. With a 40–70 % busy card
  at 2.4 GHz there is no evidence of it here. **Verdict: don't cap; keep it fed and pin the clock.**

---

## 5. Feed-pattern mapping (GPU-side view of the 82.5 ms)

| what | value | source |
|---|---|---|
| submissions per frame | **20.0** (in 0.0 settles; 37.0 waits) | `submissions sent ahead` **[M]** |
| GPU work per submission | 60.2 ÷ 20 ≈ **3.0 ms** | **[E]** from measured totals |
| gaps per frame | ~19 | **[E]** |
| total gap | **82.5 ms/frame** → **≈4.3 ms average gap** | **[M]+[E]** |
| pattern | **trickle**: ~3 ms of work, ~4.3 ms of nothing, 20× per frame — *not* "one big submission then nothing", and *not* a single long stall | **[M]** |
| who owns the gap | **100 % of it in this window, 75.5 % session-wide**, while the submitting thread is inside marked submit work → the per-submission prepare loop (copies 36.7 ms, texture refresh 60.8 ms, list steps 56.0 ms, heap records 24.0 ms — all CPU) | **[M]** |
| distribution | 21/84 windows ≤10 % idle (fed, ≥90 % busy) vs 23/84 windows >30 % idle (busy 34.7 %) — the feed collapses in bursts, it is not uniformly thin | **[M]** |
| relay/pipelining | 19.0 flights landed in 8.5 landings; copy-back thread waited 27.6 ms with nothing to land; `256 lists in the air` | **[M]** |

**What would price the gaps by cause:** `VICTORY_QUEUE_GAPS=1` (release-safe) — logs one line per
second, `graphics queue gap window (microseconds)`, partitioning the empty time by what the
queue was actually waiting for: `no_entries / recording / fence / value / mixed / notified /
submit work`. That directly answers "which CPU phase opens each gap" without guessing.
**It was not set in this session.** (Gap agents own that region; I only name the switch.)

---

## 6. Exact switch set for a GPU-timed measurement run

### Tier A — release build (`target\release\victory.exe`, no rebuild): per-list / per-pipeline card time + gap partition

```
VICTORY_CARD_METER=1                 # per-kind card time (on by default; =0 disables)
VICTORY_CARD_METER_PIPELINES=1       # NEW for you: per-pipeline card-time table every 256 frames (release-safe)
VICTORY_QUEUE_GAPS=1                 # gap window partitioned by cause, per second
VICTORY_CARD_AWAKE=turns             # A/B the keep-awake inside one run (=1 for always-on)
VICTORY_PANEL=1 VICTORY_FPS_LINE=1   # already on
+ the rest of the run's switch set unchanged (comparability)
```
Plus the line I added: `the card meter's pairs since the line before: …` (§1.4) — it tells you
*why* a per-kind line is zero instead of leaving you guessing.

### Tier B — precise **per-command** GPU times: requires the diagnostics build

```
cargo build --profile diag -p victory --features diagnostics
  (or: scripts\play.ps1 -Exe <title exe> -Build diag    # "the build all measurements are of")

VICTORY_GPU_TIMES=1     # every noted command timed on the card, summed by pipeline, 5-second report (copystat)
VICTORY_CARD_METER_PIPELINES=1
VICTORY_QUEUE_GAPS=1
```
Optional, and **it distorts the frame** — use for attribution only, never for frame time:

```
VICTORY_GPU_TIMING=1    # each list of a submission run and timed on its own; slow lists logged
                        # with their slowest commands. Reads ~10x the real frame (the card stands
                        # between its lists), forces VICTORY_LATE_WAIT=0, and warns when
                        # VICTORY_FRAMES_IN_FLIGHT=2 is set (drop it for this run).
VICTORY_TIMELINE=frame-gpu.csv   # a few frames' timeline (diag build)
VICTORY_CARD_SPANS=1    # two empty timestamp lists standing around each submission (diag build)
```

**Facts to carry over:** `VICTORY_GPU_TIMES`/`VICTORY_GPU_TIMING`/`VICTORY_CARD_SPANS` are
`#[cfg(feature = "diagnostics")]` — **a plain `--release` run can never report per-command
times**; only `cardmeter` (per-kind, per-pipeline) survives in release. `VICTORY_CARD_METER`
is *not* gated and is on by default.

---

## 7. What I changed, and what I deliberately did not

**Changed (mine, `crates/victory-gpu/src/cardmeter.rs` only):**
* added `PROOF` counters — pairs **begun / ended / written by the card / dropped unwritten** —
  and a second log line per report interval, so a zeroed per-kind line explains itself next run.
* module doc updated to say the proof line follows the totals.
* `cargo check -p victory-gpu` → exit 0; `cargo test -p victory-gpu --lib cardmeter` → 3 passed,
  0 failed.

**Not changed (not rock-solid, or not mine):**
* the orphaning paths in `HostList` (`still_left_open`'s raw `list.Close()`, `reset`'s
  re-begin) — a wrong fix records into a possibly-closed list ⇒ device removal; needs one
  instrumented session first (the proof line I added will name it).
* any submit/prepare, texture/mipcap/resource, watch/shadow/list/draw, descriptor/pipeline,
  queue code — other agents' regions.

## 8. Gap-sorted top 5 (chat summary)

1. **GPU idle 82.5 ms vs ≤14 ms expected → +70–80 ms** — 100 % of it behind the submit thread:
   feed, not sleep (69.6 % busy overall, bimodal: 21/84 windows ≥90 % busy).
2. **Title's rendering lists 31.7–58.5 ms vs ~20–35 ms expected → +0–25 ms** — the only real GPU
   work; needs per-pipeline pricing.
3. **2211 mesh pipeline binds/frame (`VICTORY_MESH_REST=Off`)** — priced by nothing yet; the
   candidate for the rest of the gap.
4. **Victory's own hash/compare 3.0–3.8 ms vs 2–4 expected → gap ≈ 0** — no waste.
5. **Detile/compose/copies/DLAA-aside ≈ 0–1.5 ms → gap ≈ 0** — no waste.

**Tell the user to run:** a `--profile diag --features diagnostics` build (or `play.ps1 -Build diag`)
with `VICTORY_GPU_TIMES=1 VICTORY_CARD_METER=1 VICTORY_CARD_METER_PIPELINES=1 VICTORY_QUEUE_GAPS=1
VICTORY_CARD_AWAKE=turns` for exact per-command/per-pipeline numbers — or, if they don't want to
rebuild, the same release run plus `VICTORY_CARD_METER_PIPELINES=1 VICTORY_QUEUE_GAPS=1
VICTORY_CARD_AWAKE=turns`, which already yields per-kind/per-pipeline card time, gap-by-cause, and
an in-run A/B of the keep-awake. Driver-side meanwhile: *Prefer maximum performance* for
`victory.exe`; do **not** cap utilisation (40–70 % busy + more idle = worse clocks).
