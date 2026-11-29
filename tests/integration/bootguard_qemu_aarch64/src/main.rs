//! The boot-stack guard vertical (`tests/integration/bootguard`) on the
//! aarch64 `virt` board, whose kernel root maps the guard read-only.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::backtrace::Backtracer;
    use tairix_arch_aarch64::paging;
    use tairix_arch_api::CpuStateCapture as _;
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
        // The direct map's alias of the image's RAM writes the guard.
        let writable = paging::physmap_virt(paging::image_phys(bottom));
        // SAFETY: the linker script reserves `[low, bottom)` as this CPU's
        // boot-stack guard and nothing else claims it, and `writable` is the
        // same bytes; this kernel is the only thing running, so the checks'
        // write-and-restore is unraced.
        unsafe { tairix_itest_bootguard::run(bt.boot_stack_guard(), low, bottom, sp, writable) }
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
