//! Modern (virtio-1.x) MMIO [`Transport`] over a kernel-mapped
//! register window.
//!
//! A virtio-MMIO device (virtio 1.1 §4.2) exposes a single,
//! contiguous register block — the layout the QEMU `-M virt`
//! `virtio-mmio` transport and the RISC-V / `AArch64` device-tree
//! nodes advertise. A consumer discovers the block's
//! `(base, length)` from the boot device tree, asks the kernel
//! MMIO-map facility for a [`RegisterWindow`] over it, and hands that
//! single window to [`MmioTransport::new`].
//!
//! This concrete transport lives in `lib/virtio` (not the
//! `drivers/bus/virtio` bus driver) so that both the kernel-side
//! consumers (`kernel/virtio`, the production binary, the `-M virt`
//! integration verticals) **and** an arch-neutral user-space virtio
//! input/storage driver process can construct it without depending on a
//! `drivers/*` crate (`drivers/* → lib/*` only; the
//! `lib/usb` ↔ `drivers/bus/usb` precedent). It depends only on
//! the bounds-checked [`RegisterWindow`] in `lib/abi` and the protocol
//! types in this crate, so it builds for every Tier-1 target and is
//! identical across architectures.
//!
//! Unlike the PCI transport (four capability-selected windows), the
//! MMIO transport reads and writes every register at a fixed offset
//! inside one window. It therefore performs **no** pointer arithmetic
//! and holds **no** ambient authority: it can only touch the register
//! block the kernel chose to map for the owning driver task. Every access goes through the bounds-checked
//! accessors on [`RegisterWindow`].
//!
//! # No panics on the production path
//!
//! The constructor validates the magic value, a supported version,
//! and that the window spans the whole register block
//! ([`regs::WINDOW_MIN_LEN`]). Because every register this module
//! reads or writes lives at a compile-time-constant offset below that
//! bound, the infallible [`Transport`] methods treat their accesses as
//! in-bounds and fall back to a safe default on the (then impossible)
//! error rather than panicking.

use alloc::vec::Vec;

use tairix_abi::{DriverError, RegisterWindow};
use tairix_fdt::{placed_nodes, Fdt, PlacedNodes};

use crate::transport::{await_reset, le_halves, u64_from_le_halves, write_u64_halves};
use crate::{Status, Transport, VirtioError};

/// The devicetree `compatible` of a virtio-MMIO slot.
pub const COMPATIBLE: &str = "virtio,mmio";

/// The register window `(base, length)` of the `virtio,mmio` slot `placed`
/// last yielded: its first `reg` window as the CPU reaches it, which ends
/// inside the address space. [`None`] for a node that is no slot.
/// [`DriverError::DeviceFault`] for a slot whose window cannot be read or
/// translated, or cannot hold the registers that identify its device: such a
/// tree is malformed, not empty there.
#[must_use]
pub fn slot_window(placed: &PlacedNodes<'_>) -> Option<Result<(u64, u64), DriverError>> {
    placed.node()?.is_compatible(COMPATIBLE).then(|| {
        placed
            .reg(0)
            .filter(|&(_, len)| len >= (regs::VENDOR_ID + 4) as u64)
            .ok_or(DriverError::DeviceFault)
    })
}

/// The register window of every operational `virtio,mmio` slot of `fdt`, in
/// document order ([`slot_window`]). A slot it refuses, and a malformed tree,
/// are [`DriverError::DeviceFault`]: a hostile blob never under-enumerates.
pub fn slot_windows<'a>(
    fdt: &Fdt<'a>,
) -> impl Iterator<Item = Result<(u64, u64), DriverError>> + 'a {
    let mut walk = placed_nodes(fdt);
    core::iter::from_fn(move || loop {
        if walk.next()?.is_err() {
            return Some(Err(DriverError::DeviceFault));
        }
        if let Some(window) = slot_window(&walk) {
            return Some(window);
        }
    })
}

/// The register windows of every slot of one tree. A window another slot
/// names too, or overlaps, describes no one device, so it names none: the one
/// rule the bus enumerates by and the kernel confines a slot's device by.
pub struct SlotWindows {
    /// Each window as `(base, end, furthest end of the windows before it)`,
    /// sorted by base.
    windows: Vec<(u64, u64, u64)>,
}

