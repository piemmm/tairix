//! Host tests for the whole-disk block cache (`plans/SMARTRAM.md`
//! SMART11): classification, hit/miss accounting, write-through
//! coherence, discard and failed-write invalidation, sensitive-class
//! scrubbing, pages held in part, budget-bounded admission of a wide read, LRU eviction
//! with hysteresis, pressure-band enforcement, fail-closed poisoning,
//! and secret wiping.

use super::*;

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use tairix_kernel_core::test_cache::{counted_ram, promise_all_but};
use tairix_reclaim::{FreeMemorySource, PressureBand};

/// The test gauge's backing size (1 GiB), so the band watermarks land
/// on readable byte counts.
const TEST_TOTAL: usize = 1 << 30;

/// A controllable memory reading backing a test pressure gauge, counting
/// how often it was read: in production this reading is the physical
/// frame allocator's free-frame count, so every read takes the global
/// frame-allocator lock and the *count per request* is the cost the
/// cache is held to.
struct TestSource {
    free: AtomicUsize,
    readings: AtomicUsize,
}

impl TestSource {
    /// How often the gauge has read this source.
    fn readings(&self) -> usize {
        self.readings.load(Ordering::Relaxed)
    }
}

impl FreeMemorySource for TestSource {
    fn free_bytes(&self) -> usize {
        self.readings.fetch_add(1, Ordering::Relaxed);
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
        readings: AtomicUsize::new(0),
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

/// A test budget of 32 KiB, 24 KiB its low watermark: room for
/// [`BUDGET_PAGES`] pages, and five once it has evicted down.
fn budget() -> CacheBudget {
    CacheBudget::from_backing(512 * 1024)
}

/// The pages [`budget`] holds.
const BUDGET_PAGES: u64 = 7;

/// A leaked capturing sink for the cache's audit records.
fn sink() -> &'static tairix_kernel_core::test_sink::TestSink {
    tairix_kernel_core::forever(Box::new(tairix_kernel_core::test_sink::TestSink::new()))
}

/// The test device block size.
const BS: u32 = 512;

/// The blocks of one page of the test disk.
const PER_PAGE: u64 = (PAGE_SIZE / BS as usize) as u64;

/// The first block of the `page`th page read alone, each a page from the next, so
/// that none reads on from another.
const fn apart(page: u64) -> u64 {
    2 * page * PER_PAGE
}

/// Read the first block of page [`apart`] `page`: pages read this way in any order
/// are single random reads.
fn read_page<B: Block>(cache: &mut BlockCache<B>, page: u64) -> Result<Vec<u8>, DriverError> {
    let mut buf = block_of(0);
    cache.read_blocks(apart(page), &mut buf).map(|()| buf)
}

/// The shared backing a test disk and its observer both hold: the byte
/// store plus operation counters, so a test can count device reads and
/// corrupt the underlying bytes to prove a hit never reaches the
/// device.
struct Store {
    data: Vec<u8>,
    reads: u64,
    /// Bytes the device was asked for, so a test can tell a wider
    /// speculative read from the same *number* of narrower ones.
    bytes_read: usize,
    writes: u64,
    flushes: u64,
    discards: Vec<(u64, u64)>,
    fail_writes: bool,
}

/// An in-memory whole-disk device over a shared [`Store`].
struct MemDisk {
    store: Rc<RefCell<Store>>,
    geo: BlockGeometry,
}

impl MemDisk {
    fn with_geometry(block_size: u32, block_count: u64) -> (Rc<RefCell<Store>>, Self) {
        let len = block_size as usize * usize::try_from(block_count).expect("test geometry");
        let store = Rc::new(RefCell::new(Store {
            data: (0..len)
                .map(|i| u8::try_from(i % 251).expect("bounded by the modulus"))
                .collect(),
            reads: 0,
            bytes_read: 0,
            writes: 0,
            flushes: 0,
            discards: Vec::new(),
            fail_writes: false,
        }));
        let disk = Self {
            store: Rc::clone(&store),
            geo: BlockGeometry {
                block_size,
                block_count,
            },
        };
        (store, disk)
    }

    fn new() -> (Rc<RefCell<Store>>, Self) {
        Self::with_geometry(BS, 128)
    }

    fn span(&self, lba: u64, len: usize) -> Result<usize, DriverError> {
        let bs = self.geo.block_size as usize;
        if len == 0 || !len.is_multiple_of(bs) {
            return Err(DriverError::BufferTooSmall);
        }
        let blocks = (len / bs) as u64;
        if lba.saturating_add(blocks) > self.geo.block_count {
            return Err(DriverError::LengthOutOfRange);
        }
        let start = usize::try_from(lba).map_err(|_| DriverError::LengthOutOfRange)? * bs;
        Ok(start)
    }
}

impl Block for MemDisk {
    fn medium(&self) -> Option<BlkMedium> {
        Some(BlkMedium::of_transport(
            tairix_abi::blkio::BlkTransport::Ata,
        ))
    }

    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        Ok(self.geo)
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        let start = self.span(lba, buf.len())?;
        let mut store = self.store.borrow_mut();
        store.reads += 1;
        store.bytes_read += buf.len();
        buf.copy_from_slice(&store.data[start..start + buf.len()]);
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
        let start = self.span(lba, buf.len())?;
        let mut store = self.store.borrow_mut();
        if store.fail_writes {
            return Err(DriverError::DeviceFault);
        }
        store.writes += 1;
        let at = start;
        store.data[at..at + buf.len()].copy_from_slice(buf);
        Ok(())
    }

    fn discard_capability(&self) -> Result<DiscardCapability, DriverError> {
        Ok(DiscardCapability {
            supported: true,
            granularity_blocks: 1,
            max_blocks_per_request: 0,
        })
    }

    fn discard(&mut self, lba: u64, blocks: u64) -> Result<(), DriverError> {
        if lba.saturating_add(blocks) > self.geo.block_count {
            return Err(DriverError::LengthOutOfRange);
        }
        self.store.borrow_mut().discards.push((lba, blocks));
        Ok(())
    }

    fn device_health(&self) -> Result<DeviceHealth, DriverError> {
        Ok(DeviceHealth::Unavailable)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        self.store.borrow_mut().flushes += 1;
        Ok(())
    }
}

/// A cache over a fresh test disk at normal pressure, plus the shared
/// store observer.
fn cached() -> (Rc<RefCell<Store>>, BlockCache<MemDisk>) {
    let (store, disk) = MemDisk::new();
    let cache = BlockCache::new(disk, BOOT_DISK_OWNER, budget(), unpressured(), sink())
        .expect("geometry queried");
    (store, cache)
}

#[test]
fn the_cache_reports_the_medium_of_the_disk_it_caches() {
    let (_store, cache) = cached();
    assert_eq!(
        cache.medium(),
        Some(BlkMedium::of_transport(
            tairix_abi::blkio::BlkTransport::Ata
        ))
    );
}

/// One block of recognisable bytes.
fn block_of(fill: u8) -> Vec<u8> {
    vec![fill; BS as usize]
}

/// A budget large enough to retain every block a readahead test streams,
/// so it observes the coalescing effect rather than the eviction gate the
/// small [`budget`] exercises elsewhere.
fn roomy_budget() -> CacheBudget {
    CacheBudget::from_backing(64 * 1024 * 1024)
}

/// A cache over a 256-block test disk with a roomy budget: the fixture
/// the readahead tests stream a long sequential run through.
fn roomy_cached() -> (Rc<RefCell<Store>>, BlockCache<MemDisk>) {
    let (store, disk) = MemDisk::with_geometry(BS, 256);
    let cache = BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), unpressured(), sink())
        .expect("geometry queried");
    (store, cache)
}

#[test]
fn classification_admits_and_charges_the_block_device_subsystem() {
    let (_store, cache) = cached();
    assert_eq!(
        cache.owner(),
        Some(ReclaimOwner::KernelSubsystem(BOOT_DISK_OWNER))
    );
}

