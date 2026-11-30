//! The verified host-pipeline store: what a host pipeline is made from,
//! kept on disk, and proven again before any part of it reaches the driver.
//!
//! THE IRON RULE (crash #3, runs of 2026-11-29/30): **an entry that cannot
//! prove its identity never reaches the driver.** The old store kept whole
//! PSO descriptions and shader code inside `ID3D12PipelineLibrary`'s opaque
//! blob; a save that raced in-flight loads could write an entry torn in its
//! description (`E_INVALIDARG` on every later load) or in its payload — and
//! a torn payload that still loaded handed the driver garbage machine code
//! (`0x887A0006`, the device removed). The opaque blob cannot be inspected,
//! so it cannot be proven; it is gone. What remains:
//!
//! 1. **Identity.** A pipeline's key is BLAKE3 over *every byte its PSO desc
//!    is made from* — the serialized root signature, every shader code blob
//!    (vertex/mesh, pixel, generated geometry stage, linked mesh/pixel
//!    forms), the graphics state's full binary serialization
//!    (`GraphicsState::put`, every field of blend, rasterizer, depth,
//!    targets, inputs), and the static samplers' primed places. See
//!    [`key`]. Nothing else shapes a desc (`host_blend`, the topology
//!    mapping and the depth-bounds form are pure functions of those bytes),
//!    so the key commits to the whole desc.
//! 2. **Payload.** A record on disk is `key | cached | blake3(key | cached)`.
//!    The cached blob is the driver's own `GetCachedBlob` output of a PSO
//!    this process just made. A record is served only when the checksum
//!    holds and the record's key equals both its file name and the key
//!    re-derived from the caller's inputs ([`verify`], [`read_verified`]).
//!    A torn byte anywhere in the record fails the checksum; a torn or
//!    foreign key fails the name check; a truncated record fails the
//!    length check. Nothing unproven is ever passed on.
//! 3. **Driver-side proof.** What is passed on is a `CachedPSO` bytecode,
//!    and the driver re-validates it against the desc it is given (its
//!    blob carries the driver's own header and desc hash). A blob that
//!    fails there is refused by the create call, and the pipeline is
//!    compiled fresh. So machine code can now only come from (a) a fresh
//!    driver compile or (b) the driver's own round-trip of one — never
//!    from file bytes interpreted as code.
//!
//! What this replaces: the whole-library serialise (the 947 MB saves that
//! stalled play), `hold_for_save` (there is no serialise left to race),
//! the mapped-file and rename hazards (records are written whole to a
//! staging file and renamed into place, one per pipeline), `shards`,
//! `same_name`, and the store-later queue. The early and slow lists and
//! the book (`known`) are unchanged and keep their files.
//!
//! `VICTORY_LIBRARY=0`: nothing is kept on disk or read from it — every
//! run makes its pipelines fresh (the driver's own cache on disk still
//! makes that quick) and duplicates within a run are served from the
//! in-process record map. On by default: with verification in place the
//! store is safe, and a warm one is worth it (a 13 s warm against minutes
//! of cold compiles).
//!
//! `-mask` twins (a pixel shader translated for draws under the console's
//! sample mask) do not use the disk in this pass (`VICTORY_LIBRARY_TWINS=1`
//! re-enables): the twin's store path predates this verification and its
//! systematic-vs-torn question was open at the rewrite. They are made
//! fresh each run (the driver's cache keeps that at milliseconds) and can
//! return to the disk behind the same verification as everything else.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// The vault's folder name under [`library_dir`]: one file per pipeline.
const VAULT: &str = "host-pipelines";
const RECORDS: &str = ".bin";
/// Staging files of writes that were interrupted.
const STAGING: &str = ".tmp-";

/// Keeps the vault and the early list in `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder the early and slow lists are kept in.
pub(super) fn folder() -> Option<PathBuf> {
    DIR.get().cloned()
}

/// The folder the vault is kept in: `VICTORY_LIBRARY_DIR`, so that runs
/// with different cache folders share one store and pay for each driver
/// compile once. The early and slow lists stay per folder.
fn library_dir() -> Option<PathBuf> {
    static SHARED: OnceLock<Option<PathBuf>> = OnceLock::new();
    let shared = SHARED.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_DIR").filter(|v| !v.is_empty()).map(PathBuf::from));
    shared.clone().or_else(folder)
}

/// The vault's folder, made on first use; whether it held records already
/// (a warm store, [`warm`]).
fn vault() -> Option<PathBuf> {
    static AT: OnceLock<Option<PathBuf>> = OnceLock::new();
    AT.get_or_init(|| {
        let dir = library_dir()?.join(VAULT);
        let _ = std::fs::create_dir_all(&dir);
        let warm = std::fs::read_dir(&dir).ok().is_some_and(|mut seen| seen.next().is_some());
        OPENED.store(if warm { 2 } else { 1 }, Ordering::Relaxed);
        Some(dir)
    })
    .clone()
}

