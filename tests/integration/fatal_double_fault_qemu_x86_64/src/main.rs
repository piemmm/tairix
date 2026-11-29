//! `plans/OPEN-DEFECTS.md` D146 and D1590 on x86_64: an overrun of the boot
//! stack faults on the guard's first byte rather than rewriting the page
//! tables beneath it, and is reported rather than triple-faulting.
//!
//! The kernel moves `rsp` to the boot stack's lowest byte and pushes. The
//! kernel root maps the guard below it read-only, so the push faults;
//! delivering that fault needs the same stack, so the CPU escalates to `#DF`,
//! which the boot tables take on a stack of their own to the fatal path. The
//! harness passes the run only if it stopped on that report's record naming
//! vector 8 and the address the guard stopped.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_itest_finisher::failure_table;
    use tairix_itest_port_kernel::{fail, note, Boot};

    failure_table! {
        /// Why the run ended other than on its fatal record.
        enum Step {
            /// The guard took the push.
            PushReturned = 1 => "the push into the boot stack's guard returned instead of faulting",
        }
    }

    extern "C" {
        /// The boot stack's lowest byte, through the kernel window.
        static boot_stack_bottom_high: u8;
    }

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(run);

    /// Push one word below the boot stack.
    fn run(_boot: Boot) -> ! {
        note("fatal_double_fault: pushing below the boot stack");
        // Taking the extern's address is a link-time constant; it is never
        // dereferenced here.
        let bottom = core::ptr::addr_of!(boot_stack_bottom_high) as u64;
        // SAFETY: moves `rsp` to the boot stack's lowest byte, pushes one word
        // into the guard below it and restores `rsp`. Under the kernel root
        // the guard is read-only, so the push faults and the CPU takes `#DF`
        // to the fatal path, which parks; only a guard that took the write
        // returns here, and no byte below `bottom` is live.
        unsafe {
            core::arch::asm!(
                "mov {saved}, rsp",
                "mov rsp, {bottom}",
                "push {saved}",
                "pop rsp",
                bottom = in(reg) bottom,
                saved = out(reg) _,
            );
        }
        fail(Step::PushReturned)
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
