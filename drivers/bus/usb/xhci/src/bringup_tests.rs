//! Host tests for the arch-neutral xHCI controller bring-up orchestration
//! ([`super::bring_up_controller`]).
//!
//! QEMU models no Pi USB timing, so these tests prove the composition and its
//! fail-closed paths against in-process mocks (an MMIO mapper backing real
//! heap, a DMA host minting leaked [`DmaSlab`]s). The live
//! controller bring-up — the first 32-bit read off a real BAR returning a
//! plausible `CAPLENGTH` — is the on-metal acceptance item; over the inert
//! zeroed window here [`Xhci::open`](tairix_usb::Xhci::open) fails closed with
//! [`DriverError::DeviceFault`], which is exactly the boundary the "reaches the
//! controller" test asserts.

extern crate alloc;

use alloc::boxed::Box;
use core::cell::Cell;
use core::ptr::NonNull;

use tairix_abi::driver::dma::{DmaHost, DmaSlab, PoolId};
use tairix_abi::hwtree::HwResource;
use tairix_abi::{
    CapabilityId, DriverError, DriverHost, DriverKind, MmioMapError, MmioMapper, RegisterWindow,
};

use super::{
    bring_up_controller, bring_up_controller_diagnostic, derive_controller_resources, BringupPhase,
    ControllerResources,
};
use tairix_usb::XhciOpenStage;

/// The controller's register BAR base/len the HCD maps (a metal BAR0
/// is 4 KiB).
const BAR_BASE: u64 = 0x6000_0000;
const BAR_LEN: usize = 0x1000;
/// Device-visible base the DMA host hands out for an in-aperture carve.
const DMA_PHYS_IN_APERTURE: u64 = 0x1000_0000;
/// Inbound-DMA aperture top comfortably above the in-aperture carve.
const APERTURE_TOP: u64 = 0xC000_0000;

/// Leak a `len`-byte, 4-byte-aligned, zeroed buffer and return a pointer to
/// it.
///
/// The leak is deliberate: a window/slab minted here lives for the whole test
/// process, satisfying the lifetime contracts of
/// [`RegisterWindow::from_mapping`] and [`DmaSlab::from_leaked`] without
/// bookkeeping (the mock-host `'static` storage strategy).
fn leak_aligned(len: usize) -> NonNull<u8> {
    let words = len.div_ceil(4).max(1);
    let buf: Box<[u32]> = alloc::vec![0u32; words].into_boxed_slice();
    NonNull::new(Box::leak(buf).as_mut_ptr().cast::<u8>()).expect("non-null leaked buffer")
}

/// MMIO mapper backing every window with leaked, 4-byte-aligned heap.
struct MockMapper;

impl MmioMapper for MockMapper {
    fn map_window(&self, phys_base: u64, len: usize) -> Result<RegisterWindow, MmioMapError> {
        if len == 0 {
            return Err(MmioMapError::InvalidRegion);
        }
        let base = leak_aligned(len);
        // SAFETY: `base` covers `len` zeroed bytes, is 4-byte aligned, lives
        // for the whole test process (leaked), and no other reference aliases
        // it.
        Ok(unsafe { RegisterWindow::from_mapping(phys_base, base, len) })
    }
}

/// DMA host minting one leaked slab at a fixed device-visible base, and
/// counting the bring-up's quiesce declarations.
struct MockDmaHost {
    phys: u64,
    fail: bool,
    quiesced: Cell<usize>,
}

impl DmaHost for MockDmaHost {
    fn alloc_dma_zeroed(&self, size: usize) -> Result<DmaSlab, DriverError> {
        if self.fail {
            return Err(DriverError::LengthOutOfRange);
        }
        let ptr = leak_aligned(size);
        // SAFETY: `ptr` covers `size` zeroed bytes and lives for the whole test
        // process; `phys` is the test's device-visible base for `ptr[0]`. Drop
        // is a no-op (the `from_leaked` contract).
        Ok(unsafe { DmaSlab::from_leaked(self.phys, ptr, size, PoolId::MOCK, 0) })
    }

    fn device_quiesced(&self) {
        self.quiesced.set(self.quiesced.get() + 1);
    }
}

/// A host granting `MMIO_MAP`, with an optional mapper and DMA host.
struct MockHost {
    mmio_map: bool,
    mapper: Option<MockMapper>,
    dma: Option<MockDmaHost>,
}

impl DriverHost for MockHost {
    fn has_capability(&self, cap: CapabilityId) -> bool {
        match cap {
            CapabilityId::DRV_LOAD => true,
            CapabilityId::MMIO_MAP => self.mmio_map,
            _ => false,
        }
    }

    fn kind(&self) -> DriverKind {
        DriverKind::UserSpace
    }

    fn mmio_mapper(&self) -> Option<&dyn MmioMapper> {
        self.mapper.as_ref().map(|m| m as &dyn MmioMapper)
    }

    fn dma_host(&self) -> Option<&dyn DmaHost> {
        self.dma.as_ref().map(|d| d as &dyn DmaHost)
    }
}

