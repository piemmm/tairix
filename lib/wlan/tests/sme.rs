//! The station management engine end to end, against a simulated full-MAC
//! radio among simulated access points running the real handshakes.

use std::collections::VecDeque;

use tairix_abi::driver::wlan_channel::{
    wlan_notify_endpoint_for, DeviceFeatures, KeyKind, WlanChannelRequest, WlanEvent,
    WLAN_CHANNEL_MAX_REPLY, WLAN_CHANNEL_MAX_REQUEST,
};
use tairix_abi::net_ipc::IF_NAME_LEN;
use tairix_abi::wlan::{
    Akm, Band, Channel, IfName, JoinFailure, JoinOutcome, NetworkKey, SecurityFamily, Ssid,
    WlanState,
};
use tairix_abi::{CapabilitySummary, Origin, ProcId, TrustDomain};
use tairix_test_wlanap::authenticator::GroupKeys;
use tairix_test_wlanap::beacon::{self, ApSecurity};
use tairix_test_wlanap::radio::{
    radio_info, HandshakeFault, Op, RequestRsne, SimAp, SimRadio, GROUPS,
};
use tairix_test_wlanap::Stream;
use tairix_wlan::profile::{Known, Profile};
use tairix_wlan::sme::{
    Ctx, Purpose, Refused, Settings, Station, StationEvent, JOIN_DEADLINE_NS, SCAN_DEADLINE_NS,
    SCAN_INTERVAL_MAX_NS,
};
use tairix_wlan::status::REASON_IE_IN_4WAY_DIFFERS;
use tairix_wlan::MacAddress;
use tairix_wlanchan::{Radio, WlanChannelServer};

const SECOND: u64 = tairix_abi::time::NANOS_PER_SEC_U64;
const HOME_A: [u8; 6] = [0x02, 0xaa, 0, 0, 0, 1];
const HOME_B: [u8; 6] = [0x02, 0xaa, 0, 0, 0, 2];
const WORK: [u8; 6] = [0x02, 0xbb, 0, 0, 0, 1];

fn iface() -> IfName {
    let mut name = [0u8; IF_NAME_LEN];
    name[..5].copy_from_slice(b"wlan0");
    name
}

fn channel(band: Band, number: u8) -> Channel {
    Channel::new(band, number).unwrap()
}

fn key(ssid: &[u8], family: SecurityFamily) -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(ssid).unwrap(),
        family,
    }
}

fn personal(ssid: &[u8]) -> NetworkKey {
    key(ssid, SecurityFamily::Personal)
}

fn profile(ssid: &[u8], passphrase: &[u8]) -> Profile {
    let family = if passphrase.is_empty() {
        SecurityFamily::Open
    } else {
        SecurityFamily::Personal
    };
    Profile::new(key(ssid, family), passphrase).unwrap()
}

fn host_sae() -> DeviceFeatures {
    rsne_only().with(DeviceFeatures::JOIN_ELEMENTS)
}

/// A host-SAE radio whose association request carries the RSNE alone.
fn rsne_only() -> DeviceFeatures {
    DeviceFeatures::SAE_HOST
        .with(DeviceFeatures::MFP)
        .with(DeviceFeatures::SCAN_ADDRESS)
        .with(DeviceFeatures::SET_ADDRESS)
        .with(DeviceFeatures::POWER_SAVE)
        .with(DeviceFeatures::SIGNAL_THRESHOLDS)
}

fn home(security: ApSecurity) -> SimAp {
    SimAp::new(
        HOME_A,
        b"home",
        channel(Band::Ghz5, 36),
        security,
        b"correct horse",
    )
}

/// Another access point of that network, hardly heard.
fn near(security: ApSecurity) -> SimAp {
    let mut ap = SimAp::new(
        HOME_B,
        b"home",
        channel(Band::Ghz2_4, 1),
        security,
        b"correct horse",
    );
    ap.signal_dbm = -88;
    ap
}

struct World {
    station: Station,
    server: WlanChannelServer,
    radio: SimRadio,
    /// The service's event port.
    inbox: VecDeque<Vec<u8>>,
    known: Known,
    adhoc: Option<Profile>,
    rng: Stream,
    now: u64,
    events: Vec<StationEvent>,
    /// The radio never answers a departure, as one wedged mid-leave.
    leave_unanswered: bool,
}

/// The wireless service's attested origin.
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

/// Attach to `radio` as the wireless service does and start a station on it
/// at `country`.
fn world_on(mut radio: SimRadio, profiles: Vec<Profile>, country: [u8; 2]) -> World {
    let mut server = WlanChannelServer::default();
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    let notify_endpoint = wlan_notify_endpoint_for(wland().pid(), 0).unwrap();
    let len = WlanChannelRequest::Attach { notify_endpoint }
        .encode(&mut frame)
        .unwrap();
    let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
    server.handle(&mut radio, &wland(), &frame[..len], 0, &mut reply);
    let mut known = Known::new(&[7; 32]);
    for profile in profiles {
        known.insert(profile).unwrap();
    }
    let mut rng = Stream::new(2);
    let info = radio.info();
    let station = Station::new(
        info,
        Settings {
            radio: true,
            country,
        },
        &mut Ctx {
            now_ns: 0,
            rng: &mut rng,
            known: &known,
            adhoc: None,
        },
    );
    let mut world = World {
        station,
        server,
        radio,
        inbox: VecDeque::new(),
        known,
        adhoc: None,
        rng,
        now: 0,
        events: Vec::new(),
        leave_unanswered: false,
    };
    world.pump();
    world
}

impl World {
    fn new(features: DeviceFeatures, aps: Vec<SimAp>, profiles: Vec<Profile>) -> Self {
        world_on(
            SimRadio::new(radio_info(features), aps, 1),
            profiles,
            *b"GB",
        )
    }

    fn radio(&self) -> &SimRadio {
        &self.radio
    }

    fn radio_mut(&mut self) -> &mut SimRadio {
        &mut self.radio
    }

