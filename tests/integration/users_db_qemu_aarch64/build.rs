//! Build script for the `plans/PI.md` P11 users-database (aarch64) QEMU
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x75, 0x73, 0x65, 0x72, 0x73, 0x64, 0x62, 0x31, 0x4e, 0xb2, 0x07, 0x9c, 0x53, 0xe8, 0x2d, 0x16,
    0xaf, 0x60, 0x3b, 0xd1, 0x88, 0x24, 0x97, 0x5a, 0x0e, 0xc3, 0x71, 0x4d, 0xfa, 0x19, 0x86, 0x32,
];

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build(1);
    emit_manifest(
        "rxe_fixture.rs",
        &Manifest {
            image: "RXE_IMAGE",
            seed: &TEST_SEED,
            caps: &[CapabilityId::DRV_LOAD, CapabilityId::MEM_DMA],
            syscall_table_hash: [0x2B; 32],
        },
    );
}
