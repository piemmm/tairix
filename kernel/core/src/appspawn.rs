//! Disk-backed program spawning: the `spawn` syscall's store-bundle path.
//!
//! A program the embedded boot-floor registry does not carry is resolved as
//! an on-disk `<Name>.app` bundle: the kernel reads the bundle through the
//! mounted, secured VFS under the **caller's** kernel-attested identity,
//! judges it through the one shared `tairix_appload` load gate (layout,
//! signed `AppInfo`, content hash, syscall-interface hash, `rxe` hardening
//! invariants), and spawns exactly the bytes the gate validated. App code is
//! never baked into the kernel; the bundle directory on the volume is the
//! app.
//!
//! This module supplies the pieces the syscall handler composes:
//!
//! * [`AppStore`] — the build's embedded app trust anchor plus a one-way
//!   readiness latch the boot path resolves once the `/System` mount
//!   reaches a terminal state, so an early spawn *parks* (event-woken,
//!   never a poll loop) instead of racing the mount. It also carries the
//!   per-boot **semantic launch cache** ([`LaunchCache`]): the read-only
//!   system stores are immutable for the life of the boot, so a bundle's
//!   whole-tree hash and signature are verified once and every later
//!   launch of the same bundle serves the cached, already-verified image —
//!   after re-authorising the *caller's* read of the entry point through
//!   the secured VFS, so the cache never widens authority. Launch latency
//!   is a designed hot path; re-verifying an immutable bundle on every
//!   keystroke-to-output cycle is work hoisted off it. The cache is a
//!   classified, budgeted, pressure-governed reclaimable-memory consumer
//!   (`plans/SMARTRAM.md` SMART4): the boot path that publishes the mount
//!   installs its budget and the system pressure gauge
//!   ([`AppStore::install_reclaim`]); until then — and whenever the
//!   classification gate refuses — the store serves every launch uncached
//!   through the full load gate (fail closed).
//! * [`FsBundleStore`] — the [`tairix_appload::BundleStore`] over the
//!   kernel [`FilesystemService`], with fail-closed size/depth bounds.
//! * [`AnchorVerifier`] — the [`tairix_appload::Verifier`] pinning the
//!   manifest's signer to the build's embedded app trust anchor and
//!   verifying the Ed25519 signature through `lib/crypto`.
//! * [`bundle_run_path`] — the strict `<root>/<Name>.app/Run` path shape a
//!   spawnable bundle entry point must have.
//! * [`app_error_errno`] — the fail-closed [`AppError`] → [`Errno`] map the
//!   syscall reports.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use tairix_abi::{
    Access, CapabilityQuery, Errno, FileKind, OpenFlags, ProgramKind, APPINFO_WIRE_MAX,
    BUNDLE_SUFFIX, PAGE_SIZE,
};
use tairix_appload::{AppError, BundleFile, BundleStore, Clock, LoadedApp, Verifier};
use tairix_crypto::{Ed25519PublicKey, Ed25519Signature};
use tairix_log::Sink;
use tairix_reclaim::{CacheBudget, MemoryPressure};
use tairix_sync::OnceCell;
use tairix_util::fallible::{collected, concatenated};

use crate::aspace::OpenBacking;
use crate::bootinfo::KernelArch;
use crate::fs::{
    Acting, At, CreateMode, FilesystemService, FinalLink, NodeHandle, Start, VfsError,
};
use crate::launch_cache::LaunchCache;
use crate::launch_load::{FirstRead, Loads};
use crate::memstats::MemStats;
use crate::reclaim::CacheCell;
use crate::sched::SchedulerArch;
use crate::sleep::park_on_until;
use crate::sleeplock::SleepLock;
use crate::waitq::{app_load_wake, WakeKey, APP_LOAD_WAITQ};

/// The on-disk application store has not reached a terminal state yet: the
/// boot path that mounts `/System` is still running.
const STORE_PENDING: u8 = 0;
/// The `/System` mount was published; store-bundle reads can resolve.
const STORE_AVAILABLE: u8 = 1;
/// No readable store exists on this boot (no disk, no `/System` volume, or
/// a port with no storage floor): store-bundle spawns fail closed.
const STORE_UNAVAILABLE: u8 = 2;

/// The on-disk application store: the build's embedded app trust anchor
/// plus a one-way readiness latch the boot path resolves.
///
/// PID 1 issues its first `spawn` calls concurrently with the kthread that
/// publishes the `/System` mount, so the spawn handler must not race the
/// install: while the latch is *pending* a store-bundle spawn parks on
/// [`crate::waitq::APP_STORE_WAITQ`] and is woken the instant the boot path
/// resolves the latch — to *available* when the mount was published, or to
/// *unavailable* when this boot has no readable store (then the spawn fails
/// closed). Resolution is one-way and idempotent, mirroring
/// [`crate::users::LateUsersDb`]'s pending/resolved shape. A build with no
/// store at all simply never installs an `AppStore` and every store-bundle
/// spawn fails closed immediately, parking nothing.
pub struct AppStore {
    state: AtomicU8,
    anchor: [u8; 32],
    /// The semantic launch cache, absent until the boot path that
    /// publishes the `/System` mount installs its budget and pressure
    /// gauge; an uninstalled cache serves every launch uncached.
    cache: OnceCell<Arc<SleepLock<LaunchCache>>>,
    loads: Loads,
    /// When what is read only for later may begin: nought is at once.
    ahead_from_ns: AtomicU64,
}

impl AppStore {
    /// A store that starts *pending*, trusting exactly the Ed25519 signer
    /// `anchor`; the boot path that installs it promises to resolve it.
    #[must_use]
    pub const fn pending(anchor: [u8; 32]) -> Self {
        Self {
            state: AtomicU8::new(STORE_PENDING),
            anchor,
            cache: OnceCell::new(),
            loads: Loads::new(),
            ahead_from_ns: AtomicU64::new(0),
        }
    }

    /// The Ed25519 public key every store bundle's manifest must be signed
    /// by — the build's embedded application trust anchor.
    #[must_use]
    pub const fn anchor(&self) -> [u8; 32] {
        self.anchor
    }

    /// Resolve the latch: the `/System` mount was published. Wakes every
    /// parked spawn. One-way: a later call cannot un-resolve it.
    pub fn note_available(&self) {
        self.resolve(STORE_AVAILABLE);
    }

