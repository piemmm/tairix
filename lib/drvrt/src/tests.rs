//! Host tests for [`RtDriverHost`] over a stateful mock [`GrantSyscalls`].
//!
//! The mock backs each MMIO grant handle with a real, owned byte buffer and
//! answers its base as the mapping's, so a [`RegisterWindow`] the host
//! builds reads and writes the right bytes at the right offset. DMA carves
//! are backed the same way. This exercises the host's grant resolution,
//! bus→CPU translation, map-once caching, and fail-closed paths without a
//! kernel.
//!
//! The tests run on the 64-bit host, where the geometry constants
//! (`u64` device addresses) cannot truncate when narrowed to a `usize`
//! length or sign-wrap when marshalled as the `i64` syscall result the mock
//! returns — so those host-only casts are allowed here rather than wrapped in
//! `try_from` noise that the production code (which never narrows) does not
//! need.
#![allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]

use super::*;
use crate::syscalls::kernel_mapping;
use core::cell::{Cell, RefCell};
use core::ptr::NonNull;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use tairix_abi::driver::dma::{DmaHost, DmaReach, SlabCoherencyFn};
use tairix_abi::driver::{CompletionSignal, MemoryMapper, RegionCaching};
use tairix_abi::hwtree::{HwProperty, HwResource};
use tairix_abi::{
    CapabilityId, DriverError, DriverHost, DriverKind, Errno, MmioMapError, MmioMapper,
};
use tairix_caps::CapabilitySet;

/// The three shared `irq_*` observers a test clones out of the mock before it
/// moves into the host: `(last bound line, irq_bind call count, irq_wait call
/// count)`.
type IrqObservers = (Rc<Cell<u32>>, Rc<Cell<u32>>, Rc<Cell<u32>>);

/// One programmed response for a grant handle: a heap buffer the mock maps,
/// plus the device-visible base it reports for a DMA carve.
struct Backing {
    handle: u64,
    buffer: Mapping,
    device_base: u64,
}

/// One page of a [`Mapping`].
#[derive(Clone, Copy)]
#[repr(C, align(4096))]
struct Page([u8; 4096]);

/// A mock mapping's memory, page-aligned as every kernel mapping is, so a
/// register access through it is aligned exactly as on hardware.
///
/// Every pointer it answers derives from one base, as a kernel mapping's
/// addresses do, so a later mapping of it never invalidates an earlier one.
struct Mapping {
    pages: NonNull<[Page]>,
    len: usize,
}

impl Mapping {
    fn zeroed(len: usize) -> Self {
        let pages = vec![Page([0; 4096]); len.div_ceil(4096)].into_boxed_slice();
        Self {
            pages: NonNull::from(Box::leak(pages)),
            len,
        }
    }

    const fn len(&self) -> usize {
        self.len
    }

    fn base(&self) -> NonNull<u8> {
        self.pages.cast()
    }

    /// The byte `offset` into the mapping.
    fn at(&self, offset: usize) -> NonNull<u8> {
        assert!(offset <= self.len, "{offset:#x} past {:#x} bytes", self.len);
        // SAFETY: `offset` lies within the allocation, as just asserted.
        unsafe { self.base().add(offset) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `pages` is the allocation `zeroed` leaked, reclaimed once.
        drop(unsafe { Box::from_raw(self.pages.as_ptr()) });
    }
}

/// The address the kernel would name a mapping by, as `mmio_unmap` and
/// `dma_free` are handed it.
fn va(base: NonNull<u8>) -> u64 {
    base.addr().get() as u64
}

/// The mock's release: records every `(grant, CPU base)` freed, from any
/// thread.
struct MockRelease {
    frees: Arc<Mutex<Vec<(u64, u64)>>>,
}

impl DmaRelease for MockRelease {
    fn dma_free(&self, handle: u64, cpu_va: u64) -> i64 {
        self.frees.lock().unwrap().push((handle, cpu_va));
        0
    }
}

/// A stateful mock `GrantSyscalls`. The `Rc<Cell>` call counters are cloned
/// out before the mock is moved into the host so a test can assert how many
/// times each syscall ran (the map-once guarantee).
struct MockSyscalls {
    backings: RefCell<Vec<Backing>>,
    mmio_calls: Rc<Cell<usize>>,
    /// The `(offset, len)` of the most recent `mmio_map` call, so a test can
    /// assert the host requested only the sub-region (not the whole grant).
    last_mmio: Rc<Cell<(u64, usize, Option<RegionCaching>)>>,
    dma_calls: Rc<Cell<usize>>,
    /// The reach every `dma_alloc` stated, in call order.
    dma_reaches: Rc<RefCell<Vec<DmaReach>>>,
    /// Every `(grant, CPU base)` a slab's release freed, in call order. Shared
    /// so a test can assert each carve's slab freed itself on drop.
    dma_frees: Arc<Mutex<Vec<(u64, u64)>>>,
    /// How many times `dma_quiesced` was called.
    quiesced_calls: Rc<Cell<usize>>,
    /// The grant set `resource_grants` delivers (the kernel-minted grants the
    /// driver process would learn at start-up). A test populates it before
    /// building a host with `from_grants_query`.
    delivered: RefCell<Vec<GrantedResource>>,
    /// When `Some`, `resource_grants` returns this `-errno` instead of
    /// serialising `delivered` (to model a kernel refusal).
    grants_error: Cell<Option<Errno>>,
    /// The last line passed to `irq_bind` (`0` if never called). Shared so a
    /// test can read it after the mock moves into the host.
    irq_line_bound: Rc<Cell<u32>>,
    /// How many times `irq_bind` was called (the cache must bind once).
    irq_bind_calls: Rc<Cell<u32>>,
    /// How many times `irq_wait` was called.
    irq_wait_calls: Rc<Cell<u32>>,
    /// What `clock_get` reads.
    clock_ns: Cell<u64>,
    /// The raw signed result `irq_bind` returns: a positive handle by
    /// default, or `-errno` to model a refused bind.
    irq_bind_result: Cell<i64>,
    /// The endpoint captured by the last `ipc_call`.
    ipc_endpoint: Cell<u64>,
    /// The request bytes captured by the last `ipc_call`.
    ipc_request: RefCell<Vec<u8>>,
    /// The reply bytes `ipc_call` copies back to the caller on success.
    ipc_reply: RefCell<Vec<u8>>,
    /// When `Some`, `ipc_call` returns this `-errno` instead of replying.
    ipc_error: Cell<Option<Errno>>,
    /// Every node passed to `hw_emit_node`, in call order. Shared so a test
    /// can read it after the mock moves into the host.
    emitted: Rc<RefCell<Vec<tairix_abi::HwNode>>>,
    /// The raw signed result `hw_emit_node` returns (`0` published by
    /// default, or `-errno` to model a kernel refusal).
    emit_result: Cell<i64>,
    /// Every base passed to `mmio_unmap`, in call order.
    unmaps: Rc<RefCell<Vec<u64>>>,
    /// When `Some`, `mmio_unmap` returns this `-errno`.
    unmap_error: Cell<Option<Errno>>,
    /// When `Some`, `mmio_map` returns this `-errno`. Shared so a test can
    /// set it after the mock moves into its holder.
    map_error: Rc<Cell<Option<Errno>>>,
    /// When `Some`, the length `shm_map` reports instead of its backing's.
    shm_len: Cell<Option<u64>>,
    /// The file a call to the firmware endpoint reads, answered as the
    /// kernel's driver store answers it.
    firmware: RefCell<Option<Vec<u8>>>,
    /// When `Some`, the most bytes one firmware read answers.
    firmware_short: Cell<Option<usize>>,
    /// How many firmware reads were answered.
    firmware_reads: Rc<Cell<usize>>,
}

impl MockSyscalls {
    fn new() -> Self {
        Self {
            backings: RefCell::new(Vec::new()),
            mmio_calls: Rc::new(Cell::new(0)),
            last_mmio: Rc::new(Cell::new((0, 0, None))),
            dma_calls: Rc::new(Cell::new(0)),
            dma_reaches: Rc::new(RefCell::new(Vec::new())),
            quiesced_calls: Rc::new(Cell::new(0)),
            dma_frees: Arc::new(Mutex::new(Vec::new())),
            delivered: RefCell::new(Vec::new()),
            grants_error: Cell::new(None),
            irq_line_bound: Rc::new(Cell::new(0)),
            irq_bind_calls: Rc::new(Cell::new(0)),
            irq_wait_calls: Rc::new(Cell::new(0)),
            clock_ns: Cell::new(0),
            irq_bind_result: Cell::new(7),
            ipc_endpoint: Cell::new(0),
            ipc_request: RefCell::new(Vec::new()),
            ipc_reply: RefCell::new(Vec::new()),
            ipc_error: Cell::new(None),
            emitted: Rc::new(RefCell::new(Vec::new())),
            emit_result: Cell::new(0),
            unmaps: Rc::new(RefCell::new(Vec::new())),
            unmap_error: Cell::new(None),
            map_error: Rc::new(Cell::new(None)),
            shm_len: Cell::new(None),
            firmware: RefCell::new(None),
            firmware_short: Cell::new(None),
            firmware_reads: Rc::new(Cell::new(0)),
        }
    }

    /// Serve `file` as this driver's firmware, answering at most `short`
    /// bytes a read when given.
    fn serve_firmware(&self, file: &[u8], short: Option<usize>) {
        *self.firmware.borrow_mut() = Some(file.to_vec());
        self.firmware_short.set(short);
    }

