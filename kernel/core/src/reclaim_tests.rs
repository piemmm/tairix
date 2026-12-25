//! What the caches give back, to whom, and in what order.

use alloc::sync::Arc;
use core::cell::Cell;

use tairix_abi::Errno;
use tairix_kernel_mem::{AllocError, FrameAllocator, PAGE_SIZE};
use tairix_reclaim::{
    CacheAccounting, CacheBudget, CacheLedger, PressureBand, ReclaimClass, ReclaimOwner,
};

use super::{CacheCell, Reclaim, HOLD_BYTES, RELIEF_BYTES};
use crate::memstats::MemStats;
use crate::test_cache::{counted_ram, promise_all_but, Hoard};
use crate::SleepLock;

/// The machine every test runs on: 4096 pages, 64 of them in reserve.
const RAM_PAGES: usize = 4096;

/// A machine, its caches' registry and its gauge.
fn machine() -> (&'static FrameAllocator, MemStats) {
    let frames = counted_ram(RAM_PAGES);
    let stats = MemStats::new();
    stats.system_pressure(frames);
    (frames, stats)
}

/// A draw of `pages` for a process, relieved by what `stats` lists.
fn draw(stats: &MemStats, frames: &FrameAllocator, pages: usize) -> Result<(), Errno> {
    stats.relieved(pages * PAGE_SIZE, || {
        frames.commit(pages as u64).map_err(AllocError::as_errno)
    })
}

/// A draw the machine cannot spare is met by what the caches hold, and takes
/// no more of it than it was short of.
#[test]
fn a_refused_draw_is_met_from_the_caches_and_takes_only_what_it_lacked() {
    let (frames, stats) = machine();
    let hoard = Hoard::registered(&stats, ReclaimClass::CleanFileData, frames, 1000);
    promise_all_but(frames, 100);
    assert_eq!(frames.commit(500), Err(AllocError::OutOfMemory));
    assert_eq!(draw(&stats, frames, 500), Ok(()));
    assert_eq!(hoard.lock().pages(), 600, "400 of the 500 were wanting");
    assert_eq!(hoard.lock().most_at_once(), HOLD_BYTES / PAGE_SIZE);
    assert_eq!(hoard.lock().slack_released(), 0, "a part of it went");
    // One the machine can spare costs the caches nothing.
    frames.uncommit(500);
    assert_eq!(draw(&stats, frames, 500), Ok(()));
    assert_eq!(hoard.lock().pages(), 600);
}

/// What is cheapest to rebuild goes first, whatever order it was registered
/// in, and a later class is not touched while an earlier one has enough.
#[test]
fn the_classes_give_in_the_order_they_are_reclaimed() {
    let (frames, stats) = machine();
    let metadata = Hoard::registered(&stats, ReclaimClass::FsMetadata, frames, 300);
    let data = Hoard::registered(&stats, ReclaimClass::CleanFileData, frames, 300);
    let launch = Hoard::registered(&stats, ReclaimClass::SemanticAppCache, frames, 300);
    promise_all_but(frames, 0);
    assert_eq!(draw(&stats, frames, 450), Ok(()));
    assert_eq!(launch.lock().pages(), 0);
    assert_eq!(data.lock().pages(), 150);
    assert_eq!(metadata.lock().pages(), 300);
}

/// Every pool of a class gives the same share of what it holds, so one
/// volume's cache is not emptied to spare another's.
#[test]
fn the_pools_of_a_class_give_alike() {
    let (frames, stats) = machine();
    let class = ReclaimClass::CleanFileData;
    let small = Hoard::registered(&stats, class, frames, 100);
    let large = Hoard::registered(&stats, class, frames, 900);
    promise_all_but(frames, 0);
    assert_eq!(draw(&stats, frames, 500), Ok(()));
    assert_eq!((small.lock().pages(), large.lock().pages()), (50, 450));
}

/// A program cannot empty the caches by asking for what there is no meeting.
#[test]
fn a_request_past_all_there_is_takes_nothing() {
    let (frames, stats) = machine();
    let hoard = Hoard::registered(&stats, ReclaimClass::CleanFileData, frames, 1000);
    promise_all_but(frames, 100);
    for pages in [1101, RAM_PAGES, usize::MAX / PAGE_SIZE] {
        assert_eq!(draw(&stats, frames, pages), Err(Errno::OutOfMemory));
        assert_eq!(hoard.lock().pages(), 1000, "{pages} pages asked for");
    }
    // All there is, to the last page, can be had.
    assert_eq!(draw(&stats, frames, 1100), Ok(()));
    assert_eq!(hoard.lock().pages(), 0);
}