    /// Resolve the latch: this boot has no readable store. Wakes every
    /// parked spawn so it fails closed instead of waiting forever.
    pub fn note_unavailable(&self) {
        self.resolve(STORE_UNAVAILABLE);
    }

    fn resolve(&self, terminal: u8) {
        // Only the first resolution wins, so a late duplicate can never
        // flip an answered latch; every resolution wakes the waiters.
        let _ = self.state.compare_exchange(
            STORE_PENDING,
            terminal,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        crate::waitq::app_store_wake();
    }

    /// True while the boot path has not yet resolved the latch.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.state.load(Ordering::Acquire) == STORE_PENDING
    }

    /// True once the latch resolved to a published, readable store.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.state.load(Ordering::Acquire) == STORE_AVAILABLE
    }

    /// True when `bundle` lies inside one of the immutable, read-only
    /// system stores, whose contents cannot change for the life of the
    /// boot — the only bundles whose verification result may be cached.
    /// Every program kind's store is such a store, so the set is derived
    /// from the one store definition rather than listed again here.
    ///
    /// A bundle on a writable volume, in a user's own store, is never cached:
    /// its bytes can change
    /// between launches, so every launch re-verifies it through the full
    /// load gate.
    #[must_use]
    pub fn cacheable_bundle(bundle: &str) -> bool {
        ProgramKind::ALL.iter().any(|kind| {
            bundle
                .strip_prefix(kind.store())
                .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// Install the semantic launch cache: bounded by `budget`, governed
    /// by the system `pressure` gauge, listed with `stats` for reclaim to
    /// take back, and classified through the reclaim admission gate
    /// (`plans/SMARTRAM.md` SMART4). Called once by the boot path that publishes the
    /// `/System` mount, before it resolves the readiness latch; only the
    /// first installation wins. Until it runs, and when there is no memory for
    /// the cache or to list it, every launch is served uncached through the
    /// full load gate.
    pub fn install_reclaim(
        &self,
        stats: &MemStats,
        budget: CacheBudget,
        pressure: &'static MemoryPressure,
        sink: &'static (dyn Sink + Sync),
    ) {
        if self.launches().is_some() {
            return;
        }
        let launch = LaunchCache::new(budget, pressure, sink);
        let ledger = launch.ledger();
        let Ok(launch) = Arc::try_new(SleepLock::new(launch)) else {
            return;
        };
        // A cache the registry cannot list is not installed: nothing could
        // take its memory back. A `None` ledger means classification refused
        // the cache at birth (it is then poisoned and admits nothing), so
        // there is nothing to register — the refusal is already in the audit
        // log.
        if let Some(ledger) = ledger {
            let cell: Arc<CacheCell> = launch.clone();
            if stats.register_cache(ledger, budget, &cell).is_err() {
                return;
            }
        }
        // An installation that lost the race goes, and its listing with it.
        let _ = self.cache.set(launch);
    }

    /// The installed launch cache.
    fn launches(&self) -> Option<&SleepLock<LaunchCache>> {
        self.cache.get().ok().flatten().map(Arc::as_ref)
    }

    /// The cached verification result for `bundle`, refreshing its LRU
    /// stamp, or `None` when the bundle has not been verified this boot,
    /// its entry was reclaimed under pressure, or no cache is installed.
    ///
    /// A hit is proof the load gate accepted exactly these bytes earlier
    /// this boot from the immutable read-only store; it says nothing about
    /// the *caller*, whose read of the entry point the spawn path still
    /// authorises through the secured VFS before serving the hit.
    #[must_use]
    pub fn cached(&self, bundle: &str) -> Option<Arc<LoadedApp>> {
        self.launches()?.lock().lookup(bundle)
    }

    /// The cached result for `bundle`, for a caller that wants it ready and is
    /// not starting it ([`LaunchCache::peek`]); who may read it is still the
    /// caller's to have authorised, as with [`Self::cached`].
    #[must_use]
    pub fn ready(&self, bundle: &str) -> Option<Arc<LoadedApp>> {
        self.launches()?.lock().peek(bundle)
    }

    /// Whether a verified image for `bundle` is currently held — an
    /// advisory existence peek that does not disturb the cache (no LRU
    /// restamp, no hit/miss accounting, no serving;
    /// [`LaunchCache::contains`]).
    ///
    /// The synchronous spawn probe uses this to skip its filesystem
    /// existence lookup when the bundle is already cached: a hit is proof
    /// the load gate accepted these immutable read-only-store bytes earlier
    /// this boot, so the bundle certainly exists. It says nothing about the
    /// *caller* and grants no authority — the caller's read of the entry
    /// point is still authorised by the deferred load through the secured
    /// VFS, so the cache can never widen access.
    #[must_use]
    pub fn cached_present(&self, bundle: &str) -> bool {
        self.launches()
            .is_some_and(|launches| launches.lock().contains(bundle))
    }

    /// Let nothing be read only for later until `until_ns`, or [`Self::let_ahead`]
    /// before it: a boot still finding the hardware it goes on from waits behind
    /// everything else its disk is asked for.
    pub fn hold_ahead(&self, until_ns: u64) {
        self.ahead_from_ns.store(until_ns, Ordering::Release);
    }

    /// Let what is read only for later begin.
    pub fn let_ahead(&self) {
        self.ahead_from_ns.store(0, Ordering::Release);
        app_load_wake(WakeKey::NONE);
    }

    /// Park the caller, about to read something only for later, until it may or it
    /// is to `end`. One that cannot be parked goes on at once.
    pub fn await_ahead(&self, end: impl Fn() -> bool) {
        let from_ns = self.ahead_from_ns.load(Ordering::Acquire);
        let over = || self.ahead_from_ns.load(Ordering::Acquire) == 0 || end();
        let _ = park_on_until(&APP_LOAD_WAITQ, WakeKey::NONE, from_ns, over);
    }

    /// Go before every program at the disk until what this answers is dropped, to read
    /// what a boot, or a device just found, goes on from.
    pub fn read_first(&self) -> FirstRead<'_> {
        self.loads.read_first()
    }

    /// Park `task` until the program at the disk has been read, or it is to end, and go
    /// before every other until what this answers is dropped.
    pub fn read_next(&self, task: u64) -> FirstRead<'_> {
        self.loads.read_next(task)
    }

    /// The bundles being loaded now.
    pub(crate) const fn loads(&self) -> &Loads {
        &self.loads
    }

    /// Whether a bundle nobody has started yet, its entry point `image` bytes
    /// long, would be kept for when somebody does
    /// ([`LaunchCache::admits_ahead`]).
    #[must_use]
    pub fn keeps_ahead(&self, image: usize) -> bool {
        self.launches()
            .is_some_and(|launches| launches.lock().admits_ahead(image))
    }

    /// Record `app` as the verified result for `bundle`. Admission and
    /// eviction follow the cache's classified budget and pressure policy
    /// ([`LaunchCache::insert`]); with no cache installed the result is
    /// served uncached.
    pub fn cache_verified(&self, bundle: &str, app: &Arc<LoadedApp>) {
        if let Some(launches) = self.launches() {
            launches.lock().insert(bundle, app);
        }
    }

    /// Record `app`, which nobody has started yet, never in the place of
    /// another still waiting for its start ([`LaunchCache::insert_ahead`]).
    pub fn cache_ahead(&self, bundle: &str, app: &Arc<LoadedApp>) {
        if let Some(launches) = self.launches() {
            launches.lock().insert_ahead(bundle, app);
        }
    }
}

