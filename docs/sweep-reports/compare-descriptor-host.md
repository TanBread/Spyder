# compare: `crates/victory-gpu/src/descriptor/host.rs` — PRISTINE .02 vs OURS .02 vs THEIRS .05

Date: 2026-11-29. Read-only comparison; no code changed.

Trees:
- PRISTINE .02 = `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02`
- OURS .02     = `Desktop\VIctory-NVIDIA-2026.11.29.02`
- THEIRS .05   = `victory-source-2905\VIctory-NVIDIA-2026.11.29.05`

Method: no git/python on the box, so a Myers O(ND) line diff was built and then
**validated**: the edit script applied to pristine reproduces each tree's file
byte-for-byte (diagonal ops verified, end-of-file counts verified). Change
counts measured: **OURS 372 added / 56 deleted = 428 churn lines** (prompt says
426 — same order, minor counting convention), **THEIRS 123 added / 8 deleted =
131** (prompt says 129). Both diffs read in full.

Scale: pristine 10,658 lines → ours 10,974 (+316) / theirs 10,773 (+115).

**Change-set topology: 26 hunks (ours), 4 hunks (theirs). The two change-sets
are line-disjoint — not one hunk shares a function.** Details in §4.

---

## 1. THEIR changes inventory (pristine → theirs .05)

### T1 — `RemapQueue::record` rewrite (pristine 988–1004) — **PERF + robustness**
Bug class: **overflow churn / spurious full-heap rescan storms in the memory-remap
history, plus a `limit == 0` panic.** Confidence: **high** (their own tests
demonstrate the old behavior fails).

Pristine semantics:
- Coalesce only `*last_end == start` (strictly forward, exactly-consecutive
  pages, order-sensitive): a burst like `(20,30),(10,20),(15,25)` grew the queue
  to 3 entries where 1 range suffices.
- On overflow: unconditionally `pop_front()` the **oldest** entry — including
  *published* history — setting `evicted`. Any heap whose `remap_cursor <
  evicted` then gets `snapshot() == None` → **full placed-slot rescan** (every
  placed slot re-marked due). Multi-threaded page-write bursts (the title's
  recording threads) hit `limit` (32,768) regularly → recurring rescan storms.
- `limit == 0` → `ranges.len() == limit` with an empty deque → `pop_front().unwrap()` **panic**.

Their semantics:
- `limit == 0` guarded up front (`evicted = latest; return true`).
- Coalesce overlapping **or touching**, either order: `start <= *last_end && end
  >= *last_start`, tracking `last_start` too (`min`/`max` widening).
- Overflow now **compacts the unpublished suffix first**: drain unpublished
  (`seq > published`), `join()` them with the new range, and only if still over
  `limit` evict from the published front (`evicted` set, `overflow = true`); if
  the unpublished tail alone exceeds the remaining room, the oldest unpublished
  entries are dropped and `evicted = self.latest` (conservative: forces every
  lagging cursor to rescan — sound, because dropped unpublished content is
  otherwise silently lost).
- Returns accurate `overflow` per path.

Bug class tags: `queue-overflow`, `rescan-storm`, `panic-edge`. Net effect:
bursts over the same texture regions coalesce O(1) and no longer evict
published history → no spurious full-heap rescans.

### T2+T3 — `HostHeap::refresh_remapped` cursor stall (pristine 3553/3567) — **PERF**
Bug class: **remap cursor never advances on the `slots.is_empty()` early
return.** Confidence: **high** (their test `refresh_remapped_advances_cursor_when_no_slots_match`
fails on pristine).

Pristine: `*cursor = latest;` sits at line 3567, *after* `if slots.is_empty() {
return 0; }` at 3554. When a remap range matched **no** slots (the common case:
most remapped memory holds no placed texture), the cursor stalled. Consequences:
(a) the same history entries re-scan every frame; (b) worse, once those entries
age out of the queue (eviction), the stalled cursor `< evicted` trips
`snapshot() == None` → **spurious full-heap rescan** marking slots due that
nothing touched. Their test's part 2 pins exactly this: with the cursor
advanced, the later eviction must *not* mark slot 1 due.

Their fix: move `*cursor = latest;` to immediately after `slots.retain(...)`,
before the empty check. Correct and minimal (the slot list is already computed
under the history lock; advancing early is safe).

### T4 — tests (pristine 8603+, pure additive)
- `remap_history_compacts_unpublished_bursts_without_evicting` (T1).
- `refresh_remapped_advances_cursor_when_no_slots_match` (T2/T3), using
  `HostHeap::new(false, 8)`, `note_buffer`, `texture_slots_due`,
  `texture_slot_done`, `refresh_remapped(&Mutex<RemapQueue>, frame)` — all APIs
  untouched by ours (see §4).

