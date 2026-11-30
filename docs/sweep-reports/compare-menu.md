# compare-menu.rs — 2902 pristine vs OURS (.02) vs THEIRS (.05)

**File:** `crates/victory-gpu/src/host/menu.rs`
**Trees:**
- PRISTINE .02 = `victory-source-2902-pristine\VIctory-NVIDIA-2026.11.29.02`
- OURS .02 = `Desktop\VIctory-NVIDIA-2026.11.29.02`
- THEIRS .05 = `victory-source-2905\VIctory-NVIDIA-2026.11.29.05`

**Diff sizes (exact, vs pristine):**
- OURS: **+117 / −14 = 131 changed lines, 12 hunks** (matches brief)
- THEIRS: **+45 / −16 = 61 changed lines, 7 hunks** (brief said 57; the 4-line delta is hunk-boundary counting, content is as briefed)

---

## 1. THEIR changes inventory (.05)

THEIRS made **one coherent feature/UI change** — restructure the action list and add a
"SAVE AND CLOSE GAME" action. **They fixed ZERO input bugs.** All 7 hunks:

| # | Pristine lines | What |
|---|---|---|
| T1 | 52–78 | Renumber action-index constants: `PRELOAD 2→0`, `CLEAR 3→1`, `RESET 4→2`, `EXPORT 5→3`, `IMPORT 6→4` |
| T2 | 533–560 | Reorder `ACTIONS` 8→9 entries: PRELOAD, CLEAR, RESET, EXPORT, IMPORT, CLOSE, then the three save actions last. New `ABOUT_SAVE_QUIT` text block. New consts `CLOSE=5`, `SAVE_QUIT=6`, `SAVE_RESTART=7`, `SAVE_NEXT=8` |
| T3 | 1032–1050 | `about()`: replace magic `ITEMS.len()`/`ITEMS.len()+1`/`ACTIONS.len()-1` with the named consts; add `ABOUT_SAVE_QUIT` arm |
| T4 | 1517–1547 | `frame()`'s `VK_RETURN` action match: replace `0 =>`/`1 =>` with `SAVE_RESTART`/`SAVE_NEXT` names; **new `SAVE_QUIT` arm** — saves, then `TerminateProcess(GetCurrentProcess(), 0)` (Windows) / `std::process::exit(0)` fallback |
| T5 | 2025–2035 | Test: about-chain assertions updated to named consts + `ABOUT_SAVE_QUIT` assertion |

**Did they fix the input bugs?** No. None of the three:
- **Edge-memory clobber on focus flicker** — `watch_keys()` (pristine 782–805) is **untouched** in .05. The `was[i] = ours && down` bug that forgets held keys on focus flicker is still there.
- **Double-toggle race** — `frame()`'s F1/ESC toggle block (pristine 1445–1457) is **untouched**; two toggle edges in one frame batch still open+close at once.
- **Binding-capture quick-tap loss** — `Binds::heard()` (pristine 1709) still uses only per-frame `held()` snapshots; a tap between frames is still invisible.

**Whose fix is better?** On the "controls do nothing" input class: **ours is the only fix; theirs fixed nothing.** Theirs' change is orthogonal (feature work). Theirs did, however, make genuinely good maintainability changes to code ours didn't touch (see §5).

**THEIRS quality notes (2 nits):**
- `ABOUT_SAVE_QUIT` was **not added** to the `every_line_says_what_it_does` fits-check array (their line 1835 checks only `ABOUT_SAVE_RESTART, ABOUT_SAVE_NEXT, ABOUT_RESET, ABOUT_CLOSE`). The lines (41/43 chars ≤ `COLUMNS=60`, plain ASCII) are fine in practice, but the width/glyph invariant is unchecked for the new block. Small coverage gap.
- `SAVE_QUIT` acts on a **single Enter** with no confirm note (unlike PRELOAD/CLEAR/IMPORT). Its about-text warns "PROGRESS SINCE YOUR LAST GAME SAVE IS LOST", and it matches the existing design of the save lines, but it is the most destructive one-shot action in the list. Consider `CONFIRM_SAVE_QUIT` for symmetry.

