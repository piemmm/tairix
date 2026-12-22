use super::*;
use crate::test_support::SeqRandom;

const HOST: [u8; 4] = [10, 0, 0, 2];
const UDP: u8 = 17;

fn at_ms(ms: u64) -> Duration64 {
    Duration64::from_nanos(ms * NANOS_PER_MILLI)
}

/// A destination whose flow from [`HOST`] shares no counter with `other`'s.
fn apart_from(ident: &Identification, other: [u8; 4]) -> [u8; 4] {
    (1..=u8::MAX)
        .map(|last| [192, 0, 2, last])
        .find(|dest| ident.index(&HOST, dest, UDP) != ident.index(&HOST, &other, UDP))
        .expect("2048 counters leave room")
}

#[test]
fn a_flow_counts_on_from_one_datagram_to_the_next() {
    let mut random = SeqRandom::new();
    let mut ident = Identification::new(&mut random);
    let dest = [192, 0, 2, 1];
    let first = ident.reserve(&HOST, &dest, UDP, 1, at_ms(5), &mut random);
    let second = ident.reserve(&HOST, &dest, UDP, 1, at_ms(5), &mut random);
    assert_eq!(second, first.wrapping_add(1));
}

#[test]
fn a_segmented_datagram_takes_a_value_per_segment() {
    let mut random = SeqRandom::new();
    let mut ident = Identification::new(&mut random);
    let dest = [192, 0, 2, 1];
    let first = ident.reserve(&HOST, &dest, 6, 3, at_ms(1), &mut random);
    let next = ident.reserve(&HOST, &dest, 6, 1, at_ms(1), &mut random);
    assert_eq!(next, first.wrapping_add(3), "the device numbers the three");
}

#[test]
fn a_destination_cannot_count_traffic_to_another() {
    let mut random = SeqRandom::new();
    let mut ident = Identification::new(&mut random);
    let watched = [192, 0, 2, 1];
    let other = apart_from(&ident, watched);
    let before = ident.reserve(&HOST, &watched, UDP, 1, at_ms(9), &mut random);
    for _ in 0..100 {
        ident.reserve(&HOST, &other, UDP, 1, at_ms(9), &mut random);
    }
    let after = ident.reserve(&HOST, &watched, UDP, 1, at_ms(9), &mut random);
    assert_eq!(after, before.wrapping_add(1));
}

#[test]
fn an_idle_counter_moves_by_less_than_its_idle_time() {
    let mut random = SeqRandom::new();
    let mut ident = Identification::new(&mut random);
    let dest = [192, 0, 2, 1];
    let mut at = 1_000;
    let mut last = ident.reserve(&HOST, &dest, UDP, 1, at_ms(at), &mut random);
    let mut moved = false;
    for idle in [7_u32, 500, 60_000] {
        at += u64::from(idle);
        let value = ident.reserve(&HOST, &dest, UDP, 1, at_ms(at), &mut random);
        let jump = value.wrapping_sub(last.wrapping_add(1));
        assert!(jump < idle, "{jump} after {idle} ms");
        moved |= jump != 0;
        last = value;
    }
    assert!(moved, "idle time is not counted exactly");
}

#[test]
fn the_same_flow_starts_elsewhere_on_another_host() {
    let dest = [192, 0, 2, 1];
    let mut one = SeqRandom::seeded(1);
    let mut two = SeqRandom::seeded(2);
    let a = Identification::new(&mut one).reserve(&HOST, &dest, UDP, 1, at_ms(1), &mut one);
    let b = Identification::new(&mut two).reserve(&HOST, &dest, UDP, 1, at_ms(1), &mut two);
    assert_ne!(a, b);
}

#[test]
fn a_redraw_leaves_nothing_to_relate_across_it() {
    let mut random = SeqRandom::new();
    let mut ident = Identification::new(&mut random);
    let dest = [192, 0, 2, 1];
    let before = ident.reserve(&HOST, &dest, UDP, 1, at_ms(3), &mut random);
    let key = ident.key;
    ident.redraw(&mut random);
    assert_ne!(ident.key.words(), key.words(), "a new key");
    let after = ident.reserve(&HOST, &dest, UDP, 1, at_ms(3), &mut random);
    assert_ne!(after, before.wrapping_add(1), "a new start");
}

#[test]
fn a_value_drawn_below_a_bound_stays_below_it() {
    let mut random = SeqRandom::new();
    for bound in [1, 2, 3, 1_000, u32::MAX] {
        for _ in 0..64 {
            assert!(below(bound, &mut random) < bound);
        }
    }
}

#[test]
fn the_millisecond_clock_wraps_rather_than_saturating() {
    let wrap = u64::from(u32::MAX) + 1;
    assert_eq!(millis(at_ms(wrap + 5)), 5);
    assert_eq!(millis(at_ms(5)).wrapping_sub(millis(at_ms(wrap - 3))), 8);
}
