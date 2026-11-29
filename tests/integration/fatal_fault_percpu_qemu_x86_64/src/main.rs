//! `plans/OPEN-DEFECTS.md` D146 on x86_64, for the per-CPU tables: a page
//! fault taken after the kernel has loaded its own descriptor tables, with no
//! fault handler installed, is reported and the run ends on the report.
//!
//! `percpu::init` replaces the boot tables, so a table it built that routed
//! nothing would park the CPU silently on the first fault from then on. The
//! kernel loads its per-CPU tables and then reads an address of the user half,
//! which nothing maps; the harness passes the run only if it stopped on the
//! record naming the vector, the error code and `CR2`.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_x86_64::percpu;
    use tairix_itest_finisher::failure_table;
    use tairix_itest_port_kernel::{fail, note, Boot};
    use tairix_test_fatal_wire::X86_64_UNMAPPED;

    failure_table! {
        enum Step {
            Register = 1 => "the per-CPU storage could not be registered",
            Init = 2 => "percpu::init refused the boot CPU",
            ReadReturned = 3 => "the read of an unmapped address returned instead of faulting",
        }
    }

    /// The one CPU's descriptor tables, which `percpu::init` fills.
    static PER_CPU_STORAGE: percpu::PerCpuStorage<1> = percpu::PerCpuStorage::new();

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(run);

    fn run(_boot: Boot) -> ! {
        if PER_CPU_STORAGE.register().is_err() {
            fail(Step::Register);
        }
        // SAFETY: the boot CPU, once, with interrupts disabled since the
        // trampoline.
        if unsafe { percpu::init(0) }.is_err() {
            fail(Step::Init);
        }
        note("fatal_fault_percpu: reading an unmapped user-half address");
        // SAFETY: nothing maps the address, so the read raises a `#PF` the
        // per-CPU table routes to the fatal path, which parks the CPU.
        let _ = unsafe { core::ptr::read_volatile(X86_64_UNMAPPED as *const u8) };
        fail(Step::ReadReturned)
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