    fn with<R>(&mut self, act: impl FnOnce(&mut Station, &mut Ctx<'_>) -> R) -> R {
        let mut ctx = Ctx {
            now_ns: self.now,
            rng: &mut self.rng,
            known: &self.known,
            adhoc: self.adhoc.as_ref(),
        };
        let out = act(&mut self.station, &mut ctx);
        self.pump();
        out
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

    /// Deliver every call, reply, event and due timer until the engine
    /// waits on time.
    fn pump(&mut self) {
        let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
        loop {
            let event = self.next_event();
            let mut ctx = Ctx {
                now_ns: self.now,
                rng: &mut self.rng,
                known: &self.known,
                adhoc: self.adhoc.as_ref(),
            };
            if let Some(call) = self.station.next_call() {
                if self.leave_unanswered && call.purpose() == Purpose::Leave {
                    continue;
                }
                let len = self
                    .server
                    .handle(
                        &mut self.radio,
                        &wland(),
                        call.frame(),
                        self.now,
                        &mut reply,
                    )
                    .reply_len();
                self.station
                    .on_reply(&mut ctx, call.purpose(), &reply[..len]);
                if let Some(frame) = event {
                    let event = WlanEvent::decode(&frame).unwrap();
                    self.station.on_event(&mut ctx, &event);
                }
            } else if let Some(frame) = event {
                let event = WlanEvent::decode(&frame).unwrap();
                self.station.on_event(&mut ctx, &event);
            } else if self
                .station
                .next_deadline()
                .is_some_and(|at| at <= self.now)
            {
                self.station.on_timer(&mut ctx);
            } else {
                break;
            }
            while let Some(event) = self.station.next_event() {
                self.events.push(event);
            }
        }
        while let Some(event) = self.station.next_event() {
            self.events.push(event);
        }
    }

    /// Let `ns` pass, waking the engine at each deadline on the way.
    fn advance(&mut self, ns: u64) {
        let until = self.now + ns;
        while let Some(at) = self.station.next_deadline().filter(|at| *at <= until) {
            self.now = self.now.max(at);
            self.pump();
        }
        self.now = until;
        self.pump();
    }

    fn state(&self) -> WlanState {
        self.station.state()
    }

    fn connected(&self) -> Vec<(NetworkKey, MacAddress, bool, Option<Akm>)> {
        self.events
            .iter()
            .filter_map(|event| match *event {
                StationEvent::Connected {
                    network,
                    bssid,
                    roam,
                    akm,
                    ..
                } => Some((network, bssid, roam, akm)),
                _ => None,
            })
            .collect()
    }

    fn failures(&self) -> Vec<JoinFailure> {
        self.events
            .iter()
            .filter_map(|event| match *event {
                StationEvent::JoinFailed { failure, .. } => Some(failure),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn an_open_network_in_range_is_joined_on_its_own() {
    let cafe = SimAp::new(
        WORK,
        b"cafe",
        channel(Band::Ghz2_4, 6),
        ApSecurity::Open,
        b"",
    );
    let world = World::new(
        DeviceFeatures::empty(),
        vec![cafe],
        vec![profile(b"cafe", b"")],
    );
    assert_eq!(world.state(), WlanState::Connected);
    assert_eq!(
        world.connected(),
        [(
            key(b"cafe", SecurityFamily::Open),
            MacAddress::new(WORK),
            false,
            None
        )]
    );
    let (_, attachment) = world.radio().ports[0];
    assert!(!attachment.roam && attachment.network != 0);
    assert!(world.radio().keys.is_empty());
    let status = world.station.status(iface());
    assert_eq!(status.outcome, JoinOutcome::Connected);
    assert_eq!(status.link.unwrap().bssid, MacAddress::new(WORK));
}

#[test]
fn wpa2_joins_through_the_host_handshake_and_installs_its_keys() {
    let world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(
        world.connected(),
        [(
            personal(b"home"),
            MacAddress::new(HOME_A),
            false,
            Some(Akm::Psk)
        )]
    );
    let kinds: Vec<KeyKind> = world.radio().keys.iter().map(|key| key.kind).collect();
    assert_eq!(kinds, [KeyKind::Pairwise, KeyKind::Group]);
    assert_eq!(world.radio().keys[1].key, GROUPS.gtk);
    assert_eq!(world.radio().joins[0].auth, 0);
}

#[test]
fn a_protected_wpa2_network_installs_its_integrity_key() {
    let world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2Protected)],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.connected()[0].3, Some(Akm::PskSha256));
    assert!(world
        .radio()
        .keys
        .iter()
        .any(|key| key.kind == KeyKind::Igtk && key.key == GROUPS.igtk));
}

#[test]
fn wpa3_joins_by_sae_and_rejoins_from_the_cached_pmk() {
    for h2e in [false, true] {
        let mut world = World::new(
            host_sae(),
            vec![home(ApSecurity::Wpa3 { h2e })],
            vec![profile(b"home", b"correct horse")],
        );
        assert_eq!(world.connected()[0].3, Some(Akm::Sae), "h2e {h2e}");
        assert_eq!(world.radio().joins[0].auth, 1);
        assert_eq!(
            world.radio().sae_h2e,
            [h2e],
            "hash-to-element where offered"
        );
        world.radio_mut().deauthenticate(4);
        world.pump();
        world.advance(SECOND);
        assert_eq!(world.state(), WlanState::Connected, "h2e {h2e}");
        let rejoin = &world.radio().joins[1];
        assert!(
            rejoin.auth == 0 && rejoin.pmkid,
            "the cached PMK is named instead of SAE"
        );
        assert_eq!(world.connected().len(), 2);
    }
}

/// A radio that writes `rsne` into its association requests, in place of the
/// one it is given.
fn rewriting(rsne: Vec<u8>, aps: Vec<SimAp>, known: Profile) -> World {
    let mut radio = SimRadio::new(radio_info(host_sae()), aps, 1);
    radio.request_rsne = RequestRsne::Replaced(rsne);
    world_on(radio, vec![known], *b"GB")
}

fn rsne(security: ApSecurity) -> Vec<u8> {
    beacon::rsne(security).unwrap()
}

/// Regression: message 2 repeated the RSNE the radio was given, not the one
/// it sent, so an AP that had been sent another ended the handshake at once
/// and the right passphrase was reported wrong.
#[test]
fn the_handshake_repeats_what_the_radio_sent_not_what_it_was_asked_to() {
    let world = rewriting(
        rsne(ApSecurity::Wpa2),
        vec![home(ApSecurity::Wpa2Capable)],
        profile(b"home", b"correct horse"),
    );
    assert_eq!(world.failures(), []);
    assert_eq!(world.connected()[0].3, Some(Akm::Psk));
    let kinds: Vec<KeyKind> = world.radio().keys.iter().map(|key| key.kind).collect();
    assert_eq!(
        kinds,
        [KeyKind::Pairwise, KeyKind::Group],
        "the request offered no protection, so the AP gives no integrity key"
    );
    assert!(world.events.contains(&StationEvent::RequestRewritten {
        network: personal(b"home"),
        asked: rsne(ApSecurity::Wpa2Capable),
        sent: rsne(ApSecurity::Wpa2),
    }));
}

#[test]
fn a_request_sent_as_asked_keeps_its_protection_whether_or_not_the_radio_says() {
    for untold in [false, true] {
        let mut radio = SimRadio::new(
            radio_info(host_sae()),
            vec![home(ApSecurity::Wpa2Capable)],
            1,
        );
        if untold {
            radio.request_rsne = RequestRsne::Untold;
        }
        let world = world_on(radio, vec![profile(b"home", b"correct horse")], *b"GB");
        assert_eq!(world.state(), WlanState::Connected, "untold {untold}");
        assert!(world
            .radio()
            .keys
            .iter()
            .any(|key| key.kind == KeyKind::Igtk));
        assert!(!world
            .events
            .iter()
            .any(|event| matches!(event, StationEvent::RequestRewritten { .. })));
    }
}

#[test]
fn a_request_for_other_security_than_was_asked_ends_the_join() {
    let mut unprotected = rsne(ApSecurity::Wpa2Protected);
    let capabilities = unprotected.len() - 2;
    unprotected[capabilities..].fill(0);
    for (security, sent, why) in [
        (
            ApSecurity::Wpa2Protected,
            unprotected,
            "no protection where it is required",
        ),
        (
            ApSecurity::Wpa2,
            rsne(ApSecurity::Wpa2Protected),
            "another AKM",
        ),
        (ApSecurity::Wpa2, vec![48, 1, 1], "no RSNE that can be read"),
    ] {
        let world = rewriting(
            sent.clone(),
            vec![home(security)],
            profile(b"home", b"correct horse"),
        );
        assert_eq!(world.failures(), [JoinFailure::DeviceFault], "{why}");
        assert!(world.radio().keys.is_empty(), "{why}");
        assert_eq!(world.radio().disconnects.len(), 1, "the AP is left: {why}");
        assert!(
            world.events.contains(&StationEvent::RequestRewritten {
                network: personal(b"home"),
                asked: rsne(security),
                sent,
            }),
            "{why}"
        );
    }
}

/// Regression: a handshake frame that reached the host before the word of
/// the association was dropped, and the join waited for the AP to send it
/// again.
#[test]
fn a_handshake_begun_before_the_association_is_told_is_answered_at_once() {
    for security in [ApSecurity::Wpa2, ApSecurity::Wpa3 { h2e: true }] {
        let mut radio = SimRadio::new(radio_info(host_sae()), vec![home(security)], 1);
        radio.handshake_fault = Some(HandshakeFault::FirstEarly);
        let world = world_on(radio, vec![profile(b"home", b"correct horse")], *b"GB");
        assert_eq!(world.state(), WlanState::Connected, "{security:?}");
    }
}

#[test]
fn an_ap_that_says_the_elements_differ_does_not_blame_the_passphrase() {
    for (reason, failure) in [
        (15, JoinFailure::WrongPassphrase),
        (REASON_IE_IN_4WAY_DIFFERS, JoinFailure::Refused),
    ] {
        let mut radio = SimRadio::new(radio_info(host_sae()), vec![home(ApSecurity::Wpa2)], 1);
        radio.leave_on = Some((Op::EapolTx, reason));
        let world = world_on(radio, vec![profile(b"home", b"correct horse")], *b"GB");
        assert_eq!(world.failures(), [failure], "reason {reason}");
        let status = world.station.status(iface());
        assert_eq!(status.failure_code, reason);
    }
}

/// Regression: a radio whose association request carries the RSNE alone ran
/// hash-to-element, and its message 2 named an RSNXE the request never
/// carried, so the AP refused the handshake.
#[test]
fn a_radio_carrying_the_rsne_alone_joins_wpa3_by_hunting_and_pecking() {
    let world = World::new(
        rsne_only(),
        vec![home(ApSecurity::Wpa3 { h2e: true })],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.connected()[0].3, Some(Akm::Sae));
    assert_eq!(world.radio().sae_h2e, [false]);
    assert_eq!(world.state(), WlanState::Connected);
}

#[test]
fn a_cached_pmk_the_ap_forgot_falls_back_to_sae() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa3 { h2e: true })],
        vec![profile(b"home", b"correct horse")],
    );
    world.radio_mut().forget_pmksa();
    world.radio_mut().deauthenticate(4);
    world.pump();
    world.advance(SECOND);
    assert_eq!(world.state(), WlanState::Connected);
    let auths: Vec<(u8, bool)> = world
        .radio()
        .joins
        .iter()
        .map(|join| (join.auth, join.pmkid))
        .collect();
    assert_eq!(auths, [(1, false), (0, true), (1, false)]);
    assert_ne!(
        world.radio().joins[1].join,
        world.radio().joins[2].join,
        "the join SAE runs on is the radio's own, so nothing the refused one left in flight is taken for it"
    );
    assert!(
        world.failures().is_empty(),
        "a refused PMKID is not a failure: {:?}",
        world.failures()
    );
}

