# victory-loader / victory-pe — bug hunt + perf hunt

Source: `crates\victory-loader\` (21 files) and `crates\victory-pe\` (4 files).
Date: 2026-11-29 (run 2902). All changes are in these two crates only.

Build: `cargo check -p victory-loader -p victory-pe` — clean (one pre-existing
dead-code warning for `unwind_copy`, used under `--features diagnostics`; the
feature build is clean too).
Tests: `cargo test -p victory-loader -p victory-pe` — **117 passed, 0 failed**
(victory-loader: 77 unit + 2 `load_probe` + 2 `title_dlls`; victory-pe: 36 unit;
0 doc-tests). Stable over 4 consecutive runs.

---

## Bugs fixed

### 1. `tls.rs::redirect` — OOB reads/writes on a corrupt PE TLS directory (HIGH)
The TLS directory's `AddressOfIndex` was read and then **written through** with
no bounds check: a corrupt header could point it anywhere in the address space
(`index_at.write(0)` = wild 4-byte write at load). The directory itself
(`base + directory_rva + 24`) was also read unvalidated. Now both must lie
inside `base..base+size_of_image`, else the load bails with a clear error.
`// BUGFIX:` (high confidence — the old code was a straight unvalidated
dereference of a file-controlled VA).

Also in the same loop:
* An executable section with `virtual_size == 0` made `VirtualProtect(start, 0)`
  fail and **bail the whole load**; zero-length sections are now skipped.
* The scan extent is now clamped to the mapped image (a corrupt `rva +
  virtual_size` past `size_of_image` previously produced a slice over memory
  that is not the image's, and `VirtualProtect`+scan over foreign memory), and
  extended to `max(virtual_size, file_size)` so code mapped past the virtual
  size is scanned too.

### 2. `crash.rs::clzero` — nested access violation inside the handler (HIGH)
The single-line and both loop forms zeroed 64-byte lines with **blind writes**.
This file only runs where `console_insn::emulate` declined the clzero — which
is exactly the "memory is not there" case — so the write faulted *inside the
vectored handler*: the process died on a second-chance AV naming our own
zeroing code, instead of the documented "the exception stays the title's"
(`console_insn::zero_through_fault`'s contract). New `writable_lines(from, to)`
(one `VirtualQuery` per region, asked once per loop before anything is written
or a register changes) refuses with `false`, so the exception continues to the
title's handlers. `// BUGFIX:` (high confidence; the double-fault path was
reachable from the free-memory case every run).

### 3. `console_insn.rs` — the `mov`-form `clzero` loop: one exception per cache
line, forever (PERF/bug class; HIGH value)
The loop `mov rax, a; add a, 0x40; clzero; cmp a, b; jb top` is not
`ConsoleOnly::ClzeroLoop` (that only matches `clzero`-first), so
`console_insn::emulate` — which the vectored handler calls *first* — degraded it
to single-line emulation: **one exception per 64-byte line for the life of the
process**. `crash.rs::clzero` already had whole-loop emulation for this form
(its doc says "the two loops compilers build… done whole in one exception") but
is shadowed by the handler ordering, so it never ran. New
`clzero_mov_form` runs the whole loop in one exception — lines, `rax`, the
cursor and the flags exactly as the loop's last pass leaves them (verified
against `crash::clzero`'s pass-by-pass semantics), the same region-by-region
zeroing and 2 GiB cap as `ClzeroLoop`, partial completion resuming at the
clzero. `// BUGFIX/PERF:` (high confidence — pinned by the new
`the_mov_form_of_a_clzero_loop_is_run_whole` test on any CPU, and
`crash::tests::clzero_loops_end_like_their_last_pass` end-to-end).

### 4. `heap_sites.rs::link_call` — wrong link value for a store of `esp`
The value register is read after the stub's frame setup (`push rbp; mov rbp,
rsp; …; and rsp, -32`), so a `mov [m], esp` link store passed the stub's own
stack pointer to `link()`. `esp` (source == 4) is now refused like `rdx`/`rbp`
address registers (the site is then not hooked — safe). The two real table rows
(`mov [r14], ebp`, `mov [rbx], ebp`) are unaffected. `// BUGFIX:` (medium
confidence — latent, no current table row triggers it).

### 5. `write_sites.rs::apply` — offset overflow from the sites file
`offset + 16 > size` overflowed on a huge hex offset (debug: panic at boot;
release: wraps past the check and `read_unaligned` at a wild address). Now
`offset.checked_add(16)`. `// BUGFIX:` (high confidence).

