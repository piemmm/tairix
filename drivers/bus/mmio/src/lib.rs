//! TAIRiX memory-mapped-IO bus driver.
//!
//! Enumerates virtio-MMIO transport slots on `virt`-style platforms
//! (QEMU's `aarch64 -M virt` and `riscv64 -M virt` machines). The
//! flat device-tree blob — handed to the driver host by the kernel
//! boot capability — is the single source of truth for slot
//! addresses; the parser used to walk it is the shared
//! [`tairix_fdt`] reader every architecture port and QEMU vertical
//! discovers the `virt` tree through, so there is exactly one
//! device-tree parser in the workspace.
//!
//! Per the issue spec for Stage 4 the driver only enumerates; it
//! never enables a slot. Reading the small per-slot register window
//! (`MagicValue` / `Version` / `DeviceID` / `VendorID`) goes through
//! a `transport::MmioRead` trait so the unit tests substitute a
//! deterministic in-memory fake while the production wiring uses
//! the volatile reader defined in `transport::VolatileMmioRead`.
//!
//! # Capabilities
//!
//! [`register`] requires the host already grant
//! [`tairix_abi::CapabilityId::DRV_LOAD`]; enumeration through
//! [`tairix_abi::driver::bus::Bus::enumerate`] inherits the gate
//! through the driver handle issued at load time.
//!
//! # Safety
//!
//! The volatile reader is the only `unsafe` site in the crate; it
//! sits behind the `transport::MmioRead` trait so callers above
//! receive a safe API. Every `unsafe` block carries a `// SAFETY:`
//! justification and is exercised by the
//! `transport::tests::volatile_reader_round_trips_against_fake`
//! unit test on hosts that publish a synthetic backing buffer.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

use tairix_abi::driver::bus::{Bus, BusDevice};
use tairix_abi::driver::virtio_mmio::VirtioMmioBus;
use tairix_abi::{CapabilityId, DriverError, DriverHandle, DriverHost, MmioMapper, RegisterWindow};
use tairix_fdt::Fdt;
use tairix_virtio::transport_mmio::SlotWindows;

pub(crate) mod enumerate;
pub(crate) mod transport;

#[cfg(test)]
mod tests;

use enumerate::Mmio;
use transport::{MmioRead, VolatileMmioRead};

/// Per-driver `DriverHandle` marker returned by [`register`].
///
/// Mirrors the convention introduced by `lib/pci`:
/// the host re-issues a host-local handle when binding the driver
/// into its load table; this constant is the on-the-wire signal
/// that every load-time gate cleared.
const REGISTER_HANDLE_MARKER: u64 = 0x4D4D_4900_0000_0001;

/// Driver entry point.
///
/// # Errors
///
/// * [`DriverError::PermissionDenied`] if the host did not grant
///   [`CapabilityId::DRV_LOAD`].
///
/// # Capabilities
///
/// Requires [`CapabilityId::DRV_LOAD`].
pub fn register(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
    if !host.has_capability(CapabilityId::DRV_LOAD) {
        return Err(DriverError::PermissionDenied);
    }
    DriverHandle::from_raw(REGISTER_HANDLE_MARKER)
}

impl<T: MmioRead> Bus for Mmio<'_, T> {
    fn enumerate(&self, out: &mut [BusDevice]) -> Result<usize, DriverError> {
        self.enumerate_into(out)
    }
}

// The frozen `abi-v1` virtio-MMIO transport-provisioning seam. The ring-0 device-tree walk (whose only sanctioned
// driver surface is `register`) reaches the concrete `Mmio` through
// `&dyn VirtioMmioBus`, so the bus driver never leaks its concrete type
// across the crate boundary. The inherent
// `Mmio::map_slot_window` wins method resolution, so the forward is not
// recursive.
impl<T: MmioRead> VirtioMmioBus for Mmio<'_, T> {
    fn map_slot_window(
        &self,
        base: u64,
        mapper: &dyn MmioMapper,
    ) -> Result<RegisterWindow, DriverError> {
        Mmio::map_slot_window(self, base, mapper)
    }

    fn slot_window(&self, base: u64) -> Result<u64, DriverError> {
        Mmio::slot_window_len(self, base)
    }
}

/// Construct the `virt`-board virtio-MMIO bus over a flattened
/// device-tree blob: one that enumerates its `virtio,mmio` transport slots
/// ([`SlotWindows::of`]) and resolves each one's register window, reached
/// only through the [`VirtioMmioBus`] / [`Bus`] seams.
///
/// The enumeration's identifier reads go through one volatile reader over
/// the aperture spanning every slot ([`SlotWindows::span`]); each
/// driver-facing register window is mapped separately, through the
/// capability-gated [`MmioMapper`].
///
/// # Errors
///
/// * [`DriverError::DeviceFault`] — the blob is not a valid device tree
///   or a slot's window cannot be read ([`SlotWindows::of`]).
/// * [`DriverError::OutOfMemory`] — the slots' windows cannot be held.
/// * [`DriverError::NotFound`] — the tree advertises no `virtio,mmio`
///   transport slot.
///
/// `map` gives where the caller reaches the aperture `[base, base + len)`
/// — itself, where the platform runs untranslated — or `None` where it
/// cannot, which fails as [`DriverError::DeviceFault`].
///
/// # Safety
///
/// The address `map` gives must reach the MMIO aperture the device tree
/// describes as device memory, readable for the lifetime of the returned
/// bus, and nothing else may alias it. The single volatile reader the
/// constructor mints is confined to that aperture and performs only
/// bounds-checked volatile loads.
pub unsafe fn virtio_mmio_bus_from_dtb(
    dtb: &[u8],
    map: impl FnOnce(u64, u64) -> Option<*const u32>,
) -> Result<impl VirtioMmioBus + '_, DriverError> {
    let parsed = Fdt::new(dtb).map_err(|_| DriverError::DeviceFault)?;
    let slots = SlotWindows::of(&parsed)?;
    let (base, len) = slots.span().ok_or(DriverError::NotFound)?;
    let at = map(base, len).ok_or(DriverError::DeviceFault)?;
    // SAFETY: the function-level contract makes `at` the aperture the device
    // tree describes, mapped as device memory and owned by the bus, so it
    // is a valid `*const u32` for bounds-checked volatile reads for the
    // bus's lifetime.
    let reader = unsafe { VolatileMmioRead::new(at, base, len) };
    Ok(Mmio::new(parsed, slots, reader))
}
