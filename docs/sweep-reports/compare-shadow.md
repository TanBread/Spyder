# compare-shadow.md — `crates\victory-gpu\src\shadow.rs`

**Trees**
- PRISTINE `.02` = `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02`
- OURS = `Desktop\VIctory-NVIDIA-2026.11.29.02`
- THEIRS `.05` = `victory-source-2905\VIctory-NVIDIA-2026.11.29.05`

**Method.** Full-file Myers diff (pristine→ours, pristine→theirs), both diffs read completely, every hunk read back against pristine source context and the surrounding functions (`card_room_kept`, `card_room_for`, `card_late_windows`, `let_go_idle`, `refresh`, `by_parts`, `take_all`, `take_landed`, `take`, `update_ranges`, `update_free`, `changed`, `card_changed_runs`, `writing`, `copy_back_done`, `nothing_new`, `new_look`). Symbol existence cross-checked in all three trees.

**Provenance check.** Diff-line counts: ours 132, theirs 208 (stated 128 / 204 — matches to within comment/blank counting). Ours = 5 hunks, theirs = 11 hunks / 9 change sites (two functions split across two hunks each: `take_landed` and `take`).

**Headline: the two change sets are textually disjoint — zero overlapping hunks — and almost perfectly complementary. We fix correctness (sweep UAF recheck, refresh underflow, phantom memory reserve); they fix hot-path cost (run batching, counter hoisting, lock reduction) plus one genuine soundness cleanup. They did NOT fix the sweep UAF or the 0x887A0006 class; nobody has to give anything up to merge both.**

---

## 1. THEIR changes (pristine → theirs, .05)

| # | Hunk (pristine lines) | What | Bug class | Confidence |
|---|---|---|---|---|
| T1 | 4669 `by_parts` | Per-4KiB-bit loop `(0..16).filter(...)` replaced by `crate::watch::part_runs(parts)` run iteration (coalesces contiguous written parts before the `out.last_mut()` merge). | PERF (iteration granularity) | High — semantics identical (disjoint ascending runs, same merge result). **Cross-file dep: `watch::part_runs` exists only in THEIR tree (watch.rs:99).** |
| T2 | 4725 | New test `take_batches_dirty_runs_for_whole_and_diff_paths` (whole path marks one run; diff path yields per-word runs; unchanged diff yields none). | TEST / regression cover for T3/T8/T9 | High — compiles against our tree (`unbacked`, `take_dirty`, `take_landed` all exist in ours). |
| T3 | 5855 | New `changed_runs(&self, runs: impl IntoIterator<(usize,usize)>)`: one `kept` lock for N runs instead of N × `changed()`. | PERF (mutex-storm reduction) | High — per-run marking is exactly `changed()`'s body (`kept.0[piece] = false` over `pieces(from,to)`); union-equivalent. |
| T4 | 6199 `update_ranges` | The `pending` busy-range walk is gated on `self.has_pending.load(Acquire)`; when the flag is false the whole `[from,to)` is treated free. | PERF + concurrency-risk (busy-veto weakening) | Medium — see §3/§5. Consistent with patterns pristine *already* uses (`nothing_new`, `new_look`, `writes_pending_in` all gate on `has_pending`), but the consequence here is a CPU copy over a declared-write range. |
| T5 | 6359 `update_free` | Cache `prev = watched.load()` once; compute `next` from `prev`; skip the store when unchanged. | MICRO-PERF + benign TOCTOU tightening | High — pristine's `watch::guarded(...) \|\| self.watched.load() == GUARDED` loads twice and can clobber a concurrent `GUARDED`; theirs removes most clobbering (no store when unchanged). Equivalent-or-better. |
| T6 | 6540 (fn computing runs → `take_all`) | Skip `by_parts`/`parts_written` entirely when `runs.is_empty()` or `again_at.is_empty()`. | PERF (avoid journal asks on empty) | High — empty-input fast path, behavior identical. |
| T7 | 6588 `take_all` | `wide_each` + `unsafe { &*(this as *const Shadow) }` raw self-reborrow replaced by `wide_each_scoped(parts.len(), 1, &\|lo,hi\| … self.take …)`. | SOUNDNESS / latent-UAF | High — this is the one real UAF-class-adjacent fix on their side: the `'static` closure reconstructed a `&Shadow` from a usize; if `wide_each`'s "returns before the borrow ends" invariant ever failed (panic, work dropped or deferred), `take` writes through a dangling `&self.data` — exactly the CPU-side dangling-access family behind device-hung errors. Scoped borrow makes it provably safe. Same parallelism. |
| T8 | 6644+6662 `take_landed` | `ECHO[0/1]` atomic RMWs hoisted out of the loop into locals; per-sub-run `changed()`/`card_changed()` replaced by coalesced `dirty_runs` → one `changed_runs()` + one `card_changed_runs()` after the `TITLE` borrow. | PERF (counter/lock batching) + small invalidation-deferral risk | High on equivalence of the union; Medium-Low on the deferral (see §5 note b). |
| T9 | 6691+6704 `take` (send path) | `SEND[0..3]` atomic RMWs hoisted into locals and flushed once; per-run `changed()` calls collected into `all_runs` → one `changed_runs()` + one `card_changed_runs()`; `whole` path does one `changed(from,to)` + one `card_changed(from,to)` instead of per-page-block. | PERF (same as T8) + same deferral risk | High on equivalence (blocks tile `[from,to)` exactly); Medium-Low on deferral. |

