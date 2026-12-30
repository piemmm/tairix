//! The architecture-neutral hardware tree.
//!
//! TAIRiX detects the hardware actually present at boot and autoloads the
//! matching drivers; it does not ship a hand-maintained static device list. The *single* inventory contract is the **hardware
//! tree** defined here: each architecture port normalises its platform's
//! native source (ACPI on x86_64, a flattened device tree on aarch64 /
//! riscv64, a host-capability query on wasm32) into a flat list of
//! [`HwNode`]s linked by parent id, and the user-space device manager
//! (`userland/system/devmgr`) matches each node's [`HwMatchKey`]s against
//! the bind table every driver declares in its signed manifest.
//!
//! # ABI discipline
//!
//! The hardware tree is held to the same discipline as the syscall table and the System Information API: it is
//! versioned ([`HWTREE_VERSION_V1`]), every record has a fixed wire layout
//! pinned by a `WIRE_LEN` constant and a frozen-layout host test, and the
//! C view is generated from this source of truth (`cargo xtask c-header`).
//! Extend the tree with a new version; never mutate a shipped one.
//!
//! # No ambient authority
//!
//! A node's resources (MMIO windows, IRQ lines, port ranges, DMA needs)
//! are expressed as capability-grant **requests** ([`HwResource`]), never
//! as raw ambient handles: a matched driver receives only
//! the resource capabilities its node requested, and no more. The
//! capability a resource needs is named explicitly as a [`CapabilityId`].
//!
//! The types are `#[repr(C)]`, `no_std`, and allocation-free: a node is a
//! fixed-size record built on the boot stack, encoded little-endian through
//! the shared `le` helpers, and decoded with every field bounds-checked
//! against `WIRE_LEN` (validate every input, fail
//! closed).

use crate::blkio::{BlkMedium, BlkStatus, FaultDomainState};
use crate::driver::display::{DisplayFormat, DisplayMode};
use crate::driver::exit::DriverEnding;
use crate::driver::net::{MacAddress, MAC_ADDRESS_LEN};
use crate::driver::supply::{IoRail, PowerRail};
use crate::driver::thermal::ThermalCalibration;
use crate::hwlink::{LinkDuty, LinkRequest, LinkRole, LINK_SELECTOR_MAX_CELLS};
use crate::le::{put_u16, put_u32, put_u64, read_u16, read_u32, read_u64};
use crate::{CapabilityId, Errno};

/// Hardware-tree ABI version tag.
///
/// Carried in every serialised tree so a consumer can refuse a tree
/// produced for a future revision rather than misinterpreting it. Frozen
/// for `abi-v1`; new behaviour bumps the version.
pub const HWTREE_VERSION_V1: u16 = 1;

/// Sentinel parent id marking a node with no parent (a tree root).
///
/// A real node id is a small dense index; `u32::MAX` can never collide
/// with one, so it is the unambiguous "no parent" marker.
pub const HW_NODE_ROOT: u32 = u32::MAX;

/// Id of the single synthetic root node every discovered hardware tree
/// begins with.
///
/// The root node names [`HW_NODE_ROOT`] as its *parent* (so
/// [`HwNode::is_root`] holds for it alone); every real device node names
/// this id — or a deeper bus node's id — as its parent. Defining it once
/// here keeps every architecture port's root emission and every
/// bootstrap-floor probe that attaches a top-level device to the root in
/// agreement: a device parented to [`HW_NODE_ROOT`]
/// instead of this id would be mistaken for the root and skipped by the
/// autoload walk.
pub const HW_NODE_ROOT_ID: u32 = 0;

/// Maximum bytes of a device-tree / MMIO `compatible` string a match key
/// carries inline. Longer strings are rejected, never truncated.
pub const HW_COMPATIBLE_MAX: usize = 64;

/// The `compatible` string of the synthetic **virtual bus** the kernel
/// publishes directly beneath the root on every machine.
///
/// Firmware describes only physical devices, so a *composed* block device —
/// a RAID array assembled from several member disks, a future
/// device-mapper-style volume — has no discovered node to hang from and no
/// parent whose lifetime outlives the devices it is built out of. The
/// virtual bus is that parent: an always-present container whose lifetime
/// is the machine's rather than any
/// disk's, so pulling a member can never orphan the array node built above
/// it.
///
/// It describes no hardware and asserts nothing about the machine, so it is
/// not a static device list standing in for detection: it is a fixed
/// structural feature of the tree, like the root itself. The driver matched
/// to it composes devices it is *given*; it discovers nothing from the
/// node's existence.
///
/// The string lives here because the kernel publishes the node and a
/// user-space driver binds it, and neither may depend on the other.
pub const HW_VIRTUAL_BUS_COMPATIBLE: &[u8] = b"tairix,virtual-bus";

/// Maximum number of [`HwMatchKey`]s a single node carries.
pub const HW_NODE_MAX_MATCH_KEYS: usize = 4;

/// The longest `reg-names` entry a register window carries: the width of the
/// field it rides in.
pub const WINDOW_NAME_MAX: usize = core::mem::size_of::<u64>();

/// Maximum number of [`HwResource`]s a single node carries.
///
/// Wide enough for the largest device described whole: an HDMI controller
/// with ten register windows, six interrupt lines, four clocks, its reset, its
/// DMA request line and its DDC bus. An entry past it is dropped by discovery,
/// never truncated.
pub const HW_NODE_MAX_RESOURCES: usize = 32;

/// Bytes the fixed [`HwNode`] header occupies on the wire, before the
/// match-key and resource arrays: `id`, `parent`, `address`, `class`, the two
/// array counts, the fault-domain health byte, the served link roles, the
/// presence flags, and how the node's last driver ended.
pub const HW_NODE_HEADER_LEN: usize = 4 + 4 + 4 + 2 + 1 + 1 + 1 + 1 + 1 + 1;

/// Device class of a hardware-tree node.
///
/// A closed set matching the driver folder classes plus the structural classes the discovery code needs to model a
/// platform (`Root`, `Bus`, `Cpu`, `Memory`, `Timer`,
/// `InterruptController`). Adding a class is an ABI change: append a new
/// discriminant, never renumber an existing one.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Default)]
pub enum HwDeviceClass {
    /// The synthetic root of the tree.
    #[default]
    Root = 0,
    /// An I/O bus (PCI, USB, virtio-mmio, platform MMIO).
    Bus = 1,
    /// A logical CPU / hardware thread.
    Cpu = 2,
    /// A region of system memory.
    Memory = 3,
    /// A timer / clock source.
    Timer = 4,
    /// An interrupt controller (APIC/IO-APIC, GIC, PLIC).
    InterruptController = 5,
    /// A display / GPU device.
    Display = 6,
    /// An input device (keyboard, mouse, …).
    Input = 7,
    /// A network device.
    Network = 8,
    /// A block / storage device.
    Storage = 9,
    /// A serial / console UART.
    Serial = 10,
    /// A real-time clock: the board's local wall-time source.
    Rtc = 11,
    /// An offload engine that performs bounded units of work off-CPU: a
    /// crypto offload, an NPU, a media engine.
    Accelerator = 12,
    /// An audio device: a sound card, codec controller, or digital audio
    /// interface presenting sinks and sources.
    Audio = 13,
    /// A DMA controller whose channels move data for other devices.
    Dma = 14,
    /// A DMA translation unit (an IOMMU). The kernel drives it alone: no
    /// driver is ever loaded for one, and none may publish one.
    Iommu = 15,
    /// A device whose class is not modelled by `abi-v1`.
    Other = 65535,
}

impl HwDeviceClass {
    /// Raw on-wire discriminant.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// The class's name, as every tool that labels a node spells it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Bus => "bus",
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Timer => "timer",
            Self::InterruptController => "interrupt-controller",
            Self::Display => "display",
            Self::Input => "input",
            Self::Network => "network",
            Self::Storage => "storage",
            Self::Serial => "serial",
            Self::Rtc => "rtc",
            Self::Accelerator => "accelerator",
            Self::Audio => "audio",
            Self::Dma => "dma",
            Self::Iommu => "iommu",
            Self::Other => "other",
        }
    }

    /// Inverse of [`Self::as_u16`]; `None` for an unknown discriminant.
    #[must_use]
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            0 => Some(Self::Root),
            1 => Some(Self::Bus),
            2 => Some(Self::Cpu),
            3 => Some(Self::Memory),
            4 => Some(Self::Timer),
            5 => Some(Self::InterruptController),
            6 => Some(Self::Display),
            7 => Some(Self::Input),
            8 => Some(Self::Network),
            9 => Some(Self::Storage),
            10 => Some(Self::Serial),
            11 => Some(Self::Rtc),
            12 => Some(Self::Accelerator),
            13 => Some(Self::Audio),
            14 => Some(Self::Dma),
            15 => Some(Self::Iommu),
            65535 => Some(Self::Other),
            _ => None,
        }
    }
}

/// The kind of identifier a [`HwMatchKey`] carries.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum HwMatchKind {
    /// A device-tree / MMIO `compatible` string (FDT, platform MMIO).
    Compatible = 0,
    /// A PCI `vendor:device:class` triple.
    Pci = 1,
    /// A USB `vid:pid:class` triple.
    Usb = 2,
    /// A virtio device id.
    Virtio = 3,
    /// An SDIO card's manufacturer and card codes, from its CIS.
    Sdio = 4,
}

impl HwMatchKind {
    /// Raw on-wire discriminant.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Inverse of [`Self::as_u16`]; `None` for an unknown discriminant.
    #[must_use]
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            0 => Some(Self::Compatible),
            1 => Some(Self::Pci),
            2 => Some(Self::Usb),
            3 => Some(Self::Virtio),
            4 => Some(Self::Sdio),
            _ => None,
        }
    }
}

/// One match key on a hardware-tree node.
///
/// The device manager compares these against the bind table each driver
/// declares in its signed manifest. A key is either a
/// `compatible` string (FDT / MMIO) or a numeric bus identifier (PCI, USB,
/// virtio); the [`HwMatchKind`] discriminant selects which fields are
/// meaningful. Unused numeric fields are zero.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HwMatchKey {
    kind: u16,
    compatible_len: u8,
    vendor: u16,
    product: u16,
    class: u32,
    compatible: [u8; HW_COMPATIBLE_MAX],
}

impl HwMatchKey {
    /// Encoded size on the wire.
    pub const WIRE_LEN: usize = 12 + HW_COMPATIBLE_MAX;

    /// A `compatible`-string match key (device tree or platform MMIO).
    ///
    /// `const`, so a driver can declare its bind table as a `const`: an over-long literal is then a *compile-time*
    /// error in const context, never a runtime panic.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] if `compatible` exceeds
    /// [`HW_COMPATIBLE_MAX`]; the string is never truncated.
    pub const fn compatible(compatible: &[u8]) -> Result<Self, Errno> {
        if compatible.len() > HW_COMPATIBLE_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        let mut buf = [0u8; HW_COMPATIBLE_MAX];
        // `copy_from_slice` / `u8::try_from` are not `const`; copy
        // byte-wise and count into a `u8`. The loop runs at most
        // `HW_COMPATIBLE_MAX` (64) times (bounded above), so `compatible_len`
        // cannot overflow and no width-narrowing cast is needed.
        let mut compatible_len: u8 = 0;
        let mut i = 0;
        while i < compatible.len() {
            buf[i] = compatible[i];
            i += 1;
            compatible_len += 1;
        }
        Ok(Self {
            kind: HwMatchKind::Compatible.as_u16(),
            compatible_len,
            vendor: 0,
            product: 0,
            class: 0,
            compatible: buf,
        })
    }

    /// A PCI `vendor:device:class` match key.
    ///
    /// `class` is the 24-bit PCI class code
    /// `(base_class << 16) | (sub_class << 8) | prog_if` (e.g. an xHCI
    /// USB host is `0x0C_03_30`). A zero `vendor` and/or `device` in a
    /// *bind-table* key is a wildcard — see [`HwMatchKey::matches`].
    #[must_use]
    pub const fn pci(vendor: u16, device: u16, class: u32) -> Self {
        Self::numeric(HwMatchKind::Pci, vendor, device, class)
    }

    /// A USB `vid:pid:class` match key.
    ///
    /// `class` is the 24-bit USB code
    /// `(class << 16) | (sub_class << 8) | protocol` of the matched
    /// (boot) interface (e.g. an HID boot keyboard is `0x03_01_01`, a
    /// boot mouse `0x03_01_02`). A zero `vendor` and/or `product` in a
    /// *bind-table* key is a wildcard — see [`HwMatchKey::matches`].
    #[must_use]
    pub const fn usb(vendor: u16, product: u16, class: u32) -> Self {
        Self::numeric(HwMatchKind::Usb, vendor, product, class)
    }

    /// A virtio device-id match key.
    #[must_use]
    pub const fn virtio(device_id: u32) -> Self {
        Self::numeric(HwMatchKind::Virtio, 0, 0, device_id)
    }

    /// An SDIO card's match key: the manufacturer and card codes of its CIS
    /// manufacturer tuple. A zero `device` in a *bind-table* key is a
    /// wildcard within its vendor; a zero `vendor` matches nothing, the key
    /// carrying no class to bound it — see [`HwMatchKey::matches`].
    #[must_use]
    pub const fn sdio(vendor: u16, device: u16) -> Self {
        Self::numeric(HwMatchKind::Sdio, vendor, device, 0)
    }

    const fn numeric(kind: HwMatchKind, vendor: u16, product: u16, class: u32) -> Self {
        Self {
            kind: kind.as_u16(),
            compatible_len: 0,
            vendor,
            product,
            class,
            compatible: [0u8; HW_COMPATIBLE_MAX],
        }
    }

    /// Does `self`, read as a driver **bind-table** key, match `device`,
    /// a concrete key emitted on a discovered hardware-tree node?
    ///
    /// Equal kinds are required first. Then:
    ///
    /// * [`Compatible`](HwMatchKind::Compatible): the `compatible` bytes
    ///   must be byte-for-byte equal.
    /// * [`Pci`](HwMatchKind::Pci) / [`Usb`](HwMatchKind::Usb): the
    ///   `class` codes must be equal, and each of `vendor` / `product`
    ///   must either be `0` in the bind key (a **wildcard**, so a generic
    ///   class driver — an xHCI host, an HID boot device — binds without
    ///   hard-coding a vendor/device id) or equal the device's value.
    /// * [`Sdio`](HwMatchKind::Sdio): as those, but the vendor must be named
    ///   and equal: an SDIO key carries no class, so a vendor wildcard would
    ///   bind its driver to every card.
    /// * [`Virtio`](HwMatchKind::Virtio): the device ids (`class`) must
    ///   be equal.
    ///
    /// Widening is only ever requested by the *bind* key (which comes
    /// from a signed manifest); a discovered node can
    /// never force a broader match. An unrecognised kind matches nothing
    /// (fail closed).
    #[must_use]
    pub fn matches(&self, device: &HwMatchKey) -> bool {
        let Some(kind) = self.kind() else {
            return false;
        };
        if Some(kind) != device.kind() {
            return false;
        }
        match kind {
            HwMatchKind::Compatible => self.compatible_bytes() == device.compatible_bytes(),
            HwMatchKind::Virtio => self.class == device.class,
            HwMatchKind::Pci | HwMatchKind::Usb | HwMatchKind::Sdio => {
                let vendor_named = kind != HwMatchKind::Sdio || self.vendor != 0;
                vendor_named
                    && self.class == device.class
                    && (self.vendor == 0 || self.vendor == device.vendor)
                    && (self.product == 0 || self.product == device.product)
            }
        }
    }

    /// The kind of identifier this key carries, or [`None`] if the wire
    /// discriminant is unknown.
    #[must_use]
    pub fn kind(&self) -> Option<HwMatchKind> {
        HwMatchKind::from_u16(self.kind)
    }

    /// The `compatible` string bytes ([`HwMatchKind::Compatible`] only;
    /// empty for a numeric key).
    #[must_use]
    pub fn compatible_bytes(&self) -> &[u8] {
        &self.compatible[..usize::from(self.compatible_len)]
    }

    /// The PCI/USB vendor id (`0` for a non-vendor key).
    #[must_use]
    pub const fn vendor(&self) -> u16 {
        self.vendor
    }

    /// The PCI device / USB product id (`0` for a non-vendor key).
    #[must_use]
    pub const fn product(&self) -> u16 {
        self.product
    }

    /// The PCI/USB class code, or the virtio device id for a
    /// [`HwMatchKind::Virtio`] key.
    #[must_use]
    pub const fn class(&self) -> u32 {
        self.class
    }

    /// Encode `self` little-endian; `const`, so a bind table can be checked
    /// against its encoding at build time.
    #[must_use]
    pub const fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u16(&mut out, 0, self.kind);
        out[2] = self.compatible_len;
        // out[3] reserved, already zero.
        put_u16(&mut out, 4, self.vendor);
        put_u16(&mut out, 6, self.product);
        put_u32(&mut out, 8, self.class);
        let mut at = 0;
        while at < HW_COMPATIBLE_MAX {
            out[12 + at] = self.compatible[at];
            at += 1;
        }
        out
    }

    /// Decode from `bytes`, refusing anything but the canonical encoding.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] if the slice is short,
    /// [`Errno::OutOfRange`] for an unknown [`HwMatchKind`],
    /// [`Errno::LengthOutOfRange`] if `compatible_len` exceeds
    /// [`HW_COMPATIBLE_MAX`], or [`Errno::BadMagic`] for a reserved byte, a
    /// field the kind does not use, or a byte past the string that is not
    /// zero: a key hiding bytes no comparison reads.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let raw_kind = read_u16(bytes, 0);
        let kind = HwMatchKind::from_u16(raw_kind).ok_or(Errno::OutOfRange)?;
        let compatible_len = bytes[2];
        if usize::from(compatible_len) > HW_COMPATIBLE_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        let mut compatible = [0u8; HW_COMPATIBLE_MAX];
        compatible.copy_from_slice(&bytes[12..12 + HW_COMPATIBLE_MAX]);
        let key = Self {
            kind: raw_kind,
            compatible_len,
            vendor: read_u16(bytes, 4),
            product: read_u16(bytes, 6),
            class: read_u32(bytes, 8),
            compatible,
        };
        let unused_numbers = match kind {
            HwMatchKind::Compatible => key.vendor | key.product != 0 || key.class != 0,
            HwMatchKind::Virtio => key.vendor | key.product != 0,
            HwMatchKind::Sdio => key.class != 0,
            HwMatchKind::Pci | HwMatchKind::Usb => false,
        };
        let used_string = if kind == HwMatchKind::Compatible {
            usize::from(compatible_len)
        } else {
            0
        };
        if bytes[3] != 0
            || unused_numbers
            || (kind != HwMatchKind::Compatible && compatible_len != 0)
            || compatible[used_string..].iter().any(|&byte| byte != 0)
        {
            return Err(Errno::BadMagic);
        }
        Ok(key)
    }
}

/// The `compatible` [`HwMatchKey`] for a string fixed at build time, made in
/// const evaluation, so a string longer than [`HW_COMPATIBLE_MAX`] fails the
/// build rather than a run: the form a bind table names its keys in.
#[macro_export]
macro_rules! compatible_key {
    ($compatible:expr) => {
        const {
            match $crate::hwtree::HwMatchKey::compatible($compatible) {
                ::core::result::Result::Ok(key) => key,
                ::core::result::Result::Err(_) => {
                    ::core::panic!("compatible string fits HW_COMPATIBLE_MAX")
                }
            }
        }
    };
}

/// Whether a DMA master's accesses snoop the CPU's caches: what decides how
/// the memory it shares is mapped.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum DmaCoherence {
    /// They do: memory it shares is ordinary cached RAM.
    Snooped,
    /// They do not: memory it shares is mapped uncached, where the platform
    /// can, and refused where it cannot.
    Unsnooped,
}

impl DmaCoherence {
    /// The [`HwResource`] flag bits stating it.
    #[must_use]
    pub const fn flags(self) -> u32 {
        match self {
            Self::Snooped => HwResource::DMA_SNOOPED,
            Self::Unsnooped => 0,
        }
    }
}

/// The kind of resource a device exposes.
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum HwResourceKind {
    /// A memory-mapped register / framebuffer window (`base`..`base+len`).
    Mmio = 0,
    /// An interrupt line (`base` is the line number; `len` is the count;
    /// `xlate` the entry's position in its node's `interrupts` list).
    Irq = 1,
    /// An x86 programmed-I/O port range (`base` port, `len` count).
    Port = 2,
    /// A DMA capability requirement (`base`/`len` describe the addressing
    /// constraint; `0`/`0` means "no constraint declared").
    Dma = 3,
    /// An outbound bus address window with CPU↔bus translation: the CPU
    /// issues accesses in `base`..`base+len`, which the bus bridge
    /// translates to `xlate`..`xlate+len` on the far (device) side. The
    /// motivating case is a PCIe root complex's outbound `ranges`
    /// window: `base` is the CPU-physical aperture,
    /// `xlate` the PCIe-space base the bridge maps it to, distinct from
    /// a plain [`Mmio`](Self::Mmio) register window that needs no
    /// translation.
    BusWindow = 4,
    /// A synchronous IPC **call endpoint** a driver may submit to: `base`
    /// is the endpoint id, `len` is `1` (a single endpoint). It is not a
    /// memory window or an interrupt line but the right to `ipc_call` one
    /// grant-restricted endpoint a server created (the USB request-block
    /// transport one host-controller driver serves per device it
    /// enumerates, `plans/USB.md`). The matched class driver receives this
    /// resource as its sole grant, so it can reach exactly its own
    /// interface's endpoint and nothing else (no ambient authority).
    Endpoint = 5,
    /// A cross-process **shared-memory region** the holder may map: `base`
    /// is the shared-region id, `len` is `1` (a single region). It is not a
    /// memory window of fixed physical hardware but the right to map one
    /// kernel-owned region a server created (the USB request-block transport
    /// data buffer one host-controller driver serves per device it
    /// enumerates, `plans/USB.md`). The matched class driver receives this
    /// resource as its sole grant, so it can map exactly its own interface's
    /// buffer and nothing else (no ambient authority).
    Shared = 6,
    /// A **linear scan-out surface**: a mappable framebuffer window
    /// (`base`..`base+len`) that additionally carries the pixel geometry
    /// the platform programmed it with, so a display driver spawned into
    /// user space learns its mode from discovery rather than a board
    /// constant — the FDT `simple-framebuffer` model, normalised into the
    /// hardware tree (`plans/DISPLAY.md` D7b). The per-kind fields:
    /// `flags` is the [`DisplayFormat`] wire value (its reserved high
    /// bits zero), `xlate` packs the width (low 32 bits) and height
    /// (high 32 bits) in pixels, and the stride is `len / height`,
    /// recovered and validated by
    /// [`HwResource::framebuffer_mode`]. A GPU that exposes an
    /// accelerated engine publishes its own register/DMA resources
    /// alongside — this kind describes only the dumb linear surface.
    Framebuffer = 7,
    /// The device's **firmware-published link-layer address**: `base` carries
    /// the 48-bit IEEE 802 address in its low six octets (octet 0 least
    /// significant) and `len` is `1`.
    ///
    /// A network device's factory MAC is not readable from its own registers
    /// on every part: on some integrated MACs the platform firmware publishes
    /// it (the device-tree `mac-address` / `local-mac-address`
    /// ethernet-controller binding) and the driver programs it in. Carrying
    /// it here is how a NIC driver autoloaded into user space learns the
    /// address printed on the board rather than inventing one — the
    /// [`Framebuffer`](Self::Framebuffer) precedent for a display's
    /// platform-programmed mode, applied to a link identity.
    ///
    /// Unlike every other kind this is a *fact*, not a handle: there is no
    /// syscall to resolve it against and it confers no authority, so
    /// [`required_capability`](Self::required_capability) reports [`None`].
    /// Recovered through [`HwResource::link_address`].
    LinkAddress = 8,
    /// A link supplier's **duty to serve its role's endpoint**: `base` is the
    /// endpoint id, whose block names the role, and `len` is `1`; a DMA
    /// controller's `xlate` holds the channels the tree left to this system,
    /// numbered from the node's own first channel, when `flags` bit 0 says
    /// the tree stated them. Recovered through [`HwResource::link_duty`].
    LinkDuty = 9,
    /// One link a consumer's description names: the **right to call** the
    /// supplier endpoint in `base` for the selector it carries. `xlate` holds
    /// the selector cells, the first in its low half; `len` the entry's name
    /// NUL-padded into eight bytes; `flags` the entry's position (bits 0–7)
    /// and cell count (bits 8–15). Recovered through
    /// [`HwResource::link_request`].
    ///
    /// It covers calling that endpoint and never binding it, so no consumer
    /// can serve the rendezvous every other consumer of its supplier calls.
    LinkRequest = 10,
    /// The node **masters DMA through a translation unit**: `base` is the
    /// unit's node id, `xlate` the first stream id the unit knows the device
    /// by, and `len` how many consecutive ids it uses. Recovered through
    /// [`HwResource::iommu_streams`].
    ///
    /// A fact, like [`LinkAddress`](Self::LinkAddress): the kernel alone acts
    /// on it, translating the device's DMA through its owner's domain.
    IommuStream = 11,
    /// A **firmware reserved window** on a translation unit: stream `xlate`
    /// keeps an identity mapping of `[base, base + len)`, because firmware
    /// still masters it (a VT-d RMRR, an AMD-Vi IVMD unity range). Recovered
    /// through [`HwResource::iommu_reserved`].
    IommuReserved = 12,
    /// A **named fact** about the node: `base` is the [`HwProperty`] key,
    /// `xlate` its value, `len` `1`. Recovered through
    /// [`HwResource::property_value`].
    ///
    /// The publisher states it about the device it describes, and holding one
    /// authorises nothing. A node's driver reads it; the kernel reads only
    /// those of the translation units it drives itself.
    Property = 13,
    /// The fabric **also delivers the node's DMA as these stream ids**:
    /// `base` is the unit's node id, `xlate` the first id, `len` how many. A
    /// bridge that takes ownership of the requests below it (a PCIe-to-PCI
    /// bridge) tags them with an id of its own. Recovered through
    /// [`HwResource::iommu_aliases`].
    ///
    /// A fact: the node's domain translates them too, but they name no
    /// function of the node's own, so nothing is made a bus master by one.
    IommuAlias = 14,
    /// The node's DMA **cannot be kept apart from that of every other node
    /// naming this group**: `base` is the unit's node id, `xlate` the group's
    /// id, `len` `1`. Recovered through [`HwResource::iommu_group`].
    ///
    /// A fact: the kernel lets one owner at a time carve through a group.
    IommuGroup = 15,
    /// The node's **interrupt messages are written to `[base, base + len)`**,
    /// an interrupt translation service's doorbell that a translation unit
    /// translates like any other write. Recovered through
    /// [`HwResource::msi_doorbell`].
    ///
    /// A fact only discovery states: the kernel maps it, at its own address,
    /// into every domain translating the node's DMA, so its messages arrive.
    MsiDoorbell = 16,
    /// A **volume the holder serves**: `base` is the kernel's served-volume
    /// id, `len` `1`. The holder reads and writes that one volume's blocks
    /// and offers the filesystem on it, and nothing past the volume's extent.
    /// Recovered through [`HwResource::volume_id`].
    Volume = 17,
    /// A **memory region** the device shares with its driver: `base`..`base +
    /// len` of physical address space backed by memory, not registers, each
    /// part mapped with the caching the device states for it — a virtio
    /// shared-memory region (virtio 1.2 §2.10). `xlate` holds the region's id
    /// among the device's own. Recovered through
    /// [`HwResource::memory_region_id`].
    MemoryRegion = 18,
    /// The node's **reset**: `base` is the node id of the node providing it,
    /// `xlate` its index there, `len` `1`. Recovered through
    /// [`HwResource::reset_provider`].
    ///
    /// A fact only discovery states, and the kernel alone acts on: it holds
    /// a reset whose cycling would turn off a translation unit.
    Reset = 19,
    /// The node's **power domain**: `base` is the node id of the node
    /// providing it, `xlate` its index there, `len` `1`. Recovered through
    /// [`HwResource::power_domain_provider`].
    ///
    /// A fact only discovery states, as [`Reset`](Self::Reset) is.
    PowerDomain = 20,
    /// A **context of the holder's device's DMA**: `base` is its id among the
    /// device's owner's, `xlate` the handle of the `Dma` grant it was made
    /// from, `len` the bytes its making charged the holder. Recovered through
    /// [`HwResource::dma_context`].
    ///
    /// The kernel mints it at `dma_context_create`, and a carve naming it
    /// maps into that context's domain (`plans/GPU.md` GP9.4).
    DmaContext = 21,
    /// The node's **interrupt gate**: `base` is the physical address of the
    /// register enabling what its device signals, `xlate` that of the
    /// register stating what it has to signal, each `len` bytes — `4` — and
    /// 4-aligned, inside one of the node's register windows. The device
    /// asserts its interrupt while the two share a set bit, so zero written
    /// to the first stops it. Recovered through [`HwResource::gate`].
    ///
    /// A fact only discovery states, and the kernel alone acts on: a node
    /// stating one may share its line with a device the kernel drives, which
    /// asks it whose interrupt each is, and silences the node's device
    /// whenever its driver holds that line too long, storms it, or lets its
    /// binding go (`docs/src/security/irq.md`).
    IrqGate = 22,
}

/// What a [`HwResourceKind::Property`] states.
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum HwProperty {
    /// The node is a USB interface: its `bInterfaceNumber`, which the
    /// `wIndex` of its interface requests names (USB 2.0 §9.3.4).
    UsbInterface = 1,
    /// The node is a translation unit: the place in its `interrupts` list of
    /// the wired line it raises its faults on.
    FaultInterrupt = 2,
    /// The kernel drives the device itself — an interrupt controller or
    /// interrupt translation service, whoever programs which routes any
    /// device's interrupts anywhere — so it is never a driver's load target
    /// and its registers are never a grant. The value is `1`; only discovery
    /// states it, a driver never publishes it.
    KernelDriven = 3,
    /// The node is a USB interface: the bus speed its device runs at, as
    /// [`UsbSpeed`](crate::usb_urb::UsbSpeed)'s wire byte, which fixes how
    /// long each of its endpoints' service intervals is.
    UsbSpeed = 4,
    /// An entry of the node's `clocks` names a fixed-rate clock, which no
    /// driver serves: the entry's position in bits 48–55 and its rate in Hz
    /// below. Built and read through [`HwResource::fixed_clock_rate`] and
    /// [`HwResource::fixed_clock`].
    FixedClockRate = 5,
    /// The node is a bus: the speed its tree declares it runs at, in Hz — an
    /// I²C controller's `clock-frequency`.
    BusSpeed = 6,
    /// The device shares its board with a 2.4 GHz radio its emissions must
    /// keep clear of — an HDMI transmitter's TMDS harmonics: the tree's
    /// `wifi-2.4ghz-coexistence`. The value is `1`.
    RadioCoexistence = 7,
    /// The device is the display engine the kernel's framebuffer console
    /// appears on, taking the screen over from any firmware that lit it: its
    /// driver hosts the console on memory the kernel allocates for it
    /// (`console_adopt`). The value is `1`; only discovery states it, a
    /// driver never publishes it.
    ConsoleHost = 8,
    /// The node is a block unit: what its medium is and the evidence for
    /// each fact, as the driver that probed it found. Built and read through
    /// [`HwResource::block_medium`] and [`HwNode::block_medium`].
    BlockMedium = 9,
    /// The controller's lines its board leads to an expansion header for
    /// system services to drive, a bit per line
    /// ([`crate::driver::gpio::HeaderLines`]). Only discovery states it: which
    /// lines reach the header is the board's.
    GpioHeaderLines = 10,
    /// The linear conversion from the sensor's raw reading to millidegrees
    /// Celsius its thermal zone states. Built and read through
    /// [`HwResource::thermal_calibration`] and [`HwNode::thermal_calibration`].
    /// Only discovery states it.
    ThermalCalibration = 11,
    /// The node is a temperature sensor that measures this zone, as
    /// [`ThermalZone`](crate::driver::thermal::ThermalZone)'s wire value.
    /// Only discovery states it: what a sensor measures is the board's
    /// thermal description, never its driver's word.
    ThermalZone = 12,
    /// The rail selecting the device's I/O voltage, which the platform
    /// firmware switches on one of its own lines. Built and read through
    /// [`HwResource::io_rail`] and [`HwNode::io_rail`]. Only discovery states
    /// it: the firmware answers the device's driver for that line alone.
    IoRail = 13,
    /// The rail switching the device's power, which the platform firmware
    /// switches on one of its own lines. Built and read through
    /// [`HwResource::power_rail`] and [`HwNode::power_rail`]. Only discovery
    /// states it, for the reason [`Self::IoRail`] is.
    PowerRail = 14,
    /// The node is a translation unit whose platform, not its registers,
    /// states how many bits of physical address its tables and pointers may
    /// name: the DMAR's host address width, the IVRS's physical address size.
    PhysicalAddressBits = 15,
}

