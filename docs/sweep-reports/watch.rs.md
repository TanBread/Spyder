# watch.rs — deep bug hunt + perf hunt (build 2026.11.29.02)

File: `crates\victory-gpu\src\watch.rs` (~6,600 lines, 292 KB). Sole owned file; nothing
outside it was edited. Windows-only code paths reviewed against the surrounding
callers read-only (`host.rs`, `shadow.rs`, `land.rs`, `heap_hooks.rs`, `descriptor\host.rs`,
`xmem.rs`, `memory.rs`, `safecopy` via `copy_mapped`) to establish contracts.

Method: full read-through (all 3,500 non-test lines + all ~2,300 test lines),
invariant reconstruction of the seven bitsets and the guard/fault state machine,
race analysis of every lock-drop window, and verification of the four known
suspects from the prior report (13-write-watch-page-guards) against the .29.02
machinery. Then `cargo check -p victory-gpu` and `cargo test -p victory-gpu`.

Line numbers below are pre-edit unless noted.

---

## 1. Edits made (1 bug, 2 perf)

### BUG-1 (fixed) — TOCTOU: `guard()` reuses a stale "soft views" snapshot across
its mid-loop lock drop; a view made real in the window is guarded *in the books
alone* and its writes go unnoticed

`guard()` (pre-edit ~2792-2860) reads `soft = soft_runs(...)` **under the GUARDS
lock** with the comment:

> "Read under the lock: a view made real meanwhile (`title_memory_made_real`,
> which opens it under this lock) must not be taken as still soft, guarded with
> no protection."

