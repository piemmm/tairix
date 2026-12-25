//! Host tests for the `ARXFS` transform cache (`plans/SMARTRAM.md`
//! SMART3): classification, hit/miss accounting, LRU eviction with
//! hysteresis, run-covering invalidation, purge, pressure-band
//! enforcement, bounded admission, secret wiping, and an end-to-end run
//! over a real in-memory `ARXFS` volume.

use super::*;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use tairix_abi::driver::block::{Block, BlockGeometry};
use tairix_abi::driver::filesystem::{FilesystemRead, FilesystemWrite, NodeKind, NodeSecurity};
use tairix_abi::DriverError;
use tairix_drv_fs_arxfs::{EntropySource, Keying, VolumeKey, ARXFS, VOLUME_KEY_LEN};
use tairix_kernel_core::test_cache::{counted_ram, promise_all_but};
use tairix_reclaim::{FreeMemorySource, PressureBand};

/// The test gauge's backing size (1 GiB), so the band watermarks land
/// on readable byte counts.
const TEST_TOTAL: usize = 1 << 30;

/// A controllable memory reading backing a test pressure gauge.
struct TestSource {
    free: AtomicUsize,
}

impl FreeMemorySource for TestSource {
    fn free_bytes(&self) -> usize {
        self.free.load(Ordering::Relaxed)
    }

    fn total_bytes(&self) -> usize {
        TEST_TOTAL
    }
}

/// A gauge plus its adjustable source, starting with `free` bytes free.
fn pressured(free: usize) -> (&'static TestSource, &'static MemoryPressure) {
    let source: &'static TestSource = tairix_kernel_core::forever(Box::new(TestSource {
        free: AtomicUsize::new(free),
    }));
    (
        source,
        tairix_kernel_core::forever(Box::new(MemoryPressure::over(source))),
    )
}

/// A gauge pinned at plentiful free memory: normal pressure.
fn unpressured() -> &'static MemoryPressure {
    pressured(TEST_TOTAL / 2).1
}

/// A free reading that folds to `band` from any shallower state.
fn free_for(band: PressureBand) -> usize {
    match band {
        PressureBand::Normal => TEST_TOTAL / 2,
        PressureBand::Mild => TEST_TOTAL / 5 - 4096,
        PressureBand::Moderate => TEST_TOTAL / 10 - 4096,
        PressureBand::Severe => TEST_TOTAL / 16 - 4096,
        PressureBand::Critical => TEST_TOTAL / 32 - 4096,
    }
}

/// A comfortable test budget: 4 KiB hard limit, 3 KiB low watermark.
fn budget() -> CacheBudget {
    CacheBudget::from_backing(64 * 1024)
}

fn owner() -> ReclaimOwner {
    ReclaimOwner::FilesystemVolume { volume: 7 }
}

/// A leaked capturing sink for the cache's audit records.
fn sink() -> &'static tairix_kernel_core::test_sink::TestSink {
    tairix_kernel_core::forever(Box::new(tairix_kernel_core::test_sink::TestSink::new()))
}

fn cache() -> TransformClusterCache {
    TransformClusterCache::new(budget(), owner(), unpressured(), sink()).expect("a cache")
}

/// One kibibyte of recognisable plaintext.
fn payload(fill: u8) -> alloc::vec::Vec<u8> {
    vec![fill; 1024]
}

#[test]
fn classification_admits_the_declared_candidate_and_charges_the_volume() {
    let cache = cache();
    assert_eq!(cache.owner(), Some(owner()));
}

#[test]
fn a_miss_then_a_put_then_a_hit_account_correctly() {
    let mut cache = cache();
    assert!(cache.get(10).is_none());
    assert_eq!(cache.accounting().misses(), 1);

    cache.put(10, 3, &payload(0xAB));
    assert_eq!(cache.accounting().insertions(), 1);
    assert_eq!(
        cache.accounting().class_bytes(ReclaimClass::TransformCache),
        1024 + MAP_ENTRY_OVERHEAD
    );

    let hit = cache.get(10).expect("retained");
    assert_eq!(hit, payload(0xAB).as_slice());
    assert_eq!(cache.accounting().hits(), 1);
}

