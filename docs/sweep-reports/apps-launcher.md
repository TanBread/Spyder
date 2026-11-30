# apps/victory + xtask — bug hunt & perf hunt (2902)

Scope owned: `apps\victory\` (play.rs, run.rs, main.rs, translate.rs, warm.rs, shader.rs,
native_1440p.rs, heap_budget.rs, census.rs, inspect.rs, replay.rs, build.rs) + `xtask\`.
Source root: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`.

## FIXED (in my files)

### 1. `setx VICTORY_NATIVE_SIZE` was scrubbed before it was read (the #2055 trap) — REAL USER BUG
- **Where:** `play.rs` `KEPT` (line ~147) vs `native_1440p::size()` (line ~50).
- **Mechanism:** `play::prepare` clears every `VICTORY_*` env var not on `KEPT` and then
  writes its settings map into the environment. `native_1440p::size()` — which reads
  `VICTORY_NATIVE_SIZE=WxH` — is first called *after* that, from `run::run`
  (`native_1440p::prepare`, run.rs ~474), so an ambient `setx VICTORY_NATIVE_SIZE=3440x1440`
  was removed before it was ever consulted and the output size silently fell back to the
  monitor-shape default. `--set VICTORY_NATIVE_SIZE=...` and a `victory-settings.txt` line
  happened to work (they are re-inserted after the scrub) — hence "setx is broken but the
  workaround works" confusion. `victory run` (play-foxhound.ps1) never scrubs, which is
  why the owner's #2055 workaround appeared to work there.
- **Fix:** `VICTORY_NATIVE_SIZE` added to `KEPT` (and only it). It is ambient user config
  like `VICTORY_HOME`/`VICTORY_ADAPTER`, is read after the scrub, and survives the F1 /
  warm-up restarts (they inherit the environment). Tests:
  `the_asked_output_size_survives_the_reset`.
- **Confidence: high** (verified call order: `main` → `play::prepare` (scrub) → `run::run`
  → `native_1440p::prepare` → `size()`; only reader of the var is `size()`).

