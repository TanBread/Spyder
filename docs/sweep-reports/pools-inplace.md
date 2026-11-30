# Pools + title-memory placement — deep bug & perf hunt (2902)

Owner scope (exclusive): `crates/victory-gpu/src/pool.rs`, `memory.rs`, `inplace.rs`,
`safecopy.rs`, `popwatch.rs`. Date: 2026-11-29 (tree VIctory-NVIDIA-2026.11.29.02).

Result: 4 bug fixes (3 real leaks/perf-degradation in memory.rs's by-address RT arenas,
1 defensive fix in popwatch.rs), everything else verified. `cargo check -p victory-gpu`
green; `cargo test -p victory-gpu`: **923 passed, 0 failed, 60 ignored** (the 51 tests
of the five owned files all pass; 4 ignored are benches/acceptance).

---

## 1. Verdicts on the known suspects

### pool.rs

| Suspect | Verdict |
|---|---|
| E_OUTOFMEMORY recovery = stacked 500 ms backoffs | **Already fixed in this tree.** `failed_growth` sets `retry_growth_at = now + 500` — a flat, sliding window, not accumulated. Each failure re-arms it, so recovery is "one attempt per 500 ms", never stacked. During backoff, existing free ranges remain usable (`cut` runs before `may_grow`). Residual hitch behaviour: textures that fit no free range fall back to committed allocations (~310 µs each) while the window lasts — accepted design (the alternative is hammering `CreateHeap` per texture, which is the run-179 class of stall). |
| grow() Refused-vs-Failed distinction | **Verified correct.** `BlockGrowth::Deferred` (a policy deferral, e.g. speculative staging with `allow_staging_growth(false) == false`) returns without arming the backoff; only `Attempted(None)` (a real `CreateHeap`/`MakeResident` refusal) calls `failed_growth`. Locked in by `speculative_staging_deferral_leaves_required_growth_available` and `a_failed_block_is_not_retried_for_each_small_upload`. |
| SPARE_KEPT=64 (4 GiB) flips to 2 at 85 % -> re-growth thrash | **Verified as designed, thrash risk remains by policy.** `spares()` returns SPARE_KEPT below 85 % of budget and SPARE at/above; crossing the line frees up to 62 empty 64 MiB blocks and crossing back re-grows them (a fresh `CreateHeap`+`MakeResident` each). Mitigations present: `VICTORY_SPARE_SCALE=1` scales the keep to `budget/32/BLOCK` (bounded by the ripe target), `keep_freed()`, `pressured()`, `host_room_low()` and `critical_commit()` all clamp down. The 84/85 flip is pinned by tests (`empty_blocks_stay_while_the_card_has_room`), so it is the intended policy. **Recommendation (not changed):** add hysteresis (drop to SPARE at 85 %, return to SPARE_KEPT only below ~80 %) or promote `VICTORY_SPARE_SCALE` to the default; this is the one place where a threshold flapping every `room()` tick can manufacture 4 GiB of allocation churn on a card hovering at the line. |
| REST=2500 ms staging reuse | **Safe as written.** REST is the only protection for GPU-in-flight reads of a piece whose lists are already reset (TDR bound: Windows resets a card taking >2 s over one submission). Piece/block lifetime invariants hold: a resting piece pins its block (`free.whole(BLOCK)` is false while any piece rests), so no block is dropped under a resting piece. **Perf opportunity (not changed — GPU-UAF class):** a piece is safe as soon as every submission begun before its release finished (`host::submissions()` / `host::retire` already track exactly this); substituting a submission-counted rest for the 2.5 s floor would recycle staging pieces in milliseconds instead of seconds and shrink the staging pool's footprint. Requires proving `submissions()` covers every queue type before touching. |
| Internal fragmentation (~685 MB at 64 KiB) | Verified; the mitigation (`small_placement`: ≤64 KiB textures at 4 KiB multiples in `SMALL` blocks of their own via `small_apart()`) is coherent with the 2026-11-25 device-loss findings. `pool_for` + the `info.Alignment != d.Alignment` fallback keep 4 KiB and 64 KiB resources in separate blocks; mixing is opt-in legacy (`VICTORY_POOL_SMALL_APART=0`), where the black-wall failure is documented. |
| 2026-11-25 journal: `texture_widest_free` + small-host spares | **Verified coherent.** `texture_widest_free` = max of the *free-range values* of both texture pools (resting pieces correctly excluded); `texture_room` = free_bytes sum. Lock order TEXTURES→SMALL is consistent across `texture_room`, `texture_widest_free`, `room()`'s try_locks and `Reclaim::release` (single pool) — no deadlock. Small-host spares: `host_spares()` gives staging/buffers independent budgets (0/0 at critical commit, 1/1 under pressure or host-low) and `buffers_on()` defaults off under 24 GiB RAM — all pinned by `host_spare_budget_is_independent_of_vram_and_recovers`, `texture_scaling_does_not_trim_more_staging_or_buffer_blocks`. |

