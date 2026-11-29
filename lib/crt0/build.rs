//! Selects the `_start` trampoline `tairix-crt0` compiles in:
//! `crt0_native_<arch>` on a native Tier-1 target; anywhere else only the
//! host-testable marshalling core compiles.

fn main() {
    tairix_buildcfg::emit_native_arch("crt0_native");
}