#[test]
fn a_cached_pmk_whose_handshake_fails_is_not_offered_again() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa3 { h2e: true })],
        vec![profile(b"home", b"correct horse")],
    );
    world.radio_mut().stale_pmksa();
    world.radio_mut().deauthenticate(4);
    world.pump();
    world.advance(SCAN_INTERVAL_MAX_NS * 2);
    let offered = world.radio().joins.iter().filter(|join| join.pmkid).count();
    assert_eq!(
        offered, 1,
        "a cache that failed its handshake is not offered again"
    );
    assert_eq!(world.state(), WlanState::Connected, "SAE afresh joins it");
}

#[test]
fn a_wrong_wpa2_passphrase_is_reported_and_retried_only_a_strike_or_two() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"wrong guess")],
    );
    assert_eq!(world.failures(), [JoinFailure::WrongPassphrase]);
    assert_eq!(
        world.station.status(iface()).failure,
        JoinFailure::WrongPassphrase
    );
    world.advance(SCAN_INTERVAL_MAX_NS * 8);
    assert_eq!(
        world.radio().joins.len(),
        usize::from(tairix_wlan::sme::CREDENTIAL_STRIKES),
        "one lost frame is no verdict, but a credential refused three times in a row is not tried again on its own"
    );
    world.adhoc = Some(profile(b"home", b"correct horse"));
    world
        .with(|station, ctx| station.join(ctx, personal(b"home"), false))
        .unwrap();
    assert_eq!(
        world.state(),
        WlanState::Connected,
        "an explicit join with a new passphrase is tried"
    );
}

