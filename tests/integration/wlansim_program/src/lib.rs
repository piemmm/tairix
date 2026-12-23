//! The Wi-Fi vertical's fixture radio (`plans/WIRELESS.md` W11): the networks
//! it simulates, which the harness's script names and types the passphrases
//! of, and [`WlanSim`], a full-MAC radio over a wired device whose wire is the
//! access points' LAN.
//!
//! The radio is `tairix_test_wlanap`'s [`SimRadio`], the one model the station
//! engine's tests run against, so the guest joins through the same
//! authenticator and SAE responder. Frames reach the wire only through the
//! controlled port a join opens: before it, what the stack queues is dropped
//! and what the wire carries is drained unseen. Every opening is an
//! attachment of the radio's own, whose frames are carried across onto the
//! wire's.

#![no_std]
#![deny(missing_docs)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::net::{
    AttachedTo, Attachment, DeviceFacts, LinkMedium, LinkState, MacAddress, Net,
};
use tairix_abi::driver::net_ring::{
    aligned_region, FrameOffload, FrameRing, FrameRings, RingGeometry, RxDelivery, ServiceReport,
    REGION_ALIGN_PADDING,
};
use tairix_abi::driver::wlan_channel::{
    DeviceFeatures, DeviceInfo, JoinParams, KeyParams, ScanRequest, SignalReport,
};
use tairix_abi::driver::BufferClass;
use tairix_abi::wlan::{Band, Channel};
use tairix_abi::{BootFacts, DriverError, Errno};
use tairix_test_wlanap::beacon::ApSecurity;
use tairix_test_wlanap::radio::{radio_info, SimAp, SimRadio};
use tairix_wlanchan::{Radio, Reports};

/// The WPA2-Personal network's name.
pub const WPA2_SSID: &str = "home";
/// Its passphrase.
pub const WPA2_PASSPHRASE: &str = "correct horse battery";
/// Its access point's address.
pub const WPA2_BSSID: [u8; 6] = [0x02, 0x57, 0x32, 0, 0, 1];

/// The WPA3-Personal network's name.
pub const WPA3_SSID: &str = "office";
/// Its passphrase.
pub const WPA3_PASSPHRASE: &str = "staple gun ink";
/// Its access point's address.
pub const WPA3_BSSID: [u8; 6] = [0x02, 0x57, 0x33, 0, 0, 1];

/// What seeds the access points' nonces.
const AP_SEED: u64 = 0x5749_4649_5349_4d00;

/// What the radio can do: SAE on the host, protected management frames, a
/// join's every element in its association request, a per-network address
/// and a random one for scanning.
const FEATURES: DeviceFeatures = DeviceFeatures::SAE_HOST
    .with(DeviceFeatures::MFP)
    .with(DeviceFeatures::JOIN_ELEMENTS)
    .with(DeviceFeatures::SCAN_ADDRESS)
    .with(DeviceFeatures::SET_ADDRESS)
    .with(DeviceFeatures::SIGNAL_THRESHOLDS);

/// The access points the radio hears: the WPA2 network on 2.4 GHz and the WPA3
/// one, with hash-to-element, on 5 GHz.
///
/// # Errors
///
/// [`Errno::OutOfRange`] were a channel not one of its band's.
pub fn access_points() -> Result<Vec<SimAp>, Errno> {
    Ok(vec![
        SimAp::new(
            WPA2_BSSID,
            WPA2_SSID.as_bytes(),
            Channel::new(Band::Ghz2_4, 6)?,
            ApSecurity::Wpa2,
            WPA2_PASSPHRASE.as_bytes(),
        ),
        SimAp::new(
            WPA3_BSSID,
            WPA3_SSID.as_bytes(),
            Channel::new(Band::Ghz5, 36)?,
            ApSecurity::Wpa3 { h2e: true },
            WPA3_PASSPHRASE.as_bytes(),
        ),
    ])
}

