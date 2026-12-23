//! The fixture radio over a wired device in memory: nothing crosses its
//! controlled port until a join opens it, every frame does while it stands
//! open, and every opening is a new attachment.

extern crate std;

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::net::{
    AttachedTo, Attachment, DeviceFacts, LinkMedium, LinkState, MacAddress, McastFilter, Net,
    NetOffloads, ETHERNET_FRAME_LEN, ETHERNET_MTU,
};
use tairix_abi::driver::net_channel::AttachParams;
use tairix_abi::driver::net_ring::{
    aligned_region, FrameOffload, FrameRings, RingGeometry, RxDelivery, ServiceReport,
    REGION_ALIGN_PADDING,
};
use tairix_abi::driver::wlan_channel::{
    wlan_notify_endpoint_for, JoinAuth, JoinParams, Mfp, WlanChannelRequest,
    WLAN_CHANNEL_MAX_REPLY, WLAN_CHANNEL_MAX_REQUEST,
};
use tairix_abi::driver::BufferClass;
use tairix_abi::reply::decode_status_reply;
use tairix_abi::wlan::{Akm, Band, Channel, Cipher, SecurityClass, Ssid};
use tairix_abi::{CapabilitySummary, DriverError, Origin, ProcId, TrustDomain};
use tairix_netchan::NetChannelServer;
use tairix_wlanchan::{Radio, WlanChannelServer};

use super::{access_points, WlanSim, WPA2_BSSID, WPA2_PASSPHRASE, WPA2_SSID, WPA3_PASSPHRASE};

const NIC: [u8; 6] = [0x52, 0x54, 0, 0, 0, 0x15];
const JOINED: [u8; 6] = [0x06, 1, 2, 3, 4, 5];

/// The wire's own attachment, which the radio's frames are carried onto: not
/// one the radio's openings number, so a frame carried unconverted shows.
const WIRE: u32 = 40;

/// A wire in memory: what was sent on it, and what it will deliver, of which
/// it holds back what a full ring refuses, as a device does.
struct Wire {
    sent: Vec<Vec<u8>>,
    inbox: VecDeque<Vec<u8>>,
}

impl Net for Wire {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(DeviceFacts {
            medium: LinkMedium::Ethernet,
            mac: MacAddress::new(NIC),
            permanent: MacAddress::new(NIC),
            attachment: Attachment {
                generation: WIRE,
                to: AttachedTo::default(),
            },
            mtu: ETHERNET_MTU,
            link: LinkState::Up,
            offloads: NetOffloads::empty(),
            rx_queues: 1,
            max_tx_frame: ETHERNET_FRAME_LEN,
            multicast_filter: McastFilter::Unfiltered,
        })
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        let mut frame = [0u8; 2048];
        while let Some(len) = rings.tx.pop(WIRE, &mut frame).unwrap() {
            self.sent.push(frame[..len].to_vec());
        }
        let mut report = ServiceReport {
            link: LinkState::Up,
            attachment: WIRE,
            ..ServiceReport::default()
        };
        while let Some(frame) = self.inbox.front() {
            if matches!(
                rings.deliver(WIRE, 0, FrameOffload::None, frame).unwrap(),
                RxDelivery::RingFull
            ) {
                report.rx_ring_full = true;
                break;
            }
            self.inbox.pop_front();
        }
        Ok(report)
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

/// `request` made of `sim` as the wireless service makes it.
fn call(server: &mut WlanChannelServer, sim: &mut WlanSim<Wire>, request: &WlanChannelRequest<'_>) {
    let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
    let len = request.encode(&mut frame).unwrap();
    let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
    server.handle(sim, &wland(), &frame[..len], 0, &mut reply);
}

/// The network a port opens onto in these tests.
const HOME: AttachedTo = AttachedTo {
    network: 7,
    roam: false,
};

/// The control channel's server, attached to `sim` as the wireless service
/// attaches.
fn attached(sim: &mut WlanSim<Wire>) -> WlanChannelServer {
    let mut server = WlanChannelServer::default();
    call(
        &mut server,
        sim,
        &WlanChannelRequest::Attach {
            notify_endpoint: wlan_notify_endpoint_for(wland().pid(), 0).unwrap(),
        },
    );
    server
}

/// Join and open the port as join `id`, onto `attachment`.
fn open_port(
    server: &mut WlanChannelServer,
    sim: &mut WlanSim<Wire>,
    id: u32,
    attachment: AttachedTo,
) {
    call(server, sim, &join(id));
    call(
        server,
        sim,
        &WlanChannelRequest::OpenPort {
            join: id,
            attachment,
        },
    );
}

fn join(join: u32) -> WlanChannelRequest<'static> {
    WlanChannelRequest::Join(JoinParams {
        join,
        bssid: MacAddress::new(WPA2_BSSID),
        ssid: Ssid::new(WPA2_SSID.as_bytes()).unwrap(),
        channel: Channel::new(Band::Ghz2_4, 6).unwrap(),
        akm: Some(Akm::Psk),
        pairwise: Some(Cipher::Ccmp128),
        group: Some(Cipher::Ccmp128),
        group_mgmt: None,
        mfp: Mfp::Disabled,
        address: Some(MacAddress::new(JOINED)),
        ies: &[],
        auth: JoinAuth::Open,
    })
}

