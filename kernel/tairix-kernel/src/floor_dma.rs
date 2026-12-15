//! How a device the kernel drives itself — a bootstrap-floor disk — reaches
//! the memory it masters: through the kernel's own domain where a
//! translation unit stands in front of it, physical otherwise, and for a
//! device the kernel lends its driver a host, inside the window a driver of
//! its own would carve under.

use core::ptr::NonNull;

use tairix_abi::driver::dma::{DmaHost, DmaSlab, PoolId, SlabCoherencyFn};
use tairix_abi::hwtree::dma_carve_window;
use tairix_abi::{DmaCoherence, DriverError, HwNode};
use tairix_fdt::DmaReach;
use tairix_kernel_core::iommu::{DmaPath, KERNEL_OWNER};
use tairix_kernel_core::{dma_constraint, translate_device_addr, DmaConstraint, InitSpawnCtx};
use tairix_kernel_mem::{DmaPool, DmaTranslator, PageTable};
use tairix_kernel_sec::captable::TaskCapabilities;
use tairix_kernel_sec::dma::{alloc_dma, DmaGateError};
use tairix_log::Sink;
use tairix_sync::SpinLock;

use crate::iommu_fdt::Slot;

/// Pages of the DMA window a floor virtio driver carves its rings and request
/// buffers from.
pub const WINDOW_PAGES: usize = 64;

/// How a floor device's DMA is confined.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Confinement {
    /// Through the unit standing in front of it, or, where none does, as it
    /// masters physical memory.
    WhereTranslated,
    /// Through the unit standing in front of it, or not at all.
    Translated,
}

/// The domain `node`'s device carves through when a unit translates it: the
/// kernel's own, which no driver can take. [`None`] for one no unit stands in
/// front of, where `confinement` allows it.
///
/// # Errors
///
/// A unit that translates nothing stands in front of it, or none does and
/// `confinement` demands one.
pub fn translator(
    ctx: &dyn InitSpawnCtx,
    node: &HwNode,
    confinement: Confinement,
) -> Result<Option<DmaTranslator>, &'static str> {
    let translation = ctx.dma_translation();
    match translation.map(|translation| (translation, translation.dma_path(node.id()))) {
        Some((translation, DmaPath::Translated { output_limit, .. })) => Ok(Some(DmaTranslator {
            node: node.id(),
            generation: KERNEL_OWNER,
            context: 0,
            domains: translation,
            output_limit,
        })),
        Some((_, DmaPath::Stranded { .. })) => {
            Err("floor: the device is behind a unit that translates nothing")
        }
        _ if confinement == Confinement::Translated => Err("floor: no unit confines the device"),
        _ => Ok(None),
    }
}

/// Whether the kernel's virtio host can serve the device in `slot`: it places
/// buffers anywhere in memory and hands their addresses over unchanged, so no
/// bus may move or bound them, and reaches them through the cached direct map,
/// so the device must snoop the caches or it would read stale rings.
///
/// # Errors
///
/// Why it cannot.
pub fn virtio_host_serves(slot: &Slot<'_>) -> Result<(), &'static str> {
    if slot.reach != Some(DmaReach::IDENTITY) {
        return Err("floor: the slot's buses move or bound its DMA");
    }
    if slot.coherence != DmaCoherence::Snooped {
        return Err("floor: the virtio device does not snoop the caches");
    }
    Ok(())
}

/// The window a host-opened floor driver carves inside: the one a driver of
/// its own would ([`dma_carve_window`]); [`None`], so no DMA, where its node
/// declares none.
#[must_use]
pub fn carve_window(node: &HwNode) -> Option<DmaConstraint> {
    dma_constraint(dma_carve_window(node.resources())?).ok()
}

/// The DMA host a host-opened floor driver carves through: frames of its own
/// pool inside its node's window, addressed as the device's bus sees them.
///
/// Every carve is re-checked against the caller's `CAP_MEM_DMA` and audited
/// by `alloc_dma`, so the host adds no authority. The carves are minted
/// [`DmaSlab::from_leaked`]: the host is leaked to `'static` with the device
/// it serves, so its pool's frames stay the device's for the kernel's life.
pub struct WindowDmaHost<'a, P: PageTable, S: Sink + ?Sized> {
    /// Locked so `&self` can carve; uncontended, as one bring-up carves.
    pool: SpinLock<DmaPool<'a, P>>,
    /// The CPU window the device reaches and the bus address it starts at;
    /// `None` refuses every carve, so the driver moves nothing by DMA.
    window: Option<DmaConstraint>,
    caller: &'a TaskCapabilities,
    audit: &'a S,
    id: PoolId,
    /// The port's cache maintenance, attached to a carve for a device that
    /// does not snoop.
    sync: SlabCoherencyFn,
}

