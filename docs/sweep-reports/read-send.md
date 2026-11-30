# Deep read: `crates/victory-gpu/src/host/send.rs` (THEIRS .05)

Trees compared:
- THEIRS .05: `victory-source-2905\VIctory-NVIDIA-2026.11.29.05`
- Pristine .02: `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02`

**Fact-check on the brief:** `send.rs` is **NOT new in .05**. The module exists in
pristine .02 (28,097 B vs 29,533 B in .05). Line diff vs .02 = 45 lines, and
**all of it** is one perf heuristic (the parallel-copy threshold in `take()`) plus
unit tests. `host.rs` between the two trees differs by **6 lines** (only
`timing()` → `self::timing()` qualification). The submission flow is byte-for-byte
the same in .02 and .05. Everything below is therefore valid for both trees;
the .05-only delta is called out explicitly in §3.

---

## 1. What send.rs does, precisely

Module doc, one line: "What goes up to copies in the card's memory goes up **as it
was when its submission was prepared**" (`VICTORY_SEND_OWN`, on by default).

It solves the copy-source ownership problem of the "copies in the card's memory"
(shadow/carded buffers) refresh path. Before, each submission's upload copies
(`CopyBufferRegion`) read directly from each shadow's **shared CPU-side mapping**
while the card executes them *later*. Since preparation of later submissions
continues meanwhile ("two frames of them with `VICTORY_RELAY`"), those later
preparations refresh the same CPU-side bytes, and the earlier in-flight
submission's copy picks up the **later** submission's values.

send.rs snapshots ("takes") every submission's dirty bytes into a
**submission-owned buffer** at prepare time; the card then copies from that
immutable snapshot. Pieces:

| Piece | What |
|---|---|
| `own()` | Master switch, `VICTORY_SEND_OWN` (default **on**; `0` = old behavior). |
| `take(host, dirty) -> Own` (pub(super)) | Called at **prepare time** (`Host::card_take`, host.rs:7014, under the submission lock). Walks each shadow's `DirtyRanges`: short runs (≤256 B, 4-aligned — `SHORT`/`short()`) are packed as `(offset, value)` u32 pairs; longer runs as raw bytes, 16-aligned. CPU-memcpys them into a pooled `Memory` (`SPARE`; `memory()`, `give_back()`, `trim()` under memory pressure — issue #1520, L0 vs 8 GiB WDDM budget). Returns `None` if nothing to send. |
| `Own::record()` (unsafe) | Recorded into the submission's refresh list (`card_record`, host.rs:7086): `CopyBufferRegion` per long run **from the snapshot**, then one compute dispatch per copy for its packed pairs — the embedded `SCATTER` cs_5_1 shader (`card.Store(p.x, p.y)`), chunked at `64 * MAX_THREAD_GROUPS`. Barriers: COPY_DEST → UNORDERED_ACCESS → NON_PIXEL_SHADER_RESOURCE for hashed copies (`card_has_before`). |
| `Own::source() / copied() / memory()` | `source()` hands the buffer to `upq` (copy-queue upload slot, optional); `copied()` joins the beside-copy threads **before** the list goes to the queue (host.rs:7200); `memory()` stores the `Memory` in `CardPlan.sends` (host.rs:7220). |
| `give_back(memory)` (pub(super)) | Called from `Host::card_done` (host.rs:7520) — **only once the submission has actually run** — back into `SPARE`. |
| `words_under()` / `goes_as_words()` (pub(crate)) | Used by `shadow.rs` (`merge_under_writes`, the "title bytes under flights' writes" path, shadow.rs:6198-6201): changed bytes under flight writes are merged **by whole words** (`VICTORY_UNDER_WORDS=0` reverts to byte runs), so they ride the same pair/scatter path instead of one copy command per byte-run. |
| `on_card()` (`VICTORY_SEND_BAR`) | Put `Memory` in card-local memory filled over the bus: card-side copies 5.4 ms → 0.4 ms but CPU fill 3 → 8-9 ms; default on only when shared budget is small (`residency::shared_is_small`). |
| `writeback()` (`VICTORY_SEND_WB`) | L0 write-back vs write-combined for `Memory` (default WC; large WB buffers evict L3). |
| `beside()` (`VICTORY_SEND_BESIDE`) | Long-run memcpys on kept threads while the list records; joined before execute. |
| `away()` (`VICTORY_SEND_PASS_AWAY/_ASIDE`) | Make the scatter PSO on a background thread: its first `CreateComputePipelineState` can block >30 s in the driver shader cache while the title's present waits on the submitting thread (watchdog kill). |
| `STATS[4]` | bytes copied / runs / pair words / µs of taking (frame-rate line). |

## 2. Bug class / perf problems addressed

