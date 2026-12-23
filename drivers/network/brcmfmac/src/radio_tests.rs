use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::net_ring::{aligned_region, RingGeometry, REGION_ALIGN_PADDING};
use tairix_abi::driver::wlan_channel::{
    wlan_notify_endpoint_for, Mfp, ResultsPage, WlanChannelRequest, WLAN_CHANNEL_MAX_REPLY,
    WLAN_CHANNEL_MAX_REQUEST,
};
use tairix_abi::driver::BufferClass;
use tairix_abi::reply::decode_status_reply;
use tairix_abi::wlan::Band;
use tairix_abi::{CapabilitySummary, Origin, ProcId, TrustDomain};
use tairix_wlanchan::WlanChannelServer;

use super::*;
use crate::bringup::tests::{scripted, up, ADDRESS};
use crate::mock::{data, event, CountingDelay, Dongle, Hook};
use crate::proto::{cmd, event as code, status as st, SET_VAR};
use crate::sdpcm::READ_BOUND;
use crate::station::tests::{bss, result};

const AP: [u8; 6] = [0x02, 0x57, 0x32, 0, 0, 1];

/// The attachment the first open port makes, which the tests' frames are made
/// for.
const ATTACHED: u32 = 1;
/// The firmware's status for a step that failed.
const FAILED: u32 = 1;
/// The service instance's first event port.
fn port() -> u64 {
    wlan_notify_endpoint_for(wland().pid(), 0).unwrap()
}

fn wland() -> Origin {
    Origin::new(
        TrustDomain::User,
        tairix_abi::system_account::WLAND_UID,
        tairix_abi::system_account::WLAND_UID,
        9,
        ProcId::from_raw([9; 16]),
        CapabilitySummary::EMPTY,
        tairix_abi::ORIGIN_CONSOLE_NONE,
    )
}

struct Rig {
    server: WlanChannelServer,
    radio: Brcmf<Dongle, CountingDelay>,
}

/// The stack's side of the frame rings, `slots` frames each way.
struct Stack {
    buffer: Vec<u8>,
    geometry: RingGeometry,
}

impl Stack {
    fn new(slots: u32) -> Self {
        let geometry = RingGeometry::new(slots, slots, MAX_FRAME, MAX_FRAME, 1).unwrap();
        Self {
            buffer: vec![0; geometry.region_len() + REGION_ALIGN_PADDING],
            geometry,
        }
    }

    fn rings(&mut self) -> FrameRings<'_> {
        let region = aligned_region(&mut self.buffer, self.geometry.region_len()).unwrap();
        FrameRings::bind(region, self.geometry, BufferClass::NonSensitive).unwrap()
    }

    /// The device signalled and the frame path ran, as the serve loop runs
    /// them.
    fn wake(&mut self, rig: &mut Rig) -> ServiceReport {
        rig.radio.ack_interrupt();
        rig.radio.service(&mut self.rings()).unwrap()
    }

    /// What the stack was handed, taken.
    fn take(&mut self) -> Vec<Vec<u8>> {
        let mut rings = self.rings();
        let ring = rings.rx_ring(0).unwrap();
        let mut out = vec![0u8; MAX_FRAME as usize];
        let mut frames = Vec::new();
        while let Some(len) = ring.pop(ATTACHED, &mut out).unwrap() {
            frames.push(out[..len].to_vec());
        }
        frames
    }
}

/// An IPv4 frame to the radio from the AP, `len` bytes long.
fn ip(len: usize) -> Vec<u8> {
    let mut frame = ADDRESS.to_vec();
    frame.extend_from_slice(&AP);
    frame.extend_from_slice(&[0x08, 0x00]);
    frame.resize(len, 0x45);
    frame
}

impl Rig {
    fn new() -> Self {
        Self::with(scripted())
    }

    fn with(dongle: Dongle) -> Self {
        let mut rig = Self {
            server: WlanChannelServer::default(),
            radio: up(dongle).expect("the radio comes up").radio,
        };
        assert_eq!(
            rig.ask(&WlanChannelRequest::Attach {
                notify_endpoint: port()
            }),
            Ok(())
        );
        rig
    }

    fn dongle(&mut self) -> &mut Dongle {
        self.radio.device_mut().backplane().card()
    }

    fn hook(&mut self, hook: Hook) {
        self.dongle().firmware.hook = Some(hook);
    }

    fn raw(&mut self, request: &WlanChannelRequest<'_>) -> Vec<u8> {
        let mut frame = [0u8; WLAN_CHANNEL_MAX_REQUEST];
        let len = request.encode(&mut frame).unwrap();
        let mut reply = vec![0u8; WLAN_CHANNEL_MAX_REPLY];
        let answer = self
            .server
            .handle(&mut self.radio, &wland(), &frame[..len], 0, &mut reply);
        reply.truncate(answer.reply_len());
        reply
    }

    fn ask(&mut self, request: &WlanChannelRequest<'_>) -> Result<(), Errno> {
        decode_status_reply(&self.raw(request))
    }

    /// The device signalled: what the service is told.
    fn interrupt(&mut self) -> Vec<Vec<u8>> {
        self.radio.ack_interrupt();
        self.events()
    }

    /// Everything the radio has to tell the service.
    fn events(&mut self) -> Vec<Vec<u8>> {
        self.server.collect(&mut self.radio, 0);
        let mut posted = Vec::new();
        self.server.flush(&mut self.radio, |port, frame| {
            assert_eq!(port, self::port());
            posted.push(frame.to_vec());
            Ok(())
        });
        posted
    }

