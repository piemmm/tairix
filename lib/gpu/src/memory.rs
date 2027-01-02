//! What memory is charged to.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::{Range, RangeInclusive};
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_inline::ArrayVec;

use crate::Error;

/// How much of a pool is taken, against what it may give: by allocations,
/// and by the host memory objects and queued work keep on the device, held
/// to one limit together. Past it, a charge is refused with `refusal`. What the
/// device keeps and can do without is held to the limit only as it is taken: no
/// other charge is refused for it, and it goes once they need its room.
///
/// Only the device's lock holder takes from a budget, while a charge is given
/// back wherever its memory is finally released, and is made spare wherever that
/// comes to be done without. Either only lowers what is taken for what cannot be,
/// so a check made under the lock can never admit past the limit, and the counters
/// carry no ordering of their own. A charge for more that is spare may miss what
/// is made so as it is taken: it is then over, and goes.
#[derive(Debug)]
pub(crate) struct Budget {
    limit: u64,
    refusal: Error,
    taken: Taken,
    /// A context's budget is host memory of its own, charged to the heap
    /// for as long as any charge names it.
    itself: Option<Charge>,
    /// What the context's owed charges keep of each heap, given back once
    /// nothing names the context.
    owed: Vec<Owed>,
}

/// What is taken for each use.
#[derive(Debug, Default)]
struct Taken {
    allocations: AtomicU64,
    host: AtomicU64,
    spare: AtomicU64,
}

impl Taken {
    const fn counter(&self, held: Held) -> &AtomicU64 {
        match held {
            Held::Allocation => &self.allocations,
            Held::Host => &self.host,
            Held::Spare => &self.spare,
        }
    }

    fn counter_mut(&mut self, held: Held) -> &mut u64 {
        match held {
            Held::Allocation => self.allocations.get_mut(),
            Held::Host => self.host.get_mut(),
            Held::Spare => self.spare.get_mut(),
        }
    }
}

/// What a context's owed charges keep of one heap.
#[derive(Debug)]
struct Owed {
    heap: Arc<Budget>,
    taken: Taken,
}

/// What a charge holds memory for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Held {
    /// An allocation's memory.
    Allocation,
    /// The host memory an object or queued work keeps on the device.
    Host,
    /// Memory the device keeps for the context's work and can do without.
    Spare,
}

impl Held {
    const ALL: [Self; 3] = [Self::Allocation, Self::Host, Self::Spare];
}

impl Budget {
    pub(crate) const fn new(limit: u64, refusal: Error) -> Self {
        Self {
            limit,
            refusal,
            taken: Taken {
                allocations: AtomicU64::new(0),
                host: AtomicU64::new(0),
                spare: AtomicU64::new(0),
            },
            itself: None,
            owed: Vec::new(),
        }
    }

    /// A context's budget, whose own memory `itself` charges to the heap,
    /// with room to owe each of `heaps`: [`Self::owed_bytes`] of them.
    pub(crate) fn of_context(
        limit: u64,
        itself: Charge,
        heaps: &[Arc<Budget>],
    ) -> Result<Self, Error> {
        let mut owed = Vec::new();
        owed.try_reserve_exact(heaps.len())
            .map_err(|_| Error::OutOfMemory)?;
        owed.extend(heaps.iter().map(|heap| Owed {
            heap: Arc::clone(heap),
            taken: Taken::default(),
        }));
        Ok(Self {
            limit,
            refusal: Error::OverLimit,
            taken: Taken::default(),
            itself: Some(itself),
            owed,
        })
    }

    /// The host memory a context's budget keeps to owe `heaps` heaps.
    pub(crate) const fn owed_bytes(heaps: usize) -> u64 {
        (heaps * size_of::<Owed>()) as u64
    }

    const fn counter(&self, held: Held) -> &AtomicU64 {
        self.taken.counter(held)
    }

    /// What `held` takes of the budget.
    pub(crate) fn taken_by(&self, held: Held) -> u64 {
        self.counter(held).load(Ordering::Relaxed)
    }

    /// The most that may be taken of it.
    pub(crate) const fn limit(&self) -> u64 {
        self.limit
    }

    /// What is taken of it for what cannot be done without.
    pub(crate) fn taken(&self) -> u64 {
        self.taken_by(Held::Allocation)
            .saturating_add(self.taken_by(Held::Host))
    }

    /// Whether what is spare of it takes it past its limit, so must go.
    fn over(&self) -> bool {
        self.taken().saturating_add(self.taken_by(Held::Spare)) > self.limit
    }

    /// What its limit has room for, what is spare of it aside.
    fn room(&self) -> u64 {
        self.limit.saturating_sub(self.taken())
    }

