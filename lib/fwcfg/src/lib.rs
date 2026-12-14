//! Transport-agnostic QEMU `fw_cfg` DMA client plus the `ramfb`
//! programming helper shared by the aarch64 framebuffer boot console
//! (`kernel/arch/aarch64::video`) and the display-class QEMU verticals.
//!
//! The `fw_cfg` DMA protocol is identical across platforms — an in-RAM
//! [`FWCfgDmaAccess`](https://www.qemu.org/docs/master/specs/fw_cfg.html)
//! structure (all fields big-endian) whose physical address is written
//! to the device's 64-bit big-endian DMA address register; writing the
//! least-significant half triggers a synchronous operation. Only the
//! *location* of that register differs: it is MMIO at `base + 16` on the
//! Arm/riscv `virt` boards and the I/O ports `0x514`/`0x518` on x86. That
//! single difference is the [`DmaAddressRegister`] seam each vertical
//! supplies; everything else — request staging, file-directory scanning,
//! and `RAMFBCfg` programming — lives here once (the
//! transport is the only deliberate parallel-implementation difference,
//! not duplicated logic).
//!
//! The two `virt` boards (riscv64 and aarch64) expose `fw_cfg`
//! identically, so the MMIO transport itself ([`MmioDma`]) lives here too
//! and serves both display verticals; only the x86 I/O-port transport is
//! genuinely distinct and stays in its own vertical.
//!
//! The staging structure and the data buffers are named to the device by
//! physical address, which [`DmaAddressRegister::to_physical`] recovers from
//! a buffer's virtual one: as itself where RAM is identity-mapped (riscv64
//! `virt` boots with paging off), else as the port's mapping says. The crate
//! is allocation-free — every buffer is a bounded stack or caller-supplied
//! slice — so the pre-heap boot console can drive it.

#![no_std]
#![forbid(unsafe_op_in_unsafe_fn)]
#![deny(missing_docs)]

use core::ptr;
use core::sync::atomic::{compiler_fence, Ordering};

use tairix_fdt::{placed_nodes, Fdt};

/// `FW_CFG_SIGNATURE` selector key; reading four bytes yields `QEMU`.
pub const KEY_SIGNATURE: u16 = 0x0000;
/// `FW_CFG_FILE_DIR` selector key.
pub const KEY_FILE_DIR: u16 = 0x0019;

/// `fw_cfg` item name QEMU's `ramfb` device registers.
pub const RAMFB_ITEM: &str = "etc/ramfb";

/// DRM `XRGB8888` fourcc (`'X','R','2','4'`). In memory the byte order
/// is B, G, R, X, matching a 32-bpp little-endian BGRA scan-out word.
pub const DRM_FORMAT_XRGB8888: u32 = 0x3432_5258;

/// `control` bit: the device sets this when an operation failed.
const CTL_ERROR: u32 = 1 << 0;
/// `control` bit: perform a read (device → guest RAM).
const CTL_READ: u32 = 1 << 1;
/// `control` bit: select the item named in the upper 16 bits.
const CTL_SELECT: u32 = 1 << 3;
/// `control` bit: perform a write (guest RAM → device).
const CTL_WRITE: u32 = 1 << 4;

/// Bytes per `FWCfgFile` directory entry (`size` u32 + `select` u16 +
/// `reserved` u16 + `name[56]`).
const DIR_ENTRY_LEN: usize = 64;
/// Offset of the big-endian `select` u16 within a directory entry.
const DIR_SELECT_OFFSET: usize = 4;
/// Offset of the null-terminated name within a directory entry.
const DIR_NAME_OFFSET: usize = 8;
/// Upper bound on directory entries scanned (keeps the scan bounded; a
/// real directory is far smaller). A validation bound on untrusted
/// device input, deliberately fixed.
const MAX_DIR_ENTRIES: usize = 256;
/// Directory entries read per bounded stack chunk while scanning
/// (`file_selector` is allocation-free so the pre-heap boot console can
/// call it; the device's read offset persists across `read_more` calls,
/// so the directory is walked chunk by chunk).
const DIR_CHUNK_ENTRIES: usize = 16;

/// Wire length in bytes of a `RAMFBCfg` structure.
pub const RAMFB_CFG_LEN: usize = 28;

