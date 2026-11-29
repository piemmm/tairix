//! The freestanding build, and `mem_pin_aarch64` for the migration role's
//! register check.

fn main() {
    tairix_buildcfg::emit_freestanding();
    tairix_buildcfg::emit_native_arch("mem_pin");
}