### 6. `tls.rs::thunks` — TLS index overflow
`index * 8` overflowed for a corrupt index (debug panic; release: wrong
displacement). Now `wrapping_mul(8)`. Related hardening: the index pointer is
bounds-checked (bug #1). `// BUGFIX:` (high confidence, low practical risk).

## Performance work

### 7. `tls.rs::patch` — the boot-time .text scan (HIGH)
The scan that finds the 53,246 `mov r64, gs:[0x58]` loads walked **one byte at
a time** over every executable section (~100 MB per boot). Since every rewritten
instruction starts with `0x65`, `prefix_at` now skips 8 bytes per step
(xor/haszero word test in safe Rust, false positives re-checked byte-by-byte;
zero bytes can never be missed). Equivalence pinned by
`the_scan_finds_the_first_byte_of_a_load_wherever_a_plain_scan_would` (200
buffers, every start offset, 0x65-dense and random). Expected several-x on the
scan (~hundreds of ms → tens). `// PERF:` (high confidence — behaviour
identical, tested).

### 8. `console_insn.rs::emulate` — locked "logged once" list (MEDIUM)
Every emulated instruction took a `Mutex<Vec<Discriminant>>` just for the
"log once per kind" line — on the exception hot path (unpatched `rdpru` polls
and refused patches run this thousands of times a second, across threads).
Replaced with one `AtomicU64` bit per kind (`seen_bit`); identical logging
semantics. `// PERF:` (high confidence).

### 9. `crash.rs::report` — first-chance report noise (MEDIUM)
Every first-chance FATAL exception printed a full register dump + 40-frame
unwind + per-frame `GetModuleFileNameW`, even when a handler (ntdll probes,
title SEH) always takes it. Now: the first 8 reports per (code, place) print
whole, then one per power-of-two with "(seen N times)"; **unhandled** reports
(`report_unhandled`, the ones that end the process) are always printed whole.
`// PERF:` (medium confidence — deliberate diagnostics change; first
occurrences are never suppressed).

## Tests added / test race fixed
* `tls.rs::the_scan_finds_the_first_byte_of_a_load_wherever_a_plain_scan_would`
* `console_insn.rs::the_mov_form_of_a_clzero_loop_is_run_whole`
* Fixed a pre-existing flaky race in
  `clzero_on_a_guarded_line_goes_through_the_guard`: its "free memory" probe
  used a just-`VirtualFree`d page; a parallel test's `VirtualAlloc` was handed
  that address, the clzero zeroed the other test's `0xcc` (breaking
  `a_breakpoint_is_reported_with_its_bytes`) and returned -1 (breaking its own
  assert). The probe now uses the middle of a ≥1 GiB free address span
  (`free_spot`). Reproduced deterministically once under parallel `cargo test`;
  both symptoms match the reuse mechanism exactly.

## Reviewed clean (no changes)
`windows.rs` (import binding, slot writes, DLL-name containment all checked),
`threads.rs`, `callhook.rs`, `thunks.rs`, `publish.rs`, `prepare.rs`,
`frame_rate.rs` (math matches the title's; hash-gated all-or-nothing patching),
`heap_sites::hooked/stub_with/apply/apply_pools` (register allocation re-derived
— scratch regs never collide with the store's source/address; window and span
bounds checked before any write), `frame_users.rs`/`pool_users.rs`/`descriptor_sites.rs`
data tables (consistent with the recipes; `every_site_of_the_tables_has_a_stub`
gates them), `console_insn_decode.rs` (ported decoder; bounds-safe),
`stacks.rs`/`profile.rs`, and all of `victory-pe` (checked arithmetic
everywhere, hostile-header tests).

## Known gaps / follow-ups (not changed)
* **Patch-refused sites stay exception-per-execution**: waits/sse4a/clzero loops
  crossing a 16-byte word cannot be atomically replaced and are emulated every
  time. The `mov`-form clzero loop is now batched but still not converted to a
  store stub (a `clzero_stub` variant over `clzero; cmp; jb` is the follow-up;
  needs the same16-byte-word placement as `patch_clzero`).
* `console_insn`'s `clwb` NOP-fill patches multi-byte instructions with
  non-atomic stores (same accepted cross-modify risk class as the
  `cmpxchg16b` path, slightly wider window). Low priority.
* `tls::patch` is a byte-pattern match, not a decode (documented upstream:
  verified against a full disassembly of the shipping title).
* `victory-pe::parse_exports` silently truncates `address.wrapping_sub(base)`
  for malformed export tables (garbage RVA instead of an error); nothing here
  dereferences it unchecked, left as-is.
* `frame_rate.rs` doc comments contain mojibake (`â†'` for `→`); cosmetic.

## Confidence legend
Bug #1/#2/#5/#6 and perf #7/#8: high (mechanical, tested). Bug #3: high (new
test + existing end-to-end loop tests). Bug #4: medium (latent). Perf #9:
medium (behaviour trade-off, documented in code).