    /// Refused with its refusal where `bytes` more would pass its limit, what is
    /// spare of it aside.
    pub(crate) fn admit(&self, bytes: u64) -> Result<(), Error> {
        let total = self.taken().checked_add(bytes);
        if total.is_some_and(|total| total <= self.limit) {
            Ok(())
        } else {
            Err(self.refusal)
        }
    }
}

impl Drop for Budget {
    fn drop(&mut self) {
        for owed in &mut self.owed {
            for held in Held::ALL {
                let bytes = *owed.taken.counter_mut(held);
                owed.heap.counter(held).fetch_sub(bytes, Ordering::Relaxed);
            }
        }
    }
}

/// What a context's memory limit is spent on, but what its device keeps for it
/// and can do without.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryUse {
    /// The bytes of its allocations, for as long as anything holds them.
    pub allocations: u64,
    /// The bytes of host memory its objects and queued work keep on the
    /// device, for as long as anything holds them.
    pub objects: u64,
}

impl MemoryUse {
    /// Both, as the limit counts them.
    #[must_use]
    pub const fn total(self) -> u64 {
        self.allocations.saturating_add(self.objects)
    }
}

/// Bytes taken from each of its budgets — a context's and its heap's, or
/// one alone — for what `held` names, given back to each when it is dropped.
#[derive(Debug)]
pub(crate) struct Charge {
    budgets: ArrayVec<Arc<Budget>, 2>,
    bytes: u64,
    held: Held,
}

impl Charge {
    /// Take `bytes` for `held` from every one of `budgets`, or from none,
    /// refused with the first refusing budget's error. The caller holds the
    /// device's lock.
    pub(crate) fn take(budgets: &[&Arc<Budget>], bytes: u64, held: Held) -> Result<Self, Error> {
        let mut kept = ArrayVec::new();
        for &budget in budgets {
            let beside = match held {
                Held::Allocation | Held::Host => 0,
                Held::Spare => budget.taken_by(held),
            };
            budget.admit(bytes.saturating_add(beside))?;
            kept.try_push(Arc::clone(budget))
                .map_err(|_| Error::Malformed)?;
        }
        for budget in &kept {
            budget.counter(held).fetch_add(bytes, Ordering::Relaxed);
        }
        Ok(Self {
            budgets: kept,
            bytes,
            held,
        })
    }

    pub(crate) const fn bytes(&self) -> u64 {
        self.bytes
    }

    /// As much of `bytes` more as there is room for, taken for `held` from what it
    /// is of: refused as [`Self::take`] refuses where that is less than its least.
    /// The caller holds the device's lock.
    pub(crate) fn more(&self, bytes: RangeInclusive<u64>, held: Held) -> Result<Self, Error> {
        let mut budgets = ArrayVec::<&Arc<Budget>, 2>::new();
        for budget in &self.budgets {
            budgets.try_push(budget).map_err(|_| Error::Malformed)?;
        }
        let room = budgets.iter().map(|budget| budget.room()).min();
        let (&least, &most) = (bytes.start(), bytes.end());
        Self::take(&budgets, most.min(room.unwrap_or(0)).max(least), held)
    }

    /// `bytes` of this charge, at most all of it, moved into one of their
    /// own, given back apart.
    pub(crate) fn split(&mut self, bytes: u64) -> Self {
        let moved = bytes.min(self.bytes);
        self.bytes -= moved;
        Self {
            budgets: self.budgets.clone(),
            bytes: moved,
            held: self.held,
        }
    }

    /// [`Self::split`], what is moved held from now on for what can be done
    /// without.
    fn spare(&mut self, bytes: u64) -> Self {
        let mut moved = self.split(bytes);
        for budget in &moved.budgets {
            budget
                .counter(Held::Spare)
                .fetch_add(moved.bytes, Ordering::Relaxed);
            budget
                .counter(moved.held)
                .fetch_sub(moved.bytes, Ordering::Relaxed);
        }
        moved.held = Held::Spare;
        moved
    }

    /// Whether `other` is of the same budgets and use.
    fn matches(&self, other: &Self) -> bool {
        self.held == other.held
            && self.budgets.len() == other.budgets.len()
            && self
                .budgets
                .iter()
                .zip(&other.budgets)
                .all(|(a, b)| Arc::ptr_eq(a, b))
    }

    /// Whether `other` is of the same context's memory.
    fn shares_context(&self, other: &Self) -> bool {
        let contexts = (self.budgets.first(), other.budgets.first());
        matches!(contexts, (Some(a), Some(b)) if Arc::ptr_eq(a, b))
    }

