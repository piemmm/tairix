//! The boot-stack guard vertical (`tests/integration/bootguard`) on the QEMU
//! x86_64 machine, whose kernel window maps the guard read-only.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_arch_api::CpuStateCapture as _;
    use tairix_arch_x86_64::backtrace::Backtracer;
    use tairix_arch_x86_64::paging::{physmap_virt, KERNEL_VMA_BASE};
    use tairix_itest_port_kernel::Boot;

    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    extern "C" {
        /// Lowest address of the boot stack's poison guard, through the
        /// kernel window (`linker.ld` derives it from `boot.s`).
        static boot_stack_guard_bottom_high: u8;
        /// The boot stack's lowest byte — one past the guard's last.
        static boot_stack_bottom_high: u8;
    }

    fn main(_boot: Boot) -> ! {
        let bt = Backtracer::new();
        let sp = bt.capture().sp;
        let low = core::ptr::addr_of!(boot_stack_guard_bottom_high) as u64;
        let bottom = core::ptr::addr_of!(boot_stack_bottom_high) as u64;
        // The direct map's alias of the same bytes writes the guard.
        let writable = physmap_virt(bottom - KERNEL_VMA_BASE);
        // SAFETY: `boot.s` reserves `[low, bottom)` as the BSP's boot-stack
        // guard and nothing else claims it, and `writable` is its stack-bottom
        // byte through the direct map, which the floor covers; this kernel is
        // the only thing running, so the checks' write-and-restore is
        // unraced.
        unsafe { tairix_itest_bootguard::run(bt.boot_stack_guard(), low, bottom, sp, writable) }
    }
}

#[cfg(not(itest_x86_64))]
fn main() {}
