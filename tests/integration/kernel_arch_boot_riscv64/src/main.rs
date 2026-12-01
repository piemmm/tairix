//! Stage 4.D Item 4 QEMU integration test: the production riscv64 `virt` boot
//! completes with every hart the run gives it online, its kernel heap grows
//! past the bootstrap region, and its fatal-fault slot is filled.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_test_kernel_arch_boot_vertical::{BootCompleted, Port, Production, CPUS};

    /// The `virt` board, whose boot starts every hart the run gives it.
    struct Virt;

    impl Port for Virt {
        const SECONDARIES: u32 = CPUS - 1;
    }

    // `ALLOCATOR` is the boot heap the chassis defines.
    tairix_itest_boot_chassis::observed_kernel!(
        BootCompleted<Virt, Production> = BootCompleted::new(Virt, Production::new(&ALLOCATOR))
    );
}

#[cfg(not(itest_riscv64))]
fn main() {}
