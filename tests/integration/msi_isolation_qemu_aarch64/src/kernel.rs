//! The ITS, the routes it maps, and the run.

use alloc::boxed::Box;
use core::ptr::NonNull;

use tairix_abi::driver::msix::MsiMessage;
use tairix_abi::{MmioMapError, MmioMapper, RegisterWindow};
use tairix_arch_aarch64::gicv3::{LpiTables, FIRST_LPI};
use tairix_arch_aarch64::its::{Its, ItsRoute, VolatileItsMmio, TRANSLATER};
use tairix_arch_aarch64::paging::{self, Holding};
use tairix_arch_aarch64::{exceptions, gic};
use tairix_fdt::Fdt;
use tairix_itest_heap_frames::heap_pool;
use tairix_itest_port_kernel::Boot;
use tairix_kernel_mem::FrameTableSource;
use tairix_test_msi_vertical::{
    arrive, await_arrival, expect_arrivals, finish, host, sources, Refusal, Source, Step,
};

use crate::tree::DTB_BLOB;

tairix_itest_port_kernel::heap!(tairix_itest_port_kernel::HEAP_BYTES);
tairix_itest_port_kernel::serial_panic!();
tairix_itest_port_kernel::entry!(main);

/// Frames for the LPI tables and the ITS's tables.
const TABLE_FRAMES: usize = 256;

/// The LPIs mapped, in the order the vertical counts them: A's event 0, then
/// B's events 0 and 1.
const A_OWN: u32 = FIRST_LPI;
const B_FIRST: u32 = FIRST_LPI + 1;
const B_SECOND: u32 = FIRST_LPI + 2;

/// The event A forges: one only B was given.
const FORGED_EVENT: u32 = 1;

/// Registers through the direct map: only a window it types, every byte, as
/// registers or configuration space.
struct DirectMap;

impl MmioMapper for DirectMap {
    fn map_window(&self, phys_base: u64, len: usize) -> Result<RegisterWindow, MmioMapError> {
        let base = u64::try_from(len)
            .ok()
            .and_then(|bytes| paging::registers_virt(phys_base, bytes))
            .and_then(|virt| usize::try_from(virt).ok())
            .and_then(|virt| NonNull::new(core::ptr::with_exposed_provenance_mut::<u8>(virt)))
            .ok_or(MmioMapError::InvalidRegion)?;
        // SAFETY: the direct map types the window's every byte as device
        // memory, and this run alone drives it.
        Ok(unsafe { RegisterWindow::from_mapping(phys_base, base, len) })
    }
}

/// Count each LPI's arrival by its place among those mapped.
extern "C" fn dispatch(intid: u32) {
    arrive(
        intid
            .checked_sub(FIRST_LPI)
            .and_then(|index| usize::try_from(index).ok()),
    );
}

fn main(_boot: Boot) -> ! {
    finish("msi isolation: the its dropped a's forged event", run())
}

fn run() -> Result<(), Refusal> {
    let discovery = |what| (Step::Discovery, Some(what));
    let bring_up = |what| (Step::BringUp, Some(what));
    let fdt = Fdt::new(DTB_BLOB).map_err(|_| discovery("tree"))?;
    gic::configure_from_fdt(&fdt).ok_or_else(|| discovery("gic"))?;
    let topology =
        tairix_itest_gic::boot_cpu_topology(&fdt).ok_or_else(|| discovery("redistributors"))?;
    exceptions::set_device_irq_dispatch(dispatch).map_err(|_| bring_up("dispatcher"))?;
    // SAFETY: once, on the boot CPU, its vectors armed by the trampoline and
    // the dispatcher installed before any source is armed.
    unsafe { gic::init(topology) }.map_err(|_| bring_up("gic"))?;
    let pool = heap_pool(TABLE_FRAMES).ok_or_else(|| bring_up("table frames"))?;
    let tables: &'static FrameTableSource =
        Box::leak(Box::new(FrameTableSource::new(pool.frames(), pool)));
    let lpis = LpiTables::allocate(tables, 14, 3).ok_or_else(|| bring_up("lpi tables"))?;
    // SAFETY: once, for this CPU's redistributor; the tables are its own.
    unsafe { gic::enable_lpis(0, lpis) }.map_err(|_| bring_up("lpis"))?;
    let mut its_base = None;
    gic::for_each_its(&fdt, |_, base, _| its_base = its_base.or(Some(base)));
    let its_base = its_base
        .and_then(|base| usize::try_from(base).ok())
        .ok_or_else(|| discovery("its"))?;
    // SAFETY: the tree's service beneath the GIC, in the gigabyte the port
    // entry types as registers, which this run alone drives.
    let mut its = Its::new(unsafe { VolatileItsMmio::new(its_base) })
        .take_over(tables, 1)
        .map_err(|_| bring_up("its"))?;
    let target = gic::collection_target(0, its.features().physical_targets)
        .map_err(|_| bring_up("collection target"))?;

    let host = host(&fdt).map_err(|step| (step, Some("ecam host")))?;
    let device_of = |source: Source| {
        source
            .requester()
            .and_then(|rid| host.msi_target(rid).ok().flatten())
            .map(|(_, device)| device)
    };
    let (Some(a), Some(b)) = (device_of(Source::A), device_of(Source::B)) else {
        return Err(discovery("device ids in the host's msi-map"));
    };
    let mut routes = [
        ItsRoute {
            device: a,
            event: 0,
            lpi: A_OWN,
        },
        ItsRoute {
            device: b,
            event: 0,
            lpi: B_FIRST,
        },
        ItsRoute {
            device: b,
            event: FORGED_EVENT,
            lpi: B_SECOND,
        },
    ];
    its.map(0, target, 14, &mut routes)
        .map_err(|_| (Step::Map, None))?;

    // A boot handed no tree types only the board's registers, so the
    // configuration space the tree names is typed here, as the boot would.
    let ecam_gigabytes = paging::gigapage_mask_from_extents(&[host.ecam]);
    if paging::reveal(&ecam_gigabytes, Holding::Config) != ecam_gigabytes {
        return Err(discovery("ecam typing"));
    }
    let sources = sources(&host, &DirectMap).map_err(|step| (step, None))?;
    let raise = |source, event| {
        let message = MsiMessage {
            address: its_base as u64 + TRANSLATER,
            data: event,
        };
        sources.raise(source, message).map_err(|step| (step, None))
    };
    // SAFETY: the dispatcher is installed and every mapped LPI enabled.
    unsafe { exceptions::enable_irq() };

    // A writes the event only B was given, then its own: the second's
    // arrival orders the first's translation before it.
    raise(Source::A, FORGED_EVENT)?;
    raise(Source::A, 0)?;
    await_arrival(0, 1);
    expect_arrivals([1, 0, 0]).map_err(|step| (step, None))?;
    // B's own event 1 raises the LPI A could not: it is live.
    raise(Source::B, FORGED_EVENT)?;
    await_arrival(2, 1);
    expect_arrivals([1, 0, 1]).map_err(|step| (step, None))
}
