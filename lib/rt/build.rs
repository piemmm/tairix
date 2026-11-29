//! Selects the `_start` trampoline `tairix-rt` compiles in: `rt_native` and
//! `rt_native_<arch>` on a native Tier-1 target; anywhere else only the
//! host-testable syscall marshalling compiles.

fn main() {
    tairix_buildcfg::emit_native_arch("rt_native");
}
