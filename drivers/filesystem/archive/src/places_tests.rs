//! The places of a decoded stream: noted in order no nearer than the span
//! but where the coding begins afresh, found nearest before a read, thinned
//! to every other one with the span widening, and held within the share of
//! memory the pressure in force leaves them.

use core::mem::size_of;

use tairix_fsserve::WritebackBudget;
use tairix_reclaim::{GrowthAllowance, PressureBand, PressureGauge, ReportedPressure, Unpressured};

use super::{Keeps, Place, PlaceBudget, Places};

/// A place `decoded` bytes in, fresh where the coding begins afresh there,
/// holding `window` bytes beyond itself.
struct At {
    decoded: u64,
    fresh: bool,
    window: usize,
}

impl Place for At {
    fn decoded(&self) -> u64 {
        self.decoded
    }

    fn fresh(&self) -> bool {
        self.fresh
    }

    fn held(&self) -> usize {
        self.window
    }
}

const fn at(decoded: u64) -> At {
    At {
        decoded,
        fresh: false,
        window: 0,
    }
}

/// A place holding a window of `WINDOW` bytes.
const fn windowed(decoded: u64) -> At {
    At {
        decoded,
        fresh: false,
        window: WINDOW,
    }
}

const WINDOW: usize = 32 * 1024;

/// One stream's places, read last at `used`.
struct Stream {
    places: Places<At>,
    used: u64,
}

impl Keeps for Stream {
    type Place = At;

    fn places(&self) -> &Places<At> {
        &self.places
    }

    fn places_mut(&mut self) -> &mut Places<At> {
        &mut self.places
    }

    fn used(&self) -> u64 {
        self.used
    }
}

fn stream(span: u64, used: u64) -> Stream {
    Stream {
        places: Places::new(at(0), span).unwrap(),
        used,
    }
}

/// The budget a machine of `backing` bytes gives an archive's places under
/// `gauge`.
fn budget(backing: usize, gauge: &'static dyn PressureGauge) -> PlaceBudget {
    PlaceBudget::new(WritebackBudget { backing, gauge })
}

/// What `streams` hold.
fn held(streams: &[Stream]) -> usize {
    streams.iter().map(|stream| stream.places.bytes()).sum()
}

/// Every place kept, in order.
fn kept(places: &Places<At>) -> alloc::vec::Vec<u64> {
    places.iter().map(At::decoded).collect()
}

#[test]
fn a_place_is_noted_only_past_the_last_by_the_span_but_where_the_coding_begins_afresh() {
    let mut places = Places::new(at(0), 100).unwrap();
    assert!(!places.due(99));
    assert!(places.due(100));
    assert!(!places.admits(&at(0)));
    places.push(at(150)).unwrap();
    assert!(!places.admits(&at(200)), "nearer the last than the span");
    let fresh = At {
        decoded: 200,
        fresh: true,
        window: 0,
    };
    assert!(places.admits(&fresh), "a header is kept however near");
    let behind = At {
        decoded: 150,
        fresh: true,
        window: 0,
    };
    assert!(
        !places.admits(&behind),
        "nothing is kept at or behind the last"
    );
}

#[test]
fn with_no_span_every_place_past_the_last_is_due() {
    let places = Places::new(at(0), 0).unwrap();
    assert!(!places.due(0), "the start is noted already");
    assert!(places.due(1));
}

#[test]
fn a_read_resumes_from_the_place_nearest_before_it() {
    let mut places = Places::new(at(0), 10).unwrap();
    for decoded in [10, 25, 40] {
        places.push(at(decoded)).unwrap();
    }
    for (read, nearest) in [(0, 0), (9, 0), (10, 10), (24, 10), (25, 25), (1000, 40)] {
        assert_eq!(
            places.nearest(read).unwrap().decoded(),
            nearest,
            "at {read}"
        );
    }
}

#[test]
fn thinning_keeps_the_start_and_every_other_place_and_widens_the_span() {
    let mut places = Places::new(at(0), 1000).unwrap();
    for block in 1..=9 {
        places.push(at(block * 1000)).unwrap();
    }
    places.thin();
    assert_eq!(kept(&places), [0, 2000, 4000, 6000, 8000]);
    assert_eq!(places.span, 2000);
    assert!(!places.due(9999));
    assert!(places.due(10_000));
    // Thinned to its start, a stream still resumes from there, and notes
    // its places again as it did at first.
    while places.len() > 1 {
        places.thin();
    }
    assert_eq!(kept(&places), [0]);
    assert_eq!(places.nearest(u64::MAX).unwrap().decoded(), 0);
    assert_eq!(places.span, 1000);
    assert!(places.due(1000));
}

#[test]
fn thinning_widens_a_narrow_span_to_what_lies_between_the_places() {
    let mut places = Places::new(at(0), 0).unwrap();
    for block in 1..=8 {
        places.push(at(block * 1000)).unwrap();
    }
    places.thin();
    assert_eq!(kept(&places), [0, 2000, 4000, 6000, 8000]);
    assert_eq!(
        places.span, 1600,
        "the last place's distance over the count"
    );
}

