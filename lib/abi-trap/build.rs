//! Selects the syscall-trap instruction `tairix-abi-trap` compiles in:
//! `abi_trap_native` and `abi_trap_native_<arch>` on a native Tier-1 target;
//! anywhere else the crate compiles its host trap seam.

fn main() {
    tairix_buildcfg::emit_native_arch("abi_trap_native");
}
