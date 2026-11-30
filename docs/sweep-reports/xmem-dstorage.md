# xmem.rs + dstorage.rs — bug hunt & perf hunt (tree VIctory-NVIDIA-2026.11.29.02)

Owned and edited exclusively: `crates\victory-hle\src\modules\xmem.rs`,
`crates\victory-hle\src\modules\dstorage.rs`. Date: 2026-11-29.

Final state: `cargo check -p victory-hle --all-targets` clean (no warnings in
either file). `cargo test -p victory-hle`: **431 passed, 0 failed, 5 ignored**
(428 lib + 1 + 2 in the other targets; stable over 4 consecutive full runs).
`cargo test -p victory-formats`: **84 passed, 0 failed, 7 ignored**.

---

## 1. Fixed bugs

### 1.1 `XMemGetWorkingSetStatistics` told the title "27 GB used of 13.5 GB" — HIGH
`title_memory()` reported `PROCESS_MEMORY_COUNTERS.PagefileUsage` (the whole
process commit: layer, GPU driver, card-shared memory) as the title's "used".
A title that budgets its streaming from `title_used`/`title_limit` believes it
is far over its budget and throttles. Now `used` is the title's own memory,
tracked in `TITLE_USED` / `TITLE_BLOCKS`:

- `XMemAllocDefault` heap blocks (alloc/free symmetric),
- `XMemVirtualAlloc` **commit** asks (`MEM_COMMIT`, e.g. kind 0x203000) — a
  reserve-only ask (the title's 24 GiB class) counts **0**, which is the
  distinction the suspect list called for,
- physical pages, live (`XMemAllocatePhysicalPages` +, `XMemFreePhysicalPages` −),
- frees subtract (`VirtualFree` hook: `MEM_RELEASE` whole, `MEM_DECOMMIT` in
  part).

Falls back to process commit only before the title has any memory (so the
figure is never 0). `GlobalMemoryStatusEx` now agrees with it ("available" is
the title's real budget headroom, as on the console). Confidence: high.

### 1.2 Range-math overflow hardening — MEDIUM
`map_pages` (`n * PAGE`), `alias_as` (`to/from + len`) and `unmap`
(`base + len`) wrapped on oversized ranges, and `unmap`'s
`views.range(base + 1..end)` **panics** on a backwards range — an abort across
an `extern "system"` boundary. All checked now (nothing is changed on a
range past the address space). Confidence: high (the panic path was reachable
from `map_alias`, which takes u64s from GPU-side command buffers).

### 1.3 `map_aliases_by_page` pre-check held the *global* remapping — HIGH
The "every source is looked at before the first destination is changed" check
took `victory_gpu::title_memory_remapping()` — `MAPPING.write()` + a write on
the **whole address space** in the ranged lock — so every batched
page-mapping copy blocked every in-place read of title memory (the ranged
lock exists to avoid exactly that: up to 550 ms/frame class of reader waits).
Now it takes a ranged guard over the copy's own pages
(`remapping_and_views`, same as `alias_as` does for one copy).

This was also the interference source behind the **pre-existing flake** of
`a_read_by_range_waits_only_for_a_remapping_that_meets_it` ("a read apart from
the remapping had to wait"): the copy tests' global write met the reader's
range whenever they ran in parallel. Verified the flake fails **without any
of my changes** (ran the module minus my tests); stable over 4 full runs now.

## 2. Fixed perf

### 2.1 "Freed physical pages never decommit" (the 34 GiB commit peak class) — HIGH
The suspect was right about the class, wrong (understandably) about the
mechanism. Probed on this host:

| call on a section view | result |
|---|---|
| `VirtualAlloc(MEM_COMMIT)` (any view) | works (commit is section-wide) |
| `VirtualFree(MEM_DECOMMIT)` (window view, second view, same view that committed) | **ERROR_INVALID_PARAMETER (87), always** |
| `VirtualAlloc(MEM_RESET)` | returns success but is a **no-op** (bytes survive) |

So Windows gives a section page's commit back **only with its section** —
per-page decommit is impossible. "Section lives until its last page" was the
symptom: every allocate/free cycle of a pool accumulated commit for ever.

Fix (`Pages::spare`, `spare_run`, `zeroes`, `Section::fresh_again`): freed
pages that **no address shows** are spared and **given out again** by the
next allocation, zeroed first (as fresh pages read) and marked fresh (so
`arrange` may still move them). Commit now follows the high-water mark of
live pages instead of the cumulative total. The spare is capped
(`VICTORY_XMEM_SPARE_MB`, 512 MiB default, `0` disables reuse entirely), so
full frees still return everything with their sections. Reuse takes `n` pages
that follow one another in one section (`spare_run`), keeping the invariant
"an allocation's pages are one stretch of one section" that `runs()`,
`arrange` and the GPU heap import rely on.

Semantics preserved: a page freed while a view **still shows** it keeps its
bytes and commit ("pages still mapped stay readable through their views until
unmapped") — it is not spared. The in-flight race (a number freed while a
mapping call still names it) is closed by taking `PHYSICAL` across the
spare decision, exactly as placements do.

Residual: freed-but-shown pages keep commit until their section dies
(documented semantic wins; fixing it needs operation-scoped tracking).

### 2.2 Staging head-of-line blocked the whole worker pool — HIGH
`Lanes::start` served only the head of the single most-deserving queue; a
head too big for the remaining staging budget idled **all** workers, whatever
the other queues held. Now the candidate heads are tried in the exact old
order (class clock, lane clock, sequence — first pick unchanged when it fits)
and the next head that fits goes instead. FIFO per queue is preserved (a
queue's oversized head still holds up only its own queue), and the
"alone, it runs anyway" behaviour is unchanged. New test
`an_oversized_head_holds_up_its_queue_not_the_pool`; the existing
`staging_bounds_compressed_bytes_in_flight` still asserts same-queue
ordering. Confidence: high.

### 2.3 20-24 workers at priority −1 landing on E-cores — HIGH (verified)
Mechanism confirmed: `cores::split()` requires **one** core class, so on a
hybrid P/E CPU `place_process` never places, `keep_off_the_frames_cores` is a
no-op, and `off_the_frames_cores()` returns *all* logical processors (hence
20-24 workers). The below-normal workers are then free to sit on E-cores —
for the scalar BCPack decode, the #1 streaming bottleneck. Fixed in dstorage:
each worker asks for the fastest core class when the process has no default
CPU sets (`keep_on_the_fast_cores`, `VICTORY_DSTORAGE_FAST_CORES=0` opts
out). Where the process *is* placed (V-Cache halves), nothing changes.
The structural fix belongs in `victory-gpu/cores.rs`
(`keep_off_the_frames_cores` should fall back to the fast class on hybrid);
flagged for whoever owns that file.

### 2.4 #1520 small-host coherence (staging floor, spare budget) — MEDIUM
The staging floor and the workers' spare-buffer budget were 256 MiB on every
host. On a < 24 GiB host they are now 64 MiB (mirroring
`residency::small_host_ram`'s line, which `victory-gpu` keeps to itself;
unreadable RAM is not small). Both switches (`VICTORY_DSTORAGE_STAGING_MB`,
`VICTORY_DSTORAGE_BUFFER_BUDGET`) decide as before when set. The rest of
#1520's surfaces are `victory-gpu`'s; nothing else in these two files sizes
from host RAM.

## 3. Suspects verified and cleared

- **Placeholder/alias (`MapViewOfFile3`) correctness**: `show_as`'s
  split-then-replace, `one_placeholder`'s coalescing and the hole bookkeeping
  are sound under `PHYSICAL`; cut/shift/overlap/failure cases are covered by
  the tests and pass. No change needed.
- **Thread-local scratch (multi-MB Vec churn)**: present in .29.02 —
  `Scratch`/`SPARE` (3 buffers/worker, `VICTORY_DSTORAGE_BUFFER_BUDGET`
  256 MiB shared, larger reads allocate and keep nothing), and `inflate`'s
  thread-local `zlib_rs::Inflate`. The hot path allocates nothing per request
  any more. Audited the accounting (`KEPT`/`scratch_keep`/`Spares::drop`):
  balanced. No change.
- **Lost/duplicated decompression**: audited `execute` → `into_destination` →
  `into_pages`: `fill` closures are deterministic and idempotent on the
  "page list changed during the write" re-runs (up to 3), raw short reads and
  short/empty zlib streams behave, retries re-write the same bytes. No loss
  or duplication found in these two files. (Separately: `victory-formats`'s
  BC7 decoder failed 3 of its own `oracle_parity_*` tests when this session
  started — not bit-exact against its reference decoder. It is outside my
  files and a concurrent editor fixed it mid-session; the final run is green.
  Kept here as a receipt of what was seen: `bcpack::tests::oracle_parity_*`,
  BC7 only, deterministic mismatches.)
- **BCPack rANS scalar decode (15-60 MB/s/core)**: lives in
  `victory-formats/src/bcpack.rs` (not mine). The rANS lanes are interleaved
  (a fixed schedule feeds the next input byte to a lane) and no lane-parallel
  decode API is exposed, so `dstorage.rs` cannot parallelise inside a
  request — only across requests (the worker pool) or across the
  zlib→BCPack stages. Any lane-level parallelism or SIMD needs a
  `bcpack.rs` change. Not actionable from my two files.
- **Staging/worker deadlock**: audited. No lost wakeups (`starved` is set
  before the waiter releases the mutex into `wait`, and finishes notify),
  `close_lane`/`queue` waits are all paired with `finished` notifies, and
  staging waits always end when a running request finishes. The only
  unbounded-looking path (`set_staging_buffer_size` raising the budget
  without notifying) resolves on the next finish. No deadlock found.

## 4. Small notes

- `Lane::class` clamps real-time (2) to high (1) — matches the tests'
  comment ("real-time: as high"); left as is.
- `XMemFreePhysicalPages` now takes `PHYSICAL` (it did not) for the
  spare decision; it drops `PAGES` first, so the documented lock order
  (PHYSICAL before PAGES/SHOWN) holds.
- New tests in xmem: `freed_pages_are_given_out_again`,
  `a_spared_run_is_one_stretch_of_one_section`,
  `a_freed_page_a_view_still_shows_keeps_its_bytes`,
  `the_working_set_counts_the_title_s_own_memory`. New test in dstorage:
  `an_oversized_head_holds_up_its_queue_not_the_pool`.
- Suggested follow-ups outside my files: (a) `cores.rs` fast-class fallback
  on hybrid; (b) lane-parallel/SIMD BCPack in `victory-formats`; (c) an
  operation-scoped "freed but still shown" tracker to release the last tail
  of section commit.

## 5. Test receipts

- `cargo check -p victory-hle --all-targets`: clean.
- `cargo test -p victory-hle` (×4 consecutive): 428 + 1 + 2 passed,
  0 failed, 5 ignored each run.
- `cargo test -p victory-hle -p victory-formats` (final): victory-formats
  84 passed / 0 failed / 7 ignored; victory-hle 428 + 1 + 2 passed /
  0 failed / 5 ignored.
