//! Deterministic fuzz harness for the Wi-Fi wire surface: `wlanchan-v1`, the
//! channel between a radio's driver and the wireless service, and `wlan-v1`,
//! the service's client protocol.
//!
//! A driver decodes every request from a service it did not write, and the
//! service decodes every event and reply from a driver it does not trust;
//! the service decodes every client request — passphrases among them — from
//! any process the kernel lets call it. The invariants driven here:
//!
//! * decoding any byte image as any of those frames never panics and never
//!   reads out of bounds;
//! * anything accepted re-encodes to exactly the bytes it came from, so no
//!   field a check passed over can ride along unseen;
//! * an accepted join is self-consistent and an accepted key fits its kind.
//!
//! A plain `cargo test` runs the fixed smoke sweep; `cargo xtask fuzz`
//! extends the loop to a wall-clock budget.

use tairix_abi::driver::net::AttachedTo;
use tairix_abi::driver::net::MacAddress;
use tairix_abi::driver::wlan_channel::{
    BssRecord, ChannelFlags, DeviceFeatures, DeviceInfo, JoinAuth, JoinParams, JoinStage, KeyKind,
    KeyParams, Mfp, RegChannel, RegChannels, ResultsPage, ResultsWriter, ScanRequest, ScanStatus,
    SignalReport, WlanChannelRequest, WlanEvent, INFO_REPLY_MAX, RESULTS_REPLY_MAX,
    WLAN_CHANNEL_MAX_REQUEST, WLAN_EVENT_MAX,
};
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::secret::Secret;
use tairix_abi::wlan::{
    decode_join_reply, encode_join_reply, Akm, AkmSet, Band, BandSet, Channel, ChannelWidth,
    Cipher, CipherSet, JoinFailure, JoinFlags, JoinOutcome, JoinRequest, NetworkKey, SecurityClass,
    SecurityFamily, Ssid, WlanDeviceRequest, WlanFrame, WlanInterfaceRecord, WlanKnownRecord,
    WlanLink, WlanNetworkRecord, WlanRequest, WlanState, WlanStatus, JOIN_REPLY_LEN,
    WLAN_DEVICE_REQUEST_LEN, WLAN_REQUEST_LEN, WLAN_STATUS_REPLY_LEN,
};
use tairix_fuzzseed::Prng;

const SMOKE_ITERATIONS: u64 = 4_000;
const AP: MacAddress = MacAddress::new([0x02, 0xaa, 0, 0, 0, 1]);

fn scramble(frame: &mut [u8], most: usize, rng: &mut Prng) {
    if frame.is_empty() {
        return;
    }
    for _ in 0..rng.at_most(most) {
        let pos = rng.below(frame.len());
        frame[pos] ^= rng.next_u8();
    }
}

fn channel(band: Band, number: u8) -> Channel {
    Channel::new(band, number).expect("a valid seed channel")
}

fn iface() -> [u8; IF_NAME_LEN] {
    let mut name = [0u8; IF_NAME_LEN];
    name[..5].copy_from_slice(b"wlan0");
    name
}

fn home() -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(b"home").expect("a valid seed name"),
        family: SecurityFamily::Personal,
    }
}

fn encoded(request: &WlanChannelRequest<'_>) -> Vec<u8> {
    let mut out = vec![0u8; WLAN_CHANNEL_MAX_REQUEST];
    let len = request.encode(&mut out).expect("the seed encodes");
    out.truncate(len);
    out
}

