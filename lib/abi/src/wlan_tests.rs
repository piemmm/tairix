//! The Wi-Fi vocabulary and `wlan-v1`: round trips and the fail-closed matrix.

extern crate alloc;

use alloc::format;

use super::{
    decode_access_reply, decode_join_reply, encode_access_reply, encode_join_reply,
    is_psk_passphrase, is_raw_psk, Akm, AkmSet, Band, BandSet, Channel, ChannelWidth, Cipher,
    CipherSet, JoinFailure, JoinFlags, JoinOutcome, JoinRequest, Listing, NetworkKey,
    SecurityClass, SecurityFamily, Ssid, WlanAccess, WlanInterfaceRecord, WlanKnownRecord,
    WlanLink, WlanNetworkRecord, WlanRequest, WlanState, WlanStatus, ACCESS_REPLY_LEN,
    PASSPHRASE_MAX, STATUS_RECORD_LEN, WLAN_MAX_REPLY, WLAN_REQUEST_LEN, WLAN_STATUS_REPLY_LEN,
};
use crate::driver::net::MacAddress;
use crate::net_ipc::IF_NAME_LEN;
use crate::secret::Secret;
use crate::Errno;

fn name(text: &str) -> [u8; IF_NAME_LEN] {
    let mut out = [0u8; IF_NAME_LEN];
    out[..text.len()].copy_from_slice(text.as_bytes());
    out
}

fn home() -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(b"home").unwrap(),
        family: SecurityFamily::Personal,
    }
}

fn round_trip(request: WlanRequest<'_>) {
    let mut frame = [0u8; WLAN_REQUEST_LEN];
    assert_eq!(request.encode(&mut frame), Ok(WLAN_REQUEST_LEN));
    assert_eq!(WlanRequest::decode(&frame), Ok(request));
}

#[test]
fn every_request_round_trips() {
    let wlan0 = name("wlan0");
    round_trip(WlanRequest::Access);
    round_trip(WlanRequest::Interfaces);
    round_trip(WlanRequest::Status { iface: wlan0 });
    round_trip(WlanRequest::Scan { iface: wlan0 });
    round_trip(WlanRequest::Networks { iface: wlan0 });
    round_trip(WlanRequest::Join(JoinRequest {
        iface: wlan0,
        network: home(),
        flags: JoinFlags::HIDDEN
            .with(JoinFlags::SAVE)
            .with(JoinFlags::PRIVATE),
        passphrase: Secret::new("correct horse"),
    }));
    round_trip(WlanRequest::Join(JoinRequest {
        iface: wlan0,
        network: NetworkKey {
            ssid: Ssid::new(b"cafe").unwrap(),
            family: SecurityFamily::Open,
        },
        flags: JoinFlags::empty(),
        passphrase: Secret::new(""),
    }));
    round_trip(WlanRequest::Disconnect { iface: wlan0 });
    round_trip(WlanRequest::Known);
    round_trip(WlanRequest::Forget { network: home() });
    round_trip(WlanRequest::SetAutojoin {
        network: home(),
        on: true,
    });
    round_trip(WlanRequest::SetPrivate {
        network: home(),
        on: false,
    });
    round_trip(WlanRequest::SetRadio {
        iface: wlan0,
        on: true,
    });
}

fn encoded(request: WlanRequest<'_>) -> [u8; WLAN_REQUEST_LEN] {
    let mut frame = [0u8; WLAN_REQUEST_LEN];
    request.encode(&mut frame).unwrap();
    frame
}

