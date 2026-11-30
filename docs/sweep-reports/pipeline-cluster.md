# Victory pipeline cluster — bug hunt + perf hunt

Source root: `C:\Users\green\Desktop\VIctory-NVIDIA-2026.11.29.02`
Owned exclusively: `crates\victory-gpu\src\pipeline\` (7 files:
`make.rs` 2,319 ln, `library.rs` 1,763 ln, `host.rs` 2,922 ln, `known.rs` 691 ln,
`samplers.rs` 324 ln, `refused.rs` 326 ln, `loose_trace.rs` 345 ln)

## Fixes made (4)

### 1. `make.rs` `wait()` — shared frame budget re-armed by stale-frame waits
`// BUGFIX: (confidence high)` — `make.rs` ~line 1014 (reservation) and the
give-back block at the end of `wait()`.

The per-frame shared wait budget (`SPENT`, default 500 ms over all recording
threads) reset its accounting on *any* frame-number change
(`if spent.0 != frame { *spent = (frame, ZERO) }`). A thread that read
`crate::frame::current()` just before the frame ticked and reached the lock
just after ("delayed wait of an older frame") wiped whatever the new frame had
already spent/waited and handed out the **whole budget again**, and every
subsequent wait of the new frame reset it again. Each frame-edge interleaving
re-armed the budget, so the "≤ 500 ms of waiting per frame" bound leaked and
frames grew 200–900 ms during bursts of pipeline making — exactly the suspect
class. This is the same hazard the compute budget already guards against
(`compute_time_for_frame`: "A delayed request or completion must leave a newer
frame's budget intact"); `wait()` was left inconsistent with it.

Fix: only a **newer** frame begins a budget (`spent.0 == u64::MAX || frame >
spent.0`); a delayed older-frame wait counts against the newest frame's budget
(the frame its waiting holds up), and the give-back books against that same
frame number. Bounded sum of waiting per frame is now held across frame edges.

### 2. `make.rs` `slow_limit()` / `quiet_slow_limit()` — limit computed vs the wrong worker count
`// BUGFIX: (confidence high)` — `make.rs` ~1155, ~1219, new `making_workers()`
at ~1625; `workers()` now spawns exactly `making_workers()`.

The "quarter of the workers" cold slow-list limit was
`(worker_count(None, processors) / 4).max(1)` — an *estimate* that ignored
`VICTORY_PIPELINE_WORKERS` and the limited-RAM worker count
(`worker_count_for(..., limited_host_ram())` = ¾ procs clamped 2..8). The
16-vs-8 bug is still present in this tree in variant form: a limited-RAM run of
**8** workers got a cold limit of 4 (half its workers, not a quarter), and a
run asking for 32 workers got a quarter of 16. `quiet_slow_limit()`'s "all"
and "3/4" used the same wrong estimate. Both now use `making_workers()`, the
same function `workers()` spawns from.

### 3. `make.rs` `keep_free()` — clamp cached before the worker count exists
`// BUGFIX: (confidence high for the stale clamp, medium that it bites)` —
`make.rs` ~1195.

`VICTORY_PIPELINE_KEEP_FREE=n` was clamped to `GENERAL_WORKERS - 1` *inside*
the `OnceLock` init. A first call before `workers()` stores `GENERAL_WORKERS`
(a test touching `Queue::pop`, or a worker-spawn failure) cached `0` for the
whole run: early/slow creates then held every worker again — precisely the
starvation `keep_free` exists to prevent. The clamp is now taken per call
(cheap atomic), the env value stays cached.

### 4. `host.rs` `code_bytes` — whole-DXIL copies per pipeline name
`// PERF: (confidence high)` — `host.rs` ~1108, four `library::name` call sites.

Every pipeline made *or loaded* hashed its name over **copies** of the full
DXIL (`code_bytes(..).to_vec()`, twice per graphics pipeline, up to
`gs` too). At a world's 1,200 creates / a library's 2,300 loads that is
hundreds of MB to GBs of allocation + memcpy per burst. `code_bytes` now
returns the borrowed `&[u8]` (the translation's own bytes, alive for the
call); `library::name` only reads them for the BLAKE3. Names are unchanged.

## Known suspects — verification results

1. **Async worker pool (make.rs)** — 2–16 (+2 screen +N asked) workers at
   `THREAD_PRIORITY_LOWEST`, with the `boost()` machinery raising the maker to
   `THREAD_PRIORITY_NORMAL` while a draw waits (SeqCst maker/waiters words,
   `OpenThread`/`SetThreadPriority`), `keep_off_the_frames_cores` for general
   workers, `VICTORY_PIPELINE_KEEP_FREE`, `VICTORY_COMPUTE_KEEP`,
   `VICTORY_PIPELINE_ASKED_WORKERS`, dedicated screen workers. Starvation
   mitigations are present and coherent; no refcount/counter leak found in the
   queue bookkeeping (`slow_now`/`unasked_now`/`early_compute_now`/
   `compute_now`/`WAITING` all balance under `defer()`/panic paths —
   `make_with` catches build panics and still settles the queue entry).
   Remaining design limit (unchanged, documented in-file): a dropped dispatch
   may never be drawn again; mitigated by `compute_waits_most` (3 s) and the
   screen/character budgets.
2. **Per-frame 500 ms shared wait budget / 200–900 ms frames** — real bug found
   and fixed (fix #1 above). The `dropped-when-not-ready` policy itself is
   consistent: graphics draws are re-drawn next frame, drops are counted
   (`dropped_draws`, `most_dropped` ordering), screen passes get 10 s and
   `screen_wait_once`.
3. **library.rs re-serialization stalls / STORE_LATER / root signature /
   GetCachedBlob** —
   - `VICTORY_LIBRARY_STORE_LATER` **is here**, on by default (`store_later()`):
     a PSO made during a save is handed to waiters at once and stored after.
   - Whole-library Serialize stalls are further bounded by size-scaled
     intervals (`save_every_for`: 20 s per 256 MB, 6 min at 4.78 GB),
     `save_while_busy` (180 s in a burst), `save_after_loads` /
     `save_quiet_ms`, and the pressured-RAM 600 s interval. Remaining stall
     window: the *drained* save and the exit save serialize synchronously on a
     worker / the exit thread; mitigations chosen by env. Not a bug.
   - Root-signature serialize+create per pipeline: **already cached in this
     tree** (`host.rs` `ROOT_SIGNATURES`, `root_sig_key` over device raw ptr +
     flags + all params + all 13 sampler words, `CachedRootSig` keeping the
     device alive against pointer reuse; `VICTORY_ROOT_CACHE=0` opt-out).
     Concurrent misses double-create then converge on `or_insert_with` —
     harmless. Note: the `D3D12_ROOT_PARAMETER_TYPE_CBV`-visibility duplicate
     layouts hash distinctly — correct.
   - `GetCachedBlob` still unused (all files). Design note: per-PSO driver
     blobs via `ID3D12PipelineState::GetCachedBlob` would let a save write only
     *new* pipelines instead of serializing the whole multi-GB library each
     time — the single biggest remaining save cost. Out of scope to implement
     safely here; flagged for the library owner.
4. **known.rs book (88k) + warm()** — append-only `known-shaders.bin` /
   `known-pipelines.bin` with torn-tail truncation on read; `scan_records`
   bounds-checks every length before allocation (no unchecked alloc from a
   corrupted length — the poisoned-cache concern is handled); entry encoding
   round-trips (`GraphicsState::put/get`). Dedup by 128-bit key id and 32-byte
   container hash. `warm()` (`library::OPENED == 2`) and `serving()` gating the
   slow limit are consistent. **"Marks keyed by exe path (re-warm per build)"
   are NOT in my files** — the nearest exes-keyed logic is `host/menu.rs` and
   the `victory warm` tooling outside this directory; the book itself keys by
   pipeline key only. Prewarm bookkeeping: `note_used`/`wanted_early`/`early_keys`
   verified; `PREFETCHED` keeps one `Arc<Pending>` per early key for the run
   (documented trade-off, holds shader Arcs which are deduped globally by
   `pipeline::shader`).

## Other findings (noted, not fixed)

- **known.rs cross-run race (low likelihood):** book appends every 2 s do not
  take the `host-pipelines.lock` writer lock; with two runs sharing one cache
  folder, a startup `read()` truncation ("a torn end is cut off") can chop a
  concurrent `write_all` of the other run mid-record. Fix would be wrapping
  book append+truncate in `library::writer`; changed locking semantics across
  runs, so left to the owner.
- **`pipeline.rs` `shader()` (not my file):** dedup map is keyed by container
  hash only, not (stage, hash): the same container bytes registered under two
  stages returns the first stage's `Shader` (wrong `stage` field). Practically
  impossible (one entry point per container) but worth a key fix.
- **Refcount retention by design:** `LIVE`/`LATER` hold PSO clones until
  `compact()`, `PREFETCHED` holds `Arc<Pending>` for the run,
  `samplers::Made.kept` holds root signatures forever (keeps the driver's
  sampler table stable). Not leaks, but they pin driver memory all run —
  `compact()`'s `COMPACT_LEAST = 1000` guard prevents menu-run damage.
- **`Pending::key` and `library::name`** truncate BLAKE3 to 128 bits
  (32 hex): collision risk negligible; `same_name`'s 64-lock striping may
  serialize unrelated names occasionally — harmless.
- Cosmetic: `screen_dropped` for *character* pipelines is set in `wait()` but
  `screen_drawn()` only resets for `p.screen`, so later drops of a character
  pipeline are not re-logged. Logging only.
- `hashes()`/`missing()` (diagnostics) rebuild Strings per call — diagnostics
  only.

## Failing tests (both outside this cluster — fixes belong to other agents)

1. `shader_cache::tests::every_switch_of_the_translator_is_in_the_key` —
   fails at `shader_cache.rs:982`:
   `VICTORY_SCALAR_SPLITS is not read by the translator any more`.
   **Fix for the shader_cache owner:** delete `"VICTORY_SCALAR_SPLITS"` from
   the `KEYED` list at `shader_cache.rs:52` (the translator's `SWITCHES` no
   longer contains it). Nothing in `pipeline/` keys on it.
2. `host::menu::tests::a_change_is_saved_at_once_however_the_game_was_started`
   — `menu.rs:1957` expects `"SAVED. APPLIES WHEN VICTORY.EXE STARTS THE GAME"`
   but the code (`menu.rs:1220/1224`) picks the other branch when
   `own_command` is false in the test environment. Menu cluster's call.

The other named suspect, `shared_scratch` (`host::card_steps.rs`), **passes**
in this run (`shared_scratch_eliminates_flight_settle_end_to_end ... ok`, and
the plan/record test is not in the failure list).

Interfaces noted for the shader_cache agent: `shader_cache::translation()`
(fingerprint input via `known::fingerprint`), `linked_shader`/`MeshLink` (mesh
pipeline creation), `use_shader_cache` (folder plumbing). The pipeline library
name derives from translated DXIL + root blob + graphics state, so any
translator-key fix automatically invalidates library entries correctly.

## Validation

- `cargo check -p victory-gpu`: **clean** (EXIT=0, only pre-existing warnings
  in other clusters' files; the `worker_count` dead-code warning my change
  could have introduced was removed by scoping it `#[cfg(test)]`).
- `cargo test -p victory-gpu`: **913 passed, 2 failed, 60 ignored** (70 s).
  The 2 failures are the ones above (shader_cache + host::menu), both outside
  `pipeline/`. All `pipeline::*` tests pass, including `make.rs`'s queue,
  budget, settle/defer and priority-boost tests.
- A later re-check series was blocked by **concurrent edits in other
  clusters' files**, in sequence: `victory-shader/src/structure.rs:345`
  (`break false` in a `for` loop), `victory-shader` E0382, then
  `victory-gpu/src/list.rs:4529` (unbalanced `}`), then `shader_cache.rs` /
  `streamline/probe/fg.rs` (`Noted` field mismatch). None are our errors and
  none were touched by us. The green check + full test run above include all
  of this cluster's code changes; only `// BUGFIX:`/`// PERF:` comment markers
  were edited afterwards.

---

# CRASH #3 FOLLOW-UP (device removed 0x887A0006, run of the 947 MB save)

Evidence: `saved 947722490 bytes, renamed over the library's file` (T-40 s);
three `made [mesh .., pixel ..(-mask)] ... (the library did not load it:
0x80070057)` (T-7 s); device removed (DXGI_ERROR_DEVICE_HUNG) at T.

## Q1 — why a freshly saved 947 MB library fails to load entries (root cause)

`0x80070057` is **E_INVALIDARG = "found, but the stored description does not
match the description the name is made from"** (an absent name answers
`DXGI_ERROR_NOT_FOUND`). Same name ⇒ same desc is guaranteed *within* one
binary: the library name is BLAKE3 over the root-signature blob, the
translated code, and `GraphicsState::describe()` — which covers every field
of the PSO desc/stream (verified field-by-field for compute, graphics,
rect-GS, depth-bounds and mesh streams). So a found-but-mismatched entry was
**stored by a save whose bytes did not survive intact**:

1. **The save/serialize races in-flight loads.** The host's single documented
   thread-safety caveat is that *"a load may change that pipeline's entry"*
   (`same_name`, library.rs). `save()` deliberately let loads proceed during
   `Serialize` ("loads go on"): the serialise then reads an entry as the
   runtime mutates it and writes a **torn entry** — name region intact
   (found), description garbled (E_INVALIDARG on every later load), or
   payload (driver machine code) garbled. The exit save (`finish`) is the
   worst case (shutdown loads still in flight). The code's own measurement
   says the overlap is pathological anyway: **a serialise beside loads took
   20.8 s for 26 MB; one between loads took 35 ms.**
2. **Once torn, every save re-propagates it**: the in-memory library is
   parsed from the file at open (per-entry validation happens at *load*, so
   `CreatePipelineLibrary` accepts a torn file) and every later save writes
   those entries out again — the "run 77 saved from such pages was refused by
   run 78" pattern from the module docs, now in its torn-entry form.
3. The **device hang** is the tail of the same file: an entry torn in its
   *payload* while its description survives passes the load check and is
   handed to the driver as machine code → "invalid command" →
   `DXGI_ERROR_DEVICE_HUNG` (0x887A0006). The three E_INVALIDARGs are the
   detected siblings of the undetected one that hung the GPU.

Ruled out: "-mask" desc drift (the mask twin's name is derived from its own
translated code and its desc from the cloned state — deterministic);
preload-vs-play drift (a name/desc drift changes the name, giving NOT_FOUND,
not E_INVALIDARG); "saved while pipelines in flight" in the sense of partial
stores (StorePipeline is synchronous — entries are complete; the race is
*loads mutating entries during the serialise*).

## Q2 — when is the mid-run 947 MB save "quiet" decided

`VICTORY_LIBRARY_STORE_LATER` does **not** defer saves; it defers *stores*
(a PSO made while a save writes is handed to waiters at once and stored
after the save). Save cadence is separate and mid-play saves are by design:
`save_while_busy` (≥ `VICTORY_LIBRARY_SAVE_BUSY_S`, default 180 s, in a
burst), `save()`'s `save_every` (20 s per 256 MB — ~74 s floor at 947 MB),
the queue-drained save and the exit save. The two "quiet" gates are both
**opt-in**: `VICTORY_LIBRARY_SAVE_AFTER_LOADS=1` (skip while a load runs)
and `VICTORY_LIBRARY_SAVE_QUIET=ms`. So a 947 MB serialise + rename during
play is expected behaviour at the configured cadence; the hazard was not the
timing but the serialise overlapping loads (fixed below) — and the write
rate is already throttled to ~13 MB/s average and to 600 s under residency
pressure. Recommendation kept as-is (making `SAVE_AFTER_LOADS` the default
would re-lose whole cold bursts on a crash; with loads now held during the
serialise the stall itself is bounded to the 35 ms-class).

## Fixes landed (this cluster's files)

1. **`library.rs hold_for_save()` — BUGFIX (confidence medium-high): now ON
   by default** (`VICTORY_LIBRARY_LOAD_HOLD=0` restores). Loads wait while a
   save serialises (the `library.saving` write lock already spans
   GetSerializedSize+Serialize), which removes the load-mutates-entry-during-
   serialise race *and* makes the serialise the fast 35 ms kind. This is the
   root-cause fix for the torn entries.
2. **`library.rs` bad-entry memory — BUGFIX (confidence high), fix (a).**
   Discriminator without error-code guessing: `pipeline()` only stores what a
   *failed load* had to make, so a `StorePipeline` refusal ("already exists")
   for a name **this run did not store itself** proves the library holds an
   entry it will not load. Such names go in `BAD` (logged once, with names)
   and are never looked up nor stored again this run — no repeated 860 ms
   recompiles behind futile loads, no repeated E_INVALIDARGs. Duplicate
   creates of a name this run stored (`OURS`) are correctly not marked.
3. **`library.rs` poison guard — BUGFIX (confidence medium), fix (b).** At
   `BAD_LIMIT = 4` distinct bad entries the library is taken for torn:
   nothing more is loaded from or stored in it this run, saves stop (no
   propagation), and at `finish()` the file is **set aside** as
   `host-pipelines.bad` (plus `host-pipelines.next`), never deleted — the
   next run starts with an empty library (the driver's own disk cache and
   `victory warm` cover the recompiles) instead of running machine code out
   of a torn file. `VICTORY_LIBRARY_LOADS=never` is exempt (that mode's
   stores are refused by design).
4. **`known.rs` book keeps the mask bit — BUGFIX (confidence medium), fix
   (Q4).** Entry stage byte gains 0x80 for `Shader::masked` twins; `parse`
   reconstructs `shader(..).masked()`. Before, a mask twin — which **shares
   its container** with its original — round-tripped through the book as the
   *unmasked* shader, so its pipeline's key never matched the title's masked
   key and it was never prewarmed. Old files read unchanged (bit clear);
   old builds skip the few new-marked entries harmlessly (parse returns
   None for them). Test added: `a_masked_twin_comes_back_masked`.

Fix (c) "serialize only entries known complete": stores are synchronous, so
entries *are* complete; the in-flight mutation is on the load side — covered
by fix 1 (loads held during the serialise).

## Q4 — the "-mask" variants

`Shader::masked()` (pipeline.rs) makes a pixel twin translated under the
console's sample mask (`host_shader_masked`), hash `"{orig}-mask"`, same
container. Findings:

- **They are never prewarmed.** The masked `Pending` is created lazily at
  the first masked draw (`host_pipeline_masked`) **without** `adopt`,
  `known::note` or `make::early` — it never enters the book, so
  `recipes`/prefetch can never prepare it and its first use is always a
  driver compile at draw time. That is why the slow compiles before death
  cluster on mask variants: they are the pipeline class that is *always*
  cold, and they are first met mid-gameplay (the mesh+(-mask) entries in the
  evidence are exactly that). The book-side half is fixed (fix 4 above);
  the call-site half needs **pipeline.rs** (not this cluster's file):
  `host_pipeline_masked` should `make::adopt(make::Pending::new(...))` the
  twin, call `known::note(twin.key(), &shaders, ..)` and `make::early(&twin)`
  as `hand_out` does for the original.
- Naming is sound: the twin's library name derives from its own translated
  code (and linked mesh signature), so masked/unmasked entries cannot
  collide, and where `host_shader_masked` output equals the plain
  translation they share a name *and* a desc (consistent).
- `Pending::key` distinguishes twins (`-mask` is part of the hash) — no
  title-key collision.

## Validation (follow-up)

- `cargo check -p victory-gpu`: clean (EXIT=0; remaining warnings pre-existing
  in other clusters' files).
- `cargo test -p victory-gpu`: **924 passed, 0 failed, 60 ignored** (final
  run). One intermediate run showed 2 failures in `host/uav_pool.rs` and
  `watch.rs` — other clusters' files being edited live (line numbers shifted
  between runs); both green again. The two failures of the previous sweep
  (`every_switch_of_the_translator_is_in_the_key`,
  `a_change_is_saved_at_once_however_the_game_was_started`) have been fixed
  by their owners in the meantime.

---

# REWRITE: the verified pipeline store ("the vault") � iron rule implemented

Order: "an entry that cannot prove its identity never reaches the driver."
The opaque `ID3D12PipelineLibrary` is **deleted** � it was the only path by
which file bytes became machine code, and its entries cannot be inspected,
so they cannot be proven. Replaced by a content-addressed, self-verifying
record store in `pipeline/library.rs` (+ `known.rs` visibility, `host.rs`
call sites).

## Design (and the proof chain)

- **Identity.** `Recipe { kind, root, code[], state, twin }`; the key is
  BLAKE3 over exactly the bytes a PSO desc is built from: the serialized
  root signature, every code blob (vs/mesh, ps, generated rect-GS, the
  *linked* mesh/pixel forms), the **full `GraphicsState::put` binary
  serialization** (every blend/raster/depth/target/input field), and the
  static samplers' primed places. `host_blend`, the topology mapping and
  the depth-bounds form are pure functions of these, so the key commits to
  the whole desc. The key is computed *inside* the store path � caller
  drift is impossible.
- **Payload.** Record = `VPSO|ver|key16|cached|blake3(all)`, one file per
  key, written staging+rename (atomic; also *replaces* a torn record �
  see warm.rs lesson below). Served only if the checksum holds AND the
  record's key equals its filename AND the caller's re-derived key. Torn
  anywhere, cut at any length, stretched, or misfiled => discarded,
  marked bad, pipeline made fresh.
- **Driver-side proof.** What the driver gets is a `CachedPSO`
  (`D3D12_CACHED_PIPELINE_STATE`) blob that the driver itself produced
  (`GetCachedBlob` of a live PSO) and re-validates against the desc at
  create (refusal => fresh compile fallback). Machine code can only come
  from a fresh compile or the driver's own round-trip of one.
- **-mask twins:** no disk this pass (`VICTORY_LIBRARY_TWINS=1`
  re-enables); in-run records still serve them.
- **`VICTORY_LIBRARY=0`:** no persistence at all (driver cache + in-run
  makes + in-process record map). Default ON.
- **Kept:** bad-entry memory + poison guard (now on proof failures; 4 =>
  poisoned => folder set aside as `host-pipelines.bad` at exit), the early
  and slow lists, `write_atomically`, the prune-at-exit policy
  (`VICTORY_LIBRARY_KEEP_MB`). `hold_for_save`, `store_later`, `same_name`,
  `shards`, `serialise`, the mapped-file machinery: **subsumed** � there is
  no serialise left to race; records are written whole and atomic.

## Regression tests (new, green)

`a_torn_entry_never_reaches_the_driver` (the required one: every single
byte of a record flipped at every offset, every truncation, a stretch, and
a misfiled record � none ever verifies; through `pipeline_in`, a torn
record's blob is never handed to create), `a_torn_record_is_discarded_and_
the_pipeline_made_fresh` (bad-entry memory: not re-read even when restored
whole), `a_mask_twin_is_made_fresh_this_pass`, `names_change_with_what_
goes_into_the_pipeline`, `primed_static_samplers_keep_the_store_under_
their_places`, prune policy, atomic writes.

## .05 drop review (READ-FIRST mandate)

- **`safecopy.rs` (858 ln, read fully): ORTHOGONAL.** Fault-tolerant
  *title-memory* copies (`rep movsb` + SEH via `crate::watch`), the
  35k-kernel-copies-a-frame problem. It cannot verify file records and is
  not a torn-save fix; nothing to adopt. (It exists in .02 too � not new.)
- **`warm.rs` (575 ln, read fully):** upstream's change is warm bookkeeping
  (fingerprints, `warm-bad.txt` quarantine, `--used`, `VICTORY_WARM_
  SHARED`/`fill_library`). It does NOT fix torn saves � and its
  `fill_library` **demonstrates the laundering hole**: a torn entry that
  fails to load is recompiled, but `StorePipeline` refuses to replace the
  existing name, so the torn entry persisted in the file for ever. The
  vault's per-entry rename-over is exactly the missing property (self-
  healing). **Compatibility item for warm's owner:** `library_there`
  checks `host-pipelines.bin` via `is_file()`; the vault is the directory
  `host-pipelines/` � that check must accept it (one line) or shared marks
  will never be trusted again.
- **`host/send.rs` (glance):** submission-side upload copies (stale
  CPU-side reads across submissions). Orthogonal.
- **.05 `pipeline/` is byte-identical to the .02 baseline** � upstream did
  not touch the library; no conflict, my rewrite supersedes.

## Validation

- `cargo check -p victory-gpu`: clean (EXIT=0; only pre-existing warnings
  in other clusters' files).
- `cargo test -p victory-gpu`: **926 passed, 0 failed, 60 ignored** (one
  intermediate run hit the known-flaky `host::uav_pool` test in another
  cluster's live-edited file; green on re-run). The `host::trail` removal-
  report test stays green: `removal_note` keeps its "pipeline library: "
  prefix.