/// Largest single bundle file the store will read (16 MiB). A validation
/// bound on untrusted volume contents, not a scalable capacity: a `Run`
/// rxe or `Resources/` asset beyond it is a hostile or corrupt bundle and
/// the whole load fails closed.
///
/// The figure is the store's own, and answers only to what a legitimate
/// bundle file can be — it is deliberately independent of how the kernel
/// heap obtains the contiguous buffer the file is read into
/// (`plans/FIX-KHEAP.md`). Heap growth assembles a region out of as many
/// physical chunks as the pool can offer, so the serviceable size is
/// bounded by installed RAM, not by any allocator order.
const BUNDLE_FILE_MAX: usize = 16 << 20;

/// Largest total byte count of one bundle's hashed contents (32 MiB, the
/// size of the whole `/System` store volume today). Bounds the kernel
/// memory one verification may hold; exceeding it fails the load closed.
const BUNDLE_TOTAL_MAX: usize = 32 << 20;

/// The most of a bundle file read in one step (256 KiB). A volume is one
/// reader's for the length of a step, so this bounds how long another
/// program's read of it waits behind a program being loaded.
const READ_STEP: usize = 256 << 10;

/// Deepest directory nesting the content-hash walk follows inside a
/// bundle. The fixed layout needs three levels (`Help/<locale>/<doc>`);
/// eight leaves headroom for `Resources/` trees while still refusing a
/// hostile unbounded recursion closed.
const WALK_DEPTH_MAX: usize = 8;

/// Most files one bundle may carry. Bounds the walk's bookkeeping; a tree
/// beyond it is refused closed.
const WALK_FILES_MAX: usize = 4096;

/// The [`BundleStore`] over the kernel's mounted, secured VFS.
///
/// Every read happens under the **caller's** kernel-attested identity
/// (`uid` + effective capability set), so the per-inode owner/mode/ACL
/// checks stay kernel-side and a caller can never launch a bundle it could
/// not read. Every file is read as a program, so a bundle served by a
/// `noexec` mount is refused before its first byte. The store adds no
/// authority and trusts no result: sizes, depths, and file counts are
/// bounded fail-closed.
pub struct FsBundleStore<'a> {
    fs: &'a dyn FilesystemService,
    uid: u32,
    caps: &'a dyn CapabilityQuery,
    pace: Option<&'a dyn Pace>,
    /// What has been read since the pace was last asked.
    stepped: Cell<usize>,
}

/// How a store makes way for others at the disk as it reads a bundle.
pub trait Pace {
    /// Wait until more of `file` may be read. Asked before any of the bundle's
    /// files is read from, and again after each step of reading.
    ///
    /// # Errors
    ///
    /// Why no more of the bundle is to be read.
    fn before_step(&self, file: &NodeHandle) -> Result<(), Errno>;

    /// The whole of the bundle has been read.
    fn all_read(&self);
}

impl<'a> FsBundleStore<'a> {
    /// A store reading through `fs` as the attested caller (`uid`, `caps`).
    #[must_use]
    pub fn new(fs: &'a dyn FilesystemService, uid: u32, caps: &'a dyn CapabilityQuery) -> Self {
        Self {
            fs,
            uid,
            caps,
            pace: None,
            stepped: Cell::new(READ_STEP),
        }
    }

    /// This store, reading at `pace`.
    #[must_use]
    pub fn paced_by(self, pace: &'a dyn Pace) -> Self {
        Self {
            pace: Some(pace),
            ..self
        }
    }

    /// Let others at the disk before more of `file` is read, where this store's
    /// pace says so and a step has been read since it was asked.
    fn make_way(&self, file: &NodeHandle) -> Result<(), Errno> {
        match self.pace {
            Some(pace) if self.stepped.get() >= READ_STEP => {
                self.stepped.set(0);
                pace.before_step(file)
            }
            _ => Ok(()),
        }
    }

    /// Note `bytes` read of one file: the least asks as much of a disk as a
    /// page does.
    fn note_read(&self, bytes: usize) {
        let stepped = self.stepped.get().saturating_add(bytes.max(PAGE_SIZE));
        self.stepped.set(stepped);
    }

    /// Read the whole regular file at `path`, refusing one longer than
    /// `max_len` rather than allocating without bound.
    ///
    /// The file is opened once, its final component never followed, and its
    /// size and bytes are then read through the node that open pinned, so a
    /// name swapped for a link meanwhile is never read through.
    fn read_file(&self, path: &str, max_len: usize) -> Result<Vec<u8>, Errno> {
        // A bundle is self-contained: every part of the app is a real file
        // inside its own folder, and a link could name something outside the
        // bundle the signature never covered. Refused here, at the one open
        // every bundle file goes through, rather than depending on each
        // caller having checked a listing's kind first.
        let at = At {
            start: Start::Root,
            path,
        };
        let flags = OpenFlags::READ.union(OpenFlags::NO_FOLLOW);
        let opened = self
            .fs
            .open(self.uid, self.caps, at, flags, CreateMode::NONE)?;
        let OpenBacking::Node(file) = OpenBacking::opened(opened) else {
            // The catalog of attached volumes holds no bytes.
            return Err(Errno::IsADirectory);
        };
        let read = self.read_held(&file, max_len);
        let volume = Arc::clone(file.node.volume());
        drop(file);
        self.fs.reap(&volume);
        read
    }