#[test]
fn a_frame_of_another_shape_is_refused() {
    let frame = encoded(WlanRequest::Status {
        iface: name("wlan0"),
    });
    assert_eq!(
        WlanRequest::decode(&frame[..WLAN_REQUEST_LEN - 1]),
        Err(Errno::LengthOutOfRange)
    );
    let mut long = [0u8; WLAN_REQUEST_LEN + 1];
    long[..WLAN_REQUEST_LEN].copy_from_slice(&frame);
    assert_eq!(WlanRequest::decode(&long), Err(Errno::LengthOutOfRange));
    let mut bad = frame;
    bad[0] ^= 1;
    assert_eq!(WlanRequest::decode(&bad), Err(Errno::BadMagic));
    let mut bad = frame;
    bad[4] = 2;
    assert_eq!(WlanRequest::decode(&bad), Err(Errno::AbiVersionUnsupported));
    let mut bad = frame;
    bad[6] = 99;
    assert_eq!(WlanRequest::decode(&bad), Err(Errno::OutOfRange));
    let mut bad = frame;
    bad[59] = 1;
    assert_eq!(WlanRequest::decode(&bad), Err(Errno::OutOfRange));
}

#[test]
fn a_field_the_operation_does_not_use_must_be_zero() {
    let status = encoded(WlanRequest::Status {
        iface: name("wlan0"),
    });
    for offset in [24, 56, 57, 58, 60, 61, 62, WLAN_REQUEST_LEN - 1] {
        let mut bad = status;
        bad[offset] = 1;
        assert_eq!(
            WlanRequest::decode(&bad),
            Err(Errno::OutOfRange),
            "offset {offset}"
        );
    }
    for listing in [WlanRequest::Interfaces, WlanRequest::Known] {
        let mut bad = encoded(listing);
        bad[8] = b'w';
        assert_eq!(WlanRequest::decode(&bad), Err(Errno::OutOfRange));
    }
    let mut bad = encoded(WlanRequest::Networks {
        iface: name("wlan0"),
    });
    bad[60] = 1;
    assert_eq!(
        WlanRequest::decode(&bad),
        Err(Errno::OutOfRange),
        "a listing names no page"
    );
}

#[test]
fn asking_what_one_may_do_carries_nothing_else() {
    let access = encoded(WlanRequest::Access);
    for offset in [8, 24, 57, 58, 60, 62, WLAN_REQUEST_LEN - 1] {
        let mut bad = access;
        bad[offset] = 1;
        assert_eq!(
            WlanRequest::decode(&bad),
            Err(Errno::OutOfRange),
            "offset {offset}"
        );
    }
}

#[test]
fn the_access_reply_carries_the_access_or_the_refusal() {
    for access in [WlanAccess::None, WlanAccess::Read, WlanAccess::Control] {
        assert_eq!(
            decode_access_reply(&encode_access_reply(access)),
            Ok(access)
        );
    }
    let mut unknown = encode_access_reply(WlanAccess::Control);
    unknown[ACCESS_REPLY_LEN - 4] = 3;
    assert_eq!(decode_access_reply(&unknown), Err(Errno::OutOfRange));
    let mut dirty = encode_access_reply(WlanAccess::Read);
    dirty[ACCESS_REPLY_LEN - 1] = 1;
    assert_eq!(decode_access_reply(&dirty), Err(Errno::OutOfRange));
    assert_eq!(
        decode_access_reply(&encode_join_reply(Err(Errno::Busy))),
        Err(Errno::Busy)
    );
    assert_eq!(
        decode_access_reply(&[0u8; ACCESS_REPLY_LEN - 1]),
        Err(Errno::BufferTooSmall)
    );
}

#[test]
fn access_admits_what_it_reaches_and_says_why_it_does_not() {
    use WlanAccess::{Control, None, Read};
    for (held, needed, admitted) in [
        (Control, Control, Ok(())),
        (Control, Read, Ok(())),
        (Read, Read, Ok(())),
        (Read, None, Ok(())),
        (None, None, Ok(())),
        (Read, Control, Err(Errno::ReadOnly)),
        (None, Read, Err(Errno::PermissionDenied)),
        (None, Control, Err(Errno::PermissionDenied)),
    ] {
        assert_eq!(held.admits(needed), admitted, "{held:?} for {needed:?}");
    }
}

