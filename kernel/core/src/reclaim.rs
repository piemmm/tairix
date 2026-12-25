//! Taking back what the kernel's caches hold (`plans/SMARTRAM.md` SMART2).
//!
//! A cache applies the pressure band's shrink targets to itself as it works, so
//! one nobody is using would keep its memory however short the machine became.
//! Two things reach every registered cache from outside, in use or not:
//!
//! * a deeper pressure band, through the reclaimer thread
//!   ([`MemStats::settle_caches`]): each cache shrinks to its targets;
//! * a draw of memory for a process that the machine could not spare
//!   ([`MemStats::relieved`]): the caches give back what it was short of and it
//!   is tried again, so it is refused only once nothing they hold could meet it.
//!
//! # A cell is never held across a device operation
//!
//! A cache's entries lie in a cell of their own ([`CacheCell`]), apart from the
//! driver or device whose data they are, held only while they are looked up,
//! kept or dropped. So taking memory back waits for neither a slow disk nor a
//! failing one, and reaches a busy volume's cache as it does an idle one's. The
//! cell is a leaf: nothing is locked beneath it but the heap and the frame
//! allocator, and no memory is drawn for a process while it is held.
//!
//! # What a draw may take
//!
//! Any program can ask for memory, so what asking may cost the others is
//! bounded. Nothing is taken unless the machine is short of frames, nor unless
//! the caches hold enough to make up the difference: a request there is no
//! meeting is refused having cost nothing. What is taken goes in the order
//! [`ReclaimClass::ALL`] reclaims, every pool of a class giving the same share
//! of what it holds, its least recently used first, so no volume's cache is
//! emptied to spare another's.
//!
//! Only frames are made up. A device's carve refused for want of one unbroken
//! block, with frames enough, stays refused.

use tairix_abi::Errno;
use tairix_reclaim::{shrink_target, CacheAccounting, MemoryPressure, PressureBand, ReclaimClass};

use crate::memstats::MemStats;
use crate::preempt::yield_if_owed;
use crate::sleeplock::SleepLock;

/// The most a cache lets go of under one hold of its cell, so whatever waits
/// for the cell or the CPU waits for about a millisecond of wiping.
const HOLD_BYTES: usize = 1 << 20;

/// The least a short draw takes back, so a run of small ones — a program's
/// image, drawn a frame at a time — makes one pass over the caches for many.
const RELIEF_BYTES: usize = 256 << 10;

/// A cache whose entries may be taken back at any moment, by any task.
pub trait Reclaim: Send {
    /// The books its entries are charged in.
    fn books(&self) -> &CacheAccounting;

    /// Let go of the pool of `class`'s least recently used entries until it
    /// is charged `target` bytes at most.
    fn shrink_to(&mut self, class: ReclaimClass, target: usize);

    /// Give the heap back the room the indexes hold beyond their entries.
    /// Costs a pass over them, so it follows a whole shrink, never a part.
    fn release_slack(&mut self) {}
}

/// The lock a cache's entries lie behind. See the module docs for what may be
/// done while it is held.
pub type CacheCell = SleepLock<dyn Reclaim>;

/// One draw's standing with the caches ([`MemStats::relief`]).
pub struct Relief<'a> {
    stats: &'a MemStats,
    bytes: usize,
    retried: bool,
}

impl Relief<'_> {
    /// Take back what the refused draw is short of, answering whether to try
    /// it again.
    ///
    /// One the machine has frames for is tried once more, since they may have
    /// come back after it was refused; refused again, it was for another
    /// reason.
    pub fn more(&mut self) -> bool {
        let Some(pressure) = self.stats.current_pressure() else {
            return false;
        };
        // Programs shed what they cache by the published band alone.
        pressure.sample();
        match pressure.shortfall(self.bytes) {
            0 => !core::mem::replace(&mut self.retried, true),
            short if short > self.stats.reclaimable_bytes() => false,
            short => self.stats.take_back(short.max(RELIEF_BYTES)) > 0,
        }
    }
}

