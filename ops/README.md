# Victory debug kit

Tools and docs for diagnosing `victory.exe` (Xbox "Scarlett" -> Windows GPU
translation layer) running `game_scarlett_master.exe` ("the title").

## Files

| File | What it is |
|---|---|
| `victory-watch.ps1` | **Full-session telemetry collector.** Captures every log line verbatim and distills bugs, load failures, slow frames and fps timeline into `victory-debug.log`; samples CPU/GPU/VRAM/disk to `perf.csv`; scrapes Windows event log errors; writes `manifest.json`; harvests crash dumps. |
| `victory_log_digest.txt` | Condensed digest of one report window from a real run (the reference sample). |
| `victory-log-review/01-log-explained.md` | Every victory log line translated to plain English. |
| `victory-log-review/02-performance-diagnosis.md` | What the reference run's numbers mean. |
| `victory-log-review/03-knob-reference.md` | `VICTORY_*` environment knob reference. |
| `victory-log-review/04-log-rewrite-spec.md` | Proposed modern rewrite of the log wording. |

## Collecting a debug session

Play the game through a bad scene while this runs:

```powershell
# Option A: let the collector launch victory (recommended)
powershell -ExecutionPolicy Bypass -File .\victory-watch.ps1 -Launch -VictoryExe .\victory.exe

# Option B: victory is already running with VICTORY_LOG_FILE pointing at a file
powershell -ExecutionPolicy Bypass -File .\victory-watch.ps1 -LogPath .\victory-run.log
```

Stop with Ctrl+C or close the game; the summary is always written.

### The script can be moved anywhere

`victory-watch.ps1` does NOT need to live in this folder. Move or copy it next
to `victory.exe` / the game if that is easier to launch from. It always
reports back to this kit folder (`C:\Users\green\Desktop\New folder`):

- output destination resolution: the kit folder first, then the script's own
  folder, then `%TEMP%\victory-watch` (override with `-OutDir <path>`);
- `victory.exe` and `game_scarlett_master.exe` are looked up next to the
  script and in the kit folder, whichever exists;
- every distilled event is ALSO printed to the PowerShell console live, so
  even if no folder were writable you keep the report in the window;
- each new run archives the previous run's files to `runs\<timestamp>\`
  (debug log, perf.csv, events, manifest, raw log, crash dumps) - nothing is
  ever overwritten.

### What gets collected

- `victory-debug.log` -- distilled events only:
  - `BUG`  ERROR/WARN lines, panics, `GPU device removed`, fatal errors
  - `LOAD` failed loads with non-zero counts: texture "memory not there",
    "held back for room", "passed over unmapped", "not all mapped",
    draws dropped "without a host pipeline" (shader/pipeline compile drops),
    indirect draws dropped, DLSS failures, "submissions refused", ...
  - `SLOW` report windows whose slowest frame exceeded the threshold
  - `FPS`  one line per ~1 s window: fps, ms/frame, draws, pipeline drops
  - `VRAM` the texture-queue room line each window (VRAM pressure)
  - `EVT`  new Windows event-log errors (GPU/TDR, disk, app crashes)
- `victory-raw.log` -- EVERY log line, verbatim, nothing filtered
- `perf.csv` -- 1 row per sample (default 2 s): CPU, free/committed RAM, disk
  read rate, GPU engine utilization (max + sum), dedicated VRAM, per-process
  CPU/RAM for victory and the game, log-line velocity
- `events.log` -- all new System+Application warnings and errors
- `manifest.json` / `manifest.txt` -- OS, CPU, GPU + driver version, RAM,
  SHA256 of both EXEs, all `VICTORY_*` env vars, run parameters
- `crash-dumps/` -- any WER dumps matching victory/the game from the last 12 h

### Useful switches

