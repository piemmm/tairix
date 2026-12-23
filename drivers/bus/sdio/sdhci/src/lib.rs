//! The SDIO host on an SDHCI controller: the Pi 4's legacy SD host
//! (`brcm,bcm2835-sdhci`), the Wi-Fi radio's bus (`plans/WIRELESS.md` W17).
//!
//! It brings the card on its bus up over `lib/sdhci`'s engine and publishes
//! the card's node — the card's CIS identity as an SDIO match key, an
//! `sdio-v1` channel and the region the channel's transfers move through — so
//! the card's own driver binds it, then serves that driver.
//!
//! [`card`] is the card's own protocol, [`sdio`] the card over the controller,
//! and [`server`] the channel. The `Run` binary maps the window, binds the
//! line, asks the clock the node links for its rate, brings the card up,
//! publishes it and serves.
//!
//! The line is the EMMC2 floor's, which the kernel drives: the port states the
//! write that silences this controller, and the engine writes its signal
//! enables back when told the kernel did (`docs/src/security/irq.md`).

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod card;
pub mod sdio;
pub mod server;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod tests;

use tairix_abi::driver::sdio::CardFacts;
use tairix_abi::hwtree::{HwResource, HW_NODE_ROOT};
use tairix_abi::{
    compatible_key, CapabilityId, DriverBindKey, DriverError, DriverHandle, DriverHost,
    HwDeviceClass, HwMatchKey, HwNode,
};
use tairix_partids::bcm2711::SDIO_HOST_COMPATIBLE;
use tairix_sdhci::caps::{Quirks, StatedCaps};

/// The capabilities the driver runs with, which its signed manifest requests:
/// the register window, the line, the endpoint of the clock its node links,
/// the channel it binds restricted to its grant's holder, the card's node,
/// the region the channel moves data through, and the log its decisions go to.
pub const REQUIRED_CAPABILITIES: &[CapabilityId] = &[
    CapabilityId::MMIO_MAP,
    CapabilityId::IRQ_BIND,
    CapabilityId::IPC_ENDPOINT,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::HW_EMIT,
    CapabilityId::SHM,
    CapabilityId::LOG_EMIT,
];

/// What the `brcm,bcm2835-sdhci` host's registers do not say: it has no
/// capability registers, so its driver states what it can do — a 1024-byte
/// buffer and High Speed, and no SDHCI DMA engine, its data moving through
/// the data port — it runs High Speed with the High Speed enable clear,
/// mis-sampling with it set, and it loses a register write that follows the
/// last too closely.
pub const HOST_QUIRKS: Quirks = Quirks {
    capabilities: Some(StatedCaps {
        max_block_len: 1024,
        high_speed: true,
        adma2: false,
    }),
    clear_high_speed_enable: true,
    spaced_writes: true,
};

/// The bind priority [`BIND_KEYS`] carries: an exact `compatible` match.
const BIND_PRIORITY: u16 = 10;

/// The driver's canonical bind table: the single source both the installed
/// bundle's signed manifest and the autoload match are built from.
pub const BIND_KEYS: &[DriverBindKey] = &[DriverBindKey::new(
    BIND_PRIORITY,
    compatible_key!(SDIO_HOST_COMPATIBLE),
)];

/// Handle marker [`register`] returns; the host re-issues its own. `"SDIO"`.
const REGISTER_HANDLE_MARKER: u64 = 0x5344_494F_0000_0001;

/// Driver entry point.
///
/// # Errors
///
/// [`DriverError::PermissionDenied`] if the host did not grant
/// [`CapabilityId::DRV_LOAD`].
///
/// # Capabilities
///
/// Requires [`CapabilityId::DRV_LOAD`]. Serving the card additionally needs
/// the grants its matched node requested.
pub fn register(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
    if !host.has_capability(CapabilityId::DRV_LOAD) {
        return Err(DriverError::PermissionDenied);
    }
    DriverHandle::from_raw(REGISTER_HANDLE_MARKER)
}

/// The card's node: its identity as an SDIO match key, the channel's
/// `endpoint` and the shared `region` its transfers move through, which the
/// driver loaded for the node inherits a grant of each of. The kernel parents
/// it under this driver's node.
///
/// # Errors
///
/// [`DriverError::NoSpace`] if the node cannot carry them.
pub fn card_node(facts: &CardFacts, endpoint: u64, region: u64) -> Result<HwNode, DriverError> {
    let mut node = HwNode::new(0, HW_NODE_ROOT, HwDeviceClass::Other);
    node.push_match_key(HwMatchKey::sdio(facts.vendor, facts.device))
        .map_err(|_| DriverError::NoSpace)?;
    node.push_resource(HwResource::endpoint(endpoint))
        .map_err(|_| DriverError::NoSpace)?;
    node.push_resource(HwResource::shared(region))
        .map_err(|_| DriverError::NoSpace)?;
    Ok(node)
}