impl MemStats {
    /// The standing of a draw of `bytes` for a process, which may be refused.
    /// The caller holds no lock whenever it asks for more.
    #[must_use]
    pub const fn relief(&self, bytes: usize) -> Relief<'_> {
        Relief {
            stats: self,
            bytes,
            retried: false,
        }
    }

    /// Run `attempt`, a draw of `bytes` for a process, again for as long as it
    /// is refused for want of memory the caches can give back.
    ///
    /// May park, so the caller holds no lock and `attempt` reads the CPU it
    /// runs on afresh.
    ///
    /// # Errors
    ///
    /// `attempt`'s own, [`Errno::OutOfMemory`] only once the caches can do no
    /// more for it.
    pub fn relieved<T>(
        &self,
        bytes: usize,
        mut attempt: impl FnMut() -> Result<T, Errno>,
    ) -> Result<T, Errno> {
        let mut relief = self.relief(bytes);
        loop {
            match attempt() {
                Err(Errno::OutOfMemory) if relief.more() => {}
                answered => return answered,
            }
        }
    }

    /// Bring every cache down to the pressure band's targets, whether or not
    /// anything is using it, until the band is no deeper than each was brought
    /// down for: one that deepens meanwhile may have spent its wake on a wait
    /// this made for a cell.
    pub fn settle_caches(&self) {
        let Some(pressure) = self.current_pressure() else {
            return;
        };
        while self.settle_once(pressure) < pressure.band() {}
    }

    /// One pass of [`Self::settle_caches`], answering the shallowest band it
    /// brought a cache down for. The band is read again for each, so a class
    /// kept the longest keeps what the others' going has made room for.
    fn settle_once(&self, pressure: &MemoryPressure) -> PressureBand {
        let mut shallowest = PressureBand::Critical;
        for class in ReclaimClass::ALL {
            let mut after = None;
            while let Some(pool) = self.pool_after(class, after) {
                after = Some(pool.seq);
                let band = pressure.sample();
                shallowest = shallowest.min(band);
                if band == PressureBand::Normal {
                    return shallowest;
                }
                let target = shrink_target(band, class, pool.budget);
                drain(&pool.cell, class, pool.bytes.saturating_sub(target));
                pool.cell.lock().release_slack();
            }
        }
        shallowest
    }

    /// Take `bytes` back from the caches, or as much of it as they hold,
    /// answering how much went.
    fn take_back(&self, bytes: usize) -> usize {
        let mut back = 0usize;
        for class in ReclaimClass::ALL {
            let wanted = bytes.saturating_sub(back);
            if wanted == 0 {
                break;
            }
            let held = self.class_bytes(class);
            let mut after = None;
            while let Some(pool) = self.pool_after(class, after) {
                after = Some(pool.seq);
                let share = share_of(wanted, pool.bytes, held);
                back = back.saturating_add(drain(&pool.cell, class, share));
            }
        }
        back
    }
}

/// What a pool of `bytes` gives towards `wanted`, its class holding `held`:
/// its share of it, rounded up, and never more than the pool has.
fn share_of(wanted: usize, bytes: usize, held: usize) -> usize {
    if wanted >= held {
        return bytes;
    }
    let share = (wanted as u128 * bytes as u128).div_ceil(held as u128);
    usize::try_from(share).map_or(bytes, |share| share.min(bytes))
}

/// Have the pool of `class` behind `cell` give back `bytes`, or all it has, a
/// hold at a time, answering what it gave.
fn drain(cell: &CacheCell, class: ReclaimClass, bytes: usize) -> usize {
    let mut back = 0usize;
    while back < bytes {
        let mut cache = cell.lock();
        let held = cache.books().class_bytes(class);
        let part = (bytes - back).min(HOLD_BYTES);
        cache.shrink_to(class, held.saturating_sub(part));
        let given = held.saturating_sub(cache.books().class_bytes(class));
        if given == 0 {
            break;
        }
        if back == 0 {
            cache.books().record_pressure_shrink(class);
        }
        drop(cache);
        back = back.saturating_add(given);
        let _ = yield_if_owed();
    }
    back
}

#[cfg(test)]
#[path = "reclaim_tests.rs"]
mod tests;