#[test]
fn a_join_passphrase_is_bounded_and_text() {
    let mut frame = encoded(WlanRequest::Join(JoinRequest {
        iface: name("wlan0"),
        network: home(),
        flags: JoinFlags::SAVE
            .with(JoinFlags::AUTOJOIN)
            .with(JoinFlags::PRIVATE),
        passphrase: Secret::new("abcdefgh"),
    }));
    let mut long = frame;
    long[60..62].copy_from_slice(&u16::try_from(PASSPHRASE_MAX + 1).unwrap().to_le_bytes());
    assert_eq!(WlanRequest::decode(&long), Err(Errno::LengthOutOfRange));
    let mut not_text = frame;
    not_text[62] = 0xff;
    assert_eq!(WlanRequest::decode(&not_text), Err(Errno::OutOfRange));
    let mut smuggled = frame;
    smuggled[62 + 8] = b'x';
    assert_eq!(WlanRequest::decode(&smuggled), Err(Errno::OutOfRange));
    frame[58] |= 0x80;
    assert_eq!(WlanRequest::decode(&frame), Err(Errno::OutOfRange));

    let too_long = "x".repeat(PASSPHRASE_MAX + 1);
    let mut out = [0u8; WLAN_REQUEST_LEN];
    let request = WlanRequest::Join(JoinRequest {
        iface: name("wlan0"),
        network: home(),
        flags: JoinFlags::empty(),
        passphrase: Secret::new(&too_long),
    });
    assert_eq!(request.encode(&mut out), Err(Errno::LengthOutOfRange));
}

#[test]
fn a_join_never_shows_its_passphrase() {
    let request = WlanRequest::Join(JoinRequest {
        iface: name("wlan0"),
        network: home(),
        flags: JoinFlags::empty(),
        passphrase: Secret::new("hunter22"),
    });
    assert!(!format!("{request:?}").contains("hunter22"));
}

#[test]
fn names_families_and_flags_are_checked() {
    let mut out = [0u8; WLAN_REQUEST_LEN];
    assert_eq!(
        WlanRequest::Status {
            iface: name("WLAN0")
        }
        .encode(&mut out),
        Err(Errno::OutOfRange)
    );
    let mut bad = encoded(WlanRequest::Forget { network: home() });
    bad[57] = 7;
    assert_eq!(WlanRequest::decode(&bad), Err(Errno::OutOfRange));
    let mut bad = encoded(WlanRequest::SetRadio {
        iface: name("wlan0"),
        on: true,
    });
    bad[58] = 2;
    assert_eq!(WlanRequest::decode(&bad), Err(Errno::OutOfRange));
    let mut bad = encoded(WlanRequest::Forget { network: home() });
    bad[24] = 33;
    assert_eq!(WlanRequest::decode(&bad), Err(Errno::LengthOutOfRange));
    assert_eq!(
        WlanRequest::Status {
            iface: name("wlan0")
        }
        .encode(&mut out[..10]),
        Err(Errno::BufferTooSmall)
    );
}

