//! Build script for the `plans/ARCHSUPPORT.md` A2 users-database (x86_64)
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x75, 0x73, 0x72, 0x78, 0x38, 0x36, 0x36, 0x34, 0x1b, 0x62, 0xd9, 0x40, 0x8e, 0x27, 0x53, 0xa4,
    0xf1, 0x0c, 0x9a, 0x4d, 0x6e, 0xb7, 0x21, 0x88, 0x35, 0xce, 0x59, 0x02, 0xda, 0x46, 0x93, 0x1f,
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