    /// Every byte of the regular file `file` holds, refusing more than
    /// `max_len`, read as a program.
    ///
    /// The exact size is learned first, so the destination is reserved
    /// **once, to the exact length**, through the fallible
    /// [`Vec::try_reserve_exact`] — never grown by the infallible doubling
    /// `extend_from_slice` uses, which both wastes up to a whole second copy
    /// of a large image (a `Run` binary near `max_len` would double a heap
    /// request to the next power of two) and aborts the kernel on exhaustion
    /// instead of failing closed. Bytes are read straight into that buffer, a
    /// [`READ_STEP`] at a time, so a `max_len`-sized bundle file is one
    /// allocation of its own length and no bounce copy. A read short of the
    /// stated size (a file truncated under us) is honoured by returning only
    /// what was read; one that runs past it (a file that grew) stops at the
    /// stated size and the extra is refused closed by the caller's own length
    /// checks.
    fn read_held(&self, file: &NodeHandle, max_len: usize) -> Result<Vec<u8>, Errno> {
        file.projection
            .admits(file.node.kind(), Access::EXEC)
            .map_err(VfsError::to_errno)?;
        let who = Acting {
            uid: self.uid,
            caps: self.caps,
            granted: false,
        };
        let stat = self.fs.stat_node(file, &who)?;
        let size = usize::try_from(stat.size).map_err(|_| Errno::LengthOutOfRange)?;
        if size > max_len {
            return Err(Errno::LengthOutOfRange);
        }
        let mut out = Vec::new();
        // Fail closed on exhaustion rather than aborting the kernel: the
        // one heap request for the whole file is the largest a bundle load
        // makes, and it must be a `Result`, never a panic.
        out.try_reserve_exact(size)
            .map_err(|_| Errno::OutOfMemory)?;
        while out.len() < size {
            self.make_way(file)?;
            let filled = out.len();
            // Never past the capacity reserved, so it cannot reallocate.
            out.resize(size.min(filled.saturating_add(READ_STEP)), 0);
            let read = self
                .fs
                .read_node(file, &who, filled as u64, &mut out[filled..])?;
            out.truncate(filled.saturating_add(read));
            if read == 0 {
                break;
            }
            self.note_read(read);
        }
        Ok(out)
    }

    /// Walk the bundle tree under `root`, appending every regular file's
    /// bundle-relative path and bytes to `files` (excluding the top-level
    /// `AppInfo`, which the signature does not cover).
    fn collect_files(
        &self,
        root: &str,
        rel_dir: &str,
        depth: usize,
        total: &mut usize,
        files: &mut Vec<BundleFile>,
    ) -> Result<(), Errno> {
        if depth > WALK_DEPTH_MAX {
            return Err(Errno::OutOfRange);
        }
        let joined;
        let abs_dir = if rel_dir.is_empty() {
            root
        } else {
            joined = concatenated(&[root, "/", rel_dir]).ok_or(Errno::OutOfMemory)?;
            joined.as_str()
        };
        let dir = At {
            start: Start::Root,
            path: abs_dir,
        };
        for mut entry in
            self.fs
                .readdir_bounded(self.uid, self.caps, dir, FinalLink::Follow, WALK_FILES_MAX)?
        {
            let name = core::mem::take(&mut entry.name);
            let rel = if rel_dir.is_empty() {
                name
            } else {
                concatenated(&[rel_dir, "/", &name]).ok_or(Errno::OutOfMemory)?
            };
            match entry.kind {
                FileKind::Regular => {
                    if rel == "AppInfo" {
                        continue;
                    }
                    if files.len() >= WALK_FILES_MAX {
                        return Err(Errno::OutOfRange);
                    }
                    let path = concatenated(&[root, "/", &rel]).ok_or(Errno::OutOfMemory)?;
                    let bytes = self.read_file(&path, BUNDLE_FILE_MAX)?;
                    *total = total.saturating_add(bytes.len());
                    if *total > BUNDLE_TOTAL_MAX {
                        return Err(Errno::LengthOutOfRange);
                    }
                    files.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
                    files.push(BundleFile { path: rel, bytes });
                }
                FileKind::Directory => {
                    self.collect_files(root, &rel, depth + 1, total, files)?;
                }
                // A bundle is self-contained: every part of the app is a
                // real file inside its own folder. A link could name
                // something outside the bundle the signature never covered,
                // so the whole bundle is refused rather than partly loaded.
                FileKind::Symlink => return Err(Errno::NotSupported),
            }
        }
        Ok(())
    }
}

impl BundleStore for FsBundleStore<'_> {
    fn entries(&self, bundle: &str) -> Result<Vec<String>, Errno> {
        let at = At {
            start: Start::Root,
            path: bundle,
        };
        let listed =
            self.fs
                .readdir_bounded(self.uid, self.caps, at, FinalLink::Follow, WALK_FILES_MAX)?;
        collected(
            listed.len(),
            listed
                .into_iter()
                .map(|mut entry| core::mem::take(&mut entry.name)),
        )
        .ok_or(Errno::OutOfMemory)
    }

    fn read_appinfo(&self, bundle: &str) -> Result<Vec<u8>, Errno> {
        let path = concatenated(&[bundle, "/AppInfo"]).ok_or(Errno::OutOfMemory)?;
        self.read_file(&path, APPINFO_WIRE_MAX)
    }

    fn files(&self, bundle: &str) -> Result<Vec<BundleFile>, Errno> {
        let mut files = Vec::new();
        self.collect_files(bundle, "", 0, &mut 0, &mut files)?;
        if let Some(pace) = self.pace {
            pace.all_read();
        }
        Ok(files)
    }
}

/// The [`Verifier`] rooted at the build's embedded application trust
/// anchor.
///
/// The manifest names its own signer, so trust-rooting is this verifier's
/// whole job: a signer other than the anchor is refused before any
/// cryptography runs, and the Ed25519 signature is then verified through
/// the audited `lib/crypto` wrapper. Fails closed on every deviation.
pub struct AnchorVerifier {
    anchor: [u8; 32],
}

