//! The riscv64 `virt` board's half of a slot's bring-up.

use tairix_arch_api::fdtwalk::FdtPlatform;
use tairix_arch_riscv64::platform::Riscv64Fdt;
use tairix_fdt::{Fdt, Node};
use tairix_kernel::floor_irq::LineHost;
use tairix_kernel::riscv64::irq::{controller, published_irq_table};
use tairix_kernel::riscv64::spawn_producer::SPAWN_TABLE_PHYSMAP;
use tairix_kernel_mem::PhysMap;

use crate::scenario::park;

/// The board's device-tree platform.
pub(crate) type Platform = Riscv64Fdt;

/// The map the kernel reaches device registers through: the direct map,
/// which reaches the board's devices below its RAM.
pub(crate) fn registers() -> &'static dyn PhysMap {
    &SPAWN_TABLE_PHYSMAP
}

/// The map the kernel reaches DMA frames through.
pub(crate) fn frames() -> &'static dyn PhysMap {
    &SPAWN_TABLE_PHYSMAP
}

/// The line the first `interrupts` specifier of `slot` names on the tree's
/// controller.
pub(crate) fn slot_line(fdt: &Fdt<'_>, slot: &Node<'_>) -> Option<u32> {
    Riscv64Fdt::from_tree(fdt)
        .node_line(slot)
        .map(|line| line.line)
}

/// Where the boot's devices take their interrupts, once it published its
/// table.
pub(crate) fn lines() -> Option<LineHost> {
    Some(LineHost {
        table: published_irq_table()?,
        controller: controller()?,
        park,
    })
}