### memory.rs — the compacted-size race (dynamic BVHs writing over neighbours)

**Fix chain verified coherent end-to-end, but the decisive part is opt-in.**

- `land()` (the region the journal points at) runs **deferred at submission**
  (`list.defer_host`) and reads the structure's header *then* (`packed_at`), not at
  record time — correct: the title's queue waits for streaming before the builder runs.
- The size-slot race (title reads a stale compacted size and copies the structure over
  its neighbours) is addressed by: `Memory::small` declaring the builder's write on the
  small buffer (so it comes back with the landing), `asks_size`+`size_page` marking the
  builder's size pages, and `host::place::late_size_copy` moving such copies behind the
  list. **All of it gated behind `VICTORY_BVH_SIZE_COPY=1` (off unless asked) and
  `VICTORY_BVH_SIZES_WAIT=1` (off; measured "does not help" — light-15).** With the
  defaults the documented data-loss mode stands (the title reads the slot before the
  asking submission lands). Coherence check passed: `asks_size`'s guards imply
  `written` non-empty before `size_page(written[0])`; `in_size_pages`'s range test is
  overflow-safe; `Memory::small`'s per-page `refresh`+`shader_writes` matches the
  window-copy layout. Default-on remains a policy question (that is why the switch
  exists), not a code defect.
