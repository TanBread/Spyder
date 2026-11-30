# card_steps + submission-line audit — 2902 (VIctory-NVIDIA-2026.11.29.02)

Owner scope (edited exclusively): `crates/victory-gpu/src/host/card_steps.rs`,
`crates/victory-gpu/src/queue.rs`, `crates/victory-gpu/src/queue/behind.rs`.
Everything else was read-only for cross-checking (callers in `host.rs`, `place.rs`,
`fence.rs`, `list/thin.rs`, `shadow.rs`).

---

## 1. `shared_scratch_eliminates_flight_settle_end_to_end` — VERDICT: **flaky bench
(racy assertion), not a shared-scratch bug.** FIXED (test-only) and verified.

### The failure
`assert_eq!(refused, ROUNDS as u64, "expected 1 refusal per round with
VICTORY_SCRATCH_SHARED=0")` failed with `left: 6, right: 8` — i.e. the **upload**
child (`VICTORY_SCRATCH_SHARED=0`) counted only 6 refusals for 8 rounds.

### Why it is *not* the shared-scratch logic
1. The failing child runs with `VICTORY_SCRATCH_SHARED=0`. In that mode
   `HostList::fill_scratch` (host.rs:10814) never enters `fill_scratch_shared`; the
   shared-scratch code is not exercised at all. A bug in it cannot undercount
   refusals in the upload child.
2. Every per-round **data** assertion (b0/b1/b2 read back through the dispatch)
   passed before the count assertion. Those assertions can only pass if the fills
   read title memory *after* the flight's landing (the patch bytes at fill offsets
   0x08..0x18 / 0x00..0x10 exist in title memory only once the flight's declared
   writes are merged back). If a submission had been let through without a refusal
   *and* without a wait while the flight was in the air, the data would be stale
   and round `N` would have failed at `"round {round} b0 (+0x10)"`.
3. `Host::card_steps` has exactly two non-counting exits (card_steps.rs:1492-1505:
   `line.blocking().is_empty()`, or `!blocked && seen.is_none() && forwards.is_empty()`),
   and both also leave `late_blocked` empty → **no wait**. So an uncounted round is
   necessarily a round where the flight had already landed before the pass was
   submitted. The wait paths (`take_steps` Err → `late_blocked` → `relay_wait`) all
   count a refusal first.

### The race
Each round's flight is 24 × 64 MiB of `CopyBufferRegion` (~50–140 ms of copy-engine
work, measured below), while the CPU between `execute_own(&flight)` and the pass's
`card_steps` must only: write 32 bytes, create an upload buffer + a shared buffer +
a command list (several D3D12 committed-resource creations) and allocate a scratch
chunk. Quiet, that gap is ~0.5–7 ms (shared-mode submit samples below) — but under
this machine's concurrent build load (6+ rustc processes observed) 50–150 ms stalls
in the window are plausible, and 2 of 8 rounds landed first. The same race exists in
the shared child's `fills_done == ROUNDS*2` assertion (it would fail as "expected 2
GPU fills per round"); the parent runs the upload child first, so shared never ran.

### Fix (test-only, `// BUGFIX:` marked in card_steps.rs)
Each round's flight is now held behind a **gate fence** on the host queue
(`host.queue.Wait(&gate, round+1)` before `execute_own(&flight)`), and a helper
thread opens the gate only once that round's submission has been *looked at* —
`DONE[0]` or `DONE[3]` moved (the refusal counted in upload mode / the fills taken
on the card in shared mode), which always happens before the pass's call can block —
or a 10 s deadline expires (then the round asserts). The flight is therefore
deterministically airborne at `card_steps`, making both modes' counters exact.

Verified run (host GPU, both children, 8 rounds each):

```
[RTX bench mode=upload] rounds=8 median_submit=71477 us card_fills=0 refused=8
    read_wait=627509 us samples_us=[56959, 59323, 63780, 65181, 71477, 76301, 98464, 140395]
[RTX bench mode=shared] rounds=8 median_submit=972 us card_fills=16 refused=0
    read_wait=0 us samples_us=[446, 508, 517, 532, 972, 1072, 1606, 6937]
test result: ok. 1 passed
```

Note the numbers also demonstrate the mechanism the test is about: upload mode's
submissions waited **627 ms total (~78 ms/round)** for the flight settle, shared
mode 0. And the shared-scratch handoff itself is exactly as designed: 2 GPU fills
per round, zero refusals, zero `WHY_READ` wait. **No logic change to the
VICTORY_SCRATCH_SHARED mechanism was needed.**

