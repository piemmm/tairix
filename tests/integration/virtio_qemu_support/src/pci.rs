//! The PC: a virtio-PCI function the boot's probe published.

use tairix_abi::HwMatchKey;
use tairix_drv_bus_virtio::PciTransport;
use tairix_itest_port_kernel::{note, SERIAL_SINK};
use tairix_kernel::floor_irq::{ArmedLine, LineHost};
use tairix_kernel::hwtree_store::HW_TREE_SOURCE;
use tairix_kernel::pci_host::{PciHost, Published, MSIX_ENTRY};
use tairix_kernel::x86_64::arch_wrapper::published_irq_table;
use tairix_kernel::x86_64::msi::published_composite;
use tairix_kernel::x86_64::remapping::route_function;
use tairix_kernel::x86_64::spawn_producer::SPAWN_TABLE_PHYSMAP;
use tairix_kernel_core::iommu::{MasterOwner, MasterTarget, Mastering, KERNEL_OWNER};
use tairix_kernel_core::HwTreeSource;
use tairix_kernel_mem::{HostPageTable, MmioMap, PhysMap};
use tairix_kernel_sec::captable::TaskCapabilities;
use tairix_kernel_virtio::{provision_virtio_pci, KernelMmioMapper};

use crate::scenario::{park, Failure, Step};

/// The transport a provisioned function is driven through.
pub(crate) type PortTransport = PciTransport;

/// The map the kernel reaches device registers through: the direct map.
pub(crate) fn registers() -> &'static dyn PhysMap {
    &SPAWN_TABLE_PHYSMAP
}

/// The map the kernel reaches DMA frames through.
pub(crate) fn frames() -> &'static dyn PhysMap {
    &SPAWN_TABLE_PHYSMAP
}

/// The node the boot's probe published for virtio type `device`, and the
/// function it recorded for it.
fn published_function(pci: &PciHost, device: u32) -> Option<(u32, Published)> {
    let snapshot = HwTreeSource::snapshot(&HW_TREE_SOURCE).ok()?;
    let key = HwMatchKey::virtio(device);
    let node = tairix_abi::hwtree::snapshot_nodes(&snapshot)?
        .find(|node| node.match_keys().contains(&key))?;
    Some((node.id(), pci.published(node.id())?))
}

/// Provision the function of virtio type `device` through `map`, route its
/// message to a vector of its own, bind and arm that vector for `caller`, and
/// hand the function over a bus master through the audited grant.
pub(crate) fn bring_up(
    device: u32,
    caller: &TaskCapabilities,
    map: &mut MmioMap<'static, HostPageTable>,
) -> Result<(PortTransport, ArmedLine), Failure> {
    let pci = tairix_kernel::pci_host::published().ok_or(Step::PciHost)?;
    let (node, function) = published_function(pci, device).ok_or(Step::Function)?;
    let mapper = KernelMmioMapper::new(map, caller, &SERIAL_SINK);
    let transport = pci
        .with(function.segment, |bus| {
            provision_virtio_pci(bus, function.address, &mapper, |windows| {
                PciTransport::new(windows, Some(MSIX_ENTRY))
            })
        })
        .ok_or(Step::Segment)?
        .map_err(|_| Step::PciProvision)?
        .transport;
    let lines = LineHost {
        table: published_irq_table().ok_or(Step::Table)?,
        controller: published_composite().ok_or(Step::Controller)?,
        park,
    };
    let routed = route_function(pci, &function).map_err(|why| Failure::With(Step::Route, why))?;
    // A message has no trigger to configure.
    let armed = match lines.bind(
        routed.vector.line,
        None,
        caller.process(),
        alloc::vec::Vec::new(),
    ) {
        Ok(armed) => armed,
        Err(why) => {
            routed.release();
            return Err(Failure::With(Step::VectorArm, why));
        }
    };
    let port = tairix_kernel::pci_host::bus_mastering().ok_or(Step::Mastering)?;
    let mastering = Mastering::new(port, &SERIAL_SINK);
    let owner = MasterOwner {
        node,
        generation: KERNEL_OWNER,
        epoch: mastering.begin(),
    };
    mastering.set(MasterTarget::Node(node), true, owner);
    note("virtio-qemu: MSI-X routed, transport provisioned, bus master");
    Ok((transport, armed))
}
