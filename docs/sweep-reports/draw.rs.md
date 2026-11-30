# victory-gpu `src\draw.rs` — deep bug hunt + perf hunt (2026-11-29, run 2902)

Scope: `crates\victory-gpu\src\draw.rs` only (8,457 lines / 394 KB before, +~120 after).
All edits are inside this file. Every change carries a `// BUGFIX:` or `// PERF:`
comment at its site. Nothing else was touched.

Status: `cargo check -p victory-gpu` **passed** with these changes (11:42 tree).
A later re-check/test run is blocked by a **concurrent edit in
`crates\victory-shader\src\structure.rs`** (last write 11:50, after my edits):
`error[E0571]: `break` with value from a `for` loop` at structure.rs:345
(`break false;` inside a `for` inside `meet_in`). That is another agent's file
and another agent's error; per the fix policy I did not touch it. See
"Verification" at the end.

---

## Performance changes

### PERF-1 — skip redundant `Set*Root32BitConstants` (the 3-4k draws/frame killer) — confidence: high

**Confirmed suspect #1 and #2 from the prior version.** `State::bind` issued
`SetGraphicsRoot32BitConstants` / `SetComputeRoot32BitConstants` unconditionally
for every stage of every draw/dispatch, even when the computed dwords were
byte-identical to the previous draw. The setters (`set_constants` etc.) do
compute `changed`, but only to feed the `rebinds` report counters
(`crate::indirect::merge`); nothing acted on it. The values set at bind time
also contain host-computed words (`USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`, the
fresh tables' dynamic-slot offsets), so the setter flags alone cannot decide:
what the *list was last given* must be compared.

Change (`State::constants_changed`, wired into `bind`):
- `State.host_constants: [Vec<(u32, Vec<u32>)>; 2]` tracks, per domain
  (graphics/compute) and root parameter, the **full dword state the list
  holds**. A `Set*Root32BitConstants(param, dwords, values, 0)` call is skipped
  exactly when it would not change that state (prefix equal; words past `dwords`
  are untouched by the call and stay as tracked — so a later stage setting a
  longer/shorter range on the same parameter is handled correctly).
- The cache is dropped whenever `SetGraphicsRootSignature` /
  `SetComputeRootSignature` is actually issued (a set leaves the constants
  undefined). The codebase's convention — every path that records its own state
  on the list zeroes `host_pipeline`/`host_roots` afterwards (`batched`,
  window clamps, `ambient` callers, `dispatch`'s ambient, `execute_indirect`'s
  miss stand-in) or calls `State::replay` (mirror-light pass, depth twins) or is
  caught by `State::rested` (mesh-rest draws) — means every clobbering path
  forces a root-signature re-set, hence a full re-issue. When unsure: re-issue.
- Also dropped in `State::reset` (new list) and for the one word
  `dispatch()` overrides out-of-band (`SetComputeRoot32BitConstant` for
  `USER_DISPATCH_THREADS_X`).

Expected effect: with the same pipeline bound across a run of draws (the common
case for the 3-4k mesh draws a frame), the per-draw `Set*Root32BitConstants`
calls drop out entirely; when the title alternates pipelines with distinct root
signatures the call is re-issued as before (correctness demands it: a root
signature set leaves constants undefined — that is why a prior fork's
"constants cache" showed `constants_kept=0`; the cache must be keyed to the
*root-signature bind event*, not cleared per draw).

### PERF-2 — skip redundant `IASetVertexBuffers` / `IASetIndexBuffer` — confidence: high

`prepare_for` rebuilt the 32-slot view array and called `IASetVertexBuffers(0,
views[..count])` (and `IASetIndexBuffer`) on every draw. Change: the exact views
sent are kept (`State.host_vertex` / `host_index`) and skipped when identical.
The per-draw `shadow.refresh(...)` work is untouched (it is the draw's own).
Comparison is on the computed `D3D12_VERTEX_BUFFER_VIEW`s (GPU address, size,
stride), so a shadow re-upload / window grow that moves the host copy is caught.

Invalidation (`None`) at every path that can bind its own vertex/index buffers
on the list: `State::reset`, `State::replay` (internal passes: mirror light,
depth twins), `State::rested` when a rest draw was recorded, and
`State::rectangles` (the rectangle expansion binds scratch buffers — the bug
this would otherwise introduce is exactly the "stale state after internal work"
class). Unknown ⇒ re-issue.

### Not changed (investigated, would be unsafe or out of scope)

- **Per-draw `RecordHash` over fresh CBV tables** (suspect #1, confirmed real
  cost: `tables()` hashes every record of the whole table span at every draw,
  up to `DYNAMIC` slots × 12 bytes). Making it conditional needs an airtight
  descriptor-write generation counter; a missed write would silently reuse a
  stale table (wrong descriptors). Left as is; the right fix belongs in
  `crate::descriptor::host` (a records-changed generation) + this file.
- **`SAME_ENTRIES` / `FreshTable::ready` epoch-keyed caches "die" on every list
  epoch bump** (suspect #1). Confirmed: both are cleared per `HostList::epoch()`.
  But the epoch advances exactly when the list records writes that can make
  `readable` state stale, so keying by epoch is load-bearing for correctness.
  The linear `seen.iter().find` over ≤256 entries is behind
  `VICTORY_TABLE_SAME=1` (off by default). Not touched.
- **`heap_textures` on the recording thread (suspect #4)**: confirmed — the
  pass (default `VICTORY_TEXTURE_STAGE_MS=250` per run, catch-up ×3) records
  uploads inline in `State::early_textures` → `heap_textures` on the recording
  thread. It is already time/byte-budgeted (`texspk_pass_ms`, `PASS_BUDGET`,
  `residency::admit_texture_pass`) and its upload work must be recorded into the
  open list, so moving it off-thread is a design change (the buffer half already
  has `crate::host::aside` + `refreshes_coming`). The 250 ms default span is
  the remaining hitch source; lower `VICTORY_TEXTURE_STAGE_MS` /
  `VICTORY_TEXSPK_PASS_MS` is the mitigation. No code change made here.
- **DROPPED vs bind-failure conflation (suspect #3)**: confirmed — one
  `DROPPED` counter covers "no host pipeline", "builder off", "bind failed"
  (table slots exhausted, root SRV/UAV without heap, memory views missing) and
  "prepare failed" for draws, mesh dispatches and dispatches alike. The
  diagnostics `dropped()` line and `TABLE_SLOT_DROPS` distinguish some. A clean
  split needs new counters consumed by `frame`/`list` reporting outside this
  file; left alone to not break pinned report tests.

---

## Bug fixes

### BUGFIX-1 — a fresh table too big for the span left the draw bound with the title's own offsets — confidence: medium-high

`State::tables`: when the fresh table's descriptor span exceeded
`host::DYNAMIC` or ran past the heap (`once!("fresh descriptor table exceeds
the available span")`), the code `continue`d **without** pushing a made-slot
marker. `bind` then fell through to `user_value` and bound the title heap's raw
byte offset — the very thing the sibling "no dynamic slots" path documents as
illegal ("The draw must not run with the title's own offsets (slots never made
for it); `bind` drops it" — that path pushes `(slot, u32::MAX)`). A group that
needed a fresh table needs it because of a CBV (16-byte-aligned constants that
the 256-byte-aligned mirror cannot show) or entries beyond the mirrored range;
drawing with title offsets reads garbage constants/descriptors — a silently
wrong draw. Now the same `(slot, u32::MAX)` marker is pushed: `bind` drops the
draw, `TABLE_SLOT_DROPS` counts it, and the `once!` still names the table.
Consistency with the documented invariant; a dropped draw beats a garbage draw.

### BUGFIX-2 — `rectangles` overflowed the title's counts (debug panic / release wrong range) — confidence: high (hazard), low (real-world reachability)

`State::rectangles` (CPU rectangle expansion): `u64::from(first + count)` sums
two title-controlled `u32`s **in u32** — overflow panics in debug builds and
silently wraps in release, turning "past the end of the buffer" into a small
in-range check. `v.address + u64::from(first) * stride` can also overflow u64.
Now: offsets are computed with `checked_mul`/`checked_add` (an impossible range
is refused: `once!("rectangle vertices outside their buffer")`, draw dropped),
the end check is `saturating` in u64, and the scratch size
(`rects * 6 * stride`, itself an overflow candidate) uses `checked_mul(2)` of
the already-validated `rects * 3 * stride`; `SizeInBytes` no longer truncates
with `as u32` (`try_from().unwrap_or(u32::MAX)`).

### BUGFIX-3 — user-data word past its root parameter panicked the recording thread — confidence: medium (defensive)

`State::bind` wrote `values[u.index as usize]` blind; `values` has exactly
`dwords` entries. Translation metadata is produced by the same build and should
guarantee `index < dwords`, but a mismatch (shader cache of another build, a
future emit change) would panic the thread that records the frame. Now bounds
checked with a `once!` warning; the word is left 0.

### BUGFIX-4 — divide-by-zero panic in the indirect window walk — confidence: medium (defensive)

`execute_indirect`: the windowed path computes
`(offset - w.base) % u64::from(w.step)` / `/ u64::from(w.step)` and
`args.left(arguments) / step`. A window with `step == 0` (only reachable if a
zero `ByteStride` ever slips past `host_signature` validation and the same
record is drawn twice) panics with a division by zero — in release too. Both
division sites now refuse a zero step (`w.step != 0` in the hit filter,
`step != 0` in the `walks` predicate); a zero-step window degrades to
no-window (each execution clamps its own record), never a panic.

### Stale-state audit on replay/resize (mission item) — no bug found beyond the above

`State::reset`, `State::replay`, `State::synced`, `set_targets`' bind cache
(`VICTORY_BIND_CACHE`, keyed by target keys incl. mip/format), `host_scissors`
vs `scissors`, `target_bounds` on target switch, `depth_state`/
`last_depth_state`, `tables_done`/`release_dynamic_slots` were traced
end-to-end (incl. the pinned test `oversized_2560x1440_viewport_and_scissor_on_1706x960_target_runs_cleanly`).
The one stale-state hazard class in this file is "internal work binds state the
cache believes is ours" — that is exactly what PERF-2's invalidation points
close; the root-constant half was already closed by the `host_roots = [0; 2]`
convention.

### Off-by-one audit in descriptor walks — no bug found

`TableGroup::entry` (binary search over `table_offset_dwords / 8` with
dedup-by-first), `needs_snapshot` (`i >= host_count`), `tables`' `n =
(max_dword / 8).max(selected.last()) + 1` with `heap.index(table + (n-1)*32)`
validation, `HeapRanges::forget_part` round-robin (pinned by
`every_slot_is_looked_at_again_in_a_round`), and the
`find_same`/`dropped`/`unparked` slot accounting (pinned by three tests) were
checked; consistent.

---

## Verification

- `cargo check -p victory-gpu`: **clean** (0 errors; the 18 warnings are
  pre-existing dead-code/unused-import warnings in other files of the crate;
  none in `draw.rs`).
- `cargo test -p victory-gpu`: **983 tests: 923 passed, 0 failed, 60 ignored**
  (the ignored ones are the opt-in benchmarks / `--nocapture` tests), exit 0.
  First attempts were blocked by concurrent in-flight edits in
  `crates\victory-shader\src\structure.rs` and
  `crates\victory-gpu\src\streamline\probe\fg.rs` from other agents (errors
  E0571/E0382/E0063/E0308, all outside `draw.rs`); once that tree settled the
  suite ran green with these changes. All pinned tests
  (`heap_range_tests`, `first_upload_window_tests`, `tests`,
  `scissor_clamp_tests`, `record_hash_tests`, `zero_alloc_tests`,
  `thread_tests`) pass; `oversized_2560x1440_viewport_and_scissor_on_1706x960_target_runs_cleanly`
  exercises `State::reset`/`replay` and is green.

## Change list (all in `crates\victory-gpu\src\draw.rs`)

| # | Site | Kind | Confidence |
|---|------|------|-----------|
| 1 | `State.host_constants` + `State::constants_changed` + `bind` Set*Root32BitConstants | PERF | high |
| 2 | `bind` root-signature set drops the domain's constants cache | PERF/BUGFIX (keeps 1 honest) | high |
| 3 | `dispatch` single-word `SetComputeRoot32BitConstant` drops its parameter's entry | BUGFIX (keeps 1 honest) | high |
| 4 | `State.host_vertex`/`host_index` + `prepare_for` IA* diffing | PERF | high |
| 5 | `replay`/`rested`/`reset`/`rectangles` invalidate the IA caches | BUGFIX (keeps 4 honest) | high |
| 6 | `tables` oversized-span path pushes `(slot, u32::MAX)` | BUGFIX | medium-high |
| 7 | `rectangles` checked u64 range arithmetic | BUGFIX | high (hazard) |
| 8 | `bind` user-data word bounds check | BUGFIX | medium (defensive) |
| 9 | `execute_indirect` zero-step window guards | BUGFIX | medium (defensive) |