/// The device's 64-bit big-endian DMA address register.
///
/// The single platform-specific seam of the `fw_cfg` DMA client. An
/// implementor writes `dma_phys` into the register most-significant half
/// first; the least-significant-half write triggers the operation
/// QEMU then completes synchronously.
pub trait DmaAddressRegister {
    /// Write the physical address of a staged `FWCfgDmaAccess` to the
    /// device register, triggering the operation.
    fn write_dma_address(&self, dma_phys: u64);

    /// Translate a kernel virtual address (of a DMA control structure or
    /// a data buffer) into the physical address QEMU's DMA engine
    /// dereferences.
    ///
    /// Defaults to the identity map, which is correct for host tests and
    /// for any platform whose kernel buffers are identity-mapped. A
    /// higher-half kernel overrides this to recover the physical address
    /// (see the x86_64 `IoPortDma`, and [`MmioDma::mapped`]). Without it a
    /// buffer's high virtual address would be handed to the device verbatim
    /// and the transfer would fault.
    fn to_physical(&self, virt: u64) -> u64 {
        virt
    }
}

/// In-RAM DMA control structure (QEMU `FWCfgDmaAccess`). All fields are
/// big-endian on the wire; staged through volatile stores in
/// [`FwCfg::op`]. One lives on the stack per operation; its address and
/// the data-buffer address are mapped to physical through
/// [`DmaAddressRegister::to_physical`] before they reach the device.
#[repr(C, align(8))]
struct FWCfgDmaAccess {
    control: u32,
    length: u32,
    address: u64,
}

/// Failure modes of the `fw_cfg` client.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FwCfgError {
    /// The device reported the error bit (or a non-zero residual
    /// `control`) after an operation.
    Transfer,
    /// A buffer length or address did not fit the device's `u32`/`u64`
    /// registers.
    OutOfRange,
    /// The signature item did not read back as `QEMU`.
    SignatureMismatch,
    /// The file directory reported an implausible entry count.
    DirectoryTooLarge,
    /// The requested file item was not present in the directory.
    ItemNotFound,
}

/// A `fw_cfg` DMA client parameterised over the platform's DMA
/// address-register transport.
pub struct FwCfg<T: DmaAddressRegister> {
    dma: T,
}

impl<T: DmaAddressRegister> FwCfg<T> {
    /// Wrap a DMA address-register transport.
    #[must_use]
    pub const fn new(dma: T) -> Self {
        Self { dma }
    }

    /// Stage a [`FWCfgDmaAccess`] on the stack (fields in the device's
    /// big-endian wire form), trigger the operation through the
    /// transport, and confirm the device cleared `control`.
    ///
    /// # Errors
    ///
    /// [`FwCfgError::Transfer`] if the device sets the error bit or
    /// leaves a non-zero residual `control`.
    fn op(&self, control: u32, length: u32, address: u64) -> Result<(), FwCfgError> {
        let mut access = FWCfgDmaAccess {
            control: 0,
            length: 0,
            address: 0,
        };
        // Stage the request in the device's big-endian wire form. Volatile
        // stores keep the writes from being reordered past the trigger.
        //
        // SAFETY: `&mut access` is a unique, 8-byte-aligned stack local
        // that lives across the synchronous DMA; the stores touch only
        // its own fields.
        let buffer_phys = self.dma.to_physical(address);
        unsafe {
            ptr::write_volatile(ptr::addr_of_mut!(access.control), control.to_be());
            ptr::write_volatile(ptr::addr_of_mut!(access.length), length.to_be());
            ptr::write_volatile(ptr::addr_of_mut!(access.address), buffer_phys.to_be());
        }

        let dma_phys = self.dma.to_physical(ptr::addr_of!(access) as u64);
        compiler_fence(Ordering::SeqCst);
        self.dma.write_dma_address(dma_phys);
        compiler_fence(Ordering::SeqCst);

        // SAFETY: QEMU completes the operation synchronously and clears
        // `control`; this volatile read observes the result of the same
        // live stack local.
        let result = unsafe { ptr::read_volatile(ptr::addr_of!(access.control)) };
        let result = u32::from_be(result);
        if result & CTL_ERROR != 0 || result != 0 {
            return Err(FwCfgError::Transfer);
        }
        Ok(())
    }

