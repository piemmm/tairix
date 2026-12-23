//! The service end to end: radios handed over and driven through the real
//! driver-side channel to a simulated radio among simulated access points,
//! requests admitted by who asks, and what is remembered kept in the store.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use tairix_abi::driver::wlan_channel::{
    wlan_notify_endpoint_for, DeviceFeatures, WLAN_CHANNEL_MAX_REPLY,
};
use tairix_abi::notice::WirelessMoves;
use tairix_abi::reply::{decode_page_reply, decode_status_reply};
use tairix_abi::seat::DisplayLease;
use tairix_abi::secret::Secret;
use tairix_abi::wlan::{
    decode_access_reply, decode_join_reply, Band, Channel, IfName, JoinFailure, JoinFlags,
    JoinOutcome, JoinRequest, Listing, NetworkKey, SecurityFamily, Ssid, WlanAccess,
    WlanDeviceRequest, WlanInterfaceRecord, WlanKnownRecord, WlanRequest, WlanState, WlanStatus,
    WLAN_MAX_REPLY, WLAN_REQUEST_LEN,
};
use tairix_abi::{
    CapabilityId, CapabilitySummary, Errno, Origin, ProcId, TrustDomain, ORIGIN_CONSOLE_NONE,
};
use tairix_log::{Event, FieldValue, Sink};
use tairix_sysconfig::{SystemConfig, WirelessControl, WirelessPolicy, WORLD_ALPHA2};
use tairix_test_wlanap::beacon::{self, ApSecurity};
use tairix_test_wlanap::radio::{radio_info, RequestRsne, SimAp, SimRadio};
use tairix_test_wlanap::Stream;
use tairix_wlan::MacAddress;
use tairix_wlanchan::WlanChannelServer;

use super::{Io, Wland, EVENT_PORT_DEPTH, RSNE_RECORDED};
use crate::store;

const SECOND: u64 = tairix_abi::time::NANOS_PER_SEC_U64;
const ENDPOINT: u64 = 0x5743_0000_0000_0007;
const CHANNEL: u32 = 41;
const SESSION: ProcId = ProcId::from_raw([0x51; 16]);

/// The ids of the events the service recorded, of those carrying an error,
/// with it, and of those carrying bytes, with each such field.
#[derive(Default)]
struct Recorded(
    RefCell<Vec<u32>>,
    RefCell<Vec<(u32, Errno)>>,
    RefCell<Vec<(u32, String, Vec<u8>)>>,
);

impl Sink for &Recorded {
    fn write_event(&self, event: &Event<'_>) {
        self.0.borrow_mut().push(event.id.0);
        for field in event.fields {
            if let FieldValue::Error(errno) = field.value {
                self.1.borrow_mut().push((event.id.0, errno));
            }
            if let FieldValue::Bytes(bytes) = field.value {
                let carried = (event.id.0, field.key.to_string(), bytes.to_vec());
                self.2.borrow_mut().push(carried);
            }
        }
    }
}

/// The kernel and one radio's driver, as the service reaches them.
struct Bench {
    server: WlanChannelServer,
    radio: SimRadio,
    now: u64,
    tickets: u64,
    replies: VecDeque<(u64, Vec<u8>)>,
    events: VecDeque<Vec<u8>>,
    ports: BTreeMap<u64, u64>,
    closed: Vec<u64>,
    cancelled: Vec<u64>,
    saved: Option<Vec<u8>>,
    saves: usize,
    /// Every write is refused with this.
    refuse_save: Option<Errno>,
    set_aside: usize,
    gone: bool,
}

impl Bench {
    fn new(aps: Vec<SimAp>) -> Self {
        Self {
            server: WlanChannelServer::default(),
            radio: SimRadio::new(radio_info(features()), aps, 3),
            now: 0,
            tickets: 0,
            replies: VecDeque::new(),
            events: VecDeque::new(),
            ports: BTreeMap::new(),
            closed: Vec::new(),
            cancelled: Vec::new(),
            saved: None,
            saves: 0,
            refuse_save: None,
            set_aside: 0,
            gone: false,
        }
    }

    fn deliver_events(&mut self) {
        let events = &mut self.events;
        self.server.flush(&mut self.radio, |_, frame| {
            events.push_back(frame.to_vec());
            Ok(())
        });
    }
}

impl Io for Bench {
    fn open_port(&mut self, slot: u8, endpoint: u64) -> Result<u64, Errno> {
        let port =
            wlan_notify_endpoint_for(wland().pid(), u64::from(slot)).ok_or(Errno::NoSpace)?;
        self.ports.insert(port, endpoint);
        Ok(port)
    }

    fn close_port(&mut self, port: u64) {
        self.ports.remove(&port);
        self.closed.push(port);
    }

    fn recv_event(&mut self, port: u64, frame: &mut [u8]) -> Result<usize, Errno> {
        if !self.ports.contains_key(&port) {
            return Err(Errno::NotFound);
        }
        let event = self.events.pop_front().ok_or(Errno::WouldBlock)?;
        frame[..event.len()].copy_from_slice(&event);
        Ok(event.len())
    }

