//! The pool.

use alloc::boxed::Box;
use core::alloc::Layout;
use core::ptr::NonNull;

use tairix_itest_port_kernel::frame_phys;
use tairix_kernel_mem::{
    BootMemoryMap, FrameAllocator, MemoryRegion, PhysAddr, PhysMap, RegionKind, PAGE_SIZE,
};

/// What every byte of the pool holds before the kernel writes it: set bits
/// throughout, as RAM is not zero at power-on, so code that reads memory it
/// never wrote finds a value no zeroed heap would hand it.
const POISON: u8 = 0xA5;

/// Pages of the heap the production frame allocator hands out, and the map
/// from their physical addresses back to the heap they lie in.
pub struct HeapPool {
    frames: FrameAllocator,
    base: NonNull<u8>,
    phys: u64,
    len: usize,
}

// SAFETY: `base` is only offset into the pool, never dereferenced here, and
// the allocator hands each frame of the pool out to one holder at a time.
unsafe impl Send for HeapPool {}
// SAFETY: as for `Send`; nothing in the pool is mutated through `&self`
// but the allocator, which synchronises itself.
unsafe impl Sync for HeapPool {}

impl HeapPool {
    /// The production frame allocator over the pool.
    #[must_use]
    pub fn frames(&self) -> &FrameAllocator {
        &self.frames
    }
}

impl PhysMap for HeapPool {
    fn translate(&self, phys: PhysAddr, len: usize) -> Option<NonNull<u8>> {
        let offset = usize::try_from(phys.as_u64().checked_sub(self.phys)?).ok()?;
        (offset.checked_add(len)? <= self.len)
            // SAFETY: `offset + len` lies within the pool's allocation.
            .then(|| unsafe { self.base.byte_add(offset) })
    }

    // The pool serves only the QEMU boards, whose masters and instruction
    // fetch are coherent with the CPU's caches, as `DirectPhysMap` states for
    // them.
    fn clean_invalidate(&self, _phys: PhysAddr, _len: usize) {}

    fn cleans_caches(&self) -> bool {
        false
    }

    fn sync_instruction_cache(&self, _phys: PhysAddr, _len: usize) {}

    fn fence_instruction_fetch(&self) -> bool {
        true
    }
}

/// `frames` pages of the heap, held for the rest of the run; [`None`] when
/// the heap has no room.
#[must_use]
pub fn heap_pool(frames: usize) -> Option<&'static HeapPool> {
    let len = frames.checked_mul(PAGE_SIZE).filter(|&len| len != 0)?;
    let layout = Layout::from_size_align(len, PAGE_SIZE).ok()?;
    // SAFETY: `layout` is non-zero-sized.
    let base = NonNull::new(unsafe { alloc::alloc::alloc(layout) })?;
    // SAFETY: `base` is the `len`-long allocation just made, which nothing
    // else names.
    unsafe { base.as_ptr().write_bytes(POISON, len) };
    let phys = frame_phys(base.addr().get() as u64);
    let mut memory_map = BootMemoryMap::new();
    memory_map.push(MemoryRegion {
        start: PhysAddr::new(phys),
        length: len as u64,
        kind: RegionKind::Usable,
    });
    let frames = FrameAllocator::new(&memory_map).ok()?;
    Some(Box::leak(Box::new(HeapPool {
        frames,
        base,
        phys,
        len,
    })))
}
