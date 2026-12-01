# Memory: where the ~16 GB went (five-agent audit, 2026-12-01)

Symptom (session `victory-nvidia-play-20261201-052316`): host heap (census
`private[1]`, the `VICTORY_HEAP_LIMIT_MB` number) grew 6,606 -> 24,516 MB in
~12 min while Windows heaps held only 2,839 MB committed. The ceiling fired
13x and cleaning did not bring it down. Five parallel code audits (census
accounting, direct VirtualAlloc, uploads/lists, title copies/shadows, texture
pipeline) converged on the answers below.

**Sequencing (user's): memory/VRAM work happens AFTER the GPUT build pieces
(phase 2: 2A, 2B, 2D, 2E under the naming scheme locked in
`ops/CURRENT-STATE.md`). This document is the target list for phase 3B.**

## What the capped number IS (and is not)

- `HOST_HEAP = census.private[1]` = committed `MEM_PRIVATE` regions with base
  >= 1 TiB (procmem.rs `HOST`, `tally`): the layer's heap, thread stacks,
  **the D3D12 driver's committed resources/pools**, and title-requested
  blocks routed through `XMemAllocDefault`'s host path (xmem.rs:710-716).
- The **6,236 MB "mapped" top region** is a *section view of the title's
  page pool* (`inplace::beside` MapViewOfFile of the whole section,
  inplace.rs:764; sibling: xmem section window, port regions) — MEM_MAPPED,
  not in the cap, not in PagefileUsage. Not a leak; a view.
- The census itself does not leak (fresh Vec per 5 s tick, dropped).
  Known accounting warts: `found`/`unnamed` subtract mapped[0] from a
  private total, double-count `heap[1]`, and exclude staging/list uploads
  (procmem.rs:262-264); the cap cannot see ANY mapped memory;
  `VICTORY_PROCESS_MEMORY=0` silently disables the cap; a panic inside the
  walk freezes `HOST_HEAP` (WALKING flag reset only after `log()`).

## Ranked suspects for the ~16 GB private host growth

1. **Host texture copies** — a prior run's own diagnostics say
   *"kept 12.8 GB of host textures"* (residency.rs:385), counted only by
   copystat (copystat.rs:1187), never by the always-on procmem line.
   Right order of magnitude for the whole missing bulk. Free path:
   `resource::let_go_idle` (resource.rs:3082) with `vram_keep_below`'s
   10-minute rule while the card is calm (host.rs:194-209).
2. **`memory.rs` pins copies forever** — `Memory.copies: Vec<Arc<Shadow>>`
   only ever pushes (memory.rs:494), no prune anywhere; cap
   `COPIES = 4095` (memory.rs:86) vs the observed **4,162 live copies** —
   the cap IS the count. Arenas likewise: `self.arenas.push` (memory.rs:619),
   never removed, 64-128 MiB host each (CPU side + possibly a spilled
   host buffer), up to ~6 GiB. Every pinned copy also defeats
   `let_go_idle`'s `strong_count == 1` gate.
3. **`shadow::LOOSE` window copies** — 4-8 MiB each (WINDOW = 4 MiB +
   reach), driver `CreateCommittedResource` (host private, invisible to
   HeapWalk), no cap/LRU/byte budget (shadow.rs:8570, insert :8635).
   Documented growth: 648 -> 974 windows = 2.8 -> 4.3 GB in 8 min
   (shadow.rs:4979-4982); 5,263 windows (4.5 GB) in two minutes
   (shadow.rs:7987-7989). Idle rule on this 32 GB box is 10/5/2 s
   (limited_host_ram => 300 s branch unreachable), but streaming refreshes
   `used` every frame (shadow.rs:8576-8585) so the live set never idles.
   Free path additionally needs `host::references(&s.buffer) == 1` — one
   descriptor slot or list holding it pins the window.
4. **Texture staging working set** — one upload-heap buffer per sampled
   title-written texture sized to its footprint chain (texture.rs:2979);
   `used` re-stamped every frame (texture.rs:1161) => never idle while
   streaming 54-68 MB/frame. Measured 2,246 stagings = 2.1 GB at end of
   run 24 (texture.rs:746-748). Pooled pieces are cut from 64 MiB blocks
   with **no commit-pressure gate**; a block frees only when 100% empty,
   at sweep cadence, under `try_lock` (pool.rs:472-502, :62-74) — one live
   piece pins 64 MiB forever.
5. **Give-budgets are 8-48x the trim targets** — pools refill to multi-GB
   within a second of every trim: scratch `SPARE_KEPT` 1 GiB x2
   (host.rs:3165), `UPLOAD_SPARE` 1024 MiB x2 (host.rs:3475-3484),
   `send::SPARE` 768 MiB (send.rs:190) vs trims of 128/16 MiB
   (host.rs:3160-3163). Two of the three pools are invisible to `ALIVE`
   counters (UPLOAD_SPARE bytes never added; send::SPARE uncounted) —
   this is why "counters explain only 5.7 GB".
6. **Upload memory held by LIVE lists until Reset** — `Deferred.uploads` /
   `pooled` / thin-mode boxed `UPLOAD`s cleared only at `HostList::reset`
   (host.rs:4224-4256), which waits `bury_lag` = 16 submissions; a closed
   but never-reset list holds its whole recording (54-68 MB/frame shape).
7. **Command-allocator peaks** — a D3D12 allocator never gives back its
   high-water mark (host.rs:2312-2326: upstream 1,600 of them ~2.3 GB);
   `allocator_trim()` is OFF unless `VICTORY_ALLOCATOR_TRIM=1`
   (host.rs:2327-2338). `trim_idle`'s byte cap counts scratch only
   (list.rs:502-507) and its 2 s/WARM-16 rule never ages the hot set.
8. **`upload.rs` arenas never decommitted** — no `VirtualFree` path at all
   (upload.rs:47, :324-333); monotonic watermark. NOTE: these sit below
   2^37 => `private[0]` (console bucket) — outside the cap, but they
   inflate process commit (52.6 GB limit on this box).
9. **Queue-held submissions** — `Held::Run(Vec<Detached>)` unbounded until
   an unmet wait clears (queue.rs:60, :243-247); each carries a host list
   plus its uploads. `Flight.lists` bounded by `late_most() = 256` lists.
10. **Never-expiring caches** (tens of MB, listed for completeness):
    `footprints_cache` (texback.rs:375), `HOST_WRITTEN`/`SEEDS`/`THROUGH`
    (until title release), thread-local texture `READ` buffers that never
    shrink (texture.rs:652-669), `WRITE_COMBINED` stale 16-byte entries,
    `Journal::written` per 64 KiB page ever written.

## Why the ceiling could not win

- **`sweep()` runs every 15 s while flights are in the air** (relay stage 3
  default; host.rs sweep_every_ms 15_000, 1_500 only when "pressed") — not
  the once/second the ceiling code assumed. The 13-17 warns/session match
  that cadence.
- The five cleaners only touch SPARE pools; the growth is driver committed
  resources and in-use working sets (suspects 1-4, 6-7) — none of which
  the cleaners reach.
- Give-budgets refill instantly (suspect 5), so even the spare pools
  oscillate 128 MiB -> 1 GiB between trims.

## Ruled out (do not chase)

DirectStorage (budgeted 256 MiB, dstorage.rs:2434), descriptor guard-block
bookkeeping (compacted at 8192 / drained per guards() — heap_hooks journal
is Box::leak but ~MB), loader allocations (one-time, thunks/tls), the
census walk itself, `send::SPARE` hard cap, `xlate` feed/Pending (checked
per-chunk: every branch gives an answer; WORDS pool capped ~128 MB; the
feed's only retention is the one-time `range_table()` snapshot held by the
worker for process life — one generation of Arcs, replaced not grown).

## Suggested attack order (after the four wire pieces)

1. **Split the 16 GB live**: add copystat's `host textures` MB, `memory::
   copies.len()`, and `LOOSE` bytes to the always-on `process memory:` line
   — one session names the proportions (suspects 1-3).
2. **`memory.rs` pruning**: release `copies`/`arenas` on heap release
   (`release_heap` already clears `heaps` — extend it) — removes the
   4,095-copy pin and up to ~6 GiB.
3. **Texture staging + pool reclaim**: commit-pressure gate on pooled
   staging cuts; reclaim that does not `try_lock` away; piece tracking so
   a block can be moved-not-pinned.
4. **Make the ceiling bite**: couple give-budgets to `host_heap` (shrink
   to trim targets when over the line), raise sweep cadence to 1 Hz while
   over the line, and count UPLOAD_SPARE/send::SPARE in `ALIVE`.
5. **A/B `VICTORY_ALLOCATOR_TRIM=1`** for the allocator peaks (suspect 7).

Kill-switches armed for measurement sessions (remove after): `VICTORY_EMIT_PROBE`,
`VICTORY_PROCESS_HEAPS`.
