# descriptor/host.rs — deep bug + perf hunt (Victory 2026.11.29.02)

Scope: `crates\victory-gpu\src\descriptor\host.rs` (owned, edited) and `crates\victory-gpu\src\descriptor.rs`
(read-only), plus the read-only context needed to verify suspects (`draw.rs`, `heap_hooks.rs`,
`victory-shader\emit\shader.rs`, `switch.rs`, `sampled.rs`, `apps\victory\src\play.rs`).

## Verdict on the four known suspects

### (1) The 1,000,000 view cap (NVIDIA) — VERIFIED, and .29.02 made it worse. Design-level; not fixable inside host.rs alone.

Current numbers (title heap = 1,245,184 slots, NVIDIA `PORTABLE_VIEWS = 1,000,000`):

| quantity | value |
|---|---|
| `null` (sentinel, `views - 1`) | 999,999 |
| `extra` dynamic slots (default `PORTABLE_DYNAMIC_DEFAULT`) | 393,216 |
| `fitted` = `null - extra` (host `count`) | **606,783** |
| alias band `[fitted, null)` | **393,216 title slots read live dynamic descriptors** |
| clamp band `[null, 1,245,184)` | 245,185 title slots read the null sentinel (benign) |
| total unserved | **638,401 of 1,245,184 (51.3 %)** |

The mission's numbers (fitted = 737,855, band 262,144, 507k unserved) were the previous default
(`extra = DYNAMIC = 262,144`). .29.02's `PORTABLE_DYNAMIC_DEFAULT = DYNAMIC + (DYNAMIC >> 1) = 393,216`
grew the **wrong-descriptor band by 131,072 slots** and moved its floor down to 606,783 — below the
title's observed high-water mark ("whose highest seen is about 720,000", host.rs:2885-2890). So slots
606,783..~720,000, which the title does write and read, now alias live per-draw table descriptors
(constant-buffer scratch views etc.): a shader picking such a slot by index reads another draw's data.
Worse than null, as suspected.

Why it exists: `dynamic()` hands out `self.count + first` (host.rs:3309), i.e. exactly the alias band;
`mirror_inner` drops every title write with `index >= self.count` (host.rs:5388). The shader-side clamp
(`victory_shader::emit::set_view_heap_limit`, emitted as `UMin(index, null_slot)` at *translation*
time, shader.rs:547-565) only redirects indices ≥ 999,999 to the null sentinel; band indices are
unclamped absolute heap reads. Dynamic slots must live below the null sentinel (they are read through
the same indexed path), so inside a 1,000,000-slot heap some title band always aliases them.

