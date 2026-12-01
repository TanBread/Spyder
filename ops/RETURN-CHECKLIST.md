# RETURN CHECKLIST - after the reboot (2026-11-29)

## User-reported issues to fix (in order)
1. INPUT BROKEN: game "picks up controls and does nothing" OR "not picking up
   any controls and just sitting there".
   Prime suspect: menu.rs rewrite (impl-minimal-menu.md) - the minimal-menu
   agent deleted "dead code for removed rows" including console-hiding,
   Series-S coupling, headings - input handling (up/down/enter/save cursor
   position) may have broken. Check menu.rs input/navigation code first.
   Also check: GameInput HLE (victory-hle gameinput.rs, 125 Hz poll) untouched
   by us - verify. And whether the game sits at a boot/restart state where
   input legitimately goes nowhere (warm-restart flow).
2. CONSOLE LOCKS CURSOR: mouse capture behavior. Check VICTORY_MOUSE_CAPTURE
   (was unset in settings file = default) + the minimal-menu MOUSE CAPTURE row
   + windowed/fullscreen focus behavior.
3. "NOT RESPONDING" state on launch: likely warm-up auto-restart of the new
   exe (README warns: can leave a windowless process behind) + boot compile
   storm. Verify process was alive (it was: PID 26568 Responding=True).

## Pending test setup (game is closed after reboot -> file unlock)
- [ ] Swap TRUE ORIGINAL into game folder for the stock A/B test:
      copy New folder\victory-original-stock.exe ->
           GTA6.Xbox.v1.0.2.1-CYBERLEEK\victory-stock.exe
      (was blocked before reboot: "file in use by another process")
      Then: victory-stock.exe = real stock | victory.exe = tuned build.
- [ ] User wanted to TEST THE STOCK first (their words), then compare.

## Known open perf findings (from 18:52 log of the new build)
- constants_kept=0 / vertex_kept=0 persist despite bind-diff fix (index cache
  works: 2356 kept vs 266 set). Root signature appears to churn per draw -
  host_constants_of tracking not sufficient. Investigate draw.rs root-sig sets.
- Bind proof line prints EVERY FRAME (log spam ~45 lines/s) - cut cadence to
  the 5-second summary like the other diagnostics lines.
- Log showed (VICTORY_CARD_STEPS=1) - verify whether our SETTINGS value of 2
  actually applied (menu file override? legend vs live value?).

## Game state reminder
- exe in game folder: victory.exe = tuned (01B13FF6), from-scratch source
  build 2026-11-29 10:42. victory-stock.exe = ALSO tuned right now (both were
  replaced) - MUST be swapped to original before any stock test.
- Preload marker exists but NEW EXE = new warm cycle; double-warm procedure
  still applies (play once -> -PreloadOnly -> measured run).
- Frame Doctor ready: frame-doctor.ps1 -Run for the measured session.