/// A disk's cache is listed as it is made, so its blocks are taken back while
/// nothing reads the disk.
#[test]
fn an_idle_disks_blocks_are_taken_back() {
    let frames = counted_ram(4096);
    let stats = MemStats::new();
    stats.system_pressure(frames);
    let (_store, disk) = MemDisk::new();
    let mut cache = BlockCache::for_disk(disk, BOOT_DISK_OWNER, &stats, unpressured(), sink())
        .expect("geometry queried");
    cache.read_blocks(0, &mut block_of(0)).expect("read");
    assert!(cache.accounting().total_bytes() > 0);
    promise_all_but(frames, 0);
    stats.settle_caches();
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn a_miss_reads_the_device_and_a_hit_never_does() {
    let (store, mut cache) = cached();
    let mut first = block_of(0);
    cache.read_blocks(3, &mut first).unwrap();
    assert_eq!(store.borrow().reads, 1);
    assert_eq!(cache.accounting().misses(), 1);

    // Corrupt the underlying store: a hit must still serve the bytes
    // the cache retained, proving the device is never touched.
    store.borrow_mut().data[3 * BS as usize] ^= 0xFF;
    let mut second = block_of(0);
    cache.read_blocks(3, &mut second).unwrap();
    assert_eq!(store.borrow().reads, 1, "the hit issued no device read");
    assert_eq!(second, first);
    assert_eq!(cache.accounting().hits(), 1);
    assert_eq!(
        cache.accounting().class_bytes(ReclaimClass::CleanFileData),
        PAGE_COST
    );
}

#[test]
fn a_multi_block_read_is_served_only_when_fully_cached() {
    let (store, mut cache) = cached();
    let last = PER_PAGE - 1;
    let mut one = block_of(0);
    cache.read_blocks(last, &mut one).unwrap();
    assert_eq!(store.borrow().reads, 1);

    // The page after it is uncached, so a span reaching into it reads the
    // device again, in one call, and both blocks are then retained.
    let mut two = vec![0u8; 2 * BS as usize];
    cache.read_blocks(last, &mut two).unwrap();
    assert_eq!(store.borrow().reads, 2);

    // Now fully cached: the same span is a single hit.
    let mut three = vec![0u8; 2 * BS as usize];
    cache.read_blocks(last, &mut three).unwrap();
    assert_eq!(store.borrow().reads, 2, "the full span hit issued no read");
    assert_eq!(three, two);
}

#[test]
fn a_write_through_updates_the_device_and_the_cached_copy() {
    let (store, mut cache) = cached();
    let mut old = block_of(0);
    cache.read_blocks(7, &mut old).unwrap();

    let fresh = block_of(0x5A);
    cache.write_blocks(7, &fresh).unwrap();
    assert_eq!(store.borrow().writes, 1, "the write reached the device");
    let at = 7 * BS as usize;
    assert_eq!(&store.borrow().data[at..at + BS as usize], &fresh[..]);

    // The cached copy was refreshed in place: the read-after-write is
    // served from cache with the new bytes.
    let reads_before = store.borrow().reads;
    let mut back = block_of(0);
    cache.read_blocks(7, &mut back).unwrap();
    assert_eq!(store.borrow().reads, reads_before);
    assert_eq!(back, fresh);
}

#[test]
fn a_write_admits_nothing_new() {
    let (_store, mut cache) = cached();
    cache.write_blocks(9, &block_of(0x11)).unwrap();
    assert_eq!(
        cache.accounting().total_bytes(),
        0,
        "a write is not a read prediction"
    );
}

#[test]
fn a_failed_write_invalidates_the_range() {
    let (store, mut cache) = cached();
    let mut old = block_of(0);
    cache.read_blocks(7, &mut old).unwrap();

    store.borrow_mut().fail_writes = true;
    assert_eq!(
        cache.write_blocks(7, &block_of(0x77)),
        Err(DriverError::DeviceFault)
    );
    assert_eq!(cache.accounting().invalidations(), 1);
    store.borrow_mut().fail_writes = false;

    // The next read goes back to the device: the cache no longer
    // vouches for a range whose device state is unknown.
    let reads_before = store.borrow().reads;
    let mut back = block_of(0);
    cache.read_blocks(7, &mut back).unwrap();
    assert_eq!(store.borrow().reads, reads_before + 1);
}

#[test]
fn a_discard_invalidates_its_range_and_is_forwarded() {
    let (store, mut cache) = cached();
    read_page(&mut cache, 1).unwrap();
    assert_eq!(cache.accounting().total_bytes(), PAGE_COST);

    cache.discard(apart(1), PER_PAGE).unwrap();
    assert_eq!(store.borrow().discards.as_slice(), &[(apart(1), PER_PAGE)]);
    assert_eq!(cache.accounting().invalidations(), 1);
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn a_sensitive_read_bypasses_the_cache_and_scrubs_the_range() {
    let (store, mut cache) = cached();
    let mut plain = block_of(0);
    cache.read_blocks(5, &mut plain).unwrap();
    assert_eq!(cache.accounting().total_bytes(), PAGE_COST);

    // The sensitive read reaches the device and lets the cached copy go: no
    // block a key slot lives in is ever retained.
    let mut secret = block_of(0);
    cache
        .read_blocks_with_class(5, &mut secret, BufferClass::Sensitive)
        .unwrap();
    assert_eq!(store.borrow().reads, 2);
    assert_eq!(cache.accounting().invalidations(), 1);
    assert_eq!(kept_page(&cache, 5, |page| page.held >> 5 & 1), Some(0));

    // And it admitted nothing: the next plain read is a device read.
    let mut again = block_of(0);
    cache.read_blocks(5, &mut again).unwrap();
    assert_eq!(store.borrow().reads, 3);
}

#[test]
fn a_sensitive_write_is_never_retained() {
    let (store, mut cache) = cached();
    let mut plain = block_of(0);
    cache.read_blocks(6, &mut plain).unwrap();

    cache
        .write_blocks_with_class(6, &block_of(0x99), BufferClass::Sensitive)
        .unwrap();
    assert_eq!(store.borrow().writes, 1, "the write reached the device");
    assert_eq!(
        kept_page(&cache, 6, |page| page.held >> 6 & 1),
        Some(0),
        "no copy is retained"
    );

    // The next read is served from the device, seeing the new bytes.
    let mut back = block_of(0);
    cache.read_blocks(6, &mut back).unwrap();
    assert_eq!(back, block_of(0x99));
}

#[test]
fn a_non_sensitive_classified_read_is_cached_like_a_plain_one() {
    let (store, mut cache) = cached();
    let mut buf = block_of(0);
    cache
        .read_blocks_with_class(8, &mut buf, BufferClass::NonSensitive)
        .unwrap();
    assert_eq!(cache.accounting().total_bytes(), PAGE_COST);
    let mut again = block_of(0);
    cache
        .read_blocks_with_class(8, &mut again, BufferClass::NonSensitive)
        .unwrap();
    assert_eq!(store.borrow().reads, 1, "the second read was a hit");
}

#[test]
fn a_read_the_budget_could_not_hold_streams_through_uncached() {
    // The only size rule left: a request wider than the watermark the
    // cache evicts down to would flush everything else to hold itself,
    // so it streams through instead. The bound follows the budget.
    let (store, mut cache) = cached();
    let blocks = budget().low() / BS as usize + 1;
    let mut bulk = vec![0u8; blocks * BS as usize];
    cache.read_blocks(0, &mut bulk).unwrap();
    assert_eq!(store.borrow().reads, 1);
    assert_eq!(
        cache.accounting().total_bytes(),
        0,
        "a load the budget cannot hold must not flush the working set"
    );
}

#[test]
fn a_wide_read_the_budget_holds_is_retained_and_repeats_from_the_cache() {
    // The regression: a filesystem that coalesces its reads into whole
    // contiguous runs (`tairix-drv-fs-arxfs`'s 64 KiB run window) is
    // exactly the caller whose repeat must come from RAM. Request size
    // decides how a miss is fetched, never whether the bytes are kept.
    let (store, mut cache) = roomy_cached();
    let blocks = 64 * 1024 / BS as usize;
    let mut run = vec![0u8; blocks * BS as usize];
    cache.read_blocks(0, &mut run).unwrap();
    assert_eq!(
        store.borrow().reads,
        1,
        "one device request fetched the whole run"
    );
    assert_eq!(
        cache.accounting().total_bytes(),
        blocks * BS as usize / PAGE_SIZE * PAGE_COST,
        "every block of the run is retained"
    );

    let mut again = vec![0u8; blocks * BS as usize];
    cache.read_blocks(0, &mut again).unwrap();
    assert_eq!(
        store.borrow().reads,
        1,
        "the repeated run never reached the device"
    );
    assert_eq!(again, run, "and answered exactly the same bytes");
}

#[test]
fn one_request_takes_one_pressure_reading_however_many_blocks_it_retains() {
    // The regression: `populate` asked the gauge per *device block*, and
    // the gauge's reading is the physical frame allocator's free-frame
    // count — so a 128-block coalesced read took the global
    // frame-allocator lock 257 times (one per `enforce_pressure`, two per
    // block for the band and the reserve test) to answer a question that
    // cannot change inside one request. One reading per request, drawn
    // down per block, is both cheaper and the stricter bound.
    let (source, pressure) = pressured(TEST_TOTAL / 2);
    let (store, disk) = MemDisk::with_geometry(BS, 256);
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), pressure, sink())
        .expect("geometry queried");

    let blocks = 128;
    let before = source.readings();
    let mut run = vec![0u8; blocks * BS as usize];
    cache.read_blocks(0, &mut run).unwrap();
    assert_eq!(store.borrow().reads, 1, "one device request for the run");
    assert_eq!(
        cache.accounting().total_bytes(),
        blocks * BS as usize / PAGE_SIZE * PAGE_COST,
        "every block of the run is retained"
    );
    assert_eq!(
        source.readings() - before,
        1,
        "the whole run is admitted from one gauge reading"
    );

    // A hit costs the same one reading, and a write — which admits
    // nothing — costs one too.
    let hit = source.readings();
    cache.read_blocks(0, &mut run).unwrap();
    assert_eq!(source.readings() - hit, 1, "a served hit reads once");
    let write = source.readings();
    cache.write_blocks(0, &run).unwrap();
    assert_eq!(source.readings() - write, 1, "a write reads once");
}

/// A disk whose every operation first lets `meanwhile` run, as other tasks do
/// while a real one is waited on.
struct Waiting<F: FnMut()> {
    disk: MemDisk,
    meanwhile: F,
}

impl<F: FnMut()> Block for Waiting<F> {
    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        self.disk.geometry()
    }
    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        (self.meanwhile)();
        self.disk.read_blocks(lba, buf)
    }
    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), DriverError> {
        (self.meanwhile)();
        self.disk.write_blocks(lba, buf)
    }
    fn flush(&mut self) -> Result<(), DriverError> {
        (self.meanwhile)();
        self.disk.flush()
    }
    fn discard_capability(&self) -> Result<DiscardCapability, DriverError> {
        self.disk.discard_capability()
    }
    fn discard(&mut self, lba: u64, blocks: u64) -> Result<(), DriverError> {
        (self.meanwhile)();
        self.disk.discard(lba, blocks)
    }
}

