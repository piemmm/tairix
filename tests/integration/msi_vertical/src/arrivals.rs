//! The interrupts the port's handler took, and parking until it has.

use core::sync::atomic::{AtomicU32, Ordering};

use tairix_itest_port_kernel::Interrupts;

use crate::Step;

/// The interrupts a port maps, numbered from 0 its own way.
pub const MAPPED: usize = 3;

/// Each mapped interrupt's arrivals, and those of any other: an interrupt
/// handler is handed no context to count in.
static ARRIVED: [AtomicU32; MAPPED] = [const { AtomicU32::new(0) }; MAPPED];
static UNMAPPED: AtomicU32 = AtomicU32::new(0);

/// Count an interrupt the handler took: `index`, its place among the mapped
/// ones, or [`None`] for one never mapped.
pub fn arrive(index: Option<usize>) {
    let counter = index
        .and_then(|index| ARRIVED.get(index))
        .unwrap_or(&UNMAPPED);
    counter.fetch_add(1, Ordering::AcqRel);
}

/// How often mapped interrupt `index` arrived.
#[must_use]
pub fn arrived(index: usize) -> u32 {
    ARRIVED
        .get(index)
        .map_or(0, |counter| counter.load(Ordering::Acquire))
}

/// Park until mapped interrupt `index` has arrived `count` times.
pub fn await_arrival(index: usize, count: u32) {
    // SAFETY: the only handler the unmask runs is the port's MSI handler,
    // which only counts.
    unsafe {
        tairix_sync::irq::wait_until::<Interrupts, _>(|| (arrived(index) >= count).then_some(()));
    }
}

/// Whether the mapped interrupts arrived exactly as often as `expected` says,
/// and nothing unmapped arrived at all.
///
/// # Errors
///
/// [`Step::Forged`] on any other count.
pub fn expect_arrivals(expected: [u32; MAPPED]) -> Result<(), Step> {
    let exact = (0..MAPPED).all(|index| arrived(index) == expected[index]);
    if exact && UNMAPPED.load(Ordering::Acquire) == 0 {
        Ok(())
    } else {
        Err(Step::Forged)
    }
}