Candidate real fixes (all need cross-crate/layout work, so **reported, not implemented**):
- Clamp scheme B: put the null sentinel at `fitted`, dynamic slots above it, and translate with
  `set_view_heap_limit(fitted)` so every index ≥ `fitted` reads null. Requires `fitted` at shader
  translation time; the title makes 25 pipelines *before* it makes its view heap, so `count` is not yet
  known (`probe_view_limit`'s ONCE comment, host.rs:2825-2830). A conservative `fitted` floor of
  `null - PORTABLE_DYNAMIC_CAP` (= 475,711) *is* knowable up front and matches the highest title slot
  the .29.02 measurements saw ("no title slot past 475,711 was asked for"), at the cost of never
  serving [475,711, fitted) that today's layout does serve. This trade needs maintainer sign-off.
- A `DynamicSlots::reserve` API (slots.rs, not mine) so title-written band positions are never handed
  to lists; plus band-write tracking in `mirror_inner`'s currently dead `index >= count` branch.
- Minimum-risk mitigation (sketch in "races" below): null released dynamic ranges instead of leaving
  stale descriptors — itself not free of in-flight-read risk.

Heap-layout arithmetic audited clean: `fitted = null - extra` cannot underflow
(`PORTABLE_DYNAMIC_CAP = 524,288 < null`), `size = null + 1` no overflow, dynamic range ends exactly
at `null`, `fill_null` covers `[0, size)` in both raw-twin and plain layouts, `kept`/`twins`/`spanned`
vec sizes cover `count + extra`, strides table is `count + 2` u64 and `write_view_address` writes at
most `table[count]` (guarded `index < self.count`), `write_stride` is guarded by `SLOT_STRIDES_COUNT`
(2^21 > any slot index used). No off-by-ones in the null-slot math found.

### (2) TextureQueue churn — one real bug fixed (VICTORY_QUEUE_HOST_TEXTURES doc/code mismatch); fingerprint rechecks audited OK.

- **FIXED (bug 4 below):** `queue_host_textures()` read the switch as *on* when unset while its own doc
  says "Off by default" and the tuned play profile pins `VICTORY_QUEUE_HOST_TEXTURES=0`
  (`apps\victory\src\play.rs:102`, `scripts\play-foxhound.ps1:141`). Every host-written texture record
  (targets/depth/UAV textures the pass can never bring up to date) was queued as a no-op entry by
  default: the doc measured 58,978 of 90,699 served slots finding nothing to do in 5 s of a cutscene.
- Fingerprint rechecks: `recheck`/`later` backoff is `1 << looks` capped at the pass's `most`, with
  `looks` reset per write and FLAG_CHECKED/FLAG_MAPPED and their side maps kept consistent on every
  path (including `QueueBatch` deferred ops). No unbounded recheck loop found. The "28k waiting" census
  population is the documented recheck cohort (19,023 of 19,277 in one cutscene were recheck slots),
  controlled by the pass's `most` (draw.rs), not host.rs.

### (3) Per-write mutex costs — audited; existing mitigations are correct; one narrow race found (reported).

`queue_texture_inner`'s double-check against `QueueMarks` avoids the queue lock for unchanged writes
(`not_taken` batching), `QueueBatch` amortizes 64 ops per lock, `Made` is 512-sharded with per-slot
`quick` fast paths. No new safe perf win found here that is not already taken.

**Race (reported, not fixed — fix would need a design decision):** in `queue_texture_inner`
(host.rs ~4585-4595), the *second* early return happens **after** `bump_slot_state`, but its
"nothing changes" verdict is read from `marks`, which does not yet reflect another thread's still
-buffered `QueueOp::Write`. `QueueBatch::apply` then drops the buffered op on the state mismatch
(`after != state → continue`) with no verify-side correction for skipped ops, so a genuine title write
can lose its queue update (stale `due`/`written`; worst case the slot's newest texture is never
uploaded until rewritten). Requires: entry already queued + a buffered real write + a concurrent
seen-write whose first check fails on the keeps bit. Very narrow, flicker-class, but real. Fixing it
properly means making the state guard distinguish "superseded by a newer handler" from "state bumped
by a no-op", or flushing on state-bump; both change the linearization the batch machinery is built on,
so it is documented for the owner rather than patched blind.

### (4) mirror() truncation at `fitted` — behavior verified (see (1)); code paths audited.

`mirror_inner`'s `index >= self.count` branch (warn-once `HIGHEST`, host.rs:5388-5401) is exactly the
truncation; draw.rs's `mirror(...)?` turns it into a dropped table entry. The arithmetic is correct for
what it does; the unserved-band *semantics* are suspect (1). `mirror`'s lock/quick/unmake paths,
`mirror_after`, `mirror_batched`/`QueueFlusher` and `Copied` record diffing were audited: bounds,
poisoning and ordering (`Made` lock per slot, `quick` Release/Acquire, `slot_state` SeqCst fence
pairing with `QueueBatch::apply`) are consistent.

## Bugs found and fixed in host.rs (4)

1. **BUGFIX (high confidence) — `TextureQueue::changed_soon` lost `FLAG_SOON` under `VICTORY_DUE_INDEX=1`.**
   It set the flag via the flat `self.by_slot`, which is empty when `due_buckets` is in use, so a slot
   given up as streamed out whose memory came back never went first in the next pass (the documented
   behavior, GONE_NEUTRAL machinery). Now sets it through a new `DueBuckets::add_flags` where the entry
   actually lives. `add_flags` cannot disturb the O(1) census (`entry_census_kind` ignores FLAG_SOON).

2. **BUGFIX (high confidence) — `DueBuckets::collect_due_and_census` dropped `FLAG_SOON` from the
   again/fresh split** (`if e.looks > 0 || mapped` vs the flat branch's `... || e.flags & FLAG_SOON != 0`),
   sending "gone, then back" slots to the back of the service order instead of the front. Now matches
   the flat path exactly.

3. **BUGFIX (high confidence) — held+sampled early wake missing from the indexed path.** The flat
   `collect_due_and_census` serves a held slot before its held-back due frame when
   `sampled::sampled_lately(index, 24)` (host.rs ~1870); the `DueBuckets` path only visits `due <= frame`
   buckets and never woke it. Added the same wake over `self.held` (small), with identical
   classification, `checked` mapping and `c[1]`/`c[4]` accounting.

4. **BUGFIX (high confidence, doc/code mismatch) — `VICTORY_QUEUE_HOST_TEXTURES` default.**
   Code was on-unless-`=0`; the doc says "Off by default" and the shipped play profiles pin `=0`.
   Now off-unless-`=1` (same pattern as `show_new_later`), doc parenthetical updated. Effect: host-written
   texture records leave the queue as buffer views' do (`title_fills` textures still queue); the
   `HOST_TEXTURES_LEFT_OUT` counter now counts in default runs, and the queue lock / due set shrink
   (the measured 58,978/90,699 no-op cohort disappears).

Regression coverage: the `due_buckets_matches_flat_texture_queue` randomized equivalence test now also
applies `changed_soon` (op 10 of 12), which fails before fixes 1-2 and passes after.

## Reported, not fixed (out of host.rs-only safe scope)

- **Alias band reads live dynamic descriptors** (suspect 1): see design sketch above. Additionally,
  `release`/`release_batch` with `retire_resources` takes the slot's `kept` resource and retires it
  while the descriptor stays in the heap: after retirement an aliased band read (or a re-run list) can
  hit freed memory — the exact GPU-page-fault class the `kept` comment guards title slots against.
  Nulling the released range is one `CopyDescriptorsSimple` per range, but `State::drop` can release
  while submissions are still in flight, where nulling would replace correct in-flight data; needs the
  owner's call.
- **`queue_texture_inner` state-bump race** (suspect 3): above.
- **Perf recommendation:** `due_index()` (`VICTORY_DUE_INDEX=1`) is documented off-by-default but its
  own A/B (host.rs:1376-1384) shows queue-lock hold 75→41 ms/5 s and better p95 frame times. With
  fixes 1-3 the indexed path is now parity-clean with the flat path, so flipping its default is much
  safer than before; left to the owner because the doc explicitly says "off by default".
- `HostHeap::mirror_for_pass` (&self variant, host.rs:4658) is dead code (draw.rs uses the batched
  `QueueFlusher::mirror_for_pass`): pre-existing dead_code warning; kept because `FOR_PASS` docs/tests
  reference it.

## heap_hooks.rs (new in .29.02) — what changed relative to this file

`VICTORY_HEAP_HOOKS=1` (off unless asked for): title stores into the view heap are hooked at load and
journaled per 32-byte slot instead of the 64 KiB page-block scan in `sync_heaps`. Integration with
host.rs is narrow and correct as far as this file goes: `heap_hooks::changed(at, len)` is called
lock-free from `page_written` (host.rs:944) and `remapped_ranges` (host.rs:1084) before the
PAGE_WRITTEN/REMAPPED ranges are recorded, and `descriptor.rs` routes record writes/copies through
`heap_hooks::write/copy/adopt/reguard/take`. The host slots are made by the same code; only *which*
slots are looked at changes. No queue/descriptor ordering hazard found at the seams (`changed()`'s
journal is taken by a sync round that begins after the submission, per its header).

## Checks and tests

- `cargo check -p victory-gpu`: **PASS** (exit 0). 17 warnings, all pre-existing and outside my edits
  (unused imports/vars in shader_cache/host/streamline/pipeline/shadow/watch; one dead-code warning for
  `HostHeap::mirror_for_pass`, pre-existing).
  (The shared tree was mid-edit by sibling subagents during this session: `victory-shader/structure.rs`
  and `victory-gpu/streamline*` transiently failed to compile between 11:53 and 12:10; I did not touch
  them, retried, and the tree converged.)
- `cargo test -p victory-gpu --lib`: **922 passed, 1 failed, 60 ignored** of 983. The single failure is
  flaky GPU-load-dependent and in sibling territory (`host::card_steps::…places_written_after_sending_are_learned`
  on one run, `host::uav_pool::…host_list_uav_pool_lifecycle_retire_trim_and_info_queue` on the next);
  **both pass when run individually** and neither touches `descriptor/` code.
- `cargo test -p victory-gpu --lib descriptor::` (my area): **102 passed, 0 failed, 2 ignored** —
  including `due_buckets_matches_flat_texture_queue` with the new `changed_soon` coverage,
  `host_heap_honors_dynamic_slots_within_portable_views_cap`, `dynamic_slots_for_portable_and_uncapped_hosts`,
  and the batch/race tests (`queue_batch_concurrent_published_writes_and_removes_stay_consistent`).

## SCHEME B IMPLEMENTED (2026-11-29, follow-up session)

The "clamp scheme B" candidate fix from suspect (1) above is now implemented.
**One shader-cache retranslation is EXPECTED after this change** (the clamp
parameters joined `translation_fingerprint`/`host_settings`, and the
translator's sources changed — the cache key covers both, so no stale
translation can be served). Accepted.

### Design (the layout)

- **Null sentinel at the mirrored boundary.** `scheme_b_split(count, null,
  extra) -> (fitted, null_slot)` (host.rs): `null_slot = null −
  PORTABLE_DYNAMIC_CAP` (475,711 on the 1,000,000-slot NVIDIA heap), `fitted
  = min(count, null_slot)` — the effective mirrored boundary. A heap too
  small to reserve the band gets the legacy split and `null_slot == 0`.
- **Dynamic table slots above the sentinel**: `first_dynamic = null_slot + 1`
  (new `HostHeap::first_dynamic`), the dynamic run at
  `[null_slot + 1, null_slot + 1 + extra)` — which ends exactly at the heap's
  end when `extra == PORTABLE_DYNAMIC_CAP`. No title band aliases them any
  more. `dynamic()` returns absolute indices from `first_dynamic`; `release`,
  `release_batch`, `take_kept` and `slot_story` follow; `kept`/`twins`/`spanned`
  are sized `first_dynamic + extra` (they index absolutely).
- **Unserved band**: title writes at index ≥ `fitted` are dropped
  (`mirror_inner`, unchanged — `count` *is* `fitted` now), so the sentinel
  slot and the reserved band can never hold a live descriptor.

### The shader clamp (two-tier; `emit/shader.rs`)

`Clamp::{Title, Host, Bounded}` replaces `bounded: bool` in
`heap_handle_at`:

- **Title** (a title-computed index — `Source::Fetched`/`Lanes`, ResourceHeap
  words, any tree not all table-word leaves): `UMin(index, sentinel)` — "reads
  at or past fitted get the NULL slot". Sentinel 0 falls back to the legacy
  `UMin(index, view_heap_limit())` (the `VICTORY_VIEW_LIMIT`/offline-translate
  path is intact; `set_view_heap_limit`/`view_heap_limit` semantics unchanged,
  they still mean "last slot of the heap").
- **Host** (a heap word the host wrote — `RootType::Table` user-data words,
  fresh-table byte offsets, `USER_MEMORY_BASE` memory-view slots; plumbed via
  `Lower::host_worded`/`clamp_for` in `emit/lower.rs` and `lower/amd.rs`, and
  `memory_view`/`memory_handle`): clamped to `view_heap_limit()` only, so it
  reaches the dynamic slots above the sentinel while staying in-heap.
- **Bounded** (raw twins): unclamped, as before.

Fingerprint: `view_heap_sentinel()` added to `translation_fingerprint()`
(emit/mod.rs) and `host_settings()` is now `[u32; 5]` (lower.rs) — both clamp
values are cache keys ("changing them must invalidate the shader cache").
`emit/mod.rs` re-exports `set_view_heap_sentinel`/`view_heap_sentinel`;
`probe_view_limit` sets the sentinel alongside the limit (knowable up front:
475,711 before the title's heap exists).

### Trade-offs accepted (for the maintainer's sign-off ledger)

- Slots [475,711, 606,783) that today's layout serves are never served now
  (the report's stated cost); per the .29.02 measurements "no title slot past
  475,711 was asked for". Tables reaching them still work: `needs_snapshot`
  copies them afresh into dynamic slots.
- `dynamic_slots_for` now caps `extra` at `PORTABLE_DYNAMIC_CAP` on uncapped
  hosts too (524,288, down from up to 1,048,576): above the sentinel exactly
  that many fit. The 393,216 default measured adequate in the .29.02 walk.
- Residual, narrow: a table the host *declines* to snapshot (misaligned base,
  sampler heap) whose entries cross `fitted` reads the dynamic band under the
  Host tier — the same class as today's bug, rare, and draw.rs-side
  (`user_value`) sanitizing would close it; left to draw.rs's owner.

### Checks (all after the change)

- `cargo check -p victory-gpu -p victory-shader` **PASS** (17 warnings, all
  pre-existing; none from these edits).
- `cargo test -p victory-shader`: **464 passed, 0 failed, 9 ignored**.
- `cargo test -p victory-gpu --lib`: **926 passed, 0 failed, 60 ignored**
  (incl. the previously flaky card_steps/uav_pool tests, green this run).
- `cargo test -p victory-gpu --lib descriptor::`: **103 passed, 0 failed,
  2 ignored**.
- New regression tests (both pass):
  `descriptor::host::tests::scheme_b_resolves_the_old_wrong_descriptor_band_to_null`
  — builds the 1,245,184-slot title heap on the 1,000,000-slot host heap,
  writes a live dynamic descriptor at slot 800,000 (in the old
  wrong-descriptor band), and asserts every band slot
  [606,783..999,999)+ resolves via the clamp to the null sentinel at 475,711
  (which keeps no live descriptor) — and
  `emit::shader::tests::title_heap_indices_resolve_to_the_null_sentinel` —
  asserts the emitted `dx.op.binary` UMin: Title index 800,000 clamps to
  475,711, a Host word to the heap's end (999,999), a twin unclamped.
- Updated to the new layout (assertions were layout constants):
  `dynamic_slots_are_held_until_released`,
  `dynamic_search_can_find_a_run_across_the_cursor`
  (now relative to `first_dynamic`), and
  `host_heap_honors_dynamic_slots_within_portable_views_cap`
  (`count == 475,711`, dynamic band at `475,712..`, exact fill at the cap);
  `dynamic_slots_for`'s uncapped expectation (`DYNAMIC << 2` → the cap).

## REGRESSION 2026-11-29 (black screen, 1,343 untranslated) — INVESTIGATED AND FIXED

Scheme B is **exonerated**; the evidence (pristine-tree diff + play logs) names
three other causes. (Scheme B's translation delta is one `UMin` constant;
`Tag::Clamp` is only counted by the census; the 1,340 failures die in
`Container::parse` *before* any lowering code runs.)

### Root causes

1. **`untranslated=1343` = the PSO-proxy feature (stub pipelines phase B), on
   by default.** `device::unknown_pipeline` (0x1c8) now answers `S_OK` with a
   proxy whose stages are the description's *raw loose parts*
   (`pipeline::proxy_graphics`); `make::now` refuses them with
   `error=not a DXBC container` — 1,340 × stage="vertex" (baseline logs: **0**),
   plus the 3 known GFX10 wave64 ones. Worse, the proxy answers `S_OK` where
   the title's call used to fail, and this title **falls back on failure**
   (baseline renders fine with 0x1c8 refused): the stub takes the fallback's
   place and its draws drop.
2. **Black screen = the compile-memory guard storm.** The 1,929–2,401
   "host pipeline failed 0x8007000e" are `memguard` *put-offs*
   (`memguard::refusal()` is `E_OUTOFMEMORY`), not driver failures. Trigger:
   **session 22:28 shows the fingerprint cache-miss storm** — 410 full
   retranslations, 92.4 s of translator churn — and both new-build sessions
   cold-compile ~3,087 pipelines because the *pipeline library* names hash
   the translated DXIL and the warm runs were configured with
   `VICTORY_VIEW_LIMIT` **only**. One compile was measured at **1,363 MB**
   (the pristine measurement counts the process's private growth in the
   window — the startup's own allocations; its doc admits the bias; old-exe
   warm runs compile the same programs at ≤105 MB). The expectation poisoned,
   everything was put off, and "it is made again later" never came
   (`retried=0`).
3. **Mission item 4 — preload vs play sentinel: NOT consistent (my bug).**
   `translate --warm` with `VICTORY_VIEW_LIMIT=n` set only the limit
   (sentinel 0 → legacy clamp); play probes `views-1` (sentinel 475,711) —
   different `translation_fingerprint`/`host_settings` **and different
   translations**, so the warm shader cache and the warm pipeline library
   never served play.

### Fixes (all in this tree; scheme B kept intact)

- **`emit/shader.rs`**: `set_view_heap_limit` now derives the sentinel
  (`view_heap_split(null) = null - VIEW_SENTINEL_GAP`, 524,288) — every way
  of telling the translator the heap (probe, `VICTORY_VIEW_LIMIT`) derives
  the same split; `set_view_heap_sentinel` still overrides (0: legacy).
  `VIEW_SENTINEL_GAP == PORTABLE_DYNAMIC_CAP` is a compile-time assert at the
  constant's definition in `descriptor/host.rs`. New test
  `the_view_sentinel_follows_the_limit` pins 999,999 → 475,711.
- **`device.rs`**: `VICTORY_PSO_PROXY` now **opt-in** (was opt-out) —
  untranslated returns to 3 and the title's fallback is not stolen.
  (The stub-draw diagnostics remain under `VICTORY_PSO_PROXY=1`.)
- **`compilemem.rs`**: a put-off decays the expected compile size 5 % (as a
  new sample does), so one misattributed sample cannot freeze admissions for
  the run.
- Post-deploy: run **`victory warm` once** (library names change with the
  translator), then play.

### Checks

- `cargo check -p victory-gpu -p victory-shader` (and `--tests`): clean.
- `cargo test -p victory-shader`: **465 passed, 0 failed** (incl. the new
  split test and the scheme B emission test).
- `cargo test -p victory-gpu --lib`: **925 passed, 1 failed, 60 ignored** —
  the failure is the pre-existing flaky
  `host::uav_pool::…lifecycle_retire_trim_and_info_queue` (the first report's
  known flake; passes in isolation, `descriptor/` untouched by it).
- `compilemem` tests: 10 passed; the scheme B tests all pass unchanged.

## REGRESSION 2026-11-29b (gray cutscene, seconds-per-frame) — INVESTIGATED AND FIXED

The translation fix holds (`untranslated=3`); this pass fixes the layer
under it. Root causes, from the failing session
(`victory-nvidia-play-20261129-232744-8688.log`), the warm's own output and
the cache files:

### Q1 — why play needed 2,000+ cold compiles after `victory warm`

Cross-checking the play log against `warm-done.txt`: **all 272 single-hash
failed keys were never made by any warm**, and none of them are in
`known-pipelines.bin`. Two causes, both fixed:

1. **The warm ran without the play profile's switches.** A run's switches
   (`play::settings`: the tuned profile — `VICTORY_BVH_MISS=1`,
   `VICTORY_QUEUE_HOST_TEXTURES=0`, … — plus the F1 menu's) decide what
   translates and what is left out ("no host pipeline … the run's switches
   leave out"). A bare `victory warm`/`victory preload`/`translate --warm`
   translates with defaults: the run's pipelines were left out (the warm's
   58,552 "have no host pipeline" of 88,586 — now explained: hull/domain/
   geometry entries that no build serves, *and* everything only the profile's
   switches enable) or stored under names the run never asks for. The book
   itself is not stale: 88,609 entries, kept current by
   `VICTORY_PIPELINE_BOOK=1`.
2. **Plain warm only primes the driver's cache, which is kept by program**
   (warm's children are `victory.exe`; a run is the title's process — the
   code says as much in `mark_fingerprint`), and it never fills
   `host-pipelines.bin`. The run demonstrably *loads* from the library
   (`loaded=1017`, 2 ms each) — that is the store that serves it.

**Fixes:** `play::apply_switches()` applies the run's switches to
`victory warm`, `victory preload` and `translate --warm` before they work
(their children inherit them); `victory warm` now defaults to `--used`
when a used-pipeline list exists (`--all` restores the full sweep, exactly
`preload`'s rule) and ends with `warm::into_library` — the library fill
`preload` already did — so a warm stores what the run loads.

### Q2 — the commit (34 GiB class): verified bounded

The real commit (`PagefileUsage`) peaks at **24.3 GB** of a ~32 GB limit,
not the census line's 45 GB (that counts file-backed mapped pages too:
images, and the driver's shared spill). Breakdown: the title's own
xMem ≈ **11.8 GB** — matching its own `used_mb=11837` accounting exactly,
so **the spare-pool fix holds**: commit follows the live-pages high-water
(`XMem heap blocks 0`, sections plateau); host copies of title memory 5.0 GB
(4,118 copies — the cutscene's streamed spans; plateaus at ~4,130, not a
leak); unnamed driver/heap 2.3 GB; and the biggest single holders are
driver shared-memory regions (6.2 GB + 2.0 GB mapped) — the VRAM-overcommit
spill with the card at 11.0/10.9 GB. The pipeline library is file-mapped
(166 MB — **not** commit; `trim()` releases its physical pages; the 947 MB
and 973 MB `.bak-*` files are quarantined disk copies only). So the machine
sits at the edge because the game itself is a ~12 GB game — the guard must
cope, not starve (below).

### Q3 — the starvation: put-offs now land, and are not failures

The 1,427 "host pipeline failed … 0x8007000e" were **memory-guard put-offs
recorded as failures** (the `VICTORY_SHADER_CAPS` `retried` counters count a
different retry — that is why they read 0). The put-offs did retry through
`make`'s defer path; they never landed because `decide` held the full
4 GiB commit floor even with **nothing running** — once free commit sat
under it (2.7–4.0 GB), every attempt was refused for ever (2,019 put offs,
gray cutscene). And the pre-trust guess of 1 GiB (eight times the learned
129 MB mean) pushed the guard over its floor at the start of a run.

**Fixes** (`compilemem.rs`, `pipeline/host.rs`):
- A **lone** compile (nothing running) goes ahead whenever the PC has room
  for it alone (its expected size + 256 MB keep); the full commit floor
  stays for compiles beside others. Put-offs retry *and land* within a
  frame or two of the next ask.
- `FIRST_GUESS` 1 GiB → 512 MB (between the 129 MB mean and the 676 MB
  biggest real compile; a measured peak still raises it at once).
- A memory-guard put-off is **not recorded as a failed host pipeline**
  (`compilemem`'s "never recorded as refused" contract): `refused::failed`
  is skipped when the guard deferred the compile, so "pipeline failures"
  counts real refusals again (the baseline's ~74, not 1,427).

### Q4 — considered

- `warm` defaulting to `--used` when a used list exists: **done** (with
  `--all`, as `preload` has).
- "Should the library not be kept whole in memory?": the mapping is
  file-backed — it costs no commit (procmem even subtracts it) and
  `trim()` drops its physical pages; no change needed.

### Checks

- `cargo check -p victory-gpu -p victory-shader -p victory`: clean.
- `cargo test -p victory-gpu --lib`: **929 passed, 0 failed** (incl. the
  updated `compilemem` contract tests —
  `a_lone_compile_goes_ahead_where_the_pc_has_room_for_it_alone` is the
  regression test for the starvation).
- `cargo test -p victory-shader`: **465 passed, 0 failed** (`untranslated=3`
  behavior untouched).
- `cargo test -p victory`: **87 passed, 0 failed** (`preload_used`, the
  warm defaults' rule).
- Post-deploy: run `victory warm` once (it now applies the play switches and
  fills the library), then play.