/// Memory can be taken from the cache of a disk that is being waited on: no
/// operation holds what is kept while the device works, and what goes
/// meanwhile is only a miss.
///
/// Regression: the blocks lay behind the lock held across every device
/// operation, so none could be had while the disk was slow, or failing, and a
/// removed disk's stayed for as long as an operation on it hung.
#[test]
fn memory_can_be_taken_back_while_the_disk_is_waited_on() {
    let cell: Rc<RefCell<Option<CachedBlocks>>> = Rc::default();
    let taken = Rc::new(RefCell::new(0));
    let far = NEAR + PER_STRETCH;
    let (_store, disk) = MemDisk::with_geometry(BS, 2 * far);
    let waiting = Waiting {
        disk,
        meanwhile: {
            let (cell, taken) = (Rc::clone(&cell), Rc::clone(&taken));
            move || {
                if let Some(blocks) = cell.borrow().as_ref() {
                    assert!(blocks.forget_all(), "held while the disk is waited on");
                    *taken.borrow_mut() += 1;
                }
            }
        },
    };
    let mut cache = BlockCache::new(
        waiting,
        BOOT_DISK_OWNER,
        roomy_budget(),
        unpressured(),
        sink(),
    )
    .unwrap();
    *cell.borrow_mut() = Some(cache.cached_blocks());
    let mut buf = block_of(0);
    // Single reads, one that reads on from another and so ahead, a sensitive
    // one, a write over what is kept, a discard and a flush.
    for lba in [8, far + 20, far + 24] {
        cache.read_blocks(lba, &mut buf).unwrap();
    }
    cache
        .read_blocks_with_class(far + 24, &mut buf, BufferClass::Sensitive)
        .unwrap();
    cache.write_blocks(8, &block_of(7)).unwrap();
    cache.discard(far + 24, 1).unwrap();
    cache.flush().unwrap();
    assert_eq!(*taken.borrow(), 7, "every operation went to the disk");
    cache.read_blocks(8, &mut buf).unwrap();
    assert_eq!(
        buf,
        block_of(7),
        "read back from the disk, not a stale copy"
    );
    let stretch = (1 << STRETCH_SHIFT) / PAGE_SIZE * PAGE_COST;
    assert_eq!(cache.accounting().total_bytes(), stretch, "what it brought");
}

/// What a request was allowed to keep before it waited for the disk stands
/// only while the pressure band does.
#[test]
fn a_band_that_deepens_while_the_disk_is_waited_on_bounds_what_is_kept() {
    let (gauge_source, pressure) = pressured(free_for(PressureBand::Normal));
    let (_store, disk) = MemDisk::with_geometry(BS, 256);
    let waiting = Waiting {
        disk,
        meanwhile: || {
            let free = free_for(PressureBand::Moderate);
            gauge_source.free.store(free, Ordering::Relaxed);
            pressure.sample();
        },
    };
    let mut cache =
        BlockCache::new(waiting, BOOT_DISK_OWNER, roomy_budget(), pressure, sink()).unwrap();
    let mut run = vec![0u8; 16 * BS as usize];
    cache.read_blocks(0, &mut run).unwrap();
    assert_eq!(
        cache.accounting().total_bytes(),
        0,
        "moderate pressure keeps no clean data"
    );
}

#[test]
fn a_cache_that_can_retain_nothing_does_not_speculate() {
    // Readahead exists so the *next* read comes from RAM. With nothing
    // admissible — here the operator has switched the block class off — the
    // prefetched blocks are discarded as fast as they arrive, so the wider
    // device read is pure waste and must not be issued.
    let control: &'static CacheControl = tairix_kernel_core::forever(Box::new(CacheControl::new()));
    let (store, disk) = MemDisk::with_geometry(BS, 256);
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), unpressured(), sink())
        .expect("geometry queried")
        .with_cache_control(control);

    // Enabled: a read that goes on from the one before opens a window, so it
    // fetches more than the page it was asked for a block of.
    let mut one = block_of(0);
    cache.read_blocks(0, &mut one).unwrap();
    cache.read_blocks(PER_PAGE, &mut one).unwrap();
    let admitted = cache.accounting().total_bytes();
    assert!(
        admitted > 2 * PAGE_COST,
        "the second read prefetched a window"
    );

    // Off: the same sequential pattern must read exactly what was asked.
    control.set(CacheClass::Block, tairix_kernel_core::CacheMode::Off);
    let before = store.borrow().bytes_read;
    cache.read_blocks(10, &mut one).unwrap();
    cache.read_blocks(11, &mut one).unwrap();
    assert_eq!(
        store.borrow().bytes_read - before,
        2 * BS as usize,
        "a cache that retains nothing reads exactly the requested blocks"
    );
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn an_unaligned_request_takes_the_device_error_surface() {
    let (_store, mut cache) = cached();
    let mut tiny = [0u8; 8];
    assert_eq!(
        cache.read_blocks(0, &mut tiny),
        Err(DriverError::BufferTooSmall)
    );
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn eviction_takes_the_least_recently_used_page_first() {
    let (store, mut cache) = cached();
    for page in 0..BUDGET_PAGES {
        read_page(&mut cache, page).unwrap();
    }
    assert_eq!(cache.accounting().evictions(), 0, "they all fit");
    // Touch page 0 so recency, not insertion order, decides.
    read_page(&mut cache, 0).unwrap();

    read_page(&mut cache, BUDGET_PAGES).unwrap();
    assert!(cache.accounting().evictions() >= 1);
    assert!(
        cache.accounting().total_bytes() <= budget().hard(),
        "the ledger respects the hard limit"
    );

    // Page 1 (the least recently used) went; page 0 survived.
    let reads_before = store.borrow().reads;
    read_page(&mut cache, 0).unwrap();
    assert_eq!(store.borrow().reads, reads_before, "the touched page held");
    read_page(&mut cache, 1).unwrap();
    assert_eq!(
        store.borrow().reads,
        reads_before + 1,
        "the least recently used page was evicted"
    );
}

#[test]
fn growth_follows_the_band_ceiling_and_moderate_drains_the_class() {
    let (gauge_source, pressure) = pressured(free_for(PressureBand::Normal));
    let (store, disk) = MemDisk::new();
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, budget(), pressure, sink()).unwrap();
    let mut buf = block_of(0);
    cache.read_blocks(0, &mut buf).unwrap();
    assert_eq!(cache.accounting().total_bytes(), PAGE_COST);

    // Mild pressure begins reclaiming clean file data rather than
    // stopping it: the class may hold its low watermark, so a read under
    // that watermark is still cached and the resident block held.
    gauge_source
        .free
        .store(free_for(PressureBand::Mild), Ordering::Relaxed);
    read_page(&mut cache, 1).unwrap();
    assert_eq!(cache.accounting().refusals(), 0, "growth to the watermark");
    assert!(cache.accounting().total_bytes() <= budget().low());
    let reads_before = store.borrow().reads;
    cache.read_blocks(0, &mut buf).unwrap();
    assert_eq!(
        store.borrow().reads,
        reads_before,
        "the resident block held"
    );

    // Moderate pressure: the clean-file class drains to zero before
    // `ramzip` is handed anything, while the device keeps serving.
    gauge_source
        .free
        .store(free_for(PressureBand::Moderate), Ordering::Relaxed);
    cache.read_blocks(0, &mut buf).unwrap();
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(cache.accounting().pressure_shrinks() >= 1);
    // A drained class admits nothing there either.
    read_page(&mut cache, 2).unwrap();
    assert_eq!(cache.accounting().total_bytes(), 0);

    // Recovery: normal pressure admits growth again.
    gauge_source
        .free
        .store(free_for(PressureBand::Normal), Ordering::Relaxed);
    cache.read_blocks(0, &mut buf).unwrap();
    assert_eq!(cache.accounting().total_bytes(), PAGE_COST);
}

#[test]
fn mild_pressure_shrinks_a_full_cache_to_the_low_watermark() {
    let (gauge_source, pressure) = pressured(free_for(PressureBand::Normal));
    let (_store, disk) = MemDisk::new();
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, budget(), pressure, sink()).unwrap();
    for page in 0..BUDGET_PAGES {
        read_page(&mut cache, page).unwrap();
    }
    assert!(cache.accounting().total_bytes() > budget().low());

    gauge_source
        .free
        .store(free_for(PressureBand::Mild), Ordering::Relaxed);
    read_page(&mut cache, 0).unwrap();
    assert!(
        cache.accounting().total_bytes() <= budget().low(),
        "mild pressure shrinks the class to the low watermark"
    );
    assert!(cache.accounting().pressure_shrinks() >= 1);
}

#[test]
fn a_zero_backing_admits_nothing_but_still_serves() {
    let (store, disk) = MemDisk::new();
    let mut cache = BlockCache::new(
        disk,
        BOOT_DISK_OWNER,
        CacheBudget::from_backing(0),
        unpressured(),
        sink(),
    )
    .unwrap();
    let mut buf = block_of(0);
    cache.read_blocks(2, &mut buf).unwrap();
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(cache.accounting().refusals() >= 1);
    let at = 2 * BS as usize;
    assert_eq!(&buf[..], &store.borrow().data[at..at + BS as usize]);
}

#[test]
fn an_uncacheable_geometry_poisons_but_the_device_still_serves() {
    let captured = sink();
    let (store, disk) = MemDisk::with_geometry(8192, 8);
    let mut cache =
        BlockCache::new(disk, BOOT_DISK_OWNER, budget(), unpressured(), captured).unwrap();
    let mut buf = vec![0u8; 8192];
    cache.read_blocks(1, &mut buf).unwrap();
    assert_eq!(store.borrow().reads, 1);
    assert_eq!(cache.accounting().total_bytes(), 0);
    let events = captured.snapshot();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id.0, 2001);
    assert_eq!(events[0].fields[3].1, "uncacheable_geometry");
}

