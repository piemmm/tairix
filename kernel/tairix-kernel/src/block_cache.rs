//! The whole-disk block-level LRU cache (`plans/SMARTRAM.md` SMART11).
//!
//! [`BlockCache`] wraps a disk *below* the block-sharing layer
//! (`crate::shared_block::SharedBlock`) — the brought-up boot disk and
//! every attached removable device — so every window onto it (on the boot
//! disk the read-only `/System` driver-store window, the root-unlock
//! window and the writable-root window; on a removable one each volume's)
//! reads through one coherent cache of recently used device blocks.
//! `kernel/core::fs::CachedFs` retains *served plaintext* per volume
//! and the SMART3 `TransformClusterCache` retains *decompressed
//! cluster plaintext*; this cache retains the raw device blocks
//! underneath both, so their misses — and every uncached consumer of
//! the disk (partition-table walks, driver-store scans, `ARXFS`
//! metadata block reads) — avoid a device round-trip that otherwise
//! parks the calling task across a completion interrupt. Beneath a
//! filesystem that stores its data as is (FAT32, ext4) a block served
//! from above is held here too, under a separate budget
//! (`plans/OPEN-DEFECTS.md` D1082).
//!
//! # Kept in pages
//!
//! What is kept lies in pages of the disk, each a page of memory and one entry
//! of the index, with which of its blocks have been read. So what is let go is
//! memory the machine has again, where a small block would lie among others'
//! and be had back only with all of them, and a 4 KiB request on a disk of
//! 512-byte blocks is one look-up and not eight. A page costs the budget whole
//! however few of its blocks it holds.
//!
//! # Classification, budget, pressure
//!
//! At construction the cache declares its [`CacheCandidate`] — class
//! [`ReclaimClass::CleanFileData`] (clean, rebuildable bytes
//! re-readable from the device by one bounded read), owned by the
//! kernel block-device subsystem, cheap to rebuild, treated as user
//! data (the disk carries the user volume), precisely
//! invalidated by the device's single serialised writer, droppable on
//! demand — and classifies it through the `kernel/mem::reclaim`
//! admission gate. A refusal poisons the cache from birth: every
//! operation passes straight through to the device (fail closed,
//! never an unclassified cache).
//!
//! The cache is bounded by a [`CacheBudget`] and accounted in a
//! [`CacheAccounting`] ledger. Every operation first applies the
//! current pressure band's forced-shrink target for the clean-file
//! class ([`shrink_target`]): shrunk to the low watermark at mild
//! pressure and drained to zero from moderate on, before anonymous
//! pages are handed to `ramzip` (`plans/SWAPSWAPSWAP.md` section 6).
//! Growth is admitted only at normal pressure and never into the
//! reserve ([`tairix_reclaim::PressureGauge::growth_permitted`]). Inserts
//! over the hard limit first evict least-recently-used pages down to the
//! low watermark (hysteresis). A page the heap cannot index is not
//! retained, the read served all the same: its memory and its room in both
//! indexes are had before anything is evicted for it. Room a shrink or an
//! invalidation frees goes back to the heap at the first operation above
//! normal pressure.
//!
//! # Coherence and secret hygiene
//!
//! What is kept lies in a cell of its own, let go before the device is asked
//! for anything, so its memory can be taken back while an operation waits on
//! a slow or failing disk (`tairix_kernel_core::reclaim`).
//!
//! The cache sits on the device side of the `SharedBlock` sleep lock,
//! so it observes **every** operation any window issues, serialised:
//! a write updates the cached copies of the written blocks in place, a
//! discard invalidates its range, and a failed write invalidates the
//! range (the device state is unknown — fail closed). Reads and
//! writes issued under [`BufferClass::Sensitive`] carry material the
//! caller will scrub (key slots, credentials): they bypass the cache
//! entirely *and* erase any cached copy of their range, so no
//! credential-bearing block is ever retained. Every cached page erases
//! itself as its entry is released, on whichever path releases it, because
//! the disk carries the user volume, whose cached blocks are user data even
//! when they are ciphertext.
//!
//! # Bypasses
//!
//! Request *size* is not an admission rule: a filesystem that
//! coalesces its reads into whole contiguous runs is exactly the
//! caller whose repeats must be served from RAM, so a wide read is
//! retained like any other. Only a request the cache could not hold
//! without evicting itself — one wider than the budget's low watermark —
//! streams through uncached, a bound that scales with the machine rather than
//! a hand-picked length.
//! Unaligned or zero-length requests are the device's own error
//! surface and are forwarded untouched.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::blkio::{BlkDeviceName, BlkMedium};
use tairix_abi::driver::block::{
    Block, BlockGeometry, DeviceHealth, DiscLayout, DiscardCapability, MAX_BLOCK_LEN,
    MAX_BLOCK_SIZE, MIN_BLOCK_SIZE,
};
use tairix_abi::driver::BufferClass;
use tairix_abi::sysinfo::MountAvailability;
use tairix_abi::{DriverError, PAGE_SHIFT, PAGE_SIZE};
use tairix_collections::OrderedMap;
use tairix_inline::ArrayVec;
use tairix_kernel_core::memstats::{cache_budget, MemStats};
use tairix_kernel_core::reclaim::{CacheCell, Reclaim};
use tairix_kernel_core::{CacheClass, CacheControl, SleepLock, CACHE_CONTROL};
use tairix_log::Sink;
use tairix_reclaim::{
    log_cache_poisoned, log_cache_refused, shrink_target, CacheAccounting, CacheBudget,
    CacheCandidate, CacheLedger, CachePolicy, GrowthAllowance, InvalidationSource, MemoryPressure,
    PressureBand, RebuildCost, ReclaimClass, ReclaimOwner, ReclaimRule, Sensitivity,
    MAP_ENTRY_OVERHEAD,
};
use tairix_util::secret::{wipe, WipedBuf};

/// The fixed `cache` label this cache's audit records carry.
const CACHE_LABEL: &str = "block";

/// The stable subsystem identifier a disk cache's memory is charged to:
/// the whole-disk layer below every volume on it, so no single volume
/// identity fits.
pub const BOOT_DISK_OWNER: &str = "boot_block_device";
/// The same for the disk of an attached removable device.
pub const REMOVABLE_DISK_OWNER: &str = "removable_block_device";

