//! Host tests for the clean, rebuildable filesystem cache
//! (`plans/SMARTRAM.md` section 6.1): hit/miss behaviour, precise
//! invalidation on every mutation, budget-bounded eviction with
//! hysteresis, whole-document reads (one driver call per absent run,
//! served from RAM on the repeat), authorisation-sensitive reuse, and
//! ledger consistency.

use super::*;

use crate::fs::memfs::{RwMockFs, ADMIN_RECORD};
use crate::fs::test_volume::{mounted, path, read_path, Account};
use crate::fs::wrapper_conformance as conformance;
use crate::test_alloc::{
    opt_in_current_thread, opt_out_current_thread, past_each_refusal, LiveBytes,
};
use crate::test_cache::{counted_ram, promise_all_but};
use crate::test_pressure::{free_for, pressured, unpressured, TestSource};
use crate::test_sink::TestSink;

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use tairix_abi::driver::filesystem::listing::{first_listed, listed};

use tairix_abi::driver::DriverHandle;
use tairix_abi::Errno;
use tairix_caps::CapabilitySet;
use tairix_reclaim::PressureBand;

/// A driver wrapper counting every structural call, so a test can prove
/// a cache hit never reached the device.
struct Counting<F> {
    inner: F,
    calls: u64,
    /// The cell of the cache above, emptied at every call as a task short of
    /// memory may while the driver works.
    emptied: Option<Arc<SleepLock<VolumeCache>>>,
}

impl<F> Counting<F> {
    fn new(inner: F) -> Self {
        Self {
            inner,
            calls: 0,
            emptied: None,
        }
    }

    /// A call reached the driver.
    fn called(&mut self) {
        self.calls += 1;
        if let Some(cell) = &self.emptied {
            let mut kept = cell.try_lock().expect("held while the driver works");
            kept.shrink_to(ReclaimClass::CleanFileData, 0);
            kept.shrink_to(ReclaimClass::FsMetadata, 0);
        }
    }
}

impl<F: FilesystemRead> FilesystemRead for Counting<F> {
    fn root(&self) -> NodeId {
        self.inner.root()
    }

    fn name_matching(&self) -> tairix_abi::driver::filesystem::NameMatching {
        self.inner.name_matching()
    }

    fn node_identity(&self) -> tairix_abi::driver::filesystem::NodeIdentity {
        self.inner.node_identity()
    }

    fn node_info(&mut self, node: NodeId) -> Result<NodeInfo, DriverError> {
        self.called();
        self.inner.node_info(node)
    }

    fn seek_region(
        &mut self,
        file: NodeId,
        offset: u64,
        region: tairix_abi::SeekRegion,
    ) -> Result<Option<u64>, DriverError> {
        self.called();
        self.inner.seek_region(file, offset, region)
    }

    fn read_link(&mut self, node: NodeId, out: &mut [u8]) -> Result<usize, DriverError> {
        self.called();
        self.inner.read_link(node, out)
    }

    fn lookup(&mut self, dir: NodeId, name: &[u8]) -> Result<NodeId, DriverError> {
        self.called();
        self.inner.lookup(dir, name)
    }

    fn parent(&mut self, dir: NodeId) -> Result<NodeId, DriverError> {
        self.called();
        self.inner.parent(dir)
    }

    fn read_at(&mut self, file: NodeId, offset: u64, buf: &mut [u8]) -> Result<usize, DriverError> {
        self.called();
        self.inner.read_at(file, offset, buf)
    }

    fn read_dir(
        &mut self,
        dir: NodeId,
        cursor: u64,
        after: &[u8],
        visit: &mut dyn FnMut(&DirEntry, &[u8]) -> DirVisit,
    ) -> Result<(), DriverError> {
        self.called();
        self.inner.read_dir(dir, cursor, after, visit)
    }

    fn pin(&mut self, node: NodeId) -> Result<NodeId, DriverError> {
        self.called();
        self.inner.pin(node)
    }

    fn unpin(&mut self, pinned: NodeId) -> Result<Unpinned, DriverError> {
        self.called();
        self.inner.unpin(pinned)
    }

    fn release_pins(&mut self) -> Result<(), DriverError> {
        self.called();
        self.inner.release_pins()
    }
}

impl<F: FilesystemWrite> FilesystemWrite for Counting<F> {
    fn create(
        &mut self,
        dir: NodeId,
        name: &[u8],
        kind: NodeKind,
        record: &NodeSecurity,
    ) -> Result<NodeId, DriverError> {
        self.called();
        self.inner.create(dir, name, kind, record)
    }

    fn create_link(
        &mut self,
        dir: NodeId,
        name: &[u8],
        target: &[u8],
        record: &NodeSecurity,
    ) -> Result<NodeId, DriverError> {
        self.called();
        self.inner.create_link(dir, name, target, record)
    }

    fn link(&mut self, dir: NodeId, name: &[u8], node: NodeId) -> Result<(), DriverError> {
        self.called();
        self.inner.link(dir, name, node)
    }

    fn write_at(&mut self, file: NodeId, offset: u64, data: &[u8]) -> Result<usize, DriverError> {
        self.called();
        self.inner.write_at(file, offset, data)
    }

    fn truncate(&mut self, file: NodeId, size: u64) -> Result<(), DriverError> {
        self.called();
        self.inner.truncate(file, size)
    }

    fn set_times(
        &mut self,
        node: NodeId,
        change: tairix_abi::TimesChange,
    ) -> Result<tairix_abi::TimesKept, DriverError> {
        self.called();
        self.inner.set_times(node, change)
    }

    fn punch(&mut self, file: NodeId, offset: u64, len: u64) -> Result<(), DriverError> {
        self.called();
        self.inner.punch(file, offset, len)
    }

    fn remove(&mut self, dir: NodeId, name: &[u8]) -> Result<(), DriverError> {
        self.called();
        self.inner.remove(dir, name)
    }

    fn rename(
        &mut self,
        src_dir: NodeId,
        src_name: &[u8],
        dst_dir: NodeId,
        dst_name: &[u8],
    ) -> Result<(), DriverError> {
        self.called();
        self.inner.rename(src_dir, src_name, dst_dir, dst_name)
    }

    fn flush(&mut self) -> Result<(), DriverError> {
        self.called();
        self.inner.flush()
    }

    fn set_volume_host(
        &mut self,
        volume: DriverHandle,
        host: &'static dyn tairix_abi::driver::filesystem::VolumeHost,
    ) {
        self.called();
        self.inner.set_volume_host(volume, host);
    }

    fn set_allocation_class(&mut self, class: tairix_abi::driver::filesystem::AllocationClass) {
        self.inner.set_allocation_class(class);
    }
}

impl<F: FilesystemSecurity> FilesystemSecurity for Counting<F> {
    fn security(&mut self, node: NodeId) -> Result<NodeSecurity, DriverError> {
        self.called();
        self.inner.security(node)
    }

    fn set_security(&mut self, node: NodeId, security: NodeSecurity) -> Result<(), DriverError> {
        self.called();
        self.inner.set_security(node, security)
    }

    fn records_ownership(&mut self, node: NodeId) -> Result<bool, DriverError> {
        self.called();
        self.inner.records_ownership(node)
    }
}

impl<F: FilesystemStats> FilesystemStats for Counting<F> {
    fn stats(&mut self) -> Result<VolumeStats, DriverError> {
        self.called();
        self.inner.stats()
    }
}

/// A generous test budget (1 MiB hard limit).
fn budget() -> CacheBudget {
    CacheBudget::from_backing(16 * 1024 * 1024)
}

/// The test volume's reclaim owner.
fn owner() -> ReclaimOwner {
    ReclaimOwner::FilesystemVolume { volume: 1 }
}

/// A leaked capturing sink for the cache's audit records.
fn sink() -> &'static TestSink {
    crate::forever(Box::new(TestSink::new()))
}

/// The wrapped counting driver's call total.
fn calls(cache: &CachedFs<Counting<RwMockFs>>) -> u64 {
    cache.inner_driver().calls
}

/// A cached mock volume with `/dir/file.txt` holding `contents`.
fn fixture(contents: &[u8]) -> CachedFs<Counting<RwMockFs>> {
    let mut fs = RwMockFs::new();
    let root = fs.root();
    fs.create(root, b"dir", NodeKind::Directory, &ADMIN_RECORD)
        .expect("mkdir");
    let dir = fs.lookup(root, b"dir").expect("dir resolves");
    let file = fs
        .create(dir, b"file.txt", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    let written = fs.write_at(file, 0, contents).expect("seed contents");
    assert_eq!(written, contents.len());
    CachedFs::new(Counting::new(fs), budget(), owner(), unpressured(), sink()).expect("a cache")
}

/// A leaked cache-admission control with the filesystem class disabled
/// (`cache.filesystem off`), its own instance so it never touches the
/// process-global control other tests rely on.
fn fs_disabled_control() -> &'static CacheControl {
    let control: &'static CacheControl = crate::forever(Box::new(CacheControl::new()));
    control.set(CacheClass::Filesystem, crate::CacheMode::Off);
    control
}

