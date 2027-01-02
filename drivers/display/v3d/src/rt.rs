//! The driver's process as it reaches the GPU: the kernel's DMA contexts,
//! carves, switch and reset through its system calls, its clocks through their
//! links, and the register windows it maps and gives back around each reset.

use tairix_abi::driver::clock::ClockState;
use tairix_abi::driver::{DmaAccess, DmaCaching, DmaReach};
use tairix_abi::waitset::WaitSourceKind;
use tairix_abi::{DriverError, Errno, RegisterWindow};
use tairix_drvrt::{Recorder, RtGrantSyscalls, WindowGrant};
use tairix_gpu::{ClientRegion, Clocks, Error, Pieced, Pieces};
use tairix_linkclient::{ClockClient, RtLinkCall};
use tairix_procinfo::pressure;
use tairix_reclaim::{CacheBudget, PressureGauge, ReclaimClass};
use tairix_rt::shm::{DeviceGrant, SharedRegion};
use tairix_rt::sync::{Mutex, WorkerWake};
use tairix_rt::{LogSink, WaitSet};
use tairix_sandbox::rt::RtLauncher;
use tairix_sandbox::ParserSandbox;

use crate::backend::ADDRESS_BITS;
use crate::engine::{Engine, Record};
use crate::platform::{Carve, Client, Platform, Rates, Refused, Windows};
use crate::regs::{Reg, Window, WINDOW_BYTES};
use crate::service::{SERVICE, WORKER_MEMORY};

/// The engine's wait-set token for the GPU's interrupt.
const INTERRUPT: u64 = 1;

/// Its token for a nudge: work queued, a context lost or gone, or memory to give
/// back.
const NUDGED: u64 = 2;

/// Its token for a change in how short of memory the machine is.
const PRESSED: u64 = 3;

/// What the engine parks on: its nudges, how short of memory the machine is, and
/// the GPU's interrupt while the engine serves it.
pub struct Watch {
    set: WaitSet,
    irq: u64,
    interrupt: bool,
}

impl Watch {
    /// A wait-set on `platform`'s nudges, the machine's memory and the interrupt
    /// bound as `irq`.
    ///
    /// # Errors
    ///
    /// The kernel's refusal of the set or a member.
    pub fn new(platform: &RtPlatform, irq: u64) -> Result<Self, DriverError> {
        let set = WaitSet::create().map_err(DriverError::from_errno)?;
        let read = platform.wake.read_end().ok_or(DriverError::NotFound)?;
        set.add(WaitSourceKind::Stream, u64::from(read), NUDGED)
            .and_then(|()| set.add(WaitSourceKind::Irq, irq, INTERRUPT))
            .map_err(DriverError::from_errno)?;
        if !pressure::watch(set.handle(), PRESSED) {
            return Err(DriverError::Unsupported);
        }
        Ok(Self {
            set,
            irq,
            interrupt: true,
        })
    }

    /// Watch the interrupt only while `serves`: the kernel unmasks a watched
    /// line before each wait, and a GPU without its windows clears nothing
    /// it raises.
    fn serve_interrupt(&mut self, serves: bool) -> Result<(), Errno> {
        if serves != self.interrupt {
            if serves {
                self.set.add(WaitSourceKind::Irq, self.irq, INTERRUPT)?;
            } else {
                self.set.remove(WaitSourceKind::Irq, self.irq)?;
            }
            self.interrupt = serves;
        }
        Ok(())
    }
}

/// Drive the GPU for the life of the process: step `engine` until it has no more to
/// do at once, then park on `watch` until a nudge, the GPU's interrupt, a change in
/// the machine's memory or the moment its clock is to rest wakes it. Answers only why
/// it could wait no more.
pub fn drive<L: Recorder<Record>>(
    mut engine: Engine<RtPlatform, L>,
    mut watch: Watch,
) -> DriverError {
    loop {
        if engine.step() {
            // The wait that tells of the machine's memory comes only once nothing is
            // left to do.
            let _ = pressure::refresh();
            continue;
        }
        if let Err(refused) = watch.serve_interrupt(engine.serves_interrupt()) {
            return DriverError::from_errno(refused);
        }
        match watch.set.wait_until(engine.rests_at().unwrap_or(u64::MAX)) {
            Ok(Some(NUDGED)) => engine.platform().wake.drain(),
            // The next step gives back what there is no longer room for.
            Ok(Some(PRESSED)) => {
                let _ = pressure::refresh();
            }
            Ok(_) => {}
            Err(refused) => return DriverError::from_errno(refused),
        }
    }
}

