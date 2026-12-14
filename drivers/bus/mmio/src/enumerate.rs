//! DTB-driven enumeration of virtio-MMIO transport slots.
//!
//! The walker visits every operational `virtio,mmio` node, takes its
//! register window where the CPU reaches it ([`slot_windows`]), then probes
//! the four-register identifier window through [`MmioRead`]:
//!
//! ```text
//!  offset 0x000 : MagicValue   (must equal `"virt"` LE = 0x74726976)
//!  offset 0x004 : Version      (must equal 1 or 2)
//!  offset 0x008 : DeviceID     (0 means "slot empty")
//!  offset 0x00C : VendorID
//! ```
//!
//! Slots whose `MagicValue` mismatches or whose `DeviceID` is 0 are
//! skipped silently — this is exactly how QEMU's `virt` machine
//! presents unattached transports (`hw/virtio/virtio-mmio.c`).

use tairix_abi::driver::bus::BusDevice;
use tairix_abi::{DriverError, MmioMapError, MmioMapper, RegisterWindow};
use tairix_fdt::{placed_nodes, Fdt};
use tairix_virtio::transport_mmio::{regs, slot_window};

use crate::transport::MmioRead;

/// The register window `(base, length)` of every operational `virtio,mmio`
/// slot in `dtb`, in document order ([`slot_window`]). A slot it refuses, and
/// a malformed tree, are [`DriverError::DeviceFault`]: a hostile blob never
/// under-enumerates.
pub(crate) fn slot_windows<'a>(
    dtb: &Fdt<'a>,
) -> impl Iterator<Item = Result<(u64, u64), DriverError>> + 'a {
    let mut walk = placed_nodes(dtb);
    core::iter::from_fn(move || loop {
        if walk.next()?.is_err() {
            return Some(Err(DriverError::DeviceFault));
        }
        if let Some(window) = slot_window(&walk) {
            return Some(window);
        }
    })
}

/// Vendor field used in [`BusDevice::vendor`] for virtio-MMIO
/// transports. Virtio over MMIO does not carry a PCI-style vendor
/// ID, so the driver reports the canonical Red Hat / virtio vendor
/// ID (`0x1AF4`) read from the `VendorID` register; if the device
/// fails to populate that register the walker substitutes the
/// well-known fallback below — matching what `virtio-mmio.c` in
/// QEMU writes when no upper driver has attached.
pub const VIRTIO_MMIO_DEFAULT_VENDOR: u32 = 0x554D_4551; // "QEMU"

/// The MMIO bus driver instance.
///
/// Bound to a parsed [`Fdt`] (`'dtb`) and a [`MmioRead`] reader; the
/// type is `pub(crate)` and reached from outside
/// only via `dyn Bus`.
pub struct Mmio<'dtb, T: MmioRead> {
    dtb: Fdt<'dtb>,
    reader: T,
}

impl<'dtb, T: MmioRead> Mmio<'dtb, T> {
    /// Construct an [`Mmio`] over a pre-parsed device-tree blob and
    /// volatile reader.
    pub const fn new(dtb: Fdt<'dtb>, reader: T) -> Self {
        Self { dtb, reader }
    }

    /// Enumerate every populated virtio-MMIO slot into `out`: a slot whose
    /// node, or an ancestor, is not operational holds no device a consumer
    /// may use.
    ///
    /// # Errors
    ///
    /// * [`DriverError::BufferTooSmall`] if `out` cannot hold every
    ///   discovered slot.
    /// * [`DriverError::DeviceFault`] if a slot's window cannot be read
    ///   ([`slot_windows`]); the walker fails closed so a hostile blob cannot
    ///   cause silent under-enumeration.
    pub fn enumerate_into(&self, out: &mut [BusDevice]) -> Result<usize, DriverError> {
        let mut count = 0usize;
        let mut overflow = false;
        for window in slot_windows(&self.dtb) {
            let (base, _) = window?;
            let read = |offset: usize| self.reader.read32(base + offset as u64);

            if read(regs::MAGIC) != regs::MAGIC_VALUE {
                continue;
            }
            let device_id = read(regs::DEVICE_ID);
            if device_id == 0 {
                continue;
            }
            let version = read(regs::VERSION);
            let vendor_raw = read(regs::VENDOR_ID);
            let vendor = if vendor_raw == 0 {
                VIRTIO_MMIO_DEFAULT_VENDOR
            } else {
                vendor_raw
            };

            // The `class` slot carries the virtio transport version
            // (1 or 2); that information is needed by virtio-blk /
            // virtio-net to choose the legacy vs. modern protocol.
            // Truncating to 16 bits is lossless — version is 1 or 2.
            let class = (version & 0xFFFF) as u16;
            let entry = BusDevice {
                vendor,
                device: device_id,
                class,
                reserved0: 0,
                address: base,
            };
            if count < out.len() {
                out[count] = entry;
            } else {
                overflow = true;
            }
            count += 1;
        }
        if overflow {
            Err(DriverError::BufferTooSmall)
        } else {
            Ok(count)
        }
    }

    /// Resolve the virtio-MMIO transport slot at physical `base` and
    /// ask the kernel `mapper` to map its register window, returning
    /// the resulting [`RegisterWindow`] for the virtio `MmioTransport`.
    /// The driver never synthesises a pointer: the kernel allocates and
    /// validates the mapping.
    ///
    /// # Errors
    ///
    /// * As [`Self::slot_window_len`].
    /// * [`DriverError::LengthOutOfRange`] — the slot length does not
    ///   fit in `usize` on this target.
    /// * [`DriverError::PermissionDenied`] — the caller does not hold
    ///   [`CapabilityId::MMIO_MAP`](tairix_abi::CapabilityId::MMIO_MAP)
    ///   (propagated from the mapper).
    ///
    /// # Capabilities
    ///
    /// The `mapper` enforces
    /// [`CapabilityId::MMIO_MAP`](tairix_abi::CapabilityId::MMIO_MAP).
    pub fn map_slot_window(
        &self,
        base: u64,
        mapper: &dyn MmioMapper,
    ) -> Result<RegisterWindow, DriverError> {
        let length = self.slot_window_len(base)?;
        let len = usize::try_from(length).map_err(|_| DriverError::LengthOutOfRange)?;
        mapper
            .map_window(base, len)
            .map_err(MmioMapError::as_driver_error)
    }

    /// Return the length, in bytes, of the register window of the
    /// `virtio,mmio` transport slot whose registers the CPU reaches at
    /// `base` ([`slot_windows`]).
    ///
    /// The unmapped half of [`Self::map_slot_window`]: the bootstrap-floor
    /// discovery walk records it as a discovered virtio device node's MMIO
    /// resource, so a driver autoloaded against that node is granted a window
    /// of exactly the slot's size. It reads no device state and maps nothing,
    /// so it needs no [`MmioMapper`].
    ///
    /// # Errors
    ///
    /// * [`DriverError::NotFound`] — no `virtio,mmio` slot's registers are
    ///   at `base`.
    /// * [`DriverError::DeviceFault`] — a slot's window met on the way cannot
    ///   be read (fails closed, like [`Self::enumerate_into`]).
    pub fn slot_window_len(&self, base: u64) -> Result<u64, DriverError> {
        for window in slot_windows(&self.dtb) {
            let (slot_base, length) = window?;
            if slot_base == base {
                return Ok(length);
            }
        }
        Err(DriverError::NotFound)
    }
}
