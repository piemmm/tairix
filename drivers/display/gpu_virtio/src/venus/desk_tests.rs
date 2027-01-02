//! The desk's turns, held white-box on one thread, so each step a turn takes is
//! seen as it is taken.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use tairix_abi::hwtree::HwResource;
use tairix_abi::DriverError;
use tairix_collections::SlotMap;
use tairix_virtio::{Part, SharedMemory};

use super::{Answer, Desk, End, Order, Payload, Rouse, Work};
use crate::three_d::{Blob, Context};
use crate::venus::region::Mapped;
use crate::wire::BlobSpec;

/// A rouse that fails its first `failing` times, counting each.
struct Counted {
    rouses: Arc<AtomicUsize>,
    failing: usize,
}

impl Rouse for Counted {
    fn rouse(&self) -> bool {
        self.rouses.fetch_add(1, Ordering::SeqCst) >= self.failing
    }
}

fn desk(failing: usize) -> (Desk<u32>, Arc<AtomicUsize>) {
    let rouses = Arc::new(AtomicUsize::new(0));
    let rouse = Counted {
        rouses: Arc::clone(&rouses),
        failing,
    };
    (Desk::new(Box::new(rouse)), rouses)
}

/// The `of`th context and blob there are.
pub(in crate::venus) fn named(of: usize) -> (Context, Blob) {
    let mut contexts = SlotMap::<Context, ()>::new();
    let mut blobs = SlotMap::<Blob, ()>::new();
    let made = (0..=of).map(|_| {
        let context = contexts.try_insert(()).expect("room");
        (context, blobs.try_insert(()).expect("room"))
    });
    made.last().expect("one")
}

/// A blob of the `of`th context, mapped at a page.
pub(crate) fn mapped(of: usize) -> Mapped {
    let region = HwResource::memory_region(0x1_0000_0000, 1 << 20, 1);
    let (context, blob) = named(of);
    Mapped {
        context,
        blob,
        part: part_of(region),
    }
}

fn part_of(region: HwResource) -> Part {
    SharedMemory::new(region)
        .expect("a region")
        .reserve(1)
        .expect("a part")
}

/// Queue an order that makes nothing.
fn order(desk: &Desk<u32>, then: u32) {
    let (context, _) = named(0);
    let submit = Order::Submit {
        context,
        ring: 0,
        payload: Payload::new(),
    };
    assert!(desk.order(submit, then).is_ok());
}

/// Have a blob made, as the display loop answers: one more for the desk to
/// let go.
fn make(desk: &Desk<u32>) {
    let (context, blob) = named(0);
    let spec = BlobSpec {
        blob_id: 0,
        size: 1,
        mappable: true,
        shareable: false,
    };
    assert!(desk.order(Order::MakeBlob(context, spec), 0).is_ok());
    let (tag, _) = desk.take().expect("the making");
    desk.answer(tag, Answer::Blob(blob));
    assert!(matches!(desk.next_answer(), Some((0, Answer::Blob(_)))));
}

/// A desk holding `blobs` made, its rouses counted from there.
fn holding(blobs: usize) -> (Desk<u32>, Arc<AtomicUsize>) {
    let (desk, rouses) = desk(0);
    for _ in 0..blobs {
        make(&desk);
    }
    desk.begin_turn();
    rouses.store(0, Ordering::SeqCst);
    (desk, rouses)
}

/// Queue the unmap of a blob of one context's.
fn unmap(desk: &Desk<u32>, then: u32) {
    desk.end(End::Mapping(mapped(0)), then);
}

/// What was left with the order taken under `tag`.
fn left(desk: &Desk<u32>, tag: u64) -> u32 {
    let state = desk.state.lock();
    let mut taken = state.taken.iter();
    let place = taken.find(|place| place.tag == tag).expect("taken");
    *place.left().expect("left with it")
}

/// Take all that may be taken now: what was left with each and its tag, and
/// whether it is an unmap.
fn taken(desk: &Desk<u32>) -> Vec<(u32, bool, u64)> {
    core::iter::from_fn(|| desk.take())
        .map(|(tag, work)| {
            let unmaps = matches!(work, Work::End(End::Mapping(_)));
            (left(desk, tag), unmaps, tag)
        })
        .collect()
}

/// [`taken`], the tags aside.
fn given(desk: &Desk<u32>) -> Vec<(u32, bool)> {
    let taken = taken(desk).into_iter();
    taken.map(|(then, unmaps, _)| (then, unmaps)).collect()
}

