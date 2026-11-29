//! `plans/OPEN-DEFECTS.md` D146 on x86_64: a page fault in a kernel that
//! links only the port and installs no fault handler is reported, and the
//! run ends on the report.
//!
//! The kernel reads an address of the user half, which nothing maps. The
//! port's boot entry installed its exception tables, so
//! the `#PF` reaches the fatal path instead of triple-faulting through the
//! invalid IDTR `boot.s` leaves, and with no handler installed the port
//! writes its own report. The harness passes the run only if it stopped on
//! that report's record naming the vector, the error code and `CR2`, which
//! it ends the run on the moment it lands.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_itest_finisher::failure_table;
    use tairix_itest_port_kernel::Boot;
    use tairix_test_fatal_wire::X86_64_UNMAPPED;

    failure_table! {
        enum Step {
            ReadReturned = 1 => "the read of an unmapped address returned instead of faulting",
        }
    }

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(run);

    fn run(_boot: Boot) -> ! {
        tairix_itest_port_kernel::note("fatal_fault: reading an unmapped user-half address");
        // SAFETY: nothing maps the address, so the read raises a `#PF` the
        // boot tables route to the fatal path, which parks the CPU.
        let _ = unsafe { core::ptr::read_volatile(X86_64_UNMAPPED as *const u8) };
        tairix_itest_port_kernel::fail(Step::ReadReturned)
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