**Bug-class tally (theirs):** 6× pure PERF (T1,T3,T5,T6,T8,T9), 1× soundness (T7), 1× test (T2), 1× perf-with-race-narrowing (T4). **No functional bug fixes. No memory-accounting work. No sweep work.**

### Did they fix the same UAF (sweep / 0x887A0006 class)? **No.**
- They never touch `let_go_idle`, `let_go_taken_over`, `retire`, the `loose` hand-out path, or the slot-views-retired-buffer hazard. The sweep "let go" storm is untouched in .05: their `let_go_idle` is still pristine's — write lock held for the full walk **plus a COM `references()` call per idle candidate plus a system-RAM look**, i.e. the exact stall we rewrote.
- Their one adjacent fix (T7) removes a latent dangling-`&Shadow` in the parallel `take` path — same *family* (CPU-side dangling access → device fault), different site. Genuinely good; strictly better than our tree which still has the `unsafe` raw reborrow.
- T4 moves marginally *against* the busy-veto direction: it converts a always-taken busy-range check into a flag-gated one. It is not a UAF fix and should not be credited as one.
- **Better or worse than ours on this axis:** ours is the only side fixing the sweep UAF/storm; theirs contributes one complementary soundness cleanup. Ours wins the target bug outright (no competitor); theirs wins `take_all`'s unsafe. Merge both.

---

## 2. OURS (pristine → ours, .02)