/// The address bits every carve is reached through.
const REACH: DmaReach = DmaReach::of::<ADDRESS_BITS>();

/// The clocks a working GPU holds at their most: its own, and the one its way
/// to memory runs at, where its node links one.
pub struct RtClocks {
    own: RtClock,
    memory: Option<RtClock>,
}

impl RtClocks {
    /// The clocks `links` name, the GPU's own first; [`None`] for a node linking
    /// none.
    #[must_use]
    pub fn new(links: impl IntoIterator<Item = ClockClient<RtLinkCall>>) -> Option<Self> {
        let mut clocks = links.into_iter().map(RtClock::new);
        Some(Self {
            own: clocks.next()?,
            memory: clocks.next(),
        })
    }

    /// The rates they run at now, whichever of them say.
    fn rates(&mut self) -> Clocks {
        let rate = |clock: &mut RtClock| clock.link.describe().ok().map(ClockState::rate);
        Clocks {
            own: rate(&mut self.own),
            memory: self.memory.as_mut().and_then(rate),
        }
    }

    /// Hold each at its most, whatever the other answers.
    fn work(&mut self) -> Result<Rates, DriverError> {
        let memory_hz = self.memory.as_mut().map(RtClock::work).transpose();
        Ok(Rates {
            own_hz: self.own.work()?,
            memory_hz: memory_hz?,
        })
    }

    /// Let each go back to the rate it had, whatever the other answers.
    fn rest(&mut self) -> Result<(), DriverError> {
        let memory = self.memory.as_mut().map_or(Ok(()), RtClock::rest);
        self.own.rest().and(memory)
    }
}

/// A clock, through its link.
struct RtClock {
    link: ClockClient<RtLinkCall>,
    /// The most it runs at, once it has said.
    working_hz: Option<u64>,
    /// Whether it is held at that.
    held: bool,
}

impl RtClock {
    /// The clock `link` names, asked its rate when the GPU first works.
    const fn new(link: ClockClient<RtLinkCall>) -> Self {
        Self {
            link,
            working_hz: None,
            held: false,
        }
    }

    /// The most it runs at, asked until it says.
    fn working_hz(&mut self) -> Result<u64, DriverError> {
        if let Some(hz) = self.working_hz {
            return Ok(hz);
        }
        let max_hz = self
            .link
            .describe()
            .map_err(DriverError::from_errno)?
            .max_hz;
        if max_hz == 0 {
            return Err(DriverError::Unsupported);
        }
        Ok(*self.working_hz.insert(max_hz))
    }

    /// Hold it at its most, answering the rate it then runs at.
    fn work(&mut self) -> Result<u64, DriverError> {
        let most_hz = self.working_hz()?;
        let hz = self.link.floor(most_hz).map_err(DriverError::from_errno)?;
        self.held = true;
        Ok(hz)
    }

    /// Let it go back to the rate it had; one never held already has.
    fn rest(&mut self) -> Result<(), DriverError> {
        if self.held {
            self.link.release().map_err(DriverError::from_errno)?;
            self.held = false;
        }
        Ok(())
    }
}

/// The GPU as this process reaches it.
pub struct RtPlatform {
    dma: u64,
    hub: WindowGrant<RtGrantSyscalls>,
    core: WindowGrant<RtGrantSyscalls>,
    clocks: Mutex<RtClocks>,
    wake: WorkerWake,
}

impl RtPlatform {
    /// The GPU of the `Dma` grant `dma`, the windows `hub` and `core` and
    /// `clocks`, its engine woken through `wake`.
    #[must_use]
    pub const fn new(
        dma: u64,
        hub: WindowGrant<RtGrantSyscalls>,
        core: WindowGrant<RtGrantSyscalls>,
        clocks: RtClocks,
        wake: WorkerWake,
    ) -> Self {
        Self {
            dma,
            hub,
            core,
            clocks: Mutex::new(clocks),
            wake,
        }
    }

