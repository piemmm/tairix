//! Bare-metal boot pipeline for the riscv64
//! `tairix-kernel` binary — `plans/PI.md` RV-P1 / RV-P2.
//!
//! [`boot`] is the single entry point. The binary's
//! `unsafe extern "C" fn kernel_main(hartid, dtb)` (called from the arch
//! port's [`tairix_arch_riscv64::entry`] trampoline, `boot.s` →
//! `entry.rs`) forwards to it after `boot.s` has established the boot
//! stack and zeroed `.bss` on the boot hart. It performs the BSP
//! bring-up the paged boot slice needs and hands a validated
//! [`tairix_kernel_core::BootInfo`] to
//! [`tairix_kernel_core::kernel_main`]:
//!
//! 1. Enable the Sv39 identity MMU and install the S-mode trap vector
//!    (`enable_mmu_and_vectors`) so the `kernel_core` allocator /
//!    scheduler atomics run on Normal cacheable memory and a fault
//!    during bring-up is taken to a handler — the riscv64 analogue of
//!    the aarch64 P6c-2 step. Install the production callbacks
//!    ([`crate::dispatch_core::install_production_callbacks`]) before any
//!    user thread can run.
//! 2. Parse the flattened device tree (`a1`) for the first `/memory`
//!    node and the `/cpus` `timebase-frequency`.
//! 3. Build a [`tairix_kernel_mem::BootMemoryMap`] that reserves the
//!    firmware + kernel-image + boot-heap span `[ram_base,
//!    __kernel_end)` and marks `[__kernel_end, ram_end)` usable
//!    (`memory_map_from_fdt`).
//! 4. Install the direct physical map over that RAM
//!    ([`tairix_arch_riscv64::paging::install_boot_physmap`]), before
//!    anything reaches a frame by pointer, and refuse a board whose
//!    kernel image ends above the process-root identity window.
//! 5. Construct the [`RiscvBinArch`] handle (boot hart + timebase) and
//!    assemble the `BootInfo`.
//!
//! RV-P2 runs the production path **paged**: the boot identity-maps
//! Sv39's whole canonical lower half with 1 GiB leaves, so every physical
//! address the board uses (the kernel image, the firmware DTB, the PLIC,
//! the `virt` MMIO window, and the carved DMA regions the
//! device-bring-up verticals read) keeps its address under translation,
//! and RAM is additionally reached above the user region through the
//! direct physical map (step 4). Enabling
//! asynchronous interrupts (the timer/PLIC) and dropping PID 1 into
//! user mode are staged follow-ups (`plans/PI.md` RV-P3), exactly as the
//! aarch64 port reached this point before P6c-3 wired user mode.
//!
//! # Why this lives in the bin crate, not the arch port
//!
//! The arch port (`kernel/arch/riscv64`) is a pure Arch HAL
//! implementation and names no concrete kernel subsystem. This pipeline names `kernel/{core,mem,sec}` and
//! `kernel/sched/api`, so it lives here — exactly as x86_64 keeps its
//! boot pipeline and `BinArch` wrapper, and aarch64 its `aarch64::boot`,
//! in this crate. [`RiscvBinArch`] is the local `KernelArch` wrapper
//! around the arch port's [`RiscvArch`] (orphan rules).
//!
//! The riscv64 QEMU verticals boot this very pipeline through the boot
//! chassis (`tests/integration/boot_chassis`), so there is exactly one riscv64
//! boot orchestration.
//!
//! # No `unwrap` / `expect` / `panic!`
//!
//! Every fallible step returns a [`BootError`]; [`boot`] logs the stable
//! cause string and parks the hart via the arch port's
//! [`tairix_arch_riscv64::halt_current_hart`] (fail closed).

use alloc::sync::Arc;
use alloc::vec::Vec;

use tairix_arch_api::fdtwalk::FdtPlatform;
use tairix_arch_api::{CpuFeatureSet, CpuId, SchedulerArch, BOOT_CPU};
use tairix_arch_riscv64::context_hal::ContextSwitchHal;
use tairix_arch_riscv64::cpufeatures::CpuFeatureDetect;
use tairix_arch_riscv64::fdt::Fdt;
use tairix_arch_riscv64::irqmask::{SstatusIrqControl, SstatusState};
use tairix_arch_riscv64::paging::{self, AddressSpace, PageTablePool};
use tairix_arch_riscv64::sbi::HartId;
use tairix_arch_riscv64::{halt_current_hart, serial, smp, trap, RiscvArch};
use tairix_kernel_core::boot_audit_ring::{
    boot_audit_clock, BootAuditRing, BOOT_AUDIT_RING_CAPACITY,
};
use tairix_kernel_core::{
    kernel_main, BootInfo, ConsoleRead, ConsoleWrite, IrqRouting, KernelArch,
};
use tairix_kernel_mem::{BootMemoryMap, MemoryRegion, PhysAddr, RegionKind, PAGE_SIZE};
use tairix_kernel_sched_api::SchedulerConfig;
use tairix_log::{log, Event, Field, Level, Sink, TeeSink};
use tairix_sync::InterruptControl;

use crate::boot_record::{flag, BOOT_INIT_FAILED, BOOT_REACHED, SECONDARY_PARKED};
use crate::cpu_topology::per_cpu_slots;
use crate::dispatch_core::{install_production_callbacks, DISPATCH_SLOT};

/// Boot-time page-table frame source for the boot root.
///
/// A single root table holds every gigapage leaf, so the pool only
/// ever hands out one frame here. It lives in `.bss` for the lifetime of
/// the kernel image, so `satp` keeps pointing at a valid table after
/// [`enable_mmu_and_vectors`] returns even though the transient
/// [`AddressSpace`] handle is dropped (the pool is
/// monotonic and never freed). The real per-process page tables are
/// built over the `kernel/mem` frame allocator at a later stage.
static BOOT_PAGE_TABLES: PageTablePool = PageTablePool::new();

extern "C" {
    /// One byte past the end of the kernel image (including the boot
    /// heap), defined by the binary's linker script
    /// (`kernel/arch/riscv64/link/riscv64-virt.ld`). The usable
    /// physical-memory region starts at the next page boundary.
    static __kernel_end: u8;
}

/// Address of the linker-provided `__kernel_end` symbol.
fn kernel_end_addr() -> u64 {
    // `addr_of!` reads the symbol's address without forming a reference
    // to the (zero-sized, never-dereferenced) marker.
    core::ptr::addr_of!(__kernel_end) as u64
}

/// Local [`KernelArch`] wrapper around the arch port's [`RiscvArch`].
///
/// `kernel_core::KernelArch` is a foreign trait and `RiscvArch` is a
/// foreign type, so Rust's coherence rules forbid implementing the
/// trait for the type directly. This is the smallest local type that
/// owns a `RiscvArch`, delegates the [`SchedulerArch`] super-trait, and
/// implements [`KernelArch::halt`] / [`KernelArch::monotonic_ns`] by
/// forwarding to the arch port — mirroring the x86_64 `BinArch` and the
/// aarch64 `Aarch64BinArch`.
#[derive(Debug)]
pub struct RiscvBinArch {
    arch: RiscvArch,
    /// Each CPU's extensions, read from its own hart's device-tree node.
    features: CpuFeatureDetect,
    /// The boot CPU's model name, discovered once at boot from the
    /// device tree's cpu `compatible` (S-mode cannot read the M-mode
    /// identity CSRs, so the tree is the only source); `None` when the
    /// tree names no part the port knows.
    cpu_name: Option<tairix_abi::CpuName>,
}

impl RiscvBinArch {
    /// Wrap `arch`, each CPU's extensions, and the boot-discovered CPU name
    /// so they can be handed to `kernel_core::kernel_main`.
    #[must_use]
    pub const fn new(
        arch: RiscvArch,
        features: CpuFeatureDetect,
        cpu_name: Option<tairix_abi::CpuName>,
    ) -> Self {
        Self {
            arch,
            features,
            cpu_name,
        }
    }
}

impl SchedulerArch for RiscvBinArch {
    fn current_cpu(&self) -> CpuId {
        self.arch.current_cpu()
    }

    fn ticks_now(&self) -> u64 {
        self.arch.ticks_now()
    }

    fn quantum_ticks(&self) -> u64 {
        self.arch.quantum_ticks()
    }

    fn send_ipi(&self, target: CpuId) {
        // Noted before it is raised, so one the target never takes is seen.
        tairix_kernel_core::note_reschedule_ipi_sent(target);
        self.arch.send_ipi(target);
    }

    fn set_preemption(&self, armed: bool) {
        // Tickless preemption: forward the scheduler's
        // arm/disarm decision to the arch port, which programs the
        // supervisor-timer one-shot. The default no-op would silently drop
        // preemption, so the delegation is required.
        self.arch.set_preemption(armed);
    }

    fn set_wakeup(&self, deadline_ns: Option<u64>) {
        // Forward the nearest blocking-wait deadline to the arch port,
        // which combines it with the quantum and arms the single
        // supervisor-timer one-shot to the earlier. The
        // default no-op would silently drop timed wakes, so the delegation
        // is required.
        self.arch.set_wakeup(deadline_ns);
    }
}

impl KernelArch for RiscvBinArch {
    type Cs = ContextSwitchHal;

    fn context_switch(&self) -> Self::Cs {
        ContextSwitchHal::new()
    }

