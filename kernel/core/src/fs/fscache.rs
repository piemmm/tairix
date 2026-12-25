//! Clean, rebuildable filesystem cache (`plans/SMARTRAM.md` section 6.1).
//!
//! [`CachedFs`] wraps a mounted volume's filesystem driver **below** the
//! VFS policy layer: every permission check (capability gate, ACL, mode
//! bits, mount flags) still runs in the secured VFS on every operation,
//! so a cache hit can never bypass authorisation — the cache only spares
//! the driver a repeated structural read of bytes the caller was just
//! authorised to see.
//!
//! # What is cached
//!
//! * File **data**, in page-sized chunks ([`ReclaimClass::CleanFileData`]).
//! * **Metadata** ([`ReclaimClass::FsMetadata`]): stat records
//!   (`node_info`), security records (`security`), name resolution
//!   (`lookup`), and directory entries (`read_dir`).
//!
//! Only *clean* state is cached: writes go straight to the driver
//! (write-through) and invalidate what they touch, so the cache never
//! holds dirty data and dropping any entry is always safe.
//!
//! # Coherence: one volume, one writer
//!
//! Every mutation of the volume flows through this wrapper — the `fs_*`
//! syscalls and the account-administration engine share the single
//! registered driver instance behind one `SleepLock`
//! (`LateFilesystem::register`). There is no second window onto the
//! device, so precise invalidation here is complete: `write_at` /
//! `truncate` / `punch` drop the file's data and stat, `create` / `remove` /
//! `rename` drop the affected lookups, directory entries and directory stats
//! and everything kept for the node removed, replaced or moved, and
//! `set_security` drops the node's security record. When a mutation's target
//! cannot be identified (an unexpected driver error while resolving it), the
//! **whole cache is purged** — fail closed, never a stale entry. The same
//! completeness is why the volume's directory watches are fed from here
//! ([`CachedFs::with_watch`], `docs/src/filesystem/watch.md`).
//!
//! On a format whose ids follow contents (`NodeIdentity::ContentDerived`) no
//! lookup or listing is kept at all: a write can change the id a name
//! answers, and only a lookup made after it knows the new one.
//!
//! A pin keeps nothing of its own in the cache. The unpin that frees a node
//! drops everything kept under its id, which a later node may take, and
//! releasing every hold purges the cache; on a format whose ids follow
//! contents every pin and unpin drops what is kept under the ids involved,
//! since the id the node is reported under moves. The change log keeps a
//! pinned node's place for its watchers until its last unpin.
//!
//! # Classification, bounds, eviction, and accounting
//!
//! At construction the cache declares its two [`CacheCandidate`]s —
//! clean file data and filesystem metadata, owned by the wrapped
//! volume, holding decrypted user data, precisely invalidated by the
//! volume's single writer, droppable on demand, with bounded per-entry
//! bookkeeping — and classifies them through the `tairix_reclaim`
//! admission gate. A refusal starts the cache poisoned: every
//! operation is served straight from the driver (fail closed, never an
//! unclassified cache).
//!
//! The cache is bounded by a [`CacheBudget`] derived from the kernel
//! heap size and accounted per class in a [`CacheAccounting`] ledger
//! (`tairix_reclaim`). An insert that would exceed the hard limit
//! first evicts least-recently-used entries down to the low watermark
//! (hysteresis), evicting file data before metadata
//! ([`ReclaimClass::reclaim_priority`]). Oversized entries (a name over
//! the component bound) are refused, never admitted unbounded. Every
//! payload buffer the cache copies is allocated fallibly, and every index
//! an entry is filed in makes its room before anything is evicted for the
//! entry or it is charged: an allocation failure refuses the entry, leaving
//! the cache exactly as it was, and the operation is served straight from
//! the driver. A directory's name index is charged the room it holds; the
//! room the other indexes keep beyond their entries goes back to the heap
//! at the first operation above normal pressure, and a forced shrink fits
//! them all.
//!
//! # Read size is a cost, never an admission rule
//!
//! **Every** read is cached, whatever its length: a read's size decides
//! how the miss is *fetched*, never whether the bytes are retained. A
//! miss issues **one** driver call for the whole run of consecutive
//! chunks the read still needs and the cache does not hold
//! ([`ReadStage`]), so a large sequential read pays one call per run
//! rather than one per page, and a repeat of it is served from RAM. The
//! residency bound is the budget and its LRU, not a hand-picked read
//! length: a bulk read that outgrows the budget evicts its own head as
//! it streams, and the whole class drains first under pressure.
//!
//! # Secret hygiene
//!
//! The volumes this wraps are encrypted at rest, so cached file bytes
//! and names are decrypted user data: every buffer the cache keeps or
//! copies erases itself as it is let go, on whichever path lets it go, so
//! reclaim never leaves plaintext in reusable heap memory.
//!
//! # Concurrency
//!
//! `CachedFs` lives inside the per-mount `SleepLock`, so one operation runs
//! at a time: a lookup racing an invalidation, or teardown racing either, is
//! impossible by construction. What it keeps lies in a cell of its own, let
//! go before the driver is asked for anything, so memory can be taken back
//! from a volume whose driver is waiting on its device ([`crate::reclaim`]).
//! An entry may therefore go between two holds of one operation, as it may
//! under pressure, and each hold looks for what it needs afresh.

use alloc::sync::Arc;
use alloc::vec::Vec;

use super::VfsError;
use core::borrow::Borrow;
use core::cmp::Ordering;
use core::mem::size_of;

use tairix_abi::driver::filesystem::{
    AllocationClass, DirEntry, DirVisit, FilesystemAttrs, FilesystemAttrsFs,
    FilesystemAttrsProvider, FilesystemLabel, FilesystemRead, FilesystemSecurity, FilesystemStats,
    FilesystemWrite, NameMatching, NodeId, NodeIdentity, NodeInfo, NodeKind, NodeSecurity,
    Unpinned, VolumeHost, VolumeStats, VolumeTitle,
};
use tairix_abi::driver::DriverHandle;
use tairix_abi::{DriverError, Errno};
use tairix_abi::{SeekRegion, TimesChange, TimesKept};
use tairix_collections::{OrderedMap, OrderedSet};
use tairix_kernel_mem::PAGE_SIZE;
use tairix_log::Sink;
use tairix_reclaim::{
    log_cache_poisoned, log_cache_refused, shrink_target, CacheAccounting, CacheBudget,
    CacheCandidate, CacheLedger, CachePolicy, InvalidationSource, MemoryPressure, PressureBand,
    RebuildCost, ReclaimClass, ReclaimOwner, ReclaimRule, Sensitivity,
};
use tairix_util::secret::{Wiped, WipedBuf};

use super::changelog::ChangeLog;
use super::path::MAX_COMPONENT_LEN;
use crate::cache_control::{CacheClass, CacheControl, CACHE_CONTROL};
use crate::fswatch::Claim;
use crate::memstats::MemStats;
use crate::reclaim::{CacheCell, Reclaim};
use crate::sleeplock::SleepLock;

/// A cached file-data chunk covers exactly one page-aligned window.
const CHUNK: usize = PAGE_SIZE;

/// Approximate per-entry bookkeeping cost (map nodes, key copies, the
/// LRU index) charged on top of an entry's payload so the ledger tracks
/// real heap footprint, not just payload bytes.
const ENTRY_OVERHEAD: usize = 96;

/// What a cached listing entry adds to [`VolumeCache::embedded`]: its key, in
/// B-tree nodes at least half full, with their share of the nodes above.
const EMBED_INDEX_OVERHEAD: usize = 3 * size_of::<(u64, u64, u64)>();

/// Which cache pool a key lives in, for the LRU index.
#[derive(Debug)]
enum KeyRef {
    /// `stat` pool: node id.
    Stat(u64),
    /// `sec` pool: node id.
    Sec(u64),
    /// `lookup` pool: (directory id, child name), the name wiped when the
    /// slot is let go.
    Lookup(u64, WipedBuf),
    /// `dirent` pool: (directory id, cursor).
    Dirent(u64, u64),
    /// `data` pool: (file id, chunk base offset).
    Data(u64, u64),
}

/// A cached `node_info` record.
struct StatEntry {
    info: NodeInfo,
    tick: u64,
}

/// A cached `security` record.
struct SecEntry {
    sec: NodeSecurity,
    tick: u64,
}

/// A cached positive `lookup` result.
struct LookupEntry {
    node: u64,
    tick: u64,
}

/// A cached `read_dir` entry: the fixed record plus its name bytes.
struct DirentEntry {
    entry: DirEntry,
    name: WipedBuf,
    tick: u64,
}

/// A cached file-data chunk. `bytes.len() < CHUNK` marks end-of-file at
/// `base + bytes.len()` — authoritative because every write to the
/// volume invalidates the file's chunks before the next read.
struct DataEntry {
    bytes: WipedBuf,
    tick: u64,
}

/// A cached name as its directory's lookup key: ordered as its bytes, so a
/// hit borrows the queried name.
struct NameKey(WipedBuf);

impl Borrow<[u8]> for NameKey {
    fn borrow(&self) -> &[u8] {
        &self.0
    }
}

impl PartialEq for NameKey {
    fn eq(&self, other: &Self) -> bool {
        self.0[..] == other.0[..]
    }
}

impl Eq for NameKey {}

