//! What the demo records in the system log: what draws it, what a held moment's picture waits
//! for, and how long frames took.

use tairix_abi::time::NANOS_PER_MICRO;
use tairix_abi::LOG_FIELD_TEXT_MAX;
use tairix_gpu::timing::Spread;
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};

use crate::gpu::Part;
use crate::timing::{Stretch, Timing};

/// A GPU draws the demo: its hardware node.
pub const DRAWN: EventId = EventId(46_001);
/// It is not drawn, or is no more, and why: for want of a GPU, a scene or a window.
pub const NOT_DRAWN: EventId = EventId(46_002);
/// The moment it was asked to hold is on screen, in a window of the extent named.
pub const HELD_SHOWN: EventId = EventId(46_003);
/// How long frames of a stretch of the journey took: the GPU's hardware node, their size,
/// what they show, how often they came; in microseconds the middle and the longest of them for
/// that GPU, and of what each took the cores to work out and to hand over; and the triangles
/// of the last.
pub const TIMED: EventId = EventId(46_004);

/// How long one part of a frame took a GPU: its hardware node, what the frame shows, the
/// part, and its microseconds.
pub const PART_TIMED: EventId = EventId(46_005);

/// How long so many cores took to work out a frame of a stretch of the journey alone: how
/// many, what it shows, and the microseconds of the middle one and the longest.
pub const WORKED: EventId = EventId(46_006);

/// The message [`HELD_SHOWN`] is recorded with: what a test of the picture waits for.
pub const HELD_SHOWN_MESSAGE: &str = "daymark: the moment held is on screen";

const fn number(key: &'static str, value: u64) -> Field<'static> {
    Field {
        key,
        value: FieldValue::UnsignedInt(value),
    }
}

const fn text<'a>(key: &'static str, value: &'a str) -> Field<'a> {
    Field {
        key,
        value: FieldValue::Str(value),
    }
}

/// Record that the GPU of hardware node `node` draws the demo.
pub fn drawn<S: Sink + ?Sized>(sink: &S, node: u32) {
    log(
        sink,
        &Event {
            level: Level::Info,
            id: DRAWN,
            message: "daymark: a GPU draws the demo",
            fields: &[number("node", node.into())],
        },
    );
}

/// Record that it is not drawn, for `reason`, as much of it as a record's field holds.
pub fn not_drawn<S: Sink + ?Sized>(sink: &S, reason: &str) {
    let held = reason.floor_char_boundary(LOG_FIELD_TEXT_MAX);
    log(
        sink,
        &Event {
            level: Level::Warn,
            id: NOT_DRAWN,
            message: "daymark: the demo is not drawn",
            fields: &[text("reason", &reason[..held])],
        },
    );
}

/// Record that the moment held is on screen in a window `width` by `height` pixels.
pub fn held_shown<S: Sink + ?Sized>(sink: &S, (width, height): (u32, u32)) {
    log(
        sink,
        &Event {
            level: Level::Info,
            id: HELD_SHOWN,
            message: HELD_SHOWN_MESSAGE,
            fields: &[
                number("width", width.into()),
                number("height", height.into()),
            ],
        },
    );
}

/// Record what the GPU of hardware node `node` took: `timing`.
pub fn timed<S: Sink + ?Sized>(sink: &S, node: u32, timing: &Timing) {
    let (width, height) = timing.size;
    let micros = |ns: u64| ns / NANOS_PER_MICRO;
    let Spread { middle, longest } = timing.device;
    log(
        sink,
        &Event {
            level: Level::Info,
            id: TIMED,
            message: "daymark: frames were timed",
            fields: &[
                number("node", node.into()),
                number("width", width.into()),
                number("height", height.into()),
                text("look", timing.stretch.name),
                number("tenths_fps", timing.rate().0),
                number("gpu_us", micros(middle)),
                number("gpu_most_us", micros(longest)),
                number("work_us", micros(timing.worked.middle)),
                number("work_most_us", micros(timing.worked.longest)),
                number("hand_us", micros(timing.handed.middle)),
                number("hand_most_us", micros(timing.handed.longest)),
                number("triangles", timing.triangles),
            ],
        },
    );
}

/// Record that `cores` cores took `took` to work out a frame of `stretch`.
pub fn worked<S: Sink + ?Sized>(sink: &S, cores: usize, stretch: Stretch, took: Spread) {
    log(
        sink,
        &Event {
            level: Level::Info,
            id: WORKED,
            message: "daymark: working a frame out was timed",
            fields: &[
                number("cores", u64::try_from(cores).unwrap_or(u64::MAX)),
                text("look", stretch.name),
                number("work_us", took.middle / NANOS_PER_MICRO),
                number("work_most_us", took.longest / NANOS_PER_MICRO),
            ],
        },
    );
}

/// Record that `part` of a frame of `stretch` took the GPU of hardware node `node` `ns`
/// nanoseconds.
pub fn part_timed<S: Sink + ?Sized>(
    sink: &S,
    node: u32,
    stretch: Stretch,
    (part, ns): (Part, u64),
) {
    log(
        sink,
        &Event {
            level: Level::Info,
            id: PART_TIMED,
            message: "daymark: a part of a frame was timed",
            fields: &[
                number("node", node.into()),
                text("look", stretch.name),
                text("part", part.name()),
                number("gpu_us", ns / NANOS_PER_MICRO),
            ],
        },
    );
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