- Offsets/limits: directory offsets fit u32 (4 GiB title space = `MEMORY_PAGES`·64 KiB);
  `opens()` deliberately leaves partial edge pages read-only (writable entries would let
  stores fall past a copy's span) — correct as is.

### inplace.rs — alias tracking / `shown_elsewhere` / blind re-uploads

**Chain verified coherent.** `shown_elsewhere_in` → watch.rs `elsewhere_in` → journal
notes for every alias address (`wrote`/`landed_beside`) → `descriptor::host::remapped_ranges`
(span + each alias) → the texture-slot recheck queue. `pages_twice` bookkeeping is
balanced (`title_memory_view` +1 at 2, `views_gone` −1 at <2); `views_gone` covers the
view at `at` and every one starting inside the range; `beside`/`native_stretch` check
section generations and duplicate handles correctly. The remaining blind spot quoted in
draw.rs ("pages mapped in place of others, and contents changed with no descriptor
write") is now hooked at the page-mapping events (`title_memory_view` → `views_mapped`;
runtime remap → `remapped`) and by `landed_beside`'s alias fan-out; what is left is
documented residual in draw.rs's fingerprint recheck, outside owner scope.

### safecopy.rs (checked, clean)

- Each asm routine's fault window (`_at .. _after`) covers **every** memory op that can
  fault: `rep movsb`; the one masked store in `put`; the title read plus both stores in
  `merge` (the masked `vpmaskmovd` at the `jmp 7f` path is inside the window too); the
  title read in `changed`. `failing_exit` ranges match.
- Failure exits restore the callee-saved state each routine borrowed (`r10/r11` in
  copy) and return honest "not all done" results; `merge`'s `stuck` = remaining blocks
  lines up with the Rust fallback copy (`blocks - stuck`).
- `put_changed`'s head/tail dwords and `merge`'s 32-byte scratch trick keep bytes
  outside the touched part untouched (scratch == title there ⇒ no dword stored).
  Counts can undercount by one block on a fault path — cosmetic only.
- `differ` tail handling and `changed`'s `bts` bit numbering are correct
  (bit n%64 of word n/64).

---

## 2. Bugs found and fixed

### BUGFIX 1 — `memory.rs::replaced` — arena pages leaked for shorter rebuilt structures (high confidence)

`land()` handles a packed structure rebuilt at the same address with a *different*
header via `replaced()` + re-insert. `replaced` decremented `owners` over the **old**
page range but kept every page "for the new structure to take as they are" — while the
re-insert only re-owns the **new** (shorter) range. Pages past it were left with
`owners == 0, theirs == true` and *no structure ever naming them again* (`gone()` uses
the current `packed.len`), so nothing ever released them. In a streaming scene that
rebuilds geometry at reused addresses (the exact case `replaced` was written for) these
pages accumulate until `free` empties and `map()` hits the `MOST` (3 GiB) cap — at which
point by-address pages "read zeros", i.e. the leak degrades into RT data loss.

Fix: `replaced(address, keeps)` now gives back the pages past `keeps` under exactly
`gone()`'s condition (`owners == 0 && theirs`), with the same `owner_wrote` tell.
Pages the new structure keeps, and pages shared with other structures or held for
anything else, are untouched (the "keep in place" rationale of `replaced` is preserved
for them).

### BUGFIX 2 — `memory.rs::order` — unbounded growth + duplicate kernel asks under fault-page recycling (high confidence)

`Memory::order` (sweep list of held pages) got a new entry on every `hold()` and lost
one only when the sweep *happened to visit* a stale entry. A page **released and
re-held** (the fault-budget recycling `retire_faults` does every frame, by design)
therefore kept its old entry forever while it stayed held: with `SWEEP = 128`, any page
recycled faster than once per 128 frames accumulated entries without bound, and each
duplicate made `look_again` issue *another* `watch::writes` kernel ask for the same page
— once per frame per entry, under the MEMORY mutex that every recording thread waits on.
Long RT-heavy runs grow this list into the hundreds of thousands (multi-ms per frame and
climbing).

Fix: `Held.order_at` records each entry's position; `release()` removes exactly that
entry (`unqueue`, with the moved entry's position kept true — swap_remove bookkeeping).
The sweep's stale-entry branch keeps the same bookkeeping as the self-healing safety
net. Every `hold` now has exactly one entry; sweep cost is proportional to live pages.

### BUGFIX 3 — `memory.rs::packed_order` — duplicate entries at hot rebuild addresses (high confidence)

Same shape, on the packed-structure sweep list: `land()` pushes `packed_order` on every
(first or post-`replaced`) insert, and entries are only removed when the sweep visits
them while the address is *not* packed. A structure rebuilt with a changed header every
few frames (dynamic BVHs) re-pushed its address on every rebuild, and a structure that
streamed out and back in before its sweep visit left the stale entry for the re-insert
to duplicate. The duplicates persist while the address is hot, and each is a redundant
`there()` title-memory read per sweep cycle. Same fix as BUGFIX 2 (`Packed.order_at` +
`unqueue_packed` in `gone`/`replaced`/the sweep).

### BUGFIX 4 — `popwatch.rs` — zero-sized readback footprint would kill the watch thread (low, defensive)

`small()` computes `py.min(height - 1)`; a footprint with `Height == 0` underflows and
panics on the "pop watch" thread (which then silently stops watching). Guarded at the
`watch()` intake (`f.Width == 0 || f.Height == 0` skips the frame like an unsupported
format). No run showed a 0-sized frame; purely defensive.

No changes: pool.rs and inplace.rs and safecopy.rs passed the hunt without findings that
were both real and safe to fix.

---

## 3. Deep checks that came out clean

**pool.rs**
- *Double-free / leak on retire*: every piece leaves exactly once — `Reclaim::release`
  is entered once (COM refcount to 0 frees the box), `give` is single-shot per piece,
  and `release`-style guards are unnecessary because pieces are never given twice
  (texture failure paths give without attaching a Reclaim; `give_back_to`'s failure path
  deliberately leaks the piece rather than reuse it under a live texture).
- *Reclaim vs in-flight lists (GPU UAF class)*: a block is droppable only when
  `free.whole(BLOCK)`, which is false while any piece is taken **or resting** — so the
  REST window (2.5 s) also covers block destruction, and `add()` reuses only `None`
  slots. `Piece.block` indices stay valid because `blocks` never shrinks.
- *Byte math*: `Ranges::take/give` merge logic is correct (no touching ranges kept
  separate, no overlap possible from legal callers); `at + len <= start + size` cannot
  overflow at 64 MiB scale; `now + REST`, `retry_growth_at`, `held` sums all safe.
  `free_bytes` invariant (sum of live blocks' free ranges) holds on every path,
  including `add_and_cut`'s `?` and the reclaim drop (`-BLOCK` only when whole).
- *Zeroing completeness*: `again = start < used_to` over-approximates "used before"
  (extra zeroing is safe) and never misses: a piece at `start ≥ used_to` cannot overlap
  any earlier piece. `cpu_buffer` zeroes `size` (the resource's whole width) rather than
  the padded piece — correct: the padded tail is invisible to every resource ever placed
  there. `staging` zeroes the full piece.
- *Locks*: single-mutex pools; `make()` runs with the lock let go; `Making` RAII keeps
  `making_ahead` balanced on unwind; `Reclaim::release` → one pool lock, never taken
  under another pool's lock (block drops release heaps/plain uploads only). One item to
  keep an eye on (not a finding): `Memory::ready` holds MEMORY while calling into
  `HostHeap` (descriptor side), while `descriptor::Heap::drop` → `release_heap` takes
  MEMORY — no inversion found today (SHADER_HEAPS is released first), but the two
  subsystems' lock order is worth a note in the code someday.
- *Ripe semantics*: marks taken after `make()`; unripe fallback and its diagnostic
  counter correct; `Ripe::now` clamps `ahead` to the kept spares.

**memory.rs** (beyond the fixes): `release()` is idempotent (no double return of arena
slots); `bring`'s binary search over the write-watch answer is valid (the journal
answers come from a BTreeMap range, i.e. page-ordered); `Faults::retire` handles stale
ring entries and protected pages correctly (tested); `open()`'s refill range covers
exactly the buffer's full pages; `entry()`/`copy_of` bounds-checked against
`MEMORY_PAGES`; `packed_len` math cannot overflow.

**inplace.rs**: `views_gone`'s first+chain covers the view at `at` and all starting
before `end`; `cover_in`/`stretch_in` use i128 deltas (no wrap); `aliased_section_pages`
and `views_of_section` checked for boundary cases; `beside_page`'s 8-alias cap returns
None (safe) when exceeded.

**safecopy.rs**: see §1.

**popwatch.rs**: `moved`/`differ`/`lone`/`judge` indexing is in-bounds for the fixed
640×360 geometry; `WAITING` is balanced on every path (map-failure decrements and drops
the buffer; success returns it to `FREE`); `FREE` reuse reuses the recorded footprint —
safe because the readback geometry is the swapchain's, constant per run.

---

## 4. Perf observations (not changed — risk/policy)

1. **`memory.rs::look_again` asks the write watch per page** (one `watch::writes` per
   swept page, `len/128` per frame). Batching scattered pages into spans is *unsafe*:
   one unwatched page in a span poisons the whole answer (None ⇒ every held page in the
   span re-copied whole). Batching only runs of consecutive pages is safe but rarely
   matches the scattered layout. Left as is.
2. **`no_wait()` (`VICTORY_MEMORY_NO_WAIT=1`)** — putting looks off while another
   thread's ask holds the range is measured ("seconds a frame" saved) but off by
   default; turning it on trades up-to-a-sweep of staleness for unnamed pages. Policy.
3. **SPARE 64↔2 hysteresis** (see §1) — the highest-value remaining pool change.
4. **`cut()` builds + sorts an index Vec per take** (fullest-first). ~500 bytes and a
   stable sort per placement; measurable only in microbenchmarks. A non-allocating
   "fullest that fits" scan would preserve policy exactly if ever needed.
5. **`short_ahead` makes the ahead-block synchronously on the taker's thread**
   (`CreateHeap`+`MakeResident`, up to a second near budget). Design choice to keep
   blocks ripe; noted for the hitch hunters.
6. **REST 2.5 s → submission-counted rest** (see §1) — the biggest staging win available.

---

## 5. Build & test

- `cargo check -p victory-gpu`: **green** (exit 0; only pre-existing warnings — note
  `memory.rs::lock_memory` is flagged dead code, pre-existing).
- `cargo test -p victory-gpu --lib`: **923 passed, 0 failed, 60 ignored** (983 total).
  - Owned files specifically: **51 passed, 0 failed, 4 ignored** (pool::, memory::,
    inplace::, safecopy::, popwatch::; the ignored ones are benches/acceptance that need
    `--ignored` + a real card).
  - Transient noise observed mid-hunt, both outside owner scope and not reproducible:
    one earlier run died with STATUS_ACCESS_VIOLATION while another agent was rewriting
    `streamline/probe/fg.rs` concurrently (the binary changed mid-run); one run had
    `host::card_steps::tests::places_written_after_sending_are_learned` fail its
    assertion under parallel execution — it passes in isolation and in the final full
    run. Flagged for the card_steps owner as a parallelism-flaky assertion
    (global write-watch state).
