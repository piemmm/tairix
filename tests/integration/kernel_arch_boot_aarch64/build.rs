//! Build script for the aarch64 production-boot QEMU vertical: the `virt`
//! linker script, and for each binary the tree of the board it boots — a
//! GICv2 `virt` on the baseline model, which lacks PAN, and a GICv3 one on the
//! default — declaring the CPUs the run starts.

use tairix_itest_harness::{Board, InterruptControllers, BASELINE_CPU};
use tairix_test_kernel_arch_boot_wire::CPUS;

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build_trees(&[
        ("dtb_fixture", Board::default().with_cpu(BASELINE_CPU), CPUS),
        (
            "gicv3_tree",
            Board::default().with_interrupts(InterruptControllers::Gicv3),
            CPUS,
        ),
    ]);
}
