//! The radio as the network stack and the wireless service see it: frames
//! over `netchan-v1`, control over `wlanchan-v1`.
//!
//! `Link` is what the bus feeds: the firmware's events become the
//! service's, a handshake frame is diverted to the service whatever the
//! port, and data reaches the stack only through the port a join opened.
//! [`Brcmf`] drives the firmware for both channels.

use alloc::vec::Vec;

use tairix_abi::driver::net::{
    AttachedTo, Attachment, DeviceFacts, LinkMedium, LinkState, MacAddress, McastFilter, Net,
    NetOffloads, ETHERNET_FRAME_LEN, ETHERNET_HEADER_LEN, ETHERNET_MTU, MAC_ADDRESS_LEN,
    MAX_MCAST_GROUPS,
};
use tairix_abi::driver::net_ring::{FrameOffload, FrameRings, RxDelivery, ServiceReport};
use tairix_abi::driver::timing::Delay;
use tairix_abi::driver::wlan_channel::{
    BssRecord, ChannelFlags, DeviceFeatures, DeviceInfo, JoinAuth, JoinParams, JoinStage,
    KeyParams, RegChannels, ScanRequest, ScanStatus, SignalReport, WlanEvent, BSS_TABLE_MAX,
    ETHERTYPE_EAPOL, MAX_ASSOC_IES, MAX_DEVICE_CHANNELS, MAX_EAPOL, MAX_SAE_BODY, MAX_SCAN_SSIDS,
};
use tairix_abi::wlan::{Akm, AkmSet, BandSet, Channel, Cipher, CipherSet, Ssid};
use tairix_abi::{BootFacts, DriverError, Errno};
use tairix_util::secret::wipe;
use tairix_wlan::ie;
use tairix_wlanchan::backlog::{holding, Backlog};
use tairix_wlanchan::{Radio, Reports};

use crate::card::Card;
use crate::device::{optional, Device, DeviceError, Sink};
use crate::hold::Held;
use crate::proto::{bcme, cmd, event, pm, status, Event, FLAG_LINK};
use crate::station::{
    self, assoc_request_len, auth_frame, auth_frame_body, auth_request, auth_status, channel_flags,
    channels, chanspec, decode_chanspec, escan, escan_result, escan_sync, reg_channel, rssi_event,
    scb_val, security, sta_rates, wsec_key, CountryValue, Heard, IoType, CHANSPECS_LEN,
    WSEC_KEY_LEN,
};

/// The largest frame on the link, its Ethernet header included.
pub(crate) const MAX_FRAME: u32 = ETHERNET_FRAME_LEN;

/// The codes a [`WlanEvent::DeviceFault`] names the radio's failure by.
pub mod fault {
    /// The bus to the radio failed.
    pub const BUS: u16 = 1;
    /// The firmware stopped answering.
    pub const TIMED_OUT: u16 = 3;
    /// The firmware answered what could not be read.
    pub const MALFORMED: u16 = 4;
}

/// Notes held for the wireless service between reports: a bound against a
/// firmware that floods, not a capacity.
const NOTES_MAX: usize = 64;

/// The group addresses the firmware's `mcast_list` holds.
const MCAST_SLOTS: u16 = 32;

const _: () = assert!(MCAST_SLOTS as usize <= MAX_MCAST_GROUPS);

/// The 802.1D priority of a handshake frame: network control, ahead of the
/// stack's traffic.
const PRIORITY_EAPOL: u8 = 7;

/// The radio switch's word: the software disable bit, masked in the high
/// half and set or clear in the low.
const RADIO_OFF: u32 = 0x0001_0001;
const RADIO_ON: u32 = 0x0001_0000;

/// What the firmware reports of itself at bring-up.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Facts {
    /// The hardware address.
    pub permanent: MacAddress,
    /// How its chanspecs are laid out.
    pub io: IoType,
    /// It relays SAE to the host.
    pub sae_host: bool,
    /// It protects management frames.
    pub mfp: bool,
    /// It takes the v2 scan layout.
    pub scan_v2: bool,
    /// The country its regulatory rules are for.
    pub country: [u8; 2],
    /// The country setting it booted with, which the world setting restores.
    pub boot_country: CountryValue,
    /// Its regulatory channel list.
    pub channels: RegChannels,
}

/// Where a join stands.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Stage {
    /// The host runs SAE through the firmware.
    Authenticating,
    /// The firmware joins.
    Associating,
    /// Associated, what its request carried not yet read.
    Associated,
    /// Associated and reported.
    Reported,
}

/// A join the radio is in.
#[derive(Copy, Clone, Debug)]
struct Joining {
    id: u32,
    bssid: [u8; 6],
    ssid: Ssid,
    channel: Channel,
    stage: Stage,
    /// Where it failed and with what 802.11 status, once the firmware said.
    failure: Option<(JoinStage, u16)>,
}

