//! Build script for the Stage 4 framebuffer-display (riscv64) QEMU
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x66, 0x62, 0x75, 0x66, 0x64, 0x69, 0x73, 0x70, 0x6c, 0x61, 0x79, 0x14, 0xa3, 0x5c, 0x21, 0xd8,
    0x47, 0x9b, 0x30, 0x6e, 0xc2, 0x11, 0x88, 0x5f, 0x2a, 0xb6, 0x0d, 0x73, 0xe9, 0x40, 0x1c, 0x55,
];

fn main() {
    tairix_itest_harness::riscv64_virt_guest_build();
    emit_manifest(
        "fb_fixture.rs",
        &Manifest {
            image: "FB_IMAGE",
            seed: &TEST_SEED,
            caps: &[CapabilityId::DRV_LOAD],
            syscall_table_hash: [0x22; 32],
        },
    );
}
