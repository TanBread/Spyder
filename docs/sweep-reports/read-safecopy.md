# safecopy.rs — deep read (.05 vs .02, read-only)

**File:** `crates/victory-gpu/src/safecopy.rs` (.05: 36,495 B / 858 lines; .02: 34,324 B / 800 lines)
**Trees:** THEIRS `.05` = `victory-source-2905\VIctory-NVIDIA-2026.11.29.05`; pristine `.02` = `victory-source-2902-pristine\...02`.
**Our tree** (`Desktop\VIctory-NVIDIA-2026.11.29.02`, fixed in place) carries the **.02 version verbatim** (34,324 B — untouched by our 138 fixes).

## 0. PREMISE CORRECTION — it is NOT a new module

`safecopy.rs` **already exists in pristine .02** with the same API, same four asm routines, and
**identical call sites** (31 `safecopy` references in each tree, same files, same lines modulo drift
from *other* modules' growth). The "71 changed lines" in .05 are **perf + tests only**:

- `victory_safe_copy` gains a 4th arg (`small`, the `VICTORY_SMALL_COPY` limit, default 1024, `0` =
  old behavior) and an **SSE2 fast path** (32-byte `movdqu` pairs → 8-byte → byte tail) used below
  the limit; `rep movsb` at/above it. Rationale in-comment: `rep movsb` does 256-byte pieces at
  3.9–6.0 GB/s vs memcpy's 15–16 GB/s on Zen 2; from 4 KiB they tie.
- `small_copy()` env knob added; tests expanded (length/alignment matrix, small-copy faults crossing
  a forbidden page, e.g. `copy(b, a+4096-20, 40)` must fail).
- Everything else — `put`, `merge`, `changed`, `differ`, `put_changed`, `on`, `failing_exit`,
  `Merged` — is **byte-identical** to .02.

So the deep read below covers the module as a whole (what it is in our tree already), and the
verdict concerns what of .05 is worth taking.

## 1. What it does, precisely

A **fault-tolerant, race-aware memory-copy layer** for traffic between *our* buffers and *title
memory* (the game process's own memory, which its other threads may unmap, remap, decommit or
flip read-only at any moment). Four hand-written x86-64 asm routines (global_asm!, Windows x64
ABI, stackless leaves so stack walks survive), each bracketed by exported labels
`*_at` / `*_after` / `*_failed`:

| Routine | Operation | On fault |
|---|---|---|
| `victory_safe_copy` | plain copy, `rep movsb` (.05: SSE2 below `small`) | returns 0, partial copy ok |
| `victory_safe_put` | store **only the dwords where `was`≠`now`** (`vpmaskmovd`), no byte beside them | returns 0 |
| `victory_safe_merge` | 3-way landing: where card bytes (`now`) differ from last-seen (`held`), read title memory 32 B just before writing, store only dwords that then differ; counts (blocks new, dwords stored); per-32B-block `held` update | returns blocks-left; partial |
| `victory_safe_changed` | read N×32 B records once each, copy changed ones into `seen`, set bit per changed record | returns 0, earlier records done |

The fault contract: `crate::watch`'s VEH (`on_write`, first in the process) checks
`safecopy::failing_exit(faulting_ip)`; if the fault is inside any `*_at..*_after` range it **rewrites
Rip to the matching `*_failed` exit** (returning "false" to the Rust caller) instead of crashing or
searching onward. Exception: faults on blocks watch itself guards are handled normally first
(open guard, retry). `VICTORY_SAFE_COPY=0` falls back to the kernel (`ReadProcessMemory` /
`NtWriteVirtualMemory` / `WriteProcessMemory`), which reports missing pages instead of faulting.
Rust wrappers: `copy`, `put_changed` (dword-granular, aligned-head/tail byte handling),
`merge` (per-page semantics, `take` flag for "card bytes exist nowhere else — keep them in `held`
even if title memory is gone"), `differ` (AVX2), `changed`, `on()` (also installs the VEH).

Design properties worth naming:
- **No TOCTOU window**: there is no "is the page there?" check followed by a copy; the copy *is*
  the probe, and a fault mid-copy is a clean failure (`false`, bytes-copied-so-far kept).
- **Lost-update safety vs the title's own threads**: `put`/`merge` write whole aligned dwords only
  where *our* bytes differ and each 32 B block of title memory is **read immediately before** its
  store — neighboring bytes/dwords the title wrote concurrently are never clobbered. The comments
  name the pre-fix symptom ("runs pool1, blame1 and seriess2 ended in the title decoding garbage").
- `VICTORY_SMALL_COPY` (.05) is a pure speed knob; `0` reproduces .02 exactly.

## 2. Bug class killed

1. **CRASH — access-violation on racing title memory (TOCTOU unmap/remap/protect), confidence HIGH.**
   Without it (or with `VICTORY_SAFE_COPY=0` + raw copies): any `write_bytes`/`copy_nonoverlapping`
   over title memory whose page disappears mid-copy kills the process. The module doc + the
   `faults_are_failures` test (missing / `PAGE_NOACCESS` / `PAGE_READONLY` / decommitted pages, at
   every byte boundary, 4 threads × 500 faults) pin it. This is exactly the family behind the
   "loader wild writes"-adjacent AVs, but on the *copy* side.
2. **CORRUPTION — lost/undone concurrent writes ("memory going back in time"), confidence HIGH.**
   Whole-stretch writebacks used to overwrite bytes the title's threads (or stream-in) wrote between
   our read and our write. `put_changed`/`merge`'s read-before-write + dword-granular stores kill it;
   test `merges_undo_no_write_of_other_threads` proves it under contention.
3. **PERF, confidence HIGH (in-tree measurement):** ~35,000 kernel copy calls a frame, 39 ms of
   kernel time on the submit thread alone (page locking per call). .05 adds small-copy speed on top.
   NOT a torn-copy primitive in the DMA sense — partial copies on failure are explicitly allowed and
   the callers handle them page-by-page with retries (`watch::again_after_change`) and `lost()` notes.

## 3. Call sites (.05 = .02 = ours, identical) and what ran BEFORE

All in `victory-gpu`; no other crate uses it (module is private, `#[cfg(windows)]`).

| Call site | Uses | BEFORE (the path it replaces; still the `VICTORY_SAFE_COPY=0` fallback) |
|---|---|---|
| `host.rs` `zero()` ~13056 | `copy` | `to.write_bytes(0, n)` over title memory — plain AV if the page goes |
| `host.rs` `read_plain()` ~13149 | `copy` | `ReadProcessMemory(GetCurrentProcess(), …)` per call (page-locked, slow) |
| `host.rs` `write_mapped()` ~13195 | `copy` | `NtWriteVirtualMemory` / `WriteProcessMemory` (2 ms/call `VirtualQuery` cost on `WriteProcessMemory`; 1.2–1.9 s/frame worst case) |
| `shadow.rs` `Shadow::put_changed` ~4154–4175 | `put_changed` | `word_runs`/`dword_runs` + `write_mapped` per run (fallback kept below) — whole-run stores undid title writes → garbage (pool1/blame1/seriess2) |
| `land.rs` `piece_at` ~630 `differ`, ~661 `merge` | `differ`, `merge` | `land_as_before` (kept `#[cfg(test)]` for measurement): whole-stretch landing via `write_mapped` |
| `descriptor/host.rs` `Copied::changes_in_place` ~7089 | `changed` | `Copied::changes`: read heap records through the kernel into a buffer, then compare (its doc: kernel read "fails on a page the title unmapped meanwhile where a read in place would fault") |
| `descriptor.rs` ~712 | `on()` gate | in-place descriptor sync simply unavailable |
| `watch.rs` `on_write` VEH ~4214 | `failing_exit` | no routing: a fault in our copies fell to the crash reporter (process death) |
| `safecopy::on()` | `watch::install()` | ensures the VEH is registered ahead of the crash reporter's |

Historical "before the module" is exactly the fallback column: kernel-mediated copies + blunt run
writes (module doc lines 3–7). Inside .02/.05 the fallback is retained behind env switches.

## 4. Overlap check with our fixes

| Our fix | Territory | Overlap? |
|---|---|---|
| `queue.rs` Written::From fence-wake (#142) | fence event wake on `late_size_copy` to a fence VA — a **hang** | **None.** Different subsystem; safecopy never touches fences/events. |
| `texture.rs` XOR uploads (3 BUGFIX) | wrong bytes in uploaded textures (XOR-fold/format) | **None in code.** Thematic kinship only (both "right bytes must land"); different path (uploads vs. title-memory landing). |
| `watch.rs` write notifications (soft-run-after-drop-lock BUGFIX 2833, PERF mirror) | missed title-write notifications when a view went real while the lock was dropped | **Complementary, tightly coupled.** safecopy *depends* on watch (`install`, `landing`, `again_after_change`, `materialize`); our fix hardens the very bookkeeping safecopy's landing trusts. Neither supersedes the other; both should stay. |
| loader wild writes (victory-loader tls.rs etc.) | bounds/validity of PE-driven writes — stops wild writes being *issued* | **None.** Loader fixes are prevention at the source; safecopy is tolerance at the copy. Orthogonal layers. |
| RT writeback race (`dxr.rs` `keep_answers` BUGFIX 382 + `put_answer` PERF 401) | writeback must keep our compacted-size answer over stale `title` bytes | **Closest touch point but COMPLEMENTARY.** `keep_answers` is called from `shadow.rs::put_changed` — the same site that calls `safecopy::put_changed` — but it edits **what** is written (the `merged` buffer) while safecopy decides **how** it is written (dword-granular, fault-tolerant). Our fix is upstream of the safecopy call inside one function; no line conflicts, no semantic conflict. Adopting safecopy does **not** supersede it — and dropping it would resurrect the "answer lands frames later over another structure's size" bug. |
| `host.rs` crash-class fixes (range saturations 6543/6643/6677, LATE_WAIT 4023) | malformed range ends | **None.** Those make the callers well-formed; safecopy makes the copy survivable. |

Also note our tree's `dxr.rs:401` PERF comment (open guards via `watch::writing` before
`write_mapped`) already speaks safecopy's contract — the two are consistent.

**Net:** safecopy.rs addresses *distinct* territory (copy-layer crash tolerance + concurrent-write
merging). It overlaps our work only at `shadow.rs::put_changed` / `land.rs`, and there it **composes**
with our dxr fix rather than competing with it. No adopted line would shadow, revert or obsolete any
of our 138 fixes.

## 5. VERDICT: **ADOPT the .05 delta** (the module is already ours; take the 71-line change)

Reasoning:
- The module itself is in our tree unchanged from .02 — nothing to "adopt" there; it is load-bearing
  (every title-memory copy path routes through it) and its bug classes (AV crash + lost-update
  corruption) are live concerns for us.
- The .05 change is **self-contained perf**: asm fast path inside the existing `copy_at..copy_after`
  fault bracket (the SSE2 path is still fully covered by the bracket — a fault in any `movdqu` exits
  via `*_failed`, and `VICTORY_SMALL_COPY=0` restores .02 behavior bit-for-bit), an env knob, and
  strictly broader tests (alignment matrix + small-copy page-edge faults). No caller signature
  changes (`copy(dst, src, len)` unchanged; the new 4th asm arg is filled internally).
- Zero conflict risk with our fixes (section 4); watch.rs's `failing_exit` consumer is untouched.
- Optional refinement (adapt, cheap): if we ever distrust the SSE2 tail under AVX-frequency-shift
  contexts, set `VICTORY_SMALL_COPY=0` in the launcher as a kill switch — no code needed. The asm
  assumes AVX2 for `put`/`merge`/`changed` already (same as .02), so the .05 SSE2-only additions
  add no new CPU-feature requirement.
- Skip nothing; there is no supersession to manage. Keep our `keep_answers`, watch.rs and queue.rs
  fixes as-is — they are complementary.
