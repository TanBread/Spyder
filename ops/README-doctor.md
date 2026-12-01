# frame-doctor.ps1 — the "why is my fps bad" answer machine

One self-contained PowerShell 5.1 script (no external modules) that captures a
profiling run of `victory.exe` and turns it into a plain-English
`report.md`: where every millisecond of every frame goes, ranked, correlated,
with a verdict and a fix.

## Modes

```powershell
# 1. play + capture + auto-report (stock launcher flow)
.\frame-doctor.ps1 -Run
.\frame-doctor.ps1 -Run play --res 4k          # launcher args pass through

# 2. analyze (default when a doctor run dir exists: picks the newest one)
.\frame-doctor.ps1 -Analyze
.\frame-doctor.ps1 -Analyze -RunDir .\doctor\20261129-054300

# A/B against an earlier run: per-bucket deltas
.\frame-doctor.ps1 -Analyze -RunDir .\doctor\20261129-054300 `
                       -Baseline .\doctor\20261128-201500

# 3. parser self-test on synthetic data (no game needed)
.\frame-doctor.ps1 -SelfTest
```

Every mode ends by printing the report path (`REPORT: <path>`).

## What `-Run` does

- launches `C:\Users\green\Desktop\GTA6.Xbox.v1.0.2.1-CYBERLEEK\victory.exe`
  (stock flow: bare `victory.exe` = `victory play`; args are passed through),
  with `VICTORY_PROF=1`. Because `victory play` scrubs every `VICTORY_*`
  env var except its KEPT list (play.rs), the profiler switch is also passed
  as `--set VICTORY_PROF=1`, which survives the scrub;
- samples system perf every 2 s to `perf.csv` — CPU%, GPU engine utilization
  max/sum, dedicated VRAM, free/committed RAM, disk, per-process CPU/RAM,
  log velocity (the same counters `victory-watch.ps1` uses);
- tails the console + play log (ANSI stripped: `\x1b\[[0-9;]*m`) into
  `play-log.txt`, distills slow-frame / fps / bug lines into
  `doctor-debug.log`, and copies the real play log from
  `%LOCALAPPDATA%\victory\logs\` when the run ends;
- copies the profiler's windowed captures
  (`%LOCALAPPDATA%\victory\prof\frame-profile-*.csv`) into the run dir;
- writes `manifest.txt`, runs `-Analyze` automatically, prints the report path.

Everything lands in `doctor\<timestamp>\` under the script's folder.

## The profiling data (windowed captures)

The profiling backend writes **windowed captures**: every ~15 s, a 3 s slice
of complete per-frame rows at 0.01 ms resolution (`frame_no`, `timestamp`,
`frame_ms`, ~20 scoped CPU buckets, `gpu_busy_ms`, counters), with a
`window_id` column and `# window <n> began at <ts>` comment rows. Gaps
between windows have no rows.

`frame-doctor.ps1` slices the CSV by `window_id` (falling back to timestamp
gaps > 10 s if the column is missing) and reports per window and per frame.
Columns are matched **by header name** — extra or missing columns are fine.

## report.md contents

1. **Glossary** — every column used anywhere in the report defined in one
   plain-English line ("waiting_for_flights = CPU doing nothing: waiting for
   the GPU to finish earlier work it must not disturb", ...). Zero vagueness.
2. **Window timeline** (primary view) — one row per capture window:
   frames, frame mean/median/p95/worst, slow counts, a per-window phase
   (GPU-BOUND / DEPENDENCY-BOUND / CPU-BOUND / MIXED), and top buckets.
   Plus a per-window bucket median matrix and a full per-window
   mean/median/p95 bucket appendix — "average over the last 3 seconds,
   every 15 seconds" with millisecond-precise backing data underneath.
3. **Frame-time distribution** — mean/median/p95/p99/worst, counts over
   75 ms and over 100 ms.
4. **Ranked buckets** — mean and p95 ms per CPU bucket over slow frames
   (frame_ms > 75) vs fast frames: "this is where the ms go".
5. **Worst frames** — top 10 frames with their dominant bucket, bucket sum,
   gpu_busy and queue_waiting.
6. **Correlations** — queue_waiting vs frame_ms and gpu_busy_ms vs frame_ms
   (Pearson r): GPU-bound or CPU-bound per phase.
7. **Counter trends** — submissions / draws / dropped / queue_waiting per
   window with first→last deltas.
8. **Between-window gaps** — slow stretches from the play log's `frame times:`
   lines that fall BETWEEN capture windows are listed, so nothing hides in
   the gaps (the 3 s slices do not cover everything).
9. **System perf** — CPU/GPU/VRAM/RAM peaks from perf.csv.
10. **Verdict** — the GPU-bound vs dependency-wait rule evaluated explicitly
    with the measured numbers:
    - `waiting_for_flights > 50% of frame AND gpu_busy_ms > 50% of frame`
      → **GPU-BOUND: reduce GPU load (DLSS quality / lower res)**
    - waits high but gpu_busy low
      → **DEPENDENCY-BOUND: scheduling fixes**

    then per-bucket findings as bullet rules:
    `X ms/frame in <bucket> (NN% of frame) - <what it is> - likely cause: ...`
    using the known-cause cheat sheet (waiting_for_flights = GPU-bound;
    list_steps_refresh = coherence copy tax, 37 submissions / refresh asks;
    heap_records+sweep = sync/sweep churn; write_watch = write-watch asks;
    gpu_busy = real GPU load, DLAA native 1440p; submissions = submission
    overhead).
11. **Baseline A/B** (with `-Baseline`) — per-bucket mean deltas with
    better/worse verdict lines.

## Self-test

`-SelfTest` builds a synthetic **windowed** frame CSV (10 frames, one slow
187 ms frame, two capture windows 20 s apart), a play log with one slow
stretch inside a capture window and one BETWEEN windows, and a perf CSV —
then runs the real analyzer over it and asserts the report contains the
glossary, the window timeline, the GPU-BOUND verdict, and the
between-window gap note. It also verifies window slicing by `window_id`
and by timestamp gaps. Outputs go to `%TEMP%\frame-doctor-selftest\`.

## Parameters

| Parameter | Effect |
|---|---|
| `-Run` / `-Analyze` / `-SelfTest` | mode (default: `-Analyze` on the newest run dir) |
| `-RunDir <dir>` | doctor run dir to analyze |
| `-Baseline <dir>` | earlier run dir for A/B deltas |
| `-VictoryExe <path>` | victory.exe to launch (default: the game-folder one) |
| `-GameArgs ...` | passed through to victory.exe |
| `-SampleSeconds 2` | perf sampling rate |
| `-SlowMs 75` / `-StallMs 100` | slow / stall thresholds |
| `-OutRoot <dir>` | root for `doctor\<timestamp>\` run dirs |
