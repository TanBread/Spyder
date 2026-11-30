# Victory .29.02 — deep audit of victory-core / victory-pe / victory-game (foundation)

Date: 2026-11-29 · Tree: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Scope owned: `crates/victory-core/src/` (config.rs, policy.rs, pad.rs, logging.rs, lib.rs),
`crates/victory-pe/src/` (image.rs, implib.rs, layout.rs, lib.rs),
`crates/victory-game/src/` except `prompts.rs` / `prompts/` (lib.rs, sgd5.rs).

Verification: `cargo check -p victory-core -p victory-pe -p victory-game` clean.
`cargo test` same set: **105 passed, 0 failed** (victory-core 26, victory-game 43, victory-pe 36;
3 empty doc-test targets). Exit code 0.

---

## Fixes applied (all in owned files)

### 1. config.rs — empty config-file paths were accepted as real paths — BUGFIX (high)
*Symptom chain:* `game_dir = ''` in victory.toml produced `game_dir: Some("")`, so
`require_game_dir()` returned `Ok("")` instead of its helpful error, and
`apps/victory::default_paths`' non-empty check ("no paths given and none configured")
was defeated — the empty path then failed later with a context-free OS error.
`cache_dir = ''` / `data_dir = ''` silently resolved against the process working
directory (`subdir("")` → `./<sub>`), and `test_titles = [""]` smuggled an empty path in.

The module already treats an empty **env** value and an empty `physical_pages_dir`
as unset; the file-sourced values did not follow the convention.
*Fix:* all file-sourced paths are now filtered for the empty value (fallback: file →
default, exactly like env). Regression test `empty_file_values_are_ignored_like_empty_env_values`.
Bonus: this makes the "no paths given and none configured" error path actually fire for
`game_dir = ''` instead of walking the CWD.

### 2. policy.rs — `is_within` was case-sensitive on a case-insensitive filesystem — BUGFIX (high)
`is_within(data_dir, cache_dir)` is the only guard keeping persistent data out of the
deletable cache ("the cache may be deleted at any time"). It used `Path::starts_with`,
which compares components case-sensitively. When neither directory exists yet, `resolve()`
keeps the caller's spelling for the non-existing tail, so on Windows
`data_dir = "c:\foo\DATA"` vs `cache_dir = "C:\Foo\cache"` was judged "not inside" and the
data dir would later be created *inside* the cache. Also a plain `C:` vs `c:` prefix
difference defeated the check even for existing paths.
*Fix:* component-wise comparison without regard to case on Windows (Prefix and Normal
components; RootDir etc. unchanged). Non-Windows behaviour unchanged.
`ensure_outside_repo` was analysed and is sound as written: its root is canonicalized and
the compared prefix of any in-repo path is canonicalized too (the repo root always exists),
so case spelling cannot slip past either check there.
Regression test `windows_paths_that_differ_only_in_case_still_contain_each_other` (cfg(windows)).