fn host_with(phys: u64, mmio_map: bool, mapper: bool, dma: bool) -> MockHost {
    MockHost {
        mmio_map,
        mapper: mapper.then_some(MockMapper),
        dma: dma.then_some(MockDmaHost {
            phys,
            fail: false,
            quiesced: Cell::new(0),
        }),
    }
}

fn bring_up(
    host: &MockHost,
    dma_aperture_top: u64,
) -> Result<super::ControllerHost<'_>, DriverError> {
    bring_up_controller(host, BAR_BASE, BAR_LEN, Some(dma_aperture_top))
}

#[test]
fn requires_the_mmio_capability() {
    let host = host_with(DMA_PHYS_IN_APERTURE, false, true, true);
    assert_eq!(
        bring_up(&host, APERTURE_TOP).err(),
        Some(DriverError::PermissionDenied)
    );
}

#[test]
fn requires_a_mapper() {
    let host = host_with(DMA_PHYS_IN_APERTURE, true, false, true);
    assert_eq!(
        bring_up(&host, APERTURE_TOP).err(),
        Some(DriverError::Unsupported)
    );
}

#[test]
fn requires_a_dma_host() {
    let host = host_with(DMA_PHYS_IN_APERTURE, true, true, false);
    assert_eq!(
        bring_up(&host, APERTURE_TOP).err(),
        Some(DriverError::Unsupported)
    );
}

// The DMA aperture and allocation-failure refusals live in the bank the
// engine allocates through, not in this orchestration: every chunk — the
// shared structures and each device's region — is aperture-checked and
// exhaustion-checked at allocation time. `tairix_usb`'s `SlabBank` unit
// tests prove those paths; here the composition only wires the bank up
// with the discovered aperture top.

#[test]
fn reaches_the_controller_hand_off() {
    // Everything valid: the carve fits and the BAR maps, so the orchestration
    // hands the (inert, zeroed) window to the engine, which fails closed on the
    // implausible capability block. That fault is the on-metal boundary; the
    // assertion proves the composition reached the controller hand-off.
    let host = host_with(DMA_PHYS_IN_APERTURE, true, true, true);
    assert_eq!(
        bring_up(&host, APERTURE_TOP).err(),
        Some(DriverError::DeviceFault)
    );
}

#[test]
fn diagnostic_localises_the_controller_open_stall() {
    // The diagnostic variant reaches the controller hand-off (carve fits, BAR
    // maps) and the inert zeroed window fails `Xhci::open` at the capability
    // stage. The structured error must name the `ControllerOpen` phase and the
    // `Capability` reset sub-stage, so a metal capture localises the stall
    // rather than seeing a bare `DeviceFault`.
    let host = host_with(DMA_PHYS_IN_APERTURE, true, true, true);
    let err = bring_up_controller_diagnostic(&host, BAR_BASE, BAR_LEN, Some(APERTURE_TOP))
        .err()
        .expect("an inert controller window fails closed");
    assert_eq!(err.phase, BringupPhase::ControllerOpen);
    assert_eq!(err.error, DriverError::DeviceFault);
    assert_eq!(err.open_stage, Some(XhciOpenStage::Capability));
    assert_eq!(
        host.dma.as_ref().map(|dma| dma.quiesced.get()),
        Some(0),
        "a controller that was never reset is never declared quiesced"
    );
    // The plain wrapper drops the breadcrumb and surfaces only the coarse
    // error — the two agree on the error.
    assert_eq!(bring_up(&host, APERTURE_TOP).err(), Some(err.error));
}

#[test]
fn diagnostic_localises_a_setup_stall() {
    // A host with no mapper fails fail-closed before any controller state
    // exists: the structured error names the `Setup` phase and carries no
    // controller snapshot.
    let host = host_with(DMA_PHYS_IN_APERTURE, true, false, true);
    let err = bring_up_controller_diagnostic(&host, BAR_BASE, BAR_LEN, Some(APERTURE_TOP))
        .err()
        .expect("a host with no mapper fails closed");
    assert_eq!(err.phase, BringupPhase::Setup);
    assert_eq!(err.error, DriverError::Unsupported);
    assert_eq!(err.open_stage, None);
    assert_eq!((err.usbcmd, err.usbsts), (None, None));
}

#[test]
fn derives_a_bus_window_bar_and_translated_dma_aperture() {
    // A bridged shape: the BAR is granted as an outbound PCIe-bus window (the
    // HCD names it by its far-side bus address), and the DMA constraint is a
    // translated inbound viewport whose device-visible top is the far-side base
    // plus extent.
    let resources = [
        HwResource::bus_window(0x6_0000_0000, 0x9310, 0xC000_0000),
        HwResource::dma_translated(
            0xC000_0000,
            0x4000_0000,
            0xC000_0000,
            tairix_abi::DmaCoherence::Snooped,
        ),
    ];
    assert_eq!(
        derive_controller_resources(resources.iter()),
        Ok(ControllerResources {
            bar_base: 0xC000_0000,
            bar_len: 0x9310,
            dma_aperture_top: Some(0xC000_0000 + 0x4000_0000),
        })
    );
}

