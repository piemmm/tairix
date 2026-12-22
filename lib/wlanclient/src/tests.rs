//! The client against a service in memory: every request decodes as the
//! service would read it, a listing is read whole in one call, and a join's
//! outcome is read from its radio's status.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::reply::{
    encode_page_reply, encode_status_reply, PAGE_HEADER_LEN, STATUS_REPLY_LEN,
};
use tairix_abi::secret::Secret;
use tairix_abi::wlan::{
    encode_access_reply, encode_join_reply, AskedJoin, Band, BandSet, Channel, ChannelWidth,
    IfName, JoinFailure, JoinFlags, JoinOutcome, JoinRequest, NetworkKey, SecurityClass,
    SecurityFamily, Ssid, WlanAccess, WlanInterfaceRecord, WlanKnownRecord, WlanLink,
    WlanNetworkRecord, WlanRequest, WlanState, WlanStatus,
};
use tairix_abi::Errno;

use super::{
    bands_text, channel_text, drawn_network, drawn_status, failure_text, listing_order,
    networks_draw_alike, progress_of, rate_text, security_text, signal_reading, signal_text,
    ssid_mixes_scripts, ssid_parse, ssid_shown, Client, JoinProgress, Standing, Transport,
    WlanError,
};

fn iface() -> IfName {
    let mut name = [0u8; IF_NAME_LEN];
    name[..5].copy_from_slice(b"wlan0");
    name
}

fn network(name: &[u8]) -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(name).unwrap(),
        family: SecurityFamily::Personal,
    }
}

fn link() -> WlanLink {
    WlanLink {
        network: network(b"home"),
        security: SecurityClass::Wpa3Personal,
        bssid: MacAddress::new([2, 0, 0, 0, 0, 1]),
        channel: Channel::new(Band::Ghz5, 36).unwrap(),
        width: ChannelWidth::Mhz80,
        signal_dbm: -55,
        quality: 90,
        tx_rate_kbps: 400_000,
        private: true,
        address: MacAddress::new([6, 1, 2, 3, 4, 5]),
        since_ns: 1,
    }
}

fn status(attempt: u32, outcome: JoinOutcome, failure: JoinFailure) -> WlanStatus {
    WlanStatus {
        iface: iface(),
        radio: true,
        state: WlanState::Connected,
        attempt,
        outcome,
        failure,
        failure_code: 23,
        link: (outcome == JoinOutcome::Connected).then(link),
        scans: 2,
        asked: AskedJoin {
            attempt,
            outcome,
            failure,
            code: 23,
        },
    }
}

/// A service in memory holding `known` networks, refusing with `refuse`,
/// the kernel refusing to reach it with `unreachable`, and answering a status
/// out of shape when `garbled`.
struct Service {
    known: Vec<WlanKnownRecord>,
    refuse: Option<Errno>,
    unreachable: Option<Errno>,
    garbled: bool,
    calls: Vec<Vec<u8>>,
}

impl Service {
    fn new(known: usize) -> Self {
        let known = (0..known)
            .map(|at| WlanKnownRecord {
                network: network(alloc::format!("net{at}").as_bytes()),
                autojoin: true,
                hidden: false,
                private: true,
            })
            .collect();
        Self {
            known,
            refuse: None,
            unreachable: None,
            garbled: false,
            calls: Vec::new(),
        }
    }
}