    fn post(&mut self, endpoint: u64, request: &[u8]) -> Result<u64, Errno> {
        if self.gone || endpoint != ENDPOINT {
            return Err(Errno::NotFound);
        }
        self.tickets += 1;
        let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
        let len = self
            .server
            .handle(&mut self.radio, &wland(), request, self.now, &mut reply)
            .reply_len();
        reply.truncate(len);
        self.replies.push_back((self.tickets, reply));
        self.deliver_events();
        Ok(self.tickets)
    }

    fn cancel(&mut self, _endpoint: u64, ticket: u64) {
        self.cancelled.push(ticket);
        self.replies.retain(|(held, _)| *held != ticket);
    }

    fn reap(&mut self, endpoint: u64, ticket: u64, reply: &mut [u8]) -> Result<usize, Errno> {
        if endpoint != ENDPOINT {
            return Err(Errno::NotFound);
        }
        if self
            .replies
            .front()
            .is_some_and(|(held, _)| *held == ticket)
        {
            let (_, frame) = self.replies.pop_front().unwrap();
            reply[..frame.len()].copy_from_slice(&frame);
            return Ok(frame.len());
        }
        if self.gone {
            Err(Errno::BrokenPipe)
        } else if ticket == tairix_abi::CALL_TICKET_NONE {
            Err(Errno::NotFound)
        } else {
            Err(Errno::WouldBlock)
        }
    }

    fn save(&mut self, document: &[u8]) -> Result<(), Errno> {
        if let Some(errno) = self.refuse_save {
            return Err(errno);
        }
        self.saved = Some(document.to_vec());
        self.saves += 1;
        Ok(())
    }

    fn set_aside(&mut self) -> Result<(), Errno> {
        self.set_aside += 1;
        Ok(())
    }
}

fn features() -> DeviceFeatures {
    DeviceFeatures::SAE_HOST
        .with(DeviceFeatures::MFP)
        .with(DeviceFeatures::JOIN_ELEMENTS)
        .with(DeviceFeatures::SCAN_ADDRESS)
        .with(DeviceFeatures::SET_ADDRESS)
        .with(DeviceFeatures::SIGNAL_THRESHOLDS)
}

fn origin(caps: &[CapabilityId], session: Option<ProcId>) -> Origin {
    let mut held = CapabilitySummary::EMPTY;
    for cap in caps {
        held.insert(*cap);
    }
    let origin = Origin::new(
        TrustDomain::User,
        1000,
        1000,
        40,
        ProcId::from_raw([0x40; 16]),
        held,
        ORIGIN_CONSOLE_NONE,
    );
    session.map_or(origin, |session| origin.with_login_session(session))
}

fn wland() -> Origin {
    Origin::new(
        TrustDomain::User,
        tairix_abi::system_account::WLAND_UID,
        tairix_abi::system_account::WLAND_UID,
        27,
        ProcId::from_raw([0x27; 16]),
        CapabilitySummary::EMPTY,
        ORIGIN_CONSOLE_NONE,
    )
}

fn admin() -> Origin {
    origin(&[CapabilityId::NET_ADMIN], None)
}

fn seat() -> Origin {
    origin(&[], Some(SESSION))
}

fn stranger() -> Origin {
    origin(&[CapabilityId::NET_RAW], Some(ProcId::from_raw([0x52; 16])))
}

fn name(text: &str) -> IfName {
    let mut out = [0u8; 16];
    out[..text.len()].copy_from_slice(text.as_bytes());
    out
}

fn personal(ssid: &[u8]) -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(ssid).unwrap(),
        family: SecurityFamily::Personal,
    }
}

fn home(security: ApSecurity) -> SimAp {
    SimAp::new(
        [0x02, 0xaa, 0, 0, 0, 1],
        b"home",
        Channel::new(Band::Ghz5, 36).unwrap(),
        security,
        b"correct horse",
    )
}

/// The service, its kernel, and its log.
struct World<'a> {
    wland: Wland<&'a Recorded, Stream>,
    bench: Bench,
}

impl<'a> World<'a> {
    /// A world whose machine policy is the documented default, as a store
    /// not yet served implies.
    fn new(log: &'a Recorded, aps: Vec<SimAp>) -> Self {
        let mut world = Self::unsettled(log, aps);
        world.wland.set_policy(
            &mut world.bench,
            SystemConfig::default().wireless_policy(),
            0,
        );
        world
    }

    /// A world no machine policy has been read for.
    fn unsettled(log: &'a Recorded, aps: Vec<SimAp>) -> Self {
        let mut wland = Wland::new(Stream::new(9), log);
        wland.set_lease(DisplayLease::held(2, SESSION));
        Self {
            wland,
            bench: Bench::new(aps),
        }
    }

    /// A world whose store is read and whose radio is handed over.
    fn serving(log: &'a Recorded, aps: Vec<SimAp>) -> Self {
        let mut world = Self::new(log, aps);
        world.wland.load(&mut world.bench, None, 0).unwrap();
        assert_eq!(world.bind("wlan0", CHANNEL), Ok(()));
        world.settle();
        world
    }

