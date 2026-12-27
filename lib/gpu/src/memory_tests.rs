use alloc::sync::Arc;

use super::{overlaps, Budget, Charge, Held, Upkeep};
use crate::Error;

/// A heap of `size` bytes and a context's budget on it, whose own memory
/// takes `itself` bytes of it.
fn context_on(size: u64, itself: u64) -> (Arc<Budget>, Arc<Budget>) {
    let heap = Arc::new(Budget::new(size, Error::HeapFull));
    let own = Charge::take(&[&heap], itself, Held::Host).expect("room");
    let context = Budget::of_context(size, own, &[Arc::clone(&heap)]).expect("room");
    (heap, Arc::new(context))
}

#[test]
fn spans_share_a_value_only_where_both_hold_one() {
    for (a, b, shared) in [
        (0..4, 2..6, true),
        (0..8, 2..4, true),
        (0..4, 4..8, false),
        (0..8, 4..4, false),
        (0..8, 0..0, false),
        (0..8, 8..8, false),
        (3..3, 3..3, false),
    ] {
        assert_eq!(overlaps(&a, &b), shared, "{a:?} and {b:?}");
        assert_eq!(overlaps(&b, &a), shared, "{b:?} and {a:?}");
    }
}

#[test]
fn an_owed_upkeep_keeps_its_heap_charged_until_nothing_names_its_context() {
    let (heap, context) = context_on(1 << 20, 64);
    let memory = Charge::take(&[&context, &heap], 4096, Held::Allocation).expect("room");
    let kept = Charge::take(&[&context, &heap], 32, Held::Host).expect("room");
    let alone = Charge::take(&[&context], 8, Held::Host).expect("room");
    Upkeep::of([Some(memory), Some(kept)]).owe();
    alone.owe();
    assert_eq!(heap.taken(), 64 + 4096 + 32, "owed while the context lives");
    assert_eq!(context.taken(), 4096 + 32 + 8, "and still its own to spend");
    assert_eq!(
        (heap.taken_by(Held::Allocation), heap.taken_by(Held::Host)),
        (4096, 64 + 32),
        "each kind kept apart"
    );
    drop(context);
    assert_eq!(
        heap.taken(),
        0,
        "given back with the context, its own memory too"
    );
}

#[test]
fn a_charge_owed_to_no_context_is_given_back_now() {
    let (heap, context) = context_on(1 << 20, 64);
    Charge::take(&[&heap], 4096, Held::Allocation)
        .expect("room")
        .owe();
    assert_eq!(heap.taken(), 64, "a heap's own charge");
    let elsewhere = Arc::new(Budget::new(1 << 20, Error::HeapFull));
    Charge::take(&[&context, &elsewhere], 4096, Held::Allocation)
        .expect("room")
        .owe();
    assert_eq!(
        (elsewhere.taken(), context.taken()),
        (0, 0),
        "one on a heap the context was not made with"
    );
    Upkeep::default().owe();
    assert_eq!(
        heap.taken(),
        64,
        "an upkeep paying for nothing owes nothing"
    );
}

#[test]
fn a_context_s_budget_keeps_room_to_owe_every_heap_and_counts_it() {
    let heaps = [
        Arc::new(Budget::new(1 << 20, Error::HeapFull)),
        Arc::new(Budget::new(1 << 20, Error::HeapFull)),
    ];
    let own = Charge::take(&[&heaps[0]], 0, Held::Host).expect("room");
    let context = Budget::of_context(1 << 20, own, &heaps).expect("room");
    assert_eq!(context.owed.len(), heaps.len());
    assert_eq!(
        Budget::owed_bytes(heaps.len()),
        (context.owed.capacity() * size_of::<super::Owed>()) as u64,
        "what the model charges for it is what it holds"
    );
}