/// A volume's cache is listed as it is made, so its plaintext is taken back
/// while nothing reads the volume.
#[test]
fn an_idle_volumes_clusters_are_taken_back() {
    let frames = counted_ram(4096);
    let stats = MemStats::new();
    stats.system_pressure(frames);
    let mut shared =
        SharedClusterCache::for_volume(7, &stats, unpressured(), sink()).expect("a cache");
    shared.put(10, 3, &payload(0xAB));
    let held = || shared.0.lock().accounting().total_bytes();
    assert!(held() > 0);
    promise_all_but(frames, 0);
    stats.settle_caches();
    assert_eq!(held(), 0);
}

#[test]
fn eviction_takes_the_least_recently_used_entry_first() {
    // Budget: hard 4096, low 3072. Three 1120-byte entries fit (3360);
    // a fourth forces eviction down past the low watermark, taking the
    // oldest entry.
    let mut cache = cache();
    cache.put(10, 1, &payload(1));
    cache.put(20, 1, &payload(2));
    cache.put(30, 1, &payload(3));
    // Touch the oldest so recency, not insertion order, decides.
    assert!(cache.get(10).is_some());

    cache.put(40, 1, &payload(4));
    assert!(cache.accounting().evictions() >= 1);
    assert!(cache.get(20).is_none(), "the least recently used went");
    assert!(cache.get(10).is_some(), "the touched entry survived");
    assert!(cache.get(40).is_some(), "the new entry was admitted");
    assert!(
        cache.accounting().total_bytes() <= budget().hard(),
        "the ledger respects the hard limit"
    );
}

