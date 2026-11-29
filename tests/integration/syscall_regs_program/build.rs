//! `regs` and `regs_<arch>` on a native target, where the probe names each
//! instruction set's registers in its own spelling; elsewhere it is an inert
//! host stub.

fn main() {
    tairix_buildcfg::emit_native_arch("regs");
}