/// The widest request more is read with than it asked for: a wider one is worth its
/// command alone, and past it lie blocks nobody has asked for.
const READAHEAD_TRIGGER_BYTES: u64 = 32 * 1024;

/// What a stream is first read ahead by, once it has been read on from. Each miss
/// that reads on from it again doubles that, up to [`READAHEAD_MAX_BYTES`].
const READAHEAD_INIT_BYTES: u64 = 32 * 1024;

/// The widest readahead window: past it a command's fixed latency — a few
/// hundred microseconds on an SD card — is already a few percent of its time
/// on a 50 MB/s bus, so a wider guess saves little while risking blocks the
/// caller never asked for. The windows are bytes, not blocks, so a
/// 512-byte-sector device is not given an eighth of a 4 KiB-sector device's
/// transfer. Bounds only what the cache *guesses*; what it retains is bounded
/// by the budget and its LRU.
const READAHEAD_MAX_BYTES: u64 = 256 * 1024;

/// The stretch of the disk, a power of two of bytes, that a miss of a page or less is
/// read with when it lies near one of the latest asks. A filesystem's own maps lie
/// together and are read a node at a time in no order to follow, the newest often
/// below the last, so each would cost a command of its own.
const STRETCH_SHIFT: u32 = 16;

/// How far from an ask is near it, on either side.
const NEAR_BYTES: u64 = 128 * 1024;

/// The latest asks a miss may lie near. Reads scattered over a large file would lie
/// near one of enough of them, and none of what was read about them would be used.
const NEAR_ASKS: usize = 32;

/// The fewest streams a disk is followed through, however little its cache holds: a
/// filesystem reads several blocks of its own maps between two of a file.
const STREAMS_LEAST: usize = 8;

/// The most: looking through them is then about a microsecond, beside a read of the
/// disk that a miss is about to wait for.
const STREAMS_MOST: usize = 1024;

/// One run of reads through the disk.
#[derive(Clone, Copy)]
struct Stream {
    /// The first block of what the disk was last asked for.
    start: u64,
    /// The block past the last of it.
    tail: u64,
    /// The blocks it was last read ahead by, nought until it is read on from.
    window: u64,
}

/// The runs of reads the disk is serving, each told by where it had got to, so one is
/// read ahead of whatever is read between two of its reads: the maps that say where a
/// file's next blocks lie, and other files.
struct Streams {
    /// The one read longest ago first.
    followed: Vec<Stream>,
    most: usize,
}

impl Streams {
    /// Room to follow as many as `budget` holds a widest window of, or none where the
    /// heap has no room for them: a stream not followed is only read as it asks.
    fn new(budget: CacheBudget) -> Self {
        let windows = budget.low() as u64 / READAHEAD_MAX_BYTES;
        let most = usize::try_from(windows)
            .unwrap_or(usize::MAX)
            .clamp(STREAMS_LEAST, STREAMS_MOST);
        let mut followed = Vec::new();
        let most = followed.try_reserve_exact(most).map_or(0, |()| most);
        Self { followed, most }
    }

    /// The stream that a miss of `span` reads on from, no longer followed: the one
    /// whose end the miss starts at, or starts short of and reads past.
    fn take(&mut self, span: &Range<u64>) -> Option<Stream> {
        let at = self
            .followed
            .iter()
            .rposition(|stream| span.contains(&stream.tail))?;
        Some(self.followed.remove(at))
    }

    /// Whether `span` lies within `reach` blocks of one of the latest asks. The one it
    /// lies near is no longer followed, `span` to be followed in its place, unless it is
    /// a stream being read ahead of.
    fn near(&mut self, span: &Range<u64>, reach: u64) -> bool {
        let earlier = self.followed.len().saturating_sub(NEAR_ASKS);
        let near = |ask: &Stream| {
            ask.start < span.end.saturating_add(reach)
                && span.start < ask.tail.saturating_add(reach)
        };
        let Some(at) = self.followed.iter().skip(earlier).rposition(near) else {
            return false;
        };
        let at = earlier + at;
        if self.followed.get(at).is_some_and(|ask| ask.window == 0) {
            self.followed.remove(at);
        }
        true
    }

    /// Follow `stream` from here, in place of the one read longest ago when there is no
    /// room for both.
    fn follow(&mut self, stream: Stream) {
        if self.most == 0 {
            return;
        }
        if self.followed.len() == self.most {
            self.followed.remove(0);
        }
        self.followed.push(stream);
    }
}

/// The failed reads remembered, the oldest let go for the next.
const SUSPECTS: usize = 16;

/// The runs of sensitive blocks told apart from one another ([`SensitiveSpans`]).
const SENSITIVE_SPANS: usize = 16;

/// Where the disk has been read or written as sensitive. Nothing there is read but
/// what is asked for, so no block a secret lies in is kept for having lain beside
/// another.
///
/// Past [`SENSITIVE_SPANS`] the two nearest are taken as one, blocks between them
/// included: none is ever forgotten.
#[derive(Default)]
struct SensitiveSpans(ArrayVec<Range<u64>, SENSITIVE_SPANS>);

impl SensitiveSpans {
    fn note(&mut self, span: Range<u64>) {
        let mut span = span;
        while let Some(met) = self.take_meeting(&span) {
            span = covering(&span, &met);
        }
        if self.0.is_full() {
            self.join_nearest();
        }
        let _ = self.0.try_push(span);
    }

    /// One held span that `span` overlaps or lies against, held no longer.
    fn take_meeting(&mut self, span: &Range<u64>) -> Option<Range<u64>> {
        let at = self
            .0
            .iter()
            .position(|held| held.start <= span.end && span.start <= held.end)?;
        self.0.swap_remove(at)
    }

    /// Take the two spans with the fewest blocks between them as one.
    fn join_nearest(&mut self) {
        self.0.sort_unstable_by_key(|span| span.start);
        let nearest = self
            .0
            .array_windows()
            .enumerate()
            .min_by_key(|(_, [before, after])| after.start.saturating_sub(before.end))
            .map(|(at, _)| at);
        let joined = nearest.and_then(|at| self.0.remove(at + 1).zip(self.0.get_mut(at)));
        if let Some((after, before)) = joined {
            *before = covering(before, &after);
        }
    }
}

