//! Multi-hart (SMP) bring-up for riscv64.
//!
//! * [`current_cpu`] reads the running hart's dense [`CpuId`] out of `tp`,
//!   which `boot.s` seeds with the boot CPU's and the `smp.s` trampoline with
//!   a started hart's. The hart id the SBI calls name is kept in the arch
//!   handle's map, so the hot paths never look one up.
//! * A secondary is started through SBI HSM `hart_start` at the `smp.s`
//!   trampoline, handed its own [`SecondaryStack`] as the call's opaque
//!   value: the slot carries its dense id, its kernel stack, and the word it
//!   answers its start on. The trampoline does no arithmetic on what the
//!   firmware passes it.
//! * The starting hart waits, bounded, for that answer and withdraws a start
//!   it gave up on through the compare-and-swap the answer races on
//!   ([`tairix_arch_api::settle_start`]), so a hart answering late never
//!   runs.
//!
//! The entry a started hart runs is a set-once callback
//! ([`set_secondary_entry`]) rather than an `extern` symbol, so a binary that
//! never starts a secondary need not define one.
//!
//! # Host testability
//!
//! The slot registry, the entry slot, and the [`StartHartError`] decode build
//! and are unit-tested on the host; the `tp` read, the SBI HSM call, and the
//! trampoline are exercised by the multi-hart QEMU verticals.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8};

use tairix_arch_api::{CpuId, CpuSlots, CpuSlotsError, SECONDARY_STACK_BYTES};
use tairix_sync::FnCell;

/// One secondary hart's slot: the word it answers its start on, its dense id,
/// and its kernel stack, growing down from the slot's end.
///
/// Handed to its hart through `hart_start` with translation off, so it must
/// lie where every root the kernel runs under maps it at its physical
/// address (`start_secondary` refuses one that does not).
#[repr(C)]
pub struct SecondaryStack {
    /// [`tairix_arch_api::StartAnswer::word`], raced on with the starting
    /// hart's withdrawal.
    start: AtomicU64,
    /// The dense id the trampoline loads into `tp`, written before the start.
    cpu: AtomicU32,
    /// The ASID bits the hart keeps, written before it answers: what the
    /// boot hart admits once it takes the answer.
    asids: AtomicU8,
    /// The live stack, written through its hart's stack pointer alone.
    bytes: Stack,
}

/// A hart's kernel stack, aligned so the slot ends where it does, on a stack
/// pointer, however long the slot's header.
#[repr(C, align(16))]
struct Stack(UnsafeCell<[u8; SECONDARY_STACK_BYTES]>);

// SAFETY: the start word, the id and the ASID record are atomics, and the stack
// bytes are reached only by the hart whose stack they are, through the stack
// pointer the trampoline derives from the slot, never through a reference to
// the slot.
unsafe impl Sync for SecondaryStack {}

impl SecondaryStack {
    /// An unstarted slot.
    // A whole stack is only ever const-evaluated into a `static` or zeroed in
    // place in the heap, never materialised on a running stack, so it has no
    // `Default` for generic code to make one there with.
    #[allow(clippy::large_stack_arrays, clippy::new_without_default)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            start: AtomicU64::new(0),
            cpu: AtomicU32::new(0),
            asids: AtomicU8::new(crate::paging::UNPROBED_ASID_BITS),
            bytes: Stack(UnsafeCell::new([0; SECONDARY_STACK_BYTES])),
        }
    }

    /// Record the ASID bits this slot's hart probed, `None` where it had no
    /// root to probe with. Ordered by the start answer it precedes.
    #[cfg(any(test, all(target_arch = "riscv64", target_os = "none")))]
    fn record_asids(&self, bits: Option<u8>) {
        self.asids.store(
            bits.unwrap_or(crate::paging::UNPROBED_ASID_BITS),
            core::sync::atomic::Ordering::Relaxed,
        );
    }

    /// The ASID bits this slot's hart recorded, read once its answer is taken.
    #[cfg(any(test, all(target_arch = "riscv64", target_os = "none")))]
    fn recorded_asids(&self) -> Option<u8> {
        match self.asids.load(core::sync::atomic::Ordering::Relaxed) {
            crate::paging::UNPROBED_ASID_BITS => None,
            bits => Some(bits),
        }
    }
}

// The trampoline reads the dense id and sets the stack top from the slot it
// is handed, so the layout it addresses is this type's own.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
core::arch::global_asm!(
    include_str!("smp.s"),
    SLOT_CPU = const core::mem::offset_of!(SecondaryStack, cpu),
    SLOT_TOP = const core::mem::size_of::<SecondaryStack>(),
);