---

## 2. `queue/behind.rs` — ordered submission line: no sibling deadlocks found

Checked specifically for siblings of the 2026-11-28 present-fallback self-deadlock:

- **Drain-vs-self**: `behind::drain()` no-ops on the serve thread (`OURS`
  thread-local, set in `started()`'s worker and via `no_drain_here()`);
  `Host::execute_sync_internal` deliberately skips `before_sync` (host.rs:8285).
  All `drain` callers (`before_sync` ← `Host::execute`, `fence::wait_on`,
  `external.rs`; `leave()` ← title present thread) are foreign threads. OK.
- **Lock order is one-way**: `Lane.state → host LINE` happens in
  `push_behind`'s `now()` closure (→ `late_signal`); the reverse (`LINE →
  Lane.state`) never occurs — every `behind::wake()` caller (thin.rs:441 *after*
  dropping the recording lock, fence.rs, `queue::release_where`) holds no LINE
  lock. `unfold` runs under the lane lock but its callees (`Recording::back`,
  `crate::list::detach`) never re-enter the lane.
- **Presenter vs line**: `show_planes`/`host.present_placed` run from
  `Job::go` with no lane lock held; the title's present thread blocks in
  `wait_presents` holding nothing else. `force_held` → `behind::wake` is
  non-blocking. No inversion found.
- `wait_runs`' `served < asked` guard stops the submit thread hanging behind an
  unmeetable wait; `wait_presents` blocks by design until the serve thread shows a
  present. If list translation (`Job::Lists`) stalls for tens of seconds (documented
  driver pipeline compiles of 20–49 s), presents hang until `VICTORY_FOLD_FORCE_MS`
  forces them — a deliberate, switched fallback, not a deadlock.
- Minor (harmless): `past_folded`'s `stuck` timer resets whenever *any* entry goes,
  matching its "with nothing going" doc.

## 3. `queue.rs` — held/release machinery

- `release_where` runs held submissions while holding `RELEASING` **and** the
  queue's line mutex, and `value_met → late_met → settle_now` can wait for a whole
  landing under those locks. Verified **no lock cycle**: `release_held` is never
  called while the `submitted` lock is held (`Host::execute`/`send_late` drop it
  first; `late_helper` drops it at host.rs:5660-5669 before `release_held`), and
  the landing threads never take `RELEASING`. It is long contention (other queues'
  releases stall behind a settling release), not a deadlock. Perf note (low): a
  `WHY_VALUE` settle under `RELEASING` can hold every queue's line for the landing
  wait.
- `release_at_present`/`stuck_since` forcing is bounded ("a wait may reach past one
  present, not past two"); `forces()=0` retains the old hold-forever behaviour for
  diagnosis as documented.
- `value_met` (`wait.met() || late() && late_met(wait)`) implements the documented
  CPU-met value-wait ("written, then the wait is met in memory"); `raises()` only
  raises the heap-marks floor for memory-met waits — flight-met waits correctly use
  the card's order instead.
- `census`, page-mapping (`copy_page_mappings`) and present paths reviewed: no
  issues; `land_before_remap` is called before every batch's mapping with no lock
  held, as documented.

## 4. Fence/wait semantics (host.rs — read-only; flagged for the owner)

- **`late_met_known` vs `will_meet` disagree on multi-write places.**
  `late_met_known` (host.rs:5379) answers `Some(true)` at the **first** in-flight
  exact-match `Written::Value` that `holds_for`; `will_meet` (host.rs:5256) requires
  the **last** overlapping write of the submission to match. For monotone waits
  (`>=`, counters) they agree; for `==` / `<` / `>` comparisons where the same place
  is written more than once, `late_met_known` passes a wait on a transient value
  while `will_meet` holds it (until the present force). The transient pass matches
  hardware wait semantics (unblock on match) and never orders work *earlier* than
  the console, so this is not a correctness hole as used — but the two predicates
  should share one "which write decides" rule (recommend: scan to the last matching
  write in `late_met_known` for non-monotone comparisons, or document level-vs-edge
  explicitly). Low severity.
- `late_signal` ordering is sound: signals join behind flights and are set at
  landing in line order; the `line.line.is_empty() && !line.settling` fast path
  makes the caller set the fence at once when nothing is in the air.

## 5. `card_steps.rs` planning deep-dive (verified, unchanged)

- `plan_with` level scheme reproduces CPU step order: every step that writes what a
  taken one reads/writes, or reads what it writes, is pulled in and levelled above
  it; within a level every read precedes every write, and any same-level
  read/write conflict raises the level (consistent with the randomized
  `levels_do_what_the_order_does` oracle).
- `VICTORY_PLACED_FILLS` (`served_fills`/`show_placed`) is guarded as documented:
  serving requires no taken non-given step between the placed copy and the fill —
  `plan_with`'s `in_the_way` check returns `BEHIND_PLACED` otherwise (including
  taken copies that write the placed copy's *source*), CPU readers of the placed
  copy's destination disqualify it (`read_on_cpu`), and the last placed copy ahead
  must cover the fill's whole range. The `Ok(None)` path that waits without a
  refusal is only reachable via `Does::Placed` waits, not fills.
- `VICTORY_PLACED_READS` (`read_behind_placed`) follows fills back through placed
  copies' sources; `between` excludes intervening buffer copies on both sides of
  the remap; later writers of the source are refused by `BEHIND_PLACED`.
- `copied_read`/`copied_reads` (the walls class) and `holder`: multi-shadow /
  no-shadow (read-back, `texture_back_ranges`) writers refuse; forwards
  (`VICTORY_CARD_FORWARD`) are only taken for non-carded, non-in-place shadows
  with no `writes_pending_in` the range. No hole found.
- Budgets: `BETWEEN` (4 MiB) and `MOST` (12288) are checked *before* recording
  (`"too much at once"` / `"too many steps depend on it"`) — refusal, never
  overflow. `Slots`' `len as u32` truncation is unreachable for CBV-sized fills.

## 6. Fragmentation ("37 submissions/frame") — where it lives now

With default switches the line is fragmented only by the title's own
`ExecuteCommandLists` call pattern plus `card_steps::cut_for` splits (one per
submission, at a placed copy). All joining/cutting machinery is opt-in:

| knob | default | effect |
|---|---|---|
| `VICTORY_JOIN_PARTS` (`host::joins`) | 1 (off) | also gates `behind::take_along` (`most < 2` returns `Err`) |
| `VICTORY_CUT_WAITING` | off | cuts a submission at the part that waits for flights |
| `VICTORY_SEND_FREE_FIRST` | off | `free_cut`: sends unblocked lists ahead |
| `VICTORY_CARD_STEPS` | off | removes the waits that made cuts necessary at all |

Perf observations (no code changed — ordering is load-bearing):
- `card_steps`/`late_blocked`/`cut_waiting`/`beside::steps` each re-clone
  `line.blocking()` and `copies(line)` (Arc clones) per submission; a single
  snapshot per `submit` could be passed down, but the call sites live in host.rs.
- `plan_with` recounts `taken` per round (`> MOST`) — O(n·depth), negligible.
- `queue.rs::release_where` locks `PROGRESS` per released entry (minor).
- If the 37-per-frame profile is back: try `VICTORY_JOIN_PARTS=8` +
  `VICTORY_CUT_WAITING=1` with `VICTORY_CARD_STEPS=2` before anything else.
- Note for bench code: `card_steps::log` swaps the `DONE` counters to 0 at every
  frame-rate line (present-driven) — external `DONE` deltas must not span one.
- Small inconsistency (perf only): `free_cut`/`cut_waiting` test `line.written`
  while `card_steps`/`late_blocked` test `line.blocking()` (the narrowed form when
  `lazy::narrow()` is on) — a cut can be taken for ranges that no longer block.

## 7. Verification

- `cargo check -p victory-gpu`: clean (pre-existing warnings only). (Had to retry:
  the shared `target/` is contended by concurrent builds; one transient failure was
  another agent's mid-edit `victory-shader` `E0571`, not in my files.)
- `cargo test -p victory-gpu`: **923 passed, 0 failed, 60 ignored** (lib; the
  integration test binaries and doc-tests hold no tests). The previously-failing
  `shared_scratch_eliminates_flight_settle_end_to_end` passes both standalone and
  inside the full suite, deterministically in both modes (upload `refused=8`,
  shared `card_fills=16 / refused=0 / read_wait=0`).

## Changes made

1. `host/card_steps.rs` (test only, `// BUGFIX:`): `shared_scratch_eliminates_flight_settle_end_to_end`
   — the per-round flight is gated behind a queue fence so it is deterministically
   in the air when the pass is submitted; the gate opens only after the round's
   submission has been looked at (counters observed), with a 10 s deadline assert.
   No production logic changed anywhere.