    /// Select `key` and read `buf.len()` bytes of its data into `buf`.
    ///
    /// # Errors
    ///
    /// [`FwCfgError::OutOfRange`] if `buf` is larger than a `u32`;
    /// [`FwCfgError::Transfer`] on a device-reported failure.
    pub fn read_item(&self, key: u16, buf: &mut [u8]) -> Result<(), FwCfgError> {
        let len = u32::try_from(buf.len()).map_err(|_| FwCfgError::OutOfRange)?;
        let addr = buf.as_mut_ptr() as u64;
        self.op((u32::from(key) << 16) | CTL_SELECT | CTL_READ, len, addr)
    }

    /// Continue reading `buf.len()` bytes of the currently-selected item
    /// (no re-select; the device's offset persists from a prior call).
    ///
    /// # Errors
    ///
    /// As [`Self::read_item`].
    pub fn read_more(&self, buf: &mut [u8]) -> Result<(), FwCfgError> {
        let len = u32::try_from(buf.len()).map_err(|_| FwCfgError::OutOfRange)?;
        let addr = buf.as_mut_ptr() as u64;
        self.op(CTL_READ, len, addr)
    }

    /// Select `key` and write `buf` into its data (DMA write).
    ///
    /// # Errors
    ///
    /// As [`Self::read_item`].
    pub fn write_item(&self, key: u16, buf: &[u8]) -> Result<(), FwCfgError> {
        let len = u32::try_from(buf.len()).map_err(|_| FwCfgError::OutOfRange)?;
        let addr = buf.as_ptr() as u64;
        self.op((u32::from(key) << 16) | CTL_SELECT | CTL_WRITE, len, addr)
    }

    /// Confirm the device answers with its `QEMU` signature, a
    /// round-trip sanity check on the DMA read path.
    ///
    /// # Errors
    ///
    /// [`FwCfgError::SignatureMismatch`] if the bytes are not `QEMU`;
    /// [`FwCfgError::Transfer`] on a device-reported failure.
    pub fn check_signature(&self) -> Result<(), FwCfgError> {
        let mut sig = [0u8; 4];
        self.read_item(KEY_SIGNATURE, &mut sig)?;
        if &sig != b"QEMU" {
            return Err(FwCfgError::SignatureMismatch);
        }
        Ok(())
    }

    /// Find the selector key of the named file item in the `fw_cfg`
    /// file directory.
    ///
    /// # Errors
    ///
    /// [`FwCfgError::DirectoryTooLarge`] if the directory reports an
    /// implausible entry count; [`FwCfgError::ItemNotFound`] if `name`
    /// is absent; [`FwCfgError::Transfer`] on a device-reported failure.
    pub fn file_selector(&self, name: &str) -> Result<u16, FwCfgError> {
        let mut count_buf = [0u8; 4];
        self.read_item(KEY_FILE_DIR, &mut count_buf)?;
        let count = u32::from_be_bytes(count_buf) as usize;
        if count == 0 || count > MAX_DIR_ENTRIES {
            return Err(FwCfgError::DirectoryTooLarge);
        }
        let mut chunk = [0u8; DIR_CHUNK_ENTRIES * DIR_ENTRY_LEN];
        let mut remaining = count;
        while remaining > 0 {
            let take = remaining.min(DIR_CHUNK_ENTRIES);
            let buf = &mut chunk[..take * DIR_ENTRY_LEN];
            self.read_more(buf)?;
            if let Some(selector) = find_selector(buf, name) {
                return Ok(selector);
            }
            remaining -= take;
        }
        Err(FwCfgError::ItemNotFound)
    }

    /// Program QEMU's `ramfb` device to scan out from `cfg`.
    ///
    /// Locates the `etc/ramfb` item, verifies the device signature, and
    /// DMA-writes the big-endian [`RamfbConfig`] into it.
    ///
    /// # Errors
    ///
    /// Any error from [`Self::check_signature`], [`Self::file_selector`],
    /// or [`Self::write_item`].
    pub fn program_ramfb(&self, cfg: &RamfbConfig) -> Result<(), FwCfgError> {
        self.check_signature()?;
        let selector = self.file_selector(RAMFB_ITEM)?;
        self.write_item(selector, &cfg.to_be_bytes())
    }
}

/// Scan a raw `fw_cfg` file directory entry buffer for `name`, returning
/// its big-endian selector key. Pure helper, separated for host
/// unit-testing.
fn find_selector(entries: &[u8], name: &str) -> Option<u16> {
    for entry in entries.as_chunks::<DIR_ENTRY_LEN>().0 {
        let name_bytes = &entry[DIR_NAME_OFFSET..];
        let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(0);
        if &name_bytes[..end] == name.as_bytes() {
            return Some(u16::from_be_bytes([
                entry[DIR_SELECT_OFFSET],
                entry[DIR_SELECT_OFFSET + 1],
            ]));
        }
    }
    None
}

