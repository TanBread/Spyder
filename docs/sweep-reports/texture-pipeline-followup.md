# texture-pipeline follow-up (flicker hunt) — fixes landed + held items

Owner: texture-update/upload pipeline agent (texture.rs, draw.rs polling,
alias_rt.rs, victory-formats texture.rs, the queue-texture race).
Build: VIctory-NVIDIA-2026.11.29.02. Files edited: `descriptor\host.rs`
(cleared by the coordinator), `draw.rs`, `victory-formats\src\texture.rs`.

## 1. Landed — the queue-texture race (finding #4, "reported, not fixed")

The race: `queue_texture_inner`'s post-bump early return judged "nothing
changes" from `QueueMarks`, which cannot reflect another thread's still
-buffered `QueueOp::Write`; the bump then superseded that op and
`QueueBatch::apply` dropped it on the state mismatch with no correction — a
genuine title write lost its queue update (stale `due`/`written`; worst case
the newest texture never uploaded until rewritten).

Root cause, stated for the fix: `bump_slot_state` means "a queue change is
coming; supersede older buffered ops". That supersession is **correct where
the verdict carries an action** — `tabled_in_as`'s bump ("the draw brought
what it views up to date") and the keep-less removals cancel buffered writes
the marks cannot show yet, and `audit_shared_copy_table` pins that
(`descriptor/host.rs`). It is **wrong where the verdict is "nothing
changes"**: `queue_texture_inner`'s second early return ("a slot made, not
written, is one the queue holds: it stays as it is" — its own queue action
is a no-op) cancelled a concurrent buffered genuine write. Fix, two layers
(both in `descriptor\host.rs`, labelled at site):

1. **The "it stays as it is" verdict no longer bumps** (`queue_texture_inner`
   second early return). (An earlier draft also de-bumped the keep-less
   "nothing to remove" return and `tabled_in_as`; reverted — those bumps are
   the action, proven by `audit_shared_copy_table`, which fails if they are
   removed.)