/// Answer the unmap taken under `tag`: its part comes back.
fn unmapped(desk: &Desk<u32>, tag: u64) {
    desk.answer(tag, Answer::Unmapped(mapped(0).part));
}

/// Who the next answer is for.
fn answered(desk: &Desk<u32>) -> Option<u32> {
    desk.next_answer().map(|(then, _)| then)
}

#[test]
fn one_unmap_is_out_at_a_time_and_other_orders_pass_those_waiting() {
    let (desk, _) = holding(3);
    unmap(&desk, 1);
    unmap(&desk, 2);
    unmap(&desk, 3);
    order(&desk, 4);
    order(&desk, 5);
    let first = taken(&desk);
    let [(1, true, unmapping), (4, false, _), (5, false, _)] = first[..] else {
        panic!("{first:?}");
    };
    order(&desk, 6);
    assert_eq!(given(&desk), [(6, false)]);
    unmapped(&desk, unmapping);
    assert_eq!(given(&desk), [], "its answer is not yet acted on");
    assert_eq!(answered(&desk), Some(1));
    order(&desk, 7);
    let next = taken(&desk);
    let [(2, true, unmapping), (7, false, _)] = next[..] else {
        panic!("the next unmap before what came after it: {next:?}");
    };
    unmapped(&desk, unmapping);
    assert_eq!(answered(&desk), Some(2));
    assert_eq!(given(&desk), [(3, true)]);
}

#[test]
fn an_unmap_keeps_its_turn_among_the_orders() {
    let (desk, _) = holding(1);
    order(&desk, 1);
    unmap(&desk, 2);
    order(&desk, 3);
    assert_eq!(given(&desk), [(1, false), (2, true), (3, false)]);
}

/// An unmap put back is the next again, whoever's turn it would be, and the one
/// that is out until it is answered.
#[test]
fn an_unmap_put_back_is_the_next_one_again() {
    let (desk, _) = holding(2);
    unmap(&desk, 1);
    desk.end(End::Mapping(mapped(1)), 2);
    let (tag, put) = desk.take().expect("an unmap");
    order(&desk, 3);
    desk.put_back(tag, put);
    let first = taken(&desk);
    let [(1, true, unmapping), (3, false, _)] = first[..] else {
        panic!("{first:?}");
    };
    unmapped(&desk, unmapping);
    assert_eq!(answered(&desk), Some(1));
    assert_eq!(given(&desk), [(2, true)]);
}

#[test]
fn an_unmap_waiting_for_another_rouses_nobody() {
    let (desk, rouses) = holding(2);
    unmap(&desk, 1);
    desk.begin_turn();
    assert_eq!(given(&desk), [(1, true)]);
    unmap(&desk, 2);
    assert_eq!(rouses.load(Ordering::SeqCst), 1);
    order(&desk, 3);
    assert_eq!(rouses.load(Ordering::SeqCst), 2, "another order does");
}

#[test]
fn an_unmap_acted_on_has_the_display_loop_roused_for_the_next() {
    let (desk, rouses) = holding(2);
    unmap(&desk, 1);
    unmap(&desk, 2);
    order(&desk, 3);
    desk.begin_turn();
    let first = taken(&desk);
    let [(1, true, unmapping), (3, false, other)] = first[..] else {
        panic!("{first:?}");
    };
    unmapped(&desk, unmapping);
    desk.answer(other, Answer::Done);
    assert_eq!(answered(&desk), Some(1));
    assert_eq!(rouses.load(Ordering::SeqCst), 1, "it is not yet acted on");
    assert_eq!(answered(&desk), Some(3));
    assert_eq!(rouses.load(Ordering::SeqCst), 2);
    assert_eq!(given(&desk), [(2, true)]);
}

#[test]
fn an_order_given_as_an_unmap_is_acted_on_brings_the_next_its_rouse() {
    let (desk, rouses) = holding(2);
    unmap(&desk, 1);
    unmap(&desk, 2);
    order(&desk, 3);
    desk.begin_turn();
    let first = taken(&desk);
    let [(1, true, unmapping), (3, false, other)] = first[..] else {
        panic!("{first:?}");
    };
    unmapped(&desk, unmapping);
    desk.answer(other, Answer::Done);
    assert!(desk.next_answer().is_some());
    order(&desk, 4);
    assert_eq!(rouses.load(Ordering::SeqCst), 2);
    assert!(desk.next_answer().is_some());
    assert_eq!(rouses.load(Ordering::SeqCst), 2, "one serves both");
    assert_eq!(given(&desk), [(2, true), (4, false)]);
}

