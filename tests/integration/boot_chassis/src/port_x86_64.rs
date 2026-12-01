//! The QEMU x86_64 machine's boot entry.

/// `kernel_main` booting the production pipeline from the boot protocol's
/// information block, with the production PID 1 spawn seam unless another is
/// named.
#[doc(hidden)]
#[macro_export]
macro_rules! __boot_entry {
    ($log:expr, $audit:expr, $level:expr, [], [], [], [$($before:path)?]) => {
        /// The boot trampoline's entry.
        ///
        /// # Safety
        ///
        /// Called once, by the trampoline on the BSP with interrupts
        /// disabled, with the address it received.
        #[no_mangle]
        pub unsafe extern "C" fn kernel_main(boot_info: u64) -> ! {
            $($before();)?
            // SAFETY: this entry's own contract is `boot`'s.
            unsafe { $crate::__kernel::boot(boot_info, &ALLOCATOR, $log, $audit, $level) }
        }
    };
    ($log:expr, $audit:expr, $level:expr, [], [], [$init_spawn:expr], [$($before:path)?]) => {
        /// The boot trampoline's entry.
        ///
        /// # Safety
        ///
        /// Called once, by the trampoline on the BSP with interrupts
        /// disabled, with the address it received.
        #[no_mangle]
        pub unsafe extern "C" fn kernel_main(boot_info: u64) -> ! {
            $($before();)?
            // SAFETY: this entry's own contract is `boot_with_init`'s.
            unsafe {
                $crate::__kernel::boot_with_init(
                    boot_info,
                    &ALLOCATOR,
                    $log,
                    $audit,
                    $level,
                    $init_spawn,
                )
            }
        }
    };
}
