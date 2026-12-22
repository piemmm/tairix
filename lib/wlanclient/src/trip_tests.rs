//! One trip at a time: the latest of each command meant, the reads a surface
//! asks, a join followed to its end, and what the user is to read.

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::notice::WirelessMoves;
use tairix_abi::reply::{encode_page_reply, encode_status_reply};
use tairix_abi::wlan::{
    encode_access_reply, encode_join_reply, AskedJoin, Band, BandSet, Channel, ChannelWidth,
    IfName, JoinFailure, JoinFlags, JoinOutcome, NetworkKey, SecurityClass, SecurityFamily, Ssid,
    WlanAccess, WlanInterfaceRecord, WlanKnownRecord, WlanLink, WlanNetworkRecord, WlanRequest,
    WlanState, WlanStatus,
};
use tairix_abi::Errno;
use tairix_util::secret::WipedBuf;

use super::{
    primary, run, Alert, Answer, Asked, Command, Desk, Fresh, JoinAsk, Joined, Reads, Unjoinable,
    Wanted,
};
use crate::{Client, Transport, WlanError};

fn iface(name: &str) -> IfName {
    let mut out = [0u8; IF_NAME_LEN];
    out[..name.len()].copy_from_slice(name.as_bytes());
    out
}

fn network(name: &[u8]) -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(name).unwrap(),
        family: SecurityFamily::Personal,
    }
}

fn home() -> NetworkKey {
    network(b"home")
}

fn link() -> WlanLink {
    WlanLink {
        network: home(),
        security: SecurityClass::Wpa2Personal,
        bssid: MacAddress::new([2, 0, 0, 0, 0, 1]),
        channel: Channel::new(Band::Ghz5, 36).unwrap(),
        width: ChannelWidth::Mhz80,
        signal_dbm: -55,
        quality: 90,
        tx_rate_kbps: 0,
        private: true,
        address: MacAddress::new([6, 1, 2, 3, 4, 5]),
        since_ns: 1,
    }
}

fn status(name: &str, radio: bool, state: WlanState) -> WlanStatus {
    WlanStatus {
        iface: iface(name),
        radio,
        state,
        attempt: 0,
        outcome: JoinOutcome::None,
        failure: JoinFailure::None,
        failure_code: 0,
        link: (state == WlanState::Connected).then(link),
        scans: 0,
        asked: AskedJoin::NONE,
    }
}

/// `status` as the engine reports it: while the latest attempt is the join
/// a caller asked for, its standing is that join's.
fn reported(mut status: WlanStatus) -> WlanStatus {
    if status.asked.attempt != 0 && status.asked.attempt == status.attempt {
        status.asked = AskedJoin {
            attempt: status.attempt,
            outcome: status.outcome,
            failure: status.failure,
            code: status.failure_code,
        };
    }
    status
}

fn ask_join(passphrase: &[u8]) -> JoinAsk {
    JoinAsk {
        iface: iface("wlan0"),
        network: home(),
        hidden: false,
        remember: true,
        passphrase: WipedBuf::copied(passphrase).unwrap(),
    }
}

/// What the bar reads: the primary radio's networks, nothing remembered.
const BAR: Reads = Reads {
    networks: None,
    known: false,
};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Sent {
    Scan,
    Radio(bool),
    Disconnect,
    Join,
    Forget(NetworkKey),
    Autojoin(NetworkKey, bool),
    Private(NetworkKey, bool),
    Status,
    Networks(IfName),
    Known,
}

/// A wireless service in memory with one radio, answering `access`.
struct Service {
    access: WlanAccess,
    radio: WlanStatus,
    refuse_join: Option<Errno>,
    refuse_forget: Option<Errno>,
    refuse_known: Option<Errno>,
    joins: Vec<(JoinFlags, Vec<u8>)>,
    sent: Vec<Sent>,
}