/// Whether anything is kept on disk at all (`VICTORY_LIBRARY=0`: nothing).
fn vault_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("VICTORY_LIBRARY").is_some_and(|v| v == "0"))
}

/// `VICTORY_LIBRARY_LOADS=never`: nothing is read from the disk (every
/// pipeline is made and kept), for telling the driver's compiles apart
/// from its loads when a run stalls.
fn never_read() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_LIBRARY_LOADS").is_ok_and(|v| v.trim() == "never"))
}

/// `VICTORY_LIBRARY_TWINS=1`: a pixel shader's mask twin uses the disk
/// like any other pipeline. Off this pass (see the module's notes).
fn twins_kept() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_TWINS").is_some_and(|v| v == "1"))
}

/// Host pipelines created and served from the store, and the title
/// pipelines started at creation, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);
pub(crate) static EARLY: AtomicU64 = AtomicU64::new(0);
/// Time spent in the served ones and in the makes, in µs (for the log).
pub(crate) static LOAD_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static MAKE_US: AtomicU64 = AtomicU64::new(0);
/// For the memory lines: the bytes of the records read from disk and
/// written to it, and the bytes pruned at the end of a run.
pub(crate) static BLOB: AtomicU64 = AtomicU64::new(0);
pub(crate) static SAVED: AtomicU64 = AtomicU64::new(0);
pub(crate) static TRIMMED_BYTES: AtomicU64 = AtomicU64::new(0);
/// Records kept this run.
static ADDED: AtomicU64 = AtomicU64::new(0);

/// This run's library: not open yet (0), new (1), made where a store of
/// earlier runs was found (2: [`warm`]).
static OPENED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether a store of earlier runs serves this one: the pipelines those
/// runs made come from the disk in milliseconds, those once slow to make
/// too. False until the first pipeline is made or served.
pub(crate) fn warm() -> bool {
    OPENED.load(Ordering::Relaxed) == 2
}

// ---------------------------------------------------------------------------
// Identity: what a pipeline's key commits to.
// ---------------------------------------------------------------------------

/// What a host pipeline is made from. Its key ([`key`]) is BLAKE3 over
/// exactly these bytes, which is exactly what the PSO desc is built from:
/// the serialized root signature, every shader code byte, and the whole
/// graphics state.
pub(crate) struct Recipe<'a> {
    /// "compute", "graphics", "graphics rectangles" or "mesh triangles".
    pub(crate) kind: &'a str,
    /// The serialized root signature (`root_blob`).
    pub(crate) root: &'a [u8],
    /// Every shader code byte the desc holds, in stage order (the linked
    /// mesh/pixel forms where the translation links them).
    pub(crate) code: &'a [&'a [u8]],
    /// `GraphicsState::put` bytes (none for compute): the whole state.
    pub(crate) state: &'a [u8],
    /// A pixel shader translated for draws under the console's sample mask
    /// ([`Shader::masked`], `pipeline.rs`): no disk this pass.
    pub(crate) twin: bool,
}

// The places of the static samplers of the pipeline this thread makes
// ([`with_static_samplers`]): part of its key, so that a pipeline stored
// with samplers in other places of the driver's table is never found.
thread_local! {
    static PLACES: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// The pipeline's key: 16 bytes of BLAKE3 over everything its desc is
/// made from, as 32 hex digits (also its file's name).
pub(crate) fn key(recipe: &Recipe<'_>) -> String {
    hex(&key16(recipe))
}

fn key16(recipe: &Recipe<'_>) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    let parts = [recipe.kind.as_bytes(), recipe.root]
        .into_iter()
        .chain(recipe.code.iter().copied())
        .chain([recipe.state]);
    for part in parts {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    PLACES.with(|p| {
        let p = p.borrow();
        if !p.is_empty() {
            h.update(&(p.len() as u64).to_le_bytes());
            h.update(p.as_bytes());
        }
    });
    let full = h.finalize();
    let mut key = [0u8; 16];
    key.copy_from_slice(&full.as_bytes()[..16]);
    key
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Records: `magic | version | key | cached | checksum`, self-verifying.
// ---------------------------------------------------------------------------

const MAGIC: &[u8; 4] = b"VPSO";
const VERSION: u32 = 1;
/// magic(4) + version(4) + key(16) + length(4).
const HEAD: usize = 28;

/// The record for `cached` under `key16`, checksummed over all of it.
fn record_bytes(key16: &[u8; 16], cached: &[u8]) -> Vec<u8> {
    let mut record = Vec::with_capacity(HEAD + cached.len() + 32);
    record.extend_from_slice(MAGIC);
    record.extend_from_slice(&VERSION.to_le_bytes());
    record.extend_from_slice(key16);
    record.extend_from_slice(&(cached.len() as u32).to_le_bytes());
    record.extend_from_slice(cached);
    let checksum = blake3::hash(&record);
    record.extend_from_slice(checksum.as_bytes());
    record
}

/// The cached blob of `bytes` if it is a whole record for `key`: its
/// checksum holds and its key is the one asked for. None for a torn, cut,
/// foreign or misfiled record — nothing of it is ever used.
fn verify(key: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < HEAD + 32 || &bytes[..4] != MAGIC {
        return None;
    }
    if u32::from_le_bytes(bytes[4..8].try_into().ok()?) != VERSION {
        return None;
    }
    if hex(&bytes[8..24]) != key {
        return None;
    }
    let cached = usize::try_from(u32::from_le_bytes(bytes[24..28].try_into().ok()?)).ok()?;
    if bytes.len() != HEAD + cached + 32 {
        return None;
    }
    if blake3::hash(&bytes[..HEAD + cached]).as_bytes() != &bytes[HEAD + cached..] {
        return None;
    }
    Some(bytes[HEAD..HEAD + cached].to_vec())
}

fn record_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}{RECORDS}"))
}

// ---------------------------------------------------------------------------
// Bad entries and the poison guard: a record that fails its proof is never
// tried again this run; four of them say the store is not to be trusted.
// ---------------------------------------------------------------------------

/// Records that failed their proof ([`note_bad`]): never read again.
static BAD: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// How many bad records mark the whole store poisoned.
const BAD_LIMIT: usize = 4;
/// The store holds too many bad records: nothing more is read or written
/// this run, and its folder is set aside at the end ([`quarantine`]).
static POISONED: AtomicBool = AtomicBool::new(false);

fn is_bad(key: &str) -> bool {
    if POISONED.load(Ordering::Relaxed) {
        return true;
    }
    BAD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|bad| bad.contains(key))
}

