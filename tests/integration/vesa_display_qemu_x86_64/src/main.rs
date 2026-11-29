//! Stage 4 first-driver QEMU vertical: the framebuffer-display vertical
//! (`tests/integration/framebuffer_display_vertical`) over the production boot
//! on the QEMU x86_64 machine, the surface handed to the vesa driver as the
//! VBE mode a bootloader's query reports.

#![cfg_attr(itest_x86_64, no_std)]
#![cfg_attr(itest_x86_64, no_main)]
#![deny(missing_docs)]

#[cfg(itest_x86_64)]
mod kernel {
    use tairix_abi::{DriverError, DriverHandle, DriverHost, PortIo};
    use tairix_arch_x86_64::paging::KERNEL_VMA_BASE;
    use tairix_arch_x86_64::pio::x86_port_io;
    use tairix_display::testkit::HeapMemory;
    use tairix_display::{Framebuffer, FramebufferConfig};
    use tairix_fwcfg::DmaAddressRegister;
    use tairix_itest_driver_gate::SignedImage;
    use tairix_kernel::x86_64::spawn_producer::SPAWN_TABLE_PHYSMAP;
    use tairix_kernel_mem::{PhysAddr, PhysMap};
    use tairix_test_framebuffer_display_vertical::{mode_info_block, Board, Shown, Step};

    include!(concat!(env!("OUT_DIR"), "/vesa_fixture.rs"));

    /// The I/O port of the `fw_cfg` DMA address register's most-significant
    /// half (QEMU `fw_cfg` specification, x86 locations).
    const DMA_ADDR_HIGH_PORT: u16 = 0x514;
    /// The I/O port of its least-significant half, whose write starts the
    /// transfer.
    const DMA_ADDR_LOW_PORT: u16 = 0x518;

    /// The `fw_cfg` DMA address register over the PC's I/O ports.
    struct IoPortDma;

    impl DmaAddressRegister for IoPortDma {
        fn to_physical(&self, virt: u64) -> u64 {
            if let Some(phys) = virt.checked_sub(KERNEL_VMA_BASE) {
                return phys;
            }
            // An address outside the direct map names no frame; one no device
            // can reach fails the transfer rather than aiming it elsewhere.
            usize::try_from(virt)
                .ok()
                .and_then(|virt| SPAWN_TABLE_PHYSMAP.reverse(virt))
                .map_or(u64::MAX, PhysAddr::as_u64)
        }

        fn write_dma_address(&self, dma_phys: u64) {
            let io = x86_port_io();
            let high = u32::try_from(dma_phys >> 32).unwrap_or(u32::MAX);
            let low = u32::try_from(dma_phys & u64::from(u32::MAX)).unwrap_or(u32::MAX);
            // The register is big-endian; the high half goes first, the low
            // half's write starts the transfer.
            io.write32(DMA_ADDR_HIGH_PORT, high.to_be());
            io.write32(DMA_ADDR_LOW_PORT, low.to_be());
        }
    }

    /// The PC, whose display driver decodes the VBE mode a bootloader hands it.
    struct X86_64;

    impl Board for X86_64 {
        type FwCfg = IoPortDma;
        const IMAGE: SignedImage = SignedImage {
            image: VESA_IMAGE,
            signer: TRUSTED_SIGNER_PUBKEY,
            table_hash: SYSCALL_TABLE_HASH,
        };

        fn fw_cfg() -> Result<IoPortDma, Step> {
            Ok(IoPortDma)
        }

        fn ram() -> &'static dyn PhysMap {
            &SPAWN_TABLE_PHYSMAP
        }

        fn register(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
            tairix_drv_display_vesa::register(host)
        }

        fn open(
            host: &dyn DriverHost,
            config: FramebufferConfig,
            memory: HeapMemory,
        ) -> Result<Framebuffer<'_, HeapMemory>, DriverError> {
            let block = mode_info_block(config).ok_or(DriverError::Unsupported)?;
            tairix_drv_display_vesa::open(host, &block, memory)
        }
    }

    tairix_itest_boot_chassis::observed_kernel!(Shown<X86_64>);
}

#[cfg(not(itest_x86_64))]
fn main() {}