/// The blocks from the first of either span to the last.
fn covering(a: &Range<u64>, b: &Range<u64>) -> Range<u64> {
    a.start.min(b.start)..a.end.max(b.end)
}

/// `asked`, which holds `wanted`, drawn in until nothing of `barred` lies in it but
/// what `wanted` asks for.
fn keep_clear(asked: Range<u64>, wanted: &Range<u64>, barred: &Range<u64>) -> Range<u64> {
    if barred.end <= wanted.start {
        asked.start.max(barred.end)..asked.end
    } else if wanted.end <= barred.start {
        asked.start..asked.end.min(barred.start)
    } else {
        wanted.clone()
    }
}

/// Which blocks of a page of the disk are cached, the lowest bit its first.
type Held = u8;

const _: () = assert!(PAGE_SIZE / MIN_BLOCK_SIZE as usize <= Held::BITS as usize);
const _: () = assert!(MAX_BLOCK_LEN <= PAGE_SIZE);

/// One page of the disk: a page of memory, the blocks of it that are cached,
/// and its recency tick.
struct Page {
    data: WipedBuf,
    held: Held,
    tick: u64,
}

/// The ledger bytes a page costs, however few of its blocks are cached.
const PAGE_COST: usize = PAGE_SIZE + MAP_ENTRY_OVERHEAD;

/// The pages in the order they were last used: each index key under the tick
/// of its use. Ticks are never reused, so each names one use.
#[derive(Default)]
struct Recency {
    tick: u64,
    used: OrderedMap<u64, u64>,
}

impl Recency {
    /// Note the page under `key` as used now, answering its tick; `None` when
    /// the index refuses the slot.
    fn note(&mut self, key: u64) -> Option<u64> {
        self.tick += 1;
        self.used.try_insert(self.tick, key).ok()?;
        Some(self.tick)
    }

    /// Note `page`, under `key`, as used again. Recency is a hint, so a page
    /// whose slot has no room to move stays where it stands. `false` when the
    /// index refuses the slot it had room for.
    fn touch(&mut self, key: u64, page: &mut Page) -> bool {
        if self.used.try_reserve(1).is_err() {
            return true;
        }
        self.used.remove(&page.tick);
        let Some(tick) = self.note(key) else {
            return false;
        };
        page.tick = tick;
        true
    }
}

/// How the disk's blocks lie in its pages, as powers of two.
#[derive(Clone, Copy)]
struct Paging {
    /// Bytes to a block.
    block_shift: u32,
    /// Blocks to a page.
    page_shift: u32,
}

/// One page's part of a request.
struct Part {
    /// The page's index key.
    page: u64,
    /// Its blocks the request covers.
    held: Held,
    /// Where they lie in the page, and in the request's buffer.
    in_page: Range<usize>,
    in_request: Range<usize>,
}

impl Paging {
    /// A block to a page.
    const WHOLE: Self = Self {
        block_shift: PAGE_SHIFT,
        page_shift: 0,
    };

    /// The paging of a disk of `block_size`-byte blocks; `None` for a size no
    /// device may present.
    fn of(block_size: u32) -> Option<Self> {
        let presentable =
            block_size.is_power_of_two() && (MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&block_size);
        presentable.then(|| Self {
            block_shift: block_size.trailing_zeros(),
            page_shift: PAGE_SHIFT - block_size.trailing_zeros(),
        })
    }

    const fn page_of(self, lba: u64) -> u64 {
        lba >> self.page_shift
    }

    /// The blocks of page `page` lying in `[lba, end)`, counted from its first.
    fn covered(self, page: u64, lba: u64, end: u64) -> Range<u8> {
        let first = page << self.page_shift;
        let within = |block: u64| {
            let into = block.saturating_sub(first).min(1 << self.page_shift);
            u8::try_from(into).unwrap_or(u8::MAX)
        };
        within(lba)..within(end)
    }

    fn held(blocks: &Range<u8>) -> Held {
        let past = Held::BITS - u32::from(blocks.end - blocks.start);
        Held::MAX.checked_shr(past).unwrap_or(0) << blocks.start
    }

    /// Blocks to a stretch, as a power of two.
    const fn stretch_shift(self) -> u32 {
        STRETCH_SHIFT - self.block_shift
    }

    fn bytes(self, blocks: &Range<u8>) -> Range<usize> {
        usize::from(blocks.start) << self.block_shift..usize::from(blocks.end) << self.block_shift
    }

    /// The parts blocks `[lba, lba + blocks)` fall into, in order.
    fn parts(self, lba: u64, blocks: u64) -> impl Iterator<Item = Part> {
        let end = lba.saturating_add(blocks);
        let mut taken = 0;
        (self.page_of(lba)..=self.page_of(end.saturating_sub(1))).map(move |page| {
            let covered = self.covered(page, lba, end);
            let in_page = self.bytes(&covered);
            let in_request = taken..taken + in_page.len();
            taken = in_request.end;
            Part {
                page,
                held: Self::held(&covered),
                in_page,
                in_request,
            }
        })
    }
}

/// `span` and what else its first and its last run of `1 << shift` blocks hold.
const fn whole_runs(span: &Range<u64>, shift: u32) -> Range<u64> {
    let past = (1 << shift) - 1;
    span.start & !past..span.end.saturating_add(past) & !past
}

/// The reclaimable whole-disk block cache the boot path wraps the
/// brought-up device in, below the block-sharing layer. See the
/// module docs.
pub struct BlockCache<B: Block> {
    device: B,
    geometry: BlockGeometry,
    kept: CachedBlocks,
    /// The books `kept` charges its blocks in.
    accounting: Arc<CacheAccounting>,
    streams: Streams,
    /// The blocks of each read wider than its request that failed, one of them bad: no
    /// later one reaches into them, so nothing read near a bad block reads it once a
    /// request. Forgotten once a stream has read on past them.
    suspects: ArrayVec<Range<u64>, SUSPECTS>,
    sensitive: SensitiveSpans,
}

/// What became of a read wider than its request.
enum Wider {
    /// It was read, and the request answered from it.
    Read(WipedBuf),
    /// The disk failed it, it may be over a block the request does not name.
    Failed,
    /// The disk is gone, or whoever asked is: the request alone would only wait for
    /// the same answer.
    Ended(DriverError),
    /// The heap had no room for it.
    NoRoom,
}