impl Transport for &mut Service {
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno> {
        self.calls.push(request.to_vec());
        let written = |frame: &[u8], reply: &mut [u8]| {
            reply[..frame.len()].copy_from_slice(frame);
            frame.len()
        };
        if let Some(errno) = self.unreachable {
            return Err(errno);
        }
        if let Some(errno) = self.refuse {
            return Ok(written(&encode_status_reply(Err(errno)), reply));
        }
        if self.garbled {
            // A status word of success over a payload cut short.
            return Ok(written(&encode_status_reply(Ok(())), reply));
        }
        Ok(
            match WlanRequest::decode(request).expect("the client sends what the service reads") {
                WlanRequest::Access => written(&encode_access_reply(WlanAccess::Read), reply),
                WlanRequest::Known => {
                    let records: Vec<[u8; WlanKnownRecord::WIRE_LEN]> = self
                        .known
                        .iter()
                        .map(WlanKnownRecord::to_le_bytes)
                        .collect();
                    listing_reply(&records, reply)
                }
                WlanRequest::Interfaces => {
                    let record = WlanInterfaceRecord {
                        status: WlanStatus {
                            iface: iface(),
                            radio: true,
                            state: WlanState::Idle,
                            attempt: 0,
                            outcome: JoinOutcome::None,
                            failure: JoinFailure::None,
                            failure_code: 0,
                            link: None,
                            scans: 0,
                            asked: tairix_abi::wlan::AskedJoin::NONE,
                        },
                        bands: BandSet::of(Band::Ghz2_4),
                        permanent: MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]),
                    };
                    listing_reply(&[record.to_le_bytes()], reply)
                }
                WlanRequest::Networks { .. } => {
                    let record = WlanNetworkRecord {
                        ssid: Ssid::new(b"cafe").unwrap(),
                        security: SecurityClass::Open,
                        signal_dbm: -70,
                        quality: 60,
                        bands: BandSet::of(Band::Ghz2_4),
                        bss_count: 1,
                        known: false,
                        connected: false,
                    };
                    listing_reply(&[record.to_le_bytes()], reply)
                }
                WlanRequest::Join(join) => {
                    assert_eq!(join.passphrase.expose(), "correct horse");
                    written(&encode_join_reply(Ok(9)), reply)
                }
                WlanRequest::Status { .. } => written(
                    &status(9, JoinOutcome::Connected, JoinFailure::None).encode_reply(),
                    reply,
                ),
                WlanRequest::Scan { .. }
                | WlanRequest::Disconnect { .. }
                | WlanRequest::Forget { .. }
                | WlanRequest::SetAutojoin { .. }
                | WlanRequest::SetPrivate { .. }
                | WlanRequest::SetRadio { .. } => written(&encode_status_reply(Ok(())), reply),
            },
        )
    }
}

/// A listing's one reply as a service that may lie about its count writes
/// it: the count of `records`, and as many of them as `reply` has room for.
fn listing_reply<const N: usize>(records: &[[u8; N]], reply: &mut [u8]) -> usize {
    let room = (reply.len() - STATUS_REPLY_LEN - PAGE_HEADER_LEN) / N;
    let len = encode_page_reply(&records[..records.len().min(room)], u16::MAX, reply).unwrap();
    let count = u16::try_from(records.len()).unwrap();
    reply[STATUS_REPLY_LEN..STATUS_REPLY_LEN + 2].copy_from_slice(&count.to_le_bytes());
    len
}

#[test]
fn a_listing_is_read_whole_in_one_call() {
    for count in [0, 1, 31, 32, 33, 100, 256] {
        let mut service = Service::new(count);
        let known = Client::new(&mut service).known().unwrap();
        assert_eq!(known.len(), count);
        assert_eq!(known, service.known);
        assert_eq!(service.calls.len(), 1, "{count} records");
    }
}

#[test]
fn listings_are_answered_into_one_buffer_kept_between_calls() {
    let mut service = Service::new(100);
    let mut client = Client::new(&mut service);
    assert_eq!(client.known().expect("first").len(), 100);
    let kept = client.reply.as_ptr();
    assert_eq!(client.known().expect("second").len(), 100);
    assert_eq!(client.reply.as_ptr(), kept, "no buffer per call");
}

#[test]
fn a_listing_longer_than_the_service_can_hold_is_refused() {
    let mut service = Service::new(300);
    assert_eq!(Client::new(&mut service).known(), Err(WlanError::Malformed));
}

#[test]
fn every_request_reaches_the_service_as_it_reads_it() {
    let mut service = Service::new(0);
    let mut client = Client::new(&mut service);
    assert_eq!(client.access(), Ok(WlanAccess::Read));
    assert_eq!(client.interfaces().unwrap().len(), 1);
    assert_eq!(client.networks(iface()).unwrap().len(), 1);
    assert_eq!(client.status(iface()).unwrap().attempt, 9);
    client.scan(iface()).unwrap();
    client.disconnect(iface()).unwrap();
    client.forget(network(b"home")).unwrap();
    client.set_autojoin(network(b"home"), false).unwrap();
    client.set_private(network(b"home"), true).unwrap();
    client.set_radio(iface(), false).unwrap();
    let join = JoinRequest {
        iface: iface(),
        network: network(b"home"),
        flags: JoinFlags::SAVE,
        passphrase: Secret::new("correct horse"),
    };
    assert_eq!(client.join(&join), Ok(9));
    assert_eq!(
        client.progress(iface(), 9),
        Ok(JoinProgress::Connected(link()))
    );
}