impl PartialOrd for NameKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NameKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0[..].cmp(&other.0[..])
    }
}

/// One directory's cached names, and the room its index held when the
/// ledger was last charged for it.
struct Names {
    map: OrderedMap<NameKey, LookupEntry>,
    charged: usize,
}

impl Names {
    /// Charge `ledger` for what the index's room moved by since it was last
    /// charged, answering whether the ledger could account it.
    fn recharge(&mut self, ledger: &CacheAccounting) -> bool {
        let held = self.map.allocated_bytes();
        let recharged = ledger
            .resize_room(ReclaimClass::FsMetadata, self.charged, held)
            .is_ok();
        if recharged {
            self.charged = held;
        }
        recharged
    }
}

/// The clean, rebuildable filesystem cache wrapping one volume's driver.
///
/// See the module docs for the design; construct with [`CachedFs::new`]
/// at driver registration time.
pub struct CachedFs<F> {
    inner: F,
    /// What is kept of the volume, never held across a call into `inner`.
    kept: Arc<SleepLock<VolumeCache>>,
    /// The books `kept` charges its entries in.
    accounting: Arc<CacheAccounting>,
    /// Where every mutation is reported for the volume's watchers. Every
    /// mutation passes through here, so nothing on a mounted volume changes
    /// unreported — the same reason the invalidation is complete.
    changes: Option<ChangeLog>,
}

/// What a [`CachedFs`] keeps of its volume.
struct VolumeCache {
    budget: CacheBudget,
    /// The live cache-admission control (the operator's `cache.filesystem`
    /// / `cache.all` switch). Sampled at admission and at the head of every
    /// operation: when the filesystem class is disabled the cache admits
    /// nothing and purges what it holds, a real bypass. Defaults to the
    /// process-global [`CACHE_CONTROL`]; a test binds its own.
    control: &'static CacheControl,
    /// The system memory-pressure gauge, sampled at the head of every
    /// operation: the band's forced-shrink targets are applied before
    /// the cache is read or grown, and admission is refused outside
    /// normal pressure or when growth would dip into the reserve.
    pressure: &'static MemoryPressure,
    /// The audit sink a classification refusal or detected ledger
    /// defect reports through (`tairix_reclaim::audit`).
    sink: &'static (dyn Sink + Sync),
    accounting: Arc<CacheAccounting>,
    /// The classified admission policies (file data, metadata); `None`
    /// when classification refused, which poisons the cache from birth.
    policies: Option<(CachePolicy, CachePolicy)>,
    /// Monotonic recency counter; every touch assigns a fresh tick, so
    /// ticks are unique and the LRU maps are keyed by them.
    tick: u64,
    /// Books no longer balance (a ledger defect was detected): the
    /// cache has been purged and admits nothing further — every
    /// operation is served straight from the driver (fail closed).
    poisoned: bool,
    stat: OrderedMap<u64, StatEntry>,
    sec: OrderedMap<u64, SecEntry>,
    /// Positive lookup results, nested per directory so a hit borrows
    /// the queried name instead of allocating a tuple key.
    lookup: OrderedMap<u64, Names>,
    dirent: OrderedMap<(u64, u64), DirentEntry>,
    /// Each cached listing entry by `(child, dir, cursor)`, so a change to a
    /// node drops exactly the entries embedding its metadata, in every
    /// directory that names it. One flat set, so a node named once costs one
    /// key rather than a tree of its own.
    embedded: OrderedSet<(u64, u64, u64)>,
    data: OrderedMap<(u64, u64), DataEntry>,
    /// LRU index of the data pool, keyed by tick (oldest first).
    lru_data: OrderedMap<u64, KeyRef>,
    /// LRU index of the metadata pools, keyed by tick (oldest first).
    lru_meta: OrderedMap<u64, KeyRef>,
    /// An entry left an index outside a forced shrink, so the index may
    /// hold room it no longer needs.
    slack: bool,
    /// The directory whose name index an admission made room in: an
    /// eviction for that admission leaves the index standing, emptied or
    /// not, for the name about to be filed.
    filing: Option<u64>,
}

/// The single source of this cache's label stem. The cache-wide audit
/// label and both per-pool ledger labels below are built from this one
/// token, so renaming the cache cannot leave the spellings out of step.
macro_rules! cache_label {
    () => {
        "clean_fs"
    };
}

/// The fixed `cache` label this cache's whole-cache audit records carry
/// (poisoning purges both pools, so it is one event about the cache).
const CACHE_LABEL: &str = cache_label!();

/// The clean-file-data pool's label: the row it occupies in the per-cache
/// export, and the label its own classification refusal is logged under.
const DATA_LABEL: &str = concat!(cache_label!(), ".data");

/// The filesystem-metadata pool's label, the sibling of [`DATA_LABEL`].
const METADATA_LABEL: &str = concat!(cache_label!(), ".metadata");

impl<F> CachedFs<F> {
    /// The cache's declared candidates: clean file data and filesystem
    /// metadata for the volume `owner`, both decrypted user data (the
    /// volumes are encrypted at rest), both precisely invalidated by
    /// the volume's single writer, both droppable on demand. The
    /// metadata pool's worst-case per-entry bookkeeping carries a name
    /// component copy on top of the fixed overhead.
    fn candidates(owner: ReclaimOwner) -> (CacheCandidate, CacheCandidate) {
        let data = CacheCandidate {
            class: Some(ReclaimClass::CleanFileData),
            owner: Some(owner),
            rebuild_cost: RebuildCost::Cheap,
            sensitivity: Some(Sensitivity::UserData),
            invalidation: Some(InvalidationSource::SourceMutation),
            rule: Some(ReclaimRule::Drop),
            entry_metadata_bytes: ENTRY_OVERHEAD,
        };
        let metadata = CacheCandidate {
            class: Some(ReclaimClass::FsMetadata),
            rebuild_cost: RebuildCost::Moderate,
            entry_metadata_bytes: ENTRY_OVERHEAD + MAX_COMPONENT_LEN,
            ..data
        };
        (data, metadata)
    }

    /// Wrap `inner` with an empty cache bounded by `budget`, charged to
    /// the volume `owner` and governed by the system `pressure` gauge.
    ///
    /// Both candidate declarations pass the `tairix_reclaim`
    /// classification gate; a refusal poisons the cache from birth, so
    /// every operation is served straight from the driver — fail
    /// closed, the volume still works.
    ///
    /// # Errors
    ///
    /// [`VfsError::OutOfMemory`] when the cache or its accounting cannot be
    /// allocated.
    pub fn new(
        inner: F,
        budget: CacheBudget,
        owner: ReclaimOwner,
        pressure: &'static MemoryPressure,
        sink: &'static (dyn Sink + Sync),
    ) -> Result<Self, VfsError> {
        let (data, metadata) = Self::candidates(owner);
        let policies = match (data.classify(), metadata.classify()) {
            (Ok(data), Ok(metadata)) => Some((data, metadata)),
            (data, metadata) => {
                for (label, refusal) in [
                    data.err().map(|refusal| (DATA_LABEL, refusal)),
                    metadata.err().map(|refusal| (METADATA_LABEL, refusal)),
                ]
                .into_iter()
                .flatten()
                {
                    log_cache_refused(sink, label, Some(owner), refusal);
                }
                None
            }
        };
        let accounting = Arc::try_new(CacheAccounting::new()).map_err(|_| VfsError::OutOfMemory)?;
        let kept = VolumeCache {
            budget,
            control: &CACHE_CONTROL,
            pressure,
            sink,
            accounting: Arc::clone(&accounting),
            policies,
            tick: 0,
            poisoned: policies.is_none(),
            stat: OrderedMap::new(),
            sec: OrderedMap::new(),
            lookup: OrderedMap::new(),
            dirent: OrderedMap::new(),
            embedded: OrderedSet::new(),
            data: OrderedMap::new(),
            lru_data: OrderedMap::new(),
            lru_meta: OrderedMap::new(),
            slack: false,
            filing: None,
        };
        Ok(Self {
            inner,
            kept: Arc::try_new(SleepLock::new(kept)).map_err(|_| VfsError::OutOfMemory)?,
            accounting,
            changes: None,
        })
    }

    /// Report every mutation to the volume's watch table, claimed for this
    /// wrapper.
    #[must_use]
    pub fn with_watch(mut self, claim: Claim) -> Self {
        self.changes = Some(ChangeLog::new(claim));
        self
    }

    /// Bind a specific [`CacheControl`] instead of the process-global
    /// [`CACHE_CONTROL`] this cache consults by default.
    ///
    /// Production wraps every volume through [`CachedFs::new`], which binds
    /// the shared global the unlock path applies the operator's
    /// configuration to; this builder lets a host test drive the disable
    /// path against its own control without touching that global.
    #[must_use]
    pub fn with_cache_control(self, control: &'static CacheControl) -> Self {
        self.kept.lock().control = control;
        self
    }

    /// The cache's byte ledger and event counters.
    #[must_use]
    pub fn accounting(&self) -> &CacheAccounting {
        &self.accounting
    }

