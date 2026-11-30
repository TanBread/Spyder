# 29-02 — Input / kernel / async HLE: deep bug hunt + perf hunt

Owner files (exclusive): `crates\victory-hle\src\modules\gameinput.rs` (+ `gameinput\` dir),
`modules\xasync.rs`, `modules\kernel.rs`, `src\mousehook.rs`, `modules\lifecycle.rs`.
(Context-only, not owned, not edited except one mechanical unblock: `modules\mnk.rs`,
`modules\xmem.rs` — see §6.)

Date: 2026-11-29 (build VIctory-NVIDIA-2026.11.29.02).

**URGENT CONTEXT — the user's input bug** ("controls picked up and do nothing, or not picked up
at all" + "console locks my cursor"), with the log showing
`native mouse aiming disabled (VICTORY_NATIVE_MOUSE=0)` and settings keeping
`VICTORY_NATIVE_MOUSE` / `VICTORY_MENU_PAD`.

## 0. Root-cause story for the user's bug (read this first)

The user is on the **legacy fallback input mode**: MOUSE AND KEYBOARD on (`VICTORY_MNK=1`),
native aiming OFF (`VICTORY_NATIVE_MOUSE=0` → bindings mode), `VICTORY_MENU_PAD` on, likely
MOUSE CAPTURE on (the README says `VICTORY_NATIVE_MOUSE=0` "falls back to
`VICTORY_MOUSE_CAPTURE`"). Every symptom maps to a concrete defect in that mode:

| Symptom | Cause | Fix |
|---|---|---|
| "controls picked up and do nothing" (F1 menu: pad nav + L3+R3 chord dead) | `Host::xinput`'s MNK gate silently returned `None` for the F1 menu's `menu_only` XInput sample in exactly this config (works fine with native mouse on) | F1 |
| "controls ... do nothing" (aim dead / violent counter-snap) | **Two legacy mouse-look systems ran at once**: `mnk::sample()` (bindings, re-centers cursor) *and* `lifecycle::captured_mouse_delta()` → `MouseLook`. They warped the cursor against each other; the second measured the first's warp as a negative spike. With `VICTORY_MOUSE_WARP=1` the recenter found the cursor already centred and the bindings look got **zero** motion — mouse does nothing | F2 |
| "controls picked up and do nothing" (after clicking minimise/maximise/close/caption) | `WM_NCLBUTTONDOWN` set `MOUSE_DRAGGING=true`; only `WM_EXITSIZEMOVE` cleared it, which never comes for a non-client **button** click. `mnk::sample()` then returned all-zero for keyboard *and* mouse, `captured_mouse_delta` returned `None`, and the capture never came back — everything dead until a client click | F3 |
| "console locks my cursor" | (a) legacy `capture_mouse` ClipCursor + hidden cursor **stayed locked through the F1 settings menu** even though `WM_SETCURSOR` says "F1 open: the arrow, for the mouse is free then"; (b) `mnk::sample`'s recenter glues the cursor to the window centre whenever the window has focus (by design for look, but "locked" in menus when combined with (a)) | F4 |
| "not picked up at all" (physical pad in game) | **By design** in this mode: README "F1's MOUSE AND KEYBOARD (`VICTORY_MNK=1`) turns the pad reader off altogether". Not changed (would contradict documented behavior); surfaced it in the report so support can tell users to switch MOUSE AND KEYBOARD off for pads. | — |
| Log says `VICTORY_NATIVE_MOUSE=0` even when the user never set it | `mousehook::install`'s message blamed `VICTORY_NATIVE_MOUSE=0` for *both* causes (the other is `VICTORY_MNK` not being 1) | F5 |

## 1. Fixes made (all with `// BUGFIX:` or `// PERF:` + confidence)

### F1 — `gameinput.rs`, `Host::xinput`: MNK gate killed the F1 menu's pad sample (BUGFIX, high)
`pad(0)` deliberately reads a `menu_only` XInput sample "for menu navigation [that] must never
enter the game snapshot" — but `xinput()` early-returned `None` when
`!native_mouse_enabled() && mnk::enabled()`. That condition is true *only* on the
`VICTORY_NATIVE_MOUSE=0` fallback path (the game slots are blanked at the `pad(0)` call site for
MNK regardless), so the gate's only observable effect was to make `menu_pad.filter` receive
`None` → `disconnected` → the settings menu saw no pad at all: d-pad/A/B "picked up and doing
nothing", the L3+R3 F1 chord dead. Removed the gate (the call site already keeps the sample out
of the game snapshot; native-on behavior unchanged).

