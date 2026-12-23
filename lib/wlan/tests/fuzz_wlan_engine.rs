//! Deterministic fuzz harness for the 802.11 engine: every decoder of bytes
//! from the air, the handshakes, and the station engine itself.
//!
//! Beacons, probe responses, EAPOL frames and SAE bodies come from anyone in
//! radio range, and a radio's driver is not trusted either. The invariants
//! driven here:
//!
//! * no element list, RSNE, EAPOL-Key frame, key data, SAE body or scan
//!   record makes a decoder panic or read out of bounds;
//! * a handshake fed hostile frames never completes and never installs a key;
//! * the station engine, fed hostile events and replies amid real ones,
//!   never panics, keeps its request queue bounded, and always reports a
//!   status the client protocol can carry.
//!
//! A plain `cargo test` runs the fixed smoke sweep; `cargo xtask fuzz`
//! extends the loop to a wall-clock budget.

use std::collections::VecDeque;

use tairix_abi::driver::wlan_channel::{
    wlan_notify_endpoint_for, BssRecord, DeviceFeatures, WlanChannelRequest, WlanEvent,
    WLAN_CHANNEL_MAX_REPLY, WLAN_CHANNEL_MAX_REQUEST, WLAN_EVENT_MAX,
};
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::wlan::{
    Akm, Band, Channel, Cipher, NetworkKey, SecurityFamily, Ssid, WlanState, WlanStatus,
};
use tairix_abi::{CapabilitySummary, Origin, ProcId, TrustDomain};
use tairix_fuzzseed::Prng;
use tairix_test_wlanap::authenticator::{Authenticator, AuthenticatorConfig};
use tairix_test_wlanap::beacon::{self, ApSecurity};
use tairix_test_wlanap::radio::{radio_info, HandshakeFault, RequestRsne, SimAp, SimRadio, GROUPS};
use tairix_test_wlanap::sae::Responder;
use tairix_test_wlanap::Stream;
use tairix_wlan::bss::Bss;
use tairix_wlan::eapol::{key_data, KeyFrame};
use tairix_wlan::ie::{bss_elements, elements};
use tairix_wlan::profile::{Known, Profile};
use tairix_wlan::rsn::{negotiate, LocalCaps, Rsne};
use tairix_wlan::sae::{read_commit, read_confirm, read_header, Credential, Initiator, Step};
use tairix_wlan::sme::{Ctx, Settings, Station};
use tairix_wlan::supplicant::{HandshakeConfig, Supplicant};
use tairix_wlan::MacAddress;
use tairix_wlanchan::{Radio, WlanChannelServer};

const SMOKE_ITERATIONS: u64 = 600;
const AP: MacAddress = MacAddress::new([0x02, 0xaa, 0, 0, 0, 1]);
const STA: MacAddress = MacAddress::new([0x06, 0x11, 0x22, 0x33, 0x44, 0x55]);
/// Requests the engine may hold at once in any state: generous, finite.
const CALLS_BOUND: usize = 64;

fn scramble(frame: &mut [u8], most: usize, rng: &mut Prng) {
    if frame.is_empty() {
        return;
    }
    for _ in 0..rng.at_most(most) {
        let pos = rng.below(frame.len());
        frame[pos] ^= rng.next_u8();
    }
}

fn mutated(seed: &[u8], rng: &mut Prng) -> Vec<u8> {
    let mut out = match rng.below(4) {
        0 => seed[..rng.at_most(seed.len())].to_vec(),
        1 => {
            let mut longer = seed.to_vec();
            longer.extend((0..rng.at_most(8)).map(|_| rng.next_u8()));
            longer
        }
        _ => seed.to_vec(),
    };
    scramble(&mut out, 6, rng);
    out
}

fn channel(band: Band, number: u8) -> Channel {
    Channel::new(band, number).expect("a valid channel")
}

