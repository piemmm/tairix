//! In-crate tests for the MMIO bus driver.
//!
//! The DTB fixture below mirrors QEMU's `virt` machine: a fixed
//! grid of virtio-MMIO transport slots starting at `0x0A00_0000`,
//! each 0x200 bytes wide (`hw/arm/virt.c`,
//! `hw/riscv/virt.c`). The fixture exposes four slots; the MMIO
//! register fake populates the first two with attached devices
//! (virtio-net, virtio-blk) and the other two with the "empty"
//! `DeviceID == 0` sentinel, so the walker must enumerate exactly
//! two devices in document order — matching what real QEMU
//! presents when started with `-device virtio-net-device -device
//! virtio-blk-device`.
//!
//! Per the production driver crate exposes only
//! `register`; the test module reaches into the `pub(crate)`
//! enumeration core directly.

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::ptr::NonNull;

use tairix_abi::driver::bus::{Bus, BusDevice};
use tairix_abi::{
    CapabilityId, DriverError, DriverHost, DriverKind, MmioMapError, MmioMapper, RegisterWindow,
};
use tairix_fdt::Fdt;

use tairix_virtio::transport_mmio::regs::MAGIC_VALUE as VIRTIO_MMIO_MAGIC;
use tairix_virtio::transport_mmio::SlotWindows;

use crate::enumerate::{Mmio, VIRTIO_MMIO_DEFAULT_VENDOR};
use crate::transport::MmioRead;

// ---- Mock MMIO mapper ----------------------------------------------------

/// Stand-in for the kernel's MMIO-map facility (mirrors the PCI
/// crate's mock). Backs every minted [`RegisterWindow`] with a fixed
/// heap buffer that outlives the mapper and every window; `granted`
/// models the `CAP_MMIO_MAP` check.
struct MockMapper {
    /// `u32`-element backing so its base is ≥ 4-byte aligned, matching
    /// the page-aligned mapping the real kernel mapper produces.
    backing: RefCell<Vec<u32>>,
    granted: bool,
}

impl MockMapper {
    fn new(granted: bool) -> Self {
        Self {
            // 0x400 words = 4 KiB.
            backing: RefCell::new(vec![0u32; 0x400]),
            granted,
        }
    }
}

impl MmioMapper for MockMapper {
    fn map_window(&self, phys_base: u64, len: usize) -> Result<RegisterWindow, MmioMapError> {
        if !self.granted {
            return Err(MmioMapError::CapabilityMissing);
        }
        if len == 0 {
            return Err(MmioMapError::InvalidRegion);
        }
        let mut backing = self.backing.borrow_mut();
        if len > backing.len() * 4 {
            return Err(MmioMapError::Unsupported);
        }
        let base = NonNull::new(backing.as_mut_ptr().cast::<u8>()).expect("non-null heap buffer");
        // SAFETY: `base` covers `backing.len() * 4 >= len` bytes and is
        // 4-byte aligned (the `Vec<u32>` allocation guarantee); the
        // backing lives for the mapper's lifetime, which outlives every
        // window minted here, and no other reference aliases it while
        // the window is live.
        Ok(unsafe { RegisterWindow::from_mapping(phys_base, base, len) })
    }
}

// ---- Mock host -----------------------------------------------------------

struct MockHost {
    granted: bool,
}

impl DriverHost for MockHost {
    fn has_capability(&self, cap: CapabilityId) -> bool {
        self.granted && cap == CapabilityId::DRV_LOAD
    }
    fn kind(&self) -> DriverKind {
        DriverKind::UserSpace
    }
}

// ---- MMIO fake -----------------------------------------------------------

struct FakeMmio {
    regs: Vec<(u64, u32)>,
}

impl MmioRead for FakeMmio {
    fn read32(&self, physical_address: u64) -> u32 {
        self.regs
            .iter()
            .find(|(a, _)| *a == physical_address)
            .map_or(0, |(_, v)| *v)
    }
}