/// Scan-out width the TAIRiX boot path programs a QEMU `ramfb` boot
/// console with. `ramfb` exposes no display to probe (there is no
/// EDID): the guest chooses the geometry and QEMU sizes its window to
/// match. A classic 4:3 mode is large enough for a useful boot log
/// while keeping a statically-reserved surface modest (3 MiB). One
/// definition, so the arch ports programming the console and a host
/// consumer computing on-screen positions (the desktop QEMU vertical's
/// pointer script) can never disagree about the surface.
pub const RAMFB_CONSOLE_WIDTH_PX: u32 = 1024;

/// Scan-out height of the TAIRiX `ramfb` boot console
/// (see [`RAMFB_CONSOLE_WIDTH_PX`]).
pub const RAMFB_CONSOLE_HEIGHT_PX: u32 = 768;

/// Geometry handed to QEMU's `ramfb` device (`RAMFBCfg`).
///
/// All fields are serialised big-endian by [`RamfbConfig::to_be_bytes`],
/// the wire form the device expects.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RamfbConfig {
    /// Physical base address of the scan-out surface in guest RAM.
    pub phys_base: u64,
    /// DRM fourcc pixel format (e.g. [`DRM_FORMAT_XRGB8888`]).
    pub drm_format: u32,
    /// Reserved flags (zero).
    pub flags: u32,
    /// Surface width in pixels.
    pub width: u32,
    /// Surface height in pixels.
    pub height: u32,
    /// Scanline stride in bytes.
    pub stride: u32,
}

impl RamfbConfig {
    /// Serialise to the device's 28-byte big-endian `RAMFBCfg` layout.
    #[must_use]
    pub fn to_be_bytes(&self) -> [u8; RAMFB_CFG_LEN] {
        let mut cfg = [0u8; RAMFB_CFG_LEN];
        cfg[0..8].copy_from_slice(&self.phys_base.to_be_bytes());
        cfg[8..12].copy_from_slice(&self.drm_format.to_be_bytes());
        cfg[12..16].copy_from_slice(&self.flags.to_be_bytes());
        cfg[16..20].copy_from_slice(&self.width.to_be_bytes());
        cfg[20..24].copy_from_slice(&self.height.to_be_bytes());
        cfg[24..28].copy_from_slice(&self.stride.to_be_bytes());
        cfg
    }
}

/// `compatible` string the Arm/riscv `virt` boards' `fw_cfg` node
/// advertises.
const FW_CFG_MMIO_COMPATIBLE: &str = "qemu,fw-cfg-mmio";

/// Offset of the 64-bit big-endian DMA address register from the
/// `fw_cfg` MMIO base (the Arm/riscv `virt`-board layout).
const DMA_REG_OFFSET: u64 = 16;

/// Bytes of a `virt`-board `fw_cfg` device's register block: the data and
/// selector registers, then the DMA address register.
pub const MMIO_REGISTERS_LEN: u64 = DMA_REG_OFFSET + 8;

/// MMIO [`DmaAddressRegister`] transport over a `virt`-board `fw_cfg`
/// device.
///
/// The Arm/riscv `virt` boards expose `fw_cfg` identically — a
/// `qemu,fw-cfg-mmio` node whose `reg` base carries the 64-bit
/// big-endian DMA address register at `base + 16` — so this one
/// transport serves both the riscv64 and aarch64 display verticals
/// (x86 uses the distinct I/O-port transport). The base is discovered from
/// the device tree; a port that maps neither the registers nor RAM at their
/// physical addresses says where they are ([`MmioDma::mapped`]).
pub struct MmioDma {
    base: u64,
    registers: u64,
    to_physical: fn(u64) -> u64,
}

/// A virtual address that is its own physical one.
const fn identity(virt: u64) -> u64 {
    virt
}

/// Failure modes locating the `fw_cfg` MMIO device.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MmioDmaError {
    /// No `qemu,fw-cfg-mmio` node in the device tree.
    NotFound,
}

