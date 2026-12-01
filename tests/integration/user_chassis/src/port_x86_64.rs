//! The x86_64 PC.

use tairix_arch_api::BOOT_CPU;
use tairix_arch_x86_64::kernel_arch::{X86_64Arch, X86_64ArchStorage};
use tairix_itest_port_kernel::{Boot, SERIAL_SINK};
use tairix_kernel::x86_64::arch_wrapper::BinArch;
pub(crate) use tairix_kernel::x86_64::boot::install_heap_irq_control;
use tairix_kernel::x86_64::boot::{bring_up_bsp, BOOT_CPUS};
use tairix_kernel::x86_64::serial_sink::COM1_CONSOLES;
use tairix_kernel::x86_64::spawn_producer::X86_64_PROCESS_SPAWN;
use tairix_kernel_core::{ArchImageBuilder, ConsoleDevice};

use crate::{Board, Step};

/// The production arch handle on this board.
pub type PortArch = BinArch;
pub(crate) const CONSOLES: &[ConsoleDevice] = &COM1_CONSOLES;
pub(crate) const PROCESS_SPAWN: &(dyn ArchImageBuilder + 'static) = &X86_64_PROCESS_SPAWN;

/// What the boot trampoline hands the chassis.
pub(crate) type Entry = Boot;

static ARCH_STORAGE: X86_64ArchStorage<BOOT_CPUS> = X86_64ArchStorage::new();

/// The production bring-up, which installs the production callbacks itself,
/// as the board it found. The rest of its report is dropped at once, off the
/// boot stack.
pub(crate) fn bring_up(boot: Entry) -> Result<Board, Step> {
    // SAFETY: a `Boot` holds the address the trampoline received, which nothing
    // writes, and the chassis brings the board up once, first, on the BSP
    // before anything enables interrupts.
    let board = unsafe { bring_up_bsp(boot.boot_info(), &SERIAL_SINK) }.map_err(|_| Step::Board)?;
    let arch = X86_64Arch::new(
        &ARCH_STORAGE,
        BOOT_CPU,
        board.bsp_lapic_id,
        &board.cpu_to_lapic,
    )
    .map_err(|_| Step::Arch)?;
    let cpus = u32::try_from(BOOT_CPUS).map_err(|_| Step::Arch)?;
    Ok(Board {
        arch: BinArch::new(arch, board.calibration, board.irq_routing),
        cpus,
        memory: board.system_memory,
    })
}
