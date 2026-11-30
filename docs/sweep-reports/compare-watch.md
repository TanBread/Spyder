# compare-watch.md — `crates\victory-gpu\src\watch.rs`, PRISTINE .02 vs OURS .02 vs THEIRS .05

File sizes: pristine 6,599 lines / 291,771 B · OURS 6,617 / 292,886 (+22 lines) · THEIRS 7,031 / 307,223 (+536 lines).
All three versions read in full; every hunk below was verified in-place in both trees (line
numbers are per-file where it matters).

The file is the memory-freshness core: the write-watch journal (`Journal`, `WRITTEN_EPOCHS`,
`ASKING`/`Asking(s)`), the ask pipeline (`ask_ahead` / `ask_once` / `ask_rest` / `ask_run` /
`writes`), and the view-guard machinery (`PUBLISHED`/`BESIDE`/`OPENING`/`TOLD`/`ALIASED` bits,
`Guards`, `guard`/`protect`/`open`, the vectored fault handler, mapping-change locks).

---

## 1. THEIR changes inventory (pristine → .05)

| # | Change | Class | Confidence |
|---|--------|-------|------------|
| T1 | **Refusal caching** (`keep_refusals`, `REFUSED` thread-local set, `GIVEN`/`GIVEN_TOLD` ring of memory given near a refusal, `NEAR` 128-word MiB bloom, `near_bits`, `refusals_stand` = `frame/64`, `refusals_given`, `refusals()`). `kernel_written` returns `None` immediately for a range this thread saw refused, records refusals on `GetWriteWatch` failure, and `title_memory_allocated` drops refusals overlapping new allocations. `VICTORY_REFUSED_KEEP=0` reverts. Doc: 65 refused askings a frame, 2.6 ms of kernel calls; every 64 frames all re-asked; "a refusal kept by mistake costs time, not correctness" — the range stays guarded and copies read it whole. | **PERF** (bounded-staleness design) | high |
| T2 | **`ask_once` single-pass rework**: computes gap-runs over *all* pieces and asks them with new `ask_run_all`, which also asks **single** pieces directly (pristine `ask_run` skipped `pieces.len() < 2`, leaving lone ranges to `writes` = one kernel call per flush per range; run 76: 2,300 askings a frame with the switch on). One journal write, one `next_asking()`. `ask_rest` survives only for `ask_more`. New test `single_pass_ask_once_caches_mixed_clustered_lone_and_unwatched_ranges`. | **PERF** + simplification | high |
| T3 | **`writes_with<T>` + `writes_since(start,end,guarded,since) -> (u64, bool)`**: texture refreshes only need "any write after X", not the page records; the projection avoids the `Vec<(usize,u64)>` collect per texture check. Wired into `texture.rs:2158/2190` (both the plain and the guarded path). Test asserts the summary query is safe as first observer (reset bits are journaled, so a later full `writes` still sees the pages). | **PERF** | high |
| T4 | **`published` → `published` + `#[inline] published_after_tell`**: `heap_hooks::tell_watch()` (which flushes heap-hook writes into the watch state) is now called **once per ask batch** (`ask_ahead`, `ask_once`, `ask_rest` all call it explicitly up front) instead of once per range inside the filter closure. | **PERF** | high |
| T5 | **`owned_in` + `owned_snapshot`**: the `OWNED` read lock is taken **once per ask batch** (snapshot clone) instead of once per range (`owned()` inside `.filter`). | **PERF** | high |
| T6 | **`ask_rest` fallback O(n²) → O(n)**: the per-piece retry loop used `added.iter().any(...)` over all accepted probes; now a `partition_point` + monotone `covered_to` sweep (pieces sorted, groups disjoint ⇒ "an earlier successful probe covers a piece exactly when its end reaches the end of that piece"). Semantics verified equivalent. | **PERF** | high |
| T7 | **Lock-free `is_kept()` early-outs extended**: `ask_ahead` (before the work), `ask_ahead_done`, `ask_once_end`, and `wrote()` all skip the journal lock when the mirror says nothing stands. `wrote()` re-checks `j.kept` under the lock (the mirror alone is not authoritative there). | **PERF** | high |
| T8 | **Fault-wait loop rework** (`OpenWait`, `wait_open_done`/`wait_open_done_with`, `OPEN_FAST_SPINS = 8`, `OPEN_LONGEST_US = 2_000`): the handler's "another thread is opening this block" loop read `Instant::now()`/`elapsed()` every iteration (QPC syscalls in the hottest fault path); now a QPC-free bounded fast spin (8×64 pauses) before any clock read, then cooperative yield up to 2 ms. Control flow mapped 1:1 (Done → `again(at, MOST)` retry, Cleared/TimedOut → fall through to the locked path). Unit test `wait_open_done_covers_immediate_fast_spin_yield_cleared_and_timeout`. | **PERF** | high |
| T9 | **`part_runs(parts: u16) -> impl Iterator<Item=(usize,usize)>`** (new, `pub(crate)`): runs of written 4 KiB parts, widened to u32 so clearing a run ending at bit 16 is an ordinary shift. Replaces the inline bit-twiddling in `Tracked::take` (equivalent; drops the `past.min(PARTS)` clamp because the iterator cannot exceed 16) and is exported for `shadow.rs:4673` (partial-page copies there). Exhaustive test over all 65,536 masks. | **REFACTOR** (enables shadow.rs perf) | high |
| T10 | `parts_written`: early return for empty input (skips a journal read lock). | **PERF** (micro) | high |
| T11 | `would_wait`: `ahead_contains` instead of linear `iter().any(...)` (same semantics, O(log n) past 8 entries). | **PERF** (micro) | high |
| T12 | Tests added/extended: `part_runs_cover_exactly_the_written_parts`, `single_pass_ask_once_caches_mixed_clustered_lone_and_unwatched_ranges`, `wait_open_done_covers_immediate_fast_spin_yield_cleared_and_timeout`, `written_pages_are_reported_to_every_asker` extended with `writes_since` assertions. | tests | — |