but the block-protection loop below **drops and re-takes the same lock** between
protection runs ("Faults of the title's wait for the lock: each block is done on
its own, and looked at anew below") and then keeps calling
`protect(&mut g, from, to, &soft)` with the pre-drop snapshot. `soft` is the only
loop input not re-read after the re-lock (every `g.*` field is re-read per block;
`rest` is a duration).

Failure sequence (needs `VICTORY_SOFT_VIEWS`/soft views enabled):

1. `guard()` snapshots `soft` (block X of the range is a view the runtime keeps in
   its books alone) and finds X dirty (first guard, or written since).
2. The loop flushes a run, `drop(g)`. In the window the runtime makes X real
   (`title_memory_made_real` → `open()` under the lock: X's book-guard is
   dropped, it is told as written).
3. The loop re-locks, re-protects X via `protect_here`'s `in_books` path: X is
   noted **protected + clean with no `VirtualProtect`** — but X is now a real
   read-write mapping of the host's.
4. The title writes X through the real mapping: no fault (writable), no journal
   note, and every later asking finds X "clean" → host copies of X (and of any
   texture placed there) keep stale bytes until some unrelated event opens X.

This is precisely the guard-open/reseal vs. reality race the adjacent comment
warns about; the run-loop re-lock was the missing case. Fix (watch.rs `guard()`):
`soft` is now `let mut` and re-read via `soft_runs(first * BLOCK, ...)` right
after every `g = guards_timed()` in the loop (marked `// BUGFIX (confidence: high)`).
Zero behavior change when soft views are off (`soft_runs` returns an empty Vec).

Confidence: **high** on the logic; **medium-high** on reachability (soft views +
non-contiguous dirty runs + a `made_real` in the drop window, which is microseconds
wide). The same stale-snapshot shape does not exist anywhere else in the file.

### PERF-1 (done) — `ask_ahead` takes the JOURNAL lock just to read `kept`

`ask_ahead` (pre-edit ~648) checked `journal().kept` (RwLock read) although the
file's own `is_kept()` mirror exists with the comment *"Lock-free mirror of
`Journal::kept` so callers can skip redundant `ask_ahead`/`ask_ahead_done`
locks"* — the mirror was built for exactly these two functions and never used by
them. Replaced with `is_kept()`. The check is a best-effort skip in both forms
(there is no atomicity between check and the later `journal_mut()` update in
either version, and the design tolerates the race: `j.ahead`/`j.ahead_asked` are
always written together with `next_asking()`, so an overwritten `ahead` is still
a truthful "these pages were asked at this number"). One less read-lock per
multi-span flush.

### PERF-2 (done) — `ask_ahead_done` takes the JOURNAL **write** lock at every
flush end even when a one-asking stands

`ask_ahead_done` (pre-edit ~822) acquired `journal_mut()` per flush end purely to
read `kept`. With `once()` on (default) a kept asking usually stands, whose
`ahead` must **not** be cleared (`ask_once_end` clears it itself). Now returns
early on `is_kept()`. A stale-true mirror read skips only clears that
`ask_once_end` performs in its own critical section anyway (verified case by
case); a stale-false read just takes the lock as before. This removes a global
write-lock ping-pong against the thousands of per-span journal reads in the
refresh fan-out — the exact writer/reader convoy the RwLock comment at `JOURNAL`
describes (run pooloff1).

`cargo check -p victory-gpu`: clean for watch.rs (only the pre-existing
"never used: `nothing_new_with`" dead-code warnings, which are cfg/feature
cut-overs shared with `shadow.rs`).

---

## 2. The four known suspects, verified

### Suspect 1 — "placed textures are never write-watched → blind re-uploads
(x30-236/session)" — **watch.rs's half of the fix has landed in .29.02**

Every path by which title memory's bytes can change now notifies the texture
pass (`descriptor::host::remapped` / `remapped_ranges` / `page_written`):

| write path | notification |
|---|---|
| our kernel copies (`writing`, incl. `copy_mapped` for the title's submission-time buffer copies — host.rs:12952 calls `watch::writing` before the write) | `remapped` (watch.rs:3207) |
| kernel file reads (`kernel_writing`) | `remapped` (3239) |
| DirectStorage pages (`title_memory_written`) | `page_written` (3328) |
| shader-write landings (`landed_beside`) — **new**, also for every alias address | `remapped_ranges` (2703) |
| map/unmap/free (`title_memory_changed` via `title_memory_remapped`/`_unmapping`/`_freed`) | `remapped` (3798) |
| `owner_wrote` (crate::memory arena directory entries, not texture bytes) | none needed (verified: these are the RT builder's page tables, tracked by `Tracked`) |

The title's own CPU writes still reach the pass only via faults/`put_beside`→
BESIDE→next asking→journal (bounded by one refresh) or the fingerprint poll in
`draw.rs`/`texture.rs` — that residual, and `alias_rt.rs`, are outside this file.
Verdict: **fixed as far as watch.rs is concerned**; remaining "nothing to tell of
it" warnings must be hunted in the texture pass's use of these events.

### Suspect 2 — `title_memory_remapped` not releasing "known hole" blocks
(issue #2029) — **the fix has landed**

`title_memory_changed` (pre-edit 3795-3829, called by `title_memory_remapped`
and `title_memory_unmapping`) now removes the range's `absent` **and** `held`
blocks and clears `PUBLISHED` for every `held` block it releases. The same
release pattern is in `kernel_writing` (3229-3235) and `title_memory_freed`
(3757-3763); fills-with-no-notice are covered by `title_memory_allocated`
(2130-2140) and the 1/100-per-frame `look_at_holes` sweep (2145-2179).

Invariant audit: `held ⊆ absent` is maintained on every mutation path
(`protect_here` inserts both together; `title_memory_allocated`/`look_at_holes`
drop only `held`, leaving the block "unsure" which `guard()` re-asks about).
A `held` block can only become real by a mapping (→ `title_memory_remapped`) or
an allocation (→ `title_memory_allocated`) — an ordinary commit cannot fill a
placeholder — so no wake path is missing. Tests covering this pass:
`what_is_left_alone_is_no_known_hole`, `holes_are_known_until_the_runtime_tells`,
`unmapped_blocks_are_reported_once_until_mapped`,
`other_memory_at_a_guarded_address_keeps_its_protection`,
`freed_memory_leaves_no_notes`. No leak found.

### Suspect 3 — per-range costs under locks (GUARDS/JOURNAL funnel, #1427)

- Two journal-lock acquisitions per flush eliminated (PERF-1/2 above).
- The `published()` fast path is genuinely lock-free: its one call out,
  `heap_hooks::tell_watch()`, is two Relaxed atomic loads when nothing is
  pending. `nothing_new_*`'s "acquires zero locks" claim holds on the
  published path (it borrows `j.ahead` under a read lock only for unguarded
  ranges, as documented).
- `guard()`'s per-range work under the GUARDS lock is word-at-a-time over the
  `Blocks` bitsets (`clean.all`, `BESIDE.any`, `unsettled`); the heavy parts
  (`VirtualProtect` runs) already drop the lock between runs. Left alone.
- `guard()` drops the GUARDS lock **once mid-call even when there is nothing to
  ask Windows** (`if !unsure.is_empty() || !crate::asked_for!("VICTORY_KEEP_GUARD_LOCK")`),
  i.e. a yield point for waiting title faults by default. Ambiguous intent (see
  §3.2) — **not changed**.
- `Blocks::len()` walks all words and `look_at_holes` calls it once a frame
  (report 13's M5): ~0.05 ms/frame at 231k holes; an O(1) counter is a safe swap
  — **not changed** (tiny, and `Blocks` is load-bearing).

### Suspect 4 — fingerprint polling vs full-digest reads

The state-based replacement machinery in this file (`nothing_new_with` /
`nothing_new_single` / `nothing_new_all`, `WRITTEN_EPOCHS` 3-level lock-free
page-epoch table, `ahead_snapshot_into`, `Journal::parts`) was audited end to
end against `shadow.rs`'s `copy_stale`/`landed` contracts and is **correct**:

- `Journal::note` writes the epoch mirror under the JOURNAL write lock right
  after `written.insert`, so lock-free readers can only be momentarily *staler*
  than locked readers — and staleness resolves to "the next check says changed"
  (over-copy), never to a missed write, because the dangerous writes (title CPU
  stores) clear `PUBLISHED`/set `BESIDE` **before their bytes land**, which is
  what `published()` gates on. Every miss window found (e.g. `put_beside`
  bytes-in→BESIDE-set) is bounded by one refresh and identical in shape to the
  plain asking path's own window ("an asking either finds the bit or came before
  the title's thread went on from its write").
- `PageEpochs` index math is bounded (`last > MAX_PAGES` → false; single-page
  fast path checked for the `t == 0` and null-pointer cases); CAS losers free
  their fresh nodes; Release stores are safe because writers hold the JOURNAL
  write lock exclusively.
- `parts` bookkeeping (`or_insert([before; PARTS])`) gives conservative WHOLE
  for copies older than a whole-page write; `parts_since(page, 0)` is never
  relied upon (`Tracked::take` forces WHOLE for never-taken pages, `copy_stale`
  excludes `taken == 0` from `again_at`).
- `nothing_new_all`'s `new_in` matches `all_within` semantics (`taken != 0`
  gate, `max(ranged)` compare).

Nothing to fix here in watch.rs.

---

## 3. Deep-dive areas examined and cleared (no change)

### 3.1 Seven bitsets (`PUBLISHED`, `PROTECTED`, `BESIDE`, `OPENING`, `OPEN_DONE`,
`TOLD`, `ALIASED`) + `Blocks`

- `Bits::{clear_all, any, all}` and `in_word` mask math: shift-64/0 edges,
  piece-skipping, and `last.min(PIECES*WORDS*64)` overflow clamps all correct.
  `swap_on` CAS-race handling frees the losing piece; pieces are never freed, so
  the `as_ref` reads are sound.
- The documented cross-check ("the bit is set before `protect_alias` looks at
  `OPENING`'s, and a fault sets that before it looks here") was checked against
  all four interleavings of `protect_alias` vs `open_unlocked`: no interleaving
  leaves a guarded alias invisible to a faulting write.
- `publish()`'s set-then-double-check of `BESIDE`/`unsettled` closes its race
  with `put_beside` and faults; `published()` consulting both `PUBLISHED.all`
  and `!BESIDE.any` is what makes the lock-free answers safe.
- `Blocks::range/all/insert/remove` word math and piece boundaries match the
  `blocks_are_a_set` / `all_is_the_count_of_the_range` tests.

### 3.2 Fault protocol (`on_write`, `open_unlocked`, `settle`, `OPEN_DONE`, `again`)

- `TO_SETTLE` accounting cannot lose or double-settle entries: pushes and the
  count store happen under the `OPENED` lock; `settle` zeroes and takes under it.
  A fault pushing between `settle`'s fast-path check and its lock is caught by
  the OPENING/TOLD bits (`unsettled`) until the next lock holder settles.
- `Opened.took == false` ("already writable when I looked"): leaves the newer
  guard's notes and `PUBLISHED` alone, clears only its own TOLD/OPEN_DONE/OPENING
  — verified against the soft-guard, resting-block, and re-guarded cases; the
  `BESIDE` bits it leaves are consumed once by the next asking (by design), and
  repeated writes after the fault are covered by the rest-period "reported at
  every asking" rule.
- The wait loops in `on_write` (2 ms `LONGEST`, `again(at, MOST)` retry caps,
  `fault_asks()` alternative) degrade to the locked path, then `writable`/`came_back`
  — no path spins forever; `AGAIN` is thread-local and tested.
- Terminal `EXCEPTION_CONTINUE_SEARCH` on genuinely non-writable non-ours memory
  is pre-existing intended behavior (matches the console's access error).
- No panics on the handler path: every lock is `unwrap_or_else(into_inner)`;
  `hot()`/`early()` parse paths reject NaN/negative before `from_secs_f64`.

### 3.3 ASKING/Askings holds, ahead-cache races

- `Asking` vs `Askings` (all-or-nothing multi-range hold) cannot deadlock; the
  `overlaps`/`merged` helpers match their tests and the sorted/non-touching
  contract `ahead_contains`' binary search relies on (`debug_assert` included).
- `writes()`' double `ahead`-check (before and after `Asking::hold`) closes the
  TOCTOU with a concurrent `ask_ahead`; `ask_ahead`/`ask_rest` publish
  `j.ahead`+`j.ahead_asked`+notes in one critical section, so no reader can see
  an `ahead` whose pages were not asked at its number.
- `ask_rest`'s own two-part renumbering race is documented and handled (its
  comment at the `next_asking` call).
- `ask_early`'s HOT thread: idle-park via `HOT_MOVED`, piece caps, and the
  `published` skip are consistent; early askings only shortcut write-watched
  memory and cannot pre-empt a copy's ordering (notes get fresh numbers).

### 3.4 Remap/unmap/free protocol, `Tracked`, `Landed`

- `title_memory_remapping`/`Remapping`/`MAPPING`+`RANGES` handshake, `came_back`
  (read/write retry after a change), `change_done` bounded spin — consistent;
  `title_memory_splitting`'s CHANGING→`g.changing` bookkeeping is symmetric with
  `Remapping::drop`'s clear (thread-local flag pair checked).
- `title_memory_freed`'s `noted`-min/`allocation_end` early-outs cannot leave
  notes inside the freed allocation behind (the min-noted block drives `end`).
- `Tracked::take`: partial pages correctly stay dirty (`seen` untouched), the
  parts→byte-run loop's bit arithmetic (`trailing_zeros`, `u16::MAX << past`)
  checked for the top-of-word case; three taken/partial interleavings
  hand-traced with no lost or double-claimed bytes (matches
  `what_is_taken_again_is_what_was_written`).
- `Landed::since` 31-bit frame wrap math; `landing`/`landed_beside` alias page
  arithmetic (`page - block + other/KERNEL_PAGE`) is overflow-free.

---

## 4. Watch-items (found, deliberately not changed)

1. **`landed_beside`'s block merge assumes sorted `pages`** (its contract says
   "by number"; `land.rs` pushes in encounter order, ascending per piece). If a
   job ever lands pieces out of block order, a block is noted twice and its
   returned `before` becomes `now` → `Shadow::landed` declines the
   "copy is up to date" optimization and re-copies — **conservative only**, no
   staleness. A sort+dedup of the tiny `blocks` vec is a cheap hardening.
2. **`VICTORY_KEEP_GUARD_LOCK` semantics are undocumented** and its condition
   (`!unsure.is_empty() || !asked_for!(...)`) makes the GUARDS lock drop happen
   even with nothing to ask. Could be an intentional fault-latency yield (the
   lock is otherwise held across long protection runs) or leftover; either way
   it changes fault latency if flipped, so left alone.
3. **`open_unlocked`'s `done == false` path** (VirtualProtect failed or foreign
   protection) still queues a `took == true` entry and returns false; the
   waiter then times out into the locked path. If the memory stays read-only the
   fault ends `CONTINUE_SEARCH` (process crash on a title AV). Same terminal
   behavior as the locked path's failed `unguard`; reachable only if
   VirtualProtect fails on memory we previously protected. Not changed
   (uncertain, and the terminal behavior is pre-existing policy).
4. **`Blocks::len()`** O(words) per call (report 13 M5) — cached counter is a
   safe follow-up.
5. **`wrote()`'s `!j.kept` no-op** is safe (the physical mechanisms — write-watch
   bits and `copy_mapped`→`writing`'s guard opening — record the write; the
   journal note exists only to order against a standing asking) but means the
   journal alone never sees self-writes outside a kept window; any future
   consumer of the journal for non-owned memory must keep using `writes()`, not
   `asked()`.
6. `writing`/`kernel_writing` with `len == 0` at a mid-block address opens one
   block (conservative over-open). Non-issue.

---

## 5. Verification

- `cargo check -p victory-gpu` — **passes** (only pre-existing warnings; other
  files' transient errors from concurrent work in the tree settled before the
  final run; no watch.rs diagnostics).
- `cargo test -p victory-gpu --lib watch::` — **62 passed, 0 failed** (0
  ignored), covering `parts_tests`, `tests`, `mapping_tests`, `many_askers_tests`,
  `ask_holds`, `blocks_all_tests` — including the unlocked-fault stress
  (`faults_at_once_on_one_block_all_go_on`, `no_write_is_lost_when_faults_take_no_lock`),
  the known-hole tests and the mapping/alias suite. This includes the two new
  .29.02 tests (`a_late_fault_leaves_the_guard_taken_since`,
  `an_unsettled_block_is_told_and_left_alone`).
- `cargo test -p victory-gpu` (whole crate) — see final line below.

- `cargo test -p victory-gpu` (whole crate, lib) — **922 passed, 1 failed,
  60 ignored**. The single failure is
  `host::uav_pool::tests::host_list_uav_pool_lifecycle_retire_trim_and_info_queue`
  (`host\uav_pool.rs:488`, `assertion failed: !spare_has(bet4m_raw, 4 << 20)`) —
  outside watch.rs, not touched by these edits, and **passes when run alone**
  (flaky under the parallel suite; belongs to the uav_pool owner). All 62
  `watch::` tests pass in the full run as well.