#[test]
fn oversized_empty_and_shapeless_offers_are_refused() {
    let mut cache = cache();
    // Larger than the whole budget.
    cache.put(10, 16, &vec![0u8; 8192]);
    assert!(cache.get(10).is_none());
    // Larger than any real cluster plaintext.
    cache.put(20, 16, &vec![0u8; MAX_CLUSTER_PLAINTEXT + 1]);
    assert!(cache.get(20).is_none());
    // Empty plaintext and a zero-length stored run carry no coherent
    // identity.
    cache.put(30, 1, &[]);
    cache.put(40, 0, &payload(0));
    assert!(cache.get(30).is_none());
    assert!(cache.get(40).is_none());
    assert!(cache.accounting().refusals() >= 4);
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn invalidation_covers_the_whole_stored_run_and_only_it() {
    let mut cache = cache();
    cache.put(100, 3, &payload(0x11));
    // A free outside the run leaves the entry standing.
    cache.invalidate_run(99, 1);
    cache.invalidate_run(103, 1);
    assert!(cache.get(100).is_some());
    // A free of any block inside the run drops it.
    cache.invalidate_run(102, 1);
    assert!(cache.get(100).is_none());
    assert_eq!(cache.accounting().invalidations(), 1);
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn one_freed_run_invalidates_every_entry_it_overlaps() {
    // The driver frees a whole extent in one call, so a run must drop every
    // entry it reaches: the one starting below it that extends into it, and
    // every one starting inside it. A per-block seam made the driver call once
    // per block of the run to achieve the same thing.
    let mut cache = cache();
    // Small entries, so all four fit the test budget and every absence below
    // is an invalidation rather than an eviction.
    for (phys, stored, fill) in [
        (10u64, 4u64, 0x11u8),
        (20, 2, 0x22),
        (30, 1, 0x33),
        (40, 1, 0x44),
    ] {
        cache.put(phys, stored, &vec![fill; 256]);
    }
    assert_eq!(
        cache.accounting().insertions(),
        4,
        "the fixture must hold all four"
    );
    cache.invalidate_run(12, 20);
    assert!(cache.get(10).is_none(), "an entry reaching into the run");
    assert!(cache.get(20).is_none() && cache.get(30).is_none());
    assert!(cache.get(40).is_some(), "an entry past the run stands");
    assert_eq!(cache.accounting().invalidations(), 3);
}

#[test]
fn a_replacement_at_the_same_key_keeps_the_ledger_balanced() {
    let mut cache = cache();
    cache.put(50, 2, &payload(0x22));
    cache.put(50, 2, &vec![0x33u8; 512]);
    assert_eq!(
        cache.accounting().class_bytes(ReclaimClass::TransformCache),
        512 + MAP_ENTRY_OVERHEAD
    );
    assert_eq!(
        cache.get(50).expect("retained"),
        vec![0x33u8; 512].as_slice()
    );
}

#[test]
fn purge_drops_everything_and_zeroes_the_ledger() {
    let mut cache = cache();
    cache.put(10, 1, &payload(1));
    cache.put(20, 1, &payload(2));
    cache.purge();
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(cache.get(10).is_none());
    assert!(cache.get(20).is_none());
}

#[test]
fn growth_follows_the_band_ceiling_and_moderate_drains_the_class() {
    let (source, pressure) = pressured(free_for(PressureBand::Normal));
    let mut cache =
        TransformClusterCache::new(budget(), owner(), pressure, sink()).expect("a cache");
    cache.put(10, 1, &payload(1));
    assert!(cache.get(10).is_some());

    // Mild pressure preserves the transform class to the hard limit, so
    // it goes on admitting: growth reads the same ceiling a forced shrink
    // evicts to, and a class the band keeps is one that keeps working.
    source
        .free
        .store(free_for(PressureBand::Mild), Ordering::Relaxed);
    cache.put(20, 1, &payload(2));
    assert!(cache.get(20).is_some(), "a preserved class keeps admitting");
    assert!(cache.get(10).is_some(), "existing entries are preserved");

    // Moderate pressure: the class drains to zero before `ramzip` is
    // handed anything.
    source
        .free
        .store(free_for(PressureBand::Moderate), Ordering::Relaxed);
    assert!(
        cache.get(10).is_none(),
        "moderate pressure drains the class"
    );
    assert_eq!(cache.accounting().total_bytes(), 0);
    // And it admits nothing there either, for the same reason.
    cache.put(30, 1, &payload(3));
    assert!(cache.get(30).is_none(), "a drained class admits nothing");
}

#[test]
fn a_zero_backing_admits_nothing() {
    let empty = CacheBudget::from_backing(0);
    let mut cache =
        TransformClusterCache::new(empty, owner(), unpressured(), sink()).expect("a cache");
    cache.put(10, 1, &payload(1));
    assert!(cache.get(10).is_none());
    assert!(cache.accounting().refusals() >= 1);
}

#[test]
fn a_forced_pressure_shrink_is_counted() {
    let (source, pressure) = pressured(free_for(PressureBand::Normal));
    let mut cache =
        TransformClusterCache::new(budget(), owner(), pressure, sink()).expect("a cache");
    cache.put(10, 1, &payload(1));
    assert_eq!(cache.accounting().pressure_shrinks(), 0);
    source
        .free
        .store(free_for(PressureBand::Moderate), Ordering::Relaxed);
    assert!(cache.get(10).is_none());
    assert_eq!(cache.accounting().pressure_shrinks(), 1);
}

#[test]
fn payload_and_metadata_bytes_are_accounted_separately() {
    let mut cache = cache();
    cache.put(10, 1, &payload(1));
    let acct = cache.accounting();
    let class = ReclaimClass::TransformCache;
    assert_eq!(acct.class_payload_bytes(class), 1024);
    assert_eq!(acct.class_metadata_bytes(class), MAP_ENTRY_OVERHEAD);
    assert_eq!(acct.class_bytes(class), 1024 + MAP_ENTRY_OVERHEAD);
}

#[test]
fn a_purge_counts_an_owner_teardown_drain() {
    let mut cache = cache();
    cache.put(10, 1, &payload(1));
    assert_eq!(cache.accounting().teardowns(), 0);
    cache.purge();
    assert_eq!(cache.accounting().teardowns(), 1);
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn a_detected_defect_is_counted_and_reported_once() {
    let captured = sink();
    let mut cache =
        TransformClusterCache::new(budget(), owner(), unpressured(), captured).expect("a cache");
    cache.put(10, 1, &payload(1));
    cache.poison("ledger_imbalance");
    assert_eq!(cache.accounting().failures(), 1);
    assert!(cache.accounting().teardowns() >= 1);
    assert_eq!(cache.accounting().total_bytes(), 0);
    let events = captured.snapshot();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id.0, 2001);
    // The record's field shape is closed — fixed labels and numeric
    // handles only, never plaintext or a block address payload.
    let keys: alloc::vec::Vec<&str> = events[0].fields.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["cache", "owner", "owner_id", "cause"]);
    assert_eq!(events[0].fields[0].1, "transform");
    assert_eq!(events[0].fields[1].1, "volume");
    assert_eq!(events[0].fields[2].1, "7");
    assert_eq!(events[0].fields[3].1, "ledger_imbalance");
    // An already-poisoned cache never reports again.
    cache.poison("orphan_index_slot");
    assert_eq!(captured.snapshot().len(), 1);
    assert_eq!(cache.accounting().failures(), 1);
}

#[test]
fn normal_operation_emits_no_audit_records() {
    let captured = sink();
    let mut cache =
        TransformClusterCache::new(budget(), owner(), unpressured(), captured).expect("a cache");
    cache.put(10, 1, &payload(1));
    assert!(cache.get(10).is_some());
    assert!(cache.get(99).is_none());
    cache.invalidate_run(10, 1);
    cache.purge();
    assert!(captured.snapshot().is_empty());
}

/// A retained cluster's plaintext erases itself as it is let go, on whichever
/// path lets it go — an index that would not take it included — because it is
/// a wiping buffer: this stops compiling if it becomes a plain vector again.
#[test]
fn a_retained_plaintext_erases_itself() {
    fn erases<T>(_: fn(&T) -> &WipedBuf) {}
    erases::<Entry>(|entry| &entry.plain);
}

/// Room an invalidation freed in the indexes goes back to the heap once
/// pressure rises, though the ledger it emptied is under the band's target
/// and no shrink runs.
#[test]
fn room_an_invalidation_freed_is_given_back_once_pressure_rises() {
    let (source, pressure) = pressured(free_for(PressureBand::Normal));
    let mut cache =
        TransformClusterCache::new(budget(), owner(), pressure, sink()).expect("a cache");
    cache.put(10, 1, &payload(1));
    cache.put(20, 1, &payload(2));
    cache.invalidate_run(10, 20);
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(
        cache.entries.allocated_bytes() > 0,
        "the indexes kept their room"
    );
    // Mild pressure preserves the class, so nothing here is over its target.
    source
        .free
        .store(free_for(PressureBand::Mild), Ordering::Relaxed);
    assert!(cache.get(10).is_none());
    assert_eq!(
        [cache.entries.allocated_bytes(), cache.lru.allocated_bytes()],
        [0, 0],
        "the heap has the room back"
    );
}

/// An offer the heap refuses room for is refused before anything is evicted
/// for it, so the cache is left exactly as it was.
#[test]
fn an_offer_refused_its_room_evicts_nothing_for_it() {
    let mut cache = cache();
    // Three entries fill the cache, so a fourth has to evict.
    for (phys, fill) in [(10, 1), (20, 2), (30, 3)] {
        cache.put(phys, 1, &payload(fill));
    }
    let held = cache.accounting().total_bytes();
    let evictions = cache.accounting().evictions();
    let fourth = payload(4);
    // The plaintext's copy is refused; nothing else is asked for.
    tairix_fuzzseed::meter::refusing_above(512, || cache.put(40, 1, &fourth));
    assert_eq!(
        cache.accounting().evictions(),
        evictions,
        "nothing was evicted for it"
    );
    assert_eq!(cache.accounting().total_bytes(), held);
    assert!(cache.get(40).is_none());
}

// ---------------------------------------------------------------------------
// End to end: the production cache inside a real ARXFS volume.
// ---------------------------------------------------------------------------

/// An in-memory block device for the end-to-end volume.
struct VecBlock {
    store: alloc::vec::Vec<u8>,
    block_size: u32,
    block_count: u64,
}

impl VecBlock {
    fn new(block_size: u32, block_count: u64) -> Self {
        let len = block_size as usize * usize::try_from(block_count).expect("test geometry");
        Self {
            store: vec![0u8; len],
            block_size,
            block_count,
        }
    }
}

impl Block for VecBlock {
    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        Ok(BlockGeometry {
            block_size: self.block_size,
            block_count: self.block_count,
        })
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        let start = usize::try_from(lba).map_err(|_| DriverError::LengthOutOfRange)?
            * self.block_size as usize;
        let end = start
            .checked_add(buf.len())
            .ok_or(DriverError::LengthOutOfRange)?;
        let source = self
            .store
            .get(start..end)
            .ok_or(DriverError::LengthOutOfRange)?;
        buf.copy_from_slice(source);
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
        let start = usize::try_from(lba).map_err(|_| DriverError::LengthOutOfRange)?
            * self.block_size as usize;
        let end = start
            .checked_add(buf.len())
            .ok_or(DriverError::LengthOutOfRange)?;
        let target = self
            .store
            .get_mut(start..end)
            .ok_or(DriverError::LengthOutOfRange)?;
        target.copy_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        Ok(())
    }
}