    fn join(&mut self, auth: JoinAuth<'_>, akm: Option<Akm>) -> Result<(), Errno> {
        let rsne = [48, 2, 1, 0];
        let ciphers = akm.map(|_| Cipher::Ccmp128);
        let params = JoinParams {
            join: 4,
            bssid: MacAddress::new(AP),
            ssid: Ssid::new(b"home").unwrap(),
            channel: Channel::new(Band::Ghz2_4, 6).unwrap(),
            akm,
            pairwise: ciphers,
            group: ciphers,
            group_mgmt: akm.map(|_| Cipher::BipCmac128),
            mfp: match akm {
                None => Mfp::Disabled,
                Some(Akm::Sae) => Mfp::Required,
                Some(_) => Mfp::Capable,
            },
            address: None,
            ies: &rsne,
            auth,
        };
        self.ask(&WlanChannelRequest::Join(params))
    }

    /// Join the WPA2 network and have the firmware report the association.
    fn associated(&mut self) {
        self.dongle()
            .firmware
            .vars
            .insert("assoc_info".into(), [8, 0, 0, 0, 4, 0, 0, 0].to_vec());
        self.dongle().firmware.vars.insert(
            "assoc_req_ies".into(),
            vec![1, 2, 0x82, 0x84, 48, 2, 1, 0, 9, 9],
        );
        self.hook(alloc::boxed::Box::new(|command| {
            if command.name.as_deref() == Some("join") {
                vec![(1, event(code::SET_SSID, st::SUCCESS, 0, 0, AP, &[]))]
            } else {
                Vec::new()
            }
        }));
        self.join(JoinAuth::Open, Some(Akm::Psk)).unwrap();
    }
}

fn decoded(frame: &[u8]) -> WlanEvent<'_> {
    WlanEvent::decode(frame).unwrap()
}

#[test]
fn its_facts_are_the_firmwares() {
    let rig = Rig::new();
    let info = rig.radio.info();
    assert_eq!(*info.permanent.as_octets(), ADDRESS);
    assert!(info.features.contains(DeviceFeatures::SAE_HOST));
    assert!(info.features.contains(DeviceFeatures::MFP));
    assert!(!info.features.contains(DeviceFeatures::SAE_OFFLOAD));
    assert!(
        !info.features.contains(DeviceFeatures::JOIN_ELEMENTS),
        "`wpaie` carries the RSNE alone"
    );
    assert!(info.akms.contains(Akm::Sae));
    assert!(info.ciphers.contains(Cipher::BipCmac128));
    assert!(info.bands.contains(Band::Ghz2_4) && info.bands.contains(Band::Ghz5));
}

#[test]
fn a_scan_reports_what_it_heard_and_its_end() {
    let mut rig = Rig::new();
    let heard = bss(AP, 0x1006, -51, &[0, 4, b'h', b'o', b'm', b'e']);
    rig.hook(alloc::boxed::Box::new(move |command| {
        if command.name.as_deref() == Some("escan") {
            vec![
                (
                    1,
                    event(
                        code::ESCAN_RESULT,
                        st::PARTIAL,
                        0,
                        0,
                        [0; 6],
                        &result(&heard),
                    ),
                ),
                (1, event(code::ESCAN_RESULT, st::SUCCESS, 0, 0, [0; 6], &[])),
            ]
        } else {
            Vec::new()
        }
    }));
    let hidden = Ssid::new(b"attic").unwrap();
    let scan = ScanRequest::new(5, true, None, &[hidden], &[]).unwrap();
    assert_eq!(rig.ask(&WlanChannelRequest::Scan(scan)), Ok(()));
    let events = rig.events();
    assert_eq!(
        events.iter().map(|e| decoded(e)).collect::<Vec<_>>(),
        [WlanEvent::ScanDone {
            id: 5,
            status: ScanStatus::Complete
        }]
    );
    let page = rig.raw(&WlanChannelRequest::Results {
        offset: 0,
        limit: 16,
    });
    let mut page = ResultsPage::decode(&page).unwrap();
    let record = page.next().unwrap();
    assert_eq!(*record.bssid.as_octets(), AP);
    assert_eq!(record.signal_dbm, -51);
    let escan = rig.dongle().firmware.last_set("escan").unwrap();
    assert_eq!(
        &escan[8 + 64 + 36 + 4..8 + 64 + 36 + 9],
        b"attic",
        "after the wildcard"
    );
}

#[test]
fn a_join_hands_the_firmware_the_rsne_among_its_elements() {
    let mut rig = Rig::new();
    let ies = [244, 1, 0x20, 48, 2, 1, 0, 221, 1, 9];
    let params = JoinParams {
        join: 4,
        bssid: MacAddress::new(AP),
        ssid: Ssid::new(b"home").unwrap(),
        channel: Channel::new(Band::Ghz2_4, 6).unwrap(),
        akm: Some(Akm::Psk),
        pairwise: Some(Cipher::Ccmp128),
        group: Some(Cipher::Ccmp128),
        group_mgmt: Some(Cipher::BipCmac128),
        mfp: Mfp::Capable,
        address: None,
        ies: &ies,
        auth: JoinAuth::Open,
    };
    assert_eq!(rig.ask(&WlanChannelRequest::Join(params)), Ok(()));
    assert_eq!(
        rig.dongle().firmware.last_set("wpaie"),
        Some(vec![48, 2, 1, 0])
    );
}