    /// The kernel owns the configuration space of every generic ECAM host
    /// the boot probe took.
    fn bus_mastering(
        &self,
    ) -> Option<&'static (dyn tairix_kernel_core::iommu::BusMastering + 'static)> {
        crate::pci_host::bus_mastering()
    }

    fn unit_function(&self) -> Option<&'static dyn tairix_kernel_iommu_api::UnitFunction> {
        crate::pci_host::unit_function()
    }

    fn pci_windows(&self, sink: &mut dyn FnMut(core::ops::Range<u64>)) {
        crate::pci_host::decoded_windows(sink);
    }

    fn kernel_mmio(&self, base: u64, len: usize) -> Option<core::ptr::NonNull<u8>> {
        device_registers(base, len)
    }

    fn halt(&self) -> ! {
        halt_current_hart()
    }

    fn reboot(&self) {
        // Request a cold reboot through the SBI System-Reset extension; on
        // success the firmware resets the platform and this never returns. A
        // return means SRST is unimplemented or the firmware refused (fail
        // safe): the caller reports it and carries on. Off the freestanding
        // target there is no SBI, so power control is unsupported.
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        {
            use tairix_arch_riscv64::sbi;
            let _ = sbi::system_reset(sbi::SBI_SRST_TYPE_COLD_REBOOT, sbi::SBI_SRST_REASON_NONE);
        }
    }

    fn poweroff(&self) {
        // Request an orderly shutdown through the SBI System-Reset
        // extension; on success the firmware powers the platform down and
        // this never returns. A return means SRST is unimplemented or
        // refused (fail safe). Off the freestanding target there is no SBI.
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        {
            use tairix_arch_riscv64::sbi;
            let _ = sbi::system_reset(sbi::SBI_SRST_TYPE_SHUTDOWN, sbi::SBI_SRST_REASON_NONE);
        }
    }

    fn monotonic_ns(&self, _cpu: CpuId) -> u64 {
        self.arch.monotonic_ns()
    }

    fn arch_id(&self) -> Option<tairix_abi::Arch> {
        Some(tairix_abi::Arch::Riscv64)
    }

    fn cpu_features(&self) -> Option<&dyn tairix_arch_api::CpuFeatures> {
        // Each hart folds its own set into the migration-safe common set
        // delivered to every process (`kernel/core::cpuops`).
        Some(&self.features)
    }

    fn core_clock(&self) -> Option<&dyn tairix_arch_api::CoreClock> {
        // The riscv64 `rdcycle` core-clock counter over the `rdtime` /
        // `timebase-frequency` reference: the kernel's per-CPU estimator
        // divides the two counters' deltas to report the live "cpu MHz".
        // The handle is a stateless `const` value, so a `'static` reference
        // to it is sound.
        const CLOCK: tairix_arch_riscv64::coreclock::CoreClockCounter =
            tairix_arch_riscv64::coreclock::CoreClockCounter::new();
        // There is no CSR reporting the reference rate, so publish the
        // discovered `timebase-frequency` to give the ratio its scale.
        tairix_arch_riscv64::coreclock::set_reference_hz(self.arch.timebase_hz());
        Some(&CLOCK)
    }

    fn cpu_name(&self) -> Option<tairix_abi::CpuName> {
        // Captured from the device tree at construction; an unlisted or
        // generic (`riscv`) compatible stays an honest `None` (the boot
        // facts record "unknown"), never a guessed name.
        self.cpu_name
    }

    fn secondary_bringup(&self) -> Option<&dyn tairix_arch_api::SecondaryBringup> {
        // SBI HSM `hart_start`; a hart the boot could not ready fails its
        // start closed inside `start_secondary`, which `kernel_main` audits.
        Some(&self.arch)
    }

    fn ticks_to_ns(&self, ticks: u64) -> u64 {
        // `ticks_now` is the raw `time` CSR, so the identity default would
        // misreport CPU time; convert against the same discovered timebase
        // frequency `monotonic_ns` uses.
        self.arch.ticks_to_ns(ticks)
    }

    fn address_tags(&self) -> Option<&'static dyn tairix_arch_api::AddressTags> {
        Some(&tairix_arch_riscv64::paging::TAGS)
    }

    fn wait_for_interrupt(&self) {
        // The tickless idle park. The dispatch loop
        // calls this with `sstatus.SIE` already cleared (it masked S-mode
        // interrupts to close the park/wake race and drained any
        // already-flagged wake), so `wfi` parks the hart until an interrupt
        // becomes pending — it wakes on a pending-but-untaken interrupt
        // even with `SIE == 0`, so no edge is lost. The loop
        // re-enables interrupts after we return, *taking* the pending one
        // then (its lock-free handler flags the deferred wake the next
        // `drain_pending_wakes` consumes). On a host build there is no
        // S-mode, so this is a benign no-op.
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        {
            // SAFETY: the trap vector is installed (`enable_mmu_and_vectors`)
            // and the timer source armed by this point; `wfi` parks until a
            // pending interrupt and leaves `sstatus.SIE` unchanged (masked).
            unsafe {
                trap::wait_for_interrupt();
            }
        }
    }

    fn set_device_irqs(&self, enabled: bool) {
        // Toggle this hart's S-mode interrupt taking (`sstatus.SIE`) so the
        // dispatch loop runs in-kernel tasks/kthreads with interrupts
        // enabled (the fully preemptive kernel), masking
        // them only around the idle park and before halt. Enabling `SIE` in
        // S-mode is safe: a timer tick taken in S-mode runs lock-free
        // accounting but never reschedules the kernel (the trap handler
        // gates preemption on the saved `SPP`), and a PLIC external
        // interrupt forwards to the lock-free dispatcher. On a host build
        // there is no S-mode, so this is a benign no-op.
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        {
            // SAFETY: toggles only `sstatus.SIE`; the trap vector is
            // installed by the time the dispatch loop runs.
            unsafe {
                trap::set_supervisor_interrupts(enabled);
            }
        }
        #[cfg(not(all(freestanding, kernel_isa = "riscv64")))]
        {
            let _ = enabled;
        }
    }

    fn irq_routing(&self) -> IrqRouting {
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        {
            crate::riscv64::irq::routing()
        }
        #[cfg(not(all(freestanding, kernel_isa = "riscv64")))]
        {
            IrqRouting::unsupported()
        }
    }

    fn install_irq_dispatch(
        &self,
        table: &'static tairix_kernel_irq::IrqTable,
    ) -> Result<(), &'static str> {
        // Set up tickless supervisor-timer preemption now that the
        // scheduler is up (P-1b, `plans/PI.md` D2b-2b-A): register the
        // per-hart preempt storage, install the U-mode-preemption
        // callback, record the per-quantum interval derived from the
        // device-tree `timebase-frequency`, and enable `sie.STIE` — but
        // leave the timer disarmed. TAIRiX is tickless: the scheduler arms the one-shot to one quantum only when
        // it dispatches onto a contended hart (via
        // `RiscvArch::set_preemption`) and disarms otherwise, so a hart
        // running a sole task takes no timer ticks. The kernel keeps
        // `sstatus.SIE == 0`, so a tick is *taken* only while a U-mode task
        // runs (the privilege rule U < S).
        arm_preemption(self.arch.timebase_hz(), self.arch.cpu_count())?;
        // Every source stays masked until a driver arms its own line.
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        crate::riscv64::irq::install_dispatch(table);
        #[cfg(not(all(freestanding, kernel_isa = "riscv64")))]
        let _ = table;
        Ok(())
    }

    fn route_interrupts(
        &self,
        remapper: Option<&'static tairix_kernel_core::iommu::Translation>,
        _cpus: u32,
        frames: &'static tairix_kernel_mem::FrameAllocator,
        log: &dyn Sink,
    ) -> tairix_kernel_core::iommu::InterruptRouting {
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        {
            crate::riscv64_messages::route(remapper, frames, log)
        }
        #[cfg(not(all(freestanding, kernel_isa = "riscv64")))]
        {
            let _ = (remapper, frames, log);
            tairix_kernel_core::iommu::InterruptRouting::Native
        }
    }

    fn machine_takeover(
        &self,
        _grant: &tairix_kernel_core::supervisor_system::TakeoverGrant,
    ) -> Option<&'static (dyn tairix_arch_api::MachineTakeover + Sync)> {
        // The riscv64 destructive whole-RAM takeover the Supervisor's
        // confirmed `memtest` drives (`plans/NEW-SUPERVISOR.md` §9). The
        // handle is minted only through the arch port's gated accessor, and
        // this override is itself reachable only with the supervisor-only
        // `TakeoverGrant`, so the mechanism stays confined to that one path.
        // Off the freestanding target this module does not compile; boot.rs
        // is freestanding-only, so the handle is always available here.
        Some(tairix_arch_riscv64::takeover::machine_takeover_handle())
    }

    fn cross_cpu_tlb_shootdown(
        arch: &'static Self,
    ) -> Option<&'static (dyn tairix_arch_api::CrossCpuTlbShootdown + Sync)> {
        Some(&arch.arch)
    }

    fn install_kernel_remap(
        arch: &'static Self,
        frames: &'static tairix_kernel_mem::FrameAllocator,
        physmap: &'static (dyn tairix_kernel_mem::PhysMap + Sync),
    ) -> Option<&'static dyn tairix_kernel_mem::KernelVirtMap> {
        // Reserve the top of the Sv39 range as the growable kernel heap's
        // remap window and hand back the neutral map over it. The window's
        // shared intermediate tables — and every table a heap region needs —
        // come from the same allocator-backed page-table source the spawn
        // path uses, so no fixed `.bss` pool caps how much the heap can
        // grow. The port's own handle carries the SBI RFENCE cross-CPU
        // invalidation.
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        {
            // The frame source carries the kernel's direct physical map
            // itself; `physmap` backs the *caller's* own bookkeeping.
            let _ = physmap;
            let tables = crate::riscv64::spawn_producer::page_table_source(frames).ok()?;
            let window = tairix_arch_riscv64::paging::reserve_kernel_window(tables)?;
            let space = tairix_arch_riscv64::paging::AddressSpace::new_kernel_window(tables)?;
            let remap =
                alloc::boxed::Box::leak(alloc::boxed::Box::new(tairix_kernel_mem::KernelRemap::<
                    _,
                    tairix_arch_riscv64::irqmask::PortIrqControl,
                >::new(
                    window, space, &arch.arch
                )));
            Some(remap)
        }
        #[cfg(not(all(freestanding, kernel_isa = "riscv64")))]
        {
            let _ = (arch, frames, physmap);
            None
        }
    }

    fn direct_phys_map(&self) -> Option<&'static (dyn tairix_kernel_mem::PhysMap + Sync)> {
        // The one direct physical map, sized from the discovered RAM, that
        // the shared-memory facility scrubs region frames through. On a host
        // build there is no S-mode RAM to map, so none is offered and `shm_*`
        // stays fail-closed.
        #[cfg(all(freestanding, kernel_isa = "riscv64"))]
        {
            Some(&crate::riscv64::spawn_producer::SPAWN_TABLE_PHYSMAP)
        }
        #[cfg(not(all(freestanding, kernel_isa = "riscv64")))]
        {
            None
        }
    }
}