    /// Answer the firmware read `request` from `file` into `reply`.
    fn answer_firmware(&self, file: &[u8], request: &[u8], reply: &mut [u8]) -> i64 {
        use tairix_abi::driver::firmware::{
            encode_read_reply, FirmwareRead, READ_REPLY_HEADER_LEN,
        };
        let read = match FirmwareRead::decode(request) {
            Ok(read) => read,
            Err(err) => return err.to_syscall(),
        };
        self.firmware_reads.set(self.firmware_reads.get() + 1);
        let start = (read.offset as usize).min(file.len());
        let mut end = (start + read.len as usize).min(file.len());
        if let Some(most) = self.firmware_short.get() {
            end = end.min(start + most);
        }
        let frame = &mut reply[..READ_REPLY_HEADER_LEN + end - start];
        frame[READ_REPLY_HEADER_LEN..].copy_from_slice(&file[start..end]);
        encode_read_reply(frame, file.len() as u32).expect("a chunk fits its reply");
        frame.len() as i64
    }

    /// Make `hw_emit_node` fail with `-err` instead of publishing.
    fn fail_emit_node(&self, err: Errno) {
        self.emit_result.set(err.to_syscall());
    }

    /// A shared handle to the recorded `hw_emit_node` nodes, read after the
    /// mock moves into the host.
    fn emitted(&self) -> Rc<RefCell<Vec<tairix_abi::HwNode>>> {
        Rc::clone(&self.emitted)
    }

    /// Program the bytes `ipc_call` copies back as the reply.
    fn set_ipc_reply(&self, reply: &[u8]) {
        *self.ipc_reply.borrow_mut() = reply.to_vec();
    }

    /// Make `ipc_call` fail with `-err` instead of replying.
    fn fail_ipc_call(&self, err: Errno) {
        self.ipc_error.set(Some(err));
    }

    /// Make `irq_bind` fail with `-err` instead of returning a handle.
    fn fail_irq_bind(&self, err: Errno) {
        self.irq_bind_result.set(err.to_syscall());
    }

    /// Shared observers a test reads after the mock moves into the host: the
    /// last bound line, the `irq_bind` call count, and the `irq_wait` count.
    fn irq_observers(&self) -> IrqObservers {
        (
            Rc::clone(&self.irq_line_bound),
            Rc::clone(&self.irq_bind_calls),
            Rc::clone(&self.irq_wait_calls),
        )
    }

    /// Add `grant` to the set `resource_grants` will deliver.
    fn deliver(&self, grant: GrantedResource) {
        self.delivered.borrow_mut().push(grant);
    }

    /// Make `resource_grants` fail with `-err` instead of delivering grants.
    fn fail_grants(&self, err: Errno) {
        self.grants_error.set(Some(err));
    }

    /// Register a `len`-byte backing buffer for `handle`, reporting
    /// `device_base` as its device-visible base on a DMA carve. Returns the
    /// base the mock maps it at, which stays valid after the mock moves into
    /// the host.
    fn back(&self, handle: u64, len: usize, device_base: u64) -> NonNull<u8> {
        let buffer = Mapping::zeroed(len);
        let base = buffer.base();
        self.backings.borrow_mut().push(Backing {
            handle,
            buffer,
            device_base,
        });
        base
    }

    fn mmio_counter(&self) -> Rc<Cell<usize>> {
        Rc::clone(&self.mmio_calls)
    }

    /// A shared handle to the CPU bases passed to `dma_free`, read after the
    /// mock moves into the host to assert each slab freed itself on drop.
    fn dma_frees(&self) -> Arc<Mutex<Vec<(u64, u64)>>> {
        Arc::clone(&self.dma_frees)
    }

    /// A shared handle to the `dma_quiesced` call count.
    fn quiesced_calls(&self) -> Rc<Cell<usize>> {
        Rc::clone(&self.quiesced_calls)
    }

    /// A shared handle to the most recent `mmio_map` `(offset, len)`, read
    /// after the mock moves into the host.
    fn last_mmio(&self) -> Rc<Cell<(u64, usize, Option<RegionCaching>)>> {
        Rc::clone(&self.last_mmio)
    }
}

// SAFETY: every address answered is inside a backing buffer the mock owns,
// handed out with write access, and no test uses one after the mock is dropped.
unsafe impl GrantSyscalls for MockSyscalls {
    fn boot_facts(&self) -> Option<tairix_abi::BootFacts> {
        Some(tairix_abi::BootFacts {
            arch: tairix_abi::Arch::Aarch64,
            cpu_name: tairix_abi::CpuName::UNKNOWN,
            cpu_count: 4,
            memory_bytes: 1024 * 1024 * 1024,
        })
    }

    fn mmio_map(
        &self,
        handle: u64,
        offset: u64,
        len: usize,
        caching: Option<RegionCaching>,
    ) -> Result<NonNull<u8>, i64> {
        self.mmio_calls.set(self.mmio_calls.get() + 1);
        self.last_mmio.set((offset, len, caching));
        if let Some(errno) = self.map_error.get() {
            return Err(errno.to_syscall());
        }
        let backings = self.backings.borrow();
        match backings.iter().find(|b| b.handle == handle) {
            // Mirror the kernel: the `[offset, offset + len)` sub-region must
            // lie wholly inside the granted backing, and the answered base is
            // the sub-region's, never the whole window's.
            Some(b) => {
                let Some(end) = offset.checked_add(len as u64) else {
                    return Err(Errno::LengthOutOfRange.to_syscall());
                };
                if len == 0 || end > b.buffer.len() as u64 {
                    return Err(Errno::OutOfRange.to_syscall());
                }
                Ok(b.buffer.at(offset as usize))
            }
            None => Err(Errno::NotFound.to_syscall()),
        }
    }

    fn mmio_unmap(&self, base: u64) -> i64 {
        self.unmaps.borrow_mut().push(base);
        self.unmap_error.get().map_or(0, Errno::to_syscall)
    }

    fn dma_alloc(
        &self,
        handle: u64,
        len: usize,
        reach: DmaReach,
        device_out: &mut u64,
    ) -> Result<NonNull<u8>, i64> {
        self.dma_calls.set(self.dma_calls.get() + 1);
        self.dma_reaches.borrow_mut().push(reach);
        let backings = self.backings.borrow();
        match backings.iter().find(|b| b.handle == handle) {
            Some(b) if len <= b.buffer.len() => {
                *device_out = b.device_base;
                Ok(b.buffer.base())
            }
            Some(_) => Err(Errno::OutOfMemory.to_syscall()),
            None => Err(Errno::NotFound.to_syscall()),
        }
    }

    type Release = MockRelease;

    fn dma_release(&self) -> MockRelease {
        MockRelease {
            frees: Arc::clone(&self.dma_frees),
        }
    }

    fn dma_quiesced(&self) -> i64 {
        self.quiesced_calls.set(self.quiesced_calls.get() + 1);
        0
    }

    fn resource_grants(&self, buf: &mut [u8]) -> i64 {
        if let Some(err) = self.grants_error.get() {
            return err.to_syscall();
        }
        let delivered = self.delivered.borrow();
        let total = delivered.len() * GrantedResource::WIRE_LEN;
        // Never deliver a partial set: fail closed exactly as the kernel
        // handler does.
        if total > buf.len() {
            return Errno::BufferTooSmall.to_syscall();
        }
        for (i, grant) in delivered.iter().enumerate() {
            let off = i * GrantedResource::WIRE_LEN;
            buf[off..off + GrantedResource::WIRE_LEN].copy_from_slice(&grant.to_le_bytes());
        }
        total as i64
    }

    fn irq_bind(&self, line: u32) -> i64 {
        self.irq_line_bound.set(line);
        self.irq_bind_calls.set(self.irq_bind_calls.get() + 1);
        self.irq_bind_result.get()
    }

    fn irq_wait(&self, _handle: u64, _timeout_ns: u64) -> i64 {
        self.irq_wait_calls.set(self.irq_wait_calls.get() + 1);
        0
    }

    fn clock_get(&self) -> u64 {
        self.clock_ns.get()
    }

    fn ipc_call(&self, endpoint: u64, request: &[u8], reply: &mut [u8]) -> i64 {
        self.ipc_endpoint.set(endpoint);
        *self.ipc_request.borrow_mut() = request.to_vec();
        if let Some(err) = self.ipc_error.get() {
            return err.to_syscall();
        }
        if endpoint == tairix_abi::driver::firmware::DRIVER_FIRMWARE_ENDPOINT {
            if let Some(file) = self.firmware.borrow().as_deref() {
                return self.answer_firmware(file, request, reply);
            }
        }
        let src = self.ipc_reply.borrow();
        let n = src.len().min(reply.len());
        reply[..n].copy_from_slice(&src[..n]);
        n as i64
    }

    fn shm_map(&self, handle: u64, len_out: &mut u64) -> Result<NonNull<u8>, i64> {
        // Map the whole granted shared region: answer its backing buffer's
        // base and report its length, mirroring the kernel mapping the
        // region's frames into the caller and writing the registry's own
        // record of the size. An unknown handle fails closed `NotFound`
        // with `len_out` untouched.
        let backings = self.backings.borrow();
        match backings.iter().find(|b| b.handle == handle) {
            Some(b) => {
                *len_out = self.shm_len.get().unwrap_or(b.buffer.len() as u64);
                Ok(b.buffer.base())
            }
            None => Err(Errno::NotFound.to_syscall()),
        }
    }

    fn hw_emit_node(&self, node: &tairix_abi::HwNode) -> i64 {
        self.emitted.borrow_mut().push(*node);
        self.emit_result.get()
    }

    fn hw_node_health(&self, _health: tairix_abi::blkio::FaultDomainState) -> i64 {
        // The health path is exercised end-to-end at the ABI and kernel
        // layers and in the xHCI serve loop; this driver-host double just
        // satisfies the seam by accepting the report.
        0
    }

