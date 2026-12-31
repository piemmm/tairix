//! What the serial transcript of a boot that passed must show beside its
//! verdict: the errors its enrolment provokes and no others, and nothing handed
//! to a service twice.

use std::collections::BTreeSet;

use tairix_devmgr::events::{AUDIOD_BOUND, AUDIOD_UNBOUND, NETSTACK_BOUND, NETSTACK_UNBOUND};
use tairix_init::events::SERVICE_STARTED;
use tairix_log::{level_tag, EventId, Level};

/// A log record as the kernel's diagnostic sink writes it, which the console may
/// have put text of its own in front of:
/// `[<time>] [<level>] id=<n> <message> key=value …`.
#[derive(Copy, Clone)]
pub(super) struct Record<'t> {
    /// The whole line.
    pub(super) line: &'t str,
    /// Its level, coloured or not.
    level: &'t str,
    id: u32,
    said: &'t str,
}

/// The records of `transcript`, in order.
pub(super) fn records(transcript: &str) -> impl Iterator<Item = Record<'_>> {
    transcript.lines().filter_map(|line| {
        let (head, said) = line.split_once("] id=")?;
        let level = head.rsplit_once("] [").map_or(head, |(_, level)| level);
        let (id, said) = said.split_once(' ').unwrap_or((said, ""));
        let id = id.parse().ok()?;
        Some(Record {
            line,
            level,
            id,
            said,
        })
    })
}

impl<'t> Record<'t> {
    /// Whether it tells of an error, or of worse.
    pub(super) fn is_error(&self) -> bool {
        [Level::Error, Level::Critical]
            .iter()
            .any(|&level| self.level.contains(level_tag(level)))
    }

    fn is(&self, id: EventId) -> bool {
        self.id == id.0
    }

    fn field(&self, key: &str) -> Option<&'t str> {
        witness_field(self.said, key)
    }
}

/// The value `fields`, a record's text, carries under `key`.
pub(super) fn witness_field<'a>(fields: &'a str, key: &str) -> Option<&'a str> {
    fields
        .split_whitespace()
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
}

/// Hold the `transcript` of a boot that passed to what such a one shows, where
/// it is there to provoke the errors whose ids are `provoked`.
///
/// # Errors
/// The first thing wrong, with the record that tells of it.
pub(super) fn verify(transcript: &str, provoked: &[EventId]) -> Result<(), String> {
    let errors = || records(transcript).filter(Record::is_error);
    if let Some(id) = provoked
        .iter()
        .find(|&&id| !errors().any(|error| error.is(id)))
    {
        return Err(format!("it provoked no error id={}", id.0));
    }
    if let Some(error) = errors().find(|error| !provoked.iter().any(|&id| error.is(id))) {
        return Err(format!("an error it does not provoke: {}", error.line));
    }
    match handed_twice(transcript) {
        Some(again) => Err(format!("a device handed over again: {}", again.line)),
        None => Ok(()),
    }
}

/// How the device manager records handing one service a device's channel: the
/// service, the record of that and of taking it back, and the field naming the
/// channel.
struct HandOver {
    service: &'static str,
    given: EventId,
    taken: EventId,
    channel: &'static str,
}

const HAND_OVERS: [HandOver; 2] = [
    HandOver {
        service: "netstack",
        given: NETSTACK_BOUND,
        taken: NETSTACK_UNBOUND,
        channel: "node",
    },
    HandOver {
        service: "audiod",
        given: AUDIOD_BOUND,
        taken: AUDIOD_UNBOUND,
        channel: "endpoint",
    },
];

/// The first record of a channel handed to a service that held it already. A
/// service that starts afresh holds nothing, and a device manager that does
/// offers every channel again.
fn handed_twice(transcript: &str) -> Option<Record<'_>> {
    let mut held = BTreeSet::new();
    records(transcript).find(|record| {
        if record.is(SERVICE_STARTED) {
            let started = record.field("service");
            held.retain(|&(service, _)| Some(service) != started && started != Some("devmgr"));
        }
        HAND_OVERS.iter().any(|over| {
            let Some(channel) = record.field(over.channel).filter(|&at| at != "0") else {
                return false;
            };
            if record.is(over.taken) {
                held.remove(&(over.service, channel));
            }
            record.is(over.given) && !held.insert((over.service, channel))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(id: EventId, what: &str) -> String {
        format!(
            "[  1.016] [\x1b[32mINFO\x1b[0m] id={} words of it {what}\n",
            id.0
        )
    }

    /// Only what a record says of itself counts, coloured or not.
    #[test]
    fn an_error_is_told_from_the_word_for_one() {
        let sound_boot = "[  0.025] [INFO] id=4096 an ERROR in words\nno record of an ERROR\n\
                          cat: ERROR[  0.031] [INFO] id=4097 after what the console showed\n";
        assert_eq!(verify(sound_boot, &[]), Ok(()));
        for tag in ["ERROR", "\x1b[31mERROR\x1b[0m", "\x1b[1;31mCRIT\x1b[0m"] {
            let transcript = format!("{sound_boot}[  1.142] [{tag}] id=3004 refused port=41\n");
            let refused = verify(&transcript, &[]).expect_err("an error");
            assert!(refused.contains("id=3004 refused port=41"), "{refused}");
            assert_eq!(verify(&transcript, &[EventId(3004)]), Ok(()));
            let missing = verify(&transcript, &[EventId(3004), EventId(4096)]);
            assert_eq!(missing, Err("it provoked no error id=4096".into()));
        }
    }

    /// Regression: every whole-system boot handed each network and sound device over
    /// twice, and none said so.
    #[test]
    fn a_channel_is_handed_to_one_start_of_a_service_once() {
        let given = told(AUDIOD_BOUND, "task=7 endpoint=41");
        let another = told(AUDIOD_BOUND, "task=7 endpoint=42");
        let nic = told(NETSTACK_BOUND, "task=7 iface=net0 node=41");
        let taken = told(AUDIOD_UNBOUND, "task=7 endpoint=41");
        let started = |service: &str| told(SERVICE_STARTED, &format!("task=1 service={service}"));

        for sound_boot in [
            [&given, &another, &nic, ""],
            [&given, &taken, &given, ""],
            [&given, &started("audiod"), &given, ""],
            [&given, &started("devmgr"), &given, &nic],
        ] {
            assert_eq!(verify(&sound_boot.concat(), &[]), Ok(()));
        }
        for again in [
            [&given, &nic, &given, ""],
            [&given, &started("netstack"), &given, ""],
            [&nic, &taken, &nic, ""],
        ] {
            assert!(verify(&again.concat(), &[]).is_err());
        }
    }
}