    /// Give `windows` back, answering those the kernel kept and why.
    fn give_back(&self, windows: RtWindows) -> Result<(), (RtWindows, DriverError)> {
        let mut kept = RtWindows {
            hub: None,
            core: None,
        };
        let mut refused = None;
        for (grant, window, left) in [
            (&self.hub, windows.hub, &mut kept.hub),
            (&self.core, windows.core, &mut kept.core),
        ] {
            if let Some(Err((window, reason))) = window.map(|window| grant.unmap(window)) {
                *left = Some(window);
                refused = Some(reason);
            }
        }
        refused.map_or(Ok(()), |reason| Err((kept, reason)))
    }
}

/// A DMA context of this process's.
pub struct RtDomain(u64);

/// The most of a carve read in a turn, and the most written: a tenth of a millisecond each
/// at the slowest a Pi 4 copies memory the GPU shares, some tens of megabytes a second out
/// of it and a gigabyte or two into it, so the engine never waits for a client's whole copy.
const CARVED: Pieces = Pieces {
    read: 4 << 10,
    written: 64 << 10,
};

/// What a carve's copy comes to: it is refused for nothing but lying past its end.
fn within(copied: Result<(), Error>) -> Result<(), DriverError> {
    copied.map_err(|_| DriverError::OutOfRange)
}

/// A carve into a context: the region the kernel mapped, and where the GPU
/// reaches it.
pub struct RtCarve {
    region: Pieced<SharedRegion>,
    address: u32,
}

impl Carve for RtCarve {
    fn address(&self) -> u32 {
        self.address
    }

    fn len(&self) -> usize {
        self.region.len()
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), DriverError> {
        within(self.region.write(offset, bytes))
    }

    fn zero(&self, offset: usize, len: usize) -> Result<(), DriverError> {
        within(self.region.zero(offset, len))
    }

    fn write_words(
        &self,
        words: impl IntoIterator<Item = (usize, u32)>,
    ) -> Result<(), DriverError> {
        within(self.region.write_words(words))
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), DriverError> {
        within(self.region.read(offset, out))
    }
}

/// A client's own memory mapped into a context, and where the GPU reaches it.
pub struct RtClient {
    _mapped: DeviceGrant,
    address: u32,
}

impl Client for RtClient {
    fn address(&self) -> u32 {
        self.address
    }
}

/// The GPU's windows: the first page of each, mapped. A reset whose windows
/// would not all map or go back keeps those still mapped, to give back
/// first at the next.
pub struct RtWindows {
    hub: Option<RegisterWindow>,
    core: Option<RegisterWindow>,
}

impl RtWindows {
    fn window(&self, window: Window) -> Result<&RegisterWindow, DriverError> {
        match window {
            Window::Hub => self.hub.as_ref(),
            Window::Core => self.core.as_ref(),
        }
        .ok_or(DriverError::DeviceFault)
    }
}

impl Windows for RtWindows {
    fn read(&self, reg: Reg) -> Result<u32, DriverError> {
        self.window(reg.window)?
            .read_u32(reg.offset)
            .map_err(|_| DriverError::DeviceFault)
    }

    fn write(&mut self, reg: Reg, value: u32) -> Result<(), DriverError> {
        self.window(reg.window)?
            .write_u32(reg.offset, value)
            .map_err(|_| DriverError::DeviceFault)
    }
}

/// `ret`, a handle or `-errno`, as a result.
fn handle(ret: i64) -> Result<u64, DriverError> {
    Errno::syscall_result(ret).map_err(DriverError::from_errno)
}

/// `ret`, `0` or `-errno`, as a result.
fn done(ret: i64) -> Result<(), DriverError> {
    handle(ret).map(|_| ())
}

/// `ret` of a call on a DMA context as [`done`].
fn context_done(ret: i64) -> Result<(), DriverError> {
    Errno::syscall_result(ret).map(|_| ()).map_err(named)
}

/// `errno` as the driver's error, its busy and not-found refusals named as
/// [`Platform`] answers them, which the driver's errors otherwise fold into a
/// fault.
fn named(errno: Errno) -> DriverError {
    match errno {
        Errno::Busy => DriverError::Busy,
        Errno::NotFound => DriverError::NotFound,
        errno => DriverError::from_errno(errno),
    }
}

