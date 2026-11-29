//! Build script for the `plans/ARCHSUPPORT.md` A2 root-mount->login
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x72, 0x6f, 0x6f, 0x74, 0x78, 0x38, 0x36, 0x36, 0x34, 0x9d, 0x4c, 0xe7, 0x35, 0x8a, 0x16, 0xb3,
    0xc4, 0x57, 0x2e, 0x90, 0x6b, 0xa1, 0x3f, 0xd8, 0x05, 0x9c, 0x47, 0x12, 0xeb, 0x34, 0x88, 0x6d,
];

fn main() {
    tairix_itest_harness::emit_target_cfg();
    println!("cargo:rerun-if-changed=build.rs");
    tairix_itest_harness::link_x86_64_kernel_layout();
    emit_manifest(
        "rxe_fixture.rs",
        &Manifest {
            image: "RXE_IMAGE",
            seed: &TEST_SEED,
            caps: &[CapabilityId::DRV_LOAD, CapabilityId::MEM_DMA],
            syscall_table_hash: [0x2C; 32],
        },
    );
}
