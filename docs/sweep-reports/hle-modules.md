# victory-hle modules — bug hunt + perf hunt

Scope: `crates\victory-hle\src\modules\` minus gameinput*, xasync.rs, kernel.rs, mousehook.rs,
lifecycle.rs, xmem.rs, dstorage.rs (owned by other agents). Also reviewed the named side files
`image_watch.rs`, `save_share.rs` and the display refresh suspect in `victory-gpu\src\dxgi.rs`
(out of my ownership, documented below).

## Fixes applied (all in my files)

### 1. PERF — audio.rs: XMA decoder thread (the 2 ms / 512-context scan)
The decoder thread woke every 2 ms and locked **every** voice mutex (up to 512 contexts),
~256 k mutex ops/s even when no voice was enabled at all.
- `Xma` now carries `live: Vec<AtomicBool>`; `pump()` skips slots whose flag is clear
  (`// PERF:`), so an idle pass does zero mutex work and an active one locks only enabled voices.
- The thread now `park()`s indefinitely while no voice is live and only keeps the 2 ms cadence
  while voices are enabled. `wake_decoder()` (enable / advance-read) unparks; a wake before the
  park is kept by the park token, so no wakeup is lost.
Verified part of the suspect: the "global HEAP mutex per command" is real but benign — the
command path takes the HEAP lock once or twice for ~100 ns BTreeMap lookups at tens-to-hundreds
of commands/s; the 256 k ops/s figure came from the voice scan above. Audio lock ordering is
acyclic (CONTEXTS → XMA → voice → HEAP), no deadlock found.

### 2. PERF — apu.rs: per-PROCESS-command allocations
Every Opus PROCESS command allocated ~46 KB (`vec![0f32; MAX_FRAMES * channels]`) and, on the
converting kinds, copied up to another 46 KB through a temporary `Vec` — up to ~92 KB of heap
churn per voice packet (a game with many voices does this thousands of times a second).
- `Stream` keeps a reusable `scratch: Vec<f32>`; `process()` and `Stream::convert` reuse it
  (`// PERF:`). Behavior identical (the buffer is zero-filled on resize as before).
- On the decode path the frames now go straight from the scratch buffer into the converter's
  input; the intermediate `to_vec()` copy is gone.

### 3. PERF — xgamesave.rs: game-save commit no longer runs on the calling thread
`submit_async` ran the whole commit synchronously before returning: write every changed blob,
`sync_all()` (fsync) **per blob**, write+fsync the manifest, rename the version — on the
title's calling thread (a render-thread stall at every save checkpoint; multi-MB saves with
many blobs stall for hundreds of ms).
- `submit_async` now runs the commit on a thread of ours via `xasync::pending_with` (`// PERF:`),
  the same sanctioned pattern `xgameui` uses for its dialogs. The `Update` is deep-copied at
  call time, so the title may close its handle the moment the call returns.
- Ordering/crash-safety unchanged: `SAVES` still serializes every save operation, and the
  write-then-rename commit protocol (with its per-blob fsync) is untouched — only *where* it
  runs changed. The blocking `submit` variant stays synchronous by contract.
- Left alone deliberately: `delete_async` / `read_async` / `quota_async` still complete
  synchronously; their tests assert the result is immediately available (`*_result` called with
  no wait), so moving them would change a tested contract. Their cost is also far below the
  fsync-heavy commit. Suggested follow-up: convert them alongside a test update.

### 4. BUGFIX — xsystem.rs: `text()` could panic (abort) and produce non-NUL-terminated fields
`analytics_info` builds `[u8; 64]` fields with `out[..s.len()].copy_from_slice(...)`. The
console name comes from `victory_gpu::console::current().name()` — across a crate boundary. Any
name ≥ 64 bytes would panic inside an `extern "system"` fn (process abort), and exactly-64-byte
input would leave the "NUL-terminated" field without its NUL (the title reads past it).
Now cut to 63 bytes (`// BUGFIX:`). Current names are short, so no behavior change today.

### 5. BUGFIX — fidelityfx.rs: GetProcAddress path diverged from the import path
`Interpose::resolve` (import table) interposes the five FidelityFX entry points when
`streamline::serving() || pc::active()`, but `wrap` (used by `modules::kernel`'s
`GetProcAddress`) only checked `streamline::serving()`. With the PC FidelityFX upscaler active
and Streamline not serving, a title that looks the API up got its own (Xbox) loader where an
import would have gotten ours — the PC upscaler path silently never ran for GetProcAddress
titles. `wrap` now uses the same condition (`// BUGFIX:`); the test guard was updated to match.

## Known suspects — verdicts

1. **audio.rs XMA scan + apu.rs allocations** — CONFIRMED, fixed (items 1–2 above).
2. **xgamesave.rs synchronous commit** — CONFIRMED (render-thread stall, per-blob fsync),
   fixed (item 3). **storage.rs quota walk** — VERIFIED SAFE: `used_bytes` is an iterative
   worklist (no recursion), skips symlinks in both directions, and is only called from quota /
   space queries and the (now off-thread) submit path. Cost is O(save files), acceptable;
   a cached/quota-approximation could be a future win but changes observable numbers.
3. **display.rs refresh rates (`rates=[60]` on a 240 Hz panel)** — NOT in display.rs. The
   report comes from `victory-gpu\src\dxgi.rs::refresh_rates()` (outside my ownership). It is a
   **documented shortcut**, not an oversight: "fixed modes, not the host display's; report the
   host's rates if a title paces by them", with `VICTORY_DISPLAY_REFRESH=<hz>` (61..=240) to add
   a rate manually. Real fix would query the host's DXGI mode list — flagging for the
   victory-gpu owner.