#[test]
fn what_the_places_take_is_their_list_and_what_each_holds() {
    let mut places = Places::new(windowed(0), 1).unwrap();
    assert_eq!(places.bytes(), size_of::<At>() + WINDOW);
    for decoded in 1..=9 {
        let place = windowed(decoded);
        let before = places.bytes();
        let growth = places.growth(&place);
        places.push(place).unwrap();
        assert_eq!(places.bytes(), before + growth, "noting {decoded}");
    }
    assert_eq!(places.len(), 10);
    assert_eq!(
        places.bytes(),
        16 * size_of::<At>() + 10 * WINDOW,
        "the list doubles"
    );
    places.thin();
    assert_eq!(
        places.bytes(),
        5 * size_of::<At>() + 5 * WINDOW,
        "thinning gives back the room and the windows"
    );
}

#[test]
fn places_are_kept_within_a_share_of_the_machines_memory() {
    let small = budget(16 << 20, &Unpressured);
    let large = budget(1 << 30, &Unpressured);
    let mut kept = [0usize; 2];
    for (budget, kept) in [small, large].into_iter().zip(&mut kept) {
        let mut streams = [stream(1, 0), stream(1, 1)];
        for decoded in 1..=4096 {
            budget.note(
                &mut streams,
                usize::from(decoded % 2 == 0),
                windowed(decoded),
            );
            assert!(
                held(&streams) <= budget.ceiling(),
                "within the share at {decoded}"
            );
        }
        *kept = streams.iter().map(|stream| stream.places.len()).sum();
    }
    assert!(kept[0] > 2, "a small machine keeps some places: {kept:?}");
    assert!(
        kept[1] > kept[0] * 8,
        "a larger one keeps far more: {kept:?}"
    );
}

#[test]
fn room_is_made_from_the_stream_holding_the_most_then_the_one_read_longest_ago() {
    // Room for 32 windows.
    let budget = budget(16 << 20, &Unpressured);
    let fill = |stream: &mut Stream, count: u64| {
        for decoded in 1..=count {
            stream.places.push(windowed(decoded)).unwrap();
        }
    };
    let mut streams = [stream(1, 5), stream(1, 9), stream(1, 7)];
    fill(&mut streams[0], 3);
    fill(&mut streams[1], 28);
    fill(&mut streams[2], 3);
    assert!(held(&streams) > budget.ceiling());
    budget.note(&mut streams, 0, windowed(10));
    assert_eq!(
        streams.each_ref().map(|stream| stream.places.len()),
        [5, 15, 4],
        "the fullest gives way though it was read latest, and the place is noted"
    );
    let mut even = [stream(1, 3), stream(1, 2)];
    fill(&mut even[0], 17);
    fill(&mut even[1], 17);
    budget.note(&mut even, 0, windowed(100));
    assert_eq!(
        even.each_ref().map(|stream| stream.places.len()),
        [19, 9],
        "of two holding as much, the one read longest ago gives way"
    );
}

#[test]
fn pressure_that_takes_derived_state_lets_every_place_but_the_start_go() {
    static GAUGE: ReportedPressure = ReportedPressure::unknown();
    GAUGE.report(PressureBand::Normal);
    let budget = budget(1 << 30, &GAUGE);
    let mut streams = [stream(1, 0), stream(0, 1)];
    for decoded in 1..=64 {
        budget.note(&mut streams, 0, windowed(decoded));
        budget.note(&mut streams, 1, at(decoded));
    }
    assert_eq!(budget.relieve(&mut streams), budget.ceiling());
    assert_eq!(streams[0].places.len(), 65, "nothing given back unpressed");
    GAUGE.report(PressureBand::Mild);
    budget.relieve(&mut streams);
    assert_eq!(
        streams[0].places.len(),
        65,
        "mild pressure keeps derived state"
    );
    GAUGE.report(PressureBand::Moderate);
    assert!(!budget.keeps_any());
    assert_eq!(budget.relieve(&mut streams), 0);
    for stream in &streams {
        assert_eq!(stream.places.len(), 1, "only the start is kept");
        assert_eq!(stream.places.bytes(), size_of::<At>(), "and its room alone");
    }
    budget.note(&mut streams, 0, windowed(1000));
    assert_eq!(streams[0].places.len(), 1, "nothing more is noted");
    GAUGE.report(PressureBand::Normal);
    budget.note(&mut streams, 0, windowed(1000));
    assert_eq!(streams[0].places.len(), 2, "until the pressure passes");
}

/// A gauge reading normal pressure with no room left above the reserve
/// floor.
struct AtFloor;

impl PressureGauge for AtFloor {
    fn sample(&self) -> PressureBand {
        PressureBand::Normal
    }

    fn growth_allowance(&self) -> GrowthAllowance {
        GrowthAllowance::new(PressureBand::Normal, 0)
    }
}

#[test]
fn a_place_the_reserve_floor_refuses_is_not_noted() {
    let mut streams = [stream(1, 0)];
    budget(1 << 30, &AtFloor).note(&mut streams, 0, windowed(1));
    assert_eq!(streams[0].places.len(), 1, "the floor refuses it");
    budget(1 << 30, &Unpressured).note(&mut streams, 0, windowed(1));
    assert_eq!(streams[0].places.len(), 2, "room above the floor admits it");
}