| # | Hunk (pristine lines) | What | Bug class | Confidence |
|---|---|---|---|---|
| O1 | 442–487 `card_room_kept` | The kept card-room reserve is now released when demand settles: `CARD_DEMAND` timestamp + `card_room_settle_ms()` (`VICTORY_CARD_ROOM_FOR_BUFFERS_SETTLE_MS`, default 20 s, 0 = old behavior) + `card_room_settled()`; `card_room_kept` returns 0 once no card-copy ask has come for the settle window. Fixes the ~676 MB phantom reserve (burst of world copies leaves room kept for copies that never come; the texture queue counts it as used forever → passes refused, black ground/people). Mirrors `resource::targets_room_kept`'s give-back. | BUGFIX / memory-guard (resource-accounting leak) | High (comment cites run 189 burst data; behavior opt-outable via env) |
| O2 | 607 `card_room_for` | `CARD_DEMAND.store(crate::host::moment().max(1))` on every card-copy ask — the settle clock restarts at each ask. | Part of O1 | High |
| O3 | 974–1032 `card_late_windows` move | On the late window→card move, inherit `copied` stamps, `ranged` triples, `watched` from the old copy to the new one (same `data` mapping, same title span). First refresh after the move no longer re-copies a whole window nor re-asks the write watch. Guarded by the existing `ptr_eq + strong_count == 2` under `LOOSE.write()` ("nothing holds the old copy, so no refresh is stamping it meanwhile"). | PERF (big: a whole window up to its length per moved copy) | High — sound given all holders of the old copy go through `LOOSE`/Arc (card-side weaks only exist for copies that already have a card; `old` here has none). |
| O4 | 4899–4960 `let_go_idle` | **The sweep rework.** Look and removal split: cheap checks under `LOOSE.read()` (readers don't block each other), the COM `references()` calls (×2 for card windows' CPU side) with **no lock held**, then only survivors rechecked and removed under `LOOSE.write()`. The write-lock phase re-vets everything: `strong_count == 2` (table + remover), `map.get(key).is_some_and(Arc::ptr_eq)` (key not rebound to a newer copy), `long_ago(used, idle_for, IDLE_FRAMES)` re-check, `references()` re-check — so a copy handed out, asked-for, or re-slotted between look and removal is vetoed. This preserves the pristine guarantee ("a slot made in between would show a buffer that is retired" = the 0x887A0006 UAF class) while removing the storm: before, every sweep held the global write lock across hundreds of COM calls + a system-RAM look, stalling every recording thread's window ask. `LOOSE` is `RwLock` in both trees — `.read()` compiles. | BUGFIX/storm (sweep UAF veto) + PERF (lock-hold reduction) | High (recheck is complete; the only lock-free actors that can mint Arcs — `loose` hand-out, card weak upgrades — are caught by the `== 2`/ptr_eq recheck, and new slot views require `loose` which blocks on the write lock) |
| O5 | 5191 `refresh` | `len.min(self.start + self.len - address)` → `len.min(self.left(address))`. The subtraction underflowed for an ask past the copy's end (debug panic; release wraps → `defer_refresh` with a huge length → out-of-bounds read of the mapping = the UAF/hang class). `left()` saturates → 0 bytes asked. | BUGFIX (integer underflow → OOB) | High on the underflow; medium that a title reaches it (as the comment says). **Theirs still ships this bug.** |

**Dependency check (ours):** `host::moment` (host.rs:136), `host::long_ago` (host.rs:144), `Shadow::left` (shadow.rs, same impl as `refresh`) all exist; `CARD_DEMAND`/`card_room_settle_ms`/`card_room_settled` are self-contained in the hunk. Ours adds no cross-file requirement.

---

## 3. Overlaps — same bug on both sides?

**None.** The hunks are pairwise disjoint (ours: 442, 607, 974, 4899, 5191; theirs: 4669, 4725, 5855, 6199, 6359, 6540, 6588, 6644, 6691). No bug is fixed on both sides, so there is no "whose fix wins" contest — each side owns its fixes outright:

| Bug | Owner | Note |
|---|---|---|
| Sweep UAF / "let go" storm (`let_go_idle`) | **OURS (O4)** | They didn't attempt it. |
| 0x887A0006 UAF class at large | **OURS (O4, O5)** | Theirs contributes only adjacent soundness (T7), not this class. |
| Refresh-length underflow | **OURS (O5)** | Theirs still vulnerable — must keep ours. |
| Phantom card-room reserve (memory guard) | **OURS (O1, O2)** | No counterpart. |
| Card-late move stamp inheritance | **OURS (O3)** | No counterpart. |
| `take*` hot-path batching storms | **THEIRS (T3, T8, T9)** | No counterpart; we did not touch these. |
| `take_all` unsafe reborrow | **THEIRS (T7)** | No counterpart; we still carry the `unsafe`. |
| `by_parts` run batching | **THEIRS (T1)** | Needs `watch::part_runs` port. |

