//! The queues of places, held to what a deque of their tags does.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;

use super::super::desk::tests::named;
use super::super::desk::{End, Work};
use super::{Place, Queue};

/// A place whose order is known by `tag`.
fn place(tag: u64) -> Box<Place<()>> {
    let mut place = Place::try_new().expect("memory");
    place.fill(tag, Work::End(End::Blob(named(0).1)), ());
    place
}

/// The tags of all in `queue`, as they go.
fn drained(mut queue: Queue<()>) -> Vec<u64> {
    core::iter::from_fn(|| queue.pop_front())
        .map(|place| place.tag)
        .collect()
}

/// Every run of up to six steps, each a place queued at either end, the front
/// one let go, or one taken out wherever it is, leaves what a deque holds, in its
/// order.
#[test]
fn a_queue_does_what_a_deque_does_whatever_is_done_to_it() {
    const STEPS: usize = 6;
    let longest = if cfg!(miri) { 4 } else { 6 };
    for run in 0..STEPS.pow(longest) {
        let mut queue = Queue::new();
        let mut deque = VecDeque::new();
        let mut left = run;
        for tag in 0..u64::from(longest) {
            let out = match left % STEPS {
                0 => {
                    queue.push_back(place(tag));
                    deque.push_back(tag);
                    None
                }
                1 => {
                    queue.push_front(place(tag));
                    deque.push_front(tag);
                    None
                }
                2 => {
                    assert_eq!(queue.pop_front().map(|place| place.tag), deque.pop_front());
                    None
                }
                3 => Some(0),
                4 => Some(deque.len() / 2),
                _ => Some(deque.len().saturating_sub(1)),
            };
            if let Some(at) = out {
                let held = deque.remove(at);
                let taken = queue.remove(held.unwrap_or(u64::MAX));
                assert_eq!(taken.map(|place| place.tag), held);
            }
            left /= STEPS;
            assert_eq!(queue.front().map(|place| place.tag), deque.front().copied());
            assert_eq!(queue.is_empty(), deque.is_empty());
            assert_eq!(queue.iter().count(), deque.len());
        }
        assert_eq!(drained(queue), Vec::from(deque), "run {run}");
    }
}

/// A queue let go lets its places go one at a time: as each owns the next, going
/// down through them would take the stack their number deep.
#[test]
fn a_long_queue_is_let_go_in_little_stack() {
    let places = if cfg!(miri) { 500 } else { 100_000 };
    for front in [false, true] {
        let mut queue = Queue::new();
        for tag in 0..places {
            if front {
                queue.push_front(place(tag));
            } else {
                queue.push_back(place(tag));
            }
        }
        drop(queue);
    }
}
