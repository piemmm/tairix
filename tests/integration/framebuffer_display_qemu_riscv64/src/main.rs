//! Stage 4 first-driver QEMU vertical: the framebuffer-display vertical
//! (`tests/integration/framebuffer_display_vertical`) over the production boot
//! on the riscv64 `virt` board.

#![cfg_attr(itest_riscv64, no_std)]
#![cfg_attr(itest_riscv64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_riscv64)]
mod kernel {
    use tairix_fwcfg::MmioDma;
    use tairix_itest_driver_gate::SignedImage;
    use tairix_kernel_mem::PhysMap;
    use tairix_test_framebuffer_display_vertical::{tree, Board, Shown, Step};

    include!(concat!(env!("OUT_DIR"), "/fb_fixture.rs"));

    /// The riscv64 `virt` board.
    struct Riscv64;

    impl Board for Riscv64 {
        type FwCfg = MmioDma;
        const IMAGE: SignedImage = SignedImage {
            image: FB_IMAGE,
            signer: TRUSTED_SIGNER_PUBKEY,
            table_hash: SYSCALL_TABLE_HASH,
        };

        fn fw_cfg() -> Result<MmioDma, Step> {
            let fdt = tree()?;
            // SAFETY: every root the kernel runs under identity-maps the
            // board's device registers and its RAM, and nothing else drives
            // `fw_cfg`.
            unsafe { MmioDma::from_dtb(&fdt) }.map_err(|_| Step::FwCfg)
        }

        fn ram() -> &'static dyn PhysMap {
            &tairix_kernel::riscv64::spawn_producer::SPAWN_TABLE_PHYSMAP
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Shown<Riscv64>);
}

#[cfg(not(itest_riscv64))]
fn main() {}
