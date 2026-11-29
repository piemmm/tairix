//! `entry_hygiene` and `entry_hygiene_<arch>` on a native target, where the
//! program captures its registers on entry in each instruction set's own
//! spelling; elsewhere it is an inert host stub.

fn main() {
    tairix_buildcfg::emit_native_arch("entry_hygiene");
}