#[test]
fn a_refusal_arrives_as_the_service_chose_it() {
    let mut service = Service::new(0);
    service.refuse = Some(Errno::PermissionDenied);
    let mut client = Client::new(&mut service);
    let refused = WlanError::Refused(Errno::PermissionDenied);
    assert_eq!(client.scan(iface()), Err(refused));
    assert_eq!(client.status(iface()).err(), Some(refused));
    assert_eq!(client.known(), Err(refused));
}

#[test]
fn a_service_out_of_reach_or_out_of_shape_is_told_apart_from_a_refusal() {
    let mut service = Service::new(0);
    service.unreachable = Some(Errno::NotFound);
    assert_eq!(
        Client::new(&mut service).scan(iface()),
        Err(WlanError::Unreachable(Errno::NotFound))
    );
    let mut service = Service::new(0);
    service.garbled = true;
    let mut client = Client::new(&mut service);
    assert_eq!(client.status(iface()).err(), Some(WlanError::Malformed));
    assert_eq!(client.known(), Err(WlanError::Malformed));
    assert_eq!(
        client.scan(iface()),
        Ok(()),
        "a status alone is a whole answer"
    );
}

#[test]
fn every_error_has_its_own_words_for_a_sentence_to_hold() {
    use alloc::string::ToString;

    let errors = [
        WlanError::Unreachable(Errno::NotFound),
        WlanError::Unreachable(Errno::TimedOut),
        WlanError::Unreachable(Errno::BrokenPipe),
        WlanError::Refused(Errno::PermissionDenied),
        WlanError::Refused(Errno::ReadOnly),
        WlanError::Refused(Errno::NotFound),
        WlanError::Refused(Errno::DeviceOffline),
        WlanError::Refused(Errno::DeviceFault),
        WlanError::Refused(Errno::LengthOutOfRange),
        WlanError::Refused(Errno::OutOfRange),
        WlanError::Refused(Errno::NoSpace),
        WlanError::Refused(Errno::Busy),
        WlanError::Refused(Errno::Interrupted),
        WlanError::Malformed,
    ];
    let words: Vec<_> = errors.iter().map(ToString::to_string).collect();
    for (at, said) in words.iter().enumerate() {
        assert!(!said.ends_with('.'), "{said}");
        assert!(!words[at + 1..].contains(said), "{said} twice");
    }
    assert!(words[0].contains("not running"));
    assert_eq!(WlanError::Malformed.errno(), Errno::BadMagic);
    assert_eq!(
        WlanError::Unreachable(Errno::TimedOut).errno(),
        Errno::TimedOut
    );
}

/// Regression: the radio joined on its own as soon as the join asked for
/// failed, and the failure read as superseded, so it was never told.
#[test]
fn a_join_asked_for_stands_as_it_ended_however_the_radio_moved_on() {
    let mut moved_on = status(5, JoinOutcome::Joining, JoinFailure::None);
    moved_on.asked = AskedJoin {
        attempt: 4,
        outcome: JoinOutcome::Failed,
        failure: JoinFailure::WrongPassphrase,
        code: 15,
    };
    assert_eq!(
        progress_of(&moved_on, 4),
        JoinProgress::Failed {
            failure: JoinFailure::WrongPassphrase,
            code: 15
        }
    );
    moved_on.asked.outcome = JoinOutcome::Connected;
    assert_eq!(
        progress_of(&moved_on, 4),
        JoinProgress::Superseded,
        "it joined, and the radio has since left it"
    );
    assert_eq!(progress_of(&moved_on, 3), JoinProgress::Superseded);
}