tairix_sync::global! {
    /// The secondaries' slots, one per dense id; slot `0`, the never-started
    /// boot CPU's, is unused.
    static STACKS: CpuSlots<SecondaryStack> = CpuSlots::new();
}

/// Publish `stacks`, one [`SecondaryStack`] per dense CPU id, answering how
/// many CPUs they cover: on the boot hart, once, before any
/// `start_secondary`.
///
/// # Errors
///
/// What [`CpuSlots::publish`] refuses.
pub fn register_secondary_stacks(
    stacks: &'static [SecondaryStack],
) -> Result<usize, CpuSlotsError> {
    STACKS.publish(stacks)
}

/// `cpu`'s slot, or `None` before publication and for a CPU past the
/// published slots.
fn slot(cpu: CpuId) -> Option<&'static SecondaryStack> {
    STACKS.get(cpu)
}

/// Whether `cpu` has a published slot: `false` for every CPU before
/// publication.
#[must_use]
pub fn is_valid_cpu(cpu: CpuId) -> bool {
    slot(cpu).is_some()
}

/// The secondary-hart entry the trampoline runs, read without a lock.
/// Empty until [`set_secondary_entry`] installs it.
static SECONDARY_ENTRY_FN: FnCell<extern "C" fn(CpuId) -> !> = FnCell::empty();

/// Failure modes of [`set_secondary_entry`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum SetEntryError {
    /// An entry was already installed; the slot is set-once per boot.
    AlreadyInstalled,
}

/// Why a secondary hart was not started, or did not join.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum StartHartError {
    /// `cpu` has no published [`SecondaryStack`].
    CpuIdOutOfRange,
    /// No entry was installed via [`set_secondary_entry`]; a hart that would
    /// only park is not started.
    NoEntryInstalled,
    /// The hart's slot lies where translation-off code cannot reach it at its
    /// address, so the trampoline could not run on it.
    SlotUnreachable,
    /// The SBI HSM `hart_start` call returned this error (the hart already
    /// started, an id SBI does not know, and so on).
    Sbi(isize),
    /// The hart was started but gave no answer within the wait.
    StartTimedOut,
}

impl StartHartError {
    /// Stable cause string for audit records.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CpuIdOutOfRange => "cpu_id_out_of_range",
            Self::NoEntryInstalled => "no_secondary_entry_installed",
            Self::SlotUnreachable => "secondary_slot_unreachable",
            Self::Sbi(_) => "sbi_hart_start_failed",
            Self::StartTimedOut => "hart_start_timed_out",
        }
    }
}

/// Install the entry a secondary hart runs once started.
///
/// The function must be `-> !`: a secondary hart has nowhere to return
/// to (the trampoline's only fallback is a `wfi` park). Encoding the
/// bottom type in the signature pins that at the call site.
///
/// # Errors
///
/// [`SetEntryError::AlreadyInstalled`] on the second publish.
pub fn set_secondary_entry(entry: extern "C" fn(CpuId) -> !) -> Result<(), SetEntryError> {
    if SECONDARY_ENTRY_FN.claim(entry) {
        Ok(())
    } else {
        Err(SetEntryError::AlreadyInstalled)
    }
}

/// Address of the installed secondary entry (`0` if none).
/// Test/diagnostic observer.
#[must_use]
pub fn secondary_entry_addr() -> usize {
    SECONDARY_ENTRY_FN.addr() as usize
}

#[cfg(test)]
fn clear_secondary_entry_for_tests() {
    SECONDARY_ENTRY_FN.clear();
}

/// The calling hart's dense id, from its per-CPU word (`tp`).
///
/// Only `boot.s` and the `smp.s` trampoline seed it in the kernel, the
/// latter from the slot its hart was started with, and the trap vector
/// restores it on every entry from user mode. The host runs the boot CPU
/// alone.
#[must_use]
pub fn current_cpu() -> CpuId {
    #[cfg(all(target_arch = "riscv64", target_os = "none"))]
    {
        use tairix_arch_api::PerCpu;
        // Seeded from a `CpuId`, so the low half is the whole value.
        #[allow(clippy::cast_possible_truncation)]
        let cpu = crate::percpu_hal::PerCpuStorage::new().read_self_base() as CpuId;
        cpu
    }
    #[cfg(not(all(target_arch = "riscv64", target_os = "none")))]
    {
        tairix_arch_api::BOOT_CPU
    }
}