### F2 — `lifecycle.rs`, `captured_mouse_delta`: two mouse-look systems fighting (BUGFIX, high)
With bindings mode active (`mnk::enabled()`, native off) `mnk::sample()` owns the mouse look and
re-centers the cursor every poll (the code says so at `fallback_for_seat`: "The legacy sampler
recenters the cursor"). `captured_mouse_delta()` nevertheless kept feeding `MouseLook`, which
merged into the same stand-in-pad right stick: per poll one system measured the other's
`SetCursorPos` as a counter-delta → doubled/oscillating aim, or (with `VICTORY_MOUSE_WARP=1`)
the bindings look received zero motion and the mouse did nothing. Now returns `None` in that
mode (mirrors the exact `fallback_for_seat` condition). With capture on but no bindings, or
native on, behavior is unchanged.

### F3 — `lifecycle.rs`, `window_proc`: stuck `MOUSE_DRAGGING` (BUGFIX, high)
`WM_NCLBUTTONDOWN` anywhere in the non-client area set `MOUSE_DRAGGING` and released the
capture. For caption-button clicks (minimise/maximise/close) and any NC click that starts no
modal loop, `WM_EXITSIZEMOVE` never arrived, so the flag stayed true: `mnk::sample()` returned
`Some(default)` forever (all bindings dead — keyboard included), `captured_mouse_delta` returned
`None`, `capture_mouse` refused to capture — until a client-area click or focus change. Added
the missing counterparts, mirroring `WM_EXITSIZEMOVE`: `WM_NCLBUTTONUP | WM_CANCELMODE` clear
the flag and re-capture. Idempotent with `WM_EXITSIZEMOVE` (swap-once).

### F4 — `lifecycle.rs`: legacy capture locked the cursor through the F1 menu (BUGFIX, high)
`capture_mouse` clipped the cursor (`ClipCursor`) and hid it (`ShowCursor` counter) while the F1
settings overlay was open — the overlay needs a free, visible cursor (the legacy `WM_SETCURSOR`
branch even sets `IDC_ARROW` "for the mouse is free then", useless against a hidden counter).
`capture_mouse` now treats the menu as "not active" (releases), and the `WM_SETCURSOR` path
re-syncs on the mismatch (menu open + captured → release; menu closed + released → re-capture
"click back in" semantics otherwise preserved). The mismatch gate keeps a steady capture at zero
extra work per mouse move. Re-capture triggers (client click, focus, move/size, `EXITSIZEMOVE`)
already existed.

### F5 — `mousehook.rs`: misleading disable log (BUGFIX-lite, high)
`install` logged "native mouse aiming disabled (VICTORY_NATIVE_MOUSE=0)" for *both* causes.
Native aiming needs `VICTORY_MNK=1` first; the log now names the actual cause. This mislabeling
is what made the user's log point at `VICTORY_NATIVE_MOUSE=0`.

### F6 — `gameinput.rs`, `set_rumble`: full pad re-scan per rumble call (PERF + correctness, high)
`set_rumble` in one-pad mode called `source.pad(slot)` for all 4 slots on **every rumble call**
(titles rumble nearly every frame). `Host::pad(0)` is a full re-scan: 4× `XInputGetState` +
Sony/generic/Stadia HID list work + `menu_pad.filter` (off-cadence edge/chord evaluation) +
`PadActivity::first_pad` (idle-timer resets) + `scripted()`/`live()`. Added
`Source::rumble_all` (default keeps old behavior for fakes) and a Host override using the last
poll's `self.pads` snapshot. Removes a per-frame multi-ms syscall burst from the title's thread
and stops rumble calls from consuming F1-menu pad edges.

### F7 — `gameinput.rs`, `Host::keys`: `MapVirtualKeyW` per held key per poll (PERF, high)
125 Hz × every held key. Now a per-vk cache keyed by the calling thread's keyboard-layout
handle (the same layout `MapVirtualKeyW` itself uses), so a layout switch invalidates
immediately and answers are identical to the direct call. (Report 25's M6 remainder.)

## 2. Findings reviewed and deliberately NOT changed (with reasons)

- **`mnk::sample()` gates *all* bindings input on `mouse_dragging()`** (`mnk.rs:340`) —
  keyboard dies with the mouse during "dragging". The stuck-true root cause is fixed (F3);
  changing mnk.rs's gating semantics is out of ownership and riskier.
- **`mnk::sample()`'s `recenter` glues the cursor to the window centre** while focused —
  necessary for relative mouse look; the F1-menu lock (F4) was the actual bug. mnk.rs not owned.
- **XInput pads are hidden entirely while MOUSE AND KEYBOARD is on** — documented (README:
  "turns the pad reader off altogether"); "not picked up at all" is intended there. Not changed.
- **247 `GetAsyncKeyState` calls per poll** — `GetKeyboardState` (report 25's M6) is *not*
  equivalent on a message-less poll thread (it reports the queue's cached state, not async
  state) and would drop keys; keeping correctness. A targeted key subset would break the
  keyboard device's contract (title reads arbitrary keys). Left as is.
- **`complete_call`'s completion routine re-reads `(*block).callback` after the status is
  published** (xasync) — matches upstream XAsync's contract that the block stays valid until the
  routine runs; the comment's "read before publishing" covers the log/decision read. Not changed.
- **`xasync` "thread-per-delay"** — already fixed upstream of me: one shared `Timer` thread with
  a `BTreeMap` of due jobs; pool workers recycle and exit idle. `Port::new(Serialized)` spawns
  one worker per serialized port (bounded by queue count, exits with the port). No explosion
  found.
- **`kernel.rs` priority/affinity logic** — audited: raise/cap rules match their tests and docs;
  startup-raise bookkeeping only tracks `as_set` raises (correct per docs);
  `copy_truncated` matches `GetModuleFileName`'s contract including last-error semantics.
- **`Reading` refcounting, `unregister_callback` condvar wait, deliver/callback reentrancy**
  (gameinput) — checked for races/deadlocks; check+push of `running` is atomic under `state`,
  callbacks run unlocked, lock order is consistent (`source` → never `state`; `WHEEL_STATE` →
  `BLEND_LATCH`; `delayed` → `running` in xasync). No fix needed.
- **`padtape` replay `ms - r.from` underflow** — unreachable (`from` is set ≤ `ms`); left.

## 3. Perf wins landed

1. **F6** — rumble no longer re-scans XInput+HID (was ~4 `XInputGetState` + HID enumeration +
   menu filter per rumble call, i.e. per frame for rumbling titles) → snapshot lookup.
2. **F7** — `MapVirtualKeyW` per held key per poll → per-vk cached lookup (layout-keyed).
3. (Kept, by design) 8 ms poll, 256-deep per-device history with pooled readings — fine.

## 4. Residual risks / notes for follow-up

- F2 changes which system owns the mouse in *bindings + capture* mode (now the bindings
  sampler, matching the README's "With native aiming disabled … uses the custom keys and
  sensitivity in bindings.ini"). A user who relied on `VICTORY_MOUSE_STICK`/`VICTORY_MOUSE_SENS`
  mouse-as-stick *while bindings were loaded* now gets the bindings' sensitivity instead. Both
  could not coexist (they fight); the documented one wins.
- F4's re-capture needs one `WM_SETCURSOR` (mouse move) after the F1 menu closes — same
  "click/move back in" feel as the native path.
- The F1 menu's key/pad handling runs in `victory-gpu` (`settings_pad_key` etc.) — reviewed the
  contract from here but not owned.
- `menu_pad.filter` still evaluates on `Host::pad(0)` each poll (correct cadence now).

## 5. Verification

- `cargo check -p victory-hle` — **pass (exit 0)**, no warnings from victory-hle
  (warnings seen are in victory-gpu / victory-loader, other agents' in-flight work).
  The workspace was in flux during the session (victory-shader, victory-loader, victory-gpu each
  transiently broken by concurrent edits); the check passed once the deps converged.
- `cargo test -p victory-hle` — **lib: 424 passed, 2 failed, 5 ignored** (431 total).
  The 2 failures are both `modules::xmem::tests` (`freed_pages_let_go_of_what_nothing_shows`,
  `a_read_by_range_waits_only_for_a_remapping_that_meets_it`) — the xmem commit-model refactor
  another agent is landing right now; not my files, not caused by my changes.
- My cluster filter (`gameinput mousehook lifecycle xasync kernel mnk menu_pad`):
  **151 passed, 0 failed, 2 ignored** — stable across 2 runs.

## 6. Out-of-ownership touch (one line, mechanical)

- `modules\xmem.rs` tests (lines ~4506/4546): `pages.as_ptr()` → `pages.as_mut_ptr()` in
  `XMemAllocatePhysicalPages` calls. The other agent changed the parameter to `*mut usize` and
  the test call sites no longer compiled, blocking the whole test binary (and thus the mandated
  test run). Same address, now correctly mutable. No behavior change intended.

## 7. File:line index of changes

| File | Where | What |
|---|---|---|
| `gameinput.rs` | `Host::xinput` | F1 removed MNK gate (menu sample) |
| `gameinput.rs` | `trait Source` | F6 `rumble_all` default |
| `gameinput.rs` | `set_rumble` | F6 uses `rumble_all` |
| `gameinput.rs` | `impl Source for Host` | F6 snapshot `rumble_all` override |
| `gameinput.rs` | `host::scan_code`, `Host::keys` | F7 scan-code cache |
| `lifecycle.rs` | `captured_mouse_delta` | F2 bindings sampler owns the look |
| `lifecycle.rs` | `capture_mouse` | F4 F1-menu release gate |
| `lifecycle.rs` | `window_proc` WM_SETCURSOR | F4 re-sync hook (mismatch-gated) |
| `lifecycle.rs` | `window_proc` WM_NCLBUTTONUP / WM_CANCELMODE | F3 clear drag state |
| `mousehook.rs` | `install` | F5 honest disable reason |
| `xmem.rs` (not owned) | test call sites ×2 | §6 mechanical unblock |