/// A full-MAC radio over the wired device `N`: its control is the simulated
/// radio's, its frames the device's while the controlled port stands open.
pub struct WlanSim<N> {
    nic: N,
    radio: SimRadio,
    attachment: Attachment,
    /// The wired device's attachment as its last report stated it: what the
    /// frames carried onto it are stamped for.
    wire: u32,
    geometry: RingGeometry,
    /// The rings the device is serviced through: what crosses the open port
    /// is carried between the radio's attachment and the wire's, and nothing
    /// crosses a shut one. Cleared at every opening, with what the wire held
    /// back, so nothing heard for one attachment is carried onto the next.
    bridge: Vec<u8>,
    /// The frame in passage.
    frame: Vec<u8>,
    /// Frames the stack's receive pre-filter shed, since the radio was made.
    filtered: u64,
}

impl<N: Net> WlanSim<N> {
    /// The radio among [`access_points`], over `nic`, whose own address is
    /// the radio's.
    ///
    /// # Errors
    ///
    /// The device's refusal to state its facts, or rings it cannot be sized
    /// for.
    pub fn new(nic: N, machine: Option<&BootFacts>) -> Result<Self, DriverError> {
        let facts = nic.device_facts()?;
        let info = DeviceInfo {
            permanent: facts.permanent,
            ..radio_info(FEATURES)
        };
        let aps = access_points().map_err(DriverError::from_errno)?;
        let geometry =
            RingGeometry::for_device(&facts, machine).map_err(DriverError::from_errno)?;
        let longest = geometry.tx_slot_capacity().max(geometry.rx_slot_capacity());
        Ok(Self {
            nic,
            radio: SimRadio::new(info, aps, AP_SEED),
            attachment: Attachment::default(),
            wire: facts.attachment.generation,
            geometry,
            bridge: vec![0; geometry.region_len() + REGION_ALIGN_PADDING],
            frame: vec![0; longest as usize],
            filtered: 0,
        })
    }

    fn port_open(&self) -> bool {
        self.radio.port().is_some()
    }

    /// Empty the bridge, and drop with it the frame the wire held back for
    /// want of room: heard before this opening, it belongs to no attachment of
    /// the radio's.
    fn shed_wire_backlog(&mut self) -> Result<(), Errno> {
        self.bridge.fill(0);
        let region = aligned_region(&mut self.bridge, self.geometry.region_len())
            .ok_or(Errno::BufferTooSmall)?;
        let mut bridge = FrameRings::bind(region, self.geometry, BufferClass::Sensitive)?;
        self.wire = self
            .nic
            .service(&mut bridge)
            .map_err(DriverError::as_errno)?
            .attachment;
        self.bridge.fill(0);
        Ok(())
    }
}

impl<N: Net> Net for WlanSim<N> {
    fn device_facts(&self) -> Result<DeviceFacts, DriverError> {
        let facts = self.nic.device_facts()?;
        let port = self.radio.port();
        Ok(DeviceFacts {
            medium: LinkMedium::Wireless,
            mac: port.map_or(facts.permanent, |port| port.address),
            link: if port.is_some() {
                facts.link
            } else {
                LinkState::Down
            },
            attachment: self.attachment,
            ..facts
        })
    }

    fn service(&mut self, rings: &mut FrameRings<'_>) -> Result<ServiceReport, DriverError> {
        let open = self.port_open();
        let attachment = self.attachment.generation;
        let wire = self.wire;
        let region = aligned_region(&mut self.bridge, self.geometry.region_len())
            .ok_or(DriverError::BufferTooSmall)?;
        let mut bridge = FrameRings::bind(region, self.geometry, rings.class)
            .map_err(DriverError::from_errno)?;
        let mut report = ServiceReport {
            attachment,
            ..ServiceReport::default()
        };
        let mut offload = FrameOffload::None;
        if open {
            while !bridge.tx.is_full().map_err(DriverError::from_errno)? {
                let Some(len) = rings
                    .tx
                    .pop_with(attachment, &mut offload, &mut self.frame)
                    .map_err(DriverError::from_errno)?
                else {
                    break;
                };
                bridge
                    .tx
                    .push_with(wire, offload, &self.frame[..len])
                    .map_err(DriverError::from_errno)?;
                report.transmitted += 1;
            }
        } else {
            rings.tx.discard_queued().map_err(DriverError::from_errno)?;
            bridge
                .tx
                .discard_queued()
                .map_err(DriverError::from_errno)?;
        }
        let device = self.nic.service(&mut bridge)?;
        self.wire = device.attachment;
        for queue in 0..bridge.rx_queues() {
            if !open {
                bridge
                    .rx_ring(queue)
                    .and_then(FrameRing::discard_queued)
                    .map_err(DriverError::from_errno)?;
                continue;
            }
            loop {
                if rings
                    .rx_ring(queue)
                    .and_then(|ring| ring.is_full())
                    .map_err(DriverError::from_errno)?
                {
                    report.rx_ring_full = true;
                    break;
                }
                let Some(len) = bridge
                    .rx_ring(queue)
                    .and_then(|ring| {
                        ring.pop_with(device.attachment, &mut offload, &mut self.frame)
                    })
                    .map_err(DriverError::from_errno)?
                else {
                    break;
                };
                match rings
                    .deliver(attachment, queue, offload, &self.frame[..len])
                    .map_err(DriverError::from_errno)?
                {
                    RxDelivery::Accepted => report.record_delivered(),
                    RxDelivery::Filtered => {
                        self.filtered += 1;
                        report.record_undelivered();
                    }
                    RxDelivery::RingFull => report.rx_ring_full = true,
                }
            }
        }
        report.rx_ring_full |= device.rx_ring_full;
        report.filtered = self.filtered;
        report.missed = device.missed;
        report.link = if open { device.link } else { LinkState::Down };
        Ok(report)
    }