#[test]
fn a_geometry_fault_refuses_to_wrap_the_device() {
    struct FaultyGeometry;
    impl Block for FaultyGeometry {
        fn geometry(&self) -> Result<BlockGeometry, DriverError> {
            Err(DriverError::DeviceFault)
        }
        fn read_blocks(&mut self, _: u64, _: &mut [u8]) -> Result<(), DriverError> {
            Err(DriverError::Unsupported)
        }
        fn write_blocks(&mut self, _: u64, _: &[u8]) -> Result<(), DriverError> {
            Err(DriverError::Unsupported)
        }
        fn flush(&mut self) -> Result<(), DriverError> {
            Err(DriverError::Unsupported)
        }
    }
    assert_eq!(
        BlockCache::new(
            FaultyGeometry,
            BOOT_DISK_OWNER,
            budget(),
            unpressured(),
            sink()
        )
        .err(),
        Some(DriverError::DeviceFault)
    );
}

#[test]
fn flush_is_forwarded_to_the_device() {
    // The cache is write-through, so a flush is a pure durability barrier:
    // it must reach the device, never be swallowed by the wrapper.
    let (store, mut cache) = cached();
    assert_eq!(store.borrow().flushes, 0);
    cache.flush().expect("flush");
    assert_eq!(
        store.borrow().flushes,
        1,
        "the block cache forwards flush to the backing device"
    );
}

#[test]
fn geometry_capability_and_health_are_forwarded() {
    let (_store, cache) = cached();
    let geo = Block::geometry(&cache).unwrap();
    assert_eq!(geo.block_size, BS);
    assert_eq!(geo.block_count, 128);
    assert!(cache.discard_capability().unwrap().supported);
    assert!(matches!(
        cache.device_health().unwrap(),
        DeviceHealth::Unavailable
    ));
}

#[test]
fn payload_and_metadata_bytes_are_accounted_separately() {
    let (_store, mut cache) = cached();
    let mut buf = block_of(0);
    cache.read_blocks(0, &mut buf).unwrap();
    let acct = cache.accounting();
    let class = ReclaimClass::CleanFileData;
    assert_eq!(acct.class_payload_bytes(class), PAGE_SIZE);
    assert_eq!(acct.class_metadata_bytes(class), MAP_ENTRY_OVERHEAD);
    assert_eq!(acct.class_bytes(class), PAGE_COST);
}

#[test]
fn a_detected_defect_is_counted_and_reported_once() {
    let captured = sink();
    let (store, disk) = MemDisk::new();
    let mut cache =
        BlockCache::new(disk, BOOT_DISK_OWNER, budget(), unpressured(), captured).unwrap();
    let mut buf = block_of(0);
    cache.read_blocks(0, &mut buf).unwrap();
    cache.kept.0.lock().poison("ledger_imbalance");
    assert_eq!(cache.accounting().failures(), 1);
    assert!(cache.accounting().teardowns() >= 1);
    assert_eq!(cache.accounting().total_bytes(), 0);
    let events = captured.snapshot();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id.0, 2001);
    // The record's field shape is closed — fixed labels and numeric
    // handles only, never plaintext or a block address payload.
    let keys: Vec<&str> = events[0].fields.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["cache", "owner", "owner_id", "cause"]);
    assert_eq!(events[0].fields[0].1, "block");
    assert_eq!(events[0].fields[1].1, BOOT_DISK_OWNER);
    assert_eq!(events[0].fields[2].1, "0");
    assert_eq!(events[0].fields[3].1, "ledger_imbalance");
    // An already-poisoned cache never reports again, and still serves.
    cache.kept.0.lock().poison("orphan_index_slot");
    assert_eq!(captured.snapshot().len(), 1);
    let reads_before = store.borrow().reads;
    cache.read_blocks(0, &mut buf).unwrap();
    assert_eq!(store.borrow().reads, reads_before + 1);
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn normal_operation_emits_no_audit_records() {
    let captured = sink();
    let (_store, disk) = MemDisk::new();
    let mut cache =
        BlockCache::new(disk, BOOT_DISK_OWNER, budget(), unpressured(), captured).unwrap();
    let mut buf = block_of(0);
    cache.read_blocks(0, &mut buf).unwrap();
    cache.read_blocks(0, &mut buf).unwrap();
    cache.write_blocks(0, &block_of(1)).unwrap();
    cache.discard(0, 1).unwrap();
    assert!(captured.snapshot().is_empty());
}

/// A retained page erases itself as it is let go, on whichever path lets it
/// go — an index that would not take it included — because it is a wiping
/// buffer: this stops compiling if it becomes a plain vector again.
#[test]
fn a_retained_page_erases_itself() {
    fn erases<T>(_: fn(&T) -> &WipedBuf) {}
    erases::<Page>(|page| &page.data);
}

/// What is kept of the page `lba` lies in.
fn kept_page<B: Block, T>(
    cache: &BlockCache<B>,
    lba: u64,
    look: impl FnOnce(&Page) -> T,
) -> Option<T> {
    let kept = cache.kept.0.lock();
    kept.entries.get(&kept.paging.page_of(lba)).map(look)
}

/// Blocks of a page read one by one share the one page it costs, and none is
/// served before it has been read. The disk reads a block at a time, so nothing
/// more than was asked is read with it.
#[test]
fn a_page_costs_once_and_serves_only_the_blocks_read() {
    let (store, disk) = SingleBlockOnly::of(PER_PAGE);
    let mut cache =
        BlockCache::new(disk, BOOT_DISK_OWNER, budget(), unpressured(), sink()).unwrap();
    let on_disk = store.borrow().data.clone();
    for (read, lba) in (0..PER_PAGE).rev().enumerate() {
        let mut buf = block_of(0);
        cache.read_blocks(lba, &mut buf).unwrap();
        assert_eq!(store.borrow().reads, read as u64 + 1, "block {lba} missed");
        assert_eq!(cache.accounting().total_bytes(), PAGE_COST);
    }
    let mut page = vec![0u8; PAGE_SIZE];
    cache.read_blocks(0, &mut page).unwrap();
    assert_eq!(store.borrow().reads, PER_PAGE, "all of it is held now");
    assert_eq!(page, on_disk[..PAGE_SIZE]);
    // A page of memory of its own, which goes back to the machine whole.
    assert_eq!(
        kept_page(&cache, 0, |page| page.data.len()),
        Some(PAGE_SIZE)
    );
}

/// A page more of which is read is a page in use: filling it in pieces keeps
/// it from being the first to go.
#[test]
fn a_page_being_filled_is_a_page_in_use() {
    let (store, mut cache) = cached();
    for page in 0..BUDGET_PAGES {
        read_page(&mut cache, page).unwrap();
    }
    // A block of page 0 let go, and read back into it.
    cache.discard(5, 1).unwrap();
    let mut more = block_of(0);
    cache.read_blocks(5, &mut more).unwrap();
    read_page(&mut cache, BUDGET_PAGES).unwrap();
    let reads = store.borrow().reads;
    read_page(&mut cache, 0).unwrap();
    assert_eq!(store.borrow().reads, reads, "page 0 was used last but one");
}

/// A sensitive read leaves nothing of its block in the page kept around it,
/// and the blocks beside it are still served.
#[test]
fn a_sensitive_read_erases_its_block_and_no_other() {
    let (store, mut cache) = cached();
    let on_disk = store.borrow().data.clone();
    let mut page = vec![0u8; PAGE_SIZE];
    cache.read_blocks(0, &mut page).unwrap();
    let mut secret = block_of(0);
    cache
        .read_blocks_with_class(5, &mut secret, BufferClass::Sensitive)
        .unwrap();
    let bytes = 5 * BS as usize..6 * BS as usize;
    let erased = kept_page(&cache, 5, |page| {
        page.data[bytes.clone()].iter().all(|&b| b == 0)
    });
    assert_eq!(erased, Some(true), "no copy of it is left in memory");
    assert!(on_disk[bytes].iter().any(|&b| b != 0), "it held something");

    let reads = store.borrow().reads;
    let mut beside = block_of(0);
    for lba in [4, 6] {
        cache.read_blocks(lba, &mut beside).unwrap();
        let at = usize::try_from(lba).unwrap() * BS as usize;
        assert_eq!(beside, on_disk[at..at + BS as usize]);
    }
    assert_eq!(store.borrow().reads, reads, "its neighbours are still held");
    cache.read_blocks(5, &mut beside).unwrap();
    assert_eq!(store.borrow().reads, reads + 1, "and it is not");
}

/// A block handled as sensitive is never brought in with the blocks beside it, by the
/// page they share or by a stream that runs up to it and on past it.
#[test]
fn a_sensitive_block_is_never_brought_in_with_its_neighbours() {
    let secret = 5 + 4 * PER_PAGE;
    let held = |cache: &BlockCache<MemDisk>, lba: u64| {
        kept_page(cache, lba, |page| page.held >> (lba % PER_PAGE) & 1)
    };
    for write in [false, true] {
        let (_store, mut cache) = roomy_cached();
        let class = BufferClass::Sensitive;
        if write {
            cache.write_blocks_with_class(secret, &block_of(9), class)
        } else {
            cache.read_blocks_with_class(secret, &mut block_of(0), class)
        }
        .unwrap();
        for lba in [secret - 1, secret + 1] {
            cache.read_blocks(lba, &mut block_of(0)).unwrap();
            assert_eq!(held(&cache, lba), Some(1));
        }
        assert_eq!(held(&cache, secret), Some(0), "read by its page");
        // A run of its own up to the secret and another from past it: each is read
        // ahead of, neither into the secret.
        for lba in (0..secret).chain(secret + 1..200) {
            cache.read_blocks(lba, &mut block_of(0)).unwrap();
        }
        assert_eq!(held(&cache, secret), Some(0), "read by a stream");
        assert_eq!(held(&cache, 200), Some(1), "read ahead of all the same");
    }
}

