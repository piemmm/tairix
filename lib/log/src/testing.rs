//! What a program records, read back from a sink that holds each record to the system log's
//! own encoding: for tests of what is recorded.

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::{decode_log_record, encode_log_record, FieldValue, LOG_RECORD_MAX};

use crate::{Event, EventId, Level, Sink};

/// A record as the system log takes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Taken {
    /// How severe it is.
    pub level: Level,
    /// What it is of.
    pub id: EventId,
    /// What it says.
    pub message: String,
    /// Each field's key, and its value as the log shows it.
    pub fields: Vec<(String, String)>,
}

impl Taken {
    /// What it is of, how severe it is and its fields, each `key=value` and a space between.
    #[must_use]
    pub fn told(&self) -> (EventId, Level, String) {
        let fields: Vec<String> = self
            .fields
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        (self.id, self.level, fields.join(" "))
    }
}

/// Every record taken.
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
        let fields = taken.fields();
        self.0.borrow_mut().push(Taken {
            level: Level::from_u8(taken.level()).expect("a level"),
            id: EventId(taken.event_id()),
            message: taken.message().into(),
            fields: fields
                .map(|(key, value)| (key.into(), format!("{value}")))
                .collect(),
        });
    }
}

/// The records `made` makes, in order.
///
/// # Panics
///
/// For one the system log would refuse.
pub fn records(made: impl FnOnce(&dyn Sink)) -> Vec<Taken> {
    let taking = Taking::default();
    made(&taking);
    taking.0.into_inner()
}

/// The one record `made` makes, [told](Taken::told).
///
/// # Panics
///
/// As [`records`], and for any other number of them.
pub fn only(made: impl FnOnce(&dyn Sink)) -> (EventId, Level, String) {
    match &records(made)[..] {
        [taken] => taken.told(),
        taken => panic!("{} records: {taken:?}", taken.len()),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::{log, Field};

    fn recorded(sink: &dyn Sink, text: &str) {
        let fields = [
            Field {
                key: "count",
                value: FieldValue::UnsignedInt(3),
            },
            Field {
                key: "said",
                value: FieldValue::Str(text),
            },
        ];
        let event = Event {
            level: Level::Warn,
            id: EventId(7),
            message: "a thing happened",
            fields: &fields,
        };
        log(sink, &event);
    }

    #[test]
    fn a_record_is_read_back_as_the_log_holds_it() {
        let taken = records(|sink| {
            recorded(sink, "twice over");
            recorded(sink, "");
        });
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].message, "a thing happened");
        assert_eq!(taken[0].fields[1], ("said".into(), "twice over".into()));
        let told = only(|sink| recorded(sink, "twice over"));
        assert_eq!(
            told,
            (EventId(7), Level::Warn, "count=3 said=twice over".into())
        );
    }

    #[test]
    fn what_the_log_would_refuse_is_no_record() {
        let long = "x".repeat(tairix_abi::LOG_FIELD_TEXT_MAX + 1);
        let refused = std::panic::catch_unwind(|| records(|sink| recorded(sink, &long)));
        assert!(refused.is_err());
        let none = std::panic::catch_unwind(|| only(|_| ()));
        assert!(none.is_err());
    }
}
