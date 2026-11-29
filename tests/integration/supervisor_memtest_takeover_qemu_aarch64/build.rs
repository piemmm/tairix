//! Build script: the aarch64 `virt` vertical build.

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build(tairix_test_kernel_arch_boot_wire::CPUS);
}
