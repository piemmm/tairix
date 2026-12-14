//! The hart's interrupt file, the unit confining each function's messages to
//! a file of its own, and the run.

use alloc::boxed::Box;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_abi::driver::msix::MsiMessage;
use tairix_abi::{MmioMapError, MmioMapper, RegisterWindow, NANOS_PER_SEC};
use tairix_arch_api::PageTableFrames;
use tairix_arch_riscv64::fdt::supervisor_aia;
use tairix_arch_riscv64::imsic::{HartFile, Imsic, InterruptFile};
use tairix_arch_riscv64::trap;
use tairix_fdt::{placed_nodes, DmaReach};
use tairix_itest_heap_frames::heap_pool;
use tairix_itest_port_kernel::Boot;
use tairix_kernel_iommu_api::{Clock, IommuUnit, Notice, Signalling, UNBOUNDED_BUS};
use tairix_kernel_iommu_riscv::RiscvUnit;
use tairix_kernel_mem::FrameTableSource;
use tairix_test_msi_vertical::{
    arrive, await_arrival, expect_arrivals, finish, host, sources, Refusal, Source, Step,
};

tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
tairix_itest_port_kernel::serial_panic!();
tairix_itest_port_kernel::entry!(main);

/// Frames for the unit's tables and the functions' interrupt files.
const TABLE_FRAMES: usize = 256;

/// The identity a function's file raises when a message enables it.
const VECTOR: u32 = 1;

/// The hart-file identities the files' notices raise, which the vertical
/// counts by their own number.
const A_NOTICE: u32 = 1;
const B_NOTICE: u32 = 2;

/// Where B's file sits in the block the two files share.
const SECOND_FILE: usize = 512;

/// Registers at their physical addresses: translation is off.
struct Physical;

impl MmioMapper for Physical {
    fn map_window(&self, phys_base: u64, len: usize) -> Result<RegisterWindow, MmioMapError> {
        let base = usize::try_from(phys_base)
            .ok()
            .and_then(|base| NonNull::new(core::ptr::with_exposed_provenance_mut::<u8>(base)))
            .ok_or(MmioMapError::InvalidRegion)?;
        // SAFETY: with translation off, `phys_base` is the device's register
        // window itself, which this run alone drives.
        Ok(unsafe { RegisterWindow::from_mapping(phys_base, base, len) })
    }
}

/// The `time` CSR read against the tree's timebase.
struct Time(u64);

impl Clock for Time {
    fn now_ns(&self) -> u64 {
        let ticks: u64;
        // SAFETY: `rdtime` reads the time CSR and nothing else.
        unsafe { core::arch::asm!("rdtime {}", out(reg) ticks, options(nomem, nostack)) };
        u64::try_from(u128::from(ticks) * u128::from(NANOS_PER_SEC) / u128::from(self.0))
            .unwrap_or(u64::MAX)
    }
}

/// Count every identity the hart's file holds, by its own number.
extern "C" fn dispatch() {
    loop {
        let identity = HartFile.claim();
        if identity == 0 {
            break;
        }
        arrive(usize::try_from(identity).ok());
    }
}

/// One function's file: a pending doubleword, then an enable one, per 64
/// identities.
struct File(NonNull<AtomicU64>);

impl File {
    fn pending(&self) -> u64 {
        // SAFETY: the file's first doubleword, in a block the run holds for
        // good.
        unsafe { self.0.as_ref() }.load(Ordering::Acquire)
    }

    fn enable(&self, identity: u32) {
        // SAFETY: as `pending`, the second doubleword.
        unsafe { self.0.add(1).as_ref() }.fetch_or(1 << identity, Ordering::AcqRel);
    }
}

fn main(boot: Boot) -> ! {
    finish(
        "msi isolation: a's message stayed in its own file",
        run(boot),
    )
}