/// An event owed the wireless service.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Note {
    ScanDone {
        id: u32,
        status: ScanStatus,
    },
    AuthStart {
        join: u32,
        bssid: [u8; 6],
    },
    AuthRx {
        join: u32,
        body: Vec<u8>,
    },
    Associated {
        join: u32,
        bssid: [u8; 6],
        request: Vec<u8>,
    },
    JoinFailed {
        join: u32,
        stage: JoinStage,
        status: u16,
    },
    EapolRx {
        join: u32,
        frame: Vec<u8>,
    },
    Disassociated {
        join: u32,
        reason: u16,
        by_peer: bool,
    },
    Signal {
        dbm: i8,
    },
    DeviceFault {
        code: u16,
    },
}

/// The scan under way: the service's id, and the tag its results carry.
#[derive(Copy, Clone)]
struct Scanning {
    id: u32,
    sync: u16,
}

/// What the bus feeds: the radio's state as the firmware reports it.
struct Link {
    io: IoType,
    join: Option<Joining>,
    port_open: bool,
    scan: Option<Scanning>,
    heard: Vec<Heard>,
    notes: Backlog<Note>,
    held: Held,
    /// Data frames dropped for want of room since the radio started: a NIC's
    /// missed frames, which every service report carries.
    missed: u64,
}

impl Link {
    /// The link the stack is told of: up only while the controlled port is
    /// open, since nothing but key exchange crosses a shut one.
    const fn state(&self) -> LinkState {
        if self.port_open {
            LinkState::Up
        } else {
            LinkState::Down
        }
    }

    fn note(&mut self, note: Note) {
        self.notes.push(holding(&event_of(&note)), note);
    }

    /// The join's end: the service hears how, and the port closes.
    fn end_join(&mut self, note: Note) {
        self.join = None;
        self.close_port();
        self.note(note);
    }

    /// Close the port: what it queued for the host came from a network the
    /// radio has left, and goes undelivered.
    fn close_port(&mut self) {
        self.port_open = false;
        self.held.clear();
    }

    /// `frame` if it is the stack's: a handshake frame goes to the service
    /// instead, and nothing passes a closed port or exceeds the link's MTU.
    fn for_stack<'f>(&mut self, frame: &'f [u8]) -> Option<&'f [u8]> {
        let head = frame.first_chunk::<{ ETHERNET_HEADER_LEN as usize }>()?;
        if u16::from_be_bytes([head[12], head[13]]) == ETHERTYPE_EAPOL {
            let mut source = [0u8; 6];
            source.copy_from_slice(&head[6..12]);
            let body = &frame[ETHERNET_HEADER_LEN as usize..];
            if let Some(join) = self.join_of(source) {
                if body.len() <= MAX_EAPOL {
                    self.note(Note::EapolRx {
                        join: join.id,
                        frame: body.to_vec(),
                    });
                }
            }
            return None;
        }
        (self.port_open && frame.len() <= MAX_FRAME as usize).then_some(frame)
    }

    /// Hold `frame` for the stack, or count it missed.
    fn hold(&mut self, frame: &[u8]) {
        if !self.held.push(frame) {
            self.missed = self.missed.saturating_add(1);
        }
    }

    fn heard(&mut self, heard: Heard) {
        if let Some(held) = self.heard.iter_mut().find(|h| h.bssid == heard.bssid) {
            *held = heard;
        } else if self.heard.len() < BSS_TABLE_MAX {
            self.heard.push(heard);
        }
    }

    /// The join a frame from `addr` about the AP concerns.
    fn join_of(&self, addr: [u8; 6]) -> Option<Joining> {
        self.join.filter(|join| join.bssid == addr)
    }

    fn scan_result(&mut self, event: &Event<'_>) {
        if event.status == status::PARTIAL {
            if let Some(heard) = escan_result(self.io, event.data) {
                self.heard(heard);
            }
            return;
        }
        // The end of a scan another superseded is not this one's.
        let Some(scan) = self
            .scan
            .filter(|scan| escan_sync(event.data).is_none_or(|sync| sync == scan.sync))
        else {
            return;
        };
        self.scan = None;
        let status = if event.status == status::SUCCESS {
            ScanStatus::Complete
        } else {
            ScanStatus::Aborted
        };
        self.note(Note::ScanDone {
            id: scan.id,
            status,
        });
    }

    /// A join's outcome: the network joined, or why not. A success naming
    /// another network than the one asked for is no success.
    fn joined(&mut self, event: &Event<'_>) {
        let Some(mut join) = self
            .join
            .filter(|j| matches!(j.stage, Stage::Authenticating | Stage::Associating))
        else {
            return;
        };
        if event.status == status::SUCCESS && event.addr == join.bssid {
            join.stage = Stage::Associated;
            self.join = Some(join);
            return;
        }
        let (stage, code) = join.failure.unwrap_or(match event.status {
            status::TIMEOUT | status::NO_NETWORKS => (JoinStage::Timeout, 0),
            _ => (JoinStage::Assoc, 0),
        });
        self.end_join(Note::JoinFailed {
            join: join.id,
            stage,
            status: code,
        });
    }

    /// An authentication's or association's failure, kept for the join's
    /// outcome with the 802.11 status the firmware reported.
    fn step_failed(&mut self, event: &Event<'_>, stage: JoinStage) {
        if event.status == status::SUCCESS {
            return;
        }
        if let Some(join) = self.join.as_mut() {
            let stage = if event.status == status::TIMEOUT {
                JoinStage::Timeout
            } else {
                stage
            };
            join.failure = Some((stage, u16::try_from(event.reason).unwrap_or(0)));
        }
    }

    /// The link went: the AP said so, or the firmware decided.
    fn departed(&mut self, event: &Event<'_>, by_peer: bool) {
        let Some(join) = self.join else {
            return;
        };
        // A link's end may name no AP, but one naming another is of the
        // network this join left.
        let unnamed = event.code == event::LINK && event.addr == [0; 6];
        if !unnamed && event.addr != join.bssid {
            return;
        }
        let reason = if event.code == event::LINK {
            0
        } else {
            u16::try_from(event.reason).unwrap_or(0)
        };
        let note = match join.stage {
            Stage::Authenticating | Stage::Associating => Note::JoinFailed {
                join: join.id,
                stage: JoinStage::Assoc,
                status: 0,
            },
            Stage::Associated | Stage::Reported => Note::Disassociated {
                join: join.id,
                reason,
                by_peer,
            },
        };
        self.end_join(note);
    }
}

