//! Host tests for the reactor's decisions.

use super::{Reactor, Reading, Watching, Woken, OFFER_SPACING_NS};
use crate::Retune;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use tairix_abi::time::NANOS_PER_SEC_U64 as SECOND;
use tairix_abi::Errno;
use tairix_net::addr::{IpAddr, Ipv4Addr};
use tairix_net::ntp::MIN_POLL;
use tairix_procinfo::{ConfigReading, UNANSWERED_RETRY_BASE_NS};
use tairix_sysconfig::{RefreshCadence, Switch, SystemConfig};
use tairix_timesync::{select_servers, ServerSelection, SyncRecord};

/// Every notice watched.
const ALL: Watching = Watching {
    configuration: true,
    mounts: true,
    network: true,
};

/// The poll floor, in nanoseconds.
fn floor() -> u64 {
    MIN_POLL.saturating_total_nanos()
}

/// A configuration whose network-time keys are these.
fn config(on: bool, servers: &[&str], refresh: RefreshCadence) -> ConfigReading {
    ConfigReading::Read(SystemConfig {
        time_network: if on { Switch::On } else { Switch::Off },
        time_servers: servers.iter().map(|name| String::from(*name)).collect(),
        time_refresh: refresh,
        ..SystemConfig::default()
    })
}

/// A lease naming one server.
fn lease(last: u8) -> Vec<IpAddr> {
    vec![IpAddr::V4(Ipv4Addr::new(192, 168, 66, last))]
}

/// What the network offering `offered` selects with no operator's server.
fn offered(offered: &[IpAddr]) -> ServerSelection {
    select_servers(&[], offered)
}

fn select(selection: ServerSelection, refresh: RefreshCadence) -> Retune {
    Retune::Select {
        selection,
        refresh: refresh.interval(),
    }
}

/// The answers a wake gives the readings the reactor asks for; each must be
/// asked for at most once. The root is not served unless a case says so.
struct Answers {
    record: Option<Result<Option<Vec<u8>>, Errno>>,
    config: Option<ConfigReading>,
    offer: Option<Result<Vec<IpAddr>, Errno>>,
}

impl Default for Answers {
    fn default() -> Self {
        Self {
            record: Some(Err(Errno::NotImplemented)),
            config: None,
            offer: None,
        }
    }
}

/// Note `woken`, then take every reading the reactor asks for at `now`, in
/// its order, from `answers`: the readings asked for, the record it answered,
/// and what they ask of the service.
fn wake(
    reactor: &mut Reactor,
    woken: Woken,
    now: u64,
    mut answers: Answers,
) -> (Vec<Reading>, Option<SyncRecord>, Retune) {
    reactor.woken(woken);
    let mut asked = Vec::new();
    let mut stored = None;
    while let Some(reading) = reactor.next_reading(now) {
        asked.push(reading);
        match reading {
            Reading::Record => {
                stored = reactor.take_record(answers.record.take().expect("a record answer"), now);
            }
            Reading::Configuration => {
                let _ = reactor.take_config(now, answers.config.take().expect("a configuration"));
            }
            Reading::Offer => reactor.take_offer(now, answers.offer.take().expect("an offer")),
        }
    }
    (asked, stored, reactor.retune(now))
}

/// A reactor that has taken its start-up readings — the root not served yet,
/// the configuration as `reading`, the network offering `offer` — and what
/// they asked the service to run.
fn started(reading: ConfigReading, offer: Result<Vec<IpAddr>, Errno>) -> (Reactor, Retune) {
    let mut reactor = Reactor::new(ALL);
    let (_, stored, retune) = wake(
        &mut reactor,
        Woken::Other,
        0,
        Answers {
            record: Some(Err(Errno::NotImplemented)),
            config: Some(reading),
            offer: Some(offer),
        },
    );
    assert_eq!(stored, None, "the root is not served");
    (reactor, retune)
}

/// The record is read first, since its volume arriving brings the
/// configuration on it to be read, then the configuration, then the offer.
#[test]
fn the_start_up_reads_the_record_then_the_configuration_then_the_offer() {
    let mut reactor = Reactor::new(ALL);
    let (asked, _, _) = wake(
        &mut reactor,
        Woken::Other,
        0,
        Answers {
            record: Some(Err(Errno::NotImplemented)),
            config: Some(ConfigReading::NotServed),
            offer: Some(Ok(Vec::new())),
        },
    );
    assert_eq!(
        asked,
        [Reading::Record, Reading::Configuration, Reading::Offer]
    );
    assert_eq!(reactor.next_reading(u64::MAX), None, "each once");
}