/// The record under `key` failed its proof. Logged once per key; at
/// [`BAD_LIMIT`] the store is taken for poisoned.
fn note_bad(key: &str, why: &'static str) {
    let mut held = BAD.lock().unwrap_or_else(|e| e.into_inner());
    let bad = held.get_or_insert_with(HashSet::new);
    if !bad.insert(key.to_owned()) {
        return;
    }
    let names: Vec<&str> = bad.iter().map(String::as_str).collect();
    tracing::warn!(key, why, so_far = bad.len(), ?names, "a pipeline record failed its proof on disk: discarded, made fresh, not read again");
    if bad.len() >= BAD_LIMIT && !POISONED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            ?names,
            "the pipeline store holds bad records: nothing more is read or written this run, and its folder is set aside at the end (host-pipelines.bad)"
        );
    }
}

// ---------------------------------------------------------------------------
// The store: read (proved), write (self-verifying), and what this run kept.
// ---------------------------------------------------------------------------

/// Records kept this run: a second make of the same pipeline is served
/// without the disk (as the old in-memory library served it).
static KEPT: Mutex<Option<std::collections::HashMap<String, Vec<u8>>>> = Mutex::new(None);
/// The keys read or written this run: what a prune keeps ([`prune`]).
static TOUCHED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn touch(key: &str) {
    TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(key.to_owned());
}

/// The record under `key`, proved: a copy for the driver's `CachedPSO`.
/// The in-process map is read first (records this run kept were proved
/// when they were kept); the disk is read only where one is given.
fn read_verified(dir: Option<&Path>, key: &str) -> Option<Vec<u8>> {
    if never_read() || is_bad(key) {
        return None;
    }
    if let Some(cached) = KEPT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|k| k.get(key)) {
        return Some(cached.clone());
    }
    let bytes = std::fs::read(record_path(dir?, key)).ok()?;
    let cached = match verify(key, &bytes) {
        Some(cached) => cached,
        None => {
            note_bad(key, "torn, foreign or misfiled");
            return None;
        }
    };
    BLOB.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    KEPT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(key.to_owned(), cached.clone());
    Some(cached)
}

/// Keeps the driver's cached blob of the pipeline `pso` under `key`: in
/// this process at once, and on disk whole and checksummed where one is
/// given (a staging file renamed into place — which also *replaces* a torn
/// record of the same key: the old store's `StorePipeline` could only
/// refuse an existing name, so a torn entry lived for ever, see `warm`'s
/// `fill_library`).
fn keep(dir: Option<&Path>, key: &str, pso: &ID3D12PipelineState) {
    // SAFETY: a live pipeline; the blob is read in full before it is
    // released.
    let cached = unsafe {
        let Ok(blob) = pso.GetCachedBlob() else {
            tracing::debug!(key, "the driver gave no cached pipeline to keep");
            return;
        };
        if blob.GetBufferSize() == 0 {
            return;
        }
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec()
    };
    KEPT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(key.to_owned(), cached.clone());
    let Some(dir) = dir else { return };
    let mut decoded = [0u8; 16];
    for (at, byte) in decoded.iter_mut().enumerate() {
        let Some(n) = key.get(2 * at..2 * at + 2).and_then(|h| u8::from_str_radix(h, 16).ok()) else {
            return;
        };
        *byte = n;
    }
    let bytes = record_bytes(&decoded, &cached);
    ADDED.fetch_add(1, Ordering::Relaxed);
    SAVED.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    if let Err(e) = write_atomically(&record_path(dir, key), &bytes) {
        tracing::warn!(error = %e, key, "a proved pipeline was not kept on disk");
    }
}