impl AnchorVerifier {
    /// A verifier trusting exactly the Ed25519 public key `anchor`.
    #[must_use]
    pub const fn new(anchor: [u8; 32]) -> Self {
        Self { anchor }
    }
}

impl Verifier for AnchorVerifier {
    fn verify(
        &self,
        signed: &[u8],
        signature: &[u8; 64],
        signer_pubkey: &[u8; 32],
    ) -> Result<(), Errno> {
        if *signer_pubkey != self.anchor {
            return Err(Errno::SignatureInvalid);
        }
        let key =
            Ed25519PublicKey::from_bytes(signer_pubkey).map_err(|_| Errno::SignatureInvalid)?;
        key.verify(signed, &Ed25519Signature(*signature))
            .map_err(|_| Errno::SignatureInvalid)
    }
}

/// The [`Clock`] the load gate reads to time its phases, backed by the
/// architecture monotonic clock.
///
/// It reports the current CPU's monotonic nanoseconds on every read (the
/// same source `clock_get` and the wait-queue deadlines use), so the
/// [`tairix_appload::events::APP_LOADED`] record can attribute a slow first
/// launch to disk reads versus verification. The reading is audit-only and
/// never affects a load decision.
pub struct ArchClock<'a, A: KernelArch> {
    arch: &'a A,
}

impl<'a, A: KernelArch> ArchClock<'a, A> {
    /// A clock reading the monotonic time source of `arch`.
    #[must_use]
    pub const fn new(arch: &'a A) -> Self {
        Self { arch }
    }
}

impl<A: KernelArch> Clock for ArchClock<'_, A> {
    fn now_ns(&self) -> u64 {
        self.arch
            .monotonic_ns(SchedulerArch::current_cpu(self.arch))
    }
}

/// A spawnable store-bundle entry-point path, split into the bundle root
/// the load gate judges and the command name the child is attested as.
#[derive(Debug, Eq, PartialEq)]
pub struct BundleRunPath<'a> {
    /// The entry point itself.
    pub run: &'a str,
    /// The bundle root directory (e.g. `/System/Commands/ps.app`).
    pub bundle: &'a str,
    /// The bundle directory's stem — the command/program name (e.g. `ps`).
    pub command: &'a str,
}

/// Parse `path` as an absolute `…/<Name>.app/Run` bundle entry point.
///
/// The shape is strict and fails closed: UTF-8, absolute, ending in the
/// bundle's `Run` entry directly under a `<Name>.app` directory with a
/// non-empty stem, and with no empty, `.`, or `..` component anywhere (no
/// traversal). Anything else is `None` — the caller reports `NotFound`
/// without touching the filesystem.
#[must_use]
pub fn bundle_run_path(path: &[u8]) -> Option<BundleRunPath<'_>> {
    let path = core::str::from_utf8(path).ok()?;
    let rest = path.strip_prefix('/')?;
    if rest
        .split('/')
        .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return None;
    }
    let bundle = path.strip_suffix("/Run")?;
    let dir = bundle.rsplit('/').next()?;
    let stem = dir.strip_suffix(BUNDLE_SUFFIX)?;
    if stem.is_empty() {
        return None;
    }
    Some(BundleRunPath {
        run: path,
        bundle,
        command: stem,
    })
}

