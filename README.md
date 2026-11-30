# Victory — Xbox → Windows translation layer (working tree)

The working source of **Victory**, the Xbox→Windows/NVIDIA translation layer,
running the GTA6 Xbox build (`game_scarlett_master.exe`) on a Windows PC with
an NVIDIA GPU. This tree carries the full fix campaign of 2026-11-29/30:
**157+ labeled fixes** (`// BUGFIX` / `// PERF` throughout), the merged best of
upstream `.05`, and the performance campaign toward a locked 30 fps.

## State of this tree

- **Shipped build:** `B9449069` — tested at 65–105 ms frames, RAM capped
  (`VICTORY_RAM_LIMIT_MB=20480`), VRAM capped (`VICTORY_VRAM_LIMIT_MB=11512`),
  waits < 10 ms (frames-in-flight), display reported at true 2560×1440.
- **Goals:** stable 30 fps (33.3 ms) · translation layer < 125 ms/frame
  (from 491 ms) · GPU-idle → ~0 · texture flicker class eliminated.
- **All tests green:** victory-gpu 956+, victory-shader 465, victory-hle 431,
  victory-formats 85 (see `cargo test --workspace`).

## Build & test

```sh
cargo build --release -p victory     # the game exe
cargo test  --workspace               # full suite
# deploy script copies target\release\victory.exe over the game folder
```

## The performance campaign (20-step plan, active)

1. **Core lanes** — P-cores = latency-critical only (spread ~6/8), E-cores =
   bulk across all 16, exclusive typing, no hyperthreading (24c/24t),
   dstorage E-only (start 16 workers, +4 steps). "One thing, one core type."
2. **Translation profiling** — split the 491 ms/frame (63,757 API requests ×
   7.8 µs) into phases; fix only the top cost centers.
3. **GPU translation** (design complete, gated on 2): idle-time compute on
   staged chunks — deadline rule `late=0` (CPU translator = guarantee),
   run-to-completion quanta, early-frame territory + 80% cut-line, L2-resident
   address tables (per-card budget, conservative default). Measured capacity:
   **full frame's 63,757 requests = 0.093 ms on an RTX 5070 Ti Laptop**
   (see `xlate-bench` sibling project) — ~5,300× the CPU path.
4. **Texture ceiling (ATRs)** shipped: 4K-authored chains cut ~75% at 1440p,
   mip ceiling derived from the live output, `VICTORY_MIP_CEILING=0` escape.

## Campaign reports

`docs/sweep-reports/` — the full 28-report analysis corpus of the fix
campaign (per-file findings, merge verdicts, the `.02×.05` merge plan, GPU
time breakdowns).

## Operational trees (outside this repo)

- `VIctory-source-SAFE-B9449069` — frozen known-good snapshot (rollback point)
- `VIctory-source-POKE` — GPU-translation surgery sandbox
- Launcher/deploy/frame-doctor scripts live in the ops folder
  (`victory-slam.ps1`, `deploy-victory.ps1`, `frame-doctor.ps1`).