/// However many sensitive runs there are and in whatever order they are met, every
/// block of every one is barred; while they are few, nothing else is.
#[test]
fn every_sensitive_run_is_remembered() {
    let mut rng = tairix_fuzzseed::Prng::new(0x5EC2_E7B1);
    for runs in [1, SENSITIVE_SPANS, SENSITIVE_SPANS + 1, 100] {
        let mut spans = SensitiveSpans::default();
        let mut met = Vec::new();
        for _ in 0..runs {
            let start = u64::try_from(rng.below(1000)).unwrap();
            let span = start..start + 1 + u64::try_from(rng.below(9)).unwrap();
            met.push(span.clone());
            spans.note(span);
        }
        let barred = |block: u64| spans.0.iter().any(|span| span.contains(&block));
        for block in met.iter().cloned().flatten() {
            assert!(barred(block), "block {block} of {runs} runs");
        }
        if runs <= SENSITIVE_SPANS {
            let own = |block: u64| met.iter().any(|span| span.contains(&block));
            assert!((0..1010).all(|block| barred(block) == own(block)));
        }
    }
}

/// A write over part of a kept page is served back from it, the blocks that
/// had not been read with the rest: the page is paid for.
#[test]
fn a_write_into_a_kept_page_is_served_back() {
    let (store, mut cache) = cached();
    read_page(&mut cache, 0).unwrap();
    cache.discard(2, 3).unwrap();
    let written = vec![0x5Au8; 3 * BS as usize];
    cache.write_blocks(2, &written).unwrap();
    let reads = store.borrow().reads;
    let mut back = vec![0u8; 3 * BS as usize];
    cache.read_blocks(2, &mut back).unwrap();
    assert_eq!((back, store.borrow().reads), (written, reads));
    assert_eq!(cache.accounting().total_bytes(), PAGE_COST);
}

/// Letting go of an endless range costs what is kept of it, and takes only the
/// blocks it covers of the page it starts in.
#[test]
fn an_endless_range_lets_go_of_what_is_kept_of_it() {
    let (store, mut cache) = roomy_cached();
    let mut run = vec![0u8; 5 * PAGE_SIZE];
    cache.read_blocks(0, &mut run).unwrap();
    assert!(cache.discard(3, u64::MAX).is_err(), "past the disk's end");
    assert_eq!(cache.accounting().total_bytes(), PAGE_COST);
    assert_eq!(cache.accounting().invalidations(), 5);
    let reads = store.borrow().reads;
    let mut first = vec![0u8; 3 * BS as usize];
    cache.read_blocks(0, &mut first).unwrap();
    assert_eq!(store.borrow().reads, reads, "what lies before it is held");
}

/// Whatever is read, written, discarded and scrubbed, in whatever pieces, on a
/// disk of any block size: every read answers what the disk holds, and every
/// block kept is the disk's own.
#[test]
fn what_is_kept_is_always_the_disks_own() {
    // The interpreter needs each path, not the search.
    const STEPS: usize = if cfg!(miri) { 40 } else { 600 };
    let mut rng = tairix_fuzzseed::Prng::new(0x51CA_CE1E);
    for block_size in [512u32, 1024, 2048, 4096] {
        let bs = block_size as usize;
        // Twice what is kept, so that reads meet kept pages and pages leave.
        let blocks = 2 * usize::try_from(BUDGET_PAGES).unwrap() * PAGE_SIZE / bs;
        let (store, disk) = MemDisk::with_geometry(block_size, blocks as u64);
        let mut cache =
            BlockCache::new(disk, BOOT_DISK_OWNER, budget(), unpressured(), sink()).unwrap();
        for step in 0..STEPS {
            let first = rng.below(blocks);
            let run = 1 + rng.below((blocks - first).min(20));
            let on_disk = first * bs..(first + run) * bs;
            let lba = first as u64;
            let mut buf = vec![0u8; run * bs];
            let told = match rng.below(8) {
                0 => {
                    rng.fill(&mut buf);
                    cache.write_blocks(lba, &buf).unwrap();
                    true
                }
                // Which says nothing of what the blocks hold.
                1 => {
                    cache.discard(lba, run as u64).unwrap();
                    false
                }
                2 => {
                    let class = BufferClass::Sensitive;
                    cache.read_blocks_with_class(lba, &mut buf, class).unwrap();
                    true
                }
                _ => {
                    cache.read_blocks(lba, &mut buf).unwrap();
                    true
                }
            };
            assert!(!told || buf == store.borrow().data[on_disk], "step {step}");
            let kept = cache.kept.0.lock();
            assert_eq!(kept.entries.len(), kept.recency.used.len());
            assert_eq!(
                cache.accounting().total_bytes(),
                kept.entries.len() * PAGE_COST
            );
            for (&page, held) in &kept.entries {
                assert_ne!(held.held, 0, "a page is kept for what it holds");
                let start = usize::try_from(page).unwrap() * PAGE_SIZE;
                for block in 0..PAGE_SIZE / bs {
                    if held.held >> block & 1 == 1 {
                        let bytes = block * bs..(block + 1) * bs;
                        let on_disk = &store.borrow().data[start..start + PAGE_SIZE];
                        assert_eq!(held.data[bytes.clone()], on_disk[bytes], "step {step}");
                    }
                }
            }
        }
        assert!(cache.accounting().hits() > 0 && cache.accounting().evictions() > 0);
    }
}

/// The room each index holds.
fn index_room<B: Block>(cache: &BlockCache<B>) -> [usize; 2] {
    let kept = cache.kept.0.lock();
    [
        kept.entries.allocated_bytes(),
        kept.recency.used.allocated_bytes(),
    ]
}

/// Room an invalidation freed in the indexes goes back to the heap once
/// pressure rises, though the ledger it emptied is under the band's target
/// and no shrink runs.
#[test]
fn room_an_invalidation_freed_is_given_back_once_pressure_rises() {
    let (gauge_source, pressure) = pressured(free_for(PressureBand::Normal));
    let (_store, disk) = MemDisk::new();
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, budget(), pressure, sink()).unwrap();
    for page in 0..3 {
        read_page(&mut cache, page).unwrap();
    }
    cache.discard(0, apart(3)).unwrap();
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(index_room(&cache)[0] > 0, "the indexes kept their room");
    // Mild pressure holds the class to its low watermark, which it is under.
    gauge_source
        .free
        .store(free_for(PressureBand::Mild), Ordering::Relaxed);
    cache.write_blocks(6, &block_of(1)).unwrap();
    assert_eq!(index_room(&cache), [0, 0], "the heap has the room back");
}

/// A page the heap refuses room for is refused before anything is evicted
/// for it, so the cache is left exactly as it was.
#[test]
fn a_page_refused_its_room_evicts_nothing_for_it() {
    let (_store, mut cache) = cached();
    for page in 0..BUDGET_PAGES {
        read_page(&mut cache, page).unwrap();
    }
    let held = cache.accounting().total_bytes();
    let evictions = cache.accounting().evictions();
    let mut next = block_of(0);
    let lba = apart(BUDGET_PAGES);
    // The page is refused; the read itself asks for nothing.
    let read = tairix_fuzzseed::meter::refusing_above(256, || cache.read_blocks(lba, &mut next));
    assert_eq!(read, Ok(()));
    assert_eq!(
        cache.accounting().evictions(),
        evictions,
        "nothing was evicted for it"
    );
    assert_eq!(cache.accounting().total_bytes(), held);
}

/// Stream every block of a `block_count`-block disk of `block_size` one
/// block at a time through a roomy cache, returning the device reads it cost
/// and the widest of them in bytes.
fn stream_whole_disk(block_size: u32, block_count: u64) -> (u64, usize) {
    let (store, disk) = MemDisk::with_geometry(block_size, block_count);
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), unpressured(), sink())
        .expect("geometry queried");
    let mut widest = 0;
    let mut buf = vec![0u8; block_size as usize];
    for lba in 0..block_count {
        let before = store.borrow().bytes_read;
        cache.read_blocks(lba, &mut buf).unwrap();
        widest = widest.max(store.borrow().bytes_read - before);
    }
    let reads = store.borrow().reads;
    (reads, widest)
}

#[test]
fn a_sequential_stream_coalesces_into_far_fewer_device_reads() {
    // The measurement that motivates readahead: the filesystem serves a
    // file one content block per iteration, so a cold sequential read of N
    // blocks would, block-for-block, cost N device round-trips — each a full
    // submit/park/wake on virtio or an SD host. The window doubles from 32 KiB to
    // 256 KiB: on 512-byte sectors 64 → 128 → 256 → 512 blocks, so one cold
    // block, four ramp windows and the window clamped to the disk's end
    // stream 1024 blocks.
    assert_eq!(stream_whole_disk(BS, 1024), (6, 256 * 1024));
}