impl Service {
    fn new(access: WlanAccess) -> Self {
        Self {
            access,
            radio: status("wlan0", true, WlanState::Idle),
            refuse_join: None,
            refuse_forget: None,
            refuse_known: None,
            joins: Vec::new(),
            sent: Vec::new(),
        }
    }
}

impl Transport for &mut Service {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        let written = |frame: &[u8], reply: &mut [u8]| {
            reply[..frame.len()].copy_from_slice(frame);
            frame.len()
        };
        let ok = encode_status_reply(Ok(()));
        Ok(
            match WlanRequest::decode(request).expect("a request the service reads") {
                WlanRequest::Access => written(&encode_access_reply(self.access), reply),
                WlanRequest::Interfaces => {
                    let record = WlanInterfaceRecord {
                        status: reported(self.radio),
                        bands: BandSet::of(Band::Ghz5),
                        permanent: MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]),
                    };
                    encode_page_reply(&[record.to_le_bytes()], 1, reply).unwrap()
                }
                WlanRequest::Status { .. } => {
                    self.sent.push(Sent::Status);
                    written(&reported(self.radio).encode_reply(), reply)
                }
                WlanRequest::Networks { iface, .. } => {
                    self.sent.push(Sent::Networks(iface));
                    let record = WlanNetworkRecord {
                        ssid: Ssid::new(b"home").unwrap(),
                        security: SecurityClass::Wpa2Personal,
                        signal_dbm: -55,
                        quality: 90,
                        bands: BandSet::of(Band::Ghz5),
                        bss_count: 1,
                        known: false,
                        connected: false,
                    };
                    encode_page_reply(&[record.to_le_bytes()], 1, reply).unwrap()
                }
                WlanRequest::Known => {
                    self.sent.push(Sent::Known);
                    if let Some(errno) = self.refuse_known.take() {
                        return Ok(written(&encode_status_reply(Err(errno)), reply));
                    }
                    let record = WlanKnownRecord {
                        network: home(),
                        autojoin: true,
                        hidden: false,
                        private: true,
                    };
                    encode_page_reply(&[record.to_le_bytes()], 1, reply).unwrap()
                }
                WlanRequest::Join(join) => {
                    self.sent.push(Sent::Join);
                    if let Some(errno) = self.refuse_join {
                        return Ok(written(&encode_join_reply(Err(errno)), reply));
                    }
                    self.joins
                        .push((join.flags, join.passphrase.expose().as_bytes().to_vec()));
                    self.radio.attempt += 1;
                    self.radio.asked.attempt = self.radio.attempt;
                    self.radio.state = WlanState::Joining;
                    self.radio.outcome = JoinOutcome::Joining;
                    written(&encode_join_reply(Ok(self.radio.attempt)), reply)
                }
                WlanRequest::Scan { .. } => {
                    self.sent.push(Sent::Scan);
                    written(&ok, reply)
                }
                WlanRequest::SetRadio { on, .. } => {
                    self.sent.push(Sent::Radio(on));
                    self.radio.radio = on;
                    written(&ok, reply)
                }
                WlanRequest::Disconnect { .. } => {
                    self.sent.push(Sent::Disconnect);
                    written(&ok, reply)
                }
                WlanRequest::Forget { network } => {
                    self.sent.push(Sent::Forget(network));
                    match self.refuse_forget {
                        Some(errno) => written(&encode_status_reply(Err(errno)), reply),
                        None => written(&ok, reply),
                    }
                }
                WlanRequest::SetAutojoin { network, on } => {
                    self.sent.push(Sent::Autojoin(network, on));
                    written(&ok, reply)
                }
                WlanRequest::SetPrivate { network, on } => {
                    self.sent.push(Sent::Private(network, on));
                    written(&ok, reply)
                }
            },
        )
    }
}

