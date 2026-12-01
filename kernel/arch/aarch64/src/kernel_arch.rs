//! [`Aarch64Arch`] — the aarch64 implementation of the Arch HAL
//! ([`tairix_arch_api::SchedulerArch`]).
//!
//! Like x86_64 and riscv64, the aarch64 port is a pure Arch HAL
//! implementation: it implements [`SchedulerArch`]
//! and exposes the monotonic clock and a CPU-park primitive, but it does
//! **not** name `kernel/core` or implement its `KernelArch` super-trait.
//! The downstream boot consumer wraps [`Aarch64Arch`] in a local
//! `KernelArch` type (orphan rules) and hands it to
//! `kernel_core::kernel_main`.
//!
//! # Clock
//!
//! The monotonic clock reads the architectural physical counter
//! `CNTPCT_EL0`; [`Aarch64Arch::monotonic_ns`] converts those ticks to
//! nanoseconds using the counter frequency `CNTFRQ_EL0` reports (passed
//! to the constructor), so the conversion factor and the tick source
//! share one frequency (no parallel measurement).
//!
//! # Inter-processor interrupts
//!
//! [`SchedulerArch::send_ipi`] raises a GICv2 software-generated
//! interrupt (SGI) on the target CPU through [`crate::gic`]. Sending to
//! the calling CPU is permitted (a self-reschedule). The boot/timer
//! slice runs a single CPU; the host build records the request in an
//! in-memory ledger so unit tests can assert preemption was requested.
//!
//! # Host testability
//!
//! The struct and its trait wiring build on the host so the unit tests
//! run under `cargo test`. The instruction-level primitives are gated:
//! the aarch64 build reads `CNTPCT_EL0` and parks on `wfi`, and the host
//! build substitutes a monotonic atomic counter *solely* so the host
//! tests can exercise the ns conversion (no fake
//! primitives in production).

use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use tairix_arch_api::{
    CoreClass, CpuId, CpuMask, CrossCpuTlbShootdown, SchedulerArch, SecondaryBringup, SmpError,
};

use crate::fdt::PsciMethod;

/// Sentinel stored in an [`Aarch64ArchStorage::cpu_to_mpidr`] slot that
/// no CPU maps to — the encoded `None` (an unmapped
/// slot is unambiguously absent, never a guessed affinity).
///
/// A real `MPIDR_EL1` affinity can never be `u64::MAX`: bits `[63:40]`
/// are `RES0` (Arm ARM, `MPIDR_EL1`), so an all-ones value never
/// collides with a populated entry.
const NO_MPIDR: u64 = u64::MAX;

fn cpu_count_from_len(len: usize) -> Option<u32> {
    u32::try_from(len).ok()
}

/// Caller-owned, `&'static` per-CPU backing for an [`Aarch64Arch`]
/// handle (per-CPU bookkeeping is sized by the
/// caller from discovered hardware, never a fixed `const` ceiling baked
/// into the arch crate).
///
/// The const parameter `N` is the number of logical-CPU slots the
/// constructing caller sizes for its machine: a single-CPU boot path or
/// vertical uses `Aarch64ArchStorage<1>`, a two-core vertical
/// `Aarch64ArchStorage<2>`, and a multi-core boot path sizes `N` from the
/// device-tree CPU count. The arch crate stays allocator-free (watch-out — no `alloc` in a bare-metal arch crate, which would
/// force a heap into every freestanding bin linking it), so the caller
/// provides the storage as a `static` (allocator-free bins) or a leaked
/// allocation (allocator-having callers); [`Aarch64Arch`] borrows it as
/// `&'static` slices.
#[derive(Debug)]
pub struct Aarch64ArchStorage<const N: usize> {
    /// Forward map: dense `CpuId` index → `MPIDR_EL1` affinity,
    /// `NO_MPIDR` for an unpopulated slot. Written once by the
    /// constructor through the shared `&'static` borrow (atomically, so
    /// no `&'static mut` is needed) and read-only thereafter.
    cpu_to_mpidr: [AtomicU64; N],

    /// Host-only IPI accounting — incremented on every `send_ipi` with
    /// an in-range target. Bare-metal builds never touch it.
    #[cfg_attr(all(target_arch = "aarch64", target_os = "none"), allow(dead_code))]
    host_ipi_count: [AtomicU64; N],

    /// Static [`CoreClass`] of each CPU, indexed by dense [`CpuId`].
    /// Initialised to [`CoreClass::Performance`] (a homogeneous machine);
    /// [`Aarch64Arch::classify_from_fdt`] rewrites it from the device
    /// tree's per-core `capacity-dmips-mhz` ratings at boot.
    core_classes: [AtomicU8; N],
}

impl<const N: usize> Aarch64ArchStorage<N> {
    /// A backing in which every map slot is the `NO_MPIDR` unmapped
    /// sentinel, every IPI counter is `0`, and every core defaults to
    /// [`CoreClass::Performance`]. `const` so the allocator-free bins can
    /// place it in a `static`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cpu_to_mpidr: [const { AtomicU64::new(NO_MPIDR) }; N],
            host_ipi_count: [const { AtomicU64::new(0) }; N],
            core_classes: [const { AtomicU8::new(CoreClass::Performance.as_u8()) }; N],
        }
    }
}

impl<const N: usize> Default for Aarch64ArchStorage<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// aarch64 architecture handle the downstream boot consumer wraps for
/// `kernel_core::kernel_main`.
///
/// Stable for the lifetime of the kernel image. The host-only counters
/// exist solely for deterministic unit tests, mirroring `X86_64Arch` and
/// `RiscvArch`.
///
/// The per-CPU bookkeeping is borrowed from a caller-provided
/// [`Aarch64ArchStorage`], so the handle itself holds
/// no fixed-size array and imposes no compile-time CPU ceiling.
#[derive(Debug)]
pub struct Aarch64Arch {
    boot_cpu: CpuId,
    timer_hz: u64,

    /// Forward map: dense `CpuId` index → `MPIDR_EL1` affinity of that
    /// CPU, `NO_MPIDR` for unpopulated slots. Borrowed from the
    /// caller's [`Aarch64ArchStorage`]; its length is the caller's CPU
    /// count. [`SchedulerArch::current_cpu`] reverse-maps the running
    /// core's affinity through it, and the SMP launcher forward-maps a
    /// dense id to the MPIDR PSCI `CPU_ON` addresses.
    cpu_to_mpidr: &'static [AtomicU64],

    /// Host-only IPI accounting — incremented on every `send_ipi` with
    /// an in-range target. Bare-metal builds never touch it.
    #[cfg_attr(all(target_arch = "aarch64", target_os = "none"), allow(dead_code))]
    host_ipi_count: &'static [AtomicU64],

    /// Host-only stray-IPI counter for out-of-range targets.
    #[cfg_attr(all(target_arch = "aarch64", target_os = "none"), allow(dead_code))]
    host_stray_ipi: AtomicU64,

    /// Static [`CoreClass`] of each CPU, indexed by dense [`CpuId`].
    /// Borrowed from the caller's [`Aarch64ArchStorage`].
    ///
    /// Initialised to [`CoreClass::Performance`] (a homogeneous machine).
    /// [`Self::classify_from_fdt`] rewrites the table from the device
    /// tree's per-core `capacity-dmips-mhz` ratings at boot, and the
    /// scheduler reads it through the [`SchedulerArch::core_class`]
    /// override so it can place background work on the efficiency cores of
    /// a `big.LITTLE` part (static per-CPU identity
    /// discovered by the arch port).
    core_classes: &'static [AtomicU8],