impl MmioDma {
    /// The CPU-physical base of the `fw_cfg` register block `dtb` names: the
    /// first `reg` window, translated through the buses above it, of the
    /// first operational compatible node whose window holds the block
    /// ([`MMIO_REGISTERS_LEN`]).
    ///
    /// # Errors
    ///
    /// [`MmioDmaError::NotFound`] if no such node is present.
    pub fn find(dtb: &Fdt<'_>) -> Result<u64, MmioDmaError> {
        let mut walk = placed_nodes(dtb);
        while let Some(Ok(node)) = walk.next() {
            if node.is_compatible(FW_CFG_MMIO_COMPATIBLE) {
                if let Some((base, _)) = walk.reg(0).filter(|&(_, len)| len >= MMIO_REGISTERS_LEN) {
                    return Ok(base);
                }
            }
        }
        Err(MmioDmaError::NotFound)
    }

    /// The transport over the `fw_cfg` device `dtb` names, its registers and
    /// RAM reached at their physical addresses.
    ///
    /// # Errors
    ///
    /// As [`find`](Self::find).
    ///
    /// # Safety
    ///
    /// For as long as the transport is used, the register block is mapped at
    /// its physical address as device memory nothing else drives, and every
    /// buffer a transfer names is reachable at its physical address.
    pub unsafe fn from_dtb(dtb: &Fdt<'_>) -> Result<Self, MmioDmaError> {
        Self::find(dtb).map(|base| Self {
            base,
            registers: base,
            to_physical: identity,
        })
    }

    /// CPU-physical MMIO base of the discovered `fw_cfg` register block,
    /// which a port types as registers like the UART's and the interrupt
    /// controller's.
    #[must_use]
    pub fn base(&self) -> u64 {
        self.base
    }

    /// The device at physical `base`, reached as a port reaches it that maps
    /// neither its registers nor RAM at their physical addresses: the register
    /// block at `registers`, and a buffer at the physical address
    /// `to_physical` gives for its virtual one — `u64::MAX` for one no mapping
    /// names, which fails the transfer rather than aiming it elsewhere.
    ///
    /// # Safety
    ///
    /// For as long as the transport is used, `registers` maps the register
    /// block at `base` as device memory nothing else drives, and
    /// `to_physical` answers a buffer's true physical address or `u64::MAX`.
    #[must_use]
    pub const unsafe fn mapped(base: u64, registers: u64, to_physical: fn(u64) -> u64) -> Self {
        Self {
            base,
            registers,
            to_physical,
        }
    }
}

impl DmaAddressRegister for MmioDma {
    fn write_dma_address(&self, dma_phys: u64) {
        let high = u32::try_from(dma_phys >> 32).unwrap_or(0);
        let low = (dma_phys & 0xFFFF_FFFF) as u32;
        // SAFETY: `registers + DMA_REG_OFFSET` is the `fw_cfg` DMA address
        // register the device tree names, where the port maps it; both
        // halves are 4-byte aligned. The big-endian
        // register expects the most-significant half first (at `+0`),
        // then the least-significant half (at `+4`), whose write triggers
        // the operation; a little-endian `to_be()` store lands the bytes
        // the big-endian register expects.
        unsafe {
            ptr::write_volatile((self.registers + DMA_REG_OFFSET) as *mut u32, high.to_be());
            ptr::write_volatile(
                (self.registers + DMA_REG_OFFSET + 4) as *mut u32,
                low.to_be(),
            );
        }
    }

    fn to_physical(&self, virt: u64) -> u64 {
        (self.to_physical)(virt)
    }
}

