//! The anonymous-memory and heap programs, built for the target this crate is,
//! as `MEM_MAP_RXE` and `HEAP_RXE`.

use tairix_itest_harness::program_fixture::{emit_images, Image};

fn main() {
    tairix_itest_harness::emit_target_cfg();
    emit_images(
        "program_rxe.rs",
        &tairix_kernel_syscall::SYSCALL_TABLE_HASH,
        &[
            Image {
                name: "MEM_MAP_RXE",
                description: "the anonymous-memory program",
                package: "tairix-test-mem-map",
            },
            Image {
                name: "HEAP_RXE",
                description: "the heap program",
                package: "tairix-test-heap",
            },
        ],
    );
}
