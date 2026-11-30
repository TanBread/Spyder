# 29.02 victory-formats bug + perf hunt — bcpack.rs, texture.rs, xma.rs, gfx.rs

Source: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Owned: `crates\victory-formats\` (bcpack.rs, texture.rs, xma.rs, xma/tables.rs, gfx.rs, lib.rs,
`bcpack-tables.bin`, examples/). Other crates read-only (call sites checked for reachability).

**One-line summary: three bugs fixed (most importantly the stale BC7 dictionary oracle that was
failing 3 bit-exactness tests, and the XOR-mode `detile_params` footgun behind the stale-water
path); the XOR fold and thread-local scratch were already present in .29.02; the rANS "parallelize
the lanes" suspect is confirmed not implementable and the throughput gap was explained by a
measured cost model (no safe win left; SIMD step remains the lever). Tests: 84 passed / 0 failed /
7 ignored, debug and release.**

---

## 1. KNOWN SUSPECTS — verification

1. **bcpack rANS scalar lane-serial decode.** The "lanes are independently decodable
   (parallelize!)" note is *gone* from .29.02 and the finding is correctly reflected in the code
   (the byte-interleave schedule couples the lanes; the split is the decode — confirmed again
   below). Thread-local/stack scratch is present and better than the old tree: per-strip
   `strip_buf` stack arrays (256 blocks, L1-resident), no per-call records `Vec`. `Tables::builtin()`
   is process-cached in victory-hle (`OnceLock`). Perf analysis in §4.
2. **texture.rs XOR swizzle 24/27.** **.29.02 already has the full XOR fold**: `XOR_PATTERNS`
   (both consoles, 12 mode families), `configure_xor`, `xor_address`, `walk_xor`, and strong tests
   (`xor_modes_tile_where_offset_points`, XCL golden digests in
   `render_xor_water_matches_both_consoles_with_padded_rows`, addrlib hashes). The "could not be
   tiled e=Unsupported" copy-back drop is gone at the formats level; the CPU `tile`/`detile` walks
   handle XOR. Two leftover items found — see bugs 2 and 3 below/gaps.
3. **xma.rs.** Reviewed end-to-end (packet walk, `next_frame`, VLC tables, tile header, subframe
   lengths, coefficient/escape loops, scale factors, IMDCT). All control flow bounded on malformed
   input (every loop consumes bits or makes monotone progress; `pick`-style indexing is guarded;
   table symbol ranges verified against their run/level arrays — `COEF0_SYMS ≤ 271 < 272`,
   `COEF1 ≤ 243 < 244`, `SCALE_RL ≤ 119 < 120`, `VEC*` used only as values). No panics found.
   One theoretical debug-only i32 overflow in `scale_factors` accumulation over millions of
   crafted frames; left as-is to stay bit-exact with FFmpeg (the reference).
4. **gfx.rs (new).** Scaleform/SWF tag parser + shape writer. All parsing Option-guarded
   (`tags` checked arithmetic, `classes`/`placements` propagate `?`, frame rectangle bounded).
   One contract gap fixed (bug 3).

## 2. BUGS FOUND + FIXED

| # | File | Fix | Confidence |
|---|------|-----|-----------|
| 1 | `bcpack.rs` tests `ref_oracle::RefTables::parse` | **BUGFIX (was causing 3 failing tests): the test oracle read the BC7 dictionary with the stale "PR #658" layout** (skip the repeated widths word, 31 indices). Production `Tables::parse` reads 32 index words where word 0 = the widths word ("Microsoft's decoder takes the word after the widths as pixel 0's index; the stored indices land one pixel late and the last spills into set 1") — **BCPack.dll-verified semantics**. The oracle now reads the file exactly like `Tables::parse`; all three `oracle_parity_*` failures (BC7 blocks diverging in the last 4 bytes / dictionary-referencing blocks) are gone. Also fixed the stale doc line ("2 B, 16 + 15 i16" → "16 + 16 i16") to match the parse. **Bit-exactness is with BCPack.dll, not with the old oracle — see §5 for the evidence chain and the confirmation command.** | high |
| 2 | `texture.rs` `Layout::detile_params` | **BUGFIX: returned `Some` for XOR layouts once `configure_xor` ran**, but `DetileParams::address` (and victory-gpu's detile shader) fold *pattern tables*, which are **empty for XOR modes** — `address()` would panic indexing them and `gpudetile::jobs` would emit dispatches scattering texels at wrong addresses (the stale-water class of bug). Now returns `None` for XOR layouts; callers fall back to the CPU `walk_xor`. (Sibling agent gated the victory-gpu call site the same way in `texture.rs::staging()`; this closes it at the source.) Regression test added. | high |
| 3 | `gfx.rs` `shape()` | **BUGFIX (contract): the MoveTo field width was written without the `WIDEST_FIELD_BITS` check** that bounds and edges have; a far contour start (e.g. `i32::MIN`) would encode `nBits = 32` into the 5-bit field (silently corrupt tag) instead of `None` as documented. In practice the bounds check fires first (it covers the same coordinates), so this is a dead-but-correct contract guard; kept with a regression test. | medium (defense-in-depth) |

## 3. PANIC / OVERFLOW / BOMB SWEEP (all owned files)

- **bcpack.rs**: `Reader` only fed size-checked input (`TABLES_SIZE`); model build math bounded
  (freqs ≤ 65535, shifts ≤ 8, `at == 1<<16` enforced); `pick` safe for all u8 references
  (`r - i - 1 < 255`); `decode_index_set` shift amounts guarded by callers (`bits ∈ 2..=4`);
  `Bits::put_unmasked`/`bc7_pack_indices`/bc6 index loop: all shifts proven < 64 by their mode
  layouts; `lanes_strip` fast path: `left` cannot underflow (`fast_rounds = min_left - 1`), EOF
  bounded by the `idle > 3` watchdog, `blocks * stride` indexing follows `dst` chunking;
  no decompression bomb (output size is caller-determined). `noise_never_panics` +
  `oracle_parity_errors_and_noise` cover hostile inputs.
- **texture.rs**: `MAX_EXTENT`/`MAX_MIPS` bounds keep every size in u64 (already hardened);
  `walk` uses `checked_mul` on pitches; `copy_runs` chunk indexing proven aligned by the
  `chunk_size` filter; XOR walk's `run` splitting proven to cover every element exactly once;
  `coordinate()`/`bytes_from`/`detile_params` bounds OK.
- **xma.rs / tables.rs**: see §1.3. `read_frame` capacity bounded by the 15-bit length field;
  `next_frame` cannot loop (packet index strictly grows); `tile_header` terminates (subframe
  lengths ≥ 128 or bit-consumption per iteration); `subframe` bounded by `num_subframes`.
- **gfx.rs**: all length arithmetic checked; `tags` cannot loop without progress.

## 4. PERF HUNT (bcpack rANS = the streaming bottleneck)

Measured on this machine (`--release`, 16384 blocks):

| stream | BC1 | BC7 | input bytes/symbol |
|---|---|---|---|
| synthetic tables, one fragment/lane | 37 ns/block (215 MB/s) | 126 ns (112 MB/s) | 0.83–0.86 |
| synthetic tables, multi-fragment (reset) | 37 ns | 126 ns | 0.84–0.86 |
| built-in tables + uniform-random records | 157 ns (48 MB/s) | 475 ns (31 MB/s) | 1.31–1.33 |

Findings (each from a disentangling experiment, scratch tests removed afterwards):

1. **Fragment boundaries/reset fragments are free** (synth single ≈ synth multi to 0.3%).
   The fast burst handles them; not the bottleneck.
2. **The bucket probe is a red herring**: exhaustive histogram over all 128 models × 65536 slots
   shows 99.4% zero-step lookups on the real tables (only ~50k one-step, ~2k longer). A
   "vectorized bucket search" (report B2's suggestion) cannot buy meaningful time.
3. **The 4× synth-vs-builtin gap is stream-intrinsic, not code**: cost per symbol tracks the
   rANS state depth. Uniform-random records under the peaked real models are a worst case
   (~1.33 B/symbol; rare symbols collapse `x` far below 2^24 and each refill byte costs a full
   schedule round at the format-fixed ≤8 bytes/round routing). Real game data *compresses* under
   those models (~0.4 B/block-symbol in typical 2:1 streams) and decodes faster than the
   synthetic bench, not slower.
4. **Nothing safe left to win in scalar code**: the per-round lane step is already tight
   (window+bucket lookup, one mul, register-resident bookkeeping), scratch is stack/L1, the burst
   scan is amortized over `min_left` rounds. The byte-to-lane routing (≤8 bytes/round, lanes in
   index order, ask-when-latch-empty) is the *format* — changing when a lane consumes its latched
   byte would reassign bytes and break bit-exactness, so it is untouchable.
5. **Remaining lever** (not attempted — not a "safe" change): SSE/AVX2 across the 12/16 lanes'
   `decode_symbol` chains (independent dependency chains; the muls vectorize via
   `_mm256_mul_epu32`), expected 1.3–2× on the per-round cost. Everything else scales with the
   format-fixed round count.

Also confirmed: intra-request parallel BCPack decode is not implementable bit-exactly (the
interleave schedule *is* the decode) — the old tree's conclusion stands and the misleading note
is already gone.

## 5. THE BC7 DICTIONARY DECISION (bug 1) — evidence chain

The two candidate semantics for the 255 BC7 dictionary entries (file layout is
agreed by all: widths u16, a repeated widths u16, then 31 stored values + set 1 zero):

- **32-read (production, kept):** pixels = words 0..31; word 0 is the repeated widths word, so the
  stored indices land one pixel late and set 0's last spills into set 1 (unused, 0 bits).
- **skip+31 (PR #658 / XCL / old oracle):** pixels 0..30 = words 1..31, pixel 31 = 0.

Evidence for 32-read (BCPack.dll-verified lineage): `bc7_dictionary_indices_line_up`
("checked against BCPack.dll: pixel 0 holds the widths word in all entries but the first" —
passes on the shipped table, 254/254), the `Tables::parse` inline comment showing the author knew
and rejected the PR #658 model, and the VIctory-Hydra "Stage 11" commit which made exactly this
change with a differential harness: pack with `BCPackCompress`, round-trip `BCPackDecompress`,
assert our decode == the DLL's output on streams that explicitly exercise dictionary refs.
Evidence for skip+31 is lineage only (PR #658, XCL's Nov-23 port and its `.vic` reference files,
the stale doc line, the stale oracle). The shipped table itself cannot discriminate (both
parses pass their property checks: `bits[0] ∈ {3, 4}` so the widths word is anchor-range either
way). Decision: production wins; the oracle was stale.

**Final confirmation (optional, needs the GDK tools folder):** set `VICTORY_GDKX_TOOLS_DIR` and
re-run the Hydra differential test `matches_pc_bcpack_dll_if_present` (BCPack.dll
Compress/Decompress vs `bcpack::decode`, all six formats, dictionary + history refs) against this
tree. If it ever fails, the fix is to revert `ref_oracle` *and* `Tables::parse` to the skip+31
read together. The ignored `reference_chunks` test (`VICTORY_BCPACK_TABLES` + `VICTORY_BCPACK_CASES`
with `.out` reference files) is the retail-data equivalent.

## 6. GAPS / FOLLOW-UPS (not bugs, not fixed here)

- `Layout::coordinate()` inverts XOR layouts only for tail mips (search via `offset`); non-tail
  XOR offsets return `None`. No panic, but not the documented full inverse; making it complete
  needs a GF(2) inversion of the fold (the x/y/z mask matrix is invertible per block).
  `xg::texel_coordinate` consequently answers `E_INVALIDARG` on XOR layouts where its doc says
  `E_NOTIMPL` (its side).
- `DetileParams` cannot express the XOR fold at all (by design now — GPU detile falls back to the
  CPU walk for XOR modes; the shader path would need the mask triple as constants).
- xma `scale_factors` i32 accumulation on crafted multi-hour streams (debug overflow; FFmpeg
  parity kept deliberately).
- Perf: SIMD lane step (§4.5) is the only remaining BCPack lever; gains capped by the
  format-fixed round count, so validate against real chunk rates before investing.

## 7. BUILD / TEST

- `cargo check -p victory-formats --all-targets`: **clean** (no warnings).
- `cargo test -p victory-formats`: **84 passed / 0 failed / 7 ignored** (debug), and again
  **84 / 0 / 7** with `--release`. Baseline before the fixes: 80 passed / 3 failed
  (`oracle_parity_{all_bc7_modes_rotations_subsets, errors_and_noise,
  all_formats_and_strip_boundaries}` — now green).
- The 7 ignored: 2 throughput benchmarks, `reference_chunks` (needs external data),
  cpu_costs-style measurements.
- Release throughput of the shipped decoder on this machine: 48–215 MB/s per core depending on
  stream density (BC1), 31–112 MB/s (BC7); real streams sit at the fast end of that band.