    /// How the [`SecondaryBringup`] path starts a parked secondary,
    /// discovered from the device tree and installed via
    /// [`Self::with_secondary_start`]. `None` on a single-core /
    /// headless handle that never starts a secondary; starting one then
    /// fails closed with [`SmpError::NotReady`].
    secondary_start: Option<SecondaryStart>,
}

/// The board-declared mechanism that releases a parked secondary CPU,
/// discovered from the firmware device tree — never assumed.
///
/// * A tree with a `/psci` node starts secondaries through the PSCI
///   `CPU_ON` firmware call over the declared conduit.
/// * A tree whose `cpu@*` nodes declare `enable-method = "spin-table"`
///   (the Raspberry Pi 4's stock firmware) releases each parked core by
///   writing the entry address to that core's `cpu-release-addr` word
///   and signalling an event.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum SecondaryStart {
    /// PSCI `CPU_ON` over the `/psci`-declared conduit.
    Psci(PsciMethod),
    /// Devicetree spin-table release.
    SpinTable {
        /// Per-dense-CPU release-word physical addresses, indexed by
        /// [`CpuId`] (slot 0, the boot CPU, carries `0`). A `0` entry
        /// means the tree declared no release word for that CPU; a
        /// start request for it is refused (fail closed).
        release_addrs: &'static [u64],
    },
}

impl Aarch64Arch {
    /// Construct a single-CPU handle for `boot_cpu` running on a CPU
    /// whose physical counter advances at `timer_hz` ticks per second
    /// (the value `CNTFRQ_EL0` reports).
    ///
    /// `timer_hz` must be non-zero; the boot pipeline reads it from
    /// `CNTFRQ_EL0` (see `read_cntfrq`) and refuses to boot when it is
    /// zero, so [`Self::monotonic_ns`] never divides by zero.
    ///
    /// The per-CPU bookkeeping is borrowed from the caller-provided
    /// `storage`; a single-CPU caller sizes it
    /// `Aarch64ArchStorage<1>`. Maps `boot_cpu` to an affinity of the
    /// same numeric value (the boot/timer slice runs the boot core);
    /// [`Self::with_cpus`] registers a full multi-core map.
    #[must_use]
    pub fn new<const N: usize>(
        storage: &'static Aarch64ArchStorage<N>,
        boot_cpu: CpuId,
        timer_hz: u64,
    ) -> Self {
        let this = Self::from_storage(boot_cpu, timer_hz, storage);
        // A slot beyond the caller's `N` cannot be mapped; the handle
        // then simply has no entry for `boot_cpu` — fail closed, never
        // panic.
        this.store_mpidr(boot_cpu, u64::from(boot_cpu));
        this
    }

    /// Construct a multi-core handle from a dense `CpuId` → `MPIDR_EL1`
    /// affinity slice (`mpidrs[cpu] == affinity`).
    ///
    /// Entries beyond the caller's storage capacity `N` are ignored — the
    /// caller sizes `N` to its discovered core count.
    /// `boot_cpu` names the dense id of the boot core.
    #[must_use]
    pub fn with_cpus<const N: usize>(
        storage: &'static Aarch64ArchStorage<N>,
        boot_cpu: CpuId,
        timer_hz: u64,
        mpidrs: &[u64],
    ) -> Self {
        let this = Self::from_storage(boot_cpu, timer_hz, storage);
        for (cpu, &mpidr) in mpidrs.iter().enumerate() {
            if let Ok(cpu) = CpuId::try_from(cpu) {
                this.store_mpidr(cpu, mpidr);
            }
        }
        this
    }

    fn from_storage<const N: usize>(
        boot_cpu: CpuId,
        timer_hz: u64,
        storage: &'static Aarch64ArchStorage<N>,
    ) -> Self {
        Self {
            boot_cpu,
            timer_hz,
            cpu_to_mpidr: &storage.cpu_to_mpidr,
            host_ipi_count: &storage.host_ipi_count,
            host_stray_ipi: AtomicU64::new(0),
            core_classes: &storage.core_classes,
            secondary_start: None,
        }
    }

    /// Construct a multi-core handle over caller-leaked per-CPU slices,
    /// one slot per dense CPU id — the runtime-sized twin of
    /// [`Self::with_cpus`] for an allocator-having boot path that sizes
    /// its backing to the *discovered* core count instead of a
    /// compile-time `N`.
    ///
    /// Every slot is initialised here: `mpidrs[cpu]` populates the
    /// affinity map, the IPI counters are zeroed, and every core class
    /// defaults to [`CoreClass::Performance`] until
    /// [`Self::classify_from_fdt`] rewrites it. Returns `None` (fail
    /// closed) when the slice lengths disagree with each other or with
    /// `mpidrs`, when no CPU is described, or when `boot_cpu` lies
    /// outside the map.
    #[must_use]
    pub fn with_cpu_slices(
        cpu_to_mpidr: &'static [AtomicU64],
        host_ipi_count: &'static [AtomicU64],
        core_classes: &'static [AtomicU8],
        boot_cpu: CpuId,
        timer_hz: u64,
        mpidrs: &[u64],
    ) -> Option<Self> {
        let count = mpidrs.len();
        if count == 0
            || cpu_count_from_len(count).is_none()
            || cpu_to_mpidr.len() != count
            || host_ipi_count.len() != count
            || core_classes.len() != count
            || (boot_cpu as usize) >= count
        {
            return None;
        }
        for (slot, &mpidr) in cpu_to_mpidr.iter().zip(mpidrs) {
            slot.store(mpidr, Ordering::Relaxed);
        }
        for counter in host_ipi_count {
            counter.store(0, Ordering::Relaxed);
        }
        for class in core_classes {
            class.store(CoreClass::Performance.as_u8(), Ordering::Relaxed);
        }
        Some(Self {
            boot_cpu,
            timer_hz,
            cpu_to_mpidr,
            host_ipi_count,
            host_stray_ipi: AtomicU64::new(0),
            core_classes,
            secondary_start: None,
        })
    }

    /// The number of dense CPU slots this handle's affinity map covers —
    /// the discovered core count when the handle was built with
    /// [`Self::with_cpus`] / [`Self::with_cpu_slices`] over an
    /// exactly-sized backing (a single-CPU handle reports `1`).
    #[must_use]
    pub fn cpu_count(&self) -> u32 {
        cpu_count_from_len(self.cpu_to_mpidr.len()).unwrap_or(0)
    }

    /// Populate dense `cpu`'s map slot with `mpidr`. An out-of-range
    /// `cpu` (beyond the caller-sized capacity) is silently ignored, so a
    /// sparse or undersized storage cannot corrupt memory (fail closed). Called only at construction.
    fn store_mpidr(&self, cpu: CpuId, mpidr: u64) {
        if let Some(slot) = usize::try_from(cpu)
            .ok()
            .and_then(|idx| self.cpu_to_mpidr.get(idx))
        {
            slot.store(mpidr, Ordering::Relaxed);
        }
    }

