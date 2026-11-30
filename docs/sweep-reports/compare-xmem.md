# xmem.rs — PRISTINE .02 vs OURS .02 vs THEIRS .05

File: `crates\victory-hle\src\modules\xmem.rs`
Trees:

- PRISTINE .02 — `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02` (5,576 lines)
- OURS — `Desktop\VIctory-NVIDIA-2026.11.29.02` (5,936 lines) — 39 hunks, +411 / −51
- THEIRS .05 — `victory-source-2905\VIctory-NVIDIA-2026.11.29.05` (5,694 lines) — 2 hunks, +119 / −1

Read completely: pristine→ours and pristine→theirs (LCS diffs, every hunk inspected in context).

---

## 1. THEIR changes inventory (pristine → theirs)

### T1 — `TITLE_SPARE`: address-space spare for the title window (insert after pristine L150, +99 lines)
`TITLE_SPARE: Mutex<usize>`, `reserve_title_spare()`, `release_title_spare() -> bool`,
`largest_free_gap(lowest, highest) -> (usize, usize)`, `refuse_for_test(size) -> bool`.

What it does: at startup (`apps\victory\src\main.rs:603` calls `reserve_title_spare()` — cross-file
dependency!) reserves `VICTORY_TITLE_SPARE_MB` MiB (default 8,192; 0 = off) of *address space only*
(`MEM_RESERVE | MEM_TOP_DOWN` via `VirtualAlloc2` with `MEM_ADDRESS_REQUIREMENTS` pinned to
`address_range(0)` = [4 GiB, 2^37)) — the same window the title's big heaps land in. When a
constrained `XMemVirtualAlloc` is refused, the spare is released and the allocation retried once.

Motivation (their comment): on some PCs the window is full by the time the title asks its 6.5 GB heap
(`XMemVirtualAlloc refused size=6538919936 ... os error 8`, crash at +0x1e6c284); later reservations
crowd ours out.

- Kind: **bugfix** (crash / allocation refusal), plus diagnostics and a test hook.
- Bug class: resource exhaustion — address-space fragmentation of the title's allocation window
  (distinct from commit exhaustion).
- Confidence: **high** that it fixes the observed refusal (retry succeeds against the freed 8 GiB
  gap); **medium** that address space is the true root cause (os error 8 = ERROR_NOT_ENOUGH_MEMORY
  is raised for both address-space and commit failure — but with 24 GiB of outstanding reservations
  in a 124 GiB window and a 6.1 GiB contiguous ask, address space is the plausible reading).

Correctness details checked:
- `std::io::Error::last_os_error()` is captured *before* `largest_free_gap` (which issues
  `VirtualQueryEx`) — correct ordering.
- Retry runs only when `release_title_spare()` actually freed something; `watch_placement` retry
  logic after it still works.
- `release_title_spare` zeroes `TITLE_SPARE` even when `VirtualFree` fails (the spare is lost, but
  never double-freed). Minor.
- **Residual risk:** the spare is one-shot and is spent on the *first* refused constrained
  allocation of any size — a small ask could burn the 8 GiB rescue before the 6.5 GB heap needs it.
  Medium-confidence residual.
- `refuse_for_test` (`VICTORY_TEST_REFUSE_MB`) is referenced **only** from xmem.rs in the .05 tree —
  no in-tree test consumes it; dead test hook unless an external harness sets the env var.

### T2 — `XMemVirtualAlloc` failure path (pristine L252 → their L351–370)
`let mut at = allocate(kind);` becomes: test-forced refusal hook, then on a constrained failure →
capture error, `largest_free_gap` walk, `release_title_spare()`, one retry, and a `tracing::warn!`
carrying `size, kind, flags, error, largest_free_mb, free_runs, spare_given_back, at`
("XMemVirtualAlloc: no room at first in the title's window").

- Kind: **bugfix** (the retry is the actual rescue) + **diagnostics** (the gap/runs fields tell why
  a reservation was refused — we have no equivalent).