    fn msi_alloc(&self) -> Result<tairix_abi::MsiAllocation, i64> {
        // A canned allocation: a doorbell pair and a virtual line, so a test
        // exercising the MSI-routing path sees a stable, non-failing result.
        Ok(tairix_abi::MsiAllocation::new(0xFFFF_FFFC, 0x6540, 1024))
    }
}

fn caps(set: &[CapabilityId]) -> CapabilitySet {
    let mut c = CapabilitySet::empty();
    for cap in set {
        c.insert(*cap);
    }
    c
}

// A register block grant (CPU/identity space) and an outbound bus window
// modelled on a PCIe bridge's geometry.
const REGS_HANDLE: u64 = 1;
const REGS_BASE: u64 = 0xFD50_0000;
const REGS_LEN: u64 = 0x9310;

const BUSWIN_HANDLE: u64 = 2;
const OUTBOUND_CPU_BASE: u64 = 0x6_0000_0000;
const OUTBOUND_PCIE_BASE: u64 = 0xF800_0000;
const OUTBOUND_SIZE: u64 = 0x400_0000;

const DMA_HANDLE: u64 = 3;
const DMA_ADDR_LIMIT: u64 = 0x4000_0000;
const DMA_DEVICE_BASE: u64 = 0x4_0000_0000;

fn regs_grant() -> GrantedResource {
    GrantedResource::new(REGS_HANDLE, HwResource::mmio(REGS_BASE, REGS_LEN))
}

fn buswin_grant() -> GrantedResource {
    GrantedResource::new(
        BUSWIN_HANDLE,
        HwResource::bus_window(OUTBOUND_CPU_BASE, OUTBOUND_SIZE, OUTBOUND_PCIE_BASE),
    )
}

fn dma_grant() -> GrantedResource {
    GrantedResource::new(
        DMA_HANDLE,
        HwResource::dma(DMA_ADDR_LIMIT, 0x4_0000, tairix_abi::DmaCoherence::Snooped),
    )
}

#[test]
fn maps_a_register_block_at_offset_zero() {
    let mock = MockSyscalls::new();
    let base = mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let host = RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None)
        .expect("grants fit");

    let window = host.map_window(REGS_BASE, 0x20).expect("regs map");
    assert_eq!(window.len(), 0x20);
    // The window records the device-visible base, not the host VA.
    assert_eq!(window.phys_base(), REGS_BASE);
    // A write through the window lands in the backing buffer at offset 0.
    window.write_u32(0, 0xDEAD_BEEF).expect("in-bounds write");
    let readback = unsafe { base.cast::<u32>().read() };
    assert_eq!(readback, 0xDEAD_BEEF);
}

#[test]
fn maps_a_sub_window_at_a_nonzero_offset() {
    let mock = MockSyscalls::new();
    let base = mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();

    let window = host.map_window(REGS_BASE + 0x100, 0x10).expect("sub map");
    assert_eq!(window.phys_base(), REGS_BASE + 0x100);
    window.write_u32(0, 0x0102_0304).expect("write");
    // The byte landed 0x100 into the backing buffer.
    let readback = unsafe { base.byte_add(0x100).cast::<u32>().read() };
    assert_eq!(readback, 0x0102_0304);
}

#[test]
fn maps_a_framebuffer_scanout_window() {
    // Regression: a boot display node grants its scan-out surface as a
    // `Framebuffer` resource (geometry-carrying), and the host must treat
    // it as a mappable CPU-addressed window exactly like a plain register
    // block — the display service's bring-up failed closed when it did not.
    const FB_HANDLE: u64 = 7;
    const FB_BASE: u64 = 0x4120_0000;
    let mode = tairix_abi::driver::display::DisplayMode {
        width_px: 8,
        height_px: 4,
        stride_bytes: 32,
        format: tairix_abi::driver::display::DisplayFormat::Bgra8888,
    };
    let fb = HwResource::framebuffer(
        FB_BASE,
        &mode,
        tairix_abi::hwtree::FramebufferMemory::WriteCombine,
    )
    .expect("valid mode");
    let len = usize::try_from(fb.length()).expect("small surface");

    let mock = MockSyscalls::new();
    let base = mock.back(FB_HANDLE, len, 0);
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP]),
        mock,
        &[GrantedResource::new(FB_HANDLE, fb)],
        None,
    )
    .unwrap();

    let window = host.map_window(FB_BASE, len).expect("scan-out map");
    assert_eq!(window.phys_base(), FB_BASE);
    assert_eq!(window.len(), len);
    window.write_u32(0, 0x00FF_00FF).expect("in-bounds write");
    let readback = unsafe { base.cast::<u32>().read() };
    assert_eq!(readback, 0x00FF_00FF);
}

#[test]
fn translates_a_bar_inside_the_outbound_bus_window() {
    let mock = MockSyscalls::new();
    let base = mock.back(BUSWIN_HANDLE, OUTBOUND_SIZE as usize, 0);
    let last_mmio = mock.last_mmio();
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP]),
        mock,
        &[buswin_grant()],
        None,
    )
    .unwrap();

    // A BAR placed 0x1_0000 into the outbound PCIe window.
    let bar_pcie = OUTBOUND_PCIE_BASE + 0x1_0000;
    let window = host.map_window(bar_pcie, 0x1000).expect("bar map");
    // The window records the BAR's device-visible (PCIe-bus) base.
    assert_eq!(window.phys_base(), bar_pcie);
    window.write_u32(0, 0xCAFE_F00D).expect("write");
    // The CPU access lands at the same offset into the mapped CPU window.
    let readback = unsafe { base.byte_add(0x1_0000).cast::<u32>().read() };
    assert_eq!(readback, 0xCAFE_F00D);
    // The host asked the kernel to map ONLY the BAR sub-region — its offset
    // into the outbound window and the BAR length — never the whole (here
    // 64 MiB, on metal 1 GiB) bus aperture. Mapping the whole grant is the
    // defect that exhausted the per-task MMIO window and failed closed with
    // `OutOfMemory`.
    assert_eq!(last_mmio.get(), (0x1_0000, 0x1000, None));
}

/// Every window is a mapping of its own: none reaches past what was mapped
/// for it, and no two share one.
#[test]
fn every_window_is_a_mapping_of_its_own() {
    let mock = MockSyscalls::new();
    mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let calls = mock.mmio_counter();
    let last = mock.last_mmio();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();

    let _ = host.map_window(REGS_BASE, 0x10).expect("first");
    let longer = host.map_window(REGS_BASE, 0x20).expect("the same offset");
    assert_eq!(calls.get(), 2, "the same offset maps again");
    assert_eq!(last.get(), (0, 0x20, None), "as long as asked");
    assert_eq!(longer.len(), 0x20);
    let _ = host
        .map_window(REGS_BASE + 0x40, 0x10)
        .expect("another offset");
    assert_eq!(calls.get(), 3);
    assert_eq!(last.get(), (0x40, 0x10, None));
}

#[test]
fn map_window_without_capability_is_refused_before_any_syscall() {
    let mock = MockSyscalls::new();
    mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let calls = mock.mmio_counter();
    let host = RtDriverHost::new(caps(&[]), mock, &[regs_grant()], None).unwrap();

    assert_eq!(
        host.map_window(REGS_BASE, 0x10).unwrap_err(),
        MmioMapError::CapabilityMissing
    );
    assert_eq!(calls.get(), 0, "capability checked before the syscall");
}

#[test]
fn map_window_rejects_zero_length() {
    let mock = MockSyscalls::new();
    mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();
    assert_eq!(
        host.map_window(REGS_BASE, 0).unwrap_err(),
        MmioMapError::InvalidRegion
    );
}

/// A window grant maps a part of its window through the syscalls it was
/// given and gives it back by the address it was mapped at, as often as a
/// reset of its device asks; a part past the window maps nothing.
#[test]
fn a_window_grant_maps_and_gives_back_its_window() {
    let named = GrantedResource::new(
        REGS_HANDLE,
        HwResource::mmio_named(REGS_BASE, REGS_LEN, b"hub").expect("a name"),
    );
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP]),
        MockSyscalls::new(),
        &[named],
        None,
    )
    .expect("a host");
    let mapper = MockSyscalls::new();
    let base = mapper.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let unmaps = Rc::clone(&mapper.unmaps);
    let grant = host.window_grant(b"hub", mapper).expect("the window");
    assert!(host.window_grant(b"core0", MockSyscalls::new()).is_none());
    for _ in 0..2 {
        let window = grant.map(0x100, 0x100).expect("mapped");
        assert_eq!(window.phys_base(), REGS_BASE + 0x100);
        assert_eq!(window.mapped_at() as u64, va(base) + 0x100);
        let mapped_at = window.mapped_at() as u64;
        assert!(grant.unmap(window).is_ok());
        assert_eq!(unmaps.borrow().last(), Some(&mapped_at));
    }
    assert_eq!(grant.map(REGS_LEN, 4).err(), Some(DriverError::OutOfRange));
    assert_eq!(grant.map(0, 0).err(), Some(DriverError::OutOfRange));
    let plain = RtDriverHost::new(caps(&[]), MockSyscalls::new(), &[named], None).expect("a host");
    assert!(
        plain.window_grant(b"hub", MockSyscalls::new()).is_none(),
        "no window without the capability to map it"
    );
}

/// A window the kernel will not take back is handed back to its holder.
#[test]
fn a_window_the_kernel_keeps_is_handed_back() {
    let named = GrantedResource::new(
        REGS_HANDLE,
        HwResource::mmio_named(REGS_BASE, REGS_LEN, b"hub").expect("a name"),
    );
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP]),
        MockSyscalls::new(),
        &[named],
        None,
    )
    .expect("a host");
    let mapper = MockSyscalls::new();
    let _ = mapper.back(REGS_HANDLE, REGS_LEN as usize, 0);
    mapper.unmap_error.set(Some(Errno::NotFound));
    let grant = host.window_grant(b"hub", mapper).expect("the window");
    let window = grant.map(0, 0x40).expect("mapped");
    let (kept, why) = grant.unmap(window).expect_err("refused");
    assert_eq!(why, DriverError::NotFound);
    assert_eq!(kept.len(), 0x40);
}