impl HwProperty {
    /// Every key, so the C view is generated from the ABI rather than a
    /// hand-kept list.
    pub const ALL: &'static [Self] = &[
        Self::UsbInterface,
        Self::FaultInterrupt,
        Self::KernelDriven,
        Self::UsbSpeed,
        Self::FixedClockRate,
        Self::BusSpeed,
        Self::RadioCoexistence,
        Self::ConsoleHost,
        Self::BlockMedium,
        Self::GpioHeaderLines,
        Self::ThermalCalibration,
        Self::ThermalZone,
        Self::IoRail,
        Self::PowerRail,
        Self::PhysicalAddressBits,
    ];

    /// Raw on-wire key.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    /// Whether only discovery may state the key: on a node a driver published
    /// it would claim authority only the kernel confers.
    #[must_use]
    pub const fn discovery_only(self) -> bool {
        matches!(
            self,
            Self::KernelDriven
                | Self::ConsoleHost
                | Self::GpioHeaderLines
                | Self::ThermalCalibration
                | Self::ThermalZone
                | Self::IoRail
                | Self::PowerRail
        )
    }

    /// Inverse of [`Self::as_u32`]; `None` for an unknown key.
    #[must_use]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::UsbInterface),
            2 => Some(Self::FaultInterrupt),
            3 => Some(Self::KernelDriven),
            4 => Some(Self::UsbSpeed),
            5 => Some(Self::FixedClockRate),
            6 => Some(Self::BusSpeed),
            7 => Some(Self::RadioCoexistence),
            8 => Some(Self::ConsoleHost),
            9 => Some(Self::BlockMedium),
            10 => Some(Self::GpioHeaderLines),
            11 => Some(Self::ThermalCalibration),
            12 => Some(Self::ThermalZone),
            13 => Some(Self::IoRail),
            14 => Some(Self::PowerRail),
            15 => Some(Self::PhysicalAddressBits),
            _ => None,
        }
    }
}

/// The bits of a [`HwProperty::FixedClockRate`] value holding the rate.
const FIXED_CLOCK_RATE_BITS: u32 = 48;

/// The buffer a whole read of the hardware tree starts at: a typical
/// discovered tree in one read. A starting capacity, never a ceiling — a
/// larger tree doubles it until the snapshot fits.
pub const HW_TREE_READ_START: usize = 64 * 1024;

/// A reserved block of call-endpoint ids, one per hardware-tree node id.
///
/// The block spans the whole `u32` node-id space above its base, so the
/// mapping is collision-free by construction. Every block is reserved to the
/// system account ([`crate::ipc::reserved_owner`]) because binding one of its
/// ids is authorised by a duty on one specific node: a squatter serving it
/// first would answer that node's clients with forgeries.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NodeEndpointBlock {
    base: u64,
}

impl NodeEndpointBlock {
    const SPAN: u64 = 1 << u32::BITS;

    /// Every block, so reserving them is one rule rather than a list to keep
    /// in step.
    pub const ALL: &'static [Self] = &[
        crate::driver::dmaengine::DMA_CONTROLLER_ENDPOINTS,
        crate::driver::clock::CLOCK_CONTROLLER_ENDPOINTS,
        crate::driver::codec::CODEC_ENDPOINTS,
        crate::driver::irqline::INTERRUPT_LINE_ENDPOINTS,
        crate::driver::i2c::I2C_CONTROLLER_ENDPOINTS,
        crate::driver::encoder::ENCODER_ENDPOINTS,
        crate::driver::audio_channel::AUDIO_CHANNEL_ENDPOINTS,
        crate::driver::net_channel::NET_CHANNEL_ENDPOINTS,
        crate::driver::thermal::THERMAL_SENSOR_ENDPOINTS,
        crate::driver::gpio::GPIO_HEADER_ENDPOINTS,
        crate::gpu::GPU_CHANNEL_ENDPOINTS,
        crate::gpu::GPU_STATS_ENDPOINTS,
        crate::driver::wlan_channel::WLAN_CHANNEL_ENDPOINTS,
        crate::driver::sdio::SDIO_CARD_ENDPOINTS,
    ];

    /// The blocks of device channels: each id is served by the driver loaded
    /// for the node it names, to the service or driver that uses the device.
    pub const DEVICE_CHANNELS: &'static [Self] = &[
        crate::driver::audio_channel::AUDIO_CHANNEL_ENDPOINTS,
        crate::driver::net_channel::NET_CHANNEL_ENDPOINTS,
        crate::driver::thermal::THERMAL_SENSOR_ENDPOINTS,
        crate::driver::gpio::GPIO_HEADER_ENDPOINTS,
        crate::gpu::GPU_CHANNEL_ENDPOINTS,
        crate::gpu::GPU_STATS_ENDPOINTS,
        crate::driver::wlan_channel::WLAN_CHANNEL_ENDPOINTS,
        crate::driver::sdio::SDIO_CARD_ENDPOINTS,
    ];

    /// The node whose device channel `id` is, or [`None`] for an id in no
    /// device-channel block.
    #[must_use]
    pub fn device_channel_node(id: u64) -> Option<u32> {
        Self::DEVICE_CHANNELS
            .iter()
            .find(|block| block.contains(id))
            .and_then(|block| block.node_of(id))
    }

    /// The block whose ids' two high bytes spell `tag`.
    pub(crate) const fn tagged(tag: [u8; 2]) -> Self {
        Self {
            base: u64::from_be_bytes([tag[0], tag[1], 0, 0, 0, 0, 0, 0]),
        }
    }

    /// The id reserved for the node whose hardware-tree id is `node_id`.
    #[must_use]
    pub fn endpoint(self, node_id: u32) -> u64 {
        self.base + u64::from(node_id)
    }

    /// Whether `id` lies in this block.
    #[must_use]
    pub const fn contains(self, id: u64) -> bool {
        id >= self.base && id - self.base < Self::SPAN
    }

    /// The node `id` is reserved for, or [`None`] for an id outside the
    /// block.
    #[must_use]
    pub fn node_of(self, id: u64) -> Option<u32> {
        id.checked_sub(self.base)
            .and_then(|offset| u32::try_from(offset).ok())
    }
}

/// CPU mapping policy for a linear framebuffer resource.
///
/// The platform discovery path reports the policy from the surface's actual
/// backing: emulated scan-out over ordinary coherent RAM is [`WriteBack`](Self::WriteBack),
/// while a CPU-written display aperture is [`WriteCombine`](Self::WriteCombine).
/// Drivers never guess from an address or a board name.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum FramebufferMemory {
    /// Ordinary coherent RAM, mapped with the architecture's normal
    /// write-back policy.
    WriteBack = 1,
    /// A write-mostly display aperture, mapped with the architecture's
    /// write-combining policy.
    WriteCombine = 2,
}

impl FramebufferMemory {
    const fn as_u8(self) -> u8 {
        self as u8
    }

    const fn from_u8(value: u8) -> Result<Self, Errno> {
        match value {
            1 => Ok(Self::WriteBack),
            2 => Ok(Self::WriteCombine),
            _ => Err(Errno::OutOfRange),
        }
    }
}

impl HwResourceKind {
    /// Every kind, in discriminant order.
    ///
    /// The generated C view of the hardware tree enumerates this rather than
    /// a hand-kept list, so a kind cannot reach the wire without a C
    /// spelling. Its density — index equals discriminant, and nothing
    /// follows the last entry — is asserted by this module's tests.
    pub const ALL: &'static [Self] = &[
        Self::Mmio,
        Self::Irq,
        Self::Port,
        Self::Dma,
        Self::BusWindow,
        Self::Endpoint,
        Self::Shared,
        Self::Framebuffer,
        Self::LinkAddress,
        Self::LinkDuty,
        Self::LinkRequest,
        Self::IommuStream,
        Self::IommuReserved,
        Self::Property,
        Self::IommuAlias,
        Self::IommuGroup,
        Self::MsiDoorbell,
        Self::Volume,
        Self::MemoryRegion,
        Self::Reset,
        Self::PowerDomain,
        Self::DmaContext,
        Self::IrqGate,
    ];

    /// Raw on-wire discriminant.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Inverse of [`Self::as_u16`]; `None` for an unknown discriminant.
    #[must_use]
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            0 => Some(Self::Mmio),
            1 => Some(Self::Irq),
            2 => Some(Self::Port),
            3 => Some(Self::Dma),
            4 => Some(Self::BusWindow),
            5 => Some(Self::Endpoint),
            6 => Some(Self::Shared),
            7 => Some(Self::Framebuffer),
            8 => Some(Self::LinkAddress),
            9 => Some(Self::LinkDuty),
            10 => Some(Self::LinkRequest),
            11 => Some(Self::IommuStream),
            12 => Some(Self::IommuReserved),
            13 => Some(Self::Property),
            14 => Some(Self::IommuAlias),
            15 => Some(Self::IommuGroup),
            16 => Some(Self::MsiDoorbell),
            17 => Some(Self::Volume),
            18 => Some(Self::MemoryRegion),
            19 => Some(Self::Reset),
            20 => Some(Self::PowerDomain),
            21 => Some(Self::DmaContext),
            22 => Some(Self::IrqGate),
            _ => None,
        }
    }

    /// Whether `mmio_map` maps a resource of this kind into its holder: a
    /// register, scan-out or bus window, or a device's memory region. The
    /// kernel's map, revocation and sweep paths all ask this one question.
    #[must_use]
    pub const fn is_window(self) -> bool {
        matches!(
            self,
            Self::Mmio | Self::BusWindow | Self::Framebuffer | Self::MemoryRegion
        )
    }

    /// The capability a driver must hold to use this resource (resources are
    /// capability-grant requests, never ambient handles), or [`None`] for a
    /// kind that names a discovered *fact* rather than a handle and so
    /// confers no authority at all.
    #[must_use]
    pub const fn required_capability(self) -> Option<CapabilityId> {
        Some(match self {
            // A register/framebuffer window (plain or geometry-carrying),
            // an x86 I/O port range, an outbound bus window and a device's
            // memory region are all mapped through the kernel's MMIO-map
            // facility.
            Self::Mmio | Self::Port | Self::BusWindow | Self::Framebuffer | Self::MemoryRegion => {
                CapabilityId::MMIO_MAP
            }
            Self::Irq => CapabilityId::IRQ_BIND,
            Self::Dma | Self::DmaContext => CapabilityId::MEM_DMA,
            // Submitting to a grant-restricted call endpoint is gated by the
            // generic per-endpoint call-IPC capability; the per-endpoint
            // grant (this resource, or a DMA request line naming its
            // controller) scopes it to one endpoint id.
            Self::Endpoint | Self::LinkRequest => CapabilityId::IPC_ENDPOINT,
            // Mapping a granted shared-memory region is gated by the generic
            // shared-memory capability; the per-region grant (this resource)
            // scopes it to one region id.
            Self::Shared => CapabilityId::SHM,
            // Read straight out of the record: no syscall resolves any of them
            // and holding one authorises nothing.
            Self::LinkAddress
            | Self::IommuStream
            | Self::IommuReserved
            | Self::Property
            | Self::IommuAlias
            | Self::IommuGroup
            | Self::MsiDoorbell
            | Self::Reset
            | Self::PowerDomain
            | Self::IrqGate => return None,
            // A bus-child or DMA-controller duty authorises binding a
            // reserved id, which is a privileged bind.
            Self::LinkDuty => CapabilityId::IPC_BIND_PRIVILEGED,
            // Serving a volume is gated by the class capability of every
            // user-space filesystem driver; the grant scopes it to one volume.
            Self::Volume => CapabilityId::FS_SERVE,
        })
    }
}

/// Device-tree `compatible` model name of a firmware/platform-programmed
/// linear scan-out surface (the FDT `simple-framebuffer` binding).
///
/// The single definition shared by the platform discovery that publishes
/// a boot display node carrying a [`HwResourceKind::Framebuffer`]
/// resource and the display-service driver's bind table
/// (`drivers/display/framebuffer`), so the emitted match key and the
/// driver's `BIND_KEYS` can never drift.
pub const SIMPLE_FRAMEBUFFER_COMPATIBLE: &[u8] = b"simple-framebuffer";

/// An [`Irq`](HwResourceKind::Irq)'s flag: [`HwResource::message_irq`].
pub const IRQ_MESSAGE: u32 = 1 << 0;

/// The two registers a device's interrupt is raised by
/// ([`HwResourceKind::IrqGate`]), each 32 bits wide and named by its physical
/// address inside one of the node's register windows: the device asserts its
/// line while they share a set bit.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct IrqGate {
    /// What the device may signal. Zero written here stops it.
    pub enables: u64,
    /// What the device has to signal.
    pub status: u64,
}

impl IrqGate {
    /// Bytes of each register.
    pub const REGISTER_LEN: u64 = 4;
}

/// An [`Irq`](HwResourceKind::Irq)'s flag: [`HwResource::edge_irq_at`].
pub const IRQ_EDGE: u32 = 1 << 1;

/// A message-raised line's entry when it names none: past every MSI-X table
/// entry.
const NO_MESSAGE_ENTRY: u64 = 1 << 16;

/// What the holder of a shared region's grant may do with the region
/// ([`HwResourceKind::Shared`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[repr(u32)]
pub enum ShareTerms {
    /// Map it, and pass it on, on any terms.
    Open = 0,
    /// Pass it on for a device alone, and map it nowhere itself: a display's
    /// own memory lent to a program, whose GPU draws in it.
    Lent = 1,
    /// Map it into a device whose traffic the kernel translates, and nothing
    /// else.
    Device = 2,
}

impl ShareTerms {
    /// Every one.
    pub const ALL: [Self; 3] = [Self::Open, Self::Lent, Self::Device];

    /// The wire value.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    /// Decode a wire value, `None` for anything but one of [`Self::ALL`].
    #[must_use]
    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Open),
            1 => Some(Self::Lent),
            2 => Some(Self::Device),
            _ => None,
        }
    }

    /// Whether a holder on these terms may map the region into its own memory.
    #[must_use]
    pub const fn maps(self) -> bool {
        matches!(self, Self::Open)
    }

    /// Whether one may map it into its device.
    #[must_use]
    pub const fn maps_into_device(self) -> bool {
        matches!(self, Self::Open | Self::Device)
    }

    /// Whether a holder on these terms may pass the region on, on `terms`.
    #[must_use]
    pub const fn passes(self, terms: Self) -> bool {
        match self {
            Self::Open => true,
            Self::Lent => matches!(terms, Self::Device),
            Self::Device => false,
        }
    }
}

/// One resource a hardware-tree node exposes, expressed as a
/// capability-grant request.
///
/// The matched driver receives only the capability named here, scoped to
/// the `base`/`len` region — never ambient authority over the whole
/// address space or interrupt namespace. The capability is carried
/// explicitly on the wire so a consumer never has to re-derive it.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HwResource {
    kind: u16,
    capability: u16,
    flags: u32,
    base: u64,
    len: u64,
    xlate: u64,
}

/// A plain DMA constraint's ceiling or extent, `0` declaring none, as the
/// bound it is.
const fn unbounded_as_max(bound: u64) -> u64 {
    if bound == 0 {
        u64::MAX
    } else {
        bound
    }
}

/// Returns `true` iff the half-open window `[child_base, child_base+child_len)`
/// lies wholly within `[parent_base, parent_base+parent_len)`.
///
/// Both ends are computed with checked arithmetic so a length that would
/// overflow the address space is refused (`false`) rather than wrapping into
/// a spuriously-contained range. A child of no length is contained only where
/// its base lies in the parent: one at the parent's end would name what follows
/// it, which is another's. Used by [`HwResource::covers`] for the
/// interval-containment kinds.
fn interval_contains(parent_base: u64, parent_len: u64, child_base: u64, child_len: u64) -> bool {
    let (Some(parent_end), Some(child_end)) = (
        parent_base.checked_add(parent_len),
        child_base.checked_add(child_len),
    ) else {
        return false;
    };
    (parent_base..parent_end).contains(&child_base) && child_end <= parent_end
}

/// The bus address of the CPU-physical range `[cpu, cpu + len)` through the
/// translated DMA window whose CPU side is `[top - extent, top)` and whose bus
/// side starts at `bus_base`, or [`None`] when the range does not lie wholly
/// inside the window or the bus address overflows.
///
/// The one definition of the window arithmetic, shared by the kernel's carve
/// and a controller translating a peripheral's FIFO.
#[must_use]
pub fn translate_dma_window(
    top: u64,
    extent: u64,
    bus_base: u64,
    cpu: u64,
    len: u64,
) -> Option<u64> {
    let cpu_base = top.checked_sub(extent)?;
    if !interval_contains(cpu_base, extent, cpu, len) {
        return None;
    }
    bus_base.checked_add(cpu - cpu_base)
}

/// The stream ids one DMA master is known by to one translation unit
/// ([`HwResourceKind::IommuStream`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct IommuStreams {
    unit: u32,
    first: u32,
    count: u32,
}

impl IommuStreams {
    /// `count` consecutive stream ids from `first`, through the unit at
    /// hardware-tree node `unit`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for no ids, or a range running past the
    /// last representable stream id.
    pub const fn new(unit: u32, first: u32, count: u32) -> Result<Self, Errno> {
        if count == 0 || first.checked_add(count - 1).is_none() {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(Self { unit, first, count })
    }

    /// The translation unit's hardware-tree node id.
    #[must_use]
    pub const fn unit(self) -> u32 {
        self.unit
    }

    /// The first stream id.
    #[must_use]
    pub const fn first(self) -> u32 {
        self.first
    }

    /// How many consecutive ids, at least one.
    #[must_use]
    pub const fn count(self) -> u32 {
        self.count
    }

    /// Whether `stream` is one of these ids.
    #[must_use]
    pub const fn contains(self, stream: u32) -> bool {
        stream >= self.first && stream - self.first < self.count
    }

    /// Whether every id of `other` is one of these, through the same unit.
    #[must_use]
    pub const fn covers(self, other: Self) -> bool {
        self.unit == other.unit
            && self.contains(other.first)
            && self.contains(other.first + (other.count - 1))
    }
}

/// What firmware lets a stream do in a window it keeps.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ReservedAccess {
    /// Read it.
    Read,
    /// Write it.
    Write,
    /// Read and write it.
    ReadWrite,
}

impl ReservedAccess {
    /// The resource flags spelling it.
    const fn flags(self) -> u32 {
        match self {
            Self::Read => 0b01,
            Self::Write => 0b10,
            Self::ReadWrite => 0b11,
        }
    }

    const fn from_flags(flags: u32) -> Option<Self> {
        match flags {
            0b01 => Some(Self::Read),
            0b10 => Some(Self::Write),
            0b11 => Some(Self::ReadWrite),
            _ => None,
        }
    }
}

/// A firmware reserved window: memory one stream keeps an identity mapping of
/// ([`HwResourceKind::IommuReserved`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct IommuReservedWindow {
    stream: u32,
    base: u64,
    len: u64,
    access: ReservedAccess,
}

impl IommuReservedWindow {
    /// Stream `stream` keeps reaching `[base, base + len)` at its own address
    /// for `access`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for an empty window, one that is not whole
    /// pages (a unit maps nothing finer), or one whose end overflows.
    pub const fn new(
        stream: u32,
        base: u64,
        len: u64,
        access: ReservedAccess,
    ) -> Result<Self, Errno> {
        let page = crate::memory::PAGE_SIZE as u64;
        if len == 0
            || !base.is_multiple_of(page)
            || !len.is_multiple_of(page)
            || base.checked_add(len).is_none()
        {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(Self {
            stream,
            base,
            len,
            access,
        })
    }

    /// What the stream may do there.
    #[must_use]
    pub const fn access(self) -> ReservedAccess {
        self.access
    }

    /// The stream the window is kept for.
    #[must_use]
    pub const fn stream(self) -> u32 {
        self.stream
    }

    /// The window's first byte.
    #[must_use]
    pub const fn base(self) -> u64 {
        self.base
    }

    /// The window's length in bytes, whole pages.
    #[must_use]
    pub const fn len(self) -> u64 {
        self.len
    }

    /// Always `false`: a window spans at least one page.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        false
    }
}

/// An isolation group on one translation unit ([`HwResourceKind::IommuGroup`]):
/// devices the fabric cannot keep apart — a requester id one bridge gives
/// them all, or peer-to-peer a port or multi-function device without ACS
/// passes below the unit.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct IommuGroup {
    unit: u32,
    id: u32,
}

impl IommuGroup {
    /// Group `id` on the unit at hardware-tree node `unit`.
    #[must_use]
    pub const fn new(unit: u32, id: u32) -> Self {
        Self { unit, id }
    }

    /// The translation unit's hardware-tree node id.
    #[must_use]
    pub const fn unit(self) -> u32 {
        self.unit
    }

    /// The group's id, unique on its unit.
    #[must_use]
    pub const fn id(self) -> u32 {
        self.id
    }
}

impl HwResource {
    /// Encoded size on the wire.
    pub const WIRE_LEN: usize = 32;

    const FRAMEBUFFER_FORMAT_MASK: u32 = 0x0000_00FF;
    const FRAMEBUFFER_MEMORY_MASK: u32 = 0x0000_FF00;
    const FRAMEBUFFER_MEMORY_SHIFT: u32 = 8;
    const FRAMEBUFFER_FLAGS_MASK: u32 =
        Self::FRAMEBUFFER_FORMAT_MASK | Self::FRAMEBUFFER_MEMORY_MASK;

    const DMA_CHANNELS_STATED: u32 = 1;

    /// A memory-mapped register/framebuffer window.
    #[must_use]
    pub fn mmio(base: u64, len: u64) -> Self {
        Self::new(HwResourceKind::Mmio, base, len, 0)
    }

    /// A memory-mapped register window carrying `name`, its entry in the
    /// node's `reg-names`, or [`None`] for a name that is empty, longer than
    /// [`WINDOW_NAME_MAX`] or holds a NUL.
    ///
    /// The name rides in [`translated_base`](Self::translated_base), which a
    /// plain register window leaves unused and which coverage does not
    /// compare, so a named window covers exactly what the unnamed one would.
    #[must_use]
    pub fn mmio_named(base: u64, len: u64, name: &[u8]) -> Option<Self> {
        if name.is_empty() || name.len() > WINDOW_NAME_MAX || name.contains(&0) {
            return None;
        }
        let mut packed = [0u8; WINDOW_NAME_MAX];
        packed[..name.len()].copy_from_slice(name);
        Some(Self::new_xlate(
            HwResourceKind::Mmio,
            base,
            len,
            0,
            u64::from_le_bytes(packed),
        ))
    }

    /// Whether `self` is the register window named `name`.
    #[must_use]
    pub fn is_window_named(&self, name: &[u8]) -> bool {
        self.kind() == Some(HwResourceKind::Mmio)
            && self.flags == 0
            && Self::mmio_named(self.base, self.len, name)
                .is_some_and(|named| named.xlate == self.xlate)
    }

    /// A memory-mapped register window carrying a consumer-interpreted
    /// `tag` and an auxiliary datum `aux`.
    ///
    /// Mapped exactly like [`mmio`](Self::mmio) — a driver names the
    /// window by its [`base`](Self::base) and the kernel maps it under
    /// `CAP_MMIO_MAP` — but it additionally carries two opaque fields the
    /// granting bus and the matched driver agree on, so a device that
    /// exposes several windows can hand them all to one driver without
    /// the driver re-reading the bus's configuration space:
    ///
    /// * `tag` (read back through [`flags`](Self::flags)) labels which
    ///   window this is. The modern virtio-PCI transport tags its four
    ///   config windows by `cfg_type`
    ///   ([`crate::driver::virtio_pci`]).
    /// * `aux` (read back through [`translated_base`](Self::translated_base),
    ///   which a plain register window does not otherwise use) carries one
    ///   window-specific 64-bit datum — for the virtio notify window, its
    ///   `notify_off_multiplier`.
    ///
    /// Both fields are opaque to the kernel and to the mapping path; only
    /// the emitting bus and the consuming driver interpret them, so this
    /// stays platform-neutral.
    #[must_use]
    pub fn mmio_tagged(base: u64, len: u64, tag: u32, aux: u64) -> Self {
        Self::new_xlate(HwResourceKind::Mmio, base, len, tag, aux)
    }

    /// An interrupt line (`line` number, `count` consecutive lines), the first
    /// entry of its node's list.
    #[must_use]
    pub fn irq(line: u64, count: u64) -> Self {
        Self::new(HwResourceKind::Irq, line, count, 0)
    }

    /// Interrupt `line`, raised by the message the device writes for its
    /// MSI-X table entry `entry` rather than a wire it holds: each interrupt
    /// is an edge of its own, with no device status to acknowledge.
    #[must_use]
    pub fn message_irq(line: u64, entry: u16) -> Self {
        Self::new_xlate(HwResourceKind::Irq, line, 1, IRQ_MESSAGE, u64::from(entry))
    }

    /// Whether this is an [`Irq`](HwResourceKind::Irq) raised by a message
    /// rather than a wire the device holds.
    #[must_use]
    pub fn is_message(&self) -> bool {
        self.kind() == Some(HwResourceKind::Irq) && self.flags & IRQ_MESSAGE != 0
    }

    /// The MSI-X table entry a message-raised [`Irq`](HwResourceKind::Irq)
    /// was routed through; [`None`] for a vector that names none
    /// ([`MsiAllocation::resource`]), a wired one, or any other kind.
    #[must_use]
    pub fn message_entry(&self) -> Option<u16> {
        if self.kind() != Some(HwResourceKind::Irq) || self.flags & IRQ_MESSAGE == 0 {
            return None;
        }
        u16::try_from(self.xlate).ok()
    }

    /// Interrupt `line`, entry `position` of its node's `interrupts` list.
    ///
    /// A binding names each of a node's interrupts by its place in the list,
    /// so the place travels with the line: two entries sharing one line stay
    /// two resources, and an entry the port could not represent shifts no
    /// other's place.
    #[must_use]
    pub fn irq_at(line: u64, position: u32) -> Self {
        Self::new_xlate(HwResourceKind::Irq, line, 1, 0, u64::from(position))
    }

    /// Interrupt `line`, entry `position` of its node's `interrupts` list,
    /// raised by edges: a pulse its controller must latch while the line is
    /// masked, so the line is programmed edge-triggered before it is first
    /// unmasked.
    #[must_use]
    pub fn edge_irq_at(line: u64, position: u32) -> Self {
        Self::new_xlate(HwResourceKind::Irq, line, 1, IRQ_EDGE, u64::from(position))
    }

    /// Whether an [`Irq`](HwResourceKind::Irq) is a wired line raised by edges.
    #[must_use]
    pub fn is_edge_triggered(&self) -> bool {
        self.kind() == Some(HwResourceKind::Irq) && self.flags & IRQ_EDGE != 0
    }

    /// Where an [`Irq`](HwResourceKind::Irq) sits in its node's `interrupts`
    /// list, or [`None`] for any other kind or a position no list could reach.
    #[must_use]
    pub fn interrupt_position(&self) -> Option<u32> {
        if self.kind() != Some(HwResourceKind::Irq) {
            return None;
        }
        u32::try_from(self.xlate).ok()
    }

    /// An x86 programmed-I/O port range.
    #[must_use]
    pub fn port(base: u64, count: u64) -> Self {
        Self::new(HwResourceKind::Port, base, count, 0)
    }

    /// A DMA capability requirement (`0`, `0` for "no constraint
    /// declared") of a master whose accesses are `coherence` with the CPU's
    /// caches.
    #[must_use]
    pub fn dma(addr_limit: u64, len: u64, coherence: DmaCoherence) -> Self {
        Self::new(HwResourceKind::Dma, addr_limit, len, coherence.flags())
    }

    /// A DMA capability requirement for an inbound bus viewport that
    /// carries an address translation: `addr_limit`/`len` are the
    /// CPU-side reachability constraint (the *exclusive* upper bound and
    /// extent a device behind the bridge may reach), and `bus_base` is
    /// the far-side (bus/PCIe-space) address the viewport starts at — the
    /// inbound counterpart of [`bus_window`](Self::bus_window). The
    /// motivating case is a PCIe root complex's inbound `dma-ranges`
    /// viewport: a bus driver programs the inbound
    /// BAR from `bus_base`/`len` while the kernel bounds device DMA by
    /// `addr_limit`. Recovered through
    /// [`translated_base`](Self::translated_base).
    #[must_use]
    pub fn dma_translated(
        addr_limit: u64,
        len: u64,
        bus_base: u64,
        coherence: DmaCoherence,
    ) -> Self {
        Self::new_xlate(
            HwResourceKind::Dma,
            addr_limit,
            len,
            Self::DMA_TRANSLATED | coherence.flags(),
            bus_base,
        )
    }

    /// The [`flags`](Self::flags) bit marking a [`Dma`](HwResourceKind::Dma)
    /// resource as a translated window from
    /// [`dma_translated`](Self::dma_translated): its `length` is the window's
    /// extent and its [`translated_base`](Self::translated_base) the bus
    /// address the window starts at, which may be `0`.
    pub const DMA_TRANSLATED: u32 = 1;

    /// The [`flags`](Self::flags) bit marking a [`Dma`](HwResourceKind::Dma)
    /// resource's master as [`DmaCoherence::Snooped`].
    pub const DMA_SNOOPED: u32 = 1 << 1;

    /// How the master of this [`Dma`](HwResourceKind::Dma) resource's
    /// accesses meet the CPU's caches, or [`None`] for any other kind.
    #[must_use]
    pub fn dma_coherence(&self) -> Option<DmaCoherence> {
        (self.kind() == Some(HwResourceKind::Dma)).then_some(
            if self.flags & Self::DMA_SNOOPED != 0 {
                DmaCoherence::Snooped
            } else {
                DmaCoherence::Unsnooped
            },
        )
    }

    /// Whether this is a translated [`Dma`](HwResourceKind::Dma) window
    /// rather than a plain addressing constraint.
    #[must_use]
    pub const fn is_translated_dma_window(&self) -> bool {
        self.kind == HwResourceKind::Dma.as_u16() && self.flags & Self::DMA_TRANSLATED != 0
    }

    /// Whether this [`Dma`](HwResourceKind::Dma) resource holds every block
    /// placed below its top: an untranslated constraint, or a translated
    /// window whose CPU side starts at the bottom of memory. The allocator
    /// places a block below a ceiling and above no floor, so a window that
    /// starts higher may not hold one.
    #[must_use]
    pub const fn dma_from_bottom_of_memory(&self) -> bool {
        self.kind == HwResourceKind::Dma.as_u16()
            && (self.flags & Self::DMA_TRANSLATED == 0 || self.base == self.len)
    }

    /// The bus address the CPU-physical range `[cpu, cpu + len)` has through
    /// this [`Dma`](HwResourceKind::Dma) window: through a translated one,
    /// where the window rebases it; through an untranslated one, which passes
    /// addresses through, the range's own where it ends below the window's
    /// limit or the window states none. [`None`] for any other kind, or a
    /// range the window does not wholly reach.
    #[must_use]
    pub fn dma_bus_address(&self, cpu: u64, len: u64) -> Option<u64> {
        if self.kind() != Some(HwResourceKind::Dma) {
            return None;
        }
        if self.is_translated_dma_window() {
            return translate_dma_window(self.base, self.len, self.xlate, cpu, len);
        }
        let end = cpu.checked_add(len)?;
        (self.base == 0 || end <= self.base).then_some(cpu)
    }

    /// An outbound bus address window: `cpu_base`..`cpu_base+len` on the
    /// CPU side, translated to `translated_base`..`translated_base+len`
    /// on the far (device/bus) side.
    #[must_use]
    pub fn bus_window(cpu_base: u64, len: u64, translated_base: u64) -> Self {
        Self::new_xlate(HwResourceKind::BusWindow, cpu_base, len, 0, translated_base)
    }

    /// A synchronous IPC call endpoint the holder may submit to (`id` is
    /// the grant-restricted call-endpoint id). The grant covers exactly the
    /// one endpoint: a host-controller driver mints it for itself when it
    /// creates the endpoint, forwards it onto the per-device node it emits,
    /// and the autoloaded class driver inherits it as its sole reach.
    #[must_use]
    pub fn endpoint(id: u64) -> Self {
        Self::new(HwResourceKind::Endpoint, id, 1, 0)
    }

    /// A cross-process shared-memory region the holder may map (`id` is the
    /// shared-region id). The grant covers exactly the one region: a
    /// host-controller driver mints it for itself when it creates the
    /// region, forwards it onto the per-device node it emits, and the
    /// autoloaded class driver inherits it as its sole reach.
    #[must_use]
    pub fn shared(id: u64) -> Self {
        Self::shared_on(id, ShareTerms::Open)
    }

    /// Shared region `id`, held on `terms`.
    #[must_use]
    pub fn shared_on(id: u64, terms: ShareTerms) -> Self {
        Self::new(HwResourceKind::Shared, id, 1, terms.as_u32())
    }

    /// What its holder may do with the shared region it names; `None` for any
    /// other kind, and on terms there are not.
    #[must_use]
    pub fn share_terms(&self) -> Option<ShareTerms> {
        (self.kind() == Some(HwResourceKind::Shared))
            .then(|| ShareTerms::from_u32(self.flags))
            .flatten()
    }

    /// The device's firmware-published link-layer address, packed into
    /// `base` with octet 0 in the least-significant byte — the fact a
    /// network-class node carries so its autoloaded driver programs the
    /// address printed on the board rather than inventing one
    /// ([`HwResourceKind::LinkAddress`]).
    #[must_use]
    pub fn link_address(octets: [u8; MAC_ADDRESS_LEN]) -> Self {
        let mut packed = [0u8; 8];
        packed[..MAC_ADDRESS_LEN].copy_from_slice(&octets);
        Self::new(
            HwResourceKind::LinkAddress,
            u64::from_le_bytes(packed),
            1,
            0,
        )
    }