#[test]
fn the_join_reply_carries_the_attempt_or_the_refusal() {
    assert_eq!(decode_join_reply(&encode_join_reply(Ok(7))), Ok(7));
    assert_eq!(
        decode_join_reply(&encode_join_reply(Err(Errno::PermissionDenied))),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(decode_join_reply(&[0u8; 3]), Err(Errno::BufferTooSmall));
}

fn link() -> WlanLink {
    WlanLink {
        network: home(),
        security: SecurityClass::Wpa3Transition,
        bssid: MacAddress::new([2, 0, 0, 0, 0, 9]),
        channel: Channel::new(Band::Ghz5, 36).unwrap(),
        width: ChannelWidth::Mhz80,
        signal_dbm: -57,
        quality: 72,
        tx_rate_kbps: 866_700,
        private: true,
        address: MacAddress::new([0x06, 1, 2, 3, 4, 5]),
        since_ns: 123_456_789,
    }
}

#[test]
fn a_status_round_trips_with_and_without_a_link() {
    let connected = WlanStatus {
        iface: name("wlan0"),
        radio: true,
        state: WlanState::Connected,
        attempt: 3,
        outcome: JoinOutcome::Connected,
        failure: JoinFailure::None,
        failure_code: 0,
        link: Some(link()),
        scans: 4,
        asked: crate::wlan::AskedJoin::NONE,
    };
    assert_eq!(
        WlanStatus::decode_reply(&connected.encode_reply()),
        Ok(connected)
    );
    let failed = WlanStatus {
        iface: name("wlan0"),
        radio: true,
        state: WlanState::Idle,
        attempt: 4,
        outcome: JoinOutcome::Failed,
        failure: JoinFailure::Refused,
        failure_code: 17,
        link: None,
        scans: 4,
        asked: crate::wlan::AskedJoin::NONE,
    };
    assert_eq!(WlanStatus::decode_reply(&failed.encode_reply()), Ok(failed));
    assert_eq!(
        WlanStatus::decode_reply(&WlanStatus::encode_refusal(Errno::NotFound)),
        Err(Errno::NotFound)
    );
}

#[test]
fn a_status_with_dirty_or_invalid_bytes_is_refused() {
    let status = WlanStatus {
        iface: name("wlan0"),
        radio: false,
        state: WlanState::Off,
        attempt: 0,
        outcome: JoinOutcome::None,
        failure: JoinFailure::None,
        failure_code: 0,
        link: None,
        scans: 4,
        asked: crate::wlan::AskedJoin::NONE,
    };
    let frame = status.encode_reply();
    for offset in [4 + 23, 4 + 40, 4 + 95] {
        let mut bad = frame;
        bad[offset] = 1;
        assert_eq!(
            WlanStatus::decode_reply(&bad),
            Err(Errno::OutOfRange),
            "{offset}"
        );
    }
    let mut bad = frame;
    bad[4 + 17] = 9;
    assert_eq!(WlanStatus::decode_reply(&bad), Err(Errno::OutOfRange));
    assert_eq!(
        WlanStatus::decode_reply(&frame[..WLAN_STATUS_REPLY_LEN - 1]),
        Err(Errno::BufferTooSmall)
    );
    let mut with_link = WlanStatus {
        link: Some(link()),
        ..status
    }
    .encode_reply();
    with_link[4 + 72] = 101;
    assert_eq!(WlanStatus::decode_reply(&with_link), Err(Errno::OutOfRange));
}

#[test]
fn records_round_trip_and_refuse_dirt() {
    let iface = WlanInterfaceRecord {
        status: WlanStatus {
            iface: name("wlan0"),
            radio: true,
            state: WlanState::Connected,
            attempt: 2,
            outcome: JoinOutcome::Connected,
            failure: JoinFailure::None,
            failure_code: 0,
            link: Some(link()),
            scans: 3,
            asked: crate::wlan::AskedJoin::NONE,
        },
        bands: BandSet::of(Band::Ghz2_4).with(Band::Ghz5),
        permanent: MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]),
    };
    assert_eq!(
        WlanInterfaceRecord::from_bytes(&iface.to_le_bytes()),
        Ok(iface)
    );
    assert_eq!(iface.iface(), name("wlan0"));
    for at in [STATUS_RECORD_LEN + 1, 84] {
        let mut bad = iface.to_le_bytes();
        bad[at] = 1;
        assert_eq!(
            WlanInterfaceRecord::from_bytes(&bad),
            Err(Errno::OutOfRange),
            "{at}"
        );
    }
    assert_eq!(
        WlanInterfaceRecord::from_bytes(&iface.to_le_bytes()[..WlanInterfaceRecord::WIRE_LEN - 1]),
        Err(Errno::BufferTooSmall)
    );
    for listing in [Listing::INTERFACES, Listing::NETWORKS, Listing::KNOWN] {
        assert!(
            listing.reply_len() <= WLAN_MAX_REPLY,
            "every listing fits a reply"
        );
    }
    assert_eq!(Listing::INTERFACES.width, WlanInterfaceRecord::WIRE_LEN);
    assert_eq!(
        usize::from(Listing::INTERFACES.most),
        super::WLAN_RADIOS_MAX
    );
    assert_eq!(usize::from(Listing::KNOWN.most), super::KNOWN_NETWORKS_MAX);
    // Every call is charged the longest reply: the radios, bounded by what a
    // machine has rather than by event slots, do not set it.
    assert_eq!(WLAN_MAX_REPLY, Listing::KNOWN.reply_len());

    let network = WlanNetworkRecord {
        ssid: Ssid::new(b"\xe2\x98\x95 cafe").unwrap(),
        security: SecurityClass::Open,
        signal_dbm: -80,
        quality: 20,
        bands: BandSet::of(Band::Ghz6),
        bss_count: 3,
        known: true,
        connected: false,
    };
    assert_eq!(
        WlanNetworkRecord::from_bytes(&network.to_le_bytes()),
        Ok(network)
    );
    let mut bad = network.to_le_bytes();
    bad[38] = 0x10;
    assert_eq!(WlanNetworkRecord::from_bytes(&bad), Err(Errno::OutOfRange));

    let known = WlanKnownRecord {
        network: home(),
        autojoin: true,
        hidden: false,
        private: true,
    };
    assert_eq!(WlanKnownRecord::from_bytes(&known.to_le_bytes()), Ok(known));
    let mut bad = known.to_le_bytes();
    bad[33] = 2;
    assert_eq!(WlanKnownRecord::from_bytes(&bad), Err(Errno::OutOfRange));
    assert_eq!(
        WlanKnownRecord::from_bytes(&bad[..10]),
        Err(Errno::BufferTooSmall)
    );
}