    /// List the cache's two classified pools with `stats`, for reclaim to
    /// take back and for the per-cache export.
    ///
    /// Both are listed, because both are really held: a registry given
    /// only the file-data pool would report the metadata pool as empty
    /// while the ledger behind it says otherwise. A cache classification
    /// refused at birth lists nothing: it admits nothing, and the refusal is
    /// already in the audit log with its reason.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when either cannot be listed; the cache is then
    /// to be let go, since nothing could take its memory back.
    pub fn register(&self, stats: &MemStats) -> Result<(), Errno> {
        let cell: Arc<CacheCell> = self.kept.clone();
        let budget = self.budget();
        for ledger in self.ledgers().into_iter().flatten() {
            stats.register_cache(ledger, budget, &cell)?;
        }
        Ok(())
    }

    /// The cache's two pools described for the registry, each under its own
    /// label, so the two rows a mount contributes name the pool they measure
    /// instead of leaving a reader to infer it from the class column; the
    /// volume charged separates one mount's rows from another's. `None` when
    /// classification refused the cache.
    fn ledgers(&self) -> Option<[CacheLedger; 2]> {
        let (data, metadata) = self.kept.lock().policies?;
        Some(
            [(DATA_LABEL, data), (METADATA_LABEL, metadata)].map(|(label, policy)| {
                CacheLedger::new(
                    label,
                    policy.owner(),
                    policy.class(),
                    Arc::clone(&self.accounting),
                )
            }),
        )
    }

    /// The cache's grow/shrink bounds.
    #[must_use]
    pub fn budget(&self) -> CacheBudget {
        self.kept.lock().budget
    }

    /// The owner the cache's memory is charged to, or `None` when
    /// classification refused the cache (it is then poisoned and
    /// admits nothing).
    #[must_use]
    pub fn owner(&self) -> Option<ReclaimOwner> {
        self.kept.lock().owner()
    }

    /// Drop what a change to `node`'s record staled: its stat, and every
    /// listing carrying it.
    fn invalidate_record(&self, node: NodeId) {
        let mut kept = self.kept.lock();
        kept.invalidate_stat(node.raw());
        kept.invalidate_dirents_embedding(node.raw());
    }

    /// The wrapped driver, for the host tests' call counting.
    #[cfg(test)]
    pub(crate) fn inner_driver(&self) -> &F {
        &self.inner
    }
}

impl VolumeCache {
    /// The owner the cache's memory is charged to, or `None` when
    /// classification refused it.
    fn owner(&self) -> Option<ReclaimOwner> {
        self.policies.map(|(data, _)| data.owner())
    }

    /// The next unique recency tick.
    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    /// Copy `bytes` into a fresh exact-capacity buffer that erases itself as
    /// it is let go, fallibly: an allocation failure yields `None` and the
    /// caller refuses the entry instead of aborting on heap exhaustion.
    fn try_copy(bytes: &[u8]) -> Option<WipedBuf> {
        let mut out = Vec::new();
        out.try_reserve_exact(bytes.len()).ok()?;
        out.extend_from_slice(bytes);
        Some(WipedBuf::new(out))
    }

    /// The ledger class an LRU key belongs to.
    fn class_of(key: &KeyRef) -> ReclaimClass {
        match key {
            KeyRef::Data(..) => ReclaimClass::CleanFileData,
            _ => ReclaimClass::FsMetadata,
        }
    }

    /// The accounted `(payload, metadata)` cost of a lookup of a
    /// `name_len`-byte name: the cached content is the resolved node id,
    /// and the name is carried twice as bookkeeping, as the map key and the
    /// LRU key's copy.
    const fn lookup_cost(name_len: usize) -> (usize, usize) {
        (8, ENTRY_OVERHEAD.saturating_add(name_len.saturating_mul(2)))
    }

    /// The accounted `(payload, metadata)` byte cost of an LRU key's
    /// entry: the cached content, and the per-entry bookkeeping (the
    /// fixed overhead plus any key-copy bytes) on top of it.
    fn cost_of(&self, key: &KeyRef) -> (usize, usize) {
        match key {
            KeyRef::Stat(_) => (size_of::<NodeInfo>(), ENTRY_OVERHEAD),
            KeyRef::Sec(_) => (size_of::<NodeSecurity>(), ENTRY_OVERHEAD),
            KeyRef::Lookup(_, name) => Self::lookup_cost(name.len()),
            KeyRef::Dirent(dir, cursor) => (
                self.dirent
                    .get(&(*dir, *cursor))
                    .map_or(0, |e| e.name.len().saturating_add(size_of::<DirEntry>())),
                ENTRY_OVERHEAD + EMBED_INDEX_OVERHEAD,
            ),
            KeyRef::Data(file, base) => (
                self.data.get(&(*file, *base)).map_or(0, |e| e.bytes.len()),
                ENTRY_OVERHEAD,
            ),
        }
    }

    /// Remove the entry `key` names, its buffers erasing themselves, dropping
    /// its LRU index slot, and discharging its cost. Returns the removed
    /// entry's tick, or `None` when it was already gone.
    fn remove_entry(&mut self, key: &KeyRef) -> Option<u64> {
        let cost = self.cost_of(key);
        let tick = match key {
            KeyRef::Stat(node) => self.stat.remove(node).map(|e| e.tick),
            KeyRef::Sec(node) => self.sec.remove(node).map(|e| e.tick),
            KeyRef::Lookup(dir, name) => {
                let name: &[u8] = name;
                let removed = self
                    .lookup
                    .get_mut(dir)
                    .and_then(|names| names.map.remove(name))
                    .map(|entry| entry.tick);
                if self.filing != Some(*dir) {
                    self.drop_names_if_empty(*dir);
                }
                removed
            }
            KeyRef::Dirent(dir, cursor) => self.dirent.remove(&(*dir, *cursor)).map(|e| {
                self.embedded.remove(&(e.entry.node.raw(), *dir, *cursor));
                e.tick
            }),
            KeyRef::Data(file, base) => self.data.remove(&(*file, *base)).map(|e| e.tick),
        }?;
        self.release_slot(Self::class_of(key), cost, tick);
        Some(tick)
    }

    /// Drop the recency slot at `tick` of an entry of `class` just taken
    /// out, and give the ledger back its `(payload, metadata)` cost.
    fn release_slot(
        &mut self,
        class: ReclaimClass,
        (payload, metadata): (usize, usize),
        tick: u64,
    ) {
        self.lru_of(class).remove(&tick);
        self.slack = true;
        if self.accounting.discharge(class, payload, metadata).is_err() {
            self.poison("ledger_imbalance");
        }
    }

    /// Let `dir`'s name index go once it holds no name, giving the ledger
    /// back the room it was charged.
    fn drop_names_if_empty(&mut self, dir: u64) {
        if self
            .lookup
            .get(&dir)
            .is_some_and(|names| names.map.is_empty())
        {
            if let Some(names) = self.lookup.remove(&dir) {
                self.release_room(names.charged);
            }
        }
    }

    /// Give the ledger back `bytes` of a let-go name index's room.
    fn release_room(&mut self, bytes: usize) {
        if self
            .accounting
            .resize_room(ReclaimClass::FsMetadata, bytes, 0)
            .is_err()
        {
            self.poison("ledger_imbalance");
        }
    }

    /// The recency index the entries of `class` are slotted in.
    fn lru_of(&mut self, class: ReclaimClass) -> &mut OrderedMap<u64, KeyRef> {
        match class {
            ReclaimClass::CleanFileData => &mut self.lru_data,
            _ => &mut self.lru_meta,
        }
    }

    /// Drop every cached entry (zeroed) and admit nothing further: the
    /// fail-closed response to the internal defect named by `cause`.
    /// The driver keeps serving every operation; only the cache is
    /// disabled. The defect is counted and reported once through the
    /// audit sink; a cache already poisoned (including from birth)
    /// does not report again.
    fn poison(&mut self, cause: &'static str) {
        if !self.poisoned {
            // The poison disables the whole cache, so the failure hits
            // both classes it serves.
            self.accounting.record_failure(ReclaimClass::CleanFileData);
            self.accounting.record_failure(ReclaimClass::FsMetadata);
            log_cache_poisoned(self.sink, CACHE_LABEL, self.owner(), cause);
        }
        self.poisoned = true;
        self.purge();
    }

    /// Drop every cached entry, each buffer erasing itself, and rebalance
    /// the ledger to empty, every index giving its room back. Every
    /// whole-cache drain is counted as a teardown.
    fn purge(&mut self) {
        // A whole-cache drain hits both classes this cache serves.
        self.accounting.record_teardown(ReclaimClass::CleanFileData);
        self.accounting.record_teardown(ReclaimClass::FsMetadata);
        self.stat.clear();
        self.sec.clear();
        self.lookup.clear();
        self.dirent.clear();
        self.embedded.clear();
        self.data.clear();
        self.lru_data.clear();
        self.lru_meta.clear();
        self.accounting.zero_ledger();
        self.slack = false;
    }

    /// Evict least-recently-used entries until the ledger total is at
    /// most `target`, taking file data before metadata.
    fn evict_until(&mut self, target: usize) {
        while self.accounting.total_bytes() > target
            && (self.evict_oldest(ReclaimClass::CleanFileData)
                || self.evict_oldest(ReclaimClass::FsMetadata))
        {}
    }

    /// Evict the least recently used entry of `class`, answering whether one
    /// went.
    fn evict_oldest(&mut self, class: ReclaimClass) -> bool {
        let Some((_, key)) = self.lru_of(class).pop_first() else {
            return false;
        };
        if self.remove_entry(&key).is_none() {
            // An index entry with no backing entry is a ledger defect; fail
            // closed rather than go on.
            self.poison("orphan_index_slot");
            return false;
        }
        self.accounting.record_eviction();
        true
    }

