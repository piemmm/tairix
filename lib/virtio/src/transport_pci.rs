//! Modern (virtio-1.x) PCI [`Transport`] over kernel-mapped register
//! windows.
//!
//! A modern virtio PCI device exposes its register blocks through a
//! set of PCI capabilities (virtio 1.1 §4.1.4): a *common
//! configuration* structure, a *notification* area, an *ISR status*
//! byte, and a *device-specific configuration* area. The bus driver
//! resolves each capability to a `(BAR, offset, length)` triple,
//! asks the kernel MMIO-map facility for a
//! [`RegisterWindow`] over it, and hands
//! the four windows to [`PciTransport::new`]; a driver holding the
//! kernel's grants maps them with [`PciTransport::map`].
//!
//! This type therefore performs **no** pointer arithmetic and holds
//! **no** ambient authority: it can only touch registers the kernel
//! chose to map for the owning driver task. Every
//! register access goes through the bounds-checked accessors on
//! [`RegisterWindow`].
//!
//! # No panics on the production path
//!
//! The constructor validates that the common-configuration window is
//! at least [`common::CFG_LEN`] bytes long. Because every common-cfg
//! offset this module reads or writes is a compile-time constant
//! below that bound, the infallible [`Transport`] methods can treat
//! their accesses as in-bounds and fall back to a safe default on the
//! (then impossible) error rather than panicking.
//! The notify offset is device-supplied, so it is bounds-checked on
//! the fallible [`Transport::queue_set`] path before
//! [`Transport::notify`] ever uses it.

use alloc::vec::Vec;

use tairix_abi::driver::virtio_pci::VirtioPciWindows;
use tairix_abi::{DriverError, MmioMapError, MmioMapper, RegisterWindow};

use crate::transport::{await_reset, le_halves, u64_from_le_halves, write_u64_halves};
use crate::{PciTransportWindows, Status, Transport, VirtioError};

pub use tairix_abi::driver::virtio_pci::{common, VIRTIO_MSI_NO_VECTOR};

/// Modern virtio-1.x PCI transport.
#[derive(Debug)]
pub struct PciTransport {
    windows: PciTransportWindows,
    num_queues: u16,
    selected_queue: u16,
    /// Per-queue notify byte offset into the notification window,
    /// recorded by [`Transport::queue_set`] and consumed by
    /// [`Transport::notify`]. `None` until the queue is programmed.
    notify_offsets: Vec<Option<u32>>,
    /// The MSI-X table entry every queue signals through, programmed into
    /// its `queue_msix_vector` by [`Transport::queue_set`]; [`None`] where
    /// the function signals on its INTx line.
    msix_entry: Option<u16>,
}

impl PciTransport {
    /// Build a transport from a device's four kernel-mapped register
    /// windows, its queues signalling through the MSI-X table entry
    /// `msix_entry` the kernel routed or, where that is [`None`], the
    /// function's INTx line.
    ///
    /// Reads `num_queues` from the common-configuration window so the
    /// per-queue bookkeeping is sized to the device.
    ///
    /// # Errors
    ///
    /// * [`VirtioError::DeviceFault`] if the common-configuration
    ///   window is shorter than [`common::CFG_LEN`] (a malformed
    ///   capability), so every subsequent constant-offset access on
    ///   the infallible [`Transport`] methods is in bounds; if the ISR
    ///   window holds no status byte to acknowledge an interrupt by; or if
    ///   `msix_entry` is [`VIRTIO_MSI_NO_VECTOR`], which names no entry.
    pub fn new(windows: PciTransportWindows, msix_entry: Option<u16>) -> Result<Self, VirtioError> {
        if windows.common.len() < common::CFG_LEN
            || windows.isr.is_empty()
            || msix_entry == Some(VIRTIO_MSI_NO_VECTOR)
        {
            return Err(VirtioError::DeviceFault);
        }
        let num_queues = windows
            .common
            .read_u16(common::NUM_QUEUES)
            .map_err(|_| VirtioError::DeviceFault)?;
        // As many as the device says it has, up to 64Ki.
        let mut notify_offsets = Vec::new();
        notify_offsets
            .try_reserve_exact(usize::from(num_queues))
            .map_err(|_| VirtioError::OutOfMemory)?;
        notify_offsets.resize(usize::from(num_queues), None);
        Ok(Self {
            windows,
            num_queues,
            selected_queue: 0,
            notify_offsets,
            msix_entry,
        })
    }

