//! The `freestanding` and `itest_<arch>` cfgs this crate's items gate on.

fn main() {
    tairix_itest_harness::emit_target_cfg();
}