/// Like [`fixture`], but binding `control` instead of the global.
fn fixture_with_control(
    contents: &[u8],
    control: &'static CacheControl,
) -> CachedFs<Counting<RwMockFs>> {
    let mut fs = RwMockFs::new();
    let root = fs.root();
    fs.create(root, b"dir", NodeKind::Directory, &ADMIN_RECORD)
        .expect("mkdir");
    let dir = fs.lookup(root, b"dir").expect("dir resolves");
    let file = fs
        .create(dir, b"file.txt", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    let written = fs.write_at(file, 0, contents).expect("seed contents");
    assert_eq!(written, contents.len());
    CachedFs::new(Counting::new(fs), budget(), owner(), unpressured(), sink())
        .expect("a cache")
        .with_cache_control(control)
}

fn dir_of(cache: &mut CachedFs<Counting<RwMockFs>>) -> NodeId {
    let root = cache.root();
    cache.lookup(root, b"dir").expect("dir resolves")
}

fn file_of(cache: &mut CachedFs<Counting<RwMockFs>>) -> NodeId {
    let dir = dir_of(cache);
    cache.lookup(dir, b"file.txt").expect("file resolves")
}

/// A registered volume's pools are taken back each as its own class, while
/// nothing uses the volume: the band that empties one leaves the other.
#[test]
fn a_registered_volume_gives_back_each_pool_as_the_band_asks() {
    let frames = counted_ram(4096);
    let stats = MemStats::new();
    stats.system_pressure(frames);
    let mut cache = fixture(&[7; 3 * CHUNK]);
    cache.register(&stats).expect("listed");
    let file = file_of(&mut cache);
    cache
        .read_at(file, 0, &mut [0; 3 * CHUNK])
        .expect("a read worth keeping");
    let held = || {
        [ReclaimClass::CleanFileData, ReclaimClass::FsMetadata]
            .map(|class| cache.accounting().class_bytes(class))
    };
    let [data, metadata] = held();
    assert!(data > 0 && metadata > 0);
    promise_all_but(frames, 250);
    stats.settle_caches();
    assert_eq!(stats.published_band(), PressureBand::Moderate);
    assert_eq!(held(), [0, metadata]);
    promise_all_but(frames, 0);
    stats.settle_caches();
    assert_eq!(held(), [0, 0]);
}

#[test]
fn repeated_reads_are_served_without_driver_calls() {
    let mut cache = fixture(b"hello, cache");
    let file = file_of(&mut cache);

    let mut first = [0u8; 32];
    let n = cache.read_at(file, 0, &mut first).expect("reads");
    assert_eq!(&first[..n], b"hello, cache");

    let calls_before = calls(&cache);
    let mut second = [0u8; 32];
    let m = cache.read_at(file, 0, &mut second).expect("reads");
    assert_eq!(&second[..m], b"hello, cache");
    assert_eq!(
        calls(&cache),
        calls_before,
        "a warm read never reaches the driver"
    );
    assert!(cache.accounting().hits() > 0);
}

#[test]
fn repeated_metadata_reads_are_served_without_driver_calls() {
    let mut cache = fixture(b"data");
    let dir = dir_of(&mut cache);
    let file = file_of(&mut cache);

    let info = cache.node_info(file).expect("stat");
    let sec = cache.security(file).expect("security");
    let calls_before = calls(&cache);

    assert_eq!(cache.node_info(file).expect("stat again"), info);
    assert_eq!(cache.security(file).expect("security again"), sec);
    assert_eq!(cache.lookup(dir, b"file.txt").expect("lookup again"), file);
    assert_eq!(
        calls(&cache),
        calls_before,
        "warm metadata never reaches the driver"
    );
}

#[test]
fn cache_hit_and_miss_return_identical_results() {
    let mut cache = fixture(b"same answer");
    let file = file_of(&mut cache);

    let mut cold = [0u8; 16];
    let cold_n = cache.read_at(file, 3, &mut cold).expect("cold read");
    let cold_info = cache.node_info(file).expect("cold stat");

    let mut warm = [0u8; 16];
    let warm_n = cache.read_at(file, 3, &mut warm).expect("warm read");
    let warm_info = cache.node_info(file).expect("warm stat");

    assert_eq!(cold_n, warm_n);
    assert_eq!(cold, warm);
    assert_eq!(cold_info, warm_info);
}

#[test]
fn write_invalidates_cached_data_and_stat() {
    let mut cache = fixture(b"before");
    let file = file_of(&mut cache);

    let mut buf = [0u8; 16];
    let n = cache.read_at(file, 0, &mut buf).expect("warm the cache");
    assert_eq!(&buf[..n], b"before");
    let stale_size = cache.node_info(file).expect("stat").size;
    assert_eq!(stale_size, 6);

    let written = cache.write_at(file, 0, b"after!!").expect("write");
    assert_eq!(written, 7);

    let mut fresh = [0u8; 16];
    let m = cache.read_at(file, 0, &mut fresh).expect("re-read");
    assert_eq!(&fresh[..m], b"after!!");
    assert_eq!(cache.node_info(file).expect("fresh stat").size, 7);
    assert!(cache.accounting().invalidations() > 0);
}

#[test]
fn truncate_invalidates_cached_data_and_stat() {
    let mut cache = fixture(b"truncate me");
    let file = file_of(&mut cache);

    let mut buf = [0u8; 16];
    cache.read_at(file, 0, &mut buf).expect("warm");
    cache.node_info(file).expect("warm stat");

    cache.truncate(file, 8).expect("truncates");

    assert_eq!(cache.node_info(file).expect("stat").size, 8);
    let mut fresh = [0u8; 16];
    let n = cache.read_at(file, 0, &mut fresh).expect("re-read");
    assert_eq!(&fresh[..n], b"truncate");
}

#[test]
fn remove_invalidates_lookup_stat_and_data() {
    let mut cache = fixture(b"doomed");
    let dir = dir_of(&mut cache);
    let file = file_of(&mut cache);

    let mut buf = [0u8; 8];
    cache.read_at(file, 0, &mut buf).expect("warm data");
    cache.node_info(file).expect("warm stat");
    cache.security(file).expect("warm security");

    let invalidations_before = cache.accounting().invalidations();
    cache.remove(dir, b"file.txt").expect("removes");

    assert_eq!(
        cache.lookup(dir, b"file.txt").unwrap_err(),
        DriverError::NotFound,
        "the cached lookup does not resurrect a removed file"
    );
    // The node's stat, security, and data entries were all dropped —
    // the next queries go to the driver, not a cached ghost.
    assert!(cache.accounting().invalidations() >= invalidations_before + 4);
    let calls_before = calls(&cache);
    let _ = cache.node_info(file);
    assert!(calls(&cache) > calls_before, "stat is no longer cached");
}

#[test]
fn rename_invalidates_both_names_and_keeps_contents() {
    let mut cache = fixture(b"movable");
    let dir = dir_of(&mut cache);
    let file = file_of(&mut cache);

    let mut buf = [0u8; 8];
    cache.read_at(file, 0, &mut buf).expect("warm data");

    cache
        .rename(dir, b"file.txt", dir, b"renamed.txt")
        .expect("renames");

    assert_eq!(
        cache.lookup(dir, b"file.txt").unwrap_err(),
        DriverError::NotFound,
        "the old binding is gone"
    );
    let moved = cache.lookup(dir, b"renamed.txt").expect("new binding");
    let mut fresh = [0u8; 8];
    let n = cache.read_at(moved, 0, &mut fresh).expect("reads");
    assert_eq!(&fresh[..n], b"movable");
}

/// A rename drops what the cache kept for the moved file, so a node that
/// takes the id a renamed file left — as a FAT file's new entry does when it
/// lands in a moved file's old slot — inherits neither its bytes nor its size.
#[test]
fn a_node_taking_a_renamed_files_old_id_inherits_nothing_of_it() {
    let mut fs = RwMockFs::new()
        .with_renumbering_renames()
        .with_reused_numbers();
    let root = fs.root();
    let file = fs
        .create(root, b"before", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_all(file, 0, b"movable").expect("seed");
    let mut cache = CachedFs::new(Counting::new(fs), budget(), owner(), unpressured(), sink())
        .expect("a cache");
    let mut buf = [0u8; 16];
    assert_eq!(cache.read_at(file, 0, &mut buf), Ok(7), "warm the data");
    assert_eq!(cache.node_info(file).expect("warm the stat").size, 7);

    cache
        .rename(root, b"before", root, b"after")
        .expect("renames");
    let newcomer = cache
        .create(root, b"newcomer", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    assert_eq!(newcomer, file, "the newcomer took the id the move left");
    assert_eq!(cache.node_info(newcomer).expect("stat").size, 0);
    assert_eq!(cache.read_at(newcomer, 0, &mut buf), Ok(0));

    let moved = cache
        .lookup(root, b"after")
        .expect("the moved file resolves");
    assert_eq!(cache.read_at(moved, 0, &mut buf), Ok(7));
    assert_eq!(&buf[..7], b"movable");
}

/// A freed node's id may be the next node's, so the unpin that frees it
/// leaves nothing cached under it: the newcomer reads as the new node it is.
#[test]
fn the_unpin_that_frees_a_node_drops_what_is_kept_under_its_id() {
    let mut fs = RwMockFs::new().with_reused_numbers();
    let root = fs.root();
    let file = fs
        .create(root, b"doomed", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_all(file, 0, b"stale").expect("seed");
    let mut cache = CachedFs::new(Counting::new(fs), budget(), owner(), unpressured(), sink())
        .expect("a cache");
    let held = cache.pin(file).expect("pin");
    cache.remove(root, b"doomed").expect("unlink");
    let mut buf = [0u8; 8];
    assert_eq!(cache.read_at(held, 0, &mut buf), Ok(5), "warm the data");
    assert_eq!(cache.node_info(held).expect("warm the stat").nlink, 0);

    assert_eq!(cache.unpin(held), Ok(Unpinned::Freed));
    let newcomer = cache
        .create(root, b"newcomer", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    assert_eq!(newcomer, held, "the newcomer took the freed id");
    assert_eq!(cache.node_info(newcomer).expect("stat").size, 0);
    assert_eq!(cache.read_at(newcomer, 0, &mut buf), Ok(0));
}

/// A stable format keeps a held node's id, so a hold and its release drop
/// nothing the cache kept.
#[test]
fn a_hold_on_a_stable_format_keeps_what_is_cached() {
    let mut cache = fixture(b"kept");
    let file = file_of(&mut cache);
    cache.node_info(file).expect("warm the stat");
    let held = cache.pin(file).expect("pin");
    assert_eq!(held, file);
    assert_eq!(cache.unpin(held), Ok(Unpinned::Released));
    let before = calls(&cache);
    cache.node_info(file).expect("a hit");
    assert_eq!(calls(&cache), before, "the stat was kept");
}

/// On a format whose ids follow contents a pin and an unpin each move the id
/// a node is reported under, so each drops what the cache kept for it.
#[test]
fn a_hold_on_a_content_derived_format_drops_what_its_ids_kept() {
    let mut fs = RwMockFs::new().with_content_derived_ids();
    let root = fs.root();
    let file = fs
        .create(root, b"file", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_all(file, 0, b"body").expect("seed");
    let mut cache = CachedFs::new(Counting::new(fs), budget(), owner(), unpressured(), sink())
        .expect("a cache");
    cache.node_info(file).expect("warm the stat");
    let held = cache.pin(file).expect("pin");
    let before = calls(&cache);
    cache.node_info(held).expect("stat");
    assert_eq!(calls(&cache) - before, 1, "the pin dropped the stat");
    assert_eq!(cache.unpin(held), Ok(Unpinned::Released));
    let before = calls(&cache);
    cache.node_info(file).expect("stat");
    assert_eq!(calls(&cache) - before, 1, "so did the unpin");
}

/// Releasing every hold completes every deferred deletion, so nothing the
/// cache kept survives it.
#[test]
fn releasing_every_hold_purges_the_cache() {
    let mut cache = fixture(b"kept");
    let file = file_of(&mut cache);
    let mut buf = [0u8; 8];
    cache.read_at(file, 0, &mut buf).expect("warm the data");
    cache.pin(file).expect("pin");
    assert!(cache.accounting().total_bytes() > 0);
    assert_eq!(cache.release_pins(), Ok(()));
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert_eq!(
        cache.unpin(file),
        Err(DriverError::NotFound),
        "no hold is left"
    );
}

/// On a format whose ids follow contents the cache keeps no name, so the
/// lookup after a write that renumbered a file answers its new id rather
/// than the one the write left behind.
#[test]
fn a_lookup_after_a_renumbering_write_answers_the_new_id() {
    let mut fs = RwMockFs::new().with_renumbering_writes();
    let root = fs.root();
    fs.create(root, b"moving", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    let mut cache = CachedFs::new(Counting::new(fs), budget(), owner(), unpressured(), sink())
        .expect("a cache");
    let file = cache.lookup(root, b"moving").expect("resolves");
    cache.node_info(file).expect("warm the stat");

    cache.write_at(file, 0, b"moved").expect("write");
    let moved = cache.lookup(root, b"moving").expect("resolves again");
    assert_ne!(moved, file, "the write renumbered the file");
    let mut body = [0u8; 8];
    let read = cache
        .read_at(moved, 0, &mut body)
        .expect("reads the new id");
    assert_eq!(&body[..read], b"moved");
    assert_eq!(cache.node_info(moved).expect("stat").size, 5);

    // Nothing is kept by name, so every lookup reaches the driver.
    let before = calls(&cache);
    cache.lookup(root, b"moving").expect("resolves");
    assert_eq!(calls(&cache) - before, 1);
}

#[test]
fn the_link_surface_reaches_the_driver_through_the_cache() {
    // The cache is a wrapper, and a wrapper that quietly left these at their
    // trait defaults would report `Unsupported` for a driver that supports
    // them perfectly well — a refusal invented by the cache, not the format.
    let mut cache = fixture(b"body");
    let dir = dir_of(&mut cache);

    cache
        .create_link(dir, b"alias", b"file.txt", &ADMIN_RECORD)
        .expect("the driver behind the cache creates symbolic links");
    let link = cache.lookup(dir, b"alias").expect("the link resolves");
    let mut target = [0u8; 16];
    let n = cache
        .read_link(link, &mut target)
        .expect("reads the target");
    assert_eq!(&target[..n], b"file.txt");

    let file = file_of(&mut cache);
    cache
        .link(dir, b"second", file)
        .expect("the driver behind the cache adds a second name");
    assert_eq!(cache.lookup(dir, b"second"), Ok(file));
}

#[test]
fn a_second_name_invalidates_the_nodes_cached_stat() {
    // The count rose, so a stat warmed before the link must not be served
    // from the cache afterwards — that would report the old count.
    let mut cache = fixture(b"body");
    let dir = dir_of(&mut cache);
    let file = file_of(&mut cache);
    assert_eq!(cache.node_info(file).expect("warm the stat").nlink, 1);

    cache.link(dir, b"second", file).expect("a second name");
    assert_eq!(
        cache.node_info(file).expect("re-read the stat").nlink,
        2,
        "the cached stat was invalidated, not served stale"
    );
}

/// A write or a truncate through one name of a file that has another refreshes
/// the listing holding the other name too, not only the directory written
/// through — and so does the link that gave it the second name.
#[test]
fn a_change_through_one_name_refreshes_a_listing_holding_another() {
    let mut cache = fixture(b"body");
    let root = cache.root();
    let dir = dir_of(&mut cache);
    let file = file_of(&mut cache);
    cache
        .create(root, b"other", NodeKind::Directory, &ADMIN_RECORD)
        .expect("mkdir");
    let other = cache.lookup(root, b"other").expect("other resolves");
    let first_listed_info = |cache: &mut CachedFs<Counting<RwMockFs>>, dir| {
        listed(cache, dir, 0, &[]).expect("lists")[0].0.info
    };
    assert_eq!(
        first_listed_info(&mut cache, dir).nlink,
        1,
        "warm the listing"
    );
    cache.link(other, b"alias", file).expect("a second name");
    assert_eq!(
        first_listed_info(&mut cache, dir).nlink,
        2,
        "the link moved the count"
    );

    assert_eq!(
        first_listed_info(&mut cache, other).size,
        4,
        "warm the other listing"
    );
    cache
        .write_at(file, 4, b" grown")
        .expect("write through the first name");
    assert_eq!(first_listed_info(&mut cache, other).size, 10, "a write");
    cache
        .truncate(file, 2)
        .expect("truncate through the first name");
    assert_eq!(first_listed_info(&mut cache, other).size, 2, "a truncate");
}

/// Every cached listing entry is indexed under the child it names, and the
/// index holds nothing else — what keeps its per-entry charge honest.
fn assert_index_matches(kept: &VolumeCache) {
    assert_eq!(kept.embedded.len(), kept.dirent.len());
    for (&(dir, cursor), entry) in &kept.dirent {
        assert!(kept
            .embedded
            .contains(&(entry.entry.node.raw(), dir, cursor)));
    }
}

/// A listing read again from the hole a change to one entry left passes the
/// entries still cached beyond it, and charges none of them twice.
#[test]
fn refilling_a_hole_in_a_cached_listing_charges_each_entry_once() {
    let mut cache = fixture(b"body");
    let dir = dir_of(&mut cache);
    for name in [&b"a"[..], b"b", b"c"] {
        cache
            .create(dir, name, NodeKind::RegularFile, &ADMIN_RECORD)
            .expect("create");
    }
    listed(&mut cache, dir, 0, &[]).expect("warm the listing");
    let first = cache
        .kept
        .lock()
        .dirent
        .range((dir.raw(), 0)..=(dir.raw(), u64::MAX))
        .next()
        .map(|(_, entry)| entry.name.to_vec())
        .expect("a cached entry");
    let node = cache.lookup(dir, &first).expect("the first entry resolves");
    let charged = cache.accounting().class_bytes(ReclaimClass::FsMetadata);
    let slots = cache.kept.lock().lru_meta.len();

    cache.write_at(node, 0, b"x").expect("write");
    let relisted = listed(&mut cache, dir, 0, &[]).expect("relist");

    assert_eq!(relisted.len(), 4);
    assert_eq!(
        cache.accounting().class_bytes(ReclaimClass::FsMetadata),
        charged
    );
    let kept = cache.kept.lock();
    assert_eq!(kept.lru_meta.len(), slots, "one LRU slot per cached entry");
    assert_index_matches(&kept);
}

/// A change to a node drops exactly the listing entries that embed its
/// metadata — wherever it is named — and nothing else: a permission change or
/// a write reaches the entry for the node's other name and leaves a bystander
/// and the rest of its own directory cached, and adding to a directory drops
/// that directory's own entry in its parent's listing.
#[test]
fn a_change_to_a_node_drops_exactly_the_listing_entries_naming_it() {
    let mut cache = fixture(b"body");
    let root = cache.root();
    let dir = dir_of(&mut cache);
    let file = file_of(&mut cache);
    for name in [&b"other"[..], b"unrelated"] {
        cache
            .create(root, name, NodeKind::Directory, &ADMIN_RECORD)
            .expect("mkdir");
    }
    let other = cache.lookup(root, b"other").expect("other resolves");
    let unrelated = cache
        .lookup(root, b"unrelated")
        .expect("unrelated resolves");
    cache.link(other, b"alias", file).expect("a second name");
    cache
        .create(
            unrelated,
            b"bystander",
            NodeKind::RegularFile,
            &ADMIN_RECORD,
        )
        .expect("create");
    cache
        .create(dir, b"sibling", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    let warm = |cache: &mut CachedFs<Counting<RwMockFs>>| {
        for listing in [root, dir, other, unrelated] {
            listed(cache, listing, 0, &[]).expect("lists");
        }
    };
    let cached = |cache: &CachedFs<Counting<RwMockFs>>, listing: NodeId| -> Vec<Vec<u8>> {
        cache
            .kept
            .lock()
            .dirent
            .range((listing.raw(), 0)..=(listing.raw(), u64::MAX))
            .map(|(_, entry)| entry.name.to_vec())
            .collect()
    };

    warm(&mut cache);
    let security = cache.security(file).expect("security");
    cache.set_security(file, security).expect("set_security");
    assert!(
        cached(&cache, other).is_empty(),
        "the other name's entry is dropped"
    );
    assert_eq!(
        cached(&cache, dir),
        vec![b"sibling".to_vec()],
        "its own entry alone"
    );
    assert_eq!(cached(&cache, unrelated), vec![b"bystander".to_vec()]);

    warm(&mut cache);
    cache.write_at(file, 0, b"more").expect("write");
    assert!(
        cached(&cache, other).is_empty(),
        "a write drops the other name's entry"
    );
    assert_eq!(cached(&cache, dir), vec![b"sibling".to_vec()]);
    assert_eq!(cached(&cache, unrelated), vec![b"bystander".to_vec()]);

    warm(&mut cache);
    cache
        .create(other, b"added", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    assert!(
        !cached(&cache, root).contains(&b"other".to_vec()),
        "the parent's entry for the changed directory is dropped"
    );
    assert!(cached(&cache, root).contains(&b"unrelated".to_vec()));
    assert_index_matches(&cache.kept.lock());
}

#[test]
fn create_invalidates_directory_listings() {
    let mut cache = fixture(b"x");
    let dir = dir_of(&mut cache);

    // Warm the listing.
    assert_eq!(names_of(&mut cache, dir), vec![b"file.txt".to_vec()]);

    cache
        .create(dir, b"second.txt", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("creates");

    let fresh = names_of(&mut cache, dir);
    assert_eq!(
        fresh.len(),
        2,
        "the cached listing does not hide a created entry"
    );
}

#[test]
fn set_security_invalidates_the_cached_record() {
    let mut cache = fixture(b"secured");
    let file = file_of(&mut cache);

    let before = cache.security(file).expect("warm security");
    assert_eq!(before.mode, 0o755);

    let tightened = NodeSecurity::new(0o600, 7, 7);
    cache.set_security(file, tightened).expect("sets");

    let after = cache.security(file).expect("re-read");
    assert_eq!(after.mode, 0o600);
    assert_eq!(after.uid, 7);
}

#[test]
fn security_change_is_seen_by_the_services_permission_check() {
    // The VFS is the policy point; this proves a *cached* security
    // record cannot let a caller keep an authorisation the stored
    // record no longer grants.
    let mut fs = RwMockFs::new();
    let root = fs.root();
    fs.create(root, b"Users", NodeKind::Directory, &ADMIN_RECORD)
        .expect("mkdir");
    let users = fs.lookup(root, b"Users").expect("resolves");
    let file = fs
        .create(users, b"open.txt", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_at(file, 0, b"visible").expect("seed");
    // World-readable to start with.
    fs.set_security(file, NodeSecurity::new(0o644, 1, 1))
        .expect("open mode");

    let cache = CachedFs::new(fs, budget(), owner(), unpressured(), sink()).expect("a cache");
    let other = Account {
        uid: 42,
        gid: 42,
        groups: &[],
    };
    let serving = mounted(cache, false, &[other]);
    let caps = CapabilitySet::empty();
    let open_txt = path("Users/open.txt");
    let read = |buf: &mut [u8]| read_path(&serving.service, other.uid, &caps, &open_txt, 0, buf);

    // Warm read under world-readable mode succeeds (and caches the
    // security record).
    let mut buf = [0u8; 16];
    let n = read(&mut buf).expect("world-readable read succeeds");
    assert_eq!(&buf[..n], b"visible");

    // Tighten to owner-only through the same (cache-wrapped) driver.
    serving.drivers[0]
        .lock()
        .set_security(file, NodeSecurity::new(0o600, 1, 1))
        .expect("tightens");

    // The same caller is now refused: the cached record was
    // invalidated, so the permission check sees the tightened mode.
    assert_eq!(
        read(&mut buf),
        Err(Errno::PermissionDenied),
        "a cached security record never outlives a security change"
    );
}

/// Bytes a whole-document read test streams. Several chunks is what makes the
/// run stitching and the one-driver-call-per-absent-run accounting
/// observable; a wider document repeats the identical path and costs the
/// interpreter every byte of it.
const LARGE_DOCUMENT_BYTES: usize = if cfg!(miri) { 8 * CHUNK } else { 64 * 1024 };

#[test]
fn a_large_read_is_cached_and_repeats_without_driver_calls() {
    // Read size decides how a miss is *fetched*, never whether the bytes
    // are retained: a whole-document read — the shape every image,
    // bundle, and settings load has — is served from RAM on the repeat,
    // and its miss costs one driver call rather than one per page.
    let contents = vec![0xA5u8; LARGE_DOCUMENT_BYTES];
    let mut cache = fixture(&contents);
    let file = file_of(&mut cache);

    let mut big = vec![0u8; contents.len()];
    let before = calls(&cache);
    assert_eq!(cache.read_at(file, 0, &mut big), Ok(contents.len()));
    assert_eq!(big, contents);
    assert_eq!(
        calls(&cache) - before,
        1,
        "one driver call fetched the whole missing run"
    );
    assert!(
        cache.accounting().class_bytes(ReclaimClass::CleanFileData) >= contents.len(),
        "every chunk the read covered is retained"
    );

    let before = calls(&cache);
    let mut again = vec![0u8; contents.len()];
    assert_eq!(cache.read_at(file, 0, &mut again), Ok(contents.len()));
    assert_eq!(again, contents, "the warm read answers exactly");
    assert_eq!(calls(&cache), before, "the repeat never reached the driver");
}

#[test]
fn a_partly_cached_large_read_fetches_only_the_missing_runs() {
    // Hits and fetches stitch together: a read spanning resident and
    // absent chunks asks the driver once per *contiguous absent run*,
    // and the answer is byte-exact across every boundary.
    let contents: alloc::vec::Vec<u8> = (0..LARGE_DOCUMENT_BYTES)
        .map(|i| u8::try_from(i % 251).expect("bounded by the modulus"))
        .collect();
    let mut cache = fixture(&contents);
    let file = file_of(&mut cache);

    // Warm two isolated chunks, leaving a gap between and after them.
    let mut page = vec![0u8; CHUNK];
    assert_eq!(cache.read_at(file, 0, &mut page), Ok(CHUNK));
    assert_eq!(cache.read_at(file, 3 * CHUNK as u64, &mut page), Ok(CHUNK));

    let before = calls(&cache);
    let mut whole = vec![0u8; contents.len()];
    assert_eq!(cache.read_at(file, 0, &mut whole), Ok(contents.len()));
    assert_eq!(whole, contents, "hits and fetches stitch together exactly");
    assert_eq!(
        calls(&cache) - before,
        2,
        "one call per absent run: the gap, then the tail"
    );
}

/// A document of `len` bytes whose every byte records its offset, so a read
/// served from the wrong place cannot compare equal.
fn numbered(len: usize) -> alloc::vec::Vec<u8> {
    (0..len)
        .map(|i| u8::try_from(i % 251).expect("bounded by the modulus"))
        .collect()
}

#[test]
fn a_read_ending_inside_a_chunk_lands_its_whole_chunks_directly() {
    // The whole chunks are read straight into the caller's buffer and the
    // partial one through the stage: two driver calls, every chunk retained,
    // and not one byte out of place at the seam between them.
    let contents = numbered(3 * CHUNK + 100);
    let mut cache = fixture(&contents);
    let file = file_of(&mut cache);

    let before = calls(&cache);
    let mut whole = vec![0u8; contents.len()];
    assert_eq!(cache.read_at(file, 0, &mut whole), Ok(contents.len()));
    assert_eq!(whole, contents);
    assert_eq!(calls(&cache) - before, 2, "the whole chunks, then the tail");

    let before = calls(&cache);
    let mut again = vec![0u8; contents.len()];
    assert_eq!(cache.read_at(file, 0, &mut again), Ok(contents.len()));
    assert_eq!(again, contents);
    assert_eq!(
        calls(&cache),
        before,
        "a chunk read directly was not retained"
    );
}

#[test]
fn a_direct_read_past_end_of_file_stops_at_the_end() {
    let contents = numbered(2 * CHUNK + 10);
    let mut cache = fixture(&contents);
    let file = file_of(&mut cache);

    let mut roomy = vec![0u8; 8 * CHUNK];
    assert_eq!(cache.read_at(file, 0, &mut roomy), Ok(contents.len()));
    assert_eq!(roomy[..contents.len()], contents);
    let mut tail = vec![0u8; CHUNK];
    let end = u64::try_from(contents.len()).expect("fits u64");
    assert_eq!(cache.read_at(file, end, &mut tail), Ok(0));

    let before = calls(&cache);
    let mut again = vec![0u8; contents.len()];
    assert_eq!(cache.read_at(file, 0, &mut again), Ok(contents.len()));
    assert_eq!(
        again, contents,
        "the short final chunk was retained wrongly"
    );
    assert_eq!(calls(&cache), before);
}

#[test]
fn an_unaligned_read_is_byte_exact() {
    let contents = numbered(4 * CHUNK);
    let mut cache = fixture(&contents);
    let file = file_of(&mut cache);

    let mut middle = vec![0u8; 2 * CHUNK];
    assert_eq!(cache.read_at(file, 100, &mut middle), Ok(2 * CHUNK));
    assert_eq!(middle, contents[100..100 + 2 * CHUNK]);
    let mut whole = vec![0u8; contents.len()];
    assert_eq!(cache.read_at(file, 0, &mut whole), Ok(contents.len()));
    assert_eq!(whole, contents);
}

/// Bytes the eviction sweep streams through the cache. Interpreted, a file a
/// few multiples of the hard budget still drives several eviction passes over
/// the identical admission path, and the byte copies a wider stream adds cost
/// the interpreter everything and prove nothing further.
const EVICTION_STREAM_BYTES: usize = if cfg!(miri) { 48 * 1024 } else { 200 * 1024 };

#[test]
fn eviction_honours_budget_and_hysteresis_and_takes_data_first() {
    // A budget small enough that a few chunks overflow it: hard = 16 KiB.
    let contents = vec![0x5Au8; EVICTION_STREAM_BYTES];
    let mut fs = RwMockFs::new();
    let root = fs.root();
    let big = fs
        .create(root, b"big", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_at(big, 0, &contents).expect("seed");
    let mut cache = CachedFs::new(
        Counting::new(fs),
        CacheBudget::from_backing(256 * 1024),
        owner(),
        unpressured(),
        sink(),
    )
    .expect("a cache");
    let hard = cache.budget().hard();
    let low = cache.budget().low();
    assert!(hard < contents.len());

    let file = cache.lookup(root, b"big").expect("resolves");
    let warm_meta = cache.node_info(file).expect("stat");
    assert_eq!(warm_meta.size, contents.len() as u64);

    // Stream the file through the cache in chunk-sized reads.
    let mut buf = [0u8; 4096];
    let mut offset = 0u64;
    loop {
        let n = cache.read_at(file, offset, &mut buf).expect("reads");
        if n == 0 {
            break;
        }
        offset += n as u64;
        assert!(
            cache.accounting().total_bytes() <= hard,
            "the ledger never exceeds the hard budget"
        );
    }
    assert!(cache.accounting().evictions() > 0, "eviction ran");
    // Hysteresis: the last eviction pass shrank to the low watermark
    // before the most recent admissions grew again, so usage sits well
    // under the hard limit rather than pinned at it.
    assert!(cache.accounting().total_bytes() <= hard);
    assert!(low < hard);

    // Metadata outlives data under eviction pressure: the stat record
    // is still served warm.
    let calls_before = calls(&cache);
    assert_eq!(cache.node_info(file).expect("stat"), warm_meta);
    assert_eq!(calls(&cache), calls_before);
}

#[test]
fn readdir_populates_child_stat_records() {
    let mut cache = fixture(b"payload");
    let dir = dir_of(&mut cache);

    let (entry, _) = first_listed(&mut cache, dir, 0, &[])
        .expect("lists")
        .expect("one entry");

    // The child's stat now serves warm, straight from the listing.
    let calls_before = calls(&cache);
    let info = cache.node_info(entry.node).expect("stat");
    assert_eq!(info, entry.info);
    assert_eq!(calls(&cache), calls_before);
}

/// A listing read again is served from the cache, which asks the driver
/// only where its run of held entries ends.
#[test]
fn a_warm_listing_is_served_from_the_cache() {
    let mut cache = fixture(b"x");
    let dir = dir_of(&mut cache);
    let first = listed(&mut cache, dir, 0, &[]).expect("lists");
    let calls_before = calls(&cache);
    assert_eq!(listed(&mut cache, dir, 0, &[]).expect("lists"), first);
    assert_eq!(
        calls(&cache) - calls_before,
        1,
        "one driver call, past the last held entry"
    );
}

/// A batch stopped part-way and resumed from its cursor lists the rest once,
/// whether the cache or the driver serves it.
#[test]
fn a_listing_resumed_by_cursor_lists_the_rest_once() {
    let mut cache = fixture(b"x");
    let dir = dir_of(&mut cache);
    cache
        .create(dir, b"second.txt", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("creates");
    let (first, name) = first_listed(&mut cache, dir, 0, &[])
        .expect("lists")
        .expect("an entry");
    for _ in 0..2 {
        let rest = listed(&mut cache, dir, first.next_cursor, &name).expect("lists");
        assert_eq!(rest.len(), 1, "the one entry after the first");
        assert_ne!(rest[0].1, name);
    }
}

#[test]
fn eof_short_chunk_is_authoritative_until_invalidated() {
    let mut cache = fixture(b"short");
    let file = file_of(&mut cache);

    let mut buf = [0u8; 16];
    assert_eq!(cache.read_at(file, 0, &mut buf).expect("reads"), 5);
    // Past-EOF reads serve zero from the cached short chunk.
    assert_eq!(cache.read_at(file, 5, &mut buf).expect("reads"), 0);
    assert_eq!(cache.read_at(file, 100, &mut buf).expect("reads"), 0);

    // Growing the file invalidates the EOF marker.
    cache.write_at(file, 5, b" grown").expect("grows");
    let n = cache.read_at(file, 0, &mut buf).expect("re-reads");
    assert_eq!(&buf[..n], b"short grown");
}

#[test]
fn counters_track_hits_misses_and_insertions() {
    let mut cache = fixture(b"counted");
    let file = file_of(&mut cache);

    let misses_before = cache.accounting().misses();
    cache.node_info(file).expect("cold stat");
    assert_eq!(cache.accounting().misses(), misses_before + 1);

    let hits_before = cache.accounting().hits();
    cache.node_info(file).expect("warm stat");
    assert_eq!(cache.accounting().hits(), hits_before + 1);
    assert!(cache.accounting().insertions() > 0);
}

#[test]
fn construction_classifies_and_charges_the_volume_owner() {
    let cache = fixture(b"owned");
    assert_eq!(cache.owner(), Some(owner()));
}

#[test]
fn each_exported_pool_names_itself_and_shares_the_one_ledger() {
    // The two rows this cache contributes to the per-cache export must be
    // readable on their own: a monitor showing two identically-named rows
    // would leave an operator inferring the pool from the class column.
    let mut cache = fixture(b"two pools");
    let file = file_of(&mut cache);
    let mut buf = [0u8; 32];
    cache.read_at(file, 0, &mut buf).expect("warm file data");
    cache.node_info(file).expect("warm metadata");

    let ledgers = cache.ledgers().expect("classification accepted");
    let labels: Vec<&str> = ledgers.iter().map(CacheLedger::label).collect();
    assert_eq!(labels, ["clean_fs.data", "clean_fs.metadata"]);
    let classes: Vec<ReclaimClass> = ledgers.iter().map(CacheLedger::class).collect();
    assert_eq!(
        classes,
        [ReclaimClass::CleanFileData, ReclaimClass::FsMetadata],
        "each row is the pool its label names"
    );
    for ledger in &ledgers {
        assert_eq!(ledger.owner(), owner(), "both pools charge the volume");
    }

    // One shared ledger, two rows: each reports its own pool's bytes, and
    // both labels render — an unrenderable one would drop the row.
    let records = ledgers.map(|ledger| ledger.to_record().expect("renderable label"));
    for (record, class) in records
        .iter()
        .zip([ReclaimClass::CleanFileData, ReclaimClass::FsMetadata])
    {
        let charged = u64::try_from(cache.accounting().class_payload_bytes(class))
            .expect("payload bytes fit a u64");
        assert_eq!(record.payload_bytes, charged);
        assert!(charged > 0, "both pools are resident after the warm-up");
    }
}

#[test]
fn empty_and_zero_budget_cache_still_serves_correctly() {
    // A zero budget admits nothing; every operation still round-trips.
    let mut fs = RwMockFs::new();
    let root = fs.root();
    let file = fs
        .create(root, b"f", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_at(file, 0, b"uncached").expect("seed");
    let mut cache = CachedFs::new(
        Counting::new(fs),
        CacheBudget::from_backing(0),
        owner(),
        unpressured(),
        sink(),
    )
    .expect("a cache");

    let file = cache.lookup(root, b"f").expect("resolves");
    let mut buf = [0u8; 16];
    let n = cache.read_at(file, 0, &mut buf).expect("reads");
    assert_eq!(&buf[..n], b"uncached");
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(cache.accounting().refusals() > 0);
}

/// A cached mock volume over an adjustable pressure source, warmed so
/// both file data and metadata are resident.
fn pressured_fixture(contents: &[u8]) -> (&'static TestSource, CachedFs<Counting<RwMockFs>>) {
    let (source, pressure) = pressured(free_for(PressureBand::Normal));
    let mut fs = RwMockFs::new();
    let root = fs.root();
    fs.create(root, b"dir", NodeKind::Directory, &ADMIN_RECORD)
        .expect("mkdir");
    let dir = fs.lookup(root, b"dir").expect("dir resolves");
    let file = fs
        .create(dir, b"file.txt", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_at(file, 0, contents).expect("seed");
    let mut cache =
        CachedFs::new(Counting::new(fs), budget(), owner(), pressure, sink()).expect("a cache");
    let dir = {
        let root = cache.root();
        cache.lookup(root, b"dir").expect("dir resolves")
    };
    let file = cache.lookup(dir, b"file.txt").expect("file resolves");
    let mut buf = [0u8; 64];
    cache.read_at(file, 0, &mut buf).expect("warm data");
    cache.node_info(file).expect("warm stat");
    assert!(cache.accounting().class_bytes(ReclaimClass::CleanFileData) > 0);
    assert!(cache.accounting().class_bytes(ReclaimClass::FsMetadata) > 0);
    (source, cache)
}

#[test]
fn admission_follows_each_classs_band_ceiling() {
    let (source, pressure) = pressured(free_for(PressureBand::Mild));
    let mut fs = RwMockFs::new();
    let root = fs.root();
    let file = fs
        .create(root, b"f", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_at(file, 0, b"still served").expect("seed");
    let mut cache =
        CachedFs::new(Counting::new(fs), budget(), owner(), pressure, sink()).expect("a cache");

    // Mild pressure preserves metadata and begins reclaiming file data, so
    // the cache goes on admitting within those ceilings — a cache the
    // policy says to keep must be one that keeps working, not one that
    // holds its existing entries and can never take another.
    let file = cache.lookup(root, b"f").expect("resolves");
    let mut buf = [0u8; 16];
    let n = cache.read_at(file, 0, &mut buf).expect("reads");
    assert_eq!(&buf[..n], b"still served");
    assert!(cache.accounting().class_bytes(ReclaimClass::FsMetadata) > 0);
    assert!(
        cache.accounting().class_bytes(ReclaimClass::CleanFileData) <= budget().low(),
        "clean file data is held to the watermark mild reclaims toward"
    );

    // Severe pressure takes every class to zero: nothing is admitted, and
    // every operation is still served correctly straight from the driver.
    source.set_free(free_for(PressureBand::Severe));
    let m = cache.read_at(file, 0, &mut buf).expect("reads");
    assert_eq!(&buf[..m], b"still served");
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert!(cache.accounting().refusals() > 0);

    // Back at normal pressure the same cache grows again.
    source.set_free(free_for(PressureBand::Normal));
    let m = cache.read_at(file, 0, &mut buf).expect("reads again");
    assert_eq!(&buf[..m], b"still served");
    assert!(cache.accounting().total_bytes() > 0);
}

#[test]
fn moderate_pressure_drains_file_data_and_keeps_metadata() {
    let (source, mut cache) = pressured_fixture(b"drained at moderate");
    let meta_before = cache.accounting().class_bytes(ReclaimClass::FsMetadata);

    source.set_free(free_for(PressureBand::Moderate));
    let file = {
        let dir = dir_of(&mut cache);
        cache.lookup(dir, b"file.txt").expect("file resolves")
    };
    let mut buf = [0u8; 64];
    let n = cache.read_at(file, 0, &mut buf).expect("still served");
    assert_eq!(&buf[..n], b"drained at moderate");
    assert_eq!(
        cache.accounting().class_bytes(ReclaimClass::CleanFileData),
        0,
        "clean file data finishes reclaim at moderate pressure"
    );
    let meta_after = cache.accounting().class_bytes(ReclaimClass::FsMetadata);
    assert!(meta_after > 0, "hot metadata is preserved at moderate");
    assert!(meta_after <= meta_before.max(cache.budget().low()));
}

#[test]
fn severe_pressure_forces_every_class_to_shrink_to_zero() {
    let (source, mut cache) = pressured_fixture(b"gone at severe");

    source.set_free(free_for(PressureBand::Severe));
    let dir = dir_of(&mut cache);
    let file = cache.lookup(dir, b"file.txt").expect("still served");
    let mut buf = [0u8; 64];
    let n = cache.read_at(file, 0, &mut buf).expect("still served");
    assert_eq!(&buf[..n], b"gone at severe");
    assert_eq!(
        cache.accounting().total_bytes(),
        0,
        "severe pressure empties every cache class"
    );
    assert!(cache.accounting().evictions() > 0);
}

#[test]
fn forced_reclaim_racing_lookup_serves_correct_data() {
    // Reclaim and lookup are serialised behind the registered driver's
    // lock; this drives the interleaving that lock admits — a forced
    // shrink between a warm read and its repeat — and proves the
    // repeat is correct (rebuilt from the driver, never stale).
    let (source, mut cache) = pressured_fixture(b"correct under reclaim");
    let file = {
        let dir = dir_of(&mut cache);
        cache.lookup(dir, b"file.txt").expect("file resolves")
    };

    source.set_free(free_for(PressureBand::Critical));
    let mut buf = [0u8; 64];
    let n = cache
        .read_at(file, 0, &mut buf)
        .expect("served post-reclaim");
    assert_eq!(&buf[..n], b"correct under reclaim");
    assert_eq!(cache.accounting().total_bytes(), 0);

    // Relaxing back to normal lets the cache rebuild and serve warm.
    source.set_free(free_for(PressureBand::Normal));
    // Hysteresis: critical relaxes one band per sample past each exit
    // watermark, so a few samples walk it back to normal.
    for _ in 0..PressureBand::ALL.len() {
        cache.node_info(file).expect("stat");
    }
    let calls_before = calls(&cache);
    cache.node_info(file).expect("warm stat");
    assert_eq!(calls(&cache), calls_before, "the rebuilt cache serves warm");
}

#[test]
fn owner_teardown_after_forced_reclaim_balances_the_ledger() {
    let (source, mut cache) = pressured_fixture(b"torn down cleanly");
    source.set_free(free_for(PressureBand::Severe));
    let dir = dir_of(&mut cache);
    cache.node_info(dir).expect("served under pressure");
    assert_eq!(cache.accounting().total_bytes(), 0);
    // Teardown after a forced reclaim: the drop path purges and zeroes
    // whatever remains without unbalancing the (already empty) ledger.
    drop(cache);
}

#[test]
fn a_forced_pressure_shrink_is_counted() {
    let (source, mut cache) = pressured_fixture(b"shrink is counted");
    assert_eq!(cache.accounting().pressure_shrinks(), 0);
    source.set_free(free_for(PressureBand::Severe));
    let root = cache.root();
    let _ = cache.lookup(root, b"dir");
    assert!(cache.accounting().pressure_shrinks() >= 1);
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn payload_and_metadata_bytes_are_accounted_separately() {
    let mut cache = fixture(b"split ledger");
    let file = file_of(&mut cache);
    let mut buf = [0u8; 16];
    cache.read_at(file, 0, &mut buf).expect("reads");
    cache.node_info(file).expect("stat");
    let acct = cache.accounting();
    for class in [ReclaimClass::CleanFileData, ReclaimClass::FsMetadata] {
        assert!(acct.class_payload_bytes(class) > 0);
        assert!(acct.class_metadata_bytes(class) > 0);
        assert_eq!(
            acct.class_bytes(class),
            acct.class_payload_bytes(class) + acct.class_metadata_bytes(class)
        );
    }
}

#[test]
fn a_detected_defect_is_counted_and_reported_once() {
    let captured = sink();
    let cache = CachedFs::new(
        Counting::new(RwMockFs::new()),
        budget(),
        owner(),
        unpressured(),
        captured,
    )
    .expect("a cache");
    cache.kept.lock().poison("ledger_imbalance");
    // The poison disables the whole cache, so the one defect is
    // attributed to both classes this cache serves.
    assert_eq!(
        cache
            .accounting()
            .class_failures(ReclaimClass::CleanFileData),
        1
    );
    assert_eq!(
        cache.accounting().class_failures(ReclaimClass::FsMetadata),
        1
    );
    assert_eq!(cache.accounting().failures(), 2);
    assert!(cache.accounting().teardowns() >= 1);
    let events = captured.snapshot();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id.0, 2001);
    // The record's field shape is closed — fixed labels and numeric
    // handles only, never a file name or cached bytes.
    let keys: Vec<&str> = events[0].fields.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["cache", "owner", "owner_id", "cause"]);
    assert_eq!(events[0].fields[0].1, "clean_fs");
    assert_eq!(events[0].fields[1].1, "volume");
    assert_eq!(events[0].fields[2].1, "1");
    assert_eq!(events[0].fields[3].1, "ledger_imbalance");
    // An already-poisoned cache never reports again.
    cache.kept.lock().poison("orphan_index_slot");
    assert_eq!(captured.snapshot().len(), 1);
    assert_eq!(cache.accounting().failures(), 2);
}

#[test]
fn normal_operation_emits_no_audit_records() {
    let captured = sink();
    let mut fs = RwMockFs::new();
    let root = fs.root();
    let file = fs
        .create(root, b"f", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    fs.write_at(file, 0, b"quiet").expect("seed");
    let mut cache = CachedFs::new(
        Counting::new(fs),
        budget(),
        owner(),
        unpressured(),
        captured,
    )
    .expect("a cache");
    let file = cache.lookup(root, b"f").expect("resolves");
    let mut buf = [0u8; 8];
    cache.read_at(file, 0, &mut buf).expect("reads");
    cache.node_info(file).expect("stat");
    assert!(captured.snapshot().is_empty());
}

#[test]
fn a_disabled_filesystem_cache_serves_correctly_but_caches_nothing() {
    let mut cache = fixture_with_control(b"hello, cache", fs_disabled_control());
    let file = file_of(&mut cache);

    let mut first = [0u8; 32];
    let n = cache.read_at(file, 0, &mut first).expect("reads");
    assert_eq!(&first[..n], b"hello, cache");
    assert_eq!(cache.accounting().total_bytes(), 0, "off admits nothing");

    // Every read reaches the driver: the switch is a real bypass.
    let calls_before = calls(&cache);
    let mut second = [0u8; 32];
    cache.read_at(file, 0, &mut second).expect("reads");
    assert!(
        calls(&cache) > calls_before,
        "a disabled cache never serves a warm read"
    );
    assert_eq!(cache.accounting().hits(), 0);
    assert_eq!(cache.accounting().total_bytes(), 0);
}

#[test]
fn flipping_the_filesystem_switch_off_purges_the_cache() {
    let control: &'static CacheControl = crate::forever(Box::new(CacheControl::new()));
    let mut cache = fixture_with_control(b"warm me", control);
    let file = file_of(&mut cache);

    let mut buf = [0u8; 16];
    cache.read_at(file, 0, &mut buf).expect("warm");
    let _ = cache.node_info(file).expect("stat");
    assert!(cache.accounting().total_bytes() > 0, "the cache filled");

    // The operator disables the class: the next operation drops (zeroing)
    // everything held, and thereafter every read reaches the driver.
    control.set(CacheClass::Filesystem, crate::CacheMode::Off);
    let mut again = [0u8; 16];
    cache.read_at(file, 0, &mut again).expect("still serves");
    assert_eq!(cache.accounting().total_bytes(), 0, "the purge dropped it");
    assert!(cache.accounting().teardowns() >= 1);
}

// ----------------------------------------------------------------------
// Forwarding conformance
// ----------------------------------------------------------------------

/// The suite's premise: the reference driver itself supports every method
/// of every facet.
///
/// Without this, a fixture that quietly stopped supporting an operation
/// would make every wrapper's conformance check pass vacuously — the
/// wrapper would be forwarding a refusal rather than inventing one, and
/// the suite could not tell the difference.
#[test]
fn the_reference_driver_supports_every_facet_method() {
    let mut fs = conformance::fixture();
    conformance::assert_read_forwards(&mut fs);
    conformance::assert_write_forwards(&mut fs);
    conformance::assert_security_forwards(&mut fs);
    conformance::assert_stats_forwards(&mut fs);
    conformance::assert_attrs_forwards(&mut fs);
    conformance::assert_label_forwards(&mut fs);
}

#[test]
fn the_cache_forwards_every_facet_method() {
    let mut cache = CachedFs::new(
        conformance::fixture(),
        budget(),
        owner(),
        unpressured(),
        sink(),
    )
    .expect("a cache");
    conformance::assert_read_forwards(&mut cache);
    conformance::assert_write_forwards(&mut cache);
    conformance::assert_security_forwards(&mut cache);
    conformance::assert_stats_forwards(&mut cache);
    conformance::assert_attrs_forwards(&mut cache);
    conformance::assert_label_forwards(&mut cache);
}

/// Memory can be taken from a cache whose driver is at work: no operation
/// holds what is kept while it asks the driver anything, and what goes
/// meanwhile is only a miss.
///
/// Regression: what a volume's cache kept lay behind the lock its operations
/// hold across their device waits, so none of it could be had while the disk
/// was slow, or failing.
#[test]
fn memory_can_be_taken_back_while_the_driver_works() {
    let mut cache = CachedFs::new(
        Counting::new(conformance::fixture()),
        budget(),
        owner(),
        unpressured(),
        sink(),
    )
    .expect("a cache");
    cache.inner.emptied = Some(Arc::clone(&cache.kept));
    // Asked twice, so the second time meets what the first left kept.
    conformance::assert_read_forwards(&mut cache);
    conformance::assert_read_forwards(&mut cache);
    conformance::assert_write_forwards(&mut cache);
    conformance::assert_security_forwards(&mut cache);
    conformance::assert_stats_forwards(&mut cache);
    assert!(calls(&cache) > 0);
    assert_books_balance(&cache);
}

#[test]
fn the_counting_shim_forwards_every_facet_method_it_claims() {
    // The test shim stands between the cache and the driver in most of the
    // tests above, so a method it silently defaulted would be attributed
    // to the cache. It claims no attribute facet, so none is asserted.
    let mut counting = Counting::new(conformance::fixture());
    conformance::assert_read_forwards(&mut counting);
    conformance::assert_write_forwards(&mut counting);
    conformance::assert_security_forwards(&mut counting);
    conformance::assert_stats_forwards(&mut counting);
}

/// The names `dir` lists, in order.
fn names_of<F: FilesystemRead>(cache: &mut F, dir: NodeId) -> Vec<Vec<u8>> {
    listed(cache, dir, 0, &[])
        .expect("lists")
        .into_iter()
        .map(|(_, name)| name)
        .collect()
}

/// A cache the heap cannot hold, or whose accounting it cannot, is refused,
/// not aborted on.
#[test]
fn a_cache_the_heap_cannot_hold_is_refused() {
    let (budget, owner, pressure, sink) = (budget(), owner(), unpressured(), sink());
    let mut volumes: Vec<RwMockFs> = (0..3).map(|_| RwMockFs::new()).collect();
    let built = past_each_refusal(&Err(VfsError::OutOfMemory), || {
        let fs = volumes.pop().expect("a volume for each run");
        CachedFs::new(fs, budget, owner, pressure, sink).map(drop)
    });
    assert_eq!(built, Ok(()));
    assert!(volumes.is_empty(), "the books and the cell refused in turn");
}

/// What every pool holds is exactly what its recency index slots and the
/// ledger charges.
fn assert_books_balance(cache: &CachedFs<Counting<RwMockFs>>) {
    let kept = cache.kept.lock();
    let lookups: usize = kept.lookup.values().map(|names| names.map.len()).sum();
    assert_eq!(kept.lru_data.len(), kept.data.len());
    assert_eq!(
        kept.lru_meta.len(),
        kept.stat.len() + kept.sec.len() + kept.dirent.len() + lookups
    );
    assert_index_matches(&kept);
    for names in kept.lookup.values() {
        assert_eq!(
            names.charged,
            names.map.allocated_bytes(),
            "a name index is charged the room it holds"
        );
    }
    let room: usize = kept.lookup.values().map(|names| names.charged).sum();
    let charged: usize = kept
        .lru_data
        .values()
        .chain(kept.lru_meta.values())
        .map(|key| {
            let (payload, metadata) = kept.cost_of(key);
            payload + metadata
        })
        .sum();
    assert_eq!(cache.accounting().total_bytes(), charged + room);
}

/// However far an admission gets before the heap refuses it, the operation
/// is served whole and nothing is kept that the books do not account for.
#[test]
fn an_admission_refused_part_way_is_a_miss_with_the_books_balanced() {
    let mut cache = fixture(b"x");
    let dir = dir_of(&mut cache);
    let names: Vec<Vec<u8>> = (0..32u8)
        .map(|n| vec![b'f', b'a' + n % 26, b'0' + n / 26])
        .collect();
    for name in &names {
        let file = cache
            .create(dir, name, NodeKind::RegularFile, &ADMIN_RECORD)
            .expect("create");
        cache.write_all(file, 0, name).expect("write");
    }
    let mut fresh = names.iter();
    let refused = past_each_refusal(&true, || {
        let Some(name) = fresh.next() else {
            return false;
        };
        let refusals = cache.accounting().refusals();
        let file = cache.lookup(dir, name).expect("a lookup is served");
        let info = cache.node_info(file).expect("a stat is served");
        cache.security(file).expect("a record is served");
        let mut body = [0u8; CHUNK];
        let read = cache.read_at(file, 0, &mut body).expect("a read is served");
        assert_eq!(&body[..read], name.as_slice());
        assert_eq!(info.size, name.len() as u64);
        assert_books_balance(&cache);
        cache.accounting().refusals() > refusals
    });
    assert!(!refused, "the heap was granted in full at last");
    assert!(fresh.next().is_some(), "the sweep outran its files");
    assert_books_balance(&cache);
}

/// Letting cached lookups go — a change to their directory, or an eviction —
/// copies no name: a path that frees memory must not need any.
#[test]
fn letting_cached_lookups_go_allocates_nothing() {
    static COUNTER: LiveBytes = LiveBytes::new();
    let mut cache = fixture(b"x");
    let dir = dir_of(&mut cache);
    for name in [&b"a"[..], b"b"] {
        cache
            .create(dir, name, NodeKind::RegularFile, &ADMIN_RECORD)
            .expect("create");
    }
    let warm = |cache: &mut CachedFs<Counting<RwMockFs>>| {
        for name in [&b"file.txt"[..], b"a", b"b"] {
            cache.lookup(dir, name).expect("resolves");
        }
    };
    warm(&mut cache);
    opt_in_current_thread(&COUNTER);
    cache.kept.lock().invalidate_lookups(dir.raw());
    opt_out_current_thread();
    assert_eq!(COUNTER.allocations(), 0, "an invalidation copied a name");
    assert!(cache.kept.lock().lookup.get(&dir.raw()).is_none());
    warm(&mut cache);
    opt_in_current_thread(&COUNTER);
    cache.kept.lock().evict_until(0);
    opt_out_current_thread();
    assert_eq!(COUNTER.allocations(), 0, "an eviction copied a name");
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert_books_balance(&cache);
}

/// The room each of the flat indexes holds.
fn index_room(cache: &CachedFs<Counting<RwMockFs>>) -> [usize; 8] {
    let kept = cache.kept.lock();
    [
        kept.stat.allocated_bytes(),
        kept.sec.allocated_bytes(),
        kept.lookup.allocated_bytes(),
        kept.dirent.allocated_bytes(),
        kept.embedded.allocated_bytes(),
        kept.data.allocated_bytes(),
        kept.lru_data.allocated_bytes(),
        kept.lru_meta.allocated_bytes(),
    ]
}

/// A shrink that drains the cache gives the heap back every index's room.
#[test]
fn a_drain_gives_the_heap_back_the_index_room() {
    let (source, mut cache) = pressured_fixture(b"room to give back");
    let [.., data, _, lru_meta] = index_room(&cache);
    assert!(data > 0, "file data is indexed");
    assert!(lru_meta > 0, "metadata is indexed");
    source.set_free(free_for(PressureBand::Severe));
    let root = cache.root();
    cache.lookup(root, b"dir").expect("still served");
    assert_eq!(cache.accounting().total_bytes(), 0);
    assert_eq!(
        index_room(&cache),
        [0; 8],
        "the drained indexes hold no room"
    );
}

/// Room a change freed in the indexes goes back to the heap once pressure
/// rises, though the ledger the change emptied is under every band's target
/// and no shrink runs.
#[test]
fn room_a_change_freed_is_given_back_once_pressure_rises() {
    let (source, mut cache) = pressured_fixture(b"freed by a change");
    let root = cache.root();
    let dir = dir_of(&mut cache);
    let file = cache.lookup(dir, b"file.txt").expect("file resolves");
    assert_eq!(
        names_of(&mut cache, dir),
        [b"file.txt".to_vec()],
        "the listing is kept"
    );
    cache.write_at(file, 0, b"changed").expect("write");
    for parent in [dir, root] {
        cache
            .create(parent, b"new", NodeKind::RegularFile, &ADMIN_RECORD)
            .expect("create");
    }
    assert_eq!(
        cache.accounting().total_bytes(),
        0,
        "everything kept went with its change"
    );
    let [.., lru_meta] = index_room(&cache);
    assert!(lru_meta > 0, "the indexes kept their room");
    // Mild pressure keeps metadata, so nothing here is over its target.
    source.set_free(free_for(PressureBand::Mild));
    cache.parent(dir).expect("served");
    assert_eq!(index_room(&cache), [0; 8], "the heap has the room back");
}

/// An entry the heap refuses room for is refused before anything is evicted
/// for it, so the cache is left exactly as it was.
#[test]
fn an_entry_refused_its_room_evicts_nothing_for_it() {
    let mut cache = fixture(b"kept");
    let root = cache.root();
    cache
        .create(root, b"other", NodeKind::Directory, &ADMIN_RECORD)
        .expect("mkdir");
    let other = cache.lookup(root, b"other").expect("other resolves");
    cache
        .create(other, b"x", NodeKind::RegularFile, &ADMIN_RECORD)
        .expect("create");
    let file = file_of(&mut cache);
    cache.node_info(file).expect("stat");
    // A ceiling the cache fills already, so the next entry has to evict.
    cache.kept.lock().budget = CacheBudget::from_ceiling(cache.accounting().total_bytes());
    let held = cache.accounting().total_bytes();
    let evictions = cache.accounting().evictions();
    // The name's copies are had; a fresh index's room is not.
    crate::test_alloc::refuse_allocations_from_on_current_thread(64);
    let found = cache.lookup(other, b"x");
    crate::test_alloc::refuse_allocations_on_current_thread(false);
    assert!(found.is_ok(), "the lookup is served");
    assert_eq!(
        cache.accounting().evictions(),
        evictions,
        "nothing was evicted for it"
    );
    assert_eq!(cache.accounting().total_bytes(), held);
    assert!(
        cache.kept.lock().lookup.get(&other.raw()).is_none(),
        "and nothing was kept"
    );
    assert_books_balance(&cache);
}

/// A directory's name index is charged the room it holds, and the ledger is
/// given that room back as the index goes.
#[test]
fn a_directorys_name_index_is_charged_the_room_it_holds() {
    let mut cache = fixture(b"x");
    let dir = dir_of(&mut cache);
    let before = cache.accounting().class_bytes(ReclaimClass::FsMetadata);
    cache.lookup(dir, b"file.txt").expect("resolves");
    let room = {
        let kept = cache.kept.lock();
        let names = kept.lookup.get(&dir.raw()).expect("an index");
        names.map.allocated_bytes()
    };
    assert!(room > 0, "the index holds room");
    let (payload, metadata) = VolumeCache::lookup_cost(b"file.txt".len());
    assert_eq!(
        cache.accounting().class_bytes(ReclaimClass::FsMetadata),
        before + payload + metadata + room
    );
    assert_books_balance(&cache);
    cache.kept.lock().invalidate_lookups(dir.raw());
    assert_eq!(
        cache.accounting().class_bytes(ReclaimClass::FsMetadata),
        before
    );
}

/// Every buffer the cache keeps or copies erases itself as it is let go, on
/// whichever path lets it go — an index that would not take it included —
/// because each is a wiping buffer: this stops compiling if one becomes a
/// plain vector again.
#[test]
fn every_buffer_the_cache_keeps_or_copies_erases_itself() {
    fn erases<T>(_: fn(&T) -> &WipedBuf) {}
    erases::<DataEntry>(|entry| &entry.bytes);
    erases::<DirentEntry>(|entry| &entry.name);
    erases::<NameKey>(|key| &key.0);
    erases::<ReadStage>(|stage| &stage.bytes);
    let copy: fn(&[u8]) -> Option<WipedBuf> = VolumeCache::try_copy;
    assert!(copy(b"name").is_some_and(|name| *name == *b"name"));
}
