//! What the game records in the system log: what draws it, so the log of a machine it was
//! slow on says whether its GPU did, and that its reference scene is there to be compared.

use tairix_abi::time::NANOS_PER_MICRO;
use tairix_abi::LOG_FIELD_TEXT_MAX;
use tairix_gpu::timing::Spread;
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};

use crate::timing::Timing;

/// A GPU draws the game: its hardware node.
pub const DRAWN_BY_A_GPU: EventId = EventId(45_001);
/// A GPU is served and does not draw the game, or draws it no more, and why.
pub const NOT_DRAWN_BY_A_GPU: EventId = EventId(45_002);
/// The reference scene a GPU draws is on screen whole, in a window of the extent named.
pub const REFERENCE_SHOWN: EventId = EventId(45_003);

/// What an engine took over frames of the reference scene: the GPU's hardware node where
/// one drew them, their size, what they show, and the middle and the longest frame of the
/// CPU and of that GPU, in microseconds.
pub const TIMED: EventId = EventId(45_004);

/// The most fields a [`TIMED`] record has.
const TIMED_FIELDS: usize = 8;

/// The message [`REFERENCE_SHOWN`] is recorded with: what a test of the picture waits for,
/// since frames short of ground still being made are shown before it.
pub const REFERENCE_SHOWN_MESSAGE: &str = "wintersun: the reference scene is on screen";

/// Record that the GPU of hardware node `node` draws the game.
pub fn drawn_by_a_gpu<S: Sink + ?Sized>(sink: &S, node: u32) {
    log(
        sink,
        &Event {
            level: Level::Info,
            id: DRAWN_BY_A_GPU,
            message: "wintersun: a GPU draws the game",
            fields: &[Field {
                key: "node",
                value: FieldValue::UnsignedInt(node.into()),
            }],
        },
    );
}

/// Record that no GPU draws the game though one is served, for `reason`, as much of it as a
/// record's field holds.
pub fn not_drawn_by_a_gpu<S: Sink + ?Sized>(sink: &S, reason: &str) {
    let held = reason.floor_char_boundary(LOG_FIELD_TEXT_MAX);
    log(
        sink,
        &Event {
            level: Level::Warn,
            id: NOT_DRAWN_BY_A_GPU,
            message: "wintersun: no GPU draws the game",
            fields: &[Field {
                key: "reason",
                value: FieldValue::Str(&reason[..held]),
            }],
        },
    );
}

/// Record that the reference scene is on screen whole in a window `width`×`height` pixels.
pub fn reference_shown<S: Sink + ?Sized>(sink: &S, (width, height): (u32, u32)) {
    let extent = |key, value: u32| Field {
        key,
        value: FieldValue::UnsignedInt(value.into()),
    };
    log(
        sink,
        &Event {
            level: Level::Info,
            id: REFERENCE_SHOWN,
            message: REFERENCE_SHOWN_MESSAGE,
            fields: &[extent("width", width), extent("height", height)],
        },
    );
}

/// Record what the engine of the GPU of hardware node `node`, or the software engine,
/// took: `timing`.
pub fn timed<S: Sink + ?Sized>(sink: &S, node: Option<u32>, timing: &Timing) {
    let (width, height) = timing.size;
    let number = |key, value| Field {
        key,
        value: FieldValue::UnsignedInt(value),
    };
    let took = |keys: [&'static str; 2], Spread { middle, longest }| {
        let [first, last] = keys;
        [
            number(first, middle / NANOS_PER_MICRO),
            number(last, longest / NANOS_PER_MICRO),
        ]
    };
    let stated = node
        .map(|node| number("node", node.into()))
        .into_iter()
        .chain([
            number("width", width.into()),
            number("height", height.into()),
            Field {
                key: "look",
                value: FieldValue::Str(timing.look.name()),
            },
        ])
        .chain(took(["cpu_us", "cpu_most_us"], timing.cpu))
        .chain(
            timing
                .device
                .into_iter()
                .flat_map(|device| took(["gpu_us", "gpu_most_us"], device)),
        );
    let mut fields = [Field::UNSET; TIMED_FIELDS];
    let mut held = 0;
    for (place, field) in fields.iter_mut().zip(stated) {
        *place = field;
        held += 1;
    }
    log(
        sink,
        &Event {
            level: Level::Info,
            id: TIMED,
            message: "wintersun: an engine was timed",
            fields: &fields[..held],
        },
    );
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