## 2. OURS (.02)

Three menu-input bug fixes + test stabilization, 12 hunks, all with in-code `BUGFIX` comments:

| # | Pristine lines | What | Bug cause addressed |
|---|---|---|---|
| O1 | 732–757 | `Seen { queue, edges: [bool; 256] }` struct, `SEEN` mutex, `take_edges()`, `LISTENING: AtomicBool` | infrastructure |
| O2 | 750–766 | `settings_pad_key`: queue renamed `MENU_KEYS` → `Seen.queue` | (rename) |
| O3 | 784–802 | `watch_keys()` rewrite: `was: [bool; 256]` tracks **all 256 keys independent of the focus gate**; the gate (`ours`) now only decides whether a rising edge is *queued*; polls all keys while `LISTENING`; `whole` = "first poll after listen starts only remembers held keys" | **(a) edge-memory clobber on focus flicker** — a held key no longer looks freshly pressed on refocus; a press during a flicker is no longer dropped |
| O4 | 1411–1421 | `frame()` takes `Seen.queue` | (rename) |
| O5 | 1428–1434 | Esc while binding: `b.cancel()` (returns whether a wait ended) instead of `b.waiting.take().is_none()`; also clears `LISTENING` | correctness of (c) machinery |
| O6 | 1443–1457 | `toggled` flag: one open/close per frame's key batch; second F1/ESC toggle in the same batch is ignored | **(b) double-toggle race** — toggle edge seen twice (key bounce, stick chord on two samples) opened+closed at once, "picked up and did nothing" |
| O7 | 1666–1672 | `Drop for Binds` clears `LISTENING` | hygiene |
| O8 | 1702–1743 | `listen()` clears stale edges + arms `LISTENING`; new `cancel()`; `heard()` now ORs `take_edges()` with the `held()` snapshot diff and disarms `LISTENING` | **(c) binding-capture quick-tap loss** — a tap beginning and ending between two 80 ms frames (12 fps in-world) was invisible to `held()` snapshots; the 10 ms watcher now keeps its edge |
| O9–O12 | 1787–2292 | Tests: `ENV: Mutex<()>` serializes env-mutating tests (`gray_shadow_lift…`, `a_change_is_saved…`, `vehicle_auto_center…`) | fixes flaky `a_change_is_saved_at_once_however_the_game_was_started` (2026-11-29) |

Compile-consistency spot-checks (no build available): `AtomicBool`/`Ordering` already imported (line 29); `use std::sync::atomic::Ordering::Relaxed` already in `binds` (1688); no leftover `MENU_KEYS`; `waiting.take()` survives only inside new `cancel()`. Watcher holds the `Seen` lock across the 255-key poll (≈ sub-ms at 10 ms cadence) — negligible contention vs. the old per-push lock, not a concern.

Residual risk (minor, acknowledged trade-off): `edges` are recorded even while unfocused (by design, per the BUGFIX comment), so a key pressed in another window during a binding wait could be captured as a binding. The wait requires the menu open; acceptable.

## 3. Overlaps

**None. Zero hunks touch the same lines, and no hunk contexts collide.**
- Same function only: `fn frame()` (pristine 1411–1557). OURS edits 1411–1457 (queue take, Esc-cancel, toggle guard); THEIRS edits 1519–1547 (VK_RETURN action match). **62 pristine lines apart** — no 3-way/patch conflict even at generous context.
- Tests region: OURS 1787/1812/1941/2190; THEIRS 2025. Disjoint.
- OURS touches nothing in the constants (52–78), `ACTIONS` (533), or `about()` (1032); THEIRS touches nothing in the watcher (732–805) or `binds` (1666–1743).

## 4. Conflicts per hunk

