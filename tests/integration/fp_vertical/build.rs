//! The probe and entry-hygiene programs, built for the target this crate is,
//! as `PROBE_RXE` and `HYGIENE_RXE`.

use tairix_itest_harness::program_fixture::{emit_images, Image};

fn main() {
    tairix_itest_harness::emit_target_cfg();
    emit_images(
        "program_rxe.rs",
        &tairix_kernel_syscall::SYSCALL_TABLE_HASH,
        &[
            Image {
                name: "PROBE_RXE",
                description: "the floating-point probe",
                package: "tairix-test-fp-probe",
            },
            Image {
                name: "HYGIENE_RXE",
                description: "the entry-hygiene program",
                package: "tairix-test-entry-hygiene",
            },
        ],
    );
}