/// A refusal the machine had the frames to avoid was for another reason: it
/// is tried once more, in case they came back meanwhile, and costs nothing.
#[test]
fn a_refusal_for_another_reason_takes_nothing() {
    let (frames, stats) = machine();
    let hoard = Hoard::registered(&stats, ReclaimClass::CleanFileData, frames, 1000);
    for (errno, tries) in [(Errno::OutOfMemory, 2), (Errno::OutOfRange, 1)] {
        let tried = Cell::new(0);
        let refused = stats.relieved(PAGE_SIZE, || {
            tried.set(tried.get() + 1);
            Err::<(), _>(errno)
        });
        assert_eq!((refused, tried.get()), (Err(errno), tries));
        assert_eq!(hoard.lock().pages(), 1000);
    }
}

/// Memory that came back between the refusal and the look is enough.
#[test]
fn memory_given_back_meanwhile_is_used_before_any_cache() {
    let (frames, stats) = machine();
    let hoard = Hoard::registered(&stats, ReclaimClass::CleanFileData, frames, 1000);
    promise_all_but(frames, 0);
    let mut others = 500;
    let drawn = stats.relieved(100 * PAGE_SIZE, || {
        let drawn = frames.commit(100).map_err(AllocError::as_errno);
        frames.uncommit(core::mem::take(&mut others));
        drawn
    });
    assert_eq!(drawn, Ok(()));
    assert_eq!(hoard.lock().pages(), 1000);
}

/// A run of single-page draws makes one pass over the caches for many of
/// them.
#[test]
fn a_run_of_small_draws_shares_a_pass() {
    let (frames, stats) = machine();
    let hoard = Hoard::registered(&stats, ReclaimClass::CleanFileData, frames, 1000);
    promise_all_but(frames, 0);
    assert_eq!(draw(&stats, frames, 1), Ok(()));
    let batch = RELIEF_BYTES / PAGE_SIZE;
    assert_eq!(hoard.lock().pages(), 1000 - batch);
    for _ in 1..batch {
        assert_eq!(draw(&stats, frames, 1), Ok(()));
    }
    assert_eq!(
        hoard.lock().pages(),
        1000 - batch,
        "the first pass served all"
    );
    assert_eq!(draw(&stats, frames, 1), Ok(()));
    assert_eq!(hoard.lock().pages(), 1000 - 2 * batch);
}

/// The refusal publishes how short the machine is, which is all the programs
/// that cache have to go by.
#[test]
fn a_refused_draw_publishes_the_band() {
    let (frames, stats) = machine();
    promise_all_but(frames, 0);
    assert_eq!(stats.published_band(), PressureBand::Normal);
    assert_eq!(draw(&stats, frames, 1), Err(Errno::OutOfMemory));
    assert_eq!(stats.published_band(), PressureBand::Critical);
}

/// Before there is a gauge there is nothing to judge by, and a refusal
/// stands.
#[test]
fn a_draw_before_the_gauge_exists_is_answered_as_it_was() {
    let frames = counted_ram(RAM_PAGES);
    let stats = MemStats::new();
    let hoard = Hoard::registered(&stats, ReclaimClass::CleanFileData, frames, 1000);
    promise_all_but(frames, 0);
    assert_eq!(draw(&stats, frames, 1), Err(Errno::OutOfMemory));
    assert_eq!(hoard.lock().pages(), 1000);
}

/// A cache whose books say more than it can give, as another task empties it,
/// ends the draw's wait rather than holding it for good.
#[test]
fn a_cache_with_nothing_left_to_give_ends_the_wait() {
    struct Hollow(Arc<CacheAccounting>);
    impl Reclaim for Hollow {
        fn books(&self) -> &CacheAccounting {
            &self.0
        }
        fn shrink_to(&mut self, _class: ReclaimClass, _target: usize) {}
    }
    let (frames, stats) = machine();
    let class = ReclaimClass::CleanFileData;
    let books = Arc::new(CacheAccounting::new());
    books.charge(class, 1000 * PAGE_SIZE, 0).expect("charges");
    let owner = ReclaimOwner::KernelSubsystem("test");
    let ledger = CacheLedger::new("hollow", owner, class, Arc::clone(&books));
    let cell: Arc<CacheCell> = Arc::new(SleepLock::new(Hollow(books)));
    let budget = CacheBudget::from_ceiling(1000 * PAGE_SIZE);
    stats
        .register_cache(ledger, budget, &cell)
        .expect("registers");
    promise_all_but(frames, 0);
    assert_eq!(draw(&stats, frames, 1), Err(Errno::OutOfMemory));
    stats.settle_caches();
}

