//! PERF: a texture resolution ceiling tied to the output resolution.
//!
//! The title's assets are 4K-authored (3840x2160 and up); the output is
//! 2560x1440. Uploading every mip stores up to 2.25x the texels the screen
//! can resolve for a close-up, far more for a smaller screen footprint,
//! which starves texture streaming on a card over budget. Here each title
//! texture keeps only the levels the output can resolve: the sharpest kept
//! level of a `width x height` chain is [`first_kept`], the first level at
//! or below the output's longest side (a 3840x2160 texture at 2560x1440
//! keeps from its 1920x1080 level on: "1080p-class upscaled to 1440p" by
//! the hardware sampler, which is accepted).
//!
//! The ceiling is a lower bound on [`crate::resource::base_level`]: a host
//! copy begins at that level whether or not a view asks for more, so the
//! sharper levels are never read, detiled, uploaded or kept, and
//! [`crate::resource::want_level`] cannot grow a copy back to them. That
//! is the LOD guard too: a view of the copy starts at the ceiling's level
//! (`crate::descriptor::host::from_base` shifts `MostDetailedMip`), so
//! sampling's LOD 0 is that level and the title cannot select a sharper
//! one — the guard coarsens, never sharpens. Sampler descriptions need no
//! clamp for it: one sampler serves textures of every ceiling, while the
//! view range is per texture and cannot express the levels that were left
//! out. A single-level texture has no coarser level to fake (its whole
//! chain is uploaded; counted in [`STATS`] as the waste it is).
//!
//! Static per session: the output size is frozen at the first present
//! ([`output_seen`], or `VICTORY_MIP_CEILING_OUTPUT=WxH` at once), so one
//! texture never changes sharpness mid-run (no popping). `VICTORY_MIP_CEILING=0`
//! turns the ceiling off; `VICTORY_MIP_CEILING_SCALE` (0.25 to 1.5, default
//! 1.0) says how much sharper than the output a kept level may be.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Since the start, by index: 0 host copies the ceiling cut and the levels
/// it left out of them; 1 those levels; 2 their whole chains' bytes; 3 what
/// the ceiling leaves of those chains; 4 title memory read; 5 the whole
/// chains' worth of it; 6 oversized single-level textures kept whole (no
/// level to cut to) and 7 their bytes; 8 host copies made before the
/// output's size was known, which the ceiling did not touch; 9 copies
/// measured and 10 their whole chains' bytes (the line's denominator);
/// 11 copies the ceiling wanted to cut and that kept every level anyway
/// (`crate::resource::base_level` refused them: a dead entry hook reads
/// here, not as an empty line) and 12 their bytes; 13 copies bigger than
/// the output the ceiling is barred from — arrays, cube maps, MSAA
/// (`crate::resource::hosted`'s `shape_fits`) — and 14 their bytes.
///
/// The cut copies' bytes are both sides of the same ledger (the console
/// layout's whole chain against that layout's chain from the ceiling's
/// level on), so the line's share is a texel share of one accounting;
/// what the card actually holds for them is `crate::resource::HELD`.
pub(crate) static STATS: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];

/// Whether the ceiling is on (`VICTORY_MIP_CEILING=0`: no ceiling).
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MIP_CEILING").is_none_or(|v| v != "0"))
}

/// `VICTORY_MIP_CEILING_SCALE`: how much sharper than the output a kept
/// level may be (1.0: never sharper than the output's longest side; 1.5:
/// the loosest a kept level may be; below 1: coarser still).
fn scale() -> f32 {
    static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SCALE.get_or_init(|| {
        let asked = std::env::var("VICTORY_MIP_CEILING_SCALE").ok().and_then(|v| parse_scale(&v));
        match asked {
            Some(scale) => scale,
            None => 1.0,
        }
    })
}

/// `spec` as [`scale`]'s value: 0.25 to 1.5; `None` for anything else.
fn parse_scale(spec: &str) -> Option<f32> {
    let scale = spec.trim().parse::<f32>().ok()?;
    (scale.is_finite() && (0.25..=1.5).contains(&scale)).then_some(scale)
}

/// The output's size, packed `width << 32 | height` (0: not known yet).
static OUTPUT: AtomicU64 = AtomicU64::new(0);
/// The output changed size after the ceiling was frozen on (said once).
static RESIZED: AtomicBool = AtomicBool::new(false);

