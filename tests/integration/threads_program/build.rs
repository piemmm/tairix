//! The freestanding build, and `threads_tp_<arch>` for the `tls` role's one
//! read through the psABI thread pointer: `TPIDR_EL0`, `tp`, or the `FS`
//! segment base, which user code can address through but not read.

fn main() {
    tairix_buildcfg::emit_freestanding();
    tairix_buildcfg::emit_native_arch("threads_tp");
}
