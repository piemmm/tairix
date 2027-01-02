//! Each record says what it is of in fields a reader can pick out.

use alloc::string::{String, ToString};

use tairix_log::testing::only;

use super::*;
use crate::timing::Look;

#[test]
fn what_draws_the_game_is_named() {
    assert_eq!(
        only(|sink| drawn_by_a_gpu(sink, 71)),
        (DRAWN_BY_A_GPU, Level::Info, "node=71".to_string())
    );
    assert_eq!(
        only(|sink| reference_shown(sink, (1024, 768))),
        (
            REFERENCE_SHOWN,
            Level::Info,
            "width=1024 height=768".to_string()
        )
    );
}

/// A reason longer than a field holds is cut where a character ends, never refused.
#[test]
fn a_reason_is_kept_as_far_as_a_field_holds() {
    let (id, level, fields) = only(|sink| not_drawn_by_a_gpu(sink, "its GPU was lost"));
    assert_eq!((id, level), (NOT_DRAWN_BY_A_GPU, Level::Warn));
    assert_eq!(fields, "reason=its GPU was lost");

    let long: String = core::iter::once('x')
        .chain(core::iter::repeat_n('é', LOG_FIELD_TEXT_MAX))
        .collect();
    let (.., fields) = only(|sink| not_drawn_by_a_gpu(sink, &long));
    let reason = fields.strip_prefix("reason=").expect("the reason");
    assert!(long.starts_with(reason));
    assert!((LOG_FIELD_TEXT_MAX - 1..=LOG_FIELD_TEXT_MAX).contains(&reason.len()));
}

#[test]
fn a_timing_names_its_engine_and_each_of_its_times() {
    let spread = |middle, longest| Spread {
        middle: middle * NANOS_PER_MICRO,
        longest: longest * NANOS_PER_MICRO,
    };
    let mut timing = Timing {
        size: (1280, 720),
        look: Look::Along,
        cpu: spread(1_900, 3_400),
        device: Some(spread(9_120, 11_000)),
    };
    let (id, level, fields) = only(|sink| timed(sink, Some(71), &timing));
    assert_eq!((id, level), (TIMED, Level::Info));
    assert_eq!(
        fields,
        "node=71 width=1280 height=720 look=along the ground cpu_us=1900 cpu_most_us=3400 \
         gpu_us=9120 gpu_most_us=11000"
    );
    timing.device = None;
    assert_eq!(
        only(|sink| timed(sink, None, &timing)).2,
        "width=1280 height=720 look=along the ground cpu_us=1900 cpu_most_us=3400"
    );
}
