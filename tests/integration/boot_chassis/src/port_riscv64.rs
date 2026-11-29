//! The riscv64 `virt` board's boot entry.

/// `kernel_main` booting the production pipeline from the tree the firmware
/// hands the boot hart.
#[doc(hidden)]
#[macro_export]
macro_rules! __boot_entry {
    ($log:expr, $audit:expr, $level:expr, [], [], [], [$($before:path)?]) => {
        /// The boot trampoline's entry.
        #[no_mangle]
        pub extern "C" fn kernel_main(hartid: u64, dtb: u64) -> ! {
            $($before();)?
            $crate::__kernel::boot(hartid, dtb, &ALLOCATOR, $log, $audit, $level)
        }
    };
}