/// A window whose device the kernel is resetting is refused busy, both
/// ways, so its holder knows to ask again once the reset is done.
#[test]
fn a_window_whose_device_resets_is_refused_busy() {
    let named = GrantedResource::new(
        REGS_HANDLE,
        HwResource::mmio_named(REGS_BASE, REGS_LEN, b"hub").expect("a name"),
    );
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP]),
        MockSyscalls::new(),
        &[named],
        None,
    )
    .expect("a host");
    let mapper = MockSyscalls::new();
    let _ = mapper.back(REGS_HANDLE, REGS_LEN as usize, 0);
    mapper.unmap_error.set(Some(Errno::Busy));
    let refuse_maps = Rc::clone(&mapper.map_error);
    let grant = host.window_grant(b"hub", mapper).expect("the window");
    let window = grant.map(0, 0x40).expect("mapped");
    refuse_maps.set(Some(Errno::Busy));
    assert_eq!(grant.map(0, 0x40).err(), Some(DriverError::Busy));
    let (_, why) = grant.unmap(window).expect_err("refused");
    assert_eq!(why, DriverError::Busy);
}

#[test]
fn map_window_with_no_covering_grant_is_refused() {
    let mock = MockSyscalls::new();
    mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();
    // A window far outside the only granted region.
    assert_eq!(
        host.map_window(0x1_0000_0000, 0x10).unwrap_err(),
        MmioMapError::InvalidRegion
    );
}

#[test]
fn map_window_overrunning_the_grant_is_refused() {
    let mock = MockSyscalls::new();
    mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();
    // The base is inside the grant but the length runs past its end.
    assert_eq!(
        host.map_window(REGS_BASE, REGS_LEN as usize + 1)
            .unwrap_err(),
        MmioMapError::InvalidRegion
    );
}

#[test]
fn map_window_surfaces_a_kernel_refusal() {
    // The grant covers the request, but the (mock) kernel has no backing for
    // the handle, so `mmio_map` returns `-NotFound`.
    let mock = MockSyscalls::new();
    let calls = mock.mmio_counter();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();
    assert_eq!(
        host.map_window(REGS_BASE, 0x10).unwrap_err(),
        MmioMapError::InvalidRegion
    );
    assert_eq!(calls.get(), 1, "the kernel was asked");
}

#[test]
fn carves_a_dma_buffer_against_the_dma_grant() {
    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MEM_DMA]), mock, &[dma_grant()], None).unwrap();

    let mut slab = host.alloc_dma_zeroed(0x1000).expect("dma carve");
    assert_eq!(slab.len(), 0x1000);
    // The device-visible base is the mock's reported base, not the CPU VA.
    assert_eq!(slab.device_addr(), DMA_DEVICE_BASE);
    // The carve is genuine writable memory and starts zeroed.
    assert!(slab.as_bytes().iter().all(|&b| b == 0));
    slab.as_bytes_mut()[0] = 0xAB;
    assert_eq!(slab.as_bytes()[0], 0xAB);
}

#[test]
fn every_carve_states_the_narrowest_reach_the_driver_declared() {
    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let reaches = Rc::clone(&mock.dma_reaches);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MEM_DMA]), mock, &[dma_grant()], None).unwrap();
    let reach = |bits| DmaReach::new(bits).unwrap();
    drop(host.alloc_dma_zeroed(0x1000).expect("dma carve"));
    host.narrow_dma_reach(reach(32)).expect("narrowed");
    drop(host.alloc_dma_zeroed(0x1000).expect("dma carve"));
    host.narrow_dma_reach(reach(40))
        .expect("a wider statement is no change");
    drop(host.alloc_dma_zeroed(0x1000).expect("dma carve"));
    assert_eq!(*reaches.borrow(), [DmaReach::FULL, reach(32), reach(32)]);
}

#[test]
fn dma_without_capability_is_refused_before_any_syscall() {
    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let host = RtDriverHost::new(caps(&[]), mock, &[dma_grant()], None).unwrap();
    assert_eq!(
        host.alloc_dma_zeroed(0x1000).err(),
        Some(DriverError::PermissionDenied)
    );
}

#[test]
fn dma_rejects_zero_size() {
    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MEM_DMA]), mock, &[dma_grant()], None).unwrap();
    assert_eq!(
        host.alloc_dma_zeroed(0).err(),
        Some(DriverError::BufferTooSmall)
    );
}

#[test]
fn dma_without_a_dma_grant_is_unsupported() {
    // Only a register grant is held; there is no DMA constraint to carve
    // against.
    let mock = MockSyscalls::new();
    mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MEM_DMA]), mock, &[regs_grant()], None).unwrap();
    assert_eq!(
        host.alloc_dma_zeroed(0x1000).err(),
        Some(DriverError::Unsupported)
    );
}

/// A carve the kernel cannot back reaches the driver as exhaustion, never as
/// a bad length or a faulted device.
#[test]
fn dma_exhaustion_reaches_the_driver_as_exhaustion() {
    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x1000, DMA_DEVICE_BASE);
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MEM_DMA]), mock, &[dma_grant()], None).unwrap();
    // Larger than the mock's backing buffer → the mock returns -OutOfMemory.
    assert_eq!(
        host.alloc_dma_zeroed(0x4000).err(),
        Some(DriverError::OutOfMemory)
    );
}

#[test]
fn dma_slab_frees_itself_on_drop_and_repeated_cycles_do_not_leak() {
    // The leak fix: a carve's slab releases its buffer through `dma_free` when
    // it drops, instead of leaking until process exit. A long-running driver
    // issuing many transfers therefore frees one buffer per transfer — the
    // `dma_free` syscall count matches the carve count, with nothing live.
    let mock = MockSyscalls::new();
    let base = mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let frees = mock.dma_frees();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MEM_DMA]), mock, &[dma_grant()], None).unwrap();

    {
        let _slab = host.alloc_dma_zeroed(0x1000).expect("carve");
        assert!(
            frees.lock().unwrap().is_empty(),
            "a live slab must not have freed its carve yet"
        );
    }
    // Dropping the slab released exactly its CPU base through `dma_free`.
    assert_eq!(
        *frees.lock().unwrap(),
        [(DMA_HANDLE, va(base))],
        "the slab freed its carve on drop"
    );

    // Many alloc/free cycles: each dropped slab frees exactly once, so the
    // free count tracks the carve count — no buffer leaks across cycles.
    for _ in 0..16 {
        let _ = host.alloc_dma_zeroed(0x1000).expect("carve");
    }
    assert_eq!(
        frees.lock().unwrap().len(),
        17,
        "every carve's slab freed itself exactly once across cycles"
    );
}

#[test]
fn device_quiesced_reaches_the_kernel_only_for_a_dma_capable_driver() {
    let mock = MockSyscalls::new();
    let calls = mock.quiesced_calls();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MEM_DMA]), mock, &[dma_grant()], None).unwrap();
    host.device_quiesced();
    assert_eq!(calls.get(), 1, "a DMA-capable driver declares its reset");

    // Without `CAP_MEM_DMA` no instance of the driver ever carved, so there
    // is nothing to release and no refusal to provoke.
    let mock = MockSyscalls::new();
    let calls = mock.quiesced_calls();
    let host = RtDriverHost::new(caps(&[]), mock, &[], None).unwrap();
    host.device_quiesced();
    assert_eq!(calls.get(), 0);
}

thread_local! {
    static COHERENCY_HITS: Cell<usize> = const { Cell::new(0) };
}

fn record_coherency(_base: *const u8, _len: usize) {
    COHERENCY_HITS.with(|c| c.set(c.get() + 1));
}

#[test]
fn attached_coherency_shim_is_invoked_by_sync_range() {
    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let shim: SlabCoherencyFn = record_coherency;
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MEM_DMA]),
        mock,
        &[dma_grant()],
        Some(shim),
    )
    .unwrap();
    COHERENCY_HITS.with(|c| c.set(0));
    let slab = host.alloc_dma_zeroed(0x1000).expect("carve");
    slab.sync_range(0, 0x100);
    assert_eq!(COHERENCY_HITS.with(Cell::get), 1);
}

#[test]
fn reports_capabilities_and_user_space_kind() {
    let mock = MockSyscalls::new();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();
    assert!(host.has_capability(CapabilityId::MMIO_MAP));
    assert!(!host.has_capability(CapabilityId::MEM_DMA));
    assert_eq!(host.kind(), DriverKind::UserSpace);
    assert!(host.mmio_mapper().is_some());
}

#[test]
fn a_whole_node_of_grants_fits_the_table() {
    // A DMA controller's node — a window, eleven lines, its duty and two
    // translated windows — plus one to spare, is what the table must hold.
    assert_eq!(MAX_GRANTS, tairix_abi::HW_NODE_MAX_RESOURCES);
    let mock = MockSyscalls::new();
    for _ in 0..MAX_GRANTS {
        mock.deliver(regs_grant());
    }
    let host = RtDriverHost::from_grants_query(caps(&[]), mock, None).expect("a node fits");
    assert_eq!(host.resources().count(), MAX_GRANTS);
}

/// Handle of the second, memory-reaching translated window.
const MEMORY_WINDOW_HANDLE: u64 = 0x5151;
const MEMORY_WINDOW_DEVICE_BASE: u64 = 0xC000_0000;

fn peripheral_window() -> GrantedResource {
    GrantedResource::new(
        DMA_HANDLE,
        HwResource::dma_translated(
            0xFF80_0000,
            0x0380_0000,
            0x7C00_0000,
            tairix_abi::DmaCoherence::Snooped,
        ),
    )
}

fn memory_window() -> GrantedResource {
    GrantedResource::new(
        MEMORY_WINDOW_HANDLE,
        HwResource::dma_translated(
            0x4000_0000,
            0x4000_0000,
            MEMORY_WINDOW_DEVICE_BASE,
            tairix_abi::DmaCoherence::Snooped,
        ),
    )
}

