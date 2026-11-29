//! Build script: the aarch64 `virt` vertical build, its two-core tree
//! embedded.

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build(tairix_test_board_wire::TLB_CPUS);
}