/// An Ethernet frame from `source`.
fn frame(source: [u8; 6]) -> Vec<u8> {
    let mut frame = vec![0xff; 6];
    frame.extend_from_slice(&source);
    frame.extend_from_slice(&[0x08, 0x00]);
    frame.extend_from_slice(&[0x45; 46]);
    frame
}

#[test]
fn nothing_crosses_the_port_until_a_join_opens_it_then_every_frame_does() {
    let mut sim = WlanSim::new(
        Wire {
            sent: Vec::new(),
            inbox: VecDeque::new(),
        },
        None,
    )
    .unwrap();
    let facts = sim.device_facts().unwrap();
    assert_eq!(facts.medium, LinkMedium::Wireless);
    assert_eq!(
        (facts.link, facts.mac),
        (LinkState::Down, MacAddress::new(NIC))
    );
    assert_eq!(
        sim.info().permanent,
        MacAddress::new(NIC),
        "the radio is the device"
    );

    let geometry = RingGeometry::for_device(&facts, None).unwrap();
    let mut buffer = vec![0u8; geometry.region_len() + REGION_ALIGN_PADDING];
    let region = aligned_region(&mut buffer, geometry.region_len()).unwrap();
    let mut rings = FrameRings::bind(region, geometry, BufferClass::NonSensitive).unwrap();
    let mut out = [0u8; 2048];

    for _ in 0..3 {
        rings
            .tx
            .push(facts.attachment.generation, &frame(JOINED))
            .unwrap();
        sim.nic.inbox.push_back(frame(WPA2_BSSID));
        let report = sim.service(&mut rings).unwrap();
        assert_eq!(report.link, LinkState::Down);
    }
    assert!(
        sim.nic.sent.is_empty(),
        "nothing leaves before the port opens"
    );
    assert!(
        sim.nic.inbox.is_empty(),
        "what the wire carried was drained"
    );
    assert_eq!(
        rings
            .rx_ring(0)
            .unwrap()
            .pop(facts.attachment.generation, &mut out)
            .unwrap(),
        None
    );

    let mut server = attached(&mut sim);
    open_port(&mut server, &mut sim, 1, HOME);
    let facts = sim.device_facts().unwrap();
    assert_eq!(
        (facts.link, facts.mac),
        (LinkState::Up, MacAddress::new(JOINED))
    );
    assert_eq!(
        facts.attachment,
        Attachment {
            generation: 1,
            to: HOME
        }
    );
    rings
        .tx
        .push(facts.attachment.generation, &frame(JOINED))
        .unwrap();
    sim.nic.inbox.push_back(frame(WPA2_BSSID));
    let report = sim.service(&mut rings).unwrap();
    assert_eq!(report.attachment, 1);
    assert_eq!(sim.nic.sent, [frame(JOINED)]);
    let len = rings
        .rx_ring(0)
        .unwrap()
        .pop(facts.attachment.generation, &mut out)
        .unwrap();
    assert_eq!(len, Some(frame(WPA2_BSSID).len()));
}

#[test]
fn a_frame_queued_for_one_opening_is_not_carried_onto_the_next() {
    let mut sim = WlanSim::new(
        Wire {
            sent: Vec::new(),
            inbox: VecDeque::new(),
        },
        None,
    )
    .unwrap();
    let geometry = RingGeometry::for_device(&sim.device_facts().unwrap(), None).unwrap();
    let mut buffer = vec![0u8; geometry.region_len() + REGION_ALIGN_PADDING];
    let region = aligned_region(&mut buffer, geometry.region_len()).unwrap();
    let mut rings = FrameRings::bind(region, geometry, BufferClass::NonSensitive).unwrap();
    let mut server = attached(&mut sim);
    open_port(&mut server, &mut sim, 1, HOME);
    let first = sim.device_facts().unwrap().attachment.generation;
    rings.tx.push(first, &frame(JOINED)).unwrap();
    call(
        &mut server,
        &mut sim,
        &WlanChannelRequest::Disconnect { reason: 3 },
    );
    assert_eq!(sim.device_facts().unwrap().link, LinkState::Down);
    open_port(&mut server, &mut sim, 2, HOME);
    assert_eq!(
        sim.device_facts().unwrap().attachment.generation,
        first + 1,
        "every opening is a new attachment"
    );
    let report = sim.service(&mut rings).unwrap();
    assert_eq!(report.transmitted, 0, "made for the first opening");
    assert!(sim.nic.sent.is_empty());
}

