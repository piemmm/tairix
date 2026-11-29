//! The client-frame determinism vertical
//! (`tests/integration/determinism_vertical`) on the riscv64 `virt` board.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_itest_port_kernel::Boot;
    use tairix_test_determinism_vertical::{run, ClientFrame};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    fn main(_boot: Boot) -> ! {
        run::<ClientFrame>()
    }
}

#[cfg(not(itest_riscv64))]
fn main() {}
