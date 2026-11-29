//! `plans/OPEN-DEFECTS.md` D1577 and D1590 on aarch64: a store just below the
//! boot stack lands in its guard, which the kernel root maps read-only. The
//! fault cannot be taken on the stack that overran, whose frame would land in
//! the guard and fault again, so the EL1 vector takes it on the reserve stack
//! and the report names the overrun (`boot_stack_guard=faulted`) with the
//! interrupted stack pointer.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_finisher::failure_table;
    use tairix_itest_port_kernel::{fail, note, Boot};

    failure_table! {
        /// Why the run ended other than on its fatal record.
        enum Step {
            /// The guard took the store.
            StoreReturned = 1 => "the store into the boot stack's guard returned instead of faulting",
        }
    }

    extern "C" {
        /// The boot stack's lowest byte.
        static __boot_stack_bottom: u8;
    }

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(run);

    /// Store one pair below the boot stack.
    fn run(_boot: Boot) -> ! {
        note("fatal_stack_overrun: storing below the boot stack");
        // Taking the extern's address is a link-time constant; it is never
        // dereferenced here.
        let bottom = core::ptr::addr_of!(__boot_stack_bottom) as u64;
        // SAFETY: moves `sp` to the boot stack's lowest byte, stores one pair
        // into the guard below it and restores `sp`. The guard is read-only,
        // so the store faults and the CPU takes the fatal path, which parks;
        // only a guard that took the write returns here, and no byte below
        // `bottom` is live.
        unsafe {
            core::arch::asm!(
                "mov {saved}, sp",
                "mov sp, {bottom}",
                "stp {saved}, {saved}, [sp, #-{overrun}]!",
                "mov sp, {saved}",
                bottom = in(reg) bottom,
                saved = out(reg) _,
                overrun = const tairix_test_fatal_wire::AARCH64_OVERRUN_BYTES,
            );
        }
        fail(Step::StoreReturned)
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