impl Sink for Link {
    fn event(&mut self, event: &Event<'_>) {
        match event.code {
            event::ESCAN_RESULT => self.scan_result(event),
            event::SET_SSID => self.joined(event),
            event::AUTH => self.step_failed(event, JoinStage::Auth),
            event::ASSOC | event::REASSOC => self.step_failed(event, JoinStage::Assoc),
            event::DEAUTH_IND | event::DISASSOC_IND => self.departed(event, true),
            event::DEAUTH => self.departed(event, false),
            event::LINK if event.flags & FLAG_LINK == 0 => self.departed(event, false),
            event::RSSI => {
                if let Some(word) = event.data.first_chunk::<4>() {
                    let rssi = i32::from_be_bytes(*word).clamp(i32::from(i8::MIN), 0);
                    if let Ok(dbm) = i8::try_from(rssi) {
                        self.note(Note::Signal { dbm });
                    }
                }
            }
            event::EXT_AUTH_REQ => {
                let join = self.join.filter(|j| j.stage == Stage::Authenticating);
                let peer =
                    auth_request(event.data).filter(|peer| join.is_some_and(|j| j.bssid == *peer));
                if let (Some(join), Some(bssid)) = (join, peer) {
                    self.note(Note::AuthStart {
                        join: join.id,
                        bssid,
                    });
                }
            }
            event::EXT_AUTH_FRAME_RX => {
                let join = self
                    .join_of(event.addr)
                    .filter(|j| j.stage == Stage::Authenticating);
                let body = auth_frame_body(event.data).filter(|body| body.len() <= MAX_SAE_BODY);
                if let (Some(join), Some(body)) = (join, body) {
                    self.note(Note::AuthRx {
                        join: join.id,
                        body: body.to_vec(),
                    });
                }
            }
            _ => {}
        }
    }

    fn data(&mut self, frame: &[u8]) {
        if let Some(frame) = self.for_stack(frame) {
            self.hold(frame);
        }
    }
}

/// The bus read during a service: data goes straight into the stack's ring
/// while nothing waits ahead of it.
struct Serving<'s, 'r> {
    link: &'s mut Link,
    rings: &'s mut FrameRings<'r>,
    report: &'s mut ServiceReport,
    corrupt: Option<Errno>,
    /// The attachment the frames are heard on.
    attachment: u32,
}

impl Sink for Serving<'_, '_> {
    fn event(&mut self, event: &Event<'_>) {
        self.link.event(event);
    }

