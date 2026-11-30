//! The floors the driver's shader compiles are held to, and what a refused
//! compile is told to its maker.
//!
//! It sits beside the pressure switch of `crate::residency`, which it does not
//! replace: that switch limits optional work (texture prefetch, idle upload
//! storage) from the same system figures; this is the admission of one thing
//! that cannot be undone half way, a compile inside the driver.
//!
//! Why: the card's shader compiler runs inside our process and takes
//! gigabytes for a big program. Where it finds no memory it ends the process
//! (`ptxas fatal: Memory allocation failure`), and an allocation that fails
//! in a driver library cannot be caught, so it has to be kept from
//! happening: before the driver is asked to compile, the commit the PC can
//! still promise is looked at (`crate::compilemem`).
//!
//! Commit is the hard limit: when it is exhausted allocations fail for the
//! whole process (`VICTORY_COMMIT_FLOOR_MB`, default 4096: commit that must
//! remain; `0` turns that check off). Free physical memory is not: Windows
//! trims working sets and pages to the pagefile, and the title itself commits
//! some 17 GB, so on a 31 GB PC what is free sits near 3 GB in every run. It
//! is a soft throttle (`VICTORY_MEMORY_FLOOR_MB`, default 1024; `0` off):
//! under it nothing is refused for that alone, compiles are let start one at
//! a time. A floor of 3072 refused 4,182 compiles in one run.
//!
//! shortcut: the figures are the system's, read when asked, with no
//! reservation: two threads that ask together can both be let through. The
//! floors are large against any one compile, which covers that.

use std::sync::atomic::{AtomicU64, Ordering};

const PHYSICAL_FLOOR_MB: u64 = 1024;
const COMMIT_FLOOR_MB: u64 = 4096;

/// `VICTORY_RAM_LIMIT_MB`'s default: 20,480 MB (20 GB) of the process's own
/// private bytes — title xmem + host copies and mirrors + driver + caches +
/// compiles together. 16 GB was not enough for this title.
const RAM_LIMIT_MB: u64 = 20_480;

/// The process's own hard ceiling, in bytes (`VICTORY_RAM_LIMIT_MB`;
/// `0` turns it off; under 4,096 MB it is raised to that).
///
/// The PC's floors above are what the *system* can still promise; this is
/// what *this run* may hold, whatever the PC has to spare. It is the sibling
/// of the card's own limit (`VICTORY_VRAM_LIMIT_MB` in `host`): the two
/// stack rather than fight, because the card's backing is allocated inside
/// the process — the card's plan is part of this total, so a run at both
/// limits holds the card's 11,512 MB *inside* its 20 GB, not on top of it.
/// The mirror span, the texture staging and the pipeline library all count
/// here, and all shed towards this line (`crate::residency`).
///
/// SPIKE PROFILE: crossing the soft line (nine tenths of this) sheds
/// Victory's own bulk and serialises compiles; crossing the hard line
/// refuses new compiles outright until the process comes back under it —
/// the refusal is a put-off (`pipeline::make` retries a second later), so
/// nothing is stuck waiting for a memory that never arrives.
pub(crate) fn ram_limit() -> u64 {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let mb = std::env::var("VICTORY_RAM_LIMIT_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(RAM_LIMIT_MB);
        let bytes = ram_limit_of(mb);
        if bytes != 0 {
            tracing::info!(
                mb = bytes >> 20,
                soft_mb = (bytes * 9 / 10) >> 20,
                "the process's memory: planned against this hard limit (VICTORY_RAM_LIMIT_MB); the card's own limit is counted inside it"
            );
        }
        bytes
    })
}

/// [`ram_limit`] from the megabytes the switch names: `0` is the escape (no
/// ceiling of this run's own, as before it existed), anything under 4,096 MB
/// is raised to it — a ceiling below what one compile has been seen to take
/// would refuse every pipeline a title needs.
pub(crate) fn ram_limit_of(mb: u64) -> u64 {
    match mb {
        0 => 0,
        mb => mb.clamp(4096, u64::MAX) << 20,
    }
}

