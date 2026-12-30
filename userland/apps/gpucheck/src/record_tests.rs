//! What is recorded, read back from a sink holding it to the system log's own
//! bounds.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt::Write as _;

use tairix_abi::{decode_log_record, encode_log_record, FieldValue, LOG_RECORD_MAX};
use tairix_log::{Event, EventId, Level, Sink};

use super::*;

/// A record as the system log takes it: its level, identifier, message and
/// fields, each value as the log shows it.
type Taken = (u8, u32, String, Vec<(String, String)>);

/// Every record taken, each of one the log's encoding holds whole.
#[derive(Default)]
struct Taking(RefCell<Vec<Taken>>);

impl Sink for Taking {
    fn write_event(&self, event: &Event<'_>) {
        let fields: Vec<(&str, FieldValue<'_>)> = event
            .fields
            .iter()
            .map(|field| (field.key, field.value))
            .collect();
        let mut bytes = [0; LOG_RECORD_MAX];
        let level = event.level.as_u8();
        let len = encode_log_record(&mut bytes, level, event.id.0, event.message, &fields)
            .expect("within the log's bounds");
        let taken = decode_log_record(&bytes[..len]).expect("a record");
        self.0.borrow_mut().push((
            taken.level(),
            taken.event_id(),
            taken.message().into(),
            taken
                .fields()
                .map(|(key, value)| (key.into(), alloc::format!("{value}")))
                .collect(),
        ));
    }
}

/// The records `made` makes.
fn records(made: impl FnOnce(&Taking)) -> Vec<Taken> {
    let taking = Taking::default();
    made(&taking);
    taking.0.into_inner()
}

/// One record of `level`, `id` and `message`, its fields `fields`.
fn one(level: Level, id: EventId, message: &str, fields: &[(&str, &str)]) -> Vec<Taken> {
    let fields = fields
        .iter()
        .map(|&(key, value)| (key.into(), value.into()))
        .collect();
    alloc::vec![(level.as_u8(), id.0, message.into(), fields)]
}

#[test]
fn each_thing_found_is_a_record_of_its_own_kind() {
    let differs = "the wide eleven-bit picture differs at 3 of its texels";
    assert_eq!(
        records(|sink| differed(sink, Some(71), differs)),
        one(
            Level::Error,
            DIFFERED,
            DIFFERED_MESSAGE,
            &[("node", "71"), ("said", differs)]
        )
    );
    // Of a recorder's own GPU, whose node it does not name.
    assert_eq!(
        records(|sink| differed(sink, None, differs)),
        one(
            Level::Error,
            DIFFERED,
            DIFFERED_MESSAGE,
            &[("said", differs)]
        )
    );
    let took = "memory copied, 8 MiB: 2.345 ms, 3.5 GB/s";
    assert_eq!(
        records(|sink| timed(sink, 71, took)),
        one(
            Level::Info,
            TIMED,
            TIMED_MESSAGE,
            &[("node", "71"), ("said", took)]
        )
    );
    let agrees = "agrees with the software device";
    assert_eq!(
        records(|sink| agreed(sink, 71, agrees)),
        one(
            Level::Info,
            AGREED,
            AGREED_MESSAGE,
            &[("node", "71"), ("said", agrees)]
        )
    );
    let every = "9 frames presented on gpu 71, every one shown";
    assert_eq!(
        records(|sink| presented(sink, (true, true, 8), every)),
        one(
            Level::Info,
            SHOWN,
            SHOWN_MESSAGE,
            &[("in_place", "true"), ("lent", "8"), ("said", every)]
        )
    );
    let fewer = "9 frames presented on gpu 71, 8 shown";
    assert_eq!(
        records(|sink| presented(sink, (false, false, 0), fewer)),
        one(
            Level::Error,
            UNSEEN,
            UNSEEN_MESSAGE,
            &[("in_place", "false"), ("lent", "0"), ("said", fewer)]
        )
    );
    let why = "no GPU is served";
    assert_eq!(
        records(|sink| stopped(sink, why)),
        one(Level::Error, STOPPED, STOPPED_MESSAGE, &[("said", why)])
    );
}

/// The text the records of one thing found hold between them, part after part,
/// each under the key its place in its record gives it.
fn whole(taken: &[Taken]) -> String {
    let mut text = String::new();
    for (_, _, _, fields) in taken {
        assert_eq!(fields[0], ("node".into(), "7".into()));
        for ((key, part), expected) in fields[1..].iter().zip(TEXT_KEYS) {
            assert_eq!(key, expected);
            text.push_str(part);
        }
    }
    text
}

#[test]
fn a_text_past_what_a_field_holds_is_recorded_whole() {
    let words = |bytes: usize| {
        let mut text = String::new();
        for at in 0.. {
            let _ = write!(text, "texel {at}, ");
            if text.len() >= bytes {
                break;
            }
        }
        text.truncate(bytes);
        text
    };
    // Around what a field holds, what a record does, and past two records.
    for bytes in [0, 1, 252, 253, 254, 506, 507, 1_990, 2_024, 2_025, 6_000] {
        let text = words(bytes);
        let taken = records(|sink| differed(sink, Some(7), &text));
        assert_eq!(whole(&taken), text, "{bytes} bytes");
        let parts = taken.iter().flat_map(|(_, _, _, fields)| &fields[1..]);
        let parts: Vec<&str> = parts.map(|(_, part)| part.as_str()).collect();
        let (last, before) = parts.split_last().expect("a part");
        assert!(before.iter().all(|part| part.ends_with(' ')), "{before:?}");
        assert!(last.len() <= LOG_FIELD_TEXT_MAX);
    }
}

/// Text with no space to cut at is cut between characters.
#[test]
fn a_text_of_no_spaces_is_cut_between_characters() {
    let text = "é".repeat(LOG_FIELD_TEXT_MAX);
    let taken = records(|sink| differed(sink, Some(7), &text));
    assert_eq!(whole(&taken), text);
    let text = "a".repeat(LOG_FIELD_TEXT_MAX * TEXT_KEYS.len());
    let taken = records(|sink| differed(sink, Some(7), &text));
    assert_eq!(taken.len(), 1, "as much as a record holds is one");
    assert_eq!(whole(&taken), text);
}

#[test]
fn every_record_is_in_the_check_s_range() {
    for id in [AGREED, DIFFERED, SHOWN, UNSEEN, STOPPED] {
        assert!(tairix_log::registry::GPUCHECK.contains(id), "{id:?}");
    }
}