#[test]
fn a_wpa2_join_sets_its_security_and_reports_the_association() {
    let mut rig = Rig::new();
    rig.associated();
    let firmware = &rig.dongle().firmware;
    assert_eq!(firmware.last_set("wpaie"), Some(vec![48, 2, 1, 0]));
    assert_eq!(
        firmware.last_set("wpa_auth"),
        Some(0x80u32.to_le_bytes().to_vec())
    );
    assert_eq!(firmware.last_set("auth"), Some(0u32.to_le_bytes().to_vec()));
    assert_eq!(firmware.last_set("wsec"), Some(4u32.to_le_bytes().to_vec()));
    assert_eq!(firmware.last_set("mfp"), Some(1u32.to_le_bytes().to_vec()));
    let join = firmware.last_set("join").unwrap();
    assert_eq!(&join[56..62], &AP);
    let order: Vec<&str> = firmware
        .commands
        .iter()
        .filter(|c| c.cmd == SET_VAR)
        .filter_map(|c| c.name.as_deref())
        .skip_while(|name| !["wpa_auth", "wpaie"].contains(name))
        .collect();
    assert_eq!(
        order,
        ["wpa_auth", "auth", "wsec", "mfp", "sup_wpa", "wpaie", "join"],
        "the ciphers before protection, which they would reset, and the \
         element once every setting it describes stands"
    );
    let events = rig.events();
    assert_eq!(
        decoded(&events[0]),
        WlanEvent::Associated {
            join: 4,
            bssid: MacAddress::new(AP),
            request: &[1, 2, 0x82, 0x84, 48, 2, 1, 0]
        }
    );
}

/// What of its request an association is reported with, the firmware
/// answering `info` and `elements` of it, or refusing one it is not given.
fn request_reported(info: Option<Vec<u8>>, elements: Option<Vec<u8>>) -> Vec<u8> {
    let mut rig = Rig::new();
    rig.associated();
    let firmware = &mut rig.dongle().firmware;
    for (name, value) in [("assoc_info", info), ("assoc_req_ies", elements)] {
        if let Some(value) = value {
            firmware.vars.insert(name.into(), value);
        } else {
            firmware.refuse_vars.insert(name.into(), bcme::UNSUPPORTED);
        }
    }
    let events = rig.events();
    let WlanEvent::Associated {
        join: 4, request, ..
    } = decoded(&events[0])
    else {
        panic!("the association is reported: {events:?}");
    };
    request.to_vec()
}

#[test]
fn an_association_is_reported_whatever_the_firmware_says_of_its_request() {
    let rsne = vec![48, 2, 1, 0];
    let length = |len: u32| Some(len.to_le_bytes().repeat(2));
    assert_eq!(request_reported(length(4), Some(rsne.clone())), rsne);
    assert_eq!(request_reported(length(2), Some(rsne.clone())), rsne[..2]);
    let long = vec![7; MAX_ASSOC_IES];
    assert_eq!(request_reported(length(4096), Some(long.clone())), long);
    for (info, elements) in [
        (None, Some(rsne.clone())),
        (Some(vec![4, 0]), Some(rsne.clone())),
        (length(0), Some(rsne)),
        (length(4), None),
    ] {
        assert!(request_reported(info, elements).is_empty());
    }
}

#[test]
fn the_handshake_runs_over_eapol_and_the_port_opens_on_the_host_s_word() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    let mut eapol = ADDRESS.to_vec();
    eapol.extend_from_slice(&AP);
    eapol.extend_from_slice(&[0x88, 0x8e, 2, 3, 0, 1, 9]);
    rig.dongle().queue(2, &data(&eapol));
    let events = rig.interrupt();
    assert_eq!(
        decoded(&events[0]),
        WlanEvent::EapolRx {
            join: 4,
            frame: &[2, 3, 0, 1, 9]
        }
    );
    assert!(
        rig.radio.link.held.is_empty(),
        "a handshake frame never reaches the stack"
    );

    assert_eq!(
        rig.ask(&WlanChannelRequest::EapolTx {
            join: 4,
            frame: &[2, 3, 0, 1, 7]
        }),
        Ok(())
    );
    let sent = rig.dongle().firmware.data.pop().unwrap();
    assert_eq!(&sent[..6], &AP);
    assert_eq!(&sent[6..12], &ADDRESS);
    assert_eq!(&sent[12..], &[0x88, 0x8e, 2, 3, 0, 1, 7]);

    let key = [0x42u8; 16];
    let params = KeyParams {
        kind: tairix_abi::driver::wlan_channel::KeyKind::Pairwise,
        index: 0,
        cipher: Cipher::Ccmp128,
        rsc: [0; 8],
        key: &key,
    };
    assert_eq!(
        rig.ask(&WlanChannelRequest::SetKey {
            join: 4,
            key: params
        }),
        Ok(())
    );
    assert!(
        !rig.dongle().region().windows(16).any(|w| w == key),
        "no key left behind"
    );

    let ip = ip(17);
    rig.dongle().queue(2, &data(&ip));
    rig.interrupt();
    assert!(
        rig.radio.link.held.is_empty(),
        "nothing before the port opens"
    );
    assert_eq!(rig.radio.device_facts().unwrap().link, LinkState::Down);

    let attachment = AttachedTo {
        network: 3,
        roam: false,
    };
    assert_eq!(
        rig.ask(&WlanChannelRequest::OpenPort {
            join: 4,
            attachment
        }),
        Ok(())
    );
    let facts = rig.radio.device_facts().unwrap();
    assert_eq!(
        (facts.link, facts.attachment.generation, facts.attachment.to),
        (LinkState::Up, 1, attachment)
    );
    assert_eq!(
        rig.dongle().firmware.runs_of(cmd::SET_SCB_AUTHORIZE),
        [AP.to_vec()],
        "in the firmware too"
    );
    rig.dongle().queue(2, &data(&ip));
    rig.interrupt();
    let mut stack = Stack::new(8);
    assert_eq!(stack.wake(&mut rig).received, 1);
    assert_eq!(stack.take(), [ip], "data flows once it is open");
}