    /// A link supplier's duty to serve its role's endpoint
    /// ([`HwResourceKind::LinkDuty`]).
    #[must_use]
    pub fn duty(duty: &LinkDuty) -> Self {
        let (flags, channels) = match duty.channels() {
            Some(mask) => (Self::DMA_CHANNELS_STATED, mask),
            None => (0, 0),
        };
        Self::new_xlate(
            HwResourceKind::LinkDuty,
            duty.endpoint(),
            1,
            flags,
            channels,
        )
    }

    /// The duty a [`HwResourceKind::LinkDuty`] resource carries.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, or [`Errno::BadMagic`] for a
    /// field the kind does not define: a capability other than the kind's
    /// own, a length other than one endpoint, an unknown flag, channels the
    /// flags say were never stated or stated for a role that has none, or an
    /// endpoint in no role's block.
    pub fn link_duty(&self) -> Result<LinkDuty, Errno> {
        if self.kind() != Some(HwResourceKind::LinkDuty) {
            return Err(Errno::OutOfRange);
        }
        let stated = self.flags == Self::DMA_CHANNELS_STATED;
        if self.capability != CapabilityId::IPC_BIND_PRIVILEGED.as_u16()
            || self.len != 1
            || !(stated || (self.flags == 0 && self.xlate == 0))
        {
            return Err(Errno::BadMagic);
        }
        LinkDuty::new(self.base, stated.then_some(self.xlate)).map_err(|_| Errno::BadMagic)
    }

    /// A consumer's right to call its supplier for one link
    /// ([`HwResourceKind::LinkRequest`]).
    #[must_use]
    pub fn request(line: &LinkRequest) -> Self {
        let [low, high] = line.selector_cells();
        Self::new_xlate(
            HwResourceKind::LinkRequest,
            line.endpoint(),
            u64::from_le_bytes(line.name_bytes()),
            u32::from(line.index()) | (u32::from(line.cell_count()) << 8),
            u64::from(low) | (u64::from(high) << 32),
        )
    }

    /// The link a [`HwResourceKind::LinkRequest`] resource carries.
    ///
    /// Only the canonical encoding [`Self::request`] produces decodes, so an
    /// accepted record re-encodes to exactly its own bytes — the record a
    /// supplier asks the kernel whether its caller holds.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, or [`Errno::BadMagic`] for a
    /// non-canonical field: a capability other than the kind's own, a flag
    /// outside the position and cell count, more than two cells, a set bit in
    /// an unused cell, a name that is not a NUL-free prefix of zero padding,
    /// or an endpoint in no role's block.
    pub fn link_request(&self) -> Result<LinkRequest, Errno> {
        if self.kind() != Some(HwResourceKind::LinkRequest) {
            return Err(Errno::OutOfRange);
        }
        let index = (self.flags & 0xFF) as u8;
        let cells = usize::from(((self.flags >> 8) & 0xFF) as u8);
        if self.capability != CapabilityId::IPC_ENDPOINT.as_u16()
            || self.flags >> 16 != 0
            || cells > LINK_SELECTOR_MAX_CELLS
        {
            return Err(Errno::BadMagic);
        }
        let specifier = [(self.xlate & 0xFFFF_FFFF) as u32, (self.xlate >> 32) as u32];
        if specifier[cells..].iter().any(|&cell| cell != 0) {
            return Err(Errno::BadMagic);
        }
        let name = self.len.to_le_bytes();
        let name_len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        if name[name_len..].iter().any(|&b| b != 0) {
            return Err(Errno::BadMagic);
        }
        LinkRequest::new(self.base, index, &specifier[..cells], &name[..name_len])
            .map_err(|_| Errno::BadMagic)
    }

    /// The fact that a node masters DMA through a translation unit as
    /// `streams` ([`HwResourceKind::IommuStream`]).
    #[must_use]
    pub fn iommu_stream(streams: IommuStreams) -> Self {
        Self::new_xlate(
            HwResourceKind::IommuStream,
            u64::from(streams.unit()),
            u64::from(streams.count()),
            0,
            u64::from(streams.first()),
        )
    }

    /// The stream ids a [`HwResourceKind::IommuStream`] resource carries.
    ///
    /// Only the canonical encoding [`Self::iommu_stream`] produces decodes.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, or [`Errno::BadMagic`] for a
    /// capability or flag the kind does not carry, or a unit, first id or
    /// count that does not fit a stream range.
    pub fn iommu_streams(&self) -> Result<IommuStreams, Errno> {
        self.stream_range(HwResourceKind::IommuStream)
    }

    /// The fact that the fabric also delivers a node's DMA as `streams`
    /// ([`HwResourceKind::IommuAlias`]).
    #[must_use]
    pub fn iommu_alias(streams: IommuStreams) -> Self {
        Self::new_xlate(
            HwResourceKind::IommuAlias,
            u64::from(streams.unit()),
            u64::from(streams.count()),
            0,
            u64::from(streams.first()),
        )
    }

    /// The stream ids a [`HwResourceKind::IommuAlias`] resource carries.
    ///
    /// # Errors
    ///
    /// As [`Self::iommu_streams`].
    pub fn iommu_aliases(&self) -> Result<IommuStreams, Errno> {
        self.stream_range(HwResourceKind::IommuAlias)
    }

    fn stream_range(&self, kind: HwResourceKind) -> Result<IommuStreams, Errno> {
        if self.kind() != Some(kind) {
            return Err(Errno::OutOfRange);
        }
        if self.capability != 0 || self.flags != 0 {
            return Err(Errno::BadMagic);
        }
        let (Ok(unit), Ok(first), Ok(count)) = (
            u32::try_from(self.base),
            u32::try_from(self.xlate),
            u32::try_from(self.len),
        ) else {
            return Err(Errno::BadMagic);
        };
        IommuStreams::new(unit, first, count).map_err(|_| Errno::BadMagic)
    }

    /// The fact that the node's device asserts its interrupt while `gate`'s
    /// registers share a set bit ([`HwResourceKind::IrqGate`]).
    #[must_use]
    pub fn irq_gate(gate: IrqGate) -> Self {
        Self::new_xlate(
            HwResourceKind::IrqGate,
            gate.enables,
            IrqGate::REGISTER_LEN,
            0,
            gate.status,
        )
    }

    /// The registers a [`HwResourceKind::IrqGate`] resource states.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, and [`Errno::BadMagic`] for
    /// registers that are not two aligned 32-bit ones, or a resource carrying
    /// what its kind defines no use for.
    pub fn gate(&self) -> Result<IrqGate, Errno> {
        if self.kind() != Some(HwResourceKind::IrqGate) {
            return Err(Errno::OutOfRange);
        }
        if self.capability != 0
            || self.flags != 0
            || self.len != IrqGate::REGISTER_LEN
            || self.base == self.xlate
            || !self.base.is_multiple_of(IrqGate::REGISTER_LEN)
            || !self.xlate.is_multiple_of(IrqGate::REGISTER_LEN)
        {
            return Err(Errno::BadMagic);
        }
        Ok(IrqGate {
            enables: self.base,
            status: self.xlate,
        })
    }

    /// The fact that a node's reset is `index` of node `provider`
    /// ([`HwResourceKind::Reset`]).
    #[must_use]
    pub fn reset(provider: u32, index: u32) -> Self {
        Self::new_xlate(
            HwResourceKind::Reset,
            u64::from(provider),
            1,
            0,
            u64::from(index),
        )
    }

    /// The provider and index a [`HwResourceKind::Reset`] resource names.
    ///
    /// # Errors
    ///
    /// As [`Self::iommu_group`], for its own kind.
    pub fn reset_provider(&self) -> Result<(u32, u32), Errno> {
        self.provided(HwResourceKind::Reset)
    }

    /// The fact that a node's power domain is `index` of node `provider`
    /// ([`HwResourceKind::PowerDomain`]).
    #[must_use]
    pub fn power_domain(provider: u32, index: u32) -> Self {
        Self::new_xlate(
            HwResourceKind::PowerDomain,
            u64::from(provider),
            1,
            0,
            u64::from(index),
        )
    }

    /// The provider and index a [`HwResourceKind::PowerDomain`] resource
    /// names.
    ///
    /// # Errors
    ///
    /// As [`Self::iommu_group`], for its own kind.
    pub fn power_domain_provider(&self) -> Result<(u32, u32), Errno> {
        self.provided(HwResourceKind::PowerDomain)
    }

    fn provided(&self, kind: HwResourceKind) -> Result<(u32, u32), Errno> {
        if self.kind() != Some(kind) {
            return Err(Errno::OutOfRange);
        }
        if self.capability != 0 || self.flags != 0 || self.len != 1 {
            return Err(Errno::BadMagic);
        }
        match (u32::try_from(self.base), u32::try_from(self.xlate)) {
            (Ok(provider), Ok(index)) => Ok((provider, index)),
            _ => Err(Errno::BadMagic),
        }
    }

    /// A context of the holder's device's DMA: id `context` among its owner's,
    /// made from the `Dma` grant `grant`, its making having charged `bytes`
    /// ([`HwResourceKind::DmaContext`]).
    #[must_use]
    pub fn dma_context_grant(context: u32, grant: u64, bytes: u64) -> Self {
        Self::new_xlate(
            HwResourceKind::DmaContext,
            u64::from(context),
            bytes,
            0,
            grant,
        )
    }

    /// The id, `Dma` grant and charged bytes a [`HwResourceKind::DmaContext`]
    /// resource names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, or [`Errno::BadMagic`] for
    /// flags it does not carry or an id past 32 bits.
    pub fn dma_context(&self) -> Result<(u32, u64, u64), Errno> {
        if self.kind() != Some(HwResourceKind::DmaContext) {
            return Err(Errno::OutOfRange);
        }
        if self.flags != 0 {
            return Err(Errno::BadMagic);
        }
        let context = u32::try_from(self.base).map_err(|_| Errno::BadMagic)?;
        Ok((context, self.xlate, self.len))
    }

    /// The fact that a node belongs to isolation group `group`
    /// ([`HwResourceKind::IommuGroup`]).
    #[must_use]
    pub fn iommu_group_member(group: IommuGroup) -> Self {
        Self::new_xlate(
            HwResourceKind::IommuGroup,
            u64::from(group.unit()),
            1,
            0,
            u64::from(group.id()),
        )
    }

    /// The group a [`HwResourceKind::IommuGroup`] resource names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, or [`Errno::BadMagic`] for a
    /// capability, flag or length the kind does not carry, or a unit or group
    /// id past 32 bits.
    pub fn iommu_group(&self) -> Result<IommuGroup, Errno> {
        self.provided(HwResourceKind::IommuGroup)
            .map(|(unit, id)| IommuGroup::new(unit, id))
    }

    /// The volume `id` the holder serves ([`HwResourceKind::Volume`]).
    #[must_use]
    pub fn volume(id: u64) -> Self {
        Self::new(HwResourceKind::Volume, id, 1, 0)
    }

    /// The served-volume id a [`HwResourceKind::Volume`] resource names, or
    /// [`None`] for another kind or one [`Self::volume`] would not make.
    #[must_use]
    pub fn volume_id(&self) -> Option<u64> {
        (self.kind() == Some(HwResourceKind::Volume)
            && self.len == 1
            && self.flags == 0
            && self.xlate == 0)
            .then_some(self.base)
    }

    /// The memory region `id` a device shares with its driver over
    /// `[base, base + len)` ([`HwResourceKind::MemoryRegion`]).
    #[must_use]
    pub fn memory_region(base: u64, len: u64, id: u8) -> Self {
        Self::new_xlate(HwResourceKind::MemoryRegion, base, len, 0, u64::from(id))
    }

    /// The id among its device's regions of a
    /// [`HwResourceKind::MemoryRegion`], or [`None`] for another kind or one
    /// [`Self::memory_region`] would not make.
    #[must_use]
    pub fn memory_region_id(&self) -> Option<u8> {
        if self.kind() != Some(HwResourceKind::MemoryRegion) || self.flags != 0 || self.len == 0 {
            return None;
        }
        self.base.checked_add(self.len)?;
        u8::try_from(self.xlate).ok()
    }

    /// The fact that a node's interrupt messages are written to the doorbell
    /// `[base, base + len)` ([`HwResourceKind::MsiDoorbell`]).
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a window that is empty, not whole
    /// pages (a unit maps nothing finer), or whose end overflows.
    pub fn msi_doorbell(base: u64, len: u64) -> Result<Self, Errno> {
        let page = crate::memory::PAGE_SIZE as u64;
        if len == 0
            || !base.is_multiple_of(page)
            || !len.is_multiple_of(page)
            || base.checked_add(len).is_none()
        {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(Self::new_xlate(
            HwResourceKind::MsiDoorbell,
            base,
            len,
            0,
            0,
        ))
    }

    /// The doorbell window a [`HwResourceKind::MsiDoorbell`] resource carries.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, or [`Errno::BadMagic`] for a
    /// capability, flag or translation the kind does not carry, or a window
    /// [`Self::msi_doorbell`] would not make.
    pub fn doorbell_window(&self) -> Result<core::ops::Range<u64>, Errno> {
        if self.kind() != Some(HwResourceKind::MsiDoorbell) {
            return Err(Errno::OutOfRange);
        }
        if self.capability != 0 || self.flags != 0 || self.xlate != 0 {
            return Err(Errno::BadMagic);
        }
        Self::msi_doorbell(self.base, self.len).map_err(|_| Errno::BadMagic)?;
        Ok(self.base..self.base + self.len)
    }

    /// A firmware reserved window on a translation unit
    /// ([`HwResourceKind::IommuReserved`]).
    #[must_use]
    pub fn iommu_reserved_window(window: IommuReservedWindow) -> Self {
        Self::new_xlate(
            HwResourceKind::IommuReserved,
            window.base(),
            window.len(),
            window.access().flags(),
            u64::from(window.stream()),
        )
    }

    /// The window a [`HwResourceKind::IommuReserved`] resource carries.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, or [`Errno::BadMagic`] for a
    /// capability the kind does not carry, flags naming no access, a stream id
    /// that does not fit, or a window that is not whole pages.
    pub fn iommu_reserved(&self) -> Result<IommuReservedWindow, Errno> {
        if self.kind() != Some(HwResourceKind::IommuReserved) {
            return Err(Errno::OutOfRange);
        }
        let access = ReservedAccess::from_flags(self.flags).ok_or(Errno::BadMagic)?;
        if self.capability != 0 {
            return Err(Errno::BadMagic);
        }
        let stream = u32::try_from(self.xlate).map_err(|_| Errno::BadMagic)?;
        IommuReservedWindow::new(stream, self.base, self.len, access).map_err(|_| Errno::BadMagic)
    }

    /// A [`HwResourceKind::Property`] stating `value` for `key`.
    #[must_use]
    pub fn property(key: HwProperty, value: u64) -> Self {
        Self::new_xlate(
            HwResourceKind::Property,
            u64::from(key.as_u32()),
            1,
            0,
            value,
        )
    }

    /// The key and value a [`HwResourceKind::Property`] resource carries.
    ///
    /// Only the canonical encoding [`Self::property`] produces decodes.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for another kind, or [`Errno::BadMagic`] for a
    /// capability, flag or length the kind does not carry, or an unknown key.
    pub fn property_value(&self) -> Result<(HwProperty, u64), Errno> {
        if self.kind() != Some(HwResourceKind::Property) {
            return Err(Errno::OutOfRange);
        }
        if self.capability != 0 || self.flags != 0 || self.len != 1 {
            return Err(Errno::BadMagic);
        }
        let key = u32::try_from(self.base)
            .ok()
            .and_then(HwProperty::from_u32)
            .ok_or(Errno::BadMagic)?;
        Ok((key, self.xlate))
    }

    /// The fact that a block unit's medium is `medium`
    /// ([`HwProperty::BlockMedium`]): its record ([`BlkMedium::encode`]) read
    /// as a little-endian word.
    #[must_use]
    pub fn block_medium(medium: BlkMedium) -> Self {
        Self::property(
            HwProperty::BlockMedium,
            u64::from_le_bytes(BlkMedium::encode(Some(medium))),
        )
    }

    /// The fact that the sensor's raw readings convert by `calibration`
    /// ([`HwProperty::ThermalCalibration`]).
    #[must_use]
    pub fn thermal_calibration(calibration: ThermalCalibration) -> Self {
        Self::property(HwProperty::ThermalCalibration, calibration.to_word())
    }

    /// The fact that `rail` selects the device's I/O voltage
    /// ([`HwProperty::IoRail`]).
    #[must_use]
    pub fn io_rail(rail: IoRail) -> Self {
        Self::property(HwProperty::IoRail, rail.to_word())
    }

    /// The fact that `rail` switches the device's power
    /// ([`HwProperty::PowerRail`]), or [`None`] for a delay past what the
    /// record carries.
    #[must_use]
    pub fn power_rail(rail: PowerRail) -> Option<Self> {
        Some(Self::property(HwProperty::PowerRail, rail.to_word()?))
    }

    /// The fact that entry `index` of the node's `clocks` is a fixed clock
    /// running at `hz` ([`HwProperty::FixedClockRate`]), or [`None`] for a
    /// rate past what the record carries.
    #[must_use]
    pub fn fixed_clock_rate(index: u8, hz: u64) -> Option<Self> {
        (hz >> FIXED_CLOCK_RATE_BITS == 0).then(|| {
            Self::property(
                HwProperty::FixedClockRate,
                hz | (u64::from(index) << FIXED_CLOCK_RATE_BITS),
            )
        })
    }

    /// The `clocks` entry and rate a [`HwProperty::FixedClockRate`] fact
    /// states, or [`None`] for any other resource or a value no
    /// [`Self::fixed_clock_rate`] produces.
    #[must_use]
    pub fn fixed_clock(&self) -> Option<(u8, u64)> {
        let (HwProperty::FixedClockRate, value) = self.property_value().ok()? else {
            return None;
        };
        let index = u8::try_from(value >> FIXED_CLOCK_RATE_BITS).ok()?;
        Some((index, value & ((1 << FIXED_CLOCK_RATE_BITS) - 1)))
    }

    /// The link-layer address a [`HwResourceKind::LinkAddress`] resource
    /// carries, or [`None`] for any other kind or an address no one
    /// interface has.
    ///
    /// The all-zero address encodes "the emitter reported none", and a group
    /// address is no station's: either is refused rather than handed to a
    /// driver that would program it into a MAC (fail closed).
    #[must_use]
    pub fn link_address_octets(&self) -> Option<[u8; MAC_ADDRESS_LEN]> {
        if self.kind() != Some(HwResourceKind::LinkAddress) {
            return None;
        }
        let mut octets = [0u8; MAC_ADDRESS_LEN];
        octets.copy_from_slice(&self.base.to_le_bytes()[..MAC_ADDRESS_LEN]);
        MacAddress::new(octets).is_individual().then_some(octets)
    }

    /// A linear scan-out surface at CPU-physical `base`, programmed with
    /// `mode` — the geometry-carrying window a display-class node
    /// publishes so its autoloaded driver can map and drive the surface
    /// (`plans/DISPLAY.md` D7b).
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] if `mode` is degenerate: a zero
    /// extent, a stride that cannot hold one scanline of `mode.format`
    /// pixels, or a surface length that overflows.
    pub fn framebuffer(
        base: u64,
        mode: &DisplayMode,
        memory: FramebufferMemory,
    ) -> Result<Self, Errno> {
        if mode.width_px == 0 || mode.height_px == 0 {
            return Err(Errno::LengthOutOfRange);
        }
        let min_stride = u64::from(mode.width_px) * u64::from(mode.format.bytes_per_pixel());
        if u64::from(mode.stride_bytes) < min_stride {
            return Err(Errno::LengthOutOfRange);
        }
        let len = mode.len_bytes();
        let xlate = u64::from(mode.width_px) | (u64::from(mode.height_px) << 32);
        let flags = u32::from(mode.format.as_u8())
            | (u32::from(memory.as_u8()) << Self::FRAMEBUFFER_MEMORY_SHIFT);
        Ok(Self::new_xlate(
            HwResourceKind::Framebuffer,
            base,
            len,
            flags,
            xlate,
        ))
    }

    /// Recover the CPU mapping policy carried by a framebuffer resource.
    ///
    /// # Errors
    ///
    /// * [`Errno::OutOfRange`] — not a framebuffer resource, or the policy
    ///   discriminant is unknown.
    /// * [`Errno::BadMagic`] — reserved framebuffer flag bits are set.
    pub fn framebuffer_memory(&self) -> Result<FramebufferMemory, Errno> {
        if self.kind() != Some(HwResourceKind::Framebuffer) {
            return Err(Errno::OutOfRange);
        }
        if self.flags & !Self::FRAMEBUFFER_FLAGS_MASK != 0 {
            return Err(Errno::BadMagic);
        }
        let encoded =
            ((self.flags & Self::FRAMEBUFFER_MEMORY_MASK) >> Self::FRAMEBUFFER_MEMORY_SHIFT) as u8;
        FramebufferMemory::from_u8(encoded)
    }

    /// Recover the [`DisplayMode`] a [`Framebuffer`](HwResourceKind::Framebuffer)
    /// resource carries, validating every field — the one decode a
    /// display driver builds its surface from, so a corrupt or hostile
    /// node can never yield a geometry that escapes the window.
    ///
    /// # Errors
    ///
    /// * [`Errno::OutOfRange`] — not a framebuffer resource, or an
    ///   unknown pixel format.
    /// * [`Errno::BadMagic`] — reserved format bits set (wire
    ///   corruption).
    /// * [`Errno::LengthOutOfRange`] — a zero extent, a length that is
    ///   not an exact multiple of the height, a stride that overflows
    ///   `u32` or cannot hold one scanline.
    pub fn framebuffer_mode(&self) -> Result<DisplayMode, Errno> {
        if self.kind() != Some(HwResourceKind::Framebuffer) {
            return Err(Errno::OutOfRange);
        }
        if self.flags & !Self::FRAMEBUFFER_FLAGS_MASK != 0 {
            return Err(Errno::BadMagic);
        }
        self.framebuffer_memory()?;
        let format = DisplayFormat::from_u8((self.flags & Self::FRAMEBUFFER_FORMAT_MASK) as u8)?;
        // `xlate` packs the width into its low half and the height into its high.
        let width_px = (self.xlate & 0xFFFF_FFFF) as u32;
        let height_px = (self.xlate >> 32) as u32;
        if width_px == 0 || height_px == 0 {
            return Err(Errno::LengthOutOfRange);
        }
        if !self.len.is_multiple_of(u64::from(height_px)) {
            return Err(Errno::LengthOutOfRange);
        }
        let stride = self.len / u64::from(height_px);
        let stride_bytes = u32::try_from(stride).map_err(|_| Errno::LengthOutOfRange)?;
        let min_stride = u64::from(width_px) * u64::from(format.bytes_per_pixel());
        if u64::from(stride_bytes) < min_stride {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(DisplayMode {
            width_px,
            height_px,
            stride_bytes,
            format,
        })
    }

    fn new(kind: HwResourceKind, base: u64, len: u64, flags: u32) -> Self {
        Self::new_xlate(kind, base, len, flags, 0)
    }

    fn new_xlate(kind: HwResourceKind, base: u64, len: u64, flags: u32, xlate: u64) -> Self {
        Self {
            kind: kind.as_u16(),
            // Capability ids are assigned from `1`, so `0` names none: the
            // encoding for a resource that confers no authority.
            capability: match kind.required_capability() {
                Some(id) => id.as_u16(),
                None => 0,
            },
            flags,
            base,
            len,
            xlate,
        }
    }

    /// The kind of resource, or [`None`] if the wire discriminant is
    /// unknown.
    #[must_use]
    pub fn kind(&self) -> Option<HwResourceKind> {
        HwResourceKind::from_u16(self.kind)
    }

    /// The capability a driver must hold to use this resource, or [`None`]
    /// when it names a discovered fact that confers no authority (capability
    /// ids are assigned from `1`, so the stored `0` names none).
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if the stored capability id is out of range.
    pub fn required_capability(&self) -> Result<Option<CapabilityId>, Errno> {
        if self.capability == 0 {
            return Ok(None);
        }
        CapabilityId::from_raw(self.capability).map(Some)
    }

    /// Resource base: the MMIO/port base address, or the first IRQ line.
    #[must_use]
    pub const fn base(&self) -> u64 {
        self.base
    }

    /// Resource length: the window size in bytes, the port/IRQ count, or
    /// the DMA addressing constraint.
    #[must_use]
    pub const fn length(&self) -> u64 {
        self.len
    }

    /// Whether `[base, base + len)` lies wholly inside `[base, base +
    /// length)` of this resource, whatever its kind; an end that overflows
    /// is never inside.
    #[must_use]
    pub fn spans(&self, base: u64, len: u64) -> bool {
        interval_contains(self.base, self.len, base, len)
    }

    /// Per-resource flags: [`Self::DMA_TRANSLATED`] and [`Self::DMA_SNOOPED`]
    /// on a DMA window, and the kind's own bits on a duty or request record.
    #[must_use]
    pub const fn flags(&self) -> u32 {
        self.flags
    }

    /// Far-side (translated) base of a window that carries a CPU↔bus
    /// address translation: the bus/device-side address `base` maps to.
    /// Set for a [`BusWindow`](HwResourceKind::BusWindow) (outbound) and
    /// for an inbound [`Dma`](HwResourceKind::Dma) viewport built with
    /// [`dma_translated`](Self::dma_translated), where `0` is a real bus
    /// address ([`Self::is_translated_dma_window`] tells the two apart); `0`
    /// for a plain register/port window or an untranslated DMA constraint.
    #[must_use]
    pub const fn translated_base(&self) -> u64 {
        self.xlate
    }

    /// The device-visible base address by which a driver names this
    /// resource when mapping it as a register window, or [`None`] if the
    /// resource is not a mappable register window.
    ///
    /// A plain [`Mmio`](HwResourceKind::Mmio) window lives in CPU/identity
    /// space, so it is named by its [`base`](Self::base). A
    /// [`BusWindow`](HwResourceKind::BusWindow) is addressed in outbound
    /// bus space, so it is named by its far-side
    /// [`translated_base`](Self::translated_base) — the bridge's bus→CPU
    /// translation is applied by the mapper, not the driver. Every other kind (a DMA constraint, an IRQ line, a port
    /// range) is not a mappable register window and yields [`None`].
    ///
    /// This is the single definition of "which address names this
    /// resource's register window": both
    /// [`sole_register_window`](crate::driver::sole_register_window) and a
    /// concrete driver's resource derivation build on it rather than
    /// re-deciding `base` vs `translated_base` per device class.
    #[must_use]
    pub fn register_window_base(&self) -> Option<u64> {
        match self.kind() {
            Some(HwResourceKind::Mmio | HwResourceKind::Framebuffer) => Some(self.base),
            Some(HwResourceKind::BusWindow) => Some(self.xlate),
            _ => None,
        }
    }

    /// Returns `true` iff `self` — a device-resource grant the emitter
    /// already holds — fully covers `child`, a resource that an emitted
    /// hardware-tree node requests.
    ///
    /// This is the security spine of recursive, user-space hardware
    /// discovery: the `hw_emit_node` syscall
    /// admits a published child node **only** when every resource it
    /// requests is covered by one of the emitting bus driver's own grants,
    /// so an autoloaded child driver can never be minted more authority than
    /// the driver that discovered it (no ambient authority). It is defined
    /// once here, beside the
    /// type whose semantics it depends on, so the kernel
    /// never re-decides per-kind containment.
    ///
    /// Coverage requires identical `flags` between like kinds (and the
    /// blank flags of a plain window when one is re-described, below),
    /// and — for two pairings — allows a cross-kind step. Beyond that the
    /// rule follows each kind's meaning:
    ///
    /// * [`Mmio`](HwResourceKind::Mmio), [`Port`](HwResourceKind::Port), and
    ///   [`Irq`](HwResourceKind::Irq) are untranslated `[base, base+len)`
    ///   windows / line ranges: the child interval must lie wholly within
    ///   the parent's (checked arithmetic — a length overflow is refused,
    ///   never wrapped).
    /// * [`BusWindow`](HwResourceKind::BusWindow) is a translated outbound
    ///   window: a child `BusWindow` sub-window's CPU-side interval must lie
    ///   within the parent's **and** carry the identical CPU↔bus translation
    ///   delta, so it keeps the parent's addressing exactly and cannot
    ///   re-point the far side elsewhere.
    /// * **`BusWindow` parent → `Mmio` child** is the one cross-kind pairing,
    ///   and the central case of recursive PCI(e) discovery: a host bridge holds its outbound window as a `BusWindow`
    ///   grant and authorises *every* CPU access within its CPU-side
    ///   `[base, base+len)` interval. When the bridge driver enumerates a
    ///   device behind it, that device's register BAR has already been
    ///   resolved to a CPU-physical [`Mmio`](HwResourceKind::Mmio) window
    ///   inside that interval, so the bridge legitimately grants it to the
    ///   child. Coverage is exactly CPU-side containment of the child window
    ///   in the parent's — never wider (no ambient
    ///   authority): the child receives a window the bridge already owns.
    /// * [`Dma`](HwResourceKind::Dma) is an addressing *constraint* (an
    ///   exclusive address ceiling `base` and an extent `len`), not a mapped
    ///   window: the child may be no more permissive — no higher ceiling, no
    ///   larger extent, a `0` declaring none being the widest of either. A
    ///   translated window's child must also lie within its
    ///   CPU side, `[base - len, base)`, with the identical CPU↔bus offset.
    /// * [`Endpoint`](HwResourceKind::Endpoint) and
    ///   [`Shared`](HwResourceKind::Shared) name one thing by its id, whatever
    ///   the id beside it names, so each covers only itself, and a region only
    ///   on terms its holder's pass on ([`ShareTerms::passes`]).
    /// * [`DmaController`](HwResourceKind::LinkDuty) and
    ///   [`DmaRequest`](HwResourceKind::LinkRequest) cover only themselves,
    ///   and a request line also covers an [`Endpoint`](HwResourceKind::Endpoint)
    ///   naming its controller: calling it, never binding it.
    /// * [`IommuStream`](HwResourceKind::IommuStream) and
    ///   [`IommuAlias`](HwResourceKind::IommuAlias) each cover a sub-range of
    ///   their own streams through the same unit, never one of the other kind:
    ///   an alias names no function, so it can never become a function's own
    ///   stream. An [`IommuReserved`](HwResourceKind::IommuReserved) window and
    ///   an [`IommuGroup`](HwResourceKind::IommuGroup) cover only themselves, so
    ///   a child for the same device stays in its parent's group.
    #[must_use]
    pub fn covers(&self, child: &HwResource) -> bool {
        let (Some(parent_kind), Some(child_kind)) = (self.kind(), child.kind()) else {
            // An undecodable discriminant on either side fails closed.
            return false;
        };
        // Like kinds must carry identical flags, but for a region's, which are
        // its terms; the cross-kind arms state their own flag rule (a per-kind
        // field is only comparable within its kind).
        if parent_kind == child_kind
            && parent_kind != HwResourceKind::Shared
            && self.flags != child.flags
        {
            return false;
        }
        match (parent_kind, child_kind) {
            (HwResourceKind::Dma, HwResourceKind::Dma) if self.is_translated_dma_window() => {
                // The CPU side is `[base - len, base)`: the child must sit inside
                // it and keep its CPU↔bus offset, or it re-points the device.
                let (Some(parent_start), Some(child_start)) = (
                    self.base.checked_sub(self.len),
                    child.base.checked_sub(child.len),
                ) else {
                    return false;
                };
                self.xlate.wrapping_sub(parent_start) == child.xlate.wrapping_sub(child_start)
                    && interval_contains(parent_start, self.len, child_start, child.len)
            }
            (HwResourceKind::Dma, HwResourceKind::Dma) => {
                self.xlate == child.xlate
                    && unbounded_as_max(child.base) <= unbounded_as_max(self.base)
                    && unbounded_as_max(child.len) <= unbounded_as_max(self.len)
            }
            (HwResourceKind::BusWindow, HwResourceKind::BusWindow) => {
                // The CPU↔bus translation delta must match exactly so the
                // contained sub-window maps to the contained far-side range.
                self.xlate.wrapping_sub(self.base) == child.xlate.wrapping_sub(child.base)
                    && interval_contains(self.base, self.len, child.base, child.len)
            }
            (HwResourceKind::BusWindow, HwResourceKind::Mmio) => {
                // A host bridge's outbound window covers a child register BAR
                // resolved to a CPU-physical window inside it (PCI(e)
                // discovery): pure CPU-side containment, no wider; both are
                // flagless windows.
                self.flags == child.flags
                    && interval_contains(self.base, self.len, child.base, child.len)
            }
            (HwResourceKind::Mmio, HwResourceKind::Mmio)
            | (HwResourceKind::Port, HwResourceKind::Port)
            | (HwResourceKind::Irq, HwResourceKind::Irq) => {
                interval_contains(self.base, self.len, child.base, child.len)
            }
            (HwResourceKind::Endpoint, HwResourceKind::Endpoint) => {
                self.base == child.base && self.len == child.len
            }
            (HwResourceKind::Shared, HwResourceKind::Shared) => {
                let passed = self.share_terms().zip(child.share_terms());
                self.base == child.base
                    && self.len == child.len
                    && passed.is_some_and(|(held, wanted)| held.passes(wanted))
            }
            (HwResourceKind::Framebuffer, HwResourceKind::Framebuffer) => {
                // A scan-out surface is granted whole, geometry and all:
                // the flags (format) already matched above, and the packed
                // geometry plus the exact window must too — a child cannot
                // reinterpret the parent's surface with a different shape.
                self.xlate == child.xlate && self.base == child.base && self.len == child.len
            }
            (HwResourceKind::Mmio, HwResourceKind::Framebuffer) => {
                // An emitter holding a plain (flagless) window over the
                // surface's memory may publish it as a geometry-carrying
                // scan-out node (the display bring-up path): pure CPU-side
                // containment — the geometry adds description, never reach.
                self.flags == 0 && interval_contains(self.base, self.len, child.base, child.len)
            }
            (HwResourceKind::LinkDuty, HwResourceKind::LinkDuty)
            | (HwResourceKind::LinkRequest, HwResourceKind::LinkRequest) => {
                // Granted whole: another mask or another request line is a
                // different authority, never a part of this one.
                self.base == child.base && self.len == child.len && self.xlate == child.xlate
            }
            (HwResourceKind::LinkRequest, HwResourceKind::Endpoint) => {
                child.flags == 0 && interval_contains(self.base, 1, child.base, child.len)
            }
            (HwResourceKind::IommuStream, HwResourceKind::IommuStream)
            | (HwResourceKind::IommuAlias, HwResourceKind::IommuAlias) => {
                // A driver may name its own streams on a node for the same
                // device, never a neighbour's: another device's stream would
                // put that device's DMA in this driver's domain.
                match (
                    self.stream_range(parent_kind),
                    child.stream_range(child_kind),
                ) {
                    (Ok(parent), Ok(child)) => parent.covers(child),
                    _ => false,
                }
            }
            (HwResourceKind::Volume, HwResourceKind::Volume) => {
                // Granted whole: another id is another volume.
                self.base == child.base && self.len == child.len && self.xlate == child.xlate
            }
            (HwResourceKind::IommuGroup, HwResourceKind::IommuGroup) => {
                self.iommu_group().is_ok() && self.iommu_group() == child.iommu_group()
            }
            (HwResourceKind::IommuReserved, HwResourceKind::IommuReserved) => {
                self.iommu_reserved().is_ok()
                    && self.base == child.base
                    && self.len == child.len
                    && self.xlate == child.xlate
            }
            // Every other kind pairing fails closed.
            _ => false,
        }
    }

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u16(&mut out, 0, self.kind);
        put_u16(&mut out, 2, self.capability);
        put_u32(&mut out, 4, self.flags);
        put_u64(&mut out, 8, self.base);
        put_u64(&mut out, 16, self.len);
        put_u64(&mut out, 24, self.xlate);
        out
    }

