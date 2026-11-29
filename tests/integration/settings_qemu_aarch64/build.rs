//! Build script for the Settings QEMU vertical: the aarch64 `virt` vertical
//! build, and on every target the two spellings the contract borrows
//! (`contract.rs`), from their own definitions, so the guest links neither.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build(1);

    let out_dir = env::var_os("OUT_DIR").expect("OUT_DIR set by cargo");
    let contract = format!(
        "{banner}\
         /// The desktop session's publisher identity: the app-data store its\n\
         /// published settings document is committed into.\n\
         pub const DESKTOP_PUBLISHER: &str = {publisher:?};\n\
         /// The file name the app-data service commits a published document\n\
         /// under.\n\
         pub const PUBLISHED_FILE: &str = {file:?};\n",
        publisher = tairix_wallpaper::PINBOARD_PUBLISHER,
        file = tairix_confd::store::PUBLIC_FILE,
        banner = tairix_itest_harness::program_fixture::BANNER,
    );
    fs::write(PathBuf::from(&out_dir).join("contract.rs"), contract).expect("write contract.rs");
}