**Bug class summary for THEIRS:** almost entirely **perf/robustness of the ask pipeline**, not
correctness. No change in theirs repairs a stale-memory/flicker bug that pristine had; their
refusal caching (T1) is the only change with a deliberate staleness trade (bounded by the 64-frame
stand and the `refusals_given` hook; conservative direction: a wrongly-refused range is copied
whole, never read stale). Their `guard`/`protect`/`open`/fault-handler *correctness* paths are
byte-identical to pristine except T8's timing loop.

## 2. OURS (as labeled in-file)

| # | Change | Label |
|---|--------|-------|
| O1 | `ask_ahead`: `if journal().kept` → `if is_kept()` (lock-free mirror) at the post-sort check. | `// PERF (confidence: high)` |
| O2 | `ask_ahead_done`: `if is_kept() { return; }` before `journal_mut()`. | `// PERF (confidence: high)` |
| O3 | `guard()`: `soft` becomes `let mut soft` and is **re-read** (`soft_runs(...)`) after every `drop(g); g = guards_timed();` in the block-run loop. While the guards' lock was dropped, `title_memory_made_real` may make a books-only view real (it opens it under this lock); guarding it from a stale `soft` snapshot would mark the real mapping "guarded in the books" with no protection — clean note over a writable mapping, and the title's writes through it are **missed** (stale host copy / flicker class). | `// BUGFIX (confidence: high)` |

## 3. Overlaps — same bug/idea attacked by both sides

### 3a. Lock-free `kept` mirror on the ask pipeline (O1/O2 vs T7)
Both sides use `is_kept()` to skip journal locks. **Their fix is better for `ask_ahead`; ours is
equal for `ask_ahead_done`.**