    /// Decode from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] if the slice is short, or
    /// [`Errno::OutOfRange`] for an unknown [`HwResourceKind`] or an
    /// out-of-range capability id.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let kind = read_u16(bytes, 0);
        if HwResourceKind::from_u16(kind).is_none() {
            return Err(Errno::OutOfRange);
        }
        let capability = read_u16(bytes, 2);
        CapabilityId::from_raw(capability)?;
        Ok(Self {
            kind,
            capability,
            flags: read_u32(bytes, 4),
            base: read_u64(bytes, 8),
            len: read_u64(bytes, 16),
            xlate: read_u64(bytes, 24),
        })
    }

    /// A zeroed slot, used to pad a node's fixed-size resource array.
    const EMPTY: Self = Self {
        kind: 0,
        capability: 0,
        flags: 0,
        base: 0,
        len: 0,
        xlate: 0,
    };
}

/// The [`Dma`](HwResourceKind::Dma) grant among `resources` a driver's
/// buffers are carved under unless it selects another: the first holding
/// every block placed below its top
/// ([`HwResource::dma_from_bottom_of_memory`]), else the first. One rule, so
/// a driver bounding its device's DMA by a window bounds it by the one its
/// buffers come from.
#[must_use]
pub fn dma_carve_window<'a>(
    resources: impl IntoIterator<Item = &'a HwResource>,
) -> Option<&'a HwResource> {
    let mut first = None;
    for resource in resources {
        if resource.kind() != Some(HwResourceKind::Dma) {
            continue;
        }
        if resource.dma_from_bottom_of_memory() {
            return Some(resource);
        }
        first.get_or_insert(resource);
    }
    first
}

/// A kernel-issued device-resource grant delivered to a driver process:
/// the unforgeable grant handle paired with the [`HwResource`] it names.
///
/// When the kernel autoloads a driver it mints one grant per
/// [`HwResource`] the driver's matched hardware-tree node requested — and
/// no more (no ambient authority) — and hands the driver process the
/// handles. The process learns its grants through the `resource_grants`
/// syscall ([`crate::SyscallNumber::RESOURCE_GRANTS`]), which serialises
/// the task's grant set as a sequence of these records. The driver pairs
/// each handle with the [`HwResource`] it names so its
/// [`MmioMapper`](crate::MmioMapper) can resolve a requested
/// `(phys_base, len)` window to the grant that covers it before issuing
/// `mmio_map` / `dma_alloc` (the handle alone carries no description).
///
/// The wire form is the explicit little-endian byte layout
/// [`to_le_bytes`](Self::to_le_bytes) produces — the handle followed by the
/// [`HwResource`] encoding — not the in-memory struct layout, so the record
/// is endianness-stable across the user/kernel boundary exactly like
/// [`HwResource`] itself.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GrantedResource {
    /// The unforgeable, kernel-issued grant handle the `mmio_map` /
    /// `dma_alloc` syscalls resolve owner-checked against the calling task.
    /// Never the reserved `0` value (the kernel mints handles from `1`).
    pub handle: u64,
    /// The resource the handle names (a register window, an outbound bus
    /// window, an IRQ line, or a DMA constraint).
    pub resource: HwResource,
}

impl GrantedResource {
    /// Encoded size on the wire: the `u64` handle plus the [`HwResource`]
    /// encoding.
    pub const WIRE_LEN: usize = 8 + HwResource::WIRE_LEN;

    /// Pair a kernel-issued grant `handle` with the [`HwResource`] it names.
    #[must_use]
    pub const fn new(handle: u64, resource: HwResource) -> Self {
        Self { handle, resource }
    }

    /// Encode `self` little-endian: the handle at offset `0`, the
    /// [`HwResource`] encoding immediately after.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u64(&mut out, 0, self.handle);
        out[8..].copy_from_slice(&self.resource.to_le_bytes());
        out
    }

    /// Decode from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] if the slice is shorter than
    /// [`Self::WIRE_LEN`], or any error [`HwResource::from_bytes`] returns
    /// for the embedded resource (an unknown kind or an out-of-range
    /// capability id).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let handle = read_u64(bytes, 0);
        let resource = HwResource::from_bytes(&bytes[8..])?;
        Ok(Self { handle, resource })
    }
}

/// The result of an `msi_alloc` syscall ([`crate::SyscallNumber::MSI_ALLOC`]):
/// the kernel-allocated virtual interrupt line plus the architecture-built
/// MSI doorbell the caller writes verbatim into a PCI function's MSI
/// capability.
///
/// A bus driver that wires a PCI function for message-signalled interrupts
/// asks the kernel to allocate a vector; the kernel mints a free vector,
/// grants the caller [`resource`](Self::resource) (so it may both `irq_bind`
/// the line and forward that resource onto a child node), and reports the
/// doorbell `(address, data)` the function's MSI capability must be
/// programmed with so its message routes to that line.
/// The doorbell is **opaque** to the driver — only the kernel's interrupt
/// controller knows what address/data its MSI controller decodes.
///
/// The wire form is the explicit little-endian byte layout
/// [`to_le_bytes`](Self::to_le_bytes) produces, so the record is
/// endianness-stable across the user/kernel boundary exactly like
/// [`GrantedResource`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MsiAllocation {
    /// The MSI doorbell target address the function's MSI capability
    /// Message-Address register is programmed with.
    pub address: u64,
    /// The MSI data word the function's MSI capability Message-Data
    /// register is programmed with (selects the vector at the controller).
    pub data: u32,
    /// The kernel virtual interrupt line the allocated vector is delivered
    /// on: what the driver `irq_bind`s.
    pub line: u32,
}

impl MsiAllocation {
    /// Encoded size on the wire: the `u64` address, the `u32` data, and the
    /// `u32` line.
    pub const WIRE_LEN: usize = 8 + 4 + 4;

    /// Build an allocation record from its parts.
    #[must_use]
    pub const fn new(address: u64, data: u32, line: u32) -> Self {
        Self {
            address,
            data,
            line,
        }
    }

    /// The device resource naming this vector: the grant `msi_alloc` mints,
    /// and so the one form a child node may carry the line in. It is raised
    /// by a message, so it holds no pin, and names no MSI-X table entry,
    /// since the driver routes the function.
    #[must_use]
    pub fn resource(&self) -> HwResource {
        HwResource::new_xlate(
            HwResourceKind::Irq,
            u64::from(self.line),
            1,
            IRQ_MESSAGE,
            NO_MESSAGE_ENTRY,
        )
    }

    /// Encode `self` little-endian: the address at offset `0`, the data at
    /// `8`, the line at `12`.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u64(&mut out, 0, self.address);
        put_u32(&mut out, 8, self.data);
        put_u32(&mut out, 12, self.line);
        out
    }

    /// Decode from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] if the slice is shorter than
    /// [`Self::WIRE_LEN`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        Ok(Self {
            address: read_u64(bytes, 0),
            data: read_u32(bytes, 8),
            line: read_u32(bytes, 12),
        })
    }
}

/// A driver's own place in the hardware tree, as `hw_self_node` reports it:
/// the node it was loaded for, the keys that node is matched by, and the
/// status the published health of its fault-domain ancestors imposes on it.
///
/// The keys let a driver serving several bindings of one family tell which
/// it is driving, by the same rule the device manager matched it with; the
/// status lets a leaf attribute a stall to a resetting hub or controller
/// rather than to its own device.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HwSelfNode {
    node: u32,
    match_keys: [HwMatchKey; HW_NODE_MAX_MATCH_KEYS],
    match_key_count: u8,
    ancestor_status: BlkStatus,
}

impl HwSelfNode {
    /// Encoded size on the wire: the `u32` node id, the key count, the
    /// ancestors' status, two reserved bytes, and every key slot.
    pub const WIRE_LEN: usize = 8 + HW_NODE_MAX_MATCH_KEYS * HwMatchKey::WIRE_LEN;

    /// The record for `node`, matched by `keys`, on which its ancestors impose
    /// `ancestor_status`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for more than [`HW_NODE_MAX_MATCH_KEYS`]
    /// keys.
    pub fn new(node: u32, keys: &[HwMatchKey], ancestor_status: BlkStatus) -> Result<Self, Errno> {
        let match_key_count = u8::try_from(keys.len())
            .ok()
            .filter(|&count| usize::from(count) <= HW_NODE_MAX_MATCH_KEYS)
            .ok_or(Errno::LengthOutOfRange)?;
        let mut match_keys = [HwMatchKey::EMPTY; HW_NODE_MAX_MATCH_KEYS];
        match_keys[..keys.len()].copy_from_slice(keys);
        Ok(Self {
            node,
            match_keys,
            match_key_count,
            ancestor_status,
        })
    }

    /// The node's id.
    #[must_use]
    pub const fn node(&self) -> u32 {
        self.node
    }

    /// The keys the node is matched by, most specific first.
    #[must_use]
    pub fn match_keys(&self) -> &[HwMatchKey] {
        &self.match_keys[..usize::from(self.match_key_count)]
    }

    /// The status the node's fault-domain ancestors impose on it:
    /// [`BlkStatus::Ok`] while every one is healthy.
    #[must_use]
    pub const fn ancestor_status(&self) -> BlkStatus {
        self.ancestor_status
    }

    /// Encode `self` little-endian: the node id at offset `0`, the key count
    /// at `4`, the ancestors' status at `5`, the key slots from `8`, an unused
    /// slot zeroed.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u32(&mut out, 0, self.node);
        out[4] = self.match_key_count;
        // Every status discriminant is below 256.
        out[5] = self.ancestor_status.as_u32().to_le_bytes()[0];
        let (slots, _) = out[8..].as_chunks_mut::<{ HwMatchKey::WIRE_LEN }>();
        for (slot, key) in slots.iter_mut().zip(self.match_keys()) {
            *slot = key.to_le_bytes();
        }
        out
    }

    /// Decode from `bytes`, refusing anything but the canonical encoding.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] if the slice is short,
    /// [`Errno::LengthOutOfRange`] for a key count past
    /// [`HW_NODE_MAX_MATCH_KEYS`], [`Errno::BadMagic`] for a reserved byte or
    /// an unused slot that is not zero, or a status's or key's own decoding
    /// error.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        let bytes = bytes.get(..Self::WIRE_LEN).ok_or(Errno::BufferTooSmall)?;
        let count = usize::from(bytes[4]);
        if count > HW_NODE_MAX_MATCH_KEYS {
            return Err(Errno::LengthOutOfRange);
        }
        let ancestor_status = BlkStatus::from_u32(u32::from(bytes[5]))?;
        if bytes[6..8].iter().any(|&byte| byte != 0) {
            return Err(Errno::BadMagic);
        }
        let mut keys = [HwMatchKey::EMPTY; HW_NODE_MAX_MATCH_KEYS];
        let (slots, _) = bytes[8..].as_chunks::<{ HwMatchKey::WIRE_LEN }>();
        for (index, slot) in slots.iter().enumerate() {
            if index < count {
                keys[index] = HwMatchKey::from_bytes(slot)?;
            } else if slot.iter().any(|&byte| byte != 0) {
                return Err(Errno::BadMagic);
            }
        }
        Self::new(read_u32(bytes, 0), &keys[..count], ancestor_status)
    }
}

impl HwMatchKey {
    /// A zeroed slot, used to pad a node's fixed-size match-key array.
    const EMPTY: Self = Self {
        kind: 0,
        compatible_len: 0,
        vendor: 0,
        product: 0,
        class: 0,
        compatible: [0u8; HW_COMPATIBLE_MAX],
    };
}

/// How a driver retracts a node it published from the live hardware tree
/// (the `flags` argument of the `hw_remove_node` syscall).
///
/// An empty set is **surprise removal**: the device is physically gone
/// (a USB port-down, a PCIe hot-remove), so the node is always retired —
/// it is never refused for being in use, because a vanished device cannot
/// be kept alive by pretending its volumes are still there.
///
/// [`ORDERLY`](Self::ORDERLY) is the **stop-if-idle** posture: an
/// administrator retiring a still-present device (stopping an assembled
/// RAID array) that must not turn a live volume into a surprise-removal
/// event. The kernel retires the node only when no volume is attached on
/// any block-service endpoint the node declares, deciding it atomically
/// with the removal so an attach cannot race in between; otherwise it
/// refuses with [`Errno::Busy`] and removes nothing.
///
/// [`HwRemoveFlags::from_bits`] rejects any reserved bit, so an unknown
/// request is never silently ignored (validate every input, fail closed).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Default)]
pub struct HwRemoveFlags(u32);

impl HwRemoveFlags {
    /// Retire the node only if it is idle: refuse with [`Errno::Busy`],
    /// removing nothing, while a volume is attached on any block-service
    /// endpoint the node declares. Without this bit the removal is a
    /// surprise removal and always proceeds.
    pub const ORDERLY: Self = Self(1 << 0);

    /// The set of all defined flag bits.
    const DEFINED_BITS: u32 = Self::ORDERLY.0;

    /// An empty flag set: surprise removal, which always proceeds.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Raw flag bits, as carried on the ABI.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Build a flag set from raw bits, rejecting any reserved bit.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `bits` sets a reserved bit (an unknown
    /// request is rejected at the boundary, never silently ignored).
    pub const fn from_bits(bits: u32) -> Result<Self, Errno> {
        if bits & !Self::DEFINED_BITS != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(bits))
    }

    /// Whether the removal is the stop-if-idle posture: refuse a node whose
    /// declared endpoint still backs an attached volume.
    #[must_use]
    pub const fn is_orderly(self) -> bool {
        self.0 & Self::ORDERLY.0 != 0
    }
}

/// One node in the hardware tree.
///
/// A node names exactly one detected bus or device function: a stable
/// [`id`], its [`parent`] ([`HW_NODE_ROOT`] for a root), a
/// [`HwDeviceClass`], the [`HwMatchKey`]s the device manager binds
/// against, the [`HwResource`]s it exposes as capability-grant requests,
/// and the bus-local device [`address`] of the physical device the node
/// belongs to. The match-key and resource arrays are fixed-size; the
/// valid prefix of each is given by its count.
///
/// [`id`]: Self::id
/// [`parent`]: Self::parent
/// [`address`]: Self::address
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HwNode {
    id: u32,
    parent: u32,
    address: u32,
    class: u16,
    match_key_count: u8,
    resource_count: u8,
    /// Live recovery health of the fault domain this node *owns*.
    ///
    /// Discovered inventory is otherwise static, but an interior node (a
    /// bus/hub/controller/expander/root complex) that owns a group of
    /// devices beneath it can blip: its driver publishes the domain's
    /// [`FaultDomainState`] here through the `hw_node_health` syscall so the
    /// leaf drivers beneath it attribute a stalled transfer to the owner's
    /// reset rather than to their own device ([`ancestor_imposed_status`]).
    /// A leaf device node has no domain of its own and reports
    /// [`FaultDomainState::Healthy`], save the
    /// [`FaultDomainState::Offline`] the kernel publishes while a fault storm
    /// keeps its DMA silenced; health is per *owner*, read from the tree,
    /// never hard-coded.
    ///
    /// Stored as the raw [`FaultDomainState::as_u8`] discriminant (mirroring
    /// `class`) so the `#[repr(C)]` layout stays a deterministic single byte
    /// for the generated C view; the [`fault_health`](Self::fault_health)
    /// accessor decodes it fail-closed.
    fault_health: u8,
    /// The link roles whose endpoint for this node is live, one bit each
    /// ([`serves`](Self::serves)). The kernel keeps it, from the endpoint
    /// registry, so the device manager binds a consumer only once its
    /// supplier is serving rather than merely loaded.
    served: u8,
    /// How the device came and how its driver stands:
    /// [`is_removable`](Self::is_removable), declared by the emitter, and
    /// [`is_settled`](Self::is_settled),
    /// [`is_hot_arrival`](Self::is_hot_arrival),
    /// [`is_driven`](Self::is_driven) and
    /// [`is_key_source`](Self::is_key_source), which only the kernel sets.
    presence: u8,
    /// How the driver that last held the node ended
    /// ([`driver_ending`](Self::driver_ending)), which only the kernel sets.
    ending: u8,
    match_keys: [HwMatchKey; HW_NODE_MAX_MATCH_KEYS],
    resources: [HwResource; HW_NODE_MAX_RESOURCES],
}

/// The bit of [`HwNode`]'s served set standing for `role`.
const fn served_bit(role: LinkRole) -> u8 {
    1 << (role as u8 - 1)
}

/// The device sits on a port it can be plugged into and pulled from while the
/// machine runs.
const PRESENCE_REMOVABLE: u8 = 1 << 0;
/// The driver now driving the node has published everything its device
/// presented when it came up.
const PRESENCE_SETTLED: u8 = 1 << 1;
/// The node was published after its emitter had settled: the device arrived
/// on a running machine rather than being found as it came up.
const PRESENCE_HOT_ARRIVAL: u8 = 1 << 2;
/// A live driver holds the node.
const PRESENCE_DRIVEN: u8 = 1 << 3;
/// The driver now driving the node delivers its device's key presses to the
/// seat.
const PRESENCE_KEY_SOURCE: u8 = 1 << 4;
/// Every defined presence bit.
const PRESENCE_DEFINED: u8 = PRESENCE_REMOVABLE
    | PRESENCE_SETTLED
    | PRESENCE_HOT_ARRIVAL
    | PRESENCE_DRIVEN
    | PRESENCE_KEY_SOURCE;

/// Every bit of [`HwNode`]'s served set that names a role.
const SERVED_DEFINED: u8 = {
    let mut mask = 0;
    let mut index = 0;
    while index < LinkRole::ALL.len() {
        mask |= served_bit(LinkRole::ALL[index]);
        index += 1;
    }
    mask
};

impl HwNode {
    /// Encoded size on the wire: a [`HW_NODE_HEADER_LEN`]-byte header
    /// followed by the full fixed-size match-key and resource arrays.
    pub const WIRE_LEN: usize = HW_NODE_HEADER_LEN
        + HW_NODE_MAX_MATCH_KEYS * HwMatchKey::WIRE_LEN
        + HW_NODE_MAX_RESOURCES * HwResource::WIRE_LEN;

    /// Start a new node with no match keys or resources.
    #[must_use]
    pub fn new(id: u32, parent: u32, class: HwDeviceClass) -> Self {
        Self {
            id,
            parent,
            address: 0,
            class: class.as_u16(),
            match_key_count: 0,
            resource_count: 0,
            fault_health: FaultDomainState::Healthy.as_u8(),
            served: 0,
            presence: 0,
            ending: DriverEnding::None.as_u8(),
            match_keys: [HwMatchKey::EMPTY; HW_NODE_MAX_MATCH_KEYS],
            resources: [HwResource::EMPTY; HW_NODE_MAX_RESOURCES],
        }
    }

    /// Append a match key.
    ///
    /// # Errors
    ///
    /// [`Errno::NoSpace`] if the node already holds
    /// [`HW_NODE_MAX_MATCH_KEYS`] keys.
    pub fn push_match_key(&mut self, key: HwMatchKey) -> Result<(), Errno> {
        let idx = usize::from(self.match_key_count);
        if idx >= HW_NODE_MAX_MATCH_KEYS {
            return Err(Errno::NoSpace);
        }
        self.match_keys[idx] = key;
        self.match_key_count += 1;
        Ok(())
    }

    /// Append a resource request.
    ///
    /// # Errors
    ///
    /// [`Errno::NoSpace`] if the node already holds
    /// [`HW_NODE_MAX_RESOURCES`] resources.
    pub fn push_resource(&mut self, resource: HwResource) -> Result<(), Errno> {
        let idx = usize::from(self.resource_count);
        if idx >= HW_NODE_MAX_RESOURCES {
            return Err(Errno::NoSpace);
        }
        self.resources[idx] = resource;
        self.resource_count += 1;
        Ok(())
    }

    /// Stable node id.
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }

    /// Assign this node's kernel-owned identity: its [`id`](Self::id) and
    /// [`parent`](Self::parent).
    ///
    /// A node published into the live tree through the `hw_emit_node`
    /// syscall does **not** carry an emitter-chosen id/parent: the kernel
    /// assigns a fresh, collision-free id and sets the parent to the
    /// emitting driver's own matched node, so a driver can neither forge its
    /// position in the tree nor collide with an existing node's id
    /// (identity is kernel-provided, never
    /// caller-supplied;). The store calls this on the decoded node
    /// before it is recorded; an emitter builds the node (class, match keys,
    /// resources) and leaves the identity to the kernel.
    pub fn set_identity(&mut self, id: u32, parent: u32) {
        self.id = id;
        self.parent = parent;
    }

    /// Parent node id, or [`HW_NODE_ROOT`] for a root node.
    #[must_use]
    pub const fn parent(&self) -> u32 {
        self.parent
    }

    /// `true` if this node has no parent.
    #[must_use]
    pub const fn is_root(&self) -> bool {
        self.parent == HW_NODE_ROOT
    }

    /// Bus-local address of the physical device this node belongs to, or
    /// `0` when the emitter reported none.
    ///
    /// A multi-function device is inventoried as one node per bindable
    /// function (a USB interface, a PCI function), because the function is
    /// the driver-bind and capability-grant unit. The address is how
    /// sibling function nodes of **one** physical device stay attributable
    /// to it: every function node of the same device under the same parent
    /// carries the same non-zero address (a USB host controller reports
    /// the device's bus position), while two identical devices on one bus
    /// carry distinct addresses. Purely descriptive — driver binding
    /// matches [`HwMatchKey`]s and never reads the address.
    #[must_use]
    pub const fn address(&self) -> u32 {
        self.address
    }

    /// Record the bus-local device address the emitter discovered
    /// (see [`address`](Self::address); `0` means none).
    pub fn set_address(&mut self, address: u32) {
        self.address = address;
    }

    /// The node's device class, or [`None`] if the wire discriminant is
    /// unknown.
    #[must_use]
    pub fn class(&self) -> Option<HwDeviceClass> {
        HwDeviceClass::from_u16(self.class)
    }

    /// The valid prefix of the match-key array.
    #[must_use]
    pub fn match_keys(&self) -> &[HwMatchKey] {
        &self.match_keys[..usize::from(self.match_key_count)]
    }

    /// The valid prefix of the resource array.
    #[must_use]
    pub fn resources(&self) -> &[HwResource] {
        &self.resources[..usize::from(self.resource_count)]
    }

    /// The resets the node states, each its provider's node and index, in
    /// the order stated.
    pub fn resets(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.resources()
            .iter()
            .filter_map(|r| r.reset_provider().ok())
    }

    /// The power domains the node states, as [`Self::resets`] are.
    pub fn power_domains(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.resources()
            .iter()
            .filter_map(|r| r.power_domain_provider().ok())
    }

    /// The value the node states for `key`, or [`None`] when it states none.
    #[must_use]
    pub fn property(&self, key: HwProperty) -> Option<u64> {
        self.resources()
            .iter()
            .filter_map(|resource| resource.property_value().ok())
            .find_map(|(held, value)| (held == key).then_some(value))
    }

    /// The endpoint a device channel published as `compatible` names: what
    /// its driver serves once it does. [`None`] for a node not naming
    /// `compatible`, and for one naming no endpoint, never guessed at.
    #[must_use]
    pub fn channel_endpoint(&self, compatible: &[u8]) -> Option<u64> {
        let names = self.match_keys().iter().any(|key| {
            key.kind() == Some(HwMatchKind::Compatible) && key.compatible_bytes() == compatible
        });
        if !names {
            return None;
        }
        self.resources()
            .iter()
            .find(|resource| resource.kind() == Some(HwResourceKind::Endpoint))
            .map(HwResource::base)
    }

    /// The calibration a sensor's node states
    /// ([`HwProperty::ThermalCalibration`]), or [`None`] when it states none.
    #[must_use]
    pub fn thermal_calibration(&self) -> Option<ThermalCalibration> {
        self.property(HwProperty::ThermalCalibration)
            .map(ThermalCalibration::from_word)
    }

    /// The rail a node states selects its device's I/O voltage
    /// ([`HwProperty::IoRail`]), or [`None`] when it states none or a
    /// malformed one.
    #[must_use]
    pub fn io_rail(&self) -> Option<IoRail> {
        IoRail::from_word(self.property(HwProperty::IoRail)?)
    }

    /// The rail a node states switches its device's power
    /// ([`HwProperty::PowerRail`]), or [`None`] when it states none or a
    /// malformed one.
    #[must_use]
    pub fn power_rail(&self) -> Option<PowerRail> {
        PowerRail::from_word(self.property(HwProperty::PowerRail)?)
    }

    /// The medium a block unit's node states ([`HwProperty::BlockMedium`]),
    /// or [`None`] when it states none or one this ABI does not define.
    #[must_use]
    pub fn block_medium(&self) -> Option<BlkMedium> {
        BlkMedium::decode(&self.property(HwProperty::BlockMedium)?.to_le_bytes())
    }

    /// Whether the node states [`HwProperty::KernelDriven`].
    #[must_use]
    pub fn is_kernel_driven(&self) -> bool {
        self.property(HwProperty::KernelDriven).is_some()
    }

    /// Whether the node states a property only discovery may state.
    #[must_use]
    pub fn states_discovery_only(&self) -> bool {
        self.resources().iter().any(|resource| {
            resource
                .property_value()
                .is_ok_and(|(key, _)| key.discovery_only())
        })
    }

    /// The live recovery health of the fault domain this node owns
    /// (see [`fault_health`](Self::fault_health) — the struct field docs).
    ///
    /// A leaf device with no domain of its own always reports
    /// [`FaultDomainState::Healthy`]; only an interior owner ever publishes a
    /// [`Recovering`](FaultDomainState::Recovering) or
    /// [`Offline`](FaultDomainState::Offline) reading.
    #[must_use]
    pub const fn fault_health(&self) -> FaultDomainState {
        FaultDomainState::from_u8_fail_closed(self.fault_health)
    }

    /// Record the fault-domain health of the domain this node owns.
    ///
    /// This is the store side of the `hw_node_health` syscall: the kernel
    /// resolves the caller to its *own* matched node before calling this, so
    /// a driver can only ever set the health of the interior node it was
    /// loaded for — never another driver's.
    pub fn set_fault_health(&mut self, health: FaultDomainState) {
        self.fault_health = health.as_u8();
    }

    /// Whether this node's endpoint for `role` is live: its supplier driver
    /// has bound it under the node's duty and is serving.
    #[must_use]
    pub const fn serves(&self, role: LinkRole) -> bool {
        self.served & served_bit(role) != 0
    }

    /// Every role this node's endpoints serve, a bit each, so a reader can
    /// see any of them change without asking role by role.
    #[must_use]
    pub const fn served_roles(&self) -> u8 {
        self.served
    }

    /// Record whether this node's endpoint for `role` is live.
    pub fn set_serves(&mut self, role: LinkRole, live: bool) {
        if live {
            self.served |= served_bit(role);
        } else {
            self.served &= !served_bit(role);
        }
    }

    /// Whether the device sits on a port it can be plugged into and pulled
    /// from while the machine runs: what its emitter knows of the bus.
    #[must_use]
    pub const fn is_removable(&self) -> bool {
        self.presence & PRESENCE_REMOVABLE != 0
    }

    /// Declare whether the device sits on such a port.
    pub fn set_removable(&mut self, removable: bool) {
        self.set_presence(PRESENCE_REMOVABLE, removable);
    }

    /// Whether the driver now driving this node has published everything its
    /// device presented when it came up, so whatever it publishes next
    /// arrived on a running machine.
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        self.presence & PRESENCE_SETTLED != 0
    }

    /// Record whether the driver now driving this node has settled.
    pub fn set_settled(&mut self, settled: bool) {
        self.set_presence(PRESENCE_SETTLED, settled);
    }

    /// Whether a live driver holds this node: the kernel marks it as it admits
    /// one and clears it as the driver ends, so a driver that ended is seen
    /// as ended rather than as still serving.
    #[must_use]
    pub const fn is_driven(&self) -> bool {
        self.presence & PRESENCE_DRIVEN != 0
    }

    /// Record whether a live driver holds this node.
    pub fn set_driven(&mut self, driven: bool) {
        self.set_presence(PRESENCE_DRIVEN, driven);
    }

    /// Whether the driver now driving this node delivers its device's key
    /// presses to the seat, so a key pressed now arrives. Only that driver
    /// says so, and the kernel forgets it as the driver ends.
    #[must_use]
    pub const fn is_key_source(&self) -> bool {
        self.presence & PRESENCE_KEY_SOURCE != 0
    }

    /// Record whether the driver now driving this node delivers its keys.
    pub fn set_key_source(&mut self, key_source: bool) {
        self.set_presence(PRESENCE_KEY_SOURCE, key_source);
    }

    /// Whether this node was published after its emitter had settled: its
    /// device arrived on a running machine rather than being found as the
    /// emitter came up.
    #[must_use]
    pub const fn is_hot_arrival(&self) -> bool {
        self.presence & PRESENCE_HOT_ARRIVAL != 0
    }

    /// Discard every reading the kernel keeps for a node it is publishing —
    /// the served roles, the domain's health, whether a driver holds or has
    /// settled it or delivers its keys, and how one ended — none of which an
    /// emitter may claim, and record whether it arrives on a running machine.
    ///
    /// What the emitter describes, its removability among it, is kept.
    pub fn admit_published(&mut self, hot_arrival: bool) {
        self.served = 0;
        self.fault_health = FaultDomainState::Healthy.as_u8();
        self.presence &= PRESENCE_REMOVABLE;
        self.ending = DriverEnding::None.as_u8();
        self.set_presence(PRESENCE_HOT_ARRIVAL, hot_arrival);
    }

    /// How the driver that last held this node ended; [`DriverEnding::None`]
    /// while one holds it or none has.
    #[must_use]
    pub const fn driver_ending(&self) -> DriverEnding {
        match DriverEnding::from_u8(self.ending) {
            Some(ending) => ending,
            None => DriverEnding::None,
        }
    }

    /// Record how the driver that last held this node ended.
    pub fn set_driver_ending(&mut self, ending: DriverEnding) {
        self.ending = ending.as_u8();
    }

    fn set_presence(&mut self, bit: u8, set: bool) {
        if set {
            self.presence |= bit;
        } else {
            self.presence &= !bit;
        }
    }

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u32(&mut out, 0, self.id);
        put_u32(&mut out, 4, self.parent);
        put_u32(&mut out, 8, self.address);
        put_u16(&mut out, 12, self.class);
        out[14] = self.match_key_count;
        out[15] = self.resource_count;
        out[16] = self.fault_health;
        out[17] = self.served;
        out[18] = self.presence;
        out[19] = self.ending;
        let mut off = HW_NODE_HEADER_LEN;
        for key in &self.match_keys {
            out[off..off + HwMatchKey::WIRE_LEN].copy_from_slice(&key.to_le_bytes());
            off += HwMatchKey::WIRE_LEN;
        }
        for resource in &self.resources {
            out[off..off + HwResource::WIRE_LEN].copy_from_slice(&resource.to_le_bytes());
            off += HwResource::WIRE_LEN;
        }
        out
    }

    /// Decode from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] if the slice is short,
    /// [`Errno::OutOfRange`] for an unknown [`HwDeviceClass`] or a
    /// malformed slot, or [`Errno::LengthOutOfRange`] if a count exceeds
    /// its array bound.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        let class = read_u16(bytes, 12);
        if HwDeviceClass::from_u16(class).is_none() {
            return Err(Errno::OutOfRange);
        }
        let match_key_count = bytes[14];
        let resource_count = bytes[15];
        if usize::from(match_key_count) > HW_NODE_MAX_MATCH_KEYS
            || usize::from(resource_count) > HW_NODE_MAX_RESOURCES
        {
            return Err(Errno::LengthOutOfRange);
        }
        // The health byte is normalised through the fail-closed decoder so a
        // corrupt snapshot can never present a faulted subtree as healthy: an
        // unknown discriminant is stored as Offline.
        let fault_health = FaultDomainState::from_u8_fail_closed(bytes[16]).as_u8();
        // A bit naming no role is dropped: it can only ever read as "not
        // serving", the side that holds a consumer back.
        let served = bytes[17] & SERVED_DEFINED;
        let presence = bytes[18] & PRESENCE_DEFINED;
        let ending = DriverEnding::from_u8(bytes[19])
            .ok_or(Errno::OutOfRange)?
            .as_u8();
        let mut match_keys = [HwMatchKey::EMPTY; HW_NODE_MAX_MATCH_KEYS];
        let mut off = HW_NODE_HEADER_LEN;
        for slot in &mut match_keys {
            *slot = HwMatchKey::from_bytes(&bytes[off..off + HwMatchKey::WIRE_LEN])?;
            off += HwMatchKey::WIRE_LEN;
        }
        let mut resources = [HwResource::EMPTY; HW_NODE_MAX_RESOURCES];
        for slot in &mut resources {
            *slot = HwResource::from_bytes(&bytes[off..off + HwResource::WIRE_LEN])?;
            off += HwResource::WIRE_LEN;
        }
        Ok(Self {
            id: read_u32(bytes, 0),
            parent: read_u32(bytes, 4),
            address: read_u32(bytes, 8),
            class,
            match_key_count,
            resource_count,
            fault_health,
            served,
            presence,
            ending,
            match_keys,
            resources,
        })
    }
}