impl<'a, P: PageTable, S: Sink + ?Sized> WindowDmaHost<'a, P, S> {
    /// Carve from `pool` inside `window` for `caller`, auditing on `audit`,
    /// with `sync` keeping an unsnooped device's carves coherent.
    #[must_use]
    pub fn new(
        pool: DmaPool<'a, P>,
        window: Option<DmaConstraint>,
        caller: &'a TaskCapabilities,
        audit: &'a S,
        id: PoolId,
        sync: SlabCoherencyFn,
    ) -> Self {
        Self {
            pool: SpinLock::new(pool),
            window,
            caller,
            audit,
            id,
            sync,
        }
    }

    /// Carve `size` bytes inside `window`: the buffer's CPU base, device
    /// address, and length.
    fn carve(
        &self,
        size: usize,
        window: &DmaConstraint,
    ) -> Result<(NonNull<u8>, u64, usize), DriverError> {
        let mut pool = self.pool.lock();
        let buf = alloc_dma(&mut *pool, self.caller, size, window.addr_limit, self.audit)
            .map_err(DmaGateError::as_driver_error)?;
        let base = pool
            .slot_base(&buf)
            .map_err(|_| DriverError::LengthOutOfRange)?;
        let device = translate_device_addr(window, buf.phys().as_u64(), buf.len() as u64)
            .map_err(|_| DriverError::LengthOutOfRange)?;
        Ok((base, device, buf.len()))
    }
}

