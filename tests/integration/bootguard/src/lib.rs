//! The boot-stack guard's on-target checks, shared by the per-port
//! verticals.
//!
//! What only a real boot can prove is that the linker reserved the guard,
//! that the boot stub poisoned it *after* the `.bss` clear that spans it,
//! and that the port's handle names that same reservation. The judgement
//! itself is `kernel/arch/api`'s and is unit-tested on the host, so the
//! ports share these checks rather than each restating them.

#![no_std]
#![deny(missing_docs)]

use tairix_arch_api::{BootStackGuard, BootStackGuardRegion};
use tairix_memguard::{CANARY_BYTES, GUARD_BYTE};

tairix_itest_finisher::failure_table! {
    /// A way the guard can be wrong on real hardware.
    pub enum GuardDefect {
        /// The port reports no guard: the linker reserved none, or the
        /// handle does not know about it.
        NotReserved = 1 => "the port reserves no boot-stack guard",
        /// The port's region does not end at the stack's lowest byte, so the
        /// handle and the linker script disagree about where the guard is.
        WrongStackBottom = 2 => "the guard does not end at the stack's lowest byte",
        /// The reservation is smaller than the window that gets checked.
        TooSmall = 3 => "the guard is shorter than the checked window",
        /// A byte of the reservation is not the sentinel: either the stub
        /// never filled it, or the `.bss` clear ran afterwards and erased it.
        NotPoisoned = 4 => "a guard byte is not the sentinel",
        /// A freshly booted, untouched guard did not read as intact.
        FreshNotIntact = 5 => "a freshly booted guard did not read as intact",
        /// A byte written through the canary was not detected.
        DisturbanceMissed = 6 => "a write through the canary went undetected",
        /// The guard did not read as intact again after the test restored it.
        RestoreNotIntact = 7 => "the restored guard did not read as intact",
        /// A stack pointer below the stack's lowest byte was not reported as
        /// an overrun.
        BelowStackMissed = 8 => "a stack pointer below the stack was not an overrun",
        /// A fault inside the guard was not reported as an overrun.
        FaultedMissed = 9 => "a fault inside the guard was not an overrun",
    }
}

/// Whether every byte of `[low, high)` still holds the sentinel.
///
/// The borrow is confined to this call so no shared view of the guard is
/// live across the write [`check`] makes.
///
/// # Safety
///
/// `[low, high)` must be the reserved guard: mapped, and claimed by
/// nothing else.
unsafe fn wholly_poisoned(low: u64, high: u64) -> bool {
    let Ok(base) = usize::try_from(low) else {
        return false;
    };
    let Ok(len) = usize::try_from(high - low) else {
        return false;
    };
    // SAFETY: the caller vouched the span is the reserved guard, so it is
    // mapped for the life of the kernel and nothing else writes it.
    let bytes =
        unsafe { core::slice::from_raw_parts(core::ptr::with_exposed_provenance::<u8>(base), len) };
    bytes.iter().all(|&byte| byte == GUARD_BYTE)
}

