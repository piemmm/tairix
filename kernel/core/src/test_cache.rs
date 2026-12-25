//! A cache whose entries are frames, for tests of what reclaim takes back.

use alloc::collections::VecDeque;
use alloc::sync::Arc;

use tairix_kernel_mem::{
    BootMemoryMap, Frame, FrameAllocator, MemoryClass, MemoryRegion, PhysAddr, RegionKind,
    PAGE_SIZE,
};
use tairix_reclaim::{CacheAccounting, CacheBudget, CacheLedger, ReclaimClass, ReclaimOwner};

use crate::memstats::MemStats;
use crate::reclaim::{CacheCell, Reclaim};
use crate::SleepLock;

/// A cache of one pool, each entry a frame of its machine's.
pub struct Hoard {
    class: ReclaimClass,
    frames: &'static FrameAllocator,
    /// Least recently used first.
    entries: VecDeque<Frame>,
    books: Arc<CacheAccounting>,
    most_at_once: usize,
    slack_released: usize,
}

impl Hoard {
    /// A cache of `class`, registered with `stats`, holding `pages` of
    /// `frames`, which is all its budget allows it.
    ///
    /// # Panics
    ///
    /// If `frames` has too few free, or the heap no room to list it.
    pub fn registered(
        stats: &MemStats,
        class: ReclaimClass,
        frames: &'static FrameAllocator,
        pages: usize,
    ) -> Arc<SleepLock<Self>> {
        let books = Arc::new(CacheAccounting::new());
        let mut entries = VecDeque::new();
        for _ in 0..pages {
            entries.push_back(frames.alloc(MemoryClass::Kernel).expect("a frame to hoard"));
            books.charge(class, PAGE_SIZE, 0).expect("charges");
        }
        let owner = ReclaimOwner::KernelSubsystem("test");
        let ledger = CacheLedger::new("hoard", owner, class, Arc::clone(&books));
        let hoard = Arc::new(SleepLock::new(Self {
            class,
            frames,
            entries,
            books,
            most_at_once: 0,
            slack_released: 0,
        }));
        let cell: Arc<CacheCell> = hoard.clone();
        let budget = CacheBudget::from_ceiling(pages * PAGE_SIZE);
        stats
            .register_cache(ledger, budget, &cell)
            .expect("registers");
        hoard
    }

    /// The pages it holds.
    #[must_use]
    pub fn pages(&self) -> usize {
        self.entries.len()
    }

    /// The most pages it was asked for under one hold of its cell.
    #[must_use]
    pub const fn most_at_once(&self) -> usize {
        self.most_at_once
    }

    /// How often it was asked for its indexes' spare room.
    #[must_use]
    pub const fn slack_released(&self) -> usize {
        self.slack_released
    }
}

impl Reclaim for Hoard {
    fn books(&self) -> &CacheAccounting {
        &self.books
    }

    fn shrink_to(&mut self, class: ReclaimClass, target: usize) {
        assert_eq!(class, self.class, "asked for a pool it does not have");
        let held = self.pages();
        while self.books.class_bytes(class) > target {
            let frame = self.entries.pop_front().expect("an entry for its charge");
            self.frames.free(frame).expect("its own frame");
            self.books
                .discharge(class, PAGE_SIZE, 0)
                .expect("discharges");
        }
        self.most_at_once = self.most_at_once.max(held - self.pages());
    }

    fn release_slack(&mut self) {
        self.slack_released += 1;
    }
}

/// Promise all of `frames` but `spare` pages above the reserve, as programs
/// that asked for memory and have not touched it do.
///
/// # Panics
///
/// If fewer are to be had.
pub fn promise_all_but(frames: &FrameAllocator, spare: usize) {
    let promised = frames.unpromised_frames() - frames.reserve_frames() - spare;
    frames.commit(promised as u64).expect("spare memory");
}

/// A machine of `pages` pages of RAM, none of which exists: its frames are
/// counted and never touched.
///
/// # Panics
///
/// If the heap has no room for their books.
#[must_use]
pub fn counted_ram(pages: usize) -> &'static FrameAllocator {
    let mut map = BootMemoryMap::new();
    map.push(MemoryRegion {
        kind: RegionKind::Usable,
        start: PhysAddr::new(PAGE_SIZE as u64),
        length: (pages * PAGE_SIZE) as u64,
    });
    crate::forever(alloc::boxed::Box::new(
        FrameAllocator::new(&map).expect("allocator"),
    ))
}