#[test]
fn a_join_stands_as_its_radios_status_says() {
    assert_eq!(
        progress_of(&status(4, JoinOutcome::Joining, JoinFailure::None), 4),
        JoinProgress::Joining
    );
    assert_eq!(
        progress_of(
            &status(4, JoinOutcome::Failed, JoinFailure::WrongPassphrase),
            4
        ),
        JoinProgress::Failed {
            failure: JoinFailure::WrongPassphrase,
            code: 23
        }
    );
    assert_eq!(
        progress_of(&status(4, JoinOutcome::Failed, JoinFailure::Superseded), 4),
        JoinProgress::Superseded
    );
    assert_eq!(
        progress_of(&status(5, JoinOutcome::Connected, JoinFailure::None), 4),
        JoinProgress::Superseded,
        "a later join took its place"
    );
}

#[test]
fn every_failure_has_its_own_words() {
    let failures = [
        JoinFailure::WrongPassphrase,
        JoinFailure::NotFound,
        JoinFailure::Refused,
        JoinFailure::NoAnswer,
        JoinFailure::Unsupported,
        JoinFailure::DeviceFault,
        JoinFailure::Superseded,
        JoinFailure::Lost,
        JoinFailure::SecurityCheck,
    ];
    for (at, failure) in failures.iter().enumerate() {
        assert!(!failure_text(*failure).ends_with('.'), "{failure:?}");
        for other in &failures[at + 1..] {
            assert_ne!(failure_text(*failure), failure_text(*other));
        }
    }
}

#[test]
fn a_network_name_is_shown_so_it_cannot_act_and_reads_back_exactly() {
    let shown = |octets: &[u8]| ssid_shown(&Ssid::new(octets).unwrap());
    assert_eq!(shown(b"home"), "home");
    assert_eq!(shown("Café".as_bytes()), "Café");
    assert_eq!(shown(b"a\\b"), "a\\\\b");
    assert_eq!(shown(b"bad\x1b[2J"), "bad\\x1b[2J");
    assert_eq!(shown(&[0xe9, b'!']), "\\xe9!", "a byte that is not text");
    assert_eq!(
        shown("x\u{202e}y".as_bytes()),
        "x\\xe2\\x80\\xaey",
        "a character that reorders the text around it"
    );
    for octets in [
        &b""[..],
        b"home",
        b"a\\b\\",
        &[0xff, 0, b'\\', b'x', b'4', b'1'],
        "日本の\u{200b}ネット".as_bytes(),
        &[b'x'; 32],
    ] {
        let ssid = Ssid::new(octets).unwrap();
        assert_eq!(ssid_parse(&ssid_shown(&ssid)), Ok(ssid), "{octets:?}");
    }
    assert_eq!(ssid_parse("a\\q"), Err(Errno::OutOfRange));
    assert_eq!(ssid_parse("a\\x4"), Err(Errno::OutOfRange));
    assert_eq!(ssid_parse("a\\xzz"), Err(Errno::OutOfRange));
    assert_eq!(ssid_parse(&"x".repeat(33)), Err(Errno::LengthOutOfRange));
}

/// Regression: a name's leading or trailing spaces were shown bare, so
/// \u{201c}home \u{201d} passed for \u{201c}home\u{201d}.
#[test]
fn a_name_s_edge_whitespace_is_shown_escaped_and_reads_back() {
    let shown = |octets: &[u8]| ssid_shown(&Ssid::new(octets).unwrap());
    assert_eq!(shown(b"home "), "home\\x20");
    assert_eq!(shown(b" home"), "\\x20home");
    assert_eq!(shown(b"my home"), "my home", "a space within is text");
    assert_eq!(shown("home\u{a0}".as_bytes()), "home\\xc2\\xa0");
    assert_eq!(shown(b"  "), "\\x20\\x20");
    assert_eq!(shown(&[b' ', 0xff, b' ']), "\\x20\\xff\\x20");
    for octets in [&b"home "[..], b" a b ", b"\t", &[b' ', 0xff, b' ']] {
        let ssid = Ssid::new(octets).unwrap();
        assert_eq!(ssid_parse(&ssid_shown(&ssid)), Ok(ssid), "{octets:?}");
    }
}