### 2. `--set "=1"` (empty NAME) panicked the launcher at startup
- **Where:** `play.rs` `settings()` `--set` loop → `prepare`'s `std::env::set_var` loop.
- **Mechanism:** `--set "=1"` or `--set " =1"` produced an empty key in the settings map;
  `std::env::set_var("", "1")` **panics** on Windows ("failed to set environment variable:
  The parameter is incorrect") — verified with a probe. The launcher crashed before the
  game started.
- **Fix:** empty names are left out (and now said as ignored at start instead of being
  silently dropped). Test: `an_empty_set_name_is_left_out_and_an_empty_value_unsets`.
- **Confidence: high** (panic reproduced with std itself).

### 3. `--set NAME=` now unsets, matching the menu file's semantics
- **Where:** `play.rs` `settings()`.
- **Mechanism:** an empty value in `victory-settings.txt` unsets the switch ("an empty one
  unset", covered by tests) but `--set NAME=` silently set an *empty string*, which differs
  for readers using `var_os(..).is_some()` and gave no way to unset a launcher default.
- **Fix:** `--set NAME=` removes the key, as the menu's empty values do. `--set` help text
  updated. A `--set` with no `=` at all is now printed as ignored instead of vanishing.
- **Confidence: medium-high** (behaviour change, but consistent with the documented menu
  semantics and round-trips through `restart_args`).

### 4. `from_hex` panicked on non-ASCII input (`VICTORY_TITLE_PATCH`)
- **Where:** `run.rs` `from_hex`.
- **Mechanism:** `&s[i..i + 2]` byte-slicing of a `str` panics when a multi-byte character
  straddles a pair boundary (e.g. `VICTORY_TITLE_PATCH=0x1:aéa:00` → "byte index 2 is not
  a character boundary").
- **Fix:** nibble parsing over bytes; the same input is now refused with "not a hex digit".
  Test: `hex_bytes_read_without_panicking_on_other_text`.
- **Confidence: high.**

### 5. `monitor_size()` is DPI-correct (#2055 comment 10 ask)
- **Where:** `native_1440p::monitor_size()`; `apps/victory/Cargo.toml` (+`Win32_Graphics_Gdi`).
- **Mechanism:** `GetSystemMetrics(SM_CXSCREEN/CYSCREEN)` answers the *scaled* desktop while
  the process is not DPI aware yet (lifecycle's `ensure_dpi_aware` runs much later, at
  window creation). The comment claimed "the shape is what counts", but `for_monitor`
  clamps the height (`h.min(1440)`), so a 2560x1600 monitor at 125 % (reported 2048x1280)
  produced a 1536x960 output instead of 1920x1200; any non-16:9 monitor under scaling was
  affected.
- **Fix:** read the display mode (`EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)`) which
  reports the monitor's real pixels regardless of DPI virtualization; `GetSystemMetrics`
  kept as fallback. Test: `the_monitor_size_is_answered` (smoke).
- **Confidence: high** for the diagnosis; medium-high for the fix (EnumDisplaySettings is
  the standard non-virtualized source; behaviour only changes on scaled desktops, where it
  is now right).

### 6. Regression test: UI pool math locked without the retail image (PR #2060 verified)
- **Where:** `native_1440p.rs` tests, `the_ui_pool_holds_the_four_ui_surfaces`.
- Independently recomputed `pool_size` from the surface layout (SW_64KB_D_X, 128x128 texel
  blocks): 2×3840x2160 legacy UI surfaces = 2×510 blocks = 2×33,423,360 B; 2×2560x1440 UI
  targets = 2×240 blocks = 2×15,728,640 B; sum 98,304,000 B → `next_multiple_of(2 MiB)` =
  **0x5E00000 (94 MiB)** — exactly what the image test asserts is written into `mov ecx`
  (`[0xb9,0,0,0xe0,0x05]`), with 256,000 B left over ≤ 0x1FFFFF so the allocator's
  "no more than 0x1FFFFF left over" check passes. **The UI_POOL fix is correct**, including
  the claim that the UI targets stay 2560x1440 at every output size (a wider-output-sized
  pool produced exactly the leftover assert described in the comment). New test asserts the
  value unconditionally so future edits are caught without the (unshipped) image.

## VERIFIED CORRECT (no change)

- **Settings-cave patching (`native_1440p::settings_cave_bytes`/`settings_copy_bytes`):**
  hand-checked the machine code: `vmovdqu [rsi+0x638], ymm0` replays the stock store first
  (preserving every other field of the 32-byte block), then `mov byte [rsi+0x638], 1`
  (legacy UI flag), `mov rax, <3840|2160>; mov [rsi+0x63c], rax`, `mov rax, <w|h>;
  mov [rsi+0x654], rax`, `vzeroupper`, `jmp` back to `SETTINGS_COPY+11`. Lengths 52+5 = 57
  ≤ 59-byte cave; both rel32 jumps computed correctly; encodings correct
  (`c5 fe 7f 86 …`, `c6 86 …`, `48 b8 …`, `48 89 86 …`, `c5 f8 77`, `e9`). Field offsets
  match the documented layout (+0x638 flag, +0x63C/+0x640 legacy size, +0x654/+0x658 output).
  Every site is hash-checked against stock bytes before writing; re-patching refused.
- **#2044 restart args (`--set` dropped on warm-up/F1 restart): already fixed in this tree.**
  `restart_args` (play.rs ~1379) re-emits every `--set` (`for more in &o.more … "--set"`),
  and `a_restart_keeps_the_options_of_the_command_line` round-trips them through a
  PowerShell-quote reader (including `VICTORY_X=a b''s` quoting). `VICTORY_MENU_ARGS` is
  what `crates\victory-gpu\host\menu.rs` builds the restart command from, so the F1/warm-up
  restart keeps them. `--preload` is intentionally not re-asked (documented in
  `restart_args`' doc comment). Nothing to fix; the issue report predates this code.
- **warm.rs resume/marks:** done-marks are keyed by `fingerprint()` = blake3 of
  known::fingerprint (translator+driver+samplers) + lowercased `current_exe` path + card —
  correct for the documented "another copy / other card must not share the driver's cache"
  behaviour. `bad_keys` correctly reads all three historical line formats (`<key> fp=<fp> …`,
  `<fp> <key>`, legacy `<key> <why>`) and compares fingerprints case-insensitively.
  Interrupted warm-ups resume: marks are appended per pipeline, the bad-list quarantines
  only the pipeline a child died on and the chunk continues in a fresh process.
  (Nit: `slow-pipelines.txt` entries are written with a leading `\n`, leaving blank lines;
  harmless, both readers skip them.)
- **`upscaler_mode` / `prepare_upscaler` patches:** branch/jump arithmetic verified
  (`UPSCALER_SIZING + 14 + 0x0a == SCALED_LOAD`; the displaced load resolves to the literal
  we place at `NATIVE_LOAD+4`); `TEMPORAL_SCALE` interplay between `prepare` and
  `prepare_upscaler` is guarded by the `2/3 or 1` ensure.
- **heap_budget.rs:** heap-table deltas and `add_section` header math verified
  (VirtualAddress+VirtualSize end == SizeOfImage guard, zeroed `.vicpool` section, four
  `lea` displacements rewritten with `i32` range checks).
- **Non-ASCII paths:** `without_verbatim_prefix` keeps non-UTF8 paths intact (test covers
  `Player's game.exe` + `雪`); fingerprints/log names use `to_string_lossy` only for
  comparison/labelling; commands take `PathBuf` args. No str byte-slicing of paths.

## NITS / NOT CHANGED (report only)

- `--set` entries without `=` were silently dropped; now printed as ignored (fix 3 area).
  A clap-level `NAME=VALUE` parser was deliberately *not* added: `restart_args` re-emits raw
  `--set` strings and must round-trip anything an earlier build accepted.
- `shader.rs`: `VICTORY_SHADER_SAVE` only saves when `VICTORY_SHADER_ONLY` is also set —
  save alone silently does nothing. Looks unintended; left as is (behaviour, not crash).
- `main.rs` `os_runtime()` reads all of System32's `D3D12Core.dll` (~20 MB) at every start
  to parse its version; `check_d3d12_beside` likewise reads `d3d12.dll`. Warm-cache cost is
  small (a few ms), and parsing needs headers/exports/`.rsrc`, so no safe partial read was
  worth the risk. Noted as the only measurable launcher-startup I/O candidate.
- `warm.rs` `fill_library`: worker threads can call `flush()` (→ `known::keep_library`) at
  the same time on different `SAVE_EVERY` boundaries; `pipeline/library.rs` has its own
  locking (`VICTORY_LIBRARY_LOCK`), so left alone.
- `native_1440p::for_monitor`: a monitor below 1280-wide output (e.g. 1024x768) falls back
  to 2560x1440, which is not the shape-preserving answer the doc comment promises. Corner
  case (no such panels in practice); documented here rather than changed.

## Verification

- `cargo check -p victory`: **PASS** (exit 0). (Retried several times: `crates\victory-shader`,
  `crates\victory-loader` and `crates\victory-gpu` were being edited concurrently by other
  agents and transiently did not compile.)
- `cargo test -p victory`: **87 passed, 0 failed** — 84 unit tests in the binary
  (including 5 added here: `the_asked_output_size_survives_the_reset`,
  `an_empty_set_name_is_left_out_and_an_empty_value_unsets`,
  `hex_bytes_read_without_panicking_on_other_text`, `the_ui_pool_holds_the_four_ui_surfaces`,
  `the_monitor_size_is_answered`) + 1 `tests/cache_paths.rs` + 2 `tests/census.rs`.

## Out-of-scope blocker fix (flagged)

- `crates\victory-loader\src\tls.rs:71`: one-token syntax error
  (`info.size_of_image as usize.saturating_sub(...)` → `(info.size_of_image as usize).saturating_sub(...)`)
  left behind by a concurrent edit stopped the whole workspace from compiling; parenthesized
  per the compiler's own suggestion and the surrounding BUGFIX comment's intent. Not my file;
  whoever owns `victory-loader` should keep or re-derive it.