#[test]
fn a_link_that_ends_as_the_port_opens_leaves_it_shut() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    // The end comes ahead of the command's answer.
    rig.dongle()
        .queue(1, &event(code::LINK, st::SUCCESS, 0, 0, AP, &[]));
    let opened = rig.ask(&WlanChannelRequest::OpenPort {
        join: 4,
        attachment: AttachedTo {
            network: 3,
            roam: false,
        },
    });
    assert_eq!(opened, Err(Errno::Stale));
    assert_eq!(rig.radio.device_facts().unwrap().link, LinkState::Down);
}

/// Regression: frames queued while the port was open outlived its closing,
/// and reached the stack from a network the radio had left.
#[test]
fn closing_the_port_drops_what_it_queued() {
    let ip = ip(17);
    for end in 0..3 {
        let mut rig = Rig::new();
        rig.associated();
        rig.events();
        rig.ask(&WlanChannelRequest::OpenPort {
            join: 4,
            attachment: AttachedTo::default(),
        })
        .unwrap();
        rig.dongle().queue(2, &data(&ip));
        rig.interrupt();
        assert!(!rig.radio.link.held.is_empty());
        match end {
            0 => {
                rig.dongle()
                    .queue(1, &event(code::DEAUTH_IND, st::SUCCESS, 7, 0, AP, &[]));
                rig.interrupt();
            }
            1 => rig
                .ask(&WlanChannelRequest::Disconnect { reason: 3 })
                .unwrap(),
            _ => rig.radio.detach(),
        }
        assert!(rig.radio.link.held.is_empty(), "end {end}");
    }
}

/// Regression: frames dropped for want of room were counted and never
/// reported; every service report now carries the count.
#[test]
fn frames_past_the_queue_are_counted_missed() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    rig.ask(&WlanChannelRequest::OpenPort {
        join: 4,
        attachment: AttachedTo::default(),
    })
    .unwrap();
    let full = ip(MAX_FRAME as usize);
    for _ in 0..READ_BOUND + 5 {
        rig.radio.link.data(&full);
    }
    assert_eq!(rig.radio.link.missed, 5);
    let mut stack = Stack::new(128);
    let report = stack.wake(&mut rig);
    let bound = u32::try_from(READ_BOUND).unwrap();
    assert_eq!((report.received, report.missed), (bound, 5));
    assert_eq!(stack.take().len(), READ_BOUND);
}

/// A service reads the bus itself and hands what it reads straight to the
/// stack: nothing is copied aside on the way.
#[test]
fn a_service_hands_what_waits_straight_to_the_stack() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    rig.ask(&WlanChannelRequest::OpenPort {
        join: 4,
        attachment: AttachedTo::default(),
    })
    .unwrap();
    let frames: Vec<Vec<u8>> = (0..3).map(|n| ip(60 + n)).collect();
    for frame in &frames {
        rig.dongle().queue(2, &data(frame));
    }
    rig.dongle().queue(
        1,
        &event(code::RSSI, st::SUCCESS, 0, 0, AP, &(-61i32).to_be_bytes()),
    );
    rig.radio.ack_interrupt();
    assert!(rig.radio.busy(), "acknowledging reads nothing");
    let mut stack = Stack::new(8);
    let report = rig.radio.service(&mut stack.rings()).unwrap();
    assert!(rig.radio.link.held.is_empty(), "nothing held on the way");
    assert_eq!((report.received, report.link), (3, LinkState::Up));
    assert_eq!(stack.take(), frames);
    assert_eq!(
        rig.events().iter().map(|e| decoded(e)).collect::<Vec<_>>(),
        [WlanEvent::Signal { signal_dbm: -61 }],
        "the events among them still reach the service"
    );
}

/// The stack's frames go to the radio together, in one call to the card.
#[test]
fn a_service_sends_the_stack_s_frames_together() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    rig.ask(&WlanChannelRequest::OpenPort {
        join: 4,
        attachment: AttachedTo::default(),
    })
    .unwrap();
    let frames: Vec<Vec<u8>> = (0..3).map(|n| ip(60 + 400 * n)).collect();
    let mut stack = Stack::new(8);
    for frame in &frames {
        stack.rings().tx.push(ATTACHED, frame).unwrap();
    }
    let before = rig.dongle().batches;
    let report = rig.radio.service(&mut stack.rings()).unwrap();
    assert_eq!(report.transmitted, 3);
    assert_eq!(rig.dongle().batches - before, 1, "one call for all three");
    assert_eq!(rig.dongle().firmware.data, frames);
}

/// What a full ring could not take is held, and handed over first, in the
/// order it came, once the stack has made room.
#[test]
fn a_full_ring_holds_what_follows_in_order() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    rig.ask(&WlanChannelRequest::OpenPort {
        join: 4,
        attachment: AttachedTo::default(),
    })
    .unwrap();
    let frames: Vec<Vec<u8>> = (0..6).map(|n| ip(60 + n)).collect();
    for frame in &frames[..4] {
        rig.dongle().queue(2, &data(frame));
    }
    let mut stack = Stack::new(2);
    let report = stack.wake(&mut rig);
    assert!(report.rx_ring_full);
    assert_eq!(stack.take(), frames[..2]);
    for frame in &frames[4..] {
        rig.dongle().queue(2, &data(frame));
    }
    stack.wake(&mut rig);
    assert_eq!(stack.take(), frames[2..4], "the held frames first");
    stack.wake(&mut rig);
    assert_eq!(stack.take(), frames[4..]);
    assert!(rig.radio.link.held.is_empty());
}

