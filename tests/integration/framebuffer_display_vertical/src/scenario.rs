//! The run every port's kernel makes once the production boot completes.

use core::marker::PhantomData;

use tairix_abi::driver::display::{DisplayFormat, SeatGate};
use tairix_abi::input::{KeyEdge, KeyInput, KeyValue, Modifiers, PhysicalKey};
use tairix_abi::seat::{SeatLease, SEAT_PRIMARY};
use tairix_abi::{
    CapabilityId, DriverError, DriverHandle, DriverHost, DriverKind, Errno, MmioMapper,
};
use tairix_caps::CapabilitySet;
use tairix_display::testkit::HeapMemory;
use tairix_display::{Framebuffer, FramebufferConfig};
use tairix_fdt::Fdt;
use tairix_fwcfg::{DmaAddressRegister, FwCfg, RamfbConfig, DRM_FORMAT_XRGB8888};
use tairix_itest_boot_chassis::{boot_tree, Stream, Verdict, Witness};
use tairix_itest_driver_gate::{Checks, FixedSpawner, Gate, Loaded, SignedImage};
use tairix_itest_port_kernel::{frame_phys, note, SERIAL_SINK};
use tairix_kalloc::Arena;
use tairix_kernel_core::console::NULL_CONSOLE_INPUT;
use tairix_kernel_core::seat::InputKind;
use tairix_kernel_core::{AuditEvent, SeatRegistry};
use tairix_kernel_mem::{AddressSpace, HostPageTable, MmioMap, PhysMap, VirtAddr};
use tairix_kernel_sec::captable::{ProcessId, TaskCapabilities};
use tairix_kernel_sec::identity::UserId;
use tairix_kernel_virtio::KernelMmioMapper;
use tairix_log::Event;
use tairix_seat::{Claimant, Grantee, Lease, SeatInstance, SeatOwner};

use crate::surface::{frame, FB_BYTES, HEIGHT, STRIDE, WIDTH};

/// Bookkeeping base of the register-window map; its windows are reached
/// through the board's RAM map.
const MMIO_VBASE: u64 = 0x6000_0000;
/// Pages of the register-window map: the run maps fourteen four-page surface
/// windows, each between two guard pages.
const MMIO_CAP_PAGES: usize = 128;
/// The driver context's process.
const TASK: ProcessId = ProcessId(0xFB0);
/// The seat's first client.
const CLIENT_A: u64 = 0xA11;
/// The seat's second client.
const CLIENT_B: u64 = 0xB22;
/// The display node the multi-seat phase attaches and detaches.
const DISPLAY_NODE: u32 = 42;

