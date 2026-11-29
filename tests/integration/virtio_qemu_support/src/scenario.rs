//! The run a virtio vertical's kernel makes once the production boot
//! completes.

use tairix_abi::{CapabilityId, DmaCoherence, IrqHandle};
use tairix_caps::CapabilitySet;
use tairix_drvhost::DriverEntry;
use tairix_itest_boot_chassis::{Stream, Verdict, Witness};
use tairix_itest_driver_gate::{Checks, FixedSpawner, Gate, Loaded, SignedImage};
use tairix_itest_port_kernel::{note, Interrupts, SERIAL_SINK};
use tairix_kernel_core::AuditEvent;
use tairix_kernel_irq::IrqTable;
use tairix_kernel_mem::{AddressSpace, DmaPool, HostPageTable, MmioMap, VirtAddr};
use tairix_kernel_sec::captable::{ProcessId, TaskCapabilities};
use tairix_kernel_sec::identity::UserId;
use tairix_kernel_virtio::KernelVirtioHost;
use tairix_log::Event;
use tairix_sync::irq::wait_unless;
use tairix_sync::InterruptControl;
use tairix_virtio::{PoolId, VirtioHost};

use crate::port::{self, PortTransport};

/// The bus driver's process.
const TASK: ProcessId = ProcessId(0x5b1);
/// Pages of the device's DMA pool.
const POOL_PAGES: usize = 64;
/// Bookkeeping base of the DMA pool; its frames are reached through the
/// board's RAM map.
const POOL_VBASE: u64 = 0x2000_0000;
/// Bookkeeping base of the register-window map; its windows are reached
/// through the board's register map.
const MMIO_VBASE: u64 = 0x6000_0000;
/// Pages of the register-window map.
const MMIO_CAP_PAGES: usize = 64;

tairix_itest_finisher::failure_table! {
    /// Where a virtio vertical stopped.
    pub enum Step {
        /// The bus driver's capability record was refused.
        Caller = 1 => "the bus driver's capability record could not be made",
        /// The kernel's frame allocator was not installed.
        Frames = 2 => "the kernel's frame allocator was not installed",
        /// The register-window map could not be built.
        MmioMap = 3 => "the register-window map could not be built",
        /// The device's DMA pool could not be built.
        DmaPool = 4 => "the device's DMA pool could not be built",
        /// The trust anchor is not a key.
        Anchor = 5 => "the trust anchor could not be decoded",
        /// The gate refused the signed image.
        Load = 6 => "the signed image was refused",
        /// The host did not hold exactly the driver it loaded.
        Loaded = 7 => "the host did not hold exactly the loaded driver",
        /// The gate refused the reload.
        Reload = 8 => "the signed image was refused on reload",
        /// The reload left no fresh handle as the only driver.
        Reloaded = 9 => "the reload did not leave a fresh handle as the only driver",
        /// The unload was refused, or left a driver loaded.
        Unload = 10 => "the driver did not unload cleanly",
        /// The reloaded driver could not drive its device; the reason says how.
        Tail = 11 => "the reloaded driver could not drive its device",
        /// The boot published no PCI host.
        PciHost = 12 => "the boot published no PCI host",
        /// The boot published no function of the vertical's virtio type.
        Function = 13 => "the boot published no function of the vertical's virtio type",
        /// The published function's segment is unowned.
        Segment = 14 => "the published function's segment is unowned",
        /// The function's virtio windows could not be provisioned.
        PciProvision = 15 => "the function's virtio windows could not be provisioned",
        /// The boot published no interrupt table.
        Table = 16 => "the boot published no interrupt table",
        /// The boot published no interrupt controller.
        Controller = 17 => "the boot published no interrupt controller",
        /// The function's interrupt message could not be routed; the reason says why.
        Route = 18 => "the function's interrupt message could not be routed",
        /// The function's vector could not be bound and armed.
        VectorArm = 19 => "the function's vector could not be bound and armed",
        /// The boot published no bus-mastering authority.
        Mastering = 20 => "the boot published no bus-mastering authority",
        /// The boot recorded no device tree.
        Tree = 21 => "the boot recorded no device tree",
        /// The recorded device tree would not parse.
        TreeParse = 22 => "the boot's device tree would not parse",
        /// The virtio-MMIO bus could not be built.
        Bus = 23 => "the virtio-MMIO bus could not be built",
        /// The bus has no slot of the vertical's virtio type.
        Slot = 24 => "the bus has no slot of the vertical's virtio type",
        /// The slot's transport could not be provisioned.
        MmioProvision = 25 => "the slot's virtio transport could not be provisioned",
        /// The device tree names no interrupt for the slot.
        DeviceLine = 26 => "the device tree names no interrupt for the slot",
        /// The boot published no interrupt table or controller.
        Lines = 27 => "the boot published no interrupt table or controller",
        /// The slot's line could not be bound and armed.
        LineArm = 28 => "the slot's interrupt line could not be bound and armed",
    }
}

/// What the load gate's checks report as.
const CHECKS: Checks<Step> = Checks {
    load: Step::Load,
    loaded: Step::Loaded,
    reload: Step::Reload,
    reloaded: Step::Reloaded,
    unload: Step::Unload,
};