### 3. sgd5.rs — unchecked `at + n` in `record()` — BUGFIX (low)
`n` is a little-endian u32 read from the file; `file.get(at + 12..at + n)` computed
`at + n` with a plain `+`, which overflows `usize` (panic in debug, wrong slice range in
release) on a 32-bit host for a hostile `n`. Now `at.checked_add(n)?`. This matches the
convention documented in `victory-pe/src/layout.rs` ("…would also overflow the addition on
a 32-bit host, which is why it is a checked_add"). On x86-64 it was unreachable.

### 4. image.rs — `CodeViewInfo::symbol_key` — PERF (trivial, safe)
Replaced 17 `format!`/`push_str` allocations with one reserved buffer + `fmt::Write`.
Output byte-identical.

---

## Findings investigated and judged clean (with evidence)

### victory-core

* **pad.rs ("NEW")** — it is the *gamepad* module: the keyboard's stand-in gamepad
  (which virtual key drives each `PadControl`), not struct/input padding. The
  `pad_controls!` macro builds the enum and the `ALL` list from one list so no control can
  be missed; `fallback_key` is exhaustive (const fn); the test pins 24 controls with 24
  distinct keys. VK constants verified (0x08/0x09/0x0D/0x1B/0x25–0x28). Clean.
* **Path handling with dots / spaces / non-ASCII / long paths** — the user path
  `…\GTA6.Xbox.v1.0.2.1-CYBERLEEK` is safe: nothing in the owned code uses
  `file_stem`/`extension` on configured paths, and all containment checks compare whole
  path components (dots inside a component are opaque). Spaces/Unicode flow through
  `OsString`/`PathBuf` untouched (the tree even has tests with `Player’s game.exe`).
  Long paths: std's `maybe_verbatim` prefixes `\\?\` past MAX_PATH for file ops;
  `canonicalize` returns verbatim paths consistently on both sides of every comparison.
* **`ensure_outside_repo` (security boundary)** — both halves hold: (1) below the compiled
  workspace root (root canonicalized + `.victory-root` present), (2) any ancestor carries
  `.victory-root` (catches other clones). Symlink escapes are resolved (`resolve()`
  canonicalizes the longest existing prefix); `..` escapes are normalized lexically in the
  non-existing tail (tests cover both). Residual: TOCTOU between the check and
  `create_dir_all` is theoretically plantable with a symlink race — not closable with
  portable std; noted, not fixed.
* **Config resolution (env > victory.toml > default)** — order correct for every value.
  `VICTORY_CONFIG` error paths verified: explicit-missing errors without falling back to
  the default file; explicit-directory errors "not a regular file"; dangling symlink is
  "resolving …", not silently optional; empty `VICTORY_CONFIG` = unset. Data-inside-cache
  and equal-dirs refused (incl. `a/../data` lexical escape, sibling `cache-old` allowed).
  Behaviour note (not a bug, but worth documenting someday): **relative** paths in
  victory.toml resolve against the process CWD, not against the config file's directory.
* **logging.rs** — queue/drop accounting correct (`TrySendError::Full|Disconnected` both
  counted, note emitted by writer thread); fallback path when the writer thread fails to
  spawn re-opens the file (the first handle died with the closure); sync mode fine.

### victory-pe

* **Corrupt-input robustness** — `ImageInfo::parse` is panic-free on garbage/truncation
  (tests: empty, `MZ not really`, truncated real image, hostile `e_lfanew`, IAT past the
  image, section past EOF). All reads via `layout::read_u32/u64` are bounds- and
  overflow-checked. `object` errors map to `PeError::Malformed`.
* **Integer overflow in section math** — raw bounds validated in u64 with `checked_add`
  (regression-tested: past-4-GiB `file_offset` returns `None`, not a wrapped offset);
  IAT slots computed with `u32::try_from` + `checked_add` and clipped to `size_of_image`;
  `va_to_rva` checked; TLS callback walk capped at `MAX_TLS_CALLBACKS` (1024) and
  terminator-aware. `layout::data_directory_offset` uses `checked_add`/`checked_mul`
  throughout; it deliberately trusts `NumberOfRvaAndSizes` (pure arithmetic by design) —
  harmless in practice since every in-tree index is ≤ 12, inside the standard 16-entry
  table even for a corrupt count.
* **Image-hash/patch plumbing** — `symbol_key` format verified against the symbol-server
  key (LE-decoded GUID prefix fields + raw tail + `%X` age; correct). `CodePatch`
  invariants are test-enforced (`expect.len() == write.len()` ⇒ in-place patch).
* **implib.rs** — archive/import-object parsing bounded by `object`; non-import members
  counted not swallowed; truncated headers/data and non-archives rejected (tests).
  Sort+dedup keeps one entry per `dll!export!kind`.

### victory-game

* **sgd5.rs (shader container)** — *decompression bomb*: per-record `MAX_UNPACKED`
  (64 MiB) on the declared size, and `unpack()` enforces exact declared-size output and
  `StreamEnd`, so a small stream cannot blow past its declaration. Aggregate caveat:
  N records × 64 MiB is not capped overall, but `records()` is lazy and the only consumer
  (`apps/victory/src/shader.rs`) keeps packed slices and unpacks one at a time — fine as
  consumed today; flagged if a future caller collects all unpacked containers.
  *Marker false positives*: a bare marker match is rejected unless the u32 before **and**
  after the marker agree (`n == n`), `n ≥ 12`, unpacked ≤ cap, and the `n−12`-byte packed
  slice is in-bounds. The inflate loop is progress-guarded (no infinite loop on
  no-progress `Ok`/`BufError`), and mismatched/truncated/oversized/under-filled streams
  all return `None` (tests cover each). `name_before` is length-byte-validated and
  UTF-8-checked; `file[nul]` / `file[at - 5]` indexing provably in-bounds.
* **KNOWN_BUILDS** — populated in .29.02 (it was empty in the old tree): one build,
  "Xbox Series master", BLAKE3 = 64 hex (test-enforced), 2 upscaler-choice patches with
  equal expect/write lengths (test-enforced), 12 archives + startup archive,
  `required_files` relative-/sized-checked (test-enforced), `identify()` case-insensitive.
  Minor note (not owned): `KNOWN_BUILDS[0]` in `apps/victory/src/run.rs:1235` and in the
  lib tests would panic with a poor message if the table were ever emptied — `first().expect(…)`
  would be kinder.
* **check_package** — `split('/')` + join is traversal-safe for the `&'static` table
  (test pins no `..`, no `\`, no leading `/`); symlinks-to-file count as present (metadata
  follows), acceptable.

### Cross-cutting: asset policy / fixture leakage

* Full-tree scan (excluding `target/`, `.git`): exactly **one** binary file —
  `crates/victory-formats/src/bcpack-tables.bin` (78 KB) — and it is the single explicit
  `EXCEPTIONS` entry in `xtask/src/policy.rs` with the owner's decision note. No game data.
* `tests/fixtures/` holds only `hle-probe`, a synthetic Rust crate (text). My tests write
  exclusively under `std::env::temp_dir()` (and clean up).
* `cargo xtask policy` is additionally enforced by `repository_passes_policy`, which runs
  in every test pass of xtask, and by the git pre-commit hook. Nothing from the game leaks.

---

## Perf notes (not taken, for the record)

* `sgd5::Record::unpack` zero-fills its growth buffers via `Vec::resize` (~2× output size
  of memset on top of inflate). `zlib-rs 0.6.8` exposes `Inflate::decompress_uninit(&mut
  [MaybeUninit<u8>])`, which could skip the zeroing via `spare_capacity_mut` +
  `set_len` — that needs `unsafe`, so it was left alone per the safe-wins-only policy;
  worth it only for hot multi-MiB unpacks (memset is ~5–10 % of unpack cost at 64 MiB).
* `is_within`/`ensure_outside_repo` do O(depth) canonicalize syscalls per call — called a
  handful of times per run; negligible.
* `ImageInfo::parse` is a single pass; `rva_to_file_offset` is O(sections) per lookup and
  section counts are small. No hot loops found in the foundation crates.

## Test counts

| crate | tests | result |
|---|---|---|
| victory-core | 26 (incl. 2 new regression tests) | all pass |
| victory-game | 43 (incl. prompts tests, other agent's — all green) | all pass |
| victory-pe | 36 | all pass |

`cargo check` for all three crates: clean (one pre-existing dead-code warning in
`victory-loader/src/crash.rs` — outside scope).