    /// Apply the current pressure band's forced-shrink targets, called
    /// at the head of every cache-touching operation before the cache
    /// is read or grown (`plans/SMARTRAM.md` section 7). Eviction takes file data
    /// before metadata, so the combined ceiling — resident metadata
    /// capped at its own class target plus file data capped at its
    /// own — shrinks each class exactly to its band target: at mild
    /// pressure clean file data drops to the low watermark, at moderate
    /// it drains fully while metadata is capped at the low watermark, and
    /// at severe or critical pressure everything goes. Every evicted
    /// buffer erases itself on the way out, and at any band above normal
    /// the room an earlier removal left in an index goes back to the heap.
    fn enforce_pressure(&mut self) {
        if self.poisoned {
            return;
        }
        // The operator disabled the filesystem cache (`cache.filesystem` or
        // the master `cache.all` off): drop everything it holds (zeroed by
        // `purge`) and admit nothing further — a real bypass, the volume
        // keeps serving from the driver. Re-enabling lets the next
        // admission refill it.
        if !self.control.admits(CacheClass::Filesystem) {
            if self.accounting.total_bytes() > 0 {
                self.purge();
            }
            return;
        }
        let band = self.pressure.sample();
        let data_target = shrink_target(band, ReclaimClass::CleanFileData, self.budget);
        let meta_target = shrink_target(band, ReclaimClass::FsMetadata, self.budget);
        let data_bytes = self.accounting.class_bytes(ReclaimClass::CleanFileData);
        let meta_bytes = self.accounting.class_bytes(ReclaimClass::FsMetadata);
        let target = meta_bytes
            .min(meta_target)
            .saturating_add(data_bytes.min(data_target));
        if self.accounting.total_bytes() > target {
            // Attribute the pass to each class whose footprint exceeds
            // its own band target — the classes the shrink will hit.
            if data_bytes > data_target {
                self.accounting
                    .record_pressure_shrink(ReclaimClass::CleanFileData);
            }
            if meta_bytes > meta_target {
                self.accounting
                    .record_pressure_shrink(ReclaimClass::FsMetadata);
            }
            self.evict_until(target);
            self.release_index_room();
        } else if self.slack && band > PressureBand::Normal {
            self.release_flat_room();
        }
    }

    /// The cache under the current band's targets, for the look an operation
    /// starts with.
    fn settled(&mut self) -> &mut Self {
        self.enforce_pressure();
        self
    }

    /// Give the heap back the index room a forced shrink freed: all of an
    /// index it emptied, and what a fitted arena spares of the rest, each
    /// directory's name index giving the ledger back what it no longer holds.
    fn release_index_room(&mut self) {
        let mut balanced = true;
        for names in self.lookup.values_mut() {
            // A refused fit keeps the room it had, every entry in place.
            let _ = names.map.try_shrink_to_fit();
            balanced &= names.recharge(&self.accounting);
        }
        if balanced {
            self.release_flat_room();
        } else {
            self.poison("ledger_imbalance");
        }
    }

    /// Give the heap back what the flat indexes hold beyond their entries:
    /// room the ledger is charged nothing for, so it goes back under any
    /// band above normal, not only after a forced shrink.
    fn release_flat_room(&mut self) {
        // A refused fit keeps the room it had, every entry in place.
        let _ = [
            self.stat.try_shrink_to_fit(),
            self.sec.try_shrink_to_fit(),
            self.lookup.try_shrink_to_fit(),
            self.dirent.try_shrink_to_fit(),
            self.embedded.try_shrink_to_fit(),
            self.data.try_shrink_to_fit(),
            self.lru_data.try_shrink_to_fit(),
            self.lru_meta.try_shrink_to_fit(),
        ];
        self.slack = false;
    }

    /// Cache the entry read at `cursor` of `dir`, and the child's stat record
    /// it carries, so a follow-up listing or `node_info` is a hit.
    fn admit_dirent(&mut self, dir: u64, cursor: u64, entry: DirEntry, name: WipedBuf) {
        if name.len() <= MAX_COMPONENT_LEN {
            let cost = (
                name.len().saturating_add(size_of::<DirEntry>()),
                ENTRY_OVERHEAD + EMBED_INDEX_OVERHEAD,
            );
            let room = |cache: &mut Self| {
                cache.dirent.try_reserve(1).ok()?;
                cache.embedded.try_reserve(1).ok().map(|()| ((), 0))
            };
            if let Some((tick, ())) = self.admit(KeyRef::Dirent(dir, cursor), cost, room) {
                let filed = self
                    .dirent
                    .try_insert((dir, cursor), DirentEntry { entry, name, tick })
                    .is_ok()
                    && self
                        .embedded
                        .try_insert((entry.node.raw(), dir, cursor))
                        .is_ok();
                if !filed {
                    self.poison("index_divergence");
                }
            }
        } else {
            self.accounting.record_refusal(ReclaimClass::FsMetadata);
        }
        let child = entry.node.raw();
        if !self.stat.contains_key(&child) {
            self.keep_stat(child, entry.info);
        }
    }

    /// Keep `info` as `node`'s stat record, unless the cache refuses it.
    fn keep_stat(&mut self, node: u64, info: NodeInfo) {
        let room = |cache: &mut Self| cache.stat.try_reserve(1).ok().map(|()| ((), 0));
        let cost = (size_of::<NodeInfo>(), ENTRY_OVERHEAD);
        if let Some((tick, ())) = self.admit(KeyRef::Stat(node), cost, room) {
            if self
                .stat
                .try_insert(node, StatEntry { info, tick })
                .is_err()
            {
                self.poison("index_divergence");
            }
        }
    }

    /// Admit an entry of `payload` cached-content bytes plus `metadata`
    /// bookkeeping bytes under `key`: `room` makes the entry's room in its
    /// pool and answers what it made, with the bytes of index room the
    /// entry's filing charges besides, and only then is anything evicted for
    /// the entry. Returns the recency tick to store in the entry and what
    /// `room` made, or `None` when the entry is refused (over budget,
    /// poisoned, growth is forbidden by the pressure band or would dip into
    /// the reserve, the ledger cannot account it, or an index cannot grow)
    /// — the caller then serves without caching. An eviction only adds to
    /// the room an index has made, so a refusal for want of room leaves the
    /// cache exactly as it was.
    fn admit<R>(
        &mut self,
        key: KeyRef,
        (payload, metadata): (usize, usize),
        room: impl FnOnce(&mut Self) -> Option<(R, usize)>,
    ) -> Option<(u64, R)> {
        let class = Self::class_of(&key);
        if !self.control.admits(CacheClass::Filesystem) || self.poisoned {
            self.accounting.record_refusal(class);
            return None;
        }
        let cost = payload.saturating_add(metadata);
        // One reading, both bounds: the band's ceiling for this entry's
        // class and the reserve floor it leaves.
        let mut allowance = self.pressure.growth_allowance();
        let ceiling = shrink_target(allowance.band(), class, self.budget);
        if !allowance.take(class, self.budget, cost) {
            self.accounting.record_refusal(class);
            return None;
        }
        let made = if self.lru_of(class).try_reserve(1).is_ok() {
            room(self)
        } else {
            None
        };
        let Some((made, filed_room)) = made else {
            self.accounting.record_refusal(class);
            return None;
        };
        let cost = cost.saturating_add(filed_room);
        if self.accounting.total_bytes().saturating_add(cost) > ceiling {
            let headroom = self.budget.low().min(ceiling.saturating_sub(cost));
            self.evict_until(headroom);
            if self.poisoned {
                self.accounting.record_refusal(class);
                return None;
            }
        }
        if self.accounting.charge(class, payload, metadata).is_err() {
            self.accounting.record_refusal(class);
            return None;
        }
        let tick = self.next_tick();
        if self.lru_of(class).try_insert(tick, key).is_err() {
            self.poison("index_divergence");
            return None;
        }
        Some((tick, made))
    }

    /// Refresh the recency of the `class` entry slotted at `old_tick`,
    /// answering the tick it holds now: `old_tick` still where its index
    /// has no room to move it, since a hit is served either way.
    fn touch(&mut self, class: ReclaimClass, old_tick: u64) -> u64 {
        let tick = self.next_tick();
        let lru = self.lru_of(class);
        if lru.try_reserve(1).is_err() {
            return old_tick;
        }
        let Some(key) = lru.remove(&old_tick) else {
            return old_tick;
        };
        if lru.try_insert(tick, key).is_err() {
            self.poison("index_divergence");
            return old_tick;
        }
        tick
    }

    /// The byte offset of `pos` within its containing chunk. The
    /// remainder of a division by [`CHUNK`] always fits `usize`.
    #[allow(clippy::cast_possible_truncation)]
    fn offset_in_chunk(pos: u64, base: u64) -> usize {
        (pos - base) as usize
    }
}