#[test]
fn ssids_order_as_their_octets_do() {
    let name = |octets: &[u8]| Ssid::new(octets).unwrap();
    assert!(name(b"home") < name(b"zz"), "byte by byte, not by length");
    assert!(name(b"ho") < name(b"home"), "a prefix first");
    assert!(Ssid::EMPTY < name(b"\x00"));
    assert_eq!(
        name(b"home").cmp(&name(b"home")),
        core::cmp::Ordering::Equal
    );
}

#[test]
fn an_ssid_is_bounded_octets_and_escapes_in_debug() {
    assert!(Ssid::new(&[0u8; 32]).is_ok());
    assert_eq!(Ssid::new(&[0u8; 33]), Err(Errno::LengthOutOfRange));
    let ssid = Ssid::new(b"a\x1b[2Jb").unwrap();
    assert_eq!(format!("{ssid:?}"), "Ssid(\"a\\x1b[2Jb\")");
    let mut wire = ssid.to_bytes();
    assert_eq!(Ssid::read(&wire), Ok(ssid));
    wire[30] = 1;
    assert_eq!(Ssid::read(&wire), Err(Errno::OutOfRange));
    assert!(Ssid::EMPTY.is_empty());
}

#[test]
fn channels_number_and_centre_as_each_band_defines() {
    let cases = [
        (Band::Ghz2_4, 1, 2412),
        (Band::Ghz2_4, 13, 2472),
        (Band::Ghz2_4, 14, 2484),
        (Band::Ghz5, 36, 5180),
        (Band::Ghz5, 144, 5720),
        (Band::Ghz5, 149, 5745),
        (Band::Ghz5, 177, 5885),
        (Band::Ghz6, 1, 5955),
        (Band::Ghz6, 2, 5935),
        (Band::Ghz6, 233, 7115),
    ];
    for (band, number, mhz) in cases {
        let channel = Channel::new(band, number).unwrap();
        assert_eq!(channel.centre_mhz(), mhz, "{band:?} {number}");
    }
    for (band, number) in [
        (Band::Ghz2_4, 0),
        (Band::Ghz2_4, 15),
        (Band::Ghz5, 37),
        (Band::Ghz5, 148),
        (Band::Ghz5, 181),
        (Band::Ghz6, 3),
        (Band::Ghz6, 237),
    ] {
        assert_eq!(
            Channel::new(band, number),
            Err(Errno::OutOfRange),
            "{band:?} {number}"
        );
    }
    let wire = Channel::new(Band::Ghz5, 40).unwrap().to_bytes();
    assert_eq!(Channel::read(&wire), Channel::new(Band::Ghz5, 40));
    assert_eq!(Channel::read(&[4, 1]), Err(Errno::OutOfRange));
}