    /// Map the four windows a driver's grants name through `mapper` and
    /// build the transport over them, signalling as the grants say.
    ///
    /// # Errors
    ///
    /// The mapper's refusal of a window, or [`Self::new`]'s error.
    pub fn map(windows: &VirtioPciWindows, mapper: &dyn MmioMapper) -> Result<Self, DriverError> {
        let window = |(base, len): (u64, usize)| -> Result<RegisterWindow, DriverError> {
            mapper
                .map_window(base, len)
                .map_err(MmioMapError::as_driver_error)
        };
        let reached = PciTransportWindows {
            common: window(windows.common)?,
            notify: window(windows.notify)?,
            isr: window(windows.isr)?,
            device: window(windows.device)?,
            notify_off_multiplier: windows.notify_off_multiplier,
        };
        Self::new(reached, windows.msix_entry).map_err(VirtioError::as_driver_error)
    }

    /// Borrow the underlying windows (host-side test access; not part
    /// of the [`Transport`] surface).
    #[must_use]
    pub fn windows(&self) -> &PciTransportWindows {
        &self.windows
    }

    /// Read one half of the 64-bit feature bitmap selected by
    /// `select`. Returns 0 on the (constructor-excluded) bounds
    /// error.
    fn read_feature_half(&self, select: u32) -> u32 {
        let _ = self
            .windows
            .common
            .write_u32(common::DEVICE_FEATURE_SELECT, select);
        self.windows
            .common
            .read_u32(common::DEVICE_FEATURE)
            .unwrap_or(0)
    }

    /// Write one half of the 64-bit driver-feature bitmap selected by
    /// `select`.
    fn write_feature_half(&self, select: u32, value: u32) {
        let _ = self
            .windows
            .common
            .write_u32(common::DRIVER_FEATURE_SELECT, select);
        let _ = self.windows.common.write_u32(common::DRIVER_FEATURE, value);
    }

    /// Map the vector register at `register` to MSI-X table entry `entry`.
    /// A device that cannot honour the mapping reads back
    /// [`VIRTIO_MSI_NO_VECTOR`] (virtio 1.1 §4.1.5.1.2), which fails closed
    /// so no driver parks on an interrupt the device will never raise.
    fn map_vector(&self, register: usize, entry: u16) -> Result<(), VirtioError> {
        self.windows
            .common
            .write_u16(register, entry)
            .map_err(|_| VirtioError::DeviceFault)?;
        let echoed = self
            .windows
            .common
            .read_u16(register)
            .map_err(|_| VirtioError::DeviceFault)?;
        if echoed == entry {
            Ok(())
        } else {
            Err(VirtioError::DeviceFault)
        }
    }
}

impl Transport for PciTransport {
    fn reset(&mut self) -> Result<(), VirtioError> {
        self.selected_queue = 0;
        self.notify_offsets.fill(None);
        // Writing 0 to `device_status` resets the device (virtio 1.1 §4.1.4.3).
        self.windows
            .common
            .write_u8(common::DEVICE_STATUS, 0)
            .map_err(|_| VirtioError::DeviceFault)?;
        await_reset(|| {
            self.windows
                .common
                .read_u8(common::DEVICE_STATUS)
                .ok()
                .map(u32::from)
        })
    }

    fn status(&self) -> Status {
        let bits = self
            .windows
            .common
            .read_u8(common::DEVICE_STATUS)
            .unwrap_or(0);
        Status::from_bits(bits)
    }