**Conceptual near-collisions (not conflicts):** both sides attack the same *storm* (refresh/take/sweep cost on recording threads) from opposite ends — ours by shrinking lock scope in the sweep, theirs by shrinking lock/atomic scope in the copy path. These stack. The one place where the two philosophies touch is the busy-flag: ours adds a re-veto in the sweep (`strong_count`/`used`/`ptr_eq` recheck), theirs relaxes a busy check with a racy flag (`update_ranges`) — worth a merge note but they are different subsystems (sweep vs update path).

---

## 4. Conflicts per hunk

**Zero textual conflicts. Every one of the 5 ours-hunks and 9 theirs-sites merges mechanically.** Per-hunk merge notes:

| Theirs hunk | Conflicts with ours? | Merge note |
|---|---|---|
| T1 `by_parts` @4669 | none | **Requires `watch::part_runs`** (their watch.rs:99, ~20 lines, pure bit-twiddling, no deps — port verbatim) or inline it in shadow.rs. Their test T2 exercises this path. |
| T2 test @4725 | none | Compiles in our tree (`unbacked` 7220, `take_dirty` 7260 exist in ours). Keep. |
| T3 `changed_runs` @5855 | none | Pure addition; body duplicates `changed()`'s loop. Keep. |
| T4 `update_ranges` @6199 | none | Keep with note (§5a). |
| T5 `update_free` @6359 | none | Keep; strictly better than pristine. |
| T6 empty skips @6540 | none | Keep. |
| T7 `wide_each_scoped` @6588 | none | Keep; **their best hunk**. |
| T8 `take_landed` @6644/6662 | none | Keep with note (§5b). |
| T9 `take` @6691/6704 | none | Keep with note (§5b). |

| Ours hunk | Conflicts with theirs? | Merge note |
|---|---|---|
| O1/O2 card-room settle | none | Keep. |
| O3 stamp inheritance | none | Keep. |
| O4 `let_go_idle` split | none | Keep — this is the sweep UAF fix; theirs has no version of it. |
| O5 `refresh` underflow | none | Keep — theirs retains the bug; do not take "theirs wholesale" for this fn. |

---

## 5. THEIR WINS (take these)

1. **T7 `wide_each_scoped` in `take_all`** — removes the `unsafe` pointer→usize→`&Shadow` self-reborrow in the parallel copy path. Same parallelism, provably no dangling `&self` across worker threads. Directly relevant to the 0x887A0006 family (CPU-side dangling access into a mapped buffer). *We should adopt this even if everything else were dropped.*
2. **T3 + T8 + T9 run/counter batching** — a refresh "sends thousands of runs of a few words" (their code's own words; ours says the same in `let_go_idle`'s world). One `kept`-mutex acquisition and one `card.dirty` acquisition per refresh instead of per run, and 4 atomic RMWs per refresh instead of per page block (`ECHO`, `SEND`). Union-equivalent dirty marking (`push_dirty_runs` already coalesces). Real storm cost reduction with no visible behavior change.
3. **T2 regression test** — locks in whole-vs-diff dirty-run behavior; free coverage we don't have.
4. **T1 `part_runs` batching + T6 empty skips** — fewer journal/merge iterations per refresh; trivially safe. T1 needs the small `watch::part_runs` port.
5. **T5 `update_free` prev-caching** — tiny, but removes a double-load clobber window; store skipped in the common case.
6. **T4 `update_ranges` has_pending gate (accept with a note)** — the file already treats `has_pending` as authoritative in `nothing_new`, `new_look`, `writes_pending_in`, and pristine's `update_ranges` already had a TOCTOU (busy list collected under the lock, gaps copied *after* release). The gate's residual window (writer does `pending.push` under the lock then `has_pending.store(true, Release)`; a reader that loads the flag stale-false skips the walk) is the same one the codebase already accepts. Net: consistent + fast. *Merge note: if we ever harden the busy-veto, harden the flag (e.g. store-before-push + seq_cst fence, or gate-readers re-check under the lock) in all five sites at once.*