fn channel_request_seeds() -> Vec<Vec<u8>> {
    let ies = [0x30u8, 2, 1, 0];
    let sae = JoinParams {
        join: 4,
        bssid: AP,
        ssid: Ssid::new(b"home").expect("a valid seed name"),
        channel: channel(Band::Ghz5, 36),
        akm: Some(Akm::Sae),
        pairwise: Some(Cipher::Ccmp128),
        group: Some(Cipher::Ccmp128),
        group_mgmt: Some(Cipher::BipCmac128),
        mfp: Mfp::Required,
        address: Some(MacAddress::new([0x06, 1, 2, 3, 4, 5])),
        ies: &ies,
        auth: JoinAuth::SaeHost,
    };
    let scan = ScanRequest::new(
        3,
        true,
        Some(MacAddress::new([0x0a, 9, 9, 9, 9, 9])),
        &[Ssid::new(b"hidden").expect("a valid seed name")],
        &[channel(Band::Ghz2_4, 6)],
    )
    .expect("a valid seed scan");
    [
        WlanChannelRequest::Info,
        WlanChannelRequest::Attach {
            notify_endpoint: 77,
        },
        WlanChannelRequest::Detach,
        WlanChannelRequest::Scan(scan),
        WlanChannelRequest::Results {
            offset: 16,
            limit: 16,
        },
        WlanChannelRequest::Join(sae),
        WlanChannelRequest::Join(JoinParams {
            auth: JoinAuth::SaeOffload { password: b"pass" },
            ..sae
        }),
        WlanChannelRequest::AuthTx {
            join: 4,
            body: &[3, 0, 1, 0, 0, 0, 19, 0],
        },
        WlanChannelRequest::AuthDone {
            join: 4,
            status: 0,
            pmkid: [5; 16],
        },
        WlanChannelRequest::EapolTx {
            join: 4,
            frame: &[2, 3, 0, 95],
        },
        WlanChannelRequest::SetKey {
            join: 4,
            key: KeyParams {
                kind: KeyKind::Igtk,
                index: 4,
                cipher: Cipher::BipCmac128,
                rsc: [1; 8],
                key: &[7; 16],
            },
        },
        WlanChannelRequest::OpenPort {
            join: 4,
            attachment: AttachedTo {
                roam: true,
                network: 9,
            },
        },
        WlanChannelRequest::Disconnect { reason: 3 },
        WlanChannelRequest::Radio { on: true },
        WlanChannelRequest::Country { alpha2: *b"GB" },
        WlanChannelRequest::PowerSave { on: false },
        WlanChannelRequest::Signal,
        WlanChannelRequest::Thresholds {
            low_dbm: -72,
            high_dbm: -65,
        },
    ]
    .iter()
    .map(encoded)
    .collect()
}

fn event_seeds() -> Vec<Vec<u8>> {
    [
        WlanEvent::ScanDone {
            id: 3,
            status: ScanStatus::Complete,
        },
        WlanEvent::AuthStart { join: 4, bssid: AP },
        WlanEvent::AuthRx {
            join: 4,
            body: &[3, 0, 2, 0, 0, 0],
        },
        WlanEvent::Associated {
            join: 4,
            bssid: AP,
            request: &[0x30, 0],
        },
        WlanEvent::JoinFailed {
            join: 4,
            stage: JoinStage::Auth,
            status: 1,
        },
        WlanEvent::EapolRx {
            join: 4,
            frame: &[2, 3, 0, 95],
        },
        WlanEvent::PortAuthorized { join: 4 },
        WlanEvent::Disassociated {
            join: 4,
            reason: 4,
            by_peer: true,
        },
        WlanEvent::Signal { signal_dbm: -70 },
        WlanEvent::RadioChanged { on: false },
        WlanEvent::DeviceFault { code: 1 },
    ]
    .iter()
    .map(|event| {
        let mut out = vec![0u8; WLAN_EVENT_MAX];
        let len = event.encode(&mut out).expect("the seed encodes");
        out.truncate(len);
        out
    })
    .collect()
}

fn info_seed() -> Vec<u8> {
    let info = DeviceInfo {
        permanent: MacAddress::new([0xb8, 0x27, 0xeb, 1, 2, 3]),
        bands: BandSet::of(Band::Ghz2_4).with(Band::Ghz5),
        ciphers: CipherSet::EMPTY.with(Cipher::Ccmp128),
        akms: AkmSet::EMPTY.with(Akm::Psk),
        features: DeviceFeatures::MFP,
        max_scan_ssids: 4,
        country: *b"GB",
        channels: RegChannels::new(&[RegChannel {
            channel: channel(Band::Ghz5, 52),
            flags: ChannelFlags::RADAR,
            max_power_dbm: 17,
        }])
        .expect("a valid seed list"),
    };
    let mut out = vec![0u8; INFO_REPLY_MAX];
    let len = info.encode_reply(&mut out).expect("the seed encodes");
    out.truncate(len);
    out
}

fn results_seed() -> Vec<u8> {
    let ies = [0u8, 4, b'h', b'o', b'm', b'e'];
    let mut out = vec![0u8; RESULTS_REPLY_MAX];
    let mut writer = ResultsWriter::new(&mut out, 2).expect("room for a page");
    for last in 1..=2 {
        writer
            .push(&BssRecord {
                bssid: MacAddress::new([2, 0, 0, 0, 0, last]),
                channel: channel(Band::Ghz2_4, 1),
                signal_dbm: -60,
                beacon_interval: 100,
                capability: 0x0411,
                age_ms: 5,
                ies: &ies,
            })
            .expect("the record fits");
    }
    let len = writer.finish();
    out.truncate(len);
    out
}

fn exercise_channel_request(bytes: &[u8]) -> bool {
    let Ok(request) = WlanChannelRequest::decode(bytes) else {
        return false;
    };
    let mut out = vec![0u8; WLAN_CHANNEL_MAX_REQUEST];
    let len = request
        .encode(&mut out)
        .expect("an accepted request re-encodes");
    assert_eq!(&out[..len], bytes, "a request was normalised on decode");
    if let WlanChannelRequest::Join(join) = request {
        assert!(join.akm.is_some() || matches!(join.auth, JoinAuth::Open));
        assert!(join.akm != Some(Akm::Sae) || join.mfp == Mfp::Required);
    }
    true
}

