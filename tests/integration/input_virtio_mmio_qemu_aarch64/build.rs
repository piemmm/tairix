//! Build script for the Stage W11-B virtio-input-mmio (aarch64) QEMU test.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x61, 0x61, 0x72, 0x63, 0x68, 0x69, 0x6e, 0x70, 0x75, 0x74, 0x5f, 0x76, 0x69, 0x6f, 0x31, 0x9c,
    0x4d, 0x2b, 0xe7, 0x06, 0x83, 0xa1, 0x55, 0xff, 0x18, 0x6c, 0xb0, 0x39, 0xd4, 0x72, 0x0e, 0x95,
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