/// Whatever kept the first reading from landing, the documented defaults
/// stand — network time on — and the service decides its first query from
/// the clock and the record as any start does. A configuration nobody could
/// read is never taken for network time switched off.
#[test]
fn until_a_reading_lands_the_defaults_stand_whatever_kept_it() {
    for reading in [
        ConfigReading::NotServed,
        ConfigReading::Unavailable,
        ConfigReading::Refused,
    ] {
        let (_, retune) = started(reading.clone(), Ok(Vec::new()));
        assert_eq!(
            retune,
            select(offered(&[]), RefreshCadence::Daily),
            "{reading:?}"
        );
    }
}

/// A lease already held when the service starts is asked from the start.
#[test]
fn a_lease_held_at_start_is_asked_from_the_start() {
    let (_, retune) = started(ConfigReading::NotServed, Ok(lease(1)));
    assert_eq!(retune, select(offered(&lease(1)), RefreshCadence::Daily));
}

/// A first reading switching network time off switches it off; one stating
/// the defaults changes nothing.
#[test]
fn a_first_reading_lands_as_any_move_does() {
    let (mut reactor, _) = started(ConfigReading::Unavailable, Ok(Vec::new()));
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Other,
        UNANSWERED_RETRY_BASE_NS,
        Answers {
            config: Some(config(true, &[], RefreshCadence::Daily)),
            ..Answers::default()
        },
    );
    assert_eq!(retune, Retune::Keep);
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Configuration,
        UNANSWERED_RETRY_BASE_NS + 1,
        Answers {
            config: Some(config(false, &[], RefreshCadence::Daily)),
            ..Answers::default()
        },
    );
    assert_eq!(retune, Retune::Off);
}

/// An unanswered configuration is asked again until it is answered, the
/// waits widening, so an administrator's word is never left unread.
#[test]
fn an_unanswered_configuration_is_asked_until_it_is() {
    let (mut reactor, _) = started(ConfigReading::Unavailable, Ok(Vec::new()));
    let mut at = reactor.next_at().expect("asked again");
    assert_eq!(at, UNANSWERED_RETRY_BASE_NS);
    assert_eq!(reactor.next_reading(at - 1), None);
    for _ in 0..20 {
        assert_eq!(reactor.next_reading(at), Some(Reading::Configuration));
        let _ = reactor.take_config(at, ConfigReading::Unavailable);
        let next = reactor.next_at().expect("never given up");
        assert!(next > at);
        at = next;
    }
    let _ = reactor.take_config(at, config(true, &[], RefreshCadence::Daily));
    assert_eq!(reactor.next_at(), None, "answered");
}

/// A document the store holds but nobody can understand stands until the
/// configuration moves, so nothing is asked again for it.
#[test]
fn a_refused_configuration_sets_no_deadline() {
    let (reactor, _) = started(ConfigReading::Refused, Ok(Vec::new()));
    assert_eq!(reactor.next_at(), None);
    assert_eq!(reactor.next_reading(u64::MAX), None);
}

/// A lease acquired after start-up is taken on the network stack's notice,
/// however long after; a notice that changed nothing changes nothing.
#[test]
fn a_lease_named_after_start_is_taken_on_the_networks_notice() {
    let (mut reactor, start) = started(ConfigReading::NotServed, Ok(Vec::new()));
    assert_eq!(start, select(offered(&[]), RefreshCadence::Daily));
    assert_eq!(reactor.next_at(), None, "nothing is polled for");
    assert!(reactor.can_change(), "it parks on the notices");
    let later = 7_200 * SECOND;
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Network,
        later,
        Answers {
            offer: Some(Ok(lease(1))),
            ..Answers::default()
        },
    );
    assert_eq!(retune, select(offered(&lease(1)), RefreshCadence::Daily));
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Network,
        later + 100 * SECOND,
        Answers {
            offer: Some(Ok(lease(1))),
            ..Answers::default()
        },
    );
    assert_eq!(retune, Retune::Keep);
}