/// A disk's cached blocks, reached apart from the disk.
#[derive(Clone)]
pub struct CachedBlocks(Arc<SleepLock<Blocks>>);

impl CachedBlocks {
    /// Let every block go, for a medium that is gone. Never waits: something
    /// is looking a block up only if this answers `false`, and what is kept
    /// then goes with the disk.
    #[must_use]
    pub fn forget_all(&self) -> bool {
        let Some(mut blocks) = self.0.try_lock() else {
            return false;
        };
        blocks.drop_all();
        true
    }
}

/// What a [`BlockCache`] keeps of its disk. Never held across an operation of
/// the device.
struct Blocks {
    paging: Paging,
    budget: CacheBudget,
    /// The live cache-admission control (the operator's `cache.block` /
    /// `cache.all` switch). Sampled at the head of every operation: when
    /// the block class is disabled the cache admits nothing and drops
    /// (wiping) what it holds, a real bypass. Defaults to the process-
    /// global [`CACHE_CONTROL`]; a test binds its own.
    control: &'static CacheControl,
    /// The system memory-pressure gauge, sampled at the head of every
    /// operation: the band's forced-shrink target is applied before
    /// the cache is read or grown, and admission is refused outside
    /// normal pressure or when growth would dip into the reserve.
    pressure: &'static MemoryPressure,
    /// The audit sink a classification refusal or detected ledger
    /// defect reports through (`kernel/mem::reclaim_audit`).
    sink: &'static (dyn Sink + Sync),
    accounting: Arc<CacheAccounting>,
    /// The classified admission policy; `None` when classification
    /// refused, which poisons the cache from birth.
    policy: Option<CachePolicy>,
    /// The cache admits nothing further (a classification refusal, an
    /// uncacheable geometry, or a detected ledger defect): every
    /// operation passes straight through to the device (fail closed).
    poisoned: bool,
    /// Retained pages, keyed by their number on the disk.
    entries: OrderedMap<u64, Page>,
    recency: Recency,
    /// A page left the indexes outside a forced shrink, so they may hold
    /// room they no longer need.
    slack: bool,
}

impl<B: Block> BlockCache<B> {
    /// Wrap `device` in a cache bounded by `budget` and governed by the
    /// system `pressure` gauge, querying the device geometry once.
    ///
    /// The candidate declaration passes the `kernel/mem::reclaim`
    /// classification gate; a refusal — or a device block size no device may
    /// present, which pages cannot be cut into — poisons the cache from birth,
    /// so the disk still serves and every operation passes straight through
    /// (fail closed, never an unclassified or unbounded cache).
    ///
    /// # Errors
    ///
    /// Propagates [`Block::geometry`]'s error: the device is never
    /// wrapped on a geometry fault, exactly as the block-sharing layer
    /// refuses it. [`DriverError::OutOfMemory`] when the cache or its ledger
    /// cannot be allocated.
    pub fn new(
        device: B,
        owner: &'static str,
        budget: CacheBudget,
        pressure: &'static MemoryPressure,
        sink: &'static (dyn Sink + Sync),
    ) -> Result<Self, DriverError> {
        let geometry = device.geometry()?;
        let owner = ReclaimOwner::KernelSubsystem(owner);
        let candidate = CacheCandidate {
            class: Some(ReclaimClass::CleanFileData),
            owner: Some(owner),
            rebuild_cost: RebuildCost::Cheap,
            sensitivity: Some(Sensitivity::UserData),
            invalidation: Some(InvalidationSource::SourceMutation),
            rule: Some(ReclaimRule::Drop),
            entry_metadata_bytes: MAP_ENTRY_OVERHEAD,
        };
        let policy = match candidate.classify() {
            Ok(policy) => Some(policy),
            Err(refusal) => {
                log_cache_refused(sink, CACHE_LABEL, Some(owner), refusal);
                None
            }
        };
        let accounting =
            Arc::try_new(CacheAccounting::new()).map_err(|_| DriverError::OutOfMemory)?;
        let paging = Paging::of(geometry.block_size);
        let mut blocks = Blocks {
            paging: paging.unwrap_or(Paging::WHOLE),
            budget,
            control: &CACHE_CONTROL,
            pressure,
            sink,
            accounting: Arc::clone(&accounting),
            poisoned: policy.is_none(),
            policy,
            entries: OrderedMap::new(),
            recency: Recency::default(),
            slack: false,
        };
        if paging.is_none() {
            blocks.poison("uncacheable_geometry");
        }
        let kept = Arc::try_new(SleepLock::new(blocks)).map_err(|_| DriverError::OutOfMemory)?;
        Ok(Self {
            device,
            geometry,
            kept: CachedBlocks(kept),
            accounting,
            streams: Streams::new(budget),
            suspects: ArrayVec::new(),
            sensitive: SensitiveSpans::default(),
        })
    }

    /// The cache a disk is wrapped in before the block-sharing layer, its
    /// memory charged to subsystem `owner`, budgeted from discovered RAM
    /// exactly like the volume caches above it, governed by the system
    /// `pressure` gauge, and listed with `stats` for reclaim to take back.
    ///
    /// # Errors
    ///
    /// As [`Self::new`]: the device's geometry fault, or
    /// [`DriverError::OutOfMemory`].
    pub fn for_disk(
        device: B,
        owner: &'static str,
        stats: &MemStats,
        pressure: &'static MemoryPressure,
        sink: &'static (dyn Sink + Sync),
    ) -> Result<Self, DriverError> {
        let budget = cache_budget();
        let cache = Self::new(device, owner, budget, pressure, sink)?;
        // An unlisted cache would hold memory nothing could take back. `None`
        // is a classification refused at birth, which admits nothing and is
        // already audited.
        if let Some(ledger) = cache.ledger() {
            let cell: Arc<CacheCell> = cache.kept.0.clone();
            stats
                .register_cache(ledger, budget, &cell)
                .map_err(|_| DriverError::OutOfMemory)?;
        }
        Ok(cache)
    }

    /// The blocks kept of the disk, for a holder that must let them go
    /// without waiting for it.
    #[must_use]
    pub fn cached_blocks(&self) -> CachedBlocks {
        self.kept.clone()
    }

