//! The aarch64 `virt` board: its cores from the tree, started over the PSCI
//! conduit the tree declares.

use tairix_arch_aarch64::fdt::{psci_method, PsciMethod};
use tairix_arch_aarch64::gic::{self, GicCpu};
use tairix_arch_aarch64::kernel_arch::SecondaryStart;
use tairix_arch_aarch64::timer_hal::TimerHal;
use tairix_arch_aarch64::{
    exceptions, paging, preempt, protection, smp, Aarch64Arch, Aarch64ArchStorage,
};
use tairix_arch_api::wakeup::OneShot;
use tairix_arch_api::CpuId;
use tairix_fdt::Fdt;
use tairix_itest_port_kernel::fail;
use tairix_sync::once::OnceCell;

use crate::board::{keep, Board, Port, MOST_CPUS};
use crate::interrupts::Ipi;
use crate::tlb::Shootdown;
use crate::{Refusal, Step};

/// The conduit `virt`, which has no EL3, declares: discovery must find it.
const VIRT_PSCI_METHOD: PsciMethod = PsciMethod::Hvc;

/// The aarch64 port.
struct Aarch64;

impl Port for Aarch64 {
    type Arch = Aarch64Arch;

    fn current_cpu() -> CpuId {
        smp::current_cpu_index()
    }

    fn set_secondary_entry(entry: extern "C" fn(CpuId) -> !) -> Result<(), Refusal> {
        smp::set_secondary_entry(entry).map_err(|_| Refusal::Entry)
    }

    unsafe fn join(_cpu: CpuId) -> Result<(), Refusal> {
        // SAFETY: the caller runs this first on the core, on its own stack,
        // before any source is armed.
        unsafe { exceptions::init_vectors() };
        Ok(())
    }
}

impl Ipi for Aarch64 {
    type Timer = TimerHal;

    fn set_ipi_callback(callback: extern "C" fn(CpuId)) {
        preempt::set_ipi_callback(callback);
    }

    unsafe fn enable(cpu: CpuId, interval: u64) -> Result<(), Refusal> {
        // SAFETY: on `cpu`, its vectors installed, the distributor brought up
        // for every core before it started, and both callbacks installed.
        unsafe {
            gic::init_secondary().map_err(|_| Refusal::Interrupts)?;
            preempt::enable_ipi();
            preempt::init_local_preempt(cpu, interval).map_err(|_| Refusal::Storage)?;
        }
        Ok(())
    }
}

impl Shootdown for Aarch64 {
    fn secondary_holds() -> Result<(), Step> {
        if protection::held_here() {
            Ok(())
        } else {
            Err(Step::Pan)
        }
    }

    /// Translation stays off, where no page is EL0's, so the watchdog's
    /// stack-link probe must still let EL1 read its own stack.
    fn boot_holds(_secondary: CpuId) -> Result<(), Step> {
        let on_stack = 0u64;
        if !protection::held_here() {
            Err(Step::Pan)
        } else if !paging::el1_may_read(core::ptr::addr_of!(on_stack) as u64) {
            Err(Step::StackProbe)
        } else {
            Ok(())
        }
    }
}

impl From<tairix_itest_gic::Refusal> for Refusal {
    fn from(refusal: tairix_itest_gic::Refusal) -> Self {
        match refusal {
            tairix_itest_gic::Refusal::Tree => Self::Board,
            tairix_itest_gic::Refusal::Clock => Self::Clock,
            tairix_itest_gic::Refusal::Gic => Self::Interrupts,
        }
    }
}

/// The board `tree` describes, the tree, and its counter frequency.
fn board(tree: &'static [u8]) -> Result<(Board<Aarch64Arch>, Fdt<'static>, u64), Refusal> {
    static STORAGE: Aarch64ArchStorage<MOST_CPUS> = Aarch64ArchStorage::new();
    static STACKS: smp::SecondaryStackPool<MOST_CPUS> = smp::SecondaryStackPool::new();
    static ARCH: OnceCell<Aarch64Arch> = OnceCell::new();

    let (fdt, counter_hz) = tairix_itest_gic::board(tree)?;
    let method = psci_method(&fdt)
        .filter(|&method| method == VIRT_PSCI_METHOD)
        .ok_or(Refusal::Conduit)?;
    let mut affinities = [0; MOST_CPUS];
    let mut declared = 0;
    let mut overflowed = false;
    fdt.each_cpu(|cpu| match affinities.get_mut(declared) {
        Some(slot) => {
            *slot = cpu.reg & smp::MPIDR_AFFINITY_MASK;
            declared += 1;
        }
        None => overflowed = true,
    })
    .map_err(|_| Refusal::Board)?;
    let affinities = affinities
        .get(..declared)
        .filter(|cores| !overflowed && cores.len() >= 2)
        .ok_or(Refusal::Topology)?;
    let here = smp::current_affinity();
    let boot = affinities
        .iter()
        .position(|&affinity| affinity == here)
        .and_then(|core| CpuId::try_from(core).ok())
        .ok_or(Refusal::BootCpu)?;
    smp::install_current_cpu_index(boot);
    if smp::current_cpu_index() != boot {
        return Err(Refusal::BootCpu);
    }
    let arch = Aarch64Arch::with_cpus(&STORAGE, boot, counter_hz, affinities)
        .with_secondary_start(SecondaryStart::Psci(method));
    STACKS.register().map_err(|_| Refusal::Storage)?;
    let cpus = CpuId::try_from(affinities.len()).map_err(|_| Refusal::Topology)?;
    let board = Board {
        arch: keep(&ARCH, arch)?,
        boot,
        cpus,
    };
    Ok((board, fdt, counter_hz))
}

/// The IPI vertical on the board `tree` describes, through the GIC it names.
pub fn ipi(tree: &'static [u8]) -> ! {
    static GIC_CPUS: [GicCpu; MOST_CPUS] = [const { GicCpu::new() }; MOST_CPUS];
    static PREEMPT: [OneShot; MOST_CPUS] = [const { OneShot::new() }; MOST_CPUS];

    let brought_up = board(tree).and_then(|(board, fdt, counter_hz)| {
        let cpus = usize::try_from(board.cpus)
            .ok()
            .and_then(|cpus| GIC_CPUS.get(..cpus))
            .ok_or(Refusal::Topology)?;
        // SAFETY: once, on the boot core, before any interrupt source is armed.
        unsafe { tairix_itest_gic::bring_up(&fdt, cpus) }?;
        preempt::ONE_SHOTS
            .register(&PREEMPT)
            .map_err(|_| Refusal::Storage)?;
        Ok((board, counter_hz))
    });
    match brought_up {
        Ok((board, counter_hz)) => crate::interrupts::run::<Aarch64>(&board, counter_hz),
        Err(refusal) => fail(Step::from(refusal)),
    }
}

/// The shootdown vertical on the board `tree` describes.
pub fn shootdown(tree: &'static [u8]) -> ! {
    match board(tree) {
        Ok((board, _, _)) => crate::tlb::run::<Aarch64>(&board),
        Err(refusal) => fail(Step::from(refusal)),
    }
}
