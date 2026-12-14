//! The aarch64 `virt` board's half of a slot's bring-up.

use tairix_arch_aarch64::fdt::gic_device_intid;
use tairix_fdt::{Fdt, Node};
use tairix_kernel::aarch64::boot::DeviceWindows;
use tairix_kernel::aarch64::gic_irq::{published_irq_table, COMPOSITE_IRQ_CONTROLLER};
use tairix_kernel::aarch64::spawn_producer::SPAWN_TABLE_PHYSMAP;
use tairix_kernel::floor_irq::LineHost;
use tairix_kernel_mem::PhysMap;

use crate::scenario::park;

/// The board's device-tree platform.
pub(crate) type Platform = tairix_arch_aarch64::platform::Aarch64Fdt;

/// The map the kernel reaches device registers through: the direct map's
/// register gigabytes.
pub(crate) fn registers() -> &'static dyn PhysMap {
    &DeviceWindows
}

/// The map the kernel reaches DMA frames through.
pub(crate) fn frames() -> &'static dyn PhysMap {
    &SPAWN_TABLE_PHYSMAP
}

/// The GIC INTID the first `interrupts` specifier of `slot` names.
pub(crate) fn slot_line(_fdt: &Fdt<'_>, slot: &Node<'_>) -> Option<u32> {
    gic_device_intid(slot)
}

/// Where the boot's devices take their interrupts, once it published its
/// table.
pub(crate) fn lines() -> Option<LineHost> {
    Some(LineHost {
        table: published_irq_table()?,
        controller: &COMPOSITE_IRQ_CONTROLLER,
        park,
    })
}
