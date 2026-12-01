//! Selects the syscall-trap instruction `tairix-abi-trap` compiles in:
//! `abi_trap_native` and `abi_trap_native_<arch>` on a native Tier-1 target;
//! anywhere else the crate compiles its host trap seam, and
//! `abi_trap_host_futex` where a host thread can block, for the host's own
//! futex. It declares `loom` too, the cfg `cargo xtask loom` builds the host
//! futex's models under.

fn main() {
    tairix_buildcfg::emit_native_arch("abi_trap_native");
    tairix_buildcfg::emit_host_can_block("abi_trap_host_futex");
    println!("cargo:rustc-check-cfg=cfg(loom)");
}