/// Regression: an opening emptied the bridge but not the wire, so the frame the
/// wire held back for want of room, heard on the network the radio was leaving,
/// was carried onto the one it joined.
#[test]
fn a_frame_the_wire_held_back_is_not_carried_onto_the_next_opening() {
    let mut sim = WlanSim::new(
        Wire {
            sent: Vec::new(),
            inbox: VecDeque::new(),
        },
        None,
    )
    .unwrap();
    let geometry = RingGeometry::for_device(&sim.device_facts().unwrap(), None).unwrap();
    let slots = geometry.rx_slots() as usize;
    assert_eq!(
        sim.geometry.rx_slots() as usize,
        slots,
        "the bridge's ring is the stack's"
    );
    let mut buffer = vec![0u8; geometry.region_len() + REGION_ALIGN_PADDING];
    let region = aligned_region(&mut buffer, geometry.region_len()).unwrap();
    let mut rings = FrameRings::bind(region, geometry, BufferClass::NonSensitive).unwrap();
    let mut server = attached(&mut sim);
    open_port(&mut server, &mut sim, 1, HOME);
    // The stack's ring fills, then the bridge's, and the wire holds the last.
    sim.nic
        .inbox
        .extend(core::iter::repeat_with(|| frame(WPA2_BSSID)).take(2 * slots + 1));
    sim.service(&mut rings).unwrap();
    sim.service(&mut rings).unwrap();
    assert_eq!(sim.nic.inbox.len(), 1, "the wire holds one back");
    call(
        &mut server,
        &mut sim,
        &WlanChannelRequest::Disconnect { reason: 3 },
    );
    open_port(&mut server, &mut sim, 2, HOME);
    let joined = sim.device_facts().unwrap().attachment.generation;
    rings.rx_ring(0).unwrap().discard_queued().unwrap();
    sim.service(&mut rings).unwrap();
    let mut out = [0u8; 2048];
    assert_eq!(
        rings.rx_ring(0).unwrap().pop(joined, &mut out).unwrap(),
        None,
        "heard before the opening"
    );
    sim.nic.inbox.push_back(frame(WPA2_BSSID));
    sim.service(&mut rings).unwrap();
    assert!(
        rings
            .rx_ring(0)
            .unwrap()
            .pop(joined, &mut out)
            .unwrap()
            .is_some(),
        "heard after it"
    );
}

/// Regression: opening the port is a control call, which raises no interrupt,
/// so the stack heard of the new attachment only when a timer of its own next
/// serviced the device. The frame channel's server, holding the radio as the
/// driver's loop holds it, sees the link move that the loop follows before it
/// parks.
#[test]
fn a_port_the_control_channel_opens_is_a_link_the_frame_channel_follows() {
    let sim = WlanSim::new(
        Wire {
            sent: Vec::new(),
            inbox: VecDeque::new(),
        },
        None,
    )
    .unwrap();
    let geometry = RingGeometry::for_device(&sim.device_facts().unwrap(), None).unwrap();
    let mut frames = NetChannelServer::new(sim);
    let attach = AttachParams {
        geometry,
        region_grant: 1,
        class: BufferClass::NonSensitive,
        notify_endpoint: 2,
    };
    let stack = ProcId::from_raw([0x14; 16]);
    assert_eq!(decode_status_reply(&frames.attach(attach, stack)), Ok(()));
    assert!(!frames.link_moved());

    let mut control = attached(frames.net_mut());
    call(&mut control, frames.net_mut(), &join(1));
    assert!(!frames.link_moved(), "a join under way moves nothing");
    let open = WlanChannelRequest::OpenPort {
        join: 1,
        attachment: HOME,
    };
    call(&mut control, frames.net_mut(), &open);
    assert!(frames.link_moved());

    let mut buffer = vec![0u8; geometry.region_len() + REGION_ALIGN_PADDING];
    let region = aligned_region(&mut buffer, geometry.region_len()).unwrap();
    frames.service(region).unwrap();
    assert!(!frames.link_moved(), "what the stack was told is the link");

    call(
        &mut control,
        frames.net_mut(),
        &WlanChannelRequest::Disconnect { reason: 3 },
    );
    assert!(frames.link_moved());
}

#[test]
fn each_network_is_its_own_and_takes_its_passphrase() {
    let aps = access_points().unwrap();
    assert_eq!(aps.len(), 2);
    assert_ne!(aps[0].ssid(), aps[1].ssid());
    assert_ne!(aps[0].bssid, aps[1].bssid);
    assert!(SecurityClass::Wpa2Personal.admits(WPA2_PASSPHRASE.as_bytes()));
    assert!(SecurityClass::Wpa3Personal.admits(WPA3_PASSPHRASE.as_bytes()));
}