/// Write `byte` into the guard's topmost address — where a downward
/// overrun arrives first.
///
/// The fence keeps the region's reads after the write: `stack_bottom` may be
/// an alias of the bytes the region reads through, which the compiler cannot
/// know.
///
/// # Safety
///
/// `stack_bottom` must be one past the reserved guard's last byte, through a
/// mapping that may write it, and nothing else may be using those bytes.
unsafe fn poke_canary_top(stack_bottom: u64, byte: u8) {
    let Ok(top) = usize::try_from(stack_bottom - 1) else {
        return;
    };
    // SAFETY: the caller vouched the byte below `stack_bottom` is the
    // guard's own, writable here, which nothing else reads or writes.
    unsafe { core::ptr::with_exposed_provenance_mut::<u8>(top).write_volatile(byte) };
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

/// Run every on-target check against the port's guard, leaving it poisoned
/// again however the run ends.
///
/// `sp` must be the caller's live stack pointer, which is on the boot stack
/// and so above the guard; the fault-injection leg needs a verdict that is
/// decided by the canary rather than short-circuited by the stack pointer.
/// `writable_bottom` is `stack_bottom` seen through a mapping that may write
/// the guard: `stack_bottom` itself where the port maps the guard writable,
/// an alias of the same bytes where it maps it read-only.
///
/// # Errors
///
/// The first [`GuardDefect`] a check finds.
///
/// # Safety
///
/// `guard_low` and `stack_bottom` must be the port's own linker symbols for
/// the reservation `region` names, `writable_bottom` the same byte through a
/// writable mapping, and no other code may be using the guard (this writes a
/// byte of it and restores it).
pub unsafe fn check(
    region: Option<BootStackGuardRegion>,
    guard_low: u64,
    stack_bottom: u64,
    sp: u64,
    writable_bottom: u64,
) -> Result<(), GuardDefect> {
    let Some(region) = region else {
        return Err(GuardDefect::NotReserved);
    };
    if region.stack_bottom_addr() != stack_bottom {
        return Err(GuardDefect::WrongStackBottom);
    }
    if guard_low >= stack_bottom || stack_bottom - guard_low < CANARY_BYTES as u64 {
        return Err(GuardDefect::TooSmall);
    }
    // The stub's fill must have covered the whole reservation, alignment
    // padding included, and must have outlived the `.bss` clear.
    // SAFETY: the caller vouched the span is the port's reservation.
    if !unsafe { wholly_poisoned(guard_low, stack_bottom) } {
        return Err(GuardDefect::NotPoisoned);
    }
    if region.assess(Some(sp), None) != BootStackGuard::Intact {
        return Err(GuardDefect::FreshNotIntact);
    }

    // Fault injection: a zero is what both a real overrun and a guard the
    // stub never poisoned leave behind, so it must not read as intact.
    // SAFETY: as above; the byte is the guard's own and is restored below.
    unsafe { poke_canary_top(writable_bottom, 0) };
    let disturbed = region.assess(Some(sp), None);
    // SAFETY: as above. Restored before the verdict is acted on, so the
    // guard is left armed whatever this check returns.
    unsafe { poke_canary_top(writable_bottom, GUARD_BYTE) };
    if disturbed != BootStackGuard::Disturbed {
        return Err(GuardDefect::DisturbanceMissed);
    }
    if region.assess(Some(sp), None) != BootStackGuard::Intact {
        return Err(GuardDefect::RestoreNotIntact);
    }

    // A frame larger than the guard steps over it without writing a byte,
    // so the stack pointer has to be decisive on its own.
    let below = stack_bottom - 8;
    if region.assess(Some(below), None)
        != (BootStackGuard::BelowStack {
            sp: below,
            bytes: 8,
        })
    {
        return Err(GuardDefect::BelowStackMissed);
    }
    // A guard mapped read-only stops the write, so the address that faulted
    // has to be decisive on its own as well.
    if region.assess(None, Some(below))
        != (BootStackGuard::Faulted {
            addr: below,
            bytes: 8,
        })
    {
        return Err(GuardDefect::FaultedMissed);
    }
    Ok(())
}

/// [`check`] the port's guard, then pass or fail the run on its verdict.
///
/// # Safety
///
/// As [`check`].
#[cfg(freestanding)]
pub unsafe fn run(
    region: Option<BootStackGuardRegion>,
    guard_low: u64,
    stack_bottom: u64,
    sp: u64,
    writable_bottom: u64,
) -> ! {
    // SAFETY: forwarded from the caller.
    match unsafe { check(region, guard_low, stack_bottom, sp, writable_bottom) } {
        Ok(()) => {
            tairix_itest_port_kernel::pass("the boot-stack guard is reserved, poisoned and judged")
        }
        Err(defect) => tairix_itest_port_kernel::fail(defect),
    }
}