// SAFETY-INVARIANT: `RiscvBinArch::halt` returns the bottom type. The
// coercion fails to type-check if the impl ever loses `-> !`, pinning
// the contract at compile time.
const _RISCV_BIN_ARCH_HALT_RETURNS_NEVER: fn(&RiscvBinArch) -> ! =
    <RiscvBinArch as KernelArch>::halt;

/// Preemption-quantum rate, in slices per second. The shared
/// [`DEFAULT_PREEMPT_QUANTUM_HZ`](tairix_arch_api::timer::DEFAULT_PREEMPT_QUANTUM_HZ)
/// the aarch64 port also uses (defined once so the two cannot diverge): a ~10 ms slice bounds a runaway user task's hold on
/// a contended hart while costing negligible trap overhead. This is
/// **not** a periodic tick — the timer is armed one-shot to one quantum
/// only when a hart is contended (tickless). The
/// interval in `time`-CSR ticks is derived from the discovered
/// `timebase-frequency`, never a board constant.
#[cfg(all(freestanding, kernel_isa = "riscv64"))]
const PREEMPT_TICK_HZ: u64 = tairix_arch_api::timer::DEFAULT_PREEMPT_QUANTUM_HZ;

/// Set up tickless supervisor-timer preemption on the boot hart: publish
/// a one-shot for each of the `cpu_count` harts, install the trap callbacks
/// ([`crate::riscv64_preempt_wiring::install_callbacks`]), record the
/// per-quantum interval from [`PREEMPT_TICK_HZ`], and enable the timer and
/// reschedule-IPI sources (`sie.STIE` / `sie.SSIE`) — but leave the timer
/// disarmed. The scheduler arms the
/// one-shot to one quantum only when it dispatches onto a contended hart
/// (`RiscvArch::set_preemption`), and disarms otherwise (tickless / `NO_HZ`).
///
/// Called once per boot from [`RiscvBinArch::install_irq_dispatch`], in
/// the kernel-core `Irq` phase — after the scheduler is built and before
/// `init` drops to U-mode. The kernel runs with `sstatus.SIE == 0`, so no
/// tick is *taken* until a U-mode task runs (the privilege rule U < S),
/// so this is **additive and non-regressing**: a tick taken in U-mode
/// drives [`tairix_kernel_core::on_user_preempt_point`] immediately, and a one-shot
/// that fires in S-mode disarms without context-switching (the kernel is
/// non-preemptible) but is latched by [`tairix_kernel_core::on_timer_tick`] and
/// honoured when the interrupted syscall completes — an expired quantum
/// is never silently lost.
///
/// No *scheduler-fairness* tick callback is installed: EEVDF is tickless
/// (fairness is advanced inside `Scheduler::step`, not by a periodic
/// count). The per-tick callback that *is* installed
/// ([`tairix_kernel_core::on_timer_tick`]) latches the pending preemption and runs
/// the blocking-wait timed-wake sweep (Design D P-2): it releases any
/// elapsed `hw_tree_wait`-style waiter and re-arms the one-shot to the
/// next deadline, so the SBI timer is armed only for a real pending
/// event — a preemption quantum and/or the nearest wakeup — never a
/// fixed periodic tick.
///
/// A zero `timebase_hz` (a board that does not report the timer rate)
/// leaves the kernel cooperative rather than arming a nonsense interval —
/// fail-safe. The boot pipeline already refuses a
/// zero/absent `timebase-frequency` (`BootError::NoTimebase`), so this is
/// defence-in-depth.
fn arm_preemption(timebase_hz: u64, cpu_count: u32) -> Result<(), &'static str> {
    #[cfg(all(freestanding, kernel_isa = "riscv64"))]
    {
        use tairix_arch_riscv64::preempt;

        if timebase_hz == 0 {
            return Ok(());
        }

        // Set-once per boot; a stray re-call, or a heap that cannot give the
        // slots, fails the phase rather than run harts whose quanta nothing
        // would honour.
        crate::cpu_topology::publish_one_shots(&preempt::ONE_SHOTS, cpu_count)?;

        // Install every trap callback before any source is unmasked, so a
        // delivered trap already has a handler.
        crate::riscv64_preempt_wiring::install_callbacks();

        let interval = tairix_arch_api::timer::interval_for_hz(timebase_hz, PREEMPT_TICK_HZ);

        // SAFETY: this is the boot hart; the callbacks are installed
        // (above), the one-shots published (above), and the trap vector
        // installed (`enable_mmu_and_vectors`, before `kernel_main`).
        // Neither call sets `sstatus.SIE`, so no trap is taken until a
        // U-mode task runs.
        //
        // `enable_ipi` is not optional: `wfi` resumes only for *locally*
        // enabled sources, so without `sie.SSIE` a `send_ipi` neither wakes
        // the idle park nor ever traps to be acknowledged.
        unsafe {
            preempt::enable_ipi();
            preempt::init_local_preempt(BOOT_CPU, interval)
                .map_err(|_| "the boot hart has no per-CPU timer")?;
        }
    }
    #[cfg(not(all(freestanding, kernel_isa = "riscv64")))]
    {
        let _ = (timebase_hz, cpu_count);
    }
    Ok(())
}

/// The system console device the riscv64 boot path installs on
/// [`tairix_kernel_core::BootInfo`].
///
/// A zero-sized [`ConsoleWrite`] adapter over the SBI console: every
/// `stream_write` byte is forwarded verbatim through the arch port's
/// [`tairix_arch_riscv64::serial::write_console_bytes`] (no `\n`
/// translation — the bytes reach the device exactly as the program
/// wrote them). It is the riscv64 analogue of the
/// aarch64 `UartConsole`'s output half: the "first discovered console"
/// stream **backing** the spawner attaches to fd 1,
/// not a program-facing interface.
///
/// Its input half is [`RiscvUartConsoleRead`].
#[derive(Debug, Default, Copy, Clone)]
pub struct RiscvUartConsole;

impl ConsoleWrite for RiscvUartConsole {
    fn write(&self, bytes: &[u8]) -> Result<usize, tairix_abi::Errno> {
        // The busy-wait SBI transmit accepts every byte, so the write is
        // total and never short, and performs no `\n` translation.
        Ok(serial::write_console_bytes(bytes))
    }
}

/// The single `'static` [`RiscvUartConsole`] the boot path lists in the
/// [`tairix_kernel_core::BootInfo::with_consoles`] console list.
/// Zero-sized, so it has no `.bss`/`.data` footprint — mirroring
/// [`tairix_arch_riscv64::SERIAL_SINK`].
pub static RISCV_UART_CONSOLE: RiscvUartConsole = RiscvUartConsole;

/// How long a parked console reader sleeps between drains of the firmware
/// console.
///
/// The SBI legacy console raises no receive interrupt, so nothing can wake
/// a reader when a byte lands and the reader must come back for it. The
/// interval is sized so a sender running at a standard line rate cannot
/// overrun the 16-byte receive FIFO underneath the firmware between two
/// drains: 16 bytes at 115200 baud 8N1 take about 1.4 ms to accumulate, so
/// draining every millisecond keeps the FIFO from filling. It is armed only
/// while a reader is actually blocked on console input, never as a
/// system-wide tick.
const SBI_CONSOLE_POLL_INTERVAL_NS: u64 = 1_000_000;

/// The SBI console's input half: the legacy `console_getchar` drain.
///
/// The service answers one buffered byte or "nothing pending", which is the
/// short-read contract this trait is written to. Unlike aarch64's
/// `UartConsoleRead` and x86_64's `Com1ConsoleRead` there is no receive
/// interrupt behind it, so this backing declares
/// `SBI_CONSOLE_POLL_INTERVAL_NS` and the shared blocking reader parks on
/// a one-shot timer for that long rather than forever. Without a read half
/// at all the port could write a prompt but never read the answer, which
/// left the interactive root unlock unreachable on this port alone.
pub struct RiscvUartConsoleRead {
    /// A byte [`ConsoleRead::input_ready`] took to learn it was there — the
    /// service has no way to look without taking — held for the next read.
    /// A secret ring, so the byte is zeroed once it leaves: it may be part
    /// of a passphrase.
    held: tairix_sync::SpinLock<tairix_inline::SecretRing<u8, 1>>,
}