/// Fixed-size header prefixing a [`crate::SyscallNumber::HW_TREE_READ`]
/// reply.
///
/// The read syscall copies out `[HwTreeHeader][HwNode; node_count]`. The
/// header tells the reader two things it cannot otherwise know from the
/// raw byte count: the store's current [`generation`](Self::generation) —
/// the value it later passes to [`crate::SyscallNumber::HW_TREE_WAIT`] to
/// block until the tree next changes — and how many
/// [`HwNode`] records follow ([`node_count`](Self::node_count)).
///
/// [`generation`]: Self::generation
/// [`node_count`]: Self::node_count
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HwTreeHeader {
    generation: u64,
    node_count: u64,
}

impl HwTreeHeader {
    /// Encoded size on the wire: two little-endian `u64`s.
    pub const WIRE_LEN: usize = 16;

    /// Build a header naming the store `generation` and the number of
    /// [`HwNode`] records that follow.
    #[must_use]
    pub const fn new(generation: u64, node_count: u64) -> Self {
        Self {
            generation,
            node_count,
        }
    }

    /// The store generation this snapshot was taken at.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The number of [`HwNode`] records following the header.
    #[must_use]
    pub const fn node_count(&self) -> u64 {
        self.node_count
    }

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        put_u64(&mut out, 0, self.generation);
        put_u64(&mut out, 8, self.node_count);
        out
    }

    /// Decode from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] if the slice is shorter than
    /// [`Self::WIRE_LEN`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < Self::WIRE_LEN {
            return Err(Errno::BufferTooSmall);
        }
        Ok(Self {
            generation: read_u64(bytes, 0),
            node_count: read_u64(bytes, 8),
        })
    }
}

/// Resolve the **fault-domain owner** of hardware-tree node `node_id`: the id
/// of its nearest strict ancestor that owns a group of devices beneath it — a
/// bus, hub, USB controller, SAS/JBOD expander, or PCIe root complex
/// ([`HwDeviceClass::Bus`]), or the synthetic tree [`HwDeviceClass::Root`] as
/// the domain of last resort for a device attached directly to it.
///
/// This is the pure association the storage fault-isolation layer builds a
/// [`FaultDomain`](crate::blkio::FaultDomain) around: which interior node a
/// block device blips *together with*, read from the discovered tree and never
/// hard-coded, so a USB hub, a SAS expander, and a PCIe root complex are all
/// just interior nodes. It is usable recursively — the owner of an interior
/// node is *its* own nearest such ancestor — so the full chain of nested fault
/// domains up to the root is obtained by re-applying it to each owner in turn.
///
/// Only structural interior classes (`Bus`/`Root`) own a fault domain; a
/// non-owning ancestor (an interrupt controller, a bridge inventoried as
/// something else, or a node whose class discriminant this ABI revision does
/// not know) is skipped and the walk continues upward.
///
/// Fails closed with [`None`] when there is no such owner: `node_id` is absent
/// from `nodes`, the node is itself a root (nothing owns it), or the parent
/// chain is broken or cyclic — a malformed tree is never trusted into an
/// unbounded walk, so the ancestor traversal is bounded by the node count.
#[must_use]
pub fn fault_domain_owner(nodes: &[HwNode], node_id: u32) -> Option<u32> {
    resolve_owner(node_id, nodes.len(), &|id| {
        nodes.iter().find(|node| node.id() == id).map(NodeFacts::of)
    })
}

/// The handful of fields the ancestor walks need from one node, decoded once
/// from whichever backing the walk runs over — a [`HwNode`] slice or the
/// kernel store's lookup by id — so the traversal is written once and the two
/// can never drift apart.
#[derive(Copy, Clone)]
struct NodeFacts {
    id: u32,
    parent: u32,
    class: Option<HwDeviceClass>,
    fault_health: FaultDomainState,
    removable: bool,
}

impl NodeFacts {
    fn of(node: &HwNode) -> Self {
        Self {
            id: node.id(),
            parent: node.parent(),
            class: node.class(),
            fault_health: node.fault_health(),
            removable: node.is_removable(),
        }
    }

    const fn is_root(&self) -> bool {
        self.parent == HW_NODE_ROOT
    }
}

/// Node `node_id` and every node above it, nearest first, each looked up by
/// id through `lookup`: the one parent walk every ancestor query runs. It
/// ends at a root or a broken link, and after `bound` nodes, the tree's node
/// count, which a chain of distinct nodes never exceeds, so a cyclic chain
/// ends it rather than spinning.
fn lineage<F>(node_id: u32, bound: usize, lookup: &F) -> impl Iterator<Item = NodeFacts> + '_
where
    F: Fn(u32) -> Option<NodeFacts>,
{
    let mut next = lookup(node_id);
    core::iter::from_fn(move || {
        let node = next.take()?;
        if !node.is_root() {
            next = lookup(node.parent);
        }
        Some(node)
    })
    .take(bound)
}

/// Resolve the nearest fault-domain owner of `node_id`, looking each node up
/// by id through `lookup` — the single resolution behind both
/// [`fault_domain_owner`] (a slice lookup) and the ancestor fold.
///
/// It walks strictly upward to the nearest [`HwDeviceClass::Bus`] /
/// [`HwDeviceClass::Root`] owner exactly as [`fault_domain_owner`] documents,
/// and is bounded by `bound` (the node count) so a broken or cyclic chain
/// ends the walk rather than spinning (fail closed, `None`).
fn resolve_owner<F>(node_id: u32, bound: usize, lookup: &F) -> Option<u32>
where
    F: Fn(u32) -> Option<NodeFacts>,
{
    lineage(node_id, bound.saturating_add(1), lookup)
        .skip(1)
        .find(|node| matches!(node.class, Some(HwDeviceClass::Bus | HwDeviceClass::Root)))
        .map(|node| node.id)
}

/// Fold the imposed child status of every interior fault-domain ancestor of
/// `node_id`, nearest first, looking nodes up through `lookup` — the single
/// definition behind both [`ancestor_imposed_status`] (a slice lookup) and
/// [`ancestor_imposed_status_by`] (a lookup by id).
///
/// Each owner in the chain contributes its published
/// [`FaultDomainState::imposed_child_status`], combined through
/// [`BlkStatus::combine`]'s severity total order, so a deep failing ancestor
/// is never masked by a shallower healthy one. Bounded by `bound` and
/// fail-closed exactly as [`resolve_owner`].
fn fold_ancestor_status<F>(node_id: u32, bound: usize, lookup: &F) -> BlkStatus
where
    F: Fn(u32) -> Option<NodeFacts>,
{
    let mut status = BlkStatus::Ok;
    let mut current = node_id;
    for _ in 0..bound {
        let Some(owner_id) = resolve_owner(current, bound, lookup) else {
            break;
        };
        if let Some(owner) = lookup(owner_id) {
            if let Some(imposed) = owner.fault_health.imposed_child_status() {
                status = status.combine(imposed);
            }
        }
        current = owner_id;
    }
    status
}

/// The ordered chain of nested fault-domain owners of hardware-tree node
/// `node_id`, **nearest first**, up to and including the synthetic root — the
/// full set of interior nodes a block device blips *together with*.
///
/// Where [`fault_domain_owner`] resolves only the *nearest* owner, a serving
/// driver needs the whole nested chain (leaf → hub → controller → root) to
/// build one [`FaultDomain`](crate::blkio::FaultDomain) per interior node and
/// fold them with the leaf's own outcome through
/// [`effective_child_status`](crate::blkio::effective_child_status). This is
/// that chain, computed by re-applying `fault_domain_owner` to each owner in
/// turn — the single definition of the recursion, so a driver never re-derives
/// the walk itself.
///
/// It is lazy and allocation-free: it yields owner ids one at a time and holds
/// only a borrow of `nodes`, so the chain has no fixed-depth ceiling. It fails
/// closed exactly as [`fault_domain_owner`] does — an absent `node_id`, a root
/// (nothing owns it), or a broken parent chain ends the walk with no further
/// owner — and it is cycle-safe: a malformed tree can never drive an unbounded
/// walk, because the iterator is bounded to at most `nodes.len()` steps (a
/// chain of strict ancestors visits distinct nodes, so a valid chain is never
/// truncated, and a cyclic one simply stops rather than spins).
#[must_use]
pub fn fault_domain_chain(nodes: &[HwNode], node_id: u32) -> FaultDomainChain<'_> {
    FaultDomainChain {
        nodes,
        current: Some(node_id),
        remaining: nodes.len(),
    }
}

/// Lazy iterator over the nested fault-domain owners of a hardware-tree node,
/// nearest first. Created by [`fault_domain_chain`]; see it for the semantics
/// and the fail-closed / cycle-safe guarantees.
#[derive(Clone, Debug)]
pub struct FaultDomainChain<'a> {
    nodes: &'a [HwNode],
    /// The node whose owner the next [`Iterator::next`] resolves. `None` once
    /// the walk has reached the top (a root has no owner) or failed closed, so
    /// the iterator is fused.
    current: Option<u32>,
    /// Remaining steps, initialised to the node count. A strict-ancestor chain
    /// visits distinct nodes, so it is at most `nodes.len()` long; the bound
    /// makes a broken or cyclic tree end the walk rather than spin instead of
    /// being trusted into an unbounded traversal.
    remaining: usize,
}

impl Iterator for FaultDomainChain<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        let current = self.current?;
        if self.remaining == 0 {
            // A well-formed chain has terminated before now; reaching the bound
            // means a cyclic tree. Fail closed rather than yield forever.
            self.current = None;
            return None;
        }
        self.remaining -= 1;
        // Fail closed and fuse the iterator once an owner cannot be resolved.
        let owner = fault_domain_owner(self.nodes, current);
        self.current = owner;
        owner
    }
}

/// The [`BlkStatus`] the *published* health of hardware-tree node `node_id`'s
/// interior fault-domain ancestors imposes on that leaf device's block-service
/// completions, at the moment `nodes` was snapshotted.
///
/// This is the leaf-driver counterpart of
/// [`effective_child_status`](crate::blkio::effective_child_status): where that
/// folds fault [`domains`](crate::blkio::FaultDomain) a serving driver owns and
/// clocks itself, a leaf block device's interior ancestors — the USB
/// controller, the hub, the PCIe root complex — live in *other* driver
/// processes, which publish their own recovery health onto the shared tree
/// through [`crate::SyscallNumber::HW_NODE_HEALTH`] (recorded on
/// [`HwNode::fault_health`]). A leaf driver reads that published health for its
/// whole ancestor [`chain`](fault_domain_chain) and folds each owner's imposed
/// [`FaultDomainState::imposed_child_status`] through [`BlkStatus::combine`], so
/// one controller/hub reset is attributed to the *fault domain* — the leaf's
/// completions carry the reissuable [`BlkStatus::Reset`] (or, once an ancestor
/// has failed closed, [`BlkStatus::Offline`]) — rather than looking like an
/// independent failure of the disk itself. A published state is already
/// resolved by its owner (the owner ran its own grace window before emitting),
/// so no clock is read here; the fold uses the one shared owner-health rule
/// [`FaultDomainState::imposed_child_status`] defines, exactly as an owned
/// [`FaultDomain`](crate::blkio::FaultDomain) does.
///
/// Returns [`BlkStatus::Ok`] when every ancestor is
/// [`Healthy`](FaultDomainState::Healthy) (or the chain is empty / fails
/// closed): a healthy tree imposes nothing and the leaf answers on its own
/// per-device health. It inherits [`fault_domain_chain`]'s fail-closed,
/// cycle-safe, allocation-free walk — an absent, rootless, or broken node
/// simply yields no imposing ancestor. The `combine` fold is over
/// [`BlkStatus`]'s severity total order, so a deep failing ancestor is never
/// masked by a shallower healthy one.
#[must_use]
pub fn ancestor_imposed_status(nodes: &[HwNode], node_id: u32) -> BlkStatus {
    fold_ancestor_status(node_id, nodes.len(), &|id| {
        nodes.iter().find(|node| node.id() == id).map(NodeFacts::of)
    })
}

/// [`ancestor_imposed_status`] with each node looked up by id through
/// `lookup`, the walk bounded by `bound` (the tree's node count): how the
/// kernel's store folds the chain without copying its tree into a slice.
#[must_use]
pub fn ancestor_imposed_status_by<F>(node_id: u32, bound: usize, lookup: F) -> BlkStatus
where
    F: Fn(u32) -> Option<HwNode>,
{
    fold_ancestor_status(node_id, bound, &|id| lookup(id).as_ref().map(NodeFacts::of))
}

/// Whether hardware-tree node `node_id`, or a node above it, sits on a port it
/// can be pulled from while the machine runs ([`HwNode::is_removable`]), each
/// node looked up by id through `lookup` and the walk bounded by `bound`, the
/// tree's node count, so it has no fixed-depth ceiling. An absent node, or a
/// chain broken or cyclic above fixed nodes, reads as fixed.
#[must_use]
pub fn on_removable_port_by<F>(node_id: u32, bound: usize, lookup: F) -> bool
where
    F: Fn(u32) -> Option<HwNode>,
{
    lineage(node_id, bound, &|id| lookup(id).as_ref().map(NodeFacts::of)).any(|node| node.removable)
}

/// The nodes of a kernel hardware-tree snapshot, decoded lazily in wire order.
///
/// Built by [`snapshot_nodes`]; holds only a borrow of the snapshot bytes, so
/// walking a tree of any size costs no allocation and imposes no node ceiling.
/// A record whose bytes do not decode is **skipped**, never half-trusted, so a
/// corrupt record can hide a node but can never invent one.
#[derive(Clone, Debug)]
pub struct HwTreeNodes<'a> {
    header: HwTreeHeader,
    /// The record region alone, which [`snapshot_nodes`] has already
    /// validated holds exactly `remaining` whole records.
    records: &'a [u8],
    remaining: usize,
}

impl<'a> HwTreeNodes<'a> {
    /// The snapshot's header: the generation it was taken at, and the records
    /// it promised.
    #[must_use]
    pub const fn header(&self) -> HwTreeHeader {
        self.header
    }

    /// The records not yet walked, each as the kernel wrote it.
    #[must_use]
    pub fn records(&self) -> &'a [[u8; HwNode::WIRE_LEN]] {
        let records: &'a [u8] = self.records;
        records.as_chunks::<{ HwNode::WIRE_LEN }>().0
    }

    /// How many records the snapshot promised.
    ///
    /// A count, not a yield guarantee: an undecodable record is skipped, so the
    /// iterator can yield fewer nodes than this.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.remaining
    }

    /// Whether the snapshot promised no records at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.remaining == 0
    }
}

impl Iterator for HwTreeNodes<'_> {
    type Item = HwNode;

    fn next(&mut self) -> Option<HwNode> {
        while self.remaining > 0 {
            // The checked split keeps the walk total: the constructor sized
            // `records` to exactly `remaining` whole records, so this cannot
            // come up short, and taking the checked form means a future change
            // that broke that pairing would end the walk rather than panic in
            // a driver's request path.
            let Some((record, rest)) = self.records.split_at_checked(HwNode::WIRE_LEN) else {
                self.remaining = 0;
                return None;
            };
            self.records = rest;
            self.remaining -= 1;
            if let Ok(node) = HwNode::from_bytes(record) {
                return Some(node);
            }
        }
        None
    }
}