| Switch | Effect |
|---|---|
| `-FrameThresholdMs 35` | slowest-frame threshold (default 30; use 35 under a 30 fps cap, 20 at 60 fps) |
| `-MinFps 20` | windows below this fps are flagged (default 20; single-digit scenes will show as SLOW) |
| `-AllFrames` | keep every frame window in the debug log, not just slow ones |
| `-SampleSeconds 1` | perf sampling rate |
| `-Basic` | do NOT set the extra `VICTORY_*` diagnostic logging flags (pristine behavior) |

By default the launcher also sets `RUST_BACKTRACE=1` and the diagnostic
logging switches found in victory's binary (`VICTORY_TIMER_LOG`,
`VICTORY_GPU_TIMING`, `VICTORY_DSTORAGE_LOG`, `VICTORY_STREAM_NOTICE`,
`VICTORY_SHADER_CENSUS`, `VICTORY_POOL_STATS`, `VICTORY_FAIL_DUMP`) for
maximum detail. If a bug only reproduces with pristine settings, re-run
with `-Basic`.

### Parser self-test

```powershell
powershell -ExecutionPolicy Bypass -File .\victory-watch.ps1 -SelfTest
```

## VRAM flush + slam profile

`victory-slam.ps1` implements the streaming model: **everything pulled is
used, everything in VRAM is eventually used, and disk->RAM->VRAM becomes a
fast RAM->VRAM pump** (see `victory-log-review\05-real-run-analysis.md`).

Important: environment variables do NOT work - `victory play` deletes every
`VICTORY_*` env var at startup (`play.rs`, KEPT list). The launcher passes
everything as `--set NAME=VALUE` args, which outrank the F1 menu file and
survive "SAVE AND RESTART".

```powershell
powershell -ExecutionPolicy Bypass -File .\victory-slam.ps1            # full model (default)
powershell -ExecutionPolicy Bypass -File .\victory-slam.ps1 -DryRun    # show, don't launch
powershell -ExecutionPolicy Bypass -File .\victory-slam.ps1 -Profile slam   # load-urgency only
powershell -ExecutionPolicy Bypass -File .\victory-slam.ps1 -Profile flush  # eviction only
```

The `full` profile sets:
- PULL ONLY WHAT'S USED: `LEVELS_ON_DEMAND` (mips level-by-level),
  `TEXTURE_SAME` (skip redundant uploads), `TEXTURE_ONCE`
- FLUSH WHAT ISN'T: `SLOT_EVICT*` eviction + `TEXTURE_SWEEP`
- HOLD WHAT'S USED: `TEXTURE_HOT`
- FAST RAM->VRAM: `DSTORAGE_STAGING_MB=2048` (the binary's default effective
  size is 256 MB - it takes max(ask, floor); the knob raises the floor),
  `TEXTURE_STAGE_MB=4096`, `TEXTURE_STAGE_MS=32`, `WAIT_RESIDENT=1`
  (memory must be mapped, not just queued), `STAGED_ASK_ALL`, `ASK_EARLY`,
  `CATCHUP`, `UPLOAD_AHEAD`, `PRELUDE_UPLOADS`
- SPEND THE MEMORY: `TEXTURE_ROOM_PERCENT=90`, `KEEP_FREED=1`, with a RAM
  safety floor (below ~4 GB free, victory REFUSES uploads and shrinks the
  VRAM budget line - the observed failure mode)

The `SLOT_EVICT_*` percents are first guesses (undocumented in the binary) -
the after-run checklist in the script says exactly which log lines must
improve. Cutscene-preload is covered by the binary's own warmup pass (done:
`%LOCALAPPDATA%\victory\warmed\` exists) plus `PRELUDE_UPLOADS`.

## Known context

- The reference window shows a healthy 30 fps lock (33.3 ms median, GPU ~1%
  busy) -- the cap is the game's own pacing ("30 (THE GAME)" menu cap).
- Real-world symptoms reported: single-digit fps in some scenes, textures and
  shaders failing to load in others. Those map directly to the `LOAD`
  counters (texture queue starvation, pipeline drops) and to `perf.csv`
  (VRAM pressure, GPU spikes) -- bring the collected files back for analysis.