tairix_itest_finisher::failure_table! {
    /// Where the framebuffer-display vertical stopped.
    pub enum Step {
        /// The boot recorded no device tree.
        Tree = 1 => "the boot recorded no device tree",
        /// The recorded device tree would not parse.
        TreeParse = 2 => "the boot's device tree would not parse",
        /// The board has no `fw_cfg` device the kernel reaches.
        FwCfg = 3 => "no fw_cfg device the kernel reaches",
        /// `ramfb` refused the surface.
        Ramfb = 4 => "ramfb could not be programmed",
        /// The driver context's capability record was refused.
        Caller = 5 => "the driver's capability record could not be made",
        /// The register-window map could not be built.
        MmioMap = 6 => "the register-window map could not be built",
        /// The trust anchor is not a key.
        Anchor = 7 => "the trust anchor could not be decoded",
        /// The gate refused the signed image.
        Load = 8 => "the signed image was refused",
        /// The host did not hold exactly the driver it loaded.
        Loaded = 9 => "the host did not hold exactly the loaded driver",
        /// The gate refused the reload.
        Reload = 10 => "the signed image was refused on reload",
        /// The reload left no fresh handle as the only driver.
        Reloaded = 11 => "the reload did not leave a fresh handle as the only driver",
        /// The unload was refused, or left a driver loaded.
        Unload = 12 => "the driver did not unload cleanly",
        /// A read-back window could not be mapped.
        Window = 13 => "a read-back window could not be mapped",
        /// A read-back window could not be read.
        WindowRead = 14 => "a read-back window could not be read",
        /// The loaded driver would not open the surface.
        LoadedOpen = 15 => "the loaded driver would not open the surface",
        /// The loaded driver's present was refused.
        LoadedPresent = 16 => "the loaded driver's present was refused",
        /// The loaded driver's frame did not reach the scan-out.
        LoadedShown = 17 => "the loaded driver's frame did not reach the scan-out",
        /// The reloaded driver would not open the surface.
        ReloadedOpen = 18 => "the reloaded driver would not open the surface",
        /// The reloaded driver's present was refused.
        ReloadedPresent = 19 => "the reloaded driver's present was refused",
        /// The reloaded driver's frame did not reach the scan-out.
        ReloadedShown = 20 => "the reloaded driver's frame did not reach the scan-out",
        /// The seat's first client could not acquire it.
        OwnerAcquire = 21 => "the seat's first client could not acquire it",
        /// The seat owner's driver would not open the surface.
        OwnerOpen = 22 => "the seat owner's driver would not open the surface",
        /// The seat owner's present was refused.
        OwnerPresent = 23 => "the seat owner's present was refused",
        /// The seat owner's frame did not reach the scan-out.
        OwnerShown = 24 => "the seat owner's frame did not reach the scan-out",
        /// The revoke did not evict the seat's owner.
        Revoke = 25 => "the revoke did not evict the seat's owner",
        /// The revoked client's driver would not open the surface.
        RevokedOpen = 26 => "the revoked client's driver would not open the surface",
        /// The revoked client's present was not refused as revoked.
        RevokedRefused = 27 => "the revoked client's present was not refused as revoked",
        /// The revoked client's refused present changed the scan-out.
        RevokedKept = 28 => "the revoked client's refused present changed the scan-out",
        /// The new foreground could not acquire the freed seat.
        ForegroundAcquire = 29 => "the new foreground could not acquire the freed seat",
        /// The new lease's generation did not follow the revoked one.
        Generation = 30 => "the new lease's generation did not follow the revoked one",
        /// The new foreground's driver would not open the surface.
        ForegroundOpen = 31 => "the new foreground's driver would not open the surface",
        /// The new foreground's present was refused.
        ForegroundPresent = 32 => "the new foreground's present was refused",
        /// The new foreground's frame did not reach the scan-out.
        ForegroundShown = 33 => "the new foreground's frame did not reach the scan-out",
        /// The hot-attached display minted no fresh seat.
        Attach = 34 => "the hot-attached display minted no fresh seat",
        /// The boot seat could not be acquired.
        BootAcquire = 35 => "the boot seat could not be acquired",
        /// The hot-attached seat could not be acquired.
        HotplugAcquire = 36 => "the hot-attached seat could not be acquired",
        /// The hot-attached seat was not busy for a second client.
        HotplugBusy = 37 => "the hot-attached seat was not busy for a second client",
        /// A key edge could not be injected on the boot seat.
        BootInject = 38 => "a key edge could not be injected on the boot seat",
        /// A key edge could not be injected on the hot-attached seat.
        HotplugInject = 39 => "a key edge could not be injected on the hot-attached seat",
        /// A seat's input drained at another seat's owner.
        CrossDrain = 40 => "a seat's input drained at another seat's owner",
        /// The boot seat's owner did not read its key.
        BootDrain = 41 => "the boot seat's owner did not read its key",
        /// The hot-attached seat's owner did not read its key.
        HotplugDrain = 42 => "the hot-attached seat's owner did not read its key",
        /// The hot-attached seat owner's driver would not open the surface.
        HotplugOpen = 43 => "the hot-attached seat owner's driver would not open the surface",
        /// The hot-attached seat owner's present was refused.
        HotplugPresent = 44 => "the hot-attached seat owner's present was refused",
        /// The hot-attached seat owner's frame did not reach the scan-out.
        HotplugShown = 45 => "the hot-attached seat owner's frame did not reach the scan-out",
        /// Detaching the display did not destroy its seat.
        Detach = 46 => "detaching the display did not destroy its seat",
        /// The destroyed seat's client's driver would not open the surface.
        DetachedOpen = 47 => "the destroyed seat's client's driver would not open the surface",
        /// The destroyed seat's client's present was not refused.
        DetachedRefused = 48 => "the destroyed seat's client's present was not refused",
        /// The destroyed seat's refused present changed the scan-out.
        DetachedKept = 49 => "the destroyed seat's refused present changed the scan-out",
        /// Destroying the hot-attached seat disturbed the boot seat.
        BootDisturbed = 50 => "destroying the hot-attached seat disturbed the boot seat",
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

/// What a port's board makes different about the run.
pub trait Board {
    /// How the board's `fw_cfg` DMA address register is reached.
    type FwCfg: DmaAddressRegister;
    /// The signed display driver image the port's build emitted.
    const IMAGE: SignedImage;

    /// The board's `fw_cfg` device.
    fn fw_cfg() -> Result<Self::FwCfg, Step>;

    /// The map the kernel reaches its RAM through, the surface's included.
    fn ram() -> &'static dyn PhysMap;

    /// The entry the load gate registers the image through: by default the
    /// framebuffer driver's load-time gate.
    fn register(host: &dyn DriverHost) -> Result<DriverHandle, DriverError> {
        crate::register(host)
    }

    /// The surface `config` describes, opened as the port's display driver
    /// opens it: by default by the shared framebuffer engine.
    fn open(
        host: &dyn DriverHost,
        config: FramebufferConfig,
        memory: HeapMemory,
    ) -> Result<Framebuffer<'_, HeapMemory>, DriverError> {
        Framebuffer::open(host, config, memory)
    }
}

/// The device tree the boot read the board from.
pub fn tree() -> Result<Fdt<'static>, Step> {
    Fdt::new(boot_tree().ok_or(Step::Tree)?).map_err(|_| Step::TreeParse)
}

