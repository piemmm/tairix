//! The signed image the gate's host tests load.

use tairix_abi::CapabilityId;
use tairix_itest_harness::driver_image::{emit_manifest, Manifest};

/// The seed the test image is signed with.
const TEST_SEED: [u8; 32] = [
    0x67, 0x61, 0x74, 0x65, 0x64, 0x72, 0x69, 0x76, 0x65, 0x72, 0x5c, 0x31, 0x9e, 0x07, 0xb4, 0x6a,
    0xd2, 0x48, 0x15, 0xc3, 0x7f, 0x2a, 0x91, 0x6e, 0x03, 0xbd, 0x58, 0xe4, 0x26, 0x9f, 0x70, 0x1b,
];

fn main() {
    emit_manifest(
        "gate_fixture.rs",
        &Manifest {
            image: "GATE_IMAGE",
            seed: &TEST_SEED,
            caps: &[CapabilityId::DRV_LOAD],
            syscall_table_hash: [0x5A; 32],
        },
    );
}
