# 2902 — victory-gpu root remainder: device/object/pipeline/signature/root/sampler/tdr/faultbook/cores/lib

Scope (exclusive): `crates\victory-gpu\src\{device,object,pipeline,signature,root,sampler,tdr,faultbook,cores,lib}.rs`
plus a panic sweep of the small unclaimed files. Files owned by others were read
for context but never edited (`pipeline\*.rs`, `host*.rs`, `draw.rs`, `watch.rs`,
`victory-shader\*`, …).

Build/test (this tree, shared with other agents mid-edit):

- `cargo check -p victory-gpu` — **OK** (exit 0). Two intermediate runs failed only
  on other agents' in-flight edits (`alias_rt.rs` `OverflowPool` missing `handed`;
  `streamline\probe\fg.rs` `Noted` missing `frame`; a `list.rs` delimiter), all
  resolved by their owners while this session ran.
- `cargo test -p victory-gpu` — **921 passed, 2 failed, 60 ignored**. The 2
  failures are parallel-load flakes in *other owners'* files
  (`host::card_steps::places_written_after_sending_are_learned`,
  `watch::rangelock::a_writer_waits_for_readers_that_meet_it_and_not_for_others`
  — a 50 ms scheduling race); both **pass in isolation** (re-run `--exact`: ok).
- Owned modules, clean: `device::` 14, `object::` 6 (+1 bench ignored),
  `root::` 14, `signature::` 6, `sampler::` 5, `cores::` 6 (+2 ignored),
  `tdr::` 5, `pipeline::` 70 (+2 ignored) — **126 passed, 0 failed**.

---

## 1. Headline: device method 0x1c8 no longer drops the title's pipelines — a
proxy `ID3D12PipelineState` is handed out (the "safe partial")

The two unimplemented console PSO-creation slots (0x1c8
`DeserializeGraphicsPipelineStateX`, 0x218 `DeserializeComputePipelineStateX`)
make GTA6 go without up to 338 draws a frame. A full implementation of 0x1c8 is
**not** reachable from this file set (see §2 for exactly what is missing), so the
stopgap of `victory-source-patches/05-stub-pipelines.md` phase B is implemented,
scoped to **0x1c8 only**:

- `device.rs::unknown_pipeline::<0x1c8>` with a non-null description now returns
  `S_OK` and hands out a real, COM-correct `ID3D12PipelineState`
  (`pipeline.rs::proxy_graphics`) built on the object machinery: `QueryInterface`
  answers `ID3D12PipelineState`, `GetDevice` the device, private-data/name
  benign, `Release` frees it. Rollback: **`VICTORY_PSO_PROXY=0`** restores the
  exact old refusal (null description also stays refused — not a call the title
  makes).