impl VolumeCache {
    /// Refresh and answer the stat record kept for `node`, counting the hit
    /// or the miss.
    fn stat_hit(&mut self, node: u64) -> Option<NodeInfo> {
        let Some((info, old_tick)) = self.stat.get(&node).map(|entry| (entry.info, entry.tick))
        else {
            self.accounting.record_miss(ReclaimClass::FsMetadata);
            return None;
        };
        let tick = self.touch(ReclaimClass::FsMetadata, old_tick);
        if let Some(entry) = self.stat.get_mut(&node) {
            entry.tick = tick;
        }
        self.accounting.record_hit(ReclaimClass::FsMetadata);
        Some(info)
    }

    /// Refresh and answer the security record kept for `node`, counting the
    /// hit or the miss.
    fn sec_hit(&mut self, node: u64) -> Option<NodeSecurity> {
        let Some((sec, old_tick)) = self.sec.get(&node).map(|entry| (entry.sec, entry.tick)) else {
            self.accounting.record_miss(ReclaimClass::FsMetadata);
            return None;
        };
        let tick = self.touch(ReclaimClass::FsMetadata, old_tick);
        if let Some(entry) = self.sec.get_mut(&node) {
            entry.tick = tick;
        }
        self.accounting.record_hit(ReclaimClass::FsMetadata);
        Some(sec)
    }

    /// Keep `sec` as `node`'s security record, unless the cache refuses it.
    fn keep_sec(&mut self, node: u64, sec: NodeSecurity) {
        let room = |cache: &mut Self| cache.sec.try_reserve(1).ok().map(|()| ((), 0));
        let cost = (size_of::<NodeSecurity>(), ENTRY_OVERHEAD);
        if let Some((tick, ())) = self.admit(KeyRef::Sec(node), cost, room) {
            if self.sec.try_insert(node, SecEntry { sec, tick }).is_err() {
                self.poison("index_divergence");
            }
        }
    }

    /// Refresh the listing entry kept for `cursor` of `dir` and copy its name
    /// into `name`, answering the entry and the name's length.
    fn dirent_hit(
        &mut self,
        dir: u64,
        cursor: u64,
        name: &mut [u8; MAX_COMPONENT_LEN],
    ) -> Option<(DirEntry, usize)> {
        let kept = self.dirent.get(&(dir, cursor))?;
        let (entry, len, old_tick) = (kept.entry, kept.name.len(), kept.tick);
        name.get_mut(..len)?.copy_from_slice(&kept.name);
        let tick = self.touch(ReclaimClass::FsMetadata, old_tick);
        if let Some(kept) = self.dirent.get_mut(&(dir, cursor)) {
            kept.tick = tick;
        }
        self.accounting.record_hit(ReclaimClass::FsMetadata);
        Some((entry, len))
    }

    /// The node `dir/name` is kept as naming.
    fn named(&self, dir: u64, name: &[u8]) -> Option<u64> {
        self.lookup
            .get(&dir)
            .and_then(|names| names.map.get(name))
            .map(|entry| entry.node)
    }

    /// Refresh and answer the node `dir/name` is kept as naming, counting the
    /// hit or the miss.
    fn lookup_hit(&mut self, dir: u64, name: &[u8]) -> Option<u64> {
        let found = self
            .lookup
            .get(&dir)
            .and_then(|names| names.map.get(name))
            .map(|entry| (entry.node, entry.tick));
        let Some((node, old_tick)) = found else {
            self.accounting.record_miss(ReclaimClass::FsMetadata);
            return None;
        };
        let tick = self.touch(ReclaimClass::FsMetadata, old_tick);
        if let Some(entry) = self
            .lookup
            .get_mut(&dir)
            .and_then(|names| names.map.get_mut(name))
        {
            entry.tick = tick;
        }
        self.accounting.record_hit(ReclaimClass::FsMetadata);
        Some(node)
    }

    /// Keep `dir/name` as naming `node`, unless the cache refuses it.
    fn keep_lookup(&mut self, dir: u64, name: &[u8], node: u64) {
        // A name over the VFS component bound is unbounded input from
        // the cache's point of view and is served uncached.
        if name.len() > MAX_COMPONENT_LEN {
            self.accounting.record_refusal(ReclaimClass::FsMetadata);
            return;
        }
        let Some(key_name) = Self::try_copy(name) else {
            self.accounting.record_refusal(ReclaimClass::FsMetadata);
            return;
        };
        let Some(entry_name) = Self::try_copy(name).map(NameKey) else {
            self.accounting.record_refusal(ReclaimClass::FsMetadata);
            return;
        };
        // Room for the name in its directory's index, which an eviction for
        // it leaves standing, or an index of its own where the directory has
        // none yet.
        let room = |cache: &mut Self| {
            if let Some(names) = cache.lookup.get_mut(&dir) {
                names.map.try_reserve(1).ok()?;
                if !names.recharge(&cache.accounting) {
                    cache.poison("ledger_imbalance");
                    return None;
                }
                cache.filing = Some(dir);
                return Some((None, 0));
            }
            cache.lookup.try_reserve(1).ok()?;
            let map = OrderedMap::try_with_capacity(1).ok()?;
            let held = map.allocated_bytes();
            Some((Some(Names { map, charged: 0 }), held))
        };
        let cost = Self::lookup_cost(name.len());
        let admitted = self.admit(KeyRef::Lookup(dir, key_name), cost, room);
        self.filing = None;
        let Some((tick, fresh)) = admitted else {
            // An eviction ahead of the refusal may have emptied the index the
            // name was to join.
            self.drop_names_if_empty(dir);
            return;
        };
        let entry = LookupEntry { node, tick };
        if let Some(mut names) = fresh {
            if names.map.try_insert(entry_name, entry).is_err() {
                self.poison("index_divergence");
            } else if !names.recharge(&self.accounting) {
                self.poison("ledger_imbalance");
            } else if self.lookup.try_insert(dir, names).is_err() {
                self.poison("index_divergence");
            }
        } else {
            let filed = self
                .lookup
                .get_mut(&dir)
                .is_some_and(|names| names.map.try_insert(entry_name, entry).is_ok());
            if !filed {
                self.poison("index_divergence");
            }
        }
    }

    /// Drop what a byte write of `node` staled: its contents and size, and
    /// every listing carrying them. On a format whose `ids_follow_contents`
    /// the write may have moved the node off `node`, which a later node can
    /// then take, so everything kept under it goes.
    fn invalidate_written(&mut self, node: u64, ids_follow_contents: bool) {
        self.invalidate_dirents_embedding(node);
        if ids_follow_contents {
            self.invalidate_node(node);
        } else {
            self.invalidate_stat(node);
            self.invalidate_data(node);
        }
    }

    /// Drop what a change to the names in `dir` staled: its lookups, its
    /// listing, and its own stat with every listing carrying it.
    fn invalidate_directory(&mut self, dir: u64) {
        self.invalidate_lookups(dir);
        self.invalidate_dirents(dir);
        self.invalidate_stat(dir);
        self.invalidate_dirents_embedding(dir);
    }

    /// Drop every cached lookup under `dir`.
    ///
    /// Used when a mutation changes the directory's name bindings
    /// (`create` / `remove` / `rename`): name matching policy belongs to
    /// the driver and may fold case, so an exact-byte removal could
    /// leave a differently-spelled alias of the same binding standing —
    /// the whole directory's lookups go instead (fail closed). Its map is
    /// taken out whole, so no name is copied to find the next.
    fn invalidate_lookups(&mut self, dir: u64) {
        let Some(mut names) = self.lookup.remove(&dir) else {
            return;
        };
        while let Some((name, entry)) = names.map.pop_first() {
            if !self.poisoned {
                let cost = Self::lookup_cost(name.0.len());
                self.release_slot(ReclaimClass::FsMetadata, cost, entry.tick);
                self.accounting.record_invalidation();
            }
        }
        if !self.poisoned {
            self.release_room(names.charged);
        }
    }

    /// Drop the cached stat record for `node`, if present.
    fn invalidate_stat(&mut self, node: u64) {
        if self.remove_entry(&KeyRef::Stat(node)).is_some() {
            self.accounting.record_invalidation();
        }
    }

    /// Drop the cached security record for `node`, if present.
    fn invalidate_sec(&mut self, node: u64) {
        if self.remove_entry(&KeyRef::Sec(node)).is_some() {
            self.accounting.record_invalidation();
        }
    }

    /// Drop every cached data chunk of `node`.
    fn invalidate_data(&mut self, node: u64) {
        loop {
            let Some(key) = self
                .data
                .range((node, 0)..=(node, u64::MAX))
                .next()
                .map(|((file, base), _)| KeyRef::Data(*file, *base))
            else {
                return;
            };
            if self.remove_entry(&key).is_some() {
                self.accounting.record_invalidation();
            }
        }
    }

    /// Drop every cached directory entry of `dir` — a mutation makes
    /// every retained cursor's remainder unspecified, and each entry
    /// embeds a child's metadata that may just have changed.
    fn invalidate_dirents(&mut self, dir: u64) {
        loop {
            let Some(key) = self
                .dirent
                .range((dir, 0)..=(dir, u64::MAX))
                .next()
                .map(|((d, cursor), _)| KeyRef::Dirent(*d, *cursor))
            else {
                return;
            };
            if self.remove_entry(&key).is_some() {
                self.accounting.record_invalidation();
            }
        }
    }