/// Regression: the radio joined a remembered network as soon as the join
/// asked for failed, and the status said only how its own join stood, so
/// whoever asked never learned why theirs failed.
#[test]
fn a_join_asked_for_keeps_its_failure_while_the_radio_joins_on_its_own() {
    let office = SimAp::new(
        WORK,
        b"office",
        channel(Band::Ghz2_4, 6),
        ApSecurity::Wpa2,
        b"office secret",
    );
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2), office],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.state(), WlanState::Connected);
    world.adhoc = Some(profile(b"office", b"wrong guess"));
    let asked = world
        .with(|station, ctx| station.join(ctx, personal(b"office"), false))
        .unwrap();
    world.advance(SCAN_INTERVAL_MAX_NS * 2);
    let status = world.station.status(iface());
    assert_ne!(status.attempt, asked, "the radio joined on its own since");
    assert_eq!(
        (
            status.asked.attempt,
            status.asked.outcome,
            status.asked.failure
        ),
        (asked, JoinOutcome::Failed, JoinFailure::WrongPassphrase)
    );
}

#[test]
fn a_join_asked_for_tries_a_bss_that_failed_moments_ago() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"wrong guess")],
    );
    assert_eq!(world.failures(), [JoinFailure::WrongPassphrase]);
    world.adhoc = Some(profile(b"home", b"correct horse"));
    world
        .with(|station, ctx| station.join(ctx, personal(b"home"), false))
        .unwrap();
    assert_eq!(
        world.state(),
        WlanState::Connected,
        "the person's retry is not refused the access point that just failed"
    );
}

#[test]
fn a_wrong_sae_password_is_reported() {
    for h2e in [false, true] {
        let mut world = World::new(
            host_sae(),
            vec![home(ApSecurity::Wpa3 { h2e })],
            vec![profile(b"home", b"not the password")],
        );
        world.advance(10 * SECOND);
        assert_eq!(
            world.failures(),
            [JoinFailure::WrongPassphrase],
            "h2e {h2e}"
        );
        assert_eq!(world.radio().joins.len(), 1);
    }
}

#[test]
fn a_transition_network_is_joined_with_sae_where_the_radio_can() {
    let ap = home(ApSecurity::Transition { h2e: false });
    let sae = World::new(
        host_sae(),
        vec![ap.clone()],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(sae.connected()[0].3, Some(Akm::Sae));
    let psk_only = World::new(
        DeviceFeatures::MFP,
        vec![ap],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(psk_only.connected()[0].3, Some(Akm::Psk));
}

#[test]
fn a_raw_psk_joins_a_transition_network_by_psk() {
    let hex = b"8b0f0eb34fa1ee4f0bc6e4a3bac5df9d3a3a4a87b6e8fe7a0bd49d3c1c18c1e6";
    let ap = home(ApSecurity::Transition { h2e: false });
    let mut world = World::new(host_sae(), vec![ap], vec![profile(b"home", hex)]);
    world.advance(10 * SECOND);
    assert_eq!(
        world.radio().joins[0].akm,
        Some(Akm::Psk),
        "where a network takes a PSK, sixty-four hex digits are one"
    );
}

#[test]
fn sixty_four_hex_digits_are_a_wpa3_only_network_s_password() {
    let hex = b"8b0f0eb34fa1ee4f0bc6e4a3bac5df9d3a3a4a87b6e8fe7a0bd49d3c1c18c1e6";
    let ap = home(ApSecurity::Wpa3 { h2e: false }).with_passphrase(hex);
    let world = World::new(host_sae(), vec![ap], vec![profile(b"home", hex)]);
    assert_eq!(
        world.connected()[0].3,
        Some(Akm::Sae),
        "where none is taken, SAE has them as a password"
    );
}

#[test]
fn a_radio_that_cannot_relay_sae_joins_by_offload() {
    let offload = DeviceFeatures::SAE_OFFLOAD.with(DeviceFeatures::MFP);
    let world = World::new(
        offload,
        vec![home(ApSecurity::Wpa3 { h2e: false })],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.connected()[0].3, Some(Akm::Sae));
    assert_eq!(world.radio().joins[0].auth, 2);
    assert!(world.radio().keys.is_empty(), "the firmware keyed the link");
    let wrong = World::new(
        offload,
        vec![home(ApSecurity::Wpa3 { h2e: false })],
        vec![profile(b"home", b"guess guess")],
    );
    assert_eq!(wrong.failures(), [JoinFailure::WrongPassphrase]);
}

#[test]
fn a_network_not_in_range_is_not_found() {
    let mut world = World::new(host_sae(), vec![home(ApSecurity::Wpa2)], vec![]);
    world.adhoc = Some(profile(b"elsewhere", b"correct horse"));
    let join = world
        .with(|station, ctx| station.join(ctx, personal(b"elsewhere"), false))
        .unwrap();
    assert_eq!(world.failures(), [JoinFailure::NotFound]);
    let status = world.station.status(iface());
    assert_eq!(
        (status.attempt, status.outcome, status.failure),
        (join, JoinOutcome::Failed, JoinFailure::NotFound)
    );
}

#[test]
fn a_hidden_network_is_probed_for_by_name() {
    let mut ap = home(ApSecurity::Wpa2);
    ap.hidden = true;
    let mut hidden = profile(b"home", b"correct horse");
    hidden.hidden = true;
    let world = World::new(host_sae(), vec![ap], vec![hidden]);
    assert!(world.radio().scans[0]
        .ssids
        .contains(&Ssid::new(b"home").unwrap()));
    assert_eq!(world.state(), WlanState::Connected);
}

#[test]
fn a_weak_link_roams_to_a_much_better_bss_of_its_network() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2), near(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.radio().associated(), Some(MacAddress::new(HOME_A)));
    world.radio_mut().set_signal(MacAddress::new(HOME_B), -50);
    world.radio_mut().set_signal(MacAddress::new(HOME_A), -80);
    world.pump();
    world.advance(SECOND);
    assert_eq!(world.radio().associated(), Some(MacAddress::new(HOME_B)));
    let last = world.connected().last().copied().unwrap();
    assert_eq!((last.1, last.2), (MacAddress::new(HOME_B), true));
    let (_, attachment) = *world.radio().ports.last().unwrap();
    assert!(attachment.roam, "a roam keeps the stack's addresses");
    assert_eq!(
        attachment.network,
        world.radio().ports[0].1.network,
        "the network's identity is the same"
    );
}

