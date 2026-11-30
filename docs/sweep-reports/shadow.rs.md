# victory-gpu `shadow.rs` — deep bug hunt + perf hunt (2026-11-29, run 2902)

Scope: `crates\victory-gpu\src\shadow.rs` (9,345 lines; 437 KB) exclusively. The buffer-mirror /
"windows" machinery: card-side copies of title buffers, windows of title memory outside buffers,
snapshots, the once-a-second sweep, the card's hash/compare span math, and the exact-view pool.

Build: `cargo check -p victory-gpu` clean (only pre-existing dead-code/unused warnings in other
files). Tests: `cargo test -p victory-gpu` → **920 passed, 3 failed, 60 ignored** on the final run
(913/3/60 on an earlier one; see §7 — the three failures in each run are outside `shadow.rs` and
track other agents' concurrent edits).

---

## 1. KNOWN SUSPECTS — verification results

### (1) `card_room_kept` reserves up to 1 GiB with no settle/release — CONFIRMED, FIXED
`card_room_kept()` returned `min(card_limit, 1 GiB) − CARD_BYTES[0] − CARD_REFUSED[1]` with **no
time-based settling**: the reserve exists for the world-load burst of card copies (run 189: 94 of 95
copies within two seconds), and after the burst whatever the limit had left over stayed reserved
*forever*. Only *refused* copies shrink it (via `CARD_REFUSED[1]`); copies that are simply never
asked for leave the full remainder as a phantom. The texture queue (`resource::room`) counts this
value as used, so a ~676 MB remainder squeezed textures out of the card for the rest of the run.
Unlike its sibling `resource::targets_room_kept` (which settles after 20 s and is peak-sized),
`card_room_kept` had no release mechanism at all — the asymmetry is the bug.

**Fixed**: a demand clock (`CARD_DEMAND`, `crate::host::moment`) is restarted at every
`card_room_for` ask (granted or refused), and once no ask has come for
`VICTORY_CARD_ROOM_FOR_BUFFERS_SETTLE_MS` (default **20 s**, matching the targets' settle; `0`
restores the old keep-forever behavior) the kept room is given back to the texture queue. The
reserve comes back at the next ask (new title buffers mid-session), exactly as
`targets_room_kept`'s reserve does. Until the first ask ever the room is kept, so the initial burst
is still protected.

The second half of the suspect (2736 MB render-target reserve counted as used) is
`resource::targets_room_kept`, which is already peak-sized + settled upstream (2026-11-28) — no
change needed there and it is outside my file.

- `// BUGFIX:` at `card_room_kept` / `card_room_settle_ms` / `card_room_settled` (confidence: high).

### (2) `let_go_idle` walks every loose shadow under a write lock with COM calls — CONFIRMED, FIXED
The old sweep held `LOOSE.write()` across: `ram_idle_ms(available_physical_ram())` (a
`GlobalMemoryStatusEx` syscall), a BTreeMap walk of *every* window (5,000+ in the bad runs), and for
each idle candidate 2 COM `references()` vtable pairs (buffer + the staging CPU side of card
windows). Once a second, before a submission — while every recording thread's window ask takes
`LOOSE.read()`/`.write()` and stalls behind a writer.

**Fixed** (three stages):
1. cheap checks (`Arc::strong_count`, `long_ago` on `used`) under the **read** lock (readers don't
   hold each other up);
2. the COM `references` checks with **no lock** held, only for candidates;
3. under the **write** lock, only the survivors are re-verified (same Arc under the same key,
   `strong_count == 2` = the table's and ours, fresh `long_ago`, and the COM checks *again*) and
   removed.

The stage-3 recheck preserves the original safety invariant ("held from the look to the removal: a
slot made in between would show a retired buffer"): a copy handed out meanwhile fails
`strong_count`, `long_ago` or the reference count and is skipped. Write-lock hold is now
proportional to the windows actually let go, not to the table's size.

- `// PERF:` at `let_go_idle` (confidence: high).

### (3) Card compare/hash passes (~514 dispatches/frame) — CONFIRMED OUTSIDE shadow.rs; joiner VERIFIED
The pass count is decided in `host.rs`: `rehash_runs()` (`VICTORY_CARD_REHASH_RUNS=1`) gates
`shadow.card_piece_runs(ranges)` (the bitset joiner, `card_piece_runs_of`) against one pass per
sent range; **it is opt-in and off by default**, so the 514-passes-per-frame behavior is still the
default. `shadow.rs` side verified: `card_piece_runs_of` produces sorted disjoint `CardSpan` runs
and has fixed-seed randomized parity tests against `card_span_of` + `joined_piece_runs`
(`card_tests::card_piece_runs_bitset_matches_joined_piece_runs`), and `card_piece_runs_bitset`
handles skew, `count == 64`, `a >= b`, `a >= len` inputs. `card_dirty()`/`push_dirty_runs()` already
coalesce touching runs before they become passes, so no extra dispatches are born here.
**Recommendation for the host.rs owner: default `VICTORY_CARD_REHASH_RUNS` on** (the doc comment
itself says "the same pieces hashed either way").

### (4) Depth twins: 29 whole-texture CopyResource/frame — NOT IN shadow.rs
No depth-twin, texture-copy or DSV machinery exists in `shadow.rs` (nothing in the file touches
textures or DSVs; `Shadow` is buffers-only). The twin/copystat machinery lives in
`copystat.rs`/`texture.rs`/`draw.rs`/`alias_rt.rs`. Reported for the owning agent; no fix possible
within my file.

---

## 2. Fixes made (all in `shadow.rs`)

| # | Kind | Where | What |
|---|------|-------|------|
| 1 | BUGFIX | `card_room_kept`, new `CARD_DEMAND`/`card_room_settle_ms`/`card_room_settled`, `card_room_for` | Phantom card-room reserve now settles 20 s after the last copy ask (suspect 1) |
| 2 | PERF | `let_go_idle` | Sweep split: read-lock cheap scan → lock-free COM checks → write-lock recheck+remove (suspect 2) |
| 3 | BUGFIX | `Shadow::refresh` | `self.start + self.len - address` u64 underflow for an ask past the copy's end (debug panic; release wrapped to a huge length). Now `len.min(self.left(address))`, matching `gpu_writes`' clamp. (confidence: high on the underflow, medium that a title reaches it) |
| 4 | PERF | `card_late_windows` | A window moved to the card late shares its mapping with the old copy (`data` is the same buffer) but started with empty `copied` stamps → its first refresh re-copied the whole window (4–6 MiB) and re-asked the write watch. The stamps, `ranged` epochs and `watched` verdict are now inherited under the same lock and recheck that swaps the copies (`strong_count == 2`, nothing holds the old one). Stamps are advisory/conservative in the "older = more copying" direction and are copied before the copy is published in `LOOSE`, so no reader can see them torn. (confidence: high) |

## 3. Panic / integer-overflow audit (range math)

- **`Shadow::refresh`**: `start + len − address` underflow — **fixed** (item 3 above).
- `Shadow::inside`: `(address + len).clamp(...)` — `address + len` is an unchecked usize add, but
  inputs are title addresses (< 2^48) with view-sized lengths; `clamp` itself cannot panic
  (`from <= end` invariant). Noted, not changed.
- `pieces_of(start, from, to)`: `(start + to − 1)` underflows if `to == 0`; every call site checks
  `from < to` (`changed`, `writing`, `card_span`, `card_hashed` all guard). Verified, no change.
- `card_span_of` u32 casts (`from`/`to`/`first`/`pieces`/`skew`): guarded upstream by
  `card_copy_size_allowed` (`size < 1 GiB`) and 64 KiB piece counts; the `1 << 30` cap in
  `card_for` keeps the 32-bit compare arithmetic safe. Verified.
- `card_piece_runs_of` bitset indexing: `p0 == p1` single-word and `count == 64` mask cases handled;
  `to == 0` skipped; `a >= len` clamps to the last piece consistently with the reference
  (`card_span_of(start, a.min(to-1), to)`). Randomized parity test covers the corners. Verified.
- `window_of` `end.next_multiple_of(grid)`: `end` comes from `checked_add` in `lookup`/`peek`;
  overflow would panic in debug only for end > u64::MAX − 4 MiB — unreachable (user space). OK.
- `stale_under_writes`/`merge_under_writes`/`update_ranges` `address + len`: usize adds of
  caller-clamped ranges; same reachability argument. Documented, unchanged.
- `dword_runs`/`word_runs*`/`changed_runs`/`first/last_difference`/`scan_boundary`: audited against
  their tests; no overflow paths (`scan_boundary` even documents its saturating_sub).

## 4. Alias / overlapping-range audit

- `outside` tolerates overlapping, unsorted `skip`; `outside_sorted_into` requires sorted disjoint
  input and gets it (`joined(skip)` in `land_card`, test parity in `relay_tests`). Verified.
- `push_dirty_runs` merges only against the *last* run: unsorted input can leave `dirty` with
  overlapping entries (e.g. push (0,10),(20,30),(5,25) → (0,10),(5,30)). All current callers feed
  ascending runs (`take`/`take_landed`/`merge_under_writes` walk pages upward), and every consumer
  of `dirty` is overlap-tolerant (`joined()` before `SentRuns`, `outside()` sorts+advances with
  `at = at.max(b)` in `card_merge_relay`, `joined(skip)` in `land_card`). Latent hazard only — left
  as is, noted here for future callers.
- `by_parts` page/part cutting: pages strictly ascending, parts clamped with `a >= b` skip; a
  `!known` run consumes no pages. Verified against `parts_tests`.
- `stale_pages_in_atomic` matches its reference `stale_pages_in` (never-taken pages stale
  regardless of journal, binary search per page). Verified.
- `Flights` (relay pending-range refcounts) keeps a range closed until every declaring flight is
  done; covered by `a_range_stays_closed_until_every_flight_that_declared_it_is_done`. Verified.
- `SentRuns::near`/`forget`: `partition_point` on joined (sorted, disjoint) ranges — correct.

## 5. Lock-order / deadlock audit (sweep included)

Acyclic orderings found (nothing takes them in reverse):
`LOOSE → CARDED` (`card_late_windows`→`carded`), `BUFFERS → CARDED` (`lookup`→`carded`),
`dirty → TOUCHED`, `dirty → sent`, `pending → flights`, `merging → before`,
`copy_lock → kept` (via `copy_stale`→`take_all`→`take`→`changed`).
`TOUCHED`'s guard is released at the end of the `card_dirty` statement before `dirty` is taken, so
`TOUCHED → dirty` does not exist. `copy_back_done` takes `kept` then `before` *sequentially*, not
nested. The sweep (`let_go_idle`) takes `trim_exact_pool` (EXACT.pool), `TAKEN_OVER`, `LOOSE`, then
`CARDED` (inside `card_late_windows`' swap block) — the same directions as everyone else; no shadow
mutex is ever taken while holding `LOOSE` except `CARDED`, which nobody reverses. `retire` runs
after all locks are dropped. **No deadlock found.** The sweep's real cost was latency (suspect 2),
which is fixed.

## 6. Other observations (no change made)

- `SentRuns::note_joined` does a linear `find` by send number; bounded by "sends since the last
  fetch" (pruned by `forget`), quadratic only in a session that never fetches at all. Acceptable.
- `stale_pages` (diagnostics) allocates a full `copied` Vec per shadow; diagnostics-only.
- `give_back` re-sorts the snapshot pool per return; adaptive sort on a nearly-sorted ≤1024-entry
  Vec, once per copy-back. Left alone (below noise floor).
- `card_late_windows` `break`s the whole batch on the first `window_room_for` refusal — intended
  ("its room was kept"), kept.

## 7. Test results

`cargo test -p victory-gpu`, two full runs with my changes in:

- Run A: **913 passed, 3 failed, 60 ignored** (36.6 s). Failures:
  `host::card_steps::tests::places_written_after_sending_are_learned`,
  `pipeline::make::tests::a_pipeline_made_ready_is_the_one_the_title_gets`,
  `shader_cache::tests::every_switch_of_the_translator_is_in_the_key`.
- Run B (tree stabilized later): **920 passed, 3 failed, 60 ignored** (45.8 s). Failures:
  `pipeline::host::tests::a_mesh_pipeline_loads_from_the_library`,
  `pipeline::host::tests::depth_bounds_pipeline_loads_and_filters_draws`,
  `pipeline::host::tests::shared_root_signatures_load_from_library_and_execute_across_pso_switches`
  (panic "cs1 PSO" at `pipeline/host.rs:2242`).

**None of the failures are in `shadow.rs` and none touch code I changed.** My edits were byte-identical
between the two runs while the failing sets were disjoint — the failures track other agents' concurrent
edits to `victory-shader`, `pipeline/*`, `list.rs`, `streamline*`, `pool.rs` (the tree was intermittently
unbuildable during the session: `structure.rs` `break false`, `list.rs` delimiter, `OverflowPool` field,
`streamline::Noted` field — none of them mine). Notes on run A's failures, verified by reading their
code: (1) `card_steps::late` keeps a process-wide `HashSet` of raw page numbers written by *other
parallel tests* whose freed buffers get reused at the same addresses — a test-isolation bug in
`card_steps.rs`; (2) pipeline creation ordering in `pipeline/make.rs`; (3) the shader-cache key test's
static switch list vs. the translator ("VICTORY_SCALAR_SPLITS is not read by the translator any more")
— drift in `shader_cache.rs`/`victory-shader`. Report for their owners.

All `shadow.rs` test modules pass in both runs: `card_tests`, `relay_tests`, `difference_tests`,
`wide_tests`, `merge_tests`, `piece_tests`, `landing_tests`, `parts_tests`, `stale_tests`,
`window_tests`, `exact_tests`, `wide_chunk_tests`, `arena_card_tests`, `write_combined_tests`,
`gpu_readonly_tests`, `land_tests` (GPU-dependent ones self-skip), `file_backing_tests` (ignored: needs
`VICTORY_TEST_PAGE_DIR`).