    fn data(&mut self, frame: &[u8]) {
        let Some(frame) = self.link.for_stack(frame) else {
            return;
        };
        if self.link.held.is_empty() && !self.report.rx_ring_full && self.corrupt.is_none() {
            match self
                .rings
                .deliver(self.attachment, 0, FrameOffload::None, frame)
            {
                Ok(RxDelivery::Accepted) => return self.report.record_delivered(),
                Ok(RxDelivery::Filtered) => return self.report.record_undelivered(),
                Ok(RxDelivery::RingFull) => self.report.rx_ring_full = true,
                Err(errno) => self.corrupt = Some(errno),
            }
        }
        self.link.hold(frame);
    }
}

/// The CYW43455/CYW43456 radio.
pub struct Brcmf<C, D> {
    device: Device<C, D>,
    link: Link,
    facts: Facts,
    address: MacAddress,
    attachment: Attachment,
    /// The management frames the host sent, numbered.
    packets: u32,
    /// The tag the last scan's results carry.
    scan_sync: u16,
    /// The firmware failed; every call is refused.
    failed: bool,
    /// A service drained the bus since the card last signalled.
    serviced: bool,
}

impl<C: Card, D: Delay> Brcmf<C, D> {
    /// The radio on `device`, the firmware having reported `facts`, holding
    /// as many frames for the stack as `machine` affords.
    pub fn new(device: Device<C, D>, facts: Facts, machine: Option<&BootFacts>) -> Self {
        let io = facts.io;
        let address = facts.permanent;
        Self {
            device,
            link: Link {
                io,
                join: None,
                port_open: false,
                scan: None,
                heard: Vec::new(),
                notes: Backlog::new(NOTES_MAX),
                held: Held::for_machine(machine),
                missed: 0,
            },
            facts,
            address,
            attachment: Attachment::default(),
            packets: 0,
            scan_sync: 0,
            failed: false,
            serviced: false,
        }
    }

    /// What the firmware reported of itself.
    #[must_use]
    pub const fn facts(&self) -> &Facts {
        &self.facts
    }

    #[cfg(test)]
    pub(crate) fn device_mut(&mut self) -> &mut Device<C, D> {
        &mut self.device
    }

    fn live(&self) -> Result<(), Errno> {
        if self.failed {
            Err(Errno::DeviceFault)
        } else {
            Ok(())
        }
    }

    /// The radio failed with `error`, unless it is a refusal the firmware
    /// answered or an input never sent: the service hears it once, and the
    /// radio refuses everything after. A bus that failed, a firmware that
    /// stopped answering, or an answer that could not be read leaves nothing
    /// a restart would not.
    fn fault(&mut self, error: DeviceError) {
        let code = match error {
            DeviceError::Bus(_) => fault::BUS,
            DeviceError::TimedOut => fault::TIMED_OUT,
            DeviceError::Malformed => fault::MALFORMED,
            DeviceError::Firmware(_) | DeviceError::TooLong => return,
        };
        if self.failed {
            return;
        }
        self.failed = true;
        self.link.join = None;
        self.link.close_port();
        self.link.note(Note::DeviceFault { code });
    }

    /// Run `op` against the firmware, failing the radio as its error says.
    fn firmware<T>(
        &mut self,
        op: impl FnOnce(&mut Device<C, D>, &mut Link) -> Result<T, DeviceError>,
    ) -> Result<T, Errno> {
        self.live()?;
        let ran = op(&mut self.device, &mut self.link);
        if let Err(error) = ran {
            self.fault(error);
        }
        ran.map_err(DeviceError::errno)
    }

    fn set_int(&mut self, name: &'static str, value: u32) -> Result<(), Errno> {
        self.firmware(|device, link| device.set_int(link, name, value))
    }

    fn set_var(&mut self, name: &'static str, value: &[u8]) -> Result<(), Errno> {
        self.firmware(|device, link| device.set_var(link, name, value, false))
    }

    fn command_int(&mut self, command: u32, value: u32) -> Result<(), Errno> {
        self.firmware(|device, link| device.command_int(link, command, value))
    }

    /// Frames go from `address`: the firmware's address changes, taking the
    /// interface down for it where the firmware insists.
    fn set_address(&mut self, address: MacAddress) -> Result<(), Errno> {
        if address == self.address {
            return Ok(());
        }
        let octets = *address.as_octets();
        let set = self.firmware(|device, link| {
            match device.set_var(link, "cur_etheraddr", &octets, false) {
                Err(DeviceError::Firmware(bcme::NOT_DOWN)) => {
                    device.command_int(link, cmd::DOWN, 0)?;
                    let set = device.set_var(link, "cur_etheraddr", &octets, false);
                    device.command_int(link, cmd::UP, 0)?;
                    set
                }
                other => other,
            }
        });
        set?;
        self.address = address;
        Ok(())
    }

