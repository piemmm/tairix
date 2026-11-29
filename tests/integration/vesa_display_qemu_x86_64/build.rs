//! Build script for the Stage 4 vesa-display (x86_64) QEMU vertical.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x76, 0x65, 0x73, 0x61, 0x64, 0x69, 0x73, 0x70, 0x6c, 0x61, 0x79, 0x27, 0xb4, 0x6d, 0x32, 0xe9,
    0x58, 0xac, 0x41, 0x7f, 0xd3, 0x22, 0x99, 0x60, 0x3b, 0xc7, 0x1e, 0x84, 0xfa, 0x51, 0x2d, 0x66,
];

fn main() {
    tairix_itest_harness::emit_target_cfg();
    println!("cargo:rerun-if-changed=build.rs");
    tairix_itest_harness::link_x86_64_kernel_layout();
    emit_manifest(
        "vesa_fixture.rs",
        &Manifest {
            image: "VESA_IMAGE",
            seed: &TEST_SEED,
            caps: &[CapabilityId::DRV_LOAD],
            syscall_table_hash: [0x22; 32],
        },
    );
}