- The proxy keeps the description's **PS/VS stage code** as shader *containers*
  (pairs 2 and 4 of the description), so every draw it loses is counted in
  `DROPS` as `"vertex <hash> + pixel <hash>"` and "shader does not translate"
  names the real console code — the per-hash attribution the 0x1c8/0x218
  investigation needs. Containers are deduped by content hash (bounded: the
  description's code, ≤ a few KiB a stage).
- No host pipeline is ever attempted: the `make::Pending` is refused once at
  creation (`make::now`) on the calling thread, so the first draw does not queue
  it to a worker and wait out the frame budget. Every later draw sees the cached
  refusal (`made = Some(None)`) — two atomic loads, no scheduling cost.
- It deliberately rides the normal "no host pipeline" path (not `left_out`), so
  draws land in `DROPS`/`make::missing` where the draw-side stub (phase A, draw.rs
  — another owner) will pick them up and colour them. The seam
  `pipeline::host_pipeline` is untouched (returns `None` for proxies, as the
  design requires).

**Why not 0x218:** refusing compute is *measured* better — on failure the title
rebuilds those pipelines from containers via method 0x1f0, and a play session
gave 765 translated programs / 3 % dropped draws on the fallback vs 225 / 29 %
when the loose parts were loaded (`pipeline.rs::create_loose_compute` comment).
A proxy would suppress the fallback. Unchanged.

Tests: `device::tests::a_graphics_deserialize_hands_out_a_proxy` (hand-out,
stage naming, interfaces, refcount-to-zero, empty-description proxy) plus the
pre-existing slot test unchanged.

## 2. What a real 0x1c8 decode still needs (verified blockers, for the next agent)

`33-decode-pso-hex-dumps.md` **was never written** (checked) and no
`VICTORY_DUMP_PSO`/`VICTORY_DESERIALIZE_DUMP` `.bin` dumps exist anywhere under
`New folder`. The description layout is known (root signature, 388-byte register
packet, metadata, then per stage PS/VS/GS/ES/HS/LS/FS its code and metadata as
(pointer, size) pairs — `device.rs::deserialize_parts`), and
`victory_shader::loose_metadata` **already decodes the graphics stage metadata
(version 2, records from +0x10)**. The blockers:

1. **Per-stage hardware registers** (SPI_SHADER_PGM_RSRC1/2: wave32/64, VGPRs)
   live in no known loose part; compute gets them from the FSPX kind-0 0x1c-byte
   packet, graphics has only the one 388-byte pipeline packet (undecoded).
   `NativeProgram` cannot be built without them ("a guessed one would run the
   code wrong" — house policy).
2. **Stage I/O** (VS outputs / PS inputs, semantics) is only in the console
   compiler's FSSM "stage data", not in the loose metadata — the host shader's
   signatures cannot be emitted without it.
3. **The 388-byte register packet** (blend/rasterizer/depth/target) →
   `pipeline\host.rs::GraphicsState` + input layout is not decoded;
   `HostPipeline::new` refuses without a GraphicsState ("graphics state not
   kept (plain description)").
4. `victory-shader`'s `fspx_program` hardcodes `HwStage::Cs`; a graphics sibling
   (or an FSSM writer from loose parts) is needed in a crate this session does
   not own.

With dumps (`VICTORY_DUMP_PSO=<dir>`, already in device.rs) items 1–3 become
forensics rather than guesswork. Until then the proxy is the ceiling.

## 3. Bug fixes

| Where | Bug | Fix |
|---|---|---|
| `root.rs` | `ROOT_SIGNATURE_IIDS` omitted `PAGEABLE_IIDS[0]` (**ID3D12Pageable**): `ID3D12RootSignature` derives from `ID3D12Pageable` (d3d12.h) and every other device child here answers for it ("every device child" — `resource.rs`), but QI for it returned `E_NOINTERFACE`. Command *allocators* (not pageable on PC) include it; root signatures (pageable) did not — backwards. | Added the IID; test `root_signatures_answer_for_the_pageable_interface`. **Confidence: high.** |
| `lib.rs` | `pub use host::log_defrag_counters;` had no `#[cfg(windows)]` while `mod host` is windows-only — every non-Windows build of the crate broke on it (all sibling `host` re-exports carry the cfg). | cfg added. **Confidence: high.** |
| `signature.rs` | `CreateCommandSignature` copied `desc.count` entries of title memory with no bound: an implausible count (title data) with a mapped pointer copied gigabytes or faulted on unmapped pages. | Refuse `count > 256` as `E_INVALIDARG` (real signatures hold <10); test added. **Confidence: medium.** |
| `cores.rs` `carve_core` | The "primary logical processor" of the carved core was `sets.iter().find(...)` — whichever member came first in the system's order, which could name the SMT sibling; `carve_submit_core_alone` takes `min_by_key(lp)`. | `min_by_key` for consistency; existing test (`the_cores_under_the_larger_cache_are_told_apart`) still passes. **Confidence: medium.** |

## 4. Perf: hard thread affinity restored (it is missing in .29.02)

Verification asked for by the mission: .29.02's `cores.rs` still has
`SetThreadSelectedCpuSets` (5 call sites) and affinity-mask *checks*
(`GetProcessAffinityMask`: "the process was started with an affinity mask: it is
not placed"), but the old tree's **PR #2039 hard-binding** (`impl-affinity.md`:
`SetThreadAffinityMask` behind the preference — the preference is not honoured by
the scheduler and is a **no-op under Wine**, issue #2037: frame-critical threads
on slow cores in 1,529/24,021 looks) is **absent**: no `bind_fast`, no `Role`, no
`VICTORY_AFFINITY`. Reimplemented in `cores.rs` exactly as designed:

- `pub enum Role { Waited, Helper, Ahead }` (stages 1/2/3 of `VICTORY_FAST_CORES`),
  `pub fn fast_mask()` — one LP per fast core (lowest LP of each best-class core,
  SMT siblings left free; 0 on a uniform CPU, where nothing is bound),
  `pub fn bind_fast(role)` — `SetThreadAffinityMask` to one LP, round-robin over
  the mask's bits so no LP takes more threads than the next.
- Wired into `ask()` — the shared body of `keep_on_fast_cores` /
  `keep_helper_on_fast_cores` / `keep_many_on_fast_cores` — so **every existing
  role-tagged spawn site is covered with zero spawn-site changes**:
  `victory-send`, `victory-late-wait`, `victory-relay`, `victory-aside`,
  `victory-late-fills`, `victory-ask`, `victory-heap-sync`, `victory-wide`,
  the `land` helper pool and (through `keep_submit_core`) `victory-submit`.
- Gating as specced: `VICTORY_AFFINITY=0` (old behaviour) | `1` default (stages
  1–2) | `all` (stage 3 too); bound only when `VICTORY_FAST_CORES` would ask
  (legacy `=0` stays a full opt-out); skipped when `place_process` carved a
  submit core (mutually exclusive with `fast_mask != 0` anyway: carving needs a
  uniform CPU). `SetThreadSelectedCpuSets` calls are untouched and still run.
- Expected wins (upstream-measured): texture threads 28.8 → 7.8 ms/frame,
  slow-core spill 6.4 % → 0, incl. under Wine.
- `lib.rs`: `mod cores` → `pub mod cores` (exposes only `Role`, `fast_mask`,
  `bind_fast`), so `victory-hle`'s dstorage workers can opt in with
  `bind_fast(Role::Ahead)` (stage 3; their spawn-site touch is another owner's).
- Tests: one-LP-per-fast-core property against the live topology, role/stage
  mapping, bind smoke test (3 new; `cores::` 6 passed).

Not done (other owners' files, per `impl-affinity.md`'s remaining spawn-site
touches): `texture\ahead.rs` uploads-ahead → `keep_helper_on_fast_cores`,
`copystat.rs` memory-map thread, `pipeline\make.rs` workers → `bind_fast(Ahead)`,
`victory-hle` dstorage.

## 5. Reviewed clean (no changes)

- **object.rs** — refcount/lifetime sound: `release_boxed` takes the last ref
  with `fetch_update(AcqRel)` and clears private data before `Box::from_raw`;
  `add_ref_alive` refuses resurrection and `u32::MAX` overflow; `answer`
  null-writes `out` on failure; `missing_table` keeps every unwritten slot a
  logging stub (160-slot cap asserted). No leaks: `hand_out` drops the Box on
  every early return.
- **device.rs vtable** — all 44 filled slots re-derived at 8-byte stride against
  the named test (0x1c8/0x218/0x1e8/0x1f0/0x228/0x230/0x238/0x248/0x250/0x258/
  0x260/0x270/0x278/0x280/0x288/0x2b0/0x360/0x3f8/0x428 …); table is 160 entries
  ≥ `console_slots::DEVICE` 139. No mismatch found.
- **sampler.rs** — D3D12 filter/reduction encoding, LOD clamping, comparison
  gating all correct and test-locked; `aniso_point_mip` caching holds a COM ref
  against ABA. Clean.
- **tdr.rs / faultbook.rs** — read-only TDR telemetry and the diagnostics fault
  book are as designed; report 27 confirms the proactive watchdog lives in
  `host.rs` (other owner). `faultbook` windows/records logic is sound (records
  after `ON` clears can leak ≤1 record between windows — diagnostics only,
  left as is).
- **Small unclaimed files** — panic sweep (`unwrap`/`expect`/`panic!` slicing):
  only `primitive.rs:46`, whose `try_into().unwrap()` sits behind a
  `stride.saturating_sub(at) >= 4` guard and in-bounds chunk math. Clean.

## 6. Notes for other owners

- Flaky under full-suite parallel load (pass `--exact` in isolation):
  `host::card_steps::places_written_after_sending_are_learned`,
  `watch::rangelock::a_writer_waits_for_readers_that_meet_it_and_not_for_others`
  (its 50 ms sleep assumes the writer thread is scheduled promptly).
- Transient compile breaks seen mid-session (already fixed by their owners):
  `alias_rt.rs:507` (`Option::get_or_insert_with` called on a `HashMap` +
  `OverflowPool` missing `handed`), `streamline\probe\fg.rs` (`Noted` missing
  `frame`, `SUBMITTED` type flip), `list.rs` delimiter.

## 7. Env switches added

- `VICTORY_PSO_PROXY=0` — 0x1c8 refuses with `out` null exactly as before
  (default: proxy on).
- `VICTORY_AFFINITY=0|1|all` — hard thread affinity: off / stages 1–2 (default)
  / every role (stage 3 too). `VICTORY_FAST_CORES=0` remains a full opt-out.
