//! Build-time generator for the Stage 4 PS/2 QEMU integration fixture.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x70, 0x73, 0x32, 0x6b, 0x12, 0x9a, 0x44, 0x7e, 0xc3, 0x05, 0x6d, 0x88, 0x2f, 0xb1, 0xe4, 0x10,
    0x55, 0x9c, 0x0d, 0x73, 0xa6, 0x21, 0x4f, 0x98, 0x3b, 0x60, 0xd2, 0x17, 0x84, 0xcc, 0x09, 0x5e,
];

fn main() {
    tairix_itest_harness::emit_target_cfg();
    println!("cargo:rerun-if-changed=build.rs");
    tairix_itest_harness::link_x86_64_kernel_layout();
    emit_manifest(
        "ps2_fixture.rs",
        &Manifest {
            image: "PS2_IMAGE",
            seed: &TEST_SEED,
            caps: &[CapabilityId::DRV_LOAD],
            syscall_table_hash: [0x22; 32],
        },
    );
}