    /// Fold `other` into this charge, to be given back with it: refused, and
    /// `other` given back, unless both are of the same budgets and use.
    pub(crate) fn absorb(&mut self, mut other: Self) -> Result<(), Error> {
        if !self.matches(&other) {
            return Err(Error::Malformed);
        }
        self.bytes = self.bytes.saturating_add(core::mem::take(&mut other.bytes));
        Ok(())
    }

    /// Keep this charged until nothing names its first budget, a context's:
    /// for memory a device lets go only with its context. Charged to no
    /// context, or to a heap the context was not made with, it is given back
    /// now.
    pub(crate) fn owe(mut self) {
        let Some((context, rest)) = self.budgets.split_first() else {
            return;
        };
        if context.itself.is_none() {
            return;
        }
        let owed = match rest {
            [] => None,
            [heap] => match context
                .owed
                .iter()
                .find(|owed| Arc::ptr_eq(&owed.heap, heap))
            {
                Some(owed) => Some(owed),
                None => return,
            },
            _ => return,
        };
        if let Some(owed) = owed {
            owed.taken
                .counter(self.held)
                .fetch_add(self.bytes, Ordering::Relaxed);
        }
        // The context's own count keeps it until the budget goes with it.
        self.bytes = 0;
    }

    /// Give back `bytes` of the charge, at most all of it.
    pub(crate) fn release(&mut self, bytes: u64) {
        let given = bytes.min(self.bytes);
        self.bytes -= given;
        for budget in &self.budgets {
            budget
                .counter(self.held)
                .fetch_sub(given, Ordering::Relaxed);
        }
    }
}

/// Nothing, of no budget.
impl Default for Charge {
    fn default() -> Self {
        Self {
            budgets: ArrayVec::new(),
            bytes: 0,
            held: Held::Host,
        }
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.release(self.bytes);
    }
}

/// The charges paying for memory a device keeps, given back as it is
/// dropped. The default pays for nothing: what a holder leaves behind once it
/// hands its upkeep on.
#[derive(Debug, Default)]
pub struct Upkeep {
    charges: [Option<Charge>; 2],
}

impl Upkeep {
    pub(crate) const fn of(charges: [Option<Charge>; 2]) -> Self {
        Self { charges }
    }

    /// Take in `other`, to be given back with it.
    ///
    /// # Errors
    ///
    /// [`Error::Malformed`], `other` given back, where it pays for another
    /// context's memory, or for a third kind of this one's.
    pub fn absorb(&mut self, other: Self) -> Result<(), Error> {
        let strange = |charge: &Charge| {
            let mut held = self.charges.iter().flatten();
            held.any(|held| !held.shares_context(charge))
        };
        if other.charges.iter().flatten().any(strange) {
            return Err(Error::Malformed);
        }
        for charge in other.charges.into_iter().flatten() {
            let mut held = self.charges.iter_mut().flatten();
            if let Some(held) = held.find(|held| held.matches(&charge)) {
                held.absorb(charge)?;
                continue;
            }
            let free = self.charges.iter_mut().find(|slot| slot.is_none());
            *free.ok_or(Error::Malformed)? = Some(charge);
        }
        Ok(())
    }

    /// The bytes it pays for.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        let charges = self.charges.iter().flatten();
        charges.map(Charge::bytes).fold(0, u64::saturating_add)
    }

    /// Whether what it pays for as spare must be let go: its context's limit or
    /// its device's working heap has come to need the room.
    #[must_use]
    pub fn over(&self) -> bool {
        self.charges.iter().flatten().any(|charge| {
            let spare = charge.held == Held::Spare && charge.bytes > 0;
            spare && charge.budgets.iter().any(|budget| budget.over())
        })
    }

    /// `bytes` of what it pays for, at most all, paid for from now on as what the
    /// context's work can do without: nothing is refused for want of its room.
    #[must_use]
    pub fn spare(&mut self, bytes: u64) -> Self {
        let mut left = bytes;
        Self {
            charges: self.charges.each_mut().map(|charge| {
                let moved = charge.as_mut()?.spare(left);
                left -= moved.bytes();
                Some(moved)
            }),
        }
    }

    /// Give back `bytes` of it, at most all, for memory the device has let go:
    /// what was charged first, first.
    pub fn release(&mut self, bytes: u64) {
        let mut left = bytes;
        for charge in self.charges.iter_mut().flatten() {
            let given = left.min(charge.bytes());
            charge.release(given);
            left -= given;
        }
    }

    /// Keep it charged until nothing of its context remains: for memory the
    /// device lets go only with its context, as it ends.
    pub fn owe(self) {
        for charge in self.charges.into_iter().flatten() {
            charge.owe();
        }
    }
}

/// Whether two spans share a value: an empty one shares none.
pub(crate) const fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < a.end && b.start < b.end && a.start < b.end && b.start < a.end
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
