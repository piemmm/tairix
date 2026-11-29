//! Link the aarch64 `virt` layout and embed its four-CPU tree, which the
//! chassis discovers the board from.

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build(4);
}