#[test]
fn a_selected_dma_window_takes_every_carve_and_its_free() {
    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x4000, 0x7C00_0000);
    let base = mock.back(MEMORY_WINDOW_HANDLE, 0x4000, MEMORY_WINDOW_DEVICE_BASE);
    let frees = mock.dma_frees();
    let mut host = RtDriverHost::new(
        caps(&[CapabilityId::MEM_DMA]),
        mock,
        &[peripheral_window(), memory_window()],
        None,
    )
    .unwrap();
    host.select_dma_window(&memory_window().resource)
        .expect("a delivered window");
    {
        let slab = host.alloc_dma_zeroed(0x1000).expect("carve");
        assert_eq!(slab.device_addr(), MEMORY_WINDOW_DEVICE_BASE);
    }
    // The free went through the window it was carved under.
    assert_eq!(*frees.lock().unwrap(), [(MEMORY_WINDOW_HANDLE, va(base))]);
    // Once a buffer exists its free is bound to the window it came from.
    let _held = host.alloc_dma_zeroed(0x1000).expect("carve");
    assert_eq!(
        host.select_dma_window(&peripheral_window().resource),
        Err(DriverError::Busy)
    );
}

/// A slab reaches nothing of the host that carved it: the host may be
/// borrowed mutably, moved and dropped, and the slab dropped on another
/// thread, and its free still goes out once, under its grant. A slab once
/// freed through a pointer to the host itself, which the first two left
/// dangling.
#[test]
fn a_slab_outlives_whatever_becomes_of_its_host() {
    let mock = MockSyscalls::new();
    let base = mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let frees = mock.dma_frees();
    let mut host =
        RtDriverHost::new(caps(&[CapabilityId::MEM_DMA]), mock, &[dma_grant()], None).unwrap();
    let slab = host.alloc_dma_zeroed(0x1000).expect("carve");
    assert_eq!(
        host.select_dma_window(&dma_grant().resource),
        Err(DriverError::Busy)
    );
    let moved = host;
    drop(moved);
    std::thread::spawn(move || drop(slab))
        .join()
        .expect("the slab drops on its own thread");
    assert_eq!(*frees.lock().unwrap(), [(DMA_HANDLE, va(base))]);
}

#[test]
fn carves_go_under_the_window_from_the_bottom_of_memory_unless_one_is_selected() {
    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x4000, 0x7C00_0000);
    let base = mock.back(MEMORY_WINDOW_HANDLE, 0x4000, MEMORY_WINDOW_DEVICE_BASE);
    let frees = mock.dma_frees();
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MEM_DMA]),
        mock,
        &[peripheral_window(), memory_window()],
        None,
    )
    .unwrap();
    {
        let slab = host.alloc_dma_zeroed(0x1000).expect("carve");
        assert_eq!(slab.device_addr(), MEMORY_WINDOW_DEVICE_BASE);
    }
    assert_eq!(*frees.lock().unwrap(), [(MEMORY_WINDOW_HANDLE, va(base))]);

    let mock = MockSyscalls::new();
    mock.back(DMA_HANDLE, 0x4000, 0x7C00_0000);
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MEM_DMA]),
        mock,
        &[peripheral_window()],
        None,
    )
    .unwrap();
    let slab = host.alloc_dma_zeroed(0x1000).expect("carve");
    assert_eq!(slab.device_addr(), 0x7C00_0000, "else the first granted");
}

#[test]
fn only_a_delivered_dma_window_can_be_selected() {
    let mock = MockSyscalls::new();
    let mut host = RtDriverHost::new(
        caps(&[CapabilityId::MEM_DMA]),
        mock,
        &[regs_grant(), peripheral_window()],
        None,
    )
    .unwrap();
    assert_eq!(
        host.select_dma_window(&memory_window().resource),
        Err(DriverError::NotFound)
    );
    assert_eq!(
        host.select_dma_window(&regs_grant().resource),
        Err(DriverError::NotFound)
    );
}

#[test]
fn a_grant_handle_is_found_only_for_the_exact_resource() {
    let mock = MockSyscalls::new();
    let host = RtDriverHost::new(
        caps(&[]),
        mock,
        &[regs_grant(), peripheral_window(), memory_window()],
        None,
    )
    .unwrap();
    assert_eq!(
        host.grant_handle(&memory_window().resource),
        Some(MEMORY_WINDOW_HANDLE)
    );
    assert_eq!(host.grant_handle(&regs_grant().resource), Some(REGS_HANDLE));
    assert_eq!(
        host.grant_handle(&HwResource::dma_translated(
            0x4000_0000,
            0x1000,
            0,
            tairix_abi::DmaCoherence::Snooped
        )),
        None
    );
}

#[test]
fn rejects_an_over_long_grant_table() {
    let mock = MockSyscalls::new();
    let grants = [regs_grant(); MAX_GRANTS + 1];
    assert_eq!(
        RtDriverHost::new(caps(&[]), mock, &grants, None).err(),
        Some(DriverError::LengthOutOfRange)
    );
}

#[test]
fn resolves_the_right_grant_among_several() {
    // A host holding all three grants resolves an MMIO request to the
    // register grant, a bus request to the bus window, and a carve to the DMA
    // grant — never crossing them.
    let mock = MockSyscalls::new();
    mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    mock.back(BUSWIN_HANDLE, OUTBOUND_SIZE as usize, 0);
    mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP, CapabilityId::MEM_DMA]),
        mock,
        &[regs_grant(), buswin_grant(), dma_grant()],
        None,
    )
    .unwrap();

    assert_eq!(
        host.map_window(REGS_BASE, 0x10).unwrap().phys_base(),
        REGS_BASE
    );
    let bar = OUTBOUND_PCIE_BASE + 0x2000;
    assert_eq!(host.map_window(bar, 0x10).unwrap().phys_base(), bar);
    assert_eq!(
        host.alloc_dma_zeroed(0x1000).unwrap().device_addr(),
        DMA_DEVICE_BASE
    );
}

// --- `from_grants_query` (the production start-up path, `plans/PI.md` 5d-2) --

#[test]
fn from_grants_query_builds_the_table_the_kernel_delivered() {
    // The kernel minted a register grant and a DMA grant for this driver and
    // delivers them through `resource_grants`; the host decodes the delivery
    // and maps/carves against exactly those grants.
    let mock = MockSyscalls::new();
    mock.deliver(regs_grant());
    mock.deliver(dma_grant());
    let base = mock.back(REGS_HANDLE, REGS_LEN as usize, 0);
    mock.back(DMA_HANDLE, 0x4000, DMA_DEVICE_BASE);
    let host = RtDriverHost::from_grants_query(
        caps(&[CapabilityId::MMIO_MAP, CapabilityId::MEM_DMA]),
        mock,
        None,
    )
    .expect("the delivered grants build a host");

    let window = host.map_window(REGS_BASE, 0x10).expect("regs map");
    assert_eq!(window.phys_base(), REGS_BASE);
    window.write_u32(0, 0x1234_5678).expect("write");
    let readback = unsafe { base.cast::<u32>().read() };
    assert_eq!(readback, 0x1234_5678);
    assert_eq!(
        host.alloc_dma_zeroed(0x1000).expect("carve").device_addr(),
        DMA_DEVICE_BASE
    );
}

#[test]
fn from_grants_query_with_no_grants_builds_a_host_that_maps_nothing() {
    // An unbound driver (the kernel minted no grants) is a valid, empty
    // result: the host builds, but any map is refused.
    let mock = MockSyscalls::new();
    let host = RtDriverHost::from_grants_query(caps(&[CapabilityId::MMIO_MAP]), mock, None)
        .expect("an empty grant set still builds a host");
    assert_eq!(
        host.map_window(REGS_BASE, 0x10).unwrap_err(),
        MmioMapError::InvalidRegion
    );
}

#[test]
fn from_grants_query_refuses_more_grants_than_the_cap() {
    // The kernel delivering more than `MAX_GRANTS` records cannot fit the
    // host's fixed buffer; the syscall reports `BufferTooSmall` and the host
    // fails closed as a packaging defect.
    let mock = MockSyscalls::new();
    for _ in 0..=MAX_GRANTS {
        mock.deliver(regs_grant());
    }
    assert_eq!(
        RtDriverHost::from_grants_query(caps(&[]), mock, None).err(),
        Some(DriverError::LengthOutOfRange)
    );
}

#[test]
fn from_grants_query_surfaces_a_kernel_refusal_fail_closed() {
    // Any other negative result from the syscall is a kernel refusal: the
    // host builds no grant table rather than guessing.
    let mock = MockSyscalls::new();
    mock.fail_grants(Errno::PermissionDenied);
    assert_eq!(
        RtDriverHost::from_grants_query(caps(&[]), mock, None).err(),
        Some(DriverError::Unsupported)
    );
}

#[test]
fn resources_exposes_the_granted_resources_in_delivery_order() {
    // A driver process derives its concrete bring-up inputs (the BAR window,
    // the DMA aperture) from the same grants the host maps over, without a
    // second `resource_grants` syscall.
    let mock = MockSyscalls::new();
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP, CapabilityId::MEM_DMA]),
        mock,
        &[buswin_grant(), dma_grant()],
        None,
    )
    .unwrap();

    let resources: Vec<HwResource> = host.resources().copied().collect();
    assert_eq!(
        resources,
        vec![buswin_grant().resource, dma_grant().resource]
    );
}

#[test]
fn resources_is_empty_for_an_unbound_driver() {
    let mock = MockSyscalls::new();
    let host = RtDriverHost::new(caps(&[]), mock, &[], None).unwrap();
    assert_eq!(host.resources().count(), 0);
}

// --- `notify_wait`: interrupt-driven park on a granted IRQ line ----------

/// An interrupt-line grant: handle `4`, GICv2 SPI line `34`.
const IRQ_HANDLE: u64 = 4;
const IRQ_LINE: u32 = 34;

fn irq_grant() -> GrantedResource {
    GrantedResource::new(IRQ_HANDLE, HwResource::irq(u64::from(IRQ_LINE), 1))
}