/// The servers in use follow the current lease — one naming another server
/// replaces them, and one withdrawn leaves the fallback — but a change the
/// offer alone asks for applies at most once per poll floor.
#[test]
fn a_changed_or_withdrawn_lease_is_followed_once_per_floor() {
    let (mut reactor, _) = started(ConfigReading::NotServed, Ok(lease(1)));
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Network,
        SECOND,
        Answers {
            offer: Some(Ok(lease(2))),
            ..Answers::default()
        },
    );
    assert_eq!(retune, select(offered(&lease(2)), RefreshCadence::Daily));
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Network,
        3 * SECOND,
        Answers {
            offer: Some(Ok(Vec::new())),
            ..Answers::default()
        },
    );
    assert_eq!(retune, Retune::Keep, "held until the floor has passed");
    let until = SECOND + floor();
    assert_eq!(reactor.next_at(), Some(until));
    assert_eq!(reactor.retune(until - 1), Retune::Keep);
    assert_eq!(
        reactor.retune(until),
        select(offered(&[]), RefreshCadence::Daily)
    );
    assert_eq!(reactor.next_at(), None);
}

/// A network renaming its servers every second costs the service one change
/// per poll floor, never one per rename.
#[test]
fn a_network_renaming_its_servers_costs_one_change_per_floor() {
    let (mut reactor, _) = started(ConfigReading::NotServed, Ok(lease(1)));
    let mut changes = 0;
    let span = 4 * floor();
    let mut now = SECOND;
    while now <= span {
        let rename = u8::try_from(now / SECOND % 2).unwrap_or(0) + 2;
        let (_, _, retune) = wake(
            &mut reactor,
            Woken::Network,
            now,
            Answers {
                offer: Some(Ok(lease(rename))),
                ..Answers::default()
            },
        );
        if matches!(retune, Retune::Select { .. }) {
            changes += 1;
        }
        now += SECOND;
    }
    assert!(
        (4..=5).contains(&changes),
        "{changes} changes over four floors"
    );
}

/// An offer the information service did not answer leaves the servers in
/// use, never downgrades them, and is asked again until it is answered.
#[test]
fn an_unanswered_offer_keeps_the_last_and_is_asked_again() {
    let (mut reactor, _) = started(ConfigReading::NotServed, Ok(lease(1)));
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Network,
        10 * SECOND,
        Answers {
            offer: Some(Err(Errno::TimedOut)),
            ..Answers::default()
        },
    );
    assert_eq!(retune, Retune::Keep);
    let at = reactor.next_at().expect("asked again");
    assert_eq!(at, 10 * SECOND + UNANSWERED_RETRY_BASE_NS);
    assert_eq!(reactor.next_reading(at - 1), None);
    assert_eq!(reactor.next_reading(at), Some(Reading::Offer));
    reactor.take_offer(at, Ok(lease(1)));
    assert_eq!(reactor.retune(at), Retune::Keep);
    assert_eq!(reactor.next_at(), None);
}

/// While the information service is not answering, a notice waits for the
/// retry already due rather than spend another bounded call on it; the retry
/// reads what the notice moved.
#[test]
fn a_notice_waits_for_an_unanswered_offers_retry() {
    let (mut reactor, _) = started(ConfigReading::NotServed, Ok(lease(1)));
    let unanswered = || Answers {
        offer: Some(Err(Errno::TimedOut)),
        ..Answers::default()
    };
    let mut read_at = 10 * SECOND;
    let _ = wake(&mut reactor, Woken::Network, read_at, unanswered());
    // Unanswered until the ladder waits longer than a notice's spacing.
    let mut rung = reactor.next_at().expect("asked again");
    while rung <= read_at + OFFER_SPACING_NS {
        read_at = rung;
        let _ = wake(&mut reactor, Woken::Other, read_at, unanswered());
        rung = reactor.next_at().expect("asked again");
    }
    let notice = read_at + OFFER_SPACING_NS;
    let (asked, _, retune) = wake(&mut reactor, Woken::Network, notice, Answers::default());
    assert_eq!((asked, retune), (Vec::new(), Retune::Keep));
    assert_eq!(reactor.next_at(), Some(rung));
    let (asked, _, retune) = wake(
        &mut reactor,
        Woken::Other,
        rung,
        Answers {
            offer: Some(Ok(lease(2))),
            ..Answers::default()
        },
    );
    assert_eq!(asked, vec![Reading::Offer]);
    assert_eq!(
        retune,
        select(offered(&lease(2)), RefreshCadence::default())
    );
}

