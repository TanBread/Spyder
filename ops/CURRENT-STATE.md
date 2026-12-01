# CURRENT STATE — post-compaction handoff (2026-11-29 ~12:30)

## NAMING SCHEME (locked 2026-12-01) — use these codes in all commits/docs

`<number><letter>`: **number = phase (kind of work), letter = the step or
iteration within it.** A major release moves the number up and restarts the
letter at A (never a bare number — always `5A`, not `5`). Letters run A–Z
within a phase: they count build steps during development AND post-release
fix batches alike (4A released → its fix rounds are 4B, 4C, …). No dot
versions, ever.

| Phase | Meaning | Pieces |
|---|---|---|
| **1** | Foundation (build the road) | 1A shadow · 1B wire · 1C oracle + window format — all done |
| **2** | GPUT (GPU does the translation) | 2A consumer contract ✅ · 2B the flip ✅ · 2C coverage · 2D feed coalesce + idle gate · 2E execute-indirect offload |
| **3** | Proof (bugging & testing) | 3A deadline (`late=0`) · 3B memory stabilization (the leak report's pass) · 3C cross-machine soak |
| **4** | Ship | 4A beta exe (its later fix batches: 4B, 4C, …) |

Old → new (total mapping; old names live only here): `A→1A · B1→1B · A2→1C ·
2B→2A · 2C→2B · 2C.1→2C · 3C→2D · 3B→2E · D→3A · E→4A`.
Rules: a piece never changes its code; a phase opens only when the previous
one closes; the parked memory/VRAM pass is **3B**.

## Where things stand
- GAME RUNS on `C:\Users\green\Desktop\GTA6.Xbox.v1.0.2.1-CYBERLEEK\victory.exe` =
  **pristine .29.02 source build** (14.9 MB, built 11:14) + launcher band-aid.
  Source tree: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02` (agents have
  been FIXING IT IN PLACE — ~138 fixes labeled // BUGFIX // PERF across 61 files,
  NOT yet rebuilt/deployed).
- Launcher: `C:\Users\green\Desktop\New folder\victory-slam.ps1` = plain flow
  (one-time preload -> play) with `--set VICTORY_NATIVE_SIZE=2560x1440` +
  crash band-aid `--set VICTORY_SWEEP=0 VICTORY_TEXTURE_SWEEP=0 VICTORY_SLOT_EVICT=0`.
  REMOVE band-aid after the integrated build deploys.
- Preload DONE (warm-done.txt; 54,983 shaders / 1,148 MB library). Library
  `host-pipelines.bin` was renamed .bak-crash3 (E_INVALIDARG crash trail; rebuilds).
- Crash history: 3x GPU device-removed (0x887A0006) + 1x UI_POOL start crash.
  UI_POOL root cause FIXED in source (DPI monitor_size + PR #2060). GPU-hang
  producers fixed in source: sweep UAF (resource.rs busy flag), XOR garbage
  uploads (texture.rs), illegal gpudetile dispatch, shader rendezvous hang
  (lower.rs), RT writeback race (dxr.rs). PIPELINE-LIBRARY CRASH SOLVED
  (follow-up ses_dd73e57ddffe1Te1dK2Tx0Cftx): root cause = TORN ENTRIES AT SAVE
  (loads ran during Serialize; name region survives -> E_INVALIDARG "found but
  garbled", payload garbles -> driver gets garbage machine code -> 0x887A0006
  DEVICE_HUNG 7s later). Fixed in library.rs/known.rs: hold_for_save on by
  default + bad-entry memory + poison guard (>=4 bad => quarantine file to
  host-pipelines.bad at exit) + known.rs keeps mask bit (that's why -mask
  variants never prewarmed). ONE half left in pipeline.rs (owner notified in
  report): host_pipeline_masked never adopts/notes its twin.
- User reports: input bug (7 causes fixed across input+menu agents), cursor lock
  fixed, slow-mo = frame-tied world logic (known, #775).

## The sweep (28 agents on .29.02, reports in victory-source-reports\2902\)
FINALIZED (25): host, core-pe-game, texture-tiles, pipeline-cluster, emit-lower,
shadow, draw, gpudetile-compilemem-fetchmem, resource, faces-prompts-stats,
cardsteps-queue, dxr-alias-heaphooks, apps-launcher, pools-inplace, watch,
input-kernel-hle, indirect-list, descriptor-host, display-menu-frame,
gpu-misc-thin, emit-core-bitcode, loader, shader-ir-structure, hle-modules,
formats. TEST STATE: all pre-existing failures cleared (translator-key,
shared_scratch flaky bench, bcpack oracle). Suites green per-area.
OUTSTANDING: xmem-dstorage (2 xmem tests failing = theirs), gpu-root-remainder
(device vtable 0x1c8/0x218 PSO holes), replay-capture (verification loop),
SPECIAL OP: view-clamp scheme B (descriptor\host.rs + emit\shader.rs - the
638k-wrong-descriptor-band fix).

## POST-COMPACT AUDIT (13:00) — verified, nothing lost
- Fixes in source: 106 BUGFIX + 33 PERF = 139 across 62 files (recount; grew
  when the pipeline-library fixes landed). Reports: 27 in 2902\.
- NEW FIX BY HAND (orphaned host.rs refactor): `let mut timing` shadowed
  `fn timing()` -> 5 errors under --features diagnostics (invisible in default
  tests; static >1h). Renamed to `timing_run` (BUGFIX label). Both default and
  diagnostics victory-gpu builds now compile. This UNBLOCKS the replay agent's
  diagnostics test loop.
- xmem agent: ALIVE, actively editing modules\xmem.rs (12:59). victory-hle lib
  currently has its in-flight compile errors (release_freed / spare /
  window_base) — LEAVE ALONE until it reports.
- Scheme B agent (ses_dd7079a1dffeHn9EAZJolDBM1r): no file writes since
  dispatch; status-pinged at 13:00. Report has no "SCHEME B IMPLEMENTED".
- gpu-root-remainder: report looks FINAL (incl. env switches VICTORY_PSO_PROXY,
  VICTORY_AFFINITY=0|1|all) — completion msg likely lost in compaction.
- SETTINGS CHANGED BY USER via F1 menu (their choice, matches DLAA preference):
  VICTORY_MENU_DLSS=dlaa, VICTORY_MENU_FRAMEGEN=0 (was quality/2 earlier).
- Deployed exe intact (15,652,352 B, built 11:14). Launcher band-aid switches
  still present (remove at integration). Backups intact.

- xmem agent: DONE (13:0x) — 431/0 victory-hle. "27 GB of 13.5 GB" stat bug,
  34 GiB commit peak (pages now recycled, VICTORY_XMEM_SPARE_MB), dstorage pool
  starvation, E-core worker landing, remapping-lock stall — all fixed.
  Report: xmem-dstorage.md (28th).
- compose.rs upstream test bug FIXED BY HAND: bgrx_plane_selects_a_typed_view
  expected SRGB->SRGB view, contradicting view()'s own doc+impl (byte
  passthrough). Never ran before (diagnostics-gated + build broken). Verified
  against pristine zip: upstream ships the disagreement. Test now matches the
  documented contract (5/5 compose tests green).
- REPLAY AGENT DONE: 996/1059 diagnostics incl. all replay/capture.
- FLAKE FIXED BY HAND (#141): places_written_after_sending_are_learned failed
  under parallelism (allocator recycled sibling test's buffer; stale global
  late::PAGES marks judged the fresh one). Added #[cfg(test)] late::forget +
  clear at test start/end in both tests.
- *** ALL TESTS GREEN *** victory-gpu: default 923/0, diagnostics 997/0
  (1059 total). victory-hle 431/0. victory-shader 463/0. victory-formats 84/0.
  Nothing red anywhere in the tree as of 13:2x.

## BUG HANDLING BY HAND (13:1x-13:3x, while agents finish)
- #142 queue.rs Written::From arm: fence wake + fence::written skipped —
  a late_size_copy on a fence VA hung waiters forever. Fixed (+unsafe block).
- #143 pipeline.rs host_pipeline_masked: -mask twin now adopt()ed,
  known::note()d and early()ed like hand_out does — enters the book, next
  runs prewarm it (kills the "slow compiles before death on -mask" class).
- #144 pipeline.rs shader() dedup: key now (hash, stage) not hash alone —
  same bytes under two stages no longer share one Shader with a lying stage.
  Test added: the_same_container_under_two_stages_is_two_shaders.
- All three were flagged in reports with no remaining owner. victory-gpu
  currently does not compile ONLY because scheme B is mid-restructure of
  HostHeap (descriptor\host.rs first_dynamic) — expected, theirs.

## INTEGRATION COMPLETE (14:32) — GAME IS LIVE TO TEST
- Build: cargo build --release -p victory, 55s, clean (workspace tests ALL
  GREEN first: 926+428+464+84+... zero failures).
- DEPLOYED: new victory.exe (15,759,360 B, SHA256 E0A5F219C57669A9...) to the
  game folder; victory-stock.exe backup preserved there + original in kit.
- Launcher (victory-slam.ps1) FINAL: band-aid switches REMOVED (sweeps run
  again — crash producers fixed at source), 1440p pin kept. BUG #145 found &
  fixed here: preload line passed NO game path -> silently failed every launch
  ("no paths given"); now passes the exe's folder. preload-done.txt marker
  written (14:32) after successful warm.
- RE-WARM DONE: full cold retranslation + pipeline build in 756 s (12.6 min —
  ~10x faster than before, thanks to emit-core retry-ladder + structure.rs
  quadratic fixes). Library: 805 MB, 5,547/5,680 pipelines (133 skipped by
  RAM crunch OOM 0x8007000E with 15+ parallel make workers on 32 GB — the
  documented VICTORY_PIPELINE_WORKERS pitfall). Fill pass (--jobs 4) running
  in background to top those up.
- FINGERPRINT NOTE: scheme B changed translation keys -> old cache ignored;
  future exe builds or driver changes need one re-warm again (rig-launcher.md
  documents this).
- User testing now via desktop shortcut 'GTA6 - Victory tuned.lnk'. Murder
  route; frame-doctor.ps1 -Run for measurement after.

## PERFORMANCE GOAL (user, 23:0x) — next workstream after stability redeploys
- Cutscenes: sub-50 ms average frame time (20+ fps)
- In-game: sub-75 ms average
- Current measured: <100 ms avg, 10-20 fps cutscenes (stable) on rolled-back build.
LEVERS (in expected impact order):
1. VICTORY_FRAMES_IN_FLIGHT=2 port from .28.03 tree (overlap CPU/GPU) — structural
2. DLSS quality vs DLAA decision (DLAA = native 1440p = max GPU load; user
   chose DLAA in F1; DLSS quality renders ~960p internal = the single biggest
   GPU-side lever; USER'S CALL — do not change settings behind their back)
3. Frame generation 2x (user's original spec had it; currently FRAMEGEN=0 in
   victory-settings.txt; panel showed FRAMEGEN ON though — verify)
4. govern.rs frame-time governor + prof.rs windowed profiler ports (.28.03)
5. Saturate-all-threads profile (user asked earlier; E-cores for throughput)
6. Already-in-build wins will show once the fixed build deploys (per-draw
   waste, hitches, lock funnels, ambient gather multiplier etc.)
- Measurement: frame-doctor.ps1 windowed runs + murder route, numbers only.

## FLICKER FIX DONE (23:5x) — in tree, safe to build
- Queue-texture race fixed BOTH layers (keep-supersede no longer cancels
  buffered writes; apply() verify-correct). Tests pin it.
- coordinate() XOR gap fixed (GF(2) inversion, round-trip all mips both
  consoles) — 85/0 formats.
- Recheck-exhaustion permanent-stale fixed (draw.rs: schedule never ends).
- take_kept dangling descriptor: HELD w/ design (exposed band already closed
  by scheme B; correct fix = null at bury w/ generation guard — see
  texture-pipeline-followup.md). Recommendation: VICTORY_PAINTED_EVERY=4..8
  in play profile.
- victory-gpu 928/1 (compilemem parallel flake, passes alone), formats 85/0.

## COMPILE STARVATION (the gray cutscene) — agent ses_dd7079a1dffeHn9EAZJolDBM1r working
- Evidence: play log 232744 — untranslated=3 (translation FIXED), but process
  13.6 GB private / commit left 2.7 GB -> memguard put off 2,019 compiles,
  1,427 pipelines never made (922 MESH = gray cutscene), re-attempt storms =
  seconds/frame. Warm mystery: 58,552 of 88,586 book entries "have no host
  pipeline" (stale 00:56 book? warm should default --used semantics?).
- THE deploy = starvation fix + flicker fix + banked fixes together.
- User plays on ROLLED-BACK morning build meanwhile (best state: <100ms avg,
  10-20fps cutscenes, flicker present).

## FINAL DEPLOY IN FLIGHT (00:0x) — starvation + flicker fixes landed
- Starvation root causes FIXED (agent ses_dd7079a1dffeHn9EAZJolDBM1r):
  (1) warm ran WITHOUT play-profile switches -> different translations/names
  -> 58,552 "no host pipeline"; play::apply_switches() now covers warm/
  preload/translate-warm. (2) plain warm never filled host-pipelines.bin
  (driver cache is per-program; run reads the LIBRARY) -> warm ends with
  into_library + defaults --used. (3) put-off storm: lone compile goes ahead
  when room (size+256MB); FIRST_GUESS 1GiB->512MB; put-offs not failures.
  Commit verified bounded (24.3 GB peak; census overcounts file-backed).
  Tests: gpu 929/0, shader 465/0 (untranslated=3 holds), app 87/0.
- Flicker fixes IN (queue race both layers, XOR GF(2) invert, recheck
  exhaustion). Take_kept dangling descriptor held w/ design.
- LAUNCHER FINAL-FINAL: band-aid OFF (sweep UAF + torn saves fixed at source;
  re-enable instructions left in comments), added --set VICTORY_PAINTED_EVERY=4.
- PENDING SEQUENCE: build (bg sh_229c6d393001pP2JoXVBbsocaY) -> deploy ->
  victory warm (now with play switches + library fill) -> GO to user ->
  murder route + frame-doctor measurements toward sub-50/75.

## PERF BASELINE MEASURED (00:5x, user on wall power, murder route, new build)
- GPU BUSY 115.1 ms | WAITS FOR GPU 70.4 ms | settled ~10fps (~100ms) |
  DRAWS 4,283 DROPPED 513 (decaying) | flicker residue present
- USER'S BIG NUMBER: kill the WAITS (70.4ms) -> frames-in-flight=2 port is
  running (agent ses_dd60b8e8bffe2115e5605I57Ls; old tree .28.03 workstream ->
  new tree; success = panel "WAITS FOR GPU" -> ~0). Then saturate-all-threads,
  then DLSS-quality call.
- Sub-50 cutscene / sub-75 in-game targets; FIF=2 alone takes ~185ms -> ~115ms.

## PERF BASELINE — USER'S CORRECTED FRAME MODEL (01:2x)
- Frame-to-frame: 75-200ms (~100 avg). GPU render alone: 10-100ms (~50
  typical). WAIT: 30-120ms (often as big as the render!). Panel GPU BUSY
  115.1 was a peak snapshot, not the average.
- Math: texture ceiling (50 -> 25-35 render) + frames-in-flight (30-120 wait
  -> ~0-10) = ~30-50ms frames = SUB-50 stretch achievable.
- PRIORITY 1 (user, explicit): texture resolution ceiling — 4K-authored Xbox
  assets vs 2560x1440 output = up to 2.25x invisible texels (worse at smaller
  footprints). Agent ses_dd5f88ed6ffez07MJTX92Go7Zs has AGGRESSIVE mandate
  (1080p-class textures acceptable per user; LOD guard; mip ceiling at
  upload; VICTORY_MIP_CEILING=0 escape). Success bar: GPU ms down materially,
  VRAM 11.0/10.9 under budget.
- Parallel: FIF port (ses_dd60b8e8bffe2115e5605I57Ls) + library rewrite
  (ses_dd73e57ddffe1Te1dK2Tx0Cftx) — all three converge in one deploy.

## USER RULE (01:3x): ZERO on-the-go translation during play
- Everything translated BEFORE play (full preload of all ~55k shaders, not
  just --used warm). Residual on-the-go = rare first-time pipeline makes
  (~15ms w/ driver cache) only. -mask twins return to disk after the airtight
  library lands.
- DEPLOY SEQUENCE UPDATE: after the texture-ceiling/FIF/library deploy ->
  run FULL `victory.exe preload <game folder>` (now applies play switches via
  the fixed apply_switches) -> write preload-done.txt marker -> GO.

## LOOP AUDIT (cancelled by user, one finding recorded)
- Game path loops all event-driven/deadline-bounded (fence/queue, dstorage,
  xmem, audio, sweep, pacing) - clean.
- FINDING: timeline/record.rs sample() busy-spins the rest of each 250us
  window at 4kHz samples = up to 1 core while diagnostics recording runs.
  Diagnostics-only (zero play cost) BUT pollutes CPU-side measurements -
  account for it in Frame Doctor runs (or sleep the tail).

## MERGE REVIEW — VERDICTS ROLLING IN
- fold.rs: ADOPT THEIRS (VICTORY_WAVE_FOLDED last_resort gate = translates
  the 3 wave64 computes we could not -> their comment names "foliage
  flickered from empty shader cache" = OUR untranslated=3 class = flicker
  source gone). Our vgpr_base saturating fix still needed (they have that
  bug). Integration note: extend translation cache key to cover last_resort().
- PENDING: watch(536!), xmem, descriptor-host, shadow, menu, emit-mod,
  texture, host, apps, safecopy, send, warm + grand MERGE-PLAN.md.

## BIG DELIVERABLES LANDED (post-review resumes)
- LIBRARY VAULT (library.rs rewrite): opaque ID3D12PipelineLibrary DELETED;
  per-record atomic files with key+checksum+re-derived-key verification;
  torn bytes can never reach the driver; self-healing replaces; twins off
  disk (VICTORY_LIBRARY_TWINS=1 escape); VICTORY_LIBRARY=0; poison guard
  kept; regression test flips every byte at every offset (never verifies).
  .05 pipeline/ byte-identical = no conflict. Follow-up: library_there
  is_file() -> vault directory (dispatched).
- FRAMES-IN-FLIGHT: VICTORY_FRAMES_IN_FLIGHT=2 WORKING (8 sites). Includes
  the send-own poison-pill guard (SEND_OWN=0 ignored at FIF=2). Sync loop
  kept byte-identical to .05 = merge-clean. Tests 926/0 + 465/0.
  LAUNCHER LINE at deploy: --set VICTORY_FRAMES_IN_FLIGHT=2
- STILL RUNNING: texture ceiling (priority 1), watch.rs verdict (last),
  grand MERGE-PLAN.md.
- Court score: 12/13 delivered (all verdicts "best of both" pattern).

## USER FEATURE REQUEST (keep!): ATR SLIDER IN THE F1 MENU
- Texture ceiling quality = a PLAYER setting in the F1 menu ("Texture
  Quality"), mapping to VICTORY_MIP_CEILING_SCALE (0.25-1.5).
- Pipeline: menu.rs entry -> victory-settings.txt (VICTORY_MENU_MIP_SCALE?)
  -> applied at launch like other menu settings.
- TIMING: after ATR (mipcap.rs) lands AND the merge completes (menu.rs is
  a merge file). Menu rules: minimal, player choice only, always works.

## ATRs (texture ceiling) DONE (18:2x) — THE BIG W DELIVERED
- mipcap.rs + base_level/first_kept clamping + structural LOD guard (SRV
  MostDetailedMip/ResourceMinLODClamp shift), static per session (frozen at
  first present from swap-chain size = OUTPUT-DERIVED AUTOMATICALLY).
- Numbers: 4K chains 75% dropped (4x), 8K 16x, 1440p/1080 assets protected.
  Texture VRAM+uploads ~3-4x down on 4K class (8GB->~2GB) -> VRAM under
  budget, "no room; they wait" starvation ENDS.
- Switches: VICTORY_MIP_CEILING=0 off (default ON), _OUTPUT=WxH override,
  _SCALE 0.25-1.5 (F1 slider queued). XOR/STAGING/movie_plane landmines
  defused; flicker fixes intact. Tests: gpu 933/0 x4, formats 85/0, release
  clean. New per-run status line for before/after measurement.
- v1 limits: tiles path not cut (not user's config), no-mip kept whole
  (GPU downscale = v2), pre-first-present copies whole (counted).
- Merge agent CLEARED to fold texture.rs as the final step.

## USER STRESS PRINCIPLE (record): SPIKE PROFILE
- "Test everything as if way overfilled — the game WILL slam way too high
  then come back down. Be ready for those." Relay-attached to churn (room
  cap) + card-steps (heap sync). APPLY AT FINAL VERIFICATION too: the Frame
  Doctor murder-route run must include a scene-transition spike moment and
  watch shedding + recovery (19,241-waiting class must never outlive a spike).

## STATUS SNAPSHOT (post-audit, ~21:0x)
- MERGE COMPLETE (15 files, ADOPT labels, 939->945/0 tests as agents land).
- LANDED: retire-worker (mine: bury drops 29.65ms off landing thread, host.rs);
  ATR meter rebuilt (honest 75%, dead-hook alarm, barred counter); GPU forensics
  (idle=feed problem 100%; hash/compose/present gap=0 healthy; cardmeter proof
  line; 50% cap rejected); card-steps (fast path healthy; make_waiting 63.5ms
  in-lock MISLABELED spike found -> clamp design handed to submit agent).
- LAUNCHER ARMED: FIF=2, RELAY_TIMING=1, CARD_METER(+PIPELINES), QUEUE_GAPS=1,
  CARD_AWAKE=turns, PAINTED_EVERY=4, band-aid off. USER ACTION GIVEN: NVIDIA
  prefer-max-performance for victory.exe.
- RUNNING: submit-widen (trickle proof + core rules + clamp design), churn/VRAM
  (11512 cap + keep-hot + sorter + admission intel 112675 index-picked), list
  translation (63757/495ms), mesh binds (2211), hash/write-watch/present
  (verification). MY QUEUE: item C renderer port (2 refusals "not one stretch"),
  item B ~190 unexplained dropped draws.
- ATR SURPRISE: it WAS working (75% real cut); the old meter lied + I mispaired
  lines. Arrays/cube/MSAA = barred (unreachable, counted now).
- FINISH: build -> tests -> deploy -> full preload -> GO -> read self-diagnosing
  rig -> kill named gaps -> sub-50 cutscenes / sub-75 in-game.

## NEW GOAL (user, 23:0x): STABLE 30 FPS = 33.3 ms EVERY FRAME — that's it
- WAITS GOAL ACHIEVED: user reports GPU waits frequently under 10 ms ✅
- Frame split today (65-105ms): prepare 32-48 (target ~15-20 via core lanes +
  translation micro-opt), GPU 15.7-40 (heavy-scene 40ms moments = the residue;
  card-meter armed; DLSS Quality = the LAST structural GPU lever = USER CALL),
  copy-back 11-21 (target <8 via dedicated-P lanes), waits done.
- User's sequencing mandate: TIMINGS FIRST (translation profiler's phase table),
  then ranked stack (lanes -> translation top3 -> copyback), rewrites only if
  data proves structural ("every millisecond counts; rewrite everything if
  needed" = licensed but data-gated).
- Pagefile RAISED (user did it: initial 16G / max 64G) — commit ceiling dead.
- Perf may now attack like: stable30 demands EVERY frame, watch the p99.

## NEW TRANSLATION GOAL (user, 24:0x): THE 494.8 ms LINE MUST READ < 125 ms
- = 4x cut, 7.8 -> under 2 µs/call. User calls it maybe-impossible; committed fully.
- HARD version = thread-time (the log number). Wall-clock via lanes = bonus, not the goal.
- Path: phase profiler (in flight) -> top-3 fixes -> trusted fast path ->
  address-map redesign -> GPU pre-pass as the BACKSTOP (the parked moonshot).
- Realistic ladder: 2.5-3x from CPU work alone; 4x likely needs the GPU play.
- The KPI line: list::thin "N calls in X ms" — X < 125.

## GPU TRANSLATION ARCHITECTURE (user's design, committed to handoff)
The plan IF the CPU-side path plateaus short of 125ms (profiler decides timing):
1. GATEKEEPER COPY: CPU does one guarded sequential memcpy of each CLOSED
   recording's chunk bytes into provably-resident staging (sub-ms; defuses the
   GPU fault-safety wall — GPU never reads game memory).
2. STREAMING (user's rule: "do it throughout the frame; once it's gone it's
   gone"): each chunk is dispatched to the GPU the INSTANT it exists — no
   batch/frame boundary waits. Process-on-arrival.
3. GPU absorbs it in the IDLE slices (40-65ms/frame measured idle) —
   translation becomes ~2-10ms of GPU time, ~0 CPU cores (lanes' P/E doctrine
   keeps everything else lean).
4. Order/emit = GPU prefix-scan (textbook). 64k tasks on ~8k CUDA cores ≈
   8/core = natural grid (user's math).
5. Win condition (user): "if it's the fastest part of the frame getting done
   on the GPU then you're good" — bottleneck moves to prepare's floor, which
   the lanes attack in parallel.
PROFILER (running) decides: CPU-path first; if plateau < 125ms short, this
design goes to a proper design doc -> implement.

## SNAPSHOT / TREE DISCIPLINE (user's order, 24:xx)
- SAFE TREE: C:\Users\green\Desktop\VIctory-source-SAFE-B9449069 (430 files,
  14.5MB source-only) = FROZEN known-good = source of the deployed working
  build B9449069 (65-105ms test session). NEVER EDIT. Redeploy point.
- ACTIVE TREE: VIctory-NVIDIA-2026.11.29.02 = agents' home (lanes/profiler/
  dashboard/GPU-spike), every change test-gated before ship.
- POKE TREE: created FROM SAFE when the big surgery starts (GPU translator
  full build / translation recodes) — break anything freely there.
- Rule: big structural experiments NEVER touch ACTIVE or SAFE.

## GPU TESTING = POKE TREE ONLY (user's rule, explicit)
- ALL GPU-translator testing/surgery happens in
  C:\Users\green\Desktop\VIctory-source-POKE (copy of SAFE = B9449069 source).
- ACTIVE (VIctory-NVIDIA-2026.11.29.02) = non-GPU agents only (lanes, profiler,
  dashboard), test-gated, ships.
- CRITICAL: when the GPU-spike agent (ses_dd4a951e2ffepVLwQiIwuyGbid) resumes,
  REPOINT ITS ROOT to the POKE tree — its original brief has ACTIVE paths.
- Post-cancel repair done: cores.rs + list.rs + list\thin.rs restored from
  ACTIVE = exact B9449069 source, compile green.

## GPU TRANSLATION — CONVERGENCE DYNAMIC (user's insight, read telemetry this way)
- Idle (40-65ms TODAY) is TRANSIENT: lanes + GPU translation shrink the CPU
  load -> CPU feeds faster -> idle COLLAPSES (endgame maybe 5-15ms).
- GPU translation needs only 2-10ms -> still fits shrinking idle; if it
  doesn't -> the ladder (forced overlap within budget / CPU fallback) covers it.
- THE STARBVATION COUNTER RISING AS THE SYSTEM GETS FASTER = CONVERGENCE,
  NOT FAILURE. Do not tune VICTORY_XLATE_BUDGET_MS against today's rich idle.
- Bonus: as idle shrinks, translation-on-GPU keeps clocks pinned naturally
  (keep-awake problem dissolves).

## STATUS (current — supersedes older RUNNING/STEPS lists above)
- DEPLOYED: Spyder.exe (our exe identity, 7DF7C0B0, game folder; launcher wired;
  deploy script both paths fixed). Stable SEND zip for friend shipped.
- GitHub: TanBread/Spyder-GTA6 (470 files, 3 commits, workflows local-only
  pending `workflow` scope; friend will commit -> expect to review their work).
- CHURN: cap+keep-hot+spike DONE; stage-2 sorter/admission UNTOUCHED (open).
- RESULTS: 65-105ms frames, waits <10ms, RAM 10.8GB capped, VRAM waiting 222,
  ATRs 75% cut, display truthful. GOALS OPEN: stable 30 (33.3) + translation
  thread-time <125ms (xlate-bench: GPU capacity 0.093ms proven = 5300x).
- CANCELLED MID-FLIGHT (need re-dispatch when wanted): core-lanes (P/E full
  build), dashboard/F1-strip, CPU translation profiler.
- GPU PIPELINE (POKE tree, sole author = agent ses_dd4a951e2ffepVLwQiIwuyGbid):
  steps 1-3 CODE EXIST (Ring/capture/decide/highway written by me; agent
  merging its on()/table_mb/staged; reconcile in flight). NEXT: converged
  audit -> oracle (GPU==CPU bytes) -> streaming scheduler -> in-game late=0 ->
  BETA EXE (VICTORY_XLATE default OFF keeps boots safe).

## XLATE STATE (merged GREEN, ~02:0x)
- Sole author = main session (scaffolding agent cancelled for good after
  nuking my core from mod.rs mid-write — its staged.rs KEPT, my
  Ring/decide/Counters/highway RESTORED, docs merged into one file).
- cargo check -p victory-gpu CLEAN; `cargo test --lib xlate` = 15/15;
  full victory-gpu = 971/971.

## STEP 3 DONE — THE CALCULATION EXISTS AND IS PROVEN (rewrite.rs)
- New file xlate/rewrite.rs: the ADDRESS-REWRITE KERNEL (HLSL cs_5_1:
  per-chunk thread walks records [op|argc<<16 + args], mask-table decides
  which args are title VAs, binary-searches sorted (title VA->our VA)
  table, rewrites in place = order preserved free) + the CPU reference
  `rewrite_cpu` (the ORACLE — GPU must equal it byte-for-byte) + Stats
  (hits/misses tally, both sides must match).
- Rewriter: own device/queue/fence (Highway::device() shared), set_table
  (L2-resident tables, rule #7), run(chunks), pump(ring, indices) =
  the FOUR LEGS in one call: claim slots -> GPU calc -> fence -> consume.
- TESTS 15/15: crafted stream (hit/miss/op-beyond-mask/argc0/bit40),
  fuzz 4 seeds x400 records byte-identical, edge records (truncated tail,
  70-arg record, empty table, empty chunk), FULL-LOOP SIM (user's request:
  63,757 requests -> capture -> decide (Dispatch+Force both exercised) ->
  GPU -> fence -> consume -> assemble; asserts byte-identical vs CPU,
  tally match, late=0, ring fully recycled, record counts preserved),
  gate+calculator agreement.
- SIM TIMING (debug build, 64 quanta): 63,757 requests / 256 chunks /
  261,134 words through the whole loop in 132ms wall — debug-mode overhead
  (Map/Unmap+Execute per quantum); release + bigger quanta collapses this;
  the calc itself is the 0.093ms-class part (bench).
- FIXED en route: highway root-sig bug (CreateRootSignature was fed SHADER
  BYTECODE -> always failed -> round-trip test had been SILENTLY SKIPPING;
  now .expect = loud), take_ready vs InFlight state mismatch, highway
  output buffer never returned to COMMON (2nd pump would break), Error
  gained Malformed variant, my own off-by-one in a test expectation.
- Rewriter + rewrite_cpu are pub(crate), dormant: NOT called from the live
  frame path; VICTORY_XLATE default OFF keeps boots safe.

- STEP A (SHADOW MODE) WIRED — code complete, in-game session NOT yet run:
  - NEW xlate/shadow.rs: bounded queue (512, try_send never blocks the
    title's thread, drops COUNTED), worker thread (off-frame-cores via
    cores::keep_off_the_frames_cores, batches 64 chunks/dispatch — fixed
    cost 0.33ms/dispatch would be 140ms/frame one-per-chunk), GPU rewrite
    vs rewrite_cpu byte-compare + tally compare, fail-soft (no unwrap in
    production path, dead device = errors counted + queue keeps draining),
    rate-limited mismatch logs (first 8 in full), frame line via
    queue::behind_line (self-gated on switch).
  - HOOKS: list/thin.rs hand_over() (+cfg windows, checks xlate::on(),
    enqueue-only copy); queue.rs behind_line() calls shadow::line().
  - real_masks() PROMOTED from #[cfg(test)] to production in rewrite.rs
    (shared by kernel + reference + shadow — one definition).
  - A1 table = EMPTY on both sides (every address = miss, untouched):
    this stage proves the WALK on real record shapes; A2 swaps in the
    real table for lookups.
  - TESTS: 19/19 xlate (both unarmed AND armed VICTORY_XLATE=1), full
    crate 975/975, check clean. New: check-counts-nothing, differs(),
    dormant-unless-asked, armed-full-loop (observe->queue->worker->GPU->
    compare, skips when off).
  - Race found by armed test: shared global counters across parallel
    tests -> assertions use >= not == (worker adds concurrently).
- PASS BAR for the in-game session: frame line shows
  `xlate-shadow: ... MISMATCHES 0, errors 0, dropped 0` — forever.
  Watch: gpu ms + ref ms = the first real in-game pipeline cost.
  NOTE: expect a frame-rate dip (double work: real translator + shadow);
  it ends when Step B flips (GPU output gets USED, reference deleted).

- NEXT STAGE: run the in-game session with VICTORY_XLATE=1 (user plays,
  reads frame line) -> mismatch=0 banked -> Step B (GPU output feeds the
  real path, CPU to fallback) -> gate live (C) -> late=0 (D) -> beta (E).

## USER'S EXPLICIT NEXT REQUEST (asked right before stopping)
Write a FULL-LOOP SIMULATION TEST — bug-testing the 4 legs as one system:
  1. CPU redirects to GPU (capture + staging)
  2. GPU does work (pump through highway)
  3. GPU sends finished work to CPU (fence + readback)
  4. CPU figures out what to do with the work (consume + decide + assemble)
Purpose: BUG TESTING of the whole pipeline interacting, not unit pieces.
Simulate a realistic frame (~435 chunks / 63,757 requests shaped like
thin.rs word streams: op | argc<<16 + args), run it through all 4 legs,
assert byte-identical end-to-end + counters + late=0 behavior.

## SUSPICIOUS FINDING (first thing to check next session)
Possible real bug OR skipped test in highway pump state flow:
- pump() marks slots Ready -> InFlight (mark_in_flight)
- consume calls take_ready(i, true) which requires state == Ready
  -> would return None -> pump takes Err(Readback) branch ALWAYS
- Yet `the_highway_round_trips_bytes_through_the_gpu` PASSED (ok).
- Possible explanations: (a) Highway::new() failed in test and the test
  silently RETURNED EARLY (`let Ok(road) = ... else { return }` = passes
  as ok without testing anything!), (b) I misread the flow.
- VERIFY: rerun that test with a print/counter proving the GPU path
  actually executed (not skipped). If it skipped, the "10/10 including
  GPU round trip" claim is overstated — fix the state flow (take_ready
  should accept InFlight-after-fence, or pump should flip state) and make
  the test FAIL LOUDLY when no device instead of silently passing.
- This is EXACTLY the class of bug the user's full-loop sim should catch.

## LATENCY NUMBERS (user asked; summary)
- Today: 491.8 ms thread-time (63,757 x 7.8us CPU) = measured
- GPU full frame: 0.093 ms = measured (xlate-bench)
- Design target whole round trip: ~3-8 ms wall modeled (capture 0.5-1 +
  GPU 0.1-0.3 + return 0.2-0.5 + assemble 2-6); budget <125ms already met
- User confirmed understanding: "500 ms -> around 3 to 8"
- Stage 5 (CPU assembly) cost split = unmeasured (cancelled profiler).

- STAGE: scaffolding steps 1-3 coded+tested = the auditable code. NEXT
  STAGE: the oracle (address-rewrite kernel + GPU==CPU byte equality),
  BUT FIRST: the user-requested full-loop simulation test (above), then
  oracle -> streaming integration -> in-game late=0 -> beta exe.
- All state on disk: CURRENT-STATE.md + reports + repo (TanBread/Spyder-GTA6).

## NEXT STEPS (in order)
1. Wait for the 4 outstanding; stop the swarm (user said wrap at ~1 hour).
2. INTEGRATION BUILD: cargo build --release -p victory in the .29.02 tree
   (toolchain: %USERPROFILE%\.cargo\bin\cargo.exe; MSVC installed).
3. Full test suite (cargo test -p victory-gpu -p victory-shader -p victory-hle
   -p victory-formats -p victory-core -p victory-pe -p victory-game -p victory).
4. Deploy via C:\Users\green\Desktop\New folder\deploy-victory.ps1
   (hash-verify; keep victory-original-stock.exe as backup in kit folder).
5. REMOVE launcher band-aid (sweep switches) in victory-slam.ps1.
6. FINAL BUG CENSUS for user (current: 138 fixed in source; ~30 documented
   pending; counts changed as sweeps finished - recount // BUGFIX labels).
7. Then: performance testing = frame-doctor.ps1 -Run (kit folder) + murder route.
8. Later queue: saturate-all-threads profile (user asked), port .28.03 workstreams
   not in .29.02 (governor!, prof/Frame Doctor instrumentation, bind-diff may be
   superseded by draw.rs fixes, minimal menu - menu.rs changed upstream, frames-
   in-flight), config levers (DLSS quality etc.).

## Key paths
- Reports old tree: victory-source-reports\*.md + 2902\*.md (in kit folder)
- Patch designs: victory-source-patches\*.md
- Docs: README.md, RETURN-CHECKLIST.md (stale), victory-log-review\ (old analyses)
- victory-original-stock.exe = pristine stock backup (kit folder)
- Old .28.03 tree (9 workstreams incl. governor+profiling): New folder\victory-source\
  - port candidates: govern.rs (frame-time governor), prof.rs (windowed profiler),
    frames-in-flight (VICTORY_FRAMES_IN_FLIGHT=2), affinity (check .29.02 cores.rs -
  play-rig.ps1 -Cores pcores may cover it), memory-latches knobs.
