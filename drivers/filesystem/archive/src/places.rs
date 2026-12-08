//! The places a reader resumes a decoded stream from — the one stream a
//! compressed archive is, or a compressed member — so a read deep in a long
//! stream decodes a stretch of it rather than everything before, as zlib's
//! `zran` does.
//!
//! Places are kept in the order a reader passes them, the first the stream's
//! start, and no nearer together than a span but where the coding begins
//! afresh. What an archive's places hold is a share of the machine's memory,
//! the share the pressure in force leaves derived state: room is made by
//! letting every other place go of whichever stream holds the most, its span
//! doubling, so a stream of any length is kept within it.

use alloc::vec::Vec;
use core::cmp::Reverse;
use core::mem::size_of;

use tairix_abi::DriverError;
use tairix_fsserve::WritebackBudget;
use tairix_reclaim::{shrink_target, CacheBudget, PressureGauge, ReclaimClass};

/// The decoded stretch between places holding a window a stream starts with.
pub(crate) const WINDOWED_SPAN: u64 = 1 << 22;

/// A place a reader resumes a decoded stream from.
pub(crate) trait Place {
    /// How many decoded bytes lie before it.
    fn decoded(&self) -> u64;

    /// Whether the coding begins afresh there, as at a member's header, so
    /// it is kept however near the place before it.
    fn fresh(&self) -> bool;

    /// The bytes it holds beyond itself.
    fn held(&self) -> usize;
}

/// The places noted of one decoded stream.
pub(crate) struct Places<P> {
    list: Vec<P>,
    span: u64,
    /// The span the stream started with.
    first_span: u64,
    /// What the places hold beyond themselves.
    held: usize,
}

impl<P: Place> Places<P> {
    /// The places of a stream from `start`, noted `span` apart.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfMemory`].
    pub(crate) fn new(start: P, span: u64) -> Result<Self, DriverError> {
        let mut list = Vec::new();
        list.try_reserve_exact(1)
            .map_err(|_| DriverError::OutOfMemory)?;
        let held = start.held();
        list.push(start);
        Ok(Self {
            list,
            span,
            first_span: span,
            held,
        })
    }

    /// How many are kept, the start among them.
    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    /// The memory they take: the list's room, and what each holds beyond
    /// itself.
    pub(crate) fn bytes(&self) -> usize {
        self.list
            .capacity()
            .saturating_mul(size_of::<P>())
            .saturating_add(self.held)
    }

    /// What noting `place` would add to [`Self::bytes`]: what it holds, and
    /// the room the list doubles by when it is full.
    fn growth(&self, place: &P) -> usize {
        let grows = if self.list.len() == self.list.capacity() {
            self.list.len().max(1)
        } else {
            0
        };
        grows
            .saturating_mul(size_of::<P>())
            .saturating_add(place.held())
    }

    /// How many decoded bytes lie before the last.
    pub(crate) fn last_decoded(&self) -> u64 {
        self.list.last().map_or(0, P::decoded)
    }

    /// Whether a place `decoded` bytes in is one to note: past the last by
    /// the span.
    pub(crate) fn due(&self, decoded: u64) -> bool {
        let last = self.last_decoded();
        decoded > last && decoded - last >= self.span
    }

    /// Whether `place`, reached past the last, is one to note.
    pub(crate) fn admits(&self, place: &P) -> bool {
        self.due(place.decoded()) || (place.fresh() && place.decoded() > self.last_decoded())
    }

    /// The place nearest at or before `at` of the decoded stream.
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceFault`] only where the start is gone, which
    /// nothing lets happen.
    pub(crate) fn nearest(&self, at: u64) -> Result<&P, DriverError> {
        let after = self.list.partition_point(|place| place.decoded() <= at);
        after
            .checked_sub(1)
            .and_then(|index| self.list.get(index))
            .ok_or(DriverError::DeviceFault)
    }

    /// Note `place`, which [`Self::admits`], the list doubling where it is
    /// full so [`Self::growth`] says what it adds.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfMemory`].
    fn push(&mut self, place: P) -> Result<(), DriverError> {
        if self.list.len() == self.list.capacity() {
            self.list
                .try_reserve_exact(self.list.len().max(1))
                .map_err(|_| DriverError::OutOfMemory)?;
        }
        self.held = self.held.saturating_add(place.held());
        self.list.push(place);
        Ok(())
    }

    /// The places kept, in order.
    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = &P> {
        self.list.iter()
    }

    /// Let every other place go, the start kept, the span widening to what
    /// then lies between them — or, the start alone left, back to the span
    /// the stream started with, its places noted again as at first. The list
    /// shrinks to what is kept where a smaller one can be had, so the room is
    /// given back with the places.
    pub(crate) fn thin(&mut self) {
        let mut kept = Vec::new();
        if kept.try_reserve_exact(self.list.len().div_ceil(2)).is_ok() {
            kept.extend(self.list.drain(..).step_by(2));
            self.list = kept;
        } else {
            let mut keep = false;
            self.list.retain(|_| {
                keep = !keep;
                keep
            });
        }
        self.held = self.list.iter().map(P::held).sum();
        self.span = if self.list.len() > 1 {
            let between = self.last_decoded() / self.list.len() as u64;
            self.span.saturating_mul(2).max(between)
        } else {
            self.first_span
        };
    }
}

