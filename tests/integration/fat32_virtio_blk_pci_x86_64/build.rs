//! Build script for the Stage 5 FAT32-over-virtio_blk-pci QEMU test.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0xfa, 0x32, 0x10, 0x9c, 0x7b, 0x55, 0x2e, 0xd1, 0x84, 0x06, 0xc3, 0x6a, 0x9f, 0x12, 0x47, 0xbb,
    0x30, 0xee, 0x58, 0x21, 0x6d, 0xa4, 0x0f, 0x93, 0x77, 0x1c, 0xb8, 0x42, 0xd9, 0x05, 0x6e, 0x8c,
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
            syscall_table_hash: [0x22; 32],
        },
    );
}