2. **`QueueBatch::apply` no longer silently drops a superseded `Write`**:
   it is dropped only when the newer handler decided the slot should leave
   the queue (`keeps` clear — a real removal intent). A supersede-by-keep
   applies the write anyway (later ops overwrite it; a stale entry is
   self-correcting since the pass re-checks the slot's record). This is the
   "make apply() verify-correct" option and mirrors the existing `verify`
   correction directions; it fixes the race at the drop site for every
   supersede-by-keep interleaving, including make no-ops at apply.

Pinned behavior kept: `RemoveIf` guards untouched; `tabled_in_as` untouched;
the `queue_batch_concurrent_published_writes_and_removes_stay_consistent`
invariant (queue presence == keeps bit of the final state) holds because a
superseded write now lands exactly when the superseding bump keeps the
slot. New regression tests: `queue_batch_write_superseded_by_a_keep_bump_still_lands`
(no GPU needed), `queue_texture_stays_as_it_is_does_not_bump_slot_state`
(needs host GPU).

## 2. Landed — `victory-formats` `coordinate()` XOR gap (formats.md §6)

`Layout::coordinate()` returned `None` for non-tail mips of XOR layouts
(the pattern tables are empty for the XOR modes): `GetTexelCoordinate`
answered E_INVALIDARG for streamed mips of `_X`/`_T` textures — the modes
render targets and depth land in. Fixed with `xor_invert`: the fold is
XOR-linear in the element coordinate bits, so its GF(2) matrix is solved per
block (Gauss-Jordan), verified against `Layout::offset` by the existing
`holds` check, with a search of the one block as fallback where the rows do
not pin the answer down. `xor_coordinates_invert_offsets_in_every_mip`
round-trips every element of every mip on both consoles' pipe configs
(thin + thick, element sizes 4/8/16, 4KB + 64KB modes).

## 3. Landed — recheck exhaustion (draw.rs polling, "nothing to tell of it")

The remaining watch-side residual (per watch.rs.md) is title CPU writes
through *another view of the same pages* (alias VA writes: page guards and
write-watch are per virtual page and cannot see them). Those are caught only
by the 48 KiB fingerprint look — and the look schedule (`RECHECK_FRAMES`
4/12/40/120/400) **ended for good**, after which such a texture kept stale
bytes until its slot was rewritten (the `painted_every` doc admits exactly
this: "after the fifth look found it as it was, until its slot was written
again"), with the permanent backstop (`VICTORY_PAINTED_EVERY`) off by
default.

Fix: a look that finds a texture changed with nothing to tell of it now
marks its memory painted (`painted_at`) whatever the cadence knob says, and
`next_look` never ends the schedule for marked memory — the last interval
(400 frames) stands. Cost: one 48 KiB look per 400 frames per proven
painter, bounded by `PAINTED_AT_MOST` (4096) addresses. Cadence policy
untouched: `VICTORY_PAINTED_EVERY` still governs the fast pace. Test:
`recheck_schedule_tests::a_painted_texture_is_looked_at_again_after_the_schedule`.

Recommendation for the maintainer (not changed here): set
`VICTORY_PAINTED_EVERY=4..8` in the tuned play profile — the documented
cohort (six slots "changed again and again 13 to 53 frames after their
upload") is shown up to one schedule apart between looks; the knob is the
timeliness half of the fix.

Residual (reported, not fixable safely): the fingerprint samples 3×16 KiB
windows of the range. A painter whose writes never land in the windows and
are never notified is invisible to every look. Window-position rotation per
look needs a second stored sample per look (the compare is against the last
look's `print`); left as a design note.

## 4. HELD — dangling descriptor at `take_kept` (the alias-band item)

`release`/`release_batch(retire_resources)` take the slot's `kept` resource
and retire it while the descriptor stays in the heap. Analysis of what is
actually reachable in this build:

- **The named exposure ("stays in the alias band") is already closed by
  clamp scheme B**: dynamic slots live above the null sentinel
  (`first_dynamic = null_slot + 1`), and title-computed indices clamp to the
  sentinel — no title band aliases a dynamic descriptor any more
  (`scheme_b_resolves_the_old_wrong_descriptor_band_to_null`).
- The remaining exposure is the same list **re-run** without reset after
  `tables_done` + after the retirement's bury lag
  (`host::bury_lag`, 64 submissions by default) — the documented tables_done
  shortcut, warn-once logged. Within the lag it works BY DESIGN (the lag
  exists so "lists recorded and not yet sent may name them"); after it, the
  descriptor names freed memory → GPU page fault.
- **Why not null the range now (the report's `CopyDescriptorsSimple` per
  range):** nulling at release breaks the deliberate within-lag re-run
  support and, for `State::drop` releases mid-submission, replaces
  descriptors in-flight draws still read (the report's own "needs the owner's
  call"). Nulling at release is a wrong-pixels-vs-crash trade in the
  flicker direction.

Correct fix, for the owner's sign-off (needs a small cross-module change):
null the descriptor **when the retired resource is actually dropped** (in
`host::bury`), not at release. Concretely: `take_kept` retires
`(ID3D12Resource, NullOnDrop)` where `NullOnDrop` holds an owned
`ID3D12DescriptorHeap` clone + the destination CPU handle (+ raw twin) and
nulls on drop; a per-slot guard (generation counter beside `quick`/`made`,
bumped by `make_at` before the descriptor copy) prevents a later Drop from
nulling a descriptor the slot has been reused for. That closes the fault
window with zero behavior change for in-flight and within-lag readers.

## 5. Checks

- `cargo check -p victory-gpu -p victory-formats --all-targets`: clean
  (17 pre-existing warnings, none in edited files).
- `cargo test -p victory-gpu -p victory-formats --no-fail-fast`: see the
  report message for the final tallies (run after sibling churn settled).