/// A roam opens the port onto a new attachment: nothing queued or held for the
/// one it replaced crosses onto it.
#[test]
fn nothing_made_for_the_attachment_a_roam_left_crosses_onto_the_next() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    let open = |rig: &mut Rig| {
        rig.ask(&WlanChannelRequest::OpenPort {
            join: 4,
            attachment: AttachedTo::default(),
        })
        .unwrap();
    };
    open(&mut rig);
    for frame in (0..3).map(|n| ip(60 + n)) {
        rig.dongle().queue(2, &data(&frame));
    }
    let mut stack = Stack::new(2);
    assert!(stack.wake(&mut rig).rx_ring_full, "one frame held");
    stack.take();
    stack.rings().tx.push(ATTACHED, &ip(80)).unwrap();

    open(&mut rig);
    let report = stack.wake(&mut rig);
    assert_eq!(report.attachment, ATTACHED + 1);
    assert_eq!(report.received, 0, "the held frame was heard on the first");
    assert_eq!(report.transmitted, 0, "the queued one was made for it");
    assert!(stack.take().is_empty());
    assert!(rig.dongle().firmware.data.is_empty());
}

/// Regression: a frame longer than the stack's ring slots stayed at the head
/// of the queue, refused by every service, and the interface carried nothing
/// again.
#[test]
fn a_frame_past_the_mtu_is_dropped_and_the_rest_flow() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    rig.ask(&WlanChannelRequest::OpenPort {
        join: 4,
        attachment: AttachedTo::default(),
    })
    .unwrap();
    let small = ip(60);
    for frame in [ip(MAX_FRAME as usize + 1), small.clone()] {
        rig.dongle().queue(2, &data(&frame));
    }
    rig.interrupt();
    let mut stack = Stack::new(8);
    assert_eq!(stack.wake(&mut rig).received, 1);
    assert_eq!(stack.take(), core::slice::from_ref(&small));
    for frame in [ip(MAX_FRAME as usize + 1), small.clone()] {
        rig.dongle().queue(2, &data(&frame));
    }
    assert_eq!(stack.wake(&mut rig).received, 1);
    assert_eq!(stack.take(), [small], "the direct path drops it too");
}

/// With no service to drain the bus, the radio's own work still reads it:
/// the service hears its events, and the frames among them wait for a stack.
#[test]
fn with_no_stack_the_radio_still_reads_its_events() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    rig.ask(&WlanChannelRequest::OpenPort {
        join: 4,
        attachment: AttachedTo::default(),
    })
    .unwrap();
    rig.dongle().queue(2, &data(&ip(60)));
    rig.dongle().queue(
        1,
        &event(code::RSSI, st::SUCCESS, 0, 0, AP, &(-70i32).to_be_bytes()),
    );
    assert_eq!(
        rig.interrupt()
            .iter()
            .map(|e| decoded(e))
            .collect::<Vec<_>>(),
        [WlanEvent::Signal { signal_dbm: -70 }]
    );
    assert!(
        !rig.radio.link.held.is_empty(),
        "the frame waits for a stack"
    );
    assert!(!rig.radio.busy(), "the bus was drained");
}

#[test]
fn the_ap_leaving_ends_the_join_and_closes_the_port() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    rig.ask(&WlanChannelRequest::OpenPort {
        join: 4,
        attachment: AttachedTo::default(),
    })
    .unwrap();
    rig.dongle()
        .queue(1, &event(code::DEAUTH_IND, st::SUCCESS, 7, 0, AP, &[]));
    rig.dongle()
        .queue(1, &event(code::LINK, st::SUCCESS, 0, 0, AP, &[]));
    let events = rig.interrupt();
    assert_eq!(
        events.iter().map(|e| decoded(e)).collect::<Vec<_>>(),
        [WlanEvent::Disassociated {
            join: 4,
            reason: 7,
            by_peer: true
        }],
        "one departure, however many say so"
    );
    assert_eq!(rig.radio.device_facts().unwrap().link, LinkState::Down);
    assert_eq!(
        rig.ask(&WlanChannelRequest::EapolTx {
            join: 4,
            frame: &[1]
        }),
        Err(Errno::Stale)
    );
}

#[test]
fn leaving_on_the_host_s_word_tells_it_nothing() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    assert_eq!(
        rig.ask(&WlanChannelRequest::Disconnect { reason: 3 }),
        Ok(())
    );
    let leave = rig.dongle().firmware.runs_of(cmd::DISASSOC).pop().unwrap();
    assert_eq!(leave, scb_val(3, AP).to_vec());
    assert!(rig.events().is_empty());
}

#[test]
fn a_failed_association_carries_the_status_the_ap_gave() {
    let mut rig = Rig::new();
    rig.hook(alloc::boxed::Box::new(|command| {
        if command.name.as_deref() == Some("join") {
            vec![
                (1, event(code::ASSOC, FAILED, 17, 0, AP, &[])),
                (1, event(code::SET_SSID, FAILED, 0, 0, AP, &[])),
            ]
        } else {
            Vec::new()
        }
    }));
    rig.join(JoinAuth::Open, Some(Akm::Psk)).unwrap();
    let events = rig.events();
    assert_eq!(
        decoded(&events[0]),
        WlanEvent::JoinFailed {
            join: 4,
            stage: JoinStage::Assoc,
            status: 17
        }
    );
}

