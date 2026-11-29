//! The boot-stack guard vertical (`tests/integration/bootguard`) on the
//! riscv64 `virt` board, whose boot stack is in use before translation is on,
//! so its guard is poison rather than an unmapped page.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_arch_api::CpuStateCapture as _;
    use tairix_arch_riscv64::backtrace::Backtracer;
    use tairix_itest_port_kernel::Boot;

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    extern "C" {
        /// Lowest address of the boot stack's poison guard (linker script).
        static __boot_stack_guard_bottom: u8;
        /// The boot stack's lowest byte — one past the guard's last.
        static __boot_stack_bottom: u8;
    }

    fn main(_boot: Boot) -> ! {
        let bt = Backtracer::new();
        let sp = bt.capture().sp;
        let low = core::ptr::addr_of!(__boot_stack_guard_bottom) as u64;
        let bottom = core::ptr::addr_of!(__boot_stack_bottom) as u64;
        // SAFETY: the linker script reserves `[low, bottom)` as this hart's
        // boot-stack guard, writable, and nothing else claims it; this kernel
        // is the only thing running, so the checks' write-and-restore is
        // unraced.
        unsafe { tairix_itest_bootguard::run(bt.boot_stack_guard(), low, bottom, sp, bottom) }
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