#[test]
fn a_roam_is_held_to_the_protection_the_link_came_to_have() {
    for (sent, roams) in [(ApSecurity::Wpa2Capable, false), (ApSecurity::Wpa2, true)] {
        let mut world = rewriting(
            rsne(sent),
            vec![home(ApSecurity::Wpa2Capable), near(ApSecurity::Wpa2)],
            profile(b"home", b"correct horse"),
        );
        assert_eq!(world.radio().associated(), Some(MacAddress::new(HOME_A)));
        world.radio_mut().set_signal(MacAddress::new(HOME_B), -50);
        world.radio_mut().set_signal(MacAddress::new(HOME_A), -80);
        world.pump();
        world.advance(SECOND);
        let stands = if roams { HOME_B } else { HOME_A };
        assert_eq!(
            world.radio().associated(),
            Some(MacAddress::new(stands)),
            "a link by a request for {sent:?}"
        );
    }
}

#[test]
fn a_bss_only_somewhat_better_is_not_roamed_to() {
    let mut near = SimAp::new(
        HOME_B,
        b"home",
        channel(Band::Ghz5, 149),
        ApSecurity::Wpa2,
        b"correct horse",
    );
    near.signal_dbm = -88;
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2), near],
        vec![profile(b"home", b"correct horse")],
    );
    world.radio_mut().set_signal(MacAddress::new(HOME_B), -76);
    world.radio_mut().set_signal(MacAddress::new(HOME_A), -80);
    world.pump();
    world.advance(SECOND);
    assert_eq!(world.radio().associated(), Some(MacAddress::new(HOME_A)));
    assert_eq!(world.radio().joins.len(), 1);
}

#[test]
fn a_lost_link_is_rejoined_on_its_own() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    world.radio_mut().deauthenticate(4);
    world.pump();
    assert!(world.events.iter().any(|event| matches!(
        event,
        StationEvent::Disconnected {
            by_peer: true,
            requested: false,
            reason: 4,
            ..
        }
    )));
    world.advance(SECOND);
    assert_eq!(world.state(), WlanState::Connected);
    assert_eq!(world.connected().len(), 2);
}

#[test]
fn an_explicit_disconnect_stops_joining_until_asked() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    world.with(Station::disconnect);
    assert_eq!(world.state(), WlanState::Idle);
    assert_eq!(world.radio().disconnects, [3]);
    world.advance(SCAN_INTERVAL_MAX_NS * 2);
    assert_eq!(world.radio().joins.len(), 1);
    world
        .with(|station, ctx| station.join(ctx, personal(b"home"), false))
        .unwrap();
    assert_eq!(world.state(), WlanState::Connected);
}

#[test]
fn joining_another_network_leaves_the_first() {
    let work = SimAp::new(
        WORK,
        b"work",
        channel(Band::Ghz5, 149),
        ApSecurity::Wpa2,
        b"office pass",
    );
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2), work],
        vec![
            profile(b"home", b"correct horse"),
            profile(b"work", b"office pass"),
        ],
    );
    let first = world.connected()[0].0;
    let other = if first == personal(b"home") {
        personal(b"work")
    } else {
        personal(b"home")
    };
    world
        .with(|station, ctx| station.join(ctx, other, false))
        .unwrap();
    assert_eq!(world.station.connected(), Some(&other));
    assert!(world.events.iter().any(|event| matches!(
        event,
        StationEvent::Disconnected { network, requested: true, .. } if *network == first
    )));
    assert_eq!(world.radio().disconnects, [3]);
}

#[test]
fn a_join_behind_a_leave_the_radio_never_finishes_fails_in_time() {
    let work = SimAp::new(
        WORK,
        b"work",
        channel(Band::Ghz5, 149),
        ApSecurity::Open,
        b"",
    );
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2), work],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.station.connected(), Some(&personal(b"home")));
    world.leave_unanswered = true;
    let join = world
        .with(|station, ctx| station.join(ctx, key(b"work", SecurityFamily::Open), false))
        .unwrap();
    assert_eq!(world.state(), WlanState::Joining);
    world.advance(JOIN_DEADLINE_NS);
    assert_eq!(world.failures(), [JoinFailure::DeviceFault]);
    assert_eq!(world.state(), WlanState::Disconnecting, "the leave goes on");
    let status = world.station.status(iface());
    assert_eq!(
        (status.attempt, status.outcome),
        (join, JoinOutcome::Failed)
    );
    assert_eq!(world.station.next_deadline(), None);
}

#[test]
fn the_private_address_is_per_network_and_stable() {
    let world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    let permanent = world.radio().info().permanent;
    let address = world.radio().joins[0].address.unwrap();
    assert_eq!(
        address,
        world.known.private_address(&permanent, &personal(b"home"))
    );
    assert_eq!(
        address.as_octets()[0] & 0x03,
        0x02,
        "locally administered unicast"
    );
    assert_ne!(
        address,
        world.known.private_address(&permanent, &personal(b"work"))
    );
    assert_eq!(world.station.status(iface()).link.unwrap().address, address);

    let mut public = profile(b"home", b"correct horse");
    public.private = false;
    let world = World::new(host_sae(), vec![home(ApSecurity::Wpa2)], vec![public]);
    assert_eq!(world.radio().joins[0].address, None);
    assert!(!world.station.status(iface()).link.unwrap().private);
}

