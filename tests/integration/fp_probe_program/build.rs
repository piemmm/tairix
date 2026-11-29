//! `fp_probe` and `fp_probe_<arch>` on a native target, where the program
//! names vector and floating-point registers in each instruction set's own
//! spelling; elsewhere it is an inert host stub.

fn main() {
    tairix_buildcfg::emit_native_arch("fp_probe");
}