/// A change the offer asked for while the floor held it is overtaken by the
/// operator's: that applies at once, and the held one is never applied late.
#[test]
fn an_operators_change_overtakes_a_held_one() {
    let (mut reactor, _) = started(ConfigReading::NotServed, Ok(lease(1)));
    let offer = |last| Answers {
        offer: Some(Ok(lease(last))),
        ..Answers::default()
    };
    let (_, _, first) = wake(&mut reactor, Woken::Network, SECOND, offer(2));
    assert_eq!(first, select(offered(&lease(2)), RefreshCadence::default()));
    let (_, _, held) = wake(&mut reactor, Woken::Network, 3 * SECOND, offer(3));
    assert_eq!(held, Retune::Keep);
    let (_, _, operator) = wake(
        &mut reactor,
        Woken::Configuration,
        4 * SECOND,
        Answers {
            config: Some(config(true, &["a.test"], RefreshCadence::default())),
            ..Answers::default()
        },
    );
    assert_eq!(
        operator,
        select(
            select_servers(&[String::from("a.test")], &lease(3)),
            RefreshCadence::default()
        )
    );
    assert_eq!(reactor.next_at(), None, "nothing is left held");
    assert_eq!(reactor.retune(SECOND + floor()), Retune::Keep);
}

/// Whatever the wakes and the answers, a wake leaves no deadline at or
/// before its own instant, so the loop can never spin on one.
#[test]
fn no_wake_leaves_a_deadline_already_due() {
    let mut rng = tairix_fuzzseed::Prng::new(tairix_fuzzseed::start(
        "no_wake_leaves_a_deadline_already_due",
        tairix_fuzzseed::PROPTEST_SEED_ENV,
    ));
    let mut draw =
        |n: u64| u64::try_from(rng.below(usize::try_from(n).unwrap_or(usize::MAX))).unwrap_or(0);
    let mut reactor = Reactor::new(ALL);
    let mut now = 0;
    for _ in 0..2_000 {
        let woken = [
            Woken::Configuration,
            Woken::Mounts,
            Woken::Network,
            Woken::Other,
        ][usize::try_from(draw(4)).unwrap_or(0)];
        let config = match draw(5) {
            0 => ConfigReading::NotServed,
            1 => ConfigReading::Refused,
            2 => ConfigReading::Unavailable,
            3 => config(true, &[], RefreshCadence::default()),
            _ => config(draw(2) == 0, &["a.test"], RefreshCadence::Daily),
        };
        let offer = match draw(3) {
            0 => Err(Errno::TimedOut),
            last => Ok(lease(u8::try_from(last).unwrap_or(1))),
        };
        let record = match draw(4) {
            0 => Ok(None),
            _ => Err(Errno::NotImplemented),
        };
        let _ = wake(
            &mut reactor,
            woken,
            now,
            Answers {
                record: Some(record),
                config: Some(config),
                offer: Some(offer),
            },
        );
        if let Some(at) = reactor.next_at() {
            assert!(at > now, "a deadline at {at} left due at {now}");
        }
        now += draw(3 * SECOND) + 1;
    }
}

/// Notices arriving faster than the spacing cost one reading of the offer
/// per spacing, the last notice's moves read when it has passed.
#[test]
fn a_notices_reading_of_the_offer_keeps_its_spacing() {
    let (mut reactor, _) = started(ConfigReading::NotServed, Ok(Vec::new()));
    reactor.woken(Woken::Network);
    assert_eq!(reactor.next_reading(OFFER_SPACING_NS - 1), None);
    assert_eq!(reactor.next_at(), Some(OFFER_SPACING_NS));
    assert_eq!(reactor.next_reading(OFFER_SPACING_NS), Some(Reading::Offer));
}

/// An operator's servers outrank whatever the network offers, so the offer
/// is not read, nor asked again, while they are named; any change of them
/// applies at once, the poll floor notwithstanding, and clearing them reads
/// the offer that stands now.
#[test]
fn an_operators_servers_outrank_the_offer_and_their_change_applies() {
    let (mut reactor, start) = started(
        config(true, &["a.test", "b.test"], RefreshCadence::Daily),
        Ok(Vec::new()),
    );
    let named = select_servers(&[String::from("a.test"), String::from("b.test")], &[]);
    assert_eq!(start, select(named, RefreshCadence::Daily));
    reactor.woken(Woken::Network);
    assert_eq!(
        reactor.next_reading(u64::MAX),
        None,
        "the offer cannot matter"
    );
    let renamed = select_servers(&[String::from("c.test")], &[]);
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Configuration,
        SECOND,
        Answers {
            config: Some(config(true, &["c.test"], RefreshCadence::Daily)),
            ..Answers::default()
        },
    );
    assert_eq!(retune, select(renamed, RefreshCadence::Daily));
    let (asked, _, retune) = wake(
        &mut reactor,
        Woken::Configuration,
        2 * SECOND,
        Answers {
            config: Some(config(true, &[], RefreshCadence::Daily)),
            offer: Some(Ok(lease(3))),
            ..Answers::default()
        },
    );
    assert_eq!(
        asked,
        [Reading::Record, Reading::Configuration, Reading::Offer]
    );
    assert_eq!(
        retune,
        select(offered(&lease(3)), RefreshCadence::Daily),
        "the offer the notice said had moved is read once it matters"
    );
}

