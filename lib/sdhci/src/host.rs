//! The seam every controller access goes through: the register block, the
//! interrupt it parks on, its DMA staging, and where its records go.

use tairix_abi::driver::CompletionSignal;
use tairix_abi::RegisterBlock;

/// How a park on the controller's interrupt ended.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Woke {
    /// The line fired.
    Fired,
    /// The wait's budget elapsed with no interrupt.
    TimedOut,
    /// The kernel silenced the controller on a line it shares with a device
    /// the kernel drives: its signal enables were written off, and the engine
    /// writes them back.
    Silenced,
}

impl From<CompletionSignal> for Woke {
    fn from(signal: CompletionSignal) -> Self {
        match signal {
            CompletionSignal::Fired => Self::Fired,
            CompletionSignal::TimedOut => Self::TimedOut,
        }
    }
}

/// How a wait on the controller ended without what it wanted.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WaitEnd {
    /// The controller raised an error status bit.
    Error,
    /// No interrupt arrived within the completion wait's budget.
    Silent,
    /// The register never reached the state within the poll budget, or the
    /// wait's time ran out while the interrupt kept firing without the
    /// wanted status.
    Budget,
}

/// One report from the engine.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Note {
    /// The controller's version, capability and maximum-current registers,
    /// read after a reset.
    Controller {
        /// `SLOTISR_VER`.
        version: u32,
        /// `CAPABILITIES`.
        caps: u32,
        /// `CAPABILITIES_1`.
        caps1: u32,
        /// `MAX_CURRENT`.
        max_current: u32,
    },
    /// The SD clock was programmed.
    Clock {
        /// The rate asked for, in Hz.
        target_hz: u32,
        /// The frequency-select bits written to `CONTROL1`.
        select: u32,
        /// The rate they yield, in Hz.
        hz: u32,
    },
    /// A command is being issued.
    Command {
        /// Its index (`CMDn`).
        index: u8,
        /// Its argument.
        arg: u32,
    },
    /// A command completed.
    Response {
        /// Its index (`CMDn`).
        index: u8,
        /// Its first response word.
        response: u32,
    },
    /// A wait on a controller register ended without what it wanted.
    WaitFailed {
        /// The register's offset.
        register: usize,
        /// The bits waited for.
        wanted: u32,
        /// The register's last value.
        value: u32,
        /// Completion parks the wait took.
        waits: u32,
        /// Why it ended.
        end: WaitEnd,
    },
    /// The kernel silenced the controller and its signal enables were written
    /// back.
    Restored {
        /// The signal enables written back.
        enables: u32,
    },
}

/// A borrowed view of a host's device-shared DMA staging: the data area a
/// transfer moves through and the table of ADMA2 descriptors describing it,
/// each with the device address of its first byte.
pub struct DmaRegion<'a> {
    /// CPU-accessible data-staging bytes.
    pub data: &'a mut [u8],
    /// Device-visible address of `data[0]`.
    pub data_device: u64,
    /// CPU-accessible descriptor-table bytes.
    pub table: &'a mut [u8],
    /// Device-visible address of `table[0]`.
    pub table_device: u64,
}

impl DmaRegion<'_> {
    /// Whether both areas lie wholly within the 32-bit ADMA2 address fields.
    #[must_use]
    pub fn addressable(&self) -> bool {
        crate::adma::within_reach(self.data_device, self.data.len())
            && crate::adma::within_reach(self.table_device, self.table.len())
    }
}

/// One area of the DMA staging, for [`SdhciHost::sync_dma`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DmaArea {
    /// The data-staging area.
    Data,
    /// The ADMA2 descriptor table.
    Table,
}

/// The host a controller is driven over.
pub trait SdhciHost: RegisterBlock {
    /// What the host records: the engine's [`Note`]s and whatever its driver
    /// adds of its own.
    type Record: From<Note>;

    /// Park until the controller raises its interrupt line or `budget_ns`
    /// elapses; the engine then re-reads `INTERRUPT`.
    fn await_irq(&mut self, budget_ns: u64) -> Woke;

    /// A monotonic microsecond clock, which bounds a wait by the time it
    /// takes rather than by how often a shared line wakes it.
    fn now_us(&mut self) -> u64;

    /// The controller has stopped asserting the interrupt the last waits
    /// answered: the line it may share delivers again before it next waits.
    fn serviced(&mut self);

    /// No request is outstanding and the controller's interrupt sources are
    /// off, so the line it may share holds up no other device's interrupt
    /// until [`Self::active`]. A host whose binding is a driver's keeps this
    /// no-op: the kernel holds a line a driver shares with it only while the
    /// driver's own controller is raising it.
    fn idle(&mut self) {}

    /// A request is about to start, before the interrupt sources go back on:
    /// the line's interrupts are this controller's to take again. No-op as
    /// [`Self::idle`] is.
    fn active(&mut self) {}

    /// Block for at least `us` microseconds, off the CPU: the intervals the
    /// SD specifications make the host wait.
    fn delay_us(&mut self, us: u32);

    /// The device-shared DMA staging this host provides, or `None` for a
    /// programmed-I/O-only host.
    ///
    /// Re-borrowed per call so it never aliases a register access: the
    /// engine stages into it, drops the borrow, then programs the controller.
    fn dma_region(&mut self) -> Option<DmaRegion<'_>> {
        None
    }

    /// Synchronize `len` bytes at `offset` of one DMA staging `area` between
    /// the CPU caches and the controller: after publishing bytes it will
    /// read, and before consuming bytes it wrote. A coherent host keeps this
    /// no-op.
    fn sync_dma(&mut self, _area: DmaArea, _offset: usize, _len: usize) {}

    /// Never return the DMA staging to its pool: the controller may still be
    /// mastering it.
    fn withhold_dma(&mut self) {}

    /// Record `record`; a host that records nothing keeps this no-op.
    fn trace(&mut self, _record: Self::Record) {}
}