/// An upkeep takes in another's charges, each with the one of its kind, and
/// gives them back together; another context's it refuses whole.
#[test]
fn an_upkeep_takes_in_its_context_s_charges_and_no_other_s() {
    let (heap, context) = context_on(1 << 20, 64);
    let of = |allocated, hosted| {
        let take = |bytes, held| Charge::take(&[&context, &heap], bytes, held).expect("room");
        let memory = take(allocated, Held::Allocation);
        Upkeep::of([Some(memory), Some(take(hosted, Held::Host))])
    };
    let mut kept = Upkeep::default();
    kept.absorb(of(4096, 32)).expect("into nothing");
    kept.absorb(of(8192, 16)).expect("each into its kind");
    assert_eq!(heap.taken_by(Held::Allocation), 4096 + 8192);
    assert_eq!(heap.taken_by(Held::Host), 64 + 32 + 16);

    let elsewhere = Arc::new(Budget::new(1 << 20, Error::HeapFull));
    let stranger = Charge::take(&[&elsewhere, &heap], 512, Held::Allocation).expect("room");
    let stranger = Upkeep::of([None, Some(stranger)]);
    assert_eq!(kept.absorb(stranger), Err(Error::Malformed));
    assert_eq!(elsewhere.taken(), 0, "given back");

    kept.release(4096 + 8192 + 8);
    assert_eq!(heap.taken(), 64 + 40, "the first kind whole, then the next");
    kept.release(u64::MAX);
    assert_eq!((heap.taken(), context.taken()), (64, 0));
}

/// What can be done without is held to the limit as it is taken, refuses nothing
/// else after, and is said to be over once anything it is taken from needs its
/// room.
#[test]
fn what_is_spare_is_refused_past_the_limit_and_refuses_nothing_else() {
    let (heap, context) = context_on(1 << 12, 64);
    let take = |bytes, held| Charge::take(&[&context, &heap], bytes, held);
    let own = take(1024, Held::Allocation).expect("room");
    let spare = take(2048, Held::Spare).expect("room");
    assert_eq!(
        take(2048, Held::Spare).err(),
        Some(Error::OverLimit),
        "beside what is spare already"
    );
    assert_eq!((context.taken(), heap.taken()), (1024, 1024 + 64));
    let mut kept = Upkeep::of([Some(spare), None]);
    assert_eq!((kept.bytes(), kept.over()), (2048, false));

    let more = take(960, Held::Host).expect("beside what is spare");
    assert!(!kept.over(), "to the heap's last byte");
    let last = take(1, Held::Host).expect("in the spare's room");
    assert!(kept.over());
    kept.release(1);
    assert!(!kept.over());
    drop(last);
    let filled = take(4096 - 64 - 1024 - 960, Held::Allocation).expect("to the last");
    assert!(kept.over());
    assert_eq!(take(1, Held::Host).err(), Some(Error::HeapFull));
    kept.release(u64::MAX);
    assert!(!kept.over(), "none is left to go");
    drop(filled);
    let spare = Upkeep::of([Some(take(64, Held::Spare).expect("room")), None]);
    let filled = take(4096 - 64 - 1024 - 960, Held::Allocation).expect("to the last");
    let over = (spare.over(), kept.over());
    assert_eq!(
        over,
        (true, false),
        "what is spare elsewhere is not its own"
    );
    drop((kept, spare));
    drop((own, more, filled));
    assert_eq!((context.taken(), heap.taken()), (0, 64));
    assert_eq!(context.taken_by(Held::Spare), 0);
}

/// What is made spare stays taken from every budget it was, each kind of it in turn
/// as far as it goes.
#[test]
fn what_is_made_spare_stays_taken_from_every_budget() {
    let (heap, context) = context_on(1 << 12, 64);
    let take = |bytes, held| Charge::take(&[&context, &heap], bytes, held).expect("room");
    let mut kept = Upkeep::of([
        Some(take(100, Held::Host)),
        Some(take(50, Held::Allocation)),
    ]);
    let first = kept.spare(40);
    let taken = || Held::ALL.map(|held| (context.taken_by(held), heap.taken_by(held)));
    assert_eq!((kept.bytes(), first.bytes()), (110, 40));
    assert_eq!(taken(), [(50, 50), (60, 60 + 64), (40, 40)]);
    let rest = kept.spare(90);
    assert_eq!((kept.bytes(), rest.bytes()), (20, 90));
    assert_eq!(taken(), [(20, 20), (0, 64), (130, 130)]);
    assert_eq!(kept.spare(0).bytes(), 0);
    drop((first, rest));
    assert_eq!(taken(), [(20, 20), (0, 64), (0, 0)]);
}
