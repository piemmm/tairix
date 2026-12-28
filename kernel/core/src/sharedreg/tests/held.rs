//! What each process has regions at, found by where and by region.

use core::cell::Cell;
use core::cmp::Ordering;

use super::*;

const MINE: ProcessId = ProcessId(7);

/// How many a process may hold here; fewer where each step is interpreted.
const MANY: u64 = if cfg!(miri) { 300 } else { 50_000 };

std::thread_local! {
    static COMPARED: Cell<usize> = const { Cell::new(0) };
}

/// A place counting its comparisons: what finding one costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Counted(u64);

impl Ord for Counted {
    fn cmp(&self, other: &Self) -> Ordering {
        COMPARED.with(|compared| compared.set(compared.get() + 1));
        self.0.cmp(&other.0)
    }
}

impl PartialOrd for Counted {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Place for Counted {
    const FIRST: Self = Self(0);
}

/// One lock guards what every process holds, and a client decides how many a
/// driver does: so nothing asked of them walks past the rest. Regression: a
/// mapping was found by a walk over every mapping of every process.
#[test]
fn a_mapping_costs_the_same_to_find_however_many_a_process_holds() {
    let mut held = Held::<Counted, ()>::new();
    for place in 0..MANY {
        held.file(MINE, 1, Counted(place), ()).expect("room");
    }
    let mut most = 0;
    let mut cost = |op: &mut dyn FnMut()| {
        COMPARED.with(|compared| compared.set(0));
        op();
        most = most.max(COMPARED.with(Cell::get));
    };
    for place in (0..MANY).step_by(97).map(Counted) {
        cost(&mut || assert_eq!(held.region_at(MINE, place), Some(1)));
        cost(&mut || {
            let next = held.next_of(MINE, 1, Some(place));
            assert_eq!(next, Some(Counted(place.0 + 1)).filter(|at| at.0 < MANY));
        });
        cost(&mut || assert_eq!(held.take(MINE, place), Some((1, ()))));
        cost(&mut || held.file(MINE, 1, place, ()).expect("room"));
    }
    cost(&mut || assert_eq!(held.first(MINE), Some(Counted(0))));
    assert!(most <= 100, "{most} comparisons among {MANY}");
}

/// A mapping is filed by its place and by its region, or by neither: one of the
/// two left behind would be found, and nothing be there.
#[test]
fn a_mapping_is_filed_both_ways_or_neither() {
    let mut held = Held::<u64, u8>::new();
    let filed = |held: &Held<u64, u8>| (held.at.len(), held.of.len());
    for place in 0..MANY.min(3_000) {
        let whole = usize::try_from(place).expect("few");
        let answer = crate::test_alloc::past_each_refusal(&Err(Errno::OutOfMemory), || {
            assert_eq!(filed(&held), (whole, whole));
            assert_eq!(held.region_at(MINE, place), None);
            held.file(MINE, place % 5, place, 9)
        });
        assert_eq!(answer, Ok(()));
        assert_eq!(held.region_at(MINE, place), Some(place % 5));
    }
    assert_eq!(held.next_of(MINE, 3, None), Some(3));
    assert_eq!(held.next_of(MINE, 3, Some(3)), Some(8));
    while let Some(place) = held.first(MINE) {
        let region = place % 5;
        assert_eq!(held.take(MINE, place), Some((region, 9)));
        let more = held.at.len() >= 5;
        assert_eq!(held.next_of(MINE, region, None).is_some(), more);
    }
    assert_eq!(filed(&held), (0, 0));
}

/// What one process holds is no other's, though both may hold one region at one
/// place.
#[test]
fn a_process_s_mappings_are_its_own() {
    let mut held = Held::<u64, ()>::new();
    let theirs = ProcessId(MINE.0 + 1);
    for process in [MINE, theirs] {
        held.file(process, 4, 0x1000, ()).expect("room");
    }
    assert_eq!(held.take(MINE, 0x1000), Some((4, ())));
    assert_eq!(held.region_at(MINE, 0x1000), None);
    assert_eq!(held.next_of(MINE, 4, None), None);
    assert_eq!(held.first(MINE), None);
    assert_eq!(held.next_of(theirs, 4, None), Some(0x1000));
    assert_eq!(held.first(theirs), Some(0x1000));
}
