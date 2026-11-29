//! Stage 4.D Item 4 QEMU integration test: the production riscv64 `virt` boot
//! completes, its kernel heap grows past the bootstrap region, and its
//! fatal-fault slot is filled.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_test_kernel_arch_boot_vertical::{BootCompleted, BootCpuAlone, Production};

    // `ALLOCATOR` is the boot heap the chassis defines.
    tairix_itest_boot_chassis::observed_kernel!(
        BootCompleted<BootCpuAlone, Production> = BootCompleted::new(BootCpuAlone, Production::new(&ALLOCATOR))
    );
}

#[cfg(not(itest_riscv64))]
fn main() {}