#[test]
fn notify_wait_binds_the_granted_line_once_then_parks_each_call() {
    // An interrupt-driven driver (e.g. the user-space virtio-input keyboard)
    // parks on its granted device interrupt rather than busy-polling. The first `notify_wait` binds the line the
    // node granted; every call (the first included) parks on `irq_wait`. The
    // bind is cached, so a second call binds no second time.
    let mock = MockSyscalls::new();
    let (line, binds, waits) = mock.irq_observers();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::IRQ_BIND]), mock, &[irq_grant()], None).unwrap();

    let first = tairix_abi::driver::virtio::VirtioHost::notify_wait(&host, 0, u64::MAX);
    let second = tairix_abi::driver::virtio::VirtioHost::notify_wait(&host, 0, u64::MAX);

    assert_eq!(line.get(), IRQ_LINE, "binds the node's granted line");
    assert_eq!(binds.get(), 1, "the line is bound exactly once (cached)");
    assert_eq!(waits.get(), 2, "every call parks on irq_wait");
    assert_eq!(first, CompletionSignal::Fired, "the mock irq_wait fires");
    assert_eq!(second, CompletionSignal::Fired, "the mock irq_wait fires");
}

#[test]
fn a_waits_clock_is_the_kernels_monotonic_clock() {
    let mock = MockSyscalls::new();
    mock.clock_ns.set(1_234_567);
    let host = RtDriverHost::new(caps(&[]), mock, &[], None).unwrap();
    assert_eq!(
        tairix_abi::driver::virtio::VirtioHost::now_ns(&host),
        1_234_567
    );
}

#[test]
fn notify_wait_without_an_irq_grant_is_a_noop() {
    // A driver granted no IRQ line cannot park on one; `notify_wait` returns
    // `TimedOut` without binding or waiting, so its caller fails the
    // outstanding transfer closed rather than mistaking the refusal for a
    // completion (fail safe, never a wedged wait).
    let mock = MockSyscalls::new();
    let (_, binds, waits) = mock.irq_observers();
    let host = RtDriverHost::new(
        caps(&[CapabilityId::IRQ_BIND, CapabilityId::MEM_DMA]),
        mock,
        &[dma_grant()],
        None,
    )
    .unwrap();

    let signal = tairix_abi::driver::virtio::VirtioHost::notify_wait(&host, 0, u64::MAX);
    assert_eq!(binds.get(), 0);
    assert_eq!(waits.get(), 0);
    assert_eq!(signal, CompletionSignal::TimedOut);
}

#[test]
fn notify_wait_without_the_bind_capability_is_a_noop() {
    // Capability before the trap: a driver lacking
    // `CAP_IRQ_BIND` never issues the bind, even with an IRQ grant present.
    let mock = MockSyscalls::new();
    let (_, binds, waits) = mock.irq_observers();
    let host = RtDriverHost::new(caps(&[]), mock, &[irq_grant()], None).unwrap();

    let signal = tairix_abi::driver::virtio::VirtioHost::notify_wait(&host, 0, u64::MAX);
    assert_eq!(binds.get(), 0);
    assert_eq!(waits.get(), 0);
    assert_eq!(signal, CompletionSignal::TimedOut);
}

#[test]
fn notify_wait_does_not_park_when_the_bind_is_refused() {
    // A refused bind (the kernel rejects the line) must not be papered over
    // with a wait on an unbound handle: `notify_wait` returns `TimedOut` and
    // the bind is retried on the next call (fail closed, no cached
    // bogus handle).
    let mock = MockSyscalls::new();
    mock.fail_irq_bind(Errno::PermissionDenied);
    let (_, binds, waits) = mock.irq_observers();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::IRQ_BIND]), mock, &[irq_grant()], None).unwrap();

    let first = tairix_abi::driver::virtio::VirtioHost::notify_wait(&host, 0, u64::MAX);
    let second = tairix_abi::driver::virtio::VirtioHost::notify_wait(&host, 0, u64::MAX);
    assert_eq!(binds.get(), 2, "a refused bind is retried, never cached");
    assert_eq!(waits.get(), 0, "never parks on an unbound handle");
    assert_eq!(first, CompletionSignal::TimedOut);
    assert_eq!(second, CompletionSignal::TimedOut);
}

#[test]
fn bind_irq_binds_once_and_caches_the_handle() {
    // The explicit preflight a park-dependent event loop runs: the first
    // call binds the granted line, the second is answered from the cache.
    let mock = MockSyscalls::new();
    let (line, binds, _) = mock.irq_observers();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::IRQ_BIND]), mock, &[irq_grant()], None).unwrap();

    assert_eq!(host.bind_irq(), Ok(()));
    assert_eq!(host.bind_irq(), Ok(()));
    assert_eq!(line.get(), IRQ_LINE, "binds the node's granted line");
    assert_eq!(binds.get(), 1, "the line is bound exactly once (cached)");
}

#[test]
fn bind_irq_without_the_bind_capability_is_permission_denied() {
    // Capability before the trap: no `CAP_IRQ_BIND`, no bind syscall, and
    // the caller learns its interrupt park cannot work (fail loud).
    let mock = MockSyscalls::new();
    let (_, binds, _) = mock.irq_observers();
    let host = RtDriverHost::new(caps(&[]), mock, &[irq_grant()], None).unwrap();

    assert_eq!(host.bind_irq(), Err(DriverError::PermissionDenied));
    assert_eq!(binds.get(), 0);
}

#[test]
fn bind_irq_without_an_irq_grant_is_not_found() {
    // A mis-provisioned node granted no IRQ line: the preflight reports it
    // rather than letting the event loop degrade into a busy re-poll.
    let mock = MockSyscalls::new();
    let (_, binds, _) = mock.irq_observers();
    let host = RtDriverHost::new(
        caps(&[CapabilityId::IRQ_BIND, CapabilityId::MEM_DMA]),
        mock,
        &[dma_grant()],
        None,
    )
    .unwrap();

    assert_eq!(host.bind_irq(), Err(DriverError::NotFound));
    assert_eq!(binds.get(), 0);
}

#[test]
fn bind_irq_surfaces_a_refused_bind_and_caches_nothing() {
    // A kernel-refused bind is surfaced and retried on the next call —
    // never a cached bogus handle.
    let mock = MockSyscalls::new();
    mock.fail_irq_bind(Errno::PermissionDenied);
    let (_, binds, _) = mock.irq_observers();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::IRQ_BIND]), mock, &[irq_grant()], None).unwrap();

    assert_eq!(host.bind_irq(), Err(DriverError::DeviceFault));
    assert_eq!(host.bind_irq(), Err(DriverError::DeviceFault));
    assert_eq!(binds.get(), 2, "a refused bind is retried, never cached");
}

// --- `mailbox`: client-side firmware property exchange over `ipc_call` ---

#[test]
fn mailbox_exchange_marshals_to_the_endpoint_and_decodes_the_reply() {
    use tairix_abi::driver::mailbox::{MailboxChannel, MAILBOX_PROPERTY_WORDS};
    use tairix_abi::mailbox_ipc;

    // The host's `MailboxChannel` is purely the client side of the IPC: it
    // encodes the request, posts it to the well-known mailbox endpoint, and
    // decodes the service's response back into the caller's buffer in place.
    let mut request = [0u32; MAILBOX_PROPERTY_WORDS];
    for (i, word) in request.iter_mut().enumerate() {
        *word = 0x2000_0000 + u32::try_from(i).expect("index fits u32");
    }
    let mut response = [0u32; MAILBOX_PROPERTY_WORDS];
    for (i, word) in response.iter_mut().enumerate() {
        *word = 0x3000_0000 + u32::try_from(i).expect("index fits u32");
    }
    let mut reply_bytes = [0u8; mailbox_ipc::REPLY_LEN];
    mailbox_ipc::encode_reply(&mut reply_bytes, &response).expect("encodes");

    let mock = MockSyscalls::new();
    mock.set_ipc_reply(&reply_bytes);
    let host = RtDriverHost::new(caps(&[CapabilityId::MAILBOX]), mock, &[], None).unwrap();

    let mut message = request;
    MailboxChannel::exchange(&host, &mut message).expect("exchange succeeds");
    assert_eq!(message, response, "the reply buffer is decoded in place");
}

#[test]
fn mailbox_exchange_fails_closed_on_a_transport_error() {
    use tairix_abi::driver::mailbox::{MailboxChannel, MAILBOX_PROPERTY_WORDS};

    // A missing `CAP_MAILBOX` (or any other kernel refusal of the call) is
    // surfaced as a `DriverError`, never papered over.
    let mock = MockSyscalls::new();
    mock.fail_ipc_call(Errno::PermissionDenied);
    let host = RtDriverHost::new(caps(&[]), mock, &[], None).unwrap();

    let mut message = [0u32; MAILBOX_PROPERTY_WORDS];
    assert_eq!(
        MailboxChannel::exchange(&host, &mut message),
        Err(DriverError::PermissionDenied)
    );
}

#[test]
fn mailbox_exchange_surfaces_a_service_error_reply() {
    use tairix_abi::driver::mailbox::{MailboxChannel, MAILBOX_PROPERTY_WORDS};
    use tairix_abi::mailbox_ipc;

    // A status-framed error reply (the service mapped its `DriverError` to an
    // `Errno`) fails the exchange closed: a firmware fault / timeout
    // (`NotImplemented` image) folds to `DeviceFault`.
    let mut reply_bytes = [0u8; mailbox_ipc::REPLY_LEN];
    let n =
        mailbox_ipc::encode_error_reply(&mut reply_bytes, Errno::NotImplemented).expect("encodes");

    let mock = MockSyscalls::new();
    mock.set_ipc_reply(&reply_bytes[..n]);
    let host = RtDriverHost::new(caps(&[CapabilityId::MAILBOX]), mock, &[], None).unwrap();

    let mut message = [0u32; MAILBOX_PROPERTY_WORDS];
    assert_eq!(
        MailboxChannel::exchange(&host, &mut message),
        Err(DriverError::DeviceFault)
    );
}

