//! Build script: the aarch64 `virt` vertical build, its one-CPU tree
//! embedded.

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build(1);
}
