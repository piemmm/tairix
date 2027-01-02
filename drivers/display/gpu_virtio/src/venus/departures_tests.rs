//! What is waited for, and what is not.

use alloc::vec::Vec;

use super::Departures;

#[test]
fn what_sets_off_after_an_asking_neither_ends_nor_lengthens_its_wait() {
    let mut departures = Departures::new();
    let [one, other] = [(); 2].map(|()| departures.leave());
    let until = departures.next();
    for later in [(); 3].map(|()| departures.leave()) {
        departures.settle(later);
    }
    assert!(!departures.settled_before(until), "neither it is for has");
    departures.settle(other);
    assert!(
        !departures.settled_before(until),
        "nor has the first of them"
    );
    let last = departures.leave();
    departures.settle(one);
    assert!(departures.settled_before(until), "both have");
    departures.settle(last);
    assert_eq!(departures.unsettled(), 0);
}

#[test]
fn a_wait_ends_with_the_last_departure_it_is_for() {
    let mut departures = Departures::new();
    let [one, other] = [(); 2].map(|()| departures.leave());
    assert!(!departures.end_a_wait(), "nobody waits");
    departures.await_until(departures.next());
    departures.settle(other);
    assert!(!departures.end_a_wait());
    departures.settle(one);
    assert!(departures.end_a_wait());
}

#[test]
fn of_several_waits_the_soonest_to_end_is_told_of() {
    for swapped in [false, true] {
        let mut departures = Departures::new();
        let one = departures.leave();
        let mut waits = [departures.next(), {
            let _other = departures.leave();
            departures.next()
        }];
        if swapped {
            waits.reverse();
        }
        for until in waits {
            departures.await_until(until);
        }
        departures.settle(one);
        assert!(departures.end_a_wait());
    }
}

#[test]
fn departures_settle_in_any_order_and_leave_nothing_behind() {
    let mut departures = Departures::new();
    let mut leaving: Vec<_> = (0..6).map(|_| departures.leave()).collect();
    for at in [3, 0, 2, 2, 1, 0] {
        departures.settle(leaving.remove(at));
        assert_eq!(departures.unsettled(), leaving.len());
    }
    assert_eq!((departures.first.get(), departures.leaving.len()), (7, 0));
}

#[test]
fn what_is_no_departure_or_has_settled_settles_nothing() {
    let mut departures = Departures::new();
    let [first, second] = [(); 2].map(|()| departures.leave());
    departures.settle(None);
    departures.settle(Some(departures.next()));
    assert_eq!(departures.unsettled(), 2);
    for _ in 0..2 {
        departures.settle(first);
        assert_eq!(departures.unsettled(), 1, "the second has yet to");
    }
    departures.settle(second);
    assert_eq!(departures.unsettled(), 0);
}