impl RiscvUartConsoleRead {
    /// A reader holding nothing. `const`, so it can back the console list's
    /// `'static`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            held: tairix_sync::SpinLock::new(tairix_inline::SecretRing::new(0)),
        }
    }
}

impl Default for RiscvUartConsoleRead {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsoleRead for RiscvUartConsoleRead {
    fn read(&self, buf: &mut [u8]) -> Result<usize, tairix_abi::Errno> {
        let mut held = self.held.lock();
        let mut read = 0;
        for slot in buf.iter_mut() {
            let Some(byte) = held
                .pop_front()
                .or_else(tairix_arch_riscv64::sbi::console_getchar)
            else {
                break;
            };
            *slot = byte;
            read += 1;
        }
        Ok(read)
    }

    fn input_ready(&self) -> bool {
        let mut held = self.held.lock();
        if held.is_empty() {
            if let Some(byte) = tairix_arch_riscv64::sbi::console_getchar() {
                // The hold was empty, so the push cannot be refused.
                let _ = held.try_push_back(byte);
            }
        }
        !held.is_empty()
    }

    fn poll_interval_ns(&self) -> Option<u64> {
        Some(SBI_CONSOLE_POLL_INTERVAL_NS)
    }
}

/// The single `'static` [`RiscvUartConsoleRead`] the console list carries.
pub static RISCV_UART_CONSOLE_READ: RiscvUartConsoleRead = RiscvUartConsoleRead::new();

/// Console-0's read half, gated on the in-kernel root-unlock service's
/// ownership latch: a `stream_read` from `login` is withheld until the
/// unlock kthread has finished reading the root passphrase off the same
/// console and opened the gate, so the two never split a typed line between
/// them. The sibling of x86_64's `GATED_COM1_READ` and aarch64's
/// `GATED_UART_READ`; without it `login` drained bytes the unlock kthread
/// was waiting for and the first passphrase attempt derived a wrong key.
static GATED_RISCV_CONSOLE_READ: crate::unlock_service::GatedConsoleRead =
    crate::unlock_service::GatedConsoleRead::new(
        &RISCV_UART_CONSOLE_READ,
        &crate::unlock_service::CONSOLE0_GATE,
    );

/// The serial console list: the SBI console is the only console, with both
/// halves wired, when no framebuffer console is attached.
pub static RISCV_UART_CONSOLES: [tairix_kernel_core::ConsoleDevice; 1] =
    [tairix_kernel_core::ConsoleDevice::new(
        &RISCV_UART_CONSOLE,
        &GATED_RISCV_CONSOLE_READ,
    )];

/// Failure modes of [`boot`] and [`enable_paging_and_direct_map`].
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum BootError {
    /// The boot hart's id is wider than a device-tree `cpu` node names.
    BootHartOutOfRange,
    /// The heap could not give the discovered harts' list.
    CpuTopology,
    /// The heap could not give the per-CPU tables the discovered harts are
    /// run over.
    CpuSlots,
    /// The heap could not give the secondary harts' slots.
    SecondaryStacks,
    /// The secondaries' slots or entry were already published: the boot ran
    /// twice.
    SecondariesPublished,
    /// The device tree at `a1` could not be parsed.
    Fdt,
    /// The device tree advertised no `/memory` node.
    NoMemoryMap,
    /// The device tree advertised no `/cpus` `timebase-frequency`.
    NoTimebase,
    /// The kernel image plus heap left no usable RAM above it.
    UsableRegionEmpty,
    /// The boot page-table pool could not satisfy the Sv39 identity
    /// map, so the MMU could not be enabled (`plans/PI.md` RV-P2).
    MmuEnableFailed,
    /// The direct physical map could not be installed over the discovered
    /// RAM: the sized extent was outside what the claimed root slots can
    /// express, or the live root could not be reached through the source
    /// that drew it. Every kernel path that reaches a frame by pointer
    /// would then fail closed while the allocator kept handing out frames,
    /// so the boot refuses rather than running on RAM it cannot reach.
    DirectMapInstall,
    /// The kernel image ends above the identity window every process root
    /// carries, so the kernel would lose its own `pc` the moment a task's
    /// root became active. Such a board can never spawn a process; the boot
    /// says so here rather than faulting on the first `activate`.
    KernelAboveIdentityWindow,
    /// `BootInfo::validate` rejected the assembled hand-off.
    BootInfoInvalid,
}

impl BootError {
    /// Stable cause string for audit records.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BootHartOutOfRange => "boot_hart_out_of_range",
            Self::CpuTopology => "cpu_topology_allocation_failed",
            Self::CpuSlots => "cpu_slots_allocation_failed",
            Self::SecondaryStacks => "secondary_stacks_allocation_failed",
            Self::SecondariesPublished => "secondaries_already_published",
            Self::Fdt => "fdt_parse_failed",
            Self::NoMemoryMap => "no_memory_map",
            Self::NoTimebase => "no_timebase_frequency",
            Self::UsableRegionEmpty => "usable_region_empty",
            Self::MmuEnableFailed => "mmu_enable_failed",
            Self::DirectMapInstall => "direct_map_install_failed",
            Self::KernelAboveIdentityWindow => "kernel_above_identity_window",
            Self::BootInfoInvalid => "bootinfo_invalid",
        }
    }
}

/// Build the [`BootMemoryMap`] from `fdt`, whose blob the identity map
/// reaches at its physical address.
///
/// The kernel image + boot heap `[ram_base, __kernel_end]` is reserved, the
/// remainder is usable — and the device-tree blob itself is reserved out of
/// that usable span. OpenSBI places the DTB high in RAM (well above the
/// kernel image), so without this the blob sits in usable memory the frame
/// allocator would eventually hand out and the early-boot RAM self-test
/// (`tairix_kernel_mem::ramtest`) would write into, destroying the tree every later
/// consumer (device discovery, the QEMU scenarios) still reads. The blob is
/// live for the life of the kernel, so it is reserved like the kernel image.
fn memory_map_from_fdt(fdt: &Fdt<'_>) -> Result<BootMemoryMap, BootError> {
    let (ram_base, ram_size) = fdt.first_memory_region().ok_or(BootError::NoMemoryMap)?;
    let ram_end = ram_base
        .checked_add(ram_size)
        .ok_or(BootError::NoMemoryMap)?;

    let usable_start = align_up_u64(kernel_end_addr(), PAGE_SIZE as u64);
    if usable_start < ram_base || usable_start >= ram_end {
        return Err(BootError::UsableRegionEmpty);
    }
    let mut memory_map = BootMemoryMap::new();
    memory_map.push(MemoryRegion {
        kind: RegionKind::Reserved,
        start: PhysAddr::new(ram_base),
        length: usable_start - ram_base,
    });
    memory_map.push(MemoryRegion {
        kind: RegionKind::Usable,
        start: PhysAddr::new(usable_start),
        length: ram_end - usable_start,
    });
    // Reserve the whole frames the DTB blob occupies out of the usable
    // window, so the tree survives both the allocator and the RAM self-test
    // — the one shared reservation both DTB-bearing ports call.
    let blob = fdt.blob();
    crate::mem_map::reserve_blob_frames(
        &mut memory_map,
        blob.as_ptr().addr() as u64,
        blob.len() as u64,
    );
    Ok(memory_map)
}

/// Enable the Sv39 identity MMU and install the S-mode trap vector on
/// the boot hart, returning `true` when the MMU is live.
///
/// Returns `false` (leaving `satp == 0`) when the boot page-table pool
/// cannot satisfy the identity map — a fail-closed signal the caller
/// logs and parks on rather than running `kernel_main` unpaged. The trap vector is installed only on success, so
/// `stvec` is never left pointing at a handler the paged regime did not
/// reach.
///
/// This is the riscv64 analogue of the aarch64 `enable_mmu_and_vectors`
/// (`plans/PI.md` P6c-2 → RV-P2): it makes RAM Normal/cacheable so the
/// `kernel_core` allocator and scheduler atomics run on well-defined
/// memory, and points `stvec` at the handler so a fault during the
/// remaining bring-up is taken rather than silently looping.
///
/// The transient [`AddressSpace`] handle is dropped on return; `satp`
/// keeps pointing at [`BOOT_PAGE_TABLES`]' root table, which lives for
/// the kernel's lifetime.
fn enable_mmu_and_vectors() -> bool {
    if !enable_boot_mmu() {
        return false;
    }
    // SAFETY: `install_trap_vector` points `stvec` at the handler (without
    // enabling any interrupt source) so a synchronous fault during the
    // remaining bring-up is taken to a handler. Run once, here, on the boot
    // hart, after the MMU above made the handler's address resolve.
    unsafe { trap::install_trap_vector() };
    true
}

/// Build the Sv39 boot identity space over [`BOOT_PAGE_TABLES`] and make it
/// this hart's active translation regime, or return `false` leaving `satp`
/// untouched when the pool cannot supply the root table.
fn enable_boot_mmu() -> bool {
    let Some(space) =
        AddressSpace::new_identity_gigapages(&BOOT_PAGE_TABLES, paging::IDENTITY_GIGAPAGES)
    else {
        return false;
    };
    // SAFETY: `new_identity_gigapages` identity-maps the whole canonical
    // lower half — everything below the kernel's own upper-half windows — so
    // the executing `pc`, the boot stack, the firmware DTB, the PLIC, and the
    // `virt` MMIO window all keep their physical addresses; enabling the MMU
    // does not move the ground under the running code, exactly as
    // `AddressSpace::switch`'s contract requires. Run once on the boot hart.
    unsafe { space.switch() };
    true
}

