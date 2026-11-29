//! The two `edu` functions on the board's generic PCI host.

use alloc::vec;

use tairix_abi::driver::msix::MsiMessage;
use tairix_abi::driver::pci::{function_address, requester_id, PciBus};
use tairix_abi::{MmioMapError, MmioMapper, RegisterWindow};
use tairix_fdt::pci::{each_pci_host, PciHost, PciSpace};
use tairix_fdt::Fdt;
use tairix_itest_witness::MESSAGE_SOURCE_SLOT;
use tairix_pci::{Aperture, Apertures, EcamRegion, PciResources, Windows};

use crate::Step;

/// QEMU's `edu` function: device `0x11E8` of vendor `0x1234`.
const EDU_ID: u32 = 0x11E8_1234;

/// The register a write to raises the function's interrupt.
const EDU_RAISE: usize = 0x60;

/// A message source the runner plants.
#[derive(Clone, Copy, Debug)]
pub enum Source {
    /// The function in the runner's first message-source slot.
    A,
    /// The function in the slot after it.
    B,
}

impl Source {
    fn address(self) -> Option<u64> {
        let slot = match self {
            Self::A => MESSAGE_SOURCE_SLOT,
            Self::B => MESSAGE_SOURCE_SLOT + 1,
        };
        function_address(0, slot, 0)
    }

    /// Its requester id, which the host's `msi-map` and `iommu-map` key on.
    #[must_use]
    pub fn requester(self) -> Option<u32> {
        self.address().map(|bdf| u32::from(requester_id(bdf)))
    }
}

/// The board's first generic PCI host.
///
/// # Errors
///
/// [`Step::Discovery`] when the tree names none.
pub fn host<'a>(fdt: &Fdt<'a>) -> Result<PciHost<'a>, Step> {
    let mut host = None;
    each_pci_host(fdt, |found| host = host.or(Some(found)));
    host.ok_or(Step::Discovery)
}

/// Both functions' registers, each decoding and mastering, over a host whose
/// resources are set out.
pub struct Sources<P> {
    bus: P,
    a: (u64, RegisterWindow),
    b: (u64, RegisterWindow),
}

/// Set out every resource below `host`, reaching its configuration space
/// and the functions' registers through `mapper`, and find both sources.
///
/// # Errors
///
/// [`Step::Discovery`] when the host's configuration space cannot be mapped
/// or it has no 32-bit memory window, and [`Step::Source`] when the
/// resources cannot be set out or a source is missing.
pub fn sources(host: &PciHost<'_>, mapper: &dyn MmioMapper) -> Result<Sources<impl PciBus>, Step> {
    let ecam = usize::try_from(host.ecam.1)
        .map_err(|_| MmioMapError::InvalidRegion)
        .and_then(|len| mapper.map_window(host.ecam.0, len))
        .map_err(|_| Step::Discovery)?;
    let window = host
        .windows()
        .find(|window| window.space == PciSpace::Memory32)
        .ok_or(Step::Discovery)?;
    let span = window.pci..window.pci + window.size;
    let bus = tairix_pci::mechanism_ecam(
        vec![EcamRegion::new(ecam, host.buses.0..=host.buses.1)],
        Apertures::new(
            vec![Aperture {
                pci: span.clone(),
                cpu: window.cpu,
            }],
            vec![],
        ),
    );
    let windows = Windows {
        memory: Some(span),
        ..Windows::default()
    };
    bus.assign(host.buses.0..=host.buses.1, &windows)
        .map_err(|_| Step::Source)?;
    let source = |source: Source| {
        let bdf = source.address()?;
        (bus.read_config(bdf, 0).ok()? == EDU_ID).then_some(())?;
        bus.enable_memory_space(bdf).ok()?;
        bus.set_bus_master(bdf, true).ok()?;
        Some((bdf, bus.map_bar_window(bdf, 0, mapper).ok()?))
    };
    let (Some(a), Some(b)) = (source(Source::A), source(Source::B)) else {
        return Err(Step::Source);
    };
    Ok(Sources { bus, a, b })
}

impl<P: PciBus> Sources<P> {
    /// Route `message` to `source`'s MSI capability and have it raise it.
    ///
    /// # Errors
    ///
    /// [`Step::Source`] when the message cannot be routed or raised.
    pub fn raise(&self, source: Source, message: MsiMessage) -> Result<(), Step> {
        let (bdf, registers) = match source {
            Source::A => &self.a,
            Source::B => &self.b,
        };
        self.bus
            .route_msi(*bdf, message)
            .map_err(|_| Step::Source)?;
        registers.write_u32(EDU_RAISE, 1).map_err(|_| Step::Source)
    }
}