4. **net.rs "HTTP connection blocked" (backtrace.io)** — INTENTIONAL. The module's stated
   policy is that nothing leaves the machine: every Winsock/WinHTTP path except loopback fails
   before the host call (tests assert "Nothing here leaves the machine"). Crash-reporter
   telemetry to backtrace.io is therefore blocked by design and logged once per host. If the
   project ever wants opt-in crash upload, that is a policy change, not a bug.
5. **fidelityfx.rs import-hook path** — one real inconsistency found and fixed (item 5). The
   rest checked out: chain-walk `find()` is loop-capped (16), the shipping-size clamp restores
   the title's descriptor, `pc.rs` refcounts contexts through `Arc` and defers destroy to the
   last reference; no panics or leaks found.

## Path traversal hunt (files.rs, media.rs, icon.rs, xgamesave.rs, save_share.rs)

- `files.rs::translate` / `clean_path`: `.` and `..` components are resolved with the virtual
  drive root as the floor, in both the plain and `\\?\` paths. I probed Win32 normalization
  empirically (CreateFileW + GetFinalPathNameByHandleW on this host): components like `...`,
  `.. `, `.. .`, `....` are **dropped** (they do not resolve as `..`), only an exact `..`
  pops, and mid-path components get no trailing-dot/space stripping at all. So the
  floor-at-root logic covers every traversal form the host would honor — **no escape found**.
  (The first probe suggested `X:\inner\...` popped a level; handle-based resolution disproved
  it — the attribute result was ambiguous because every probe target was a directory.)
- `media.rs::local` funnels `file:` URLs through `files::translate` after a strict
  percent-decoder (exactly two hex digits); UNC forms pass through as host paths by design.
- `icon.rs::safe_relative` rejects absolute/drive/`..` paths and re-checks `canonicalize()`
  stays under the game folder (covers symlink escapes).
- `xgamesave.rs::valid_container` + `file_name` hashing keeps names out of file-system
  semantics entirely (manifest holds exact names; case/device-name/length collisions are
  covered by tests).
- `save_share.rs` zip import has an explicit zip-slash/"reaching out" refusal with tests.
- Remaining trust-model note (not fixed, consistent with the codebase): several `extern "system"`
  entry points read title-supplied counts (e.g. `net.rs::WSAConnectByList`'s `count`, audio
  context words) and would read arbitrary memory on garbage input — same trust the console
  hardware places in the title. Documented, deliberately unchanged.

## Other findings (verified, not changed)

- **apu.rs** — PROCESS decoding runs under the connection-wide `state` Mutex: streams from
  different title threads serialize (a 120 ms Opus packet is a ~2–5 ms decode). Result ordering
  ("results are in command order") is the reason it exists; per-stream locks would need an
  ordering redesign. Noted as the next perf item if voice-heavy titles stutter.
- **dsp.rs / dsp/convolve.rs** — the "inline radix-2 FFT convolver" is real (computed on the
  title's mixer thread) but its magnitude is modest: two 2048-point FFTs plus the window
  multiply-accumulate is roughly 0.1–0.3 ms per 1024-frame block per stream (≈1–3 % of a core
  for a typical reverb). Commands "complete at once" is the emulated contract (the title
  treats a late command as an overrun), so moving work off-thread would risk exactly that.
  The quiet-ring early-out already skips idle streams. Left as is; would only matter with
  dozens of simultaneous convolvers.
- **files.rs::title_io** — `VICTORY_FILE_BUFFERED` flag stripping is correctly limited to
  read-only, non-overlapped opens; `bounced_read` chunking/offset math and the OVERLAPPED
  writes check out.
- **audio.rs heap** — `heap_alloc`/`heap_free`/`heap_map` bounds and address math checked
  (alignment, overflow-safe `checked_add`, give_back coalescing); `AcpHalReleaseShapeContexts`
  lock order is consistent with the allocate path.
- **bink.rs / xaudio2.rs / xcurl.rs / xstore.rs / xuser.rs / xgameui.rs / rpcrt4.rs /
  speech.rs / theme.rs / xnetworking.rs / xpackage.rs / xgame.rs / xg.rs** — swept for
  panics/overflow/slicing; the `unwrap`/`panic` hits are tests, constants, or
  `fail-the-process-on-purpose` paths (`d3d12x::host_gpu_failed` terminates cleanly,
  `xgameruntime`'s "no longer served" panic is a deliberate tripwire). `rpcrt4`'s
  `Layout::expect` only fires on a title freeing a foreign pointer (already UB at that point).
- **image_watch.rs** — debug tooling; word widths are validated (1|2|4|8), writes use
  `WriteProcessMemory` which fails safely on unmapped targets.

## Verification

- `cargo check -p victory-hle`: **passes** (exit 0), no warnings from my files. Note: the
  workspace was being edited concurrently by other agents throughout this session
  (victory-shader, victory-gpu, victory-loader each broke and recovered mid-edit); the first
  clean pass came after their work settled.
- `cargo test -p victory-hle` (whole crate): **425 passed, 2 failed, 5 ignored**.
  Both failures are in `modules/xmem.rs` (another agent's file, actively being refactored
  during this run — `freed_pages_let_go_of_what_nothing_shows`,
  `a_read_by_range_waits_only_for_a_remapping_that_meets_it`); they reproduce without my
  changes and are unrelated to them (physical-pages tests).
- `cargo test -p victory-hle -- <my modules>` (audio, apu, dsp, xgamesave, storage, files,
  display, icon, net, xsystem, fidelityfx): **85 passed, 0 failed** — includes the
  save crash-recovery suite (`a_kill_at_any_step_leaves_old_or_new`), the XMA ring/loop/carry
  tests, the Opus round trips and the convolver's direct-convolution comparison.
