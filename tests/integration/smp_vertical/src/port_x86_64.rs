//! The QEMU x86_64 machine: its CPUs from the MADT, started by INIT-SIPI-SIPI
//! through the Arch HAL, in x2APIC mode where one lies past what xAPIC names.

use tairix_arch_api::{CpuId, SecondaryBringup, SmpError, BOOT_CPU};
use tairix_arch_x86_64::acpi;
use tairix_arch_x86_64::apic::{self, Lapic, LocalApic};
use tairix_arch_x86_64::bootinfo::BootData;
use tairix_arch_x86_64::kernel_arch::{X86_64Arch, X86_64ArchStorage};
use tairix_arch_x86_64::protection::{self, Protections};
use tairix_arch_x86_64::{percpu, preempt, smp, tlb_shootdown};
use tairix_itest_port_kernel::{fail, fail_with, pass, Boot};
use tairix_log::{Field, FieldValue};
use tairix_sync::once::OnceCell;

use crate::board::{keep, Board, Port, MOST_CPUS};
use crate::tlb::Shootdown;
use crate::{Refusal, Step};

/// The LAPIC spurious-interrupt register's value: the all-ones vector, the
/// APIC software-enabled.
const LAPIC_SWENABLE: u8 = 0xFF;

/// Where a shootdown run's AP is laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ap {
    /// At an id xAPIC names.
    Xapic,
    /// Past the eight bits xAPIC names: the run fails unless it is there.
    PastXapic,
    /// Offering no SMAP beside a boot CPU that holds it: its start must be
    /// refused for that.
    LackingSmap,
}

/// The x86_64 port.
struct X86_64;

impl Port for X86_64 {
    type Arch = X86_64Arch;

    fn current_cpu() -> CpuId {
        preempt::cpu_id_for_lapic(apic::local_apic_id())
    }

    fn set_secondary_entry(entry: extern "C" fn(CpuId) -> !) -> Result<(), Refusal> {
        smp::set_secondary_entry(entry).map_err(|_| Refusal::Entry)
    }

    unsafe fn join(cpu: CpuId) -> Result<(), Refusal> {
        // SAFETY: the caller's contract is the free `join`'s.
        unsafe { join(cpu) }
    }
}

impl Shootdown for X86_64 {}

/// Make the calling AP `cpu` fit to run the kernel: its per-CPU GS block,
/// GDT and IDT, the shootdown handler in that IDT, and its LAPIC
/// software-enabled.
///
/// # Errors
///
/// [`Refusal::Join`] when its tables or the handler cannot be installed, or
/// its GS block names another CPU than the one its APIC id does.
///
/// # Safety
///
/// The first thing `cpu` runs, interrupts masked.
pub unsafe fn join(cpu: CpuId) -> Result<(), Refusal> {
    let index = usize::try_from(cpu).map_err(|_| Refusal::Join)?;
    // SAFETY: the caller runs this first on `cpu` with interrupts masked, and
    // the boot CPU registered the per-CPU storage before starting it.
    unsafe {
        percpu::init(index).map_err(|_| Refusal::Join)?;
        tlb_shootdown::init_local_tlb_shootdown(index).map_err(|_| Refusal::Join)?;
    }
    if percpu::current_cpu() != cpu {
        return Err(Refusal::Join);
    }
    Lapic::new(LocalApic).software_enable(LAPIC_SWENABLE);
    Ok(())
}

/// Every enabled processor the MADT names, by APIC id, and how many.
fn processors(boot: Boot) -> Result<([u32; MOST_CPUS], usize), Refusal> {
    // SAFETY: a `Boot` holds the address the boot trampoline handed
    // `kernel_main`, and nothing writes the blob or the tables it leads to;
    // each is read through the direct map, which refuses a span it lacks.
    let data = unsafe { BootData::load(boot.boot_info()) }.map_err(|_| Refusal::Board)?;
    // SAFETY: as above.
    let rsdp = unsafe { data.validated_rsdp() }.ok_or(Refusal::Board)?;
    // SAFETY: the boot-time ACPI tables are never modified.
    let madt = unsafe { acpi::locate_madt(&rsdp) }.ok_or(Refusal::Board)?;
    let madt = acpi::Madt::parse(madt).map_err(|_| Refusal::Board)?;
    let mut ids = [0; MOST_CPUS];
    let mut count = 0;
    for id in madt.processors() {
        *ids.get_mut(count).ok_or(Refusal::Topology)? = id;
        count += 1;
    }
    Ok((ids, count))
}