#[test]
fn host_sae_is_relayed_through_the_firmware() {
    let mut rig = Rig::new();
    let mut request = vec![0u8; 60];
    request[2..8].copy_from_slice(&AP);
    rig.hook(alloc::boxed::Box::new(move |command| {
        if command.name.as_deref() == Some("join") {
            vec![(
                1,
                event(code::EXT_AUTH_REQ, st::SUCCESS, 0, 0, AP, &request),
            )]
        } else {
            Vec::new()
        }
    }));
    rig.join(JoinAuth::SaeHost, Some(Akm::Sae)).unwrap();
    assert_eq!(
        rig.dongle().firmware.last_set("auth"),
        Some(3u32.to_le_bytes().to_vec())
    );
    assert_eq!(
        rig.dongle().firmware.last_set("wpa_auth"),
        Some(0x4_0000u32.to_le_bytes().to_vec())
    );
    let events = rig.events();
    assert_eq!(
        decoded(&events[0]),
        WlanEvent::AuthStart {
            join: 4,
            bssid: MacAddress::new(AP)
        }
    );

    assert_eq!(
        rig.ask(&WlanChannelRequest::AuthTx {
            join: 4,
            body: b"commit"
        }),
        Ok(())
    );
    let frame = rig.dongle().firmware.last_set("mgmt_frame").unwrap();
    assert_eq!(&frame[32..], b"commit");
    assert_eq!(&frame[12..14], &6u16.to_le_bytes(), "on the AP's channel");

    let mut rx = vec![0u8; 16 + 24];
    rx[16] = 0xB0;
    rx.extend_from_slice(b"confirm");
    rig.dongle().queue(
        1,
        &event(code::EXT_AUTH_FRAME_RX, st::SUCCESS, 0, 0, AP, &rx),
    );
    let events = rig.interrupt();
    assert_eq!(
        decoded(&events[0]),
        WlanEvent::AuthRx {
            join: 4,
            body: b"confirm"
        }
    );

    assert_eq!(
        rig.ask(&WlanChannelRequest::AuthDone {
            join: 4,
            status: 0,
            pmkid: [7; 16]
        }),
        Ok(())
    );
    let status = rig.dongle().firmware.last_set("auth_status").unwrap();
    assert_eq!(&status[..2], &4u16.to_le_bytes());
    assert_eq!(&status[44..60], &[7; 16]);
}

/// An escan's closing event, its results tagged `sync`.
fn scan_end(sync: u16) -> Vec<u8> {
    let mut data = result(&[]);
    data.truncate(12);
    data[..4].copy_from_slice(&12u32.to_le_bytes());
    data[8..10].copy_from_slice(&sync.to_le_bytes());
    data[10..12].copy_from_slice(&0u16.to_le_bytes());
    event(code::ESCAN_RESULT, st::SUCCESS, 0, 0, [0; 6], &data)
}

/// Regression: every scan's results carried one tag, so a superseded
/// scan's end closed the scan that superseded it.
#[test]
fn a_superseded_scans_end_does_not_close_the_scan_after_it() {
    let mut rig = Rig::new();
    let first = ScanRequest::new(5, true, None, &[], &[]).unwrap();
    rig.ask(&WlanChannelRequest::Scan(first)).unwrap();
    let second = ScanRequest::new(6, true, None, &[], &[]).unwrap();
    rig.ask(&WlanChannelRequest::Scan(second)).unwrap();
    assert_eq!(
        rig.events().iter().map(|e| decoded(e)).collect::<Vec<_>>(),
        [WlanEvent::ScanDone {
            id: 5,
            status: ScanStatus::Aborted
        }]
    );
    rig.dongle().queue(1, &scan_end(1));
    assert!(rig.interrupt().is_empty(), "the first scan's end");
    rig.dongle().queue(1, &scan_end(2));
    assert_eq!(
        rig.interrupt()
            .iter()
            .map(|e| decoded(e))
            .collect::<Vec<_>>(),
        [WlanEvent::ScanDone {
            id: 6,
            status: ScanStatus::Complete
        }]
    );
}

/// Regression: switching the radio off dropped the scan under way, and the
/// service never heard it end.
#[test]
fn switching_the_radio_off_ends_the_scan_under_way() {
    let mut rig = Rig::new();
    let scan = ScanRequest::new(5, true, None, &[], &[]).unwrap();
    rig.ask(&WlanChannelRequest::Scan(scan)).unwrap();
    rig.ask(&WlanChannelRequest::Radio { on: false }).unwrap();
    assert_eq!(
        rig.events().iter().map(|e| decoded(e)).collect::<Vec<_>>(),
        [WlanEvent::ScanDone {
            id: 5,
            status: ScanStatus::Aborted
        }]
    );
}