/// A minimal `virt`-style tree with `slot_count` `virtio_mmio` nodes laid out
/// at the canonical `0x0A00_0000 + i * 0x200` grid.
fn build_virt_dtb(slot_count: u32) -> Vec<u8> {
    let bases: Vec<u64> = (0..slot_count)
        .map(|i| 0x0A00_0000 + u64::from(i) * 0x200)
        .collect();
    build_virt_dtb_at(&bases, 0x200)
}

/// The bus over `dtb`, whose identifier registers answer as `regs` says.
fn bus_over(dtb: Fdt<'_>, regs: Vec<(u64, u32)>) -> Result<Mmio<'_, FakeMmio>, DriverError> {
    let slots = SlotWindows::of(&dtb)?;
    Ok(Mmio::new(dtb, slots, FakeMmio { regs }))
}

/// The aperture spanning every slot of `blob`, which the bus's one reader
/// covers.
fn aperture(blob: &[u8]) -> Option<(u64, u64)> {
    SlotWindows::of(&Fdt::new(blob).expect("DTB parses"))
        .expect("slots read")
        .span()
}

fn slot(base: u64, device_id: u32, vendor: u32, version: u32) -> [(u64, u32); 4] {
    [
        (base, VIRTIO_MMIO_MAGIC),
        (base + 0x004, version),
        (base + 0x008, device_id),
        (base + 0x00C, vendor),
    ]
}

// ---- Tests ---------------------------------------------------------------

#[test]
fn register_requires_drv_load_capability() {
    let denied = MockHost { granted: false };
    assert_eq!(crate::register(&denied), Err(DriverError::PermissionDenied));
    let allowed = MockHost { granted: true };
    let h = crate::register(&allowed).expect("granted host registers cleanly");
    assert_ne!(h.as_u64(), 0);
}

#[test]
fn virt_enumeration_matches_exact_device_list() {
    let blob = build_virt_dtb(4);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    // Slot 0: virtio-net (DeviceID = 1).
    // Slot 1: virtio-blk (DeviceID = 2).
    // Slots 2..3: empty (DeviceID == 0).
    let mut regs: Vec<(u64, u32)> = Vec::new();
    regs.extend_from_slice(&slot(0x0A00_0000, 1, 0x554D_4551, 2));
    regs.extend_from_slice(&slot(0x0A00_0200, 2, 0x554D_4551, 2));
    // Slots 2 and 3: MagicValue present but DeviceID = 0 (= empty).
    regs.extend_from_slice(&slot(0x0A00_0400, 0, 0x554D_4551, 2));
    regs.extend_from_slice(&slot(0x0A00_0600, 0, 0x554D_4551, 2));

    let bus = bus_over(dtb, regs).expect("slots read");
    let mut out = [BusDevice {
        vendor: 0,
        device: 0,
        class: 0,
        reserved0: 0,
        address: 0,
    }; 8];
    let n = (&bus as &dyn Bus).enumerate(&mut out).expect("enum ok");
    let got: Vec<_> = out[..n].to_vec();
    let want = vec![
        BusDevice {
            vendor: 0x554D_4551,
            device: 1,
            class: 2,
            reserved0: 0,
            address: 0x0A00_0000,
        },
        BusDevice {
            vendor: 0x554D_4551,
            device: 2,
            class: 2,
            reserved0: 0,
            address: 0x0A00_0200,
        },
    ];
    assert_eq!(got, want);
}

#[test]
fn short_buffer_yields_buffer_too_small() {
    let blob = build_virt_dtb(4);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let mut regs: Vec<(u64, u32)> = Vec::new();
    regs.extend_from_slice(&slot(0x0A00_0000, 1, 0x554D_4551, 2));
    regs.extend_from_slice(&slot(0x0A00_0200, 2, 0x554D_4551, 2));
    let bus = bus_over(dtb, regs).expect("slots read");
    let mut out = [BusDevice {
        vendor: 0,
        device: 0,
        class: 0,
        reserved0: 0,
        address: 0,
    }; 1];
    assert_eq!(
        (&bus as &dyn Bus).enumerate(&mut out),
        Err(DriverError::BufferTooSmall),
    );
    assert_eq!(out[0].device, 1);
}

#[test]
fn slot_without_magic_is_skipped() {
    let blob = build_virt_dtb(2);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let regs: Vec<(u64, u32)> = vec![
        // Wrong magic on slot 0: skipped silently.
        (0x0A00_0000, 0xDEAD_BEEF),
        // Slot 1 fully populated.
        (0x0A00_0200, VIRTIO_MMIO_MAGIC),
        (0x0A00_0200 + 0x004, 1),
        (0x0A00_0200 + 0x008, 3), // DeviceID 3 = console.
        (0x0A00_0200 + 0x00C, 0), // VendorID = 0 -> driver substitutes fallback.
    ];
    let bus = bus_over(dtb, regs).expect("slots read");
    let mut out = [BusDevice {
        vendor: 0,
        device: 0,
        class: 0,
        reserved0: 0,
        address: 0,
    }; 4];
    let n = (&bus as &dyn Bus).enumerate(&mut out).expect("enum ok");
    assert_eq!(n, 1);
    assert_eq!(out[0].vendor, VIRTIO_MMIO_DEFAULT_VENDOR);
    assert_eq!(out[0].device, 3);
    assert_eq!(out[0].address, 0x0A00_0200);
}

#[test]
fn empty_dtb_enumerates_to_zero() {
    let blob = build_virt_dtb(0);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let bus = bus_over(dtb, Vec::new()).expect("slots read");
    let mut out = [BusDevice {
        vendor: 0,
        device: 0,
        class: 0,
        reserved0: 0,
        address: 0,
    }; 4];
    assert_eq!((&bus as &dyn Bus).enumerate(&mut out), Ok(0));
}

#[test]
fn map_slot_window_hands_off_to_kernel_mapper() {
    let blob = build_virt_dtb(4);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let regs: Vec<(u64, u32)> = slot(0x0A00_0200, 2, 0x554D_4551, 2).to_vec();
    let bus = bus_over(dtb, regs).expect("slots read");
    let mapper = MockMapper::new(true);
    // Slot 1 sits at 0x0A00_0200 with a 0x200-byte window.
    let window = bus
        .map_slot_window(0x0A00_0200, &mapper)
        .expect("slot maps");
    assert_eq!(window.phys_base(), 0x0A00_0200);
    assert_eq!(window.len(), 0x200);
    window.write_u32(0, VIRTIO_MMIO_MAGIC).expect("in bounds");
    assert_eq!(window.read_u32(0).expect("in bounds"), VIRTIO_MMIO_MAGIC);
}

#[test]
fn map_slot_window_reports_not_found_for_unknown_base() {
    let blob = build_virt_dtb(2);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let bus = bus_over(dtb, Vec::new()).expect("slots read");
    let mapper = MockMapper::new(true);
    // No slot is laid out at this address.
    assert_eq!(
        bus.map_slot_window(0x0B00_0000, &mapper).unwrap_err(),
        DriverError::NotFound
    );
}

#[test]
fn map_slot_window_propagates_capability_denial() {
    let blob = build_virt_dtb(2);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let bus = bus_over(dtb, Vec::new()).expect("slots read");
    // Mapper without CAP_MMIO_MAP: the hand-off surfaces the refusal.
    let mapper = MockMapper::new(false);
    assert_eq!(
        bus.map_slot_window(0x0A00_0000, &mapper).unwrap_err(),
        DriverError::PermissionDenied
    );
}

#[test]
fn slot_window_len_reports_the_dtb_declared_extent() {
    let blob = build_virt_dtb(4);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let bus = bus_over(dtb, Vec::new()).expect("slots read");
    // The extent comes from the tree alone: no device register is read.
    assert_eq!(bus.slot_window_len(0x0A00_0200), Ok(0x200));
}

#[test]
fn slot_window_len_reports_not_found_for_unknown_base() {
    let blob = build_virt_dtb(2);
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let bus = bus_over(dtb, Vec::new()).expect("slots read");
    assert_eq!(
        bus.slot_window_len(0x0B00_0000).unwrap_err(),
        DriverError::NotFound
    );
}

/// A minimal `virt`-style tree whose `virtio,mmio` slots sit at the
/// caller-supplied `bases`, each advertising a `length`-byte window. The
/// constructor test points the bases at a host buffer so the volatile
/// reader the constructor mints reads real memory.
fn build_virt_dtb_at(bases: &[u64], length: u64) -> Vec<u8> {
    let mut b = tairix_fdt::write::FdtWriter::new();
    b.begin_node("");
    b.prop_u32("#address-cells", 2);
    b.prop_u32("#size-cells", 2);
    for base in bases {
        b.begin_node(&alloc::format!("virtio_mmio@{base:x}"));
        b.prop_str("compatible", "virtio,mmio");
        let mut reg = Vec::new();
        reg.extend_from_slice(&base.to_be_bytes());
        reg.extend_from_slice(&length.to_be_bytes());
        b.prop("reg", &reg);
        b.end_node();
    }
    b.end_node();
    b.build()
}

#[test]
fn the_aperture_spans_every_slot() {
    assert_eq!(aperture(&build_virt_dtb(4)), Some((0x0A00_0000, 0x800)));
    assert_eq!(aperture(&build_virt_dtb(0)), None);
}

#[test]
fn virtio_mmio_bus_from_dtb_enumerates_attached_slots() {
    // Host stand-in for the MMIO aperture: a word buffer whose address
    // the DTB slot bases point at, so the volatile reader the
    // constructor mints reads the stamped identifier registers (the
    // host-buildable exercise of the constructor's `unsafe` reader).
    let mut backing = vec![0u32; 0x400];
    let base = backing.as_ptr() as u64;
    let stride = 0x200u64;
    let bases = [base, base + stride];

    // Stamp slot 0 = virtio-net (DeviceID 1), slot 1 = virtio-blk (2).
    let mut stamp = |slot_off: u64, device: u32| {
        let w = usize::try_from(slot_off / 4).unwrap();
        backing[w] = VIRTIO_MMIO_MAGIC;
        backing[w + 1] = 2; // Version (modern).
        backing[w + 2] = device;
        backing[w + 3] = VIRTIO_MMIO_DEFAULT_VENDOR;
    };
    stamp(0, 1);
    stamp(stride, 2);

    let blob = build_virt_dtb_at(&bases, stride);
    let aperture = backing.as_ptr();
    // SAFETY: `backing` outlives the bus and is exclusively owned here; each
    // slot's reader is derived from it, at the slot's offset into it.
    let bus = unsafe {
        crate::virtio_mmio_bus_from_dtb(&blob, |at, _| {
            let offset = usize::try_from(at.checked_sub(base)?).ok()?;
            Some(aperture.wrapping_byte_add(offset))
        })
    }
    .expect("bus constructs");

    let mut out = [BusDevice {
        vendor: 0,
        device: 0,
        class: 0,
        reserved0: 0,
        address: 0,
    }; 8];
    let n = bus.enumerate(&mut out).expect("enumerate ok");
    assert_eq!(n, 2);
    assert_eq!(out[0].device, 1);
    assert_eq!(out[0].address, base);
    assert_eq!(out[1].device, 2);
    assert_eq!(out[1].address, base + stride);
}

#[test]
fn virtio_mmio_bus_from_dtb_reports_not_found_without_slots() {
    let blob = build_virt_dtb(0);
    // SAFETY: no `virtio,mmio` slot exists, so the constructor returns
    // before minting any reader; no memory is dereferenced.
    let err = unsafe { crate::virtio_mmio_bus_from_dtb(&blob, |_, _| None) }
        .err()
        .expect("no slots → error");
    assert_eq!(err, DriverError::NotFound);
}

/// A port that reaches the aperture elsewhere than at its physical address
/// reads it where it says, still naming each slot by its physical base; one
/// that cannot reach it gets no bus.
#[test]
fn virtio_mmio_bus_from_dtb_reads_the_aperture_where_the_map_says() {
    let mut backing = vec![0u32; 0x200];
    backing[0] = VIRTIO_MMIO_MAGIC;
    backing[1] = 2;
    backing[2] = 2;
    backing[3] = VIRTIO_MMIO_DEFAULT_VENDOR;
    let phys = 0x0a00_0000u64;
    let blob = build_virt_dtb_at(&[phys], 0x200);
    let at = backing.as_ptr();
    // SAFETY: `backing` outlives the bus and stands in for the aperture the
    // map names.
    let bus = unsafe {
        crate::virtio_mmio_bus_from_dtb(&blob, |base, len| {
            (base == phys && len == 0x200).then_some(at)
        })
    }
    .expect("bus constructs");
    let mut out = [BusDevice {
        vendor: 0,
        device: 0,
        class: 0,
        reserved0: 0,
        address: 0,
    }; 2];
    assert_eq!(bus.enumerate(&mut out), Ok(1));
    assert_eq!((out[0].device, out[0].address), (2, phys));
    // SAFETY: the map refuses, so no reader is minted.
    let refused = unsafe { crate::virtio_mmio_bus_from_dtb(&blob, |_, _| None) };
    assert_eq!(refused.err(), Some(DriverError::DeviceFault));
}

/// Two populated slots, the second's node disabled.
fn one_slot_disabled() -> Vec<u8> {
    let mut b = tairix_fdt::write::FdtWriter::new();
    b.begin_node("");
    b.prop_u32("#address-cells", 2);
    b.prop_u32("#size-cells", 2);
    for (base, status) in [(0x0A00_0000u64, "okay"), (0x0A00_0200, "disabled")] {
        b.begin_node(&alloc::format!("virtio_mmio@{base:x}"));
        b.prop_str("compatible", "virtio,mmio");
        b.prop_str("status", status);
        let mut reg = Vec::new();
        reg.extend_from_slice(&base.to_be_bytes());
        reg.extend_from_slice(&0x200u64.to_be_bytes());
        b.prop("reg", &reg);
        b.end_node();
    }
    b.end_node();
    b.build()
}

/// A slot whose node is not operational holds no device a consumer may
/// use, whatever answers at its base: it is neither enumerated, sized nor
/// covered.
#[test]
fn a_disabled_slot_is_not_a_slot() {
    let blob = one_slot_disabled();
    let dtb = Fdt::new(&blob).expect("DTB parses");
    let mut regs: Vec<(u64, u32)> = Vec::new();
    regs.extend_from_slice(&slot(0x0A00_0000, 1, 0x554D_4551, 2));
    regs.extend_from_slice(&slot(0x0A00_0200, 2, 0x554D_4551, 2));
    let bus = bus_over(dtb, regs).expect("slots read");
    let mut out = [BusDevice {
        vendor: 0,
        device: 0,
        class: 0,
        reserved0: 0,
        address: 0,
    }; 4];
    let n = (&bus as &dyn Bus).enumerate(&mut out).expect("enum ok");
    assert_eq!(n, 1);
    assert_eq!(out[0].address, 0x0A00_0000);
    assert_eq!(bus.slot_window_len(0x0A00_0200), Err(DriverError::NotFound));
    assert_eq!(aperture(&blob), Some((0x0A00_0000, 0x200)));
}

/// A 64-bit root holding a one-cell `soc` bus that maps its address 0 to the
/// CPU's `0x1000_0000` for 1 MiB, with one slot of `length` at `base` on it.
fn slot_on_a_translating_bus(base: u32, length: u32) -> Vec<u8> {
    let mut b = tairix_fdt::write::FdtWriter::new();
    b.begin_node("");
    b.prop_u32("#address-cells", 2);
    b.prop_u32("#size-cells", 2);
    b.begin_node("soc");
    b.prop_str("compatible", "simple-bus");
    b.prop_u32("#address-cells", 1);
    b.prop_u32("#size-cells", 1);
    b.prop_cells("ranges", &[0, 0, 0x1000_0000, 0x10_0000]);
    b.begin_node(&alloc::format!("virtio_mmio@{base:x}"));
    b.prop_str("compatible", "virtio,mmio");
    b.prop_cells("reg", &[base, length]);
    b.end_node();
    b.end_node();
    b.end_node();
    b.build()
}

fn enumerated(blob: &[u8], regs: Vec<(u64, u32)>) -> Result<Vec<BusDevice>, DriverError> {
    let bus = bus_over(Fdt::new(blob).expect("DTB parses"), regs)?;
    let mut out = [BusDevice {
        vendor: 0,
        device: 0,
        class: 0,
        reserved0: 0,
        address: 0,
    }; 2];
    let n = (&bus as &dyn Bus).enumerate(&mut out)?;
    Ok(out[..n].to_vec())
}

/// A slot's registers are where the CPU reaches them through every bus above
/// it, decoded with that bus's own cell counts.
#[test]
fn a_slot_behind_a_translating_bus_is_where_the_cpu_reaches_it() {
    let blob = slot_on_a_translating_bus(0x2000, 0x200);
    let found = enumerated(&blob, slot(0x1000_2000, 2, 0x554D_4551, 2).to_vec()).expect("enum ok");
    assert_eq!(
        found
            .iter()
            .map(|d| (d.device, d.address))
            .collect::<Vec<_>>(),
        [(2, 0x1000_2000)]
    );
    let bus = bus_over(Fdt::new(&blob).expect("DTB parses"), Vec::new()).expect("slots read");
    assert_eq!(bus.slot_window_len(0x1000_2000), Ok(0x200));
    assert_eq!(bus.slot_window_len(0x2000), Err(DriverError::NotFound));
    assert_eq!(aperture(&blob), Some((0x1000_2000, 0x200)));
}

/// A slot whose window runs past what its bus maps, past the address space,
/// or short of the identifier registers is malformed, and so is the tree:
/// no bus is made over it, so nothing is read, sized or covered.
#[test]
fn a_slot_window_its_buses_cannot_carry_whole_is_malformed() {
    let past_the_bus = slot_on_a_translating_bus(0xF_FF00, 0x200);
    let past_the_address_space = build_virt_dtb_at(&[u64::MAX - 0xFF], 0x200);
    let short = build_virt_dtb_at(&[0x0A00_0000], 0x8);
    for blob in [&past_the_bus, &past_the_address_space, &short] {
        assert_eq!(
            enumerated(blob, Vec::new()).err(),
            Some(DriverError::DeviceFault)
        );
        // SAFETY: the tree is refused before the map is asked, so no reader
        // is minted.
        let refused = unsafe { crate::virtio_mmio_bus_from_dtb(blob, |_, _| None) };
        assert_eq!(refused.err(), Some(DriverError::DeviceFault));
    }
}

/// A slot whose registers another slot names or overlaps describes no one
/// device: it is neither enumerated nor sized, while a slot clear of them is.
#[test]
fn a_slot_whose_registers_another_slot_names_or_overlaps_holds_no_device() {
    let bases = [
        0x0A00_0000,
        0x0A00_0100,
        0x0A00_0400,
        0x0A00_0800,
        0x0A00_0800,
    ];
    let blob = build_virt_dtb_at(&bases, 0x200);
    let regs = bases
        .iter()
        .flat_map(|&base| slot(base, 2, 0x554D_4551, 2))
        .collect();
    let found = enumerated(&blob, regs).expect("enum ok");
    assert_eq!(
        found.iter().map(|d| d.address).collect::<Vec<_>>(),
        [0x0A00_0400]
    );
    let bus = bus_over(Fdt::new(&blob).expect("DTB parses"), Vec::new()).expect("slots read");
    assert_eq!(bus.slot_window_len(0x0A00_0400), Ok(0x200));
    for base in [0x0A00_0000, 0x0A00_0100, 0x0A00_0800] {
        assert_eq!(
            bus.slot_window_len(base),
            Err(DriverError::NotFound),
            "{base:x}"
        );
    }
}