    fn set_multicast_groups(&mut self, groups: &[MacAddress]) -> Result<(), DriverError> {
        self.nic.set_multicast_groups(groups)
    }

    fn ack_interrupt(&mut self) {
        self.nic.ack_interrupt();
    }

    fn set_completion_interrupts(&mut self, enabled: bool) -> Result<(), DriverError> {
        self.nic.set_completion_interrupts(enabled)
    }
}

impl<N: Net> Radio for WlanSim<N> {
    fn info(&self) -> DeviceInfo {
        self.radio.info()
    }

    fn scan(&mut self, scan: &ScanRequest, reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.radio.scan(scan, reports)
    }

    fn join(&mut self, join: &JoinParams<'_>, reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.radio.join(join, reports)
    }

    fn auth_tx(&mut self, join: u32, body: &[u8], reports: &mut Reports<'_>) -> Result<(), Errno> {
        self.radio.auth_tx(join, body, reports)
    }

    fn auth_done(
        &mut self,
        join: u32,
        status: u16,
        pmkid: &[u8; 16],
        reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        self.radio.auth_done(join, status, pmkid, reports)
    }

    fn eapol_tx(
        &mut self,
        join: u32,
        frame: &[u8],
        reports: &mut Reports<'_>,
    ) -> Result<(), Errno> {
        self.radio.eapol_tx(join, frame, reports)
    }

    fn set_key(&mut self, join: u32, key: &KeyParams<'_>) -> Result<(), Errno> {
        self.radio.set_key(join, key)
    }

    fn open_port(&mut self, join: u32, attachment: AttachedTo) -> Result<(), Errno> {
        self.radio.open_port(join, attachment)?;
        self.shed_wire_backlog()?;
        self.attachment = Attachment {
            generation: self.attachment.generation.wrapping_add(1),
            to: attachment,
        };
        Ok(())
    }

    fn disconnect(&mut self, reason: u16) -> Result<(), Errno> {
        self.radio.disconnect(reason)
    }

    fn set_radio(&mut self, on: bool) -> Result<(), Errno> {
        self.radio.set_radio(on)
    }

    fn set_country(&mut self, alpha2: [u8; 2]) -> Result<(), Errno> {
        self.radio.set_country(alpha2)
    }

    fn set_power_save(&mut self, on: bool) -> Result<(), Errno> {
        self.radio.set_power_save(on)
    }

    fn signal(&mut self) -> Result<SignalReport, Errno> {
        self.radio.signal()
    }

    fn set_thresholds(&mut self, low_dbm: i8, high_dbm: i8) -> Result<(), Errno> {
        self.radio.set_thresholds(low_dbm, high_dbm)
    }

    fn detach(&mut self) {
        self.radio.detach();
    }

    fn serve(&mut self) {
        self.radio.serve();
    }

    fn report(&mut self, reports: &mut Reports<'_>) {
        self.radio.report(reports);
    }
}

#[cfg(test)]
mod tests;