    /// Bind a specific [`CacheControl`] instead of the process-global
    /// [`CACHE_CONTROL`] this cache consults by default. Production uses
    /// the shared global the unlock path applies the operator's
    /// configuration to; a host test drives the disable path against its
    /// own control through this builder.
    #[must_use]
    pub fn with_cache_control(self, control: &'static CacheControl) -> Self {
        self.kept.0.lock().control = control;
        self
    }

    /// The cache's byte ledger and event counters.
    #[must_use]
    pub fn accounting(&self) -> &CacheAccounting {
        &self.accounting
    }

    /// The owner the cache's memory is charged to, or `None` when
    /// classification refused the cache (it is then poisoned and
    /// serves every operation uncached).
    #[must_use]
    pub fn owner(&self) -> Option<ReclaimOwner> {
        self.kept.0.lock().owner()
    }

    /// This cache described for the memory-statistics registry: its label,
    /// owner, and class, plus a shared handle to the ledger above. `None`
    /// when classification refused the cache.
    fn ledger(&self) -> Option<CacheLedger> {
        let policy = self.kept.0.lock().policy?;
        Some(CacheLedger::new(
            CACHE_LABEL,
            policy.owner(),
            policy.class(),
            Arc::clone(&self.accounting),
        ))
    }

    /// Drop (and wipe) every cached block of the `len` bytes at `lba`, so the
    /// next read of them is the medium's: what a check that the medium is
    /// still what it was must read, since nothing outside this system's own
    /// writes reaches the cache.
    pub(crate) fn forget(&mut self, lba: u64, len: usize) {
        let blocks = u64::try_from(len.div_ceil(self.block_size().max(1))).unwrap_or(u64::MAX);
        self.kept.0.lock().invalidate_range(lba, blocks);
    }

    /// Let go of what is kept of the `len` bytes at `lba`, handled as sensitive, and
    /// keep them from being read with anything else.
    fn bar(&mut self, lba: u64, len: usize) {
        let blocks = u64::try_from(len.div_ceil(self.block_size().max(1))).unwrap_or(u64::MAX);
        self.sensitive.note(lba..lba.saturating_add(blocks));
        self.kept.0.lock().scrub_span(lba, len);
    }

    /// The device block size in bytes.
    fn block_size(&self) -> usize {
        self.geometry.block_size as usize
    }

    /// The device blocks `bytes` spans, never fewer than one.
    fn span_blocks(&self, bytes: u64) -> u64 {
        bytes
            .checked_div(u64::from(self.geometry.block_size))
            .unwrap_or(0)
            .max(1)
    }

    /// What to ask the disk for on a miss of `wanted`, and the blocks its stream is
    /// read ahead by: `wanted` alone, or the pages it lies in, and with them that
    /// stream's next window where it reads on from one, or the stretch they lie in
    /// where it [reads about](Self::reads_about).
    ///
    /// More than was asked is only worth reading where it would be kept, which
    /// `admissible` says; it changes how often the disk is asked and never what a read
    /// answers.
    fn plan(
        &mut self,
        wanted: &Range<u64>,
        paging: Paging,
        admissible: bool,
        budget: CacheBudget,
    ) -> (Range<u64>, u64) {
        let stream = self.streams.take(wanted);
        if let Some(stream) = stream {
            self.suspects
                .retain(|bad| !(stream.start < bad.end && bad.end <= wanted.start));
        }
        let blocks = wanted.end - wanted.start;
        if !admissible || blocks > self.span_blocks(READAHEAD_TRIGGER_BYTES) {
            return (wanted.clone(), 0);
        }
        // One wider than the low watermark would evict its own head before the stream
        // reached it.
        let widest = self
            .span_blocks(READAHEAD_MAX_BYTES)
            .min(self.span_blocks(budget.low() as u64));
        let window = stream.map_or(0, |stream| {
            stream
                .window
                .saturating_mul(2)
                .max(self.span_blocks(READAHEAD_INIT_BYTES))
                .min(widest)
        });
        let ahead = wanted.start..wanted.start.saturating_add(window).max(wanted.end);
        let runs = if window == 0 && self.reads_about(wanted, paging, budget) {
            paging.stretch_shift()
        } else {
            paging.page_shift
        };
        let mut asked = whole_runs(&ahead, runs);
        asked.end = asked.end.min(self.geometry.block_count).max(wanted.end);
        let asked = self
            .suspects
            .iter()
            .chain(&self.sensitive.0)
            .fold(asked, |asked, barred| keep_clear(asked, wanted, barred));
        (asked, window)
    }

    /// Whether a miss of `wanted` is one of several about the same part of the disk: of
    /// no more than a page, near one of the latest asks. Only where the cache holds a
    /// stretch for each stream it follows at the least, or what is read about one
    /// would drive out what was read about the last.
    fn reads_about(&mut self, wanted: &Range<u64>, paging: Paging, budget: CacheBudget) -> bool {
        wanted.end - wanted.start <= 1 << paging.page_shift
            && budget.low() >> STRETCH_SHIFT >= STREAMS_LEAST
            && self.streams.near(wanted, NEAR_BYTES >> paging.block_shift)
    }

    /// The shared read path: serve from the cache where it holds all that is asked,
    /// else read the disk through `forward` and keep what was read, which is
    /// [more than was asked](Self::plan) where that saves later commands. What cannot
    /// be kept goes straight to the disk.
    fn cached_read(
        &mut self,
        lba: u64,
        buf: &mut [u8],
        forward: impl Fn(&mut B, u64, &mut [u8]) -> Result<(), DriverError>,
    ) -> Result<(), DriverError> {
        let mut kept = self.kept.0.lock();
        let mut allowance = kept.enforce_pressure();
        let Some(blocks) = kept.cacheable_span(lba, buf.len()) else {
            drop(kept);
            return forward(&mut self.device, lba, buf);
        };
        if kept.try_serve(lba, blocks, buf) {
            self.accounting.record_hit(ReclaimClass::CleanFileData);
            return Ok(());
        }
        if kept.poisoned {
            drop(kept);
            return forward(&mut self.device, lba, buf);
        }
        self.accounting.record_miss(ReclaimClass::CleanFileData);
        let (paging, budget) = (kept.paging, kept.budget);
        drop(kept);
        let admissible = allowance.permits(ReclaimClass::CleanFileData, budget, PAGE_COST);
        let wanted = lba..lba.saturating_add(blocks);
        let (asked, window) = self.plan(&wanted, paging, admissible, budget);
        if asked != wanted {
            match self.read_wider(&asked, lba, buf, &forward) {
                Wider::Read(read) => {
                    self.streams.follow(Stream {
                        start: asked.start,
                        tail: asked.end,
                        window,
                    });
                    self.kept.0.lock().populate(
                        asked.start,
                        asked.end - asked.start,
                        &read,
                        &mut allowance,
                    );
                    return Ok(());
                }
                Wider::Failed => self.suspect(asked),
                Wider::Ended(error) => return Err(error),
                Wider::NoRoom => {}
            }
        }
        forward(&mut self.device, lba, buf)?;
        self.streams.follow(Stream {
            start: wanted.start,
            tail: wanted.end,
            window: 0,
        });
        self.kept
            .0
            .lock()
            .populate(lba, blocks, buf, &mut allowance);
        Ok(())
    }