/// One trip, answering the one alert it raised, if any.
fn trip(desk: &mut Desk, service: &mut Service, reads: Reads) -> (Answer, Option<Alert>) {
    let mut job = desk.next_job(reads).expect("a trip is owed");
    let mut answer = run(&mut Client::new(&mut *service), &mut job);
    let mut alerts = desk.landed(&mut answer);
    let alert = alerts.next();
    assert_eq!(alerts.next(), None, "one alert at most");
    (answer, alert)
}

const PANE: Reads = Reads {
    networks: None,
    known: true,
};

/// The radios and how they stand are read every trip; the networks and what
/// is remembered only once their own counts move, the rest answered from
/// what was last read.
#[test]
fn a_trip_reads_again_only_the_listings_that_moved() {
    let mut desk = Desk::new();
    let mut service = Service::new(WlanAccess::Control);
    let at = WirelessMoves {
        radios: 1,
        networks: 1,
        known: 1,
    };
    desk.moved(Some(at));
    let (first, _) = trip(&mut desk, &mut service, PANE);
    assert_eq!(service.sent, [Sent::Networks(iface("wlan0")), Sent::Known]);
    service.sent.clear();

    desk.moved(Some(WirelessMoves { radios: 2, ..at }));
    let (signal, _) = trip(&mut desk, &mut service, PANE);
    assert!(service.sent.is_empty(), "the signal alone moved");
    assert_eq!(
        signal.networks, first.networks,
        "answered from what was read"
    );
    assert_eq!(signal.known, first.known);

    desk.moved(Some(WirelessMoves {
        radios: 2,
        networks: 1,
        known: 2,
    }));
    let _ = trip(&mut desk, &mut service, PANE);
    assert_eq!(service.sent, [Sent::Known]);
    service.sent.clear();
    desk.moved(Some(WirelessMoves {
        radios: 2,
        networks: 2,
        known: 2,
    }));
    let _ = trip(&mut desk, &mut service, PANE);
    assert_eq!(service.sent, [Sent::Networks(iface("wlan0"))]);
    service.sent.clear();

    desk.ask(Command::Scan(iface("wlan0")));
    let _ = trip(&mut desk, &mut service, PANE);
    assert_eq!(
        service.sent,
        [Sent::Scan, Sent::Networks(iface("wlan0")), Sent::Known],
        "a trip carrying commands reads all they may have moved"
    );
    service.sent.clear();
    let other = Reads {
        networks: Some(iface("wlan1")),
        known: true,
    };
    desk.refresh();
    let _ = trip(&mut desk, &mut service, other);
    service.sent.clear();
    desk.moved(Some(WirelessMoves {
        radios: 3,
        networks: 2,
        known: 2,
    }));
    let _ = trip(&mut desk, &mut service, PANE);
    assert_eq!(
        service.sent,
        [Sent::Networks(iface("wlan0"))],
        "another radio's networks are another listing"
    );
}

#[test]
fn counts_that_cannot_be_read_read_everything_again() {
    let mut desk = Desk::new();
    let mut service = Service::new(WlanAccess::Control);
    desk.moved(Some(WirelessMoves::default()));
    let _ = trip(&mut desk, &mut service, PANE);
    service.sent.clear();
    desk.moved(None);
    let _ = trip(&mut desk, &mut service, PANE);
    assert_eq!(service.sent, [Sent::Networks(iface("wlan0")), Sent::Known]);
}

/// A listing whose last reading failed is read again on the next trip,
/// whatever moved, rather than held as the answer.
#[test]
fn a_failed_reading_is_read_again() {
    let mut desk = Desk::new();
    let mut service = Service::new(WlanAccess::Control);
    service.refuse_known = Some(Errno::Busy);
    let at = WirelessMoves::default();
    desk.moved(Some(at));
    let (failed, _) = trip(&mut desk, &mut service, PANE);
    assert!(failed.known.is_err());
    service.sent.clear();
    desk.moved(Some(WirelessMoves { radios: 1, ..at }));
    let (read, _) = trip(&mut desk, &mut service, PANE);
    assert!(read.known.is_ok_and(|known| known.len() == 1));
    assert!(service.sent.contains(&Sent::Known));
}