- Bug class: missing failure recovery / missing observability.
- Confidence: **high** (behavioral, self-contained).

**That is the whole of their xmem.rs delta (120 lines).** No stats changes, no commit-growth
changes, no overflow guards, no tests.

---

## 2. OURS (pristine → ours)

### // BUGFIX
- **B1 — Working-set stats = the title's own memory** (L3560–3612 + hooks, ~90 lines):
  `TITLE_USED: AtomicUsize`, `TITLE_BLOCKS: Mutex<BTreeMap<usize, usize>>` (committed
  `XMemVirtualAlloc` blocks by address — frees name no size), `title_gained` / `title_let_go` /
  `title_block` (counts only `MEM_COMMIT`; a 24 GiB reservation is not used memory) /
  `title_block_gone` (handles `MEM_RELEASE` and partial `MEM_DECOMMIT`, import added).
  Hooks: `XMemVirtualAlloc` end (L330–334), `XMemAllocDefault` (gained `layout.size()`),
  `XMemFreeDefault` (let-go `header.layout.size()`), `XMemAllocatePhysicalPages` /
  `XMemFreePhysicalPages` (`n * PAGE`), `title_virtual_free` (the `VirtualFree` HLE export).
  `title_memory()` now returns `TITLE_USED` when non-zero, else the process's `PagefileUsage`
  (which is "never 0"); `GlobalMemoryStatusEx` and `XMemGetWorkingSetStatistics` comments updated —
  "available" is now what the budget has left instead of nothing in a long run.
  Fixes **"27 GB of 13.5 GB"** (run 60: process commit included the layer and the driver's memory;
  the title throttled its streaming believing it was 2× over budget).
  - Bug class: wrong statistics → upstream budget livelock.
  - Confidence: **high**. Residuals (all minor): `MEM_DECOMMIT` of a sub-range that does not start
    at the block's base is not decremented (map keyed by start address); re-commit of an already
    counted address double-counts; `title_block_gone` runs before `VirtualFree`'s result is known
    (drift if the free fails); commits made through raw `VirtualAlloc` (not `XMemVirtualAlloc`) are
    out of scope by design. Accounting is approximate but monotone-consistent on the common paths
    (virtual blocks, heap blocks, watched reservations and physical pages each have exactly one
    gained and one let-go site — verified).
- **B2 — Integer-overflow guards** (~12 lines): `map_pages` computes `span = n.checked_mul(PAGE)`
  and uses it consistently (pristine used wrapping `n * PAGE` twice); `alias_as` guards
  `to/from.checked_add(len)` → `false`; `unmap` guards `base.checked_add(len)` → early return
  ("the range of views below runs backwards, which panics").
  - Bug class: integer overflow → release-build wrap (wrong remap length) or debug panic, on
    title-controlled sizes. Confidence: **high**.