impl SlotWindows {
    /// The windows of every slot of `fdt` ([`slot_windows`]).
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceFault`] for a malformed tree or slot, as such a
    /// tree describes no device reliably, or [`DriverError::OutOfMemory`]
    /// where the windows cannot be held.
    pub fn of(fdt: &Fdt<'_>) -> Result<Self, DriverError> {
        Self::collect(slot_windows(fdt))
    }

    fn collect(
        slots: impl Iterator<Item = Result<(u64, u64), DriverError>>,
    ) -> Result<Self, DriverError> {
        let mut windows = Vec::new();
        for slot in slots {
            let (base, len) = slot?;
            let end = base.checked_add(len).ok_or(DriverError::DeviceFault)?;
            windows
                .try_reserve(1)
                .map_err(|_| DriverError::OutOfMemory)?;
            windows.push((base, end, 0));
        }
        windows.sort_unstable();
        let mut reached = 0;
        for window in &mut windows {
            window.2 = reached;
            reached = reached.max(window.1);
        }
        Ok(Self { windows })
    }

    /// Whether the slot whose window is `window` names a device: it is one of
    /// these, and no other slot names or overlaps its registers.
    #[must_use]
    pub fn names_a_device(&self, window: (u64, u64)) -> bool {
        let (base, len) = window;
        base.checked_add(len)
            .is_some_and(|end| self.sole(base).is_some_and(|found| found == end))
    }

    /// The length of the window at `base`, where it names a device.
    #[must_use]
    pub fn device_at(&self, base: u64) -> Option<u64> {
        self.sole(base).map(|end| end - base)
    }

    /// The smallest span `(base, length)` covering every window; [`None`]
    /// for a tree with no slot.
    #[must_use]
    pub fn span(&self) -> Option<(u64, u64)> {
        let &(base, ..) = self.windows.first()?;
        let &(_, end, reached) = self.windows.last()?;
        Some((base, end.max(reached) - base))
    }

    /// The end of the one window at `base`, where no other names or overlaps
    /// it.
    fn sole(&self, base: u64) -> Option<u64> {
        let at = self.windows.partition_point(|&(other, ..)| other < base);
        let &(found, end, reached) = self.windows.get(at)?;
        let next = self.windows.get(at + 1);
        (found == base && reached <= base && next.is_none_or(|&(next, ..)| next >= end))
            .then_some(end)
    }
}

/// Byte offsets within the virtio-MMIO register block (virtio 1.1
/// §4.2.2, `MMIO Device Register Layout`). All registers are 32 bits
/// wide and naturally aligned.
pub mod regs {
    /// `MagicValue` (R) — must read `"virt"` (little-endian
    /// `0x7472_6976`).
    pub const MAGIC: usize = 0x000;
    /// `Version` (R) — `2` for a modern (non-legacy) device.
    pub const VERSION: usize = 0x004;
    /// `DeviceID` (R) — virtio device type; `0` means "no device".
    pub const DEVICE_ID: usize = 0x008;
    /// `VendorID` (R) — the device's vendor.
    pub const VENDOR_ID: usize = 0x00C;
    /// `DeviceFeatures` (R) — windowed by `DeviceFeaturesSel`.
    pub const DEVICE_FEATURES: usize = 0x010;
    /// `DeviceFeaturesSel` (W) — selects which 32-bit half
    /// `DeviceFeatures` exposes.
    pub const DEVICE_FEATURES_SEL: usize = 0x014;
    /// `DriverFeatures` (W) — windowed by `DriverFeaturesSel`.
    pub const DRIVER_FEATURES: usize = 0x020;
    /// `DriverFeaturesSel` (W) — selects which 32-bit half
    /// `DriverFeatures` writes.
    pub const DRIVER_FEATURES_SEL: usize = 0x024;
    /// `QueueSel` (W) — selects the queue the `Queue*` registers act
    /// on.
    pub const QUEUE_SEL: usize = 0x030;
    /// `QueueNumMax` (R) — maximum size of the selected queue.
    pub const QUEUE_NUM_MAX: usize = 0x034;
    /// `QueueNum` (W) — size the driver programs for the selected
    /// queue.
    pub const QUEUE_NUM: usize = 0x038;
    /// `QueueReady` (RW) — write `1` to make the selected queue live.
    pub const QUEUE_READY: usize = 0x044;
    /// `QueueNotify` (W) — write the queue index to notify the device.
    pub const QUEUE_NOTIFY: usize = 0x050;
    /// `InterruptStatus` (R) — bits the device set to raise its line
    /// (bit 0 = used-buffer notification, bit 1 = config change).
    pub const INTERRUPT_STATUS: usize = 0x060;
    /// `InterruptACK` (W) — the driver writes the handled
    /// [`INTERRUPT_STATUS`] bits back to de-assert the device's line.
    pub const INTERRUPT_ACK: usize = 0x064;
    /// `Status` (RW) — the device-status byte (low 8 bits used).
    pub const STATUS: usize = 0x070;
    /// `QueueDescLow` (W) — low half of the descriptor-table address.
    pub const QUEUE_DESC_LOW: usize = 0x080;
    /// `QueueDescHigh` (W) — high half of the descriptor-table
    /// address.
    pub const QUEUE_DESC_HIGH: usize = 0x084;
    /// `QueueDriverLow` (W) — low half of the avail-ring address.
    pub const QUEUE_DRIVER_LOW: usize = 0x090;
    /// `QueueDriverHigh` (W) — high half of the avail-ring address.
    pub const QUEUE_DRIVER_HIGH: usize = 0x094;
    /// `QueueDeviceLow` (W) — low half of the used-ring address.
    pub const QUEUE_DEVICE_LOW: usize = 0x0A0;
    /// `QueueDeviceHigh` (W) — high half of the used-ring address.
    pub const QUEUE_DEVICE_HIGH: usize = 0x0A4;
    /// `ConfigGeneration` (R) — changed by the device with its
    /// configuration.
    pub const CONFIG_GENERATION: usize = 0x0FC;
    /// Device-configuration space begins here.
    pub const CONFIG: usize = 0x100;
    /// Minimum window length for every register access in this module
    /// (through the last queue-address register) to be in bounds.
    pub const WINDOW_MIN_LEN: usize = QUEUE_DEVICE_HIGH + 4;

    /// Little-endian encoding of `"virt"` expected in [`MAGIC`].
    pub const MAGIC_VALUE: u32 = 0x7472_6976;
    /// The only device version this transport drives (modern virtio).
    pub const VERSION_MODERN: u32 = 2;
}

/// Modern virtio-1.x MMIO transport over a single kernel-mapped
/// register window.
#[derive(Debug)]
pub struct MmioTransport {
    window: RegisterWindow,
    selected_queue: u16,
}

impl MmioTransport {
    /// Build a transport from a device's single kernel-mapped register
    /// window.
    ///
    /// Validates the device's identity registers so every subsequent
    /// constant-offset access on the infallible [`Transport`] methods
    /// is provably in bounds and addresses a real virtio-MMIO device.
    ///
    /// # Errors
    ///
    /// * [`VirtioError::DeviceFault`] if the window is shorter than
    ///   [`regs::WINDOW_MIN_LEN`], the magic value is not `"virt"`, the
    ///   reported version is not [`regs::VERSION_MODERN`], or the
    ///   device-id register reads `0` (an empty virtio-MMIO slot).
    pub fn new(window: RegisterWindow) -> Result<Self, VirtioError> {
        if window.len() < regs::WINDOW_MIN_LEN {
            return Err(VirtioError::DeviceFault);
        }
        let magic = window
            .read_u32(regs::MAGIC)
            .map_err(|_| VirtioError::DeviceFault)?;
        if magic != regs::MAGIC_VALUE {
            return Err(VirtioError::DeviceFault);
        }
        let version = window
            .read_u32(regs::VERSION)
            .map_err(|_| VirtioError::DeviceFault)?;
        if version != regs::VERSION_MODERN {
            return Err(VirtioError::DeviceFault);
        }
        let device_id = window
            .read_u32(regs::DEVICE_ID)
            .map_err(|_| VirtioError::DeviceFault)?;
        if device_id == 0 {
            return Err(VirtioError::DeviceFault);
        }
        Ok(Self {
            window,
            selected_queue: 0,
        })
    }

    /// Borrow the underlying window (host-side test access; not part
    /// of the [`Transport`] surface).
    #[must_use]
    pub fn window(&self) -> &RegisterWindow {
        &self.window
    }

    /// Read one half of the 64-bit device-feature bitmap selected by
    /// `select`. Returns 0 on the (constructor-excluded) bounds error.
    fn read_feature_half(&self, select: u32) -> u32 {
        let _ = self.window.write_u32(regs::DEVICE_FEATURES_SEL, select);
        self.window.read_u32(regs::DEVICE_FEATURES).unwrap_or(0)
    }

    /// Write one half of the 64-bit driver-feature bitmap selected by
    /// `select`.
    fn write_feature_half(&self, select: u32, value: u32) {
        let _ = self.window.write_u32(regs::DRIVER_FEATURES_SEL, select);
        let _ = self.window.write_u32(regs::DRIVER_FEATURES, value);
    }
}

impl Transport for MmioTransport {
    fn reset(&mut self) -> Result<(), VirtioError> {
        self.selected_queue = 0;
        // Writing 0 to `Status` resets the device (virtio 1.1 §4.2.3.1).
        self.window
            .write_u32(regs::STATUS, 0)
            .map_err(|_| VirtioError::DeviceFault)?;
        await_reset(|| self.window.read_u32(regs::STATUS).ok())
    }

    fn status(&self) -> Status {
        // virtio 1.1 §4.2.2 gives the 32-bit `Status` register eight defined
        // bits; the reserved remainder carries no status to drop.
        #[allow(clippy::cast_possible_truncation)]
        let bits = self.window.read_u32(regs::STATUS).unwrap_or(0) as u8;
        Status::from_bits(bits)
    }

    fn set_status(&mut self, status: Status) {
        let _ = self
            .window
            .write_u32(regs::STATUS, u32::from(status.bits()));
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
        // virtio-MMIO has no "number of queues" register; the device
        // advertises a queue's existence through a non-zero
        // `QueueNumMax` for that index. The driver discovers the count
        // by probing `queue_select` + `queue_max_size`, so the upper
        // bound is the architectural maximum a 16-bit `QueueSel` can
        // address.
        u16::MAX
    }

    fn queue_select(&mut self, queue: u16) -> Result<(), VirtioError> {
        self.window
            .write_u32(regs::QUEUE_SEL, u32::from(queue))
            .map_err(|_| VirtioError::DeviceFault)?;
        self.selected_queue = queue;
        Ok(())
    }

    fn queue_max_size(&self) -> u16 {
        let max = self.window.read_u32(regs::QUEUE_NUM_MAX).unwrap_or(0);
        u16::try_from(max).unwrap_or(u16::MAX)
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
        self.window
            .write_u32(regs::QUEUE_NUM, u32::from(size))
            .map_err(|_| VirtioError::DeviceFault)?;
        write_u64_halves(&self.window, regs::QUEUE_DESC_LOW, desc)?;
        write_u64_halves(&self.window, regs::QUEUE_DRIVER_LOW, avail)?;
        write_u64_halves(&self.window, regs::QUEUE_DEVICE_LOW, used)?;
        self.window
            .write_u32(regs::QUEUE_READY, 1)
            .map_err(|_| VirtioError::DeviceFault)
    }

    fn notify(&mut self, queue: u16) {
        // virtio-MMIO notification is a single register write of the
        // queue index; there is no per-queue notify offset. The offset
        // is a constant below `WINDOW_MIN_LEN`, so this never faults on
        // a validly-constructed transport.
        let _ = self.window.write_u32(regs::QUEUE_NOTIFY, u32::from(queue));
    }

    fn config_len(&self) -> usize {
        self.window.len().saturating_sub(regs::CONFIG)
    }

    fn read_config(&self, offset: usize, buf: &mut [u8]) {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = crate::transport::config_byte(regs::CONFIG, offset, i)
                .and_then(|at| self.window.read_u8(at).ok())
                .unwrap_or(0);
        }
    }

    fn read_config_u16(&self, offset: usize) -> u16 {
        crate::transport::config_byte(regs::CONFIG, offset, 0)
            .and_then(|at| self.window.read_u16(at).ok())
            .unwrap_or(0)
    }

    fn read_config_u32(&self, offset: usize) -> u32 {
        crate::transport::config_byte(regs::CONFIG, offset, 0)
            .and_then(|at| self.window.read_u32(at).ok())
            .unwrap_or(0)
    }

    fn write_config(&mut self, offset: usize, data: &[u8]) {
        for (i, &b) in data.iter().enumerate() {
            if let Some(at) = crate::transport::config_byte(regs::CONFIG, offset, i) {
                let _ = self.window.write_u8(at, b);
            }
        }
    }

    fn write_config_u32(&mut self, offset: usize, value: u32) {
        if let Some(at) = crate::transport::config_byte(regs::CONFIG, offset, 0) {
            let _ = self.window.write_u32(at, value);
        }
    }

    fn config_generation(&self) -> u32 {
        self.window.read_u32(regs::CONFIG_GENERATION).unwrap_or(0)
    }

    fn ack_interrupt(&mut self) -> bool {
        // Read which bits the device raised and write exactly those back
        // to `InterruptACK`, de-asserting the device's interrupt line
        // (virtio 1.1 §4.2.2). Without this the device holds the line
        // asserted after a completion, so the next time the kernel re-arms
        // (unmasks) the GIC line the same stale edge re-delivers — a
        // spurious wake that makes the driver poll a used ring with no new
        // entry and so mis-pairs back-to-back requests. Both offsets are
        // below `WINDOW_MIN_LEN`, so a validly-constructed transport never
        // faults; a zero status (no bits set, e.g. a spurious wake) writes
        // nothing.
        let status = self.window.read_u32(regs::INTERRUPT_STATUS).unwrap_or(0);
        if status != 0 {
            let _ = self.window.write_u32(regs::INTERRUPT_ACK, status);
        }
        status != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::register_region::Region;
    use crate::{MockHost, SplitQueue};
    use alloc::vec::Vec;
    use tairix_fdt::write::FdtWriter;
    use tairix_fdt::{placed_nodes, Fdt};

    /// The slot window [`slot_window`] reads off each node of a tree holding
    /// one node of `compatible` whose `reg` is `reg`, behind a bus moving its
    /// address 0 to the CPU's `0x1000_0000` for 1 MiB.
    fn windows_of(compatible: &str, reg: &[u32]) -> Vec<Option<Result<(u64, u64), DriverError>>> {
        let mut b = FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.begin_node("soc");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 1);
        b.prop_cells("ranges", &[0, 0, 0x1000_0000, 0x10_0000]);
        b.begin_node("slot");
        b.prop_str("compatible", compatible);
        b.prop_cells("reg", reg);
        b.end_node();
        b.end_node();
        b.end_node();
        let blob = b.finish().expect("balanced tree");
        let fdt = Fdt::new(&blob).expect("valid fdt");
        let mut walk = placed_nodes(&fdt);
        let mut windows = Vec::new();
        while walk.next().is_some() {
            windows.push(slot_window(&walk));
        }
        windows
    }

    #[test]
    fn a_window_another_slot_names_or_overlaps_names_no_device() {
        let slots = SlotWindows::collect(
            [
                (0x3000, 0x200),
                (0x1000, 0x200),
                (0x1000, 0x200),
                (0x5000, 0x200),
                (0x5100, 0x200),
                (0x7000, 0x1000),
                (0x7200, 0x100),
                (0x3200, 0x200),
                (0x9000, 0x100),
                (0x9000, 0x200),
            ]
            .into_iter()
            .map(Ok),
        )
        .expect("every window reads");
        for (window, names) in [
            ((0x3000, 0x200), true),
            ((0x3200, 0x200), true),
            ((0x1000, 0x200), false),
            ((0x5000, 0x200), false),
            ((0x5100, 0x200), false),
            ((0x7000, 0x1000), false),
            ((0x7200, 0x100), false),
            ((0x9000, 0x100), false),
            ((0x9000, 0x200), false),
            ((0x3000, 0x100), false),
            ((0xb000, 0x200), false),
            ((0x3000, u64::MAX), false),
        ] {
            assert_eq!(slots.names_a_device(window), names, "{window:x?}");
        }
        assert_eq!(slots.device_at(0x3200), Some(0x200));
        for base in [0x1000, 0x5100, 0x7200, 0x9000, 0xb000] {
            assert_eq!(slots.device_at(base), None, "{base:x}");
        }
        assert_eq!(slots.span(), Some((0x1000, 0x8200)));
    }

    #[test]
    fn a_malformed_slot_leaves_no_window_naming_a_device() {
        for slots in [
            [Ok((0x1000, 0x200)), Err(DriverError::DeviceFault)],
            [Ok((0x1000, 0x200)), Ok((u64::MAX - 0xff, 0x200))],
        ] {
            assert_eq!(
                SlotWindows::collect(slots.into_iter()).err(),
                Some(DriverError::DeviceFault)
            );
        }
        let none = SlotWindows::collect(core::iter::empty()).expect("no slot reads");
        assert_eq!(none.span(), None);
        assert!(!none.names_a_device((0x1000, 0x200)));
    }

    #[test]
    fn a_slot_s_window_is_its_first_reg_where_the_cpu_reaches_it() {
        assert_eq!(
            windows_of(COMPATIBLE, &[0x2000, 0x200, 0x4000, 0x200]),
            [None, None, Some(Ok((0x1000_2000, 0x200)))]
        );
        assert_eq!(
            windows_of("arm,pl011", &[0x2000, 0x200]),
            [None, None, None],
            "no slot"
        );
    }

    /// A slot whose window cannot be read, crosses no bus whole, or cannot
    /// hold the identity registers leaves the tree malformed.
    #[test]
    fn a_slot_window_that_cannot_identify_its_device_is_malformed() {
        let identity = u32::try_from(regs::VENDOR_ID + 4).expect("a register offset");
        assert_eq!(
            windows_of(COMPATIBLE, &[0x2000, identity])[2],
            Some(Ok((0x1000_2000, u64::from(identity))))
        );
        for reg in [
            &[0x2000, identity - 1][..],
            &[0xF_FF00, 0x200],
            &[0x2000],
            &[],
        ] {
            assert_eq!(
                windows_of(COMPATIBLE, reg)[2],
                Some(Err(DriverError::DeviceFault)),
                "{reg:x?}"
            );
        }
    }

    /// A buffer-backed stand-in for a modern virtio-MMIO device: its register
    /// block, which the transport's window and the test's `dev` window alias
    /// exactly as they would a real device's.
    struct FakeMmioDevice {
        region: Region,
    }

    impl FakeMmioDevice {
        /// Build a fake whose register block spans `len` bytes (must be
        /// at least [`regs::WINDOW_MIN_LEN`]) and pre-load the identity
        /// registers a valid modern virtio-MMIO device exposes.
        fn new(len: usize) -> Self {
            let dev = Self {
                region: Region::new(len),
            };
            let w = dev.window(0xD000_0000);
            w.write_u32(regs::MAGIC, regs::MAGIC_VALUE).unwrap();
            w.write_u32(regs::VERSION, regs::VERSION_MODERN).unwrap();
            w.write_u32(regs::DEVICE_ID, 2).unwrap(); // virtio-blk.
            dev
        }

        /// Build a fresh window over the region. `phys` is synthetic.
        fn window(&self, phys: u64) -> RegisterWindow {
            // SAFETY: every test holds its fake for its whole body, so the
            // region outlives the windows and transports over it.
            unsafe { self.region.window(phys) }
        }

        fn dev(&self) -> RegisterWindow {
            self.window(0xD000_0000)
        }

        fn transport(&self) -> MmioTransport {
            MmioTransport::new(self.window(0xD000_0000)).expect("valid window")
        }
    }

    #[test]
    fn new_rejects_short_window() {
        // A window one register short of the full register block must
        // be rejected so every infallible access stays in bounds.
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN - 4);
        assert!(matches!(
            MmioTransport::new(dev.window(0xD000_0000)),
            Err(VirtioError::DeviceFault)
        ));
    }

    #[test]
    fn new_rejects_bad_magic() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        dev.dev().write_u32(regs::MAGIC, 0xDEAD_BEEF).unwrap();
        assert!(matches!(
            MmioTransport::new(dev.window(0xD000_0000)),
            Err(VirtioError::DeviceFault)
        ));
    }

    #[test]
    fn new_rejects_legacy_version() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        dev.dev().write_u32(regs::VERSION, 1).unwrap();
        assert!(matches!(
            MmioTransport::new(dev.window(0xD000_0000)),
            Err(VirtioError::DeviceFault)
        ));
    }

    #[test]
    fn new_rejects_empty_slot() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        dev.dev().write_u32(regs::DEVICE_ID, 0).unwrap();
        assert!(matches!(
            MmioTransport::new(dev.window(0xD000_0000)),
            Err(VirtioError::DeviceFault)
        ));
    }

    #[test]
    fn status_writes_reads_and_reset_clears() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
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
    fn device_and_driver_features_round_trip_both_halves() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        let c = dev.dev();
        // Plant the low half; the fake does not window DeviceFeatures,
        // so device_features() observes the last-written value for both
        // selects. Assert the select wiring instead via driver writes.
        c.write_u32(regs::DEVICE_FEATURES, 0x0000_00FF).unwrap();
        let mut t = dev.transport();
        assert_eq!(t.device_features(), 0x0000_00FF_0000_00FF);
        t.set_driver_features(0x0000_0001_0000_0002);
        // After the two-step write the select register holds the high
        // index and the feature register holds the high half.
        assert_eq!(c.read_u32(regs::DRIVER_FEATURES_SEL).unwrap(), 1);
        assert_eq!(c.read_u32(regs::DRIVER_FEATURES).unwrap(), 1);
    }

    #[test]
    fn queue_select_writes_register() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        let mut t = dev.transport();
        t.queue_select(3).unwrap();
        assert_eq!(dev.dev().read_u32(regs::QUEUE_SEL).unwrap(), 3);
    }

    #[test]
    fn queue_set_programs_registers_and_marks_ready() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        let c = dev.dev();
        c.write_u32(regs::QUEUE_NUM_MAX, 8).unwrap();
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
        assert_eq!(c.read_u32(regs::QUEUE_NUM).unwrap(), 8);
        assert_eq!(c.read_u32(regs::QUEUE_DESC_LOW).unwrap(), 0x9ABC_DEF0);
        assert_eq!(c.read_u32(regs::QUEUE_DESC_HIGH).unwrap(), 0x1234_5678);
        assert_eq!(c.read_u32(regs::QUEUE_DRIVER_LOW).unwrap(), 0x4455_6677);
        assert_eq!(c.read_u32(regs::QUEUE_DRIVER_HIGH).unwrap(), 0x0011_2233);
        assert_eq!(c.read_u32(regs::QUEUE_DEVICE_LOW).unwrap(), 0xCCDD_EEFF);
        assert_eq!(c.read_u32(regs::QUEUE_DEVICE_HIGH).unwrap(), 0x8899_AABB);
        assert_eq!(c.read_u32(regs::QUEUE_READY).unwrap(), 1);
    }

    #[test]
    fn queue_set_rejects_oversize() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        dev.dev().write_u32(regs::QUEUE_NUM_MAX, 8).unwrap();
        let mut t = dev.transport();
        t.queue_select(0).unwrap();
        assert_eq!(
            t.queue_set(16, 1, 2, 3),
            Err(VirtioError::QueueSizeTooLarge)
        );
        assert_eq!(t.queue_set(0, 1, 2, 3), Err(VirtioError::QueueSizeTooLarge));
    }

    #[test]
    fn notify_writes_queue_index() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        let mut t = dev.transport();
        t.notify(2);
        assert_eq!(dev.dev().read_u32(regs::QUEUE_NOTIFY).unwrap(), 2);
    }

    #[test]
    fn wide_config_fields_and_the_generation_are_read_from_their_registers() {
        let dev = FakeMmioDevice::new(regs::CONFIG + 8);
        let d = dev.dev();
        d.write_u32(regs::CONFIG_GENERATION, 9).unwrap();
        d.write_u32(regs::CONFIG, 0x0403_0201).unwrap();
        d.write_u32(regs::CONFIG + 4, 0x0807_0605).unwrap();
        let mut t = dev.transport();
        assert_eq!(t.config_generation(), 9);
        assert_eq!(t.read_config_u16(2), 0x0403);
        assert_eq!(t.read_config_u32(4), 0x0807_0605);
        assert_eq!(t.read_config_u32(2), 0, "misaligned");
        assert_eq!(t.read_config_u32(8), 0, "past the window");
        t.write_config_u32(4, 0xAABB_CCDD);
        t.write_config_u32(1, 0xFFFF_FFFF);
        assert_eq!(d.read_u32(regs::CONFIG + 4).unwrap(), 0xAABB_CCDD);
        assert_eq!(d.read_u32(regs::CONFIG).unwrap(), 0x0403_0201);
    }

    #[test]
    fn read_config_reads_config_window_and_zero_fills_overflow() {
        let dev = FakeMmioDevice::new(regs::CONFIG + 8);
        let d = dev.dev();
        d.write_u32(regs::CONFIG, 0x0403_0201).unwrap();
        d.write_u32(regs::CONFIG + 4, 0x0807_0605).unwrap();
        let t = dev.transport();
        let mut buf = [0u8; 4];
        t.read_config(2, &mut buf);
        assert_eq!(buf, [3, 4, 5, 6]);
        // Reading past the window zero-fills.
        let mut over = [0xCDu8; 4];
        t.read_config(6, &mut over);
        assert_eq!(over, [7, 8, 0, 0]);
    }

    /// An offset at the top of the address space reads zeros and writes
    /// nothing, rather than wrapping onto the identity registers.
    #[test]
    fn a_config_offset_past_the_address_space_wraps_onto_no_register() {
        let dev = FakeMmioDevice::new(regs::CONFIG + 8);
        let magic = dev.dev().read_u32(regs::MAGIC).unwrap();
        let mut t = dev.transport();
        let mut buf = [0xCDu8; 4];
        t.read_config(usize::MAX - regs::CONFIG, &mut buf);
        assert_eq!(buf, [0, 0, 0, 0]);
        t.write_config(usize::MAX - regs::CONFIG, &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(dev.dev().read_u32(regs::MAGIC).unwrap(), magic);
    }

    #[test]
    fn the_config_window_is_what_follows_the_registers() {
        assert_eq!(
            FakeMmioDevice::new(regs::CONFIG + 40)
                .transport()
                .config_len(),
            40
        );
        assert_eq!(
            FakeMmioDevice::new(regs::CONFIG).transport().config_len(),
            0
        );
    }

    #[test]
    fn write_config_writes_the_config_window_and_drops_bytes_past_it() {
        let dev = FakeMmioDevice::new(regs::CONFIG + 4);
        let mut t = dev.transport();
        t.write_config(1, &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(dev.dev().read_u32(regs::CONFIG).unwrap(), 0x3322_1100);
    }

    #[test]
    fn ack_interrupt_writes_the_raised_status_bits_back() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        // The device raised a used-buffer notification (bit 0).
        dev.dev().write_u32(regs::INTERRUPT_STATUS, 0b01).unwrap();
        let mut t = dev.transport();
        assert!(t.ack_interrupt(), "the device had raised it");
        // The driver acknowledged exactly the bits the device set, so the
        // device de-asserts its line (virtio 1.1 §4.2.2).
        assert_eq!(dev.dev().read_u32(regs::INTERRUPT_ACK).unwrap(), 0b01);
    }

    #[test]
    fn ack_interrupt_is_a_noop_when_no_bits_are_set() {
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        // Pre-seed `InterruptACK` with a sentinel; a zero status (a
        // spurious wake with nothing pending) must not write it, so the
        // ack carries no fabricated bits.
        dev.dev()
            .write_u32(regs::INTERRUPT_ACK, 0xDEAD_BEEF)
            .unwrap();
        let mut t = dev.transport();
        assert!(!t.ack_interrupt(), "another device's");
        assert_eq!(
            dev.dev().read_u32(regs::INTERRUPT_ACK).unwrap(),
            0xDEAD_BEEF
        );
    }

    #[test]
    fn split_queue_drives_mmio_transport() {
        // Prove the transport integrates with the generic split-queue
        // setup path: SplitQueue::new selects, sizes, and programs the
        // queue through the MmioTransport.
        let dev = FakeMmioDevice::new(regs::WINDOW_MIN_LEN);
        dev.dev().write_u32(regs::QUEUE_NUM_MAX, 8).unwrap();
        let mut t = dev.transport();
        let host = &MockHost::new();
        let q = SplitQueue::new(&mut t, host, 0, 8, 1).expect("queue setup");
        assert_eq!(q.size(), 8);
        let c = dev.dev();
        let lo = c.read_u32(regs::QUEUE_DESC_LOW).unwrap();
        let hi = c.read_u32(regs::QUEUE_DESC_HIGH).unwrap();
        assert_ne!((u64::from(hi) << 32) | u64::from(lo), 0);
        assert_eq!(c.read_u32(regs::QUEUE_READY).unwrap(), 1);
    }
}
