# Victory source report 2902 — display / menu / frame

Source root: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Owned files: `crates\victory-gpu\src\streamline.rs` (+ `streamline\` dir), `frame.rs`, `dxgi.rs`,
`compose.rs`, `host\menu.rs`. Also adapted `streamline\probe\fg.rs` (inside the owned `streamline\` dir)
to a type change in `streamline.rs`.

Verification: `cargo check -p victory-gpu` clean (exit 0). `cargo test -p victory-gpu`:
**923 passed, 0 failed, 60 ignored** (ignored = hardware-gated, need a D3D12 adapter), lib suite.

---

## Fixes made (all marked in source with `// BUGFIX:` / `// PERF:` + confidence)

### menu.rs — the user's input bug ("controls picked up and do nothing") — 3 fixes

1. **`watch_keys` edge memory was clobbered by the focus gate** (`host\menu.rs`, watcher thread).
   `// BUGFIX: high confidence`
   Old code: `let down = ours && GetAsyncKeyState(vk) < 0; … was[i] = down;`. The `was` array
   (edge memory) was overwritten with the *gated* state, so any foreground flicker (overlay,
   notification, full-screen transition) "forgot" a held key: on refocus the key looked freshly
   pressed (a control picked up *again*), and a press that happened during the flicker was lost
   outright (a control picked up *never*). Edge memory now follows the raw key state
   (`was[256]` of raw `down`), and the focus gate only decides whether a rising edge is queued.

2. **Two menu toggles in one frame's batch opened and closed the menu at once.**
   `// BUGFIX: high confidence`
   `Menu::frame` applied every queued F1/Esc toggle; a bounce, a fast double press, or the pad's
   L3+R3 chord firing on two input samples within one presented frame produced [F1, F1] →
   open-then-close → "picked up and do nothing". One open/close per frame's batch now
   (`toggled` flag); the pad's `PAD_TOGGLES` accounting is unchanged and still balances.

3. **Key-binding capture missed taps that began and ended between two frames.**
   `// BUGFIX: medium-high confidence`
   `Binds::heard` edge-detected on `held()` snapshots taken once per *presented* frame. At the
   measured 12 fps in the world (80 ms/frame) a quick tap was invisible to both snapshots — the
   "PRESS A KEY OR MOUSE BUTTON" wait picked up nothing. The 10 ms key watcher now keeps a
   sticky rising-edge bitmap for all 256 keys (polled in full only while a binding waits, with a
   baseline poll at the wait's start so keys already held still must be let go first);
   `heard()` takes those edges in addition to the old snapshot comparison. Esc-cancel goes
   through a new `Binds::cancel()` and `Drop` so the watcher stops the wide polling.

Supporting: the three menu tests that mutate process env (`VICTORY_MENU_FILE`/`VICTORY_HOME`)
raced each other under parallel `cargo test` (one test's save wrote to the other's settings file —
a pre-existing flake that made `a_change_is_saved_at_once_however_the_game_was_started` fail about
one run in three). They now share a test-only `ENV` mutex.

### streamline.rs — DLSS / DLSS-FG

4. **FG "line of submissions" gate checked the ENV, not the line's real state.**
   `line_asked()` → `line_wanted() && line_can_start()` where `line_can_start()` is exactly
   `queue::behind::started()`'s gate (`host::late_free_present() && queue::cuts()`, both env-only
   and safe to call at init). `// BUGFIX: high confidence`
   Before: `VICTORY_THIN=1` with a line that *refuses* to start (no relay stage 3 / no
   `VICTORY_CUT_WAITS`, or `VICTORY_GPU_TIMING` forcing `VICTORY_LATE_WAIT=0`) still loaded FG,
   proxied the swap chain, toggled Reflex and showed FG as available in F1, while every present
   turned it back off ("the line of submissions did not start"). Now FG declines at init with a
   warning naming the missing conditions.

5. **`presentCommon() was not observed` (DLSS without FG, no `VICTORY_STREAMLINE_PRESENT`).**
   `Asked::from_env`: the Streamline present hook is now on by default for exactly the
   DLSS-without-frame-generation pairing (`VICTORY_STREAMLINE_PRESENT=0` keeps the old plain
   swap chain; `=1` forces it on as before). `// BUGFIX: medium-high confidence`
   Without the hook Streamline's common plugin never observes a present: after ~60 upscalings it
   logs that ERROR and frees nothing it retired (video-memory leak → "warning: out of VRAM",
   code 39, the same failure class as #788). The `victory upscaler-check` diagnostic keeps
   reading the explicit switch only, so its FG present test still runs.

6. **FG tag-by-present with two frames in flight (the overlap).**
   `Noted` now carries the *present frame* it belongs to (stamped in `upscale()` /
   `record_host_upscale` on the title's thread as `queue::frame_count() + 1`, exact at dispatch
   time), `SUBMITTED` is a bounded ordered `Vec<Noted>` (was `Option<Noted>`), and the present
   tags **its own frame's** depth/motion: exact frame match first, then the newest note of an
   earlier frame whose present never showed, never one of a later frame.
   `// BUGFIX: medium confidence`
   Before: a submission batch carrying two frames' upscalings (joined submissions in the line of
   submissions, `Job::Joined`, or a held frame) collapsed to "latest" — present N tagged frame
   N+1's motion vectors and present N+1 got null tags: wrong motion for FG and a skipped frame.
   FSR 3's `fresh_inputs()` keeps its documented "newest" behaviour (over the same Vec).
   `streamline\probe\fg.rs` fixtures were adapted (stamped with the frame they present).

7. **Hudless colour copy: FIFO instead of "first, drop the rest"** (`hudless_for`).
   `// BUGFIX: medium-low confidence` With two frames in flight two copies of the same presented
   texture can be queued (one per frame); the old code kept the first and dropped the second, so
   the later present had no colour-without-interface (`HUD_MISSING`). Each present now consumes
   only the copy it takes; the existing 8-copy cap bounds what no present consumed.

### frame.rs — pacing

8. **Sleep wake-up lateness cut at the tick** (`sleep_to`, used by `wait`).
   `// PERF: medium confidence` `std::thread::sleep` wakes 1–2 ms late even with the process
   timer at 1 ms (`timeBeginPeriod(1)` in `victory-hle\runtime.rs`); every µs of that lands on
   the frame. The coarse part is slept, the last `VICTORY_FRAME_SPIN_US` µs (default 500,
   0 = old behaviour) are spun to the tick. ~3% of one core at 60 fps with one blocking wait per
   frame. This addresses the wake-up-lateness half of the 37 ms-class p95 jitter.

---

## Suspects verified — findings without a change

- **Two frame pacers fighting (frame.rs + loader "frame rate: patched").** The coupling contract
  is intact: `decline_coupled_interval()` correctly disables the coupled override when the
  loader could not patch the title's rate, and `asked()` re-checks it before its cache. The two
  pacers only stack if the loader's QPC patch reports success while the title's limiter still
  waits its own interval — that half lives in `victory-loader\src\frame_rate.rs` (not owned).
  Suggested follow-up for the loader owner: verify the patched limiter cannot still sleep a full
  interval beside the tick; the 16/33 alternation band in `frame::pace` will show it.
- **dxgi.rs: `Present(0, ALLOW_TEARING)` on 2-buffer FLIP_DISCARD.** Already fixed upstream of
  my files: `host::BUFFERS = 8` (`host.rs`), the chain is created with it, and
  `streamline.rs::framegen_tests::swapchain_buffer_count_prevents_starvation` /
  `dlssg_options_num_back_buffers_matches_host_buffers` pin it at 8. Nothing to do.
- **dxgi.rs "a present shown at once was refused" silent fallback.** It is *not* silent (warns
  once and falls back to `Present(0, 0)` for the run, `host.rs` ~14902), and it lives in
  `host.rs` (not owned). One present can be lost to the refusal (the retry is immediate); noted
  for the host.rs owner.
- **dxgi.rs `GetDisplayModeList` MORE_DATA keeps the caller's count.** Matches the documented
  intent of the file ("a short buffer says so and keeps its count"); DXGI's own contract is
  debatable here, but the count=0 query path is correct and titles use it first. Left as is.
- **compose.rs.** Reviewed `Composer::record` (per-slot SRV heaps, one pair per in-flight
  present — correct), `view()`'s format table (typeless/sRGB handling consistent with the
  copy path) and the tests. No defects found.