fn run(boot: Boot) -> Result<(), Refusal> {
    let discovery = |what| (Step::Discovery, Some(what));
    let bring_up = |what| (Step::BringUp, Some(what));
    let fdt = boot.tree().map_err(|_| discovery("tree"))?;
    let aia = boot
        .hart()
        .and_then(|hart| supervisor_aia(&fdt, hart))
        .ok_or_else(|| discovery("aia"))?;
    Imsic::take(HartFile, aia.imsic.ids).ok_or_else(|| bring_up("the hart's file"))?;
    trap::set_trap_dispatch(dispatch).map_err(|_| bring_up("dispatcher"))?;
    // SAFETY: once, on the boot hart, the dispatcher installed before any
    // source is armed.
    unsafe { trap::init_traps() };

    let mut walk = placed_nodes(&fdt);
    let mut unit = None;
    while let Some(Ok(node)) = walk.next() {
        // The kernel bounds a unit's bus by its node's untranslated window, so
        // `UNBOUNDED_BUS` holds only where the tree passes addresses through.
        if node.is_compatible("riscv,iommu") {
            unit = walk
                .reg(0)
                .filter(|_| walk.reach() == Some(DmaReach::IDENTITY));
            break;
        }
    }
    let regs = unit
        .and_then(|(base, len)| Physical.map_window(base, usize::try_from(len).ok()?).ok())
        .ok_or_else(|| discovery("iommu"))?;
    let timebase = fdt
        .timebase_frequency()
        .filter(|&hz| hz != 0)
        .ok_or_else(|| discovery("timebase"))?;
    let clock: &'static Time = Box::leak(Box::new(Time(timebase)));
    let pool = heap_pool(TABLE_FRAMES).ok_or_else(|| bring_up("table frames"))?;
    let tables: &'static FrameTableSource =
        Box::leak(Box::new(FrameTableSource::new(pool.frames(), pool)));
    let unit = RiscvUnit::new(regs, tables, None, clock, Signalling::Wired, UNBOUNDED_BUS)
        .map_err(|_| bring_up("iommu"))?;
    let files = unit
        .message_files()
        .ok_or_else(|| bring_up("message confinement"))?;

    let host = host(&fdt).map_err(|step| (step, Some("ecam host")))?;
    let stream_of = |source: Source| {
        let rid = source.requester()?;
        host.iommu_map().ok()??.map(rid).map(|(_, stream)| stream)
    };
    let (Some(a_stream), Some(b_stream)) = (stream_of(Source::A), stream_of(Source::B)) else {
        return Err(discovery("streams in the host's iommu-map"));
    };
    let block = tables
        .alloc_block(0, unit.profile().reach.output_limit())
        .ok_or_else(|| bring_up("file memory"))?;
    let (a_file, b_file) = (block, block + SECOND_FILE as u64);
    let page = aia.imsic.page;
    let confined = [(a_stream, a_file, A_NOTICE), (b_stream, b_file, B_NOTICE)]
        .into_iter()
        .all(|(stream, file, notice)| {
            let notice = Notice {
                address: page,
                data: notice,
            };
            files.confine_messages(stream, page, file, notice).is_ok()
        });
    let attached = unit.create_domain(u64::MAX).is_ok_and(|domain| {
        unit.attach(a_stream, domain).is_ok()
            && unit.attach(b_stream, domain).is_ok()
            && unit.enable().is_ok()
    });
    if !confined || !attached {
        return Err((Step::Map, None));
    }
    let a_view = tables
        .block_at(block, 0)
        .and_then(NonNull::new)
        .ok_or_else(|| bring_up("file memory"))?
        .cast::<AtomicU64>();
    // SAFETY: B's file lies inside the same block.
    let b_view = unsafe { a_view.byte_add(SECOND_FILE) };
    let (a_view, b_view) = (File(a_view), File(b_view));
    a_view.enable(VECTOR);
    b_view.enable(VECTOR);

    let sources = sources(&host, &Physical).map_err(|step| (step, None))?;
    let raise = |source, identity| {
        let message = MsiMessage {
            address: page,
            data: identity,
        };
        sources.raise(source, message).map_err(|step| (step, None))
    };

    // A writes B's notice identity, then its own vector: both land in A's
    // file, whose notice the second raises.
    raise(Source::A, B_NOTICE)?;
    raise(Source::A, VECTOR)?;
    await_arrival(A_NOTICE as usize, 1);
    expect_arrivals([0, 1, 0]).map_err(|step| (step, None))?;
    if a_view.pending() & (1 << B_NOTICE) == 0 || b_view.pending() != 0 {
        return Err((Step::Forged, Some("a's message outside its own file")));
    }
    raise(Source::B, VECTOR)?;
    await_arrival(B_NOTICE as usize, 1);
    expect_arrivals([0, 1, 1]).map_err(|step| (step, None))
}