#[test]
fn one_trip_is_out_at_a_time_and_nothing_asked_meanwhile_is_lost() {
    let mut desk = Desk::new();
    assert!(desk.next_job(BAR).is_none(), "nothing is owed");
    desk.refresh();
    let mut first = desk.next_job(BAR).expect("a read is owed");
    assert!(first.commands.is_empty());
    desk.ask(Command::Scan(iface("wlan0")));
    assert!(desk.next_job(BAR).is_none(), "one trip at a time");
    let mut service = Service::new(WlanAccess::Control);
    let mut answer = run(&mut Client::new(&mut service), &mut first);
    let _ = desk.landed(&mut answer);
    let next = desk.next_job(BAR).expect("the scan asked meanwhile");
    assert_eq!(next.commands.len(), 1);
}

#[test]
fn a_surface_going_away_makes_a_trip_for_commands_alone() {
    let mut desk = Desk::new();
    desk.refresh();
    assert!(desk.owed_job(BAR).is_none(), "a read alone is not made");
    desk.ask(Command::Scan(iface("wlan0")));
    let mut owed = desk.owed_job(BAR).expect("the command is owed");
    assert_eq!(owed.commands.len(), 1);
    desk.ask(Command::Disconnect(iface("wlan0")));
    assert!(desk.owed_job(BAR).is_none(), "one trip at a time");
    let mut service = Service::new(WlanAccess::Control);
    let _ = desk.landed(&mut run(&mut Client::new(&mut service), &mut owed));
    assert!(desk.owed_job(BAR).is_some(), "the command asked meanwhile");
    assert!(desk.owed_job(BAR).is_none());
}

#[test]
fn the_latest_of_each_command_for_each_radio_or_network_is_the_one_meant() {
    let mut desk = Desk::new();
    let wlan0 = iface("wlan0");
    let office = network(b"office");
    desk.ask(Command::SetRadio {
        iface: wlan0,
        on: false,
    });
    desk.ask(Command::Scan(wlan0));
    desk.ask(Command::SetAutojoin {
        network: home(),
        on: false,
    });
    desk.ask(Command::SetRadio {
        iface: wlan0,
        on: true,
    });
    desk.ask(Command::Scan(wlan0));
    desk.ask(Command::SetAutojoin {
        network: home(),
        on: true,
    });
    desk.ask(Command::SetAutojoin {
        network: office,
        on: false,
    });
    desk.ask(Command::SetPrivate {
        network: home(),
        on: false,
    });
    let mut service = Service::new(WlanAccess::Control);
    let _ = trip(&mut desk, &mut service, BAR);
    assert_eq!(
        service.sent,
        [
            Sent::Radio(true),
            Sent::Scan,
            Sent::Autojoin(home(), true),
            Sent::Autojoin(office, false),
            Sent::Private(home(), false),
            Sent::Networks(wlan0),
        ],
        "each radio's and network's latest, in the order last asked, and the \
         radios' standing read with their listing"
    );
}

#[test]
fn a_join_carries_its_passphrase_once_and_is_followed_to_its_end() {
    let mut desk = Desk::new();
    desk.ask(Command::Join(ask_join(b"correct horse")));
    let mut service = Service::new(WlanAccess::Control);
    let (answer, alert) = trip(&mut desk, &mut service, BAR);
    assert_eq!(
        service.joins,
        [(
            JoinFlags::SAVE.with(JoinFlags::AUTOJOIN),
            b"correct horse".to_vec()
        )]
    );
    assert_eq!(alert, None);
    assert_eq!(answer.radios.unwrap()[0].state, WlanState::Joining);
    assert_eq!(
        desk.following,
        Some(Joined {
            iface: iface("wlan0"),
            network: home(),
            attempt: 1
        })
    );

    service.radio.outcome = JoinOutcome::Failed;
    service.radio.state = WlanState::Idle;
    service.radio.failure = JoinFailure::WrongPassphrase;
    desk.refresh();
    let (_, alert) = trip(&mut desk, &mut service, BAR);
    assert_eq!(
        alert,
        Some(Alert::JoinFailed {
            network: home(),
            failure: JoinFailure::WrongPassphrase
        })
    );
    let alert = alert.unwrap();
    assert_eq!(alert.headline(), "Could not join \u{201c}home\u{201d}");
    assert_eq!(alert.detail(), "The passphrase is not this network's.");
    desk.refresh();
    assert_eq!(trip(&mut desk, &mut service, BAR).1, None, "raised once");
    assert_eq!(desk.following, None);
}

