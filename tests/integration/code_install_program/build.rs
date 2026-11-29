//! The freestanding build, and `code_install_<arch>`: the compiler role
//! assembles a function, which has no architecture-neutral spelling.

fn main() {
    tairix_buildcfg::emit_freestanding();
    tairix_buildcfg::emit_native_arch("code_install");
}