/// Size the direct physical map from `map`, install it, and refuse a board
/// whose kernel image ends above the identity window every process root
/// carries.
///
/// The map has to be live before anything reaches a *frame* by pointer:
/// every later frame view — the RAM self-test, the page-table frame source,
/// the slab page supply, the spawn image write, the root-unlock DMA pool —
/// resolves through it, so a machine with more RAM than the identity window
/// covers is reachable rather than fail-closed above it. No floor is passed:
/// unlike a higher-half-linked port this kernel is identity-linked, so the
/// board MMIO the boot path has already read stays on the identity window
/// and the map owes it nothing. It costs no page tables — each covered
/// gigabyte is one root-level Sv39 leaf.
///
/// The image check is here because a process root identity-maps only that
/// low window while the kernel keeps executing under whichever root a task
/// installs: a board whose image ends above it could never have a process
/// root activated under it, so the boot says so rather than faulting on the
/// first switch into user mode.
fn install_direct_physical_map(map: &BootMemoryMap, fdt: &Fdt<'_>) -> Result<(), BootError> {
    // What the kernel drives from a syscall must be mapped in every root, so
    // the map carries its registers before any root is built from it.
    let mut registers = [0; tairix_arch_api::gigapages::MASK_WORDS];
    tairix_arch_riscv64::fdt::kernel_register_windows(fdt, &mut |base, len| {
        let window = tairix_arch_api::gigapages::from_extents(&[(base, len)]);
        for (word, held) in registers.iter_mut().zip(window) {
            *word |= held;
        }
    });
    paging::KERNEL_DEVICES.name(registers);
    let gib = crate::mem_map::direct_map_gib(map, 0, paging::MAX_PHYSMAP_GIB);
    if !paging::install_boot_physmap(&BOOT_PAGE_TABLES, gib) {
        return Err(BootError::DirectMapInstall);
    }
    if kernel_end_addr() > (paging::KERNEL_IDENTITY_GIGAPAGES as u64) << 30 {
        return Err(BootError::KernelAboveIdentityWindow);
    }
    Ok(())
}

/// Bring this hart's paging up exactly as the production boot does: the Sv39
/// boot identity space over the reserved boot pool, then the direct physical
/// map sized from the RAM `fdt` describes.
///
/// Exposed because this port's spawn producer reaches a child's page tables
/// *through* that map, so an integration chassis that drives the production
/// producer must stand it up first — and through this one definition rather
/// than re-deriving the sequence. Production reaches the same state through
/// [`boot`], which additionally installs the trap vector, the dispatch
/// callback, and the boot audit record.
///
/// # Errors
///
/// [`BootError::MmuEnableFailed`] when the boot pool cannot supply the root
/// table; [`BootError::Fdt`] / [`BootError::NoMemoryMap`] /
/// [`BootError::UsableRegionEmpty`] when the tree yields no memory map;
/// [`BootError::DirectMapInstall`] when the map cannot be installed; and
/// [`BootError::KernelAboveIdentityWindow`] on a board whose kernel image
/// ends above the window every process root carries. On any of them the
/// caller fails closed rather than spawning through a map it does not have.
///
/// Runs once, on the boot hart, before any secondary is started.
pub fn enable_paging_and_direct_map(fdt: &Fdt<'static>) -> Result<(), BootError> {
    if !enable_boot_mmu() {
        return Err(BootError::MmuEnableFailed);
    }
    let map = memory_map_from_fdt(fdt)?;
    install_direct_physical_map(&map, fdt)
}

/// Make every kernel heap's lock mask this CPU's interrupts for its hold, so
/// an interrupt never reenters the allocator under a lock its own mainline
/// holds. Called once, before interrupts are first enabled; the hooks mask
/// whichever CPU runs them, so one install covers every CPU and every heap.
pub fn install_heap_irq_control() {
    tairix_kalloc::install_irq_control(kalloc_irq_disable, kalloc_irq_restore);
}

/// The harts the kernel runs on, in dense-id order — the boot hart first —
/// and the extensions each one's own `riscv,isa` names.
#[derive(Debug)]
pub struct BootHarts {
    ids: Vec<HartId>,
    features: Vec<CpuFeatureSet>,
}

impl BootHarts {
    /// The harts `fdt` describes that the kernel runs on
    /// ([`tairix_arch_riscv64::fdt::each_hart`]), ordered by
    /// [`crate::cpu_topology::order_cpus`]: a tree that names none, or not
    /// the boot hart `boot`, runs `boot` alone.
    ///
    /// # Errors
    ///
    /// [`BootError::CpuTopology`] when the heap cannot give the list.
    pub fn discover(fdt: &Fdt<'_>, boot: HartId) -> Result<Self, BootError> {
        let mut named = 0;
        let walk = tairix_arch_riscv64::fdt::each_hart(fdt, |_| named += 1);
        let mut found = Vec::new();
        found
            .try_reserve_exact(named)
            .map_err(|_| BootError::CpuTopology)?;
        if walk.is_ok() {
            // Reserved above, so no push reallocates.
            let _ = tairix_arch_riscv64::fdt::each_hart(fdt, |hart| found.push(hart));
        }
        let mut found_ids = Vec::new();
        found_ids
            .try_reserve_exact(found.len())
            .map_err(|_| BootError::CpuTopology)?;
        found_ids.extend(found.iter().map(|hart| hart.id));
        let ids = crate::cpu_topology::order_cpus(&found_ids, boot)
            .map_err(|_| BootError::CpuTopology)?;
        let mut features = Vec::new();
        features
            .try_reserve_exact(ids.len())
            .map_err(|_| BootError::CpuTopology)?;
        // The order is the boot hart, then the rest as the tree lists them
        // (or the boot hart alone), so one pass pairs each with its node.
        let mut rest = found.iter().filter(|hart| hart.id != boot);
        for &id in &ids {
            let node = if id == boot {
                found.iter().find(|hart| hart.id == boot)
            } else {
                rest.next().filter(|hart| hart.id == id)
            };
            features.push(node.map_or(CpuFeatureSet::EMPTY, |hart| hart.features));
        }
        Ok(Self { ids, features })
    }

    /// The arch handle over per-CPU tables exactly as long as the harts.
    ///
    /// # Errors
    ///
    /// [`BootError::CpuSlots`] when the heap cannot give the tables.
    pub fn arch(&self, timebase_hz: u64) -> Result<RiscvArch, BootError> {
        let count = self.ids.len();
        let cpu_to_hartid = per_cpu_slots(count).ok_or(BootError::CpuSlots)?;
        // No IPI is counted beyond the host's own tests.
        RiscvArch::with_cpu_slices(cpu_to_hartid, &[], timebase_hz, &self.ids)
            .ok_or(BootError::CpuSlots)
    }

    /// The feature detector reporting each CPU's own extensions, kept for the
    /// kernel's life.
    ///
    /// # Errors
    ///
    /// [`BootError::CpuSlots`] when the heap cannot give the table.
    pub fn features(self) -> Result<CpuFeatureDetect, BootError> {
        let mut per_cpu = Vec::new();
        per_cpu
            .try_reserve_exact(self.features.len())
            .map_err(|_| BootError::CpuSlots)?;
        per_cpu.extend_from_slice(&self.features);
        Ok(CpuFeatureDetect::per_cpu(Vec::leak(per_cpu)))
    }
}

/// Ready every secondary of a `cpu_count`-CPU machine to be started into
/// [`production_secondary_entry`]: their slots, kept for the kernel's life,
/// and the entry. A single CPU readies nothing.
fn prepare_secondaries(cpu_count: u32) -> Result<(), BootError> {
    if cpu_count <= 1 {
        return Ok(());
    }
    let count = usize::try_from(cpu_count).map_err(|_| BootError::CpuSlots)?;
    // SAFETY: all-zero bytes are a valid `SecondaryStack`: zero atomics and a
    // byte array.
    let stacks = unsafe { crate::cpu_topology::zeroed_per_cpu_slots::<smp::SecondaryStack>(count) }
        .ok_or(BootError::SecondaryStacks)?;
    smp::register_secondary_stacks(stacks).map_err(|_| BootError::SecondariesPublished)?;
    smp::set_secondary_entry(production_secondary_entry)
        .map_err(|_| BootError::SecondariesPublished)
}