#[test]
fn scans_while_disconnected_go_from_a_random_address() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    let address = world.radio().scans[0].address.unwrap();
    assert_eq!(address.as_octets()[0] & 0x03, 0x02);
    assert_ne!(address, world.radio().info().permanent);
    world.with(Station::scan).unwrap();
    assert_eq!(
        world.radio().scans.last().unwrap().address,
        None,
        "joined, a scan goes from the link's address"
    );
}

#[test]
fn each_unjoined_scan_goes_from_a_fresh_address() {
    let mut world = World::new(host_sae(), vec![], vec![profile(b"home", b"correct horse")]);
    world.advance(SCAN_INTERVAL_MAX_NS);
    let addresses: Vec<MacAddress> = world
        .radio()
        .scans
        .iter()
        .map(|scan| scan.address.unwrap())
        .collect();
    assert!(addresses.len() >= 2, "{addresses:?}");
    assert!(addresses.windows(2).all(|pair| pair[0] != pair[1]));
}

#[test]
fn a_radio_that_cannot_choose_its_scan_address_listens() {
    let world = World::new(
        DeviceFeatures::MFP,
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    let first = &world.radio().scans[0];
    assert!(!first.active);
    assert_eq!(first.address, None);
    assert_eq!(world.state(), WlanState::Connected);
}

#[test]
fn a_hidden_network_is_asked_for_by_a_radio_that_cannot_choose_its_scan_address() {
    let mut ap = home(ApSecurity::Wpa2);
    ap.hidden = true;
    let mut hidden = profile(b"home", b"correct horse");
    hidden.hidden = true;
    let world = World::new(DeviceFeatures::MFP, vec![ap], vec![hidden]);
    let first = &world.radio().scans[0];
    assert!(first.active);
    assert_eq!(first.address, None);
    assert_eq!(first.ssids, vec![Ssid::new(b"home").unwrap()]);
    assert_eq!(world.state(), WlanState::Connected);
}

#[test]
fn a_joined_scan_names_only_the_joined_hidden_network() {
    let mut ap = home(ApSecurity::Wpa2);
    ap.hidden = true;
    let mut joined = profile(b"home", b"correct horse");
    joined.hidden = true;
    let mut elsewhere = profile(b"work", b"hunter2 hunter2");
    elsewhere.hidden = true;
    let mut world = World::new(host_sae(), vec![ap], vec![joined, elsewhere]);
    assert_eq!(world.state(), WlanState::Connected);
    world.with(Station::scan).unwrap();
    let last = world.radio().scans.last().unwrap();
    assert!(last.active);
    assert_eq!(last.ssids, vec![Ssid::new(b"home").unwrap()]);
}

#[test]
fn a_joined_scan_names_no_other_remembered_hidden_network() {
    let mut elsewhere = profile(b"work", b"hunter2 hunter2");
    elsewhere.hidden = true;
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse"), elsewhere],
    );
    assert_eq!(world.state(), WlanState::Connected);
    world.with(Station::scan).unwrap();
    assert!(world.radio().scans.last().unwrap().ssids.is_empty());
}

#[test]
fn a_transition_disable_marks_the_network_wpa3_only() {
    let mut ap = home(ApSecurity::Transition { h2e: false });
    ap.transition_disable = Some(1);
    let world = World::new(
        DeviceFeatures::MFP,
        vec![ap],
        vec![profile(b"home", b"correct horse")],
    );
    assert!(world.events.contains(&StationEvent::Wpa3Only {
        network: personal(b"home")
    }));
}

#[test]
fn a_wpa3_only_network_is_never_joined_by_psk() {
    let mut wpa3_only = profile(b"home", b"correct horse");
    wpa3_only.wpa3_only = true;
    let mut world = World::new(
        DeviceFeatures::MFP,
        vec![home(ApSecurity::Transition { h2e: false })],
        vec![wpa3_only],
    );
    world.advance(SCAN_INTERVAL_MAX_NS);
    assert!(world.radio().joins.is_empty());
}

#[test]
fn a_device_fault_stops_the_station() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    world.radio_mut().raise(&WlanEvent::DeviceFault { code: 7 });
    world.pump();
    assert_eq!(world.state(), WlanState::Off);
    assert!(!world.station.status(iface()).radio);
    assert!(world
        .events
        .contains(&StationEvent::DeviceFault { code: 7 }));
    assert_eq!(
        world.with(|station, ctx| station.join(ctx, personal(b"home"), false)),
        Err(Refused::Faulted)
    );
}

#[test]
fn the_radio_reports_its_port_only_while_it_stands_open() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    let port = world.radio().port().expect("joined");
    let link = world.station.status(iface()).link.expect("joined");
    assert_eq!(
        port.address, link.address,
        "frames carry the joined address"
    );
    assert_eq!(port.attachment, world.radio().ports[0].1);
    world.with(Station::disconnect);
    assert_eq!(world.radio().port(), None);
}

#[test]
fn turning_the_radio_off_ends_the_link_and_on_rejoins() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    world.with(|station, _| station.set_radio(false));
    assert_eq!(world.state(), WlanState::Off);
    assert!(!world.radio().on);
    assert!(world.events.iter().any(|event| matches!(
        event,
        StationEvent::Disconnected {
            requested: true,
            ..
        }
    )));
    assert_eq!(world.with(Station::scan), Err(Refused::RadioOff));
    world.with(|station, _| station.set_radio(true));
    world.advance(SECOND);
    assert_eq!(world.state(), WlanState::Connected);
}

#[test]
fn an_ap_whose_handshake_contradicts_its_beacon_is_left_and_passed_over() {
    let mut ap = home(ApSecurity::Wpa2);
    ap.forged = Some(ApSecurity::Transition { h2e: false });
    let mut world = World::new(
        host_sae(),
        vec![ap],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.failures(), [JoinFailure::SecurityCheck]);
    assert_eq!(world.radio().disconnects, [17]);
    world.advance(30 * SECOND);
    assert_eq!(world.radio().joins.len(), 1, "the impostor is passed over");
}

