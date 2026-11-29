//! The register probe, built for the target this crate is, as `PROBE_RXE`.

use tairix_itest_harness::program_fixture::{emit_images, Image};

fn main() {
    tairix_itest_harness::emit_target_cfg();
    emit_images(
        "program_rxe.rs",
        &tairix_kernel_syscall::SYSCALL_TABLE_HASH,
        &[Image {
            name: "PROBE_RXE",
            description: "the register probe",
            package: "tairix-test-syscall-regs",
        }],
    );
}
