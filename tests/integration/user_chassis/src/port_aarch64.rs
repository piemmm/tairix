//! The aarch64 `virt` board.

use alloc::vec::Vec;

use tairix_arch_aarch64::fdt::psci_method;
use tairix_arch_aarch64::kernel_arch::{timer_frequency_hz, SecondaryStart};
use tairix_arch_aarch64::{gic, smp};
use tairix_arch_api::BOOT_CPU;
use tairix_fdt::Fdt;
use tairix_kernel::aarch64::arch_wrapper::{Aarch64BinArch, UART_ONLY_CONSOLES};
use tairix_kernel::aarch64::boot::arch_handle;
pub(crate) use tairix_kernel::aarch64::boot::install_heap_irq_control;
use tairix_kernel::aarch64::spawn_producer::AARCH64_PROCESS_SPAWN;
use tairix_kernel::cpu_topology::order_cpus;
use tairix_kernel::dispatch_core::install_production_callbacks;
use tairix_kernel::fdt_system_memory;
use tairix_kernel_core::{ArchImageBuilder, ConsoleDevice};

use crate::{Board, Step};

/// The production arch handle on this board.
pub type PortArch = Aarch64BinArch;
pub(crate) const CONSOLES: &[ConsoleDevice] = &UART_ONLY_CONSOLES;
pub(crate) const PROCESS_SPAWN: &(dyn ArchImageBuilder + 'static) = &AARCH64_PROCESS_SPAWN;

/// What the chassis brings the board up from: the tree the build embedded.
pub(crate) type Entry = &'static [u8];

/// The board from its embedded `tree`, with the production callbacks
/// installed, as the arch handle over the CPUs the tree declares. The GIC
/// itself comes up with the interrupt dispatch.
pub(crate) fn bring_up(tree: Entry) -> Result<Board, Step> {
    let fdt = Fdt::new(tree).map_err(|_| Step::Tree)?;
    if let Some(seed) = fdt.chosen_rng_seed() {
        tairix_kernel_core::random::capture_boot_entropy_seed(seed);
    }
    let counter_hz = timer_frequency_hz(&fdt);
    if counter_hz == 0 {
        return Err(Step::Clock);
    }
    gic::configure_from_fdt(&fdt).ok_or(Step::Interrupts)?;

    let mut declared = Vec::new();
    fdt.each_cpu(|cpu| declared.push(cpu.reg & smp::MPIDR_AFFINITY_MASK))
        .map_err(|_| Step::Tree)?;
    let cpus = order_cpus(&declared, smp::current_affinity()).map_err(|_| Step::Arch)?;
    smp::install_current_cpu_index(BOOT_CPU);
    let mut arch = arch_handle(&cpus, counter_hz).map_err(|_| Step::Arch)?;
    arch.classify_from_fdt(&fdt);
    if let Some(method) = psci_method(&fdt) {
        arch = arch.with_secondary_start(SecondaryStart::Psci(method));
    }
    let count = arch.cpu_count();

    install_production_callbacks().map_err(|_| Step::Callbacks)?;
    Ok(Board {
        arch: Aarch64BinArch::new(arch),
        cpus: count,
        memory: fdt_system_memory(&fdt, Vec::new()),
    })
}

/// `-kernel` hands an ELF no tree, so the board's is the one the vertical's
/// build embedded.
#[doc(hidden)]
#[macro_export]
macro_rules! __registry_kernel {
    ($vertical:ty) => {
        include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));

        $crate::__port_kernel::entry!(chassis_main);

        fn chassis_main(_boot: $crate::__port_kernel::Boot) -> ! {
            $crate::__run::<$vertical>(DTB_BLOB)
        }
    };
}
