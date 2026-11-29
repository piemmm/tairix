//! Build script for the virtio-crypto accelerator (aarch64) QEMU test.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x61, 0x61, 0x72, 0x63, 0x68, 0x61, 0x63, 0x63, 0x65, 0x6c, 0x5f, 0x76, 0x63, 0x72, 0x79, 0x4b,
    0x1f, 0x8d, 0x63, 0xa2, 0x07, 0xc4, 0x39, 0xe1, 0x5b, 0x90, 0x2e, 0x76, 0xd8, 0x41, 0xba, 0x03,
];

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build(1);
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