/// `VICTORY_MIP_CEILING_OUTPUT=WxH`: the output's size, taken as given
/// (frozen at once; the panel's first present does not move it).
fn asked_output() -> Option<(u32, u32)> {
    static ASKED: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        std::env::var("VICTORY_MIP_CEILING_OUTPUT").ok().and_then(|v| parse_output(&v))
    })
}

/// A test freezes the measure itself and puts it back when it ends:
/// [`output_seen`] refuses test presents (the fixtures present at whatever
/// size they are made), so without this the ceiling answers 0 for every
/// test and a copy's cut can never be asserted.
#[cfg(test)]
pub(crate) fn measured_against(width: u32, height: u32) -> Measured {
    OUTPUT.store(u64::from(width) << 32 | u64::from(height), Ordering::Relaxed);
    Measured
}

/// The measure [`measured_against`] set, cleared when the test ends (on a
/// panic as well: the other tests must not inherit it).
#[cfg(test)]
pub(crate) struct Measured;

#[cfg(test)]
impl Drop for Measured {
    fn drop(&mut self) {
        OUTPUT.store(0, Ordering::Relaxed);
    }
}

/// `spec` as `WxH`: the output's size (64..=7680 by 360..=4320).
fn parse_output(spec: &str) -> Option<(u32, u32)> {
    let (w, h) = spec.trim().split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    ((64..=7680).contains(&w) && (360..=4320).contains(&h)).then_some((w, h))
}

/// The output's size the ceiling is measured against: `VICTORY_MIP_CEILING_OUTPUT=WxH`
/// if set, else the size seen at the first present ([`output_seen`]). None
/// while neither has happened: the ceiling waits, rather than measure
/// against a made-up size.
fn output() -> Option<(u32, u32)> {
    if let Some(asked) = asked_output() {
        return Some(asked);
    }
    let packed = OUTPUT.load(Ordering::Relaxed);
    (packed != 0).then(|| ((packed >> 32) as u32, packed as u32))
}

/// What [`output`] makes an answer depend on, for remembered answers
/// ([`crate::resource::base_level`]): 0 while the size is not known (such
/// answers are not remembered, since the first present would move them).
pub(crate) fn key() -> u64 {
    output().map_or(0, |(w, h)| u64::from(w) << 32 | u64::from(h))
}

/// The output's size, as the swap chain's buffers have it: every present
/// passes them to the panel (`crate::host::panel::Panel::draw`). The first
/// one freezes the ceiling's measure.
pub(crate) fn output_seen(width: u32, height: u32) {
    // (Test fixtures present at whatever size they are made — the frame
    // generation probes' stand-in textures among them; the ceiling is not
    // measured against those, only a real present of the run.)
    if cfg!(test) {
        return;
    }
    if width == 0 || height == 0 || asked_output().is_some() {
        return;
    }
    let packed = u64::from(width) << 32 | u64::from(height);
    if OUTPUT.compare_exchange(0, packed, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        tracing::info!(
            width,
            height,
            "texture mip ceiling measured against the output (VICTORY_MIP_CEILING=0: no ceiling, \
             VICTORY_MIP_CEILING_SCALE: how much sharper a kept level may be)"
        );
    } else if OUTPUT.load(Ordering::Relaxed) != packed && !RESIZED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            width,
            height,
            "the output changed size; the texture mip ceiling stays as it was measured (static per session)"
        );
    }
}

/// The sharpest level of a `width x height` chain of `mips` levels the
/// output can resolve: the first level whose longest side is within
/// `scale` times the output's longest side ([`kept_level`]); 0 while the
/// ceiling is off or the output's size is not known yet.
pub(crate) fn first_kept(width: u64, height: u32, mips: u32) -> u32 {
    if !enabled() {
        return 0;
    }
    let Some(out) = output() else {
        return 0;
    };
    kept_level(width, u64::from(height), mips, out, scale())
}