/// The `CachedPSO` bytecode for a create call: the driver re-validates it
/// against the desc and refuses one that does not fit.
pub(crate) fn cached_bytecode(cached: Option<&[u8]>) -> D3D12_CACHED_PIPELINE_STATE {
    match cached {
        Some(bytes) if !bytes.is_empty() => D3D12_CACHED_PIPELINE_STATE {
            pCachedBlob: bytes.as_ptr().cast(),
            CachedBlobSizeInBytes: bytes.len(),
        },
        _ => D3D12_CACHED_PIPELINE_STATE::default(),
    }
}

// ---------------------------------------------------------------------------
// Making a pipeline.
// ---------------------------------------------------------------------------

/// The pipeline for `recipe`: served from a proved record where one is
/// kept, else made by `create` and kept. `create` is handed the cached
/// blob of the record when there is one (`None` to compile); the driver
/// refuses a blob that does not fit its desc, and the call is then made
/// again without one. This is the only way file bytes reach the driver,
/// and they reach it as `CachedPSO` data the driver proves itself.
pub(crate) fn pipeline(
    recipe: &Recipe<'_>,
    create: impl FnMut(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let dir = vault_on().then(vault).flatten();
    pipeline_in(dir.as_deref(), recipe, create)
}

/// [`pipeline`] with the store's folder given (its tests' own).
pub(super) fn pipeline_in(
    dir: Option<&Path>,
    recipe: &Recipe<'_>,
    mut create: impl FnMut(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let key = key(recipe);
    // A pipeline with static samplers that may not keep their places is
    // made, never served or kept (its compiled form holds this process's
    // places of the driver's table). A mask twin takes no record from the
    // disk this pass ([`twins_kept`]); one this run kept serves it.
    let cache = !STATIC_SAMPLERS.get();
    let on_disk = if cache && (!recipe.twin || twins_kept()) { dir } else { None };
    if cache
        && let Some(cached) = read_verified(on_disk, &key)
    {
        let began = std::time::Instant::now();
        let _call = call("serve", &key);
        if let Ok(pso) = create(Some(&cached)) {
            LOADED.fetch_add(1, Ordering::Relaxed);
            LOAD_US.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            touch(&key);
            crate::host::trail(|| format!("pipeline store: served {key} in {:.1} ms", began.elapsed().as_secs_f64() * 1e3));
            return Ok(pso);
        }
        // The driver proves the blob against the desc and refused this
        // one: fall through and compile.
        tracing::info!(key, "the driver refused a proved cached pipeline; compiling it again");
    }
    // Compiled outside any lock: compiles take up to seconds. The driver's
    // compiler takes gigabytes for a big program, and where it finds no
    // memory it ends the process: not started while the PC is short
    // (`crate::compilemem`); the maker is told, and makes the pipeline
    // again later.
    let Some(_permit) = crate::compilemem::begin(&key) else {
        return Err(crate::memguard::refusal());
    };
    let began = std::time::Instant::now();
    let _call = call("make", &key);
    let pso = create(None)?;
    MADE.fetch_add(1, Ordering::Relaxed);
    MAKE_US.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    if cache {
        keep(on_disk, &key, &pso);
        touch(&key);
    }
    crate::host::trail(|| format!("pipeline store: made {key} in {:.1} ms", began.elapsed().as_secs_f64() * 1e3));
    Ok(pso)
}

// ---------------------------------------------------------------------------
// Prune, quarantine, exit.
// ---------------------------------------------------------------------------

/// Whether a store of `bytes` kept by a run that touched `used` records is
/// rebuilt from those alone at the end of the run (`keep` bytes,
/// `VICTORY_LIBRARY_KEEP_MB`, 1024; 0: never).
fn prunes(bytes: u64, used: usize, keep: u64) -> bool {
    keep != 0 && bytes > keep && used >= COMPACT_LEAST
}

/// The library is kept as it is by a run that used fewer pipelines than
/// this (one that ended at the menu): pruned to those, it would lose the
/// world's.
const COMPACT_LEAST: usize = 1000;

/// The vault is rebuilt at the end of a run once it is larger than this.
fn keep_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("VICTORY_LIBRARY_KEEP_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1024) << 20
    })
}

/// What [`prune`] let go of, for the log.
fn prune(dir: &Path) {
    let touched = TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let mut bytes = 0u64;
    let mut kept = 0usize;
    let Ok(seen) = std::fs::read_dir(dir) else { return };
    for entry in seen.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        bytes += meta.len();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let key = name.strip_suffix(RECORDS).filter(|k| k.len() == 32);
        if let Some(key) = key {
            if touched.contains(key) {
                kept += 1;
            }
        }
    }
    if !prunes(bytes, touched.len(), keep_bytes()) {
        return;
    }
    // (One run prunes at a time: another may be keeping records.)
    let Some(_lock) = writer(dir, std::time::Duration::ZERO) else { return };
    let mut gone = 0u64;
    let mut freed = 0u64;
    if let Ok(seen) = std::fs::read_dir(dir) {
        for entry in seen.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(key) = name.strip_suffix(RECORDS).filter(|k| k.len() == 32) else { continue };
            if touched.contains(key) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if std::fs::remove_file(entry.path()).is_ok() {
                gone += 1;
                freed += meta.len();
            }
        }
    }
    TRIMMED_BYTES.fetch_add(freed, Ordering::Relaxed);
    tracing::info!(
        before = bytes,
        kept,
        gone,
        freed,
        "the pipeline store was pruned to the pipelines this run used (VICTORY_LIBRARY_KEEP_MB=0: never)"
    );
}