/// Regression: a blank other than the space was shown bare within a name, so
/// \u{201c}Home\u{a0}WiFi\u{201d} passed for \u{201c}Home WiFi\u{201d}.
#[test]
fn a_blank_that_is_not_the_space_is_shown_escaped_wherever_it_stands() {
    let shown = |text: &str| ssid_shown(&Ssid::new(text.as_bytes()).unwrap());
    assert_eq!(shown("Home WiFi"), "Home WiFi");
    assert_eq!(shown("Home\u{a0}WiFi"), "Home\\xc2\\xa0WiFi");
    assert_eq!(shown("Home\u{3000}WiFi"), "Home\\xe3\\x80\\x80WiFi");
    assert_eq!(shown("Home\u{202f}WiFi"), "Home\\xe2\\x80\\xafWiFi");
    assert_eq!(shown("Home\u{2800}WiFi"), "Home\\xe2\\xa0\\x80WiFi");
    for text in ["Home\u{a0}WiFi", "a\u{2007}b", "\u{2800}"] {
        let ssid = Ssid::new(text.as_bytes()).unwrap();
        assert_eq!(ssid_parse(&ssid_shown(&ssid)), Ok(ssid), "{text:?}");
    }
}

#[test]
fn a_name_mixing_scripts_is_flagged() {
    let mixes = |name: &str| ssid_mixes_scripts(&Ssid::new(name.as_bytes()).unwrap());
    assert!(mixes("h\u{043e}me"), "a Cyrillic o");
    assert!(!mixes("home"));
    assert!(!mixes("Caf\u{e9}"));
    assert!(!ssid_mixes_scripts(&Ssid::new(&[0xff, b'a']).unwrap()));
}

#[test]
fn a_radio_s_standing_is_worded_once_for_every_surface() {
    let home = Ssid::new(b"home").unwrap();
    let mut joined = status(1, JoinOutcome::Connected, JoinFailure::None);
    joined.state = WlanState::Connected;
    joined.link = Some(WlanLink {
        network: NetworkKey {
            ssid: home,
            family: SecurityFamily::Personal,
        },
        ..link()
    });
    let mut joining = WlanStatus {
        state: WlanState::Joining,
        ..joined
    };
    let mut off = joined;
    off.radio = false;
    let leaving = WlanStatus {
        state: WlanState::Disconnecting,
        ..joined
    };
    let idle = WlanStatus {
        state: WlanState::Idle,
        link: None,
        ..joined
    };
    let shown = |status: &WlanStatus| alloc::format!("{}", Standing::of(status));
    assert_eq!(shown(&off), "Off");
    assert_eq!(shown(&idle), "Not connected");
    assert_eq!(shown(&joined), "Connected to \u{201c}home\u{201d}");
    assert_eq!(shown(&joining), "Joining \u{201c}home\u{201d}\u{2026}");
    joining.link = None;
    assert_eq!(shown(&joining), "Joining\u{2026}");
    assert_eq!(shown(&leaving), "Disconnecting\u{2026}");
    assert!(Standing::of(&joined).joined() && Standing::of(&joining).joined());
    assert!(!Standing::of(&leaving).joined() && !Standing::of(&off).joined());
}

#[test]
fn a_network_is_worded_for_a_person_once() {
    use SecurityClass::{
        Enterprise, Open, Unsupported, Wpa2Personal, Wpa3Personal, Wpa3Transition,
    };
    let classes = [
        Open,
        Wpa2Personal,
        Wpa3Personal,
        Wpa3Transition,
        Enterprise,
        Unsupported,
    ];
    let words: Vec<&str> = classes.iter().map(|class| security_text(*class)).collect();
    for (at, word) in words.iter().enumerate() {
        assert!(!words[..at].contains(word), "{word} said twice");
    }
    for (quality, word) in [
        (0, "Weak"),
        (24, "Weak"),
        (25, "Fair"),
        (50, "Good"),
        (100, "Excellent"),
    ] {
        assert_eq!(signal_text(quality), word, "quality {quality}");
    }
    assert_eq!(signal_reading(78), "Excellent (78%)");
    let channel = |band, number| Channel::new(band, number).expect("a channel");
    assert_eq!(channel_text(channel(Band::Ghz2_4, 6)), "6 (2.4 GHz)");
    assert_eq!(channel_text(channel(Band::Ghz5, 36)), "36 (5 GHz)");
    assert_eq!(rate_text(866_700), "866.7 Mbit/s");
    assert_eq!(rate_text(54_000), "54.0 Mbit/s");
    assert_eq!(rate_text(999), "0.9 Mbit/s");
}