    /// Leave the network the radio is in, telling the service nothing: the
    /// host asked.
    fn leave(&mut self, reason: u16) -> Result<(), Errno> {
        let Some(join) = self.link.join.take() else {
            return Ok(());
        };
        self.link.close_port();
        let value = scb_val(u32::from(reason), join.bssid);
        match self
            .firmware(|device, link| device.command(link, cmd::DISASSOC, true, &value, 0, false))
        {
            Err(Errno::NotConnected) | Ok(_) => Ok(()),
            Err(errno) => Err(errno),
        }
    }

    /// The join `join` names, while the radio is in it.
    fn current(&self, join: u32) -> Result<Joining, Errno> {
        self.link
            .join
            .filter(|current| current.id == join)
            .ok_or(Errno::Stale)
    }

    /// Read what a fresh association left: the elements its request carried,
    /// which the service is told of with the association.
    fn settle(&mut self) {
        let Some(join) = self.link.join.filter(|j| j.stage == Stage::Associated) else {
            return;
        };
        let request = self
            .firmware(|device, link| {
                let info = device.get_var(link, "assoc_info", &[], 512)?;
                let len = assoc_request_len(&info).unwrap_or(0).min(MAX_ASSOC_IES);
                if len == 0 {
                    return Ok(Vec::new());
                }
                let mut request = device.get_var(link, "assoc_req_ies", &[], MAX_ASSOC_IES)?;
                request.truncate(len);
                Ok(request)
            })
            .unwrap_or_default();
        if let Some(current) = self.link.join.as_mut().filter(|j| j.id == join.id) {
            current.stage = Stage::Reported;
            self.link.note(Note::Associated {
                join: join.id,
                bssid: join.bssid,
                request,
            });
        }
    }
}

impl<C: Card, D: Delay> Net for Brcmf<C, D> {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        Ok(DeviceFacts {
            medium: LinkMedium::Wireless,
            mac: self.address,
            permanent: self.facts.permanent,
            attachment: self.attachment,
            mtu: ETHERNET_MTU,
            link: self.link.state(),
            offloads: NetOffloads::empty(),
            rx_queues: 1,
            max_tx_frame: MAX_FRAME,
            multicast_filter: McastFilter::Slots(MCAST_SLOTS),
        })
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        // Only a control request opens a port onto a new attachment, so the
        // generation holds for the whole call.
        let attachment = self.attachment.generation;
        let mut report = ServiceReport::default();
        while let Some(frame) = self.link.held.front() {
            match rings
                .deliver(attachment, 0, FrameOffload::None, frame)
                .map_err(DriverError::from_errno)?
            {
                RxDelivery::Accepted => report.record_delivered(),
                RxDelivery::Filtered => report.record_undelivered(),
                RxDelivery::RingFull => {
                    report.rx_ring_full = true;
                    break;
                }
            }
            self.link.held.pop();
        }
        if !self.failed {
            let mut serving = Serving {
                link: &mut self.link,
                rings: &mut *rings,
                report: &mut report,
                corrupt: None,
                attachment,
            };
            let drained = self.device.drain(&mut serving);
            let corrupt = serving.corrupt;
            match drained {
                Ok(()) => self.serviced = true,
                Err(error) => self.fault(error),
            }
            if let Some(errno) = corrupt {
                return Err(DriverError::from_errno(errno));
            }
        }
        report.link = self.link.state();
        report.attachment = attachment;
        report.missed = self.link.missed;
        if self.failed || !self.link.port_open {
            rings.tx.discard_queued().map_err(DriverError::from_errno)?;
            return Ok(report);
        }
        let mut corrupt = None;
        let sent = self.device.send_data(0, MAX_FRAME as usize, |out| {
            match rings.tx.pop(attachment, out) {
                Ok(popped) => popped,
                Err(errno) => {
                    corrupt = Some(errno);
                    None
                }
            }
        });
        match sent {
            Ok(count) => report.transmitted = u32::try_from(count).unwrap_or(u32::MAX),
            Err(errno) => {
                self.fault(DeviceError::Bus(errno.into()));
                report.link = LinkState::Down;
            }
        }
        match corrupt {
            Some(errno) => Err(DriverError::from_errno(errno)),
            None => Ok(report),
        }
    }

    fn set_multicast_groups(&mut self, groups: &[MacAddress]) -> Result<(), DriverError> {
        let count = u16::try_from(groups.len())
            .ok()
            .filter(|&count| count <= MCAST_SLOTS)
            .ok_or(DriverError::LengthOutOfRange)?;
        let mut value = Vec::with_capacity(4 + MAC_ADDRESS_LEN * groups.len());
        value.extend_from_slice(&u32::from(count).to_le_bytes());
        for group in groups {
            value.extend_from_slice(group.as_octets());
        }
        self.set_var("mcast_list", &value)
            .map_err(DriverError::from_errno)
    }

    fn ack_interrupt(&mut self) {
        self.serviced = false;
        if self.failed {
            return;
        }
        if let Err(error) = self.device.take_interrupt() {
            self.fault(error);
        }
    }
}