/// A failed offer is not asked again while it cannot matter, so nothing
/// wakes for it.
#[test]
fn an_offer_that_cannot_matter_sets_no_deadline() {
    let (mut reactor, _) = started(ConfigReading::NotServed, Ok(lease(1)));
    let _ = wake(
        &mut reactor,
        Woken::Network,
        SECOND,
        Answers {
            offer: Some(Err(Errno::TimedOut)),
            ..Answers::default()
        },
    );
    assert!(reactor.next_at().is_some());
    let _ = wake(
        &mut reactor,
        Woken::Configuration,
        2 * SECOND,
        Answers {
            config: Some(config(false, &[], RefreshCadence::Daily)),
            ..Answers::default()
        },
    );
    assert_eq!(reactor.next_at(), None, "network time is off");
    assert_eq!(reactor.next_reading(u64::MAX), None);
}

/// A cadence change alone applies in place; one while network time is off
/// changes nothing, and switching it on asks again.
#[test]
fn a_cadence_change_alone_applies_in_place() {
    let (mut reactor, _) = started(
        config(true, &["a.test"], RefreshCadence::Daily),
        Ok(Vec::new()),
    );
    let moves = [
        (
            config(true, &["a.test"], RefreshCadence::SixHours),
            None,
            Retune::Refresh(RefreshCadence::SixHours.interval()),
        ),
        (
            config(false, &["a.test"], RefreshCadence::SixHours),
            None,
            Retune::Off,
        ),
        (
            config(false, &["b.test"], RefreshCadence::Weekly),
            None,
            Retune::Keep,
        ),
        (
            config(true, &[], RefreshCadence::Weekly),
            Some(Ok(Vec::new())),
            select(offered(&[]), RefreshCadence::Weekly),
        ),
    ];
    for (at, (reading, offer, expected)) in (1..).zip(moves) {
        let (_, _, retune) = wake(
            &mut reactor,
            Woken::Configuration,
            at * SECOND,
            Answers {
                config: Some(reading),
                offer,
                ..Answers::default()
            },
        );
        assert_eq!(retune, expected, "move {at}");
    }
}

/// The record is read once its volume is served, on either notice that
/// announces it, and the configuration living beside it is read with it.
/// Only a volume not served yet keeps it unread: a record that cannot be
/// read there reads as empty.
#[test]
fn the_record_is_read_once_its_volume_is_served() {
    let (mut reactor, _) = started(ConfigReading::NotServed, Ok(Vec::new()));
    let (asked, stored, _) = wake(
        &mut reactor,
        Woken::Mounts,
        SECOND,
        Answers {
            record: Some(Err(Errno::NotImplemented)),
            ..Answers::default()
        },
    );
    assert_eq!(
        asked,
        [Reading::Record],
        "nothing announced the configuration"
    );
    assert_eq!(stored, None);
    let synced = SyncRecord::EMPTY.synced_at(tairix_abi::time::Time64::from_secs(1_900_000_000));
    let (asked, stored, _) = wake(
        &mut reactor,
        Woken::Configuration,
        2 * SECOND,
        Answers {
            record: Some(Ok(Some(synced.to_bytes().to_vec()))),
            config: Some(config(true, &[], RefreshCadence::Daily)),
            ..Answers::default()
        },
    );
    assert_eq!(asked, [Reading::Record, Reading::Configuration]);
    assert_eq!(stored, Some(synced));
    reactor.woken(Woken::Mounts);
    assert_eq!(reactor.next_reading(3 * SECOND), None, "read once");

    for unreadable in [
        Err(Errno::PermissionDenied),
        Err(Errno::OutOfRange),
        Ok(None),
    ] {
        let mut reactor = Reactor::new(ALL);
        assert_eq!(reactor.take_record(unreadable, 0), Some(SyncRecord::EMPTY));
    }
}