fn exercise_elements(ies: &[u8], caps: LocalCaps) {
    for element in elements(ies).flatten() {
        assert!(element.raw.len() >= 2 && element.raw.len() <= ies.len());
    }
    if let Ok(found) = bss_elements(ies) {
        if let Some(raw) = found.rsne {
            if let Ok(rsne) = Rsne::parse(&raw[2..]) {
                let _ = negotiate(&rsne, found.rsnxe, found.h2e_only, &caps);
            }
        }
    }
    let record = BssRecord {
        bssid: AP,
        channel: channel(Band::Ghz5, 36),
        signal_dbm: -60,
        beacon_interval: 100,
        capability: 0x0411,
        age_ms: 0,
        ies,
    };
    if let Ok(bss) = Bss::from_record(&record) {
        assert!(bss.ssid.as_bytes().len() <= 32);
    }
}

fn caps() -> LocalCaps {
    let info = radio_info(
        DeviceFeatures::SAE_HOST
            .with(DeviceFeatures::MFP)
            .with(DeviceFeatures::JOIN_ELEMENTS),
    );
    LocalCaps {
        akms: info.akms,
        ciphers: info.ciphers,
        features: info.features,
    }
}

/// A fresh supplicant, and the frames a real AP sent another station: none
/// can verify under the fresh one's keys, however they are mangled.
fn handshake_seeds(rng: &mut Stream) -> (Supplicant, Vec<Vec<u8>>) {
    let rsne = beacon::rsne(ApSecurity::Wpa2).expect("a secured AP's RSNE");
    let config = AuthenticatorConfig {
        akm: Akm::Psk,
        pairwise: Cipher::Ccmp128,
        group: Cipher::Ccmp128,
        group_mgmt: None,
        aa: AP,
        spa: STA,
        pmk: [0x42; 32],
        ap_rsne: rsne.clone(),
        ap_rsnxe: None,
        sta_ies: rsne.clone(),
    };
    let mut ap = Authenticator::new(config, GROUPS, rng);
    let mut sta = Supplicant::new(
        HandshakeConfig {
            akm: Akm::Psk,
            pairwise: Cipher::Ccmp128,
            group: Cipher::Ccmp128,
            group_mgmt: None,
            aa: AP,
            spa: STA,
            own_ies: rsne.clone(),
            ap_rsne: rsne,
            ap_rsnxe: None,
        },
        &[0x42; 32],
    );
    let m1 = ap.message_1();
    let m2 = sta
        .on_frame(&m1, rng)
        .expect("message 1 is answered")
        .reply
        .expect("with message 2");
    let m3 = ap
        .on_frame(&m2)
        .expect("message 2 verifies")
        .expect("message 3 follows");
    let rekey = ap.rekey_group(GROUPS);
    (
        Supplicant::new(sta_config(), &[0x42; 32]),
        vec![m1, m3, rekey],
    )
}

fn sta_config() -> HandshakeConfig {
    let rsne = beacon::rsne(ApSecurity::Wpa2).expect("a secured AP's RSNE");
    HandshakeConfig {
        akm: Akm::Psk,
        pairwise: Cipher::Ccmp128,
        group: Cipher::Ccmp128,
        group_mgmt: None,
        aa: AP,
        spa: STA,
        own_ies: rsne.clone(),
        ap_rsne: rsne,
        ap_rsnxe: None,
    }
}

fn exercise_eapol(supplicant: &mut Supplicant, frame: &[u8], rng: &mut Stream) {
    if let Ok(key) = KeyFrame::parse(frame) {
        let _ = key_data(key.data);
    }
    if let Ok(step) = supplicant.on_frame(frame, rng) {
        assert!(!step.authorized, "a hostile frame completed a handshake");
        assert!(step.installs.is_empty(), "a hostile frame installed a key");
    }
}

