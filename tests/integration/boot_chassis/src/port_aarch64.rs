//! The aarch64 `virt` board's boot entry.

/// `kernel_main` booting the production pipeline from a tree — the one the
/// vertical's build embedded unless another is named, since QEMU's `-kernel`
/// hands an ELF none — serving the production hardware-tree store unless
/// another source is named.
#[doc(hidden)]
#[macro_export]
macro_rules! __boot_entry {
    ($log:expr, $audit:expr, $level:expr, [], [$($hw_tree:expr)?], [], [$($before:path)?]) => {
        include!(concat!(env!("OUT_DIR"), "/dtb_fixture.rs"));

        $crate::__boot_entry!($log, $audit, $level, [DTB_BLOB], [$($hw_tree)?], [], [$($before)?]);
    };
    ($log:expr, $audit:expr, $level:expr, [$tree:expr], [], [], [$($before:path)?]) => {
        $crate::__boot_entry!(
            $log,
            $audit,
            $level,
            [$tree],
            [&$crate::__kernel::hwtree_store::HW_TREE_SOURCE],
            [],
            [$($before)?]
        );
    };
    ($log:expr, $audit:expr, $level:expr, [$tree:expr], [$hw_tree:expr], [], [$($before:path)?]) => {
        /// The boot trampoline's entry.
        ///
        /// # Safety
        ///
        /// Called once, on the boot CPU, by the arch entry once it has the
        /// CPU on the kernel root.
        #[no_mangle]
        pub unsafe extern "C" fn kernel_main(_dtb: u64) -> ! {
            $($before();)?
            let tree: &'static [u8] = $tree;
            // SAFETY: this entry's own contract is the state `boot` requires,
            // and `tree` is a tree the vertical embeds in its own image.
            unsafe {
                $crate::__kernel::aarch64::boot::boot(
                    tree.as_ptr() as u64,
                    &ALLOCATOR,
                    $log,
                    $audit,
                    $level,
                    $hw_tree,
                )
            }
        }
    };
}