#[test]
fn emit_node_publishes_the_child_through_the_syscall() {
    use tairix_abi::hwtree::{HwDeviceClass, HwMatchKey, HwNode};

    // A bus driver publishes an enumerated child; the host forwards the
    // encoded node through `hw_emit_node` and reports success. The kernel — not the host — enforces `CAP_HW_EMIT` and
    // the grant-coverage check, so the host adds no authority of its own.
    let mock = MockSyscalls::new();
    let emitted = mock.emitted();
    let host = RtDriverHost::new(caps(&[CapabilityId::HW_EMIT]), mock, &[], None).unwrap();

    let mut child = HwNode::new(3, 2, HwDeviceClass::Input);
    child
        .push_match_key(HwMatchKey::usb(0x1234, 0x5678, 0x03_01_01))
        .expect("match key fits");
    assert_eq!(DriverHost::emit_node(&host, child), Ok(()));

    // The exact node reached the syscall seam.
    assert_eq!(emitted.borrow().len(), 1);
    assert_eq!(emitted.borrow()[0], child);
}

#[test]
fn emit_node_surfaces_a_kernel_refusal_fail_closed() {
    use tairix_abi::hwtree::{HwDeviceClass, HwNode};

    // A kernel refusal — the driver lacks `CAP_HW_EMIT`, or the node requests
    // a resource outside its grants — is surfaced as `PermissionDenied`,
    // never papered over.
    let mock = MockSyscalls::new();
    mock.fail_emit_node(Errno::PermissionDenied);
    let host = RtDriverHost::new(caps(&[]), mock, &[], None).unwrap();

    let child = HwNode::new(3, 2, HwDeviceClass::Input);
    assert_eq!(
        DriverHost::emit_node(&host, child),
        Err(DriverError::PermissionDenied)
    );
}

// --- URB transport: the class driver's endpoint id + shared buffer ------

/// A grant handle for the forwarded shared URB buffer.
const SHM_HANDLE: u64 = 9;

#[test]
fn endpoint_grant_reads_the_endpoint_grant_base() {
    // A class driver's matched interface node carried a per-endpoint grant;
    // its `base` is the URB transport endpoint id the driver `ipc_call`s.
    let mock = MockSyscalls::new();
    let host = RtDriverHost::new(
        caps(&[]),
        mock,
        &[GrantedResource::new(7, HwResource::endpoint(0xD012_5701))],
        None,
    )
    .unwrap();
    assert_eq!(host.endpoint_grant(), Some(0xD012_5701));
}

#[test]
fn a_property_reads_its_own_key_alone() {
    let host = RtDriverHost::new(
        caps(&[]),
        MockSyscalls::new(),
        &[
            GrantedResource::new(7, HwResource::endpoint(0xD012_5701)),
            GrantedResource::new(8, HwResource::property(HwProperty::UsbInterface, 3)),
        ],
        None,
    )
    .unwrap();
    assert_eq!(host.property(HwProperty::UsbInterface), Some(3));
    let bare = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP]),
        MockSyscalls::new(),
        &[regs_grant()],
        None,
    )
    .unwrap();
    assert_eq!(bare.property(HwProperty::UsbInterface), None);
}

#[test]
fn endpoint_grant_is_none_without_an_endpoint_grant() {
    let mock = MockSyscalls::new();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();
    assert_eq!(host.endpoint_grant(), None);
}

#[test]
fn port_grant_resolves_the_handle_the_port_traps_take() {
    // A port grant names a range to address, not a window to map, so what a
    // driver needs from it is the handle the trap resolves — never the base
    // (which `sole_port_range` reads from the resource itself).
    let mock = MockSyscalls::new();
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP]),
        mock,
        &[
            regs_grant(),
            GrantedResource::new(11, HwResource::port(0x70, 2)),
        ],
        None,
    )
    .unwrap();
    assert_eq!(host.port_grant(), Some(11));
    assert_eq!(
        tairix_abi::driver::sole_port_range(host.resources()),
        Ok((0x70, 2))
    );
}

#[test]
fn port_grant_is_none_without_a_port_grant() {
    let mock = MockSyscalls::new();
    let host =
        RtDriverHost::new(caps(&[CapabilityId::MMIO_MAP]), mock, &[regs_grant()], None).unwrap();
    assert_eq!(host.port_grant(), None);
}

#[test]
fn map_shared_maps_the_granted_region() {
    // The HCD created the region and forwarded it as a `Shared` grant; the
    // class driver maps the same frames through `shm_map`.
    let mock = MockSyscalls::new();
    let base = mock.back(SHM_HANDLE, 64, 0);
    let host = RtDriverHost::new(
        caps(&[CapabilityId::SHM]),
        mock,
        &[GrantedResource::new(SHM_HANDLE, HwResource::shared(0x5147))],
        None,
    )
    .unwrap();
    // Both the base and the kernel-reported region length come back; the
    // driver never sizes the shared bytes from the granting task's claim.
    assert_eq!(host.map_shared(), Ok((base, 64)));
}

#[test]
fn the_shared_buffer_is_handed_out_once_and_whole() {
    let mock = MockSyscalls::new();
    mock.back(SHM_HANDLE, 64, 0);
    let host = RtDriverHost::new(
        caps(&[CapabilityId::SHM]),
        mock,
        &[GrantedResource::new(SHM_HANDLE, HwResource::shared(0x5147))],
        None,
    )
    .unwrap();
    let buffer = host.shared_buffer(32).expect("mapped");
    assert_eq!(buffer.len(), 64, "the kernel's own length");
    buffer[63] = 7;
    assert_eq!(buffer[63], 7);
    assert_eq!(
        host.shared_buffer(32),
        Err(DriverError::Busy),
        "never a second alias"
    );
}

#[test]
fn a_shared_buffer_shorter_than_asked_is_refused() {
    let mock = MockSyscalls::new();
    mock.back(SHM_HANDLE, 64, 0);
    let host = RtDriverHost::new(
        caps(&[CapabilityId::SHM]),
        mock,
        &[GrantedResource::new(SHM_HANDLE, HwResource::shared(0x5147))],
        None,
    )
    .unwrap();
    assert_eq!(host.shared_buffer(65), Err(DriverError::LengthOutOfRange));
}

#[test]
fn a_shared_region_no_slice_may_span_is_refused() {
    let mock = MockSyscalls::new();
    mock.back(SHM_HANDLE, 64, 0);
    mock.shm_len.set(Some(isize::MAX as u64 + 1));
    let host = RtDriverHost::new(
        caps(&[CapabilityId::SHM]),
        mock,
        &[GrantedResource::new(SHM_HANDLE, HwResource::shared(0x5147))],
        None,
    )
    .unwrap();
    assert!(matches!(
        host.shared_buffer(1),
        Err(DriverError::LengthOutOfRange)
    ));
}

#[test]
fn map_shared_without_a_grant_is_not_found() {
    let mock = MockSyscalls::new();
    let host = RtDriverHost::new(caps(&[CapabilityId::SHM]), mock, &[regs_grant()], None).unwrap();
    assert_eq!(host.map_shared(), Err(DriverError::NotFound));
}

#[test]
fn map_shared_surfaces_a_kernel_refusal_fail_closed() {
    // An unknown/forged grant handle fails the `shm_map` closed; the host
    // never fabricates a mapping.
    let mock = MockSyscalls::new();
    // No backing registered for `SHM_HANDLE`, so the mock's `shm_map` returns
    // `NotFound`, which the host folds to `Unsupported` (a non-permission
    // kernel refusal).
    let host = RtDriverHost::new(
        caps(&[CapabilityId::SHM]),
        mock,
        &[GrantedResource::new(SHM_HANDLE, HwResource::shared(0x5147))],
        None,
    )
    .unwrap();
    assert_eq!(host.map_shared(), Err(DriverError::Unsupported));
}

/// Publishing a device's channels settles the driver's node once all of them
/// are in the tree, so the device manager never sees some of a device's
/// channels; a refused publication settles nothing.
#[test]
fn publishing_channels_settles_the_driver_once_all_are_in_the_tree() {
    use crate::tree::{publish_channels, ChannelNode, TreeCalls};
    use tairix_abi::HwDeviceClass;

    struct Recorded {
        calls: std::vec::Vec<&'static str>,
        emitted: std::vec::Vec<u64>,
        refuse_from: usize,
    }
    impl TreeCalls for Recorded {
        fn emit(&mut self, node: &tairix_abi::HwNode) -> i64 {
            self.calls.push("emit");
            self.emitted.extend(node.channel_endpoint(b"test,frames"));
            self.emitted.extend(node.channel_endpoint(b"test,control"));
            if self.emitted.len() > self.refuse_from {
                return Errno::PermissionDenied.to_syscall();
            }
            7
        }
        fn settle(&mut self) -> i64 {
            self.calls.push("settle");
            0
        }
    }
    let recorded = |refuse_from| Recorded {
        calls: std::vec::Vec::new(),
        emitted: std::vec::Vec::new(),
        refuse_from,
    };
    let channel = |compatible, endpoint| ChannelNode {
        class: HwDeviceClass::Network,
        compatible,
        endpoint,
        facts: &[],
    };
    let channels = [
        channel(&b"test,frames"[..], 0x55),
        channel(b"test,control", 0x56),
    ];

    let mut tree = recorded(usize::MAX);
    assert_eq!(publish_channels(&mut tree, &channels), Ok(()));
    assert_eq!(tree.calls, ["emit", "emit", "settle"]);
    assert_eq!(tree.emitted, [0x55, 0x56]);

    let mut refused = recorded(1);
    assert_eq!(
        publish_channels(&mut refused, &channels),
        Err(Errno::PermissionDenied),
        "the kernel's refusal, as it gave it"
    );
    assert_eq!(refused.calls, ["emit", "emit"], "nothing to settle for");
}