#[test]
fn a_rouse_owed_is_given_again_by_the_thread_that_waits_for_answers() {
    let (desk, rouses) = desk(1);
    order(&desk, 1);
    let (tag, _) = desk.take().expect("an order");
    desk.answer(tag, Answer::Done);
    assert_eq!(rouses.load(Ordering::SeqCst), 1);
    assert!(desk.next_answer().is_some());
    assert_eq!(rouses.load(Ordering::SeqCst), 2);
}

/// What the device made is let go with no memory to be had, each step in the
/// place the one before it leaves. Regression: a want of it left a context on
/// the host for good, with all it held.
#[test]
fn what_was_made_is_let_go_in_the_places_its_making_left() {
    let (desk, _) = holding(8);
    desk.starve();
    assert!(
        desk.order(Order::MakeContext, 1).is_err(),
        "nothing to spare"
    );
    for then in 1..=8 {
        unmap(&desk, then);
    }
    let mut ends = 0;
    for _ in 0..=8 {
        for (_, unmaps, tag) in taken(&desk) {
            if unmaps {
                unmapped(&desk, tag);
            } else {
                desk.answer(tag, Answer::Done);
            }
        }
        while desk.has_answers() {
            match desk.next_answer() {
                Some((_, Answer::Unmapped(_))) => desk.end(End::Blob(named(0).1), 9),
                _ => ends += 1,
            }
        }
    }
    assert_eq!(ends, 8);
    assert_eq!(desk.kept(), 0, "none is kept for what is gone");
    assert!(desk.state.lock().is_idle());
}

/// An order with no memory to be had goes back as it came, and takes none of the
/// places kept for letting go.
#[test]
fn an_order_refused_goes_back_whole() {
    let (desk, rouses) = holding(2);
    desk.starve();
    let Mapped { blob, part, .. } = mapped(0);
    let offset = part.offset();
    let refused = desk.order(Order::MapBlob(blob, part), 7);
    let Err((Order::MapBlob(back, part), 7)) = refused else {
        panic!("the order, and what was left with it");
    };
    assert_eq!((back, part.offset()), (blob, offset));
    assert_eq!(desk.kept(), 2);
    assert!(desk.take().is_none());
    assert_eq!(rouses.load(Ordering::SeqCst), 0);
}

/// An order that made nothing, and a blob the device maps yet, keep no place:
/// neither is ever let go.
#[test]
fn what_is_never_to_be_let_go_keeps_no_place() {
    let (desk, _) = holding(1);
    let kept = || desk.kept();
    assert!(desk.order(Order::MakeContext, 1).is_ok());
    let (tag, _) = desk.take().expect("the making");
    desk.answer(tag, Answer::Refused(DriverError::OutOfMemory, None));
    assert_eq!(answered(&desk), Some(1));
    assert_eq!(kept(), 1, "nothing was made");
    unmap(&desk, 2);
    assert_eq!(kept(), 0, "the unmap has it");
    let (tag, _) = desk.take().expect("the unmap");
    desk.answer(tag, Answer::Refused(DriverError::DeviceFault, None));
    assert_eq!(answered(&desk), Some(2));
    assert_eq!(kept(), 0, "still mapped, it is never ended");
    make(&desk);
    unmap(&desk, 3);
    let (tag, _) = desk.take().expect("the unmap");
    let part = Some(mapped(0).part);
    desk.answer(tag, Answer::Refused(DriverError::NotFound, part));
    assert_eq!(answered(&desk), Some(3));
    assert_eq!(kept(), 1, "its part came back, so its end comes next");
    let Mapped { blob, part, .. } = mapped(0);
    assert!(desk.order(Order::MapBlob(blob, part), 4).is_ok());
    let (tag, _) = desk.take().expect("the mapping");
    let part = Some(mapped(0).part);
    desk.answer(tag, Answer::Refused(DriverError::NoSpace, part));
    assert_eq!(answered(&desk), Some(4));
    assert_eq!(kept(), 1, "a mapping refused leaves no more to let go");
}

/// An order put back waits in the place it came in, which wants no memory of the
/// display loop. Regression: the line grew for it where another had taken the
/// room it left, and ended the driver where it could not.
#[test]
fn an_order_put_back_wants_no_memory() {
    let (desk, _) = desk(0);
    order(&desk, 1);
    let first = |desk: &Desk<u32>| {
        let state = desk.state.lock();
        state.orders.front().map(core::ptr::from_ref)
    };
    let place = first(&desk);
    let (tag, put) = desk.take().expect("an order");
    order(&desk, 2);
    desk.put_back(tag, put);
    assert_eq!(first(&desk), place);
    assert_eq!(
        given(&desk),
        [(1, false), (2, false)],
        "first in line again"
    );
}