/// A deterministic stand-in for the platform RNG seam. Test scaffolding
/// only, never a production source.
struct TestEntropy {
    next: u8,
}

impl EntropySource for TestEntropy {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), DriverError> {
        for byte in out.iter_mut() {
            *byte = self.next;
            self.next = self.next.wrapping_add(1);
        }
        Ok(())
    }
}

/// Observation counters shared with the forwarding wrapper below, so
/// the production cache's behaviour stays observable after it moves
/// into the mounted volume.
#[derive(Default)]
struct SeamCounts {
    hits: AtomicU64,
    invalidations_or_purges: AtomicU64,
}

/// A transparent forwarder around the production cache, counting the
/// driver's calls through the seam.
struct Observed {
    inner: TransformClusterCache,
    counts: Arc<SeamCounts>,
}

impl tairix_drv_fs_arxfs::ClusterCache for Observed {
    fn lend(&mut self, phys: u64, read: &mut dyn FnMut(&[u8]) -> usize) -> Option<usize> {
        let served = self.inner.lend(phys, read);
        if served.is_some() {
            self.counts.hits.fetch_add(1, Ordering::Relaxed);
        }
        served
    }

    fn put(&mut self, phys: u64, stored: u64, plaintext: &[u8]) {
        self.inner.put(phys, stored, plaintext);
    }