#[test]
fn a_refusing_bss_is_passed_over_for_another_of_its_network() {
    let mut strong = home(ApSecurity::Wpa2);
    strong.refuse = Some(17);
    let mut weak = SimAp::new(
        HOME_B,
        b"home",
        channel(Band::Ghz2_4, 11),
        ApSecurity::Wpa2,
        b"correct horse",
    );
    weak.signal_dbm = -70;
    let world = World::new(
        host_sae(),
        vec![strong, weak],
        vec![profile(b"home", b"correct horse")],
    );
    let tried: Vec<MacAddress> = world.radio().joins.iter().map(|join| join.bssid).collect();
    assert_eq!(tried, [MacAddress::new(HOME_A), MacAddress::new(HOME_B)]);
    assert_eq!(world.failures(), [JoinFailure::Refused]);
    assert_eq!(world.state(), WlanState::Connected);
}

#[test]
fn results_are_read_page_by_page() {
    let aps: Vec<SimAp> = (0u8..40)
        .map(|at| {
            SimAp::new(
                [0x02, 0xcc, 0, 0, 0, at],
                &[b'n', at],
                channel(Band::Ghz2_4, 6),
                ApSecurity::Wpa2,
                b"pass-word",
            )
        })
        .collect();
    let world = World::new(host_sae(), aps, vec![]);
    assert_eq!(world.station.bsses().len(), 40);
}

#[test]
fn a_group_rekey_installs_the_new_key() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    let fresh = GroupKeys {
        gtk_index: 2,
        gtk: [0x66; 16],
        ..GROUPS
    };
    world.radio_mut().rekey_group(fresh);
    world.pump();
    let last = world.radio().keys.last().unwrap();
    assert_eq!(
        (last.kind, last.index, last.key.as_slice()),
        (KeyKind::Group, 2, fresh.gtk.as_slice())
    );
}

#[test]
fn a_rekey_the_radio_will_not_install_ends_the_link() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    world.radio_mut().refuse = Some((Op::SetKey, tairix_abi::Errno::DeviceFault));
    let fresh = GroupKeys {
        gtk_index: 2,
        gtk: [0x66; 16],
        ..GROUPS
    };
    world.radio_mut().rekey_group(fresh);
    world.pump();
    assert_ne!(
        world.state(),
        WlanState::Connected,
        "a link whose group key the radio refused carries nothing to the group"
    );
    assert_eq!(
        world.station.status(iface()).failure,
        JoinFailure::DeviceFault
    );
}

#[test]
fn an_event_about_another_join_is_ignored() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    let joined = world.station.status(iface()).attempt;
    world.radio_mut().raise(&WlanEvent::Disassociated {
        join: joined + 1,
        reason: 1,
        by_peer: true,
    });
    world.pump();
    assert_eq!(world.state(), WlanState::Connected);
}

#[test]
fn the_signal_is_followed_through_thresholds() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    let (low, high) = world.radio().thresholds().unwrap();
    assert!(low < -50 && -50 < high);
    world.radio_mut().set_signal(MacAddress::new(HOME_A), -77);
    world.pump();
    let link = world.station.status(iface()).link.unwrap();
    assert_eq!(link.signal_dbm, -77);
    let (low, high) = world.radio().thresholds().unwrap();
    assert!(low < -77 && -77 < high, "re-armed around the new signal");
}

