//! `wlanchan-v1`: round trips, paging, and the fail-closed matrix.

extern crate alloc;

use alloc::format;
use alloc::vec;

use super::{
    wlan_notify_endpoint_for, BssRecord, ChannelFlags, DeviceFeatures, DeviceInfo, JoinAuth,
    JoinParams, JoinStage, KeyKind, KeyParams, Mfp, RegChannel, RegChannels, ResultsPage,
    ResultsWriter, ScanRequest, ScanStatus, SignalReport, WlanChannelRequest, WlanEvent,
    BSS_RECORD_MAX, INFO_REPLY_MAX, MAX_BSS_IES, MAX_EAPOL, MAX_JOIN_IES, MAX_SCAN_SSIDS,
    RESULTS_LIMIT_MAX, RESULTS_REPLY_MAX, SIGNAL_REPLY_LEN, WLAN_CHANNEL_MAX_REQUEST,
    WLAN_EVENT_MAX, WLAN_NOTIFY_SLOTS,
};
use crate::driver::net::AttachedTo;
use crate::driver::net::MacAddress;
use crate::reply::encode_status_reply;
use crate::wlan::{Akm, AkmSet, Band, BandSet, Channel, ChannelWidth, Cipher, CipherSet, Ssid};
use crate::Errno;

const AP: MacAddress = MacAddress::new([0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);
const STA: MacAddress = MacAddress::new([0x06, 0x11, 0x22, 0x33, 0x44, 0x55]);

fn ch(band: Band, number: u8) -> Channel {
    Channel::new(band, number).unwrap()
}

fn round_trip(request: &WlanChannelRequest<'_>) {
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    let len = request.encode(&mut frame).unwrap();
    assert_eq!(WlanChannelRequest::decode(&frame[..len]), Ok(*request));
    assert!(WlanChannelRequest::decode(&frame[..len - 1]).is_err());
    let mut long = vec![0u8; len + 1];
    long[..len].copy_from_slice(&frame[..len]);
    assert_eq!(
        WlanChannelRequest::decode(&long),
        Err(Errno::LengthOutOfRange)
    );
}

fn sae_join<'a>(auth: JoinAuth<'a>, ies: &'a [u8]) -> JoinParams<'a> {
    JoinParams {
        join: 7,
        bssid: AP,
        ssid: Ssid::new(b"home").unwrap(),
        channel: ch(Band::Ghz5, 36),
        akm: Some(Akm::Sae),
        pairwise: Some(Cipher::Ccmp128),
        group: Some(Cipher::Ccmp128),
        group_mgmt: Some(Cipher::BipCmac128),
        mfp: Mfp::Required,
        address: Some(STA),
        ies,
        auth,
    }
}

#[test]
fn every_station_request_round_trips() {
    round_trip(&WlanChannelRequest::Info);
    round_trip(&WlanChannelRequest::Attach {
        notify_endpoint: 0x574E_0000_0000_0101,
    });
    round_trip(&WlanChannelRequest::Detach);
    round_trip(&WlanChannelRequest::Scan(
        ScanRequest::new(
            7,
            true,
            Some(STA),
            &[Ssid::new(b"hidden").unwrap()],
            &[ch(Band::Ghz2_4, 6), ch(Band::Ghz6, 37)],
        )
        .unwrap(),
    ));
    round_trip(&WlanChannelRequest::Scan(
        ScanRequest::new(8, false, None, &[], &[]).unwrap(),
    ));
    round_trip(&WlanChannelRequest::Results {
        offset: 16,
        limit: 16,
    });
    round_trip(&WlanChannelRequest::OpenPort {
        join: 7,
        attachment: AttachedTo {
            roam: false,
            network: 0xfeed_beef,
        },
    });
    round_trip(&WlanChannelRequest::Disconnect { reason: 3 });
    round_trip(&WlanChannelRequest::Radio { on: false });
    round_trip(&WlanChannelRequest::Country { alpha2: *b"GB" });
    round_trip(&WlanChannelRequest::PowerSave { on: true });
    round_trip(&WlanChannelRequest::Signal);
    round_trip(&WlanChannelRequest::Thresholds {
        low_dbm: -75,
        high_dbm: -65,
    });
}

#[test]
fn every_join_and_handshake_request_round_trips() {
    let ies = [0x30u8, 2, 1, 0];
    round_trip(&WlanChannelRequest::Join(sae_join(JoinAuth::SaeHost, &ies)));
    round_trip(&WlanChannelRequest::Join(sae_join(
        JoinAuth::SaeOffload {
            password: b"correct horse",
        },
        &ies,
    )));
    round_trip(&WlanChannelRequest::Join(JoinParams {
        akm: Some(Akm::Psk),
        group_mgmt: None,
        mfp: Mfp::Disabled,
        address: None,
        ..sae_join(JoinAuth::Open, &ies)
    }));
    round_trip(&WlanChannelRequest::Join(JoinParams {
        akm: None,
        pairwise: None,
        group: None,
        group_mgmt: None,
        mfp: Mfp::Disabled,
        ies: &[],
        ..sae_join(JoinAuth::Open, &[])
    }));
    round_trip(&WlanChannelRequest::AuthTx {
        join: 7,
        body: &[3, 0, 1, 0, 0, 0],
    });
    round_trip(&WlanChannelRequest::AuthDone {
        join: 7,
        status: 0,
        pmkid: [0x87; 16],
    });
    round_trip(&WlanChannelRequest::AuthDone {
        join: 7,
        status: 1,
        pmkid: [0; 16],
    });
    round_trip(&WlanChannelRequest::Join(JoinParams {
        auth: JoinAuth::Open,
        ..sae_join(JoinAuth::Open, &ies)
    }));
    round_trip(&WlanChannelRequest::EapolTx {
        join: 7,
        frame: &[2, 3, 0, 0],
    });
    round_trip(&WlanChannelRequest::SetKey {
        join: 7,
        key: KeyParams {
            kind: KeyKind::Pairwise,
            index: 0,
            cipher: Cipher::Gcmp256,
            rsc: [0; 8],
            key: &[0x11; 32],
        },
    });
    round_trip(&WlanChannelRequest::SetKey {
        join: 7,
        key: KeyParams {
            kind: KeyKind::Igtk,
            index: 4,
            cipher: Cipher::BipCmac128,
            rsc: [1, 2, 3, 4, 5, 6, 0, 0],
            key: &[0x22; 16],
        },
    });
}

#[test]
fn the_largest_requests_fit_the_endpoint_bound() {
    let ies = [0u8; MAX_JOIN_IES];
    let password = [b'p'; crate::wlan::PASSPHRASE_MAX];
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    let join = WlanChannelRequest::Join(sae_join(
        JoinAuth::SaeOffload {
            password: &password,
        },
        &ies,
    ));
    assert!(join.encode(&mut frame).is_ok());
    let eapol = [0u8; MAX_EAPOL];
    assert_eq!(
        WlanChannelRequest::EapolTx {
            join: 1,
            frame: &eapol
        }
        .encode(&mut frame),
        Ok(WLAN_CHANNEL_MAX_REQUEST)
    );
}

#[test]
fn inconsistent_joins_are_refused_both_ways() {
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    let bad = [
        JoinParams {
            mfp: Mfp::Capable,
            ..sae_join(JoinAuth::SaeHost, &[])
        },
        JoinParams {
            akm: Some(Akm::Psk),
            ..sae_join(JoinAuth::SaeHost, &[])
        },
        JoinParams {
            akm: Some(Akm::PskSha256),
            auth: JoinAuth::SaeOffload { password: b"pass" },
            ..sae_join(JoinAuth::SaeHost, &[])
        },
        JoinParams {
            pairwise: Some(Cipher::BipCmac128),
            ..sae_join(JoinAuth::SaeHost, &[])
        },
        JoinParams {
            group_mgmt: None,
            ..sae_join(JoinAuth::SaeHost, &[])
        },
        JoinParams {
            akm: None,
            ..sae_join(JoinAuth::Open, &[])
        },
        JoinParams {
            pairwise: None,
            ..sae_join(JoinAuth::SaeHost, &[])
        },
        JoinParams {
            bssid: MacAddress::BROADCAST,
            ..sae_join(JoinAuth::SaeHost, &[])
        },
        JoinParams {
            bssid: MacAddress::new([0; 6]),
            ..sae_join(JoinAuth::SaeHost, &[])
        },
        JoinParams {
            address: Some(MacAddress::new([0x01, 0, 0x5e, 0, 0, 1])),
            ..sae_join(JoinAuth::SaeHost, &[])
        },
    ];
    for join in bad {
        assert_eq!(
            WlanChannelRequest::Join(join).encode(&mut frame),
            Err(Errno::OutOfRange),
            "{join:?}"
        );
    }
    let too_many = [0u8; MAX_JOIN_IES + 1];
    assert_eq!(
        WlanChannelRequest::Join(sae_join(JoinAuth::SaeHost, &too_many)).encode(&mut frame),
        Err(Errno::LengthOutOfRange)
    );
    assert_eq!(
        WlanChannelRequest::Join(JoinParams {
            address: Some(MacAddress::new([0; 6])),
            ..sae_join(JoinAuth::SaeHost, &[])
        })
        .encode(&mut frame),
        Err(Errno::OutOfRange)
    );

    let good = WlanChannelRequest::Join(sae_join(JoinAuth::SaeHost, &[]));
    let len = good.encode(&mut frame).unwrap();
    let mut flipped = frame;
    flipped[8 + 4 + 6 + 33 + 2] = Akm::Psk as u8;
    assert_eq!(
        WlanChannelRequest::decode(&flipped[..len]),
        Err(Errno::OutOfRange)
    );
    let mut smuggled = frame;
    smuggled[len - 2] = 1;
    smuggled[len] = 0x41;
    assert_eq!(
        WlanChannelRequest::decode(&smuggled[..=len]),
        Err(Errno::OutOfRange)
    );
}

#[test]
fn an_auth_done_carries_a_pmkid_exactly_when_it_succeeded() {
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    for (status, pmkid) in [(0u16, [0u8; 16]), (1, [1; 16])] {
        assert_eq!(
            WlanChannelRequest::AuthDone {
                join: 1,
                status,
                pmkid
            }
            .encode(&mut frame),
            Err(Errno::OutOfRange)
        );
    }
}

#[test]
fn keys_must_match_their_cipher_kind_and_index() {
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    for key in [
        KeyParams {
            kind: KeyKind::Pairwise,
            index: 1,
            cipher: Cipher::Ccmp128,
            rsc: [0; 8],
            key: &[0; 16],
        },
        KeyParams {
            kind: KeyKind::Group,
            index: 1,
            cipher: Cipher::Ccmp128,
            rsc: [0; 8],
            key: &[0; 32],
        },
        KeyParams {
            kind: KeyKind::Group,
            index: 2,
            cipher: Cipher::BipCmac128,
            rsc: [0; 8],
            key: &[0; 16],
        },
        KeyParams {
            kind: KeyKind::Igtk,
            index: 3,
            cipher: Cipher::BipCmac128,
            rsc: [0; 8],
            key: &[0; 16],
        },
    ] {
        assert_eq!(
            WlanChannelRequest::SetKey { join: 1, key }.encode(&mut frame),
            Err(Errno::OutOfRange)
        );
    }
}

#[test]
fn a_key_never_reaches_a_diagnostic() {
    let request = WlanChannelRequest::SetKey {
        join: 1,
        key: KeyParams {
            kind: KeyKind::Group,
            index: 1,
            cipher: Cipher::Ccmp128,
            rsc: [0; 8],
            key: &[0xab; 16],
        },
    };
    let shown = format!("{request:?}");
    assert!(
        !shown.contains("171") && !shown.contains("ab, ab"),
        "{shown}"
    );
    let join = sae_join(
        JoinAuth::SaeOffload {
            password: b"correct horse",
        },
        &[],
    );
    let shown = format!("{join:?}");
    assert!(
        !shown.contains("horse") && !shown.contains("99, 111"),
        "{shown}"
    );
}

#[test]
fn headers_operations_and_bounds_fail_closed() {
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    let len = WlanChannelRequest::Info.encode(&mut frame).unwrap();
    let mut bad = frame;
    bad[0] ^= 1;
    assert_eq!(
        WlanChannelRequest::decode(&bad[..len]),
        Err(Errno::BadMagic)
    );
    let mut bad = frame;
    bad[4] = 9;
    assert_eq!(
        WlanChannelRequest::decode(&bad[..len]),
        Err(Errno::AbiVersionUnsupported)
    );
    let mut bad = frame;
    bad[6] = 99;
    assert_eq!(
        WlanChannelRequest::decode(&bad[..len]),
        Err(Errno::OutOfRange)
    );
    for request in [
        WlanChannelRequest::Results {
            offset: 0,
            limit: 0,
        },
        WlanChannelRequest::Results {
            offset: 0,
            limit: RESULTS_LIMIT_MAX + 1,
        },
    ] {
        assert_eq!(request.encode(&mut frame), Err(Errno::LengthOutOfRange));
    }
    assert_eq!(
        WlanChannelRequest::Country { alpha2: *b"g1" }.encode(&mut frame),
        Err(Errno::OutOfRange)
    );
    assert_eq!(
        WlanChannelRequest::Thresholds {
            low_dbm: -60,
            high_dbm: -60
        }
        .encode(&mut frame),
        Err(Errno::OutOfRange)
    );
    assert_eq!(
        ScanRequest::new(1, false, None, &[Ssid::EMPTY], &[]),
        Err(Errno::LengthOutOfRange)
    );
    for address in [MacAddress::BROADCAST, MacAddress::new([0; 6])] {
        assert_eq!(
            ScanRequest::new(1, true, Some(address), &[], &[]),
            Err(Errno::OutOfRange),
            "{address:?} names no one station, nor would it read back as itself"
        );
    }
    let ssids = [Ssid::EMPTY; MAX_SCAN_SSIDS + 1];
    assert_eq!(
        ScanRequest::new(1, true, None, &ssids, &[]),
        Err(Errno::LengthOutOfRange)
    );
    let too_long = [0u8; MAX_EAPOL + 1];
    assert_eq!(
        WlanChannelRequest::EapolTx {
            join: 1,
            frame: &too_long
        }
        .encode(&mut [0u8; MAX_EAPOL + 64]),
        Err(Errno::LengthOutOfRange)
    );
}

fn info() -> DeviceInfo {
    DeviceInfo {
        permanent: MacAddress::new([0xb8, 0x27, 0xeb, 9, 8, 7]),
        bands: BandSet::of(Band::Ghz2_4).with(Band::Ghz5),
        ciphers: CipherSet::EMPTY
            .with(Cipher::Ccmp128)
            .with(Cipher::BipCmac128),
        akms: AkmSet::EMPTY.with(Akm::Psk).with(Akm::Sae),
        features: DeviceFeatures::SAE_OFFLOAD.with(DeviceFeatures::MFP),
        max_scan_ssids: 4,
        country: *b"XX",
        channels: RegChannels::new(&[
            RegChannel {
                channel: ch(Band::Ghz2_4, 1),
                flags: ChannelFlags::empty(),
                max_power_dbm: 20,
            },
            RegChannel {
                channel: ch(Band::Ghz5, 52),
                flags: ChannelFlags::PASSIVE.with(ChannelFlags::RADAR),
                max_power_dbm: 17,
            },
        ])
        .unwrap(),
    }
}

#[test]
fn device_info_round_trips_and_refuses_bad_facts() {
    let mut out = [0u8; INFO_REPLY_MAX];
    let len = info().encode_reply(&mut out).unwrap();
    assert_eq!(DeviceInfo::decode_reply(&out[..len]), Ok(info()));
    let mut trailing = vec![0u8; len + 1];
    trailing[..len].copy_from_slice(&out[..len]);
    assert_eq!(
        DeviceInfo::decode_reply(&trailing),
        Err(Errno::LengthOutOfRange)
    );
    let bad = DeviceInfo {
        country: *b"xx",
        ..info()
    };
    assert_eq!(bad.encode_reply(&mut out), Err(Errno::OutOfRange));
    let bad = DeviceInfo {
        max_scan_ssids: 9,
        ..info()
    };
    assert_eq!(bad.encode_reply(&mut out), Err(Errno::LengthOutOfRange));
    assert_eq!(
        DeviceInfo::decode_reply(&encode_status_reply(Err(Errno::DeviceOffline))),
        Err(Errno::DeviceOffline)
    );
    let full = [RegChannel {
        channel: ch(Band::Ghz2_4, 1),
        flags: ChannelFlags::empty(),
        max_power_dbm: 0,
    }; super::MAX_DEVICE_CHANNELS];
    let len = DeviceInfo {
        channels: RegChannels::new(&full).unwrap(),
        ..info()
    }
    .encode_reply(&mut out)
    .unwrap();
    assert_eq!(len, INFO_REPLY_MAX);
    assert!(RegChannels::new(&[full[0]; super::MAX_DEVICE_CHANNELS + 1]).is_err());
}

#[test]
fn results_page_records_and_refuse_overruns() {
    let ies = [0u8, 4, b'h', b'o', b'm', b'e'];
    let big = vec![0xddu8; MAX_BSS_IES];
    let records = [
        BssRecord {
            bssid: AP,
            channel: ch(Band::Ghz5, 36),
            signal_dbm: -48,
            beacon_interval: 100,
            capability: 0x0411,
            age_ms: 120,
            ies: &ies,
        },
        BssRecord {
            bssid: STA,
            channel: ch(Band::Ghz2_4, 11),
            signal_dbm: -81,
            beacon_interval: 102,
            capability: 0x0401,
            age_ms: 9000,
            ies: &big,
        },
    ];
    let mut out = vec![0u8; RESULTS_REPLY_MAX];
    let mut writer = ResultsWriter::new(&mut out, 5).unwrap();
    for record in &records {
        assert!(writer.fits(record));
        writer.push(record).unwrap();
    }
    let len = writer.finish();
    let page = ResultsPage::decode(&out[..len]).unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.records(), 2);
    assert_eq!(page.collect::<alloc::vec::Vec<_>>(), records);

    let mut trailing = vec![0u8; len + 1];
    trailing[..len].copy_from_slice(&out[..len]);
    assert_eq!(
        ResultsPage::decode(&trailing).err(),
        Some(Errno::LengthOutOfRange),
        "bytes after the last record refuse the page before any record is read"
    );
    let mut broken = out.clone();
    let second = len - (super::BSS_FIXED_LEN + records[1].ies.len());
    broken[second + crate::driver::net::MAC_ADDRESS_LEN] = 0xEE;
    assert!(
        ResultsPage::decode(&broken[..len]).is_err(),
        "a malformed second record refuses the first with it"
    );

    let mut lying = out.clone();
    lying[6..8].copy_from_slice(&6u16.to_le_bytes());
    assert!(ResultsPage::decode(&lying[..len]).is_err());

    let mut small = [0u8; 64];
    let mut writer = ResultsWriter::new(&mut small, 1).unwrap();
    assert!(!writer.fits(&records[1]));
    assert_eq!(writer.push(&records[1]), Err(Errno::BufferTooSmall));
    const { assert!(BSS_RECORD_MAX > MAX_BSS_IES) };
}

