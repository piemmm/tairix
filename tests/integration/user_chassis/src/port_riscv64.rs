//! The riscv64 `virt` board.

use tairix_arch_api::BOOT_CPU;
use tairix_arch_riscv64::fdt::Fdt;
use tairix_arch_riscv64::{trap, RiscvArch, RiscvArchStorage};
use tairix_itest_port_kernel::Boot;
use tairix_kernel::dispatch_core::install_production_callbacks;
pub(crate) use tairix_kernel::riscv64::boot::install_heap_irq_control;
use tairix_kernel::riscv64::boot::{
    enable_paging_and_direct_map, RiscvBinArch, BOOT_HARTS, RISCV_UART_CONSOLES,
};
use tairix_kernel::riscv64::spawn_producer::RISCV_PROCESS_SPAWN;
use tairix_kernel_core::{ArchImageBuilder, ConsoleDevice};

use crate::Step;

/// The production arch handle on this board.
pub type PortArch = RiscvBinArch;
pub(crate) const CONSOLES: &[ConsoleDevice] = &RISCV_UART_CONSOLES;
pub(crate) const PROCESS_SPAWN: &(dyn ArchImageBuilder + 'static) = &RISCV_PROCESS_SPAWN;

/// What the boot trampoline hands the chassis.
pub(crate) type Entry = Boot;

static ARCH_STORAGE: RiscvArchStorage<BOOT_HARTS> = RiscvArchStorage::new();

/// The board from the tree the firmware passed, with paging and the direct
/// map the spawn producer reaches a child's tables through, the trap vector,
/// and the production callbacks, as the arch handle over it and its hart
/// count.
pub(crate) fn bring_up(boot: Entry) -> Result<(PortArch, u32), Step> {
    if boot.hartid != u64::from(BOOT_CPU) {
        return Err(Step::Hart);
    }
    // SAFETY: `a1` addresses the tree the firmware keeps for the guest's life.
    let fdt = unsafe { Fdt::from_ptr(boot.dtb as *const u8) }.map_err(|_| Step::Tree)?;
    if let Some(seed) = fdt.chosen_rng_seed() {
        tairix_kernel_core::random::capture_boot_entropy_seed(seed);
    }
    let timebase_hz = fdt
        .timebase_frequency()
        .filter(|&hz| hz != 0)
        .ok_or(Step::Clock)?;
    // Before the trap vector, so the handler address it names resolves under
    // the regime that will be in force.
    enable_paging_and_direct_map(boot.dtb).map_err(|_| Step::Paging)?;
    // SAFETY: once, on the boot hart, with its stack established.
    unsafe { trap::init_traps() };
    install_production_callbacks().map_err(|_| Step::Callbacks)?;
    let harts = u32::try_from(BOOT_HARTS).map_err(|_| Step::Arch)?;
    Ok((
        RiscvBinArch::new(RiscvArch::new(&ARCH_STORAGE, BOOT_CPU, timebase_hz), None),
        harts,
    ))
}