#[test]
fn a_join_that_lands_or_is_superseded_raises_nothing() {
    for (outcome, attempt_moves) in [
        (JoinOutcome::Connected, false),
        (JoinOutcome::Joining, true),
    ] {
        let mut desk = Desk::new();
        desk.ask(Command::Join(ask_join(b"correct horse")));
        let mut service = Service::new(WlanAccess::Control);
        let _ = trip(&mut desk, &mut service, BAR);
        service.radio.outcome = outcome;
        service.radio.state = WlanState::Connected;
        service.radio.link = Some(link());
        if attempt_moves {
            // Another caller's join takes the radio.
            service.radio.attempt += 1;
            service.radio.asked.attempt = service.radio.attempt;
        }
        desk.refresh();
        assert_eq!(trip(&mut desk, &mut service, BAR).1, None);
        assert_eq!(desk.following, None);
    }
}

#[test]
fn a_refused_command_is_answered_but_a_refused_scan_is_not() {
    let mut desk = Desk::new();
    let mut service = Service::new(WlanAccess::Control);
    service.refuse_join = Some(Errno::LengthOutOfRange);
    desk.ask(Command::Join(ask_join(b"short")));
    let (_, alert) = trip(&mut desk, &mut service, BAR);
    assert_eq!(
        alert,
        Some(Alert::Refused {
            asked: Asked::Join(home()),
            error: WlanError::Refused(Errno::LengthOutOfRange)
        })
    );
    assert_eq!(
        alert.unwrap().detail(),
        "The passphrase is not one this network can use."
    );

    service.refuse_forget = Some(Errno::NotFound);
    desk.ask(Command::Forget(home()));
    let (_, alert) = trip(&mut desk, &mut service, BAR);
    assert_eq!(
        alert.map(|alert| alert.headline()),
        Some(alloc::string::String::from(
            "Could not forget \u{201c}home\u{201d}"
        ))
    );

    let mut answer = Answer {
        refused: Some((Asked::Scan, WlanError::Refused(Errno::Busy))),
        joined: None,
        access: Ok(WlanAccess::Control),
        radios: Ok(vec![status("wlan0", true, WlanState::Idle)]),
        networks_of: None,
        networks: Ok(Vec::new()),
        known: Ok(Vec::new()),
        fresh: Fresh::ALL,
    };
    let mut desk = Desk::new();
    desk.refresh();
    let _ = desk.next_job(BAR);
    assert_eq!(desk.landed(&mut answer).next(), None);
}

/// Regression: a trip that did not read what is remembered held nothing as
/// what is remembered, read, so a later trip that asked for it showed none.
#[test]
fn a_listing_a_trip_did_not_read_is_never_held_as_read() {
    let mut desk = Desk::new();
    let mut service = Service::new(WlanAccess::Control);
    let at = WirelessMoves {
        radios: 1,
        networks: 1,
        known: 1,
    };
    desk.moved(Some(at));
    let _ = trip(&mut desk, &mut service, BAR);
    desk.moved(Some(WirelessMoves { radios: 2, ..at }));
    let (answer, _) = trip(&mut desk, &mut service, PANE);
    assert_eq!(answer.known.map(|known| known.len()), Ok(1));
    assert!(service.sent.contains(&Sent::Known), "read, not held");
}