/// Regression: the firmware's word was taken for another AP than the one
/// joined — an authentication request naming another peer, a join success
/// from another address — and an SAE body past the channel's bound was
/// relayed.
#[test]
fn what_names_another_ap_or_overruns_the_channel_is_not_believed() {
    let other = [0x02, 0x57, 0x32, 0, 0, 9];
    let mut rig = Rig::new();
    let mut request = vec![0u8; 60];
    request[2..8].copy_from_slice(&other);
    rig.hook(alloc::boxed::Box::new(move |command| {
        if command.name.as_deref() == Some("join") {
            vec![(
                1,
                event(code::EXT_AUTH_REQ, st::SUCCESS, 0, 0, AP, &request),
            )]
        } else {
            Vec::new()
        }
    }));
    rig.join(JoinAuth::SaeHost, Some(Akm::Sae)).unwrap();
    assert!(
        rig.events().is_empty(),
        "no authentication with another peer"
    );
    let mut rx = vec![0u8; 16 + 24];
    rx[16] = 0xB0;
    rx.extend_from_slice(&[0; MAX_SAE_BODY + 1]);
    rig.dongle().queue(
        1,
        &event(code::EXT_AUTH_FRAME_RX, st::SUCCESS, 0, 0, AP, &rx),
    );
    assert!(rig.interrupt().is_empty(), "no body past the bound");
    rig.dongle()
        .queue(1, &event(code::SET_SSID, st::SUCCESS, 0, 0, other, &[]));
    assert!(matches!(
        rig.interrupt()
            .iter()
            .map(|e| decoded(e))
            .collect::<Vec<_>>()
            .as_slice(),
        [WlanEvent::JoinFailed { join: 4, .. }]
    ));
}

/// Regression: past the notes' bound the oldest went whatever it was, so a
/// flood of handshake frames could crowd out a departure, unheard and
/// uncounted.
#[test]
fn a_flood_of_frames_never_crowds_out_an_outcome_and_the_loss_is_counted() {
    let mut rig = Rig::new();
    rig.radio.link.note(Note::Disassociated {
        join: 4,
        reason: 7,
        by_peer: true,
    });
    for _ in 0..NOTES_MAX + 6 {
        rig.radio.link.note(Note::EapolRx {
            join: 4,
            frame: vec![2, 3],
        });
    }
    let events = rig.events();
    assert_eq!(
        events.first().map(|e| decoded(e)),
        Some(WlanEvent::Disassociated {
            join: 4,
            reason: 7,
            by_peer: true
        })
    );
    assert!(
        rig.server.lost_to_report().is_some(),
        "the frames given up are counted"
    );
}

#[test]
fn a_request_about_another_join_is_stale() {
    let mut rig = Rig::new();
    rig.associated();
    assert_eq!(
        rig.ask(&WlanChannelRequest::EapolTx {
            join: 5,
            frame: &[1]
        }),
        Err(Errno::Stale)
    );
    assert_eq!(
        rig.ask(&WlanChannelRequest::AuthTx {
            join: 4,
            body: &[1]
        }),
        Err(Errno::Stale),
        "no SAE on this join"
    );
}

#[test]
fn the_signal_comes_from_the_joined_link() {
    let mut rig = Rig::new();
    assert_eq!(rig.radio.signal(), Err(Errno::NotConnected));
    rig.associated();
    rig.events();
    let firmware = &mut rig.dongle().firmware;
    firmware
        .answers
        .insert(cmd::GET_RSSI, (-55i32).to_le_bytes().to_vec());
    firmware
        .answers
        .insert(cmd::GET_PHY_NOISE, (-92i32).to_le_bytes().to_vec());
    let mut info = vec![0u8; 296];
    info[0] = 4;
    info[8..12].copy_from_slice(&0x4000u32.to_le_bytes());
    info[68..72].copy_from_slice(&72_200u32.to_le_bytes());
    info[72..76].copy_from_slice(&65_000u32.to_le_bytes());
    firmware
        .var_params
        .insert(("sta_info".into(), AP.to_vec()), info);
    firmware
        .vars
        .insert("chanspec".into(), 0x1006u32.to_le_bytes().to_vec());
    let report = rig.radio.signal().unwrap();
    assert_eq!(
        report,
        SignalReport {
            signal_dbm: -55,
            noise_dbm: -92,
            tx_rate_kbps: 72_200,
            rx_rate_kbps: 65_000,
            width: Some(tairix_abi::wlan::ChannelWidth::Mhz20),
        }
    );
}

#[test]
fn a_threshold_crossing_is_reported() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.ask(&WlanChannelRequest::Thresholds {
            low_dbm: -80,
            high_dbm: -60
        }),
        Ok(())
    );
    assert_eq!(
        rig.dongle().firmware.last_set("rssi_event"),
        Some(rssi_event(-80, -60).to_vec())
    );
    let mut rssi = (-81i32).to_be_bytes().to_vec();
    rssi.extend_from_slice(&[0; 8]);
    rig.dongle()
        .queue(1, &event(code::RSSI, st::SUCCESS, 0, 0, [0; 6], &rssi));
    let events = rig.interrupt();
    assert_eq!(decoded(&events[0]), WlanEvent::Signal { signal_dbm: -81 });
}

#[test]
fn a_country_brings_its_channel_list() {
    let mut rig = Rig::new();
    let mut specs = 1u32.to_le_bytes().to_vec();
    specs.extend_from_slice(&0x1001u32.to_le_bytes());
    rig.dongle().firmware.vars.insert("chanspecs".into(), specs);
    assert_eq!(
        rig.ask(&WlanChannelRequest::Country { alpha2: *b"GB" }),
        Ok(())
    );
    assert_eq!(
        rig.dongle().firmware.last_set("country"),
        Some(station::country(*b"GB").to_vec())
    );
    let info = rig.radio.info();
    assert_eq!(info.country, *b"GB");
    assert_eq!(info.channels.as_slice().len(), 1);
    assert_eq!(
        rig.ask(&WlanChannelRequest::Country { alpha2: *b"XX" }),
        Ok(())
    );
    assert_eq!(
        rig.dongle().firmware.last_set("country"),
        Some(station::country(*b"XZ").to_vec()),
        "the world setting restores the firmware's own"
    );
}