#[test]
fn bands_are_listed_lowest_first_as_one_phrase() {
    let set = |bands: &[Band]| {
        bands
            .iter()
            .fold(BandSet::EMPTY, |set, band| set.with(*band))
    };
    assert_eq!(bands_text(set(&[])), "");
    assert_eq!(bands_text(set(&[Band::Ghz6])), "6 GHz");
    assert_eq!(
        bands_text(set(&[Band::Ghz5, Band::Ghz2_4])),
        "2.4 and 5 GHz"
    );
    assert_eq!(
        bands_text(set(&[Band::Ghz2_4, Band::Ghz5, Band::Ghz6])),
        "2.4, 5 and 6 GHz"
    );
}

#[test]
fn networks_are_listed_joined_then_remembered_then_joinable_then_the_rest() {
    let seen = |name: &[u8], security, quality, known, connected| WlanNetworkRecord {
        ssid: Ssid::new(name).expect("a name"),
        security,
        signal_dbm: -60,
        quality,
        bands: BandSet::of(Band::Ghz2_4),
        bss_count: 1,
        known,
        connected,
    };
    let networks = [
        seen(b"weak", SecurityClass::Open, 10, false, false),
        seen(b"", SecurityClass::Wpa2Personal, 99, false, false),
        seen(b"corp", SecurityClass::Enterprise, 90, false, false),
        seen(b"strong", SecurityClass::Wpa2Personal, 80, false, false),
        seen(b"home", SecurityClass::Wpa3Personal, 20, true, true),
        seen(b"cafe", SecurityClass::Open, 30, true, false),
        seen(
            b"also-strong",
            SecurityClass::Wpa2Personal,
            80,
            false,
            false,
        ),
        seen(b"bright", SecurityClass::Wpa2Personal, 95, false, false),
    ];
    let names: Vec<String> = listing_order(&networks)
        .iter()
        .map(|network| ssid_shown(&network.ssid))
        .collect();
    assert_eq!(
        names,
        [
            "home",
            "cafe",
            "also-strong",
            "bright",
            "strong",
            "weak",
            "corp"
        ],
        "a hidden name is joined by name, not listed, and strength within one bar is no order"
    );
}

/// Regression: a reading that moved only what no surface draws — a signal in
/// dBm, a quality within its bar, the access points counted, when the link
/// was joined — rebuilt every row as though something had moved.
#[test]
fn only_what_a_surface_draws_moves_a_reading() {
    let around = |quality: u8, signal_dbm: i8, bss_count: u8| WlanNetworkRecord {
        ssid: Ssid::new(b"cafe").unwrap(),
        security: SecurityClass::Open,
        signal_dbm,
        quality,
        bands: BandSet::of(Band::Ghz2_4),
        bss_count,
        known: false,
        connected: false,
    };
    let held = Ok(vec![around(60, -70, 1)]);
    assert!(networks_draw_alike(&held, &Ok(vec![around(70, -65, 3)])));
    assert!(
        !networks_draw_alike(&held, &Ok(vec![around(80, -60, 1)])),
        "a bar more is drawn"
    );
    assert!(!networks_draw_alike(&held, &Ok(Vec::new())));
    assert!(!networks_draw_alike(
        &held,
        &Err(WlanError::Unreachable(Errno::TimedOut))
    ));
    assert_eq!(
        drawn_network(&around(74, -60, 2)).quality,
        50,
        "its bar's floor"
    );

    let joined = status(1, JoinOutcome::Connected, JoinFailure::None);
    let mut moved = joined;
    if let Some(link) = moved.link.as_mut() {
        link.signal_dbm -= 3;
        link.since_ns += 1_000;
    }
    assert_eq!(drawn_status(&joined), drawn_status(&moved));
    if let Some(link) = moved.link.as_mut() {
        link.quality -= 1;
    }
    assert_ne!(
        drawn_status(&joined),
        drawn_status(&moved),
        "the link's quality is drawn as a percentage"
    );
}