#[test]
fn a_caller_that_may_not_read_is_read_nothing_and_told_why() {
    let mut service = Service::new(WlanAccess::None);
    let mut desk = Desk::new();
    desk.refresh();
    let reads = Reads {
        networks: None,
        known: true,
    };
    let (answer, _) = trip(&mut desk, &mut service, reads);
    let refused = WlanError::Refused(Errno::PermissionDenied);
    assert_eq!(answer.radios, Err(refused));
    assert_eq!(answer.known, Err(refused));
    assert!(
        service.sent.is_empty(),
        "nothing beyond the access is asked"
    );

    service.access = WlanAccess::Read;
    desk.refresh();
    let (answer, _) = trip(&mut desk, &mut service, reads);
    assert_eq!(answer.radios.map(|radios| radios.len()), Ok(1));
    assert_eq!(answer.known.map(|known| known.len()), Ok(1));
}

#[test]
fn a_surface_reads_the_radio_it_names_and_the_remembered_only_when_it_asks() {
    let mut service = Service::new(WlanAccess::Control);
    let mut desk = Desk::new();
    desk.refresh();
    let (answer, _) = trip(&mut desk, &mut service, BAR);
    assert_eq!(answer.known, Ok(Vec::new()));
    assert_eq!(
        answer.networks_of,
        Some(iface("wlan0")),
        "the radio spoken for"
    );
    assert!(!service.sent.contains(&Sent::Known));

    let wlan1 = iface("wlan1");
    desk.refresh();
    let (answer, _) = trip(
        &mut desk,
        &mut service,
        Reads {
            networks: Some(wlan1),
            known: true,
        },
    );
    assert_eq!(answer.networks_of, Some(wlan1));
    assert!(service
        .sent
        .ends_with(&[Sent::Networks(wlan1), Sent::Known]));

    let mut unread = Service::new(WlanAccess::None);
    desk.refresh();
    let (answer, _) = trip(&mut desk, &mut unread, BAR);
    assert_eq!(answer.networks_of, None, "nothing read is of no radio");
}

#[test]
fn the_radio_spoken_for_is_the_one_joined_then_joining_then_on() {
    let off = status("wlan0", false, WlanState::Off);
    let idle = status("wlan1", true, WlanState::Idle);
    let joining = status("wlan2", true, WlanState::Joining);
    let joined = status("wlan3", true, WlanState::Connected);
    assert_eq!(primary(&[]), None);
    assert_eq!(primary(&[off, idle]), Some(&idle));
    assert_eq!(primary(&[off, idle, joining]), Some(&joining));
    assert_eq!(primary(&[joining, joined, idle]), Some(&joined));
    assert_eq!(primary(&[off]), Some(&off));
}

#[test]
fn a_join_whose_radio_went_is_no_longer_followed() {
    let mut desk = Desk::new();
    desk.refresh();
    let _ = desk.next_job(BAR);
    let mut answer = Answer {
        refused: None,
        joined: Some(Joined {
            iface: iface("wlan9"),
            network: home(),
            attempt: 3,
        }),
        access: Ok(WlanAccess::Control),
        radios: Ok(vec![status("wlan0", true, WlanState::Idle)]),
        networks_of: None,
        networks: Ok(Vec::new()),
        known: Ok(Vec::new()),
        fresh: Fresh::ALL,
    };
    assert_eq!(desk.landed(&mut answer).next(), None);
    assert_eq!(desk.following, None);
}