- **Restart machinery / #2044 restart args loss (menu.rs `restart_as`).** The command
  construction (PowerShell `-Command` with `\"` escaping, single-quoted `own_command` args,
  `VICTORY_MENU_CWD`, `Then::switch()` preload/clear env) is correct, and every in-tree launcher
  sets the full contract: `victory play` (play.rs `set_restart`/`restart_args`) and
  `scripts\play-foxhound.ps1` set `VICTORY_MENU_PLAY/EXE/ARGS/CWD`; the new per-PC rig launcher
  (`Play-MyRig.cmd` → `scripts\play-rig.ps1`) starts `victory.exe play … --set …`, which sets
  them again, so F1's SAVE AND RESTART keeps its options. **Remaining exposure for #2044:** a
  launcher that sets `VICTORY_MENU_PLAY` but *not* `VICTORY_MENU_ARGS` restarts with no options
  (the args simply cannot be reconstructed from `victory.exe play`'s own command line once the
  script translated them). No change made in menu.rs (a wrong fallback would restart the game
  without the launcher's settings); the fix belongs to that launcher: set both variables.
  The known "windowless leftover victory.exe" after SAVE AND RESTART (rig-launcher.md) is the
  old launcher process waiting on the killed child — outside menu.rs.
- **FG double-present races (beyond the tag fix).** The hudless pair-texture ring
  (`hudless_texture`, copy `id % 2`) is safe for the ≤2 presents in flight `frames_most()`
  bounds; a third copy before the first is presented would reuse a texture being read — bounded
  but worth a fence if `VICTORY_SUBMIT_FRAMES` is ever raised above 1.

## Known flaky tests (not mine, pre-existing)

Under parallel `cargo test` the suite intermittently fails one of
`host::card_steps::tests::places_written_after_sending_are_learned`,
`host::uav_pool::tests::host_list_uav_pool_lifecycle_retire_trim_and_info_queue`, or the menu
env tests (the last now fixed with a mutex). The two host tests share process-global state with
other tests and pass in isolation; recommend the host.rs owner add their own serialisation.

## Test counts

- `cargo check -p victory-gpu`: clean, 18 pre-existing dead-code warnings, no errors.
- `cargo test -p victory-gpu`: **923 passed, 0 failed, 60 ignored** (final run; earlier runs
  exercised the pre-existing flakes above — every failure reproduced was in tests untouched by
  these changes and passed in isolation).