/// The bodies a real SAE responder sends a fresh initiator.
fn sae_seeds(rng: &mut Stream) -> Vec<Vec<u8>> {
    let mut ap = Responder::new(&AP, &STA, b"home", b"correct horse", false, rng);
    let (_, first) = Initiator::start(
        &STA,
        &AP,
        Credential::HuntAndPeck {
            password: b"correct horse",
        },
        rng,
    )
    .expect("a password derives an element");
    ap.on_frame(&first).expect("the commit is answered")
}

fn exercise_sae(body: &[u8], rng: &mut Stream) {
    if let Ok((_, _, rest)) = read_header(body) {
        let _ = read_commit(false, rest);
        let _ = read_commit(true, rest);
        let _ = read_confirm(rest);
    }
    if let Ok((mut initiator, _)) = Initiator::start(
        &STA,
        &AP,
        Credential::HuntAndPeck {
            password: b"correct horse",
        },
        rng,
    ) {
        if let Ok(Step::Accepted(_)) = initiator.on_frame(body) {
            panic!("a lone hostile body completed SAE");
        }
    }
}

fn wland() -> Origin {
    Origin::new(
        TrustDomain::User,
        tairix_abi::system_account::WLAND_UID,
        tairix_abi::system_account::WLAND_UID,
        27,
        ProcId::from_raw([0x27; 16]),
        CapabilitySummary::EMPTY,
        tairix_abi::ORIGIN_CONSOLE_NONE,
    )
}

fn iface() -> [u8; IF_NAME_LEN] {
    let mut name = [0u8; IF_NAME_LEN];
    name[..5].copy_from_slice(b"wlan0");
    name
}

/// A station against the simulated radio's server, corrupting what reaches
/// it.
struct Rig {
    server: WlanChannelServer,
    radio: SimRadio,
    /// The service's event port.
    inbox: VecDeque<Vec<u8>>,
    station: Station,
    known: Known,
    stream: Stream,
    now: u64,
    seen: Vec<Vec<u8>>,
    reply: Vec<u8>,
    home: NetworkKey,
    flat: NetworkKey,
}

impl Rig {
    fn new(rng: &mut Prng) -> Self {
        let mut ap = SimAp::new(
            [0x02, 0xaa, 0, 0, 0, 1],
            b"home",
            channel(Band::Ghz5, 36),
            ApSecurity::Wpa3 { h2e: true },
            b"correct horse",
        );
        ap.signal_dbm = -60;
        let other = SimAp::new(
            [0x02, 0xbb, 0, 0, 0, 1],
            b"flat",
            channel(Band::Ghz2_4, 6),
            ApSecurity::Wpa2,
            b"flat pass",
        );
        let features = DeviceFeatures::SAE_HOST
            .with(DeviceFeatures::MFP)
            .with(DeviceFeatures::JOIN_ELEMENTS)
            .with(DeviceFeatures::SET_ADDRESS)
            .with(DeviceFeatures::SCAN_ADDRESS)
            .with(DeviceFeatures::SIGNAL_THRESHOLDS);
        let mut server = WlanChannelServer::default();
        let mut radio = SimRadio::new(radio_info(features), vec![ap, other], rng.next_u64());
        radio.handshake_fault = (rng.below(2) == 0).then_some(HandshakeFault::FirstEarly);
        radio.request_rsne = match rng.below(4) {
            0 => RequestRsne::Untold,
            1 => RequestRsne::Carried,
            _ => {
                let rsne = beacon::rsne(ApSecurity::Wpa2).expect("a secured AP's RSNE");
                RequestRsne::Replaced(mutated(&rsne, rng))
            }
        };
        let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
        let mut attach = [0u8; WLAN_CHANNEL_MAX_REQUEST];
        let notify_endpoint = wlan_notify_endpoint_for(wland().pid(), 0).expect("a slot");
        let len = WlanChannelRequest::Attach { notify_endpoint }
            .encode(&mut attach)
            .expect("an attach encodes");
        server.handle(&mut radio, &wland(), &attach[..len], 0, &mut reply);
        let network = |ssid: &[u8]| NetworkKey {
            ssid: Ssid::new(ssid).expect("a valid name"),
            family: SecurityFamily::Personal,
        };
        let (home, flat) = (network(b"home"), network(b"flat"));
        let mut known = Known::new(&[3; 32]);
        known
            .insert(Profile::new(home, b"correct horse").expect("a valid passphrase"))
            .expect("room");
        known
            .insert(Profile::new(flat, b"flat pass").expect("a valid passphrase"))
            .expect("room");
        let mut stream = Stream::new(rng.next_u64());
        let station = Station::new(
            radio.info(),
            Settings {
                radio: true,
                country: *b"GB",
            },
            &mut Ctx {
                now_ns: 0,
                rng: &mut stream,
                known: &known,
                adhoc: None,
            },
        );
        Self {
            server,
            radio,
            inbox: VecDeque::new(),
            station,
            known,
            stream,
            now: 0,
            seen: Vec::new(),
            reply,
            home,
            flat,
        }
    }

