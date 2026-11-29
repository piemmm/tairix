//! Build script for the Stage 4.D Item 4 virtio-blk-mmio (riscv64) QEMU
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x72, 0x69, 0x73, 0x63, 0x76, 0x62, 0x6c, 0x6b, 0x33, 0xa7, 0x5e, 0x12, 0x8b, 0xc0, 0x6f, 0x21,
    0xd4, 0x3a, 0x90, 0x77, 0x18, 0xee, 0x52, 0x84, 0x66, 0x1b, 0xa9, 0x05, 0xcd, 0x39, 0x7c, 0x40,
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