    /// Remember `blocks`, one of them bad.
    fn suspect(&mut self, blocks: Range<u64>) {
        if self.suspects.is_full() {
            self.suspects.remove(0);
        }
        let _ = self.suspects.try_push(blocks);
    }

    /// Read `asked`, the request of `buf` at `lba` among it, and answer the request.
    /// Neither a disk that fails it nor a heap with no room for it fails the request,
    /// which is then read alone: a bad block nobody asked for is nobody's error. A disk
    /// that is gone does fail it.
    fn read_wider(
        &mut self,
        asked: &Range<u64>,
        lba: u64,
        buf: &mut [u8],
        forward: &impl Fn(&mut B, u64, &mut [u8]) -> Result<(), DriverError>,
    ) -> Wider {
        let bytes = |blocks: u64| usize::try_from(blocks).ok()?.checked_mul(self.block_size());
        let (Some(len), Some(at)) = (bytes(asked.end - asked.start), bytes(lba - asked.start))
        else {
            return Wider::NoRoom;
        };
        let Some(room) = tairix_util::fallible::zeroed(len) else {
            return Wider::NoRoom;
        };
        let mut read = WipedBuf::new(room);
        match forward(&mut self.device, asked.start, &mut read) {
            Ok(()) => {}
            Err(error @ (DriverError::DeviceOffline | DriverError::Interrupted)) => {
                return Wider::Ended(error);
            }
            Err(_) => return Wider::Failed,
        }
        let Some(answer) = read.get(at..at.saturating_add(buf.len())) else {
            return Wider::NoRoom;
        };
        buf.copy_from_slice(answer);
        Wider::Read(read)
    }

    /// The shared write path: write through to the device via
    /// `forward`, then refresh the cached copies of the written blocks
    /// in place. A failed write invalidates the range instead — the
    /// device state is unknown, so the cache must not vouch for it
    /// (fail closed).
    fn cached_write(
        &mut self,
        lba: u64,
        buf: &[u8],
        forward: impl FnOnce(&mut B, u64, &[u8]) -> Result<(), DriverError>,
    ) -> Result<(), DriverError> {
        // A write admits nothing new (it refreshes retained copies in
        // place), so the reading is taken for its forced-shrink side
        // effect alone and the allowance it yields is not drawn on.
        self.kept.0.lock().enforce_pressure();
        let result = forward(&mut self.device, lba, buf);
        let mut kept = self.kept.0.lock();
        if let Some(blocks) = kept.cacheable_span(lba, buf.len()) {
            match result {
                Ok(()) => kept.refresh_in_place(lba, blocks, buf),
                Err(_) => kept.invalidate_range(lba, blocks),
            }
        } else {
            // A bypassed write still mutates the device: nothing it
            // covers may be served stale.
            kept.scrub_span(lba, buf.len());
        }
        result
    }
}

impl Blocks {
    /// The owner the cache's memory is charged to, or `None` when
    /// classification refused it.
    fn owner(&self) -> Option<ReclaimOwner> {
        self.policy.map(CachePolicy::owner)
    }

    /// Remove the page kept under `key`, its bytes erasing themselves,
    /// dropping its recency and discharging its cost. `false` when no such
    /// entry exists.
    fn remove_page(&mut self, key: u64) -> bool {
        let Some(page) = self.entries.remove(&key) else {
            return false;
        };
        self.recency.used.remove(&page.tick);
        self.slack = true;
        if self
            .accounting
            .discharge(ReclaimClass::CleanFileData, PAGE_SIZE, MAP_ENTRY_OVERHEAD)
            .is_err()
        {
            self.poison("ledger_imbalance");
        }
        true
    }

    /// Let go of (and wipe) every cached block in `lba .. lba + blocks`,
    /// counting an invalidation for each page that held any.
    fn invalidate_range(&mut self, lba: u64, blocks: u64) {
        let end = lba.saturating_add(blocks);
        if end == lba {
            return;
        }
        let last = self.paging.page_of(end - 1);
        let mut from = self.paging.page_of(lba);
        while let Some((&key, _)) = self.entries.range(from..=last).next() {
            if self.let_go(key, &self.paging.covered(key, lba, end)) {
                self.accounting.record_invalidation();
            }
            if self.poisoned || key == last {
                return;
            }
            from = key + 1;
        }
    }

    /// Let go of (and wipe) `blocks` of the page kept under `key`, and of the
    /// page with the last of them: whether it held any.
    fn let_go(&mut self, key: u64, blocks: &Range<u8>) -> bool {
        let gone = Paging::held(blocks);
        let Some(page) = self
            .entries
            .get_mut(&key)
            .filter(|page| page.held & gone != 0)
        else {
            return false;
        };
        page.held &= !gone;
        if page.held == 0 {
            return self.remove_page(key);
        }
        wipe(&mut page.data[self.paging.bytes(blocks)]);
        true
    }

    /// Drop every entry (wiped) and admit nothing further: the
    /// fail-closed response to the internal defect named by `cause`.
    /// The device keeps serving; only the cache is disabled. The
    /// defect is counted and reported once through the audit sink.
    fn poison(&mut self, cause: &'static str) {
        if !self.poisoned {
            self.accounting.record_failure(ReclaimClass::CleanFileData);
            log_cache_poisoned(self.sink, CACHE_LABEL, self.owner(), cause);
        }
        self.poisoned = true;
        self.drop_all();
    }