/// A record whose read failed for a passing reason is read again on a widening
/// schedule, a notice meanwhile hastening nothing, rather than taken for none
/// and written over.
///
/// Regression: any refusal but an unserved volume read as no record, never
/// asked again, so the next sync replaced the record on disk.
#[test]
fn a_record_read_that_failed_for_a_passing_reason_is_read_again() {
    let mut reactor = Reactor::new(ALL);
    let _ = reactor.take_config(0, config(true, &["a.test"], RefreshCadence::Daily));
    assert_eq!(reactor.take_record(Err(Errno::DeviceFault), 0), None);
    let at = reactor.next_at().expect("read again");
    assert!(at > 0);
    assert_eq!(reactor.next_reading(at - 1), None, "not before its rung");
    reactor.woken(Woken::Mounts);
    assert_eq!(
        reactor.next_reading(at - 1),
        None,
        "a notice hastens nothing"
    );
    assert_eq!(reactor.next_reading(at), Some(Reading::Record));
    assert_eq!(reactor.take_record(Err(Errno::OutOfMemory), at), None);
    let later = reactor.next_at().expect("read again");
    assert!(later - at >= at, "the wait widens");
    let synced = SyncRecord::EMPTY.synced_at(tairix_abi::time::Time64::from_secs(1_900_000_000));
    assert_eq!(
        reactor.take_record(Ok(Some(synced.to_bytes().to_vec())), later),
        Some(synced)
    );
    assert_eq!(reactor.next_at(), None, "read at last");
}

/// A run of readings that cannot be read or understood is recorded once.
#[test]
fn a_run_of_refused_readings_is_recorded_once() {
    let mut reactor = Reactor::new(ALL);
    assert!(reactor.take_config(0, ConfigReading::Refused));
    assert!(!reactor.take_config(1, ConfigReading::Unavailable));
    assert!(!reactor.take_config(2, ConfigReading::Unavailable));
    assert!(!reactor.take_config(3, config(true, &[], RefreshCadence::Daily)));
    assert!(reactor.take_config(4, ConfigReading::Unavailable));
}

/// With nothing due the service parks only while a notice it watches could
/// still change what it does, and otherwise exits.
#[test]
fn with_nothing_due_it_parks_only_while_a_notice_could_change_something() {
    let mut reactor = Reactor::new(Watching::default());
    let _ = reactor.take_record(Err(Errno::NotImplemented), 0);
    let _ = reactor.take_config(0, ConfigReading::NotServed);
    assert!(!reactor.can_change(), "nothing watched");

    let mounts = Watching {
        mounts: true,
        ..Watching::default()
    };
    let mut reactor = Reactor::new(mounts);
    let _ = reactor.take_record(Err(Errno::NotImplemented), 0);
    assert!(reactor.can_change(), "the record's volume may yet arrive");
    let _ = reactor.take_record(Ok(None), 0);
    assert!(!reactor.can_change(), "and it has");

    let network = Watching {
        network: true,
        ..Watching::default()
    };
    let mut reactor = Reactor::new(network);
    let _ = reactor.take_config(0, config(true, &[], RefreshCadence::Daily));
    assert!(reactor.can_change(), "a lease may yet name a server");
    let _ = reactor.take_config(1, config(true, &["a.test"], RefreshCadence::Daily));
    assert!(
        !reactor.can_change(),
        "an operator's server outranks any lease"
    );
}

/// Readings that move nothing ask nothing of the service, and a wake with no
/// readings at all costs no selection.
#[test]
fn equal_readings_change_nothing() {
    let (mut reactor, _) = started(config(true, &[], RefreshCadence::Daily), Ok(lease(1)));
    assert_eq!(reactor.retune(SECOND), Retune::Keep);
    let (_, _, retune) = wake(
        &mut reactor,
        Woken::Configuration,
        2 * SECOND,
        Answers {
            config: Some(config(true, &[], RefreshCadence::Daily)),
            ..Answers::default()
        },
    );
    assert_eq!(retune, Retune::Keep);
    let (asked, _, retune) = wake(&mut reactor, Woken::Other, 3 * SECOND, Answers::default());
    assert!(asked.is_empty());
    assert_eq!(retune, Retune::Keep);
}