/// The machine `boot` describes: the arch handle over every CPU its MADT
/// names, the boot CPU dense 0 with its per-CPU tables and shootdown handler
/// in place, and a CPU spinning masked able to acknowledge a shootdown, as the
/// production boot arranges.
///
/// # Errors
///
/// The step of the bring-up that refused.
pub fn board(boot: Boot) -> Result<Board<X86_64Arch>, Refusal> {
    static PER_CPU: percpu::PerCpuStorage<MOST_CPUS> = percpu::PerCpuStorage::new();
    static STORAGE: X86_64ArchStorage<MOST_CPUS> = X86_64ArchStorage::new();
    static STACKS: smp::ApStackPool<{ MOST_CPUS - 1 }> = smp::ApStackPool::new();
    static ARCH: OnceCell<X86_64Arch> = OnceCell::new();

    PER_CPU.register().map_err(|_| Refusal::Storage)?;
    // SAFETY: the boot CPU, once, interrupts masked, the storage registered.
    unsafe {
        percpu::init(0).map_err(|_| Refusal::Storage)?;
        tlb_shootdown::init_local_tlb_shootdown(0).map_err(|_| Refusal::Join)?;
    }
    tairix_sync::spinwait::install_service(tlb_shootdown::serve_pending);
    let (ids, count) = processors(boot)?;
    let ids = ids.get(..count).ok_or(Refusal::Topology)?;
    // xAPIC's eight bits cannot start a CPU past them: the boot CPU takes
    // x2APIC mode first and each AP follows; one firmware left in it stays.
    if ids.iter().any(|&id| !apic::names_cpu(id, false)) || apic::in_x2apic() {
        if !apic::x2apic_capable() {
            return Err(Refusal::X2apic);
        }
        // SAFETY: ring 0, interrupts masked, before anything reaches the APIC
        // and before any AP starts; the CPU has x2APIC mode.
        unsafe { apic::enter_x2apic() };
    }
    let mut lapic = Lapic::new(LocalApic);
    lapic.software_enable(LAPIC_SWENABLE);
    let bsp = lapic.id();
    if !ids.contains(&bsp) {
        return Err(Refusal::BootCpu);
    }
    let mut map = [None; MOST_CPUS];
    let mut cpus = 0;
    for id in core::iter::once(bsp).chain(ids.iter().copied().filter(|&id| id != bsp)) {
        *map.get_mut(cpus).ok_or(Refusal::Topology)? = Some(id);
        cpus += 1;
    }
    if cpus < 2 {
        return Err(Refusal::Topology);
    }
    let arch = X86_64Arch::new(&STORAGE, BOOT_CPU, bsp, &map).map_err(|_| Refusal::Arch)?;
    STACKS.register().map_err(|_| Refusal::Storage)?;
    Ok(Board {
        arch: keep(&ARCH, arch)?,
        boot: BOOT_CPU,
        cpus: CpuId::try_from(cpus).map_err(|_| Refusal::Topology)?,
    })
}

/// The shootdown vertical on the machine `boot` describes, its AP laid out as
/// `ap` says.
pub fn shootdown(boot: Boot, ap: Ap) -> ! {
    let board = match board(boot) {
        Ok(board) => board,
        Err(refusal) => fail(Step::from(refusal)),
    };
    match ap {
        Ap::LackingSmap => refused(&board),
        Ap::PastXapic
            if board.secondaries().any(|cpu| {
                board
                    .arch
                    .lapic_id_of(cpu)
                    .is_none_or(|id| apic::names_cpu(id, false))
            }) =>
        {
            fail(Step::Layout)
        }
        Ap::Xapic | Ap::PastXapic => crate::tlb::run::<X86_64>(&board),
    }
}

/// An AP offering no SMAP beside a boot CPU holding it is refused for that and
/// dropped from the map, never running the kernel's entry.
fn refused(board: &Board<X86_64Arch>) -> ! {
    if !protection::in_force().contains(Protections::SMAP) {
        fail(Step::BootSmap);
    }
    if let Err(refusal) = X86_64::set_secondary_entry(ran_refused) {
        fail(Step::from(refusal));
    }
    let Some(ap) = board.secondaries().next() else {
        fail(Step::Topology);
    };
    // SAFETY: the entry is installed and `ap` is the parked AP the MADT names.
    let started = unsafe { board.arch.start_secondary(ap) };
    if started == Err(SmpError::LacksProtection) && board.arch.lapic_id_of(ap).is_none() {
        pass("the AP lacking SMAP was refused for it and dropped from the map");
    }
    fail_with(
        Step::NotRefused,
        Field {
            key: "started",
            value: FieldValue::Str(started.map_or_else(SmpError::as_str, |()| "joined")),
        },
    )
}

extern "C" fn ran_refused(_cpu: CpuId) -> ! {
    fail(Step::RefusedRan)
}