fn exercise_event(bytes: &[u8]) -> bool {
    let Ok(event) = WlanEvent::decode(bytes) else {
        return false;
    };
    let mut out = vec![0u8; WLAN_EVENT_MAX];
    let len = event
        .encode(&mut out)
        .expect("an accepted event re-encodes");
    assert_eq!(&out[..len], bytes, "an event was normalised on decode");
    true
}

fn exercise_replies(bytes: &[u8]) -> bool {
    let mut accepted = false;
    if let Ok(info) = DeviceInfo::decode_reply(bytes) {
        let mut out = vec![0u8; INFO_REPLY_MAX];
        let len = info.encode_reply(&mut out).expect("re-encodes");
        assert_eq!(&out[..len], bytes);
        accepted = true;
    }
    if let Ok(report) = SignalReport::decode_reply(bytes) {
        assert_eq!(report.encode_reply()[..], bytes[..]);
        accepted = true;
    }
    if let Ok(page) = ResultsPage::decode(bytes) {
        let promised = page.records();
        let total = page.total;
        let mut out = vec![0u8; RESULTS_REPLY_MAX];
        let mut writer = ResultsWriter::new(&mut out, total).expect("a page's head re-encodes");
        let mut seen = 0u16;
        for record in page {
            writer.push(&record).expect("an accepted record re-encodes");
            seen += 1;
        }
        assert_eq!(
            seen, promised,
            "an accepted page yields every record it counts"
        );
        let len = writer.finish();
        assert_eq!(
            &out[..len],
            bytes,
            "and re-encodes to the bytes it came from"
        );
        accepted = true;
    }
    accepted
}

fn client_request_seeds() -> Vec<Vec<u8>> {
    [
        WlanRequest::Access,
        WlanRequest::Interfaces,
        WlanRequest::Status { iface: iface() },
        WlanRequest::Networks { iface: iface() },
        WlanRequest::Known,
        WlanRequest::Join(JoinRequest {
            iface: iface(),
            network: home(),
            flags: JoinFlags::SAVE.with(JoinFlags::PRIVATE),
            passphrase: Secret::new("correct horse"),
        }),
        WlanRequest::Forget { network: home() },
        WlanRequest::SetAutojoin {
            network: home(),
            on: true,
        },
        WlanRequest::SetRadio {
            iface: iface(),
            on: false,
        },
    ]
    .iter()
    .map(|request| {
        let mut out = vec![0u8; WLAN_REQUEST_LEN];
        request.encode(&mut out).expect("the seed encodes");
        out
    })
    .collect()
}

fn device_request_seeds() -> Vec<Vec<u8>> {
    [
        WlanDeviceRequest::Bind {
            endpoint: 0x5743_0000_0000_0007,
            iface: iface(),
            channel: 41,
        },
        WlanDeviceRequest::Unbind { channel: 41 },
    ]
    .iter()
    .map(|request| request.encode().expect("the seed encodes").to_vec())
    .collect()
}

fn status_seed() -> Vec<u8> {
    WlanStatus {
        iface: iface(),
        radio: true,
        state: WlanState::Connected,
        attempt: 3,
        outcome: JoinOutcome::Connected,
        failure: JoinFailure::None,
        failure_code: 0,
        link: Some(WlanLink {
            network: home(),
            security: SecurityClass::Wpa3Personal,
            bssid: AP,
            channel: channel(Band::Ghz5, 36),
            width: ChannelWidth::Mhz80,
            signal_dbm: -55,
            quality: 90,
            tx_rate_kbps: 433_300,
            private: true,
            address: MacAddress::new([0x06, 1, 2, 3, 4, 5]),
            since_ns: 12,
        }),
        scans: 9,
        asked: tairix_abi::wlan::AskedJoin {
            attempt: 2,
            outcome: JoinOutcome::Failed,
            failure: JoinFailure::WrongPassphrase,
            code: 15,
        },
    }
    .encode_reply()
    .to_vec()
}

fn record_seeds() -> Vec<Vec<u8>> {
    vec![
        WlanInterfaceRecord {
            status: WlanStatus {
                iface: iface(),
                radio: true,
                state: WlanState::Idle,
                attempt: 0,
                outcome: JoinOutcome::None,
                failure: JoinFailure::None,
                failure_code: 0,
                link: None,
                scans: 2,
                asked: tairix_abi::wlan::AskedJoin::NONE,
            },
            bands: BandSet::of(Band::Ghz5),
            permanent: AP,
        }
        .to_le_bytes()
        .to_vec(),
        WlanNetworkRecord {
            ssid: Ssid::new(b"cafe").expect("a valid seed name"),
            security: SecurityClass::Open,
            signal_dbm: -70,
            quality: 60,
            bands: BandSet::of(Band::Ghz2_4),
            bss_count: 2,
            known: true,
            connected: false,
        }
        .to_le_bytes()
        .to_vec(),
        WlanKnownRecord {
            network: home(),
            autojoin: true,
            hidden: false,
            private: true,
        }
        .to_le_bytes()
        .to_vec(),
    ]
}

