# victory-gpu `resource.rs` — bug hunt + perf hunt (VIctory-NVIDIA 29.02)

Scope: **only** `crates\victory-gpu\src\resource.rs` (owned exclusively). The texture-block
allocator itself lives in `pool.rs` (first-fit per-block `BTreeMap`, REST, reclaim) and is
**not** in scope; this file's job is the *integration*: `room()` / `room_for_first_upload()` /
`first_upload_decision()` / `let_go_idle()` / `slot_evict()` / footprint + placement math.
All findings below were verified against the code, its tests, and the modules it calls into
(`pool.rs`, `descriptor.rs`, `texture.rs`, `host.rs` — read-only).

All fixes are marked `// BUGFIX:` or `// PERF:` with a confidence level in the source.

---

## Fixes made (7)

### BUGFIX 1 — `slot_evict` ignored `busy`: copies let go under a draw mid-use (churn) — HIGH
`crate::descriptor::evict_slots` returns `(reset, busy)` and its contract says: *"whether a
slot was being made by another thread meanwhile: then the texture is in use and its host copy
**must stay**."* `slot_evict` bound `busy` and **dropped it** (an unused binding — the compiler
warning was being carried), then took `made` anyway. The code's own comment right above even
describes the intended behaviour ("the texture is in use then, and stays") — the check was
clearly lost at some point. This is the mechanism behind suspect #5's *"let go before and made
again … within 2 s (let go too soon)"*: the copy is retired while another thread is building
the slot that will immediately demand it again.