#[test]
fn the_readahead_window_never_outgrows_what_the_budget_retains() {
    // A budget whose low watermark is 192 KiB: a 256 KiB window would evict
    // its own first blocks before the stream reached them.
    let (store, disk) = MemDisk::with_geometry(BS, 1024);
    let budget = CacheBudget::from_backing(4 * 1024 * 1024);
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, budget, unpressured(), sink())
        .expect("geometry queried");
    let mut widest = 0;
    let mut buf = block_of(0);
    for lba in 0..1024 {
        let before = store.borrow().bytes_read;
        cache.read_blocks(lba, &mut buf).unwrap();
        widest = widest.max(store.borrow().bytes_read - before);
    }
    assert_eq!(widest, budget.low(), "clamped to the low watermark");
}

#[test]
fn the_readahead_window_is_the_same_bytes_whatever_the_sector_size() {
    // A 4 KiB-sector disk ramps the same 32 KiB → 256 KiB in its own blocks,
    // 8 → 64, and moves no more per device read than a 512-byte-sector one:
    // one cold block, four ramp windows, and the tail clamped to the disk.
    assert_eq!(stream_whole_disk(4096, 128), (6, 256 * 1024));
}

#[test]
fn a_sequential_stream_returns_exactly_the_device_bytes() {
    // Coalescing must not corrupt or misorder data: each served block
    // equals the device's bytes for that block.
    let (store, mut cache) = roomy_cached();
    for lba in 0..40u64 {
        let mut buf = block_of(0);
        cache.read_blocks(lba, &mut buf).unwrap();
        let at = usize::try_from(lba).unwrap() * BS as usize;
        assert_eq!(
            &buf[..],
            &store.borrow().data[at..at + BS as usize],
            "block {lba} served wrong bytes"
        );
    }
}

#[test]
fn a_prefetched_block_is_served_from_cache_not_the_device() {
    // A sequential miss retains the whole window, so the *next* blocks
    // of the stream are genuine cache hits — proven by corrupting the
    // device copy of a prefetched block and still reading the retained
    // bytes without touching the device.
    let (store, mut cache) = roomy_cached();
    let mut b0 = block_of(0);
    cache.read_blocks(0, &mut b0).unwrap();
    // Block 1 continues the stream: this miss prefetches the first
    // readahead window from block 1, retaining block 2 among others.
    let mut b1 = block_of(0);
    cache.read_blocks(1, &mut b1).unwrap();

    let expected2 = store.borrow().data[2 * BS as usize..3 * BS as usize].to_vec();
    store.borrow_mut().data[2 * BS as usize] ^= 0xFF;
    let reads_before = store.borrow().reads;
    let mut b2 = block_of(0);
    cache.read_blocks(2, &mut b2).unwrap();
    assert_eq!(
        store.borrow().reads,
        reads_before,
        "the prefetched block was served from cache"
    );
    assert_eq!(b2, expected2, "the retained (pre-corruption) bytes served");
}

/// A scattered read costs the page its block lies in, in one command: a page is
/// what a block of it costs the cache, and what it costs an SD card is hardly more.
/// Only a read that goes on from another is read ahead of, and only one near another
/// brings what lies about it.
#[test]
fn a_scattered_read_brings_its_page_and_no_more() {
    let far = NEAR + PER_STRETCH;
    let (store, disk) = MemDisk::with_geometry(BS, 4 * far);
    let mut cache =
        BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), unpressured(), sink()).unwrap();
    // Two of them share a page.
    for lba in [far + 10, 3, 2 * far + 40, 1, 3 * far + 99] {
        let mut buf = block_of(0);
        cache.read_blocks(lba, &mut buf).unwrap();
        let at = usize::try_from(lba).unwrap() * BS as usize;
        assert_eq!(buf, store.borrow().data[at..at + BS as usize]);
    }
    let read = (store.borrow().reads, store.borrow().bytes_read);
    assert_eq!(read, (4, 4 * PAGE_SIZE));
    assert_eq!(cache.accounting().total_bytes(), 4 * PAGE_COST);
}

/// A read wide enough to be worth its command brings what it asked for and nothing
/// beside it, whatever it goes on from; the widest that is not brings more.
#[test]
fn a_wide_read_brings_only_what_it_asked_for() {
    let (store, mut cache) = roomy_cached();
    let mut brought = |lba: u64, blocks: u64| {
        let before = store.borrow().bytes_read;
        let mut buf = vec![0u8; usize::try_from(blocks).unwrap() * BS as usize];
        cache.read_blocks(lba, &mut buf).unwrap();
        (store.borrow().bytes_read - before) as u64 / u64::from(BS)
    };
    let narrow = READAHEAD_TRIGGER_BYTES / u64::from(BS);
    let wide = narrow + 1;
    // From part-way through a page, so its pages whole would be more.
    assert_eq!(brought(3, wide), wide, "read on its own");
    assert_eq!(brought(3 + wide, wide), wide, "on from another");
    assert!(brought(3 + 2 * wide, narrow) > narrow);
}

/// The blocks of one stretch of the test disk, and how many away is near.
const PER_STRETCH: u64 = (1 << STRETCH_SHIFT) / BS as u64;
const NEAR: u64 = NEAR_BYTES / BS as u64;

/// An ask of the page at `start` that nothing was read on from.
fn asked(start: u64) -> Stream {
    Stream {
        start,
        tail: start + PER_PAGE,
        window: 0,
    }
}

/// What a filesystem reads one node at a time, each below the last, costs a command a
/// stretch and not one a node, and no more than two where it is read in no order at all.
///
/// Regression: only reads that climbed were read ahead of, and the maps of a volume are
/// laid from its end down: seven in ten of the commands a program's start cost were for
/// one node of them each.
#[test]
fn maps_read_a_node_at_a_time_cost_a_command_a_stretch() {
    let stretches = 6;
    let nodes = stretches * PER_STRETCH / 8;
    let down = commands_for(
        stretches * PER_STRETCH,
        (0..nodes).rev().map(|node| (node * 8 + 3, 1)),
    );
    // A stride no stretch holds twice in a row, over every node.
    let strewn = commands_for(
        stretches * PER_STRETCH,
        (0..nodes).map(|node| (node * 19 % nodes * 8 + 3, 1)),
    );
    assert_eq!(down, 1 + stretches, "the first on its own");
    assert!(strewn <= 2 * stretches, "{strewn} commands");
}

/// A miss lies near an ask up to so many blocks away on either side of it, and is then
/// read with the stretch it lies in, to the disk's end at the most; one further away, or
/// wider than a page, is not.
#[test]
fn a_miss_near_an_ask_is_read_with_its_stretch() {
    let ask = 4 * PER_STRETCH;
    let last = ask + PER_PAGE + NEAR - 1;
    let brought = |lba: u64, blocks: u64| {
        let (store, disk) = MemDisk::with_geometry(BS, last + 2);
        let mut cache =
            BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), unpressured(), sink()).unwrap();
        cache.read_blocks(ask, &mut block_of(0)).unwrap();
        let before = store.borrow().bytes_read;
        let mut buf = vec![0u8; usize::try_from(blocks).unwrap() * BS as usize];
        cache.read_blocks(lba, &mut buf).unwrap();
        let at = usize::try_from(lba).unwrap() * BS as usize;
        assert_eq!(buf, store.borrow().data[at..at + buf.len()]);
        let read = store.borrow().bytes_read - before;
        read as u64 / u64::from(BS)
    };
    assert_eq!(brought(ask - NEAR, 1), PER_STRETCH);
    assert_eq!(brought(ask - NEAR - 1, 1), PER_PAGE);
    assert_eq!(
        brought(ask + 2 * PER_PAGE, 1),
        PER_STRETCH,
        "above it as below"
    );
    let end = last + 2;
    assert_eq!(brought(last, 1), end % PER_STRETCH, "to the disk's end");
    assert_eq!(brought(last + 1, 1), end % PER_PAGE, "past near");
    assert_eq!(brought(ask - 64, PER_PAGE), PER_STRETCH, "a page of them");
    let wide = PER_PAGE + 1;
    assert_eq!(brought(ask - 64, wide), 2 * PER_PAGE, "more than a page");
}

/// Only the latest asks are looked near, so reads scattered over a large disk seldom
/// find one, and what is read about them is not paid for in vain.
#[test]
fn only_the_latest_asks_are_looked_near() {
    let mut streams = Streams::new(CacheBudget::from_backing(1 << 30));
    let apart = 10 * NEAR;
    for ask in 0..=NEAR_ASKS as u64 {
        streams.follow(asked(ask * apart));
    }
    assert!(
        !streams.near(&(PER_PAGE..PER_PAGE + 1), NEAR),
        "too long ago"
    );
    assert!(streams.near(&(apart + PER_PAGE..apart + PER_PAGE + 1), NEAR));
}

/// What a miss lies near is followed no longer, the miss in its place; a stream being
/// read ahead of goes on, whatever is read near it.
#[test]
fn a_stream_is_read_ahead_of_whatever_is_read_near_it() {
    let mut streams = Streams::new(budget());
    let stream = Stream {
        start: 800,
        tail: 864,
        window: 64,
    };
    streams.follow(stream);
    streams.follow(asked(2 * NEAR + 800));
    assert!(streams.near(&(2 * NEAR + 700..2 * NEAR + 701), 100));
    assert_eq!(
        streams.followed.len(),
        1,
        "a reader goes from one to the next"
    );
    assert!(streams.near(&(700..701), 100));
    let gone_on = streams.take(&(864..865)).expect("still followed");
    assert_eq!(gone_on.window, 64);
}