/// A cache nobody has used since the band moved shrinks to its target all
/// the same.
///
/// Regression: a cache shrank only as it was next used, so one lying idle kept
/// its memory at any pressure, and every request the machine could not meet
/// without it was refused.
#[test]
fn settling_brings_idle_caches_to_their_targets() {
    let (frames, stats) = machine();
    let idle = Hoard::registered(&stats, ReclaimClass::TransformCache, frames, 1000);
    let kept = Hoard::registered(&stats, ReclaimClass::FsMetadata, frames, 200);
    // Plenty is free: nothing is asked of either.
    stats.settle_caches();
    assert_eq!((idle.lock().pages(), kept.lock().pages()), (1000, 200));
    // Next to nothing is: the first class goes whole, and its going leaves
    // the band where the class kept longest need give nothing.
    promise_all_but(frames, 0);
    stats.settle_caches();
    assert_eq!((idle.lock().pages(), kept.lock().pages()), (0, 200));
    let idle = idle.lock();
    assert_eq!(idle.most_at_once(), HOLD_BYTES / PAGE_SIZE);
    assert_eq!(idle.slack_released(), 1);
    assert_eq!(
        idle.books().pressure_shrinks(),
        1,
        "one pass, in many holds"
    );
}

/// A band that lets a class keep part of what it holds takes the rest alone.
#[test]
fn settling_takes_no_more_than_the_band_does() {
    let (frames, stats) = machine();
    let launch = Hoard::registered(&stats, ReclaimClass::SemanticAppCache, frames, 800);
    let metadata = Hoard::registered(&stats, ReclaimClass::FsMetadata, frames, 200);
    promise_all_but(frames, RAM_PAGES / 6);
    stats.settle_caches();
    assert_eq!(stats.published_band(), PressureBand::Mild);
    let low = CacheBudget::from_ceiling(800 * PAGE_SIZE).low();
    assert_eq!(launch.lock().pages(), low / PAGE_SIZE);
    assert_eq!(metadata.lock().pages(), 200);
}

/// A band that deepens during a pass owes the caches already brought down
/// another: its wake may have ended the pass's wait for a cell, not its park.
#[test]
fn a_band_that_deepens_during_a_pass_is_settled_too() {
    /// A cache whose shrinking is when everyone else runs short.
    struct Meanwhile {
        books: Arc<CacheAccounting>,
        spend: Option<alloc::boxed::Box<dyn FnOnce() + Send>>,
    }
    impl Reclaim for Meanwhile {
        fn books(&self) -> &CacheAccounting {
            &self.books
        }
        fn shrink_to(&mut self, class: ReclaimClass, target: usize) {
            let held = self.books.class_bytes(class);
            self.books
                .discharge(class, held.saturating_sub(target), 0)
                .expect("discharges");
            if let Some(spend) = self.spend.take() {
                spend();
            }
        }
    }
    let frames = counted_ram(RAM_PAGES);
    let stats: &'static MemStats = crate::forever(alloc::boxed::Box::new(MemStats::new()));
    let pressure = stats.system_pressure(frames);
    // Mild pressure leaves this one most of what it has.
    let first = Hoard::registered(stats, ReclaimClass::SemanticAppCache, frames, 800);
    let class = ReclaimClass::CleanFileData;
    let books = Arc::new(CacheAccounting::new());
    books.charge(class, 100 * PAGE_SIZE, 0).expect("charges");
    let owner = ReclaimOwner::KernelSubsystem("test");
    let ledger = CacheLedger::new("meanwhile", owner, class, Arc::clone(&books));
    let cell: Arc<CacheCell> = Arc::new(SleepLock::new(Meanwhile {
        books,
        spend: Some(alloc::boxed::Box::new(move || {
            promise_all_but(frames, 0);
            pressure.sample();
        })),
    }));
    let budget = CacheBudget::from_ceiling(100 * PAGE_SIZE);
    stats
        .register_cache(ledger, budget, &cell)
        .expect("registers");
    promise_all_but(frames, RAM_PAGES / 6);
    stats.settle_caches();
    assert_eq!(
        first.lock().pages(),
        0,
        "settled for the band that came after"
    );
}

/// A cache torn down after it was registered is passed over.
#[test]
fn a_gone_cache_is_passed_over() {
    let (frames, stats) = machine();
    let class = ReclaimClass::CleanFileData;
    let gone = Hoard::registered(&stats, class, frames, 100);
    let live = Hoard::registered(&stats, class, frames, 100);
    gone.lock().shrink_to(class, 0);
    drop(gone);
    promise_all_but(frames, 0);
    assert_eq!(draw(&stats, frames, 100), Ok(()));
    assert_eq!(live.lock().pages(), 0);
    stats.settle_caches();
}