Fix: when `busy`, count it as `SLOT_EVICT[6]` ("given up as a draw used the texture
meanwhile"), remake the already-nulled slots (`descriptor::texture_made`), and keep the copy —
exactly the handling of the existing "used meanwhile" arm.

### BUGFIX 2 — `slot_evict` re-check missing `references(&host.texture) == 1` — MEDIUM-HIGH
The comment on the re-check says *"As the sweep lets a copy go (`let_go_idle`)"*, but the
sweep's let-go test is `Arc::strong_count(host) == 1 && crate::host::references(&host.texture) == 1`
(the second half: no descriptor slot may still view the texture). `slot_evict` had only the
`strong_count` half. After `evict_slots` the listed slots are nulled, so in the normal case the
extra check is a no-op; when some holder survives (a slot `evict_slots` skipped, a view in a
heap it does not walk) the old code took the copy anyway — the COM object then stays alive via
the un-nulled view while the accounting says it was freed, and the slot keeps showing a texture
that "was let go". Now refused (the safe direction: fewer evictions only in anomalous states).

### BUGFIX 3 — byte-math overflow / panics in subresource + placement math — HIGH
`ResourceDesc.width` is a full `u64` coming straight from the title. Verified on this
toolchain that `u64::next_multiple_of` **panics in debug and silently wraps in release**
(`u64::MAX-7` rounded to 512 wraps to a small plausible value). Paths affected:

* `subresource()` texture branch: `width.next_multiple_of(block)` (panic/wrap) and
  `row_size = width / block * element` (wrap to a small plausible row pitch). Wrapped values
  passed `u32::try_from` and produced *wrong but valid-looking* footprints.
* `copyable_footprints()`: `end.next_multiple_of(PLACEMENT)` with the title-supplied `base`
  near `u64::MAX` panics **in every build** variant of overflow handling; `pitch * lines` and
  `offset + … + row_size` wrap; `first + i` (u32) can overflow with a large `count`.
* `place()` (`allocation_info` / `allocation_info2`): `total.size.next_multiple_of(alignment)`
  with a title-supplied power-of-two alignment up to 2^63, and `offset + one.size`.
* `PlacedFootprint::bytes()` / `host_rows()`: `row_pitch (u32) * lines (u32*u32)` can pass u64
  and wrapped to a too-small buffer size for readbacks.

All converted to checked arithmetic that falls into the file's **documented "unknown" path**
(`None` / `NO_FOOTPRINT` / `u64::MAX` / `E_INVALIDARG`) instead of panicking across the
`extern "system"` boundary (abort) or handing the title wrong offsets. Behaviour for every
sane description is bit-identical (the existing footprint tests pin that).

### BUGFIX/PERF 4 — streamed-out sweep left `used` stamped: lock churn every pass — HIGH
`let_go_idle`'s streamed-out pass (suspect: "2.0 GB of copies of streamed-out textures kept")
took the copy but, unlike the main sweep (issue #12 fix), did not reset `host.used` to 0.
Every let-go copy in the 8192-entry window then stayed a "candidate" forever: each sweep pass
re-ran `texture::committed` (a kernel query) and took `host.made`'s mutex for each, per
submission. The main sweep's comment documents the fix ("Not used since: the looks pass it by
(`used == 0`) until a use makes its copy again"). Now identical: `used.store(0)` under the
made lock.

### PERF 5 — `room_for_first_upload` scanned every block for a value it threw away — HIGH
`texture_widest_free()` walks **every free range of every texture block under both pool
mutexes**. It was an eagerly-evaluated argument of `first_upload_decision`, so it ran on every
first-upload ask while over budget — even though the decision returns `Allow` immediately when
`room()` already said yes, and only consults `widest_free` in its whole-card check. In the
#1496 stress window (71,820 asks / 5 s ≈ 14k/s × ~1,655 ranges) that is tens of millions of
BTreeMap iterations + ~30k pool-lock round trips per second, in the exact window where the pool
itself is contended. Now computed only when the decision can use it (behaviour identical).

*(Deliberately **not** done: caching `texture_widest_free` with a TTL. A stale-wide value would
re-open #1496's failure mode (admitting an upload that no longer fits any range → a new 64 MiB
block over budget), since the widest range is consumed by exactly the admissions being decided.
The right place for a running max is pool.rs, as the code's own "ponytail" note says.)*

---

## Known-suspect verification

1. **Fragmentation (first-fit per-block BTreeMap; reclaim only when a block is fully empty; no
   compaction; "1260 MB free in 1655 useless ranges")** — CONFIRMED as far as pool.rs shows
   (`free_bytes` counts every free range, including ones too small to use; one 64 KiB piece
   pins its 64 MiB block; `texture_widest_free`'s doc agrees: "free space split into ranges too
   small to use"). It is a **pool.rs** problem (not editable here). The resource.rs-side
   mitigations are present and correct: `first_upload_decision`'s `widest_free` guard (#1496)
   and `real_budget_blocks`/`VICTORY_ROOM_REAL` (foxhound 4349ab56). Residual gap **in this
   file**: `room()`'s `credited = used − texture_room() + reserves < line` still credits
   fragmented free bytes as usable, so the ordinary queue keeps admitting into holes that do
   not fit until process usage is within 256 MiB of budget (the guard only bites at the edge).
   A conservative fix would credit `min(texture_room(), k × texture_widest_free())` or make
   `room()`'s credit placement-aware; that needs pool.rs cooperation to stay cheap.

2. **`texture_room()` counting resting/unusable bytes as free ("8528 MB against a line of 7680
   while 24 MB free")** — HALF confirmed: per pool.rs, resting pieces (`REST`, 2.5 s) do **not**
   contribute (they only "begin contributing when reclaim makes their ranges reusable"), but
   **fragmented-but-free** bytes do. The integration in this file subtracts `texture_room()`
   from `used` in three places (`room`, `let_go_idle`'s card rule, `slot_evict`'s plan) and
   those three are mutually consistent; the overstated credit is the same fragmentation issue
   as (1). `first_upload_decision` already distrusts `free_blocks` over budget (issue #1496
   comment) via `widest_free`; `room()` has only the 256 MiB guard. Reported above.

3. **`room()` line arithmetic (`used − free + reserves`) with "phantom" reserves** — verified
   correct as designed and pinned by tests. The reserves are real reservations
   (`shadow::card_room_kept`, `targets_room_kept`); the notorious phantom (the flat 3,072 MiB
   target reserve that was never spent) is already replaced by `targets_kept_from_peak`
   (tested: "room_for_targets_follows_their_peak" and the two log replays). One subtlety kept:
   `targets_room_kept`'s PEAK/GREW tracking is only updated on calls that get past `room()`'s
   texture-floor early return, so the peak is not observed while `filled < floor` — harmless
   (the reserve only matters once the floor is passed) but worth knowing.

4. **E_OUTOFMEMORY recovery = 500 ms backoffs stacked (pool + residency)** — in this file the
   interaction is `host_texture_as` failure → `hosted()` sets `host.refused = true`
   **permanently** ("The host refused to make it: not tried again"), for *any* failure —
   including a transient `E_OUTOFMEMORY` during a pressure spike. Every texture attempted in
   such a spike is black for the rest of the run; there is no retry anywhere (not on sweep, not
   on flush). This is documented behaviour in-file (anti-retry-storm), so it was **not
   changed**, but it converts transient OOM into permanent black slots and should get a
   slow-retry (e.g. clear `refused` on a later `let_go_idle` once `room()` is true again).
   Not fixed here: deliberate documented policy, needs a decision.

5. **Slot eviction churn (`let_go`/made-again loops)** — CONFIRMED and FIXED, see BUGFIX 1
   (the dropped `busy` check, with the code's own comment describing the lost behaviour) and
   BUGFIX 2 (missing holder check). The existing `slot_evicted`/`slot_returned` + `PROTECT_MS`
   protection is otherwise wired correctly (`hosted()` counts "back"/"soon"/"away" exactly as
   the log line describes).

**#1496 / #1520 integration (`pool::texture_widest_free`, `small_host_ram`)** —
`texture_widest_free` is used in exactly one place here (the over-budget whole-card check) and
the semantics match pool.rs's doc (max free range across both pools, resting pieces excluded).
`small_host_ram` is not referenced from resource.rs at all (it lives in residency/pool/shadow/
send); the small-card handling visible here (`targets_room_kept`'s ≤ 8 GiB branch keeping
2.5 GiB, `texture_floor_bytes`' budget/4 cap) integrates consistently. No bug found in the
integration; the eager-evaluation perf issue in the #1496 guard is fixed (PERF 5).

---

## Other findings (reported, not fixed)

* **`texture_at` + `VICTORY_LAZY_TEXTURES=0` ordering**: `texture_at` marks
  `host.placed = true` only *after* `create_at_address` → `hand_out_resource`, which with lazy
  textures disabled eagerly calls `hosted()`. That first `hosted()` then sees `placed == false`
  and skips the tiles / held-levels paths for placed textures. Default config (lazy on) is
  unaffected. Fix would need `create_at_address` to learn it is being called internally.
* **`card_accounting`'s walk thread**: if the `walk` closure ever panicked, `WALKING` would
  stay `true` and no further accounting line would ever be produced. Low risk; a guard drop
  would fix it.
* **`texels`/`c[2]` estimation in `card_accounting`**: `u64::from(width)*height*depth` can
  overflow u64 for absurd mip entries (wraps silently). Diagnostics-only path (gated by
  `VICTORY_CARD_ACCOUNTING`), left alone.
* **`soft_keep` asymmetry** (branch 1 caps at `over`, branch 2 at `most.max(over)`): looks odd
  but is pinned by `past_the_soft_budget_idle_copies_go_down_to_it` (replays of real log
  lines); treated as intended.
* **Dead-RT sweep** (`let_go_idle`'s 5 s pass) does not `unstage`/`gone`-stamp like the other
  two let-go paths. Verified harmless: staging records are keyed to `copy.serial` and ignored
  for older copies (`texture.rs:2986`), and twins are impossible for `fills()` textures so the
  `Some((host, _))` destructures in the fill-only sweeps cannot drop a twin unretired (twins
  need `flags & 6 == 6`, which makes `fills()` false).

## Lock / lifetime audit (no changes needed)

* TEXTURES is held while a texture is freed (Drop removes under it) — every sweep re-checks
  membership under the lock before dereferencing; correct.
* `texture_at` holds PLACED_TEXTURES across `create_at_address`; the lock order is
  PLACED_TEXTURES → (TEXTURES, TARGETS_AT, made). No reverse order exists in this file; the
  post-creation work correctly runs after `drop(map)`.
* `Drop for Resource` retires host + twin once (`made.take()`), removes from TEXTURES /
  TARGETS_AT only when still the newest entry at that address; `Held`/`alias_of` pinning is
  consistent with it (tests cover the dying-target window).
* No double-free found on any retire path; `REPLACED` drains into `host::retire` wholesale.

---

## Build & test

* `cargo check -p victory-gpu`: **PASS** (exit 0, `Finished dev profile`). 17 crate warnings,
  **none from resource.rs**; the previous `unused variable: busy` warning is gone with
  BUGFIX 1. (Retried while sibling agents settled their crates: `victory-shader/structure.rs`
  and `victory-gpu/streamline.rs` were mid-edit and transiently broken — outside my ownership,
  left alone; both compiled on retry.)
* `cargo test -p victory-gpu`: **PASS** — **923 passed, 0 failed, 60 ignored** (lib tests,
  31.8 s; the `replay` / `replay_big` integration binaries and doc-tests hold 0 tests).
  All existing tests around the changed code still pass unchanged:
  `upload_footprints_follow_the_pc_rules`, `depth_stencil_footprints_follow_the_pc_plane_order`,
  `sizes_cover_every_mip`, `newer_descriptions_place_as_the_plain_ones`,
  `the_oldest_copies_covering_the_need_go`, `slot_eviction_starts_high_and_stops_low`,
  `the_slot_eviction_line_tells_what_eviction_did`, the #1496/#1520 replays
  (`an_over_budget_card_refuses_faces_with_no_free_range_for_them`,
  `a_full_card_with_free_texture_blocks_still_admits_faces`,
  `settled_targets_were_the_whole_card_veto_in_the_fresh_retest`,
  `first_upload_window_uses_the_hard_ceiling_headroom_from_the_retest`,
  `first_upload_decision_*`), and `past_the_soft_budget_idle_copies_go_down_to_it`.