/// Why a run stopped: where, and what was seen there when the site says.
pub(crate) enum Failure {
    /// At this step.
    At(Step),
    /// At this step, for this reason.
    With(Step, &'static str),
}

impl From<Step> for Failure {
    fn from(step: Step) -> Self {
        Self::At(step)
    }
}

/// What a reloaded driver does with its device: the device over the port's
/// transport, and the DMA host its driver allocates through.
pub(crate) type Tail = fn(PortTransport, &dyn VirtioHost) -> Result<(), &'static str>;

/// One virtio vertical: the device it provisions, the driver it loads, and
/// what the reloaded driver must do.
#[derive(Clone, Copy)]
pub struct Vertical {
    /// The bare virtio device type.
    pub(crate) device: u32,
    /// The entry the load gate registers the signed image through.
    pub(crate) register: DriverEntry,
    /// What the reloaded driver does with its device.
    pub(crate) tail: Tail,
    /// The transcript's note as the run starts.
    pub(crate) start: &'static str,
}

/// Runs its vertical once the production boot completes.
pub struct Scenario {
    vertical: Vertical,
    image: SignedImage,
}

impl Scenario {
    /// `vertical`, its driver loaded from `image`.
    #[must_use]
    pub const fn new(vertical: Vertical, image: SignedImage) -> Self {
        Self { vertical, image }
    }
}

impl Witness for Scenario {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        if stream != Stream::Audit || event.id != AuditEvent::BootCompleted.id() {
            return Verdict::Pending;
        }
        match run(&self.vertical, self.image) {
            Ok(()) => Verdict::Pass("the reloaded driver drove its device"),
            Err(Failure::At(step)) => Verdict::Fail(step),
            Err(Failure::With(step, why)) => Verdict::FailWith(step, why),
        }
    }
}

/// The park a device wait takes in the boot's own context, which the
/// scheduler cannot park: halted until an interrupt is pending, interrupt
/// taking left as it was found.
pub(crate) fn park(table: &IrqTable, handle: IrqHandle) {
    let prior = Interrupts::disable();
    // SAFETY: the boot installed every interrupt handler before it completed.
    unsafe { wait_unless::<Interrupts>(|| table.ready_for(handle)) };
    // SAFETY: `prior` is this CPU's state, from the `disable` above.
    unsafe { Interrupts::restore(prior) };
}

/// Provision the vertical's device, then load its driver from `image`,
/// reload it, run the vertical's tail through the reloaded driver and unload
/// it.
fn run(vertical: &Vertical, image: SignedImage) -> Result<(), Failure> {
    note(vertical.start);
    let mut grants = CapabilitySet::empty();
    grants.insert(CapabilityId::MMIO_MAP);
    grants.insert(CapabilityId::MEM_DMA);
    grants.insert(CapabilityId::DRV_LOAD);
    let caller = TaskCapabilities::derive(TASK, UserId(0), grants, grants, &SERIAL_SINK)
        .map_err(|_| Step::Caller)?;
    // The kernel's allocator owns every RAM frame it did not reserve: a second
    // allocator over them would hand out memory the kernel also uses.
    let frames = tairix_kernel_core::installed_spawn_services()
        .ok_or(Step::Frames)?
        .frames();
    let mut map = MmioMap::new(
        AddressSpace::new(HostPageTable::new()),
        VirtAddr::new(MMIO_VBASE),
        MMIO_CAP_PAGES,
        port::registers(),
    )
    .map_err(|_| Step::MmioMap)?;
    let (transport, line) = port::bring_up(vertical.device, &caller, &mut map)?;
    let pool = DmaPool::new(
        AddressSpace::new(HostPageTable::new()),
        VirtAddr::new(POOL_VBASE),
        POOL_PAGES,
        frames,
        port::frames(),
        DmaCoherence::Snooped,
    )
    .map_err(|_| Step::DmaPool)?;
    let waiter = line.waiter(&SERIAL_SINK);
    // SAFETY: `host` stays where it is until the lifecycle holding every slab
    // it mints has ended.
    let host =
        unsafe { KernelVirtioHost::new(pool, &caller, &SERIAL_SINK, PoolId::fresh(), &waiter) };
    drive(vertical, image, transport, &host)
}

/// Load the driver from `image`, reload it, have the reloaded driver run the
/// vertical's tail on `transport` through `host`, and unload it.
fn drive(
    vertical: &Vertical,
    image: SignedImage,
    transport: PortTransport,
    host: &dyn VirtioHost,
) -> Result<(), Failure> {
    let gate = Gate::new(image).ok_or(Step::Anchor)?;
    let spawner = FixedSpawner::new(vertical.register);
    let mut caps = CapabilitySet::empty();
    caps.insert(CapabilityId::DRV_LOAD);
    caps.insert(CapabilityId::MEM_DMA);
    let mut driver = Loaded::load(&gate, &spawner, &SERIAL_SINK, &caps, CHECKS)?;
    driver.reload(&caps)?;
    note("virtio-qemu: signed .rxe loaded, reloaded");
    (vertical.tail)(transport, host).map_err(|why| Failure::With(Step::Tail, why))?;
    driver.unload()?;
    note("virtio-qemu: driver unloaded after device reuse");
    Ok(())
}
