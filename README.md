# Spyder — Xbox → Windows/NVIDIA translation layer (working tree)

The working source of **Spyder** (fork of *Victory*), the Xbox → Windows/NVIDIA
translation layer running the GTA6 Xbox build (`game_scarlett_master.exe`) on a
Windows PC with an NVIDIA GPU. Ships as **`spyder.exe`** (package name stays
`victory` so every `-p victory` build keeps working).

---

## Where this tree stands (2026-11-30)

**Everything up to and including the GPU's answer is built and proven.**
The shadow exam on real game traffic is coded and armed, waiting for its
first in-game session.

### Pipeline status

| # | Stage | Status |
|---|---|---|
| 1 | Game records requests → CPU (~63,757 calls/frame) | ✅ works, untouched (game's own code) |
| 2 | CPU captures → staging ring → gate → GPU | ✅ built + tested (guarded memcpy, idle/budget/cut-line gate) |
| 3 | **GPU translation** (the calculation) | ✅ built, **byte-identical to the CPU reference** in every test |
| 4 | GPU → CPU (fence-then-readback) | ✅ built + tested (fence-before-read enforced by the API) |
| 5 | CPU consumes results → command list | ⬜ not built — **Step B** (today's old CPU translator does this itself) |
| 6 | GPU renders | ✅ works today via the old path; renders *from our output* at Step B |

### The exam (Step A — shadow mode) — CODE IN, SESSION NOT RUN

Beside the real translator, every closed chunk also runs through the GPU
pipeline and is **byte-compared against the CPU reference**. The game reads
nothing we produce — observation only.

```
arm:  VICTORY_XLATE=1        (default OFF = today's build, bit-for-bit)
bar:  xlate-shadow: ... MISMATCHES 0, errors 0, dropped 0   ← forever
```

### The road

```
A. shadow exam (mismatch=0 on real traffic)   ← HERE: run a session
B. GPU output starts FEEDING the game         (CPU translator → fallback)
C. gate meets the real render queue           (idle/budget/cut-line, live)
D. late=0 across real sessions                (the deadline contract)
E. beta exe (spyder.exe packaged, zip shipped)
```

---

## What's done

### Fix campaign (2026-11-29/30) — 157+ labeled fixes (`// BUGFIX` / `// PERF`)
- **Crash classes eliminated:** sweep use-after-free (the `0x887A0006` GPU
  hangs), torn pipeline library (garbage-machine-code deaths), XOR garbage
  uploads (stale textures), UI_POOL startup crash, renderer stalls.
- **Input:** all 7 root causes fixed (controls-do-nothing, cursor lock,
  double-toggles, quick-tap loss…).
- **Upstream merge:** `.02 × .05` — 15 files, every hunk `// ADOPT`-judged;
  kept the 6 upstream fixes we never had, kept all of ours.
- **Memory caps (proven live):** `VICTORY_RAM_LIMIT_MB=20480` (shed + recover
  observed at 20.9 GB), `VICTORY_VRAM_LIMIT_MB=11512` (texture waiting
  19,241 → 222).
- **Texture/ATR:** mip ceiling on by default (`VICTORY_MIP_CEILING`,
  ~75% of 4K texels refused at 1440p), display reported at true 2560×1440,
  lazy-compare = 8, rehash default flipped.

### Performance
| Metric | Before | Now |
|---|---|---|
| Frame time | 138.6 ms (4–8 s in the disaster) | **65–105 ms** |
| GPU waits | 70 ms | **< 10 ms** |
| Process RAM | 13.6 GB (25.6 in disaster) | **10.8 GB, capped at 20** |
| Translation (CPU thread-time) | **491.8 ms**/frame | — (the GPU path replaces it) |

Goals: stable 30 fps (33.3 ms) · translation layer < 125 ms/frame ·
GPU-idle → ~0.

### The GPU translation pipeline (built this session, all in `crates/victory-gpu/src/xlate/`)
- **`staged.rs`** — gatekeeper staging ring: guarded memcpy into provably
  resident host-visible memory, byte-identical capture, never overwrites.
- **`mod.rs`** — the dispatch gate (`decide()`): idle-gated, 8 ms budget,
  run-to-completion quanta, 80% cut-line, protected tail — pure and
  unit-tested; per-frame counters (`late` must stay 0).
- **`highway.rs`** — the physical round trip: staging → compute → fence →
  readback, byte-identical (WARP fallback so tests never silently skip).
- **`rewrite.rs`** — **the calculation**: the address-rewrite kernel
  (per-chunk thread walks `[op|argc<<16 + args]`, mask table selects address
  args, binary search over the sorted title-VA → our-VA table, in-place =
  order preserved) + `rewrite_cpu`, the oracle it must equal byte-for-byte.
- **`shadow.rs`** — Step A: bounded queue (never blocks the title's
  recording thread), worker off the frame's cores, batched dispatch,
  GPU-vs-CPU byte-compare + tally compare, fail-soft, frame-line counters.

**Tests: `xlate` 19/19 (unarmed AND armed) · full crate 975/975 · check clean.**

### Benchmarks (release, RTX 5070 Ti Laptop, one frame = 63,757 requests)

| Measurement | Result |
|---|---|
| Raw lookup capacity (xlate-bench) | **0.093 ms** (launch-bound; ~5,300× the CPU path) |
| CPU reference (rewrite slice only) | 2.1 ms |
| GPU single dispatch (whole frame) | 7.2 ms |
| Fixed cost per dispatch | 0.33 ms (→ few, big quanta by design) |
| Full 4-leg loop (capture+gate+GPU+consume) | **19.6 ms** (was 91.8 before the quantum-sizing fix) |

### Infrastructure
- **Three trees:** `SAFE-B9449069` (frozen rollback) · `POKE` (GPU surgery,
  this work) · `ACTIVE` (this repo).
- **45 campaign reports** in `docs/sweep-reports/` (per-file findings, merge
  verdicts, GPU time breakdowns).
- Launcher/deploy scripts in the ops folder (`victory-slam.ps1`,
  `deploy-victory.ps1`, `frame-doctor.ps1`).

---

## What needs to be done (the future)

| Step | Work | Gate |
|---|---|---|
| **A** | Run the in-game shadow session (`VICTORY_XLATE=1`), read the frame line | `MISMATCHES 0, errors 0, dropped 0` — forever |
| **A2** | Swap the empty shadow table for the real address-map accessor | lookups proven on real addresses |
| **B** | CPU consumes the GPU's output (step 5 wiring); old translator becomes **fallback** | game looks identical · `late=0` |
| **C** | Idle-gate + budget + cut-line against the **real** render queue | quanta only in idle windows · budget never exceeded |
| **D** | Play sessions watching the deadline contract | `late=0` across real sessions |
| **E** | Beta: `cargo build --release -p victory` → `spyder.exe`, packaged like the stable zip | boots, plays, frame line green |

**Deferred, not forgotten** (cancelled mid-flight, re-dispatch on request):
core-lanes full build (P/E doctrine) · dashboard + F1 strip · CPU
translation profiler (phase split of the 491 ms) · churn stage-2 sorter.

**Known next optimizations** (designed, not built): thread-per-record via
prefix-scan (the 0.093 ms bench shape) · persistent staging (no per-quantum
Map/Unmap).

---

## Build & test

```sh
cargo build --release -p victory     # → target\release\spyder.exe
cargo test  --workspace               # full suite (975+ in victory-gpu)
cargo test -p victory-gpu --lib xlate # the pipeline's own tests
```

## Switches (kill switches — default OFF keeps boots safe)

| Switch | Default | Meaning |
|---|---|---|
| `VICTORY_XLATE` | **OFF** | arms the shadow pipeline (Step A) |
| `VICTORY_XLATE_BUDGET_MS` | 8 | GPU translation budget per frame |
| `VICTORY_XLATE_TABLE_MB` | 2 | anti-cache-thrash table cap (fits any card's L2) |
| `VICTORY_XLATE_SLOTS` | 4 | staging-ring slots (quanta sizing) |
| `VICTORY_RAM_LIMIT_MB` | 20480 | process RAM cap (proven shed+recover) |
| `VICTORY_VRAM_LIMIT_MB` | 11512 | card cap (proven 19,241 → 222) |
| `VICTORY_MIP_CEILING` | on | ATR texture ceiling (~75% cut at 1440p) |
| `VICTORY_THIN` | — | the thin recording path (see `list/thin.rs`) |

## Rollback

`VIctory-source-SAFE-B9449069` + `Victory-stable-B9449069.zip` are the
frozen floor: flip `VICTORY_XLATE` off for instant return to today's
behavior, or redeploy the stable zip. CI workflows stay local-only (PAT
scope); everything else is in this repo.

## Docs

- `docs/sweep-reports/` — the 45-report campaign corpus
- `docs/architecture.md`, `docs/bug-journal.md`, `docs/findings.md` — design
  and history
- `xlate-bench` (sibling project) — GPU capacity benchmark (`GPU-TEST.bat`)