#[cfg(test)]
extern crate alloc;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::borrow::ToOwned;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    /// Build a single 64-byte file-directory entry naming `name` with
    /// big-endian selector `select`.
    fn entry(select: u16, name: &str) -> Vec<u8> {
        let mut e = vec![0u8; DIR_ENTRY_LEN];
        e[DIR_SELECT_OFFSET..DIR_SELECT_OFFSET + 2].copy_from_slice(&select.to_be_bytes());
        let bytes = name.as_bytes();
        e[DIR_NAME_OFFSET..DIR_NAME_OFFSET + bytes.len()].copy_from_slice(bytes);
        e
    }

    /// The register block is found where the CPU reaches it through the
    /// buses above it, on the first operational node whose window holds it.
    #[test]
    fn the_register_block_is_where_the_cpu_reaches_it() {
        let mut b = tairix_fdt::write::FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.begin_node("fw-cfg@9020000");
        b.prop_str("compatible", FW_CFG_MMIO_COMPATIBLE);
        b.prop_str("status", "disabled");
        b.prop_cells("reg", &[0, 0x0902_0000, 0, 0x18]);
        b.end_node();
        b.begin_node("soc");
        b.prop_u32("#address-cells", 1);
        b.prop_u32("#size-cells", 1);
        b.prop_cells("ranges", &[0, 0, 0x1000_0000, 0x10_0000]);
        b.begin_node("fw-cfg@100");
        b.prop_str("compatible", FW_CFG_MMIO_COMPATIBLE);
        b.prop_cells("reg", &[0x100]);
        b.end_node();
        b.begin_node("fw-cfg@1000");
        b.prop_str("compatible", FW_CFG_MMIO_COMPATIBLE);
        b.prop_cells("reg", &[0x1000, 0x10]);
        b.end_node();
        b.begin_node("fw-cfg@2000");
        b.prop_str("compatible", FW_CFG_MMIO_COMPATIBLE);
        b.prop_cells("reg", &[0x2000, 0x18]);
        b.end_node();
        b.end_node();
        b.end_node();
        let blob = b.build();
        let tree = Fdt::new(&blob).expect("a tree");
        assert_eq!(MmioDma::find(&tree), Ok(0x1000_2000));

        let mut b = tairix_fdt::write::FdtWriter::new();
        b.begin_node("");
        b.end_node();
        let blob = b.build();
        let tree = Fdt::new(&blob).expect("a tree");
        assert_eq!(MmioDma::find(&tree), Err(MmioDmaError::NotFound));
    }

    /// A block running past the end of the address space is no block: its
    /// registers' addresses would wrap.
    #[test]
    fn a_register_block_running_past_the_address_space_is_not_found() {
        let mut b = tairix_fdt::write::FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.begin_node("fw-cfg@fffffffffffffff0");
        b.prop_str("compatible", FW_CFG_MMIO_COMPATIBLE);
        b.prop_cells("reg", &[0xffff_ffff, 0xffff_fff0, 0, 0x18]);
        b.end_node();
        b.end_node();
        let blob = b.build();
        let tree = Fdt::new(&blob).expect("a tree");
        assert_eq!(MmioDma::find(&tree), Err(MmioDmaError::NotFound));
    }

    #[test]
    fn find_selector_matches_the_named_entry() {
        let mut dir = entry(0x0041, "etc/other");
        dir.extend_from_slice(&entry(0x0030, RAMFB_ITEM));
        assert_eq!(find_selector(&dir, RAMFB_ITEM), Some(0x0030));
    }

    #[test]
    fn find_selector_returns_none_when_absent() {
        let dir = entry(0x0041, "etc/other");
        assert_eq!(find_selector(&dir, RAMFB_ITEM), None);
    }

    #[test]
    fn find_selector_does_not_prefix_match() {
        // "etc/ramfb-extra" must not match the shorter "etc/ramfb".
        let dir = entry(0x0030, "etc/ramfb-extra");
        assert_eq!(find_selector(&dir, RAMFB_ITEM), None);
    }

    use core::cell::RefCell;

    /// Host stand-in for the device: serves the `fw_cfg` file directory
    /// from an in-memory byte stream by decoding each staged
    /// `FWCfgDmaAccess` the client hands to [`DmaAddressRegister`].
    ///
    /// The mock honours the wire contract the real device implements:
    /// a select restarts the stream, a read copies from the persistent
    /// offset, and `control` is cleared on success — so the chunked
    /// `file_selector` walk is exercised end to end on the host.
    struct MockDma {
        /// `FW_CFG_FILE_DIR` payload: big-endian count then the entries.
        directory: Vec<u8>,
        offset: RefCell<usize>,
        selected: RefCell<u16>,
    }

    impl MockDma {
        fn new(directory: Vec<u8>) -> Self {
            Self {
                directory,
                offset: RefCell::new(0),
                selected: RefCell::new(0),
            }
        }
    }

    impl DmaAddressRegister for MockDma {
        fn write_dma_address(&self, dma_phys: u64) {
            // SAFETY: the client staged a live, 8-byte-aligned
            // `FWCfgDmaAccess` on its stack and passed its address; the
            // struct outlives this synchronous call and the field
            // projections below stay within it.
            let access = dma_phys as *mut FWCfgDmaAccess;
            let control =
                u32::from_be(unsafe { ptr::read_volatile(ptr::addr_of!((*access).control)) });
            let length =
                u32::from_be(unsafe { ptr::read_volatile(ptr::addr_of!((*access).length)) })
                    as usize;
            let address =
                u64::from_be(unsafe { ptr::read_volatile(ptr::addr_of!((*access).address)) });
            if control & CTL_SELECT != 0 {
                *self.selected.borrow_mut() = (control >> 16) as u16;
                *self.offset.borrow_mut() = 0;
            }
            if control & CTL_READ != 0 {
                let source: &[u8] = match *self.selected.borrow() {
                    KEY_SIGNATURE => b"QEMU",
                    KEY_FILE_DIR => &self.directory,
                    _ => &[],
                };
                let mut offset = self.offset.borrow_mut();
                let end = (*offset + length).min(source.len());
                let served = &source[(*offset).min(source.len())..end];
                // SAFETY: the client's read buffer is `length` bytes at
                // `address` (its own live slice); `served` never exceeds
                // `length`.
                unsafe {
                    ptr::copy_nonoverlapping(served.as_ptr(), address as *mut u8, served.len());
                }
                *offset += length;
            }
            // SAFETY: same live staging struct as above; clearing
            // `control` reports success exactly as the device does.
            unsafe { ptr::write_volatile(ptr::addr_of_mut!((*access).control), 0) };
        }
    }

    /// A directory payload of `names` in order, selectors `1..`.
    fn directory(names: &[&str]) -> Vec<u8> {
        let mut dir = Vec::new();
        dir.extend_from_slice(&u32::try_from(names.len()).unwrap().to_be_bytes());
        for (i, name) in names.iter().enumerate() {
            dir.extend_from_slice(&entry(u16::try_from(i + 1).unwrap(), name));
        }
        dir
    }

    #[test]
    fn file_selector_finds_an_entry_beyond_the_first_chunk() {
        // 20 entries crosses the 16-entry chunk boundary; the target sits
        // in the second chunk, proving the persistent-offset walk.
        let mut names: Vec<String> = (0..19).map(|i| format!("etc/other{i}")).collect();
        names.push(RAMFB_ITEM.to_owned());
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let fwcfg = FwCfg::new(MockDma::new(directory(&name_refs)));
        assert_eq!(fwcfg.file_selector(RAMFB_ITEM), Ok(20));
    }

    #[test]
    fn file_selector_fails_closed_on_an_empty_directory() {
        let fwcfg = FwCfg::new(MockDma::new(0u32.to_be_bytes().to_vec()));
        assert_eq!(
            fwcfg.file_selector(RAMFB_ITEM),
            Err(FwCfgError::DirectoryTooLarge)
        );
    }

    #[test]
    fn file_selector_fails_closed_on_an_implausible_count() {
        let count = u32::try_from(MAX_DIR_ENTRIES + 1).unwrap();
        let fwcfg = FwCfg::new(MockDma::new(count.to_be_bytes().to_vec()));
        assert_eq!(
            fwcfg.file_selector(RAMFB_ITEM),
            Err(FwCfgError::DirectoryTooLarge)
        );
    }

    #[test]
    fn file_selector_reports_a_missing_item() {
        let fwcfg = FwCfg::new(MockDma::new(directory(&["etc/other"])));
        assert_eq!(
            fwcfg.file_selector(RAMFB_ITEM),
            Err(FwCfgError::ItemNotFound)
        );
    }

    #[test]
    fn ramfb_config_serialises_big_endian() {
        let cfg = RamfbConfig {
            phys_base: 0x1122_3344_5566_7788,
            drm_format: DRM_FORMAT_XRGB8888,
            flags: 0,
            width: 64,
            height: 48,
            stride: 256,
        };
        let bytes = cfg.to_be_bytes();
        assert_eq!(&bytes[0..8], &0x1122_3344_5566_7788u64.to_be_bytes());
        assert_eq!(&bytes[8..12], &DRM_FORMAT_XRGB8888.to_be_bytes());
        assert_eq!(&bytes[12..16], &[0, 0, 0, 0]);
        assert_eq!(&bytes[16..20], &64u32.to_be_bytes());
        assert_eq!(&bytes[20..24], &48u32.to_be_bytes());
        assert_eq!(&bytes[24..28], &256u32.to_be_bytes());
    }
}