#[test]
fn suites_map_both_ways_and_sets_refuse_undefined_bits() {
    for cipher in Cipher::ALL {
        assert_eq!(Cipher::from_suite_type(cipher.suite_type()), Some(cipher));
        assert_eq!(Cipher::from_u8(cipher as u8), Ok(cipher));
    }
    assert_eq!(Cipher::from_suite_type(2), None, "TKIP has no variant");
    assert_eq!(Cipher::from_suite_type(1), None, "WEP has no variant");
    assert_eq!(Cipher::Gcmp256.key_len(), 32);
    assert!(Cipher::BipCmac128.is_management());
    for akm in Akm::ALL {
        assert_eq!(Akm::from_suite_type(akm.suite_type()), Some(akm));
    }
    assert_eq!(Akm::from_suite_type(1), None, "802.1X is not joined");
    let set = CipherSet::EMPTY
        .with(Cipher::Ccmp128)
        .with(Cipher::BipCmac128);
    assert!(set.contains(Cipher::Ccmp128) && !set.contains(Cipher::Gcmp256));
    assert_eq!(CipherSet::from_bits(0x100), Err(Errno::OutOfRange));
    assert_eq!(AkmSet::from_bits(0x08), Err(Errno::OutOfRange));
    assert!(AkmSet::EMPTY.with(Akm::Sae).contains(Akm::Sae));
    assert_eq!(BandSet::from_bits(0x08), Err(Errno::OutOfRange));
}

#[test]
fn only_joinable_classes_have_a_family() {
    assert_eq!(SecurityClass::Open.family(), Some(SecurityFamily::Open));
    for class in [
        SecurityClass::Wpa2Personal,
        SecurityClass::Wpa3Personal,
        SecurityClass::Wpa3Transition,
    ] {
        assert_eq!(class.family(), Some(SecurityFamily::Personal));
    }
    assert_eq!(SecurityClass::Enterprise.family(), None);
    assert_eq!(SecurityClass::Unsupported.family(), None);
}

#[test]
fn every_join_failure_maps_both_ways() {
    for byte in 0..=9u8 {
        assert_eq!(
            JoinFailure::from_u8(byte).map(|failure| failure as u8),
            Ok(byte)
        );
    }
    assert_eq!(JoinFailure::from_u8(10), Err(Errno::OutOfRange));
}

#[test]
fn quality_is_linear_between_the_bounds_and_bars_follow_it() {
    use super::{signal_at_quality, signal_bars, signal_quality, SIGNAL_BAR_EDGES};
    assert_eq!(signal_quality(-110), 0);
    assert_eq!(signal_quality(-100), 0);
    assert_eq!(signal_quality(-75), 50);
    assert_eq!(signal_quality(-50), 100);
    assert_eq!(signal_quality(-20), 100);
    assert_eq!(signal_bars(0), 0);
    assert_eq!(signal_bars(100), 3);
    for edge in SIGNAL_BAR_EDGES {
        let at = signal_at_quality(edge);
        assert!(signal_quality(at) >= edge, "{edge}");
        assert!(signal_quality(at - 1) < edge, "{edge}");
        assert_eq!(
            signal_bars(signal_quality(at)),
            signal_bars(signal_quality(at - 1)) + 1
        );
    }
}