**(a) Correctness — cross-submission read-after-write race on the shared staging.**
"the earlier submission's shaders then read a later one's bytes … 'a value to a
buffer, a draw that reads it' in one submission and the same with another value
in the next is ordinary, and both draws read the second value." The race is
**created by frames-in-flight** (overlapping prepare of "two frames of
submissions"); with strict per-submission waits it was latent.
**Confidence: HIGH** (module doc states it; the `own.is_none()` fallback in
`card_record` shows the pre-send.rs design).

**(b) Perf — copy-command explosion.** Byte-granular dirty runs (e.g. 3 of a
float's 4 bytes) made >4,096 `CopyBufferRegion` commands per submission, which
"stood until the flights had landed: 4 to 14 ms of a steady frame … for some
20 KB". Word-pairs + one scatter dispatch per copy removes them from the copy
command stream entirely (`words_under`). **Confidence: HIGH.**

**(c) The .05-only delta: CPU-side fill parallelism threshold.** .05 replaces
.02's `let parallelize_copies = !beside && !moves.is_empty() && (!work.is_empty()
|| total_run_bytes >= PARALLEL_COPY_MIN_BYTES)` with `parallel_copy_work(...)`:
now also parallelizes when there is scatter work at all, or ≥64 runs and
>128 KiB+1 bytes; adds `PARALLEL_COPY_MIN_RUNS`/`PARALLEL_COPY_SMALL_BYTES`
constants and 2 unit tests (threshold + `pack_copy_tasks` invariants). Pure
heuristic of `take()`'s memcpy/scatter fan-out onto `crate::land::each_under`
workers. **Confidence: HIGH** (direct diff; nothing else changed).

## 3. How the submission flow uses it (.05 = .02; what "before" was)

Flow in **both** trees (`Host::submit`, host.rs:8750):

1. `submit` → `card_take` (:7014): `let own = if send::own() { send::take(self, &dirty) } else { None }`
   — the snapshot is taken at **prepare time**, "the bytes as they are now,
   whatever later submissions put there". With `split_send`
   (`VICTORY_SUBMIT_SPLIT`) this runs on the line's thread and travels in
   `CardTake` → `Handoff.take` to the sender thread.
2. `card_record` (:7029): `own.record(...)` into the refresh list (:7086);
   optionally `upq::send` puts the snapshot through the copy queue first
   (:7077-7085). `own.copied()` before `ExecuteCommandLists` (:7200).
   The list's sends + the compare go to the queue; the snapshot lives in
   `CardPlan.sends` (:7220).
3. After the submission has **run** (fence reached / flight landed):
   `Host::card_done` (:7512) → `send::give_back(memory)` (:7520), also
   `upq::give_back(slot)`.

"Before" = the still-present `own.is_none()` fallback (`VICTORY_SEND_OWN=0`,
card_record :7093-7118): each dirty range copied straight from the shadow's
shared CPU-side staging (`shadow.card_sides()`), or `snapshot_private_ranges`
per-range private uploads as fallback, per-buffer barriers, `rehash_runs()`
as the only join. No per-submission ownership: safe **only** if the CPU side is
not refreshed again before the card consumed the copy — i.e. only behind the
per-submission wait or equivalent serialization.

Non-late submit tail (the "before" behavior of the wait): each group is
ExecuteCommandLists → Signal → `SetEventOnCompletion` → **`WaitForSingleObject`
(host.rs:9259)** — the per-submission GPU wait ("WAITS FOR GPU", the ~70 ms),
then copy-back, bottom-of-pipe writes, `card_done`.

With `late`/`relay` on (`VICTORY_LATE_WAIT`, `VICTORY_RELAY`): `execute_late`
(:8322) → `send_late` → `submit(late: true, publish: split_send())` which
**does not wait**: Signal only (:9185-9201), submission joins `LINE` as a
`Flight` (:8372), waits happen only at observability points via `settle`
(:8556) — one `SetEventOnCompletion`+`Wait` for **all** flights in the air
(:8598-8613) — or not at all on the submitting thread with `relay()`
(`settle` becomes `relay_wait` until the line is empty; the relay worker
(`relay_land`, :7932) lands flights in `LINE` order and does the copy-backs).

## 4. FIF overlap/conflict (CRITICAL)

**send.rs is a prerequisite of frames-in-flight, not a competitor. It helps.**

- The bug it fixes only exists once submissions overlap in flight. Strict
  per-submission waits (host.rs:9259) masked it. Enable relay/FIF without
  submission-owned sends (`VICTORY_SEND_OWN=0`) → silent data corruption
  ("both draws read the second value"). This is the #1 hazard for the port.
- **It does not itself make the per-submission wait conditional.** The
  conditionality lives in the `late`/`relay` machinery (§3): that is what turns
  the per-submission `WaitForSingleObject` loop into batched settle waits (or
  none on the submitting thread). send.rs is what makes that overlap *legal*,
  and additionally removes the hidden serialization the old design implied
  (the card must consume the refresh before the CPU side is touched again).
- Hard dependency chain: `split_send()` (:4504) requires
  `VICTORY_SUBMIT_SPLIT` **and** `relay_exact()` **and** `relay_copy()` **and**
  `send::own()` **and** a real copy queue (`relay_copying()`). The
  prepare-while-send split — the piece that overlaps *CPU* work across
  submissions — is gated on send.rs being on.
- **Lifetime contract the FIF port MUST preserve:** `Memory`/`Own` (and
  `upq::Slot`) go back to their pools only in `card_done`, i.e. after the GPU
  actually ran the submission (flight landed), never at publish/send/signal
  time. Moving `card_done` earlier reintroduces the exact race send.rs fixes
  (a recycled `Memory` is overwritten while still a copy source in the air).
- **Word-granularity invariant:** `words_under()` assumes a word is "the
  title's or the shaders', not shared"; `shadow::exact_back`'s landing rests on
  the same. If the FIF port touches `merge_under_writes`/landing, keep this.
- **`send_copied`** (host.rs:11522 → shadow.rs:1174): title CPU buffer copies
  (`Step::Copy`) force the whole range up with the next send, minus ranges
  flights may write (those wait via `stale_under_flights`/`settle_stale` or run
  on the card via `card_steps`). Coordination point between send.rs and the
  late/relay machinery.
- **PSO-creation trap** (`away()`): first scatter-PSO creation can block >30 s
  on an empty driver shader cache while present waits on the submitting thread
  → watchdog. `VICTORY_SEND_PASS_AWAY` moves it off-thread. If the FIF port
  moves sending off the submitting thread anyway, this trap changes shape.
- **Memory-pool vs FIF window:** up to N in-flight `Memory`s simultaneously;
  `kept()` bounds 64–768 MiB by `on_card()`/small-host; `trim()` (sweep,
  host.rs:783) may run while flights are in the air (`late_free_present` sweep
  ahead) — `SPARE` is safe there (unreferenced), but sizing should assume the
  in-flight count.
- **CPU cost moves, it doesn't vanish:** `take()`'s fill is prepare-thread CPU
  time (`STATS[3]`; 8-9 ms/frame in BAR mode). The .05 parallelization exists
  to shave exactly this. When measuring the 70 ms "WAITS FOR GPU", expect some
  of the old wait-path time to show up as `take()` CPU time instead.

## 5. VERDICT: **ADOPT** (the .05 file), as a required companion of the FIF port

- The .05 delta over .02 is small, self-contained, tested (threshold heuristic
  for parallel fill). No behavioral risk beyond scheduling of memcpys.
- Skim list for portability when grafting onto an older base: `take()` needs
  `crate::land::each_under`, `crate::shadow::{Beside, copy_beside, DirtyRanges,
  Shadow::card_data}`, `host::upload_buffer_maybe_wb`, `host::mapped_card_buffer`,
  `crate::barstat::rb`, `crate::residency::{small_host_ram, shared_is_small,
  critical_commit}`, `crate::switch::on`, `compile()`, `transition()`,
  `upq` interplay. If our base lacks `land::each_under` or `shadow::Beside`,
  port those or fall back to .02's simpler `take()` body (identical semantics).
- **Adapt** only if the FIF port is being landed *without* the relay
  (`VICTORY_RELAY`/`late`): then send.rs is still correct (it just snapshots)
  and its perf win (words_under) still applies; but its raison d'être is the
  relay, so land them together.

### What the frames-in-flight agent must know (checklist)

1. `send.rs` does NOT shorten the 70 ms wait; `late`/`relay` do (batched
   `settle` or relay-worker landing). send.rs makes that overlap **correct**.
2. Never enable relay/FIF with `VICTORY_SEND_OWN=0` — cross-submission data
   corruption.
3. Keep `give_back`/`upq::give_back` strictly **after** the flight lands
   (`card_done`), never at send/signal time.
4. Keep the word-ownership invariant if touching `merge_under_writes` /
   `exact_back` / `words_under`.
5. `split_send` gate: `SUBMIT_SPLIT` ∧ `relay_exact` ∧ `relay_copy` ∧
   `send::own()` ∧ real copy queue. A missing copy queue silently disables the
   split (fetches fall back to the drawing queue).
6. The per-submission wait (host.rs:9259) only runs in `!late` mode; the batched
   wait is host.rs:8598-8613 (`settle`), and `wait_sent` (:4584) preserves
   queue order for non-published submissions when `split_send` toggles.
7. Ordering inside a submission is preserved by design: the snapshot send list
   runs *before* the submission's lists (`own.list()` prepended at :8892), the
   compare after them (same submission) — do not reorder these when porting.
