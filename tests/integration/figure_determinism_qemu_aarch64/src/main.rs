//! The figure determinism vertical (`tests/integration/determinism_vertical`)
//! on the aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_itest_port_kernel::Boot;
    use tairix_test_determinism_vertical::{run, Figure};

    tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
    tairix_itest_port_kernel::serial_panic!();
    tairix_itest_port_kernel::entry!(main);

    fn main(_boot: Boot) -> ! {
        run::<Figure>()
    }
}

#[cfg(not(itest_aarch64))]
fn main() {}