- `ask_ahead`: Ours *replaced* the authoritative `journal().kept` read with the mirror. The mirror
  is published with `Release` under the journal write lock, so an Acquire read can be momentarily
  stale-false while `ask_rest` has just set `kept` — ours then proceeds and its final
  `j.ahead = merged(asked); j.ahead_asked = next_asking()` clobbers the standing asking's `ahead`
  with no re-check. Pristine's locked read had a similar (narrower) TOCTOU, so this is a mild
  regression risk, not a new bug class. Theirs instead adds `if is_kept() { return; }` at the
  **top** of `ask_ahead` (before `tell_watch`, `owned_snapshot`, filtering — strictly more saved
  work) and **keeps** `if journal().kept { return; }` as the authoritative check at the original
  spot. Verdict: **take theirs**; drop our replacement.
- `ask_ahead_done`: both implement the identical safe pattern (mirror short-circuit, then the
  locked `if !j.kept` is still authoritative). **Either; prefer theirs** for consistency with
  their `ask_once_end`/`wrote` coverage.
- Theirs additionally short-circuits `ask_once_end` and `wrote()` (we missed those two sites).

### 3b. `guard()` soft staleness (O3) — **no overlap**
THEIRS does **not** have this fix: their `guard()` reads `let soft = soft_runs(...)` once (their
line 3058, after the `unsure` lock re-acquisition — so the *initial* read is correctly under the
lock) but the block-run loop drops and re-takes the lock (their 3083-3084) and keeps using the
stale `&soft`. **This is our win** (see §5/§6).

## 4. Same-function conflicts — per-hunk merge recommendation

| Function | OURS | THEIRS | Merge |
|---|---|---|---|
| `ask_ahead` | O1: mirror replaces locked `kept` read | T7 early-out + T4 tell-once + T5 owned snapshot + locked `kept` read kept | **Take THEIRS wholesale** (it is a superset except it keeps the authoritative check); drop O1's replacement. |
| `ask_ahead_done` | O2 | T7 identical | Take theirs (identical semantics). |
| `ask_once` / `ask_rest` / `ask_run` | untouched | T2 single-pass + `ask_run_all` + T6 O(n) fallback | **Take THEIRS**; no conflict with ours. Re-run their `the_rest_of_the_one_asking_has_a_number_of_its_own` and `ask_rest_falls_back_per_piece_when_touching_unwatched_neighbour` (both preserved) plus the new single-pass test. |
| `writes` / new `writes_since` | untouched | T3 `writes_with` refactor (same `writes` signature) | **Take THEIRS**; signature-compatible with our callers. |
| `guard` | O3 `mut soft` + re-read | unchanged | **Apply O3 on top of THEIRS.** The hunk is 2 lines + comment and applies cleanly (their loop body is identical). |
| `kernel_written` / `title_memory_allocated` | untouched | T1 refusal caching | **Take THEIRS**, but note the staleness trade in release notes; `VICTORY_REFUSED_KEEP=0` is the escape hatch. |
| `published` / `part_runs` / `Tracked::take` / `would_wait` / fault wait loop | untouched | T4/T9/T11/T8 | **Take THEIRS.** Note `part_runs` is consumed by `shadow.rs` — merge that call site together. |

Net merged shape: **theirs (536 lines) + our 2-line `guard()` soft re-read + our
`descriptor\host.rs` queue fix (§7)** — and drop our O1.

## 5. THEIR WINS — what they fixed that we missed entirely

1. **Lone ranges asked once per submission, not once per flush (T2).** Pristine's `ask_once`
   deliberately left single-piece ranges to `writes`, which re-asks them at every one of a
   submission's ~70 flushes (their run-76 note: 2,300 askings a frame with the switch *on*).
   Their single-pass `ask_once` caches every watched piece in `ahead`. We did not touch this
   path at all. *(perf, high)*
2. **Refused-kernel-ask caching (T1).** The kernel refuses `GetWriteWatch` for ranges crossing
   reservations and for views; pristine re-asked the same refused ranges every frame (65/frame,
   2.6 ms). Their per-thread set + 64-frame stand + `refusals_given` invalidation on allocation
   is a real, measured win with a conservative failure mode. Entirely absent from our diff. *(perf, high)*
