//! The driver's process as it reaches the GPU: the kernel's DMA contexts,
//! carves, switch and reset through its system calls, the GPU's clock through
//! its link, and the register windows it maps and gives back around each
//! reset.

use tairix_abi::driver::{DmaAccess, DmaReach};
use tairix_abi::waitset::WaitSourceKind;
use tairix_abi::{DriverError, Errno, RegisterWindow};
use tairix_drvrt::{Recorder, RtGrantSyscalls, WindowGrant};
use tairix_linkclient::{ClockClient, RtLinkCall};
use tairix_rt::shm::SharedRegion;
use tairix_rt::sync::{Mutex, WorkerWake};
use tairix_rt::{LogSink, WaitSet};
use tairix_sandbox::rt::RtLauncher;
use tairix_sandbox::ParserSandbox;

use crate::backend::ADDRESS_BITS;
use crate::engine::{Engine, Record};
use crate::platform::{Carve, Platform, Refused, Windows};
use crate::regs::{Reg, Window, WINDOW_BYTES};
use crate::service::{SERVICE, WORKER_MEMORY};

/// The engine's wait-set token for the GPU's interrupt.
const INTERRUPT: u64 = 1;

/// Its token for a nudge: work queued, a context lost or gone.
const NUDGED: u64 = 2;

/// What the engine parks on: its nudges, and the GPU's interrupt while the
/// engine serves it.
pub struct Watch {
    set: WaitSet,
    irq: u64,
    interrupt: bool,
}

impl Watch {
    /// A wait-set on `platform`'s nudges and the interrupt bound as `irq`.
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

/// Drive the GPU for the life of the process: step `engine`, then park on
/// `watch` until a nudge, the GPU's interrupt or the moment its clock is to
/// rest wakes it. Answers only why it could wait no more.
pub fn drive<L: Recorder<Record>>(
    mut engine: Engine<RtPlatform, L>,
    mut watch: Watch,
) -> DriverError {
    loop {
        engine.step();
        if let Err(refused) = watch.serve_interrupt(engine.serves_interrupt()) {
            return DriverError::from_errno(refused);
        }
        match watch.set.wait_until(engine.rests_at().unwrap_or(u64::MAX)) {
            Ok(Some(NUDGED)) => engine.platform().wake.drain(),
            Ok(_) => {}
            Err(refused) => return DriverError::from_errno(refused),
        }
    }
}

/// The address bits every carve is reached through.
const REACH: DmaReach = DmaReach::of::<ADDRESS_BITS>();

/// The GPU's clock, through its link.
pub struct RtClock {
    link: ClockClient<RtLinkCall>,
    /// The most it runs at, once it has said.
    working_hz: Option<u64>,
    /// Whether it is held at that.
    held: bool,
}

impl RtClock {
    /// The clock `link` names, asked its rate when the GPU first works.
    #[must_use]
    pub const fn new(link: ClockClient<RtLinkCall>) -> Self {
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

    /// Hold it at its most.
    fn work(&mut self) -> Result<(), DriverError> {
        let hz = self.working_hz()?;
        self.link.floor(hz).map_err(DriverError::from_errno)?;
        self.held = true;
        Ok(())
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
    clock: Mutex<RtClock>,
    wake: WorkerWake,
}

impl RtPlatform {
    /// The GPU of the `Dma` grant `dma`, the windows `hub` and `core` and
    /// `clock`, its engine woken through `wake`.
    #[must_use]
    pub const fn new(
        dma: u64,
        hub: WindowGrant<RtGrantSyscalls>,
        core: WindowGrant<RtGrantSyscalls>,
        clock: RtClock,
        wake: WorkerWake,
    ) -> Self {
        Self {
            dma,
            hub,
            core,
            clock: Mutex::new(clock),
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

/// A carve into a context: the region the kernel mapped, and where the GPU
/// reaches it.
pub struct RtCarve {
    /// Locked, as a write takes the mapping's bytes alone, whichever of a
    /// client's calls run at once.
    region: Mutex<SharedRegion>,
    address: u32,
    len: usize,
}

impl Carve for RtCarve {
    fn address(&self) -> u32 {
        self.address
    }

    fn len(&self) -> usize {
        self.len
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), DriverError> {
        let end = offset
            .checked_add(bytes.len())
            .ok_or(DriverError::OutOfRange)?;
        self.region
            .lock()
            .bytes_mut()
            .get_mut(offset..end)
            .ok_or(DriverError::OutOfRange)?
            .copy_from_slice(bytes);
        Ok(())
    }

    fn zero(&self, offset: usize, len: usize) -> Result<(), DriverError> {
        let end = offset.checked_add(len).ok_or(DriverError::OutOfRange)?;
        self.region
            .lock()
            .bytes_mut()
            .get_mut(offset..end)
            .ok_or(DriverError::OutOfRange)?
            .fill(0);
        Ok(())
    }

    fn write_words(
        &self,
        words: impl IntoIterator<Item = (usize, u32)>,
    ) -> Result<(), DriverError> {
        let mut region = self.region.lock();
        let bytes = region.bytes_mut();
        for (offset, word) in words {
            let end = offset.checked_add(4).ok_or(DriverError::OutOfRange)?;
            bytes
                .get_mut(offset..end)
                .ok_or(DriverError::OutOfRange)?
                .copy_from_slice(&word.to_le_bytes());
        }
        Ok(())
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), DriverError> {
        let end = offset
            .checked_add(out.len())
            .ok_or(DriverError::OutOfRange)?;
        out.copy_from_slice(
            self.region
                .lock()
                .bytes()
                .get(offset..end)
                .ok_or(DriverError::OutOfRange)?,
        );
        Ok(())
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

/// `ret` of a call on a DMA context as [`done`], its busy and not-found
/// refusals named as [`Platform`] answers them, which the driver's errors
/// otherwise fold into a fault.
fn context_done(ret: i64) -> Result<(), DriverError> {
    match Errno::syscall_result(ret) {
        Ok(_) => Ok(()),
        Err(Errno::Busy) => Err(DriverError::Busy),
        Err(Errno::NotFound) => Err(DriverError::NotFound),
        Err(errno) => Err(DriverError::from_errno(errno)),
    }
}

impl Platform for RtPlatform {
    type Domain = RtDomain;
    type Carve = RtCarve;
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
        let (region, device) = SharedRegion::create_dma(domain.0, len, REACH, access)
            .map_err(DriverError::from_errno)?;
        let address = u32::try_from(device).map_err(|_| DriverError::OutOfRange)?;
        Ok(RtCarve {
            len: region.bytes().len(),
            region: Mutex::new(region),
            address,
        })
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

    fn pace(&self, working: bool) -> Result<(), DriverError> {
        let mut clock = self.clock.lock();
        if working {
            clock.work()
        } else {
            clock.rest()
        }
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