    /// Install the secondary-start mechanism the [`SecondaryBringup`]
    /// path releases parked cores through, returning the updated handle
    /// (a builder so the existing constructors keep their signatures).
    ///
    /// The downstream boot consumer discovers the mechanism from the
    /// device tree once on the boot core — the `/psci` conduit
    /// (`crate::fdt::psci_method`) or the per-CPU spin-table release
    /// words (`tairix_fdt::CpuNode::spin_table_release`) — and installs
    /// it here before bringing secondaries up.
    #[must_use]
    pub fn with_secondary_start(mut self, start: SecondaryStart) -> Self {
        self.secondary_start = Some(start);
        self
    }

    /// The start mechanism installed via [`Self::with_secondary_start`],
    /// or `None` on a handle that never starts a secondary.
    #[must_use]
    pub const fn secondary_start(&self) -> Option<SecondaryStart> {
        self.secondary_start
    }

    /// Record the [`CoreClass`] discovered for dense `cpu`.
    ///
    /// An out-of-range `cpu` is ignored — the table is bounded to the
    /// caller-sized [`Aarch64ArchStorage`] length, so a stray call cannot
    /// corrupt memory (fail-closed). Mirrors
    /// `X86_64Arch::record_core_class`.
    pub fn record_core_class(&self, cpu: CpuId, class: CoreClass) {
        if let Some(slot) = usize::try_from(cpu)
            .ok()
            .and_then(|idx| self.core_classes.get(idx))
        {
            slot.store(class.as_u8(), Ordering::Relaxed);
        }
    }

    /// Discover the per-CPU [`CoreClass`] table from the device tree.
    ///
    /// Walks every `/cpus/cpu@*` node (via [`tairix_fdt::Fdt::each_cpu`]),
    /// maps each node's `reg` (its `MPIDR_EL1` affinity) to a dense
    /// [`CpuId`] through this handle's affinity map, and classifies each
    /// core's `capacity-dmips-mhz` rating against the peak rating with
    /// [`crate::hetcore::class_for_capacity`]. A malformed tree, or a
    /// CPU node whose affinity is not in the map, leaves that core at the
    /// [`CoreClass::Performance`] default rather than guessing
    /// (fail conservative). The downstream boot
    /// consumer calls this once on the boot core after building the
    /// affinity map.
    ///
    /// Two device-tree passes (find the peak, then classify) carry no
    /// fixed-size buffer, so the classification scales to the caller's
    /// storage length rather than a fixed
    /// compile-time CPU ceiling.
    pub fn classify_from_fdt(&self, fdt: &crate::fdt::Fdt<'_>) {
        // Reset to the homogeneous default so a re-classification leaves
        // no stale efficiency class behind (idempotent).
        for slot in self.core_classes {
            slot.store(CoreClass::Performance.as_u8(), Ordering::Relaxed);
        }
        // Pass 1: the peak capacity over every CPU node whose affinity
        // maps to an in-range dense id. A malformed tree yields no peak
        // (the homogeneous default).
        let mut peak: Option<u64> = None;
        let _ = fdt.each_cpu(|cpu| {
            if let (Some(cap), Some(_)) = (cpu.capacity, self.cpu_for_mpidr(cpu.reg)) {
                peak = Some(peak.map_or(cap, |p| p.max(cap)));
            }
        });
        // Pass 2: a core rated strictly below the peak is an efficiency
        // core; a peak-rated or unrated core stays the performance
        // default already stored above.
        let _ = fdt.each_cpu(|node| {
            if let Some(cpu) = self.cpu_for_mpidr(node.reg) {
                if crate::hetcore::class_for_capacity(node.capacity, peak).is_efficiency() {
                    self.record_core_class(cpu, CoreClass::Efficiency);
                }
            }
        });
    }

    /// `MPIDR_EL1` affinity mapped to dense `cpu`, or `None` for an
    /// unpopulated slot. The SMP launcher hands this to PSCI `CPU_ON`.
    #[must_use]
    pub fn mpidr_of(&self, cpu: CpuId) -> Option<u64> {
        let idx = usize::try_from(cpu).ok()?;
        match self.cpu_to_mpidr.get(idx)?.load(Ordering::Relaxed) {
            NO_MPIDR => None,
            raw => Some(raw),
        }
    }

    /// Dense `CpuId` whose mapped affinity is `mpidr`, or `None` if no
    /// CPU maps to it.
    #[must_use]
    pub fn cpu_for_mpidr(&self, mpidr: u64) -> Option<CpuId> {
        // The all-ones sentinel (`NO_MPIDR`) is never a real affinity
        // (MPIDR_EL1[63:40] are RES0), so it matches no populated slot.
        if mpidr == NO_MPIDR {
            return None;
        }
        self.cpu_to_mpidr
            .iter()
            .position(|slot| slot.load(Ordering::Relaxed) == mpidr)
            .and_then(|cpu| u32::try_from(cpu).ok())
    }

    /// The counter frequency this handle converts against.
    #[must_use]
    pub const fn timer_hz(&self) -> u64 {
        self.timer_hz
    }