impl<P: PageTable, S: Sink + ?Sized> DmaHost for WindowDmaHost<'_, P, S> {
    fn alloc_dma_zeroed(&self, size: usize) -> Result<DmaSlab, DriverError> {
        if size == 0 {
            return Err(DriverError::BufferTooSmall);
        }
        let window = self.window.ok_or(DriverError::Unsupported)?;
        let (base, device, len) = self.carve(size, &window)?;
        // SAFETY: `carve` took `len` bytes of zeroed, contiguous,
        // guard-bracketed DMA memory at `base`, which the device sees at
        // `device` through the node's window, for this slab alone; nothing
        // frees it, as the host is leaked with the device it serves.
        let slab = unsafe { DmaSlab::from_leaked(device, base, len, self.id, 0) };
        // A device that does not snoop sees its carves only through the
        // port's clean and invalidate at each hand-off.
        Ok(match window.coherence {
            DmaCoherence::Snooped => slab,
            DmaCoherence::Unsnooped => slab.with_coherency(self.sync),
        })
    }

    /// Nothing to release: the carves live for the kernel's life.
    fn device_quiesced(&self) {}
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::vec::Vec;
    use std::cell::Cell;

    use tairix_abi::driver::dma::{DmaHost, PoolId};
    use tairix_abi::{CapabilityId, DmaCoherence, DriverError, HwDeviceClass, HwNode, HwResource};
    use tairix_caps::CapabilitySet;
    use tairix_kernel_mem::bootinfo::{BootMemoryMap, MemoryRegion, RegionKind};
    use tairix_kernel_mem::{
        AddressSpace, DmaPool, FrameAllocator, HostPageTable, PhysAddr, SimPhysMap, VirtAddr,
        PAGE_SIZE,
    };
    use tairix_kernel_sec::captable::{ProcessId, TaskCapabilities};
    use tairix_kernel_sec::identity::UserId;

    use tairix_fdt::write::FdtWriter;
    use tairix_fdt::Fdt;

    use super::{carve_window, virtio_host_serves, WindowDmaHost};
    use crate::iommu_fdt::slot;
    use crate::test_support::NullSink;

    /// Where the simulated RAM the pool carves from starts, and its pages.
    const RAM: u64 = PAGE_SIZE as u64 * 16;
    const RAM_PAGES: usize = 16;

    /// The bus address the RAM's first byte is seen at.
    const BUS: u64 = 0xc000_0000;

    std::thread_local! {
        static SYNCED: Cell<usize> = const { Cell::new(0) };
    }

    fn record_sync(_base: *const u8, len: usize) {
        SYNCED.with(|synced| synced.set(synced.get() + len));
    }

    fn frames() -> FrameAllocator {
        let mut map = BootMemoryMap::new();
        map.push(MemoryRegion {
            kind: RegionKind::Usable,
            start: PhysAddr::new(RAM),
            length: (PAGE_SIZE * RAM_PAGES) as u64,
        });
        FrameAllocator::new(&map).expect("one region")
    }

    fn ram() -> SimPhysMap {
        SimPhysMap::new(PhysAddr::new(RAM), PAGE_SIZE * RAM_PAGES)
    }

    fn caller(sink: &NullSink) -> TaskCapabilities {
        let mut caps = CapabilitySet::empty();
        caps.insert(CapabilityId::MEM_DMA);
        TaskCapabilities::derive(ProcessId(7), UserId(0), caps, caps, sink).expect("derived")
    }

    fn pool<'a>(frames: &'a FrameAllocator, ram: &'a SimPhysMap) -> DmaPool<'a, HostPageTable> {
        DmaPool::new(
            AddressSpace::new(HostPageTable::new()),
            VirtAddr::new(0x2000_0000),
            RAM_PAGES,
            frames,
            ram,
            DmaCoherence::Unsnooped,
        )
        .expect("a pool")
    }

    /// A node whose one DMA window is the RAM, seen from [`BUS`].
    fn windowed(coherence: DmaCoherence) -> HwNode {
        let mut node = HwNode::new(3, 0, HwDeviceClass::Storage);
        let top = RAM + (PAGE_SIZE * RAM_PAGES) as u64;
        node.push_resource(HwResource::dma_translated(
            top,
            (PAGE_SIZE * RAM_PAGES) as u64,
            BUS,
            coherence,
        ))
        .expect("room");
        node
    }

    #[test]
    fn a_carve_lands_in_the_window_addressed_as_the_bus_sees_it() {
        let (frames, ram, sink) = (frames(), ram(), NullSink);
        let caller = caller(&sink);
        let host = WindowDmaHost::new(
            pool(&frames, &ram),
            carve_window(&windowed(DmaCoherence::Snooped)),
            &caller,
            &sink,
            PoolId::fresh(),
            record_sync,
        );
        let slab = host.alloc_dma_zeroed(PAGE_SIZE).expect("a carve");
        let device = slab.device_addr();
        assert!(
            (BUS..BUS + (PAGE_SIZE * RAM_PAGES) as u64).contains(&device),
            "{device:#x} is the window's"
        );
        assert_eq!(device % PAGE_SIZE as u64, 0);
        slab.sync_range(0, PAGE_SIZE);
        assert_eq!(
            SYNCED.with(Cell::get),
            0,
            "a snooping device needs no maintenance"
        );
        assert_eq!(
            host.alloc_dma_zeroed(0).err(),
            Some(DriverError::BufferTooSmall)
        );
    }

    #[test]
    fn an_unsnooped_windows_carves_carry_the_ports_maintenance() {
        let (frames, ram, sink) = (frames(), ram(), NullSink);
        let caller = caller(&sink);
        let host = WindowDmaHost::new(
            pool(&frames, &ram),
            carve_window(&windowed(DmaCoherence::Unsnooped)),
            &caller,
            &sink,
            PoolId::fresh(),
            record_sync,
        );
        let slab = host.alloc_dma_zeroed(PAGE_SIZE).expect("a carve");
        slab.sync_range(0, 512);
        assert_eq!(SYNCED.with(Cell::get), 512);
    }

    /// A node whose buses map a peripheral aperture beside the memory they
    /// pass through is carved under the memory, as its own driver would be,
    /// whichever its node names first.
    #[test]
    fn a_node_with_several_windows_is_carved_where_its_own_driver_would_be() {
        let (frames, ram, sink) = (frames(), ram(), NullSink);
        let caller = caller(&sink);
        let mut node = HwNode::new(3, 0, HwDeviceClass::Storage);
        node.push_resource(HwResource::dma_translated(
            0xFF80_0000,
            0x0380_0000,
            0x7C00_0000,
            DmaCoherence::Snooped,
        ))
        .expect("room");
        node.push_resource(HwResource::dma(0, 0, DmaCoherence::Snooped))
            .expect("room");
        let host = WindowDmaHost::new(
            pool(&frames, &ram),
            carve_window(&node),
            &caller,
            &sink,
            PoolId::fresh(),
            record_sync,
        );
        let device = host
            .alloc_dma_zeroed(PAGE_SIZE)
            .expect("a carve")
            .device_addr();
        assert!(
            (RAM..RAM + (PAGE_SIZE * RAM_PAGES) as u64).contains(&device),
            "{device:#x} is the memory's own address"
        );
    }

    #[test]
    fn a_node_declaring_no_window_is_carved_nothing() {
        let (frames, ram, sink) = (frames(), ram(), NullSink);
        let caller = caller(&sink);
        let host = WindowDmaHost::new(
            pool(&frames, &ram),
            None,
            &caller,
            &sink,
            PoolId::fresh(),
            record_sync,
        );
        assert_eq!(
            host.alloc_dma_zeroed(PAGE_SIZE).err(),
            Some(DriverError::Unsupported)
        );
    }

    fn virtio_slot(b: &mut FdtWriter, base: u32, coherence: Option<&str>) {
        b.begin_node(&format!("virtio_mmio@{base:x}"));
        b.prop_str("compatible", "virtio,mmio");
        b.prop_cells("reg", &[0, base, 0, 0x200]);
        if let Some(coherence) = coherence {
            b.prop(coherence, &[]);
        }
        b.end_node();
    }

    /// A slot at the root, one stating its DMA does not snoop, and one on a
    /// bus bounding the addresses it passes through.
    fn slots() -> Vec<u8> {
        let mut b = FdtWriter::new();
        b.begin_node("");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        virtio_slot(&mut b, 0x0A00_0000, None);
        virtio_slot(&mut b, 0x0A00_0400, Some("dma-noncoherent"));
        b.begin_node("bounded@1");
        b.prop_u32("#address-cells", 2);
        b.prop_u32("#size-cells", 2);
        b.prop("ranges", &[]);
        b.prop_cells("dma-ranges", &[0, 0, 0, 0, 0, 0x4000_0000]);
        virtio_slot(&mut b, 0x0A00_0200, Some("dma-coherent"));
        b.end_node();
        b.end_node();
        b.build()
    }

    #[test]
    fn the_virtio_host_serves_only_a_snooping_slot_whose_buses_pass_addresses_through() {
        let blob = slots();
        let fdt = Fdt::new(&blob).unwrap();
        let served = |base| virtio_host_serves(&slot(&fdt, base, DmaCoherence::Snooped).unwrap());
        assert_eq!(served(0x0A00_0000), Ok(()));
        assert_eq!(
            served(0x0A00_0200),
            Err("floor: the slot's buses move or bound its DMA")
        );
        assert_eq!(
            served(0x0A00_0400),
            Err("floor: the virtio device does not snoop the caches")
        );
        assert!(slot(&fdt, 0x0B00_0000, DmaCoherence::Snooped).is_none());
    }
}