#[test]
fn a_full_results_page_stops_at_its_limit() {
    let mut out = vec![0u8; RESULTS_REPLY_MAX];
    let mut writer = ResultsWriter::new(&mut out, RESULTS_LIMIT_MAX + 1).unwrap();
    let record = BssRecord {
        bssid: AP,
        channel: ch(Band::Ghz2_4, 1),
        signal_dbm: -60,
        beacon_interval: 100,
        capability: 0,
        age_ms: 0,
        ies: &[],
    };
    for _ in 0..RESULTS_LIMIT_MAX {
        writer.push(&record).unwrap();
    }
    assert!(!writer.fits(&record));
    assert_eq!(writer.push(&record), Err(Errno::LengthOutOfRange));
}

#[test]
fn every_event_round_trips() {
    let events = [
        WlanEvent::ScanDone {
            id: 3,
            status: ScanStatus::Aborted,
        },
        WlanEvent::AuthStart { join: 9, bssid: AP },
        WlanEvent::AuthRx {
            join: 9,
            body: &[3, 0, 2, 0, 0, 0],
        },
        WlanEvent::Associated {
            join: 9,
            bssid: AP,
            request: &[0x30, 0],
        },
        WlanEvent::JoinFailed {
            join: 9,
            stage: JoinStage::Assoc,
            status: 17,
        },
        WlanEvent::EapolRx {
            join: 9,
            frame: &[2, 3, 0, 95],
        },
        WlanEvent::PortAuthorized { join: 9 },
        WlanEvent::Disassociated {
            join: 9,
            reason: 4,
            by_peer: true,
        },
        WlanEvent::Signal { signal_dbm: -77 },
        WlanEvent::RadioChanged { on: false },
        WlanEvent::DeviceFault { code: 0x2a },
    ];
    let mut out = [0u8; WLAN_EVENT_MAX];
    for event in events {
        let len = event.encode(&mut out).unwrap();
        assert_eq!(WlanEvent::decode(&out[..len]), Ok(event));
        assert!(WlanEvent::decode(&out[..len - 1]).is_err());
    }
    let len = WlanEvent::PortAuthorized { join: 9 }
        .encode(&mut out)
        .unwrap();
    out[len] = 0;
    assert_eq!(
        WlanEvent::decode(&out[..=len]),
        Err(Errno::LengthOutOfRange)
    );
    out[6] = 0x7f;
    assert_eq!(WlanEvent::decode(&out[..len]), Err(Errno::OutOfRange));
    let max = [0u8; MAX_EAPOL];
    assert_eq!(
        WlanEvent::EapolRx {
            join: 9,
            frame: &max
        }
        .encode(&mut out),
        Ok(WLAN_EVENT_MAX)
    );
}

