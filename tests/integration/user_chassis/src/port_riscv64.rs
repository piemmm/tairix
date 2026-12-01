//! The riscv64 `virt` board.

use alloc::vec::Vec;

use tairix_arch_riscv64::trap;
use tairix_itest_port_kernel::Boot;
use tairix_kernel::dispatch_core::install_production_callbacks;
use tairix_kernel::fdt_system_memory;
pub(crate) use tairix_kernel::riscv64::boot::install_heap_irq_control;
use tairix_kernel::riscv64::boot::{
    enable_paging_and_direct_map, BootHarts, RiscvBinArch, RISCV_UART_CONSOLES,
};
use tairix_kernel::riscv64::spawn_producer::RISCV_PROCESS_SPAWN;
use tairix_kernel_core::{ArchImageBuilder, ConsoleDevice};

use crate::{Board, Step};

/// The production arch handle on this board.
pub type PortArch = RiscvBinArch;
pub(crate) const CONSOLES: &[ConsoleDevice] = &RISCV_UART_CONSOLES;
pub(crate) const PROCESS_SPAWN: &(dyn ArchImageBuilder + 'static) = &RISCV_PROCESS_SPAWN;

/// What the boot trampoline hands the chassis.
pub(crate) type Entry = Boot;

/// The board from the tree the firmware passed, with paging and the direct
/// map the spawn producer reaches a child's tables through, the trap vector,
/// and the production callbacks, as the board it found.
pub(crate) fn bring_up(boot: Entry) -> Result<Board, Step> {
    let hart = boot.hart().ok_or(Step::Hart)?;
    let fdt = boot.tree().map_err(|_| Step::Tree)?;
    if let Some(seed) = fdt.chosen_rng_seed() {
        tairix_kernel_core::random::capture_boot_entropy_seed(seed);
    }
    let timebase_hz = fdt
        .timebase_frequency()
        .filter(|&hz| hz != 0)
        .ok_or(Step::Clock)?;
    // Before the trap vector, so the handler address it names resolves under
    // the regime that will be in force.
    enable_paging_and_direct_map(&fdt).map_err(|_| Step::Paging)?;
    // SAFETY: once, on the boot hart, with its stack established.
    unsafe { trap::init_traps() };
    install_production_callbacks().map_err(|_| Step::Callbacks)?;
    let harts = BootHarts::discover(&fdt, hart).map_err(|_| Step::Arch)?;
    let arch = harts.arch(timebase_hz).map_err(|_| Step::Arch)?;
    let count = arch.cpu_count();
    let features = harts.features().map_err(|_| Step::Arch)?;
    Ok(Board {
        arch: RiscvBinArch::new(arch, features, None),
        cpus: count,
        memory: fdt_system_memory(&fdt, Vec::new()),
    })
}