/// Runs the display scenario on board `B` once the production boot
/// completes.
pub struct Shown<B>(PhantomData<fn() -> B>);

impl<B> Shown<B> {
    /// Before the boot completes.
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<B> Default for Shown<B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<B: Board> Witness for Shown<B> {
    type Step = Step;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<Step> {
        if stream != Stream::Audit || event.id != AuditEvent::BootCompleted.id() {
            return Verdict::Pending;
        }
        match run::<B>() {
            Ok(()) => {
                Verdict::Pass("every frame reached the scan-out under the seat that may present")
            }
            Err(step) => Verdict::Fail(step),
        }
    }
}

/// The surface the board scans out: a page-aligned static in the kernel
/// image, which `frame_phys` translates on every port, read by the device for
/// the guest's whole life.
fn surface() -> &'static Arena<FB_BYTES> {
    static SURFACE: Arena<FB_BYTES> = Arena::ZERO;
    &SURFACE
}

/// Make the surface the board's scan-out, then drive the driver's lifecycle
/// and both seat phases over it.
fn run<B: Board>() -> Result<(), Step> {
    note("framebuffer-qemu: scenario start");
    let phys_base = frame_phys(surface().as_mut_ptr() as u64);
    let ramfb = RamfbConfig {
        phys_base,
        drm_format: DRM_FORMAT_XRGB8888,
        flags: 0,
        width: WIDTH,
        height: HEIGHT,
        stride: STRIDE,
    };
    FwCfg::new(B::fw_cfg()?)
        .program_ramfb(&ramfb)
        .map_err(|_| Step::Ramfb)?;
    note("framebuffer-qemu: ramfb programmed");

    let mut grants = CapabilitySet::empty();
    grants.insert(CapabilityId::MMIO_MAP);
    grants.insert(CapabilityId::DRV_LOAD);
    let caller = TaskCapabilities::derive(TASK, UserId(0), grants, grants, &SERIAL_SINK)
        .map_err(|_| Step::Caller)?;
    let mut map = MmioMap::new(
        AddressSpace::new(HostPageTable::new()),
        VirtAddr::new(MMIO_VBASE),
        MMIO_CAP_PAGES,
        B::ram(),
    )
    .map_err(|_| Step::MmioMap)?;
    let mapper = KernelMmioMapper::new(&mut map, &caller, &SERIAL_SINK);
    let screen = Screen::<B> {
        mapper: &mapper,
        config: FramebufferConfig {
            phys_base,
            width_px: WIDTH,
            height_px: HEIGHT,
            stride_bytes: STRIDE,
            format: DisplayFormat::Bgra8888,
        },
        board: PhantomData,
    };
    lifecycle(&screen)?;
    seat_lease(&screen)?;
    multi_seat(&screen)
}