/// The entry every started secondary hart runs, on its own slot with
/// translation on: its timer and reschedule IPI armed, and no device
/// interrupt, which the boot hart alone takes; then the live kernel's
/// dispatch loop.
///
/// The kernel-core hand-off was published before the hart was started, so a
/// refusal from `run_secondary` is a genuine fault: it is logged and the hart
/// parks, failing closed.
extern "C" fn production_secondary_entry(cpu: CpuId) -> ! {
    #[cfg(all(freestanding, kernel_isa = "riscv64"))]
    {
        use tairix_arch_riscv64::preempt;
        // SAFETY: on `cpu`, its trap vector installed by the port's
        // secondary entry; the boot hart published the one-shots and
        // installed every trap callback before starting any hart, and set
        // the quantum this hart takes.
        let armed = unsafe {
            trap::disable_interrupt_sources();
            preempt::enable_ipi();
            preempt::init_local_preempt(cpu, preempt::ONE_SHOTS.interval_ticks(BOOT_CPU))
        };
        if armed.is_err() {
            log(
                &crate::console_layout::LOG_SINK,
                &Event {
                    level: Level::Warn,
                    id: SECONDARY_PARKED,
                    message: "riscv64: secondary hart has no per-CPU timer; parking",
                    fields: &[],
                },
            );
            halt_current_hart()
        }
    }
    let exit = tairix_kernel_core::run_secondary(cpu);
    log(
        &crate::console_layout::LOG_SINK,
        &Event {
            level: Level::Warn,
            id: SECONDARY_PARKED,
            message: "riscv64: secondary hart left the dispatch loop; parking",
            fields: &[Field {
                key: "cause",
                value: tairix_log::FieldValue::Str(exit.as_str()),
            }],
        },
    );
    halt_current_hart()
}

/// Boot the kernel on the boot hart and forward to
/// [`tairix_kernel_core::kernel_main`].
///
/// `log_sink` / `audit_sink` are the `&'static` sinks installed in the
/// [`BootInfo`]: in production both are the port's SBI-backed
/// [`tairix_arch_riscv64::SERIAL_SINK`]; a QEMU integration test
/// substitutes an audit sink that flips the test `syscon` device QEMU's
/// `virt` machine provides on `AuditEvent::BootCompleted`.
///
/// `log_level` is the initial global log filter `kernel_main` installs
/// (`BootInfo::log_level`). Production passes [`Level::Info`]; an audit
/// observer vertical that must see the `Debug`-level allow records (e.g.
/// `SyscallInvoked`, `EventId(5000)`) passes [`Level::Debug`].
///
/// RV-P2: enables the Sv39 identity MMU and installs the trap vector +
/// the production `ecall` dispatch callback before handing off, so the
/// production path runs paged with syscall dispatch wired
/// (`plans/PI.md` RV-P2). No user space exists yet, so nothing `ecall`s
/// before user mode is wired (RV-P3); installing the callback here keeps
/// the ordering identical to the aarch64 / x86_64 boot paths. A failure to enable the MMU is fatal — the boot
/// path fails closed rather than running `kernel_main` unpaged.
///
/// Returns the bottom type. On failure it logs one
/// `BOOT_INIT_FAILED` record and parks the hart forever
/// (fail closed).
///
/// # Safety
///
/// Called exactly once, on the boot hart, from the arch trampoline
/// after `boot.s`'s invariants hold (S-mode, stack established, `.bss`
/// zeroed, valid `a0`). `dtb` is `0` or the address of a device tree the
/// identity map reaches, readable and unchanged for the kernel's life.
pub unsafe fn boot(
    hartid: u64,
    dtb: u64,
    heap: &'static tairix_kalloc::FreeListAllocator,
    log_sink: &'static (dyn Sink + Sync),
    audit_sink: &'static (dyn Sink + Sync),
    log_level: Level,
) -> ! {
    install_heap_irq_control();

    // RV-P2: enable the Sv39 identity MMU + S-mode trap vector before
    // any allocator/scheduler work, then install the production `ecall`
    // dispatch callback. The arch port's `ecall` trap path fails closed
    // if it fires before a callback is installed, so pin it before any
    // user thread can run.
    let mmu_on = enable_mmu_and_vectors();

    // Route a fatal S-mode (kernel-mode) trap into the one fatal-report
    // path, now that `stvec` above can deliver one and before any further
    // work can fault. With the slot empty the trap handler parks the hart
    // with interrupts masked and prints nothing, so a kernel fault becomes
    // a mute machine — and, if it lands inside a lock's critical section, a
    // system-wide deadlock behind the guard it never dropped.
    //
    // Each slot is set-once and this call never overrides an occupant: a
    // QEMU vertical that observes its own deliberate faults publishes its
    // handler ahead of `boot` and keeps it, asserting its own install
    // succeeded. Either way the machine has exactly one fatal policy.
    let _ = crate::riscv64::panic_ctx::install_fatal_reports();

    // The production callbacks go in before any user thread can trap; a
    // second install is a programmer error that parks fail-closed rather than
    // running with an unpredictable syscall or fault path.
    if install_production_callbacks().is_err() {
        halt_current_hart()
    }
    // The task-latency watchdog, beside the dispatcher it observes; debug
    // image only.
    #[cfg(feature = "watchdog-diagnostics")]
    tairix_kernel_core::latency::install(tairix_arch_riscv64::backtrace::Backtracer::LAYOUT);

    log_reached(log_sink, hartid, dtb, mmu_on);

    if !mmu_on {
        // The boot page-table pool could not satisfy the identity map;
        // refuse to run `kernel_main` on un-paged memory (fail closed).
        log_init_failure(log_sink, BootError::MmuEnableFailed);
        halt_current_hart()
    }

    // SAFETY: by this function's contract, `dtb` is `0` or a lasting tree.
    let fdt = unsafe { crate::unlock_service::boot_tree(dtb as *const u8) };
    match try_boot(hartid, fdt, heap, log_sink, audit_sink, log_level) {
        Ok(boot_info) => kernel_main(boot_info),
        Err(err) => {
            log_init_failure(log_sink, err);
            halt_current_hart()
        }
    }
}

/// Mask this hart's supervisor interrupts for a kernel-heap-allocator
/// critical section, returning the prior `sstatus.SIE` as an opaque token.
///
/// The `fn`-pointer adapter the boot path installs into the global heap so
/// the allocator's lock is interrupt-safe: an interrupt taken on a hart
/// already holding the lock can no longer reenter `alloc`/`dealloc` and spin
/// forever on the lock its own interrupted mainline holds. It masks through
/// the port's one masking primitive, so the discipline is defined once; the
/// token exists only because a `fn` pointer cannot carry the state type.
fn kalloc_irq_disable() -> usize {
    <SstatusIrqControl as InterruptControl>::disable().as_token()
}

/// Restore this hart's supervisor interrupt state from a token
/// [`kalloc_irq_disable`] returned, closing the allocator critical section.
fn kalloc_irq_restore(token: usize) {
    // SAFETY: `token` is the `sstatus.SIE` state a paired `kalloc_irq_disable`
    // captured on this hart; restoring it re-enables interrupts only if they
    // were enabled before.
    unsafe {
        <SstatusIrqControl as InterruptControl>::restore(SstatusState::from_token(token));
    }
}

/// The retained, tail-able in-memory boot audit ring for this port.
///
/// Composed into the boot audit channel through [`AUDIT_SINK`], so every
/// audit record the kernel emits from the earliest boot onward is teed into
/// it and can be read back non-destructively — the store the pre-boot
/// Supervisor's `log` command tails (`plans/NEW-SUPERVISOR.md`). It is
/// guarded by the port's one interrupt-masking primitive, so a record copy
/// masks this hart's interrupts for its short, allocation-free duration and
/// the ring is safe to write from an interrupt handler that logs. It stamps
/// each record with the kernel's monotonic since-boot clock
/// ([`boot_audit_clock`]).
pub static BOOT_AUDIT_RING: BootAuditRing<BOOT_AUDIT_RING_CAPACITY, SstatusIrqControl> =
    BootAuditRing::new(boot_audit_clock);

/// The production boot **audit** channel: a fan-out delivering each record to
/// both the kernel's log sink ([`crate::console_layout::LOG_SINK`], the SBI
/// console and the screen a user sees) and the retained
/// [`BOOT_AUDIT_RING`].
///
/// `main.rs` passes this as [`BootInfo`]'s audit sink for the production
/// binary; the QEMU boot verticals substitute their own audit sink through
/// [`boot`] directly, so retaining the trail is a production-only wiring and
/// never disturbs a test's audit interception.
pub static AUDIT_SINK: TeeSink<'static, 2> =
    TeeSink::new([&crate::console_layout::LOG_SINK, &BOOT_AUDIT_RING]);

/// Log the RV-P2 paged-boot init line (MMU + dispatch reached).
fn log_reached(sink: &(dyn Sink + Sync), hartid: u64, dtb: u64, mmu_on: bool) {
    let level = if mmu_on { Level::Info } else { Level::Warn };
    log(
        sink,
        &Event {
            level,
            id: BOOT_REACHED,
            message: "tairix-kernel riscv64: reached rv-p2 paged boot init point",
            fields: &[
                Field {
                    key: "boot_hart",
                    value: tairix_log::FieldValue::UnsignedInt(hartid),
                },
                Field {
                    key: "dtb_present",
                    value: tairix_log::FieldValue::Str(flag(dtb != 0)),
                },
                Field {
                    key: "mmu_enabled",
                    value: tairix_log::FieldValue::Str(flag(mmu_on)),
                },
                Field {
                    key: "dispatch_installed",
                    value: tairix_log::FieldValue::Str(flag(
                        tairix_arch_api::syscall::dispatch_callback().is_some(),
                    )),
                },
                Field {
                    key: "next_stage",
                    value: tairix_log::FieldValue::Str("rv_p3_spawn_init_u_mode"),
                },
            ],
        },
    );
}

fn log_init_failure(sink: &(dyn Sink + Sync), err: BootError) {
    log(
        sink,
        &Event {
            level: Level::Error,
            id: BOOT_INIT_FAILED,
            message: "kernel boot init failed",
            fields: &[Field {
                key: "cause",
                value: tairix_log::FieldValue::Str(err.as_str()),
            }],
        },
    );
}