impl<C: Card, D: Delay> Radio for Brcmf<C, D> {
    fn info(&self) -> DeviceInfo {
        let mut bands = BandSet::default();
        for channel in self.facts.channels.as_slice() {
            bands = bands.with(channel.channel.band());
        }
        let mut ciphers = CipherSet::default().with(Cipher::Ccmp128);
        let mut akms = AkmSet::default().with(Akm::Psk).with(Akm::PskSha256);
        let mut features = DeviceFeatures::SCAN_ADDRESS
            .with(DeviceFeatures::SET_ADDRESS)
            .with(DeviceFeatures::POWER_SAVE)
            .with(DeviceFeatures::SIGNAL_THRESHOLDS);
        if self.facts.mfp {
            ciphers = ciphers.with(Cipher::BipCmac128);
            features = features.with(DeviceFeatures::MFP);
        }
        if self.facts.sae_host {
            akms = akms.with(Akm::Sae);
            features = features.with(DeviceFeatures::SAE_HOST);
        }
        DeviceInfo {
            permanent: self.facts.permanent,
            bands,
            ciphers,
            akms,
            features,
            max_scan_ssids: u8::try_from(MAX_SCAN_SSIDS).unwrap_or(u8::MAX),
            country: self.facts.country,
            channels: self.facts.channels,
        }
    }

    fn scan(&mut self, scan: &ScanRequest, reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.live()?;
        if let Some(address) = scan.address.filter(|_| self.link.join.is_none()) {
            self.set_address(address)?;
        }
        let specs: Vec<u16> = scan
            .channels()
            .iter()
            .map(|&channel| chanspec(self.facts.io, channel))
            .collect();
        self.scan_sync = self.scan_sync.wrapping_add(1);
        let sync = self.scan_sync;
        let params = escan(self.facts.scan_v2, scan.active, scan.ssids(), &specs, sync)?;
        // Recorded first: the firmware may report the scan before the
        // command that started it is answered.
        let previous = self.link.scan.replace(Scanning { id: scan.id, sync });
        if let Err(errno) = self.set_var("escan", &params) {
            self.link.scan = previous;
            return Err(errno);
        }
        if let Some(previous) = previous {
            reports.post(&WlanEvent::ScanDone {
                id: previous.id,
                status: ScanStatus::Aborted,
            });
        }
        Ok(())
    }

    fn join(&mut self, join: &JoinParams<'_>, _reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.live()?;
        self.leave(0)?;
        if matches!(join.auth, JoinAuth::SaeHost) && !self.facts.sae_host {
            return Err(Errno::NotSupported);
        }
        let settings = security(join.akm, join.pairwise, join.group, join.mfp, &join.auth)?;
        self.set_address(join.address.unwrap_or(self.facts.permanent))?;
        self.set_int("wpa_auth", settings.wpa_auth)?;
        self.set_int("auth", settings.auth)?;
        self.set_int("wsec", settings.wsec)?;
        if self.facts.mfp {
            self.set_int("mfp", settings.mfp)?;
        } else if settings.mfp != 0 {
            return Err(Errno::NotSupported);
        }
        self.firmware(|device, link| optional(device.set_int(link, "sup_wpa", 0)))?;
        // Last: the element describes these settings, so they are in force
        // before the firmware is given it.
        if let Some(rsne) = ie::first(join.ies, ie::id::RSN) {
            self.set_var("wpaie", rsne.raw)?;
        } else {
            self.firmware(|device, link| optional(device.set_var(link, "wpaie", &[], false)))?;
        }
        let value = station::join(
            &join.ssid,
            *join.bssid.as_octets(),
            chanspec(self.facts.io, join.channel),
        );
        let stage = if matches!(join.auth, JoinAuth::SaeHost) {
            Stage::Authenticating
        } else {
            Stage::Associating
        };
        // Recorded first: the firmware may report the join before the
        // command that started it is answered.
        self.link.join = Some(Joining {
            id: join.join,
            bssid: *join.bssid.as_octets(),
            ssid: join.ssid,
            channel: join.channel,
            stage,
            failure: None,
        });
        if let Err(errno) = self.set_var("join", &value) {
            self.link.join = None;
            return Err(errno);
        }
        Ok(())
    }

    fn auth_tx(&mut self, join: u32, body: &[u8], _reports: &mut Reports<'_>) -> Result<(), Errno> {
        let current = self.current(join)?;
        if current.stage != Stage::Authenticating {
            return Err(Errno::Stale);
        }
        self.packets = self.packets.wrapping_add(1);
        let frame = auth_frame(current.bssid, current.channel.number(), self.packets, body)?;
        self.set_var("mgmt_frame", &frame)
    }