    fn set_status(&mut self, status: Status) {
        let _ = self
            .windows
            .common
            .write_u8(common::DEVICE_STATUS, status.bits());
    }

    fn device_features(&self) -> u64 {
        u64_from_le_halves(self.read_feature_half(0), self.read_feature_half(1))
    }

    fn set_driver_features(&mut self, features: u64) {
        let (low, high) = le_halves(features);
        self.write_feature_half(0, low);
        self.write_feature_half(1, high);
    }

    fn num_queues(&self) -> u16 {
        self.num_queues
    }

    fn queue_select(&mut self, queue: u16) -> Result<(), VirtioError> {
        if queue >= self.num_queues {
            return Err(VirtioError::QueueIndexOutOfRange);
        }
        self.windows
            .common
            .write_u16(common::QUEUE_SELECT, queue)
            .map_err(|_| VirtioError::DeviceFault)?;
        self.selected_queue = queue;
        Ok(())
    }

    fn queue_max_size(&self) -> u16 {
        self.windows
            .common
            .read_u16(common::QUEUE_SIZE)
            .unwrap_or(0)
    }

    fn queue_set(
        &mut self,
        size: u16,
        desc: u64,
        avail: u64,
        used: u64,
    ) -> Result<(), VirtioError> {
        let max = self.queue_max_size();
        if size == 0 || size > max {
            return Err(VirtioError::QueueSizeTooLarge);
        }
        self.windows
            .common
            .write_u16(common::QUEUE_SIZE, size)
            .map_err(|_| VirtioError::DeviceFault)?;
        write_u64_halves(&self.windows.common, common::QUEUE_DESC, desc)?;
        write_u64_halves(&self.windows.common, common::QUEUE_DRIVER, avail)?;
        write_u64_halves(&self.windows.common, common::QUEUE_DEVICE, used)?;
        // Program the queue's MSI-X vector before enabling it.
        if let Some(entry) = self.msix_entry {
            self.map_vector(common::QUEUE_MSIX_VECTOR, entry)?;
        }
        // Resolve and validate the notify address for this queue
        // before it is ever used by the infallible `notify`.
        let notify_off = self
            .windows
            .common
            .read_u16(common::QUEUE_NOTIFY_OFF)
            .map_err(|_| VirtioError::DeviceFault)?;
        let byte_off = u32::from(notify_off)
            .checked_mul(self.windows.notify_off_multiplier)
            .ok_or(VirtioError::DeviceFault)?;
        let end = (byte_off as usize)
            .checked_add(2)
            .ok_or(VirtioError::DeviceFault)?;
        if end > self.windows.notify.len() {
            return Err(VirtioError::DeviceFault);
        }
        self.notify_offsets[self.selected_queue as usize] = Some(byte_off);
        self.windows
            .common
            .write_u16(common::QUEUE_ENABLE, 1)
            .map_err(|_| VirtioError::DeviceFault)
    }

    fn route_config_changes(&mut self) -> Result<(), VirtioError> {
        // Over INTx a configuration change raises the function's line; over
        // MSI-X nothing at all until `msix_config` names an entry (virtio 1.1
        // §4.1.5.3).
        match self.msix_entry {
            Some(entry) => self.map_vector(common::MSIX_CONFIG, entry),
            None => Ok(()),
        }
    }

    fn notify(&mut self, queue: u16) {
        // The offset was resolved and bounds-checked in `queue_set`;
        // an unprogrammed or out-of-range queue is a driver bug, but
        // we still fail closed (skip the write) rather than panic.
        if let Some(Some(byte_off)) = self.notify_offsets.get(queue as usize) {
            let _ = self.windows.notify.write_u16(*byte_off as usize, queue);
        }
    }

    fn config_len(&self) -> usize {
        self.windows.device.len()
    }