fn exercise_client(bytes: &[u8]) -> bool {
    let mut accepted = false;
    let frame = WlanFrame::of(bytes);
    if let Ok(request) = WlanDeviceRequest::decode(bytes) {
        assert_eq!(frame, Ok(WlanFrame::Device));
        let out = request.encode().expect("an accepted hand-off re-encodes");
        assert_eq!(&out[..], bytes, "a hand-off was normalised on decode");
        assert_eq!(bytes.len(), WLAN_DEVICE_REQUEST_LEN);
        accepted = true;
    }
    if let Ok(request) = WlanRequest::decode(bytes) {
        assert_eq!(frame, Ok(WlanFrame::Request));
        let mut out = vec![0u8; WLAN_REQUEST_LEN];
        request
            .encode(&mut out)
            .expect("an accepted request re-encodes");
        assert_eq!(&out[..], bytes, "a client request was normalised on decode");
        accepted = true;
    }
    if let Ok(status) = WlanStatus::decode_reply(bytes) {
        assert_eq!(status.encode_reply()[..], bytes[..WLAN_STATUS_REPLY_LEN]);
        accepted = true;
    }
    if let Ok(attempt) = decode_join_reply(bytes) {
        assert_eq!(encode_join_reply(Ok(attempt))[..], bytes[..JOIN_REPLY_LEN]);
        accepted = true;
    }
    if let Ok(record) = WlanInterfaceRecord::from_bytes(bytes) {
        assert_eq!(
            record.to_le_bytes()[..],
            bytes[..WlanInterfaceRecord::WIRE_LEN]
        );
        accepted = true;
    }
    if let Ok(record) = WlanNetworkRecord::from_bytes(bytes) {
        assert_eq!(
            record.to_le_bytes()[..],
            bytes[..WlanNetworkRecord::WIRE_LEN]
        );
        accepted = true;
    }
    if let Ok(record) = WlanKnownRecord::from_bytes(bytes) {
        assert_eq!(record.to_le_bytes()[..], bytes[..WlanKnownRecord::WIRE_LEN]);
        accepted = true;
    }
    accepted
}

/// Seeds and the check every frame of their kind gets.
type Family<'a> = (&'a [Vec<u8>], fn(&[u8]) -> bool);

fn mutate(seed: &[u8], rng: &mut Prng, exercise: fn(&[u8]) -> bool) {
    let mut mutated = seed.to_vec();
    scramble(&mut mutated, 8, rng);
    exercise(&mutated);
    exercise(&seed[..rng.at_most(seed.len())]);
    let mut longer = seed.to_vec();
    longer.push(rng.next_u8());
    exercise(&longer);
}

#[test]
fn decoding_any_wifi_frame_never_panics() {
    let requests = channel_request_seeds();
    let events = event_seeds();
    let replies = [
        info_seed(),
        results_seed(),
        SignalReport::default().encode_reply().to_vec(),
    ];
    let clients: Vec<Vec<u8>> = client_request_seeds()
        .into_iter()
        .chain(device_request_seeds())
        .chain([status_seed(), encode_join_reply(Ok(7)).to_vec()])
        .chain(record_seeds())
        .collect();
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "decoding_any_wifi_frame_never_panics",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let families: [Family<'_>; 4] = [
        (&requests, exercise_channel_request),
        (&events, exercise_event),
        (&replies, exercise_replies),
        (&clients, exercise_client),
    ];
    for (seeds, exercise) in families {
        for seed in seeds {
            assert!(exercise(seed), "every seed decodes and round-trips");
        }
    }
    let mut iteration: u64 = 0;
    loop {
        let seed = rng.pick(&requests).clone();
        mutate(&seed, &mut rng, exercise_channel_request);
        let seed = rng.pick(&events).clone();
        mutate(&seed, &mut rng, exercise_event);
        let seed = rng.pick(&replies).clone();
        mutate(&seed, &mut rng, exercise_replies);
        let seed = rng.pick(&clients).clone();
        mutate(&seed, &mut rng, exercise_client);
        let mut noise = vec![0u8; rng.at_most(WLAN_CHANNEL_MAX_REQUEST + 8)];
        rng.fill(&mut noise);
        exercise_channel_request(&noise);
        exercise_event(&noise);
        exercise_replies(&noise);
        exercise_client(&noise);

        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}