    /// Host-test accessor: total IPIs dispatched to `target`.
    #[must_use]
    #[cfg(any(test, not(target_os = "none")))]
    pub fn host_ipi_count(&self, target: CpuId) -> u64 {
        usize::try_from(target)
            .ok()
            .and_then(|idx| self.host_ipi_count.get(idx))
            .map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// Host-test accessor: IPIs whose target was out of range.
    #[must_use]
    #[cfg(any(test, not(target_os = "none")))]
    pub fn host_stray_ipi_count(&self) -> u64 {
        self.host_stray_ipi.load(Ordering::Relaxed)
    }

    /// Monotonic nanoseconds since the physical counter's epoch.
    ///
    /// Reads `CNTPCT_EL0` and converts ticks to nanoseconds against this
    /// handle's `timer_hz`, so the tick source and the conversion factor
    /// share one frequency. The downstream
    /// `KernelArch` wrapper forwards `monotonic_ns` here.
    #[must_use]
    pub fn monotonic_ns(&self) -> u64 {
        self.ticks_to_ns(read_cntpct())
    }

    /// Convert a `CNTPCT_EL0` tick span into nanoseconds against this
    /// handle's `timer_hz` — the same frequency [`Self::monotonic_ns`]
    /// converts through (one conversion definition, shared with the
    /// riscv64 port via `tairix_arch_api::ticks_to_ns`). The downstream
    /// `KernelArch` wrapper forwards its `ticks_to_ns` here so the
    /// scheduler's per-task tick accounting reads in real time.
    #[must_use]
    pub fn ticks_to_ns(&self, ticks: u64) -> u64 {
        tairix_arch_api::ticks_to_ns(ticks, self.timer_hz)
    }
}

impl SchedulerArch for Aarch64Arch {
    fn current_cpu(&self) -> CpuId {
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        {
            // The bring-up path publishes the validated dense identity in
            // this CPU's Arch HAL per-CPU word before enabling scheduling or
            // interrupts. Reject an out-of-range word rather than indexing a
            // discovered-sized table with invented identity.
            let cpu = crate::smp::current_cpu_index();
            usize::try_from(cpu)
                .ok()
                .filter(|&index| index < self.cpu_to_mpidr.len())
                .map_or(self.boot_cpu, |_| cpu)
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
        {
            self.boot_cpu
        }
    }

    fn ticks_now(&self) -> u64 {
        read_cntpct()
    }

    fn quantum_ticks(&self) -> u64 {
        crate::preempt::ONE_SHOTS.interval_ticks(self.current_cpu())
    }

    fn core_class(&self, cpu: CpuId) -> CoreClass {
        // Out-of-range CPUs report the safe homogeneous default per the
        // Arch HAL contract; a stored byte is always a valid encoding
        // because `record_core_class` only writes `CoreClass::as_u8`.
        usize::try_from(cpu)
            .ok()
            .and_then(|idx| self.core_classes.get(idx))
            .map_or(CoreClass::Performance, |slot| {
                CoreClass::from_u8(slot.load(Ordering::Relaxed)).unwrap_or(CoreClass::Performance)
            })
    }

    fn send_ipi(&self, target: CpuId) {
        // Bound by the caller-sized CPU count, not a fixed ceiling. An out-of-range target is dropped rather
        // than panicking — `send_ipi` is best-effort, and strays are
        // recorded for host tests.
        if usize::try_from(target).map_or(true, |i| i >= self.cpu_to_mpidr.len()) {
            #[cfg(any(test, not(target_os = "none")))]
            self.host_stray_ipi.fetch_add(1, Ordering::Relaxed);
            return;
        }

        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        {
            // A CPU that has not brought its interface up cannot take the
            // IPI, and runs nothing an IPI would reschedule.
            let _ = crate::gic::send_sgi(target);
        }

        #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
        {
            // The range check above proved the index is in the
            // same-length ledger; `get` keeps the access total.
            if let Some(counter) = usize::try_from(target)
                .ok()
                .and_then(|idx| self.host_ipi_count.get(idx))
            {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn set_preemption(&self, armed: bool) {
        // Tickless preemption: the scheduler decided
        // whether the calling CPU has a competitor to bound the running
        // task for. `armed` records the running task's quantum deadline
        // (now + the per-CPU interval recorded by `init_local_preempt`, the
        // single stored copy); `!armed` clears it. The deadline
        // combiner then programs the single EL1 generic-timer one-shot to
        // the *earlier* of this quantum and any pending blocking-wait
        // wakeup ([`Self::set_wakeup`]), so neither suppresses the other.
        // Off the freestanding target there is no generic timer, so the
        // arming is inert (the recorded deadline is still bookkept).
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        {
            let cpu = self.current_cpu();
            let deadline = if armed {
                let quantum = crate::preempt::ONE_SHOTS.interval_ticks(cpu);
                Some(read_cntpct().wrapping_add(quantum.max(1)))
            } else {
                None
            };
            crate::preempt::ONE_SHOTS.record_quantum(cpu, deadline);
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
        {
            let _ = armed;
        }
    }

    fn set_wakeup(&self, deadline_ns: Option<u64>) {
        // The timed half of the tickless one-shot: a
        // blocking wait with a finite timeout records its soonest waiter
        // deadline here so the parked waiter is woken on time even when the
        // CPU has no runnable task to preempt. Convert the absolute
        // monotonic-ns deadline to an absolute `CNTPCT_EL0` tick against
        // this handle's `timer_hz` (the same frequency `monotonic_ns`
        // converts the other way), then record it; the combiner arms
        // the one-shot to the earlier of this wakeup and any quantum. Off
        // the freestanding target the arming is inert.
        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        {
            let cpu = self.current_cpu();
            let deadline =
                deadline_ns.map(|ns| tairix_arch_api::wakeup::ns_to_ticks(ns, self.timer_hz));
            crate::preempt::ONE_SHOTS.record_wakeup(cpu, deadline);
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
        {
            let _ = deadline_ns;
        }
    }
}

impl CrossCpuTlbShootdown for Aarch64Arch {
    fn shootdown_page(&self, vaddr: u64) {
        // aarch64 needs no IPI or software acknowledge: `tlbi vaae1is`
        // is the *inner-shareable broadcast* invalidation, so the same
        // instruction the local flush issues already reaches every PE in
        // the domain. Both paths funnel through the one shared sequence; the `dsb ish` + `isb` inside it provide the
        // ordering the cross-CPU contract requires.
        crate::paging::invalidate_page_inner_shareable(vaddr);
    }

    fn shootdown_range(&self, start_vaddr: u64, page_count: usize) {
        // The broadcast is per page either way, so the range form's win is
        // one barrier pair for the whole run instead of one per page.
        crate::paging::invalidate_range_inner_shareable(start_vaddr, page_count);
    }

    fn shootdown_user_range(&self, cpus: CpuMask<'_>, start_vaddr: u64, page_count: usize) {
        // The space's own flush is `tlbi vaae1is`, which already reached
        // every PE in the inner-shareable domain.
        let _ = (cpus, start_vaddr, page_count);
    }
}

impl SecondaryBringup for Aarch64Arch {
    unsafe fn start_secondary(&self, cpu: CpuId) -> Result<(), SmpError> {
        // Fail closed before any platform action: the boot core is
        // already running, and an unmapped dense id has no `MPIDR` to
        // power on or release word to write.
        if cpu == self.boot_cpu {
            return Err(SmpError::InvalidCpu);
        }
        let Some(mpidr) = self.mpidr_of(cpu) else {
            return Err(SmpError::InvalidCpu);
        };
        // Bring-up needs the board-declared start mechanism; a handle
        // without one (single-core / headless, or a tree that declared
        // neither PSCI nor a spin-table) cannot start a secondary.
        let Some(start) = self.secondary_start else {
            return Err(SmpError::NotReady);
        };

        #[cfg(all(target_arch = "aarch64", target_os = "none"))]
        {
            let asked = self.monotonic_ns();
            let out_of_time = || {
                self.monotonic_ns().saturating_sub(asked)
                    >= tairix_arch_api::smp::START_ANSWER_BUDGET_NS
            };
            let started = match start {
                // SAFETY: the caller of this HAL method guarantees `.bss`
                // is zeroed (clear secondary-stack pool), the secondary
                // entry is installed, and `mpidr` names a real, parked
                // core distinct from the caller — exactly the contract of
                // `crate::smp::start_secondary` /
                // `crate::smp::start_secondary_spintable`. `cpu` was
                // range-checked via `mpidr_of`.
                SecondaryStart::Psci(method) => unsafe {
                    crate::smp::start_secondary(method, cpu, mpidr, out_of_time)
                },
                SecondaryStart::SpinTable { release_addrs } => {
                    let release = release_addrs
                        .get(cpu as usize)
                        .copied()
                        .filter(|&addr| addr != 0);
                    let Some(release) = release else {
                        // The tree declared no release word for this CPU:
                        // it is not a startable secondary (fail closed).
                        return Err(SmpError::InvalidCpu);
                    };
                    // SAFETY: as above; `release` is the firmware's own
                    // declared release word for this CPU's spin loop, and
                    // `mpidr` is this core's masked affinity — the value
                    // the park loop gate compares against so only this
                    // core (not every parked secondary) proceeds.
                    unsafe {
                        crate::smp::start_secondary_spintable(cpu, release, mpidr, out_of_time)
                    }
                }
            };
            started.map_err(SmpError::from)
        }
        #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
        {
            // Host: there is no PSCI firmware to call and no parked core
            // polling a release word. Mirror the bare-metal preconditions
            // so the observable contract holds — refuse when no secondary
            // entry is installed, or when a spin-table start names a CPU
            // with no release word, otherwise report the (range-checked)
            // request as accepted. The real release is proven by the QEMU
            // verticals and the on-metal bring-up.
            let _ = mpidr;
            if let SecondaryStart::SpinTable { release_addrs } = start {
                if release_addrs
                    .get(cpu as usize)
                    .copied()
                    .as_ref()
                    .is_none_or(|&addr| addr == 0)
                {
                    return Err(SmpError::InvalidCpu);
                }
            }
            if crate::smp::secondary_entry_addr() == 0 {
                return Err(SmpError::NotReady);
            }
            Ok(())
        }
    }
}

/// Read the architectural physical counter `CNTPCT_EL0` (the monotonic
/// tick source on the `virt` board).
///
/// Exposed (alongside the already-public [`read_cntfrq`]) so the in-kernel
/// driver bring-up can bracket a phase and report the *counter-measured*
/// elapsed span — the measurement that, against an external wall clock,
/// localises an over-long settle to a timer-rate mismatch versus a genuine
/// spin (measure, don't guess). It reads one
/// architectural register with no side effects and grants no authority.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[must_use]
pub fn read_cntpct() -> u64 {
    let ticks: u64;
    // SAFETY: `CNTPCT_EL0` is the unprivileged physical counter; reading
    // it has no side effects and is accessible at EL1 (and at EL0/EL1
    // after `boot.s` enables `CNTHCTL_EL2.EL1PCTEN` when entered at EL2).
    unsafe {
        core::arch::asm!("mrs {}, CNTPCT_EL0", out(reg) ticks, options(nomem, nostack, preserves_flags));
    }
    ticks
}

/// Host substitute for `CNTPCT_EL0`: a strictly increasing counter so
/// the unit tests observe a monotonic clock. Never linked into a kernel
/// image (the bare-metal aarch64 build uses the `mrs` reader above).
///
/// Gated on "not bare-metal aarch64" rather than "not aarch64" so a
/// hosted aarch64 development machine (e.g. an Apple-silicon or ARM
/// Linux host running `cargo test`) also uses this deterministic
/// substitute instead of the real `CNTPCT_EL0`, whose coarse tick can
/// read identically across two adjacent calls. Mirrors the gating in
/// the x86_64 and riscv64 backends.
#[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
#[must_use]
pub fn read_cntpct() -> u64 {
    use core::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed) + 1
}

/// Read the counter frequency `CNTFRQ_EL0` reports (Hz). On the `virt`
/// board QEMU programs this to the host timer frequency.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[must_use]
pub fn read_cntfrq() -> u64 {
    let hz: u64;
    // SAFETY: `CNTFRQ_EL0` is readable at EL1; the read has no side
    // effects.
    unsafe {
        core::arch::asm!("mrs {}, CNTFRQ_EL0", out(reg) hz, options(nomem, nostack, preserves_flags));
    }
    hz
}

/// The generic-timer frequency (Hz) to drive preemption with, honouring
/// the board's device tree: the `/timer` `clock-frequency` override when
/// the firmware tree declares one ([`crate::fdt::timer_clock_frequency`]),
/// otherwise the `CNTFRQ_EL0` register ([`read_cntfrq`]).
///
/// This is the boot path's single source of the counter rate
/// (`plans/PI.md` P4): the Raspberry Pi 4's 54 MHz crystal and the QEMU
/// `virt` board's host-derived rate both flow through here without a
/// `cfg(board)` fork. The selection logic is
/// the host-tested pure [`crate::fdt::effective_timer_hz`]; only the
/// register read is target-gated.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[must_use]
pub fn timer_frequency_hz(fdt: &crate::fdt::Fdt<'_>) -> u64 {
    crate::fdt::effective_timer_hz(crate::fdt::timer_clock_frequency(fdt), read_cntfrq())
}

/// Busy-wait at least `us` microseconds against the architectural
/// physical counter `CNTPCT_EL0`.
///
/// The timed-wait primitive the in-kernel driver bring-up needs
/// (`plans/PI.md` P10 — e.g. the BCM2711 PCIe root complex's reset/
/// link-training settle delays). It spins on `CNTPCT_EL0` measured
/// against `CNTFRQ_EL0` rather than estimating cycle counts, so it is
/// correct at any core/timer frequency (measured, not
/// guessed). A zero counter frequency (no usable timer) returns at once
/// rather than spinning forever; this fails *open* on the cosmetic delay
/// only — the bring-up's own progress waits stay bounded and fail closed.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn busy_delay_us(us: u32) {
    let freq = read_cntfrq();
    if freq == 0 {
        return;
    }
    // ticks = us * freq / 1_000_000, saturating so a large request cannot
    // overflow the multiply (it simply waits the saturated span).
    let ticks = u64::from(us).saturating_mul(freq) / 1_000_000;
    let start = read_cntpct();
    while read_cntpct().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

/// Host stub for [`busy_delay_us`]: a no-op, because wall-clock delays are
/// meaningless under `cargo test` (mirrors the host `read_cntpct`
/// substitute). Never linked into a kernel image.
#[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
pub fn busy_delay_us(_us: u32) {}

/// Clean+invalidate `[start, start + len)` from the data cache to the point
/// of coherency.
///
/// Post-MMU firmware/DMA exchanges use this before handing cacheable kernel
/// RAM to a device-side reader/writer, then again before the CPU consumes the
/// device's response. A zero-length range is a no-op.
pub fn clean_invalidate_dcache_range(start: usize, len: usize) {
    clean_invalidate_dcache_ranges(core::iter::once(start), len);
}

/// [`clean_invalidate_dcache_range`] over the `len` bytes at each of `starts`,
/// completed by one barrier: the lines' write-backs overlap instead of each
/// range waiting out its own.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn clean_invalidate_dcache_ranges(starts: impl IntoIterator<Item = usize>, len: usize) {
    if len == 0 {
        return;
    }
    let ctr: u64;
    // SAFETY: reading the cache-type register is always permitted at EL1 and
    // has no side effects.
    unsafe {
        core::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
    }
    let line = crate::paging::dcache_line_bytes(ctr);
    for start in starts {
        let end = start.saturating_add(len);
        let mut addr = start & !(line - 1);
        while addr < end {
            // SAFETY: `dc civac` performs cache maintenance for the line
            // containing `addr`; it modifies no memory contents and the
            // caller supplied kernel-owned ranges.
            unsafe {
                core::arch::asm!("dc civac, {0}", in(reg) addr, options(nostack, preserves_flags));
            }
            addr += line;
        }
    }
    // SAFETY: barrier-only instruction completing the maintenance before the
    // firmware/device observes or the CPU re-reads the ranges.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

/// Host-test twin of [`clean_invalidate_dcache_ranges`].
#[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
pub fn clean_invalidate_dcache_ranges(_starts: impl IntoIterator<Item = usize>, _len: usize) {}

/// Make freshly-written bytes in `[start, start + len)` visible to
/// instruction fetch — the "ensure the visibility of updates to
/// instructions" sequence (ARM ARM B2.4.4).
///
/// The process loader writes a program's code pages through the *cacheable*
/// direct map (`kernel/mem` `build_process_image`), leaving them in the data
/// cache. The Cortex-A72's instruction cache is **not** coherent with those
/// data-side writes, so without this the PE can fetch stale instruction-cache
/// lines (or memory that has not reached the point of unification) for the new
/// code and take an EC=0 "unknown/unallocated instruction" abort on perfectly
/// valid code — the metal-only, per-frame-nondeterministic driver wedge this
/// exists to prevent. (An I/O- and I-cache-coherent target never needs it,
/// which is why the coherent `DirectPhysMap` wires a no-op instead.)
///
/// The sequence: clean each data-cache line in range to the point of
/// unification (`dc cvau`), a `dsb ish` so those cleans complete, invalidate
/// the instruction cache to the `PoU`, a second `dsb ish`, and an `isb` so the
/// PE re-fetches. A physically indexed instruction cache is invalidated line by
/// line through the direct-map alias (`ic ivau`); a virtually indexed one may
/// hold the user mapping's alias at an index the direct-map address does not
/// name, so it is invalidated whole on every CPU (`ic ialluis`,
/// [`crate::paging::icache_is_pipt`]). Stepping is by each cache's own minimum
/// line ([`crate::paging::dcache_line_bytes`] /
/// [`crate::paging::icache_line_bytes`]), since they can differ. A zero-length
/// range is a no-op.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub fn sync_instruction_cache_range(start: usize, len: usize) {
    if len == 0 {
        return;
    }
    let ctr: u64;
    // SAFETY: reading the cache-type register is always permitted at EL1 and
    // has no side effects.
    unsafe {
        core::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
    }
    let dline = crate::paging::dcache_line_bytes(ctr);
    let iline = crate::paging::icache_line_bytes(ctr);
    let end = start.saturating_add(len);
    // Clean the data cache to the PoU so the writes reach the level the
    // instruction fetch reads from.
    let mut addr = start & !(dline - 1);
    while addr < end {
        // SAFETY: `dc cvau` cleans the data-cache line containing `addr` to
        // the PoU; it changes no memory contents and the caller supplied a
        // kernel-owned range.
        unsafe {
            core::arch::asm!("dc cvau, {0}", in(reg) addr, options(nostack, preserves_flags));
        }
        addr += dline;
    }
    // SAFETY: barrier-only — the cleans must complete before the I-cache
    // invalidations below.
    unsafe {
        core::arch::asm!("dsb ish", options(nostack, preserves_flags));
    }
    if crate::paging::icache_is_pipt(ctr) {
        let mut addr = start & !(iline - 1);
        while addr < end {
            // SAFETY: `ic ivau` invalidates the instruction-cache line for the
            // PA that `addr` resolves to, to the PoU; it changes no memory
            // contents.
            unsafe {
                core::arch::asm!("ic ivau, {0}", in(reg) addr, options(nostack, preserves_flags));
            }
            addr += iline;
        }
    } else {
        // SAFETY: `ic ialluis` invalidates every instruction-cache line of
        // every PE in the Inner Shareable domain to the PoU; it changes no
        // memory contents.
        unsafe {
            core::arch::asm!("ic ialluis", options(nostack, preserves_flags));
        }
    }
    // SAFETY: barrier + context-synchronisation so the invalidations complete
    // and the PE discards any prefetched stale instructions before fetching
    // the new code.
    unsafe {
        core::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}

/// Host-test twin of [`sync_instruction_cache_range`].
#[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
pub fn sync_instruction_cache_range(_start: usize, _len: usize) {}

/// Milliseconds derived from the architectural physical counter, for the
/// per-line log timestamp the serial sink prefixes (`[<secs>.<millis>]`).
///
/// The epoch is the counter's own (firmware-seeded) zero, left
/// unspecified; only *differences* between two timestamps are meaningful,
/// which is exactly what a serial capture needs to read off the real wall
/// time spent between two log lines (measure,
/// don't guess). It scales `CNTPCT_EL0` by the rate `CNTFRQ_EL0` reports —
/// the same counter and rate [`busy_delay_us`] spins against — so a gap a
/// capture shows between two lines is the same wall time those lines'
/// work actually took. A zero `CNTFRQ_EL0` (no usable timer) reports `0`
/// rather than dividing by it.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
#[must_use]
pub fn uptime_ms() -> u64 {
    read_cntpct()
        .saturating_mul(1_000)
        .checked_div(read_cntfrq())
        .unwrap_or(0)
}

/// Host substitute for [`uptime_ms`]: the strictly-increasing host
/// [`read_cntpct`] counter, so a hosted build observes a monotonic
/// timestamp without a real timer. Never linked into a kernel image.
#[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
#[must_use]
pub fn uptime_ms() -> u64 {
    read_cntpct()
}

/// Enable Advanced SIMD / floating-point at EL1 (`CPACR_EL1.FPEN = 0b11`,
/// do-not-trap), followed by an `isb` so the change is in effect before
/// the next instruction, and put this CPU under the IEEE default `FPCR`.
///
/// `CPACR_EL1` is written whole, so SVE and
/// SME stay trapped whatever the firmware left: this port switches neither
/// register file, and a task running either untrapped would read another's.
/// `FPCR` resets to an UNKNOWN value, so a CPU that kept the firmware's could
/// flush denormals or round differently from its siblings in any kernel
/// computation that never came from EL0.
///
/// The trampolines leave FP/SIMD trapping, and the compiler lowers ordinary
/// Rust — a `memcpy`, the log formatter — to it, so the port's entry runs
/// this on each CPU before anything else: the boot CPU through
/// [`init_vectors`](crate::exceptions::init_vectors), a secondary as its
/// first act. Nothing beyond the entry ever finds FP/SIMD trapped.
///
/// # Safety
///
/// Runs on this CPU before any FP/SIMD instruction executes on it. It writes
/// EL1 control registers alone, granting no cross-privilege authority, and
/// is a no-op to repeat.
#[cfg(all(target_arch = "aarch64", target_os = "none"))]
pub(crate) unsafe fn enable_fp_el1() {
    // `CPACR_EL1.FPEN` is bits [21:20]; `0b11` means "do not trap FP/SIMD
    // at EL0 or EL1". Every other field zero traps SVE, SME and nothing else.
    const FP_ONLY: u64 = 0b11 << 20;
    // SAFETY: writes `CPACR_EL1` (the EL1 FP/SIMD trap control), then `isb`
    // so FP is enabled before the `FPCR` write it gates. Per this function's
    // contract it runs before any FP instruction, so no live FP state depends
    // on the `FPCR` it replaces; neither write confers authority.
    unsafe {
        core::arch::asm!(
            "msr CPACR_EL1, {cpacr}",
            "isb",
            "msr FPCR, xzr",
            cpacr = in(reg) FP_ONLY,
            options(nostack, preserves_flags),
        );
    }
}

/// Park the calling CPU forever (the panic bridge and the downstream
/// `KernelArch` wrapper's `halt` both forward here). Masks interrupts,
/// disarms its timer and silences its GIC interface, and sleeps on `wfi`.
///
/// Available on every target — the bare-metal build parks on `wfi`, the
/// host build spin-waits — so the host-compiled `KernelArch` wrapper and
/// GIC IRQ fail-closed paths can forward here exactly as the x86_64 sibling
/// forwards to [`crate::kernel_arch`]'s `halt` (one
/// shape across ports, no `cfg(freestanding)` indirection in the bin crate).
///
/// # SAFETY-INVARIANT
///
/// This function never returns. The `!` return type encodes the invariant
/// at the type level.
pub fn halt_current_cpu() -> ! {
    #[cfg(all(target_arch = "aarch64", target_os = "none"))]
    {
        // SAFETY: `msr DAIFSet, #0xf` masks all interrupts, touching no
        // memory.
        unsafe {
            core::arch::asm!("msr DAIFSet, #0xf", options(nostack));
        }
        // `wfi` wakes for a pending interrupt whatever `PSTATE` masks, so a
        // CPU left a timer or a signalling interface would spin.
        crate::preempt::disarm();
        crate::gic::silence_local_cpu_interface();
        loop {
            // SAFETY: `wfi` is a hint with no architectural side effects.
            unsafe {
                core::arch::asm!("wfi", options(nostack, preserves_flags));
            }
        }
    }
    #[cfg(not(all(target_arch = "aarch64", target_os = "none")))]
    {
        // Host fallback: spin-wait forever. Host tests never invoke this
        // function — the compile-time `const _` assertion in the test
        // module proves the `-> !` signature without calling it
        // (no host-side blocking), mirroring the x86_64
        // `halt` host fallback.
        loop {
            core::hint::spin_loop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A halted CPU silences its timer and its GIC interface before it
    /// waits: `wfi` heeds a pending interrupt whatever `PSTATE` masks.
    #[test]
    fn a_halted_cpu_silences_every_source_before_it_waits() {
        // Compiled in, so the isolated interpreter reads it too.
        let source = include_str!("kernel_arch.rs");
        let body = source
            .split_once("pub fn halt_current_cpu() -> ! {")
            .and_then(|(_, rest)| rest.split_once("\n}\n"))
            .map(|(body, _)| body)
            .expect("the halt's body");
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("halt: {needle}"))
        };
        let waits = at("loop {");
        assert!(at("DAIFSet") < at("preempt::disarm()"), "masked first");
        assert!(at("preempt::disarm()") < waits, "the timer disarmed first");
        assert!(
            at("gic::silence_local_cpu_interface()") < waits,
            "the interface silenced first"
        );
    }

    #[test]
    fn cpu_count_conversion_rejects_values_outside_cpu_id() {
        assert_eq!(cpu_count_from_len(0), Some(0));
        assert_eq!(cpu_count_from_len(u32::MAX as usize), Some(u32::MAX));
        if usize::BITS > u32::BITS {
            assert_eq!(cpu_count_from_len(u32::MAX as usize + 1), None);
        }
    }

    #[test]
    fn monotonic_ns_uses_the_handle_frequency() {
        // Host `read_cntpct` increments by one per call; with a 1 GHz
        // frequency one tick is one nanosecond, so successive reads are
        // strictly increasing and scale by the frequency.
        static S: Aarch64ArchStorage<1> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::new(&S, 0, 1_000_000_000);
        let a = arch.monotonic_ns();
        let b = arch.monotonic_ns();
        assert!(b > a, "clock must be monotonically increasing");
    }

    #[test]
    fn zero_frequency_does_not_divide_by_zero() {
        static S: Aarch64ArchStorage<1> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::new(&S, 0, 0);
        // Must not panic; `max(1)` guards the divide.
        let _ = arch.monotonic_ns();
    }

    #[test]
    fn uptime_ms_is_monotonic_on_host() {
        // The host `uptime_ms` is the strictly-increasing `read_cntpct`
        // substitute, so two successive reads never go backwards — the
        // property the serial timestamp prefix relies on (gaps between
        // lines are non-negative).
        let a = uptime_ms();
        let b = uptime_ms();
        assert!(b >= a, "log timestamp must be monotonically non-decreasing");
    }

    #[test]
    fn current_cpu_reports_the_boot_cpu_on_host() {
        static S: Aarch64ArchStorage<4> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::new(&S, 3, 1_000);
        assert_eq!(arch.current_cpu(), 3);
    }

    #[test]
    fn send_ipi_counts_in_range_targets_and_strays() {
        static S: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::new(&S, 0, 1_000);
        arch.send_ipi(1);
        arch.send_ipi(1);
        assert_eq!(arch.host_ipi_count(1), 2);
        // A target beyond the caller-sized CPU count is recorded as a
        // stray, never panics.
        arch.send_ipi(2);
        assert_eq!(arch.host_stray_ipi_count(), 1);
    }

    #[test]
    fn with_cpus_round_trips_the_mpidr_map_both_ways() {
        // A two-core `virt` board: dense CpuId 0/1 → affinity 0/1.
        static S: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::with_cpus(&S, 0, 1_000, &[0, 1]);
        assert_eq!(arch.mpidr_of(0), Some(0));
        assert_eq!(arch.mpidr_of(1), Some(1));
        assert_eq!(arch.cpu_for_mpidr(0), Some(0));
        assert_eq!(arch.cpu_for_mpidr(1), Some(1));
        // An unpopulated slot / unmapped affinity is `None`, not a guess.
        assert_eq!(arch.mpidr_of(2), None);
        assert_eq!(arch.cpu_for_mpidr(7), None);
    }

    #[test]
    fn with_cpus_supports_a_sparse_affinity_layout() {
        // Affinity need not equal the dense index (a clustered MPIDR):
        // dense 1 maps to affinity 0x100 (Aff1 = 1).
        static S: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::with_cpus(&S, 0, 1_000, &[0x000, 0x100]);
        assert_eq!(arch.mpidr_of(1), Some(0x100));
        assert_eq!(arch.cpu_for_mpidr(0x100), Some(1));
    }

    #[test]
    fn new_maps_the_boot_cpu_to_its_own_affinity() {
        static S: Aarch64ArchStorage<1> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::new(&S, 0, 1_000);
        assert_eq!(arch.mpidr_of(0), Some(0));
        assert_eq!(arch.cpu_for_mpidr(0), Some(0));
    }

    #[test]
    fn core_class_defaults_to_performance_before_discovery() {
        // No FDT discovery has run: every CPU, and any out-of-range id,
        // is the safe homogeneous default.
        static S: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::with_cpus(&S, 0, 1_000, &[0, 1]);
        assert_eq!(arch.core_class(0), CoreClass::Performance);
        assert_eq!(arch.core_class(1), CoreClass::Performance);
        assert_eq!(arch.core_class(CpuId::MAX), CoreClass::Performance);
    }

    #[test]
    fn classify_from_fdt_reports_big_little_cores() {
        // A 2+2 big.LITTLE `virt`-shaped tree: affinities 0/1 are the big
        // cores (cap 1024), 0x100/0x101 the LITTLE cores (cap 512). The
        // affinity map places them at dense ids 0..=3.
        static S: Aarch64ArchStorage<4> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::with_cpus(&S, 0, 1_000, &[0x0, 0x1, 0x100, 0x101]);
        let blob = tairix_fdt::fixture::arm_with_cpus(
            0x4000_0000,
            0x2000_0000,
            &[
                (0x0, Some(1024)),
                (0x1, Some(1024)),
                (0x100, Some(512)),
                (0x101, Some(512)),
            ],
        );
        let fdt = crate::fdt::Fdt::new(&blob).expect("valid fdt");
        arch.classify_from_fdt(&fdt);
        assert_eq!(arch.core_class(0), CoreClass::Performance);
        assert_eq!(arch.core_class(1), CoreClass::Performance);
        assert_eq!(arch.core_class(2), CoreClass::Efficiency);
        assert_eq!(arch.core_class(3), CoreClass::Efficiency);
        // An out-of-range id stays the safe default; totality holds.
        assert_eq!(arch.core_class(CpuId::MAX), CoreClass::Performance);
    }

    #[test]
    fn classify_from_fdt_is_homogeneous_without_capacities() {
        // A tree whose cpu nodes advertise no capacity leaves every core
        // a performance core (a homogeneous machine).
        static S: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::with_cpus(&S, 0, 1_000, &[0x0, 0x1]);
        let blob = tairix_fdt::fixture::arm_with_cpus(
            0x4000_0000,
            0x2000_0000,
            &[(0x0, None), (0x1, None)],
        );
        let fdt = crate::fdt::Fdt::new(&blob).expect("valid fdt");
        arch.classify_from_fdt(&fdt);
        assert_eq!(arch.core_class(0), CoreClass::Performance);
        assert_eq!(arch.core_class(1), CoreClass::Performance);
    }

    /// / W6: the port passes the cross-CPU TLB-shootdown
    /// conformance vertical over its real `Aarch64Arch` handle. On the
    /// host the broadcast `tlbi` is a vacuous no-op (no TLB), so the
    /// vertical asserts the observable half — the call is total and
    /// panic-free for any address. The real inner-shareable broadcast is
    /// proven by `cross_cpu_tlb_shootdown_qemu_aarch64`.
    #[test]
    fn passes_cross_cpu_tlb_shootdown_conformance() {
        static S: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::with_cpus(&S, 0, 1_000, &[0, 1]);
        tairix_arch_api::xtlb::conformance::run_all(&arch, 64u64 << 30);
        let erased: &dyn CrossCpuTlbShootdown = &arch;
        tairix_arch_api::xtlb::conformance::run_all(erased, 64u64 << 30);
    }

    /// / W14: the port passes the secondary-bring-up conformance
    /// vertical over its real `Aarch64Arch` handle. On the host there is
    /// no PSCI firmware, so the vertical asserts the observable half —
    /// starting an unstartable id fails closed and never panics. The real
    /// PSCI `CPU_ON` round-trip is proven by the two-core QEMU verticals
    /// (`ipi_smp_qemu_aarch64`, `cross_cpu_tlb_shootdown_qemu_aarch64`).
    #[test]
    fn passes_secondary_bringup_conformance() {
        static S: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        let arch = Aarch64Arch::with_cpus(&S, 0, 1_000, &[0, 1])
            .with_secondary_start(SecondaryStart::Psci(PsciMethod::Hvc));
        tairix_arch_api::smp::conformance::run_all(&arch, CpuId::MAX);
        let erased: &dyn SecondaryBringup = &arch;
        tairix_arch_api::smp::conformance::run_all(erased, CpuId::MAX);
    }

    /// The boot core and any unmapped dense id are refused before any
    /// PSCI call, and a handle with no start mechanism cannot start a
    /// secondary — the fail-closed contract. (The
    /// set-once secondary-entry slot is a process-global shared with
    /// `crate::smp`'s own tests, so the accepted path is exercised there,
    /// not re-driven here — no flaky cross-test state.)
    #[test]
    fn start_secondary_fails_closed_on_unstartable_ids_and_missing_conduit() {
        // SAFETY: every call below is refused before any PSCI action, so
        // the test takes no platform action and touches no shared global.
        static WITH: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        static WITHOUT: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        unsafe {
            let with_conduit = Aarch64Arch::with_cpus(&WITH, 0, 1_000, &[0, 1])
                .with_secondary_start(SecondaryStart::Psci(PsciMethod::Hvc));
            // Boot core: already running.
            assert_eq!(with_conduit.start_secondary(0), Err(SmpError::InvalidCpu));
            // Unmapped dense id.
            assert_eq!(with_conduit.start_secondary(2), Err(SmpError::InvalidCpu));
            assert_eq!(
                with_conduit.start_secondary(CpuId::MAX),
                Err(SmpError::InvalidCpu)
            );
            // A mapped secondary on a handle with no start mechanism is
            // refused as not-ready, before any firmware call.
            let no_conduit = Aarch64Arch::with_cpus(&WITHOUT, 0, 1_000, &[0, 1]);
            assert_eq!(no_conduit.start_secondary(1), Err(SmpError::NotReady));
        }
    }

    /// A spin-table handle is refused before any release-word write for
    /// the boot core, an unmapped id, and a CPU the tree declared no
    /// release word for — the fail-closed contract of the Pi-4
    /// stock-firmware start path.
    #[test]
    fn spin_table_start_fails_closed_on_unstartable_and_releaseless_cpus() {
        // SAFETY: every call below is refused before any release-word
        // write, so the test takes no platform action.
        static S: Aarch64ArchStorage<4> = Aarch64ArchStorage::new();
        // Dense ids 0..=3; the tree declared release words only for
        // CPUs 1 and 2 (CPU 3's slot is 0 — "not provided").
        static RELEASE: [u64; 4] = [0, 0xe0, 0xe8, 0];
        static S2: Aarch64ArchStorage<2> = Aarch64ArchStorage::new();
        static RELEASE2: [u64; 2] = [0, 0xe0];
        unsafe {
            let arch = Aarch64Arch::with_cpus(&S, 0, 1_000, &[0, 1, 2, 3]).with_secondary_start(
                SecondaryStart::SpinTable {
                    release_addrs: &RELEASE,
                },
            );
            // Boot core: already running.
            assert_eq!(arch.start_secondary(0), Err(SmpError::InvalidCpu));
            // Unmapped dense id.
            assert_eq!(arch.start_secondary(4), Err(SmpError::InvalidCpu));
            // A mapped CPU whose tree slot carries no release word.
            assert_eq!(arch.start_secondary(3), Err(SmpError::InvalidCpu));
        }
        // The conformance vertical holds over the spin-table handle too.
        let arch = Aarch64Arch::with_cpus(&S2, 0, 1_000, &[0, 1]).with_secondary_start(
            SecondaryStart::SpinTable {
                release_addrs: &RELEASE2,
            },
        );
        tairix_arch_api::smp::conformance::run_all(&arch, CpuId::MAX);
    }

    /// / W0: the port passes the shared Arch HAL conformance
    /// vertical over its real `SchedulerArch`, `SideChannel`,
    /// `MemoryTags`, discovery, and per-CPU storage handles
    /// (`plans/WIRING.md` Stage W0 / W2).
    #[test]
    fn passes_arch_hal_conformance_suite() {
        static S: Aarch64ArchStorage<1> = Aarch64ArchStorage::new();
        // The quantum is read from the preempt suite's per-CPU slots.
        let _guard = crate::preempt::test_state_lock();
        let arch = Aarch64Arch::new(&S, 0, 1_000);
        let blob = tairix_fdt::fixture::virt_like_arm(0x4000_0000, 0x2000_0000, "hvc", 14);
        let fdt = crate::fdt::Fdt::new(&blob).expect("valid fdt");
        let discovery = crate::platform::FdtDiscovery::new(fdt);
        tairix_arch_api::conformance::run_all(
            &arch,
            &crate::sidechannel::SideChannel::new(),
            &crate::memtag::MemoryTags::new(),
            &discovery,
            &crate::percpu_hal::PerCpuStorage::new(),
            &crate::cpufeatures::CpuFeatureDetect::new(),
        );
        // The cycle-counter slice has its own vertical.
        tairix_arch_api::cpucycles::conformance::run_all(
            &crate::cpufeatures::CpuCycleCounter::new(),
        );
    }

    /// Compile-time proof that [`halt_current_cpu`] has the `-> !`
    /// signature the `KernelArch::halt` impl and the panic bridge forward
    /// to. Calling it would block the test runner; coercing the function
    /// pointer is enough to surface a mismatched return type at build time
    /// (encode the invariant in the type system), the
    /// x86_64 `_HALT_RETURNS_NEVER` sibling.
    const _HALT_RETURNS_NEVER: fn() -> ! = halt_current_cpu;
}