/// What a surface reads again: the status moves with the signal, the
/// networks only with what a scan found or which of them is joined.
#[test]
fn the_networks_seen_move_apart_from_the_status() {
    let polled = DeviceFeatures::SAE_HOST
        .with(DeviceFeatures::MFP)
        .with(DeviceFeatures::JOIN_ELEMENTS);
    let mut world = World::new(
        polled,
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    let joined = world.station.networks_generation();
    assert_ne!(joined, 0, "a scan found the network and it was joined");
    let status = world.station.status_generation();
    world.radio_mut().set_signal(MacAddress::new(HOME_A), -55);
    world.advance(tairix_wlan::sme::SIGNAL_POLL_NS);
    assert_eq!(
        world.station.status_generation(),
        status,
        "a signal that crossed no edge tells no one"
    );
    world.radio_mut().set_signal(MacAddress::new(HOME_A), -70);
    world.advance(tairix_wlan::sme::SIGNAL_POLL_NS);
    assert_ne!(
        world.station.status_generation(),
        status,
        "one past an edge does"
    );
    assert_eq!(
        world.station.networks_generation(),
        joined,
        "what was seen did not"
    );
    world.radio_mut().deauthenticate(4);
    world.pump();
    assert_ne!(
        world.station.networks_generation(),
        joined,
        "the network joined is the listing's too"
    );
    let left = world.station.networks_generation();
    world.with(|station, _| station.set_radio(false));
    assert_ne!(
        world.station.networks_generation(),
        left,
        "a radio off sees nothing"
    );
}

fn world_with(radio: SimRadio, profiles: Vec<Profile>) -> World {
    world_on(radio, profiles, *b"XX")
}

#[test]
fn the_country_is_applied_only_when_the_radio_differs() {
    let world = World::new(host_sae(), vec![], vec![]);
    assert_eq!(world.radio().country, Some(*b"GB"));
    let world = world_with(SimRadio::new(radio_info(host_sae()), vec![], 1), vec![]);
    assert_eq!(world.radio().country, None);
}

#[test]
fn an_ap_that_never_answers_a_join_times_out_and_is_left() {
    let mut ap = home(ApSecurity::Wpa2);
    ap.mute = true;
    let mut world = World::new(
        host_sae(),
        vec![ap],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.state(), WlanState::Joining);
    world.advance(JOIN_DEADLINE_NS);
    assert_eq!(world.failures(), [JoinFailure::NoAnswer]);
    assert_eq!(
        world.radio().disconnects,
        [3],
        "the radio's half-made association is left"
    );
}

#[test]
fn an_sae_peer_that_stops_answering_gives_up_after_its_retransmissions() {
    let mut ap = home(ApSecurity::Wpa3 { h2e: false });
    ap.mute = true;
    let mut world = World::new(
        host_sae(),
        vec![ap],
        vec![profile(b"home", b"correct horse")],
    );
    world.advance(tairix_wlan::sme::SAE_DEADLINE_NS);
    assert_eq!(
        world.failures(),
        [JoinFailure::NoAnswer],
        "silence before a confirm is not a wrong password"
    );
    assert_eq!(
        world.radio().auth_frames,
        1 + usize::from(tairix_wlan::sae::MAX_SYNC)
    );
}

#[test]
fn a_scan_asked_for_during_a_join_runs_once_it_settles() {
    let mut ap = home(ApSecurity::Wpa2);
    ap.mute = true;
    let mut world = World::new(
        host_sae(),
        vec![ap],
        vec![profile(b"home", b"correct horse")],
    );
    let scans = world.radio().scans.len();
    world.with(Station::scan).unwrap();
    assert_eq!(world.radio().scans.len(), scans, "not while joining");
    world.advance(JOIN_DEADLINE_NS);
    assert_eq!(world.radio().scans.len(), scans + 1);
}

#[test]
fn a_stale_refusal_is_left_to_the_event_that_explains_it() {
    let mut radio = SimRadio::new(radio_info(host_sae()), vec![home(ApSecurity::Wpa2)], 1);
    radio.leave_on = Some((Op::SetKey, 1));
    let world = world_with(radio, vec![profile(b"home", b"correct horse")]);
    assert_eq!(
        world.failures()[0],
        JoinFailure::Refused,
        "the departure, not the stale key, explains it"
    );
}

#[test]
fn a_message_3_resent_while_the_port_opens_is_answered() {
    let mut radio = SimRadio::new(radio_info(host_sae()), vec![home(ApSecurity::Wpa2)], 1);
    radio.handshake_fault = Some(HandshakeFault::Message4Lost);
    let world = world_with(radio, vec![profile(b"home", b"correct horse")]);
    assert_eq!(world.state(), WlanState::Connected);
    assert!(
        world.radio().handshake_done(),
        "the AP has the message 4 its resent message 3 asked for again"
    );
}

#[test]
fn a_refused_key_fails_the_join_as_a_device_fault() {
    let mut radio = SimRadio::new(radio_info(host_sae()), vec![home(ApSecurity::Wpa2)], 1);
    radio.refuse = Some((Op::SetKey, tairix_abi::Errno::DeviceFault));
    let world = world_with(radio, vec![profile(b"home", b"correct horse")]);
    assert_eq!(world.failures()[0], JoinFailure::DeviceFault);
    assert_eq!(world.radio().disconnects[0], 3);
}

#[test]
fn a_radio_that_refuses_power_is_faulted() {
    let mut radio = SimRadio::new(radio_info(host_sae()), vec![], 1);
    radio.refuse = Some((Op::Radio, tairix_abi::Errno::DeviceFault));
    let mut world = world_with(radio, vec![]);
    assert_eq!(world.state(), WlanState::Off);
    assert!(!world.station.status(iface()).radio);
    assert_eq!(world.with(Station::scan), Err(Refused::Faulted));
}

#[test]
fn a_radio_without_threshold_reports_is_asked_for_its_signal() {
    let features = DeviceFeatures::SAE_HOST.with(DeviceFeatures::MFP);
    let mut world = World::new(
        features,
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    assert!(world.radio().thresholds().is_none());
    let reads = world.radio().signal_reads;
    world.radio_mut().set_signal(MacAddress::new(HOME_A), -70);
    world.advance(tairix_wlan::sme::SIGNAL_POLL_NS);
    assert_eq!(world.radio().signal_reads, reads + 1);
    assert_eq!(world.station.status(iface()).link.unwrap().signal_dbm, -70);
}

#[test]
fn a_radio_that_refuses_thresholds_is_asked_for_its_signal_instead() {
    let mut radio = SimRadio::new(radio_info(host_sae()), vec![home(ApSecurity::Wpa2)], 1);
    radio.refuse = Some((Op::Thresholds, tairix_abi::Errno::NotSupported));
    let mut world = world_with(radio, vec![profile(b"home", b"correct horse")]);
    let reads = world.radio().signal_reads;
    world.advance(tairix_wlan::sme::SIGNAL_POLL_NS);
    assert_eq!(world.radio().signal_reads, reads + 1);
}

#[test]
fn nothing_to_join_backs_scans_off_to_their_ceiling() {
    let mut world = World::new(host_sae(), vec![], vec![profile(b"home", b"correct horse")]);
    world.advance(SCAN_INTERVAL_MAX_NS * 4);
    let scans = world.radio().scans.len();
    // 10 s doubling to 300 s, then every 300 s: few scans over 20 minutes.
    assert!((5..=12).contains(&scans), "{scans} scans");
}

#[test]
fn with_nothing_remembered_the_radio_scans_once_and_rests() {
    let mut world = World::new(host_sae(), vec![home(ApSecurity::Wpa2)], vec![]);
    world.advance(SCAN_INTERVAL_MAX_NS * 4);
    assert_eq!(world.radio().scans.len(), 1);
    assert_eq!(world.station.next_deadline(), None);
}

#[test]
fn every_scan_that_ends_is_counted_for_whoever_waits_on_one() {
    let mut world = World::new(host_sae(), vec![home(ApSecurity::Wpa2)], Vec::new());
    world.advance(SECOND);
    let before = world.station.status(iface()).scans;
    assert!(before > 0, "the radio scanned when it came up");
    world.with(Station::scan).unwrap();
    world.advance(SECOND);
    assert_eq!(world.station.status(iface()).scans, before + 1);
    world.radio_mut().refuse = Some((Op::Scan, tairix_abi::Errno::Busy));
    world.with(Station::scan).unwrap();
    world.advance(SECOND);
    assert_eq!(
        world.station.status(iface()).scans,
        before + 2,
        "a scan that could not run is over too"
    );
}

#[test]
fn a_scan_that_never_finishes_or_is_dropped_is_over_for_whoever_waits() {
    let mut world = World::new(
        host_sae(),
        vec![home(ApSecurity::Wpa2)],
        vec![profile(b"home", b"correct horse")],
    );
    assert_eq!(world.state(), WlanState::Connected);
    world.radio_mut().wedged_scans = true;
    let before = world.station.status(iface()).scans;
    world.with(Station::scan).unwrap();
    assert_eq!(
        world.station.status(iface()).scans,
        before,
        "not while it runs"
    );
    let generation = world.station.status_generation();
    world.advance(SCAN_DEADLINE_NS);
    assert_eq!(
        world.station.status(iface()).scans,
        before + 1,
        "a scan that timed out is over"
    );
    assert_ne!(
        world.station.status_generation(),
        generation,
        "and the change shows"
    );
    world.with(Station::scan).unwrap();
    world.with(|station, _| station.set_radio(false));
    assert_eq!(
        world.station.status(iface()).scans,
        before + 2,
        "a scan the radio dropped is over"
    );
}