/// The sharpest level kept of a `width x height` chain of `mips` levels
/// when the output is `out` and a kept level may be `scale` times as
/// sharp: the first level whose longest side is at most `scale` times the
/// output's longest side, never past the chain's last level. The rule only
/// leaves out levels strictly sharper than the output resolves (with the
/// scale's tolerance), so a texture no bigger than the output — a font or
/// interface atlas, say — keeps its whole chain, and no full-screen
/// texture's kept level is coarser than about the output's own size.
fn kept_level(width: u64, height: u64, mips: u32, out: (u32, u32), scale: f32) -> u32 {
    if mips <= 1 {
        return 0;
    }
    let biggest = width.max(height).max(1);
    let limit = ((f64::from(scale) * f64::from(out.0.max(out.1).max(1))).ceil() as u64).max(1);
    let mut level = 0u32;
    while level + 1 < mips && (biggest >> level) > limit {
        level += 1;
    }
    level
}

/// Whether a `width x height` texture of `mips` levels is larger than the
/// output can resolve (a single-level one of those is kept whole: no level
/// to cut to).
fn oversized(width: u64, height: u64, out: (u32, u32)) -> bool {
    width.max(height).max(1) > u64::from(out.0.max(out.1).max(1))
}

/// A host copy of a title texture was made (`resource.rs` `hosted`):
/// `whole` the whole chain's bytes as the console layout has them,
/// `at_ceiling` those of the chain from the ceiling's level on (what the
/// ceiling leaves), `base` the level the copy actually begins at.
///
/// BUGFIX (confidence: high): the count used to compare the whole chain
/// against the copy's own bytes, so a copy held-levels had already cut
/// deeper was credited to the ceiling (the line read 93% left out where
/// the ceiling's own cut of a 4K chain is 75%), and a copy the ceiling
/// wanted cut but that came out whole was counted nowhere — a dead entry
/// hook and "no candidates yet" read the same, "0 MB kept of 0 MB". Now
/// the cut is the ceiling's own (`base >= level`, `at_ceiling < whole`)
/// and a copy that kept every level it should have lost is counted and
/// named.
pub(crate) fn made(width: u64, height: u32, mips: u32, whole: u64, at_ceiling: u64, base: u32) {
    if !enabled() {
        return;
    }
    STATS[9].fetch_add(1, Ordering::Relaxed);
    STATS[10].fetch_add(whole, Ordering::Relaxed);
    let Some(out) = output() else {
        STATS[8].fetch_add(1, Ordering::Relaxed);
        return;
    };
    let level = kept_level(width, u64::from(height), mips, out, scale());
    if level > 0 && at_ceiling < whole {
        if base >= level {
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(u64::from(level), Ordering::Relaxed);
            STATS[2].fetch_add(whole, Ordering::Relaxed);
            STATS[3].fetch_add(at_ceiling, Ordering::Relaxed);
        } else {
            STATS[11].fetch_add(1, Ordering::Relaxed);
            STATS[12].fetch_add(whole, Ordering::Relaxed);
        }
    }
    if mips <= 1 && oversized(width, u64::from(height), out) {
        STATS[6].fetch_add(1, Ordering::Relaxed);
        STATS[7].fetch_add(whole, Ordering::Relaxed);
    }
}

/// A host copy the ceiling is barred from (`resource.rs` `hosted`):
/// `shape_fits` refuses arrays, cube maps and multisampled textures, so a
/// chain bigger than the output among them is kept whole and would be
/// invisible on the line — the coverage the ceiling does not reach, said
/// for what it is.
pub(crate) fn barred(width: u64, height: u32, mips: u32, whole: u64) {
    if !enabled() {
        return;
    }
    let Some(out) = output() else {
        return;
    };
    if kept_level(width, u64::from(height), mips, out, scale()) > 0 {
        STATS[13].fetch_add(1, Ordering::Relaxed);
        STATS[14].fetch_add(whole, Ordering::Relaxed);
    }
}

/// A staging buffer was made (`texture.rs` `staging`): the whole chain's
/// bytes of title memory and what is read, detiled and uploaded of it.
pub(crate) fn read_bytes(whole: u64, read: u64) {
    if !enabled() {
        return;
    }
    STATS[4].fetch_add(read, Ordering::Relaxed);
    STATS[5].fetch_add(whole, Ordering::Relaxed);
}