/// Read the **wire snapshot** a task obtains from `hw_tree_read` — a
/// [`HwTreeHeader`] followed by [`HwTreeHeader::node_count`] records of
/// [`HwNode::WIRE_LEN`] bytes — as an iterator over its nodes.
///
/// This is the one definition of how the kernel's snapshot is walked, so a
/// consumer never re-derives the header validation or the record stride. It
/// fails closed to [`None`] for a snapshot whose promised extent cannot be
/// trusted — a short or malformed header, a node count that does not fit the
/// host, or a byte span that overflows or is not exactly `blob`'s length —
/// rather than interpreting a truncated tree, because a partially-read tree
/// would silently omit nodes a security decision may depend on, and bytes past
/// the promised records are records the header does not count.
#[must_use]
pub fn snapshot_nodes(blob: &[u8]) -> Option<HwTreeNodes<'_>> {
    let header = HwTreeHeader::from_bytes(blob).ok()?;
    let count = usize::try_from(header.node_count()).ok()?;
    let span = count
        .checked_mul(HwNode::WIRE_LEN)?
        .checked_add(HwTreeHeader::WIRE_LEN)?;
    if blob.len() != span {
        return None;
    }
    Some(HwTreeNodes {
        header,
        records: blob.get(HwTreeHeader::WIRE_LEN..)?,
        remaining: count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compatible(text: &[u8]) -> HwMatchKey {
        HwMatchKey::compatible(text).expect("fits")
    }

    #[test]
    fn a_named_window_carries_its_name_and_covers_what_the_unnamed_one_would() {
        let named = HwResource::mmio_named(0xFE90_0700, 0x300, b"hdmi").expect("fits");
        assert!(named.is_window_named(b"hdmi"));
        assert!(!named.is_window_named(b"hd"));
        assert!(!HwResource::mmio(0xFE90_0700, 0x300).is_window_named(b"hdmi"));
        assert_eq!(named.register_window_base(), Some(0xFE90_0700));
        assert!(named.covers(&HwResource::mmio(0xFE90_0790, 4)));
        assert!(!named.covers(&HwResource::mmio(0xFE90_09F0, 0x20)));
        let full = HwResource::mmio_named(0, 1, b"metadata").expect("eight bytes fit");
        assert!(full.is_window_named(b"metadata"));
        assert_eq!(
            HwResource::from_bytes(&full.to_le_bytes()).expect("round trip"),
            full
        );
        for refused in [&b""[..], b"overlong!", b"nu\0l"] {
            assert_eq!(HwResource::mmio_named(0, 1, refused), None);
        }
    }

    #[test]
    fn a_self_node_round_trips_its_id_and_keys_in_order() {
        let keys = [
            compatible(b"vendor,soc-l2-intc"),
            compatible(b"vendor,l2-intc"),
        ];
        let record = HwSelfNode::new(42, &keys, BlkStatus::Reset).expect("fits");
        let decoded = HwSelfNode::from_bytes(&record.to_le_bytes()).expect("canonical");
        assert_eq!(decoded, record);
        assert_eq!(decoded.node(), 42);
        assert_eq!(decoded.match_keys(), keys);
        assert_eq!(decoded.ancestor_status(), BlkStatus::Reset);
    }

    #[test]
    fn a_self_node_refuses_too_many_keys_and_any_non_canonical_byte() {
        let key = compatible(b"vendor,hdmi0");
        assert_eq!(
            HwSelfNode::new(1, &[key; HW_NODE_MAX_MATCH_KEYS + 1], BlkStatus::Ok),
            Err(Errno::LengthOutOfRange)
        );
        let bytes = HwSelfNode::new(1, &[key], BlkStatus::Ok)
            .expect("fits")
            .to_le_bytes();
        assert_eq!(
            HwSelfNode::from_bytes(&bytes[..HwSelfNode::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );
        let mut count = bytes;
        count[4] = u8::try_from(HW_NODE_MAX_MATCH_KEYS + 1).expect("small");
        assert_eq!(HwSelfNode::from_bytes(&count), Err(Errno::LengthOutOfRange));
        let mut reserved = bytes;
        reserved[6] = 1;
        assert_eq!(HwSelfNode::from_bytes(&reserved), Err(Errno::BadMagic));
        let mut status = bytes;
        status[5] = 0xFF;
        assert!(
            HwSelfNode::from_bytes(&status).is_err(),
            "an unknown status"
        );
        let mut unused = bytes;
        unused[8 + HwMatchKey::WIRE_LEN + 3] = 1;
        assert_eq!(HwSelfNode::from_bytes(&unused), Err(Errno::BadMagic));
    }

    #[test]
    fn version_and_root_sentinel_are_frozen() {
        assert_eq!(HWTREE_VERSION_V1, 1);
        assert_eq!(HW_NODE_ROOT, u32::MAX);
    }

    #[test]
    fn hw_remove_flags_round_trip_and_reject_reserved_bits() {
        // The empty set is a surprise removal (not orderly).
        let empty = HwRemoveFlags::empty();
        assert_eq!(empty.bits(), 0);
        assert!(!empty.is_orderly());
        assert_eq!(HwRemoveFlags::default(), empty);

        // The one defined bit decodes and reports the orderly posture.
        let orderly = HwRemoveFlags::from_bits(HwRemoveFlags::ORDERLY.bits()).expect("defined bit");
        assert!(orderly.is_orderly());
        assert_eq!(orderly.bits(), 1);
        assert_eq!(HwRemoveFlags::from_bits(0), Ok(empty));

        // Every reserved bit is rejected at the boundary, fail-closed.
        assert_eq!(HwRemoveFlags::from_bits(0b10), Err(Errno::OutOfRange));
        assert_eq!(HwRemoveFlags::from_bits(u32::MAX), Err(Errno::OutOfRange));
        assert_eq!(
            HwRemoveFlags::from_bits(HwRemoveFlags::ORDERLY.bits() | 0b10),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn device_class_round_trips_and_rejects_unknown() {
        for class in [
            HwDeviceClass::Root,
            HwDeviceClass::Bus,
            HwDeviceClass::Cpu,
            HwDeviceClass::Memory,
            HwDeviceClass::Timer,
            HwDeviceClass::InterruptController,
            HwDeviceClass::Display,
            HwDeviceClass::Input,
            HwDeviceClass::Network,
            HwDeviceClass::Storage,
            HwDeviceClass::Serial,
            HwDeviceClass::Rtc,
            HwDeviceClass::Accelerator,
            HwDeviceClass::Audio,
            HwDeviceClass::Dma,
            HwDeviceClass::Iommu,
            HwDeviceClass::Other,
        ] {
            assert_eq!(HwDeviceClass::from_u16(class.as_u16()), Some(class));
        }
        assert_eq!(HwDeviceClass::from_u16(16), None);
        assert_eq!(HwDeviceClass::from_u16(64_000), None);
        assert_eq!(HwDeviceClass::default(), HwDeviceClass::Root);
    }

    #[test]
    fn every_device_class_has_its_own_name() {
        extern crate alloc;
        let names: alloc::collections::BTreeSet<&str> = (0..=u16::MAX)
            .filter_map(HwDeviceClass::from_u16)
            .map(HwDeviceClass::name)
            .collect();
        assert_eq!(names.len(), 17);
        assert!(names.iter().all(|name| !name.is_empty()));
        assert_eq!(HwDeviceClass::Dma.name(), "dma");
        assert_eq!(HwDeviceClass::Iommu.name(), "iommu");
    }

    #[test]
    fn an_iommu_stream_round_trips_canonically_and_confers_nothing() {
        let streams = IommuStreams::new(3, 0x0010, 4).unwrap();
        let fact = HwResource::iommu_stream(streams);
        assert_eq!(fact.kind(), Some(HwResourceKind::IommuStream));
        assert_eq!(fact.required_capability(), Ok(None));
        assert_eq!(fact.iommu_streams(), Ok(streams));
        assert_eq!(HwResource::from_bytes(&fact.to_le_bytes()), Ok(fact));
        assert!(streams.contains(0x0013) && !streams.contains(0x0014));
        assert!(!streams.contains(0x000F));
    }

    #[test]
    fn a_property_round_trips_and_confers_nothing() {
        let fact = HwResource::property(HwProperty::UsbInterface, 2);
        assert_eq!(fact.kind(), Some(HwResourceKind::Property));
        assert_eq!(fact.required_capability(), Ok(None));
        assert_eq!(fact.property_value(), Ok((HwProperty::UsbInterface, 2)));
        assert_eq!(HwResource::from_bytes(&fact.to_le_bytes()), Ok(fact));
        assert_eq!(
            HwResource::endpoint(2).property_value(),
            Err(Errno::OutOfRange)
        );
        assert!(!fact.covers(&fact), "a property is stated, never delegated");
        for key in HwProperty::ALL {
            assert_eq!(HwProperty::from_u32(key.as_u32()), Some(*key));
        }
        assert_eq!(HwProperty::from_u32(0), None);
    }

    #[test]
    fn a_volume_grant_covers_exactly_its_volume_and_needs_the_serving_capability() {
        let grant = HwResource::volume(0x5E_0001);
        assert_eq!(grant.kind(), Some(HwResourceKind::Volume));
        assert_eq!(grant.volume_id(), Some(0x5E_0001));
        assert_eq!(
            HwResourceKind::Volume.required_capability(),
            Some(CapabilityId::FS_SERVE)
        );
        let wire = HwResource::from_bytes(&grant.to_le_bytes()).expect("decodes");
        assert_eq!(wire.volume_id(), Some(0x5E_0001));
        assert!(grant.covers(&HwResource::volume(0x5E_0001)));
        assert!(
            !grant.covers(&HwResource::volume(0x5E_0002)),
            "another volume"
        );
        assert!(
            !grant.covers(&HwResource::endpoint(0x5E_0001)),
            "another kind"
        );
        assert_eq!(HwResource::endpoint(9).volume_id(), None);
    }

    #[test]
    fn a_doorbell_is_whole_pages_survives_the_wire_and_covers_nothing() {
        let doorbell = HwResource::msi_doorbell(0x0809_0000, 0x1000).expect("a page");
        assert_eq!(doorbell.kind(), Some(HwResourceKind::MsiDoorbell));
        assert_eq!(doorbell.doorbell_window(), Ok(0x0809_0000..0x0809_1000));
        assert_eq!(HwResourceKind::MsiDoorbell.required_capability(), None);
        let wire = HwResource::from_bytes(&doorbell.to_le_bytes()).expect("decodes");
        assert_eq!(wire.doorbell_window(), Ok(0x0809_0000..0x0809_1000));
        for (base, len) in [(0x0809_0040, 0x1000), (0x0809_0000, 0x40), (0x0809_0000, 0)] {
            assert_eq!(
                HwResource::msi_doorbell(base, len),
                Err(Errno::LengthOutOfRange),
                "{base:#x}+{len:#x}"
            );
        }
        assert_eq!(
            HwResource::msi_doorbell(!0xFFF, 0x2000),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            HwResource::mmio(0x0809_0000, 0x1000).doorbell_window(),
            Err(Errno::OutOfRange)
        );
        assert!(
            !doorbell.covers(&doorbell),
            "only discovery states a doorbell, so no publisher's grant covers one"
        );
    }

    #[test]
    fn a_block_unit_states_its_medium_and_nothing_malformed_reads_as_one() {
        use crate::blkio::{BlkRemovability, BlkRotation, BlkRotationEvidence, BlkTransport};

        let medium = BlkMedium::of_transport(BlkTransport::Usb)
            .with_rotation(BlkRotation::from_rate_field(
                7200,
                BlkRotationEvidence::RotationRateVpd,
            ))
            .with_removability(BlkRemovability::from_rmb(true));
        let mut node = HwNode::new(12, HW_NODE_ROOT_ID, HwDeviceClass::Storage);
        assert_eq!(node.block_medium(), None);
        node.push_resource(HwResource::block_medium(medium))
            .unwrap();
        assert!(!node.states_discovery_only());
        let wire = HwNode::from_bytes(&node.to_le_bytes()).expect("decodes");
        assert_eq!(wire.block_medium(), Some(medium));

        let mut forged = HwNode::new(13, HW_NODE_ROOT_ID, HwDeviceClass::Storage);
        forged
            .push_resource(HwResource::property(HwProperty::BlockMedium, u64::MAX))
            .unwrap();
        assert_eq!(forged.block_medium(), None);
    }

    #[test]
    fn a_kernel_driven_node_says_so_and_no_other_does() {
        let mut node = HwNode::new(4, HW_NODE_ROOT_ID, HwDeviceClass::InterruptController);
        assert!(!node.is_kernel_driven());
        node.push_resource(HwResource::property(HwProperty::UsbInterface, 3))
            .unwrap();
        assert!(!node.is_kernel_driven());
        node.push_resource(HwResource::property(HwProperty::KernelDriven, 1))
            .unwrap();
        assert!(node.is_kernel_driven());
        assert_eq!(
            HwNode::from_bytes(&node.to_le_bytes()).map(|n| n.is_kernel_driven()),
            Ok(true)
        );
    }

    #[test]
    fn only_the_platform_s_own_facts_are_discovery_only() {
        assert!(HwProperty::ALL
            .iter()
            .copied()
            .filter(|key| key.discovery_only())
            .eq([
                HwProperty::KernelDriven,
                HwProperty::ConsoleHost,
                HwProperty::GpioHeaderLines,
                HwProperty::ThermalCalibration,
                HwProperty::ThermalZone,
                HwProperty::IoRail,
                HwProperty::PowerRail,
            ]));
        let mut node = HwNode::new(9, HW_NODE_ROOT_ID, HwDeviceClass::Display);
        node.push_resource(HwResource::property(HwProperty::RadioCoexistence, 1))
            .unwrap();
        assert!(!node.states_discovery_only());
        assert_eq!(node.property(HwProperty::ConsoleHost), None);
        node.push_resource(HwResource::property(HwProperty::ConsoleHost, 1))
            .unwrap();
        assert!(node.states_discovery_only());
        assert_eq!(node.property(HwProperty::ConsoleHost), Some(1));
        assert_eq!(node.property(HwProperty::RadioCoexistence), Some(1));
        assert_eq!(
            HwNode::from_bytes(&node.to_le_bytes()).map(|n| n.states_discovery_only()),
            Ok(true)
        );
    }

    #[test]
    fn a_node_states_its_rails_through_the_wire_and_nothing_malformed_reads_as_one() {
        let io = IoRail {
            line: 4,
            level_1v8: Some(true),
            level_3v3: Some(false),
            settle_us: 5000,
        };
        let power = PowerRail {
            line: 6,
            active_low: false,
            startup_us: 0,
            off_on_us: 3000,
        };
        let mut node = HwNode::new(5, HW_NODE_ROOT_ID, HwDeviceClass::Storage);
        assert_eq!((node.io_rail(), node.power_rail()), (None, None));
        node.push_resource(HwResource::io_rail(io)).unwrap();
        node.push_resource(HwResource::power_rail(power).expect("fits"))
            .unwrap();
        assert!(node.states_discovery_only());
        let wire = HwNode::from_bytes(&node.to_le_bytes()).expect("decodes");
        assert_eq!((wire.io_rail(), wire.power_rail()), (Some(io), Some(power)));

        let mut forged = HwNode::new(6, HW_NODE_ROOT_ID, HwDeviceClass::Storage);
        forged
            .push_resource(HwResource::property(HwProperty::IoRail, u64::MAX))
            .unwrap();
        forged
            .push_resource(HwResource::property(HwProperty::PowerRail, u64::MAX))
            .unwrap();
        assert_eq!((forged.io_rail(), forged.power_rail()), (None, None));
    }

    #[test]
    fn a_power_rail_too_slow_for_its_record_is_not_stated() {
        let rail = PowerRail {
            line: 6,
            active_low: false,
            startup_us: PowerRail::MAX_DELAY_US + 1,
            off_on_us: 0,
        };
        assert_eq!(HwResource::power_rail(rail), None);
    }

    #[test]
    fn a_property_refuses_every_non_canonical_field() {
        let good = HwResource::property(HwProperty::UsbInterface, 0);
        let unknown_key = u8::try_from(HwProperty::ALL.len() + 1).expect("few keys");
        for (at, value) in [(2, 1u8), (4, 1), (16, 2), (8, unknown_key)] {
            let mut wire = good.to_le_bytes();
            wire[at] = value;
            assert_eq!(
                HwResource::from_bytes(&wire).and_then(|fact| fact.property_value()),
                Err(Errno::BadMagic),
                "byte {at}"
            );
        }
    }

    #[test]
    fn an_iommu_stream_refuses_every_non_canonical_field() {
        assert_eq!(IommuStreams::new(1, 0, 0), Err(Errno::LengthOutOfRange));
        assert_eq!(
            IommuStreams::new(1, u32::MAX, 2),
            Err(Errno::LengthOutOfRange)
        );
        assert!(IommuStreams::new(1, u32::MAX, 1).is_ok());
        let good = HwResource::iommu_stream(IommuStreams::new(3, 8, 1).unwrap());
        let mut wire = good.to_le_bytes();
        wire[4] = 1;
        assert_eq!(
            HwResource::from_bytes(&wire).unwrap().iommu_streams(),
            Err(Errno::BadMagic)
        );
        let mut wire = good.to_le_bytes();
        wire[2] = u8::try_from(CapabilityId::MEM_DMA.as_u16()).unwrap();
        assert_eq!(
            HwResource::from_bytes(&wire).unwrap().iommu_streams(),
            Err(Errno::BadMagic)
        );
        let mut wire = good.to_le_bytes();
        wire[12] = 1;
        assert_eq!(
            HwResource::from_bytes(&wire).unwrap().iommu_streams(),
            Err(Errno::BadMagic),
            "a unit id past 32 bits"
        );
        let mut wire = good.to_le_bytes();
        wire[16..24].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            HwResource::from_bytes(&wire).unwrap().iommu_streams(),
            Err(Errno::BadMagic),
            "no streams"
        );
        assert_eq!(
            HwResource::mmio(0, 0x1000).iommu_streams(),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn an_iommu_stream_covers_only_its_own_streams_on_its_own_unit() {
        let parent = HwResource::iommu_stream(IommuStreams::new(3, 0x100, 8).unwrap());
        let inside = HwResource::iommu_stream(IommuStreams::new(3, 0x104, 4).unwrap());
        let whole = HwResource::iommu_stream(IommuStreams::new(3, 0x100, 8).unwrap());
        let straddles = HwResource::iommu_stream(IommuStreams::new(3, 0x106, 4).unwrap());
        let neighbour = HwResource::iommu_stream(IommuStreams::new(3, 0x108, 1).unwrap());
        let other_unit = HwResource::iommu_stream(IommuStreams::new(4, 0x104, 1).unwrap());
        assert!(parent.covers(&inside));
        assert!(parent.covers(&whole));
        assert!(!parent.covers(&straddles));
        assert!(!parent.covers(&neighbour));
        assert!(!parent.covers(&other_unit));
        assert!(!inside.covers(&parent));
        assert!(!parent.covers(&HwResource::dma(0, 0, crate::DmaCoherence::Snooped)));
    }

    #[test]
    fn an_interrupt_gate_round_trips_and_no_grant_can_state_one() {
        let gate = IrqGate {
            enables: 0xFE30_0038,
            status: 0xFE30_0030,
        };
        let fact = HwResource::irq_gate(gate);
        assert_eq!(fact.kind(), Some(HwResourceKind::IrqGate));
        assert_eq!(
            fact.required_capability(),
            Ok(None),
            "a fact authorises nothing"
        );
        assert_eq!(fact.gate(), Ok(gate));
        assert_eq!(HwResource::from_bytes(&fact.to_le_bytes()), Ok(fact));
        assert_eq!(
            HwResource::mmio(0xFE30_0000, 0x100).gate(),
            Err(Errno::OutOfRange)
        );
        assert!(
            !fact.covers(&fact),
            "only discovery states one: no emitter can delegate it"
        );
        assert!(!HwResource::mmio(0xFE30_0000, 0x100).covers(&fact));

        let refused = |offset: usize, byte: u8| {
            let mut wire = fact.to_le_bytes();
            wire[offset] = byte;
            HwResource::from_bytes(&wire).unwrap().gate()
        };
        assert_eq!(refused(8, 0x3A), Err(Errno::BadMagic), "unaligned enables");
        assert_eq!(refused(24, 0x32), Err(Errno::BadMagic), "unaligned status");
        assert_eq!(refused(24, 0x38), Err(Errno::BadMagic), "one register");
        assert_eq!(refused(16, 2), Err(Errno::BadMagic), "not 32-bit registers");
        assert_eq!(
            refused(4, 1),
            Err(Errno::BadMagic),
            "a flag it defines no use for"
        );
    }

    #[test]
    fn an_iommu_alias_round_trips_and_covers_only_aliases_inside_it() {
        let streams = IommuStreams::new(3, 0x0200, 1).unwrap();
        let alias = HwResource::iommu_alias(streams);
        assert_eq!(alias.kind(), Some(HwResourceKind::IommuAlias));
        assert_eq!(alias.required_capability(), Ok(None));
        assert_eq!(alias.iommu_aliases(), Ok(streams));
        assert_eq!(alias.iommu_streams(), Err(Errno::OutOfRange));
        assert_eq!(HwResource::from_bytes(&alias.to_le_bytes()), Ok(alias));

        let range = HwResource::iommu_alias(IommuStreams::new(3, 0x0200, 8).unwrap());
        assert!(range.covers(&alias));
        assert!(!alias.covers(&range));
        let own = HwResource::iommu_stream(streams);
        assert!(
            !alias.covers(&own),
            "an alias never becomes a function's own stream"
        );
        assert!(!own.covers(&alias), "nor a stream an alias");
        let elsewhere = HwResource::iommu_alias(IommuStreams::new(4, 0x0200, 1).unwrap());
        assert!(!range.covers(&elsewhere));

        let mut wire = alias.to_le_bytes();
        wire[4] = 1;
        assert_eq!(
            HwResource::from_bytes(&wire).unwrap().iommu_aliases(),
            Err(Errno::BadMagic)
        );
    }

    #[test]
    fn a_dma_context_grant_round_trips_needs_the_dma_capability_and_covers_nothing() {
        let context = HwResource::dma_context_grant(3, 7, 0x8_1000);
        assert_eq!(context.kind(), Some(HwResourceKind::DmaContext));
        assert_eq!(
            context.required_capability(),
            Ok(Some(CapabilityId::MEM_DMA))
        );
        assert_eq!(context.dma_context(), Ok((3, 7, 0x8_1000)));
        assert_eq!(HwResource::from_bytes(&context.to_le_bytes()), Ok(context));
        assert!(!context.covers(&context), "no driver hands one on");
        assert_eq!(
            HwResource::reset(1, 0).dma_context(),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn a_node_s_resets_and_power_domains_are_its_facts_of_each_kind_in_order() {
        let mut node = HwNode::new(9, HW_NODE_ROOT_ID, HwDeviceClass::Display);
        for resource in [
            HwResource::reset(7, 2),
            HwResource::mmio(0x1000, 0x100),
            HwResource::power_domain(7, 1),
            HwResource::reset(3, 0),
        ] {
            node.push_resource(resource).unwrap();
        }
        assert!(node.resets().eq([(7, 2), (3, 0)]));
        assert!(node.power_domains().eq([(7, 1)]));
        let bare = HwNode::new(10, HW_NODE_ROOT_ID, HwDeviceClass::Display);
        assert_eq!(bare.resets().chain(bare.power_domains()).count(), 0);
    }

    #[test]
    fn a_reset_and_a_power_domain_round_trip_and_cover_nothing() {
        let reset = HwResource::reset(7, 0);
        let power = HwResource::power_domain(7, 1);
        assert_eq!(reset.kind(), Some(HwResourceKind::Reset));
        assert_eq!(power.kind(), Some(HwResourceKind::PowerDomain));
        assert_eq!(
            reset.required_capability(),
            Ok(None),
            "a fact grants nothing"
        );
        assert_eq!(reset.reset_provider(), Ok((7, 0)));
        assert_eq!(power.power_domain_provider(), Ok((7, 1)));
        assert_eq!(reset.power_domain_provider(), Err(Errno::OutOfRange));
        assert_eq!(power.reset_provider(), Err(Errno::OutOfRange));
        for fact in [reset, power] {
            assert_eq!(HwResource::from_bytes(&fact.to_le_bytes()), Ok(fact));
            assert!(!fact.covers(&fact), "no bus driver hands one to a child");
        }
        for (at, value) in [(2, 1u8), (4, 1), (16, 2), (12, 1)] {
            let mut wire = reset.to_le_bytes();
            wire[at] = value;
            assert_eq!(
                HwResource::from_bytes(&wire).and_then(|fact| fact.reset_provider()),
                Err(Errno::BadMagic),
                "byte {at}"
            );
        }
    }

    #[test]
    fn an_iommu_group_round_trips_and_covers_only_itself() {
        let group = IommuGroup::new(3, 0x0018);
        let fact = HwResource::iommu_group_member(group);
        assert_eq!(fact.kind(), Some(HwResourceKind::IommuGroup));
        assert_eq!(fact.required_capability(), Ok(None));
        assert_eq!(fact.iommu_group(), Ok(group));
        assert_eq!(HwResource::from_bytes(&fact.to_le_bytes()), Ok(fact));
        assert!(fact.covers(&fact));
        for other in [IommuGroup::new(3, 0x0019), IommuGroup::new(4, 0x0018)] {
            assert!(!fact.covers(&HwResource::iommu_group_member(other)));
        }
        assert!(!HwResource::iommu_stream(IommuStreams::new(3, 0, 0x100).unwrap()).covers(&fact));

        for (at, value) in [(2, 1u8), (4, 1), (16, 2), (12, 1), (28, 1)] {
            let mut wire = fact.to_le_bytes();
            wire[at] = value;
            assert_eq!(
                HwResource::from_bytes(&wire).and_then(|fact| fact.iommu_group()),
                Err(Errno::BadMagic),
                "byte {at}"
            );
        }
        assert_eq!(
            HwResource::dma(0, 0, crate::DmaCoherence::Snooped).iommu_group(),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn an_iommu_reserved_window_is_whole_pages_and_covers_only_itself() {
        let window =
            IommuReservedWindow::new(0x10, 0x7b80_0000, 0x0480_0000, ReservedAccess::ReadWrite)
                .unwrap();
        let resource = HwResource::iommu_reserved_window(window);
        assert_eq!(resource.kind(), Some(HwResourceKind::IommuReserved));
        assert_eq!(resource.required_capability(), Ok(None));
        assert_eq!(resource.iommu_reserved(), Ok(window));
        assert_eq!(
            HwResource::from_bytes(&resource.to_le_bytes()),
            Ok(resource)
        );
        assert!(resource.covers(&resource));
        let other = HwResource::iommu_reserved_window(
            IommuReservedWindow::new(0x11, 0x7b80_0000, 0x0480_0000, ReservedAccess::ReadWrite)
                .unwrap(),
        );
        assert!(!resource.covers(&other));
        for (base, len) in [
            (0x1000, 0),
            (0x1001, 0x1000),
            (0x1000, 0x800),
            (u64::MAX - 0xFFF, 0x2000),
        ] {
            assert_eq!(
                IommuReservedWindow::new(1, base, len, ReservedAccess::Read),
                Err(Errno::LengthOutOfRange)
            );
        }
        assert_eq!(
            HwResource::dma(0, 0, crate::DmaCoherence::Snooped).iommu_reserved(),
            Err(Errno::OutOfRange)
        );
    }

    /// A window's access survives the tree, and a window naming none is
    /// refused rather than read as any.
    #[test]
    fn a_reserved_window_keeps_its_access_and_one_naming_none_is_refused() {
        for access in [
            ReservedAccess::Read,
            ReservedAccess::Write,
            ReservedAccess::ReadWrite,
        ] {
            let window = IommuReservedWindow::new(3, 0x1000, 0x1000, access).unwrap();
            let resource = HwResource::iommu_reserved_window(window);
            assert_eq!(
                resource
                    .iommu_reserved()
                    .map(super::IommuReservedWindow::access),
                Ok(access)
            );
        }
        let none = HwResource::new_xlate(HwResourceKind::IommuReserved, 0x1000, 0x1000, 0, 3);
        assert_eq!(none.iommu_reserved(), Err(Errno::BadMagic));
        let stray = HwResource::new_xlate(HwResourceKind::IommuReserved, 0x1000, 0x1000, 0b111, 3);
        assert_eq!(stray.iommu_reserved(), Err(Errno::BadMagic));
    }

    #[test]
    fn match_kind_round_trips_and_rejects_unknown() {
        for kind in [
            HwMatchKind::Compatible,
            HwMatchKind::Pci,
            HwMatchKind::Usb,
            HwMatchKind::Virtio,
            HwMatchKind::Sdio,
        ] {
            assert_eq!(HwMatchKind::from_u16(kind.as_u16()), Some(kind));
        }
        assert_eq!(HwMatchKind::from_u16(5), None);
    }

    #[test]
    fn compatible_match_key_round_trips() {
        let key = HwMatchKey::compatible(b"riscv,clint0").expect("fits");
        assert_eq!(key.kind(), Some(HwMatchKind::Compatible));
        assert_eq!(key.compatible_bytes(), b"riscv,clint0");
        let bytes = key.to_le_bytes();
        assert_eq!(bytes.len(), HwMatchKey::WIRE_LEN);
        let back = HwMatchKey::from_bytes(&bytes).expect("decode");
        assert_eq!(back, key);
    }

    #[test]
    fn a_compile_time_compatible_key_is_the_run_time_one() {
        const KEY: HwMatchKey = crate::compatible_key!(b"vendor,gpio");
        assert_eq!(KEY, compatible(b"vendor,gpio"));
    }

    #[test]
    fn numeric_match_keys_round_trip() {
        let pci = HwMatchKey::pci(0x1af4, 0x1000, 0x0002_0000);
        assert_eq!(pci.kind(), Some(HwMatchKind::Pci));
        assert_eq!(pci.vendor(), 0x1af4);
        assert_eq!(pci.product(), 0x1000);
        assert_eq!(pci.class(), 0x0002_0000);
        assert_eq!(HwMatchKey::from_bytes(&pci.to_le_bytes()).unwrap(), pci);

        let usb = HwMatchKey::usb(0x046d, 0xc52b, 0x03);
        assert_eq!(usb.kind(), Some(HwMatchKind::Usb));
        assert_eq!(HwMatchKey::from_bytes(&usb.to_le_bytes()).unwrap(), usb);

        let sdio = HwMatchKey::sdio(0x02d0, 0xa9a6);
        assert_eq!(sdio.kind(), Some(HwMatchKind::Sdio));
        assert_eq!(HwMatchKey::from_bytes(&sdio.to_le_bytes()).unwrap(), sdio);
        assert!(
            HwMatchKey::sdio(0x02d0, 0).matches(&sdio),
            "a wildcard card"
        );
        assert!(!HwMatchKey::sdio(0x02d0, 0xa9a7).matches(&sdio));
        for unbounded in [HwMatchKey::sdio(0, 0), HwMatchKey::sdio(0, 0xa9a6)] {
            assert!(
                !unbounded.matches(&sdio),
                "no class bounds an SDIO key, so a vendor wildcard binds nothing"
            );
        }
        assert!(
            !HwMatchKey::usb(0x02d0, 0xa9a6, 0).matches(&sdio),
            "another bus's identical codes"
        );
        let mut classed = sdio.to_le_bytes();
        classed[8] = 1;
        assert_eq!(
            HwMatchKey::from_bytes(&classed),
            Err(Errno::BadMagic),
            "an SDIO key carries no class"
        );

        let virtio = HwMatchKey::virtio(2);
        assert_eq!(virtio.kind(), Some(HwMatchKind::Virtio));
        assert_eq!(virtio.class(), 2);
        assert_eq!(virtio.compatible_bytes(), b"");
        assert_eq!(
            HwMatchKey::from_bytes(&virtio.to_le_bytes()).unwrap(),
            virtio
        );
    }

    #[test]
    fn match_key_rejects_overlong_compatible() {
        let too_long = [b'a'; HW_COMPATIBLE_MAX + 1];
        assert_eq!(
            HwMatchKey::compatible(&too_long),
            Err(Errno::LengthOutOfRange)
        );
        // The boundary length is accepted.
        let exact = [b'a'; HW_COMPATIBLE_MAX];
        assert!(HwMatchKey::compatible(&exact).is_ok());
    }

    #[test]
    fn match_key_decode_rejects_short_and_bad_kind() {
        assert_eq!(HwMatchKey::from_bytes(&[]), Err(Errno::BufferTooSmall));
        let mut bytes = HwMatchKey::pci(1, 2, 3).to_le_bytes();
        put_u16(&mut bytes, 0, 99);
        assert_eq!(HwMatchKey::from_bytes(&bytes), Err(Errno::OutOfRange));
    }

    /// A key hiding bytes no comparison reads is refused, so every key a
    /// decoder accepts re-encodes to the bytes it came from.
    #[test]
    fn match_key_decode_refuses_every_non_canonical_byte() {
        let compatible = HwMatchKey::compatible(b"vendor,l2-intc").expect("fits");
        let canonical = compatible.to_le_bytes();
        assert_eq!(HwMatchKey::from_bytes(&canonical), Ok(compatible));
        let dirty = |offset: usize, bytes: [u8; HwMatchKey::WIRE_LEN]| {
            let mut dirty = bytes;
            dirty[offset] = 0x9D;
            HwMatchKey::from_bytes(&dirty)
        };
        // The reserved byte, a numeric field a string key does not use, and a
        // byte past the string.
        for offset in [3, 4, 8, 12 + b"vendor,l2-intc".len()] {
            assert_eq!(
                dirty(offset, canonical),
                Err(Errno::BadMagic),
                "offset {offset}"
            );
        }
        let virtio = HwMatchKey::virtio(4).to_le_bytes();
        for offset in [2, 6, 12] {
            assert!(dirty(offset, virtio).is_err(), "offset {offset}");
        }
        let pci = HwMatchKey::pci(0xABCD, 0x1234, 0x000C_0330).to_le_bytes();
        assert_eq!(dirty(12, pci), Err(Errno::BadMagic));
    }

    #[test]
    fn register_window_base_selects_the_addressing_space_per_kind() {
        // An MMIO window is named by its CPU base.
        assert_eq!(
            HwResource::mmio(0x1000_0000, 0x1000).register_window_base(),
            Some(0x1000_0000)
        );
        // A bus window is named by its far-side (translated) base.
        assert_eq!(
            HwResource::bus_window(0x6_0000_0000, 0x2000, 0x4000_0000).register_window_base(),
            Some(0x4000_0000)
        );
        // Non-window resources are not mappable register windows.
        assert_eq!(
            HwResource::dma(0x8000_0000, 0, crate::DmaCoherence::Snooped).register_window_base(),
            None
        );
        assert_eq!(HwResource::irq(33, 1).register_window_base(), None);
        assert_eq!(HwResource::port(0x60, 8).register_window_base(), None);
    }

    #[test]
    fn bind_key_matches_exactly_and_by_wildcard() {
        // A fully-specified PCI bind key matches only its exact device.
        let exact = HwMatchKey::pci(0xABCD, 0x1234, 0x0C_0330);
        let controller = HwMatchKey::pci(0xABCD, 0x1234, 0x0C_0330);
        let other_vendor = HwMatchKey::pci(0x8086, 0x1234, 0x0C_0330);
        assert!(exact.matches(&controller));
        assert!(!exact.matches(&other_vendor));

        // A class-wildcard bind key (vendor/device 0) binds any xHCI host,
        // whatever its vendor/device, but not a different class.
        let any_xhci = HwMatchKey::pci(0, 0, 0x0C_0330);
        assert!(any_xhci.matches(&controller));
        assert!(any_xhci.matches(&other_vendor));
        assert!(!any_xhci.matches(&HwMatchKey::pci(0xABCD, 0x1234, 0x0C_0300)));

        // The wildcard is one-directional: a concrete *device* key never
        // widens — a device advertising vendor 0 does not match a bind key
        // demanding a specific vendor.
        assert!(!exact.matches(&HwMatchKey::pci(0, 0, 0x0C_0330)));
    }

    #[test]
    fn bind_key_match_respects_kind_and_compatible_bytes() {
        // Different kinds never match, even with equal numeric payloads.
        let pci = HwMatchKey::pci(0, 0, 7);
        let usb = HwMatchKey::usb(0, 0, 7);
        assert!(!pci.matches(&usb));
        assert!(!usb.matches(&pci));

        // Compatible keys match byte-for-byte only.
        let a = HwMatchKey::compatible(b"vendor,pcie").unwrap();
        let same = HwMatchKey::compatible(b"vendor,pcie").unwrap();
        let diff = HwMatchKey::compatible(b"vendor,sd-host").unwrap();
        assert!(a.matches(&same));
        assert!(!a.matches(&diff));

        // Virtio keys match on device id; a USB HID boot pair is selected
        // per-protocol.
        assert!(HwMatchKey::virtio(2).matches(&HwMatchKey::virtio(2)));
        assert!(!HwMatchKey::virtio(2).matches(&HwMatchKey::virtio(1)));
        let kbd = HwMatchKey::usb(0, 0, 0x03_01_01);
        assert!(kbd.matches(&HwMatchKey::usb(0x046D, 0xC52B, 0x03_01_01)));
        assert!(!kbd.matches(&HwMatchKey::usb(0x046D, 0xC52B, 0x03_01_02)));
    }

    #[test]
    fn resource_capability_mapping_is_correct() {
        for (kind, expected) in [
            (HwResourceKind::Mmio, Some(CapabilityId::MMIO_MAP)),
            (HwResourceKind::Port, Some(CapabilityId::MMIO_MAP)),
            (HwResourceKind::Irq, Some(CapabilityId::IRQ_BIND)),
            (HwResourceKind::Dma, Some(CapabilityId::MEM_DMA)),
            (HwResourceKind::BusWindow, Some(CapabilityId::MMIO_MAP)),
            (HwResourceKind::Endpoint, Some(CapabilityId::IPC_ENDPOINT)),
            (HwResourceKind::Shared, Some(CapabilityId::SHM)),
            (HwResourceKind::Framebuffer, Some(CapabilityId::MMIO_MAP)),
            (HwResourceKind::MemoryRegion, Some(CapabilityId::MMIO_MAP)),
            // A discovered fact, not a handle: nothing gates observing it.
            (HwResourceKind::LinkAddress, None),
        ] {
            assert_eq!(kind.required_capability(), expected, "{kind:?}");
        }
    }

    #[test]
    fn the_windows_mmio_map_maps_are_one_set() {
        let windows = [
            HwResourceKind::Mmio,
            HwResourceKind::BusWindow,
            HwResourceKind::Framebuffer,
            HwResourceKind::MemoryRegion,
        ];
        for kind in HwResourceKind::ALL {
            assert_eq!(kind.is_window(), windows.contains(kind), "{kind:?}");
        }
    }

    #[test]
    fn a_memory_region_carries_its_id_and_nothing_else_reads_as_one() {
        let region = HwResource::memory_region(0x80_0000_0000, 0x400_0000, 1);
        assert_eq!(region.kind(), Some(HwResourceKind::MemoryRegion));
        assert_eq!(
            (region.base(), region.length()),
            (0x80_0000_0000, 0x400_0000)
        );
        assert_eq!(region.memory_region_id(), Some(1));
        assert_eq!(
            region.required_capability(),
            Ok(Some(CapabilityId::MMIO_MAP))
        );
        let round = HwResource::from_bytes(&region.to_le_bytes()).expect("decodes");
        assert_eq!(round.memory_region_id(), Some(1));
        for other in [
            HwResource::mmio(0x80_0000_0000, 0x400_0000),
            HwResource::memory_region(0x1000, 0, 1),
            HwResource::memory_region(u64::MAX, 2, 1),
            HwResource::new_xlate(HwResourceKind::MemoryRegion, 0x1000, 0x1000, 1, 1),
            HwResource::new_xlate(HwResourceKind::MemoryRegion, 0x1000, 0x1000, 0, 0x100),
        ] {
            assert_eq!(other.memory_region_id(), None, "{other:?}");
        }
    }

    #[test]
    fn framebuffer_resource_round_trips_its_mode() {
        let mode = DisplayMode {
            width_px: 1280,
            height_px: 720,
            stride_bytes: 5120,
            format: DisplayFormat::Bgra8888,
        };
        let fb = HwResource::framebuffer(0x4000_0000, &mode, FramebufferMemory::WriteCombine)
            .expect("valid mode");
        assert_eq!(fb.kind(), Some(HwResourceKind::Framebuffer));
        assert_eq!(fb.base(), 0x4000_0000);
        assert_eq!(fb.length(), 5120 * 720);
        assert_eq!(fb.required_capability(), Ok(Some(CapabilityId::MMIO_MAP)));
        assert_eq!(fb.register_window_base(), Some(0x4000_0000));
        assert_eq!(fb.framebuffer_mode(), Ok(mode));
        assert_eq!(HwResource::from_bytes(&fb.to_le_bytes()).unwrap(), fb);
        assert_eq!(
            HwResourceKind::from_u16(7),
            Some(HwResourceKind::Framebuffer)
        );
    }

    #[test]
    fn framebuffer_mode_carries_both_geometry_halves_whole() {
        // The widest geometry the constructor admits — a `u32` stride caps
        // the width at four bytes per pixel, the height has its whole half.
        // Every other fixture here stays inside sixteen bits, so a decode
        // narrowed to those would pass them and fail this.
        let mode = DisplayMode {
            width_px: 0x3FFF_FFFF,
            height_px: 0xFFFF_FFFF,
            stride_bytes: 0xFFFF_FFFC,
            format: DisplayFormat::Rgba8888,
        };
        let fb = HwResource::framebuffer(0x8000_0000, &mode, FramebufferMemory::WriteBack)
            .expect("the widest legal geometry is admitted");
        assert_eq!(fb.framebuffer_mode(), Ok(mode));
        assert_eq!(
            HwResource::from_bytes(&fb.to_le_bytes())
                .expect("decodes")
                .framebuffer_mode(),
            Ok(mode)
        );

        // The halves are independent: swapping them is a different geometry,
        // so a decode that read one half for the other cannot pass both.
        let swapped = DisplayMode {
            width_px: 3,
            height_px: 5,
            stride_bytes: 12,
            format: DisplayFormat::Rgba8888,
        };
        let fb = HwResource::framebuffer(0x1000, &swapped, FramebufferMemory::WriteBack)
            .expect("valid mode");
        assert_eq!(fb.framebuffer_mode(), Ok(swapped));
    }

    #[test]
    fn framebuffer_resource_round_trips_its_memory_policy() {
        let mode = DisplayMode {
            width_px: 1280,
            height_px: 720,
            stride_bytes: 5120,
            format: DisplayFormat::Bgra8888,
        };
        for memory in [
            FramebufferMemory::WriteBack,
            FramebufferMemory::WriteCombine,
        ] {
            let fb = HwResource::framebuffer(0x4000_0000, &mode, memory).expect("valid mode");
            assert_eq!(fb.framebuffer_memory(), Ok(memory));
            let decoded = HwResource::from_bytes(&fb.to_le_bytes()).expect("resource decodes");
            assert_eq!(decoded.framebuffer_memory(), Ok(memory));
        }
    }

    #[test]
    fn framebuffer_constructor_refuses_degenerate_modes() {
        let mode = |w: u32, h: u32, stride: u32| DisplayMode {
            width_px: w,
            height_px: h,
            stride_bytes: stride,
            format: DisplayFormat::Rgba8888,
        };
        assert_eq!(
            HwResource::framebuffer(0, &mode(0, 720, 5120), FramebufferMemory::WriteCombine),
            Err(Errno::LengthOutOfRange)
        );
        assert_eq!(
            HwResource::framebuffer(0, &mode(1280, 0, 5120), FramebufferMemory::WriteCombine),
            Err(Errno::LengthOutOfRange)
        );
        // A stride that cannot hold one 1280-px scanline (needs 5120).
        assert_eq!(
            HwResource::framebuffer(0, &mode(1280, 720, 5119), FramebufferMemory::WriteCombine,),
            Err(Errno::LengthOutOfRange)
        );
    }

    #[test]
    fn framebuffer_mode_decode_fails_closed_on_hostile_fields() {
        let mode = DisplayMode {
            width_px: 4,
            height_px: 2,
            stride_bytes: 16,
            format: DisplayFormat::Bgra8888,
        };
        let good = HwResource::framebuffer(0x1000, &mode, FramebufferMemory::WriteCombine)
            .expect("valid mode");
        let valid_flags = u32::from(DisplayFormat::Bgra8888.as_u8())
            | (u32::from(FramebufferMemory::WriteCombine.as_u8())
                << HwResource::FRAMEBUFFER_MEMORY_SHIFT);

        // Not a framebuffer resource at all.
        assert_eq!(
            HwResource::mmio(0x1000, 32).framebuffer_mode(),
            Err(Errno::OutOfRange)
        );
        // Reserved flag bits / unknown format byte.
        let dirty_flags = HwResource::new(
            HwResourceKind::Framebuffer,
            0x1000,
            32,
            valid_flags | 0x1_0000,
        );
        assert_eq!(dirty_flags.framebuffer_mode(), Err(Errno::BadMagic));
        let bad_format = HwResource::new(
            HwResourceKind::Framebuffer,
            0x1000,
            32,
            (valid_flags & !HwResource::FRAMEBUFFER_FORMAT_MASK) | 9,
        );
        assert_eq!(bad_format.framebuffer_mode(), Err(Errno::OutOfRange));
        // Zero geometry, a non-exact length, an undersized stride.
        let zero_geo =
            HwResource::new_xlate(HwResourceKind::Framebuffer, 0x1000, 32, valid_flags, 0);
        assert_eq!(zero_geo.framebuffer_mode(), Err(Errno::LengthOutOfRange));
        let ragged = HwResource::new_xlate(
            HwResourceKind::Framebuffer,
            0x1000,
            33,
            valid_flags,
            4 | (2u64 << 32),
        );
        assert_eq!(ragged.framebuffer_mode(), Err(Errno::LengthOutOfRange));
        let thin = HwResource::new_xlate(
            HwResourceKind::Framebuffer,
            0x1000,
            24, // stride 12 < 4 px × 4 bytes
            valid_flags,
            4 | (2u64 << 32),
        );
        assert_eq!(thin.framebuffer_mode(), Err(Errno::LengthOutOfRange));
        // The well-formed resource still decodes.
        assert_eq!(good.framebuffer_mode(), Ok(mode));
    }

    #[test]
    fn framebuffer_coverage_is_exact_or_from_a_plain_window() {
        let mode = DisplayMode {
            width_px: 4,
            height_px: 2,
            stride_bytes: 16,
            format: DisplayFormat::Bgra8888,
        };
        let fb = HwResource::framebuffer(0x1000, &mode, FramebufferMemory::WriteCombine)
            .expect("valid mode");
        // Identical surface: covered.
        assert!(fb.covers(
            &HwResource::framebuffer(0x1000, &mode, FramebufferMemory::WriteCombine).unwrap()
        ));
        // A different window or geometry is not.
        assert!(!fb.covers(
            &HwResource::framebuffer(0x2000, &mode, FramebufferMemory::WriteCombine).unwrap()
        ));
        let other = DisplayMode {
            width_px: 2,
            height_px: 4,
            stride_bytes: 8,
            format: DisplayFormat::Bgra8888,
        };
        assert!(!fb.covers(
            &HwResource::framebuffer(0x1000, &other, FramebufferMemory::WriteCombine).unwrap()
        ));
        assert!(!fb.covers(
            &HwResource::framebuffer(0x1000, &mode, FramebufferMemory::WriteBack).unwrap()
        ));
        // A plain window over the surface memory covers the described
        // surface; a disjoint or short window does not, and the
        // geometry-carrying grant never covers a plain window.
        assert!(HwResource::mmio(0x1000, 32).covers(&fb));
        assert!(HwResource::mmio(0x0, 0x10000).covers(&fb));
        assert!(!HwResource::mmio(0x1000, 16).covers(&fb));
        assert!(!HwResource::mmio(0x2000, 32).covers(&fb));
        assert!(!fb.covers(&HwResource::mmio(0x1000, 32)));
    }

    /// The first discriminant no [`HwResourceKind`] defines, derived from
    /// the registry so adding a kind cannot turn a rejection test into a
    /// silent acceptance one.
    fn undefined_resource_kind() -> u16 {
        u16::try_from(HwResourceKind::ALL.len()).expect("the registry is small")
    }

    #[test]
    fn the_resource_kind_registry_is_dense_and_complete() {
        for (index, kind) in HwResourceKind::ALL.iter().enumerate() {
            let raw = u16::try_from(index).expect("index fits the discriminant width");
            assert_eq!(kind.as_u16(), raw, "{kind:?} is out of discriminant order");
            assert_eq!(HwResourceKind::from_u16(raw), Some(*kind));
        }
        let past_end = u16::try_from(HwResourceKind::ALL.len()).expect("small");
        assert_eq!(HwResourceKind::from_u16(past_end), None);
    }

    #[test]
    fn every_node_endpoint_block_is_reserved_collision_free_and_disjoint() {
        use crate::driver::dmaengine::DMA_CONTROLLER_ENDPOINTS;
        use crate::driver::i2c::I2C_CONTROLLER_ENDPOINTS;
        assert_eq!(I2C_CONTROLLER_ENDPOINTS.base, 0x4943_0000_0000_0000);
        assert!(NodeEndpointBlock::ALL.contains(&I2C_CONTROLLER_ENDPOINTS));
        assert!(NodeEndpointBlock::ALL.contains(&DMA_CONTROLLER_ENDPOINTS));
        for &block in NodeEndpointBlock::ALL {
            assert_eq!(block.endpoint(0), block.base);
            assert_eq!(
                block.endpoint(u32::MAX),
                block.base + NodeEndpointBlock::SPAN - 1
            );
            assert_ne!(block.endpoint(1), block.endpoint(2));
            for id in [0u32, 1, 4096, u32::MAX] {
                let endpoint = block.endpoint(id);
                assert!(block.contains(endpoint));
                assert_eq!(block.node_of(endpoint), Some(id));
                // Squatting one would let a bystander answer that node's
                // clients with forgeries, so the whole block is reserved.
                assert!(crate::ipc::is_reserved_endpoint(endpoint));
            }
            assert!(!block.contains(block.base - 1));
            assert!(!block.contains(block.base + NodeEndpointBlock::SPAN));
            assert_eq!(block.node_of(block.base - 1), None);
            assert_eq!(block.node_of(block.base + NodeEndpointBlock::SPAN), None);
            // No block swallows another service's rendezvous.
            assert!(!block.contains(crate::rtc_ipc::RTC_ENDPOINT));
            assert!(!block.contains(crate::mailbox_ipc::MAILBOX_ENDPOINT));
            assert!(!block
                .contains(crate::driver::net_channel::notify_endpoint_for(1, 0).expect("a slot")));
            assert!(!block.contains(
                crate::driver::audio_channel::notify_endpoint_for(1, 0).expect("a slot")
            ));
        }
        for role in crate::hwlink::LinkRole::ALL {
            assert!(
                NodeEndpointBlock::ALL.contains(&role.endpoints()),
                "{role:?}'s block is reserved"
            );
        }
        for &block in NodeEndpointBlock::DEVICE_CHANNELS {
            assert!(NodeEndpointBlock::ALL.contains(&block));
            assert!(crate::hwlink::LinkRole::of_endpoint(block.endpoint(7)).is_none());
            assert_eq!(
                NodeEndpointBlock::device_channel_node(block.endpoint(7)),
                Some(7)
            );
        }
        assert_eq!(
            NodeEndpointBlock::device_channel_node(
                crate::driver::encoder::ENCODER_ENDPOINTS.endpoint(7)
            ),
            None,
            "a link role's endpoint is served under its duty, not its node"
        );
        for (at, &one) in NodeEndpointBlock::ALL.iter().enumerate() {
            for &other in &NodeEndpointBlock::ALL[at + 1..] {
                for id in [0u32, u32::MAX] {
                    assert!(!one.contains(other.endpoint(id)));
                    assert!(!other.contains(one.endpoint(id)));
                }
            }
        }
    }

    fn controller_endpoint() -> u64 {
        crate::driver::dmaengine::DMA_CONTROLLER_ENDPOINTS.endpoint(12)
    }

    fn request_line() -> LinkRequest {
        LinkRequest::new(controller_endpoint(), 1, &[0x2000_000D], b"rx-tx").expect("valid line")
    }

    #[test]
    fn a_dma_controller_duty_round_trips_with_and_without_a_stated_mask() {
        for channels in [Some(0x7F5), Some(0), None] {
            let duty = LinkDuty::new(controller_endpoint(), channels).expect("valid");
            let resource = HwResource::duty(&duty);
            assert_eq!(resource.kind(), Some(HwResourceKind::LinkDuty));
            assert_eq!(
                resource.required_capability(),
                Ok(Some(CapabilityId::IPC_BIND_PRIVILEGED))
            );
            let back = HwResource::from_bytes(&resource.to_le_bytes()).expect("decodes");
            assert_eq!(back.link_duty(), Ok(duty));
        }
        // A mask of zero is stated and distinct from no mask at all.
        let none = HwResource::duty(&LinkDuty::new(controller_endpoint(), None).expect("valid"));
        let empty =
            HwResource::duty(&LinkDuty::new(controller_endpoint(), Some(0)).expect("valid"));
        assert_ne!(none, empty);
    }

    #[test]
    fn a_dma_controller_duty_decode_refuses_every_undefined_field() {
        let duty = LinkDuty::new(controller_endpoint(), None).expect("valid");
        let good = HwResource::duty(&duty);
        assert_eq!(
            HwResource::endpoint(controller_endpoint()).link_duty(),
            Err(Errno::OutOfRange)
        );
        let mut unstated_mask = good;
        unstated_mask.xlate = 1;
        let mut unknown_flag = good;
        unknown_flag.flags = 2;
        let mut wide = good;
        wide.len = 2;
        let mut foreign = good;
        foreign.base = NodeEndpointBlock::tagged(*b"ZZ").endpoint(12);
        // The fuzz harness's first find: a duty carrying another kind's
        // capability id decoded, then re-encoded to different bytes.
        let mut capability = good;
        capability.capability = CapabilityId::MMIO_MAP.as_u16();
        for bad in [unstated_mask, unknown_flag, wide, foreign, capability] {
            assert_eq!(bad.link_duty(), Err(Errno::BadMagic), "{bad:?}");
        }
    }

    #[test]
    fn a_dma_request_line_round_trips_through_its_resource() {
        let line = request_line();
        let resource = HwResource::request(&line);
        assert_eq!(resource.kind(), Some(HwResourceKind::LinkRequest));
        assert_eq!(
            resource.required_capability(),
            Ok(Some(CapabilityId::IPC_ENDPOINT))
        );
        let back = HwResource::from_bytes(&resource.to_le_bytes()).expect("decodes");
        let decoded = back.link_request().expect("canonical");
        assert_eq!(decoded, line);
        assert_eq!(decoded.selector(), &[0x2000_000D]);
        assert_eq!(decoded.name(), b"rx-tx");
        assert_eq!(decoded.index(), 1);
        assert_eq!(HwResource::request(&decoded), resource);

        let wide = LinkRequest::new(controller_endpoint(), 0, &[1, 2], b"audio-rx")
            .expect("two cells and an eight-byte name fit");
        let back = HwResource::request(&wide).link_request();
        assert_eq!(back, Ok(wide));
        let bare = LinkRequest::new(controller_endpoint(), 3, &[], b"").expect("no cells");
        assert_eq!(HwResource::request(&bare).link_request(), Ok(bare));
    }

    #[test]
    fn a_dma_request_line_decode_refuses_every_non_canonical_field() {
        let good = HwResource::request(&request_line());
        assert_eq!(
            HwResource::endpoint(controller_endpoint()).link_request(),
            Err(Errno::OutOfRange)
        );
        let mut capability = good;
        capability.capability = CapabilityId::MMIO_MAP.as_u16();
        let mut high_flag = good;
        high_flag.flags |= 1 << 16;
        let mut three_cells = good;
        three_cells.flags = 3 << 8;
        let mut unused_cell = good;
        unused_cell.xlate |= 1 << 32;
        let mut ragged_name = good;
        ragged_name.len = u64::from_le_bytes(*b"rx\0tx\0\0\0");
        let mut foreign = good;
        foreign.base = NodeEndpointBlock::tagged(*b"ZZ").endpoint(12);
        for bad in [
            capability,
            high_flag,
            three_cells,
            unused_cell,
            ragged_name,
            foreign,
        ] {
            assert_eq!(bad.link_request(), Err(Errno::BadMagic), "{bad:?}");
        }
    }

    #[test]
    fn a_dma_request_covers_calling_its_controller_and_never_serving_it() {
        let request = HwResource::request(&request_line());
        let duty =
            HwResource::duty(&LinkDuty::new(controller_endpoint(), Some(0x7F5)).expect("valid"));
        assert!(request.covers(&request));
        assert!(request.covers(&HwResource::endpoint(controller_endpoint())));
        assert!(!request.covers(&HwResource::endpoint(controller_endpoint() + 1)));
        assert!(!request.covers(&duty));
        assert!(!HwResource::endpoint(controller_endpoint()).covers(&request));
        let other_line =
            LinkRequest::new(controller_endpoint(), 0, &[0x2000_000D], b"rx-tx").expect("valid");
        assert!(!request.covers(&HwResource::request(&other_line)));

        assert!(duty.covers(&duty));
        assert!(!duty.covers(&HwResource::endpoint(controller_endpoint())));
        assert!(!duty.covers(&request));
        let narrower =
            HwResource::duty(&LinkDuty::new(controller_endpoint(), Some(0x001)).expect("valid"));
        assert!(!duty.covers(&narrower));
    }

    #[test]
    fn endpoint_resource_round_trips_and_covers_only_itself() {
        let ep = HwResource::endpoint(0xC0FF_EE01);
        assert_eq!(ep.kind(), Some(HwResourceKind::Endpoint));
        assert_eq!(ep.base(), 0xC0FF_EE01);
        assert_eq!(ep.length(), 1);
        assert_eq!(
            ep.required_capability(),
            Ok(Some(CapabilityId::IPC_ENDPOINT))
        );
        assert_eq!(HwResource::from_bytes(&ep.to_le_bytes()).unwrap(), ep);
        // An endpoint grant covers exactly its own id and no neighbour, and
        // never a different resource kind.
        assert!(ep.covers(&HwResource::endpoint(0xC0FF_EE01)));
        assert!(!ep.covers(&HwResource::endpoint(0xC0FF_EE02)));
        assert!(!ep.covers(&HwResource::endpoint(0xC0FF_EE00)));
        assert!(!ep.covers(&HwResource::irq(0xC0FF_EE01, 1)));
        // The endpoint kind decodes from its wire discriminant.
        assert_eq!(HwResourceKind::from_u16(5), Some(HwResourceKind::Endpoint));
    }

    #[test]
    fn shared_resource_round_trips_and_covers_only_itself() {
        let region = HwResource::shared(0x5EED_0001);
        assert_eq!(region.kind(), Some(HwResourceKind::Shared));
        assert_eq!(region.base(), 0x5EED_0001);
        assert_eq!(region.length(), 1);
        assert_eq!(region.required_capability(), Ok(Some(CapabilityId::SHM)));
        assert_eq!(
            HwResource::from_bytes(&region.to_le_bytes()).unwrap(),
            region
        );
        // A shared-region grant covers exactly its own id and no neighbour,
        // and never a different resource kind.
        assert!(region.covers(&HwResource::shared(0x5EED_0001)));
        assert!(!region.covers(&HwResource::shared(0x5EED_0002)));
        assert!(!region.covers(&HwResource::shared(0x5EED_0000)));
        assert!(!region.covers(&HwResource::endpoint(0x5EED_0001)));
        assert!(!region.covers(&HwResource::irq(0x5EED_0001, 1)));
        // The shared kind decodes from its wire discriminant.
        assert_eq!(HwResourceKind::from_u16(6), Some(HwResourceKind::Shared));
    }

    #[test]
    fn bus_window_carries_its_translation() {
        // An outbound `ranges` window: CPU 0x6_0000_0000 -> PCIe
        // 0xc000_0000, 1 GiB. The CPU base, length, and far-side base all
        // survive the round trip, and only this kind carries a non-zero
        // translation.
        let win = HwResource::bus_window(0x6_0000_0000, 0x4000_0000, 0xc000_0000);
        assert_eq!(win.kind(), Some(HwResourceKind::BusWindow));
        assert_eq!(win.base(), 0x6_0000_0000);
        assert_eq!(win.length(), 0x4000_0000);
        assert_eq!(win.translated_base(), 0xc000_0000);
        assert_eq!(win.required_capability(), Ok(Some(CapabilityId::MMIO_MAP)));
        let back = HwResource::from_bytes(&win.to_le_bytes()).expect("decode");
        assert_eq!(back, win);
        assert_eq!(back.translated_base(), 0xc000_0000);
        // A plain MMIO window has no translation.
        assert_eq!(HwResource::mmio(0x1000, 0x1000).translated_base(), 0);
    }

    #[test]
    fn translated_dma_viewport_carries_its_bus_base() {
        // An inbound `dma-ranges` viewport: PCIe base 0 views system memory,
        // CPU reachability bounded at 0xc000_0000 (the low 3 GiB), 3 GiB
        // extent. The reachability bound is `base`/`len` (so the existing
        // DMA consumer is unchanged) and the far-side PCIe base rides
        // `translated_base`.
        let dma =
            HwResource::dma_translated(0xc000_0000, 0xc000_0000, 0, crate::DmaCoherence::Snooped);
        assert_eq!(dma.kind(), Some(HwResourceKind::Dma));
        assert_eq!(dma.base(), 0xc000_0000);
        assert_eq!(dma.length(), 0xc000_0000);
        assert_eq!(dma.translated_base(), 0);
        assert_eq!(dma.required_capability(), Ok(Some(CapabilityId::MEM_DMA)));
        let back = HwResource::from_bytes(&dma.to_le_bytes()).expect("decode");
        assert_eq!(back, dma);

        // A non-zero far-side base survives too (a viewport not anchored
        // at PCIe address 0).
        let offset = HwResource::dma_translated(
            0x8000_0000,
            0x8000_0000,
            0x4000_0000,
            crate::DmaCoherence::Snooped,
        );
        assert_eq!(offset.translated_base(), 0x4000_0000);
        assert_eq!(
            HwResource::from_bytes(&offset.to_le_bytes()).unwrap(),
            offset
        );
        // An untranslated DMA constraint still reads back a zero far-side.
        assert_eq!(
            HwResource::dma(0, 0, crate::DmaCoherence::Snooped).translated_base(),
            0
        );
    }

    #[test]
    fn resource_round_trips_and_carries_capability() {
        let mmio = HwResource::mmio(0x1000_0000, 0x1000);
        assert_eq!(mmio.kind(), Some(HwResourceKind::Mmio));
        assert_eq!(mmio.base(), 0x1000_0000);
        assert_eq!(mmio.length(), 0x1000);
        assert_eq!(mmio.required_capability(), Ok(Some(CapabilityId::MMIO_MAP)));
        let back = HwResource::from_bytes(&mmio.to_le_bytes()).expect("decode");
        assert_eq!(back, mmio);
        assert_eq!(back.required_capability(), Ok(Some(CapabilityId::MMIO_MAP)));

        let irq = HwResource::irq(33, 1);
        assert_eq!(irq.required_capability(), Ok(Some(CapabilityId::IRQ_BIND)));
        assert_eq!(HwResource::from_bytes(&irq.to_le_bytes()).unwrap(), irq);

        let dma = HwResource::dma(0, 0, crate::DmaCoherence::Snooped);
        assert_eq!(dma.required_capability(), Ok(Some(CapabilityId::MEM_DMA)));
        assert_eq!(HwResource::from_bytes(&dma.to_le_bytes()).unwrap(), dma);
    }

    #[test]
    fn resource_decode_rejects_short_and_bad_kind() {
        assert_eq!(
            HwResource::from_bytes(&[0u8; 8]),
            Err(Errno::BufferTooSmall)
        );
        let mut bytes = HwResource::mmio(0, 0).to_le_bytes();
        put_u16(&mut bytes, 0, undefined_resource_kind());
        assert_eq!(HwResource::from_bytes(&bytes), Err(Errno::OutOfRange));
    }

    #[test]
    fn covers_accepts_a_contained_sub_window_and_rejects_escapes() {
        // An MMIO grant covers a sub-window inside it, the whole window, and
        // a zero-length probe at its base, but not a window that starts
        // below it, extends past its end, or is a different kind.
        let parent = HwResource::mmio(0x1000_0000, 0x1_0000);
        assert!(parent.covers(&HwResource::mmio(0x1000_0000, 0x1_0000)));
        assert!(parent.covers(&HwResource::mmio(0x1000_1000, 0x1000)));
        assert!(parent.covers(&HwResource::mmio(0x1000_0000, 0)));
        assert!(!parent.covers(&HwResource::mmio(0x0FFF_F000, 0x1000)));
        assert!(!parent.covers(&HwResource::mmio(0x1000_F000, 0x2000)));
        assert!(!parent.covers(&HwResource::irq(0x1000_0000, 1)));
        // A length that would overflow the address space is refused, never
        // wrapped into a spuriously-contained range.
        assert!(!parent.covers(&HwResource::mmio(0x1000_0000, u64::MAX)));
    }

    /// A region or an endpoint is one thing its id names: a grant is of that
    /// one, and a range of ids, however short, names none. Regression: a child
    /// of no length just past one's own named the next.
    #[test]
    fn covers_takes_a_region_or_an_endpoint_only_by_its_id() {
        for (kind, named) in [
            (HwResourceKind::Shared, HwResource::shared as fn(u64) -> _),
            (HwResourceKind::Endpoint, HwResource::endpoint),
        ] {
            let held = named(7);
            assert!(held.covers(&named(7)));
            let range = |base, len| HwResource::new(kind, base, len, 0);
            for other in [
                named(6),
                named(8),
                range(7, 0),
                range(8, 0),
                range(6, 2),
                range(7, 2),
            ] {
                assert!(!held.covers(&other), "{other:?}");
                assert!(!other.covers(&held), "{other:?}");
            }
        }
    }

    /// A range of no length names whatever its base does, so one just past what
    /// is held is another's: the next line, or the register after a window.
    #[test]
    fn covers_refuses_an_empty_range_past_what_is_held() {
        let empty = |kind, base| HwResource::new(kind, base, 0, 0);
        let window = 0x1000_0000;
        for (held, end) in [
            (HwResource::irq(40, 2), 42),
            (HwResource::mmio(window, 0x1000), window + 0x1000),
        ] {
            let kind = held.kind().expect("a kind");
            assert!(held.covers(&empty(kind, end - 1)), "{held:?}");
            assert!(!held.covers(&empty(kind, end)), "{held:?}");
        }
        let bridge = HwResource::bus_window(window, 0x1000, 0);
        let past = empty(HwResourceKind::Mmio, window + 0x1000);
        assert!(!bridge.covers(&past));
    }

    #[test]
    fn covers_requires_a_matching_bus_window_translation() {
        // An outbound bus window covers a CPU-side sub-window that keeps the
        // identical CPU↔bus translation delta, but not one that re-points the
        // far side (a child cannot reach a different bus address).
        let parent = HwResource::bus_window(0x6_0000_0000, 0x400_0000, 0xF800_0000);
        assert!(parent.covers(&HwResource::bus_window(
            0x6_0000_0000,
            0x10_0000,
            0xF800_0000
        )));
        // Same delta (cpu and bus both advanced by 0x1000) -> still covered.
        assert!(parent.covers(&HwResource::bus_window(0x6_0000_1000, 0x1000, 0xF800_1000)));
        // Same CPU sub-window but a re-pointed far side -> rejected.
        assert!(!parent.covers(&HwResource::bus_window(0x6_0000_0000, 0x1000, 0xF900_0000)));
    }

    #[test]
    fn covers_lets_a_bridge_window_cover_a_child_bar_inside_it() {
        // The central recursive-PCI(e) case: a host
        // bridge holds its outbound window as a `BusWindow` grant and grants
        // an enumerated device's register BAR — a CPU-physical `Mmio` window
        // the bridge already owns — to the child driver. Coverage is exactly
        // CPU-side containment of the BAR in the bridge's CPU window.
        let bridge = HwResource::bus_window(0x6_0000_0000, 0x400_0000, 0xF800_0000);
        // A BAR resolved to a CPU window inside the bridge's outbound window
        // is covered (the whole window, a sub-window, a zero-length probe).
        assert!(bridge.covers(&HwResource::mmio(0x6_0000_0000, 0x400_0000)));
        assert!(bridge.covers(&HwResource::mmio(0x6_0010_0000, 0x1_0000)));
        assert!(bridge.covers(&HwResource::mmio(0x6_0000_0000, 0)));
        // A BAR that starts below the bridge window or runs past its end is
        // never minted to the child (no ambient authority).
        assert!(!bridge.covers(&HwResource::mmio(0x5_FFFF_F000, 0x1000)));
        assert!(!bridge.covers(&HwResource::mmio(0x6_03FF_F000, 0x2000)));
        // A length that would overflow the address space is refused, never
        // wrapped into a spuriously-contained range.
        assert!(!bridge.covers(&HwResource::mmio(0x6_0000_0000, u64::MAX)));
        // The reverse direction is NOT symmetric: a plain MMIO grant never
        // confers a translating bus window on a child (fails closed).
        let plain = HwResource::mmio(0x6_0000_0000, 0x400_0000);
        assert!(!plain.covers(&HwResource::bus_window(0x6_0000_0000, 0x1000, 0xF800_0000)));
        // Nor does a bridge window confer a port range or an IRQ line on a
        // child by mere numeric containment (only the BAR/`Mmio` pairing).
        assert!(!bridge.covers(&HwResource::port(0x6_0000_0000, 0x10)));
        assert!(!bridge.covers(&HwResource::irq(0x6_0000_0000, 1)));
    }

    #[test]
    fn covers_treats_dma_as_a_no_wider_constraint() {
        // A plain constraint covers a child with no higher ceiling and no
        // larger extent.
        let limit = HwResource::dma(0xC000_0000, 0x4000_0000, crate::DmaCoherence::Snooped);
        assert!(limit.covers(&HwResource::dma(
            0xB000_0000,
            0x1000_0000,
            crate::DmaCoherence::Snooped
        )));
        assert!(!limit.covers(&HwResource::dma(
            0xC100_0000,
            0x1000,
            crate::DmaCoherence::Snooped
        )));
        assert!(!limit.covers(&HwResource::dma(
            0xC000_0000,
            0x5000_0000,
            crate::DmaCoherence::Snooped
        )));
    }

    /// `0` declares no ceiling or no extent: a bounded parent never covers an
    /// unbounded child, and an unbounded parent covers any narrower one.
    #[test]
    fn an_undeclared_dma_bound_is_the_widest_not_the_narrowest() {
        let snooped = crate::DmaCoherence::Snooped;
        let bounded = HwResource::dma(0x4000_0000, 0x1000, snooped);
        let unbounded = HwResource::dma(0, 0, snooped);
        assert!(!bounded.covers(&unbounded));
        assert!(
            !bounded.covers(&HwResource::dma(0, 0x1000, snooped)),
            "no ceiling"
        );
        assert!(
            !bounded.covers(&HwResource::dma(0x4000_0000, 0, snooped)),
            "no extent"
        );
        assert!(unbounded.covers(&bounded));
        assert!(unbounded.covers(&unbounded));
        assert!(unbounded.covers(&HwResource::dma(0, 0x1000, snooped)));
        assert!(
            !HwResource::dma(0, 0x1000, snooped).covers(&unbounded),
            "a no wider extent"
        );
    }

    #[test]
    fn only_a_window_from_the_bottom_of_memory_holds_every_block_below_its_top() {
        let coherence = crate::DmaCoherence::Unsnooped;
        // A display engine: memory through [0, 1 GiB), the peripherals'
        // aperture through [0xFC00_0000, 0xFF80_0000).
        assert!(
            HwResource::dma_translated(0x4000_0000, 0x4000_0000, 0xC000_0000, coherence)
                .dma_from_bottom_of_memory()
        );
        assert!(
            !HwResource::dma_translated(0xFF80_0000, 0x0380_0000, 0x7C00_0000, coherence)
                .dma_from_bottom_of_memory()
        );
        assert!(HwResource::dma(0x1000_0000, 0, coherence).dma_from_bottom_of_memory());
        assert!(HwResource::dma(0, 0, coherence).dma_from_bottom_of_memory());
        assert!(!HwResource::mmio(0, 0x1000).dma_from_bottom_of_memory());
    }

    #[test]
    fn buffers_are_carved_under_the_first_window_from_the_bottom_of_memory_else_the_first() {
        let coherence = crate::DmaCoherence::Snooped;
        let low = HwResource::dma_translated(0x4000_0000, 0x4000_0000, 0xC000_0000, coherence);
        let peripherals =
            HwResource::dma_translated(0xFF80_0000, 0x0380_0000, 0x7C00_0000, coherence);
        let high = HwResource::dma_translated(0x2_4000_0000, 0x4000_0000, 0, coherence);
        let plain = HwResource::dma(0x8000_0000, 0, coherence);
        let mmio = HwResource::mmio(0, 0x1000);
        assert_eq!(
            super::dma_carve_window([&mmio, &peripherals, &low]),
            Some(&low)
        );
        assert_eq!(
            super::dma_carve_window([&peripherals, &plain, &low]),
            Some(&plain)
        );
        assert_eq!(
            super::dma_carve_window([&mmio, &peripherals, &high]),
            Some(&peripherals)
        );
        assert_eq!(super::dma_carve_window([&mmio]), None);
        assert_eq!(super::dma_carve_window([]), None);
    }

    #[test]
    fn a_region_passes_on_no_more_than_its_holder_s_terms_let_it() {
        use super::ShareTerms::{Device, Lent, Open};
        for (held, passed) in [
            (Open, &[Open, Lent, Device][..]),
            (Lent, &[Device]),
            (Device, &[]),
        ] {
            let grant = HwResource::shared_on(7, held);
            assert_eq!(grant.share_terms(), Some(held));
            for terms in super::ShareTerms::ALL {
                let wanted = HwResource::shared_on(7, terms);
                assert_eq!(
                    grant.covers(&wanted),
                    passed.contains(&terms),
                    "{held:?} {terms:?}"
                );
                assert!(
                    !grant.covers(&HwResource::shared_on(8, terms)),
                    "another region"
                );
            }
        }
        assert_eq!(HwResource::shared(7), HwResource::shared_on(7, Open));
        assert_eq!(HwResource::endpoint(7).share_terms(), None);
        assert_eq!(super::ShareTerms::from_u32(3), None);
        assert_eq!(
            super::ShareTerms::ALL.map(super::ShareTerms::maps),
            [true, false, false]
        );
        assert_eq!(
            super::ShareTerms::ALL.map(super::ShareTerms::maps_into_device),
            [true, false, true]
        );
        // One on terms there are not is held on none.
        let unknown = HwResource::new(super::HwResourceKind::Shared, 7, 1, 3);
        assert_eq!(unknown.share_terms(), None);
        assert!(!unknown.covers(&unknown));
    }

    #[test]
    fn a_translated_dma_window_covers_only_a_sub_window_with_its_own_offset() {
        // CPU 0x8000_0000..0xC000_0000, reached at bus 0..0x4000_0000.
        let parent =
            HwResource::dma_translated(0xC000_0000, 0x4000_0000, 0x0, crate::DmaCoherence::Snooped);
        assert!(parent.covers(&parent));
        assert!(parent.covers(&HwResource::dma_translated(
            0xB000_0000,
            0x1000_0000,
            0x2000_0000,
            crate::DmaCoherence::Snooped
        )));
        // The same bus base at a later CPU start re-points the device: its bus
        // 0 is really CPU 0x8000_0000, not 0xA000_0000.
        assert!(!parent.covers(&HwResource::dma_translated(
            0xB000_0000,
            0x1000_0000,
            0x0,
            crate::DmaCoherence::Snooped
        )));
        assert!(!parent.covers(&HwResource::dma_translated(
            0xC100_0000,
            0x1000,
            0x4100_0000,
            crate::DmaCoherence::Snooped
        )));
        assert!(!parent.covers(&HwResource::dma_translated(
            0xC000_0000,
            0x5000_0000,
            0x0,
            crate::DmaCoherence::Snooped
        )));
        assert!(!parent.covers(&HwResource::dma_translated(
            0xC000_0000,
            0x1000,
            0x1_0000,
            crate::DmaCoherence::Snooped
        )));
        // A window claiming more than lies below its ceiling covers nothing.
        let malformed =
            HwResource::dma_translated(0x1000, 0x2000, 0x0, crate::DmaCoherence::Snooped);
        assert!(!malformed.covers(&malformed));
    }

    #[test]
    fn an_untranslated_window_passes_through_a_range_ending_below_its_limit() {
        let low = HwResource::dma(0x4000_0000, 0x4000_0000, crate::DmaCoherence::Snooped);
        assert_eq!(low.dma_bus_address(0, 4), Some(0));
        assert_eq!(low.dma_bus_address(0x3fff_fffc, 4), Some(0x3fff_fffc));
        assert_eq!(low.dma_bus_address(0x3fff_fffc, 8), None, "past its limit");
        let unbounded = HwResource::dma(0, 0, crate::DmaCoherence::Unsnooped);
        assert_eq!(unbounded.dma_bus_address(0xfe20_3004, 4), Some(0xfe20_3004));
        assert_eq!(unbounded.dma_bus_address(u64::MAX - 1, 4), None);
    }

    #[test]
    fn a_translated_window_rebases_only_a_range_wholly_inside_its_cpu_side() {
        // A peripheral window: CPU 0xfc00_0000 up to
        // 0xff80_0000, reached at bus 0x7c00_0000.
        let peripherals = HwResource::dma_translated(
            0xff80_0000,
            0x0380_0000,
            0x7c00_0000,
            crate::DmaCoherence::Snooped,
        );
        assert_eq!(
            peripherals.dma_bus_address(0xfe20_3004, 4),
            Some(0x7e20_3004)
        );
        assert_eq!(
            peripherals.dma_bus_address(0xfc00_0000, 16),
            Some(0x7c00_0000)
        );
        assert_eq!(
            peripherals.dma_bus_address(0xff7f_fffc, 4),
            Some(0x7f7f_fffc)
        );
        // Straddling the top, below the base, and an overflowing end.
        assert_eq!(peripherals.dma_bus_address(0xff7f_fffc, 16), None);
        assert_eq!(peripherals.dma_bus_address(0xfbff_fffc, 4), None);
        assert_eq!(peripherals.dma_bus_address(u64::MAX - 1, 4), None);
        // A window starting at bus 0 is a real translation, not a limit.
        let at_zero =
            HwResource::dma_translated(0xC000_0000, 0x4000_0000, 0, crate::DmaCoherence::Snooped);
        assert_eq!(at_zero.dma_bus_address(0x8000_0010, 4), Some(0x10));
        assert_eq!(HwResource::mmio(0, 0x1000).dma_bus_address(0, 4), None);
        assert_eq!(translate_dma_window(0x1000, 0x2000, 0, 0, 4), None);
        assert_eq!(
            translate_dma_window(0x2000, 0x1000, u64::MAX, 0x1ffc, 4),
            None
        );
    }

    #[test]
    fn an_interrupt_keeps_its_place_in_its_nodes_list() {
        let first = HwResource::irq(119, 1);
        assert_eq!(first.interrupt_position(), Some(0));
        let eighth = HwResource::irq_at(119, 8);
        assert_eq!(eighth.interrupt_position(), Some(8));
        assert_eq!(eighth.base(), 119);
        assert_eq!(eighth.length(), 1);
        // Two entries sharing a line are two resources, and either covers
        // binding that line.
        assert_ne!(HwResource::irq_at(119, 7), eighth);
        assert!(HwResource::irq_at(119, 7).covers(&HwResource::irq(119, 1)));
        assert_eq!(HwResource::from_bytes(&eighth.to_le_bytes()), Ok(eighth));
        assert_eq!(HwResource::mmio(0, 4).interrupt_position(), None);
    }

    #[test]
    fn an_edge_line_says_so_and_keeps_its_place() {
        let edge = HwResource::edge_irq_at(74, 2);
        assert!(edge.is_edge_triggered());
        assert_eq!(edge.interrupt_position(), Some(2));
        assert_eq!(edge.message_entry(), None);
        assert!(!HwResource::irq_at(74, 2).is_edge_triggered());
        assert!(!HwResource::message_irq(74, 0).is_edge_triggered());
        assert!(!HwResource::mmio(74, 1).is_edge_triggered());
        let decoded = HwResource::from_bytes(&edge.to_le_bytes()).expect("round trip");
        assert_eq!(decoded, edge);
    }

    #[test]
    fn a_message_interrupt_names_its_table_entry_and_a_wire_names_none() {
        let message = HwResource::message_irq(4100, 3);
        assert_eq!(message.message_entry(), Some(3));
        assert_eq!(message.base(), 4100);
        assert_eq!(HwResource::from_bytes(&message.to_le_bytes()), Ok(message));
        assert_eq!(HwResource::irq(4100, 1).message_entry(), None);
        assert_eq!(HwResource::irq_at(4100, 3).message_entry(), None);
        assert_eq!(HwResource::mmio(4100, 3).message_entry(), None);
        assert!(message.is_message());
        assert!(!HwResource::irq(4100, 1).is_message());
    }

    #[test]
    fn an_allocated_vector_names_its_one_line_raised_by_a_message() {
        let vector = MsiAllocation::new(0xFEE0_0000, 0x41, 4100).resource();
        assert_eq!(vector.kind(), Some(HwResourceKind::Irq));
        assert_eq!((vector.base(), vector.length()), (4100, 1));
        assert!(vector.is_message(), "a vector is raised by a message");
        assert_eq!(vector.message_entry(), None, "whose entry its driver picks");
        assert!(!vector.is_edge_triggered());
        assert_eq!(HwResource::from_bytes(&vector.to_le_bytes()), Ok(vector));
        assert_eq!(
            MsiAllocation::new(0, 0, 4100).resource(),
            vector,
            "the doorbell is the function's to write, not part of the grant"
        );
    }

    #[test]
    fn an_allocated_vector_covers_only_itself_as_the_allocation_names_it() {
        // Re-described as a wire, the line would have its driver's bind raise
        // a pin on the child's function.
        let vector = MsiAllocation::new(0xFEE0_0000, 0x41, 77).resource();
        assert!(vector.covers(&vector));
        assert!(!vector.covers(&HwResource::irq(77, 1)));
        assert!(!vector.covers(&HwResource::irq_at(77, 0)));
        assert!(!vector.covers(&HwResource::edge_irq_at(77, 0)));
        assert!(!vector.covers(&MsiAllocation::new(0xFEE0_0000, 0x42, 78).resource()));
        assert!(
            !HwResource::irq(77, 1).covers(&vector),
            "nor a wire a vector"
        );
    }

    #[test]
    fn granted_resource_round_trips() {
        // A register-window grant: handle + the embedded HwResource decode
        // back identically (the `resource_grants` delivery contract).
        let grant = GrantedResource::new(7, HwResource::mmio(0xFD50_0000, 0x9310));
        let bytes = grant.to_le_bytes();
        assert_eq!(bytes.len(), GrantedResource::WIRE_LEN);
        let back = GrantedResource::from_bytes(&bytes).expect("decode");
        assert_eq!(back, grant);
        assert_eq!(back.handle, 7);
        assert_eq!(
            back.resource.required_capability(),
            Ok(Some(CapabilityId::MMIO_MAP))
        );

        // A translating outbound bus-window grant preserves its far-side base.
        let win = GrantedResource::new(
            2,
            HwResource::bus_window(0x6_0000_0000, 0x400_0000, 0xF800_0000),
        );
        let back = GrantedResource::from_bytes(&win.to_le_bytes()).expect("decode");
        assert_eq!(back, win);
        assert_eq!(back.resource.translated_base(), 0xF800_0000);
    }

    #[test]
    fn granted_resource_decode_rejects_short_and_bad_resource() {
        // Too short to hold a whole record.
        assert_eq!(
            GrantedResource::from_bytes(&[0u8; 8]),
            Err(Errno::BufferTooSmall)
        );
        // A well-sized buffer whose embedded resource carries an unknown kind
        // is rejected by `HwResource::from_bytes`.
        let mut bytes = GrantedResource::new(1, HwResource::mmio(0, 0)).to_le_bytes();
        // An unknown kind at the resource's offset.
        put_u16(&mut bytes, 8, undefined_resource_kind());
        assert_eq!(GrantedResource::from_bytes(&bytes), Err(Errno::OutOfRange));
    }

    fn sample_node() -> HwNode {
        let mut node = HwNode::new(7, 0, HwDeviceClass::Network);
        node.push_match_key(HwMatchKey::pci(0x1af4, 0x1000, 0x0002_0000))
            .unwrap();
        node.push_match_key(HwMatchKey::virtio(1)).unwrap();
        node.push_resource(HwResource::mmio(0x4000_0000, 0x1000))
            .unwrap();
        node.push_resource(HwResource::irq(34, 1)).unwrap();
        node.set_address(5);
        node
    }

    #[test]
    fn node_round_trips() {
        let node = sample_node();
        assert_eq!(node.id(), 7);
        assert_eq!(node.parent(), 0);
        assert!(!node.is_root());
        assert_eq!(node.address(), 5);
        assert_eq!(node.class(), Some(HwDeviceClass::Network));
        assert_eq!(node.match_keys().len(), 2);
        assert_eq!(node.resources().len(), 2);

        let bytes = node.to_le_bytes();
        assert_eq!(bytes.len(), HwNode::WIRE_LEN);
        let back = HwNode::from_bytes(&bytes).expect("decode");
        assert_eq!(back, node);
        assert_eq!(back.address(), 5);
        assert_eq!(back.match_keys()[0].vendor(), 0x1af4);
        assert_eq!(
            back.resources()[1].required_capability(),
            Ok(Some(CapabilityId::IRQ_BIND))
        );
    }

    #[test]
    fn root_node_is_detected() {
        let root = HwNode::new(0, HW_NODE_ROOT, HwDeviceClass::Root);
        assert!(root.is_root());
        assert_eq!(root.address(), 0, "a fresh node reports no device address");
        assert_eq!(
            HwNode::from_bytes(&root.to_le_bytes()).unwrap().parent(),
            HW_NODE_ROOT
        );
    }

    #[test]
    fn node_push_is_bounded() {
        let mut node = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Bus);
        for _ in 0..HW_NODE_MAX_MATCH_KEYS {
            node.push_match_key(HwMatchKey::virtio(1)).unwrap();
        }
        assert_eq!(
            node.push_match_key(HwMatchKey::virtio(1)),
            Err(Errno::NoSpace)
        );
        for _ in 0..HW_NODE_MAX_RESOURCES {
            node.push_resource(HwResource::irq(1, 1)).unwrap();
        }
        assert_eq!(
            node.push_resource(HwResource::irq(1, 1)),
            Err(Errno::NoSpace)
        );
    }

    #[test]
    fn node_decode_rejects_short_bad_class_and_overlong_counts() {
        assert_eq!(HwNode::from_bytes(&[0u8; 4]), Err(Errno::BufferTooSmall));

        let mut bytes = sample_node().to_le_bytes();
        put_u16(&mut bytes, 12, 0xFFFE); // unknown device class
        assert_eq!(HwNode::from_bytes(&bytes), Err(Errno::OutOfRange));

        let mut bytes = sample_node().to_le_bytes();
        bytes[14] = u8::try_from(HW_NODE_MAX_MATCH_KEYS + 1).unwrap();
        assert_eq!(HwNode::from_bytes(&bytes), Err(Errno::LengthOutOfRange));

        let mut bytes = sample_node().to_le_bytes();
        bytes[15] = u8::try_from(HW_NODE_MAX_RESOURCES + 1).unwrap();
        assert_eq!(HwNode::from_bytes(&bytes), Err(Errno::LengthOutOfRange));
    }

    #[test]
    fn wire_lengths_are_frozen() {
        // Pinned so an accidental layout change is caught.
        assert_eq!(HwMatchKey::WIRE_LEN, 76);
        assert_eq!(HwResource::WIRE_LEN, 32);
        assert_eq!(GrantedResource::WIRE_LEN, 40);
        // The fixed node header followed by the fixed match-key and resource
        // arrays.
        assert_eq!(HW_NODE_HEADER_LEN, 20);
        assert_eq!(HwNode::WIRE_LEN, 1348);
        assert_eq!(HwTreeHeader::WIRE_LEN, 16);
    }

    #[test]
    fn link_address_resource_round_trips_and_confers_no_authority() {
        let mac = [0xDC, 0xA6, 0x32, 0x11, 0x22, 0x33];
        let resource = HwResource::link_address(mac);
        assert_eq!(resource.kind(), Some(HwResourceKind::LinkAddress));
        assert_eq!(resource.link_address_octets(), Some(mac));
        // A fact, not a handle: nothing must be held to observe it.
        assert_eq!(resource.required_capability(), Ok(None));
        let decoded = HwResource::from_bytes(&resource.to_le_bytes()).expect("decodes");
        assert_eq!(decoded.link_address_octets(), Some(mac));

        // An all-zero address is the "none reported" encoding, refused
        // rather than handed to a driver that would program it into a MAC.
        assert_eq!(
            HwResource::link_address([0; MAC_ADDRESS_LEN]).link_address_octets(),
            None
        );
        assert_eq!(
            HwResource::link_address([0x01, 0x00, 0x5e, 0x00, 0x00, 0x01]).link_address_octets(),
            None,
            "a group address is no station's"
        );
        // Every other kind reports no address at all.
        assert_eq!(HwResource::irq(7, 1).link_address_octets(), None);
    }

    #[test]
    fn link_address_octets_reads_only_the_six_it_packed() {
        // Every octet is distinct, and the set spans the byte domain
        // including an interior zero, so a decode that dropped, zeroed, or
        // reordered one cannot pass.
        let mac = [0xFE, 0x00, 0x80, 0x01, 0x7F, 0xFF];
        let resource = HwResource::link_address(mac);
        assert_eq!(resource.link_address_octets(), Some(mac));

        // A wire resource is not built by the constructor, so `base` can
        // carry anything above the six octets. The decode ignores it: a
        // hostile emitter cannot lengthen or shift the address it reports.
        let mut bytes = resource.to_le_bytes();
        bytes[8 + MAC_ADDRESS_LEN] = 0xAD;
        bytes[9 + MAC_ADDRESS_LEN] = 0xDE;
        let hostile = HwResource::from_bytes(&bytes).expect("decodes");
        assert_eq!(hostile.link_address_octets(), Some(mac));

        // Junk above an all-zero address is still "the emitter reported
        // none", so it fails closed rather than reporting a padded address.
        let mut bytes = HwResource::link_address([0; MAC_ADDRESS_LEN]).to_le_bytes();
        bytes[8 + MAC_ADDRESS_LEN] = 0xAD;
        bytes[9 + MAC_ADDRESS_LEN] = 0xDE;
        assert_eq!(
            HwResource::from_bytes(&bytes)
                .expect("decodes")
                .link_address_octets(),
            None
        );
    }

    #[test]
    fn a_fresh_node_owns_a_healthy_fault_domain() {
        // A node built by `new` reports Healthy: a leaf device has no domain
        // of its own, and an interior owner starts up.
        let node = HwNode::new(1, HW_NODE_ROOT, HwDeviceClass::Bus);
        assert_eq!(node.fault_health(), FaultDomainState::Healthy);
    }

    #[test]
    fn fault_health_round_trips_through_the_wire() {
        for health in [
            FaultDomainState::Healthy,
            FaultDomainState::Recovering,
            FaultDomainState::Offline,
        ] {
            let mut node = sample_node();
            node.set_fault_health(health);
            assert_eq!(node.fault_health(), health);
            let bytes = node.to_le_bytes();
            // The health rides in the single header byte at offset 16.
            assert_eq!(bytes[16], health.as_u8());
            let decoded = HwNode::from_bytes(&bytes).expect("decodes");
            assert_eq!(decoded.fault_health(), health);
            assert_eq!(decoded, node);
        }
    }

    #[test]
    fn each_served_role_round_trips_alone_and_an_undefined_bit_is_dropped() {
        let fresh = sample_node();
        assert!(LinkRole::ALL.iter().all(|&role| !fresh.serves(role)));
        for &role in LinkRole::ALL {
            let mut node = fresh;
            node.set_serves(role, true);
            let decoded = HwNode::from_bytes(&node.to_le_bytes()).expect("decodes");
            assert_eq!(decoded, node);
            for &other in LinkRole::ALL {
                assert_eq!(decoded.serves(other), other == role);
            }
            node.set_serves(role, false);
            assert_eq!(node, fresh);
        }
        let mut bytes = fresh.to_le_bytes();
        bytes[17] = !SERVED_DEFINED;
        assert_eq!(HwNode::from_bytes(&bytes), Ok(fresh));
    }

    #[test]
    fn presence_round_trips_and_an_undefined_bit_is_dropped() {
        let fresh = sample_node();
        assert!(!fresh.is_removable() && !fresh.is_settled() && !fresh.is_hot_arrival());
        assert!(!fresh.is_key_source());
        let mut node = fresh;
        node.set_removable(true);
        node.set_settled(true);
        node.set_key_source(true);
        let decoded = HwNode::from_bytes(&node.to_le_bytes()).expect("decodes");
        assert_eq!(decoded, node);
        assert!(decoded.is_removable() && decoded.is_settled() && !decoded.is_hot_arrival());
        assert!(decoded.is_key_source() && !decoded.is_driven());
        node.set_settled(false);
        node.set_removable(false);
        node.set_key_source(false);
        assert_eq!(node, fresh);
        let mut bytes = fresh.to_le_bytes();
        bytes[18] = !PRESENCE_DEFINED;
        assert_eq!(HwNode::from_bytes(&bytes), Ok(fresh));
    }

    #[test]
    fn publishing_keeps_what_the_emitter_describes_and_nothing_the_kernel_keeps() {
        // An emitter claiming a serving supplier, a faulted domain and a
        // settled, key-delivering driver for a node it has only just
        // published.
        let mut claimed = sample_node();
        claimed.set_removable(true);
        claimed.set_serves(LinkRole::ALL[0], true);
        claimed.set_fault_health(FaultDomainState::Offline);
        claimed.set_settled(true);
        claimed.set_key_source(true);
        claimed.set_driver_ending(DriverEnding::Crashed);
        for hot in [false, true] {
            let mut node = claimed;
            node.admit_published(hot);
            assert!(node.is_removable(), "the emitter's own description stands");
            assert!(LinkRole::ALL.iter().all(|&role| !node.serves(role)));
            assert_eq!(node.fault_health(), FaultDomainState::Healthy);
            assert!(!node.is_settled());
            assert!(!node.is_key_source());
            assert_eq!(node.driver_ending(), DriverEnding::None);
            assert_eq!(node.is_hot_arrival(), hot);
            assert_eq!(node.match_keys(), claimed.match_keys());
            assert_eq!(node.resources(), claimed.resources());
        }
    }

    #[test]
    fn a_driver_ending_round_trips_and_a_byte_naming_none_is_refused() {
        for ending in DriverEnding::ALL {
            let mut node = sample_node();
            node.set_driver_ending(ending);
            let decoded = HwNode::from_bytes(&node.to_le_bytes()).expect("decodes");
            assert_eq!(decoded.driver_ending(), ending);
        }
        let mut bytes = sample_node().to_le_bytes();
        bytes[19] = 0xFF;
        assert_eq!(HwNode::from_bytes(&bytes), Err(Errno::OutOfRange));
    }

    #[test]
    fn an_unknown_health_byte_decodes_fail_closed_to_offline() {
        // A corrupt snapshot must never present a faulted subtree as healthy:
        // an out-of-range health discriminant reads as Offline.
        let mut bytes = sample_node().to_le_bytes();
        bytes[16] = 0xFF;
        let decoded = HwNode::from_bytes(&bytes).expect("decodes");
        assert_eq!(decoded.fault_health(), FaultDomainState::Offline);
    }

    #[test]
    fn tree_header_round_trips() {
        let header = HwTreeHeader::new(0x1122_3344_5566_7788, 3);
        assert_eq!(header.generation(), 0x1122_3344_5566_7788);
        assert_eq!(header.node_count(), 3);

        let bytes = header.to_le_bytes();
        assert_eq!(bytes.len(), HwTreeHeader::WIRE_LEN);
        assert_eq!(HwTreeHeader::from_bytes(&bytes), Ok(header));
    }

    #[test]
    fn tree_header_decode_rejects_short() {
        assert_eq!(
            HwTreeHeader::from_bytes(&[0u8; 8]),
            Err(Errno::BufferTooSmall)
        );
    }

    /// A small USB-shaped tree:
    /// root(0) → xHCI controller bus(1) → hub bus(2) → disk(3);
    /// a disk(4) directly on the controller; a disk(5) directly on the root.
    fn usb_shaped_tree() -> [HwNode; 6] {
        [
            HwNode::new(0, HW_NODE_ROOT, HwDeviceClass::Root),
            HwNode::new(1, 0, HwDeviceClass::Bus),
            HwNode::new(2, 1, HwDeviceClass::Bus),
            HwNode::new(3, 2, HwDeviceClass::Storage),
            HwNode::new(4, 1, HwDeviceClass::Storage),
            HwNode::new(5, 0, HwDeviceClass::Storage),
        ]
    }

    #[test]
    fn fault_domain_owner_is_the_nearest_bus_ancestor() {
        let nodes = usb_shaped_tree();
        // The disk on the hub blips with the hub, not the controller above it.
        assert_eq!(fault_domain_owner(&nodes, 3), Some(2));
        // The disk directly on the controller blips with the controller.
        assert_eq!(fault_domain_owner(&nodes, 4), Some(1));
    }

    #[test]
    fn fault_domain_owner_falls_back_to_the_root_for_a_directly_attached_device() {
        let nodes = usb_shaped_tree();
        assert_eq!(fault_domain_owner(&nodes, 5), Some(0));
    }

    #[test]
    fn fault_domain_owner_nests_through_interior_nodes_up_to_the_root() {
        let nodes = usb_shaped_tree();
        // Re-applying the resolution walks the whole chain of nested domains.
        assert_eq!(fault_domain_owner(&nodes, 2), Some(1));
        assert_eq!(fault_domain_owner(&nodes, 1), Some(0));
        // The root itself has no owner above it.
        assert_eq!(fault_domain_owner(&nodes, 0), None);
    }

    #[test]
    fn fault_domain_owner_skips_a_non_owning_ancestor() {
        // A disk(11) under a node(10) that is neither a bus nor the root: the
        // owner is the bus(1) above that node, not the non-owning node.
        let nodes = [
            HwNode::new(0, HW_NODE_ROOT, HwDeviceClass::Root),
            HwNode::new(1, 0, HwDeviceClass::Bus),
            HwNode::new(10, 1, HwDeviceClass::Other),
            HwNode::new(11, 10, HwDeviceClass::Storage),
        ];
        assert_eq!(fault_domain_owner(&nodes, 11), Some(1));
    }

    #[test]
    fn fault_domain_owner_fails_closed_on_an_absent_or_broken_or_cyclic_tree() {
        let nodes = usb_shaped_tree();
        // A node id that is not in the tree resolves to nothing.
        assert_eq!(fault_domain_owner(&nodes, 999), None);

        // A device whose parent id is dangling fails closed rather than
        // fabricating an owner.
        let broken = [HwNode::new(20, 21, HwDeviceClass::Storage)];
        assert_eq!(fault_domain_owner(&broken, 20), None);

        // A cyclic chain of non-owning nodes is bounded, not walked forever.
        let cyclic = [
            HwNode::new(30, 31, HwDeviceClass::Other),
            HwNode::new(31, 30, HwDeviceClass::Other),
        ];
        assert_eq!(fault_domain_owner(&cyclic, 30), None);
    }

    #[test]
    fn fault_domain_chain_yields_every_nested_owner_nearest_first() {
        let nodes = usb_shaped_tree();
        // The disk on the hub blips with the hub, then the controller, then
        // the root — the full chain of nested fault domains, nearest first.
        let mut chain = fault_domain_chain(&nodes, 3);
        assert_eq!(chain.next(), Some(2));
        assert_eq!(chain.next(), Some(1));
        assert_eq!(chain.next(), Some(0));
        assert_eq!(chain.next(), None);
        // Fused: exhausted stays exhausted.
        assert_eq!(chain.next(), None);
    }

    #[test]
    fn fault_domain_chain_from_an_interior_node_starts_above_it() {
        let nodes = usb_shaped_tree();
        // A device directly on the controller has the controller then the root.
        let mut chain = fault_domain_chain(&nodes, 4);
        assert_eq!(chain.next(), Some(1));
        assert_eq!(chain.next(), Some(0));
        assert_eq!(chain.next(), None);
    }

    #[test]
    fn fault_domain_chain_falls_back_to_just_the_root() {
        let nodes = usb_shaped_tree();
        // A device directly on the root has only the root as its domain.
        let mut chain = fault_domain_chain(&nodes, 5);
        assert_eq!(chain.next(), Some(0));
        assert_eq!(chain.next(), None);
    }

    #[test]
    fn fault_domain_chain_of_the_root_itself_is_empty() {
        let nodes = usb_shaped_tree();
        // The root owns no domain above it, so its chain is empty.
        assert_eq!(fault_domain_chain(&nodes, 0).next(), None);
    }

    #[test]
    fn fault_domain_chain_skips_a_non_owning_ancestor() {
        // The disk(11) under a non-owning node(10) resolves to the bus(1) then
        // the root(0), skipping the intervening non-owning node.
        let nodes = [
            HwNode::new(0, HW_NODE_ROOT, HwDeviceClass::Root),
            HwNode::new(1, 0, HwDeviceClass::Bus),
            HwNode::new(10, 1, HwDeviceClass::Other),
            HwNode::new(11, 10, HwDeviceClass::Storage),
        ];
        let mut chain = fault_domain_chain(&nodes, 11);
        assert_eq!(chain.next(), Some(1));
        assert_eq!(chain.next(), Some(0));
        assert_eq!(chain.next(), None);
    }

    #[test]
    fn fault_domain_chain_fails_closed_on_absent_or_broken_trees() {
        let nodes = usb_shaped_tree();
        // A node not in the tree yields nothing.
        assert_eq!(fault_domain_chain(&nodes, 999).next(), None);

        // A device whose parent id dangles yields nothing rather than
        // fabricating an owner.
        let broken = [HwNode::new(20, 21, HwDeviceClass::Storage)];
        assert_eq!(fault_domain_chain(&broken, 20).next(), None);
    }

    #[test]
    fn fault_domain_chain_is_bounded_on_a_cyclic_bus_tree() {
        // Two buses that parent each other would drive a naive re-application
        // forever (each resolves the other as its owner on the first hop). The
        // chain is bounded by the node count, so it terminates.
        let cyclic = [
            HwNode::new(40, 41, HwDeviceClass::Bus),
            HwNode::new(41, 40, HwDeviceClass::Bus),
            HwNode::new(42, 40, HwDeviceClass::Storage),
        ];
        let mut yielded = 0usize;
        for owner in fault_domain_chain(&cyclic, 42) {
            assert!(owner == 40 || owner == 41);
            yielded += 1;
            assert!(yielded <= cyclic.len(), "the chain must be bounded");
        }
        // It made at least one hop and then stopped inside the bound.
        assert!((1..=cyclic.len()).contains(&yielded));
    }

    #[test]
    fn ancestor_imposed_status_is_ok_when_the_whole_chain_is_healthy() {
        let nodes = usb_shaped_tree();
        // Every ancestor (hub, controller, root) is Healthy, so nothing is
        // imposed and the leaf answers on its own per-device health.
        assert_eq!(ancestor_imposed_status(&nodes, 3), BlkStatus::Ok);
        // The root itself has no ancestors: also nothing imposed.
        assert_eq!(ancestor_imposed_status(&nodes, 0), BlkStatus::Ok);
    }

    #[test]
    fn a_recovering_ancestor_makes_a_leaf_reissuable() {
        let mut nodes = usb_shaped_tree();
        // The USB controller (node 1) is mid-reset: the disk on the hub below
        // it (node 3) is held reissuable under the controller's window, so one
        // controller blip is attributed to the fault domain, not the disk.
        nodes[1].set_fault_health(FaultDomainState::Recovering);
        assert_eq!(ancestor_imposed_status(&nodes, 3), BlkStatus::Reset);
        // The disk directly on the controller (node 4) is affected too.
        assert_eq!(ancestor_imposed_status(&nodes, 4), BlkStatus::Reset);
        // A disk on a different branch (directly on the root, node 5) is not.
        assert_eq!(ancestor_imposed_status(&nodes, 5), BlkStatus::Ok);
    }

    #[test]
    fn an_offline_ancestor_fails_a_leaf_closed() {
        let mut nodes = usb_shaped_tree();
        // The hub (node 2) failed closed (its grace window elapsed): the disk
        // beneath it (node 3) is failed closed to Offline.
        nodes[2].set_fault_health(FaultDomainState::Offline);
        assert_eq!(ancestor_imposed_status(&nodes, 3), BlkStatus::Offline);
        // The disk directly on the controller (node 4) is on a healthy branch.
        assert_eq!(ancestor_imposed_status(&nodes, 4), BlkStatus::Ok);
    }

    #[test]
    fn a_deep_failing_ancestor_is_never_masked_by_a_shallow_healthy_one() {
        let mut nodes = usb_shaped_tree();
        // The nearest ancestor (the hub, node 2) is Healthy, but the
        // controller above it (node 1) has failed closed: the leaf (node 3)
        // must still see Offline — the shallow healthy hub cannot mask the
        // deep failing controller (the severity total order wins).
        nodes[1].set_fault_health(FaultDomainState::Offline);
        assert_eq!(ancestor_imposed_status(&nodes, 3), BlkStatus::Offline);
    }

    #[test]
    fn ancestor_imposed_status_fails_closed_to_ok_on_absent_or_broken_trees() {
        let nodes = usb_shaped_tree();
        // A node not in the tree has no resolvable chain: nothing imposed.
        assert_eq!(ancestor_imposed_status(&nodes, 999), BlkStatus::Ok);
        // A dangling parent yields no owner, so no ancestor imposes anything.
        let broken = [HwNode::new(20, 21, HwDeviceClass::Storage)];
        assert_eq!(ancestor_imposed_status(&broken, 20), BlkStatus::Ok);
    }

    #[test]
    fn a_removable_port_is_found_above_a_node_and_no_cycle_spins_the_walk() {
        let mut nodes = usb_shaped_tree();
        nodes[2].set_removable(true);
        let lookup = |id: u32| nodes.iter().find(|node| node.id() == id).copied();
        let removable = |id| on_removable_port_by(id, nodes.len(), lookup);
        assert!(removable(3), "the disk on the hub");
        assert!(removable(2), "the hub itself");
        assert!(!removable(4), "the disk beside it");
        assert!(!removable(999), "a node not in the tree");
        let cyclic = [
            HwNode::new(30, 31, HwDeviceClass::Other),
            HwNode::new(31, 30, HwDeviceClass::Other),
        ];
        let lookup = |id: u32| cyclic.iter().find(|node| node.id() == id).copied();
        assert!(!on_removable_port_by(30, cyclic.len(), lookup));
    }

    /// Encode `[HwTreeHeader][HwNode; n]` into `out` exactly as the kernel
    /// source does, returning the encoded length. Alloc-free so it runs in
    /// the `no_std` `lib/abi` test build.
    fn encode_snapshot(out: &mut [u8], generation: u64, nodes: &[HwNode]) -> usize {
        let header = HwTreeHeader::new(generation, nodes.len() as u64).to_le_bytes();
        out[..HwTreeHeader::WIRE_LEN].copy_from_slice(&header);
        let mut off = HwTreeHeader::WIRE_LEN;
        for node in nodes {
            out[off..off + HwNode::WIRE_LEN].copy_from_slice(&node.to_le_bytes());
            off += HwNode::WIRE_LEN;
        }
        off
    }

    #[test]
    fn the_lookup_ancestor_fold_matches_the_slice_fold_for_every_health() {
        // The lookup-backed and slice-backed folds share one traversal, so they
        // must agree node-for-node under every ancestor health arrangement.
        for (recovering, offline) in [
            (None, None),         // whole tree healthy
            (Some(1usize), None), // controller recovering
            (Some(2), None),      // hub recovering
            (None, Some(2usize)), // hub offline
            (None, Some(1)),      // controller offline (deep)
            (Some(2), Some(1)),   // hub recovering under an offline controller
        ] {
            let mut nodes = usb_shaped_tree();
            if let Some(i) = recovering {
                nodes[i].set_fault_health(FaultDomainState::Recovering);
            }
            if let Some(i) = offline {
                nodes[i].set_fault_health(FaultDomainState::Offline);
            }
            let lookup = |id: u32| nodes.iter().find(|node| node.id() == id).copied();
            for leaf in [3u32, 4, 5, 0, 999] {
                assert_eq!(
                    ancestor_imposed_status_by(leaf, nodes.len(), lookup),
                    ancestor_imposed_status(&nodes, leaf),
                    "lookup and slice folds must agree for leaf {leaf}",
                );
            }
        }
    }

    #[test]
    fn a_snapshot_reads_back_as_the_nodes_it_was_encoded_from() {
        // The one definition of how the kernel's wire snapshot is walked: every
        // record decodes back to the node it was encoded from, in wire order,
        // and the promised count is reported without decoding anything.
        let nodes = usb_shaped_tree();
        let mut blob = [0u8; HwTreeHeader::WIRE_LEN + 6 * HwNode::WIRE_LEN];
        let len = encode_snapshot(&mut blob, 11, &nodes);
        let snapshot = snapshot_nodes(&blob[..len]).expect("a well-formed snapshot reads");
        assert_eq!(snapshot.len(), nodes.len());
        assert!(!snapshot.is_empty());
        let mut seen = 0usize;
        for (read, expected) in snapshot.zip(nodes.iter()) {
            assert_eq!(read.id(), expected.id());
            assert_eq!(read.parent(), expected.parent());
            assert_eq!(read.class(), expected.class());
            assert_eq!(read.resources(), expected.resources());
            assert_eq!(read.match_keys(), expected.match_keys());
            seen += 1;
        }
        assert_eq!(seen, nodes.len(), "every promised record is yielded");
    }

    #[test]
    fn a_snapshot_whose_extent_cannot_be_trusted_reads_as_nothing() {
        // A partially-read tree would silently omit nodes a security decision
        // may depend on, so a snapshot that does not hold what its header
        // promises is refused outright rather than walked as far as it goes.
        assert!(snapshot_nodes(&[0u8; 4]).is_none(), "a short header");
        let nodes = usb_shaped_tree();
        let mut blob = [0u8; HwTreeHeader::WIRE_LEN + 6 * HwNode::WIRE_LEN];
        let len = encode_snapshot(&mut blob, 1, &nodes);
        assert!(
            snapshot_nodes(&blob[..len - 1]).is_none(),
            "a header promising one more record than the buffer holds"
        );
        let short = encode_snapshot(&mut blob, 1, &nodes[..5]);
        assert!(
            snapshot_nodes(&blob[..=short]).is_none(),
            "a body longer than its header promises"
        );
        // A count whose byte span overflows is refused before any arithmetic
        // on it can wrap.
        let mut overflowing = [0u8; HwTreeHeader::WIRE_LEN];
        overflowing[..HwTreeHeader::WIRE_LEN]
            .copy_from_slice(&HwTreeHeader::new(0, u64::MAX).to_le_bytes());
        assert!(snapshot_nodes(&overflowing).is_none());
        // An empty tree is well-formed and simply yields nothing.
        let header = HwTreeHeader::new(3, 0).to_le_bytes();
        let empty = snapshot_nodes(&header).expect("an empty snapshot is well-formed");
        assert!(empty.is_empty());
        assert_eq!(empty.count(), 0);
    }

    #[test]
    fn an_undecodable_record_is_skipped_never_half_trusted() {
        // A corrupt record can hide a node; it must never invent one, and it
        // must not stop the walk reaching the records behind it.
        let nodes = usb_shaped_tree();
        let mut blob = [0u8; HwTreeHeader::WIRE_LEN + 6 * HwNode::WIRE_LEN];
        let len = encode_snapshot(&mut blob, 1, &nodes);
        // Corrupt the first record's device-class field to a value no class
        // decodes from, leaving every later record intact.
        let class_at = HwTreeHeader::WIRE_LEN + 12;
        blob[class_at] = 0xFE;
        blob[class_at + 1] = 0xFF;
        let read: usize = snapshot_nodes(&blob[..len])
            .expect("the extent is still sound")
            .filter(|node| node.id() == nodes[0].id())
            .count();
        assert_eq!(read, 0, "the corrupt record is not yielded");
        let survivors: usize = snapshot_nodes(&blob[..len])
            .expect("the extent is still sound")
            .count();
        assert_eq!(
            survivors,
            nodes.len() - 1,
            "and every intact record behind it still is"
        );
    }

    #[test]
    fn a_snapshot_keeps_its_header_and_the_records_it_has_not_walked() {
        let nodes = usb_shaped_tree();
        let mut blob = [0u8; HwTreeHeader::WIRE_LEN + 6 * HwNode::WIRE_LEN];
        let len = encode_snapshot(&mut blob, 11, &nodes);
        let mut snapshot = snapshot_nodes(&blob[..len]).expect("a well-formed snapshot reads");
        assert_eq!(snapshot.header(), HwTreeHeader::new(11, 6));
        assert_eq!(snapshot.records().len(), 6);
        assert_eq!(snapshot.next().map(|node| node.id()), Some(0));
        assert_eq!(snapshot.records().first(), Some(&nodes[1].to_le_bytes()));
    }

    #[test]
    fn a_channel_names_its_endpoint_only_under_its_own_compatible() {
        let mut channel = HwNode::new(2, 1, HwDeviceClass::Other);
        channel.push_match_key(compatible(b"test,channel")).unwrap();
        channel.push_resource(HwResource::endpoint(0x77)).unwrap();
        assert_eq!(channel.channel_endpoint(b"test,channel"), Some(0x77));
        assert_eq!(channel.channel_endpoint(b"test,other"), None);
        let mut bare = HwNode::new(3, 1, HwDeviceClass::Other);
        bare.push_match_key(compatible(b"test,channel")).unwrap();
        assert_eq!(
            bare.channel_endpoint(b"test,channel"),
            None,
            "never guessed at"
        );
    }

    #[test]
    fn a_span_is_inside_only_when_wholly_contained_and_its_end_representable() {
        let window = HwResource::mmio(0x1000, 0x2000);
        assert!(window.spans(0x1000, 0x2000), "the whole window");
        assert!(window.spans(0x1800, 0x10), "a strict interior");
        assert!(!window.spans(0x0FFF, 0x10), "starts below");
        assert!(!window.spans(0x2FF0, 0x20), "runs past the end");
        assert!(!window.spans(u64::MAX, 2), "an end that overflows");
        let lines = HwResource::irq(40, 4);
        assert!(
            lines.spans(43, 1) && !lines.spans(44, 1),
            "a line range is a span too"
        );
    }
}