/// The soft line under [`ram_limit`]: nine tenths of it (18 GB of 20), where
/// the shedding and the serialising start. `0` when the limit is off.
pub(crate) fn ram_soft() -> u64 {
    ram_limit() * 9 / 10
}

/// What the system says is free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Figures {
    /// The PC's physical memory.
    pub(crate) physical: u64,
    /// Physical memory available now.
    pub(crate) free_physical: u64,
    /// Commit that can still be promised (the commit limit less the commit).
    pub(crate) free_commit: u64,
}

/// What must remain free after a compile starts (0: not checked).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Floors {
    pub(crate) physical: u64,
    pub(crate) commit: u64,
}

/// The answer for one compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Allow,
    /// Free physical memory would fall under its (soft) floor: nothing is
    /// refused for that alone ([`Verdict::refuses`]).
    Throttle,
    /// The commit left would fall under its floor.
    Commit,
    /// This run's own ceiling (`VICTORY_RAM_LIMIT_MB`) would be crossed: the
    /// process is at or over it and the compile would push it further. A
    /// put-off, not a refusal for good, like [`Verdict::Commit`].
    Process,
}

impl Verdict {
    /// Whether the compile is turned down: for commit, or for this run's own
    /// ceiling.
    pub(crate) fn refuses(self) -> bool {
        matches!(self, Verdict::Commit | Verdict::Process)
    }

    fn text(self) -> &'static str {
        match self {
            Verdict::Allow => "allowed",
            Verdict::Throttle => "free physical memory would fall under its soft floor",
            Verdict::Commit => "the commit left would fall under its floor",
            Verdict::Process => "the process is at its own memory limit (VICTORY_RAM_LIMIT_MB)",
        }
    }
}

/// The verdict for one compile against *this run's* ceiling: `private` is the
/// process's private bytes now and `cost` what the compile is expected to
/// take at worst (its peak, not its mean — a mean of 292 MB once let a
/// 2,828 MB compile start).
///
/// `cost` over the hard line, or the process already on it, is put off;
/// between the soft line and the hard one the worst seen cost still has to
/// fit, so a run that is merely busy keeps compiling while one about to
/// cross does not. `0` (the limit off) allows everything.
pub(crate) fn process_verdict(private: u64, cost: u64) -> Verdict {
    process_verdict_within(private, cost, ram_limit())
}

/// [`process_verdict`] with the ceiling as a parameter, so a test can replay
/// a spike against any limit without waiting for the environment.
pub(crate) fn process_verdict_within(private: u64, cost: u64, limit: u64) -> Verdict {
    if limit == 0 {
        return Verdict::Allow;
    }
    if private >= limit || private.saturating_add(cost) >= limit {
        return Verdict::Process;
    }
    Verdict::Allow
}

/// The floors the switches name; a value that is not a number is the default.
pub(crate) fn floors_of(physical_mb: Option<&str>, commit_mb: Option<&str>) -> Floors {
    let mb = |v: Option<&str>, default: u64| {
        v.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default).saturating_mul(1 << 20)
    };
    Floors { physical: mb(physical_mb, PHYSICAL_FLOOR_MB), commit: mb(commit_mb, COMMIT_FLOOR_MB) }
}

/// Whether `size` more bytes may be taken. Unknown figures (the call failed)
/// let it through: nothing is known to be wrong.
pub(crate) fn decide(size: u64, figures: Option<Figures>, floors: Floors) -> Verdict {
    let Some(f) = figures else {
        return Verdict::Allow;
    };
    if floors.commit > 0 && f.free_commit.saturating_sub(size) < floors.commit {
        return Verdict::Commit;
    }
    if floors.physical > 0 && f.free_physical.saturating_sub(size) < floors.physical {
        return Verdict::Throttle;
    }
    Verdict::Allow
}