/// The host a client's driver opens the surface through: its map granted,
/// presenting under the client's seat lease where it has one.
struct ClientHost<'a> {
    granted: CapabilitySet,
    mapper: &'a dyn MmioMapper,
    seat: Option<&'a dyn SeatGate>,
}

impl DriverHost for ClientHost<'_> {
    fn has_capability(&self, cap: CapabilityId) -> bool {
        self.granted.contains(cap)
    }

    fn kind(&self) -> DriverKind {
        DriverKind::UserSpace
    }

    fn mmio_mapper(&self) -> Option<&dyn MmioMapper> {
        Some(self.mapper)
    }

    fn seat_gate(&self) -> Option<&dyn SeatGate> {
        self.seat
    }
}

/// The surface as the run reaches it on board `B`.
struct Screen<'m, B> {
    mapper: &'m dyn MmioMapper,
    config: FramebufferConfig,
    board: PhantomData<fn() -> B>,
}

/// What one showing of a frame reports as.
#[derive(Clone, Copy)]
struct Showing {
    open: Step,
    present: Step,
    shown: Step,
}

/// What one refused present reports as.
#[derive(Clone, Copy)]
struct Refusing {
    open: Step,
    refused: Step,
    kept: Step,
}

/// The loaded driver's frame.
const LOADED: Showing = Showing {
    open: Step::LoadedOpen,
    present: Step::LoadedPresent,
    shown: Step::LoadedShown,
};
/// The reloaded driver's frame.
const RELOADED: Showing = Showing {
    open: Step::ReloadedOpen,
    present: Step::ReloadedPresent,
    shown: Step::ReloadedShown,
};
/// The seat owner's frame.
const OWNER: Showing = Showing {
    open: Step::OwnerOpen,
    present: Step::OwnerPresent,
    shown: Step::OwnerShown,
};
/// The new foreground's frame.
const FOREGROUND: Showing = Showing {
    open: Step::ForegroundOpen,
    present: Step::ForegroundPresent,
    shown: Step::ForegroundShown,
};
/// The hot-attached seat owner's frame.
const HOTPLUG: Showing = Showing {
    open: Step::HotplugOpen,
    present: Step::HotplugPresent,
    shown: Step::HotplugShown,
};
/// The revoked client's refused frame.
const REVOKED: Refusing = Refusing {
    open: Step::RevokedOpen,
    refused: Step::RevokedRefused,
    kept: Step::RevokedKept,
};
/// The destroyed seat's refused frame.
const DETACHED: Refusing = Refusing {
    open: Step::DetachedOpen,
    refused: Step::DetachedRefused,
    kept: Step::DetachedKept,
};