#[test]
fn device_features_refuse_an_undefined_bit() {
    let all = DeviceFeatures::from_bits(0xff).unwrap();
    assert!(all.contains(DeviceFeatures::JOIN_ELEMENTS));
    assert_eq!(DeviceFeatures::from_bits(0x100), Err(Errno::OutOfRange));
}

#[test]
fn signal_reports_round_trip() {
    let report = SignalReport {
        signal_dbm: -52,
        noise_dbm: -95,
        tx_rate_kbps: 433_300,
        rx_rate_kbps: 390_000,
        width: Some(ChannelWidth::Mhz80),
    };
    assert_eq!(
        SignalReport::decode_reply(&report.encode_reply()),
        Ok(report)
    );
    let unknown = SignalReport {
        width: None,
        ..report
    };
    assert_eq!(
        SignalReport::decode_reply(&unknown.encode_reply()),
        Ok(unknown)
    );
    let mut bad = report.encode_reply();
    bad[6] = 9;
    assert_eq!(SignalReport::decode_reply(&bad), Err(Errno::OutOfRange));
}

#[test]
fn a_signal_reply_is_exactly_its_length() {
    let reply = SignalReport::default().encode_reply();
    let mut trailing = reply.to_vec();
    trailing.push(0);
    assert_eq!(
        SignalReport::decode_reply(&trailing),
        Err(Errno::LengthOutOfRange)
    );
    assert_eq!(
        SignalReport::decode_reply(&reply[..SIGNAL_REPLY_LEN - 1]),
        Err(Errno::BufferTooSmall)
    );
}

#[test]
fn notify_ports_are_distinct_per_slot_and_bounded() {
    let first = wlan_notify_endpoint_for(42, 0).unwrap();
    let second = wlan_notify_endpoint_for(42, 1).unwrap();
    assert_ne!(first, second);
    assert_ne!(first, wlan_notify_endpoint_for(43, 0).unwrap());
    assert_eq!(wlan_notify_endpoint_for(42, WLAN_NOTIFY_SLOTS), None);
    assert!(!crate::ipc::is_reserved_endpoint(first));
    assert!(crate::ipc::is_reserved_endpoint(
        super::WLAN_CHANNEL_ENDPOINTS.endpoint(9)
    ));
}