/// Sets the store's folder aside as `host-pipelines.bad` (kept for a
/// report): a store that held bad records may hand out a blob torn in a
/// way the proof of the day cannot see, and the next run starts with an
/// empty one rather than risk it.
fn quarantine() {
    let Some(dir) = vault() else { return };
    let to = dir.with_file_name(format!("{VAULT}.bad"));
    let _ = std::fs::remove_dir_all(&to);
    if std::fs::rename(&dir, &to).is_err() {
        tracing::warn!("the pipeline store with bad records could not be set aside");
    } else {
        tracing::warn!("the pipeline store with bad records was set aside (host-pipelines.bad): the next run starts with an empty one");
    }
}

/// At the end of a title's run: a poisoned store is set aside, a grown one
/// is pruned to what this run used, and the early and slow lists are
/// written.
pub(crate) fn finish() {
    if POISONED.load(Ordering::Relaxed) {
        quarantine();
    } else if let Some(dir) = vault() {
        prune(&dir);
    }
    save(true);
}

/// Once a second by the sweep: staging files of writes that were
/// interrupted are let go. (The records themselves are read once and
/// freed: there is no view to trim.)
pub(crate) fn trim() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now.saturating_sub(LAST.swap(now, Ordering::Relaxed)) < 60_000 {
        return;
    }
    let Some(dir) = vault() else { return };
    let Ok(seen) = std::fs::read_dir(&dir) else { return };
    for entry in seen.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().contains(STAGING) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

// ---------------------------------------------------------------------------
// The early and slow lists (unchanged), and the run's saves of them.
// ---------------------------------------------------------------------------

/// How long each title pipeline that took long to make took, in ms (beside
/// the early list; a key may be there more than once).
const SLOW_FILE: &str = "slow-pipelines.txt";
/// A pipeline that takes this long is one ([`slow`]).
pub(crate) const SLOW_MS: u64 = 1000;
static SLOW: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

fn slow_ones() -> std::sync::MutexGuard<'static, Option<std::collections::HashMap<String, u64>>> {
    let mut slow = SLOW.lock().unwrap_or_else(|e| e.into_inner());
    if slow.is_none() {
        let listed = DIR.get().and_then(|d| std::fs::read_to_string(d.join(SLOW_FILE)).ok()).unwrap_or_default();
        *slow = Some(
            listed
                .lines()
                .filter_map(|l| l.split_once(' '))
                .filter_map(|(key, ms)| Some((key.to_owned(), ms.parse().ok()?)))
                .collect(),
        );
    }
    slow
}

/// Whether making the title pipeline with `key` took [`SLOW_MS`] in this or
/// an earlier run.
pub(crate) fn slow(key: &str) -> bool {
    slow_ones().as_ref().is_some_and(|s| s.contains_key(key))
}

/// The longest making the title pipeline with `key` took, in ms (0 if it is
/// not a slow one).
pub(crate) fn slow_ms(key: &str) -> u64 {
    slow_ones().as_ref().and_then(|s| s.get(key).copied()).unwrap_or(0)
}

/// The title pipeline with `key` took `ms` to make. One listed as slow that
/// came quickly this time (served from the store, or found by the driver's
/// cache) leaves the list: listed, it would wait behind the quarter of the
/// workers that slow ones may have (`make::slow_limit`) at every start.
pub(crate) fn note_time(key: &str, ms: u64) {
    if ms < SLOW_MS {
        if slow_ones().as_mut().and_then(|s| s.remove(key)).is_some() {
            USED_CHANGED.store(true, Ordering::Relaxed);
        }
        return;
    }
    let mut slow = slow_ones();
    let known = slow.get_or_insert_default().entry(key.to_owned()).or_insert(0);
    if ms > *known {
        *known = ms;
        // With the next save of the early list.
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

/// Title pipeline keys requested by draws or dispatches (this run and the last).
static USED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static USED_CHANGED: AtomicBool = AtomicBool::new(false);

fn used() -> std::sync::MutexGuard<'static, Option<HashSet<String>>> {
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    if used.is_none() {
        let listed = DIR
            .get()
            .and_then(|d| std::fs::read_to_string(d.join(EARLY_FILE)).ok())
            .unwrap_or_default();
        let set: HashSet<String> = listed.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
        tracing::info!(pipelines = set.len(), "title pipelines to start early");
        *used = Some(set);
    }
    used
}

/// Whether the title pipeline with `key` was requested in this or an earlier run.
///
/// `VICTORY_EARLY_ALL=1`: every title pipeline is started at creation,
/// requested before or not, so that the driver's own cache holds it for
/// later runs.
pub(crate) fn wanted_early(key: &str) -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    if *ALL.get_or_init(|| std::env::var_os("VICTORY_EARLY_ALL").is_some_and(|v| v == "1")) {
        return true;
    }
    used().as_ref().is_some_and(|s| s.contains(key))
}