    /// The next event at the service's port.
    fn next_event(&mut self) -> Option<Vec<u8>> {
        self.server.collect(&mut self.radio, self.now);
        let inbox = &mut self.inbox;
        self.server.flush(&mut self.radio, |_, frame| {
            inbox.push_back(frame.to_vec());
            Ok(())
        });
        self.inbox.pop_front()
    }

    /// Deliver the next call's reply or the next event, either perhaps
    /// mangled.
    fn deliver(&mut self, rng: &mut Prng) {
        if let Some(call) = self.station.next_call() {
            let len = self
                .server
                .handle(
                    &mut self.radio,
                    &wland(),
                    call.frame(),
                    self.now,
                    &mut self.reply,
                )
                .reply_len();
            let mut answer = self.reply[..len].to_vec();
            if rng.below(8) == 0 {
                answer = mutated(&answer, rng);
            }
            let mut ctx = Ctx {
                now_ns: self.now,
                rng: &mut self.stream,
                known: &self.known,
                adhoc: None,
            };
            self.station.on_reply(&mut ctx, call.purpose(), &answer);
        } else if let Some(frame) = self.next_event() {
            let frame = if rng.below(8) == 0 {
                mutated(&frame, rng)
            } else {
                frame
            };
            self.event(&frame);
            self.seen.push(frame);
        }
    }

    fn event(&mut self, frame: &[u8]) {
        if let Ok(event) = WlanEvent::decode(frame) {
            let mut ctx = Ctx {
                now_ns: self.now,
                rng: &mut self.stream,
                known: &self.known,
                adhoc: None,
            };
            self.station.on_event(&mut ctx, &event);
        }
    }

    /// A forged event: a mangled one seen before, or noise.
    fn forge(&mut self, rng: &mut Prng) {
        let frame = if self.seen.is_empty() {
            let mut noise = vec![0u8; 64];
            rng.fill(&mut noise);
            noise
        } else {
            let index = rng.below(self.seen.len());
            mutated(&self.seen[index], rng)
        };
        self.event(&frame[..frame.len().min(WLAN_EVENT_MAX)]);
    }

    fn command(&mut self, rng: &mut Prng) {
        let (home, flat) = (self.home, self.flat);
        let choice = rng.below(6);
        let network = if rng.below(2) == 0 { home } else { flat };
        let hidden = rng.below(4) == 0;
        let on = rng.below(3) != 0;
        let mut ctx = Ctx {
            now_ns: self.now,
            rng: &mut self.stream,
            known: &self.known,
            adhoc: None,
        };
        let station = &mut self.station;
        match choice {
            0 => {
                let _ = station.join(&mut ctx, network, hidden);
            }
            1 => station.disconnect(&mut ctx),
            2 => {
                let _ = station.scan(&mut ctx);
            }
            3 => station.set_radio(on),
            4 => station.forget(&mut ctx, &home),
            _ => station.resume_autojoin(&mut ctx),
        }
    }