/// Assemble the validated [`BootInfo`] hand-off for the boot hart.
///
/// Split out from [`boot`] so the failure path is a plain `Result` with
/// no `unwrap`/`panic`.
fn try_boot(
    hartid: u64,
    fdt: Option<Fdt<'static>>,
    heap: &'static tairix_kalloc::FreeListAllocator,
    log_sink: &'static (dyn Sink + Sync),
    audit_sink: &'static (dyn Sink + Sync),
    log_level: Level,
) -> Result<BootInfo<'static, RiscvBinArch>, BootError> {
    let boot_hart = u32::try_from(hartid)
        .map(HartId::new)
        .map_err(|_| BootError::BootHartOutOfRange)?;

    // 1. The device tree, read once for RAM extent and the timer frequency.
    let fdt = fdt.ok_or(BootError::Fdt)?;
    let timebase_hz = fdt.timebase_frequency().ok_or(BootError::NoTimebase)?;

    // Capture the firmware-provided boot seed (`/chosen/rng-seed`) before the
    // parsed tree is consumed by hardware discovery, so `kernel_core::
    // kernel_main` can fold it into the CSPRNG seed. Under QEMU (or any OpenSBI
    // that lacks a usable `Zkr` seed CSR) with a deterministic cycle counter
    // this is the only usable entropy source, so without it the reserve — and
    // ramzip's sealing key with it — would never seed. Input material only,
    // XOR-mixed and DRBG-conditioned kernel-side; never trusted alone.
    if let Some(seed) = fdt.chosen_rng_seed() {
        tairix_kernel_core::random::capture_boot_entropy_seed(seed);
    }

    // 2. Build the physical-memory map from the same parsed tree. The
    //    installed-RAM total is the device tree's whole `/memory` window —
    //    the figure the ungated `boot_facts_get` syscall reports.
    let installed_memory_bytes = fdt.first_memory_region().map_or(0, |(_base, size)| size);
    let memory_map = memory_map_from_fdt(&fdt)?;

    // 2a. Install the direct physical map over the discovered RAM, before
    //     anything reaches a *frame* by pointer.
    install_direct_physical_map(&memory_map, &fdt)?;
    // Sv39 root leaves are always gigapages, so the map never costs tables.
    crate::mem_map::log_direct_map(log_sink, paging::physmap_gigapages(), true);

    // 3. Assemble the hand-off and validate it before handing control
    //    to the architecture-neutral kernel core.
    let harts = BootHarts::discover(&fdt, boot_hart)?;
    let cpu_name = tairix_arch_riscv64::fdt::hart_compatible(&fdt, boot_hart)
        .and_then(tairix_arch_riscv64::cpuname::name_for_compatible)
        .and_then(tairix_abi::CpuName::new);

    // Discover the platform hardware tree from the firmware device tree,
    // including the bootstrap-floor virtio-MMIO `DeviceID` probe's
    // per-device Block/Input/Network nodes; the boot record resolves the root
    // block binding from it and moves it into the authoritative `HW_TREE`
    // the `hw_tree_read` / `hw_tree_wait` syscalls read (Design D). It
    // consumes the parsed `fdt`, which no later step needs.
    let system_memory = crate::mem_map::fdt_system_memory(&fdt, alloc::vec::Vec::new());
    let blob = fdt.blob();
    let (tree, placement) = seed_hardware_tree(fdt, &system_memory, log_sink, boot_hart);
    crate::unlock_service::record_boot(Some(blob), tree, log_sink);
    // The port lights no surface of its own, so the framebuffer console is
    // console 0 only where a display will host it.
    if placement == crate::boot_display::ConsolePlacement::Hosted {
        let _ = crate::console_layout::CONSOLE.attach(Some(tairix_fbcon::Geometry::UNHOSTED));
    }

    let arch = harts.arch(timebase_hz)?;
    let cpu_count = arch.cpu_count();
    prepare_secondaries(cpu_count)?;
    let arch = Arc::new(RiscvBinArch::new(arch, harts.features()?, cpu_name));
    // Publish the arch handle for the panic-handler bridge before it is
    // moved into `BootInfo` (a panic after this point carries registers +
    // a backtrace; before it, the pre-init SBI path runs).
    // SAFETY: `arch` is moved into `BootInfo` immediately below (which
    // `kernel_main` consumes and stores); `Arc::as_ptr` is stable for the
    // lifetime of any clone of the `Arc`.
    unsafe {
        crate::riscv64::panic_ctx::publish_arch(Arc::as_ptr(&arch));
    }
    let (consoles, seat_registry) = crate::console_layout::console_layout();
    let boot_info = BootInfo::new(
        BOOT_CPU,
        cpu_count,
        "",
        memory_map,
        system_memory,
        SchedulerConfig::defaults_for(cpu_count),
        arch,
        log_sink,
        audit_sink,
        log_level,
        &DISPATCH_SLOT,
        heap,
    )
    // One decision for the console list and the boot seat, so the seat's
    // text sink, the console whose surface its lease hands over, and the
    // console a descriptor's index names cannot disagree.
    .with_consoles(consoles)
    .with_seat_registry(seat_registry)
    // Record the device-tree-discovered installed-RAM total so the core
    // mints the `boot_facts_get` machine summary from it.
    .with_installed_memory(installed_memory_bytes)
    // The image is identity-mapped, and the secondaries' stacks, which must
    // lie in it, are allocated.
    .with_heap_phys(PhysAddr::new(heap.base().addr() as u64))
    // Hand the shared identity cell to the core: the sec phase
    // publishes the compiled-in system identity into it, so the
    // system/service accounts resolve (spawn-as-user, filesystem
    // groups) from first boot; a later root unlock replaces
    // the held table with the merged system∪human table.
    .with_spawn_identity(&crate::root_mount::LATE_IDENTITY)
    // Install the PID 1 spawn seam (`plans/PI.md` RV-P3): once every init
    // phase has succeeded and `kernel_main` emits `BootCompleted`, the core
    // invokes it to build `init`'s U-mode image and drop into user mode.
    .with_init(&crate::riscv64::init_spawn::RISCV_INIT_SPAWN)
    // Install the runtime `spawn` producer + embedded-program registry
    // (`plans/PI.md` RV-P3 / `plans/SPAWN.md` SP3b): the `spawn` syscall
    // resolves a path against the registry and drives the producer to build
    // a fresh, hardware-isolated child Sv39 space, so PID 1 `init` can
    // launch the user's session.
    .with_spawn(
        &crate::spawn_layout::PROGRAM_REGISTRY,
        &crate::riscv64::spawn_producer::RISCV_PROCESS_SPAWN,
    )
    // Serve the discovered hardware tree: the
    // `hw_tree_read` / `hw_tree_wait` syscalls read the one authoritative
    // `HW_TREE`, so the user-space device manager observes the same
    // inventory the kernel discovered (Design D).
    .with_hw_tree(&crate::hwtree_store::HW_TREE_SOURCE)
    // Install the on-disk application store (`plans/APPS.md` deliverable 8):
    // this port embeds no program rows, so every command app and service is
    // spawned from its verified `/System` store bundle. The storage bring-up
    // resolves the store's readiness latch on every outcome (mount installed
    // or given up), so a spawn racing the mount parks and always wakes.
    .with_app_store(&crate::app_store::APP_STORE)
    // Hand the syscall dispatch hook the shared set-once credential cell: the
    // in-kernel root-unlock kthread publishes the mounted root volume's
    // database into it once the root is mounted. Until that install the cell
    // fails every `users_db_read` closed, so
    // login refuses every attempt until a root is mounted.
    .with_users_db(&crate::root_mount::LATE_USERS_DB)
    .with_groups_db(&crate::root_mount::LATE_GROUPS_DB)
    .with_users_admin(&crate::root_mount::LATE_USERS_ADMIN)
    // Serve the `fs_*` syscalls through the production filesystem service: it
    // routes each operation through the secured VFS against the late-installed
    // read-only `/System` mount. The cell fails closed until the disk-owning
    // task publishes the `/System` window (`system_mount::install_system_mount`),
    // so wiring the hook here changes no boot behaviour until that install
    // lands.
    .with_filesystem(&crate::system_mount::FS_SERVICE)
    // Resolve `id::<volume-id>/…` paths against the volume forest the
    // mount/unlock tasks publish each mounted volume's stable identity into
    // (`plans/DEVICES.md` D3a). Fails closed `NotFound` until a volume is
    // published, so wiring it here changes no boot behaviour.
    .with_volumes(&crate::system_mount::VOLUME_FOREST)
    // Delegate runtime volume attach/detach (`plans/DEVICES.md` D3b) to the
    // production service; it fails closed `NotImplemented` until the mount
    // task wires its audit sink and pressure gauge.
    .with_volume_service(&crate::volume_service::VOLUME_SERVICE);
    boot_info
        .validate()
        .map_err(|_| BootError::BootInfoInvalid)?;
    Ok(boot_info)
}

