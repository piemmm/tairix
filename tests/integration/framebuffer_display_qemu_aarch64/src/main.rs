//! Stage W11-B display QEMU vertical: the framebuffer-display vertical
//! (`tests/integration/framebuffer_display_vertical`) over the production boot
//! on the aarch64 `virt` board.

#![cfg_attr(itest_aarch64, no_std)]
#![cfg_attr(itest_aarch64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_aarch64)]
mod kernel {
    use tairix_arch_aarch64::video;
    use tairix_fwcfg::MmioDma;
    use tairix_itest_driver_gate::SignedImage;
    use tairix_kernel_mem::PhysMap;
    use tairix_test_framebuffer_display_vertical::{tree, Board, Shown, Step};

    include!(concat!(env!("OUT_DIR"), "/fb_fixture.rs"));

    /// The aarch64 `virt` board, its `fw_cfg` registers in the direct map.
    struct Aarch64;

    impl Board for Aarch64 {
        type FwCfg = MmioDma;
        const IMAGE: SignedImage = SignedImage {
            image: FB_IMAGE,
            signer: TRUSTED_SIGNER_PUBKEY,
            table_hash: SYSCALL_TABLE_HASH,
        };

        fn fw_cfg() -> Result<MmioDma, Step> {
            video::fw_cfg(&tree()?).ok_or(Step::FwCfg)
        }

        fn ram() -> &'static dyn PhysMap {
            &tairix_kernel::aarch64::spawn_producer::SPAWN_TABLE_PHYSMAP
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Shown<Aarch64>);
}

#[cfg(not(itest_aarch64))]
fn main() {}
