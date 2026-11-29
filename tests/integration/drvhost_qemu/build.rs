//! Build-time generator for the Stage 4 QEMU integration test fixture.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x42, 0x6e, 0x47, 0x2c, 0x90, 0x12, 0xd1, 0x35, 0x99, 0xa0, 0x77, 0x80, 0x6a, 0xa3, 0x21, 0x18,
    0x73, 0xd6, 0xc0, 0x55, 0xe2, 0xb1, 0x47, 0x83, 0x18, 0x44, 0x91, 0x55, 0xee, 0x66, 0x9c, 0x0a,
];

fn main() {
    tairix_itest_harness::emit_target_cfg();
    println!("cargo:rerun-if-changed=build.rs");
    tairix_itest_harness::link_x86_64_kernel_layout();
    emit_manifest(
        "mock_fixture.rs",
        &Manifest {
            image: "MOCK_IMAGE",
            seed: &TEST_SEED,
            caps: &[],
            syscall_table_hash: [0x11; 32],
        },
    );
}
