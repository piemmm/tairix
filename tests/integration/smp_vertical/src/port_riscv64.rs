//! The riscv64 `virt` board: the harts the kernel runs on from the tree the
//! firmware hands the boot hart, the boot hart dense CPU 0 and the rest in
//! the tree's order, started through SBI HSM.

use tairix_arch_api::wakeup::OneShot;
use tairix_arch_api::{CpuId, BOOT_CPU};
use tairix_arch_riscv64::sbi::HartId;
use tairix_arch_riscv64::timer_hal::TimerHal;
use tairix_arch_riscv64::{paging, preempt, sbi, smp, trap, RiscvArch, RiscvArchStorage};
use tairix_itest_port_kernel::{fail, Boot};
use tairix_sync::once::OnceCell;

use crate::board::{keep, Board, Port, MOST_CPUS};
use crate::interrupts::Ipi;
use crate::tlb::{Shootdown, SHOOTDOWN_VADDR};
use crate::{Refusal, Step};

/// The board's arch handle, kept for the run.
static ARCH: OnceCell<RiscvArch> = OnceCell::new();

/// The riscv64 port.
struct Riscv64;

impl Port for Riscv64 {
    type Arch = RiscvArch;

    fn current_cpu() -> CpuId {
        smp::current_cpu()
    }

    fn set_secondary_entry(entry: extern "C" fn(CpuId) -> !) -> Result<(), Refusal> {
        smp::set_secondary_entry(entry).map_err(|_| Refusal::Entry)
    }

    unsafe fn join(_cpu: CpuId) -> Result<(), Refusal> {
        // SAFETY: the caller runs this first on the hart, on its own stack,
        // before any source is armed; the dispatcher is the port's own.
        unsafe { trap::init_traps() };
        Ok(())
    }
}

impl Ipi for Riscv64 {
    type Timer = TimerHal;

    fn set_ipi_callback(callback: extern "C" fn(CpuId)) {
        preempt::set_ipi_callback(callback);
    }

    unsafe fn enable(cpu: CpuId, interval: u64) -> Result<(), Refusal> {
        // SAFETY: on `cpu`, its trap vector installed and both callbacks in
        // place.
        unsafe {
            preempt::enable_ipi();
            preempt::init_local_preempt(cpu, interval).map_err(|_| Refusal::Storage)?;
        }
        Ok(())
    }
}

impl Shootdown for Riscv64 {
    /// The firmware honours a remote fence rather than no-op an extension it
    /// lacks: its answer for a live hart is success.
    fn boot_holds(secondary: CpuId) -> Result<(), Step> {
        let hart = ARCH
            .get()
            .ok()
            .flatten()
            .and_then(|arch| arch.hart_of(secondary))
            .ok_or(Step::Fence)?;
        let (mask, base) = sbi::hart_mask_for(hart);
        let page = usize::try_from(SHOOTDOWN_VADDR).map_err(|_| Step::Fence)?;
        if sbi::remote_sfence_vma(mask, base, page, paging::PAGE_SIZE).is_success() {
            Ok(())
        } else {
            Err(Step::Fence)
        }
    }
}

/// The board `boot` hands over, and its timebase.
fn board(boot: Boot) -> Result<(Board<RiscvArch>, u64), Refusal> {
    static STORAGE: RiscvArchStorage<MOST_CPUS> = RiscvArchStorage::new();
    static STACKS: [smp::SecondaryStack; MOST_CPUS] =
        [const { smp::SecondaryStack::new() }; MOST_CPUS];

    let fdt = boot.tree().map_err(|_| Refusal::Board)?;
    let timebase = fdt
        .timebase_frequency()
        .filter(|&hz| hz != 0)
        .ok_or(Refusal::Clock)?;
    let boot_hart = boot.hart().ok_or(Refusal::BootCpu)?;
    let mut harts = [boot_hart; MOST_CPUS];
    let (mut count, mut boot_named, mut fits) = (1, false, true);
    tairix_arch_riscv64::fdt::each_hart(&fdt, |hart| {
        if hart.id == boot_hart {
            boot_named = true;
        } else if let Some(slot) = harts.get_mut(count) {
            *slot = hart.id;
            count += 1;
        } else {
            fits = false;
        }
    })
    .map_err(|_| Refusal::Board)?;
    if !boot_named {
        return Err(Refusal::BootCpu);
    }
    let harts: &[HartId] = harts
        .get(..count)
        .filter(|harts| fits && harts.len() >= 2)
        .ok_or(Refusal::Topology)?;
    let arch = STORAGE.arch(timebase, harts).ok_or(Refusal::Arch)?;
    smp::register_secondary_stacks(&STACKS).map_err(|_| Refusal::Storage)?;
    let board = Board {
        cpus: arch.cpu_count(),
        arch: keep(&ARCH, arch)?,
        boot: BOOT_CPU,
    };
    Ok((board, timebase))
}

/// The IPI vertical on the board `boot` hands over.
pub fn ipi(boot: Boot) -> ! {
    static PREEMPT: [OneShot; MOST_CPUS] = [const { OneShot::new() }; MOST_CPUS];

    let brought_up = board(boot).and_then(|ready| {
        preempt::ONE_SHOTS
            .register(&PREEMPT)
            .map_err(|_| Refusal::Storage)?;
        Ok(ready)
    });
    match brought_up {
        Ok((board, timebase)) => crate::interrupts::run::<Riscv64>(&board, timebase),
        Err(refusal) => fail(Step::from(refusal)),
    }
}

/// The shootdown vertical on the board `boot` hands over.
pub fn shootdown(boot: Boot) -> ! {
    match board(boot) {
        Ok((board, _)) => crate::tlb::run::<Riscv64>(&board),
        Err(refusal) => fail(Step::from(refusal)),
    }
}
