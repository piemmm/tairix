//! `wild_fault_x86_64` on the x86_64 target, where two roles raise an invalid
//! opcode and a privileged instruction, which have no architecture-neutral
//! spelling; elsewhere it is an inert host stub.

fn main() {
    tairix_buildcfg::emit_native_arch("wild_fault");
}