/// Regression: a reading that failed ended the following of a join under
/// way, so its failure was never told.
#[test]
fn a_join_is_followed_through_a_reading_that_failed() {
    let joined = Joined {
        iface: iface("wlan0"),
        network: home(),
        attempt: 3,
    };
    let mut desk = Desk::new();
    desk.refresh();
    let _ = desk.next_job(BAR);
    let mut failed_reading = Answer {
        refused: None,
        joined: Some(joined),
        access: Ok(WlanAccess::Control),
        radios: Err(WlanError::Refused(Errno::Busy)),
        networks_of: None,
        networks: Ok(Vec::new()),
        known: Ok(Vec::new()),
        fresh: Fresh::ALL,
    };
    assert_eq!(desk.landed(&mut failed_reading).next(), None);
    assert_eq!(desk.following, Some(joined));
    desk.refresh();
    let _ = desk.next_job(BAR);
    let mut gone = Answer {
        joined: None,
        radios: Ok(Vec::new()),
        ..failed_reading
    };
    assert_eq!(desk.landed(&mut gone).next(), None);
    assert_eq!(desk.following, None, "a listing without its radio ends it");
}

/// Regression: a refusal in the same trip as a join's failure hid the
/// failure, and the join stopped being followed.
#[test]
fn a_refusal_and_a_failed_join_are_both_told() {
    let mut desk = Desk::new();
    desk.refresh();
    let _ = desk.next_job(BAR);
    let mut failed = status("wlan0", true, WlanState::Idle);
    failed.attempt = 3;
    failed.outcome = JoinOutcome::Failed;
    failed.failure = JoinFailure::WrongPassphrase;
    failed.asked.attempt = 3;
    let failed = reported(failed);
    let mut answer = Answer {
        refused: Some((Asked::Forget(home()), WlanError::Refused(Errno::Busy))),
        joined: Some(Joined {
            iface: iface("wlan0"),
            network: home(),
            attempt: 3,
        }),
        access: Ok(WlanAccess::Control),
        radios: Ok(vec![failed]),
        networks_of: None,
        networks: Ok(Vec::new()),
        known: Ok(Vec::new()),
        fresh: Fresh::ALL,
    };
    let alerts: Vec<Alert> = desk.landed(&mut answer).collect();
    assert_eq!(alerts.len(), 2, "{alerts:?}");
    assert!(matches!(alerts[1], Alert::JoinFailed { .. }));
}

#[test]
fn a_remembered_or_open_network_is_joined_with_nothing_typed() {
    let mut seen = WlanNetworkRecord {
        ssid: Ssid::new(b"home").unwrap(),
        security: SecurityClass::Wpa2Personal,
        signal_dbm: -55,
        quality: 90,
        bands: BandSet::of(Band::Ghz5),
        bss_count: 1,
        known: false,
        connected: false,
    };
    assert!(
        JoinAsk::needing_nothing(iface("wlan0"), &seen).is_none(),
        "a secured network not remembered asks for its passphrase"
    );
    seen.known = true;
    let ask = JoinAsk::needing_nothing(iface("wlan0"), &seen).expect("remembered");
    assert_eq!(ask.network, home());
    assert!(ask.passphrase.is_empty());
    assert!(!ask.remember, "what the machine holds for it stands");
    seen.known = false;
    seen.security = SecurityClass::Open;
    let ask = JoinAsk::needing_nothing(iface("wlan0"), &seen).expect("open");
    assert_eq!(ask.network.family, SecurityFamily::Open);
    assert!(ask.remember);
    seen.security = SecurityClass::Enterprise;
    seen.known = true;
    assert!(JoinAsk::needing_nothing(iface("wlan0"), &seen).is_none());
}

fn seen(name: &[u8], security: SecurityClass) -> WlanNetworkRecord {
    WlanNetworkRecord {
        ssid: Ssid::new(name).unwrap(),
        security,
        signal_dbm: -50,
        quality: 90,
        bands: BandSet::of(Band::Ghz5),
        bss_count: 1,
        known: false,
        connected: false,
    }
}