#[test]
fn a_translated_aperture_starting_at_bus_zero_is_still_translated() {
    // CPU 0x1_0000_0000 up, seen by the device from bus 0: the device-visible
    // top is the extent, not the CPU-side ceiling.
    let resources = [
        HwResource::bus_window(0x6_0000_0000, 0x9310, 0xC000_0000),
        HwResource::dma_translated(
            0x1_4000_0000,
            0x4000_0000,
            0,
            tairix_abi::DmaCoherence::Snooped,
        ),
    ];
    assert_eq!(
        derive_controller_resources(resources.iter()).map(|r| r.dma_aperture_top),
        Ok(Some(0x4000_0000))
    );
}

#[test]
fn derives_an_mmio_bar_and_untranslated_dma_aperture() {
    // The `virt` shape: a plain identity-space register window and an
    // untranslated DMA constraint whose `addr_limit` is the device-visible
    // aperture top directly.
    let resources = [
        HwResource::mmio(0xA00_0000, 0x1000),
        HwResource::dma(0x4000_0000, 0x10_0000, tairix_abi::DmaCoherence::Snooped),
    ];
    assert_eq!(
        derive_controller_resources(resources.iter()),
        Ok(ControllerResources {
            bar_base: 0xA00_0000,
            bar_len: 0x1000,
            dma_aperture_top: Some(0x4000_0000),
        })
    );
}

#[test]
fn a_dma_grant_declaring_no_constraint_bounds_nothing() {
    // A PCI function the kernel discovers on a `virt`-class host reaches all
    // memory: `dma(0, 0, ..)` is no constraint, not an aperture ending at 0.
    let resources = [
        HwResource::mmio(0x1000_0000, 0x4000),
        HwResource::dma(0, 0, tairix_abi::DmaCoherence::Snooped),
    ];
    assert_eq!(
        derive_controller_resources(resources.iter()).map(|r| r.dma_aperture_top),
        Ok(None)
    );
}

#[test]
fn ignores_an_irq_grant_when_deriving() {
    // An IRQ line the matched node also requested is not part of this derive
    // and must not disturb it.
    let resources = [
        HwResource::mmio(0xA00_0000, 0x1000),
        HwResource::irq(33, 1),
        HwResource::dma(0x4000_0000, 0x10_0000, tairix_abi::DmaCoherence::Snooped),
    ];
    assert_eq!(
        derive_controller_resources(resources.iter()).map(|r| r.bar_len),
        Ok(0x1000)
    );
}

#[test]
fn rejects_a_missing_register_window() {
    let resources = [HwResource::dma(
        0x4000_0000,
        0x10_0000,
        tairix_abi::DmaCoherence::Snooped,
    )];
    assert_eq!(
        derive_controller_resources(resources.iter()).err(),
        Some(DriverError::NotFound)
    );
}

#[test]
fn rejects_a_missing_dma_constraint() {
    let resources = [HwResource::mmio(0xA00_0000, 0x1000)];
    assert_eq!(
        derive_controller_resources(resources.iter()).err(),
        Some(DriverError::NotFound)
    );
}

#[test]
fn rejects_an_ambiguous_double_register_window() {
    let resources = [
        HwResource::mmio(0xA00_0000, 0x1000),
        HwResource::mmio(0xB00_0000, 0x1000),
        HwResource::dma(0x4000_0000, 0x10_0000, tairix_abi::DmaCoherence::Snooped),
    ];
    assert_eq!(
        derive_controller_resources(resources.iter()).err(),
        Some(DriverError::Unsupported)
    );
}

/// A node reaching memory through several windows bounds the controller by
/// the one its buffers are carved under, never refusing the node.
#[test]
fn the_aperture_is_the_window_its_buffers_are_carved_under() {
    let snooped = tairix_abi::DmaCoherence::Snooped;
    let peripherals = HwResource::dma_translated(0xFF80_0000, 0x0380_0000, 0x7C00_0000, snooped);
    let aperture = |dma: &[HwResource]| {
        let resources: alloc::vec::Vec<_> = core::iter::once(HwResource::mmio(0xA00_0000, 0x1000))
            .chain(dma.iter().copied())
            .collect();
        derive_controller_resources(resources.iter()).map(|r| r.dma_aperture_top)
    };
    assert_eq!(
        aperture(&[
            peripherals,
            HwResource::dma(0x4000_0000, 0x4000_0000, snooped)
        ]),
        Ok(Some(0x4000_0000)),
        "the window from the bottom of memory"
    );
    assert_eq!(
        aperture(&[
            peripherals,
            HwResource::dma_translated(0x2_4000_0000, 0x4000_0000, 0, snooped)
        ]),
        Ok(Some(0x7C00_0000 + 0x0380_0000)),
        "else the first"
    );
}

#[test]
fn rejects_a_zero_length_register_window() {
    let resources = [
        HwResource::mmio(0xA00_0000, 0),
        HwResource::dma(0x4000_0000, 0x10_0000, tairix_abi::DmaCoherence::Snooped),
    ];
    assert_eq!(
        derive_controller_resources(resources.iter()).err(),
        Some(DriverError::OutOfRange)
    );
}
