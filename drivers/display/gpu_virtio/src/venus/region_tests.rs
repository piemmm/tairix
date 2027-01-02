//! Room in the region while parts of it are on their way back.

use alloc::sync::Arc;
use std::thread::JoinHandle;

use tairix_abi::hwtree::HwResource;
use tairix_abi::{DriverError, PAGE_SIZE};
use tairix_virtio::{Part, SharedMemory, VirtioError};

use super::Region;

const PAGE: u64 = PAGE_SIZE as u64;

/// A region of `pages` pages.
fn region(pages: u64) -> Arc<Region> {
    let whole = HwResource::memory_region(0x1_0000_0000, pages * PAGE, 1);
    Arc::new(Region::new(SharedMemory::new(whole).expect("a region")))
}

const REFUSED: VirtioError = VirtioError::Host(DriverError::NoSpace);

/// A thread asking `region` for `pages` pages, which waits for room by now or
/// has its answer.
fn asked(region: &Arc<Region>, pages: u64) -> JoinHandle<Result<Part, VirtioError>> {
    let asking = Arc::clone(region);
    let thread = std::thread::spawn(move || asking.reserve(pages * PAGE));
    while !region.is_waited_for() && !thread.is_finished() {
        std::thread::yield_now();
    }
    thread
}

#[test]
fn room_is_waited_for_while_parts_are_on_their_way_back() {
    let region = region(4);
    let [first, second] = [(); 2].map(|()| region.reserve(2 * PAGE).expect("room"));
    let [one, other] = [(); 2].map(|()| region.leave());
    let whole = asked(&region, 4);
    one.back(first);
    other.back(second);
    let part = whole.join().expect("joined").expect("room");
    assert_eq!(part.size(), 4 * PAGE);
}

/// Regression: each part that came back had every thread that waited go over
/// every part there was, under the lock the display's own work takes.
#[test]
fn who_waits_is_told_of_no_room_too_small_for_it() {
    let region = region(4);
    let [first, second, third, _last] = [(); 4].map(|()| region.reserve(PAGE).expect("room"));
    let [one, two, three] = [(); 3].map(|()| region.leave());
    let wanted = asked(&region, 3);
    two.back(second);
    assert!(region.is_waited_for(), "one page");
    one.back(first);
    assert!(region.is_waited_for(), "two together");
    three.back(third);
    let part = wanted.join().expect("joined").expect("three together");
    assert_eq!((part.offset(), part.size()), (0, 3 * PAGE));
}

#[test]
fn of_several_that_wait_the_one_wanting_least_is_told_of_room_for_it() {
    for wanted in [[2, 3], [3, 2]] {
        let region = region(4);
        let mut parts = region.parts.lock();
        assert!(!parts.end_a_wait(4 * PAGE), "nobody waits");
        for pages in wanted {
            parts.want(pages * PAGE);
        }
        assert!(!parts.end_a_wait(PAGE));
        assert!(parts.end_a_wait(2 * PAGE), "{wanted:?}");
    }
}

#[test]
fn a_part_that_never_comes_back_ends_the_wait_for_it() {
    let region = region(1);
    let _held = region.reserve(PAGE).expect("room");
    let leaving = region.leave();
    let wanted = asked(&region, 1);
    drop(leaving);
    assert_eq!(wanted.join().expect("joined").err(), Some(REFUSED));
}

#[test]
fn a_full_region_with_nothing_on_its_way_back_refuses_at_once() {
    let region = region(1);
    let _held = region.reserve(PAGE).expect("room");
    assert_eq!(region.reserve(PAGE).err(), Some(REFUSED));
    let _leaving = region.leave();
    assert_eq!(
        region.reserve(2 * PAGE).err(),
        Some(REFUSED),
        "more than the region holds is never waited for"
    );
}

#[test]
fn a_part_that_starts_back_after_an_asking_is_not_waited_for() {
    let region = region(2);
    let [first, _held] = [(); 2].map(|()| region.reserve(PAGE).expect("room"));
    let [one, other] = [(); 2].map(|()| region.leave());
    let until = region.parts.lock().departures.next();
    drop(other);
    one.back(first);
    let _last = region.leave();
    let parts = region.parts.lock();
    assert_eq!(
        region.reserve_by(parts, until, 2 * PAGE).err(),
        Some(REFUSED),
        "every part it was for has settled"
    );
    assert!(region.reserve(PAGE).is_ok());
}
