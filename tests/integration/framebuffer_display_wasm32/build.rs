//! Build script for the wasm32 framebuffer-display browser vertical
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x66, 0x62, 0x77, 0x61, 0x73, 0x6d, 0x64, 0x69, 0x73, 0x70, 0x6c, 0x61, 0x79, 0x71, 0x2e, 0x84,
    0x19, 0x6a, 0x3d, 0xc7, 0x52, 0xab, 0x90, 0x1f, 0x68, 0xd4, 0x0b, 0x37, 0xe2, 0x5c, 0x41, 0x9d,
];

fn main() {
    tairix_itest_harness::emit_target_cfg();
    println!("cargo:rerun-if-changed=build.rs");
    emit_manifest(
        "fb_fixture.rs",
        &Manifest {
            image: "FB_IMAGE",
            seed: &TEST_SEED,
            caps: &[CapabilityId::DRV_LOAD],
            syscall_table_hash: [0x33; 32],
        },
    );
}