#[test]
fn a_desk_closed_with_unmaps_waiting_answers_them_before_it_ends() {
    let (desk, _) = holding(2);
    unmap(&desk, 1);
    unmap(&desk, 2);
    desk.close();
    for then in [1, 2] {
        let now = taken(&desk);
        let [(_, true, tag)] = now[..] else {
            panic!("an unmap: {now:?}");
        };
        unmapped(&desk, tag);
        assert_eq!(answered(&desk), Some(then));
    }
    assert!(desk.next_answer().is_none());
}

#[test]
fn orders_are_carried_out_in_turn_and_answered_with_what_was_left_with_them() {
    let (desk, _) = desk(0);
    order(&desk, 7);
    order(&desk, 8);
    let (first, _) = desk.take().expect("an order");
    let (second, _) = desk.take().expect("an order");
    assert_eq!([left(&desk, first), left(&desk, second)], [7, 8]);
    assert!(desk.take().is_none());
    desk.answer(second, Answer::Done);
    desk.answer(first, Answer::Refused(DriverError::Busy, None));
    let (then, answer) = desk.next_answer().expect("answered");
    assert_eq!(then, 8, "answers in the order they came");
    assert!(matches!(answer, Answer::Done));
    let (then, answer) = desk.next_answer().expect("answered");
    assert_eq!(then, 7);
    assert!(matches!(answer, Answer::Refused(DriverError::Busy, None)));
}

#[test]
fn an_order_put_back_is_first_in_line_again() {
    let (desk, _) = desk(0);
    order(&desk, 1);
    order(&desk, 2);
    let (tag, put) = desk.take().expect("an order");
    desk.put_back(tag, put);
    let (again, _) = desk.take().expect("the order put back");
    assert_eq!(again, tag);
    desk.answer(again, Answer::Done);
    assert_eq!(answered(&desk), Some(1));
}

#[test]
fn a_burst_of_orders_rouses_the_display_loop_once_per_turn() {
    let (desk, rouses) = desk(0);
    order(&desk, 1);
    order(&desk, 2);
    assert_eq!(rouses.load(Ordering::SeqCst), 1, "one rouse for the burst");
    desk.begin_turn();
    assert_eq!(given(&desk).len(), 2);
    order(&desk, 3);
    assert_eq!(
        rouses.load(Ordering::SeqCst),
        2,
        "an order after the turn began rouses again"
    );
}

#[test]
fn a_rouse_that_could_not_be_given_is_owed_and_given_with_the_next_order() {
    let (desk, rouses) = desk(1);
    order(&desk, 1);
    assert_eq!(rouses.load(Ordering::SeqCst), 1);
    order(&desk, 2);
    assert_eq!(
        rouses.load(Ordering::SeqCst),
        2,
        "the owed rouse given again"
    );
    order(&desk, 3);
    assert_eq!(rouses.load(Ordering::SeqCst), 2, "and none past it");
}

#[test]
fn a_closed_desk_ends_its_answers_once_every_order_is_answered() {
    let (desk, _) = desk(0);
    order(&desk, 1);
    let (tag, _) = desk.take().expect("an order");
    desk.close();
    desk.answer(tag, Answer::Done);
    assert_eq!(answered(&desk), Some(1));
    assert!(desk.next_answer().is_none());
}

/// An answer given twice, or to nothing taken, changes nothing: a tag names
/// its order until that is answered, and no order after it.
#[test]
fn an_answer_to_nothing_taken_is_dropped() {
    let (desk, _) = desk(0);
    desk.answer(99, Answer::Done);
    order(&desk, 1);
    let (tag, _) = desk.take().expect("an order");
    desk.answer(tag, Answer::Done);
    desk.answer(tag, Answer::Done);
    assert_eq!(answered(&desk), Some(1));
    order(&desk, 2);
    let (next, _) = desk.take().expect("an order");
    desk.answer(tag, Answer::Done);
    assert!(!desk.has_answers(), "the old tag names nothing now");
    desk.answer(next, Answer::Done);
    desk.close();
    assert_eq!(answered(&desk), Some(2));
    assert!(desk.next_answer().is_none());
}