/// The system's figures now (`crate::residency`'s own query).
pub(crate) fn figures_now() -> Option<Figures> {
    let m = crate::residency::memory_status()?;
    Some(Figures { physical: m.ullTotalPhys, free_physical: m.ullAvailPhys, free_commit: m.ullAvailPageFile })
}

/// The floors of this run.
pub(crate) fn floors() -> Floors {
    static FLOORS: std::sync::OnceLock<Floors> = std::sync::OnceLock::new();
    *FLOORS.get_or_init(|| {
        let floors = floors_of(
            std::env::var("VICTORY_MEMORY_FLOOR_MB").ok().as_deref(),
            std::env::var("VICTORY_COMMIT_FLOOR_MB").ok().as_deref(),
        );
        tracing::info!(
            physical_mb = floors.physical >> 20,
            commit_mb = floors.commit >> 20,
            "memory guard: a driver compile starts one at a time while free physical memory is under the first floor, and is put off while it would leave commit under the second (VICTORY_MEMORY_FLOOR_MB, VICTORY_COMMIT_FLOOR_MB; 0 turns a check off)"
        );
        floors
    })
}

/// Compiles refused (put off), since the start.
static REFUSED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Set when a compile on this thread was refused for the PC's memory
    /// ([`take_deferred`]).
    static DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A compile the gate (`crate::compilemem`) did not let start: counted, said
/// in the log (the first, and every power of two after), and told to the
/// pipeline's maker, which makes the pipeline again later.
pub(crate) fn refuse_compile(what: &str, verdict: Verdict, figures: Option<Figures>) {
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n.is_power_of_two() {
        tracing::warn!(
            what,
            so_far = n,
            free_physical_mb = figures.map_or(0, |f| f.free_physical >> 20),
            free_commit_mb = figures.map_or(0, |f| f.free_commit >> 20),
            reason = verdict.text(),
            "memory guard: a compile is put off (it is made again later; the process goes on)"
        );
    }
    DEFERRED.set(true);
}

/// Whether a compile on this thread was refused by the guard since the last
/// call. A pipeline whose compile was refused so is not refused for good: it
/// is made again later (`pipeline::make`).
pub(crate) fn take_deferred() -> bool {
    DEFERRED.replace(false)
}

/// Whether a compile on this thread was refused since [`take_deferred`]
/// (looked at, not taken).
pub(crate) fn deferred() -> bool {
    DEFERRED.get()
}

/// The error a refused compile gives: what the driver itself gives when it
/// finds no memory.
pub(crate) fn refusal() -> windows::core::Error {
    windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY)
}

#[cfg(test)]
mod tests {
    use super::{Figures, Floors, Verdict, decide, floors_of};

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn figures(free_physical: u64, free_commit: u64) -> Option<Figures> {
        Some(Figures { physical: 31 * GB, free_physical, free_commit })
    }

    fn floors() -> Floors {
        floors_of(None, None)
    }

    #[test]
    fn the_defaults_are_one_gb_of_memory_and_four_of_commit() {
        assert_eq!(floors(), Floors { physical: GB, commit: 4 * GB });
        assert_eq!(floors_of(Some(" 1024 "), Some("0")), Floors { physical: GB, commit: 0 });
        assert_eq!(floors_of(Some("many"), Some("")), floors(), "what is not a number is the default");
    }

    #[test]
    fn plenty_of_room_lets_a_compile_through() {
        assert_eq!(decide(GB, figures(20 * GB, 40 * GB), floors()), Verdict::Allow);
        // Just on the floors: what remains is the floor, which is allowed.
        assert_eq!(decide(GB, figures(2 * GB, 5 * GB), floors()), Verdict::Allow);
    }