    /// Drop every entry, each page erasing itself, and rebalance the ledger
    /// to empty, both indexes giving their room back. Every whole-cache
    /// drain is counted as a teardown.
    fn drop_all(&mut self) {
        self.accounting.record_teardown(ReclaimClass::CleanFileData);
        self.entries.clear();
        self.recency.used.clear();
        self.accounting.zero_ledger();
        self.slack = false;
    }

    /// Evict least-recently-used pages until the ledger total is at most
    /// `target`.
    fn evict_until(&mut self, target: usize) {
        while self.accounting.total_bytes() > target {
            let Some((_, &key)) = self.recency.used.first_key_value() else {
                return;
            };
            if !self.remove_page(key) {
                // An index slot with no backing entry is a ledger
                // defect; fail closed rather than loop.
                self.poison("orphan_index_slot");
                return;
            }
            self.accounting.record_eviction();
        }
    }

    /// Apply the current pressure band's forced-shrink target for the
    /// clean-file class, called at the head of every cache-touching
    /// operation before the cache is read or grown
    /// (`plans/SMARTRAM.md` section 7): shrunk to the low watermark at
    /// mild pressure, drained to zero from moderate on. Every evicted
    /// buffer erases itself on the way out, and at any band above normal
    /// the room an earlier removal left in the indexes goes back to the heap.
    ///
    /// Returns the allowance the same reading yields, which the operation
    /// then admits its whole run of pages against. One reading per *request*
    /// is the point: the gauge measures the physical frame allocator, behind
    /// a global lock, and its answer cannot change inside one request.
    fn enforce_pressure(&mut self) -> GrowthAllowance {
        if self.poisoned {
            return GrowthAllowance::refused();
        }
        // The operator disabled the block cache (`cache.block` or the
        // master `cache.all` off): drop (wiping) everything and admit
        // nothing further — a real bypass, every operation passes straight
        // through to the device. Re-enabling lets the next read refill it.
        if !self.control.admits(CacheClass::Block) {
            if self.accounting.total_bytes() > 0 {
                self.drop_all();
            }
            return GrowthAllowance::refused();
        }
        let allowance = self.pressure.growth_allowance();
        let target = shrink_target(allowance.band(), ReclaimClass::CleanFileData, self.budget);
        if self.accounting.total_bytes() > target {
            self.accounting
                .record_pressure_shrink(ReclaimClass::CleanFileData);
            self.evict_until(target);
            self.release_index_room();
        } else if self.slack && allowance.band() > PressureBand::Normal {
            self.release_index_room();
        }
        allowance
    }

    /// Give the heap back the room the indexes hold beyond their entries:
    /// all of an index emptied, and what a fitted arena spares of the rest.
    fn release_index_room(&mut self) {
        // A refused fit keeps the room it had, every entry in place.
        let _ = [
            self.entries.try_shrink_to_fit(),
            self.recency.used.try_shrink_to_fit(),
        ];
        self.slack = false;
    }

    /// Serve `blocks` device blocks starting at `lba` into `buf` from
    /// the cache, refreshing recency. `false` (with `buf` untouched)
    /// unless every block in the span is cached.
    fn try_serve(&mut self, lba: u64, blocks: u64, buf: &mut [u8]) -> bool {
        let paging = self.paging;
        let whole = paging.parts(lba, blocks).all(|part| {
            self.entries
                .get(&part.page)
                .is_some_and(|page| page.held & part.held == part.held)
        });
        if !whole {
            return false;
        }
        let mut indexed = true;
        for part in paging.parts(lba, blocks) {
            let Some(page) = self.entries.get_mut(&part.page) else {
                // Vanished between the presence check and the copy: a
                // ledger/index defect; fail closed to the device path.
                self.poison("index_desync");
                return false;
            };
            buf[part.in_request].copy_from_slice(&page.data[part.in_page]);
            indexed &= self.recency.touch(part.page, page);
        }
        if !indexed {
            self.poison("index_divergence");
        }
        true
    }

    /// Retain the just-read `buf` page by page, adding to and refreshing the
    /// pages kept and admitting new ones under the budget and the request's
    /// `allowance`. Stops at the first refused admission: one refusal
    /// means the next insert faces the same gate.
    ///
    /// `allowance` is the one pressure reading the request took
    /// ([`Self::enforce_pressure`]); each admitted page draws its cost
    /// down from it, so the reserve floor bounds the whole run. It is taken
    /// afresh only where the band has deepened since.
    fn populate(&mut self, lba: u64, blocks: u64, buf: &[u8], allowance: &mut GrowthAllowance) {
        // The device may have kept the request waiting while the band moved.
        if self.pressure.band() > allowance.band() {
            *allowance = self.enforce_pressure();
        }
        for part in self.paging.parts(lba, blocks) {
            if self.poisoned {
                return;
            }
            let bytes = &buf[part.in_request];
            // Paid for already, so what it holds more of costs nothing.
            if let Some(page) = self.entries.get_mut(&part.page) {
                page.data[part.in_page].copy_from_slice(bytes);
                page.held |= part.held;
                if !self.recency.touch(part.page, page) {
                    self.poison("index_divergence");
                }
                continue;
            }
            if !allowance.take(ReclaimClass::CleanFileData, self.budget, PAGE_COST) {
                self.accounting.record_refusal(ReclaimClass::CleanFileData);
                return;
            }
            // An eviction only adds to the room the indexes have made, so the
            // page's room comes first and a refusal evicts nothing for it.
            let Some(data) = self.room_for(&part.in_page, bytes) else {
                return;
            };
            // The band's ceiling for this class bounds the *total*, not
            // just the entry: a band that has begun reclaiming clean file
            // data must not be grown back past its watermark by the very
            // request that shrank to it.
            let ceiling = shrink_target(allowance.band(), ReclaimClass::CleanFileData, self.budget);
            if self.accounting.total_bytes().saturating_add(PAGE_COST) > ceiling {
                let headroom = self.budget.low().min(ceiling.saturating_sub(PAGE_COST));
                self.evict_until(headroom);
                if self.poisoned {
                    return;
                }
            }
            if !self.keep_page(part.page, part.held, data) {
                return;
            }
        }
    }