### // PERF
- **P1 — Spare-page pool (the "34 GiB class" commit growth)** (~150 lines incl. docs):
  `Pages::spare: Vec<Slice>`, `spare_cap_pages()` (`VICTORY_XMEM_SPARE_MB`, default 512 MiB,
  0 = off), `spare_run()` (n pages that follow one another in one section, lowest first — an
  allocation's pages stay "one stretch of one section" as `runs`/`arrange` expect),
  `zeroes()` (page reads as zeros again before reuse), `Section::fresh_again()` (commit bit cleared
  so `arrange`'s `fresh` predicate still holds for a reused page — verified consistent),
  `Shown::shows()` (page no view shows). `XMemAllocatePhysicalPages` reworked: page numbers taken
  first, then a spared run (zeroed; unzeroable → returned to the pool and fresh pages made), else a
  fresh section for the remainder. `XMemFreePhysicalPages` spares freed pages nothing shows,
  under `PHYSICAL` + `SHOWN.read()` so no view of a spared page can appear in between; freed-but-
  still-shown pages keep their bytes and commit ("pages still mapped stay readable through their
  views until unmapped").
  Root cause fixed: a section page's commit returns to the host only with its section (views refuse
  `MEM_DECOMMIT`, `MEM_RESET` is a no-op there), so a pool that freed and re-took pages grew its
  commit for ever.
  - Bug class: unbounded host-commit growth (resource leak).
  - Confidence: **high** on mechanism. Verified: lock order PHYSICAL → SHOWN → PAGES matches every
    other site (`pages_shown`/`shown_at` scope-drop PAGES before SHOWN; `arrange` holds PAGES only);
    `spare_run`'s pick/retain logic is correct (covered by test). Residuals: page numbers taken
    before a `Section::new` failure are not returned (they leak until the 21-bit reuse phase kicks
    in — benign); kept spare pins up to 512 MB commit by design (documented).
- **P2 — `map_aliases_by_page`: ranged remap lock** (~10 lines): the source pre-check now holds
  `remapping_and_views(&wanted)` over just the pages the copy reads and changes instead of the
  whole of title memory (same shape `alias_as` already uses; falls back to the whole-memory lock
  when `title_memory_by_range()` is off). Per-group re-checks cover races between check and copy.
  - Bug class: lock contention / scalability. Confidence: **medium-high** (narrowing a lock scope
    is behavior-preserving here only because every remap takes `PHYSICAL`, which is still held).
- **P3 — Tests** (+~120 lines): `freed_pages_are_given_out_again` (with zeroing assertion),
  `a_spared_run_is_one_stretch_of_one_section`, `a_freed_page_a_view_still_shows_keeps_its_bytes`
  (views keep bytes and commit), `the_working_set_counts_the_title_s_own_memory` (reservation is
  not used memory; commit ask counts; free takes it back). Plus a cosmetic rename `base`→`window`
  in `file_backed_retained_window_accepts_directstorage_writes` — **nit: line 4410 collapsed two
  statements onto one line** (`};        let mut alias = ...`); rustfmt will fix.

---

## 3. Overlaps — same bug both sides?

**No same-bug overlap. No hunk-level overlap.** The two deltas are complementary halves of the same
memory campaign:

| Problem | THEIRS | OURS |
|---|---|---|
| Working-set stats "27 GB of 13.5 GB" (run 60) | **not touched** | **fixed** (TITLE_USED model) — ours is the only fix; theirs still reports process commit |
| Commit growth "34 GiB class" (section churn) | **not touched** | **fixed** (spare page pool) — ours is the only fix |
| 6.5 GB heap refusal `os error 8`, crash +0x1e6c284 | **fixed** (TITLE_SPARE rescue) | **not touched** (our pool reduces commit pressure but creates no address space in the window) |

Nearest thing to overlap: both add env-tunable memory knobs — `VICTORY_TITLE_SPARE_MB` (theirs,
address space) vs `VICTORY_XMEM_SPARE_MB` (ours, kept commit). Distinct mechanisms, both worth
keeping; the names are confusingly similar and should be distinguished in docs on merge.
Where both touch behavior (allocation success and what is counted), they are consistent: theirs'
retry runs before ours' `title_block`, which counts only the *final* non-null address.

---

## 4. Same-function conflicts — per-hunk merge recommendation

Only **one function is touched by both sides: `XMemVirtualAlloc`**. The hunks do not overlap textually.

| Hunk | Pristine L | Side | Merge recommendation |
|---|---|---|---|
| Insert `TITLE_SPARE` + helpers (after `address_range`, before `XMemVirtualAlloc`) | 150 | THEIRS | **Take theirs.** Adds no imports (uses already-imported `VirtualAlloc2`, `VirtualFree`, `VirtualQueryEx`, `MEMORY_BASIC_INFORMATION`, `MEM_ADDRESS_REQUIREMENTS`, `MEM_EXTENDED_PARAMETER`). Note the `MEM_TOP_DOWN` local const is defined inside `reserve_title_spare` — keep as-is. |
| `let mut at = allocate(kind);` → refusal-test hook + gap walk + `release_title_spare()` + retry + warn | 252 | THEIRS | **Take theirs** verbatim. |
| (follows immediately) `if at.is_null() && watch_placement { … }` retry | 253–264 | pristine | Keep — still the fallback for placements when the spare is gone; theirs' retry slot in before it is correct. |
| `title_block(at as usize, size, kind)` before `note_protection` | 330 | OURS | **Take ours.** Independent of theirs' hunk; counts the post-retry address only on success. When both are present, a rescued allocation is correctly counted. |

Everything else is single-sided: B1 touches `XMemAllocDefault` / `XMemFreeDefault` / `Section` /
`Pages` / `XMemAllocatePhysicalPages` / `XMemFreePhysicalPages` / `title_memory` /
`XMemGetWorkingSetStatistics` / `title_virtual_free`; B2 touches `map_pages` / `alias_as` / `unmap`;
P2 touches `map_aliases_by_page`; T1/T2 are top-level + `XMemVirtualAlloc` only. No other conflicts.

Cross-file requirement for a merge: `apps\victory\src\main.rs` must call
`victory_hle::modules::xmem::reserve_title_spare();` (their main.rs:603) or T1 does nothing.

---

## 5. THEIR WINS — bugs they fixed that we missed

1. **The 6.5 GB heap refusal / crash at +0x1e6c284** (`XMemVirtualAlloc refused size=6538919936
   os error 8`). Address-space exhaustion in the [4 GiB, 2^37) title window; we have no fix of any
   kind for it. Our spare-page pool helps *commit*, not address space. **Real gap in ours.**
2. **`largest_free_gap` diagnostics** (`largest_free_mb`, `free_runs` on every refused constrained
   reservation) — turns the next refusal from a bare error code into a root-cause report. We log
   nothing about the state of the window.
3. **`VICTORY_TEST_REFUSE_MB` refusal-injection hook** — lets a test reproduce the failure path
   deterministically (unused in their tree, but cheap and useful if we wire a test to it).

---

## 6. VERDICT

**OURS is the better xmem.rs overall** — it fixes three distinct bugs (wrong working-set statistics
with real gameplay impact, unbounded commit growth, size-overflow panics), adds a coherent memory
accounting model, and ships four focused tests. THEIRS fixes exactly one bug class we don't touch at
all (address-space exhaustion in the title window, i.e. the 6.5 GB heap crash) and adds failure
diagnostics we lack. Neither supersedes the other: the merged file must be **ours as the base plus
theirs' TITLE_SPARE machinery**, because the crash theirs fixes is a hard failure while everything
ours fixes is wrong-figures/leak/panic — and theirs' figures are still wrong.

What a merged file keeps:

1. **Everything of ours** (B1 stats model + tests, B2 overflow guards, P1 spare-page pool,
   P2 ranged alias lock) — including our `title_block` hook in `XMemVirtualAlloc`.
2. **Theirs' T1 block** inserted after `address_range` (`TITLE_SPARE`, `reserve_title_spare`,
   `release_title_spare`, `largest_free_gap`, `refuse_for_test`).
3. **Theirs' T2** replacement of `let mut at = allocate(kind);` in `XMemVirtualAlloc` — placed
   before the pristine `watch_placement` retry; both retries compose cleanly.
4. **`apps\victory\src\main.rs`**: add the `reserve_title_spare()` call (without it T1 is dead code).
5. Housekeeping on merge: fix the two-statement line at ours:4410 (rustfmt); consider renaming
   `VICTORY_TITLE_SPARE_MB` vs `VICTORY_XMEM_SPARE_MB` for clarity, or cross-reference them in the
   docs; either wire a test to `VICTORY_TEST_REFUSE_MB` or note it as harness-only. Optional
   hardening (ours' known residual): make `release_title_spare` retry *any* refused constrained
   allocation whose size fits the freed gap rather than the first one regardless of size.

Merge difficulty: **trivial** (one function, non-overlapping hunks, one main.rs line).