impl<B: Board> Screen<'_, B> {
    /// A host granting the surface's map, presenting under `seat` where given.
    fn host<'a>(&'a self, seat: Option<&'a dyn SeatGate>) -> ClientHost<'a> {
        let mut granted = CapabilitySet::empty();
        granted.insert(CapabilityId::MMIO_MAP);
        ClientHost {
            granted,
            mapper: self.mapper,
            seat,
        }
    }

    /// Open the surface through `host` and present `frame` whole, the driver
    /// dropped before the answer returns, as a driver quiesces: `None` when it
    /// would not open.
    fn present(&self, host: &ClientHost<'_>, frame: &[u8]) -> Option<Result<(), DriverError>> {
        let memory = HeapMemory::default();
        let mut shown = B::open(host, self.config, memory.clone()).ok()?;
        Some(memory.present_whole(&mut shown, frame))
    }

    /// Whether the scan-out memory holds `expected`, read through a window of
    /// its own.
    fn holds(&self, expected: &[u8]) -> Result<bool, Step> {
        let window = self
            .mapper
            .map_window(self.config.phys_base, FB_BYTES)
            .map_err(|_| Step::Window)?;
        let (words, rest) = expected.as_chunks::<4>();
        if !rest.is_empty() || words.len() != FB_BYTES / 4 {
            return Ok(false);
        }
        for (offset, want) in (0..FB_BYTES).step_by(4).zip(words) {
            if window.read_u32(offset).map_err(|_| Step::WindowRead)? != u32::from_le_bytes(*want) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Show `frame` through `host`, and require the scan-out to hold it.
    fn show(&self, host: &ClientHost<'_>, frame: &[u8], steps: Showing) -> Result<(), Step> {
        match self.present(host, frame) {
            None => Err(steps.open),
            Some(Err(_)) => Err(steps.present),
            Some(Ok(())) => {
                if self.holds(frame)? {
                    Ok(())
                } else {
                    Err(steps.shown)
                }
            }
        }
    }

    /// Present `frame` through `host`, and require it refused with `refusal`
    /// before the surface is touched: the scan-out still holding `kept`.
    fn refuse(
        &self,
        host: &ClientHost<'_>,
        frame: &[u8],
        refusal: DriverError,
        kept: &[u8],
        steps: Refusing,
    ) -> Result<(), Step> {
        match self.present(host, frame) {
            None => Err(steps.open),
            Some(answer) if answer != Err(refusal) => Err(steps.refused),
            Some(_) => {
                if self.holds(kept)? {
                    Ok(())
                } else {
                    Err(steps.kept)
                }
            }
        }
    }
}

/// Load the signed driver, show a frame, reload it, show another, and unload
/// it.
fn lifecycle<B: Board>(screen: &Screen<'_, B>) -> Result<(), Step> {
    let gate = Gate::new(B::IMAGE).ok_or(Step::Anchor)?;
    let spawner = FixedSpawner::new(B::register);
    let mut caps = CapabilitySet::empty();
    caps.insert(CapabilityId::DRV_LOAD);
    let client = screen.host(None);
    let mut driver = Loaded::load(&gate, &spawner, &SERIAL_SINK, &caps, CHECKS)?;
    screen.show(&client, &frame(0x00), LOADED)?;
    note("framebuffer-qemu: first frame presented and verified");
    driver.reload(&caps)?;
    screen.show(&client, &frame(0xA5), RELOADED)?;
    note("framebuffer-qemu: reloaded frame presented and verified");
    driver.unload()?;
    note("framebuffer-qemu: driver unloaded after device reuse");
    Ok(())
}

/// Give `seat` to the process `client` alone and have it acquire.
fn take(seats: &SeatRegistry, seat: u64, client: u64) -> Result<Lease, Errno> {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&client.to_be_bytes());
    let instance = SeatInstance(bytes);
    seats.give(seat, instance, Some(Grantee::Process(instance)))?;
    seats.acquire(
        seat,
        Claimant {
            owner: SeatOwner(client),
            instance,
            session: instance,
        },
    )
}

/// The present right follows the live seat lease (`plans/DISPLAY.md` D4): the
/// owner presents, an administrative revoke has its next present refused
/// before the surface is touched, and the new foreground's fresh lease
/// presents.
fn seat_lease<B: Board>(screen: &Screen<'_, B>) -> Result<(), Step> {
    // `'static`, as the kernel holds its own: a registry is too large for the
    // boot stack a witness runs on.
    static SEATS: SeatRegistry = SeatRegistry::new(&NULL_CONSOLE_INPUT);
    let seats = &SEATS;
    let first = take(seats, SEAT_PRIMARY, CLIENT_A).map_err(|_| Step::OwnerAcquire)?;
    let owner_gate = seats.present_gate(SeatLease {
        seat_id: SEAT_PRIMARY,
        owner_task: CLIENT_A,
        generation: first.generation,
    });
    let owner = screen.host(Some(&owner_gate));
    let owners_frame = frame(0x5A);
    screen.show(&owner, &owners_frame, OWNER)?;
    note("framebuffer-qemu: seat owner presented");

    if seats.revoke(SEAT_PRIMARY) != Ok(SeatOwner(CLIENT_A)) {
        return Err(Step::Revoke);
    }
    screen.refuse(
        &owner,
        &frame(0xEE),
        DriverError::SeatRevoked,
        &owners_frame,
        REVOKED,
    )?;
    note("framebuffer-qemu: revoked present refused");

    let second = take(seats, SEAT_PRIMARY, CLIENT_B).map_err(|_| Step::ForegroundAcquire)?;
    if second.generation <= first.generation {
        return Err(Step::Generation);
    }
    let foreground_gate = seats.present_gate(SeatLease {
        seat_id: SEAT_PRIMARY,
        owner_task: CLIENT_B,
        generation: second.generation,
    });
    screen.show(
        &screen.host(Some(&foreground_gate)),
        &frame(0x3C),
        FOREGROUND,
    )?;
    note("framebuffer-qemu: new foreground rendered");
    Ok(())
}