3. **Texture-refresh dirty checks without page-record collection (T3)** and **`tell_watch`/
   `OWNED` lock de-duplication per batch (T4/T5)** and **O(n) `ask_rest` fallback (T6)**: together
   these remove per-range lock traffic from the hottest multi-threaded loop (a frame's thousands
   of refresh checks across up to seven threads). We missed all of it. *(perf, high)*
4. **QPC-free fault-wait fast spin (T8)** — fault latency in the `OPENING` wait dropped from
   per-iteration `Instant::elapsed()` syscalls to a bounded pause loop. We left the loop as
   pristine. *(perf, high)*
5. **`ask_once_end`/`wrote()` lock short-circuits (T7)** — `wrote()` is called for every title
   buffer copy at submission; ours only covered `ask_ahead`/`ask_ahead_done`. *(perf, high)*

No correctness bug in pristine's freshness paths was fixed by theirs that we missed — their
correctness deltas are zero in `guard`/`protect`/`open`/`settle`/`title_memory_*`/journal logic.

## 6. OUR WINS — what we fixed that they missed

1. **`guard()` stale `soft` across lock drop (O3).** Their `guard()` still guards books-only
   "soft" views from a snapshot taken before the loop drops the guards' lock; if
   `title_memory_made_real` converts such a view to a real mapping in that window, their code
   notes the real mapping guarded/clean with **no protection change** — the title writes it with
   no fault and the next refresh believes it clean: **missed writes, stale host copies, the
   flicker class**. This is the only true memory-freshness *correctness* fix in either diff and
   it is ours alone. *(bug, high confidence; 2 lines, applies cleanly to their file)*

## 7. Flicker queue-race fix (descriptor\host.rs / draw.rs) vs their watch.rs work

**Not redundant; orthogonal and still needed.** Our fix is in `descriptor\host.rs`
`QueueBatch::apply`: the buffered `QueueOp::Write` was dropped on *any* `slot_state` mismatch, so
a concurrent no-op `seen`-make bumping the generation ate a genuine title write (stale
`due`/`written`; slot's newest texture never uploaded → missing-texture/flicker). We drop only
when the newer handler decided the slot should leave the queue (`after & 1 == 0`), over-applying
otherwise (self-correcting). THEIRS's `host.rs` still has the plain `a.load(Acquire) != state`
drop (their 2378-2381) — their verify-side keeps-bit corrections only cover *applied* ops, not
*skipped* ones, so the lost-update bug survives in their tree. Their watch.rs changes
(`writes_since` etc.) alter *when* slots are re-checked but never the queue's linearization; at
best they shorten the flicker's visible window, they do not fix it. Keep both fixes; no merge
conflict.

---

## 8. VERDICT — who handles memory-freshness better

**Split decision, but the merged file is clear.**

- **Correctness of freshness (not missing writes): OURS.** We hold the one real bug fix both
  sides' hunks are judged on (O3, stale `soft` → clean note over writable memory). Theirs leaves
  it open. Their refusal caching is the only theirs-side staleness mechanism, and it is
  deliberately conservative (worst case: over-copy, never under-copy) — sound, but by design it
  trades freshness of *asking* for speed.
- **Cost of freshness (asking machinery): THEIRS, decisively.** 536 lines of measured, tested
  work on the exact hot paths (per-flush lone-range asks, refused asks, per-range lock traffic,
  texture dirty checks, fault-wait QPC) that our 22 lines never touched.

**A merged file should:** take THEIRS as the base; re-apply **O3** (the `guard()` `mut soft`
re-read — 2 lines + comment); **discard O1** (their `ask_ahead` shape is strictly better and
keeps the authoritative `kept` check); keep O2 only if diverging from their identical version;
keep our `descriptor\host.rs` `QueueBatch::apply` keeps-bit fix (their tree lacks it); and merge
`shadow.rs`'s `part_runs` call site with T9. Re-run their four new tests plus our regression
suite for `guard()` soft views (`a_view_in_the_books_alone_is_guarded_there` and the
`faults_that_take_no_lock_tell_the_same` family exercise the O3 path).
