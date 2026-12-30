//! What `gpucheck` records in the system log beside what it prints, so what a
//! board's serial line carries says all the check found: a record for each GPU
//! that agrees, each thing one differs in, the frames shown, each thing one is
//! timed at, and why a check stopped short, its text whole.

use tairix_abi::LOG_FIELD_TEXT_MAX;
use tairix_log::{log, Event, EventId, Field, FieldValue, Level, Sink};

/// A served GPU agreed with the software device: its node, and as it is
/// printed, with what it was not held to.
pub const AGREED: EventId = EventId(44_001);
/// [`AGREED`]'s message.
pub const AGREED_MESSAGE: &str = "gpucheck: a GPU agrees with the software device";
/// A served GPU differed from the software device, or could not be asked: its
/// node, where the recorder names it, and one thing it differed in.
pub const DIFFERED: EventId = EventId(44_002);
/// [`DIFFERED`]'s message.
pub const DIFFERED_MESSAGE: &str = "gpucheck: a GPU differs from the software device";
/// The screen showed every frame presented, how many and what drew them.
pub const SHOWN: EventId = EventId(44_003);
/// [`SHOWN`]'s message.
pub const SHOWN_MESSAGE: &str = "gpucheck: the screen showed every frame presented";
/// The screen showed fewer frames than were presented, how many of each.
pub const UNSEEN: EventId = EventId(44_004);
/// [`UNSEEN`]'s message.
pub const UNSEEN_MESSAGE: &str = "gpucheck: the screen did not show every frame presented";
/// The check stopped short of an answer, and why.
pub const STOPPED: EventId = EventId(44_005);
/// [`STOPPED`]'s message.
pub const STOPPED_MESSAGE: &str = "gpucheck: the check stopped short";
/// A served GPU was timed: its node, and one thing it takes so long over, or those
/// it states it cannot run.
pub const TIMED: EventId = EventId(44_006);
/// [`TIMED`]'s message.
pub const TIMED_MESSAGE: &str = "gpucheck: a GPU was timed";

/// The keys a record's text goes under, a part to each where one field holds
/// less than the whole.
const TEXT_KEYS: [&str; 8] = [
    "said", "said_2", "said_3", "said_4", "said_5", "said_6", "said_7", "said_8",
];

/// Record that the GPU of hardware node `node` agreed, as `said` says.
pub fn agreed<S: Sink + ?Sized>(sink: &S, node: u32, said: &str) {
    record(
        sink,
        (Level::Info, AGREED, AGREED_MESSAGE),
        &[of_node(node)],
        said,
    );
}

/// The field naming the GPU of hardware node `node`.
const fn of_node(node: u32) -> (&'static str, FieldValue<'static>) {
    ("node", FieldValue::UnsignedInt(node as u64))
}

/// Record what the GPU of hardware node `node`, or the recorder's own where it
/// names none, differed in, as `said` says.
pub fn differed<S: Sink + ?Sized>(sink: &S, node: Option<u32>, said: &str) {
    let what = (Level::Error, DIFFERED, DIFFERED_MESSAGE);
    record(sink, what, node.map(of_node).as_slice(), said);
}

/// Record what became of the frames presented, as `said` says: whether the
/// screen showed `every` one, whether the device wrote every one `in_place`,
/// in the window's own memory or the display's, rather than any being copied
/// there, and how many were the display's own frames `lent` to the window, which it
/// showed where they lie.
pub fn presented<S: Sink + ?Sized>(
    sink: &S,
    (every, in_place, lent): (bool, bool, u64),
    said: &str,
) {
    let what = if every {
        (Level::Info, SHOWN, SHOWN_MESSAGE)
    } else {
        (Level::Error, UNSEEN, UNSEEN_MESSAGE)
    };
    let written = [
        ("in_place", FieldValue::Bool(in_place)),
        ("lent", FieldValue::UnsignedInt(lent)),
    ];
    record(sink, what, &written, said);
}

/// Record what the GPU of hardware node `node` was timed at, as `said` says.
pub fn timed<S: Sink + ?Sized>(sink: &S, node: u32, said: &str) {
    record(
        sink,
        (Level::Info, TIMED, TIMED_MESSAGE),
        &[of_node(node)],
        said,
    );
}

/// Record that the check stopped short, as `said` says.
pub fn stopped<S: Sink + ?Sized>(sink: &S, said: &str) {
    record(sink, (Level::Error, STOPPED, STOPPED_MESSAGE), &[], said);
}

/// The most fields a record carries before its text.
const FIRST_MAX: usize = 2;

/// Record `text` whole, after the fields `first`, [`FIRST_MAX`] of them at most: in
/// as many fields as it takes, and as many records where one holds no more.
fn record<S: Sink + ?Sized>(
    sink: &S,
    (level, id, message): (Level, EventId, &str),
    first: &[(&'static str, FieldValue<'_>)],
    text: &str,
) {
    let mut rest = text;
    loop {
        let mut fields = [Field::UNSET; FIRST_MAX + TEXT_KEYS.len()];
        let mut taken = 0;
        let mut push = |key, value| {
            fields[taken] = Field { key, value };
            taken += 1;
        };
        for &(key, value) in first.iter().take(FIRST_MAX) {
            push(key, value);
        }
        for key in TEXT_KEYS {
            let (part, after) = cut(rest);
            push(key, FieldValue::Str(part));
            rest = after;
            if rest.is_empty() {
                break;
            }
        }
        let fields = &fields[..taken];
        log(
            sink,
            &Event {
                level,
                id,
                message,
                fields,
            },
        );
        if rest.is_empty() {
            return;
        }
    }
}

/// What one field holds of `text`, cut after a space where there is one, and
/// what is left of it.
fn cut(text: &str) -> (&str, &str) {
    if text.len() <= LOG_FIELD_TEXT_MAX {
        return (text, "");
    }
    let most = text.floor_char_boundary(LOG_FIELD_TEXT_MAX);
    let at = text[..most].rfind(' ').map_or(most, |space| space + 1);
    text.split_at(at)
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