/// Independent seats (`plans/DISPLAY.md` D6): a hot-attached display mints a
/// seat with its own owner, input and present right, and detaching it
/// destroys the seat while the boot seat's owner stays.
fn multi_seat<B: Board>(screen: &Screen<'_, B>) -> Result<(), Step> {
    static SEATS: SeatRegistry = SeatRegistry::new(&NULL_CONSOLE_INPUT);
    let seats = &SEATS;
    let hotplug = seats
        .reserve_display()
        .map_err(|_| Step::Attach)?
        .attach(DISPLAY_NODE);
    if hotplug == SEAT_PRIMARY {
        return Err(Step::Attach);
    }
    if take(seats, SEAT_PRIMARY, CLIENT_A).is_err() {
        return Err(Step::BootAcquire);
    }
    let lease = take(seats, hotplug, CLIENT_B).map_err(|_| Step::HotplugAcquire)?;
    if take(seats, hotplug, CLIENT_A) != Err(Errno::SeatBusy) {
        return Err(Step::HotplugBusy);
    }
    route_input(seats, hotplug)?;
    note("framebuffer-qemu: two seats routed input independently");

    let gate = seats.present_gate(SeatLease {
        seat_id: hotplug,
        owner_task: CLIENT_B,
        generation: lease.generation,
    });
    let client = screen.host(Some(&gate));
    let shown = frame(0x77);
    screen.show(&client, &shown, HOTPLUG)?;
    note("framebuffer-qemu: hotplug seat owner presented");

    if seats.detach_display(DISPLAY_NODE).map(|(seat, _)| seat) != Some(hotplug) {
        return Err(Step::Detach);
    }
    screen.refuse(
        &client,
        &frame(0xEE),
        DriverError::PermissionDenied,
        &shown,
        DETACHED,
    )?;
    if seats.owner(SEAT_PRIMARY) != Some(SeatOwner(CLIENT_A)) {
        return Err(Step::BootDisturbed);
    }
    note("framebuffer-qemu: hotplug seat destroyed, boot seat intact");
    Ok(())
}

/// Each seat's key edge drains only at that seat's owner, never across.
fn route_input(seats: &SeatRegistry, hotplug: u64) -> Result<(), Step> {
    seats
        .inject(SEAT_PRIMARY, pressed(PhysicalKey::A))
        .map_err(|_| Step::BootInject)?;
    seats
        .inject(hotplug, pressed(PhysicalKey::DIGIT_3))
        .map_err(|_| Step::HotplugInject)?;
    let mut buf = [0u8; KeyInput::WIRE_LEN];
    if drain(seats, hotplug, CLIENT_A, &mut buf) != Err(Errno::SeatNotOwner) {
        return Err(Step::CrossDrain);
    }
    if drain(seats, SEAT_PRIMARY, CLIENT_A, &mut buf) != Ok(true)
        || KeyInput::from_bytes(&buf) != Ok(typed(PhysicalKey::A, 'a'))
    {
        return Err(Step::BootDrain);
    }
    if drain(seats, hotplug, CLIENT_B, &mut buf) != Ok(true)
        || KeyInput::from_bytes(&buf) != Ok(typed(PhysicalKey::DIGIT_3, '3'))
    {
        return Err(Step::HotplugDrain);
    }
    Ok(())
}

/// Drain `owner`'s next key record on `seat` into `buf`.
fn drain(seats: &SeatRegistry, seat: u64, owner: u64, buf: &mut [u8]) -> Result<bool, Errno> {
    seats.read_with(
        seat,
        SeatOwner(owner),
        InputKind::Key,
        &mut |record| match buf.get_mut(..record.len()) {
            Some(into) => {
                into.copy_from_slice(record);
                true
            }
            None => false,
        },
    )
}

/// The edge pressing `key`.
fn pressed(key: PhysicalKey) -> KeyEdge {
    KeyEdge { key, pressed: true }
}

/// What pressing `key`, which types `c`, alone reads as.
fn typed(key: PhysicalKey, c: char) -> KeyInput {
    KeyInput::Pressed {
        key: Some(KeyValue::Char(c)),
        modifiers: Modifiers::default(),
        physical: key,
    }
}