**Not present in theirs (verified across all 4 hunks):** anything touching the
clamp / null-sentinel / descriptor-band layout, `first_dynamic`, `count`,
`extra`, `HostHeap`'s struct fields, `queue_texture_inner`, `QueueBatch::apply`,
`TextureQueue`/`DueBuckets`, `queue_host_textures`. Their file is pristine
everywhere else.

---

## 2. OURS (pristine → ours .02), labeled

Scheme B = "null sentinel at `fitted`, dynamic slots above the sentinel,
`first_dynamic` split". The wrong-descriptor band: on a 1,000,000-slot host heap
the old layout put dynamic table descriptors at [606,783, 999,999), which
title-computed indices below the title's ~720,000 high-water mark could read —
live per-draw descriptors as if they were title slots (wrong data, corrupted
draws).

| # | pristine lines | what | label |
|---|---|---|---|
| H1 | 168–180 | `HostHeap` struct: new `first_dynamic: u32` field + scheme-B docs on `count`/`dynamic` | BUGFIX (support) |
| H2 | 1324–1333 | doc: `VICTORY_QUEUE_HOST_TEXTURES` documented "off by default", `=1` enables | DOC |
| H3 | 1340–1348 | `queue_host_textures()`: `is_none_or(v != "0")` → `is_some_and(v == "1")` — **was on when unset**, contrary to its own doc; 28,000 no-op entries queued per pass, each taking the queue lock | **BUGFIX** (also PERF) |
| H4 | 1485–1492 | `TextureQueue::add_flags` helper (or flags into a live entry; census counts stay valid) | ENABLER |
| H5 | 1564–1572 | DueBuckets census: `FLAG_SOON` slots counted with the "looked at" cohort, as in the flat path | **BUGFIX** (parity) |
| H6 | 1784–1792 | `collect_due_and_census` buckets branch: held slots whose texture was **sampled lately** are served before their held-back due frame (flat branch already did this; buckets never woke them) | **BUGFIX** (parity + PERF) |
| H7 | 2178–2186 | `changed_soon`: `FLAG_SOON` was silently **lost** with `VICTORY_DUE_INDEX=1` (set in flat storage the buckets path never reads); now routed via `add_flags` | **BUGFIX** (parity) |
| H8 | 2335–2343 | `QueueBatch::apply`: drop a buffered `QueueOp::Write` on a state bump **only when the newer state's keeps bit is clear** (`after & 1 == 0`); a keep-bump no longer cancels a genuine title write — flicker/missing-texture class | **BUGFIX** (queue race, layer 2) |
| H9 | 2686–2696 | diagnostics `describe`: dynamic slots keyed off `first_dynamic`; new "reserved null slot" text | MAINT |
| H10 | 2870–2907 | `set_view_heap_sentinel(null_slot)` fed to the translator; new `scheme_b_split(count, null, extra) -> (fitted, null_slot)`; docs for `DYNAMIC`/`PORTABLE_DYNAMIC_CAP`/`PORTABLE_DYNAMIC_DEFAULT` rewritten; `const _: assert!(VIEW_SENTINEL_GAP == PORTABLE_DYNAMIC_CAP)` (translator's offline-warm copy must agree) | **BUGFIX** (the band; two-tier clamp: translator-side `UMin(index, sentinel)` + host-side write drop at `fitted`) |
| H11 | 2941–2957 | `dynamic_slots_for`: ceiling `PORTABLE_DYNAMIC_CAP.min(null-1)` — under scheme B exactly the cap fits above the sentinel, on every host (was `DYNAMIC<<2` on uncapped); clamped-flag now reports request-over-ceiling | **BUGFIX** (support) |
| H12 | 3016–3055 | `new_with`: computes `(fitted, null_slot)`, `first_dynamic = null_slot+1` (or `fitted` in legacy), `book = first_dynamic + extra`; warning text now names the sentinel | **BUGFIX** (layout) |
| H13–H15 | 3090–3138 | `twins`/`kept`/`spanned` sized `book` (dynamic slots are absolute-indexed above the sentinel; `count + extra` under-counted them) | **BUGFIX** (support) |
| H16 | 3305–3313 | `dynamic()` returns `first_dynamic + first` (was `count + first`) | **BUGFIX** (layout) |
| H17 | 4516–4528 | `queue_texture_inner`: the "it stays as it is" verdict returns **without** `bump_slot_state` (bump moved after the re-check). A no-op make used to bump and thereby cancel concurrent buffered genuine writes → stale `due`, texture never uploaded until rewritten (flicker) | **BUGFIX** (queue race, layer 1) |
| H18–H20 | 4806–4853 | `release`/`take_kept`/`release_batch` keyed off `first_dynamic` | **BUGFIX** (support) |
| H21 | 9240–9251 | 2 new regression tests for the queue race (batch-apply keeps-bump lands; "stays as it is" must not bump); equivalence-test doc updated | TEST |
| H22–H23 | 9304–9359 | `due_buckets_matches_flat_texture_queue` extended with a `changed_soon` op (12-way dispatch) | TEST |
| H24–H25 | 9483–9557 | dynamic-allocation tests re-anchored to `first_dynamic` | TEST |
| H26 | 9704–9748 | expectation updates (`PORTABLE_DYNAMIC_CAP` on AMD-style hosts too, `floor` splits) + new `scheme_b_resolves_the_old_wrong_descriptor_band_to_null` (old band resolves to the sentinel, sentinel holds nothing live, translator clamp matches the heap split) | TEST |

Two-tier clamp fingerprinting (as it appears *in this file*): tier 1 is the
translator's baked `UMin(index, null_slot)` sentinel
(`set_view_heap_sentinel`/`view_heap_sentinel`), tier 2 the host's mirrored
boundary (`scheme_b_split`'s `fitted`, writes at/past it dropped); the
fingerprint that keeps the two in agreement is the
`VIEW_SENTINEL_GAP == PORTABLE_DYNAMIC_CAP` compile-time assert plus the
`view_heap_sentinel() == view_heap_limit() - PORTABLE_DYNAMIC_CAP` test check.
(The cache-key/fingerprint machinery itself lives in `victory-shader::emit`,
out of scope here.)

---

## 3. Overlaps — wrong-descriptor band? queue race?

**No overlap at all. Verified change-set-wide, not just per-hunk:**

- **Wrong-descriptor band / clamp / sentinel / `first_dynamic`:** upstream did
  **not** touch it in this file. No `scheme_b`-adjacent hunk exists in theirs.
  Ours is the only fix. Whose is better: not contested — ours is the only one.
- **`queue_texture_inner` flicker race / `QueueBatch::apply`:** upstream did
  **not** touch it. No hunk in theirs mentions slot state, bumps, or the queue.
  Ours is the only fix (two layers: no-op verdict no longer bumps; keep-bumps
  no longer drop buffered writes), with two targeted tests. Caveat: this review
  is file-scoped; if upstream fixed the same race in another file (e.g.
  `draw.rs`), that would need a cross-file pass — but nothing here references
  such a change.
- **What upstream *did* attack is the neighboring symptom class:** rescan
  storms and due-slot floods. Ours H3 (28,000 no-op queue entries by default)
  and theirs T1/T2 (spurious full-heap rescans from RemapQueue churn / stalled
  cursor) are two roots of the same "frame hitches from tens of thousands of
  slots standing in line" family, fixed independently. Complementary, no
  duplicated effort.
- **Strategic interaction (positive):** scheme B deliberately shrinks the
  mirrored band to 475,711 and pushes everything beyond it onto the *remap*
  path ("a title that reaches them needs remapping", H12). The remap path is
  exactly what upstream hardened (T1: remap history never loses published
  content silently; T2: the per-heap cursor keeps up). Their work becomes
  **more** valuable under scheme B, not less.

---

## 4. Same-function conflicts per hunk

Function-by-function: **zero collisions.** Every theirs hunk sits in code ours
never touched, and vice versa.

| theirs hunk | function | ours touches it? | fit check |
|---|---|---|---|
| T1 (988–1004) | `RemapQueue::record` | no (ours' nearest hunk: struct at 168–180, unrelated) | pure drop-in. `join` free function it calls exists in pristine (~line 952) and is untouched by ours. `RemapQueue` fields unchanged by ours. |
| T2/T3 (3553/3567) | `HostHeap::refresh_remapped` | no | pure drop-in. Reads `remap_cursor`, `gone_slots`, `texture_queue` — none changed by ours (ours changed `dynamic()`/`release*` bases to `first_dynamic`, but `refresh_remapped` uses absolute title slot indices only). |
| T4 (8644–8717) | tests | no name clashes with ours' 3 new tests | **compiles against ours**: `HostHeap::new(false, 8)`, `note_buffer`, `texture_slots_due(frame, n)`, `texture_slot_done`, `refresh_remapped(&Mutex<RemapQueue>, frame)`, `View::Placed(false, [..;14], desc)` all keep their pristine signatures in ours (scheme B changed only internals/returns of `dynamic`/`release`/`new_with`). Their test's heap is `null == 0` → legacy split (`first_dynamic == count`), so scheme B semantics don't even engage. |

Conversely, does ours' scheme B collide with their structures? No:
- `RemapQueue` tracks *memory* ranges (u64 pairs), not descriptor slots; the
  `first_dynamic` split is invisible to it.
- `refresh_remapped` marks slots via `placed.slots_in` + `textures.changed` —
  absolute title-slot bookkeeping that scheme B preserves (slots `[0, fitted)`).
- Theirs' `record()` widening (min/max) feeds `join(ranges)` which
  `refresh_remapped` already ran on its snapshots — semantics stay consistent.

One deliberate adaptation point for the merge: **none required.** Their hunks
apply verbatim on top of ours.

Merge-order note: T2/T3 moves `*cursor = latest;` above the
`slots.is_empty()` early return; ours never touched either statement. Hunk
context lines around 3553 are identical in both trees.

---

## 5. THEIR WINS — bugs they fixed we missed

1. **RemapQueue overflow churn → spurious full-heap rescan storms** (T1).
   Real, reachable (limit 32,768 vs. multi-threaded page-write bursts), and
   compounding: every eviction of published history resynchronizes *every* view
   heap via `snapshot() == None` → all placed slots re-marked due. Under our
   scheme B the remap path carries more traffic, so this would have bitten
   harder after our change. Their unpublished-suffix compaction is careful
   (dropped unpublished content conservatively forces rescan via
   `evicted = latest`) and well-tested. **We missed it entirely.**
2. **`refresh_remapped` cursor stall on the no-match early return** (T2/T3).
   A one-line placement bug with outsized effect: the cursor lags forever,
   guaranteeing every heap eventually trips the `evicted` rescan path. Their
   test proves both halves (cursor advances; later eviction does not rescan).
   **We missed it entirely.**
3. **`record(limit = 0)` panic** (T1): `pop_front().unwrap()` on empty. Edge
   case, but a crash is a crash. **We missed it.**

(Not wins for them, for the record: the queue race, the DueBuckets parity bugs,
the `VICTORY_QUEUE_HOST_TEXTURES` default inversion, and the whole band — those
are ours-only and theirs' tree still carries all four.)

---

## 6. VERDICT + what the merged file keeps

**VERDICT: fully complementary change-sets; merge is a union with zero semantic
conflicts and zero manual adaptation. Keep every hunk from both.**

Rationale:
- Theirs = correctness/robustness of the memory-remap history (2 real bugs +
  1 panic edge + tests). Small, surgical, self-contained, low risk.
- Ours = the descriptor-correctness program (clamp scheme B: the wrong-descriptor
  band, `first_dynamic` layout, two-tier clamp with the translator-agreement
  assert) + the queue-texture flicker race in both layers + DueBuckets parity +
  the `queue_host_textures` default inversion. Larger and riskier by nature,
  but each change is labeled, reasoned, and regression-tested
  (`scheme_b_resolves_the_old_wrong_descriptor_band_to_null`,
  `queue_batch_write_superseded_by_a_keep_bump_still_lands`,
  `queue_texture_stays_as_it_is_does_not_bump_slot_state`, extended
  `due_buckets_matches_flat_texture_queue`).
- No duplicated work; no crossed wires; theirs' tests compile unchanged against
  ours and vice versa.

Merged file keeps (checklist):
1. OURS H1–H26 in full (scheme B + queue race + DueBuckets parity + default
   flip + all ours-side tests).
2. THEIRS T1 (`RemapQueue::record`: limit-0 guard, touching/overlapping
   coalesce, unpublished-suffix compaction) — drop in at pristine 988–1004.
3. THEIRS T2/T3 (`*cursor = latest` before the `slots.is_empty()` return in
   `refresh_remapped`) — drop in at pristine 3553/3567.
4. THEIRS T4 tests (`remap_history_compacts_unpublished_bursts_without_evicting`,
   `refresh_remapped_advances_cursor_when_no_slots_match`) — append to the test
   module as-is.

Residual risks to watch (no action required for the merge itself):
- Ours H17/H8 (queue race) reorder bump semantics; the tests pin the two
  required behaviors, and the `audit_shared_copy_table` invariant named in the
  comment is the thing to re-run after merging.
- Their T1 widening of coalesced ranges makes snapshots slightly broader →
  marginally more slots re-checked per remap burst; safe direction (over-checks,
  never under-checks).
- Cross-file check still owed: whether upstream's .05 trees fixed the queue race
  or the band in *other* files (`draw.rs`, `victory-shader\emit`), which could
  change "whose fix is better" outside this file's scope.