    fn bind(&mut self, iface: &str, channel: u32) -> Result<(), Errno> {
        let frame = WlanDeviceRequest::Bind {
            endpoint: ENDPOINT,
            iface: name(iface),
            channel,
        }
        .encode()
        .unwrap();
        self.call(&admin(), &frame)
    }

    fn call(&mut self, caller: &Origin, frame: &[u8]) -> Result<(), Errno> {
        decode_status_reply(&self.raw(caller, frame))
    }

    fn raw(&mut self, caller: &Origin, frame: &[u8]) -> Vec<u8> {
        let mut reply = vec![0u8; WLAN_MAX_REPLY];
        let now = self.bench.now;
        let len = self
            .wland
            .handle(&mut self.bench, caller, frame, now, &mut reply);
        reply.truncate(len);
        self.settle();
        reply
    }

    fn ask(&mut self, caller: &Origin, request: &WlanRequest<'_>) -> Vec<u8> {
        let mut frame = [0u8; WLAN_REQUEST_LEN];
        let len = request.encode(&mut frame).unwrap();
        self.raw(caller, &frame[..len])
    }

    /// Deliver every reply and event the driver has for the service.
    fn settle(&mut self) {
        let now = self.bench.now;
        loop {
            self.bench
                .server
                .collect(&mut self.bench.radio, self.bench.now);
            self.bench.deliver_events();
            let slot = self.wland.watched().next().map(|watched| watched.slot);
            if let Some(&(ticket, _)) = self.bench.replies.front() {
                let held = self.wland.watched().find_map(|watched| watched.ticket);
                assert_eq!(held, Some(ticket), "replies come back in order");
                let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
                self.wland
                    .on_reply_ready(&mut self.bench, slot.unwrap(), &mut reply, now);
            } else if !self.bench.events.is_empty() {
                self.wland
                    .on_events_ready(&mut self.bench, slot.unwrap(), now);
            } else {
                self.wland.flush(&mut self.bench);
                return;
            }
        }
    }

    /// Let `ns` pass, waking the service at each deadline on the way.
    fn advance(&mut self, ns: u64) {
        let until = self.bench.now + ns;
        while let Some(at) = self.wland.next_deadline().filter(|at| *at <= until) {
            let now = self.bench.now.max(at);
            self.bench.now = now;
            self.wland.on_timer(&mut self.bench, now);
            self.settle();
        }
        self.bench.now = until;
    }

    fn status(&mut self, caller: &Origin) -> Result<WlanStatus, Errno> {
        WlanStatus::decode_reply(&self.ask(
            caller,
            &WlanRequest::Status {
                iface: name("wlan0"),
            },
        ))
    }

    fn join(
        &mut self,
        network: NetworkKey,
        passphrase: &str,
        flags: JoinFlags,
    ) -> Result<u32, Errno> {
        let reply = self.ask(
            &seat(),
            &WlanRequest::Join(JoinRequest {
                iface: name("wlan0"),
                network,
                flags,
                passphrase: Secret::new(passphrase),
            }),
        );
        decode_join_reply(&reply)
    }

    fn known(&mut self) -> Vec<WlanKnownRecord> {
        let reply = self.ask(&seat(), &WlanRequest::Known);
        let (_, body) =
            decode_page_reply(&reply, Listing::KNOWN.width, Listing::KNOWN.most).unwrap();
        body.chunks(WlanKnownRecord::WIRE_LEN)
            .map(|record| WlanKnownRecord::from_bytes(record).unwrap())
            .collect()
    }
}

#[test]
fn a_radio_handed_over_is_probed_attached_and_served() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let reply = world.ask(&seat(), &WlanRequest::Interfaces);
    let (count, body) =
        decode_page_reply(&reply, Listing::INTERFACES.width, Listing::INTERFACES.most).unwrap();
    assert_eq!(count, 1);
    let record = WlanInterfaceRecord::from_bytes(body).unwrap();
    assert_eq!(record.iface(), name("wlan0"));
    assert_eq!(record.permanent, radio_info(features()).permanent);
    assert!(record.status.radio, "a radio nobody turned off is on");
    assert_eq!(
        world.bench.ports.values().copied().collect::<Vec<_>>(),
        [ENDPOINT]
    );
    assert!(log.0.borrow().contains(&crate::events::DEVICE_BOUND.0));
}

#[test]
fn only_an_administrator_hands_radios_over() {
    let log = Recorded::default();
    let mut world = World::new(&log, Vec::new());
    let frame = WlanDeviceRequest::Bind {
        endpoint: ENDPOINT,
        iface: name("wlan0"),
        channel: CHANNEL,
    }
    .encode()
    .unwrap();
    assert_eq!(world.call(&seat(), &frame), Err(Errno::PermissionDenied));
    assert!(world.bench.ports.is_empty());
    assert!(log.0.borrow().contains(&crate::events::REQUEST_REFUSED.0));
}