| OURS hunk | THEIRS nearest hunk | Verdict |
|---|---|---|
| O1/O2/O3 (watcher infra + `watch_keys`, 732–805) | T1 (consts, 52–78) | no contact |
| O4 (frame queue take, 1411) | T4 (1517–1547) | same `frame()`, 100+ lines apart — clean merge |
| O5 (`b.cancel()`, 1428) | T4 | clean merge |
| O6 (`toggled`, 1443) | T4 | clean merge; **semantic note:** `toggled` guards F1/ESC only, so a double-Enter on their new `SAVE_QUIT` in one batch would run save+quit twice (idempotent — `save()` then terminate). No action needed |
| O7/O8 (`binds`, 1666–1743) | none | no contact |
| O9–O12 (test ENV mutex, 1787–2292) | T5 (2025) | clean merge; T5's test doesn't mutate env, so it needs no ENV guard |

**Semantic interactions checked:** their renumbered consts (`PRELOAD`=0 … `IMPORT`=4) are referenced only via named consts in their own hunks; our code never hardcodes action indices. Their `_ =>` close catch-all still covers `CLOSE=5`. Their test at 2244 (`at: ITEMS.len() + IMPORT`) follows the const and stays correct after renumbering. **No silent-behavior landmines in either direction.**

## 5. THEIR WINS (take these)

1. **Named action-index constants** (`CLOSE`, `SAVE_QUIT`, `SAVE_RESTART`, `SAVE_NEXT`) and removal of magic `0 =>` / `1 =>` / `ACTIONS.len() - 1` in `about()`, the `VK_RETURN` match, and the about-test. Our tree still has the fragile literals. Pure maintainability win — take wholesale.
2. **"SAVE AND CLOSE GAME" action + `ABOUT_SAVE_QUIT`** with an explicit "progress since your last game save is lost" warning — a real feature we don't have (the game previously had no save-and-quit path from the menu).
3. **Action ordering**: the three save actions grouped last (after CLOSE) reads better than interleaving them first; arguably less risk of accidental activation while arrowing. UX preference, but reasonable.
4. Their about()/match refactor is the natural base for future action additions.

Only caveats when taking: add `ABOUT_SAVE_QUIT` to their fits-check array (their nit), and consider a confirm note for `SAVE_QUIT` (their nit).

## 6. VERDICT + merged keep-list

**VERDICT: Complementary, zero conflicts. OURS is strictly better on the input-bug class —
THEIRS fixed none of the three "controls do nothing" causes. THEIRS is strictly better on
action-list maintainability and adds one wanted feature. Merge both, in full; nothing in
either diff needs to be dropped. Apply OURS as the base (input correctness is the reported
bug class), then layer THEIRS's action-list restructure on top.**

### Merged keep-list (apply order)

**Keep from OURS (all of it — do not drop any):**
1. `Seen`/`SEEN`/`take_edges()`/`LISTENING` infra (O1) + queue rename (O2, O4)
2. `watch_keys()` rewrite: edge memory decoupled from the focus gate, 256-key `was`, `whole` first-poll rule (O3) — **fixes cause (a)**
3. `frame()` `toggled` one-toggle-per-batch guard (O6) — **fixes cause (b)**
4. `Binds::listen()/cancel()/heard()` edge consumption + `Drop` hygiene (O5, O7, O8) — **fixes cause (c)**
5. Test `ENV` mutex + three `env()` guards (O9–O12) — fixes the known flaky test

**Keep from THEIRS (all of it, plus 2 small additions):**
6. Constant renumbering (T1) and `ACTIONS` 9-entry reorder + `ABOUT_SAVE_QUIT` + `CLOSE/SAVE_QUIT/SAVE_RESTART/SAVE_NEXT` consts (T2)
7. `about()` named-const refactor + `ABOUT_SAVE_QUIT` arm (T3)
8. `VK_RETURN` match named arms + `SAVE_QUIT` arm (T4) — **plus:** wrap its exit in a confirm note (`CONFIRM_SAVE_QUIT`) if parity with PRELOAD/CLEAR is wanted
9. Test updates for the new indices + `ABOUT_SAVE_QUIT` assertion (T5) — **plus:** add `ABOUT_SAVE_QUIT` to the `every_line_says_what_it_does` fits-check array

**Drop:** nothing.

**Merge mechanics:** 3-way merge is trivial (all hunks disjoint; the only shared function has a
62-line gap between the two edit regions). If applying by patch, apply OURS first, then THEIRS;
both apply cleanly against pristine and against each other.