    #[test]
    fn free_memory_under_its_floor_throttles_and_refuses_nothing() {
        assert_eq!(decide(0, figures(GB - 1, 40 * GB), floors()), Verdict::Throttle);
        assert_eq!(decide(64 * MB, figures(GB + 63 * MB, 40 * GB), floors()), Verdict::Throttle);
        assert_eq!(decide(64 * MB, figures(GB + 64 * MB, 40 * GB), floors()), Verdict::Allow);
        // More than is free: throttled, not wrapped around, and not refused.
        let v = decide(40 * GB, figures(2 * GB, 400 * GB), floors());
        assert_eq!(v, Verdict::Throttle);
        assert!(!v.refuses());
        // Commit comes first: with both short the answer is the hard one.
        assert_eq!(decide(0, figures(0, 0), floors()), Verdict::Commit);
        assert!(Verdict::Commit.refuses() && !Verdict::Allow.refuses());
    }

    #[test]
    fn commit_under_its_floor_refuses_even_with_free_memory() {
        assert_eq!(decide(0, figures(20 * GB, 4 * GB - 1), floors()), Verdict::Commit);
        assert_eq!(decide(GB, figures(20 * GB, 4 * GB + GB - 1), floors()), Verdict::Commit);
        assert_eq!(decide(GB, figures(20 * GB, 5 * GB), floors()), Verdict::Allow);
    }

    #[test]
    fn a_floor_of_zero_is_not_checked_and_unknown_figures_let_it_through() {
        let off = floors_of(Some("0"), Some("0"));
        assert_eq!(decide(40 * GB, figures(0, 0), off), Verdict::Allow);
        assert_eq!(decide(40 * GB, None, floors()), Verdict::Allow);
        let commit_only = floors_of(Some("0"), None);
        assert_eq!(decide(0, figures(0, 40 * GB), commit_only), Verdict::Allow);
        assert_eq!(decide(0, figures(40 * GB, 0), commit_only), Verdict::Commit);
    }

    #[test]
    fn a_compile_refused_for_memory_is_told_to_its_maker_once() {
        super::take_deferred();
        assert!(!super::deferred());
        super::refuse_compile("a test", Verdict::Commit, figures(GB, 2 * GB));
        assert!(super::deferred(), "looking does not take it");
        assert!(super::take_deferred(), "refused: told");
        assert!(!super::take_deferred(), "and taken");
    }

    /// This run's own ceiling (`VICTORY_RAM_LIMIT_MB`, 20 GB by default):
    /// the sibling of the card's limit, counted *inside* it because the
    /// card's backing is this process's memory. `0` is the escape.
    #[test]
    fn the_process_ceiling_is_twenty_gb_and_zero_turns_it_off() {
        assert_eq!(super::ram_limit(), 20_480 * MB);
        assert_eq!(super::ram_soft(), 18_432 * MB, "nine tenths");
        assert_eq!(super::ram_limit_of(0), 0, "0 is the escape");
        assert_eq!(super::ram_limit_of(1), 4096 * MB, "a floor under one compile");
        assert_eq!(super::ram_limit_of(20_480), 20_480 * MB);
        // Under the line, whatever the compile costs: allowed.
        assert_eq!(super::process_verdict_within(10 * GB, 6 * GB, 20_480 * MB), Verdict::Allow);
        // On it, or crossing it: put off (made again later, not lost).
        assert_eq!(super::process_verdict_within(20_480 * MB, 0, 20_480 * MB), Verdict::Process);
        assert_eq!(super::process_verdict_within(19 * GB, 2 * GB, 20_480 * MB), Verdict::Process);
        // Just under both: allowed, so a busy run keeps loading.
        assert_eq!(super::process_verdict_within(18 * GB, 1024 * MB, 20_480 * MB), Verdict::Allow);
        // Off: nothing is checked.
        assert_eq!(super::process_verdict_within(40 * GB, 40 * GB, 0), Verdict::Allow);
        // And it is a refusal, so the pipeline is made again later rather
        // than a thread waiting for memory that is not coming.
        assert!(Verdict::Process.refuses());
    }
}