/// Regression: the world setting named the first two letters of the firmware's
/// own country, its rules' revision and their string lost.
#[test]
fn the_world_setting_restores_the_firmware_s_own_country_whole() {
    let own = b"ALL\0\x05\0\0\0X2\0\0";
    let mut dongle = scripted();
    dongle.firmware.vars.insert("country".into(), own.to_vec());
    let mut rig = Rig::with(dongle);
    assert_eq!(rig.radio.info().country, station::WORLD);
    rig.ask(&WlanChannelRequest::Country { alpha2: *b"GB" })
        .unwrap();
    rig.ask(&WlanChannelRequest::Country {
        alpha2: station::WORLD,
    })
    .unwrap();
    assert_eq!(
        rig.dongle().firmware.last_set("country"),
        Some(own.to_vec())
    );
}

/// Regression: the end of the link to the network left, reported late, failed
/// the join to the next.
#[test]
fn the_last_network_s_link_ending_is_not_this_one_s() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    let other = [0x02, 0, 0, 0, 0, 0x77];
    rig.dongle()
        .queue(1, &event(code::LINK, st::SUCCESS, 0, 0, other, &[]));
    assert!(rig.interrupt().is_empty(), "another network's");
    rig.dongle()
        .queue(1, &event(code::LINK, st::SUCCESS, 0, 0, [0; 6], &[]));
    let events = rig.interrupt();
    assert!(
        matches!(decoded(&events[0]), WlanEvent::Disassociated { .. }),
        "one naming no AP is this one's"
    );
}

#[test]
fn a_halted_firmware_is_reported_once_and_the_radio_refuses_after() {
    let mut rig = Rig::new();
    let core = crate::mock::CORES[3].base;
    rig.dongle()
        .set_word(core + 0x20, crate::sdpcm::int::HOST_INT);
    rig.dongle().set_word(core + 0x4C, 0x10);
    rig.dongle().interrupt = true;
    assert!(!rig.radio.failed());
    let events = rig.interrupt();
    assert_eq!(
        decoded(&events[0]),
        WlanEvent::DeviceFault { code: fault::BUS }
    );
    assert!(
        rig.radio.failed(),
        "its loop ends, so the driver is loaded again"
    );
    assert_eq!(
        rig.ask(&WlanChannelRequest::PowerSave { on: false }),
        Err(Errno::DeviceFault)
    );
    assert!(rig.interrupt().is_empty(), "told once");
}

#[test]
fn a_firmware_that_stops_answering_is_reported_and_one_that_refuses_is_not() {
    let mut rig = Rig::new();
    rig.dongle()
        .firmware
        .refuse_cmds
        .insert(crate::proto::cmd::SET_PM, -23);
    assert!(rig
        .ask(&WlanChannelRequest::PowerSave { on: false })
        .is_err());
    assert!(!rig.radio.failed(), "a refusal is the firmware's answer");
    rig.dongle().firmware.silent = true;
    assert_eq!(
        rig.ask(&WlanChannelRequest::PowerSave { on: false }),
        Err(Errno::TimedOut)
    );
    assert!(
        rig.radio.failed(),
        "its loop ends, so the driver is loaded again"
    );
    assert_eq!(
        decoded(&rig.events()[0]),
        WlanEvent::DeviceFault {
            code: fault::TIMED_OUT
        }
    );
}

#[test]
fn a_handshake_frame_from_anyone_but_the_ap_is_dropped() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    let mut eapol = ADDRESS.to_vec();
    eapol.extend_from_slice(&[0x02, 0, 0, 0, 0, 0x66]);
    eapol.extend_from_slice(&[0x88, 0x8e, 2, 3, 0, 0]);
    rig.dongle().queue(2, &data(&eapol));
    assert!(rig.interrupt().is_empty());
}

#[test]
fn the_radio_switch_leaves_the_network_first() {
    let mut rig = Rig::new();
    rig.associated();
    rig.events();
    assert_eq!(rig.ask(&WlanChannelRequest::Radio { on: false }), Ok(()));
    let firmware = &rig.dongle().firmware;
    assert_eq!(firmware.runs_of(cmd::DISASSOC).len(), 1);
    assert_eq!(
        firmware.runs_of(cmd::SET_RADIO).pop(),
        Some(0x0001_0001u32.to_le_bytes().to_vec())
    );
}

#[test]
fn the_group_filter_is_the_firmware_s_list() {
    let mut rig = Rig::new();
    assert_eq!(
        rig.radio.device_facts().unwrap().multicast_filter,
        McastFilter::Slots(MCAST_SLOTS)
    );
    let groups: Vec<MacAddress> = (0..MCAST_SLOTS)
        .map(|n| MacAddress::new([0x01, 0, 0x5e, 0, 0, u8::try_from(n).unwrap()]))
        .collect();
    assert_eq!(rig.radio.set_multicast_groups(&groups), Ok(()));
    let list = rig.dongle().firmware.last_set("mcast_list").unwrap();
    assert_eq!(list[..4], u32::from(MCAST_SLOTS).to_le_bytes());
    assert_eq!(list[4..10], [0x01, 0, 0x5e, 0, 0, 0]);
    assert_eq!(list.len(), 4 + 6 * groups.len());

    let mut over = groups;
    over.push(MacAddress::new([0x01, 0, 0x5e, 0, 1, 0]));
    assert_eq!(
        rig.radio.set_multicast_groups(&over),
        Err(DriverError::LengthOutOfRange)
    );
    assert_eq!(rig.dongle().firmware.sets_of("mcast_list").len(), 1);
}
