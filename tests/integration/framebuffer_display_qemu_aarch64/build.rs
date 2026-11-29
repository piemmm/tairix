//! Build script for the Stage W11-B framebuffer-display (aarch64) QEMU
//!
//! The target's layout, and the signed manifest-only driver image the
//! vertical's load gate admits.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

const TEST_SEED: [u8; 32] = [
    0x66, 0x62, 0x61, 0x72, 0x6d, 0x36, 0x34, 0x64, 0x69, 0x73, 0x70, 0x27, 0xb1, 0x4e, 0x9a, 0x33,
    0xc5, 0x08, 0x72, 0x1d, 0xe6, 0x4b, 0x90, 0x82, 0x3f, 0xa7, 0x16, 0x5c, 0xd0, 0x29, 0x84, 0x6b,
];

fn main() {
    tairix_itest_harness::aarch64_virt_guest_build(1);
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