    fn invalidate_run(&mut self, phys: u64, len: u64) {
        let before = self.inner.accounting().invalidations();
        self.inner.invalidate_run(phys, len);
        if self.inner.accounting().invalidations() > before {
            self.counts
                .invalidations_or_purges
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn purge(&mut self) {
        self.inner.purge();
        self.counts
            .invalidations_or_purges
            .fetch_add(1, Ordering::Relaxed);
    }
}

const TEST_KEY: VolumeKey = [0x5a; VOLUME_KEY_LEN];

/// A formatted in-memory volume with the production cache installed
/// behind the counting forwarder, plus the shared gauge (and its
/// source) and the seam counters.
fn cached_volume() -> (
    &'static TestSource,
    &'static MemoryPressure,
    Arc<SeamCounts>,
    ARXFS<VecBlock>,
) {
    let (source, pressure) = pressured(free_for(PressureBand::Normal));
    let counts = Arc::new(SeamCounts::default());
    let observed = Observed {
        inner: TransformClusterCache::new(
            CacheBudget::from_backing(16 * 1024 * 1024),
            ReclaimOwner::FilesystemVolume {
                volume: 0x524F_4F54,
            },
            pressure,
            sink(),
        )
        .expect("a cache"),
        counts: Arc::clone(&counts),
    };
    let fs = ARXFS::format(
        VecBlock::new(512, 256),
        32,
        Keying::Key(&TEST_KEY),
        &mut TestEntropy { next: 1 },
    )
    .expect("format")
    .with_cluster_cache(Box::new(observed));
    (source, pressure, counts, fs)
}

/// A whole-cluster payload of repeating (highly compressible) text,
/// sized from the mounted volume's own geometry.
fn compressible_cluster(len: usize) -> alloc::vec::Vec<u8> {
    let mut payload = alloc::vec::Vec::new();
    while payload.len() < len {
        payload.extend_from_slice(b"TAIRiX smartram ");
    }
    payload.truncate(len);
    payload
}

#[test]
fn the_production_cache_serves_and_invalidates_inside_a_real_volume() {
    let (source, _pressure, counts, mut fs) = cached_volume();
    let root = fs.root();
    let node = fs
        .create(
            root,
            b"c",
            NodeKind::RegularFile,
            &NodeSecurity::new(0o644, 0, 0),
        )
        .expect("create");
    // A compression cluster on a 512-byte-block volume is 16 blocks of
    // content capacity (strictly under 8 KiB), so 16 KiB of compressible
    // text is guaranteed to cover at least one whole aligned cluster.
    let generous = compressible_cluster(16 * 1024);
    assert_eq!(fs.write_at(node, 0, &generous), Ok(generous.len()));

    let mut out = vec![0u8; generous.len()];
    // First pass populates; second pass must be served from the cache.
    for _ in 0..2 {
        let mut done = 0usize;
        while done < out.len() {
            let n = fs
                .read_at(node, u64::try_from(done).expect("offset"), &mut out[done..])
                .expect("read");
            if n == 0 {
                break;
            }
            done += n;
        }
        assert_eq!(out, generous);
    }
    assert!(
        counts.hits.load(Ordering::Relaxed) > 0,
        "the second pass hit the production cache"
    );

    // Overwriting the file frees the superseded stored run: the driver
    // must have invalidated (or purged) through the seam.
    let mut second = generous.clone();
    for byte in &mut second {
        *byte = byte.wrapping_add(1);
    }
    assert_eq!(fs.write_at(node, 0, &second), Ok(second.len()));
    assert!(
        counts.invalidations_or_purges.load(Ordering::Relaxed) > 0,
        "the mutation reached the cache"
    );
    let mut back = vec![0u8; 512];
    let n = fs
        .read_at(node, 0, &mut back)
        .expect("read after overwrite");
    assert_eq!(&back[..n], &second[..n], "no stale plaintext is served");

    // Moderate pressure drains the class end to end: the next reads
    // stop hitting.
    source
        .free
        .store(free_for(PressureBand::Moderate), Ordering::Relaxed);
    let before = counts.hits.load(Ordering::Relaxed);
    let mut chunk = vec![0u8; 512];
    fs.read_at(node, 0, &mut chunk)
        .expect("read under pressure");
    fs.read_at(node, 0, &mut chunk)
        .expect("read under pressure");
    assert_eq!(
        counts.hits.load(Ordering::Relaxed),
        before,
        "moderate pressure drained the transform cache"
    );
}

#[test]
fn both_cache_layers_share_one_gauge_and_drain_before_the_ramzip_handoff() {
    // The production stack (`plans/SMARTRAM.md` SMART10): the clean
    // filesystem cache wraps the driver whose read path consults the
    // transform cache, both governed by the one boot gauge.
    let (source, pressure, counts, mut fs) = cached_volume();
    let root = fs.root();
    let file = fs
        .create(
            root,
            b"c",
            NodeKind::RegularFile,
            &NodeSecurity::new(0o644, 0, 0),
        )
        .expect("create");
    let generous = compressible_cluster(16 * 1024);
    assert_eq!(fs.write_at(file, 0, &generous), Ok(generous.len()));

    let mut cached = tairix_kernel_core::CachedFs::new(
        fs,
        CacheBudget::from_backing(16 * 1024 * 1024),
        ReclaimOwner::FilesystemVolume {
            volume: 0x524F_4F54,
        },
        pressure,
        sink(),
    )
    .expect("a cache");
    let node = cached.lookup(root, b"c").expect("lookup");

    // First small read populates both layers (a driver read that fills
    // the transform cache, a chunk copy in the filesystem cache).
    let mut out = vec![0u8; 512];
    assert_eq!(cached.read_at(node, 0, &mut out), Ok(out.len()));
    assert_eq!(&out[..], &generous[..512]);
    assert!(
        cached.accounting().class_bytes(ReclaimClass::CleanFileData) > 0,
        "the filesystem cache holds the served chunk"
    );

    // A warm repeat is served by the filesystem cache alone: the
    // transform seam sees no further traffic.
    let transform_hits = counts.hits.load(Ordering::Relaxed);
    assert_eq!(cached.read_at(node, 0, &mut out), Ok(out.len()));
    assert_eq!(&out[..], &generous[..512]);
    assert_eq!(
        counts.hits.load(Ordering::Relaxed),
        transform_hits,
        "a filesystem-cache hit never reaches the transform layer"
    );

    // Moderate pressure on the shared gauge drains both layers on
    // their own next operations, and the volume still serves correct
    // bytes straight through the driver's full transform pipeline.
    source
        .free
        .store(free_for(PressureBand::Moderate), Ordering::Relaxed);
    assert_eq!(cached.read_at(node, 0, &mut out), Ok(out.len()));
    assert_eq!(&out[..], &generous[..512]);
    assert_eq!(
        cached.accounting().class_bytes(ReclaimClass::CleanFileData),
        0,
        "moderate pressure drains the clean filesystem cache"
    );
    let drained_hits = counts.hits.load(Ordering::Relaxed);
    assert_eq!(cached.read_at(node, 0, &mut out), Ok(out.len()));
    assert_eq!(
        counts.hits.load(Ordering::Relaxed),
        drained_hits,
        "moderate pressure drained the transform cache below it"
    );
}

/// A leaked cache-admission control with the transform class disabled
/// (`cache.transform off`), its own instance so it never touches the
/// process-global control other tests rely on.
fn transform_disabled_control() -> &'static CacheControl {
    let control: &'static CacheControl = tairix_kernel_core::forever(Box::new(CacheControl::new()));
    control.set(CacheClass::Transform, tairix_kernel_core::CacheMode::Off);
    control
}

#[test]
fn a_disabled_transform_cache_admits_nothing() {
    let mut cache = cache().with_cache_control(transform_disabled_control());
    cache.put(10, 3, &payload(0xAB));
    assert!(cache.get(10).is_none(), "off admits nothing");
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(cache.accounting().refusals() >= 1);
}

#[test]
fn flipping_the_transform_switch_off_purges_the_held_clusters() {
    let control: &'static CacheControl = tairix_kernel_core::forever(Box::new(CacheControl::new()));
    let mut cache = cache().with_cache_control(control);
    cache.put(10, 3, &payload(0xAB));
    assert_eq!(
        cache.accounting().class_bytes(ReclaimClass::TransformCache),
        1024 + MAP_ENTRY_OVERHEAD
    );

    // The operator disables the class: the next operation drops (wiping)
    // the held plaintext and thereafter serves nothing from cache.
    control.set(CacheClass::Transform, tairix_kernel_core::CacheMode::Off);
    assert!(cache.get(10).is_none(), "the purge dropped it");
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(cache.accounting().teardowns() >= 1);
}

/// Regression: the driver-store server's window onto `/System` had no cache,
/// so every bundle the main mount had already decompressed was decompressed
/// again. Two mounts sharing one cache decompress a cluster once.
#[test]
fn mounts_sharing_a_cache_decompress_a_cluster_once() {
    let mut writer = ARXFS::format(
        VecBlock::new(512, 256),
        32,
        Keying::Plaintext,
        &mut TestEntropy { next: 1 },
    )
    .expect("format");
    let root = writer.root();
    let bundle = writer
        .create(
            root,
            b"bundle",
            NodeKind::RegularFile,
            &NodeSecurity::new(0o644, 0, 0),
        )
        .expect("create");
    let payload = compressible_cluster(16 * 1024);
    assert_eq!(writer.write_at(bundle, 0, &payload), Ok(payload.len()));
    let device = writer.into_block().expect("committed");
    let twin = VecBlock {
        store: device.store.clone(),
        block_size: device.block_size,
        block_count: device.block_count,
    };

    let cache = TransformClusterCache::new(
        CacheBudget::from_backing(16 * 1024 * 1024),
        owner(),
        unpressured(),
        sink(),
    )
    .expect("a cache");
    let shared = SharedClusterCache::new(cache).expect("a shared cache");
    let read_all = |fs: &mut ARXFS<VecBlock>| {
        let node = fs.lookup(fs.root(), b"bundle").expect("lookup");
        let mut out = vec![0u8; payload.len()];
        let mut done = 0;
        while done < out.len() {
            let n = fs
                .read_at(node, u64::try_from(done).expect("offset"), &mut out[done..])
                .expect("read");
            assert!(n > 0, "the read makes progress");
            done += n;
        }
        out
    };
    let mut system = ARXFS::open_read_only(device, Keying::Plaintext)
        .expect("mount")
        .with_cluster_cache(Box::new(shared.clone()));
    let mut window = ARXFS::open_read_only(twin, Keying::Plaintext)
        .expect("mount")
        .with_cluster_cache(Box::new(shared.clone()));

    assert_eq!(read_all(&mut system), payload);
    let (hits, misses) = {
        let cache = shared.0.lock();
        (cache.accounting().hits(), cache.accounting().misses())
    };
    assert!(misses > 0, "the first mount decompressed the clusters");
    assert_eq!(read_all(&mut window), payload);
    let cache = shared.0.lock();
    assert_eq!(
        cache.accounting().misses(),
        misses,
        "the second mount decompressed nothing"
    );
    assert!(cache.accounting().hits() > hits);
}

/// However far an offer's admission gets before the heap refuses it, the
/// cache holds only what it charged, and the offer is kept once granted.
#[test]
fn an_offer_the_heap_cannot_index_is_not_kept() {
    let mut cache = cache();
    let plain = payload(0xAB);
    let mut granted = 0;
    loop {
        cache.purge();
        tairix_fuzzseed::meter::refusing_after(granted, || cache.put(10, 3, &plain));
        assert_eq!(cache.entries.len(), cache.lru.len());
        assert_eq!(
            cache.accounting().class_bytes(ReclaimClass::TransformCache),
            cache.entries.len() * (plain.len() + MAP_ENTRY_OVERHEAD)
        );
        if !cache.entries.is_empty() {
            break;
        }
        granted += 1;
        assert!(granted < 8, "the offer was never kept");
    }
    assert!(granted >= 2, "the copy and an index were each refused");
    assert_eq!(cache.get(10), Some(plain.as_slice()));
}

/// A cache, or the cell its mounts share it through, that the heap refuses is
/// refused for memory rather than aborting the kernel.
#[test]
fn a_cache_the_heap_refuses_is_out_of_memory() {
    let (pressure, captured) = (unpressured(), sink());
    let refused = tairix_fuzzseed::meter::refusing_above(0, || {
        TransformClusterCache::new(budget(), owner(), pressure, captured).err()
    });
    assert_eq!(refused, Some(DriverError::OutOfMemory));
    let held = cache();
    let shared = tairix_fuzzseed::meter::refusing_above(0, || SharedClusterCache::new(held).err());
    assert_eq!(shared, Some(DriverError::OutOfMemory));
}