    /// Drop every cached listing entry that embeds `node`'s metadata, in
    /// whichever directories name it.
    fn invalidate_dirents_embedding(&mut self, node: u64) {
        while let Some(key) = self
            .embedded
            .range((node, 0, 0)..=(node, u64::MAX, u64::MAX))
            .next()
            .copied()
        {
            self.embedded.remove(&key);
            let (_, dir, cursor) = key;
            if self.remove_entry(&KeyRef::Dirent(dir, cursor)).is_some() {
                self.accounting.record_invalidation();
            }
        }
    }

    /// Drop everything cached about `node`: stat, security, and data.
    fn invalidate_node(&mut self, node: u64) {
        self.invalidate_stat(node);
        self.invalidate_sec(node);
        self.invalidate_data(node);
    }

    /// Drop everything kept under `node`, the listings carrying it included.
    fn invalidate_everything_of(&mut self, node: u64) {
        self.invalidate_dirents_embedding(node);
        self.invalidate_node(node);
    }

    /// Copy `in_off` onward out of the resident chunk at `base`,
    /// refreshing its recency.
    ///
    /// `None` when the chunk is not held — the caller then fetches it.
    /// `Some(bytes copied)` on a hit, short of `out` exactly when the
    /// chunk ends there (end-of-file, or the chunk's own tail).
    fn chunk_hit(&mut self, raw: u64, base: u64, in_off: usize, out: &mut [u8]) -> Option<usize> {
        let (copied, old_tick) = {
            let entry = self.data.get(&(raw, base))?;
            // A short chunk (end-of-file inside it) can end before
            // `in_off`; clamping the start keeps the empty copy in range.
            let from = in_off.min(entry.bytes.len());
            let copied = out.len().min(entry.bytes.len() - from);
            out[..copied].copy_from_slice(&entry.bytes[from..from + copied]);
            (copied, entry.tick)
        };
        let tick = self.touch(ReclaimClass::CleanFileData, old_tick);
        if let Some(entry) = self.data.get_mut(&(raw, base)) {
            entry.tick = tick;
        }
        self.accounting.record_hit(ReclaimClass::CleanFileData);
        Some(copied)
    }

    /// How many consecutive chunks from `base` this read still needs and
    /// the cache does not hold.
    ///
    /// The span is rounded up to whole chunks, so a chunk the read wants
    /// only part of is still fetched — and cached — in full.
    fn missing_run(&self, raw: u64, base: u64, in_off: usize, remaining: usize) -> usize {
        let wanted = in_off.saturating_add(remaining).div_ceil(CHUNK).max(1);
        let mut run = 1usize;
        let mut next = base;
        while run < wanted {
            let Some(after) = next.checked_add(CHUNK as u64) else {
                break;
            };
            next = after;
            if self.data.contains_key(&(raw, next)) {
                break;
            }
            run += 1;
        }
        run
    }

    /// Admit every whole chunk a fetch at `base` filled, from the run's
    /// `filled` bytes.
    fn admit_run(&mut self, raw: u64, base: u64, filled: &[u8]) {
        for (index, bytes) in filled.chunks(CHUNK).enumerate() {
            let Some(chunk_base) = base.checked_add((index * CHUNK) as u64) else {
                return;
            };
            let Some(copy) = Self::try_copy(bytes) else {
                self.accounting.record_refusal(ReclaimClass::CleanFileData);
                return;
            };
            let room = |cache: &mut Self| cache.data.try_reserve(1).ok().map(|()| ((), 0));
            let cost = (copy.len(), ENTRY_OVERHEAD);
            if let Some((tick, ())) = self.admit(KeyRef::Data(raw, chunk_base), cost, room) {
                let entry = DataEntry { bytes: copy, tick };
                if self.data.try_insert((raw, chunk_base), entry).is_err() {
                    self.poison("index_divergence");
                }
            }
        }
    }
}

impl Reclaim for VolumeCache {
    fn books(&self) -> &CacheAccounting {
        &self.accounting
    }

    fn shrink_to(&mut self, class: ReclaimClass, target: usize) {
        while self.accounting.class_bytes(class) > target && self.evict_oldest(class) {}
    }

    fn release_slack(&mut self) {
        if self.slack {
            self.release_index_room();
        }
    }
}

impl<F: FilesystemRead> CachedFs<F> {
    /// Whether the inner format's ids follow its files' contents, so nothing
    /// may be kept by name.
    fn ids_follow_contents(&self) -> bool {
        self.inner.node_identity() == NodeIdentity::ContentDerived
    }

    /// Apply the pressure band's targets, as every operation does first.
    fn enforce_pressure(&self) {
        self.kept.lock().enforce_pressure();
    }

    /// Resolve the node `dir/name` currently names, for invalidation,
    /// preferring the cache over a driver read.
    ///
    /// `Ok(None)` when no such child exists; `Err(())` when the driver
    /// failed unexpectedly — the caller must then purge the whole cache
    /// rather than leave a possibly-affected entry standing.
    fn resolve_for_invalidation(&mut self, dir: NodeId, name: &[u8]) -> Result<Option<u64>, ()> {
        let kept = self.kept.lock().named(dir.raw(), name);
        if kept.is_some() {
            return Ok(kept);
        }
        match self.inner.lookup(dir, name) {
            Ok(node) => Ok(Some(node.raw())),
            Err(DriverError::NotFound) => Ok(None),
            Err(_) => Err(()),
        }
    }

    /// `dir/name` through the lookup cache: a hit refreshes the entry's
    /// recency, a miss asks the driver and keeps its answer.
    fn cached_lookup(&mut self, dir: NodeId, name: &[u8]) -> Result<NodeId, DriverError> {
        let hit = self.kept.lock().settled().lookup_hit(dir.raw(), name);
        if let Some(node) = hit {
            return Ok(NodeId::from_raw(node));
        }
        let node = self.inner.lookup(dir, name)?;
        self.kept.lock().keep_lookup(dir.raw(), name, node.raw());
        Ok(node)
    }

    /// Drop what a byte write of `file` staled.
    fn invalidate_written(&self, file: NodeId) {
        let ids_follow_contents = self.ids_follow_contents();
        self.kept
            .lock()
            .invalidate_written(file.raw(), ids_follow_contents);
    }
}

/// One read's staging for its coalesced chunk fetches.
///
/// A miss fetches the whole run of chunks the read needs in **one**
/// driver call, so the run's bytes need somewhere to land before they
/// are copied out to the caller and into the cache. Reserved fallibly at
/// the first miss and grown at most to the widest run that one read
/// needs — itself bounded by the request the syscall layer already
/// bounds ([`tairix_abi::FS_IO_MAX`]) — so a read never stages more than
/// the caller asked for, rounded out to whole chunks. A refused
/// reservation leaves the stage empty and the read serves uncached
/// rather than failing. The staged bytes are decrypted file content, so
/// they erase themselves on every path out of the read, and a wider window
/// is a fresh block, the one it outgrew erased rather than moved.
struct ReadStage {
    bytes: WipedBuf,
}

impl ReadStage {
    /// An empty stage, which allocates nothing.
    const fn new() -> Self {
        Self {
            bytes: WipedBuf::new(Vec::new()),
        }
    }

    /// A window of exactly `span` bytes, or `None` when the reservation
    /// was refused.
    fn window(&mut self, span: usize) -> Option<&mut [u8]> {
        if self.bytes.len() < span {
            let mut wider = WipedBuf::with_capacity(span).ok()?;
            wider.extend_zeroed(span)?;
            self.bytes = wider;
        }
        self.bytes.get_mut(..span)
    }
}

impl<F: FilesystemRead> FilesystemRead for CachedFs<F> {
    /// Passed straight through: a link's target is read once per resolution
    /// hop and is at most one block, so caching it would spend the metadata
    /// budget that stat/lookup/dirent entries earn back.
    fn read_link(&mut self, node: NodeId, out: &mut [u8]) -> Result<usize, DriverError> {
        self.enforce_pressure();
        self.inner.read_link(node, out)
    }

    /// Passed straight through: a write-through cache's inner driver always
    /// holds the file's current placement.
    fn seek_region(
        &mut self,
        file: NodeId,
        offset: u64,
        region: SeekRegion,
    ) -> Result<Option<u64>, DriverError> {
        self.enforce_pressure();
        self.inner.seek_region(file, offset, region)
    }

    fn root(&self) -> NodeId {
        self.inner.root()
    }

    fn name_matching(&self) -> NameMatching {
        self.inner.name_matching()
    }

    fn node_identity(&self) -> NodeIdentity {
        self.inner.node_identity()
    }

    /// Passed straight through: kept nowhere, so no move of a directory can
    /// leave a stale parent behind.
    fn parent(&mut self, dir: NodeId) -> Result<NodeId, DriverError> {
        self.enforce_pressure();
        self.inner.parent(dir)
    }

    fn node_info(&mut self, node: NodeId) -> Result<NodeInfo, DriverError> {
        let hit = self.kept.lock().settled().stat_hit(node.raw());
        if let Some(info) = hit {
            return Ok(info);
        }
        let info = self.inner.node_info(node)?;
        self.kept.lock().keep_stat(node.raw(), info);
        Ok(info)
    }

    fn lookup(&mut self, dir: NodeId, name: &[u8]) -> Result<NodeId, DriverError> {
        let node = if self.ids_follow_contents() {
            self.enforce_pressure();
            self.inner.lookup(dir, name)?
        } else {
            self.cached_lookup(dir, name)?
        };
        if let Some(changes) = self.changes.as_mut() {
            changes.resolved(node, dir, name);
        }
        Ok(node)
    }