/// The places one stream keeps, among others sharing an archive's budget.
pub(crate) trait Keeps {
    /// The kind of place it keeps.
    type Place: Place;

    /// Its places.
    fn places(&self) -> &Places<Self::Place>;

    /// Its places, to change.
    fn places_mut(&mut self) -> &mut Places<Self::Place>;

    /// When it was last read: of those holding as much, the one read longest
    /// ago is thinned first.
    fn used(&self) -> u64;
}

/// What an archive's places may hold: a share of the machine's memory, as
/// much of it as the pressure in force leaves derived state. The archive's
/// one stream or its members share it, never both, for an archive is read
/// through one or the other.
#[derive(Copy, Clone)]
pub(crate) struct PlaceBudget {
    budget: CacheBudget,
    gauge: &'static dyn PressureGauge,
}

/// The class the pressure policy reclaims places as: decoded state, rebuilt
/// by decoding the stream again.
const CLASS: ReclaimClass = ReclaimClass::TransformCache;

impl PlaceBudget {
    /// The share of `budget`'s backing an archive's places take, lowered by
    /// its gauge.
    pub(crate) const fn new(budget: WritebackBudget) -> Self {
        Self {
            budget: CacheBudget::from_backing(budget.backing),
            gauge: budget.gauge,
        }
    }

    /// The bytes the pressure in force leaves the places.
    pub(crate) fn ceiling(self) -> usize {
        shrink_target(self.gauge.sample(), CLASS, self.budget)
    }

    /// Whether any place past a start may be kept at all: decoding work done
    /// only to take one is skipped where none would be.
    pub(crate) fn keeps_any(self) -> bool {
        self.ceiling() > 0
    }

    /// Note `place` in `kept[at]`, first letting every other place go of
    /// whichever of `kept` holds the most — of those holding as much, the
    /// one read longest ago — until they hold it within the ceiling. A place
    /// there is no room for is not noted: the read goes on without it.
    pub(crate) fn note<K: Keeps>(self, kept: &mut [K], at: usize, place: K::Place) {
        let allowance = self.gauge.growth_allowance();
        let ceiling = shrink_target(allowance.band(), CLASS, self.budget);
        loop {
            let Some(target) = kept.get(at) else {
                return;
            };
            if !target.places().admits(&place) {
                return;
            }
            let cost = target.places().growth(&place);
            if held(kept).saturating_add(cost) <= ceiling {
                if allowance.permits(CLASS, self.budget, cost) {
                    if let Some(target) = kept.get_mut(at) {
                        // A place there is no room for is not noted.
                        let _ = target.places_mut().push(place);
                    }
                }
                return;
            }
            if !thin_fullest(kept) {
                return;
            }
        }
    }

    /// Let places go from `kept` until they hold no more than the pressure
    /// in force leaves them, answering that ceiling.
    pub(crate) fn relieve<K: Keeps>(self, kept: &mut [K]) -> usize {
        let ceiling = self.ceiling();
        while held(kept) > ceiling && thin_fullest(kept) {}
        ceiling
    }
}

/// What every one of `kept` holds.
fn held<K: Keeps>(kept: &[K]) -> usize {
    kept.iter()
        .map(|keeps| keeps.places().bytes())
        .fold(0, usize::saturating_add)
}

/// Thin whichever of `kept` holding a place past its start holds the most,
/// answering whether one did.
fn thin_fullest<K: Keeps>(kept: &mut [K]) -> bool {
    let fullest = kept
        .iter_mut()
        .filter(|keeps| keeps.places().len() > 1)
        .max_by_key(|keeps| (keeps.places().bytes(), Reverse(keeps.used())));
    match fullest {
        Some(keeps) => {
            keeps.places_mut().thin();
            true
        }
        None => false,
    }
}

#[cfg(test)]
#[path = "places_tests.rs"]
mod tests;
