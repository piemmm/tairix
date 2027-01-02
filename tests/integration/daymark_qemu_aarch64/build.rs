//! Build script: the aarch64 `virt` vertical build, its tree describing the RAM the runner
//! gives the guest, and the id the demo records a held moment's picture under.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build_with_ram(
        1,
        tairix_test_board_wire::GPU_CLIENT_RAM_MIB,
    );
    let out_dir = env::var_os("OUT_DIR").expect("OUT_DIR set by cargo");
    let shown = tairix_daymark::record::HELD_SHOWN.0;
    fs::write(
        PathBuf::from(out_dir).join("record.rs"),
        format!("const HELD_SHOWN: EventId = EventId({shown});\n"),
    )
    .expect("write record.rs");
}