    fn read_at(&mut self, file: NodeId, offset: u64, buf: &mut [u8]) -> Result<usize, DriverError> {
        let mut kept = self.kept.lock();
        kept.enforce_pressure();
        if buf.is_empty() || kept.poisoned {
            drop(kept);
            return self.inner.read_at(file, offset, buf);
        }
        let raw = file.raw();
        let chunk_len = CHUNK as u64;
        let mut stage = ReadStage::new();
        let mut total = 0usize;
        while total < buf.len() {
            let Some(pos) = offset.checked_add(total as u64) else {
                break;
            };
            let base = pos - (pos % chunk_len);
            let in_off = VolumeCache::offset_in_chunk(pos, base);
            let want = (buf.len() - total).min(CHUNK - in_off);
            if let Some(copied) = kept.chunk_hit(raw, base, in_off, &mut buf[total..total + want]) {
                total += copied;
                if copied < want {
                    break;
                }
                continue;
            }
            self.accounting.record_miss(ReclaimClass::CleanFileData);
            let remaining = buf.len() - total;
            let run = kept.missing_run(raw, base, in_off, remaining);
            drop(kept);
            // Whole chunks the caller's own buffer can hold land there
            // directly and are admitted from it: staging them would cost a
            // zero-fill, a second copy and a wipe for nothing.
            let direct = if in_off == 0 {
                run.min(remaining / CHUNK)
            } else {
                0
            };
            if direct > 0 {
                let span = direct * CHUNK;
                let landed = &mut buf[total..total + span];
                let read = self.inner.read_at(file, base, landed)?.min(span);
                kept = self.kept.lock();
                kept.admit_run(raw, base, &landed[..read]);
                total += read;
                if read < span {
                    break;
                }
                continue;
            }
            let span = run * CHUNK;
            let Some(window) = stage.window(span) else {
                // No staging: serve the caller's own slice straight from
                // the driver, uncached, rather than failing the read.
                self.accounting.record_refusal(ReclaimClass::CleanFileData);
                let served = self
                    .inner
                    .read_at(file, pos, &mut buf[total..total + want])?;
                kept = self.kept.lock();
                total += served;
                if served < want {
                    break;
                }
                continue;
            };
            // Clamped to the window: a driver that over-reports must not
            // widen a slice or let a stale byte reach the caller.
            let read = self.inner.read_at(file, base, window)?.min(span);
            let copied = (buf.len() - total).min(read.saturating_sub(in_off));
            buf[total..total + copied].copy_from_slice(&stage.bytes[in_off..in_off + copied]);
            kept = self.kept.lock();
            kept.admit_run(raw, base, &stage.bytes[..read]);
            total += copied;
            // A run the driver could not fill completely is end-of-file.
            if read < span {
                break;
            }
        }
        Ok(total)
    }

    fn read_dir(
        &mut self,
        dir: NodeId,
        cursor: u64,
        after: &[u8],
        visit: &mut dyn FnMut(&DirEntry, &[u8]) -> DirVisit,
    ) -> Result<(), DriverError> {
        self.enforce_pressure();
        if self.ids_follow_contents() {
            return self.inner.read_dir(dir, cursor, after, visit);
        }
        let dir_raw = dir.raw();
        // The run of entries already cached from `cursor` on is served from
        // memory; the driver is asked only from the first entry not held.
        let mut at = cursor;
        let mut resume = Wiped::<MAX_COMPONENT_LEN>::new();
        let mut resume_len = after.len();
        resume
            .get_mut(..after.len())
            .ok_or(DriverError::LengthOutOfRange)?
            .copy_from_slice(after);
        let mut name = Wiped::<MAX_COMPONENT_LEN>::new();
        loop {
            let hit = self.kept.lock().dirent_hit(dir_raw, at, &mut name);
            let Some((entry, len)) = hit else {
                break;
            };
            let flow = visit(&entry, &name[..len]);
            if flow == DirVisit::Take {
                resume_len = len;
                resume[..len].copy_from_slice(&name[..len]);
            }
            if flow == DirVisit::Stop {
                return Ok(());
            }
            at = entry.next_cursor;
        }
        self.accounting.record_miss(ReclaimClass::FsMetadata);
        // Each entry the driver reads is kept once it returns, keyed by the
        // cursor it was read at; one still cached past a hole a change left is
        // kept already, and charging it again would count it twice.
        let mut read: Vec<(u64, DirEntry, WipedBuf)> = Vec::new();
        let mut key = at;
        let kept = &self.kept;
        let result = self
            .inner
            .read_dir(dir, at, &resume[..resume_len], &mut |entry, name| {
                let held = kept.lock().dirent.contains_key(&(dir_raw, key));
                if !held && read.try_reserve(1).is_ok() {
                    if let Some(copy) = VolumeCache::try_copy(name) {
                        read.push((key, *entry, copy));
                    }
                }
                let flow = visit(entry, name);
                key = entry.next_cursor;
                flow
            });
        for (cursor, entry, name) in read {
            kept.lock().admit_dirent(dir_raw, cursor, entry, name);
        }
        result
    }

    /// Journaled nowhere, as a hold changes no name; the change log keeps
    /// the place the walk that pinned the node resolved.
    fn pin(&mut self, node: NodeId) -> Result<NodeId, DriverError> {
        self.enforce_pressure();
        let result = self.inner.pin(node);
        if self.ids_follow_contents() {
            let mut kept = self.kept.lock();
            kept.invalidate_everything_of(node.raw());
            if let Ok(pinned) = result {
                kept.invalidate_everything_of(pinned.raw());
            }
        }
        if let (Some(changes), Ok(pinned)) = (self.changes.as_mut(), result.as_ref()) {
            changes.pinned(node, *pinned);
        }
        result
    }

    /// Invalidates on failure too: a refused free may still have freed, and
    /// the hold is released either way.
    fn unpin(&mut self, pinned: NodeId) -> Result<Unpinned, DriverError> {
        self.enforce_pressure();
        let result = self.inner.unpin(pinned);
        let stands = matches!(result, Ok(Unpinned::Held | Unpinned::Released));
        if !stands || self.ids_follow_contents() {
            self.kept.lock().invalidate_everything_of(pinned.raw());
        }
        if !matches!(result, Ok(Unpinned::Held)) {
            if let Some(changes) = self.changes.as_mut() {
                changes.unpinned(pinned);
            }
        }
        result
    }

    fn release_pins(&mut self) -> Result<(), DriverError> {
        let result = self.inner.release_pins();
        self.kept.lock().purge();
        if let Some(changes) = self.changes.as_mut() {
            changes.released_all();
        }
        result
    }
}

impl<F: FilesystemRead + FilesystemWrite> FilesystemWrite for CachedFs<F> {
    /// A new name in `dir`, so the directory's whole lookup set, its entry
    /// list, and its own stat go — exactly as [`create`](Self::create)
    /// invalidates them, and for the same reason.
    fn create_link(
        &mut self,
        dir: NodeId,
        name: &[u8],
        target: &[u8],
        record: &NodeSecurity,
    ) -> Result<NodeId, DriverError> {
        self.enforce_pressure();
        let result = self.inner.create_link(dir, name, target, record);
        self.kept.lock().invalidate_directory(dir.raw());
        if let (Some(changes), Ok(node)) = (self.changes.as_mut(), result.as_ref()) {
            changes.added(dir, name, Some(*node));
        }
        result
    }

    /// A second name for `node`: the new name's directory changes as it does
    /// for any create, **and** the node's own stat changes because its link
    /// count rose — so both are invalidated or a later stat would report the
    /// old count.
    fn link(&mut self, dir: NodeId, name: &[u8], node: NodeId) -> Result<(), DriverError> {
        self.enforce_pressure();
        let result = self.inner.link(dir, name, node);
        {
            let mut kept = self.kept.lock();
            kept.invalidate_directory(dir.raw());
            kept.invalidate_stat(node.raw());
            kept.invalidate_dirents_embedding(node.raw());
        }
        if let (Some(changes), Ok(())) = (self.changes.as_mut(), result.as_ref()) {
            changes.linked(dir, name, node);
        }
        result
    }

    fn create(
        &mut self,
        dir: NodeId,
        name: &[u8],
        kind: NodeKind,
        record: &NodeSecurity,
    ) -> Result<NodeId, DriverError> {
        self.enforce_pressure();
        let result = self.inner.create(dir, name, kind, record);
        // Invalidate whether or not the driver succeeded: a partially
        // applied refusal on a foreign driver must not leave stale
        // entries standing (ARXFS rolls back, but the cache does not
        // assume it). Name bindings changed, so the directory's whole
        // lookup set goes (driver name matching may fold case).
        self.kept.lock().invalidate_directory(dir.raw());
        if let (Some(changes), Ok(node)) = (self.changes.as_mut(), result.as_ref()) {
            changes.added(dir, name, Some(*node));
        }
        result
    }

    /// Invalidates on failure too: a refused write may have applied part of
    /// itself.
    fn write_at(&mut self, file: NodeId, offset: u64, data: &[u8]) -> Result<usize, DriverError> {
        self.enforce_pressure();
        let result = self.inner.write_at(file, offset, data);
        self.invalidate_written(file);
        if let (Some(changes), Ok(_)) = (self.changes.as_mut(), result.as_ref()) {
            changes.changed(file);
        }
        result
    }

