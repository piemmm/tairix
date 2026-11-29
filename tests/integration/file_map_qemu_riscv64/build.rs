//! Link the riscv64 `virt` layout; the firmware hands the kernel its tree.

fn main() {
    tairix_itest_harness::riscv64_virt_guest_build();
}