/// A cache too small to hold a stretch for each stream it follows reads no more than
/// the pages it is asked for: the rest would be gone before it was wanted.
#[test]
fn a_small_cache_reads_nothing_about_a_miss() {
    let room = STREAMS_LEAST << STRETCH_SHIFT;
    // The least that gives the cache that much to evict down to.
    let backing = room.div_ceil(3) * 64;
    for (backing, brings) in [(backing, PER_STRETCH), (backing - 64, PER_PAGE)] {
        let budget = CacheBudget::from_backing(backing);
        assert_eq!(budget.low() >= room, brings == PER_STRETCH);
        let (store, disk) = MemDisk::with_geometry(BS, 2 * PER_STRETCH);
        let mut cache =
            BlockCache::new(disk, BOOT_DISK_OWNER, budget, unpressured(), sink()).unwrap();
        cache.read_blocks(PER_STRETCH, &mut block_of(0)).unwrap();
        let before = store.borrow().bytes_read;
        cache.read_blocks(40, &mut block_of(0)).unwrap();
        let read = store.borrow().bytes_read - before;
        assert_eq!(read as u64 / u64::from(BS), brings);
    }
}

/// How many times fewer requests a long run makes when interpreted, where one costs a
/// tenth of a second: the interpreter needs each path, not the length.
const SPARING: usize = if cfg!(miri) { 8 } else { 1 };

/// The commands a disk of `blocks` blocks is sent for the reads `asks` makes of it, each
/// one a block and a run, through a roomy cache.
fn commands_for(blocks: u64, asks: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (store, disk) = MemDisk::with_geometry(BS, blocks);
    let mut cache =
        BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), unpressured(), sink()).unwrap();
    for (lba, run) in asks {
        let mut buf = vec![0u8; usize::try_from(run).unwrap() * BS as usize];
        cache.read_blocks(lba, &mut buf).unwrap();
        let at = usize::try_from(lba).unwrap() * BS as usize;
        assert_eq!(buf, store.borrow().data[at..at + buf.len()], "block {lba}");
    }
    let reads = store.borrow().reads;
    reads
}

/// A file whose filesystem looks up where each run of it lies before reading it is
/// read ahead of all the same, the look-ups being read from the cache.
///
/// Regression: one stream was followed, by the request before, so every look-up ended
/// it and each run of a program cost a command of its own.
#[test]
fn a_file_looked_up_between_its_reads_is_read_ahead_of() {
    // Runs of the lengths compressed ones have, each looked up in three blocks of
    // the map first, past the file.
    let lengths = [13u64, 12, 10, 11, 14];
    let runs = 512 / SPARING;
    let file: u64 = (0..runs).map(|run| lengths[run % 5]).sum();
    let mut at = 0;
    let asks = (0..runs).flat_map(|run| {
        let data = (at, lengths[run % 5]);
        at += data.1;
        [(file, 1), (file + 64, 1), (file + 200, 1), data]
    });
    let commands = commands_for(file + 256, asks);
    // Three for the map, one that finds the stream, four that ramp to the widest
    // window, and the rest of the file in those.
    let widest = READAHEAD_MAX_BYTES / u64::from(BS);
    assert!(
        commands <= 3 + 5 + file.div_ceil(widest),
        "{commands} commands for {runs} runs"
    );
}

/// Files read at once are each read ahead of, however their reads interleave.
#[test]
fn files_read_at_once_are_each_read_ahead_of() {
    let (files, each) = (STREAMS_LEAST as u64, 2048 / SPARING as u64);
    let asks = (0..each / 8).flat_map(|run| (0..files).map(move |file| (file * each + run * 8, 8)));
    let commands = commands_for(files * each, asks);
    let alone = commands_for(each, (0..each / 8).map(|run| (run * 8, 8)));
    let windows = if cfg!(miri) { 3 } else { 7 };
    assert_eq!(alone, 1 + windows, "one cold read, the ramp and the widest");
    assert!(
        commands <= files * (alone + 1),
        "{commands} commands for {files} files of {alone} each"
    );
}

/// A read that starts in what was read ahead and goes past it goes on with the stream,
/// from where it starts.
#[test]
fn a_read_reaching_past_what_was_read_ahead_goes_on_with_its_stream() {
    let runs = 300 / SPARING as u64;
    let (read, disk) = (runs * 7, runs * 7 + 4);
    let runs = commands_for(disk, (0..runs).map(|run| (run * 7, 7)));
    let blocks = commands_for(disk, (0..read).map(|block| (block, 1)));
    assert_eq!(runs, blocks, "no more commands than block by block");
}

/// Streams are followed until as many others have been read since, so the one let go
/// is the one read longest ago.
#[test]
fn the_stream_read_longest_ago_is_let_go() {
    let budget = budget();
    let mut streams = Streams::new(budget);
    assert_eq!(streams.most, STREAMS_LEAST);
    let ends = |streams: &Streams| -> Vec<u64> {
        streams.followed.iter().map(|stream| stream.tail).collect()
    };
    for tail in 1..=STREAMS_LEAST as u64 {
        streams.follow(Stream {
            start: tail * 100 - 8,
            tail: tail * 100,
            window: tail,
        });
    }
    // Read on from, the first is the last to have been read.
    let first = streams.take(&(95..110)).expect("followed");
    assert_eq!((first.tail, first.window), (100, 1));
    streams.follow(Stream {
        start: 95,
        tail: 110,
        window: 64,
    });
    streams.follow(asked(4992));
    assert_eq!(ends(&streams), [300, 400, 500, 600, 700, 800, 110, 5000]);
    assert!(streams.take(&(100..110)).is_none(), "it has moved on");
    assert!(streams.take(&(111..120)).is_none(), "past where it ended");
    assert!(streams.take(&(200..210)).is_none(), "let go");
}

/// A larger cache follows more streams, up to what looking through them is worth, and
/// none where the heap has no room to: the disk is then only read as it is asked.
#[test]
fn as_many_streams_are_followed_as_the_cache_holds_windows_of() {
    let most = |backing: usize| Streams::new(CacheBudget::from_backing(backing)).most;
    assert_eq!(most(0), STREAMS_LEAST);
    let gibibyte = CacheBudget::from_backing(1 << 30);
    let windows = gibibyte.low() / usize::try_from(READAHEAD_MAX_BYTES).unwrap();
    assert!((STREAMS_LEAST + 1..STREAMS_MOST).contains(&windows));
    assert_eq!(most(1 << 30), windows);
    assert_eq!(most(1 << 40), STREAMS_MOST);
    let mut none = tairix_fuzzseed::meter::refusing_above(0, || Streams::new(gibibyte));
    none.follow(asked(0));
    assert!(none.take(&(8..9)).is_none());
    assert!(!none.near(&(8..9), 1), "nor is anything near one");
}

/// A read the cache cannot hold is nothing's to go on from: what it read went to its
/// caller alone.
#[test]
fn a_read_the_cache_cannot_hold_is_not_read_on_from() {
    let (store, mut cache) = cached();
    let bulk_blocks = (budget().low() + PAGE_SIZE) / BS as usize;
    let mut bulk = vec![0u8; bulk_blocks * BS as usize];
    cache.read_blocks(0, &mut bulk).unwrap();
    let before = store.borrow().bytes_read;
    let mut next = block_of(0);
    cache.read_blocks(bulk_blocks as u64, &mut next).unwrap();
    assert_eq!(store.borrow().bytes_read - before, PAGE_SIZE);
}

/// A device that rejects any read wider than one block: a coalesced
/// readahead read fails against it, but a single-block read succeeds.
/// Proves readahead's fallback keeps a real read correct — a
/// speculative over-read never widens or invents a fault.
struct SingleBlockOnly {
    store: Rc<RefCell<Store>>,
    geo: BlockGeometry,
}

impl SingleBlockOnly {
    fn of(blocks: u64) -> (Rc<RefCell<Store>>, Self) {
        let (store, disk) = MemDisk::with_geometry(BS, blocks);
        let geo = disk.geo;
        (Rc::clone(&store), Self { store, geo })
    }
}

impl Block for SingleBlockOnly {
    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        Ok(self.geo)
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        let bs = self.geo.block_size as usize;
        if buf.len() != bs {
            // The device (or its transport) cannot service a multi-block
            // request: the coalesced readahead read must fall back.
            return Err(DriverError::Unsupported);
        }
        let start = usize::try_from(lba).unwrap() * bs;
        let mut store = self.store.borrow_mut();
        store.reads += 1;
        buf.copy_from_slice(&store.data[start..start + bs]);
        Ok(())
    }

    fn write_blocks(&mut self, _lba: u64, _buf: &[u8]) -> Result<(), DriverError> {
        Err(DriverError::Unsupported)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        Ok(())
    }
}

#[test]
fn readahead_falls_back_to_the_exact_span_when_the_coalesced_read_faults() {
    let (store, disk) = SingleBlockOnly::of(64);
    let mut cache =
        BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), unpressured(), sink()).unwrap();
    // Every miss asks for more than its block, which the device refuses, so each
    // falls back to the exact single-block read. Correctness is preserved throughout.
    for lba in 0..16u64 {
        let mut buf = block_of(0);
        cache.read_blocks(lba, &mut buf).unwrap();
        let at = usize::try_from(lba).unwrap() * BS as usize;
        assert_eq!(
            &buf[..],
            &store.borrow().data[at..at + BS as usize],
            "block {lba} served wrong bytes through the fallback"
        );
    }
}

/// A device with unreadable blocks: any read covering one fails, as a scratched
/// disc's does, and every such attempt is counted.
struct BadBlocks {
    store: Rc<RefCell<Store>>,
    geo: BlockGeometry,
    bad: Vec<u64>,
    /// How many reads of one fail before it is read after all, and what they answer.
    fails: (u32, DriverError),
    attempts_on_bad: Rc<RefCell<u32>>,
}

