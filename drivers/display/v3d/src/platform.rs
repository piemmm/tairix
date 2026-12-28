//! What the driver reaches the GPU through: the kernel's DMA contexts, the
//! memory carved into them and the clients' own mapped into them, the context
//! switch and the reset the kernel holds, the GPU's clock, its register
//! windows, and the compile workers it starts. The process's own implementation
//! makes the system calls; the test model stands in for the GPU.

use tairix_abi::driver::DmaAccess;
use tairix_abi::DriverError;
use tairix_gpu::{ClientRegion, Clocks};
use tairix_log::Sink;
use tairix_sandbox::{Launcher, ParserSandbox};

use crate::regs::Reg;

/// The GPU as the driver reaches it.
pub trait Platform: Send + Sync + 'static {
    /// A DMA context: a domain of the GPU's addresses.
    type Domain: Send + Sync;
    /// Memory carved into a domain.
    type Carve: Carve;
    /// A client's own memory mapped into a domain.
    type Client: Client;
    /// The GPU's register windows, mapped.
    type Windows: Windows;
    /// What starts a compile's worker.
    type Launcher: Launcher;
    /// Where a compile's sandbox records what it contains.
    type Sink: Sink;

    /// A domain of device addresses reaching at least `reach` bytes, and the
    /// bytes the kernel holds for it.
    ///
    /// # Errors
    ///
    /// The kernel's refusal.
    fn domain(&self, reach: u64) -> Result<(Self::Domain, u64), DriverError>;

    /// End `domain`, which holds no carve and maps no client's memory.
    ///
    /// # Errors
    ///
    /// [`DriverError::Busy`] for the current domain, or one a switch that went
    /// unconfirmed may still walk, until a reset; [`DriverError::DeviceFault`]
    /// for one its unit could not let go, kept for a later end;
    /// [`DriverError::NotFound`] and [`DriverError::DeviceOffline`] for one
    /// the kernel has let go with the GPU's grant; the kernel's other
    /// refusals.
    fn end_domain(&self, domain: &Self::Domain) -> Result<(), DriverError>;

    /// `len` zeroed bytes carved into `domain`, which the GPU only reads
    /// where `access` is [`DmaAccess::Read`].
    ///
    /// # Errors
    ///
    /// The kernel's refusal: [`DriverError::OutOfMemory`] where none can be
    /// had.
    fn carve(
        &self,
        domain: &Self::Domain,
        len: usize,
        access: DmaAccess,
    ) -> Result<Self::Carve, DriverError>;

    /// The `len` bytes of `region`, a client's own, mapped into `domain` for the
    /// GPU to read and write where they lie, and into none of this process.
    ///
    /// # Errors
    ///
    /// [`DriverError::NotFound`] for a region the client granted no one,
    /// [`DriverError::LengthOutOfRange`] for one of another length,
    /// [`DriverError::OutOfMemory`] where the domain has no room for it, and
    /// the kernel's other refusals, for frames the GPU does not reach among
    /// them.
    fn map_client(
        &self,
        domain: &Self::Domain,
        region: ClientRegion,
        len: usize,
    ) -> Result<Self::Client, DriverError>;

    /// The rates the GPU's clocks run at now, whichever of them say.
    fn clocks(&self) -> Clocks;

    /// Whether the machine is short enough of memory for what can be done without
    /// to go.
    fn scarce(&self) -> bool;

    /// Make `domain` the one the GPU reaches memory through, or with none the
    /// node's own grant's, which no context holds memory in.
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceFault`] where the kernel silenced the GPU's stream
    /// or a drain left its traffic stopped, until a reset;
    /// [`DriverError::Busy`] where another call switched or reset the GPU
    /// before this switch was confirmed; [`DriverError::OutOfMemory`] where
    /// the kernel could not record the switch, the GPU untouched;
    /// [`DriverError::NotFound`] and [`DriverError::DeviceOffline`] once the
    /// kernel has let the domain or the GPU's grant go; the kernel's other
    /// refusals.
    fn select(&self, domain: Option<&Self::Domain>) -> Result<(), DriverError>;

    /// Cycle the GPU's reset, giving `windows` back first and answering them
    /// mapped again; it comes back with no domain current.
    ///
    /// # Errors
    ///
    /// The [`Refused`] reset, with whether the GPU was reset.
    fn reset(
        &self,
        windows: Option<Self::Windows>,
    ) -> Result<Self::Windows, Refused<Self::Windows>>;

    /// Hold the GPU's clocks at their most, for work, answering the rates they
    /// then run at.
    ///
    /// # Errors
    ///
    /// A clock's refusal, which leaves the GPU running at the rate it has.
    fn work(&self) -> Result<Rates, DriverError>;

    /// Let its clocks rest at the rates they had. A rested clock still runs,
    /// which a reset needs.
    ///
    /// # Errors
    ///
    /// As [`Self::work`].
    fn rest(&self) -> Result<(), DriverError>;

    /// Sleep `ns` between a bounded hardware wait's polls.
    fn pause(&self, ns: u64);

    /// Wake the engine to look at its work.
    fn nudge(&self);

    /// The monotonic clock, in nanoseconds, a hardware wait is bounded by.
    fn now_ns(&self) -> u64;

    /// A sandbox for one compile: no client's module reaches a worker that
    /// compiled another's. Its worker starts with its request and ends as it
    /// is dropped.
    fn compile_sandbox(&self) -> ParserSandbox<Self::Launcher, Self::Sink>;
}

/// The rates a working GPU's clocks run at, in Hz: the most they may, unless
/// their controller holds them lower, as one short of power or too hot does.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Rates {
    /// The GPU's own.
    pub own_hz: u64,
    /// That its way to memory runs at, where its node links one.
    pub memory_hz: Option<u64>,
}

/// A reset that left the GPU without its windows.
#[derive(Debug)]
pub struct Refused<W> {
    /// The refusal.
    pub reason: DriverError,
    /// Whether the GPU was reset, running nothing with no domain current,
    /// before its windows would not map: otherwise it may run on as it was.
    pub reset: bool,
    /// Windows the kernel would not take back, given back by the next reset.
    pub kept: Option<W>,
}

/// Memory carved into a domain: where the GPU reaches it and the CPU's view.
pub trait Carve: Send + Sync {
    /// The device address of its first byte.
    fn address(&self) -> u32;

    /// Its bytes.
    fn len(&self) -> usize;

    /// Whether it has none.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Write `bytes` at `offset`.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] past its end.
    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), DriverError>;

    /// Zero `len` bytes at `offset`.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] past its end.
    fn zero(&self, offset: usize, len: usize) -> Result<(), DriverError>;

    /// Write each of `words`, a little-endian word at its offset: a
    /// dispatch's patches, made at once.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] for one past its end, those before it
    /// written.
    fn write_words(&self, words: impl IntoIterator<Item = (usize, u32)>)
        -> Result<(), DriverError>;

    /// Read `out.len()` bytes at `offset`.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfRange`] past its end.
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), DriverError>;
}

/// A client's own memory mapped into a domain, taken from it when dropped:
/// where the GPU reaches it, of which the CPU here has no view.
pub trait Client: Send + Sync {
    /// The device address of its first byte.
    fn address(&self) -> u32;
}

/// The GPU's register windows, held by the engine alone.
pub trait Windows: Send {
    /// Read `reg`.
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceFault`] where the window cannot be read.
    fn read(&self, reg: Reg) -> Result<u32, DriverError>;

    /// Write `value` to `reg`.
    ///
    /// # Errors
    ///
    /// [`DriverError::DeviceFault`] where the window cannot be written.
    fn write(&mut self, reg: Reg, value: u32) -> Result<(), DriverError>;
}