#[test]
fn a_seen_network_takes_only_a_passphrase_its_security_can_use() {
    let wpa2 = seen(b"home", SecurityClass::Wpa2Personal);
    assert_eq!(
        Wanted::Seen(&wpa2).check("short"),
        Err(Unjoinable::Passphrase),
        "a WPA2 passphrase is at least eight characters"
    );
    assert_eq!(
        Wanted::Seen(&wpa2).check("long enough"),
        Ok((home(), false))
    );
    let corp = seen(b"corp", SecurityClass::Enterprise);
    assert_eq!(
        Wanted::Seen(&corp).check("anything"),
        Err(Unjoinable::Unsupported)
    );
}

#[test]
fn a_network_by_name_is_probed_for_and_its_name_is_checked_first() {
    let named = |name, family| Wanted::Named { name, family };
    let personal = SecurityFamily::Personal;
    assert_eq!(named("", personal).check(""), Err(Unjoinable::NoName));
    let long = "n".repeat(33);
    assert_eq!(
        named(&long, personal).check("x"),
        Err(Unjoinable::NameTooLong)
    );
    assert_eq!(
        named("a\\q", personal).check(""),
        Err(Unjoinable::NameEscape)
    );
    assert_eq!(
        named("a\\xzz", personal).check("x"),
        Err(Unjoinable::NameEscape)
    );
    assert!(Unjoinable::NameEscape.in_name() && !Unjoinable::Passphrase.in_name());
    let spelled = named("a\\\\b\\x41", personal).check("x");
    assert_eq!(
        spelled.map(|(key, _)| key.ssid),
        Ok(Ssid::new(b"a\\bA").unwrap())
    );
    // Either kind of personal network may answer to the name, so any
    // passphrase one of them takes is asked.
    assert_eq!(
        named("hidden", personal).check("x"),
        Ok((network(b"hidden"), true))
    );
    assert_eq!(
        named("hidden", personal).check(""),
        Err(Unjoinable::Passphrase)
    );
    let open = NetworkKey {
        ssid: Ssid::new(b"cafe").unwrap(),
        family: SecurityFamily::Open,
    };
    assert_eq!(
        named("cafe", SecurityFamily::Open).check("typed anyway"),
        Ok((open, true))
    );
}

#[test]
fn a_typed_join_carries_its_passphrase_and_sends_none_to_an_open_network() {
    let wlan0 = iface("wlan0");
    let wpa3 = seen(b"home", SecurityClass::Wpa3Personal);
    let ask = JoinAsk::typed(wlan0, Wanted::Seen(&wpa3), "secret", true).expect("a join");
    assert_eq!(&ask.passphrase[..], b"secret");
    assert!(ask.remember && !ask.hidden);
    assert_eq!(ask.network, home());

    let named = Wanted::Named {
        name: "cafe",
        family: SecurityFamily::Open,
    };
    let ask = JoinAsk::typed(wlan0, named, "typed anyway", false).expect("a join");
    assert!(
        ask.passphrase.is_empty(),
        "an open network is sent no passphrase"
    );
    assert!(ask.hidden && !ask.remember);
    assert!(matches!(
        JoinAsk::typed(wlan0, Wanted::Seen(&wpa3), "", true),
        Err(Unjoinable::Passphrase)
    ));
}

#[test]
fn every_reason_a_join_cannot_be_asked_has_its_own_words() {
    use Unjoinable::{NameEscape, NameTooLong, NoMemory, NoName, Passphrase, Unsupported};
    let reasons = [
        NoName,
        NameTooLong,
        NameEscape,
        Unsupported,
        Passphrase,
        NoMemory,
    ];
    let words: Vec<alloc::string::String> = reasons
        .iter()
        .map(|reason| alloc::format!("{reason}"))
        .collect();
    for (at, word) in words.iter().enumerate() {
        assert!(!words[..at].contains(word), "{word} said twice");
        assert!(
            !word.ends_with('.'),
            "{word} leaves the full stop to its sentence"
        );
    }
    assert_eq!(words[1], "a network's name is at most 32 bytes");
}
