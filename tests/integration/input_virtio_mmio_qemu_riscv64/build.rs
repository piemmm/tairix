//! Build script for the WIRING virtio-input-mmio (riscv64) QEMU test.
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x72, 0x69, 0x73, 0x63, 0x76, 0x69, 0x6e, 0x70, 0x75, 0x74, 0x36, 0x34, 0x2f, 0x76, 0x69, 0x6f,
    0x1b, 0x5d, 0xc4, 0x82, 0x37, 0xa0, 0x6e, 0x19, 0xfd, 0x4c, 0x71, 0x2a, 0xe8, 0x06, 0x93, 0x55,
];

fn main() {
    tairix_itest_harness::riscv64_virt_guest_build();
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