#[test]
fn a_bare_refusal_is_read_as_the_refusal_it_is() {
    let refusal = crate::reply::encode_status_reply(Err(Errno::PermissionDenied));
    assert_eq!(
        WlanStatus::decode_reply(&refusal),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(decode_join_reply(&refusal), Err(Errno::PermissionDenied));
    assert_eq!(
        WlanStatus::decode_reply(&[0, 0, 0, 0]),
        Err(Errno::BufferTooSmall)
    );
}

#[test]
fn a_device_hand_off_round_trips_and_fails_closed() {
    use super::{WlanDeviceRequest, WlanFrame, WLAN_DEVICE_REQUEST_LEN};
    let mut iface = [0u8; IF_NAME_LEN];
    iface[..5].copy_from_slice(b"wlan0");
    let bind = WlanDeviceRequest::Bind {
        endpoint: 0x5743_0000_0000_0007,
        iface,
        channel: 41,
    };
    let unbind = WlanDeviceRequest::Unbind { channel: 41 };
    for request in [bind, unbind] {
        let frame = request.encode().unwrap();
        assert_eq!(WlanFrame::of(&frame), Ok(WlanFrame::Device));
        assert_eq!(WlanDeviceRequest::decode(&frame), Ok(request));
        assert_eq!(
            WlanDeviceRequest::decode(&frame[..WLAN_DEVICE_REQUEST_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        for at in 36..WLAN_DEVICE_REQUEST_LEN {
            let mut dirty = frame;
            dirty[at] = 1;
            assert_eq!(WlanDeviceRequest::decode(&dirty), Err(Errno::OutOfRange));
        }
    }
    let mut unbind = unbind.encode().unwrap();
    unbind[8] = 1;
    assert_eq!(
        WlanDeviceRequest::decode(&unbind),
        Err(Errno::OutOfRange),
        "an unbind carrying an endpoint is refused"
    );
    let mut renamed = bind.encode().unwrap();
    renamed[16] = b'W';
    assert_eq!(WlanDeviceRequest::decode(&renamed), Err(Errno::OutOfRange));
    let mut bad = [0u8; IF_NAME_LEN];
    bad[0] = b'-';
    assert!(WlanDeviceRequest::Bind {
        endpoint: 0x5743_0000_0000_0001,
        iface: bad,
        channel: 1
    }
    .encode()
    .is_err());
    let elsewhere = WlanDeviceRequest::Bind {
        endpoint: 0x4e43_0000_0000_0007,
        iface,
        channel: 41,
    };
    assert_eq!(
        elsewhere.encode(),
        Err(Errno::OutOfRange),
        "no endpoint but a radio channel's is handed a radio"
    );
    let mut foreign = bind.encode().unwrap();
    foreign[8..16].copy_from_slice(&0x4e43_0000_0000_0007_u64.to_le_bytes());
    assert_eq!(WlanDeviceRequest::decode(&foreign), Err(Errno::OutOfRange));
    let mut unknown = bind.encode().unwrap();
    unknown[6] = 9;
    assert_eq!(WlanDeviceRequest::decode(&unknown), Err(Errno::OutOfRange));
    let mut magic = bind.encode().unwrap();
    magic[0] = 0;
    assert_eq!(WlanDeviceRequest::decode(&magic), Err(Errno::BadMagic));
    assert_eq!(WlanFrame::of(&magic), Err(Errno::BadMagic));
    assert_eq!(WlanFrame::of(&[1, 2]), Err(Errno::BufferTooSmall));
    let mut request = [0u8; WLAN_REQUEST_LEN];
    let len = WlanRequest::Known.encode(&mut request).unwrap();
    assert_eq!(WlanFrame::of(&request[..len]), Ok(WlanFrame::Request));
}

#[test]
fn a_join_asks_for_one_address_or_the_machines_default() {
    assert_eq!(JoinFlags::empty().private(), None);
    assert_eq!(JoinFlags::PRIVATE.private(), Some(true));
    assert_eq!(
        JoinFlags::HARDWARE.with(JoinFlags::SAVE).private(),
        Some(false)
    );
    let replaced = JoinFlags::SAVE
        .with(JoinFlags::PRIVATE)
        .with(JoinFlags::HARDWARE);
    assert_eq!(
        (replaced.private(), replaced.contains(JoinFlags::SAVE)),
        (Some(false), true),
        "the address asked for last is the one asked for"
    );
    let both = JoinFlags::PRIVATE.bits() | JoinFlags::HARDWARE.bits();
    assert_eq!(JoinFlags::from_bits(both), Err(Errno::OutOfRange));
    assert_eq!(JoinFlags::from_bits(1 << 5), Err(Errno::OutOfRange));
    assert_eq!(
        JoinFlags::from_bits(JoinFlags::HARDWARE.bits()),
        Ok(JoinFlags::HARDWARE)
    );
}

#[test]
fn each_state_class_and_band_has_one_distinct_spelling() {
    let states = [
        WlanState::Off,
        WlanState::Idle,
        WlanState::Scanning,
        WlanState::Joining,
        WlanState::Connected,
        WlanState::Disconnecting,
    ]
    .map(WlanState::as_str);
    let classes = [
        SecurityClass::Open,
        SecurityClass::Wpa2Personal,
        SecurityClass::Wpa3Personal,
        SecurityClass::Wpa3Transition,
        SecurityClass::Enterprise,
        SecurityClass::Unsupported,
    ]
    .map(SecurityClass::as_str);
    let bands = Band::ALL.map(Band::as_str);
    let families = [SecurityFamily::Open, SecurityFamily::Personal].map(SecurityFamily::as_str);
    for set in [&states[..], &classes[..], &bands[..], &families[..]] {
        for (at, spelling) in set.iter().enumerate() {
            assert!(!set[at + 1..].contains(spelling), "{spelling} twice");
            assert!(spelling.bytes().all(|b| b.is_ascii_graphic()), "{spelling}");
        }
    }
}

#[test]
fn each_class_admits_the_passphrases_its_security_can_use() {
    let hex = [b'a'; 64];
    let short = b"short";
    let wpa2 = b"correct horse";
    let foreign = "pässwörd-ok".as_bytes();
    let long = [b'x'; 100];
    let table: [(SecurityClass, [bool; 6]); 6] = [
        // empty, raw PSK, short, WPA2 passphrase, beyond ASCII, long
        (
            SecurityClass::Open,
            [true, false, false, false, false, false],
        ),
        (
            SecurityClass::Wpa2Personal,
            [false, true, false, true, false, false],
        ),
        (
            SecurityClass::Wpa3Personal,
            [false, true, true, true, true, true],
        ),
        (
            SecurityClass::Wpa3Transition,
            [false, true, true, true, true, true],
        ),
        (SecurityClass::Enterprise, [false; 6]),
        (SecurityClass::Unsupported, [false; 6]),
    ];
    let passphrases: [&[u8]; 6] = [b"", &hex, short, wpa2, foreign, &long];
    for (class, admitted) in table {
        for (passphrase, admits) in passphrases.iter().zip(admitted) {
            assert_eq!(
                class.admits(passphrase),
                admits,
                "{class:?} {} octets",
                passphrase.len()
            );
        }
    }
    assert!(!SecurityClass::Wpa3Personal.admits(&[b'x'; PASSPHRASE_MAX + 1]));
}

#[test]
fn a_wpa2_passphrase_is_printable_ascii_of_eight_to_sixty_three() {
    assert!(is_psk_passphrase(b"12345678") && is_psk_passphrase(&[b'~'; 63]));
    assert!(!is_psk_passphrase(b"1234567") && !is_psk_passphrase(&[b'a'; 64]));
    assert!(!is_psk_passphrase(b"tab\there-ok") && !is_psk_passphrase("pässwörd".as_bytes()));
    assert!(is_raw_psk(&[b'F'; 64]) && !is_raw_psk(&[b'g'; 64]) && !is_raw_psk(&[b'a'; 63]));
}

#[test]
fn every_width_counts_its_megahertz() {
    let widths: [u16; 5] = [0u8, 1, 2, 3, 4].map(|byte| ChannelWidth::from_u8(byte).unwrap().mhz());
    assert_eq!(widths, [20, 40, 80, 160, 320]);
}