    fn auth_done(
        &mut self,
        join: u32,
        status: u16,
        pmkid: &[u8; 16],
        _reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        let current = self.current(join)?;
        if current.stage != Stage::Authenticating {
            return Err(Errno::Stale);
        }
        let value = auth_status(current.bssid, &current.ssid, status, pmkid);
        self.set_var("auth_status", &value)?;
        if status == 0 {
            if let Some(held) = self.link.join.as_mut() {
                held.stage = Stage::Associating;
            }
        }
        Ok(())
    }

    fn eapol_tx(
        &mut self,
        join: u32,
        frame: &[u8],
        _reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        let current = self.current(join)?;
        if frame.len() > MAX_EAPOL {
            return Err(Errno::LengthOutOfRange);
        }
        let mut ethernet = Vec::with_capacity(ETHERNET_HEADER_LEN as usize + frame.len());
        ethernet.extend_from_slice(&current.bssid);
        ethernet.extend_from_slice(self.address.as_octets());
        ethernet.extend_from_slice(&ETHERTYPE_EAPOL.to_be_bytes());
        ethernet.extend_from_slice(frame);
        let sent =
            self.firmware(|device, link| device.send_data_waiting(link, PRIORITY_EAPOL, &ethernet));
        wipe(&mut ethernet);
        sent
    }

    fn set_key(&mut self, join: u32, key: &KeyParams<'_>) -> Result<(), Errno> {
        let current = self.current(join)?;
        let mut value = [0u8; WSEC_KEY_LEN];
        let set = wsec_key(key, current.bssid, &mut value).and_then(|()| {
            self.firmware(|device, link| device.set_var(link, "wsec_key", &value, true))
        });
        wipe(&mut value);
        set
    }

    fn open_port(&mut self, join: u32, attachment: AttachedTo) -> Result<(), Errno> {
        let current = self.current(join)?;
        if current.stage != Stage::Reported {
            return Err(Errno::NotConnected);
        }
        self.firmware(|device, link| {
            optional(device.command(link, cmd::SET_SCB_AUTHORIZE, true, &current.bssid, 0, false))
        })?;
        // The link may have ended while the firmware was asked.
        self.current(join)?;
        // What was held was heard on the attachment this one replaces.
        self.link.held.clear();
        self.link.port_open = true;
        self.attachment = Attachment {
            generation: self.attachment.generation.wrapping_add(1),
            to: attachment,
        };
        Ok(())
    }

    fn disconnect(&mut self, reason: u16) -> Result<(), Errno> {
        self.live()?;
        self.leave(reason)
    }

    fn set_radio(&mut self, on: bool) -> Result<(), Errno> {
        self.live()?;
        if !on {
            self.leave(0)?;
            if let Some(scan) = self.link.scan.take() {
                self.link.note(Note::ScanDone {
                    id: scan.id,
                    status: ScanStatus::Aborted,
                });
            }
        }
        self.command_int(cmd::SET_RADIO, if on { RADIO_ON } else { RADIO_OFF })
    }

    fn set_country(&mut self, alpha2: [u8; 2]) -> Result<(), Errno> {
        self.live()?;
        let value = if alpha2 == station::WORLD {
            self.facts.boot_country
        } else {
            station::country(alpha2)
        };
        self.set_var("country", &value)?;
        let io = self.facts.io;
        let channels = self.firmware(|device, link| regulatory(device, link, io))?;
        self.facts.channels = channels;
        self.facts.country = alpha2;
        Ok(())
    }

    fn set_power_save(&mut self, on: bool) -> Result<(), Errno> {
        self.command_int(cmd::SET_PM, if on { pm::FAST } else { pm::OFF })
    }

    fn signal(&mut self) -> Result<SignalReport, Errno> {
        let join = self
            .link
            .join
            .filter(|j| j.stage == Stage::Reported)
            .ok_or(Errno::NotConnected)?;
        self.firmware(|device, link| {
            let rssi =
                device.command(link, cmd::GET_RSSI, false, &scb_val(0, [0; 6]), 12, false)?;
            let signal = rssi
                .first_chunk::<4>()
                .map(|word| i32::from_le_bytes(*word))
                .ok_or(DeviceError::Malformed)?;
            let noise = device
                .command(link, cmd::GET_PHY_NOISE, false, &[0; 4], 4, false)
                .ok()
                .and_then(|value| {
                    value
                        .first_chunk::<4>()
                        .map(|word| i32::from_le_bytes(*word))
                })
                .unwrap_or(0);
            let rates = device
                .get_var(link, "sta_info", &join.bssid, 296)
                .ok()
                .and_then(|info| sta_rates(&info));
            let width = device
                .get_var(link, "chanspec", &[], 4)
                .ok()
                .and_then(|value| {
                    value
                        .first_chunk::<2>()
                        .map(|spec| u16::from_le_bytes(*spec))
                })
                .and_then(|spec| decode_chanspec(link.io, spec))
                .map(|spec| spec.width);
            let clamp =
                |value: i32| i8::try_from(value.clamp(i32::from(i8::MIN), 0)).unwrap_or(i8::MIN);
            let (tx_rate_kbps, rx_rate_kbps) = rates.unwrap_or((0, 0));
            Ok(SignalReport {
                signal_dbm: clamp(signal),
                noise_dbm: clamp(noise),
                tx_rate_kbps,
                rx_rate_kbps,
                width,
            })
        })
    }