    /// Answer every call held and check the engine's invariants.
    fn settle(&mut self) {
        while self.station.next_event().is_some() {}
        let pending = std::iter::from_fn(|| self.station.next_call()).collect::<Vec<_>>();
        assert!(
            pending.len() <= CALLS_BOUND,
            "{} calls pending",
            pending.len()
        );
        for call in pending {
            let len = self
                .server
                .handle(
                    &mut self.radio,
                    &wland(),
                    call.frame(),
                    self.now,
                    &mut self.reply,
                )
                .reply_len();
            let answer = self.reply[..len].to_vec();
            let mut ctx = Ctx {
                now_ns: self.now,
                rng: &mut self.stream,
                known: &self.known,
                adhoc: None,
            };
            self.station.on_reply(&mut ctx, call.purpose(), &answer);
        }
        let status = self.station.status(iface());
        assert_eq!(
            WlanStatus::decode_reply(&status.encode_reply()),
            Ok(status),
            "an uncarriable status"
        );
        assert!(status.state != WlanState::Connected || status.link.is_some());
    }
}

/// Drive a station against the simulated radio for `steps` steps drawn from
/// `rng`.
fn exercise_station(rng: &mut Prng, steps: usize) {
    let mut rig = Rig::new(rng);
    for _ in 0..steps {
        match rng.below(10) {
            0..=4 => rig.deliver(rng),
            5 => rig.forge(rng),
            6 => {
                rig.now += u64::from(rng.next_u32() % 4_000) * tairix_abi::time::NANOS_PER_MILLI;
                if rig.station.next_deadline().is_some_and(|at| at <= rig.now) {
                    let mut ctx = Ctx {
                        now_ns: rig.now,
                        rng: &mut rig.stream,
                        known: &rig.known,
                        adhoc: None,
                    };
                    rig.station.on_timer(&mut ctx);
                }
            }
            7 => rig.command(rng),
            8 => rig.radio.deauthenticate(u16::from(rng.next_u8())),
            _ => {
                let radio = &mut rig.radio;
                let bssid = if rng.below(2) == 0 {
                    radio.aps[0].bssid
                } else {
                    radio.aps[1].bssid
                };
                radio.set_signal(bssid, i8::from_le_bytes([rng.next_u8()]));
            }
        }
        rig.settle();
    }
}

#[test]
fn nothing_from_the_air_or_the_radio_breaks_the_engine() {
    let caps = caps();
    let mut stream = Stream::new(5);
    let beacons: Vec<Vec<u8>> = [
        ApSecurity::Open,
        ApSecurity::Wpa2,
        ApSecurity::Wpa2Protected,
        ApSecurity::Wpa3 { h2e: true },
        ApSecurity::Transition { h2e: false },
    ]
    .into_iter()
    .map(|security| beacon::elements(b"home", 36, security))
    .collect();
    let (mut supplicant, eapol) = handshake_seeds(&mut stream);
    let sae = sae_seeds(&mut stream);
    for beacon in &beacons {
        assert!(bss_elements(beacon).is_ok(), "every beacon seed reads");
    }
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "nothing_from_the_air_or_the_radio_breaks_the_engine",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let mut iteration: u64 = 0;
    loop {
        exercise_elements(&mutated(rng.pick(&beacons), &mut rng), caps);
        let mut noise = vec![0u8; rng.at_most(300)];
        rng.fill(&mut noise);
        exercise_elements(&noise, caps);
        exercise_eapol(
            &mut supplicant,
            &mutated(rng.pick(&eapol), &mut rng),
            &mut stream,
        );
        exercise_sae(&mutated(rng.pick(&sae), &mut rng), &mut stream);
        if iteration.is_multiple_of(50) {
            exercise_station(&mut rng, 400);
        }
        iteration += 1;
        if !tairix_fuzzseed::within_budget(deadline) && iteration >= SMOKE_ITERATIONS {
            break;
        }
    }
}
