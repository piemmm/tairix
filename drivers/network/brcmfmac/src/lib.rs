//! The Broadcom/Cypress CYW43455 and CYW43456 full-MAC radios over `sdio-v1`:
//! the Raspberry Pi 4 family's on-board Wi-Fi (`plans/WIRELESS.md` W19).
//!
//! The radio is a processor of its own running vendor firmware, which does
//! the 802.11 MAC; the driver loads that firmware and speaks its protocol.
//! [`card`] is the SDIO card the host serves, [`backplane`] the chip's
//! address space through function 1, [`chip`] its identity and cores,
//! [`firmware`] and [`nvram`] what the processor runs and reads, and
//! [`sdpcm`] the framed bus to it.
//!
//! The host owns station management: the driver performs the radio's
//! primitives and moves frames, serving `netchan-v1` to the network stack and
//! `wlanchan-v1` to the wireless service.
//!
//! Reference: the ISC-licensed Linux brcmfmac driver, for the chip's
//! register layout and the firmware's protocol.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod backplane;
pub mod bringup;
pub mod card;
pub mod chip;
pub mod device;
pub mod firmware;
pub mod hold;
pub mod nvram;
pub mod proto;
pub mod radio;
pub mod sdpcm;
pub mod station;

#[cfg(test)]
mod mock;

use tairix_abi::{CapabilityId, DriverBindKey, DriverError, DriverHandle, DriverHost, HwMatchKey};

/// The SDIO vendor code the radios' CIS carries.
const SDIO_VENDOR_BROADCOM: u16 = 0x02d0;

/// The SDIO device codes a card carrying a 4345 states. The Pi 4's radio
/// states the first, which the CYW43430 states too, so only the chip's own
/// identity says which part it is.
const SDIO_DEVICE_43430: u16 = 0xa9a6;
const SDIO_DEVICE_43455: u16 = 0xa9bf;
const SDIO_DEVICE_4345: u16 = 0x4345;

/// The bind priority [`BIND_KEYS`] carries: an exact identity match.
const BIND_PRIORITY: u16 = 10;

/// The driver's canonical bind table: the radio's card, by the identity its
/// host read from the card's CIS.
pub const BIND_KEYS: &[DriverBindKey] = &[
    DriverBindKey::new(
        BIND_PRIORITY,
        HwMatchKey::sdio(SDIO_VENDOR_BROADCOM, SDIO_DEVICE_43430),
    ),
    DriverBindKey::new(
        BIND_PRIORITY,
        HwMatchKey::sdio(SDIO_VENDOR_BROADCOM, SDIO_DEVICE_43455),
    ),
    DriverBindKey::new(
        BIND_PRIORITY,
        HwMatchKey::sdio(SDIO_VENDOR_BROADCOM, SDIO_DEVICE_4345),
    ),
];

/// The capabilities the driver runs with, which its signed manifest requests:
/// the card's channel and the firmware endpoint, both restricted to their
/// grants' holders; the regions it shares with the card's host and the
/// network stack; its two channels' endpoints and nodes; and its log.
pub const REQUIRED_CAPABILITIES: &[CapabilityId] = &[
    CapabilityId::IPC_ENDPOINT,
    CapabilityId::SHM,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::HW_EMIT,
    CapabilityId::LOG_EMIT,
];

/// Handle marker [`register`] returns; the host re-issues its own. `"BRCM"`.
const REGISTER_HANDLE_MARKER: u64 = 0x4252_434D_0000_0001;

/// Driver entry point.
///
/// # Errors
///
/// [`DriverError::PermissionDenied`] if the host did not grant
/// [`CapabilityId::DRV_LOAD`].
///
/// # Capabilities
///
/// Requires [`CapabilityId::DRV_LOAD`]. Serving the radio additionally needs
/// the grants its matched node requested.
pub fn register(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
    if !host.has_capability(CapabilityId::DRV_LOAD) {
        return Err(DriverError::PermissionDenied);
    }
    DriverHandle::from_raw(REGISTER_HANDLE_MARKER)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the Pi 4's radio states 02d0:a9a6, which the bind table left
    /// out, so its card came up and nothing drove it.
    #[test]
    fn the_radio_is_bound_by_every_identity_its_cards_state() {
        for device in [0xa9a6, 0xa9bf, 0x4345] {
            let card = HwMatchKey::sdio(0x02d0, device);
            assert!(
                BIND_KEYS.iter().any(|bind| bind.key.matches(&card)),
                "02d0:{device:04x}"
            );
        }
        let other = HwMatchKey::sdio(0x02d0, 0x4330);
        assert!(!BIND_KEYS.iter().any(|bind| bind.key.matches(&other)));
    }
}
