//! Each record says what it is of in fields a reader can pick out.

use alloc::string::{String, ToString};

use tairix_log::testing::only;

use super::*;
use crate::timing::STRETCHES;

#[test]
fn what_draws_it_and_what_is_shown_are_named() {
    let drawn = only(|sink| drawn(sink, 71));
    assert_eq!(drawn, (DRAWN, Level::Info, "node=71".to_string()));
    let (id, level, fields) = only(|sink| held_shown(sink, (1280, 720)));
    assert_eq!((id, level), (HELD_SHOWN, Level::Info));
    assert_eq!(fields, "width=1280 height=720");
}

/// A reason longer than a field holds is cut where a character ends, never refused.
#[test]
fn a_reason_is_kept_as_far_as_a_field_holds() {
    let long: String = core::iter::once('x')
        .chain(core::iter::repeat_n('\u{e9}', LOG_FIELD_TEXT_MAX))
        .collect();
    let (id, level, fields) = only(|sink| not_drawn(sink, &long));
    assert_eq!((id, level), (NOT_DRAWN, Level::Warn));
    let reason = fields.strip_prefix("reason=").expect("the reason");
    assert!(long.starts_with(reason));
    assert!((LOG_FIELD_TEXT_MAX - 1..=LOG_FIELD_TEXT_MAX).contains(&reason.len()));
}

#[test]
fn a_part_s_time_names_the_part_and_what_it_is_of() {
    let part = (Part::Sea, 31_999_999);
    let (id, level, fields) = only(|sink| part_timed(sink, 71, STRETCHES[0], part));
    assert_eq!((id, level), (PART_TIMED, Level::Info));
    assert_eq!(fields, "node=71 look=the cove by day part=sea gpu_us=31999");
}

#[test]
fn what_the_cores_took_names_how_many_there_were() {
    let took = Spread {
        middle: 2_345_678,
        longest: 9_000_000,
    };
    let (id, level, fields) = only(|sink| worked(sink, 4, STRETCHES[0], took));
    assert_eq!((id, level), (WORKED, Level::Info));
    let wanted = "cores=4 look=the cove by day work_us=2345 work_most_us=9000";
    assert_eq!(fields, wanted);
}

#[test]
fn a_timing_names_each_of_its_times() {
    let timing = Timing {
        size: (1920, 1080),
        stretch: STRETCHES[1],
        drawn: (90, 2_000_000_000),
        worked: Spread {
            middle: 9_000_000,
            longest: 10_000_000,
        },
        handed: Spread {
            middle: 4_250_000,
            longest: 5_000_000,
        },
        device: Spread {
            middle: 21_500_000,
            longest: 30_250_000,
        },
        triangles: 1,
    };
    let (id, level, fields) = only(|sink| timed(sink, 71, &timing));
    assert_eq!((id, level), (TIMED, Level::Info));
    assert_eq!(
        fields,
        "node=71 width=1920 height=1080 look=past the rocks tenths_fps=450 \
         gpu_us=21500 gpu_most_us=30250 work_us=9000 work_most_us=10000 hand_us=4250 \
         hand_most_us=5000 triangles=1"
    );
}