#[test]
fn joining_a_network_connects_and_remembers_it() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let attempt = world
        .join(
            personal(b"home"),
            "correct horse",
            JoinFlags::SAVE.with(JoinFlags::AUTOJOIN),
        )
        .unwrap();
    world.advance(10 * SECOND);
    let status = world.status(&seat()).unwrap();
    assert_eq!(status.state, WlanState::Connected);
    assert_eq!(
        (status.attempt, status.outcome),
        (attempt, JoinOutcome::Connected)
    );
    let link = status.link.expect("joined");
    assert!(link.private, "the machine's default is a private address");
    assert_ne!(link.address, radio_info(features()).permanent);
    assert_eq!(world.known().len(), 1);
    let saved = store::decode(world.bench.saved.as_deref().unwrap()).unwrap();
    let kept = saved.known.get(&personal(b"home")).expect("remembered");
    assert!(kept.autojoin && kept.private);
    assert!(log.0.borrow().contains(&crate::events::CONNECTED.0));
}

/// Regression: the right passphrase failed as a wrong one on the first join
/// after a radio came up, its association request having carried an RSNE of
/// the firmware's making.
#[test]
fn the_right_passphrase_joins_whatever_rsn_element_the_radio_sent() {
    let log = Recorded::default();
    let asked = beacon::rsne(ApSecurity::Wpa2Capable).unwrap();
    let sent = beacon::rsne(ApSecurity::Wpa2).unwrap();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2Capable)]);
    world.bench.radio.request_rsne = RequestRsne::Replaced(sent.clone());
    world
        .join(personal(b"home"), "correct horse", JoinFlags::SAVE)
        .unwrap();
    world.advance(10 * SECOND);
    let status = world.status(&seat()).unwrap();
    assert_eq!(status.outcome, JoinOutcome::Connected);
    assert_eq!(world.known().len(), 1);
    assert!(!log.0.borrow().contains(&crate::events::CREDENTIAL_FAILED.0));
    let recorded: Vec<_> = log
        .2
        .borrow()
        .iter()
        .filter(|(id, ..)| *id == crate::events::REQUEST_REWRITTEN.0)
        .map(|(_, key, bytes)| (key.clone(), bytes.clone()))
        .collect();
    assert_eq!(
        recorded,
        [
            ("ssid".to_string(), b"home".to_vec()),
            ("asked".to_string(), asked),
            ("sent".to_string(), sent)
        ]
    );
}

#[test]
fn an_rsn_element_longer_than_a_station_s_is_recorded_as_far_as_the_bound() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let mut longest = vec![48, 255];
    longest.resize(257, 7);
    world.bench.radio.request_rsne = RequestRsne::Replaced(longest);
    world
        .join(personal(b"home"), "correct horse", JoinFlags::SAVE)
        .unwrap();
    world.advance(10 * SECOND);
    assert!(log
        .2
        .borrow()
        .iter()
        .any(|(id, key, bytes)| *id == crate::events::REQUEST_REWRITTEN.0
            && key == "sent"
            && bytes.len() == RSNE_RECORDED));
    assert!(log.0.borrow().contains(&crate::events::JOIN_FAILED.0));
}

/// An access point ending transition, its Transition Disable in message 3.
fn ending_transition() -> SimAp {
    let mut ap = home(ApSecurity::Transition { h2e: false });
    ap.transition_disable = Some(1);
    ap
}

#[test]
fn a_network_that_ends_transition_on_its_first_join_is_remembered_wpa3_only() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![ending_transition()]);
    world
        .join(personal(b"home"), "correct horse", JoinFlags::SAVE)
        .unwrap();
    world.advance(10 * SECOND);
    assert_eq!(world.status(&seat()).unwrap().state, WlanState::Connected);
    let saved = store::decode(world.bench.saved.as_deref().unwrap()).unwrap();
    assert!(saved.known.get(&personal(b"home")).unwrap().wpa3_only);
}

#[test]
fn a_passphrase_given_again_changes_the_passphrase_alone() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![ending_transition()]);
    let saving = JoinFlags::SAVE.with(JoinFlags::HARDWARE);
    world
        .join(personal(b"home"), "correct horse", saving)
        .unwrap();
    world.advance(10 * SECOND);
    let off = WlanRequest::SetAutojoin {
        network: personal(b"home"),
        on: false,
    };
    assert_eq!(decode_status_reply(&world.ask(&seat(), &off)), Ok(()));
    world
        .join(personal(b"home"), "correct horse", JoinFlags::SAVE)
        .unwrap();
    let join = &world.wland.radios[0]
        .adhoc
        .as_ref()
        .expect("its own")
        .profile;
    assert!(
        join.wpa3_only && !join.can_psk(),
        "the join never offers the network a PSK again"
    );
    world.advance(10 * SECOND);
    let saved = store::decode(world.bench.saved.as_deref().unwrap()).unwrap();
    let kept = saved.known.get(&personal(b"home")).unwrap();
    assert!(kept.wpa3_only, "still WPA3 alone");
    assert!(!kept.autojoin, "still joined only when asked");
    assert!(!kept.private, "still from the radio's own address");
}

#[test]
fn a_wrong_passphrase_fails_and_remembers_nothing() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let attempt = world
        .join(personal(b"home"), "wrong horse!", JoinFlags::SAVE)
        .unwrap();
    world.advance(30 * SECOND);
    let status = world.status(&seat()).unwrap();
    assert_eq!(status.attempt, attempt);
    assert_eq!(
        (status.outcome, status.failure),
        (JoinOutcome::Failed, JoinFailure::WrongPassphrase)
    );
    assert!(world.known().is_empty());
    assert!(log.0.borrow().contains(&crate::events::CREDENTIAL_FAILED.0));
}

