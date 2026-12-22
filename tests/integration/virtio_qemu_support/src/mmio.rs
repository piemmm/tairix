//! The `virt` boards: a `virtio,mmio` slot of the device tree the boot read.

use tairix_arch_api::fdtwalk::FdtPlatform;
use tairix_drv_bus_mmio::virtio_mmio_bus_from_dtb;
use tairix_drv_bus_virtio::MmioTransport;
use tairix_fdt::Fdt;
use tairix_itest_boot_chassis::boot_tree;
use tairix_itest_port_kernel::{note, SERIAL_SINK};
use tairix_kernel::floor_irq::ArmedLine;
use tairix_kernel::iommu_fdt::slot;
use tairix_kernel_irq::Trigger;
use tairix_kernel_mem::{HostPageTable, MmioMap, PhysAddr};
use tairix_kernel_sec::captable::TaskCapabilities;
use tairix_kernel_virtio::{first_virtio_slot, provision_virtio_mmio, KernelMmioMapper};

use crate::board;
use crate::scenario::{Failure, Step};

pub(crate) use crate::board::{frames, registers};

/// The transport a provisioned slot is driven through.
pub(crate) type PortTransport = MmioTransport;

/// Provision the first slot of virtio type `device` through `map`, and bind
/// and arm its line for `caller` on the table the boot published.
pub(crate) fn bring_up(
    device: u32,
    caller: &TaskCapabilities,
    map: &mut MmioMap<'static, HostPageTable>,
) -> Result<(PortTransport, ArmedLine), Failure> {
    let tree = boot_tree().ok_or(Step::Tree)?;
    let fdt = Fdt::new(tree).map_err(|_| Step::TreeParse)?;
    // SAFETY: the boot maps the tree's virtio-MMIO aperture as device memory
    // where the board's register map translates it, for the life of the
    // kernel, and it is reached only by volatile register access.
    let bus = unsafe {
        virtio_mmio_bus_from_dtb(tree, |base, len| {
            registers()
                .translate(PhysAddr::new(base), usize::try_from(len).ok()?)
                .map(|at| at.cast::<u32>().as_ptr().cast_const())
        })
    }
    .map_err(|_| Step::Bus)?;
    let provision = {
        let mapper = KernelMmioMapper::new(map, caller, &SERIAL_SINK);
        let slot = first_virtio_slot(&bus, device).map_err(|_| Step::Slot)?;
        provision_virtio_mmio(&bus, device, slot, &mapper, MmioTransport::new)
            .map_err(|_| Step::MmioProvision)?
    };
    note("virtio-qemu: MMIO transport provisioned");
    let line = slot(&fdt, provision.base, board::Platform::DEFAULT_DMA_COHERENCE)
        .and_then(|slot| board::slot_line(&fdt, &slot.node))
        .ok_or(Step::DeviceLine)?;
    // A virtio-MMIO transport signals by level until its status is acknowledged.
    let armed = board::lines()
        .ok_or(Step::Lines)?
        .bind(
            line,
            Some(Trigger::Level),
            caller.process(),
            alloc::vec::Vec::new(),
        )
        .map_err(|why| Failure::With(Step::LineArm, why))?;
    note("virtio-qemu: device line armed on the published table");
    Ok((provision.transport, armed))
}