    fn read_config(&self, offset: usize, buf: &mut [u8]) {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = crate::transport::config_byte(0, offset, i)
                .and_then(|at| self.windows.device.read_u8(at).ok())
                .unwrap_or(0);
        }
    }

    fn read_config_u16(&self, offset: usize) -> u16 {
        self.windows.device.read_u16(offset).unwrap_or(0)
    }

    fn read_config_u32(&self, offset: usize) -> u32 {
        self.windows.device.read_u32(offset).unwrap_or(0)
    }

    fn write_config(&mut self, offset: usize, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            if let Some(at) = crate::transport::config_byte(0, offset, i) {
                let _ = self.windows.device.write_u8(at, b);
            }
        }
    }

    fn write_config_u32(&mut self, offset: usize, value: u32) {
        let _ = self.windows.device.write_u32(offset, value);
    }

    fn config_generation(&self) -> u32 {
        u32::from(
            self.windows
                .common
                .read_u8(common::CONFIG_GENERATION)
                .unwrap_or(0),
        )
    }

    fn ack_interrupt(&mut self) -> bool {
        // Reading the ISR status clears it, which lowers the INTx line
        // (virtio 1.1 §4.1.4.5); a message leaves nothing raised.
        self.msix_entry.is_some() || self.windows.isr.read_u8(0).is_ok_and(|isr| isr != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::register_region::Region;
    use crate::{MockHost, SplitQueue};
    use tairix_abi::RegisterWindow;

    /// A buffer-backed stand-in for a modern virtio PCI device. The
    /// `dev_*` windows let a test pre-load device-supplied registers
    /// (`num_queues`, `queue_size`, notify offset, device config) and
    /// read back whatever the driver programmed.
    struct FakeDevice {
        common: Region,
        notify: Region,
        isr: Region,
        device: Region,
        notify_off_multiplier: u32,
    }

    impl FakeDevice {
        fn new(notify_len: usize, device_len: usize, notify_off_multiplier: u32) -> Self {
            Self {
                common: Region::new(common::CFG_LEN),
                notify: Region::new(notify_len),
                isr: Region::new(4),
                device: Region::new(device_len),
                notify_off_multiplier,
            }
        }

        // SAFETY (each window below): every test holds its fake for its whole
        // body, so the regions outlive the windows and transports over them.
        fn dev_common(&self) -> RegisterWindow {
            unsafe { self.common.window(0xC000_0000) }
        }
        fn dev_notify(&self) -> RegisterWindow {
            unsafe { self.notify.window(0xC001_0000) }
        }
        fn dev_device(&self) -> RegisterWindow {
            unsafe { self.device.window(0xC002_0000) }
        }
        fn dev_isr(&self) -> RegisterWindow {
            unsafe { self.isr.window(0xC003_0000) }
        }

        fn windows(&self) -> PciTransportWindows {
            PciTransportWindows {
                common: unsafe { self.common.window(0xC000_0000) },
                notify: unsafe { self.notify.window(0xC001_0000) },
                isr: self.dev_isr(),
                device: unsafe { self.device.window(0xC002_0000) },
                notify_off_multiplier: self.notify_off_multiplier,
            }
        }

        fn transport(&self) -> PciTransport {
            PciTransport::new(self.windows(), None).expect("valid windows")
        }
    }

    /// Mapper over a [`FakeDevice`], handing out its region at each
    /// window's synthetic physical base.
    struct FakeMapper<'d> {
        dev: &'d FakeDevice,
        refuse: Option<u64>,
    }

    impl tairix_abi::MmioMapper for FakeMapper<'_> {
        fn map_window(
            &self,
            phys: u64,
            len: usize,
        ) -> Result<RegisterWindow, tairix_abi::MmioMapError> {
            if self.refuse == Some(phys) {
                return Err(tairix_abi::MmioMapError::CapabilityMissing);
            }
            let region = match phys {
                0xC000_0000 => &self.dev.common,
                0xC001_0000 => &self.dev.notify,
                0xC002_0000 => &self.dev.device,
                0xC003_0000 => &self.dev.isr,
                _ => return Err(tairix_abi::MmioMapError::InvalidRegion),
            };
            assert_eq!(len, region.len(), "the grant's length is mapped");
            // SAFETY: the mapper borrows the fake, which outlives the test's
            // transport.
            Ok(unsafe { region.window(phys) })
        }
    }

    fn granted(dev: &FakeDevice, msix_entry: Option<u16>) -> VirtioPciWindows {
        VirtioPciWindows {
            common: (0xC000_0000, dev.common.len()),
            notify: (0xC001_0000, dev.notify.len()),
            isr: (0xC003_0000, dev.isr.len()),
            device: (0xC002_0000, dev.device.len()),
            notify_off_multiplier: dev.notify_off_multiplier,
            msix_entry,
        }
    }

    #[test]
    fn new_rejects_short_common_window() {
        let (short, notify, isr, device) = (
            Region::new(common::CFG_LEN - 1),
            Region::new(8),
            Region::new(4),
            Region::new(8),
        );
        // SAFETY: the regions are this test's locals, outliving the windows.
        let windows = unsafe {
            PciTransportWindows {
                common: short.window(0),
                notify: notify.window(0),
                isr: isr.window(0),
                device: device.window(0),
                notify_off_multiplier: 0,
            }
        };
        assert!(matches!(
            PciTransport::new(windows, None),
            Err(VirtioError::DeviceFault)
        ));
    }

    #[test]
    fn new_rejects_an_entry_naming_no_vector_and_an_empty_isr_window() {
        let dev = FakeDevice::new(8, 8, 4);
        assert!(matches!(
            PciTransport::new(dev.windows(), Some(VIRTIO_MSI_NO_VECTOR)),
            Err(VirtioError::DeviceFault)
        ));
        let empty = Region::new(0);
        let windows = PciTransportWindows {
            // SAFETY: a local of the test, outliving the window.
            isr: unsafe { empty.window(0) },
            ..dev.windows()
        };
        assert!(matches!(
            PciTransport::new(windows, None),
            Err(VirtioError::DeviceFault)
        ));
    }

    #[test]
    fn map_builds_over_the_granted_windows_and_signals_as_granted() {
        let dev = FakeDevice::new(64, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::NUM_QUEUES, 1).unwrap();
        c.write_u16(common::QUEUE_SIZE, 8).unwrap();
        c.write_u16(common::QUEUE_MSIX_VECTOR, VIRTIO_MSI_NO_VECTOR)
            .unwrap();
        let mapper = FakeMapper {
            dev: &dev,
            refuse: None,
        };
        let mut wired = PciTransport::map(&granted(&dev, None), &mapper).expect("map");
        wired.queue_select(0).unwrap();
        wired.queue_set(8, 1, 2, 3).unwrap();
        assert_eq!(
            c.read_u16(common::QUEUE_MSIX_VECTOR).unwrap(),
            VIRTIO_MSI_NO_VECTOR,
            "an INTx function programs no vector"
        );
        let isr = dev.dev_isr();
        for raised in [1, 0, 2] {
            isr.write_u8(0, raised).unwrap();
            assert_eq!(
                wired.ack_interrupt(),
                raised != 0,
                "the line is another device's while the status reads zero"
            );
        }
        let mut message = PciTransport::map(&granted(&dev, Some(3)), &mapper).expect("map");
        isr.write_u8(0, 0).unwrap();
        assert!(message.ack_interrupt(), "a message is the device's own");
        message.queue_select(0).unwrap();
        message.queue_set(8, 1, 2, 3).unwrap();
        assert_eq!(c.read_u16(common::QUEUE_MSIX_VECTOR).unwrap(), 3);
    }

    #[test]
    fn map_refuses_a_window_the_mapper_refuses() {
        let dev = FakeDevice::new(64, 8, 4);
        let mapper = FakeMapper {
            dev: &dev,
            refuse: Some(0xC003_0000),
        };
        assert_eq!(
            PciTransport::map(&granted(&dev, None), &mapper).err(),
            Some(DriverError::PermissionDenied)
        );
    }

    #[test]
    fn new_reads_num_queues() {
        let dev = FakeDevice::new(8, 8, 4);
        dev.dev_common().write_u16(common::NUM_QUEUES, 3).unwrap();
        let t = dev.transport();
        assert_eq!(t.num_queues(), 3);
    }

    #[test]
    fn status_writes_reads_and_reset_clears() {
        let dev = FakeDevice::new(8, 8, 4);
        let mut t = dev.transport();
        let s = Status::default()
            .with(Status::ACKNOWLEDGE)
            .with(Status::DRIVER);
        t.set_status(s);
        assert_eq!(t.status().bits(), Status::ACKNOWLEDGE | Status::DRIVER);
        assert_eq!(t.reset(), Ok(()));
        assert_eq!(t.status().bits(), 0);
    }

    #[test]
    fn set_driver_features_writes_both_halves() {
        let dev = FakeDevice::new(8, 8, 4);
        let mut t = dev.transport();
        t.set_driver_features(0x0000_0001_0000_0002);
        // The fake does not window the feature register, so after the
        // two-step write the select register holds the high index and
        // the feature register holds the high half.
        let c = dev.dev_common();
        assert_eq!(c.read_u32(common::DRIVER_FEATURE_SELECT).unwrap(), 1);
        assert_eq!(c.read_u32(common::DRIVER_FEATURE).unwrap(), 1);
    }

    #[test]
    fn queue_select_rejects_out_of_range() {
        let dev = FakeDevice::new(8, 8, 4);
        dev.dev_common().write_u16(common::NUM_QUEUES, 1).unwrap();
        let mut t = dev.transport();
        assert_eq!(t.queue_select(0), Ok(()));
        assert_eq!(t.queue_select(1), Err(VirtioError::QueueIndexOutOfRange));
    }

    #[test]
    fn queue_set_programs_registers_and_records_notify() {
        let dev = FakeDevice::new(64, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::NUM_QUEUES, 1).unwrap();
        c.write_u16(common::QUEUE_SIZE, 8).unwrap(); // device max
        c.write_u16(common::QUEUE_NOTIFY_OFF, 2).unwrap();
        let mut t = dev.transport();
        t.queue_select(0).unwrap();
        assert_eq!(t.queue_max_size(), 8);
        // Every ring address carries a distinct non-zero half, so a write
        // that lost a high half or crossed two registers cannot pass.
        t.queue_set(
            8,
            0x1234_5678_9ABC_DEF0,
            0x0011_2233_4455_6677,
            0x8899_AABB_CCDD_EEFF,
        )
        .unwrap();
        // Driver-programmed registers are visible to the device.
        assert_eq!(c.read_u16(common::QUEUE_SIZE).unwrap(), 8);
        assert_eq!(c.read_u32(common::QUEUE_DESC).unwrap(), 0x9ABC_DEF0);
        assert_eq!(c.read_u32(common::QUEUE_DESC + 4).unwrap(), 0x1234_5678);
        assert_eq!(c.read_u32(common::QUEUE_DRIVER).unwrap(), 0x4455_6677);
        assert_eq!(c.read_u32(common::QUEUE_DRIVER + 4).unwrap(), 0x0011_2233);
        assert_eq!(c.read_u32(common::QUEUE_DEVICE).unwrap(), 0xCCDD_EEFF);
        assert_eq!(c.read_u32(common::QUEUE_DEVICE + 4).unwrap(), 0x8899_AABB);
        assert_eq!(c.read_u16(common::QUEUE_ENABLE).unwrap(), 1);
        // notify(0) writes the queue index to off * multiplier = 8.
        t.notify(0);
        assert_eq!(dev.dev_notify().read_u16(2 * 4).unwrap(), 0);
    }

    #[test]
    fn queue_set_skips_msix_vector_over_intx() {
        // Without an MSI-X entry the transport leaves `queue_msix_vector`
        // at the device's reset default (`VIRTIO_MSI_NO_VECTOR`).
        let dev = FakeDevice::new(64, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::NUM_QUEUES, 1).unwrap();
        c.write_u16(common::QUEUE_SIZE, 8).unwrap();
        c.write_u16(common::QUEUE_MSIX_VECTOR, VIRTIO_MSI_NO_VECTOR)
            .unwrap();
        let mut t = dev.transport();
        t.queue_select(0).unwrap();
        t.queue_set(8, 1, 2, 3).unwrap();
        assert_eq!(
            c.read_u16(common::QUEUE_MSIX_VECTOR).unwrap(),
            VIRTIO_MSI_NO_VECTOR
        );
    }

    #[test]
    fn queue_set_programs_the_msix_entry() {
        // The entry is programmed into the queue's `queue_msix_vector`
        // and the device's echo validated.
        let dev = FakeDevice::new(64, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::NUM_QUEUES, 1).unwrap();
        c.write_u16(common::QUEUE_SIZE, 8).unwrap();
        let mut t = PciTransport::new(dev.windows(), Some(0)).expect("valid windows");
        t.queue_select(0).unwrap();
        t.queue_set(8, 1, 2, 3).unwrap();
        assert_eq!(c.read_u16(common::QUEUE_MSIX_VECTOR).unwrap(), 0);
        assert_eq!(c.read_u16(common::QUEUE_ENABLE).unwrap(), 1);
    }

    #[test]
    fn negotiation_maps_configuration_changes_to_the_msix_entry() {
        // A reset leaves `msix_config` unmapped, so over MSI-X a link going
        // down raised nothing and the driver learnt of it only by chance.
        let dev = FakeDevice::new(64, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::MSIX_CONFIG, VIRTIO_MSI_NO_VECTOR)
            .unwrap();
        let mut t = PciTransport::new(dev.windows(), Some(2)).expect("valid windows");
        crate::negotiate::<_, VirtioError>(&mut t, || {}, |_| Ok(0)).expect("negotiates");
        assert_eq!(c.read_u16(common::MSIX_CONFIG).unwrap(), 2);
    }

    #[test]
    fn configuration_changes_over_intx_leave_msix_config_unmapped() {
        let dev = FakeDevice::new(64, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::MSIX_CONFIG, VIRTIO_MSI_NO_VECTOR)
            .unwrap();
        let mut t = dev.transport();
        crate::negotiate::<_, VirtioError>(&mut t, || {}, |_| Ok(0)).expect("negotiates");
        assert_eq!(
            c.read_u16(common::MSIX_CONFIG).unwrap(),
            VIRTIO_MSI_NO_VECTOR,
            "a configuration change raises the function's line"
        );
    }

    #[test]
    fn queue_set_rejects_oversize() {
        let dev = FakeDevice::new(64, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::NUM_QUEUES, 1).unwrap();
        c.write_u16(common::QUEUE_SIZE, 8).unwrap();
        let mut t = dev.transport();
        t.queue_select(0).unwrap();
        assert_eq!(
            t.queue_set(16, 1, 2, 3),
            Err(VirtioError::QueueSizeTooLarge)
        );
        assert_eq!(t.queue_set(0, 1, 2, 3), Err(VirtioError::QueueSizeTooLarge));
    }

    #[test]
    fn queue_set_rejects_notify_offset_out_of_bounds() {
        // notify window only 8 bytes; off 4 * multiplier 4 = 16 → OOB.
        let dev = FakeDevice::new(8, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::NUM_QUEUES, 1).unwrap();
        c.write_u16(common::QUEUE_SIZE, 8).unwrap();
        c.write_u16(common::QUEUE_NOTIFY_OFF, 4).unwrap();
        let mut t = dev.transport();
        t.queue_select(0).unwrap();
        assert_eq!(t.queue_set(8, 1, 2, 3), Err(VirtioError::DeviceFault));
    }

    #[test]
    fn notify_unprogrammed_queue_is_a_noop() {
        let dev = FakeDevice::new(8, 8, 4);
        dev.dev_common().write_u16(common::NUM_QUEUES, 1).unwrap();
        let mut t = dev.transport();
        // No queue_set: notify must not write or panic.
        t.notify(0);
        t.notify(5); // out of range index — still a no-op.
        assert_eq!(dev.dev_notify().read_u16(0).unwrap(), 0);
    }

    #[test]
    fn read_config_reads_device_window_and_zero_fills_overflow() {
        let dev = FakeDevice::new(8, 8, 0);
        let d = dev.dev_device();
        d.write_u32(0, 0x0403_0201).unwrap();
        d.write_u32(4, 0x0807_0605).unwrap();
        let t = dev.transport();
        let mut buf = [0u8; 4];
        t.read_config(2, &mut buf);
        assert_eq!(buf, [3, 4, 5, 6]);
        // Reading past the 8-byte window zero-fills.
        let mut over = [0xCDu8; 4];
        t.read_config(6, &mut over);
        assert_eq!(over, [7, 8, 0, 0]);
    }

    #[test]
    fn wide_config_fields_and_the_generation_are_read_from_their_registers() {
        let dev = FakeDevice::new(8, 8, 0);
        dev.dev_common()
            .write_u8(common::CONFIG_GENERATION, 9)
            .unwrap();
        let d = dev.dev_device();
        d.write_u32(0, 0x0403_0201).unwrap();
        d.write_u32(4, 0x0807_0605).unwrap();
        let mut t = dev.transport();
        assert_eq!(t.config_generation(), 9);
        assert_eq!(t.read_config_u16(2), 0x0403);
        assert_eq!(t.read_config_u32(4), 0x0807_0605);
        assert_eq!(t.read_config_u32(2), 0, "misaligned");
        assert_eq!(t.read_config_u32(8), 0, "past the window");
        t.write_config_u32(4, 0xAABB_CCDD);
        t.write_config_u32(1, 0xFFFF_FFFF);
        assert_eq!(d.read_u32(4).unwrap(), 0xAABB_CCDD);
        assert_eq!(d.read_u32(0).unwrap(), 0x0403_0201);
    }

    #[test]
    fn the_config_window_is_the_device_capability_s_window() {
        assert_eq!(FakeDevice::new(8, 40, 0).transport().config_len(), 40);
        assert_eq!(FakeDevice::new(8, 8, 0).transport().config_len(), 8);
    }

    #[test]
    fn write_config_writes_the_device_window_and_drops_bytes_past_it() {
        let dev = FakeDevice::new(8, 8, 0);
        let mut t = dev.transport();
        t.write_config(6, &[0xAA, 0xBB, 0xCC]);
        assert_eq!(dev.dev_device().read_u32(4).unwrap(), 0xBBAA_0000);
    }

    #[test]
    fn split_queue_drives_pci_transport() {
        // Prove the transport integrates with the generic split-queue
        // setup path: SplitQueue::new selects, sizes, and programs the
        // queue through the PciTransport.
        let dev = FakeDevice::new(64, 8, 4);
        let c = dev.dev_common();
        c.write_u16(common::NUM_QUEUES, 1).unwrap();
        c.write_u16(common::QUEUE_SIZE, 8).unwrap();
        c.write_u16(common::QUEUE_NOTIFY_OFF, 1).unwrap();
        let mut t = dev.transport();
        let host = &MockHost::new();
        let q = SplitQueue::new(&mut t, host, 0, 8, 1).expect("queue setup");
        assert_eq!(q.size(), 8);
        // The queue allocated its descriptor table through the host
        // and programmed its device address into the device's QUEUE_DESC
        // register: a non-zero address must now be visible there, and
        // the queue must have been enabled.
        let lo = c.read_u32(common::QUEUE_DESC).unwrap();
        let hi = c.read_u32(common::QUEUE_DESC + 4).unwrap();
        assert_ne!((u64::from(hi) << 32) | u64::from(lo), 0);
        assert_eq!(c.read_u16(common::QUEUE_ENABLE).unwrap(), 1);
    }
}
