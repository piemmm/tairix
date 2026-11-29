//! Stage 3a (c7-bin) QEMU integration test: the production x86_64 boot
//! completes, its kernel heap grows past the bootstrap region, and its
//! fatal-fault slot is filled.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_test_kernel_arch_boot_vertical::{BootCompleted, BootCpuAlone, Production};

    // `ALLOCATOR` is the boot heap the chassis defines.
    tairix_itest_boot_chassis::observed_kernel!(
        BootCompleted<BootCpuAlone, Production> = BootCompleted::new(BootCpuAlone, Production::new(&ALLOCATOR))
    );
}

#[cfg(not(itest_x86_64))]
fn main() {}
