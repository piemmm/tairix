//! Build script for the Stage 5 arxfs-over-virtio_blk-pci QEMU test.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x4f, 0x55, 0x53, 0x46, 0x12, 0x9a, 0x33, 0xc7, 0x0b, 0x6e, 0xd4, 0x81, 0x27, 0x5c, 0xae, 0x90,
    0xb1, 0x38, 0x7d, 0xe2, 0x44, 0x09, 0x6b, 0xfa, 0x15, 0xc8, 0x3e, 0x70, 0xa6, 0x92, 0x1d, 0x84,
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
            syscall_table_hash: [0x33; 32],
        },
    );
}