/// Start dense CPU `cpu`, the parked hart `hart`, at the `smp.s` trampoline
/// on its published slot, and settle its start on the answer it gives before
/// `out_of_time`.
///
/// # Errors
///
/// See [`StartHartError`]. A start given up on is withdrawn, so the hart
/// stops if it answers late.
///
/// # Safety
///
/// On the boot hart, after the slots are published and the entry installed;
/// `hart` names a real, parked hart other than the caller's.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
pub unsafe fn start_secondary(
    cpu: CpuId,
    hart: crate::sbi::HartId,
    out_of_time: impl FnMut() -> bool,
) -> Result<(), StartHartError> {
    use core::sync::atomic::Ordering;
    use tairix_arch_api::StartAnswer;

    let slot = slot(cpu).ok_or(StartHartError::CpuIdOutOfRange)?;
    if secondary_entry_addr() == 0 {
        return Err(StartHartError::NoEntryInstalled);
    }
    let opaque = reachable_untranslated(slot).ok_or(StartHartError::SlotUnreachable)?;
    slot.cpu.store(cpu, Ordering::Relaxed);
    slot.start
        .store(tairix_arch_api::awaiting_answer(cpu), Ordering::Relaxed);
    // The hart reads its slot with translation off, before any acquire of
    // its own.
    // SAFETY: `fence rw, rw` only orders this hart's memory accesses.
    unsafe {
        core::arch::asm!("fence rw, rw", options(nostack, preserves_flags));
    }
    let ret = crate::sbi::hart_start(hart, secondary_trampoline_addr(), opaque);
    let settled = if ret.is_success() {
        tairix_arch_api::settle_start(&slot.start, cpu, out_of_time)
    } else {
        // Withdrawn at once, so a hart the firmware started regardless halts.
        tairix_arch_api::settle_start(&slot.start, cpu, || true)
    };
    match settled {
        Some(StartAnswer::Joined) => {
            // Before any tag the hart's own `satp` would truncate is handed out.
            crate::paging::admit_hart_asids(slot.recorded_asids());
            Ok(())
        }
        _ if !ret.is_success() => Err(StartHartError::Sbi(ret.error)),
        // This port's harts never refuse, so a refusal is no answer it gives.
        Some(StartAnswer::Refused(_)) | None => Err(StartHartError::StartTimedOut),
    }
}

/// `slot`'s address where translation-off code reaches it: inside the
/// identity window every root the kernel runs under carries, so the stack the
/// trampoline sets up stays mapped at it once the hart turns translation on.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
fn reachable_untranslated(slot: &'static SecondaryStack) -> Option<usize> {
    let start = core::ptr::from_ref(slot).addr();
    let end = start.checked_add(core::mem::size_of::<SecondaryStack>())?;
    let window = crate::paging::KERNEL_IDENTITY_GIGAPAGES.checked_mul(1 << 30)?;
    (end <= window).then_some(start)
}

/// Address of the `_start_secondary` trampoline published by `smp.s`.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
fn secondary_trampoline_addr() -> usize {
    extern "C" {
        fn _start_secondary();
    }
    _start_secondary as *const () as usize
}

/// Rust side of the secondary trampoline, on the hart's own slot.
///
/// It arms the trap vector, joins the boot root, turning translation on, and
/// answers its start; it runs the installed [`set_secondary_entry`] callback
/// only if that answer stands, and parks otherwise: a start withdrawn first,
/// or no callback installed, which `start_secondary` makes unreachable.
///
/// # Safety
///
/// Called once, by `smp.s` on the hart `start_secondary` started, with
/// `slot` the slot it was started on.
#[cfg(all(target_arch = "riscv64", target_os = "none"))]
#[no_mangle]
unsafe extern "C" fn tairix_arch_riscv64_secondary_main(slot: &'static SecondaryStack) -> ! {
    // SAFETY: this hart's first act, on its own stack with no interrupt
    // source armed — the contract `install_trap_vector` states — so it holds
    // `SUM` and the counters closed whatever its callback does.
    unsafe { crate::trap::install_trap_vector() };
    // SAFETY: this hart runs on the kernel image and its slot, both inside the
    // identity window the boot root maps (`start_secondary` checked the slot).
    let asids = unsafe { crate::paging::join_boot_translation() };
    slot.record_asids(asids);
    let cpu = current_cpu();
    if tairix_arch_api::answer_start(&slot.start, cpu, tairix_arch_api::StartAnswer::Joined) {
        // Ahead of any task this hart could run; a hart given up on narrows
        // nothing.
        crate::paging::admit_hart_asids(asids);
        if let Some(entry) = SECONDARY_ENTRY_FN.load() {
            entry(cpu);
        }
    }
    crate::kernel_arch::halt_current_hart()
}

#[cfg(test)]
#[path = "smp_tests.rs"]
mod tests;