    fn truncate(&mut self, file: NodeId, size: u64) -> Result<(), DriverError> {
        self.enforce_pressure();
        let result = self.inner.truncate(file, size);
        self.invalidate_written(file);
        if let (Some(changes), Ok(())) = (self.changes.as_mut(), result.as_ref()) {
            changes.changed(file);
        }
        result
    }

    /// New times move the node's stat and every listing entry embedding it,
    /// dropped on success and failure alike as a security change's are.
    fn set_times(&mut self, node: NodeId, change: TimesChange) -> Result<TimesKept, DriverError> {
        self.enforce_pressure();
        let result = self.inner.set_times(node, change);
        self.invalidate_record(node);
        if let (Some(changes), Ok(_)) = (self.changes.as_mut(), result.as_ref()) {
            changes.changed(node);
        }
        result
    }

    /// A punch rewrites the file's bytes and its allocation as a write does,
    /// so it invalidates and is journaled exactly as one.
    fn punch(&mut self, file: NodeId, offset: u64, len: u64) -> Result<(), DriverError> {
        self.enforce_pressure();
        let result = self.inner.punch(file, offset, len);
        self.invalidate_written(file);
        if let (Some(changes), Ok(())) = (self.changes.as_mut(), result.as_ref()) {
            changes.changed(file);
        }
        result
    }

    fn remove(&mut self, dir: NodeId, name: &[u8]) -> Result<(), DriverError> {
        self.enforce_pressure();
        let target = self.resolve_for_invalidation(dir, name);
        let result = self.inner.remove(dir, name);
        {
            let mut kept = self.kept.lock();
            match target {
                Ok(Some(node)) => {
                    kept.invalidate_directory(dir.raw());
                    kept.invalidate_everything_of(node);
                }
                Ok(None) => {
                    kept.invalidate_lookups(dir.raw());
                    kept.invalidate_dirents(dir.raw());
                }
                Err(()) => kept.purge(),
            }
        }
        if let (Some(changes), Ok(())) = (self.changes.as_mut(), result.as_ref()) {
            changes.removed(dir, name, target.ok().flatten().map(NodeId::from_raw));
        }
        result
    }

    fn rename(
        &mut self,
        src_dir: NodeId,
        src_name: &[u8],
        dst_dir: NodeId,
        dst_name: &[u8],
    ) -> Result<(), DriverError> {
        self.enforce_pressure();
        // A move onto the source's own entry — its own name, or a re-spelling
        // of it on a folding volume — overwrites nothing.
        let onto_itself =
            src_dir == dst_dir && self.inner.name_matching().matches(src_name, dst_name);
        let overwritten = if onto_itself {
            Ok(None)
        } else {
            self.resolve_for_invalidation(dst_dir, dst_name)
        };
        // A move may give the node another id and free this one for a later
        // node (FAT names a file by where its entry lies), so what is kept
        // under it goes too.
        let moved = self.resolve_for_invalidation(src_dir, src_name);
        let result = self.inner.rename(src_dir, src_name, dst_dir, dst_name);
        if let (Some(changes), Ok(())) = (self.changes.as_mut(), result.as_ref()) {
            changes.renamed(
                (src_dir, src_name),
                (dst_dir, dst_name),
                moved.ok().flatten().map(NodeId::from_raw),
                overwritten.ok().flatten().map(NodeId::from_raw),
            );
        }
        let mut kept = self.kept.lock();
        let (Ok(moved), Ok(overwritten)) = (moved, overwritten) else {
            kept.purge();
            return result;
        };
        for node in [moved, overwritten].into_iter().flatten() {
            kept.invalidate_everything_of(node);
        }
        kept.invalidate_directory(src_dir.raw());
        kept.invalidate_directory(dst_dir.raw());
        result
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        // Write-through: the cache holds no dirty state to flush.
        self.inner.flush()
    }

    fn set_volume_host(&mut self, volume: DriverHandle, host: &'static dyn VolumeHost) {
        // The cache defers nothing of its own; the timer belongs to the
        // driver that actually holds an open transaction.
        self.inner.set_volume_host(volume, host);
    }

    fn set_allocation_class(&mut self, class: AllocationClass) {
        self.inner.set_allocation_class(class);
    }
}

impl<F: FilesystemRead + FilesystemSecurity> FilesystemSecurity for CachedFs<F> {
    fn security(&mut self, node: NodeId) -> Result<NodeSecurity, DriverError> {
        let hit = self.kept.lock().settled().sec_hit(node.raw());
        if let Some(sec) = hit {
            return Ok(sec);
        }
        let sec = self.inner.security(node)?;
        self.kept.lock().keep_sec(node.raw(), sec);
        Ok(sec)
    }

    fn set_security(&mut self, node: NodeId, security: NodeSecurity) -> Result<(), DriverError> {
        self.enforce_pressure();
        let result = self.inner.set_security(node, security);
        // Invalidate on success and failure alike; the next `security`
        // re-reads the stored record, and the change time every record of the
        // node carries moved with it.
        self.kept.lock().invalidate_sec(node.raw());
        self.invalidate_record(node);
        if let (Some(changes), Ok(())) = (self.changes.as_mut(), result.as_ref()) {
            changes.security_changed(node);
        }
        result
    }

    /// Asked only where the record itself was not cached — a mapping layer
    /// beneath the cache consults it to build the record the cache keeps.
    fn records_ownership(&mut self, node: NodeId) -> Result<bool, DriverError> {
        self.inner.records_ownership(node)
    }
}

impl<F: FilesystemStats> FilesystemStats for CachedFs<F> {
    fn stats(&mut self) -> Result<VolumeStats, DriverError> {
        // Volume accounting is live driver state, never cached.
        self.inner.stats()
    }
}

impl<F: FilesystemRead + FilesystemLabel> FilesystemLabel for CachedFs<F> {
    fn label(&mut self) -> Result<VolumeTitle, DriverError> {
        self.inner.label()
    }

    fn set_label(&mut self, title: &VolumeTitle) -> Result<(), DriverError> {
        let result = self.inner.set_label(title);
        // A format may keep its title in the root's own record, as AmigaDOS
        // keeps it in the root block.
        let root = self.inner.root().raw();
        self.kept.lock().invalidate_stat(root);
        result
    }
}

/// Attribute values are never cached (they are rare, opaque reads), but the
/// calls still route *through* the cache wrapper rather than around it: a
/// mutation may grow or shrink the inode's attribute storage, so the node's
/// cached [`NodeInfo`] is invalidated exactly as a data write's is — a
/// bypass would leave a stale `allocated` behind.
impl<F> FilesystemAttrs for CachedFs<F>
where
    F: FilesystemRead + FilesystemSecurity + FilesystemAttrsProvider,
{
    fn get_attr(
        &mut self,
        node: NodeId,
        key: &[u8],
        value_out: &mut [u8],
    ) -> Result<Option<usize>, DriverError> {
        // Reachable only through `attrs_fs`, which answers `None` when the
        // inner driver stores no attributes; the guard here keeps the
        // failure closed for a caller that ignores the facet.
        let Some(inner) = self.inner.attrs_fs() else {
            return Err(DriverError::Unsupported);
        };
        inner.get_attr(node, key, value_out)
    }

    fn set_attr(&mut self, node: NodeId, key: &[u8], value: &[u8]) -> Result<(), DriverError> {
        let result = match self.inner.attrs_fs() {
            Some(inner) => inner.set_attr(node, key, value),
            None => return Err(DriverError::Unsupported),
        };
        // Invalidate on success and failure alike; the next `node_info`
        // re-reads the stored record (attribute blocks count against the
        // inode's allocation), and so does every listing entry naming it.
        self.invalidate_record(node);
        if let (Some(changes), Ok(())) = (self.changes.as_mut(), result.as_ref()) {
            changes.changed(node);
        }
        result
    }

    fn list_attr(
        &mut self,
        node: NodeId,
        index: u64,
        key_out: &mut [u8],
    ) -> Result<Option<usize>, DriverError> {
        let Some(inner) = self.inner.attrs_fs() else {
            return Err(DriverError::Unsupported);
        };
        inner.list_attr(node, index, key_out)
    }

    fn remove_attr(&mut self, node: NodeId, key: &[u8]) -> Result<(), DriverError> {
        let result = match self.inner.attrs_fs() {
            Some(inner) => inner.remove_attr(node, key),
            None => return Err(DriverError::Unsupported),
        };
        self.invalidate_record(node);
        if let (Some(changes), Ok(())) = (self.changes.as_mut(), result.as_ref()) {
            changes.changed(node);
        }
        result
    }
}

impl<F> FilesystemAttrsProvider for CachedFs<F>
where
    F: FilesystemRead + FilesystemSecurity + FilesystemWrite + FilesystemAttrsProvider,
{
    fn attrs_fs(&mut self) -> Option<&mut dyn FilesystemAttrsFs> {
        // Support is the wrapped driver's fact; the cache adds none. When
        // the inner driver provides attributes the returned view is the
        // cache itself, so resolution reads stay cached and mutations
        // invalidate what they touch.
        if self.inner.attrs_fs().is_some() {
            Some(self)
        } else {
            None
        }
    }
}

#[cfg(test)]
#[path = "fscache_tests.rs"]
mod tests;
