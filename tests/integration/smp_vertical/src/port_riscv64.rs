//! The riscv64 `virt` board: its harts from the tree the firmware hands the
//! boot hart, numbered from zero so a hart's id is its dense id, and started
//! through SBI HSM.

use tairix_arch_api::CpuId;
use tairix_arch_riscv64::fdt::Fdt;
use tairix_arch_riscv64::timer_hal::TimerHal;
use tairix_arch_riscv64::{paging, preempt, sbi, smp, trap, RiscvArch, RiscvArchStorage};
use tairix_itest_port_kernel::{fail, Boot};
use tairix_sync::once::OnceCell;

use crate::board::{keep, Board, Port, MOST_CPUS};
use crate::interrupts::Ipi;
use crate::tlb::{Shootdown, SHOOTDOWN_VADDR};
use crate::{Refusal, Step};

/// The riscv64 port.
struct Riscv64;

impl Port for Riscv64 {
    type Arch = RiscvArch;

    fn current_cpu() -> CpuId {
        smp::current_hartid()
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
            preempt::init_local_preempt(cpu, interval);
        }
        Ok(())
    }
}

impl Shootdown for Riscv64 {
    /// The firmware honours a remote fence rather than no-op an extension it
    /// lacks: its answer for a live hart is success.
    fn boot_holds(secondary: CpuId) -> Result<(), Step> {
        let (mask, base) = sbi::hart_mask_for(secondary);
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
    static STACKS: smp::SecondaryStackPool<MOST_CPUS> = smp::SecondaryStackPool::new();
    static ARCH: OnceCell<RiscvArch> = OnceCell::new();

    // SAFETY: `a1` addresses the tree the firmware keeps for the guest's life.
    let fdt = unsafe { Fdt::from_ptr(boot.dtb as *const u8) }.map_err(|_| Refusal::Board)?;
    let timebase = fdt
        .timebase_frequency()
        .filter(|&hz| hz != 0)
        .ok_or(Refusal::Clock)?;
    let mut harts: [CpuId; MOST_CPUS] = [0; MOST_CPUS];
    let mut declared = 0;
    let mut numbered = true;
    fdt.each_cpu(|cpu| {
        let hart = CpuId::try_from(cpu.reg)
            .ok()
            .filter(|&hart| usize::try_from(hart) == Ok(declared));
        match (harts.get_mut(declared), hart) {
            (Some(slot), Some(hart)) => {
                *slot = hart;
                declared += 1;
            }
            _ => numbered = false,
        }
    })
    .map_err(|_| Refusal::Board)?;
    let harts = harts
        .get(..declared)
        .filter(|harts| numbered && harts.len() >= 2)
        .ok_or(Refusal::Topology)?;
    let boot_hart = CpuId::try_from(boot.hartid)
        .ok()
        .filter(|&hart| usize::try_from(hart).is_ok_and(|hart| hart < harts.len()))
        .ok_or(Refusal::BootCpu)?;
    let arch = RiscvArch::with_harts(&STORAGE, boot_hart, timebase, harts);
    STACKS.register().map_err(|_| Refusal::Storage)?;
    let cpus = CpuId::try_from(harts.len()).map_err(|_| Refusal::Topology)?;
    let board = Board {
        arch: keep(&ARCH, arch)?,
        boot: boot_hart,
        cpus,
    };
    Ok((board, timebase))
}

/// The IPI vertical on the board `boot` hands over.
pub fn ipi(boot: Boot) -> ! {
    static PREEMPT: preempt::PreemptStorage<MOST_CPUS> = preempt::PreemptStorage::new();

    let brought_up = board(boot).and_then(|ready| {
        PREEMPT.register().map_err(|_| Refusal::Storage)?;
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
