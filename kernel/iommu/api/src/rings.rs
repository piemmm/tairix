//! Ring memory for a unit that is itself a virtio device: what its queues
//! and requests live in.
//!
//! A unit's own DMA is not translated — nothing stands between it and RAM —
//! so a ring's device address is its physical address. Rings are never
//! freed: nothing proves a unit stopped reading them, as with every table a
//! unit was given.

use core::ptr::NonNull;

use tairix_abi::driver::dma::{DmaHost, DmaSlab, PoolId};
use tairix_abi::driver::virtio::VirtioHost;
use tairix_abi::driver::CompletionSignal;
use tairix_abi::DriverError;
use tairix_arch_api::PageTableFrames;

use crate::{Clock, IO_PAGE_SHIFT};

/// Physically contiguous, zeroed ring memory drawn from a frame source, and
/// the clock a unit's waits run on.
pub struct FrameRings<'f> {
    frames: &'f dyn PageTableFrames,
    clock: &'f dyn Clock,
    /// The exclusive physical address the unit's own DMA names up to, which
    /// every ring lies below.
    ceiling: u64,
    pool: PoolId,
}

impl<'f> FrameRings<'f> {
    /// Rings drawn from `frames` below `ceiling`, waits measured on `clock`.
    #[must_use]
    pub fn new(frames: &'f dyn PageTableFrames, clock: &'f dyn Clock, ceiling: u64) -> Self {
        Self {
            frames,
            clock,
            ceiling,
            pool: PoolId::fresh(),
        }
    }
}

impl DmaHost for FrameRings<'_> {
    fn alloc_dma_zeroed(&self, size: usize) -> Result<DmaSlab, DriverError> {
        if size == 0 {
            return Err(DriverError::BufferTooSmall);
        }
        let pages = size.div_ceil(1 << IO_PAGE_SHIFT);
        let order = pages
            .checked_next_power_of_two()
            .ok_or(DriverError::LengthOutOfRange)?
            .trailing_zeros();
        let phys = self
            .frames
            .alloc_block(order, self.ceiling)
            .ok_or(DriverError::OutOfMemory)?;
        let Some(words) = self.frames.block_at(phys, order).and_then(NonNull::new) else {
            // Never handed to the unit, so it goes straight back.
            self.frames.free_block(phys, order);
            return Err(DriverError::DeviceFault);
        };
        // SAFETY: the block spans `2^order` frames, at least `size` bytes,
        // zeroed by its source; it was just handed out to this slab alone and
        // is never returned, so it stays valid and unaliased for the slab's
        // life. The unit masters it untranslated, at its physical address.
        Ok(unsafe { DmaSlab::from_leaked(phys, words.cast(), size, self.pool, 0) })
    }

    fn device_quiesced(&self) {}
}

impl VirtioHost for FrameRings<'_> {
    /// A unit is driven before any task can park, so its family spins on
    /// the clock instead; a wait asked for here makes none.
    fn notify_wait(&self, _queue_index: u16, _timeout_ns: u64) -> CompletionSignal {
        CompletionSignal::TimedOut
    }

    fn now_ns(&self) -> u64 {
        self.clock.now_ns()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hostmem::HostFrames;
    use crate::testunit::Unreachable;

    struct Stopped;

    impl Clock for Stopped {
        fn now_ns(&self) -> u64 {
            7
        }
    }

    #[test]
    fn a_ring_is_zeroed_contiguous_and_at_its_physical_address() {
        let frames = HostFrames::new(0x8000_0000);
        let rings = FrameRings::new(&frames, &Stopped, u64::MAX);
        let mut slab = rings.alloc_dma_zeroed(5000).unwrap();
        assert_eq!(slab.as_bytes().len(), 5000);
        assert!(slab.as_bytes().iter().all(|&byte| byte == 0));
        assert_eq!(slab.device_addr() % 0x2000, 0, "two frames, aligned so");
        slab.as_bytes_mut()[4096] = 0xA5;
        let mut read = [0; 2];
        assert!(frames.read_bytes(slab.device_addr() + 4095, &mut read));
        assert_eq!(
            read,
            [0, 0xA5],
            "what the CPU writes is what the unit reads"
        );
        assert!(!frames.read_bytes(slab.device_addr() + 0x2000 - 1, &mut read));
        assert_eq!(rings.now_ns(), 7);
    }

    #[test]
    fn a_ring_whose_memory_cannot_be_seen_gives_it_back() {
        let frames = HostFrames::new(0x8000_0000);
        let unreachable = Unreachable::new(&frames);
        let rings = FrameRings::new(&unreachable, &Stopped, u64::MAX);
        assert!(matches!(
            rings.alloc_dma_zeroed(4096),
            Err(DriverError::DeviceFault)
        ));
        assert_eq!(unreachable.freed.into_inner(), 1);
    }

    #[test]
    fn a_ring_lies_below_its_ceiling_or_is_not_had() {
        let frames = HostFrames::new(0x8000_0000);
        let rings = FrameRings::new(&frames, &Stopped, 0x8000_2000);
        let slab = rings.alloc_dma_zeroed(8192).unwrap();
        assert_eq!(slab.device_addr(), 0x8000_0000);
        assert!(matches!(
            rings.alloc_dma_zeroed(4096),
            Err(DriverError::OutOfMemory)
        ));
        assert_eq!(frames.live_blocks(), 1, "nothing was taken past it");
    }

    #[test]
    fn an_empty_or_unobtainable_ring_is_refused() {
        let frames = HostFrames::new(0x8000_0000);
        let rings = FrameRings::new(&frames, &Stopped, u64::MAX);
        assert!(matches!(
            rings.alloc_dma_zeroed(0),
            Err(DriverError::BufferTooSmall)
        ));
        frames.limit(1);
        assert!(matches!(
            rings.alloc_dma_zeroed(8192),
            Err(DriverError::OutOfMemory)
        ));
    }
}