    fn set_thresholds(&mut self, low_dbm: i8, high_dbm: i8) -> Result<(), Errno> {
        self.set_var("rssi_event", &rssi_event(low_dbm, high_dbm))
    }

    fn detach(&mut self) {
        // Letting go fails only where the firmware has, which the service
        // has then been told of already.
        let _ = self.leave(0);
        self.link.close_port();
        self.link.scan = None;
        self.link.notes.clear();
        self.link.heard.clear();
    }

    fn serve(&mut self) {
        // With no stack taking frames, the events behind them still must be
        // heard.
        if !self.failed && !self.serviced {
            if let Err(error) = self.device.drain(&mut self.link) {
                self.fault(error);
            }
        }
        self.settle();
    }

    fn report(&mut self, reports: &mut Reports<'_>) {
        for heard in self.link.heard.drain(..) {
            // A record past the channel's bounds is not worth the service's
            // knowing; the table refuses it whole.
            let _ = reports.heard(&BssRecord {
                bssid: MacAddress::new(heard.bssid),
                channel: heard.channel,
                signal_dbm: heard.signal_dbm,
                beacon_interval: heard.beacon_interval,
                capability: heard.capability,
                age_ms: 0,
                ies: &heard.ies,
            });
        }
        reports.lost(self.link.notes.take_lost());
        while let Some(note) = self.link.notes.pop_front() {
            reports.post(&event_of(&note));
        }
    }

    fn busy(&self) -> bool {
        !self.failed && self.device.busy()
    }

    fn failed(&self) -> bool {
        self.failed
    }
}

/// The radio's regulatory channel list, for the country it is set to.
///
/// # Errors
///
/// The firmware's refusal.
pub(crate) fn regulatory<C: Card, D: Delay>(
    device: &mut Device<C, D>,
    sink: &mut dyn Sink,
    io: IoType,
) -> Result<RegChannels, DeviceError> {
    let specs = device.get_var(sink, "chanspecs", &[], CHANSPECS_LEN)?;
    let mut list = Vec::new();
    for (spec, channel) in channels(io, &specs).into_iter().take(MAX_DEVICE_CHANNELS) {
        let info = match device.get_var(sink, "per_chan_info", &u32::from(spec).to_le_bytes(), 4) {
            // What the firmware will not say of a channel, the host takes for
            // one it may only listen on.
            Err(DeviceError::Firmware(_)) => ChannelFlags::PASSIVE,
            answer => channel_flags(&answer?),
        };
        list.push(reg_channel(channel, info));
    }
    RegChannels::new(&list).map_err(|_| DeviceError::Malformed)
}

/// The event `note` tells the service.
fn event_of(note: &Note) -> WlanEvent<'_> {
    match note {
        Note::ScanDone { id, status } => WlanEvent::ScanDone {
            id: *id,
            status: *status,
        },
        Note::AuthStart { join, bssid } => WlanEvent::AuthStart {
            join: *join,
            bssid: MacAddress::new(*bssid),
        },
        Note::AuthRx { join, body } => WlanEvent::AuthRx { join: *join, body },
        Note::Associated {
            join,
            bssid,
            request,
        } => WlanEvent::Associated {
            join: *join,
            bssid: MacAddress::new(*bssid),
            request,
        },
        Note::JoinFailed {
            join,
            stage,
            status,
        } => WlanEvent::JoinFailed {
            join: *join,
            stage: *stage,
            status: *status,
        },
        Note::EapolRx { join, frame } => WlanEvent::EapolRx { join: *join, frame },
        Note::Disassociated {
            join,
            reason,
            by_peer,
        } => WlanEvent::Disassociated {
            join: *join,
            reason: *reason,
            by_peer: *by_peer,
        },
        Note::Signal { dbm } => WlanEvent::Signal { signal_dbm: *dbm },
        Note::DeviceFault { code } => WlanEvent::DeviceFault { code: *code },
    }
}

#[cfg(test)]
#[path = "radio_tests.rs"]
mod tests;