impl Platform for RtPlatform {
    type Domain = RtDomain;
    type Carve = RtCarve;
    type Client = RtClient;
    type Windows = RtWindows;
    type Launcher = RtLauncher;
    type Sink = LogSink;

    fn domain(&self, reach: u64) -> Result<(RtDomain, u64), DriverError> {
        let mut charged = 0;
        let context = handle(tairix_rt::dma_context_create(self.dma, reach, &mut charged))?;
        Ok((RtDomain(context), charged))
    }

    fn end_domain(&self, domain: &RtDomain) -> Result<(), DriverError> {
        context_done(tairix_rt::dma_context_end(domain.0))
    }

    fn carve(
        &self,
        domain: &RtDomain,
        len: usize,
        access: DmaAccess,
    ) -> Result<RtCarve, DriverError> {
        let how = (access, DmaCaching::Coherent);
        let (region, device) =
            SharedRegion::create_dma(domain.0, len, REACH, how).map_err(DriverError::from_errno)?;
        let address = u32::try_from(device).map_err(|_| DriverError::OutOfRange)?;
        Ok(RtCarve {
            region: Pieced::new(region, CARVED),
            address,
        })
    }

    fn map_client(
        &self,
        domain: &RtDomain,
        region: ClientRegion,
        len: usize,
    ) -> Result<RtClient, DriverError> {
        let ClientRegion { client, grant } = region;
        let access = DmaAccess::ReadWrite;
        let mapped =
            DeviceGrant::map(domain.0, (client, grant), len, REACH, access).map_err(named)?;
        let address = u32::try_from(mapped.address()).map_err(|_| DriverError::OutOfRange)?;
        Ok(RtClient {
            _mapped: mapped,
            address,
        })
    }

    /// From the band a runtime's caches all go at.
    fn scarce(&self) -> bool {
        let budget = CacheBudget::from_ceiling(usize::MAX);
        !tairix_rt::pressure::gauge().growth_permitted(ReclaimClass::RuntimeCache, budget, 1)
    }

    fn select(&self, domain: Option<&RtDomain>) -> Result<(), DriverError> {
        context_done(tairix_rt::dma_context_select(
            domain.map_or(self.dma, |domain| domain.0),
        ))
    }

    fn reset(&self, windows: Option<RtWindows>) -> Result<RtWindows, Refused<RtWindows>> {
        let untouched = |reason, kept| Refused {
            reason,
            reset: false,
            kept,
        };
        if let Some(windows) = windows {
            self.give_back(windows)
                .map_err(|(kept, reason)| untouched(reason, Some(kept)))?;
        }
        // No errno tells a refusal before the kernel held the GPU from one
        // after, so either is taken as leaving it running as it was.
        done(tairix_rt::device_reset()).map_err(|reason| untouched(reason, None))?;
        let unmapped = |reason, kept| Refused {
            reason,
            reset: true,
            kept,
        };
        let hub = self
            .hub
            .map(0, WINDOW_BYTES)
            .map_err(|reason| unmapped(reason, None))?;
        match self.core.map(0, WINDOW_BYTES) {
            Ok(core) => Ok(RtWindows {
                hub: Some(hub),
                core: Some(core),
            }),
            Err(reason) => {
                let alone = RtWindows {
                    hub: Some(hub),
                    core: None,
                };
                Err(unmapped(
                    reason,
                    self.give_back(alone).err().map(|(kept, _)| kept),
                ))
            }
        }
    }

    fn clocks(&self) -> Clocks {
        self.clocks.lock().rates()
    }

    fn work(&self) -> Result<Rates, DriverError> {
        self.clocks.lock().work()
    }

    fn rest(&self) -> Result<(), DriverError> {
        self.clocks.lock().rest()
    }

    fn pause(&self, ns: u64) {
        tairix_rt::park_ns(ns);
    }

    fn nudge(&self) {
        self.wake.nudge();
    }

    fn now_ns(&self) -> u64 {
        tairix_rt::clock_get()
    }

    fn compile_sandbox(&self) -> ParserSandbox<RtLauncher, LogSink> {
        ParserSandbox::new(
            RtLauncher::own_binary(WORKER_MEMORY).serving(SERVICE),
            LogSink,
        )
    }
}