#[test]
fn a_passphrase_the_network_seen_cannot_use_is_refused_at_once() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    assert_eq!(
        world.join(personal(b"home"), "short", JoinFlags::SAVE),
        Err(Errno::LengthOutOfRange)
    );
    assert_eq!(
        world.join(personal(b"home"), "pässwörd-ok", JoinFlags::SAVE),
        Err(Errno::LengthOutOfRange),
        "WPA2 takes printable ASCII alone"
    );
    assert!(
        world
            .join(personal(b"elsewhere"), "short", JoinFlags::empty())
            .is_ok(),
        "a network out of sight is looked for"
    );
    assert!(world.known().is_empty());
}

#[test]
fn a_stranger_learns_nothing_and_a_locked_seat_only_reads() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    assert_eq!(world.status(&stranger()), Err(Errno::PermissionDenied));
    let policy = WirelessPolicy {
        control: WirelessControl::Admin,
        country: *b"GB",
        private_address: true,
    };
    world.wland.set_policy(&mut world.bench, policy, 0);
    world.settle();
    assert!(world.status(&seat()).is_ok());
    assert_eq!(
        world.join(personal(b"home"), "correct horse", JoinFlags::empty()),
        Err(Errno::ReadOnly)
    );
    assert_eq!(world.bench.radio.country, Some(*b"GB"));
    let admin_join = world.ask(
        &admin(),
        &WlanRequest::Join(JoinRequest {
            iface: name("wlan0"),
            network: personal(b"home"),
            flags: JoinFlags::empty(),
            passphrase: Secret::new("correct horse"),
        }),
    );
    assert!(decode_join_reply(&admin_join).is_ok());
}

#[test]
fn anyone_may_ask_what_they_may_do_and_learns_only_that() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let broker = origin(&[CapabilityId::SYSINFO_INTROSPECT], None);
    for (caller, access) in [
        (stranger(), WlanAccess::None),
        (broker, WlanAccess::Read),
        (seat(), WlanAccess::Control),
        (admin(), WlanAccess::Control),
    ] {
        let reply = world.ask(&caller, &WlanRequest::Access);
        assert_eq!(decode_access_reply(&reply), Ok(access));
    }
    let policy = WirelessPolicy {
        control: WirelessControl::Admin,
        country: WORLD_ALPHA2,
        private_address: true,
    };
    world.wland.set_policy(&mut world.bench, policy, 0);
    let reply = world.ask(&seat(), &WlanRequest::Access);
    assert_eq!(decode_access_reply(&reply), Ok(WlanAccess::Read));
}

/// Regression: every change wrote and synced the store before its reply, so a
/// caller waited on the disk and a wake making three changes wrote three
/// times.
#[test]
fn the_store_is_written_once_a_wake_after_the_reply() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    world
        .join(personal(b"home"), "correct horse", JoinFlags::SAVE)
        .unwrap();
    world.advance(10 * SECOND);
    let before = world.bench.saves;
    for on in [false, true, false] {
        let mut frame = [0u8; WLAN_REQUEST_LEN];
        let request = WlanRequest::SetAutojoin {
            network: personal(b"home"),
            on,
        };
        let len = request.encode(&mut frame).unwrap();
        let mut reply = vec![0u8; WLAN_MAX_REPLY];
        world
            .wland
            .handle(&mut world.bench, &seat(), &frame[..len], 0, &mut reply);
    }
    assert_eq!(
        world.bench.saves, before,
        "nothing written before the replies"
    );
    world.wland.flush(&mut world.bench);
    assert_eq!(world.bench.saves, before + 1);
    assert!(!world.known()[0].autojoin);
}

/// Regression: a setting asked again with the value it held wrote the store
/// anew.
#[test]
fn a_setting_left_as_it_was_writes_nothing() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    world
        .join(personal(b"home"), "correct horse", JoinFlags::SAVE)
        .unwrap();
    world.advance(10 * SECOND);
    let before = world.bench.saves;
    let unchanged = [
        WlanRequest::SetAutojoin {
            network: personal(b"home"),
            on: world.known()[0].autojoin,
        },
        WlanRequest::SetPrivate {
            network: personal(b"home"),
            on: world.known()[0].private,
        },
        WlanRequest::SetRadio {
            iface: name("wlan0"),
            on: true,
        },
    ];
    for request in &unchanged {
        assert_eq!(decode_status_reply(&world.ask(&seat(), request)), Ok(()));
    }
    let again = WlanRequest::SetRadio {
        iface: name("wlan0"),
        on: true,
    };
    assert_eq!(decode_status_reply(&world.ask(&seat(), &again)), Ok(()));
    assert_eq!(
        world.bench.saves,
        before + 1,
        "the radio's power, remembered once"
    );
}

