//! `tp_probe_riscv64` on the riscv64 target, where the program writes the
//! psABI thread pointer as a hostile program would; elsewhere it is an inert
//! host stub.

fn main() {
    tairix_buildcfg::emit_native_arch("tp_probe");
}