/// The keys of the early list: the pipelines earlier runs drew with.
pub(crate) fn early_keys() -> HashSet<String> {
    used().clone().unwrap_or_default()
}

/// A draw or dispatch requested the title pipeline with `key`.
pub(crate) fn note_used(key: &str) {
    let mut used = used();
    let set = used.get_or_insert_with(HashSet::new);
    if set.len() < EARLY_MAX && set.insert(key.to_owned()) {
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

const EARLY_FILE: &str = "early-pipelines.txt";
/// Title pipelines listed for an early start, at most.
const EARLY_MAX: usize = 100_000;

/// Writes the early and slow lists if they changed (`now`: always).
pub(crate) fn save(now: bool) {
    let Some(dir) = DIR.get() else { return };
    if !USED_CHANGED.swap(false, Ordering::Relaxed) && !now {
        return;
    }
    let used: Vec<String> = used().iter().flatten().cloned().collect();
    let slow: Vec<String> = slow_ones().iter().flatten().map(|(key, ms)| format!("{key} {ms}")).collect();
    let written = write_atomically(&dir.join(SLOW_FILE), slow.join("\n").as_bytes())
        .and_then(|()| write_atomically(&dir.join(EARLY_FILE), used.join("\n").as_bytes()));
    match written {
        Ok(()) => tracing::info!(
            early = used.len(),
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            kept = ADDED.load(Ordering::Relaxed),
            "the pipeline store's lists saved"
        ),
        Err(e) => tracing::warn!(error = %e, "the pipeline store's lists not saved"),
    }
}

/// As [`save`], from a worker while more pipelines are still queued: at
/// most one every `VICTORY_LIBRARY_SAVE_BUSY_S` seconds (default 180), so
/// that a burst of new pipelines does not write the lists at every
/// pipeline. The records themselves are written as they are kept.
pub(crate) fn save_while_busy() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    static EVERY: OnceLock<std::time::Duration> = OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        let secs = std::env::var("VICTORY_LIBRARY_SAVE_BUSY_S").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(180);
        std::time::Duration::from_secs(secs)
    });
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            // The first busy save of the run waits a full interval too.
            None => {
                *last = Some(std::time::Instant::now());
                return;
            }
            Some(t) if t.elapsed() < every => return,
            _ => *last = Some(std::time::Instant::now()),
        }
    }
    save(false);
}

/// The lock a run holds on [`LOCK_FILE`] in `dir` while it prunes the
/// store, so that two runs sharing it do not prune at once. Tried for
/// `wait`; `None` if another run still holds it.
fn writer(dir: &std::path::Path, wait: std::time::Duration) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK_FILE)).ok()?;
    let began = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) if began.elapsed() < wait => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

/// Held locked by the run pruning the store ([`writer`]).
const LOCK_FILE: &str = "host-pipelines.lock";

/// Writes `bytes` to a staging file beside `path`, then renames it over
/// `path`: a reader never sees a part. Serialised so concurrent writes do
/// not race on the same staging name.
fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::AtomicU64;
    static WRITING: Mutex<()> = Mutex::new(());
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!("{STAGING}{}-{n}", std::process::id()));
    let tmp = path.with_file_name(name);
    let res = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

// ---------------------------------------------------------------------------
// The pipelines this thread makes while the guard lives have static
// samplers: they are made, never loaded from or kept in the store, unless
// their samplers hold the same places in every process (`places`: those of
// `samplers::prime`, see `samplers::primed_places`), or
// `VICTORY_LIBRARY_STATIC_SAMPLERS=1` keeps them all.
// ---------------------------------------------------------------------------