/// A bound channel let go is taken down, so a driver that goes on without
/// serving it leaves nothing bound for a caller to wait on.
#[test]
fn a_bound_channel_let_go_is_taken_down() {
    use tairix_abi::SyscallNumber;

    tairix_abi_trap::seam::arm(0);
    let channel = crate::channel::BoundChannel(0x5EAD_0010);
    assert_eq!(channel.endpoint(), 0x5EAD_0010);
    assert!(tairix_abi_trap::seam::calls().is_empty(), "held, it stays");
    drop(channel);
    let destroy = u64::from(SyscallNumber::CALL_DESTROY.as_u16());
    assert_eq!(
        tairix_abi_trap::seam::calls(),
        [(destroy, [0x5EAD_0010, 0, 0, 0, 0, 0])]
    );
}

const REGION_HANDLE: u64 = 9;

fn region() -> HwResource {
    HwResource::memory_region(0x1_0000_0000, 0x4000, 1)
}

/// A host granted one memory region backed by the mock, with the base the
/// mock maps it at.
/// A host granted [`region`], the base its backing lies at, and the windows
/// unmapped and the last mapping asked of the kernel.
struct RegionHost {
    host: RtDriverHost<MockSyscalls>,
    base: NonNull<u8>,
    unmaps: Rc<RefCell<Vec<u64>>>,
    last_mmio: Rc<Cell<(u64, usize, Option<RegionCaching>)>>,
}

fn region_host(held: &[CapabilityId]) -> RegionHost {
    let mock = MockSyscalls::new();
    let base = mock.back(REGION_HANDLE, 0x4000, 0);
    let unmaps = Rc::clone(&mock.unmaps);
    let last_mmio = mock.last_mmio();
    let host = RtDriverHost::new(
        caps(held),
        mock,
        &[regs_grant(), GrantedResource::new(REGION_HANDLE, region())],
        None,
    )
    .expect("grants fit");
    RegionHost {
        host,
        base,
        unmaps,
        last_mmio,
    }
}

#[test]
fn a_memory_part_is_mapped_through_its_grant_and_handed_back() {
    let RegionHost {
        host,
        base,
        unmaps,
        last_mmio,
    } = region_host(&[CapabilityId::MMIO_MAP]);
    let window = host
        .map_memory(&region(), 0x1000, 0x2000, RegionCaching::WriteCombine)
        .expect("maps");
    assert_eq!(
        last_mmio.get(),
        (0x1000, 0x2000, Some(RegionCaching::WriteCombine)),
        "the kernel is asked for the caching the device states"
    );
    assert_eq!((window.offset(), window.len()), (0x1000, 0x2000));
    assert_eq!(va(base) + 0x1000, window.mapped_at() as u64);
    window.write(0x10, b"part").expect("in bounds");
    // SAFETY: the backing outlives the host, which the test still holds.
    let landed = unsafe { core::slice::from_raw_parts(base.byte_add(0x1010).as_ptr(), 4) };
    assert_eq!(landed, b"part");
    let again = host
        .map_memory(&region(), 0x1000, 0x2000, RegionCaching::WriteBack)
        .expect("maps again");
    assert_eq!(
        again.mapped_at(),
        window.mapped_at(),
        "the mock maps a part where it lies; the kernel would place it afresh"
    );
    host.unmap_memory(window).expect("handed back");
    host.unmap_memory(again).expect("handed back");
    let part = va(base) + 0x1000;
    assert_eq!(*unmaps.borrow(), [part, part]);
}

#[test]
fn only_a_granted_region_is_mapped_and_only_with_the_capability() {
    let host = region_host(&[CapabilityId::MMIO_MAP]).host;
    let elsewhere = HwResource::memory_region(0x2_0000_0000, 0x4000, 1);
    assert_eq!(
        host.map_memory(&elsewhere, 0, 0x1000, RegionCaching::WriteBack)
            .err(),
        Some(DriverError::NotFound)
    );
    assert_eq!(
        host.map_memory(
            &HwResource::mmio(REGS_BASE, REGS_LEN),
            0,
            0x10,
            RegionCaching::WriteBack
        )
        .err(),
        Some(DriverError::NotFound),
        "a register window is no memory region"
    );
    assert_eq!(
        host.map_memory(&region(), 0x3000, 0x2000, RegionCaching::WriteBack)
            .err(),
        Some(DriverError::OutOfRange),
        "the kernel's refusal of a part past the region"
    );
    let bare = region_host(&[]).host;
    assert_eq!(
        bare.map_memory(&region(), 0, 0x1000, RegionCaching::WriteBack)
            .err(),
        Some(DriverError::PermissionDenied)
    );
}

#[test]
fn a_part_the_kernel_will_not_unmap_comes_back_still_mapped() {
    let mock = MockSyscalls::new();
    let base = mock.back(REGION_HANDLE, 0x4000, 0);
    mock.unmap_error.set(Some(Errno::NotFound));
    let host = RtDriverHost::new(
        caps(&[CapabilityId::MMIO_MAP]),
        mock,
        &[GrantedResource::new(REGION_HANDLE, region())],
        None,
    )
    .expect("grants fit");
    let window = host
        .map_memory(&region(), 0, 0x1000, RegionCaching::Uncached)
        .expect("maps");
    let (kept, why) = host.unmap_memory(window).expect_err("refused");
    assert_eq!(why, DriverError::NotFound);
    assert_eq!(kept.mapped_at() as u64, va(base));
    kept.write(0, &[1]).expect("still the caller's");
}

#[test]
fn a_refused_or_baseless_mapping_answer_forms_no_pointer() {
    let refused = Errno::PermissionDenied.to_syscall();
    assert_eq!(kernel_mapping(refused), Err(refused));
    assert_eq!(kernel_mapping(i64::MIN), Err(i64::MIN));
    assert_eq!(kernel_mapping(0), Err(0), "nothing is mapped at zero");
}

#[test]
fn a_kernel_mapping_base_becomes_a_pointer_at_that_address() {
    assert_eq!(
        kernel_mapping(0x4000_0000).map(|base| base.addr().get()),
        Ok(0x4000_0000)
    );
}

/// A firmware file of `len` bytes, no two neighbouring chunks alike.
fn firmware_file(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
}

fn pin_of(file: &[u8]) -> tairix_abi::driver::firmware::FirmwarePin {
    tairix_abi::driver::firmware::FirmwarePin {
        name: "radio.bin",
        size: file.len() as u32,
        sha256: tairix_crypto::sha256(file),
        source: "https://example.invalid/radio.bin",
    }
}

fn firmware_host(
    file: &[u8],
    short: Option<usize>,
) -> (RtDriverHost<MockSyscalls>, Rc<Cell<usize>>) {
    let mock = MockSyscalls::new();
    mock.serve_firmware(file, short);
    let reads = Rc::clone(&mock.firmware_reads);
    let host = RtDriverHost::new(caps(&[CapabilityId::IPC_ENDPOINT]), mock, &[], None).unwrap();
    (host, reads)
}

#[test]
fn a_firmware_file_is_read_whole_in_chunks_and_held_to_its_pin() {
    use tairix_abi::driver::firmware::FIRMWARE_CHUNK_MAX;
    let file = firmware_file(2 * FIRMWARE_CHUNK_MAX as usize + 5);
    let (host, reads) = firmware_host(&file, None);
    assert_eq!(host.read_firmware(&pin_of(&file)), Ok(file));
    assert_eq!(reads.get(), 3);
}

#[test]
fn a_file_that_is_not_the_pinned_one_is_refused() {
    let file = firmware_file(1000);
    let mut altered = file.clone();
    altered[999] ^= 1;
    let (host, _) = firmware_host(&altered, None);
    assert_eq!(
        host.read_firmware(&pin_of(&file)),
        Err(DriverError::SignatureInvalid)
    );
    let (host, reads) = firmware_host(&file[..999], None);
    assert_eq!(
        host.read_firmware(&pin_of(&file)),
        Err(DriverError::SignatureInvalid),
        "another length is refused at the first answer"
    );
    assert_eq!(reads.get(), 1);
}

#[test]
fn a_short_answer_is_malformed() {
    let file = firmware_file(1000);
    let (host, _) = firmware_host(&file, Some(100));
    assert_eq!(
        host.read_firmware(&pin_of(&file)),
        Err(DriverError::BadMagic)
    );
}

#[test]
fn a_pin_no_store_could_serve_is_never_asked_for() {
    use tairix_abi::driver::firmware::FIRMWARE_FILE_MAX;
    let (host, reads) = firmware_host(b"x", None);
    for size in [0, FIRMWARE_FILE_MAX + 1] {
        let pin = tairix_abi::driver::firmware::FirmwarePin {
            size,
            ..pin_of(b"x")
        };
        assert_eq!(host.read_firmware(&pin), Err(DriverError::LengthOutOfRange));
    }
    assert_eq!(reads.get(), 0);
}

#[test]
fn the_stores_refusals_keep_their_meaning() {
    let file = firmware_file(10);
    let mock = MockSyscalls::new();
    mock.fail_ipc_call(Errno::PermissionDenied);
    let host = RtDriverHost::new(caps(&[]), mock, &[], None).unwrap();
    assert_eq!(
        host.read_firmware(&pin_of(&file)),
        Err(DriverError::PermissionDenied)
    );
    for (refusal, expected) in [
        (Errno::NotFound, DriverError::NotFound),
        (Errno::OutOfMemory, DriverError::OutOfMemory),
        (Errno::LengthOutOfRange, DriverError::DeviceFault),
    ] {
        let mock = MockSyscalls::new();
        mock.set_ipc_reply(&tairix_abi::reply::encode_status_reply(Err(refusal)));
        let host = RtDriverHost::new(caps(&[]), mock, &[], None).unwrap();
        assert_eq!(host.read_firmware(&pin_of(&file)), Err(expected));
    }
}