#[test]
fn a_store_write_refused_is_told_once_and_tried_again() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    world.bench.refuse_save = Some(Errno::ReadOnly);
    world
        .join(personal(b"home"), "correct horse", JoinFlags::SAVE)
        .unwrap();
    world.advance(10 * SECOND);
    world.wland.flush(&mut world.bench);
    let told = |log: &Recorded| {
        log.1
            .borrow()
            .iter()
            .filter(|told| **told == (crate::events::STORE_WRITE_FAILED.0, Errno::ReadOnly))
            .count()
    };
    assert_eq!(told(&log), 1, "a run of failures is told once");
    world.bench.refuse_save = None;
    world.wland.flush(&mut world.bench);
    let saved = store::decode(world.bench.saved.as_deref().unwrap()).unwrap();
    assert!(saved.known.get(&personal(b"home")).is_some());
}

/// Regression: a radio whose channels could not be watched ended the whole
/// service rather than that radio.
#[test]
fn a_radio_that_cannot_be_watched_is_let_go_alone() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let slot = world.wland.watched().next().unwrap().slot;
    world
        .wland
        .lose_radio(&mut world.bench, slot, Errno::NoSpace);
    assert_eq!(world.wland.watched().count(), 0);
    assert!(log
        .1
        .borrow()
        .contains(&(crate::events::DEVICE_LOST.0, Errno::NoSpace)));
    let status = world.status(&admin()).unwrap();
    assert_eq!(
        (status.state, status.failure),
        (WlanState::Off, JoinFailure::DeviceFault)
    );
}

/// Regression: a join refused for the radio being off had already changed and
/// saved the remembered network's address, and its refusal went unaudited.
#[test]
fn a_refused_join_changes_nothing_remembered_and_is_audited() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    world
        .join(personal(b"home"), "correct horse", JoinFlags::SAVE)
        .unwrap();
    world.advance(10 * SECOND);
    assert!(world.known()[0].private);
    let off = world.ask(
        &seat(),
        &WlanRequest::SetRadio {
            iface: name("wlan0"),
            on: false,
        },
    );
    assert_eq!(decode_status_reply(&off), Ok(()));
    world.settle();
    let saved = world.bench.saved.clone();
    let refused = world.join(
        personal(b"home"),
        "",
        JoinFlags::SAVE.with(JoinFlags::HARDWARE),
    );
    assert_eq!(refused, Err(Errno::DeviceOffline));
    assert!(world.known()[0].private, "the remembered address stands");
    assert_eq!(world.bench.saved, saved, "nothing was written");
    assert!(log
        .1
        .borrow()
        .contains(&(crate::events::JOIN_REQUESTED.0, Errno::DeviceOffline)));
}

/// Regression: a network joined without being remembered lost its credential
/// on connecting, so the first roam had nothing to key with.
#[test]
fn a_network_joined_once_keeps_its_credential_through_a_roam() {
    let log = Recorded::default();
    let near = [0x02, 0xaa, 0, 0, 0, 2];
    let mut second = SimAp::new(
        near,
        b"home",
        Channel::new(Band::Ghz2_4, 1).unwrap(),
        ApSecurity::Wpa2,
        b"correct horse",
    );
    second.signal_dbm = -88;
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2), second]);
    assert!(world
        .join(personal(b"home"), "correct horse", JoinFlags::empty())
        .is_ok());
    world.advance(SECOND);
    assert_eq!(world.status(&admin()).unwrap().state, WlanState::Connected);
    assert!(world.known().is_empty());
    world.bench.radio.set_signal(MacAddress::new(near), -50);
    world
        .bench
        .radio
        .set_signal(MacAddress::new([0x02, 0xaa, 0, 0, 0, 1]), -80);
    world.settle();
    world.advance(SECOND);
    assert_eq!(world.bench.radio.associated(), Some(MacAddress::new(near)));
    assert_eq!(world.status(&admin()).unwrap().state, WlanState::Connected);
}

/// Regression: a driver flooding its event port held the service in one
/// drain, starving every other caller.
#[test]
fn a_flood_of_events_is_taken_a_port_s_worth_per_wake() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let slot = world.wland.watched().next().unwrap().slot;
    for _ in 0..=2 * EVENT_PORT_DEPTH {
        world.bench.events.push_back(vec![0xff; 4]);
    }
    let now = world.bench.now;
    world.wland.on_events_ready(&mut world.bench, slot, now);
    assert_eq!(world.bench.events.len(), EVENT_PORT_DEPTH + 1);
}

/// Regression: a configuration that refused to be read left the radios to
/// whoever was at the machine, whatever the administrator had set.
#[test]
fn until_a_policy_is_in_force_only_an_administrator_changes_the_radios() {
    let log = Recorded::default();
    let mut world = World::unsettled(&log, vec![home(ApSecurity::Wpa2)]);
    for (caller, access) in [(seat(), WlanAccess::Read), (admin(), WlanAccess::Control)] {
        let reply = world.ask(&caller, &WlanRequest::Access);
        assert_eq!(decode_access_reply(&reply), Ok(access));
    }
    let seat_rule = WirelessPolicy {
        control: WirelessControl::Seat,
        ..SystemConfig::default().wireless_policy()
    };
    world.wland.set_policy(&mut world.bench, seat_rule, 0);
    let reply = world.ask(&seat(), &WlanRequest::Access);
    assert_eq!(decode_access_reply(&reply), Ok(WlanAccess::Control));
}