thread_local! {
    /// Whether the pipeline this thread makes has static samplers
    /// ([`with_static_samplers`]).
    static STATIC_SAMPLERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The pipelines this thread makes while the guard lives have static
/// samplers (`samplers`) and skip the store unless their samplers keep
/// their places (`places`, see the module of [`with_static_samplers`]'s
/// sibling `samplers`); the settings before it come back when it is
/// dropped.
pub(crate) fn with_static_samplers(samplers: bool, places: Option<&[u32]>) -> StaticSamplers {
    let kept = samplers && static_samplers_kept().unwrap_or(places.is_some());
    let text = match places.filter(|_| kept) {
        Some(places) => format!("static samplers at {places:?}"),
        None => String::new(),
    };
    StaticSamplers(STATIC_SAMPLERS.replace(samplers && !kept), PLACES.replace(text))
}

/// While it lives, the pipelines this thread makes skip the store if they
/// have static samplers that may not go there ([`with_static_samplers`]);
/// the settings before it come back when it is dropped.
pub(crate) struct StaticSamplers(bool, String);

impl Drop for StaticSamplers {
    fn drop(&mut self) {
        STATIC_SAMPLERS.set(self.0);
        PLACES.replace(std::mem::take(&mut self.1));
    }
}

/// `VICTORY_LIBRARY_STATIC_SAMPLERS`: `1`, every pipeline with static
/// samplers is kept and served (as before 2026-11-26); `0`, none is; unset
/// (`None`), those whose samplers were primed are.
fn static_samplers_kept() -> Option<bool> {
    static ON: OnceLock<Option<bool>> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_LIBRARY_STATIC_SAMPLERS").ok().map(|v| v.trim() == "1"))
}

// ---------------------------------------------------------------------------
// The library calls running now, for the report when the device is removed.
// ---------------------------------------------------------------------------

/// The library calls running now: thread, what (make, serve), the pipeline,
/// and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Names the pipeline this thread makes next.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// A library call of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the store's calls
/// running at that moment, what failed its proof this run, and what the
/// run made and was served.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipeline library: ");
    {
        let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if calls.is_empty() {
            text.push_str("no call running");
        }
        for (i, (thread, what, name, since)) in calls.iter().enumerate() {
            let _ = write!(
                text,
                "{}{what} of {name} running for {:.1} ms on thread {thread}",
                if i == 0 { "" } else { ", " },
                now.saturating_sub(*since) as f64 / 1000.0
            );
        }
    }
    let _ = write!(
        text,
        "; {} made, {} served, {} kept, {} bad on disk{}",
        MADE.load(Ordering::Relaxed),
        LOADED.load(Ordering::Relaxed),
        ADDED.load(Ordering::Relaxed),
        BAD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashSet::len),
        if POISONED.load(Ordering::Relaxed) { ", taken for poisoned" } else { "" }
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipe<'a>(kind: &'a str, root: &'a [u8], code: &'a [&'a [u8]], state: &'a [u8]) -> Recipe<'a> {
        Recipe { kind, root, code, state, twin: false }
    }

    /// THE regression test of the rewrite (crash #3): a record torn in any
    /// byte, cut at any length, or misfiled under another key fails its
    /// proof and none of it is ever handed to the driver.
    #[test]
    fn a_torn_entry_never_reaches_the_driver() {
        let one = recipe("compute", b"root", &[b"code"], b"");
        let two = recipe("compute", b"root", &[b"code2"], b"");
        let (key1, key2) = (key16(&one), key16(&two));
        let cached: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
        let whole = record_bytes(&key1, &cached);

        // Every single byte flipped, at every place of the record.
        for at in 0..whole.len() {
            let mut torn = whole.clone();
            torn[at] ^= 0x5a;
            assert!(verify(&hex(&key1), &torn).is_none(), "a record torn at byte {at} still proved");
        }
        // Cut at every length, and stretched.
        for len in 0..whole.len() {
            assert!(verify(&hex(&key1), &whole[..len]).is_none(), "a record cut at {len} still proved");
        }
        let mut stretched = whole.clone();
        stretched.push(0);
        assert!(verify(&hex(&key1), &stretched).is_none());
        // A sound record under the wrong key proves nothing.
        assert!(verify(&hex(&key2), &whole).is_none(), "a misfiled record proved");
        // The whole one proves what it holds.
        assert_eq!(verify(&hex(&key1), &whole).as_deref(), Some(&cached[..]));
    }

    /// A torn record on disk is discarded and the pipeline is made fresh:
    /// `create` is handed `None`, never the torn blob. A whole one is
    /// handed over proved.
    #[test]
    fn a_torn_record_is_discarded_and_the_pipeline_made_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let one = recipe("graphics", b"root", &[b"vs", b"ps"], b"state");
        let key = key(&one);
        let cached: Vec<u8> = vec![7; 64];
        let whole = record_bytes(&key16(&one), &cached);
        let path = record_path(dir.path(), &key);

        // A whole record: the create call is handed its blob, refuses it
        // (the test's create always fails), and is called once more fresh.
        std::fs::write(&path, &whole).unwrap();
        let mut seen = Vec::new();
        let _ = pipeline_in(Some(dir.path()), &one, |blob| {
            seen.push(blob.map_or(0, |b| b.len()));
            Err(windows::core::Error::empty())
        });
        assert_eq!(seen, vec![64, 0], "the proved blob was not handed over first");
        assert_eq!(read_verified(Some(dir.path()), &key).as_deref(), Some(&cached[..]));

        // Torn: no blob is handed over, and it is never read again.
        std::fs::write(&path, {
            let mut torn = whole.clone();
            torn[40] ^= 0xff;
            torn
        })
        .unwrap();
        KEPT.lock().unwrap().as_mut().unwrap().remove(&key);
        let mut seen = Vec::new();
        let _ = pipeline_in(Some(dir.path()), &one, |blob| {
            seen.push(blob.map_or(0, |b| b.len()));
            Err(windows::core::Error::empty())
        });
        assert_eq!(seen, vec![0], "a torn blob was handed to the driver");
        assert!(is_bad(&key));
        std::fs::write(&path, &whole).unwrap(); // even whole again: not read
        assert!(read_verified(Some(dir.path()), &key).is_none());
    }

    /// A twin takes no blob from the disk this pass, whole or not.
    #[test]
    fn a_mask_twin_is_made_fresh_this_pass() {
        let dir = tempfile::tempdir().unwrap();
        let mut one = recipe("graphics", b"root", &[b"vs", b"ps"], b"state");
        one.twin = true;
        let key = key(&one);
        std::fs::write(record_path(dir.path(), &key), record_bytes(&key16(&one), &[9; 8])).unwrap();
        let mut seen = Vec::new();
        let _ = pipeline_in(Some(dir.path()), &one, |blob| {
            seen.push(blob.is_some());
            Err(windows::core::Error::empty())
        });
        assert_eq!(seen, vec![false], "a twin was served from the disk");
    }

    /// Names change with everything the desc is made from, and with
    /// nothing else.
    #[test]
    fn names_change_with_what_goes_into_the_pipeline() {
        let a = key(&recipe("graphics", b"root", &[b"vs", b"ps"], b"state"));
        assert_eq!(a, key(&recipe("graphics", b"root", &[b"vs", b"ps"], b"state")));
        assert_ne!(a, key(&recipe("graphics", b"root", &[b"vs", b"ps2"], b"state")));
        assert_ne!(a, key(&recipe("graphics", b"root", &[b"vs", b"ps"], b"state2")));
        assert_ne!(a, key(&recipe("graphics", b"root2", &[b"vs", b"ps"], b"state")));
        assert_ne!(a, key(&recipe("mesh", b"root", &[b"vs", b"ps"], b"state")));
        // Parts do not run into each other.
        assert_ne!(a, key(&recipe("graphics", b"root", &[b"vsp", b"s"], b"state")));
        assert_ne!(a, key(&recipe("graphic", b"sroot", &[b"vs", b"ps"], b"state")));
    }

    /// Static samplers in their primed places: the key holds the places;
    /// without samplers, or once the guard is gone, keys are as before.
    #[test]
    fn primed_static_samplers_keep_the_store_under_their_places() {
        if static_samplers_kept().is_some() {
            return; // set from outside: not the default this checks
        }
        let plain = key(&recipe("graphics", b"root", &[b"vs", b"ps"], b"state"));
        {
            let _guard = with_static_samplers(true, Some(&[0, 3]));
            assert!(!STATIC_SAMPLERS.get(), "skips the store");
            let at = key(&recipe("graphics", b"root", &[b"vs", b"ps"], b"state"));
            assert_ne!(at, plain);
            {
                let _other = with_static_samplers(true, Some(&[1, 3]));
                assert_ne!(key(&recipe("graphics", b"root", &[b"vs", b"ps"], b"state")), at, "other places, another key");
            }
            assert_eq!(key(&recipe("graphics", b"root", &[b"vs", b"ps"], b"state")), at);
        }
        assert_eq!(key(&recipe("graphics", b"root", &[b"vs", b"ps"], b"state")), plain);
    }

    /// A pipeline with static samplers that may not keep their places is
    /// made, never served from or kept in the store (with or without a
    /// host); the guard gives the setting back.
    #[test]
    fn pipelines_with_static_samplers_skip_the_store() {
        let looked = std::cell::Cell::new(false);
        {
            let _guard = with_static_samplers(true, None);
            let made = pipeline(
                &recipe("graphics", b"root", &[b"vs"], b"state"),
                |cached| {
                    looked.set(cached.is_some());
                    Err(windows::core::Error::empty())
                },
            );
            assert!(made.is_err());
            assert!(!looked.get(), "the store was asked");
            {
                let _inner = with_static_samplers(false, None);
                assert!(!STATIC_SAMPLERS.get());
            }
            assert!(STATIC_SAMPLERS.get());
        }
        assert!(!STATIC_SAMPLERS.get());
    }

    /// Only large stores of runs that reached the world are pruned.
    #[test]
    fn only_large_stores_of_runs_that_reached_the_world_are_pruned() {
        let gb = 1u64 << 30;
        assert!(prunes(5 * gb, 2700, gb));
        assert!(!prunes(gb / 2, 2700, gb), "small enough");
        assert!(!prunes(5 * gb, 200, gb), "a run that ended at the menu");
        assert!(!prunes(5 * gb, 2700, 0), "switched off");
    }

    #[test]
    fn concurrent_write_atomically_never_fails_or_truncates() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("host-pipelines.bin");
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let target = target.clone();
                std::thread::spawn(move || {
                    let payload = vec![b'a' + t as u8; 4096];
                    for _ in 0..30 {
                        write_atomically(&target, &payload).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let final_bytes = std::fs::read(&target).unwrap();
        assert_eq!(final_bytes.len(), 4096);
        assert!(final_bytes.iter().all(|&b| b == final_bytes[0]));
    }
}