/// Discover the platform hardware tree from the firmware `fdt`: the boot seed
/// [`crate::unlock_service::record_boot`] publishes to the authoritative
/// [`crate::hwtree_store::HW_TREE`] the `hw_tree_read` / `hw_tree_wait`
/// syscalls read, so user space observes the same inventory the kernel
/// discovered (Design D).
///
/// Two phases feed the one buffered tree:
///
/// 1. Device-tree normalisation through the port's
///    [`tairix_arch_riscv64::platform::FdtDiscovery`] (root, memory, timer)
///    — pure, no MMIO register access.
/// 2. The bootstrap-floor virtio-MMIO `DeviceID` probe
///    (`plans/NETWORK.md` N4e-riscv64): the raw `virtio,mmio` firmware nodes
///    carry only their `compatible` string, which binds no driver — the
///    virtio bind key is the device id read from the transport. The probe
///    builds the MMIO bus from the same device tree
///    ([`tairix_drv_bus_mmio::virtio_mmio_bus_from_dtb`]) and reads each
///    slot's `DeviceID` through the frozen bus seam, emitting the probed
///    Block / Input / Network child nodes (`crate::hwdiscovery`) into the
///    same sink. The interrupt-driven input/network nodes carry the line
///    their slot's `interrupts` names on the tree's controller.
///
/// The probe is safe here: [`boot`] enabled the Sv39 identity MMU before
/// `try_boot`, so the `virt`-board virtio-MMIO aperture the device tree
/// describes keeps its physical address and the side-effect-free `DeviceID`
/// reads land on mapped Device memory. A board whose tree describes no
/// `virtio,mmio` node makes `virtio_mmio_bus_from_dtb`
/// return `NotFound`, so the probe is a no-op there — additive and
/// metal-neutral.
///
/// Fail closed throughout: a malformed tree, a bus that cannot be built, or
/// an over-full/erroring bus leaves whatever was already collected and seeds
/// that, so the syscalls report the devices that *were* discovered rather
/// than failing the boot. The collected tree is returned by value for the
/// boot record to move into the live inventory, and the interrupt controller
/// it found is recorded with the boot hart `boot_hart`'s own context in it.
///
fn seed_hardware_tree(
    fdt: Fdt<'_>,
    memory: &tairix_kernel_core::sysmem::SystemMemory,
    log_sink: &'static (dyn Sink + Sync),
    boot_hart: HartId,
) -> (
    alloc::vec::Vec<tairix_abi::HwNode>,
    crate::boot_display::ConsolePlacement,
) {
    use tairix_arch_api::PlatformDiscovery;
    // Kept before the discovery walk consumes the reader, for the
    // virtio-MMIO probe's bus builder below.
    let dtb_bytes = fdt.blob();

    // The walk decodes specifiers for the APLIC wherever one delivers by MSI,
    // so an AIA whose hart file cannot be found leaves no controller rather
    // than a PLIC the tree's devices do not name.
    let controller = match (
        tairix_arch_riscv64::fdt::supervisor_aplic(&fdt),
        tairix_arch_riscv64::fdt::supervisor_aia(&fdt, boot_hart),
    ) {
        (Some(_), aia) => aia.map(Ok),
        (None, _) => tairix_arch_riscv64::fdt::plic_window(&fdt)
            .zip(tairix_arch_riscv64::fdt::plic_ndev(&fdt))
            .zip(tairix_arch_riscv64::fdt::plic_supervisor_context(
                &fdt, boot_hart,
            ))
            .map(Err),
    };
    let mut sink = crate::boot_hwtree::CollectingHwNodeSink::new();
    // A discovery error leaves the sink empty; seed whatever was collected.
    let _ = tairix_arch_riscv64::platform::FdtDiscovery::new(fdt).discover(&mut sink);

    // Bootstrap-floor virtio-MMIO probe. Build the bus from the discovered
    // device tree and enumerate each populated slot's probed identity.
    //
    // SAFETY: the virtio-MMIO aperture the tree describes is identity-mapped
    // Device memory the probe alone reads (side-effect-free `DeviceID`
    // registers, MMU on — `boot` enabled it before `try_boot`).
    let probe = unsafe {
        tairix_drv_bus_mmio::virtio_mmio_bus_from_dtb(dtb_bytes, |at, _| Some(at as *const u32))
    };
    if let (Ok(bus), Ok(slots)) = (probe, Fdt::new(dtb_bytes)) {
        let convention =
            <tairix_arch_riscv64::platform::Riscv64Fdt as FdtPlatform>::DEFAULT_DMA_COHERENCE;
        // Read before the probes add nodes of their own.
        let dma = crate::iommu_fdt::SlotDma::read(&slots, sink.nodes(), convention);
        // A slot whose line cannot be resolved is left undiscovered.
        let platform =
            <tairix_arch_riscv64::platform::Riscv64Fdt as FdtPlatform>::from_tree(&slots);
        let slot_irq = |slot_base: u64| {
            let slot = crate::iommu_fdt::slot(&slots, slot_base, convention)?;
            platform.node_line(&slot.node).map(|line| line.line)
        };
        // An enumeration error leaves the affected nodes undiscovered rather
        // than aborting the boot.
        let _ = crate::hwdiscovery::observe_virtio_mmio_block_devices(&bus, &dma, &mut sink);
        let _ = crate::hwdiscovery::observe_virtio_mmio_input_devices(
            &bus, &slot_irq, &dma, &mut sink, log_sink,
        );
        let _ = crate::hwdiscovery::observe_virtio_mmio_network_devices(
            &bus, &slot_irq, &dma, &mut sink, log_sink,
        );
        let _ = crate::hwdiscovery::observe_virtio_mmio_audio_devices(
            &bus, &slot_irq, &dma, &mut sink, log_sink,
        );
        let _ = crate::hwdiscovery::observe_virtio_mmio_display_devices(
            &bus, &slot_irq, &dma, &mut sink, log_sink,
        );
    }

    // Every generic ECAM host the tree describes becomes the kernel's own,
    // each function behind a unit confining messages given a file of its own.
    let mut files = 0;
    if let Ok(fdt) = Fdt::new(dtb_bytes) {
        let intx =
            IntxOnTree(<tairix_arch_riscv64::platform::Riscv64Fdt as FdtPlatform>::from_tree(&fdt));
        match controller {
            Some(Ok(aia)) => {
                let mut planner = crate::riscv64_messages::discover(&fdt, &aia, sink.nodes());
                crate::pci_fdt::seed(
                    &fdt,
                    memory,
                    &PciPort,
                    &intx,
                    &mut planner,
                    &mut sink,
                    log_sink,
                );
                let nodes = planner.into_nodes();
                files = u32::try_from(nodes.len()).unwrap_or(0);
                crate::riscv64_messages::publish(nodes);
            }
            _ => crate::pci_fdt::seed(
                &fdt,
                memory,
                &PciPort,
                &intx,
                &mut crate::pci_fdt::NoMessages,
                &mut sink,
                log_sink,
            ),
        }
    }
    match controller {
        Some(Ok(aia)) => {
            crate::riscv64::irq::record(crate::riscv64::irq::Discovered::Aia { aia, files });
        }
        Some(Err((((base, len), sources), context))) => {
            crate::riscv64::irq::record(crate::riscv64::irq::Discovered::Plic {
                base,
                len,
                sources,
                context,
            });
        }
        None => {}
    }
    let host = crate::boot_display::virtio_gpu(&sink);
    let placement = crate::boot_display::place_console(&mut sink, host, None);
    (sink.into_vec(), placement)
}

/// One past the highest physical address the identity window every root the
/// kernel runs under maps, not merely the boot root's wider identity map.
fn identity_reach() -> u64 {
    (paging::KERNEL_IDENTITY_GIGAPAGES as u64) << 30
}

/// A mapping of the device registers at `[base, base + len)` that every root
/// carries: the identity window's below [`identity_reach`], else the direct
/// map's where the boot named them a window the kernel drives
/// (`tairix_arch_riscv64::fdt::kernel_register_windows`). The platform's
/// attributes decide their memory type either way; any other window fails
/// closed.
pub(crate) fn device_registers(base: u64, len: usize) -> Option<core::ptr::NonNull<u8>> {
    let len = u64::try_from(len).ok()?;
    let end = base.checked_add(len)?;
    let virt = if len != 0 && end <= identity_reach() {
        base
    } else if paging::KERNEL_DEVICES.covers(base, len) {
        paging::physmap_virt(base)
    } else {
        return None;
    };
    core::ptr::NonNull::new(core::ptr::with_exposed_provenance_mut(
        usize::try_from(virt).ok()?,
    ))
}

/// How a generic ECAM host reaches this port: its configuration region
/// through [`device_registers`], its INTx on the tree's controller, decoded as
/// the platform walk decodes every other device's.
struct PciPort;

/// A function's INTx on the tree's interrupt controller, decoded as the
/// platform walk decodes every other device's.
struct IntxOnTree(tairix_arch_riscv64::platform::Riscv64Fdt);

impl crate::pci_fdt::IntxLines for IntxOnTree {
    fn line(&self, spec: &tairix_fdt::pci::InterruptSpec) -> Option<u32> {
        if self.0.root_interrupt_controller() != Some(spec.parent) {
            return None;
        }
        self.0.line(spec.cells()).map(|line| line.line)
    }
}

impl crate::pci_fdt::FdtPort for PciPort {
    fn dma_convention(&self) -> tairix_abi::DmaCoherence {
        <tairix_arch_riscv64::platform::Riscv64Fdt as tairix_arch_api::fdtwalk::FdtPlatform>::DEFAULT_DMA_COHERENCE
    }

    fn registers(&self, base: u64, len: usize) -> Option<core::ptr::NonNull<u8>> {
        device_registers(base, len)
    }

    fn reach(&self) -> u64 {
        paging::KERNEL_DEVICES.reach()
    }
}

/// Round `value` up to the next multiple of `align` (a power of two).
fn align_up_u64(value: u64, align: u64) -> u64 {
    (value + align - 1) & !(align - 1)
}
