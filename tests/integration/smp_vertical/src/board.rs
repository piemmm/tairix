//! What every SMP run shares: a board's CPUs, started through the Arch HAL,
//! each reporting on a bit of its own.

use core::convert::Infallible;
use core::sync::atomic::{AtomicU32, Ordering};

use tairix_arch_api::{CpuId, CrossCpuTlbShootdown, SchedulerArch, SecondaryBringup, SmpError};
use tairix_itest_port_kernel::{fail, fail_with, Interrupts};
use tairix_log::{Field, FieldValue};
use tairix_sync::once::OnceCell;

use crate::{Refusal, Step};

/// The most CPUs a board may declare: what each port's per-CPU storage holds.
pub const MOST_CPUS: usize = 16;

const _: () = assert!(
    MOST_CPUS <= u32::BITS as usize,
    "a report holds one bit per CPU"
);

/// A board brought up on its boot CPU: the arch handle over every CPU it
/// declares.
pub struct Board<A: 'static> {
    /// The arch handle.
    pub arch: &'static A,
    /// The boot CPU's dense id.
    pub boot: CpuId,
    /// How many CPUs the board declares, the boot CPU among them.
    pub cpus: CpuId,
}

impl<A> Board<A> {
    /// Every CPU but the boot CPU, in dense-id order.
    pub fn secondaries(&self) -> impl Iterator<Item = CpuId> + '_ {
        (0..self.cpus).filter(move |&cpu| cpu != self.boot)
    }

    /// The bits of every secondary.
    pub(crate) fn secondary_bits(&self) -> u32 {
        self.secondaries().fold(0, |bits, cpu| bits | bit(cpu))
    }

    /// Spin until every secondary has joined.
    pub(crate) fn await_joined(&self) {
        await_bits(joined_cpus(), self.secondary_bits());
    }
}

impl<A: SecondaryBringup> Board<A> {
    /// Start every secondary through the Arch HAL, in dense-id order.
    ///
    /// # Errors
    ///
    /// The first start the port refused.
    ///
    /// # Safety
    ///
    /// The port's secondary entry is installed, and every secondary is a
    /// parked CPU nothing has started.
    pub unsafe fn start_secondaries(&self) -> Result<(), SmpError> {
        self.secondaries().try_for_each(|cpu| {
            // SAFETY: the caller vouches for the entry and that `cpu`, which
            // the board declares, is parked.
            unsafe { self.arch.start_secondary(cpu) }
        })
    }
}

/// A port's half of every SMP run.
pub(crate) trait Port: 'static {
    /// The arch handle: starts secondaries, raises IPIs and shoots TLB
    /// entries down.
    type Arch: SecondaryBringup + SchedulerArch + CrossCpuTlbShootdown + Sync + 'static;

    /// The calling CPU's dense id.
    fn current_cpu() -> CpuId;

    /// Install `entry` as every secondary's.
    fn set_secondary_entry(entry: extern "C" fn(CpuId) -> !) -> Result<(), Refusal>;

    /// Install the calling secondary's trap path, so it can take interrupts.
    ///
    /// # Safety
    ///
    /// The first thing `cpu` runs.
    unsafe fn join(cpu: CpuId) -> Result<(), Refusal>;
}

/// `cpu`'s bit in a report.
pub(crate) fn bit(cpu: CpuId) -> u32 {
    1u32.checked_shl(cpu).unwrap_or(0)
}

/// Which secondaries have joined.
fn joined_cpus() -> &'static AtomicU32 {
    static JOINED: AtomicU32 = AtomicU32::new(0);
    &JOINED
}

/// Report the calling secondary `cpu` joined.
pub(crate) fn joined(cpu: CpuId) {
    joined_cpus().fetch_or(bit(cpu), Ordering::AcqRel);
}

/// Spin until `report` holds every one of `bits`: with no scheduler, a store
/// from another CPU is the only wake source there is.
pub(crate) fn await_bits(report: &AtomicU32, bits: u32) {
    while report.load(Ordering::Acquire) & bits != bits {
        core::hint::spin_loop();
    }
}

/// The calling secondary's first steps: it runs as the CPU it was started
/// as, and its trap path is in.
pub(crate) fn arrive<P: Port>(cpu: CpuId) {
    if P::current_cpu() != cpu {
        fail(Step::WrongCpu);
    }
    // SAFETY: a secondary's entry calls this before anything else.
    if let Err(refusal) = unsafe { P::join(cpu) } {
        fail(Step::from(refusal));
    }
}

/// Install `entry`, and start every secondary of `board` with it.
pub(crate) fn start_with<P: Port>(board: &Board<P::Arch>, entry: extern "C" fn(CpuId) -> !) {
    if let Err(refusal) = P::set_secondary_entry(entry) {
        fail(Step::from(refusal));
    }
    // SAFETY: the entry is installed, and the board's secondaries stay parked
    // until started here.
    if let Err(refused) = unsafe { board.start_secondaries() } {
        fail_with(
            Step::Start,
            Field {
                key: "refused",
                value: FieldValue::Str(refused.as_str()),
            },
        );
    }
}

/// Park the calling CPU for good, taking each interrupt that wakes it.
///
/// # Safety
///
/// The handler of every interrupt that can be pending on the calling CPU is
/// installed.
pub unsafe fn idle() -> ! {
    // SAFETY: the caller vouches for the handlers.
    match unsafe { tairix_sync::irq::wait_until::<Interrupts, Infallible>(|| None) } {}
}

/// `value`, kept in `cell` for the rest of the run.
pub(crate) fn keep<T>(cell: &'static OnceCell<T>, value: T) -> Result<&'static T, Refusal> {
    cell.set(value).map_err(|_| Refusal::Arch)?;
    cell.get().ok().flatten().ok_or(Refusal::Arch)
}
