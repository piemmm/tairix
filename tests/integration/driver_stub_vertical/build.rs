//! The stub driver, built for the target this crate is, as the payload of a
//! signed `kind = UserSpace` image: `DRIVER_IMAGE` and its trust anchor.

use tairix_abi::DriverKind;
use tairix_itest_harness::driver_image::{emit_driver, Driver};

fn main() {
    tairix_itest_harness::emit_target_cfg();
    emit_driver(
        "driver_image.rs",
        &tairix_kernel_syscall::SYSCALL_TABLE_HASH,
        &Driver {
            package: "tairix-test-driver-register-program",
            seed: b"tairix-driver-spawn-vertical/v1!",
            kind: DriverKind::UserSpace,
            caps: &tairix_test_driver_stub_wire::MANIFEST_CAPS,
            // The device manager matches against the candidate the kernel
            // names, so the image needs none of its own.
            bind_keys: &[],
        },
    );
}