/// A block that is never read.
const SCRATCHED: (u32, DriverError) = (u32::MAX, DriverError::MediumError);

/// What a cache over a disk with bad blocks is watched by: the disk's store, and the
/// reads that met one.
type Watched = (Rc<RefCell<Store>>, Rc<RefCell<u32>>);

impl BadBlocks {
    /// A cache over a disk of `blocks` whose blocks `bad` [fail](Self::fails) so.
    fn cached(blocks: u64, bad: &[u64], fails: (u32, DriverError)) -> (Watched, BlockCache<Self>) {
        let (store, disk) = MemDisk::with_geometry(BS, blocks);
        let attempts_on_bad = Rc::new(RefCell::new(0));
        let disk = Self {
            store: Rc::clone(&store),
            geo: disk.geo,
            bad: bad.to_vec(),
            fails,
            attempts_on_bad: Rc::clone(&attempts_on_bad),
        };
        let cache =
            BlockCache::new(disk, BOOT_DISK_OWNER, roomy_budget(), unpressured(), sink()).unwrap();
        ((store, attempts_on_bad), cache)
    }
}

impl Block for BadBlocks {
    fn geometry(&self) -> Result<BlockGeometry, DriverError> {
        Ok(self.geo)
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        let bs = self.geo.block_size as usize;
        let span = (buf.len() / bs) as u64;
        let mut store = self.store.borrow_mut();
        store.reads += 1;
        if self.bad.iter().any(|bad| (lba..lba + span).contains(bad)) {
            let mut attempts = self.attempts_on_bad.borrow_mut();
            *attempts += 1;
            if *attempts <= self.fails.0 {
                return Err(self.fails.1);
            }
        }
        let start = usize::try_from(lba).unwrap() * bs;
        buf.copy_from_slice(&store.data[start..start + buf.len()]);
        Ok(())
    }

    fn write_blocks(&mut self, _lba: u64, _buf: &[u8]) -> Result<(), DriverError> {
        Err(DriverError::Unsupported)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        Ok(())
    }
}

#[test]
fn a_stream_nearing_a_bad_block_reads_it_once_ahead_not_once_per_request() {
    let (blocks, bad) = (256, 20);
    let ((_, attempts_on_bad), mut cache) = BadBlocks::cached(blocks, &[bad], SCRATCHED);
    for lba in 0..blocks {
        let mut buf = block_of(0);
        assert_eq!(
            cache.read_blocks(lba, &mut buf).is_err(),
            lba == bad,
            "block {lba}"
        );
    }
    assert_eq!(
        *attempts_on_bad.borrow(),
        2,
        "one speculative read across the bad block, and the request for it"
    );
}

/// A stretch the disk failed to read ahead of once is read ahead of again the next time
/// through it, as on a disk that never failed: a fault that passed is not held against
/// it for good.
#[test]
fn a_stretch_that_failed_once_is_read_ahead_of_again() {
    let blocks = 1024 / SPARING as u64;
    let once = (1, DriverError::TransferCorrupted);
    let twice_through = |bad: &[u64]| {
        let ((store, met), mut cache) = BadBlocks::cached(blocks, bad, once);
        [(); 2].map(|()| {
            let before = store.borrow().reads;
            for lba in 0..blocks {
                cache.read_blocks(lba, &mut block_of(0)).unwrap();
            }
            cache.forget(0, store.borrow().data.len());
            (store.borrow().reads - before, *met.borrow())
        })
    };
    let [(first, _), (again, _)] = twice_through(&[]);
    let [(meeting_it, met), (after_it, _)] = twice_through(&[20]);
    assert!(meeting_it > first, "the fault costs the run that meets it");
    assert_eq!(met, 2, "read ahead into it, and then up to it");
    assert_eq!(after_it, again);
}

/// A stretch the disk failed is remembered for as long as reads go to and fro between
/// it and another it failed: each bad block is met once for its stretch and once for
/// itself.
#[test]
fn stretches_with_bad_blocks_are_each_met_once() {
    let bad = [1, 3].map(|stretch| stretch * PER_STRETCH + 20);
    let ((_, attempts), mut cache) = BadBlocks::cached(4 * PER_STRETCH, &bad, SCRATCHED);
    for node in 0..PER_STRETCH / 8 {
        for stretch in [1, 3] {
            let lba = stretch * PER_STRETCH + node * 8 + 4;
            let read = cache.read_blocks(lba, &mut block_of(0));
            assert_eq!(read.is_err(), bad.contains(&lba), "block {lba}");
        }
    }
    assert_eq!(*attempts.borrow(), 4);
}

/// A block beside a bad one is read, in whatever order the two are asked for, and the
/// bad one is met once for the page and once for itself.
#[test]
fn a_block_beside_a_bad_one_is_read() {
    let bad = 3;
    for order in [[2u64, 5, bad], [5, bad, 2], [bad, 2, 5]] {
        let ((_, attempts_on_bad), mut cache) = BadBlocks::cached(64, &[bad], SCRATCHED);
        for lba in order {
            let read = cache.read_blocks(lba, &mut block_of(0));
            assert_eq!(read.is_err(), lba == bad, "block {lba} in {order:?}");
        }
        assert_eq!(*attempts_on_bad.borrow(), 2, "in {order:?}");
    }
}

/// A request is asked for alone after its page failed, unless the disk is gone or its
/// caller is: that would wait out the disk's patience a second time for the same answer.
#[test]
fn a_disk_that_is_gone_is_asked_once() {
    for (error, times) in [
        (DriverError::DeviceOffline, 1),
        (DriverError::Interrupted, 1),
        (DriverError::MediumError, 2),
        (DriverError::DeviceFault, 2),
        (DriverError::TimedOut, 2),
    ] {
        let ((_, attempts), mut cache) = BadBlocks::cached(64, &[3], (u32::MAX, error));
        assert_eq!(cache.read_blocks(3, &mut block_of(0)), Err(error));
        assert_eq!(*attempts.borrow(), times, "{error:?}");
    }
}

/// A leaked cache-admission control with the block class disabled
/// (`cache.block off`), for the switch tests below. Its own instance, so
/// it never touches the process-global control other tests rely on.
fn block_disabled_control() -> &'static CacheControl {
    let control: &'static CacheControl = tairix_kernel_core::forever(Box::new(CacheControl::new()));
    control.set(CacheClass::Block, tairix_kernel_core::CacheMode::Off);
    control
}

#[test]
fn a_disabled_block_cache_admits_nothing_and_always_reads_the_device() {
    let (store, disk) = MemDisk::new();
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, budget(), unpressured(), sink())
        .expect("geometry queried")
        .with_cache_control(block_disabled_control());
    let mut first = block_of(0);
    cache.read_blocks(3, &mut first).unwrap();
    assert_eq!(store.borrow().reads, 1);
    assert_eq!(cache.accounting().total_bytes(), 0, "off admits nothing");

    // A second read of the same block still reaches the device: the
    // switch is a real bypass, not a flag that is read and ignored.
    let mut second = block_of(0);
    cache.read_blocks(3, &mut second).unwrap();
    assert_eq!(
        store.borrow().reads,
        2,
        "every read hits the device when off"
    );
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert_eq!(cache.accounting().hits(), 0);
}

#[test]
fn flipping_the_block_switch_off_purges_the_held_blocks() {
    // Start enabled: the cache fills as usual.
    let control: &'static CacheControl = tairix_kernel_core::forever(Box::new(CacheControl::new()));
    let (store, disk) = MemDisk::new();
    let mut cache = BlockCache::new(disk, BOOT_DISK_OWNER, budget(), unpressured(), sink())
        .expect("geometry queried")
        .with_cache_control(control);
    let mut buf = block_of(0);
    cache.read_blocks(3, &mut buf).unwrap();
    assert_eq!(cache.accounting().total_bytes(), PAGE_COST);

    // The operator disables the class: the next operation drops (wiping)
    // everything the cache held, then serves from the device.
    control.set(CacheClass::Block, tairix_kernel_core::CacheMode::Off);
    let reads_before = store.borrow().reads;
    cache.read_blocks(3, &mut buf).unwrap();
    assert_eq!(cache.accounting().total_bytes(), 0, "the purge dropped it");
    assert_eq!(store.borrow().reads, reads_before + 1, "served from device");
    assert!(cache.accounting().teardowns() >= 1);
}

/// However far a block's admission gets before the heap refuses it, the read
/// is served from the device and the cache holds only what it charged.
#[test]
fn a_block_the_heap_cannot_index_is_served_and_not_kept() {
    let (store, mut cache) = cached();
    let on_disk = store.borrow().data[3 * BS as usize..4 * BS as usize].to_vec();
    let mut granted = 0;
    loop {
        cache.kept.0.lock().drop_all();
        let mut block = block_of(0);
        let read =
            tairix_fuzzseed::meter::refusing_after(granted, || cache.read_blocks(3, &mut block));
        assert_eq!(read, Ok(()), "served after {granted} grants");
        assert_eq!(block, on_disk);
        let kept = cache.kept.0.lock();
        assert_eq!(kept.entries.len(), kept.recency.used.len());
        assert_eq!(
            cache.accounting().class_bytes(ReclaimClass::CleanFileData),
            kept.entries.len() * PAGE_COST
        );
        if !kept.entries.is_empty() {
            break;
        }
        granted += 1;
        assert!(granted < 12, "the block was never kept");
    }
    assert!(
        granted >= 3,
        "the page, its copy and an index were each refused"
    );
}
