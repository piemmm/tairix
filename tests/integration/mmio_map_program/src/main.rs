//! The mmio vertical's program (`tests/integration/mmio_vertical`): a driver
//! for a virtio-MMIO transport on the production driver runtime. It maps the
//! register window its node was granted and reads the transport's
//! `MagicValue` through it, carves a buffer under its DMA grant and proves it
//! zeroed and writable, and is refused a sub-window escaping its window and a
//! handle it was never minted. It exits 0 on a pass and with a status of its
//! own for each failure.
//!
//! On the host it is an inert stub.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

#[cfg(freestanding)]
mod program {
    use tairix_abi::driver::DmaHost;
    use tairix_abi::hwtree::HwResourceKind;
    use tairix_abi::{Errno, MmioMapper, PAGE_SIZE};
    use tairix_drvrt::{RtDriverHost, RtGrantSyscalls};
    use tairix_test_mmio_wire::CAPABILITIES;

    /// The virtio-MMIO `MagicValue`: "virt", read little-endian.
    const MAGIC: u32 = 0x7472_6976;

    /// One register's width.
    const REGISTER: usize = 4;

    const SENTINEL: u8 = 0x5A;

    const NO_HOST: i32 = 10;
    const NO_WINDOW: i32 = 11;
    const UNMAPPED: i32 = 12;
    const NOT_THE_DEVICE: i32 = 13;
    const NO_DMA_GRANT: i32 = 14;
    const NOT_CARVED: i32 = 15;
    const NOT_ZEROED: i32 = 16;
    const DEVICE_ADDRESS: i32 = 17;
    const ESCAPED: i32 = 18;
    const FORGED: i32 = 19;

    fn main() -> i32 {
        let caps = CAPABILITIES.into_iter().collect();
        let Ok(host) = RtDriverHost::from_grants_query(caps, RtGrantSyscalls, None) else {
            return NO_HOST;
        };
        let Some(window) = host
            .resources()
            .find(|resource| resource.register_window_base().is_some())
            .copied()
        else {
            return NO_WINDOW;
        };
        let (Some(base), Ok(len), Some(handle)) = (
            window.register_window_base(),
            usize::try_from(window.length()),
            host.grant_handle(&window),
        ) else {
            return NO_WINDOW;
        };
        let Ok(regs) = host.map_window(base, len) else {
            return UNMAPPED;
        };
        if regs.read_u32(0) != Ok(MAGIC) {
            return NOT_THE_DEVICE;
        }

        let dma = host
            .resources()
            .find(|resource| resource.kind() == Some(HwResourceKind::Dma));
        let Some(Ok(dma_len)) = dma.map(|dma| usize::try_from(dma.length())) else {
            return NO_DMA_GRANT;
        };
        let Ok(mut buffer) = host.alloc_dma_zeroed(dma_len) else {
            return NOT_CARVED;
        };
        // The kernel poisons the frames it is handed, so only its zeroing
        // clears them.
        if buffer.as_bytes().iter().any(|&byte| byte != 0) {
            return NOT_ZEROED;
        }
        // A store to a page mapped without write access ends the program.
        buffer.as_bytes_mut().fill(SENTINEL);
        let device = buffer.device_addr();
        if device == 0 || device % PAGE_SIZE as u64 != 0 {
            return DEVICE_ADDRESS;
        }
        drop(buffer);

        let Some(straddling_the_end) = window.length().checked_sub(REGISTER as u64 / 2) else {
            return NO_WINDOW;
        };
        if tairix_rt::mmio_map(handle, straddling_the_end, REGISTER, None)
            != Errno::OutOfRange.to_syscall()
        {
            return ESCAPED;
        }
        let never_minted = host
            .resources()
            .filter_map(|resource| host.grant_handle(resource))
            .max()
            .and_then(|last| last.checked_add(1));
        let Some(never_minted) = never_minted else {
            return FORGED;
        };
        if tairix_rt::mmio_map(never_minted, 0, REGISTER, None) != Errno::NotFound.to_syscall() {
            return FORGED;
        }
        0
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