/// Map a load-gate refusal onto the stable [`Errno`] the `spawn` syscall
/// reports. Every arm is a refusal; the structural refusals (layout,
/// library policy) and any unforeseen (`#[non_exhaustive]`) variant fall
/// through to a closed `PermissionDenied`.
#[must_use]
pub fn app_error_errno(err: AppError) -> Errno {
    match err {
        AppError::Store(e) | AppError::Manifest(e) => e,
        AppError::InterfaceHashMismatch => Errno::AbiVersionUnsupported,
        AppError::Signature
        | AppError::PublisherCert
        | AppError::ContentHashMismatch
        | AppError::RunImage(_) => Errno::SignatureInvalid,
        _ => Errno::PermissionDenied,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_bundle::{
        composed_bundle, composed_bundle_published_by, composed_bundle_signed_by, composed_saver,
        gate_load as load, gate_load_at, NoCaps,
    };
    use tairix_abi::rxe::{LoadHeader, Segment};
    use tairix_abi::saver::SaverFeeds;
    use tairix_abi::{AppInfoHeader, BundleLayoutError, CapabilityId, RxeError};
    use tairix_appload::LoadMode;
    use tairix_itest_harness::app_image::PublisherSource;

    extern crate std;
    use std::string::ToString;
    use std::vec;

    #[test]
    fn a_composed_bundle_loads_end_to_end_with_its_manifest_request() {
        let (fs, anchor, run) =
            composed_bundle(vec![CapabilityId::CONSOLE_WRITE, CapabilityId::FS_ACCESS]);
        let app = load(&fs, anchor).expect("loads");
        assert_eq!(app.id(), "os.tairix.ps");
        // The full-word grant set is the intersection identity, so the
        // granted ceiling is exactly the manifest request.
        assert!(app.granted().contains(CapabilityId::CONSOLE_WRITE));
        assert!(app.granted().contains(CapabilityId::FS_ACCESS));
        assert_eq!(app.granted().len(), 2);
        // The spawnable image is byte-for-byte the on-disk `Run`.
        assert_eq!(app.run_image(), run.as_slice());
        // Every bundle the build plants delegates, so the gate's certificate
        // check ran and attributed the bundle to a developer.
        assert!(!app.publisher().is_none());
    }

    /// The store keys per-app state on the publisher, not on the build key,
    /// so re-signing a release must leave the identity untouched — otherwise
    /// an update would silently orphan the user's settings, secrets and
    /// blobs. This is the property the whole publisher/signer split exists
    /// for, so it is proved end-to-end through the real composer and gate.
    #[test]
    fn re_signing_a_release_keeps_the_publisher_identity() {
        let (first_fs, first_anchor, _) = composed_bundle_signed_by(&[7u8; 32], vec![]);
        let (next_fs, next_anchor, _) = composed_bundle_signed_by(&[21u8; 32], vec![]);
        assert_ne!(first_anchor, next_anchor, "the build key really rotated");

        let first = load(&first_fs, first_anchor).expect("loads");
        let next = load(&next_fs, next_anchor).expect("loads");
        assert_eq!(first.publisher(), next.publisher());
        assert!(!first.publisher().is_none());
    }

    /// A certificate delegates one signing key, and only that one. An
    /// attacker holding a signing key the trust root admits must not be able
    /// to reuse a publisher's genuine certificate — a real signature, just
    /// over a different message — to claim that publisher's per-app store.
    ///
    /// The forged bundle is composed *properly signed*, so the manifest
    /// signature passes and the refusal can only come from the certificate no
    /// longer covering this signer.
    #[test]
    fn a_genuine_certificate_does_not_transfer_to_another_signing_key() {
        let (donor_fs, _, _) = composed_bundle_signed_by(&[7u8; 32], vec![]);
        let donor = AppInfoHeader::from_bytes(
            donor_fs
                .files
                .get("/System/Commands/ps.app/AppInfo")
                .expect("donor manifest"),
        )
        .expect("donor decodes");

        let (fs, anchor, _) = composed_bundle_published_by(
            &[21u8; 32],
            PublisherSource::Certificate {
                pubkey: donor.publisher_pubkey,
                cert: donor.publisher_cert,
            },
            vec![],
        );
        assert_eq!(load(&fs, anchor), Err(AppError::PublisherCert));
    }

    /// A bundle walk the heap cannot hold is refused, never an abort, however
    /// many files the bundle holds: its paths and listings ask the heap only
    /// fallibly.
    ///
    /// Regression: the walk built its paths and listings infallibly.
    #[test]
    fn a_bundle_walk_the_heap_cannot_hold_is_refused() {
        let names: Vec<String> = (0..90)
            .map(|at| std::format!("/System/Commands/x.app/Help/{at:03}.md"))
            .collect();
        let mut files: Vec<(&str, &[u8])> = names
            .iter()
            .map(|name| (name.as_str(), &b"d"[..]))
            .collect();
        files.push(("/System/Commands/x.app/Run", b"run"));
        let fs = crate::test_bundle::MemFs::new(&files);
        let store = FsBundleStore::new(&fs, 0, &NoCaps);
        let read = crate::test_alloc::past_each_refusal(&Err(Errno::OutOfMemory), || {
            store
                .files("/System/Commands/x.app")
                .map(|files| files.iter().map(|file| file.bytes.len()).sum::<usize>())
        });
        assert_eq!(read, Ok(93));
    }

    #[test]
    fn the_run_binary_is_read_from_disk_exactly_once() {
        // Regression: the load gate used to read `Run` twice — once to hash the
        // bundle and again to fetch the entry-point image — which doubled the
        // disk I/O for the biggest file in a command bundle. It is read exactly
        // as many times as any other file of it, here the help document.
        let (fs, anchor, _) = composed_bundle(vec![]);
        load(&fs, anchor).expect("loads");
        let run_reads = fs.read_calls("/System/Commands/ps.app/Run");
        let help_reads = fs.read_calls("/System/Commands/ps.app/Help/en-US/ps.md");
        assert!(run_reads > 0, "the Run image must actually be read");
        assert_eq!(
            run_reads, help_reads,
            "Run is read once, not a second time for the entry image"
        );
    }

    /// A program is read a step at a time, so what another program wants of
    /// the volume meanwhile waits behind a step of it and not all of it.
    ///
    /// Regression: it was one read, which kept the volume for as long as
    /// megabytes took to come off the disk.
    #[test]
    fn a_large_file_is_read_a_step_at_a_time() {
        let mut run = vec![7u8; 3 * READ_STEP + 7];
        for step in 0..4 {
            run[step * READ_STEP] = b'0' + u8::try_from(step).expect("four steps");
        }
        let fs = crate::test_bundle::MemFs::new(&[("/System/Commands/x.app/Run", &run)]);
        let files = FsBundleStore::new(&fs, 0, &NoCaps)
            .files("/System/Commands/x.app")
            .expect("read");
        assert!(files.len() == 1 && files[0].bytes == run);
        assert_eq!(fs.read_calls("/System/Commands/x.app/Run"), 4);
    }

    /// A pace that counts what it is asked, and refuses past `most` steps.
    struct Counting {
        most: usize,
        steps: Cell<usize>,
        read: Cell<usize>,
    }

    impl Pace for Counting {
        fn before_step(&self, _file: &NodeHandle) -> Result<(), Errno> {
            assert_eq!(self.read.get(), 0, "nothing is read once all has been");
            self.steps.set(self.steps.get() + 1);
            (self.steps.get() <= self.most)
                .then_some(())
                .ok_or(Errno::Interrupted)
        }

        fn all_read(&self) {
            self.read.set(self.read.get() + 1);
        }
    }

    /// A store's pace is asked before anything is read, and again after each step's
    /// worth, small files among them, and told once when all has been read; refused
    /// there, the store reads no further.
    #[test]
    fn a_store_asks_its_pace_before_each_step_it_reads() {
        let run = vec![7u8; 2 * READ_STEP];
        let help: Vec<String> = (0..2 * READ_STEP / PAGE_SIZE)
            .map(|at| std::format!("/System/Commands/x.app/Help/{at:03}.md"))
            .collect();
        let mut files: Vec<(&str, &[u8])> =
            help.iter().map(|name| (name.as_str(), &b"d"[..])).collect();
        files.push(("/System/Commands/x.app/Run", &run));
        let fs = crate::test_bundle::MemFs::new(&files);
        let read = |most: usize| {
            let pace = Counting {
                most,
                steps: Cell::new(0),
                read: Cell::new(0),
            };
            let got = FsBundleStore::new(&fs, 0, &NoCaps)
                .paced_by(&pace)
                .files("/System/Commands/x.app")
                .map(|files| files.iter().map(|file| file.bytes.len()).sum::<usize>());
            (got, pace.steps.get(), pace.read.get())
        };
        let whole = run.len() + help.len();
        assert_eq!(
            read(usize::MAX),
            (Ok(whole), 4, 1),
            "once a step's worth, the first before any"
        );
        assert_eq!(read(1), (Err(Errno::Interrupted), 2, 0));
    }

    #[test]
    fn a_symlinked_bundle_file_is_refused_rather_than_read_through() {
        // A bundle is self-contained, so a link inside one could name
        // something outside it that the signature never covered. The walk
        // refuses one its folder lists; the manifest is read before that walk,
        // so the read itself has to refuse it.
        for (path, refusal) in [
            ("/System/Commands/ps.app/AppInfo", Errno::LinkLoop),
            ("/System/Commands/ps.app/Run", Errno::NotSupported),
            (
                "/System/Commands/ps.app/Help/en-US/ps.md",
                Errno::NotSupported,
            ),
        ] {
            let (fs, anchor, _) = composed_bundle(vec![]);
            let linked = fs.with_link(path);
            assert_eq!(
                load(&linked, anchor),
                Err(AppError::Store(refusal)),
                "a symlinked {path} must be refused, never read through"
            );
            assert_eq!(linked.read_calls(path), 0);
        }
    }

    /// Regression: the store checked a bundle file by path and then read it
    /// by path, following a final link, so a name swapped for a link between
    /// the two had it read whatever the link named.
    #[test]
    fn a_bundle_file_swapped_for_a_link_once_opened_is_read_as_the_node_opened() {
        let manifest = "/System/Commands/ps.app/AppInfo";
        let outside = "/Users/mallory/forged";
        let (fs, _, _) = composed_bundle(vec![]);
        let genuine = fs.files.get(manifest).expect("the manifest").clone();
        let mut fs = fs.with_swap(manifest, outside);
        fs.files.insert(outside.to_string(), b"forged".to_vec());
        let store = FsBundleStore::new(&fs, 1000, &NoCaps);
        assert_eq!(store.read_appinfo("/System/Commands/ps.app"), Ok(genuine));
        assert_eq!(
            fs.read_calls(outside),
            0,
            "nothing outside the bundle is read"
        );
    }

    /// Regression: a validly signed bundle on a `noexec` mount ran, since no
    /// read the load made consulted the mount's flags.
    #[test]
    fn a_bundle_served_by_a_noexec_mount_is_refused_at_its_first_read() {
        let (fs, anchor, _) = composed_bundle(vec![]);
        let fs = fs.with_noexec();
        assert_eq!(
            load(&fs, anchor),
            Err(AppError::Store(Errno::PermissionDenied))
        );
        assert_eq!(fs.read_calls("/System/Commands/ps.app/Run"), 0);
    }

    #[test]
    fn a_tampered_run_fails_the_content_hash() {
        let (mut fs, anchor, _) = composed_bundle(vec![]);
        fs.files
            .get_mut("/System/Commands/ps.app/Run")
            .expect("run present")[LoadHeader::WIRE_LEN + Segment::WIRE_LEN] ^= 0xFF;
        assert_eq!(
            load(&fs, anchor),
            Err(AppError::ContentHashMismatch),
            "a flipped byte in Run must break the signed content hash"
        );
    }

    #[test]
    fn a_foreign_signer_is_refused_before_cryptography() {
        let (fs, _anchor, _) = composed_bundle(vec![]);
        // The store bundle is internally consistent, but the kernel's
        // anchor is a different key: trust-rooting must refuse it.
        assert_eq!(load(&fs, [0x42; 32]), Err(AppError::Signature));
    }

    #[test]
    fn a_corrupted_signature_is_refused() {
        let (mut fs, anchor, _) = composed_bundle(vec![]);
        let appinfo = fs
            .files
            .get_mut("/System/Commands/ps.app/AppInfo")
            .expect("manifest present");
        // Flip a bit inside the trailing signature field.
        let sig_start = AppInfoHeader::signed_range().end;
        appinfo[sig_start] ^= 0x01;
        assert_eq!(load(&fs, anchor), Err(AppError::Signature));
    }

    #[test]
    fn the_content_hash_walk_refuses_a_hostile_deep_tree() {
        let (mut fs, anchor, _) = composed_bundle(vec![]);
        // Nest a file beyond the walk's depth bound inside Resources/.
        let deep = "/System/Commands/ps.app/Resources/a/b/c/d/e/f/g/h/i/j/x";
        fs.files.insert(deep.to_string(), vec![1]);
        let err = load(&fs, anchor).expect_err("deep tree refused");
        assert!(matches!(err, AppError::Store(Errno::OutOfRange)));
    }

    #[test]
    fn an_oversized_appinfo_is_refused_before_decoding() {
        let (mut fs, anchor, _) = composed_bundle(vec![]);
        fs.files.insert(
            "/System/Commands/ps.app/AppInfo".to_string(),
            vec![0u8; APPINFO_WIRE_MAX + 1],
        );
        let err = load(&fs, anchor).expect_err("oversized manifest refused");
        assert!(matches!(err, AppError::Store(Errno::LengthOutOfRange)));
    }

    /// Regression: the store read its manifests against a bound of its own
    /// that left the browsed types out, so a valid manifest declaring them
    /// near the ceiling was refused unread.
    #[test]
    fn a_manifest_at_the_wire_bound_is_read_whole() {
        let (mut fs, _, _) = composed_bundle(vec![]);
        fs.files.insert(
            "/System/Commands/ps.app/AppInfo".to_string(),
            vec![0u8; APPINFO_WIRE_MAX],
        );
        let store = FsBundleStore::new(&fs, 1000, &NoCaps);
        let read = store
            .read_appinfo("/System/Commands/ps.app")
            .expect("a manifest at the bound is read");
        assert_eq!(read.len(), APPINFO_WIRE_MAX);
    }

    const SAVER_SEED: [u8; 32] = [0x6B; 32];

    #[test]
    fn a_system_saver_loads_only_into_a_drawing_spawn() {
        let bundle = "/System/Screensavers/waves.app";
        let (fs, anchor) = composed_saver(bundle, &SAVER_SEED, SaverFeeds::NONE);
        let drawn = gate_load_at(&fs, anchor, bundle, LoadMode::Drawing).expect("loads");
        assert_eq!(drawn.kind(), ProgramKind::Screensaver);
        assert!(drawn.granted().is_empty());
        let refused = gate_load_at(&fs, anchor, bundle, LoadMode::Ordinary);
        assert_eq!(refused.err(), Some(AppError::DrawingOnly));
        assert_eq!(
            app_error_errno(AppError::DrawingOnly),
            Errno::PermissionDenied
        );
        let foreign = gate_load_at(&fs, [0x11; 32], bundle, LoadMode::Drawing);
        assert_eq!(
            foreign.err(),
            Some(AppError::Signature),
            "a system saver answers to the anchor"
        );
    }

    #[test]
    fn a_users_own_saver_loads_on_its_own_signature_without_a_system_feed() {
        let bundle = "/Users/ada/Library/Screensavers/waves.app";
        let (fs, _) = composed_saver(bundle, &SAVER_SEED, SaverFeeds::NONE);
        let drawn = gate_load_at(&fs, [0x11; 32], bundle, LoadMode::Drawing)
            .expect("an own saver needs no anchor");
        assert_eq!(drawn.kind(), ProgramKind::Screensaver);
        let fed = SaverFeeds::from_bits(tairix_abi::APPINFO_FLAG_FEED_MACHINE).expect("a feed");
        let (fs, _) = composed_saver(bundle, &SAVER_SEED, fed);
        assert_eq!(
            gate_load_at(&fs, [0x11; 32], bundle, LoadMode::Drawing).err(),
            Some(AppError::PrivilegedFeed)
        );
        assert_eq!(
            app_error_errno(AppError::PrivilegedFeed),
            Errno::PermissionDenied
        );
    }

    #[test]
    fn bundle_run_path_accepts_store_and_user_bundles() {
        let parsed = bundle_run_path(b"/System/Commands/ps.app/Run").expect("store bundle");
        assert_eq!(parsed.bundle, "/System/Commands/ps.app");
        assert_eq!(parsed.command, "ps");
        let parsed =
            bundle_run_path(b"/Users/ada/Applications/Example.app/Run").expect("user bundle");
        assert_eq!(parsed.bundle, "/Users/ada/Applications/Example.app");
        assert_eq!(parsed.command, "Example");
        let parsed = bundle_run_path(b"/System/Services/login.app/Run").expect("service bundle");
        assert_eq!(parsed.command, "login");
    }

    #[test]
    fn bundle_run_path_rejects_every_malformed_shape() {
        for path in [
            &b"ps.app/Run"[..],                  // relative
            b"/System/Commands/ps.app",          // no /Run
            b"/System/Commands/ps/Run",          // bundle dir not .app
            b"/System/Commands/.app/Run",        // empty stem
            b"/System/Commands/ps.app/Code/Run", // Run not at bundle root
            b"/System/../Users/ps.app/Run",      // traversal
            b"/System//Commands/ps.app/Run",     // empty component
            b"/System/./Commands/ps.app/Run",    // dot component
            b"/Run",                             // no bundle at all
            b"\xFF\xFEbad/ps.app/Run",           // not UTF-8
        ] {
            assert!(bundle_run_path(path).is_none(), "{path:?}");
        }
    }

    #[test]
    fn the_readiness_latch_resolves_one_way() {
        let store = AppStore::pending([9u8; 32]);
        assert!(store.is_pending());
        assert!(!store.is_available());
        store.note_available();
        assert!(!store.is_pending());
        assert!(store.is_available());
        // A late duplicate resolution cannot flip an answered latch.
        store.note_unavailable();
        assert!(store.is_available());
        assert_eq!(store.anchor(), [9u8; 32]);

        let dead = AppStore::pending([9u8; 32]);
        dead.note_unavailable();
        assert!(!dead.is_pending());
        assert!(!dead.is_available());
        dead.note_available();
        assert!(!dead.is_available());
    }

    /// What is read only for later waits for as long as the boot says, or until it is
    /// let before then, and no longer than its reader is wanted.
    #[test]
    fn what_is_read_for_later_waits_for_the_boot() {
        let boot = crate::test_boot::HostBoot::claim();
        let store: &'static AppStore =
            crate::forever(alloc::boxed::Box::new(AppStore::pending([9u8; 32])));
        store.await_ahead(|| panic!("nothing holds it"));

        store.hold_ahead(1_000);
        let timed = boot.spawn(move || store.await_ahead(|| false));
        boot.until_blocked(timed.id());
        boot.advance_clock(999);
        boot.until_blocked(timed.id());
        boot.advance_clock(1);
        timed.join();

        store.hold_ahead(crate::NO_DEADLINE);
        let held = boot.spawn(move || store.await_ahead(|| false));
        boot.until_blocked(held.id());
        store.let_ahead();
        held.join();
        store.hold_ahead(crate::NO_DEADLINE);
        store.await_ahead(|| true);
    }

    #[test]
    fn only_readonly_system_store_bundles_are_cacheable() {
        assert!(AppStore::cacheable_bundle("/System/Commands/ps.app"));
        assert!(AppStore::cacheable_bundle("/System/Applications/files.app"));
        assert!(AppStore::cacheable_bundle("/System/Services/login.app"));
        // A writable-volume bundle can change between launches.
        assert!(!AppStore::cacheable_bundle(
            "/Users/ada/Applications/Example.app"
        ));
        assert!(!AppStore::cacheable_bundle("/Users/ada/Commands/own.app"));
        // A sibling directory sharing a store's prefix is not the store.
        assert!(!AppStore::cacheable_bundle("/System/CommandsEvil/ps.app"));
        assert!(!AppStore::cacheable_bundle(
            "/System/ApplicationsEvil/files.app"
        ));
        // A store root itself is a directory, not a bundle.
        assert!(!AppStore::cacheable_bundle("/System/Commands"));
        assert!(!AppStore::cacheable_bundle("/System/Applications"));
        assert!(!AppStore::cacheable_bundle(
            "/Users/mallory/System/Commands/ps.app"
        ));
    }

    #[test]
    fn app_errors_map_to_stable_fail_closed_errnos() {
        assert_eq!(
            app_error_errno(AppError::Store(Errno::NotFound)),
            Errno::NotFound
        );
        assert_eq!(
            app_error_errno(AppError::Manifest(Errno::BadMagic)),
            Errno::BadMagic
        );
        assert_eq!(
            app_error_errno(AppError::InterfaceHashMismatch),
            Errno::AbiVersionUnsupported
        );
        assert_eq!(
            app_error_errno(AppError::Signature),
            Errno::SignatureInvalid
        );
        assert_eq!(
            app_error_errno(AppError::PublisherCert),
            Errno::SignatureInvalid
        );
        assert_eq!(
            app_error_errno(AppError::ContentHashMismatch),
            Errno::SignatureInvalid
        );
        assert_eq!(
            app_error_errno(AppError::RunImage(RxeError::BadMagic)),
            Errno::SignatureInvalid
        );
        assert_eq!(
            app_error_errno(AppError::Layout(BundleLayoutError::UnknownEntry)),
            Errno::PermissionDenied
        );
    }
}
