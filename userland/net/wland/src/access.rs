//! Who may ask the wireless service what.
//!
//! An administrator (`CAP_NET_ADMIN`) may do anything from anywhere. Whoever
//! is at the machine — inside the login session holding its display, or on
//! its text console while the screen is the console's — reads, and changes
//! what the radios do while the machine's policy leaves that to them. The
//! System Information broker reads on its callers' behalf. Everyone else
//! learns nothing: the networks around a machine and their access points'
//! addresses locate it.

use tairix_abi::seat::{DisplayLease, ReleaseSurface};
use tairix_abi::wlan::WlanAccess;
use tairix_abi::{CapabilityId, Origin, ORIGIN_CONSOLE_NONE};
use tairix_sysconfig::WirelessControl;

/// What `caller` may do while the seat's display lease is `lease` and the
/// machine's policy is `control`.
#[must_use]
pub fn access_of(caller: &Origin, lease: DisplayLease, control: WirelessControl) -> WlanAccess {
    let held = caller.capabilities();
    if held.holds_cap(CapabilityId::NET_ADMIN) {
        return WlanAccess::Control;
    }
    if at_the_machine(caller, lease) {
        return match control {
            WirelessControl::Seat => WlanAccess::Control,
            WirelessControl::Admin => WlanAccess::Read,
        };
    }
    if held.holds_cap(CapabilityId::SYSINFO_INTROSPECT) {
        return WlanAccess::Read;
    }
    WlanAccess::None
}

/// Whether `caller` is at the machine: inside the login session that holds
/// its display, or in a login on its text console while the screen is the
/// console's.
#[must_use]
pub fn at_the_machine(caller: &Origin, lease: DisplayLease) -> bool {
    let Some(session) = caller.login_session() else {
        return false;
    };
    if lease.live_generation().is_some() {
        return lease.session() == Some(session);
    }
    lease.released_to() == Some(ReleaseSurface::Text) && caller.console() != ORIGIN_CONSOLE_NONE
}

#[cfg(test)]
#[path = "access_tests.rs"]
mod tests;