/// Regression: a lease that moved changed who is at the machine without
/// moving the notice, so a session given the screen back kept a refusal.
#[test]
fn a_lease_that_moves_moves_what_clients_hear() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let before = world.wland.moves();
    world.wland.set_lease(DisplayLease::held(2, SESSION));
    assert_eq!(world.wland.moves(), before, "the same lease is no change");
    let other = ProcId::from_raw([0x52; 16]);
    world.wland.set_lease(DisplayLease::held(3, other));
    assert_ne!(world.wland.moves(), before);
    let reply = world.ask(&seat(), &WlanRequest::Access);
    assert_eq!(decode_access_reply(&reply), Ok(WlanAccess::None));
}

/// Regression: before the store was read a join that saved nothing went from
/// an address keyed by a throwaway secret, and the remembered networks were
/// answered as none.
#[test]
fn what_reads_or_changes_the_store_waits_for_it_to_be_read() {
    let log = Recorded::default();
    let mut world = World::new(&log, vec![home(ApSecurity::Wpa2)]);
    assert_eq!(world.bind("wlan0", CHANNEL), Ok(()));
    for flags in [JoinFlags::SAVE, JoinFlags::empty()] {
        assert_eq!(
            world.join(personal(b"home"), "correct horse", flags),
            Err(Errno::Busy)
        );
    }
    let known = world.ask(&seat(), &WlanRequest::Known);
    assert_eq!(decode_status_reply(&known), Err(Errno::Busy));
    assert!(
        world.bench.saved.is_none(),
        "nothing written before the store is read"
    );
    world.wland.load(&mut world.bench, None, 0).unwrap();
    assert!(world
        .join(personal(b"home"), "correct horse", JoinFlags::empty())
        .is_ok());
}

#[test]
fn a_damaged_store_is_set_aside_and_begun_afresh() {
    let log = Recorded::default();
    let mut world = World::new(&log, Vec::new());
    world
        .wland
        .load(&mut world.bench, Some(b"not a store"), 0)
        .unwrap();
    world.wland.flush(&mut world.bench);
    assert_eq!(world.bench.set_aside, 1);
    assert!(store::decode(world.bench.saved.as_deref().unwrap()).is_ok());
    assert!(log.0.borrow().contains(&crate::events::STORE_DAMAGED.0));
    assert_eq!(
        world.wland.load(&mut world.bench, None, 0),
        Err(Errno::Busy),
        "read once"
    );
}

#[test]
fn a_radio_is_renamed_replaced_and_let_go() {
    let log = Recorded::default();
    let mut world = World::serving(&log, Vec::new());
    assert_eq!(
        world.bind("wlan0", CHANNEL),
        Ok(()),
        "a repeat changes nothing"
    );
    let before = world.wland.moves();
    assert_eq!(world.bind("wifi", CHANNEL), Ok(()));
    let after = world.wland.moves();
    assert!(
        after.radios > before.radios && after.networks > before.networks,
        "a radio renamed is listed afresh"
    );
    assert_eq!(after.known, before.known);
    let reply = world.ask(
        &seat(),
        &WlanRequest::Status {
            iface: name("wifi"),
        },
    );
    assert!(WlanStatus::decode_reply(&reply).is_ok());
    let first_port = *world.bench.ports.keys().next().unwrap();
    assert_eq!(
        world.bind("wifi", CHANNEL + 1),
        Ok(()),
        "the driver restarted"
    );
    assert_eq!(world.bench.closed, [first_port]);
    assert_eq!(world.wland.watched().count(), 1);
    let unbind = |channel| WlanDeviceRequest::Unbind { channel }.encode().unwrap();
    assert_eq!(world.call(&admin(), &unbind(CHANNEL)), Err(Errno::NotFound));
    assert_eq!(world.call(&admin(), &unbind(CHANNEL + 1)), Ok(()));
    assert_eq!(world.wland.watched().count(), 0);
    assert_eq!(world.status(&seat()), Err(Errno::NotFound));
}

#[test]
fn an_instance_resumes_past_the_counts_the_last_one_left() {
    let log = Recorded::default();
    let mut world = World::new(&log, Vec::new());
    let held = WirelessMoves {
        radios: 40,
        networks: 7,
        known: u64::MAX,
    };
    world.wland.resume(held);
    assert_eq!(world.wland.moves(), held.next());
}

/// Regression: a listing was read a page at a time, each page built again
/// from what the service held then, so a listing that moved between pages
/// was read with networks repeated or missing.
#[test]
fn a_listing_is_answered_whole_in_one_reply() {
    use tairix_wlan::profile::{Known, Profile};
    let log = Recorded::default();
    let mut world = World::new(&log, vec![home(ApSecurity::Wpa2)]);
    let mut known = Known::new(&[7; tairix_crypto::HMAC_SHA256_KEY_LEN]);
    for at in 0..40 {
        let ssid = alloc::format!("net{at:02}");
        let network = NetworkKey {
            ssid: Ssid::new(ssid.as_bytes()).unwrap(),
            family: SecurityFamily::Open,
        };
        known.insert(Profile::new(network, b"").unwrap()).unwrap();
    }
    let document = store::encode(&known, &store::Powers::default()).unwrap();
    world
        .wland
        .load(&mut world.bench, Some(&document), 0)
        .unwrap();
    let reply = world.ask(&seat(), &WlanRequest::Known);
    let (count, _) = decode_page_reply(&reply, Listing::KNOWN.width, Listing::KNOWN.most).unwrap();
    assert_eq!(count, 40, "every remembered network, in one reply");
}

