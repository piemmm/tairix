//! Whose unmap the device is given next.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::super::desk::tests::mapped;
use super::super::desk::{End, Work};
use super::super::places::Place;
use super::Unmaps;

/// Queue the unmap known by `tag`, of a blob of the `of`th context's.
fn push(unmaps: &mut Unmaps<()>, tag: u64, of: usize) {
    let mapped = mapped(of);
    let context = mapped.context;
    let mut place: Box<Place<()>> = Place::try_new().expect("memory");
    place.fill(tag, Work::End(End::Mapping(mapped)), ());
    unmaps.push(place, context);
}

/// Unmaps waiting, in the order they came: whose each is, its tag their place.
fn waiting(whose: &[usize]) -> Unmaps<()> {
    let mut unmaps = Unmaps::new();
    for (&of, tag) in whose.iter().zip(1..) {
        push(&mut unmaps, tag, of);
    }
    unmaps
}

/// The tags of every one waiting, each answered before the next is given.
fn given(unmaps: &mut Unmaps<()>) -> Vec<u64> {
    core::iter::from_fn(|| {
        let tag = unmaps.take()?.tag;
        unmaps.answered(tag);
        Some(tag)
    })
    .collect()
}

fn next(unmaps: &Unmaps<()>) -> Option<u64> {
    unmaps.next().map(|place| place.tag)
}

#[test]
fn contexts_take_turns_each_in_its_own_order() {
    let mut unmaps = waiting(&[0, 0, 0, 1, 2, 1]);
    assert!(!unmaps.is_empty());
    assert_eq!(given(&mut unmaps), [1, 4, 5, 2, 6, 3]);
    assert!(unmaps.is_empty());
    assert!(next(&unmaps).is_none());
}

#[test]
fn a_context_that_comes_later_waits_for_no_more_than_one_of_each_other() {
    let mut unmaps = waiting(&[0; 100]);
    for tag in [1, 2] {
        assert_eq!(unmaps.take().map(|place| place.tag), Some(tag));
        unmaps.answered(tag);
    }
    push(&mut unmaps, 101, 1);
    assert_eq!(given(&mut unmaps)[..3], [3, 101, 4]);
}

#[test]
fn none_is_given_while_one_is_out() {
    let mut unmaps = waiting(&[0, 1]);
    assert!(!unmaps.is_out());
    assert_eq!(next(&unmaps), Some(1));
    assert!(unmaps.take().is_some());
    assert!(unmaps.is_out());
    assert_eq!(next(&unmaps), None);
    assert!(unmaps.take().is_none());
    unmaps.answered(2);
    assert!(unmaps.is_out(), "another order's answer frees none");
    unmaps.answered(1);
    assert_eq!(next(&unmaps), Some(2));
}
