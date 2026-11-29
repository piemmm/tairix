//! Build script for the virtio-input pointer-button (aarch64) QEMU test.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x61, 0x61, 0x72, 0x63, 0x68, 0x70, 0x74, 0x72, 0x62, 0x74, 0x6e, 0x5f, 0x76, 0x69, 0x6f, 0x31,
    0x7a, 0x39, 0xc4, 0x1d, 0x84, 0x52, 0xa0, 0xfe, 0x27, 0x6b, 0xb1, 0x3a, 0xd5, 0x71, 0x0f, 0x96,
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