/// The line with the frame-rate line's cadence (`crate::host::panel`): what
/// the ceiling has done since the start, said whenever anything moved.
pub(crate) fn status() {
    static BEFORE: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];
    if !enabled() {
        return;
    }
    if !STATS.iter().zip(&BEFORE).any(|(s, b)| s.load(Ordering::Relaxed) != b.load(Ordering::Relaxed)) {
        return;
    }
    for (s, b) in STATS.iter().zip(&BEFORE) {
        b.store(s.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    let whole = s[2];
    let kept = s[3];
    let left_out = whole.saturating_sub(kept);
    // What the measure is said with the counts: a line of zeros with no
    // output size on it is the ceiling waiting, and a line of zeros with
    // a size on it and copies measured is the ceiling reaching nothing —
    // those two were read as one another.
    let measured = match output() {
        Some((width, height)) => format!("{width}x{height}"),
        None => String::from("no output size yet"),
    };
    tracing::info!(
        "texture mip ceiling, since the start, measured against {measured}: {} of {} measured copies left out \
         {} levels in all ({} MB kept of {} MB, {}% of their texels left out); {} wanted a cut and kept every \
         level, {} MB (the ceiling's entry, refused: a hook that never cuts reads here); {} copies bigger than \
         the output the ceiling is barred from, {} MB (arrays, cube maps, multisampled); title memory read {} MB \
         of {} MB (what the uploads moved); {} single-level textures larger than the output kept whole, {} MB \
         (no level to cut to); {} copies made before the output's size was known (VICTORY_MIP_CEILING=0: no ceiling)",
        s[0],
        s[9],
        s[1],
        kept >> 20,
        whole >> 20,
        if whole == 0 { 0 } else { left_out * 100 / whole },
        s[11],
        s[12] >> 20,
        s[13],
        s[14] >> 20,
        s[4] >> 20,
        s[5] >> 20,
        s[6],
        s[7] >> 20,
        s[8],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4K chain at 1440p keeps from its 1080p-class level on; a texture
    /// the output can resolve keeps its whole chain; the sharpest kept
    /// level is never coarser than about the output's own size.
    #[test]
    fn the_first_kept_level_is_the_first_the_output_can_resolve() {
        let out = (2560, 1440);
        for (width, height, mips, kept) in [
            // 4K-authored 16:9: mip 1 is 1920x1080 (the accepted class).
            (3840, 2160, 12, 1),
            (4096, 2160, 12, 1),
            // Square 4K: 2048x2048 at mip 1 (cover-case, not the stretch case).
            (4096, 4096, 13, 1),
            // 8K: 2048x2048 at mip 2.
            (8192, 8192, 14, 2),
            // At or below the output: untouched (fonts, interface atlases).
            (2560, 1440, 9, 0),
            (2048, 2048, 12, 0),
            (1920, 1080, 11, 0),
            (2560, 1440, 1, 0),
            // One level: nothing to cut to.
            (3840, 2160, 1, 0),
            // The chain's last level always stays.
            (3840, 2160, 2, 1),
        ] {
            assert_eq!(
                kept_level(width, height, mips, out, 1.0),
                kept,
                "{width}x{height} of {mips} levels"
            );
        }
    }

    /// The scale says how much sharper than the output a kept level may
    /// be: 1.5 keeps a 4K chain's 4K level at 1440p, 0.75 cuts to the same
    /// level as 1.0 does for 4K (1920x1080 is 0.75x of 2560), 0.5 goes one
    /// level further.
    #[test]
    fn the_scale_says_how_much_sharper_than_the_output_a_kept_level_may_be() {
        for (scale, kept) in [(1.5, 0), (1.25, 1), (1.0, 1), (0.75, 1), (0.5, 2)] {
            assert_eq!(kept_level(3840, 2160, 12, (2560, 1440), scale), kept, "scale {scale}");
        }
    }

    /// The widest side decides (a portrait texture as much as a wide one),
    /// and a chain of one level is never cut.
    #[test]
    fn the_widest_side_decides() {
        assert_eq!(kept_level(2160, 3840, 12, (2560, 1440), 1.0), 1);
        assert_eq!(kept_level(3840, 2160, 12, (3440, 1440), 1.0), 1);
        assert_eq!(kept_level(3840, 2160, 12, (3840, 2160), 1.0), 0);
        assert_eq!(kept_level(3840, 2160, 12, (1920, 1080), 1.0), 1);
        assert_eq!(kept_level(3840, 2160, 1, (2560, 1440), 1.0), 0);
    }

    /// A single-level texture larger than the output is the waste the
    /// ceiling reports but does not touch.
    #[test]
    fn single_level_textures_larger_than_the_output_are_counted_not_cut() {
        assert!(oversized(3840, 2160, (2560, 1440)));
        assert!(oversized(4096, 4096, (2560, 1440)));
        assert!(!oversized(2560, 1440, (2560, 1440)));
        assert!(!oversized(2048, 2048, (2560, 1440)));
    }

    /// `WxH` in either case, junk and out-of-range sizes refused.
    #[test]
    fn output_sizes_parse() {
        assert_eq!(parse_output("2560x1440"), Some((2560, 1440)));
        assert_eq!(parse_output(" 3440X1440 "), Some((3440, 1440)));
        assert_eq!(parse_output("2560"), None);
        assert_eq!(parse_output("junk"), None);
        assert_eq!(parse_output("8x8"), None);
    }

    /// The scale parses within its bounds and refuses the rest.
    #[test]
    fn scales_parse() {
        assert_eq!(parse_scale("1.0"), Some(1.0));
        assert_eq!(parse_scale(" 0.5 "), Some(0.5));
        assert_eq!(parse_scale("2.0"), None);
        assert_eq!(parse_scale("nan"), None);
        assert_eq!(parse_scale("junk"), None);
    }

    /// BUGFIX: a 4K-authored chain is cut at a 1440p output, measured
    /// against the panel's first present (2560x1440 content on a
    /// 3440x1440 screen) and against that screen's own size — the run in
    /// the bug journal read "0 MB kept of 0 MB" while the measure sat
    /// unasserted, so the measure is frozen here and the copy's cut is
    /// asked for directly.
    #[test]
    fn a_4k_chain_is_cut_at_a_1440p_output() {
        for (width, height) in [(2560u32, 1440u32), (3440, 1440)] {
            let _measure = measured_against(width, height);
            assert_eq!(first_kept(3840, 2160, 12), 1, "{width}x{height}");
            assert_eq!(first_kept(4096, 2160, 12), 1, "{width}x{height}");
            assert_eq!(first_kept(4096, 4096, 13), 1, "{width}x{height}");
            // A chain the output resolves keeps its whole chain whatever
            // the measure says.
            assert_eq!(first_kept(1920, 1080, 11), 0, "{width}x{height}");
            assert_eq!(first_kept(3840, 2160, 1), 0, "{width}x{height}");
        }
    }

    /// The line's counts are the ceiling's own: what it leaves of a chain
    /// it cut, a copy that kept every level it should have lost counted
    /// and named (the dead-hook alarm), and a chain bigger than the
    /// output it is barred from. A cut deeper than the ceiling asked for
    /// is the ceiling's cut, not the deeper one's.
    #[test]
    fn the_line_counts_what_the_ceiling_itself_did() {
        let _measure = measured_against(2560, 1440);
        let before: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
        // A 4K chain: whole 1600, the ceiling leaves 400 (a quarter).
        made(3840, 2160, 12, 1600, 400, 1);
        // The same chain with a copy held-levels had already cut to level 3:
        // the ceiling's cut is still one level's worth of 400, not 100.
        made(3840, 2160, 12, 1600, 400, 3);
        // A copy the ceiling wanted cut that kept every level.
        made(3840, 2160, 12, 1600, 400, 0);
        // A chain the output resolves: measured, never cut.
        made(1024, 1024, 11, 100, 100, 0);
        // A chain bigger than the output of an array the ceiling is barred from.
        barred(3840, 2160, 12, 1600);
        let now: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
        let delta = |at: usize| now[at] - before[at];
        assert_eq!((delta(0), delta(1)), (2, 2), "copies cut, levels left out");
        assert_eq!((delta(2), delta(3)), (3200, 800), "whole and kept");
        assert_eq!((delta(9), delta(10)), (4, 4900), "measured");
        assert_eq!((delta(11), delta(12)), (1, 1600), "wanted a cut, kept every level");
        assert_eq!((delta(13), delta(14)), (1, 1600), "barred");
    }
}