#[test]
fn remembered_settings_and_forgetting_are_kept() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    world
        .join(
            personal(b"home"),
            "correct horse",
            JoinFlags::SAVE.with(JoinFlags::HARDWARE),
        )
        .unwrap();
    world.advance(10 * SECOND);
    let kept = world.known();
    assert_eq!(kept.len(), 1);
    assert!(
        !kept[0].private,
        "the join asked for the radio's own address"
    );
    let set = |world: &mut World<'_>, request: &WlanRequest<'_>| {
        decode_status_reply(&world.ask(&seat(), request))
    };
    assert_eq!(
        set(
            &mut world,
            &WlanRequest::SetAutojoin {
                network: personal(b"home"),
                on: false
            }
        ),
        Ok(())
    );
    assert_eq!(
        set(
            &mut world,
            &WlanRequest::SetPrivate {
                network: personal(b"home"),
                on: true
            }
        ),
        Ok(())
    );
    let saved = store::decode(world.bench.saved.as_deref().unwrap()).unwrap();
    let profile = saved.known.get(&personal(b"home")).unwrap();
    assert!(!profile.autojoin && profile.private);
    let before = world.wland.moves();
    assert_eq!(
        set(
            &mut world,
            &WlanRequest::Forget {
                network: personal(b"home")
            }
        ),
        Ok(())
    );
    let after = world.wland.moves();
    assert!(
        after.known > before.known && after.networks > before.networks,
        "what is remembered, and the networks it marks, read again"
    );
    assert_eq!(
        set(
            &mut world,
            &WlanRequest::Forget {
                network: personal(b"home")
            }
        ),
        Err(Errno::NotFound)
    );
    assert!(store::decode(world.bench.saved.as_deref().unwrap())
        .unwrap()
        .known
        .is_empty());
    assert_ne!(
        world.status(&seat()).unwrap().state,
        WlanState::Connected,
        "a forgotten network is left"
    );
}

#[test]
fn a_radio_turned_off_stays_off_across_a_restart() {
    let log = Recorded::default();
    let mut world = World::serving(&log, Vec::new());
    let off = WlanRequest::SetRadio {
        iface: name("wlan0"),
        on: false,
    };
    assert_eq!(decode_status_reply(&world.ask(&seat(), &off)), Ok(()));
    assert!(!world.status(&seat()).unwrap().radio);
    let saved = world.bench.saved.clone().unwrap();
    let mut again = World::new(&log, Vec::new());
    again.wland.load(&mut again.bench, Some(&saved), 0).unwrap();
    assert_eq!(again.bind("wlan0", CHANNEL), Ok(()));
    again.settle();
    assert!(!again.status(&seat()).unwrap().radio);
    assert!(!again.bench.radio.on);
}

#[test]
fn a_driver_that_is_gone_loses_its_radio() {
    let log = Recorded::default();
    let mut world = World::serving(&log, Vec::new());
    world.bench.gone = true;
    let scan = WlanRequest::Scan {
        iface: name("wlan0"),
    };
    let _ = world.ask(&seat(), &scan);
    let status = world.status(&seat()).unwrap();
    assert_eq!(
        (status.radio, status.failure),
        (false, JoinFailure::DeviceFault)
    );
    assert_eq!(
        decode_status_reply(&world.ask(&seat(), &scan)),
        Err(Errno::DeviceFault)
    );
    assert!(log.0.borrow().contains(&crate::events::DEVICE_LOST.0));
}

#[test]
fn a_driver_gone_with_nothing_posted_is_lost_once_and_watched_no_more() {
    let log = Recorded::default();
    let mut world = World::serving(&log, vec![home(ApSecurity::Wpa2)]);
    let _ = world.ask(
        &seat(),
        &WlanRequest::Scan {
            iface: name("wlan0"),
        },
    );
    world.advance(5 * SECOND);
    let watched = world.wland.watched().next().unwrap();
    assert_eq!(watched.ticket, None, "settled with nothing posted");
    let before = world.wland.moves();
    world.bench.gone = true;
    let lost = |log: &Recorded| {
        log.0
            .borrow()
            .iter()
            .filter(|&&id| id == crate::events::DEVICE_LOST.0)
            .count()
    };
    let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
    for _ in 0..2 {
        let now = world.bench.now;
        world
            .wland
            .on_reply_ready(&mut world.bench, watched.slot, &mut reply, now);
    }
    assert_eq!(lost(&log), 1);
    assert!(
        world.wland.watched().next().is_none(),
        "a closed channel's ready reply source is watched no more"
    );
    let after = world.wland.moves();
    assert!(
        after.radios > before.radios && after.networks > before.networks,
        "the lost engine's changes are kept"
    );
}