### Caveats to carry into the merge (their side)

- **(a) T4 stale-flag window** — as above. Small, pre-existing pattern, but it is the one theirs-hunk that moves against our busy-veto theme. Low priority.
- **(b) T8/T9 invalidation deferral** — pristine invalidated `kept` snapshot pieces (`changed()`) per page block right after each block's bytes were written; theirs defers all invalidation until the whole run (or whole `take`) is copied. If `writing()` (snapshot-taking for declared ranges) can run concurrently with `take` on the *same* copy from another thread, a just-rewritten piece can still read `kept.0[piece] == true` and be skipped ("only the pieces not known current"), leaving the snapshot stale → GPU sees old bytes. Pristine had a one-block window of the same kind, so this widens rather than introduces the race; if refresh and recording are serialized per copy it is a non-issue. **Action: confirm the thread model (are `writing()` and `take` of one Shadow ever concurrent?) before/while merging T8/T9.** Confidence the race is practically reachable: low; cost of checking: one comment in the merge note.
- **(c) T1 cross-file dep** — don't merge T1/T2 without `watch::part_runs` (port their watch.rs:99 verbatim; it is self-contained).

---

## 6. VERDICT + merged keep-list

**VERDICT: MERGE BOTH, UNMODIFIED, plus one 20-line watch.rs port.** The change sets are disjoint and complementary: ours is 5 correctness/memory-guard fixes including the sweep UAF veto they never attempted; theirs is 9 sites of hot-path cost removal plus one soundness cleanup (`take_all`'s unsafe) we don't have. No hunk requires dropping anything of ours. Their biggest mid-size change is a *performance* change, not a competing fix to our UAF — on the sweep/0x887A0006 class they are silent, and one small piece of theirs (T4) leans the other way, which is fine as noted. We win every correctness contest (sweep UAF, underflow, phantom reserve); they win `take_all` soundness and the batching storms.

**Merged keep-list (order of application):**

KEEP-OURS (all 5, verbatim):
1. O1+O2 — card-room settle / `CARD_DEMAND` / `VICTORY_CARD_ROOM_FOR_BUFFERS_SETTLE_MS` (memory guard).
2. O3 — `card_late_windows` stamp inheritance (`copied`/`ranged`/`watched`).
3. O4 — `let_go_idle` split look/removal with full write-lock re-veto (sweep UAF + storm).
4. O5 — `refresh` underflow → `self.left(address)`.

KEEP-THEIRS (all 9 sites):
5. T7 — `wide_each_scoped` in `take_all` (soundness; their best).
6. T3 — `changed_runs` helper.
7. T8 — `take_landed` batching (with caveat (b) noted).
8. T9 — `take` send-path batching (with caveat (b) noted).
9. T5 — `update_free` prev caching.
10. T6 — empty `runs`/`again_at` skips.
11. T1 — `by_parts` → `part_runs` **+ port `watch::part_runs` (their watch.rs:99, verbatim)**.
12. T2 — the regression test.
13. T4 — `update_ranges` `has_pending` gate (accept; record caveat (a), harden flags in all five sites if the busy-veto is ever strengthened).

DO-NOT-REVERT: any of the above. DO-NOT-TAKE from theirs: nothing — but note theirs does **not** supersede ours anywhere (their `refresh`, `let_go_idle`, `card_room_kept`, `card_late_windows` are pristine-shaped and buggy where ours is fixed).

Open verify-items for the merged build: (i) compile check for `watch::part_runs` port; (ii) thread-model check for caveat (b); (iii) run their new test `take_batches_dirty_runs_for_whole_and_diff_paths` in the merged tree.

---

*Generated by full-file Myers diff (both directions read completely); all 16 hunks cross-read against pristine context; symbol dependencies verified in all three trees (only `watch::part_runs` is theirs-exclusive; `LOOSE` is `RwLock` in both, `left`/`moment`/`long_ago`/`unbacked`/`take_dirty` present in all).*