    /// A page holding `bytes` at `at` and nothing else, with room for it in
    /// both indexes, or `None`, the refusal counted, when the heap has no room
    /// for either.
    fn room_for(&mut self, at: &Range<usize>, bytes: &[u8]) -> Option<WipedBuf> {
        let mut data = Vec::new();
        if data.try_reserve_exact(PAGE_SIZE).is_err()
            || self.entries.try_reserve(1).is_err()
            || self.recency.used.try_reserve(1).is_err()
        {
            self.accounting.record_refusal(ReclaimClass::CleanFileData);
            return None;
        }
        data.resize(at.start, 0);
        data.extend_from_slice(bytes);
        data.resize(PAGE_SIZE, 0);
        Some(WipedBuf::new(data))
    }

    /// Keep `data`, `held` of it cached, as the page under `key` with a fresh
    /// tick, in the room [`Self::room_for`] made for it. Answers whether it
    /// was kept.
    fn keep_page(&mut self, key: u64, held: Held, data: WipedBuf) -> bool {
        if self
            .accounting
            .charge(ReclaimClass::CleanFileData, PAGE_SIZE, MAP_ENTRY_OVERHEAD)
            .is_err()
        {
            self.accounting.record_refusal(ReclaimClass::CleanFileData);
            return false;
        }
        let kept = self.recency.note(key).is_some_and(|tick| {
            let page = Page { data, held, tick };
            self.entries.try_insert(key, page).is_ok()
        });
        if !kept {
            self.poison("index_divergence");
        }
        kept
    }

    /// Whether a request shaped `(lba, len)` is cacheable: block-
    /// aligned, non-empty, holdable under the budget, and not wrapping
    /// the LBA space. Anything else streams through uncached and takes
    /// the device's own error surface.
    ///
    /// A request is refused only when the cache could not hold it
    /// without evicting everything else to make room — wider than the
    /// low watermark it evicts down to — so the bound follows the
    /// machine's memory, not the request's length.
    fn cacheable_span(&self, lba: u64, len: usize) -> Option<u64> {
        let block = 1usize << self.paging.block_shift;
        if self.poisoned || len == 0 || !len.is_multiple_of(block) {
            return None;
        }
        if len > self.budget.low().max(block) {
            return None;
        }
        let blocks = (len / block) as u64;
        lba.checked_add(blocks)?;
        Some(blocks)
    }

    /// Bring the cached pages up to the blocks just written, whole or in
    /// part; a page not cached is left so (a write is not a read prediction,
    /// so it admits nothing new).
    fn refresh_in_place(&mut self, lba: u64, blocks: u64, buf: &[u8]) {
        for part in self.paging.parts(lba, blocks) {
            if let Some(page) = self.entries.get_mut(&part.page) {
                page.data[part.in_page].copy_from_slice(&buf[part.in_request]);
                page.held |= part.held;
            }
        }
    }

    /// Evict (wiped) whatever a request the cache may keep nothing of covers.
    /// An unaligned one's extent is unknowable in block terms, so everything
    /// goes rather than a guess.
    fn scrub_span(&mut self, lba: u64, len: usize) {
        if self.poisoned {
            return;
        }
        let block = 1usize << self.paging.block_shift;
        if len.is_multiple_of(block) {
            self.invalidate_range(lba, (len / block) as u64);
        } else {
            self.drop_all();
        }
    }
}

impl Reclaim for Blocks {
    fn books(&self) -> &CacheAccounting {
        &self.accounting
    }

    fn shrink_to(&mut self, _class: ReclaimClass, target: usize) {
        self.evict_until(target);
    }

    fn release_slack(&mut self) {
        if self.slack {
            self.release_index_room();
        }
    }
}

impl<B: Block> Block for BlockCache<B> {
    /// The cached device's own medium: caching changes how often the device
    /// is reached, never what it is, so the real hardware survives this
    /// layer.
    fn medium(&self) -> Option<BlkMedium> {
        self.device.medium()
    }

    fn disc_layout(&self) -> Option<DiscLayout> {
        self.device.disc_layout()
    }

    fn device_name(&self) -> BlkDeviceName {
        self.device.device_name()
    }

    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        // Served from the construction-time query: immutable for the
        // life of a disk, exactly as the block-sharing layer caches it.
        Ok(self.geometry)
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        self.cached_read(lba, buf, Block::read_blocks)
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
        self.cached_write(lba, buf, Block::write_blocks)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        // A read cache: every write already went straight through to the
        // device (`cached_write`), so nothing is buffered here. Forward the
        // durability flush to the device so its volatile cache commits.
        self.device.flush()
    }

    fn read_blocks_with_class(
        &mut self,
        lba: u64,
        buf: &mut [u8],
        class: BufferClass,
    ) -> Result<(), DriverError> {
        if class.is_sensitive() {
            // Sensitive reads carry material the caller will scrub;
            // the cache must retain no copy of the range, before or
            // after.
            self.bar(lba, buf.len());
            return self.device.read_blocks_with_class(lba, buf, class);
        }
        self.cached_read(lba, buf, |device, lba, buf| {
            device.read_blocks_with_class(lba, buf, class)
        })
    }

    fn write_blocks_with_class(
        &mut self,
        lba: u64,
        buf: &[u8],
        class: BufferClass,
    ) -> Result<(), DriverError> {
        if class.is_sensitive() {
            // A sensitive write's bytes are never retained, and any
            // prior cached copy of the range goes with them.
            self.bar(lba, buf.len());
            return self.device.write_blocks_with_class(lba, buf, class);
        }
        self.cached_write(lba, buf, |device, lba, buf| {
            device.write_blocks_with_class(lba, buf, class)
        })
    }

    fn discard_capability(&self) -> Result<DiscardCapability, DriverError> {
        self.device.discard_capability()
    }

    fn discard(&mut self, lba: u64, blocks: u64) -> Result<(), DriverError> {
        // Discarded blocks have no defined content either way: the
        // range is invalidated whether or not the device accepts it.
        self.kept.0.lock().invalidate_range(lba, blocks);
        self.device.discard(lba, blocks)
    }

    fn device_health(&self) -> Result<DeviceHealth, DriverError> {
        self.device.device_health()
    }

    fn backing_availability(&self) -> MountAvailability {
        self.device.backing_availability()
    }
}

#[cfg(test)]
#[path = "block_cache_tests.rs"]
mod tests;
