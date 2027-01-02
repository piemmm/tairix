//! A model of the V3D for the driver's tests, standing in for the GPU behind
//! the [`Platform`] seam: the kernel's domains, carves, switch and reset, the
//! registers the engine drives, the control list executor running a frame's
//! lists — the binner writing every tile's from the state and draws a binning
//! list gives it, the renderer drawing them into a tile buffer it loads,
//! clears and stores — the compute shader dispatcher running a job's program,
//! every program read from memory and run on the QPU [`model`], the
//! interrupts each raises, and the compile workers, the driver's own service
//! in process.
//!
//! Its queues run what they are given in any order a test picks or draws, and
//! one piece of work beside another only where neither writes a line the other
//! reaches: what the GPU was given and the driver has not taken the answer of
//! may be running, whether or not the model has run it.
//!
//! It holds the driver to the rules the hardware and the kernel set: caches
//! invalidated before every start and cleaned before a context is switched away
//! from, what the TMU wrote cleaned before the CPU, the control list executor
//! or the tile buffer reaches it and never cleared away, no store to memory the
//! GPU only reads, a compute job configured consistently, a
//! rendering list only over the frame its binning wrote, everything a draw
//! reads stated for it, no tile stored or tested against holding what another
//! left there, no early depth hiding what the tests would pass, no binning
//! started holding the overflow pool an earlier one was given, no job queued
//! over one its queue has not run, no register touched while the GPU is held,
//! no reset asked for with windows kept or before the clock was first asked to
//! work, no domain ended while holding memory or current on a running GPU, no
//! carve of the current domain let go while the GPU runs, no job started
//! without the clock asked to work.
//! A breach is recorded as a [`Breach`] and the job still answered, so a test
//! fails on its record rather than hanging. What the model holds of the 4.2
//! is read from Mesa and the GPL-2.0+ `v3d` driver, so the Pi, not the model,
//! is the oracle.

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::ops::RangeInclusive;

use tairix_abi::driver::clock::ClockRate;
use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_abi::{DriverError, ProcId};
use tairix_gpu::testing::Cached;
use tairix_gpu::{Attachable, ClientRegion, Clocks};
use tairix_log::DiscardSink;
use tairix_mix::SplitMix64;
use tairix_rt::sync::{Condvar, Mutex};
use tairix_sandbox::loopback::{LoopbackLauncher, ServiceFactory};
use tairix_sandbox::ParserSandbox;

use crate::backend::DEVICE_ADDRESSES;
use crate::cl::{self, Address, Packet, TileListBase};
use crate::csd::Packing;
use crate::info::LINE_BYTES;
use crate::model::{self, Fault, Job, Reach};
use crate::pass::LIST_PREFETCH_BYTES;
use crate::platform::{Carve, Client, Platform, Rates, Refused, Windows};
use crate::program::ProgramWord;
use crate::regs::{self, Reg, Window};
use crate::service::CompileService;
use crate::transfer::{ARENA_BYTES, DISCARD_OFFSET};
use beside::{Beside, Line, Met};
use bin::{Binned, Waiting};
use tile::Tile;

mod beside;
mod bin;
mod draw;
mod frame;
mod tile;

/// A rule the driver broke, as the model saw it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Breach {
    /// A register touched while the GPU is held or through windows given
    /// back.
    Unmapped,
    /// A job started with the caches not invalidated since work whose answer was
    /// taken last wrote, or since the CPU last wrote a line it read.
    StaleCaches,
    /// A context switched away from with the caches not cleaned since its
    /// last job.
    DirtySwitch,
    /// A list held a packet out of its place.
    List,
    /// A rendering list over no frame its binning wrote, or another.
    Unbinned,
    /// An access no carve of the current domain holds, or a fetch past the end
    /// of a list.
    Unreached,
    /// The binner given less tile memory or state than its frame needs, or
    /// an overflow pool it cannot reach.
    TileMemory,
    /// A binning started while the binner held the overflow pool an earlier
    /// binning was given, which it may write into.
    StalePool,
    /// A domain ended while holding memory, or current on a running GPU.
    EndRefused,
    /// A carve of the current domain let go while the GPU runs, which the
    /// kernel confirms gone only once the GPU falls idle, stopping the
    /// traffic of one still busy.
    BusyRelease,
    /// A reset asked for with windows not given back, which the kernel
    /// refuses.
    WindowsKept,
    /// A job started with no context's domain current.
    NoDomain,
    /// A job started with the clock last asked to rest.
    Unpaced,
    /// The GPU reset before its clock was first asked to work: one the
    /// firmware left stopped answers no reset.
    Unclocked,
    /// A compute job configured as the driver never configures one: its
    /// words out of step, a count of none or an id the dispatcher offsets,
    /// or floats that do not propagate NaNs.
    Dispatch,
    /// A store by the TMU or the tile buffer to memory the GPU only reads,
    /// which the MMU drops.
    ReadOnly,
    /// The L2T cleared while it held lines the TMU wrote, which are lost.
    Discarded,
    /// A line one piece of work writes reached by another, or by the CPU, while
    /// both were in hand: which of them comes first is the hardware's to say.
    Beside,
    /// Memory the TMU wrote reached by the CPU, the control list executor or
    /// the tile buffer before the caches were cleaned.
    Uncleaned,
    /// A program did what the QPU model holds undefined.
    Qpu(Fault),
    /// A draw reads what no packet of its list had stated.
    Unstated,
    /// An index read past its buffer, which the 4.2 answers with no nought.
    PastIndices,
    /// A shader record no draw of the driver's has, or one asking for what
    /// its draw or the VPM does not give.
    Record,
    /// A vertex stage left unwritten what the hardware reads of a vertex, or
    /// put one otherwise than its position and viewport do, or than the
    /// draw's other vertex stage.
    Vertex,
    /// A fragment program that tests its samples otherwise than its record
    /// says, or covers part of a pixel of one sample.
    Fragment,
    /// A buffer of the tile stored, tested against or blended into while it
    /// held what a tile before left there, or moved or written as its frame
    /// does not hold it.
    Tile,
    /// The early depth buffer used in a frame it is off for, or where it loads
    /// wrong, or hiding a sample the tests would pass or write the stencil of.
    EarlyDepth,
    /// A job queued before the one before it on its queue had run, which the
    /// driver never does.
    Requeued,
}

/// How the model misbehaves, for the paths a healthy GPU never takes.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is a misbehaviour a test sets alone or with any other"
)]
pub struct Knobs {
    /// The next job is never answered, until a reset.
    pub hang: bool,
    /// Each binning asks for its overflow pool this many times at least.
    pub out_of_memory: u8,
    /// Each binning's lists take this many bytes at least.
    pub lists_bytes: u32,
    /// The kernel stopped the GPU's traffic: every switch is refused and
    /// whatever the GPU is given hangs, until a reset.
    pub stop_switches: bool,
    /// Every switch is refused with this, the GPU untouched, as the kernel
    /// refuses one it cannot record.
    pub refuse_switches: Option<DriverError>,
    /// The kernel revoked the GPU's grant: every switch and end is refused
    /// [`DriverError::NotFound`], the domains gone with it.
    pub revoked: bool,
    /// This many resets are refused once the kernel holds the GPU, which it
    /// leaves held with no domain current.
    pub refuse_resets: u8,
    /// This many resets are refused before the kernel holds the GPU, its
    /// traffic and current domain left as they were.
    pub refuse_holds: u8,
    /// The first register write after each of this many resets is refused.
    pub refuse_settles: u8,
    /// This many resets find the kernel refusing their windows back, which
    /// stay mapped.
    pub keep_windows: u8,
    /// The L2T never finishes a clean.
    pub stuck_cache: bool,
    /// This many changes to the clocks are refused.
    pub refuse_paces: u8,
    /// The clocks run at this at most, as a board short of power or too hot
    /// holds them.
    pub most_hz: Option<u64>,
    /// This many ends are refused as the kernel refuses one whose domain its
    /// unit could not let go, the domain kept for a later end.
    pub fault_ends: u8,
    /// What the GPU is given runs, and its interrupt lands, only once
    /// [`Model::deliver`] lets it, reading memory as it then stands, as one
    /// running in its own time does.
    pub late: bool,
    /// The GPU is late and runs one queue at a time, which and when drawn from
    /// this: as it is delivered, and now and then as the driver looks at it.
    pub order: Option<u64>,
    /// A late GPU runs what it was given as the driver looks at it for the time
    /// this many from now, where it is any.
    pub runs_at_look: u8,
    /// The core states slices holding no QPUs.
    pub qpuless: bool,
    /// This many carves are refused, as the kernel refuses one it has no
    /// memory for.
    pub refuse_carves: u8,
    /// This many are made before any is refused.
    pub carves_first: u8,
    /// The machine has memory for this many bytes of carves at once, and refuses
    /// one past them.
    pub most_carved: Option<usize>,
    /// The machine says it is short of memory, though it refuses none.
    pub scarce: bool,
    /// Every client's region is refused with this, as the kernel refuses one
    /// whose frames the GPU does not reach.
    pub refuse_clients: Option<DriverError>,
}

/// What the model has seen.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Counts {
    /// Resets made.
    pub resets: u32,
    /// Switches made.
    pub selects: u32,
    /// Frames rendered.
    pub frames: u32,
    /// Draws binned.
    pub draws: u32,
    /// Those of them using the early depth buffer.
    pub early_draws: u32,
    /// Overflow pools given.
    pub overflows: u32,
    /// Nudges.
    pub nudges: u32,
    /// Those of them made while the renderer had nothing.
    pub idle_nudges: u32,
    /// Times the clock was raised to work.
    pub raises: u32,
    /// Times it was let rest.
    pub rests: u32,
    /// Sleeps between a hardware wait's polls.
    pub pauses: u32,
    /// Domains made.
    pub domains: u32,
    /// Carves made.
    pub carves: u32,
    /// Compile workers started.
    pub compiles: u32,
    /// Compute jobs run.
    pub dispatches: u32,
    /// Threads of fragments run before the tests their draw's record asks for
    /// first.
    pub untested: u32,
    /// Quads their draw's tests dropped before its program ran.
    pub spared: u32,
    /// Frames binned while another's rendering was in hand.
    pub beside: u32,
    /// Writes the CPU made to carves.
    pub writes: u32,
    /// Times the driver looked at what the GPU raised.
    pub looks: u32,
    /// The most of them in a row while an answer waited for the driver to take
    /// it, or the binner for memory.
    pub unanswered: u32,
}

/// Which domain the GPU reaches memory through.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Current {
    None,
    Grant,
    Domain(u64),
}

/// A carve as its domain holds it, or a client's own memory: its bytes, the
/// block of device addresses it takes, and whether the GPU may write it.
struct Carved {
    bytes: Arc<Mutex<Vec<u8>>>,
    block: u64,
    access: DmaAccess,
    client: bool,
}

/// A client's own region: its memory, as every domain it is mapped into
/// reaches it, and the caches of the processes that map it, which the GPU goes
/// past.
struct Shared {
    memory: Arc<Mutex<Vec<u8>>>,
    caches: Cached,
    /// Where each domain has it.
    mapped: Vec<(u64, u64)>,
}

/// A region a client lent the GPU, as the process that granted it holds it:
/// what the GPU wrote there is read once settled.
pub struct Lent {
    model: Model,
    name: ClientRegion,
    read: Vec<u8>,
}

impl Lent {
    /// The region [shared](Model::share) as `name`, whose client says it is `len`
    /// bytes.
    #[must_use]
    pub fn new(model: &Model, name: ClientRegion, len: usize) -> Self {
        Self {
            model: model.clone(),
            name,
            read: vec![0; len],
        }
    }

    /// The region as the driver knows it.
    #[must_use]
    pub const fn name(&self) -> ClientRegion {
        self.name
    }
}

impl Attachable for Lent {
    fn bytes(&self) -> &[u8] {
        &self.read
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.read
    }

    fn region(&self) -> Option<u64> {
        Some(self.name.grant)
    }

    fn sync(&mut self, at: usize, len: usize) -> Result<(), tairix_gpu::Error> {
        let read = at
            .checked_add(len)
            .and_then(|end| self.read.get_mut(at..end));
        let read = read.filter(|_| self.model.settle(self.name, at, len));
        let read = read.ok_or(tairix_gpu::Error::OutOfRange)?;
        self.model.read_shared(self.name, at, read);
        Ok(())
    }
}

/// Where bytes the current domain reaches lie: the carve's domain, base,
/// bytes and access, and their start in it.
struct Reached {
    domain: u64,
    base: u64,
    bytes: Arc<Mutex<Vec<u8>>>,
    access: DmaAccess,
    at: usize,
}

impl Reached {
    fn read_only(&self) -> bool {
        self.access == DmaAccess::Read
    }

    /// Whether they lie in the line of its context's arena that lanes send the
    /// accesses they must not make to.
    fn is_discarded(&self) -> bool {
        let discard = DISCARD_OFFSET as usize..(DISCARD_OFFSET + LINE_BYTES) as usize;
        discard.contains(&self.at) && self.bytes.lock().len() == ARENA_BYTES as usize
    }
}

struct DomainState {
    /// The end of its device addresses, its first page never handed out.
    reach: u64,
    carves: BTreeMap<u64, Carved>,
}

/// What a carve's block is a power of two of, and aligned to.
const PAGE: u64 = PAGE_SIZE as u64;

impl DomainState {
    /// Hold `bytes`, `len` of them, for the GPU to use as `access` says, a
    /// `client`'s own or a carve's: where it reaches them.
    fn hold(
        &mut self,
        len: usize,
        bytes: &Arc<Mutex<Vec<u8>>>,
        (access, client): (DmaAccess, bool),
    ) -> Result<u32, DriverError> {
        let block = (len as u64)
            .div_ceil(PAGE)
            .max(1)
            .checked_next_power_of_two()
            .and_then(|pages| pages.checked_mul(PAGE))
            .ok_or(DriverError::OutOfMemory)?;
        let at = self.place(block).ok_or(DriverError::OutOfMemory)?;
        let address = u32::try_from(at).map_err(|_| DriverError::OutOfMemory)?;
        let carved = Carved {
            bytes: Arc::clone(bytes),
            block,
            access,
            client,
        };
        self.carves.insert(at, carved);
        Ok(address)
    }

    /// The highest block of `block` bytes, a power of two of pages, aligned
    /// to its size and free below the reach, as the kernel's IOVA space
    /// places a carve: never the block holding address 0.
    fn place(&self, block: u64) -> Option<u64> {
        let mut at = self.reach.checked_sub(block)? & !(block - 1);
        while at != 0 {
            match self.carves.range(..at + block).next_back() {
                // Blocks nest or are disjoint, so the next candidate lies
                // wholly below the one overlapping.
                Some((&base, carved)) if base + carved.block > at => {
                    at = base.checked_sub(block)? & !(block - 1);
                }
                _ => return Some(at),
            }
        }
        None
    }
}

/// A queue of the GPU's, each running what it is given in its own time.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Queue {
    /// The binner's.
    Binner,
    /// The renderer's.
    Renderer,
    /// The dispatcher's.
    Dispatcher,
}

/// Every queue, in the order a late GPU runs them unasked.
pub const QUEUES: [Queue; 3] = [Queue::Binner, Queue::Renderer, Queue::Dispatcher];

impl Queue {
    /// The interrupt its work ending raises.
    const fn ends_with(self) -> u32 {
        match self {
            Self::Binner => regs::INT_FLDONE,
            Self::Renderer => regs::INT_FRDONE,
            Self::Dispatcher => regs::INT_CSDDONE,
        }
    }

    /// The slot its threads run in, apart from the others' as the hardware's
    /// running at once are.
    const fn thread(self) -> u32 {
        match self {
            Self::Binner => model::THREADS - 1,
            Self::Renderer | Self::Dispatcher => 0,
        }
    }
}

/// What the driver started the GPU on, with the registers it started it with:
/// a job, or a binning resumed with its overflow pool.
enum Kicked {
    /// A binning: its list's bounds and the tile memory it was given.
    Bin { list: (u32, u32), tile: TileMemory },
    /// A binning waiting for its overflow pool, given `bytes` of it at `pool`.
    Resume { pool: u32, bytes: u32 },
    /// A rendering: its list's bounds.
    Render { list: (u32, u32) },
    /// A compute job: the dispatcher's queued configuration.
    Compute([u32; 7]),
}

impl Kicked {
    /// The binning the binner's registers state.
    fn bin(state: &mut State) -> Self {
        Self::Bin {
            list: (state.reg(regs::CLE_CT0QBA), state.reg(regs::CLE_CT0QEA)),
            tile: TileMemory {
                alloc: state.reg(regs::CLE_CT0QMA),
                alloc_bytes: state.reg(regs::CLE_CT0QMS),
                state: state.reg(regs::CLE_CT0QTS),
                held_pool: state.reg(regs::PTB_BPOS),
            },
        }
    }

    /// The waiting binning resumed with the overflow pool the binner's
    /// registers state.
    fn resume(state: &mut State) -> Self {
        Self::Resume {
            pool: state.reg(regs::PTB_BPOA),
            bytes: state.reg(regs::PTB_BPOS),
        }
    }

    /// The rendering the renderer's registers state.
    fn render(state: &mut State) -> Self {
        Self::Render {
            list: (state.reg(regs::CLE_CT1QBA), state.reg(regs::CLE_CT1QEA)),
        }
    }

    /// The compute job the dispatcher's queued configuration states.
    fn compute(state: &mut State) -> Self {
        Self::Compute(regs::CSD_QUEUED_CFG.map(|reg| state.reg(reg)))
    }

    /// Which queue the job waits in.
    const fn queue(&self) -> Queue {
        match self {
            Self::Bin { .. } | Self::Resume { .. } => Queue::Binner,
            Self::Render { .. } => Queue::Renderer,
            Self::Compute(_) => Queue::Dispatcher,
        }
    }
}

/// The tile memory and state a binning was given, and the bytes of overflow
/// pool its binner already held.
#[derive(Copy, Clone)]
struct TileMemory {
    alloc: u32,
    alloc_bytes: u32,
    state: u32,
    held_pool: u32,
}

/// What the GPU's caches have been told: which of the L2T and the slice caches
/// were invalidated since an answer was last taken, the lines the CPU has written
/// since each was, and how far a clean of what its last job wrote has got.
#[derive(Default)]
struct Caches {
    invalidated: u8,
    unseen: [Vec<(Line, Line)>; 2],
    clean: Clean,
}

impl Caches {
    /// `which` of them, the L2T or the slice caches, is invalidated.
    fn invalidate(&mut self, which: u8) {
        self.invalidated |= which;
        self.unseen[usize::from(which == SLICES)].clear();
    }
}

/// The lines the TMU's write combiner holds: the last 256 bytes written were
/// what a Pi 4's flush of the L2T left out of memory.
const COMBINED_LINES: usize = 256 / LINE_BYTES as usize;

/// [`regs::CTL_L2TCACTL`]'s flush mode dropping every line, written or not,
/// which the driver never asks for.
const L2TCACTL_CLEAR: u32 = 1 << 1;

/// The L2T, invalidated.
const L2T: u8 = 1;
/// The slice caches, invalidated.
const SLICES: u8 = 2;

/// How far the caches are cleaned of what jobs since the last clean wrote.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
enum Clean {
    /// Nothing is held that a clean would write back.
    #[default]
    Done,
    /// A job ran since.
    Dirty,
    /// The TMU's write combiner emptied, the L2T not yet cleaned.
    Combined,
}

struct State {
    knobs: Knobs,
    counts: Counts,
    breaches: Vec<Breach>,
    domains: BTreeMap<u64, DomainState>,
    /// The clients' own regions, by who granted each and as what.
    clients: BTreeMap<(ProcId, u64), Shared>,
    next_domain: u64,
    current: Current,
    /// Whether the kernel holds the GPU in reset: from the driver's load, and
    /// from a reset's hold until it answers.
    held: bool,
    /// Which windows reach the registers: none while the GPU is held or once
    /// they are given back.
    windows: Option<u32>,
    /// Whether the next register write is refused.
    refuse_write: bool,
    generation: u32,
    core: BTreeMap<usize, u32>,
    /// What the hub's registers read beside its identity: what a test set.
    hub: BTreeMap<usize, u32>,
    /// Interrupts raised late, still to land.
    pending: u32,
    /// What a late GPU was given on each queue and has not run.
    queued: [Option<Kicked>; QUEUES.len()],
    /// What is in hand, and what each piece of it reaches.
    beside: Beside,
    /// The queue what runs now is of.
    runs: Queue,
    /// What the order of a GPU of its own is drawn from.
    order: Option<SplitMix64>,
    /// The writes the CPU has made since an answer it has not taken was given, or
    /// the binner has waited for memory.
    unanswered: u32,
    /// A job was given while it hangs, and runs until a reset.
    hung: bool,
    caches: Caches,
    /// The lines, by domain and number, the TMU wrote that no clean has written
    /// back.
    tmu_dirty: BTreeSet<(u64, u64)>,
    /// The lines last written by the TMU, which its combiner holds until it is
    /// emptied.
    combining: VecDeque<(u64, u64)>,
    /// What each binning wrote, by where its tiles' lists start, until it is
    /// rendered.
    binned: BTreeMap<Address, Binned>,
    waiting: Option<Waiting>,
    /// What the clock was last asked, granted or not.
    clock: Asked,
    now: u64,
}

/// What the GPU's clock was last asked.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Asked {
    /// Never to work.
    Never,
    Work,
    /// To rest, having been asked to work.
    Rest,
}

/// The modelled GPU, behind the [`Platform`] seam.
#[derive(Clone)]
pub struct Model {
    state: Arc<Mutex<State>>,
    nudged: Arc<Condvar>,
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

/// The hub identity a V3D 4.2 of one core states.
pub const IDENT1: u32 = 0x0000_0124;

/// The core identity a core of two slices of four QPUs and 64 KiB of VPM
/// states, as a Pi 4's does.
pub const CORE_IDENT1: u32 = 0x8000_0420;

/// The most the model's clocks run at, as a Pi 4's GPU's and its core clock do.
pub const MOST_HZ: u64 = 500_000_000;

/// The core identity of two slices holding no QPUs.
const QPULESS_IDENT1: u32 = 0x8000_0020;

const _: () = assert!(
    regs::qpus(CORE_IDENT1) == model::QPUS && regs::qpus(QPULESS_IDENT1) == 0,
    "the core states the QPUs the model runs a job on"
);

impl Model {
    /// A healthy GPU, held in reset as the kernel holds it at its driver's
    /// load.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                knobs: Knobs::default(),
                counts: Counts::default(),
                breaches: Vec::new(),
                domains: BTreeMap::new(),
                clients: BTreeMap::new(),
                next_domain: 1,
                current: Current::None,
                held: true,
                windows: None,
                refuse_write: false,
                generation: 0,
                core: BTreeMap::new(),
                hub: BTreeMap::new(),
                pending: 0,
                queued: Default::default(),
                beside: Beside::default(),
                runs: Queue::Renderer,
                order: None,
                unanswered: 0,
                hung: false,
                caches: Caches::default(),
                tmu_dirty: BTreeSet::new(),
                combining: VecDeque::new(),
                binned: BTreeMap::new(),
                waiting: None,
                clock: Asked::Never,
                now: 0,
            })),
            nudged: Arc::new(Condvar::new()),
        }
    }

    /// Misbehave as `knobs` say.
    pub fn set(&self, knobs: Knobs) {
        let mut state = self.state.lock();
        state.knobs = knobs;
        state.order = knobs.order.map(SplitMix64::new);
    }

    /// How it misbehaves now: what [`Self::set`] gave less what each count
    /// has spent.
    #[must_use]
    pub fn knobs(&self) -> Knobs {
        self.state.lock().knobs
    }

    /// The rules broken so far.
    #[must_use]
    pub fn breaches(&self) -> Vec<Breach> {
        self.state.lock().breaches.clone()
    }

    /// The count of the backend's nudges once it passes `seen`: what an
    /// engine stepped on a thread of its own parks on while the GPU has
    /// neither work nor an answer for it.
    #[must_use]
    pub fn await_nudge(&self, seen: u32) -> u32 {
        let mut state = self.state.lock();
        while state.counts.nudges <= seen {
            state = self.nudged.wait(state);
        }
        state.counts.nudges
    }

    /// What it has seen.
    #[must_use]
    pub fn counts(&self) -> Counts {
        self.state.lock().counts
    }

    /// Let `ns` pass on its clock.
    pub fn advance(&self, ns: u64) {
        let mut state = self.state.lock();
        state.now = state.now.saturating_add(ns);
    }

    /// The domains alive.
    #[must_use]
    pub fn domains(&self) -> usize {
        self.state.lock().domains.len()
    }

    /// The carves alive, every domain's together.
    #[must_use]
    pub fn carves(&self) -> usize {
        self.state.lock().carves().count()
    }

    /// `client` grants the driver a region of `len` bytes as `region` names it.
    pub fn share(&self, region: ClientRegion, len: usize) {
        let shared = Shared {
            memory: Arc::new(Mutex::new(vec![0; len.next_multiple_of(4)])),
            caches: Cached::zeroed(len),
            mapped: Vec::new(),
        };
        let name = (region.client, region.grant);
        self.state.lock().clients.insert(name, shared);
    }

    /// How many domains `region` is mapped into.
    #[must_use]
    pub fn mapped(&self, region: ClientRegion) -> usize {
        let state = self.state.lock();
        let shared = state.clients.get(&(region.client, region.grant));
        shared.map_or(0, |shared| shared.mapped.len())
    }

    /// Read `out.len()` bytes at `at` of `region` as the processes that map it
    /// do; nothing where they are not all its.
    pub fn read_shared(&self, region: ClientRegion, at: usize, out: &mut [u8]) {
        let state = self.state.lock();
        let shared = state.clients.get(&(region.client, region.grant));
        let end = at.saturating_add(out.len());
        if let Some(seen) = shared.and_then(|shared| shared.caches.bytes().get(at..end)) {
            out.copy_from_slice(seen);
        }
    }

    /// Write `bytes` at `at` of `region` as a process that maps it does: into
    /// its caches, for the GPU to read once they are settled.
    pub fn write_shared(&self, region: ClientRegion, at: usize, bytes: &[u8]) {
        let mut state = self.state.lock();
        let shared = state.clients.get_mut(&(region.client, region.grant));
        let span = at..at.saturating_add(bytes.len());
        if let Some(cached) = shared.and_then(|shared| shared.caches.bytes_mut(span)) {
            cached.copy_from_slice(bytes);
        }
    }

    /// Settle `len` bytes at `at` of `region`, whole lines of them, as its client
    /// does once it wrote them for the GPU to read, or the work that wrote them
    /// has completed: whether they are all its. Lines of them the TMU wrote that
    /// no clean has written back, or that work in hand writes, are recorded, as
    /// the client would read what was there before.
    #[must_use]
    pub fn settle(&self, region: ClientRegion, at: usize, len: usize) -> bool {
        let mut state = self.state.lock();
        let name = (region.client, region.grant);
        let Some(shared) = state.clients.get(&name) else {
            return false;
        };
        for (domain, base) in shared.mapped.clone() {
            if state.dirty((domain, base), at, len) {
                state.breach(Breach::Uncleaned);
            }
            let lines = lines(domain, base, at, len);
            if state.beside.cpu((*lines.start(), *lines.end()), false) {
                state.breach(Breach::Beside);
            }
        }
        let Some(shared) = state.clients.get_mut(&name) else {
            return false;
        };
        let end = at.saturating_add(len);
        let all = end <= shared.caches.bytes().len();
        if all {
            shared.caches.settle(&mut shared.memory.lock(), at..end);
        }
        all
    }

    /// The bytes of the carves alive, every domain's together.
    #[must_use]
    pub fn carved_bytes(&self) -> usize {
        self.state.lock().carved_bytes()
    }

    /// The carves alive the GPU only reads, every domain's together.
    #[must_use]
    pub fn read_only_carves(&self) -> usize {
        self.state
            .lock()
            .carves()
            .filter(|(_, carved)| carved.access == DmaAccess::Read)
            .count()
    }

    /// The device addresses of the carves alive, every domain's together.
    #[must_use]
    pub fn carved_at(&self) -> Vec<u32> {
        self.state
            .lock()
            .carves()
            .filter_map(|(at, _)| u32::try_from(at).ok())
            .collect()
    }

    /// Whether the GPU's interrupt line is raised: an interrupt it raised
    /// that its mask lets through, which a GPU held raises none of.
    #[must_use]
    pub fn raised(&self) -> bool {
        let state = self.state.lock();
        !state.held && state.reg(regs::CTL_INT_STS) & !state.reg(regs::CTL_INT_MSK_SET) != 0
    }

    /// Run what a late GPU was given, one queue of it where it has an order of
    /// its own, and land the interrupts it raised, answering whether any did.
    #[allow(
        clippy::must_use_candidate,
        reason = "called to land them; whether any landed is the caller's to ask"
    )]
    pub fn deliver(&self) -> bool {
        let drawn = {
            let mut state = self.state.lock();
            state.order.is_some().then(|| state.next_run())
        };
        match drawn {
            Some(queue) => self.deliver_from(queue.as_slice()),
            None => self.deliver_from(&QUEUES),
        }
    }

    /// [`Self::deliver`] of what `queues` alone were given, in that order.
    #[allow(
        clippy::must_use_candidate,
        reason = "called to land them; whether any landed is the caller's to ask"
    )]
    pub fn deliver_from(&self, queues: &[Queue]) -> bool {
        self.state.lock().deliver(queues)
    }

    /// The frames binned and not yet rendered.
    #[must_use]
    pub fn unrendered(&self) -> usize {
        self.state.lock().binned.len()
    }

    /// The queues a late GPU was given work on and has not run.
    #[must_use]
    pub fn waiting_queues(&self) -> Vec<Queue> {
        self.state.lock().waiting_queues().collect()
    }

    /// Raise `bits`, as a GPU answering what it was never given does.
    pub fn raise_stray(&self, bits: u32) {
        self.state.lock().land(bits);
    }

    /// Have `reg` read `value`, as state the GPU keeps of its own does, until
    /// a reset or, in the core, the driver's next write to it.
    pub fn set_register(&self, reg: Reg, value: u32) {
        let mut state = self.state.lock();
        match reg.window {
            Window::Hub => state.hub.insert(reg.offset, value),
            Window::Core => state.core.insert(reg.offset, value),
        };
    }

    /// What `reg` holds: what was set, or the driver last wrote to the core.
    #[must_use]
    pub fn register(&self, reg: Reg) -> u32 {
        self.state.lock().reg(reg)
    }

    /// Whether the engine has the GPU's served interrupts open and every
    /// other closed.
    #[must_use]
    pub fn masks_served_alone(&self) -> bool {
        let masked = self.state.lock().reg(regs::CTL_INT_MSK_SET);
        let others = regs::INT_ALL & !regs::INT_SERVED;
        masked & regs::INT_SERVED == 0 && masked & others == others
    }
}

impl State {
    fn breach(&mut self, breach: Breach) {
        self.breaches.push(breach);
    }

    /// Take what `domain` holds at `address` from it, which stops a GPU still
    /// running work there.
    fn take_back(&mut self, domain: u64, address: u32) {
        if self.current == Current::Domain(domain) && self.running() {
            self.breach(Breach::BusyRelease);
        }
        if let Some(domain) = self.domains.get_mut(&domain) {
            domain.carves.remove(&u64::from(address));
        }
    }

    /// The carves alive and where each lies, every domain's together and no
    /// client's own memory among them.
    fn carves(&self) -> impl Iterator<Item = (u64, &Carved)> {
        let held = self.domains.values().flat_map(|domain| &domain.carves);
        held.filter(|(_, carved)| !carved.client)
            .map(|(&at, carved)| (at, carved))
    }

    fn carved_bytes(&self) -> usize {
        self.carves()
            .map(|(_, carved)| carved.bytes.lock().len())
            .sum()
    }

    fn reg(&self, reg: Reg) -> u32 {
        let window = match reg.window {
            Window::Hub => &self.hub,
            Window::Core => &self.core,
        };
        window.get(&reg.offset).copied().unwrap_or(0)
    }

    /// Where the current domain holds `len` bytes at `address`, all in one
    /// carve.
    fn reach(&self, address: u32, len: u64) -> Option<Reached> {
        let Current::Domain(domain) = self.current else {
            return None;
        };
        let held = self.domains.get(&domain)?;
        let (&base, carved) = held.carves.range(..=u64::from(address)).next_back()?;
        let at = usize::try_from(u64::from(address) - base).ok()?;
        let end = at.checked_add(usize::try_from(len).ok()?)?;
        (end <= carved.bytes.lock().len()).then(|| Reached {
            domain,
            base,
            bytes: Arc::clone(&carved.bytes),
            access: carved.access,
            at,
        })
    }

    /// Whether `len` bytes from byte `at` of what is `reached` hold lines the
    /// TMU wrote that no clean has written back.
    fn dirtied(&self, reached: &Reached, at: usize, len: usize) -> bool {
        self.dirty((reached.domain, reached.base), at, len)
    }

    /// [`Self::dirtied`] of the carve of `domain` at `base`.
    fn dirty(&self, (domain, base): (u64, u64), at: usize, len: usize) -> bool {
        !self.tmu_dirty.is_empty()
            && self
                .tmu_dirty
                .range(lines(domain, base, at, len))
                .next()
                .is_some()
    }

    /// Note that what runs reaches `len` bytes from byte `at` of what is
    /// `reached`, `written` or read.
    fn note(&mut self, reached: &Reached, (at, len): (usize, usize), written: bool) {
        let lines = lines(reached.domain, reached.base, at, len);
        self.beside
            .note(self.runs, (*lines.start(), *lines.end()), written);
    }

    /// Note `len` bytes `reached` past the L2T — by the control list executor,
    /// the binner or the tile buffer — `written` or read, and record where they
    /// hold lines the TMU wrote that no clean has written back.
    fn past_l2t(&mut self, reached: &Reached, len: u64, written: bool) {
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        if self.dirtied(reached, reached.at, len) {
            self.breach(Breach::Uncleaned);
        }
        self.note(reached, (reached.at, len), written);
    }

    /// Whether the current domain holds `len` bytes at `address`, which the
    /// binner writes past the L2T.
    fn bins_into(&mut self, address: u32, len: u64) -> bool {
        let Some(reached) = self.reach(address, len) else {
            return false;
        };
        self.past_l2t(&reached, len, true);
        true
    }

    /// The `len` bytes at `address` the control list executor reads.
    fn bytes_at(&mut self, address: Address, len: u64) -> Result<Vec<u8>, Breach> {
        let reached = self.reach(address, len).ok_or(Breach::Unreached)?;
        self.past_l2t(&reached, len, false);
        let bytes = reached.bytes.lock();
        let len = usize::try_from(len).map_err(|_| Breach::Unreached)?;
        Ok(bytes[reached.at..reached.at + len].to_vec())
    }

    /// Whether the current domain holds what the list executor fetches past a
    /// list ending at `end`.
    fn holds_prefetch(&self, end: Address) -> bool {
        self.reach(end, LIST_PREFETCH_BYTES as u64).is_some()
    }

    /// The packets of the list from `start` to `end`.
    fn packets(&mut self, start: Address, end: Address) -> Result<Vec<Packet>, Breach> {
        let len = end.checked_sub(start).ok_or(Breach::List)?;
        let bytes = self.bytes_at(start, len.into())?;
        if !self.holds_prefetch(end) {
            return Err(Breach::Unreached);
        }
        cl::decode_list(&bytes).map_err(|_| Breach::List)
    }

    /// A job is about to start: the caches must be fresh, a context's domain
    /// current and the clock asked to work.
    fn kick(&mut self) {
        if self.caches.invalidated != L2T | SLICES {
            self.breach(Breach::StaleCaches);
        }
        if !matches!(self.current, Current::Domain(_)) {
            self.breach(Breach::NoDomain);
        }
        if self.clock != Asked::Work {
            self.breach(Breach::Unpaced);
        }
        self.caches.clean = Clean::Dirty;
    }

    /// The TMU's combiner takes `line`, letting the oldest it holds past its room
    /// go on to the L2T.
    fn combined(&mut self, line: (u64, u64)) {
        if self.combining.back() != Some(&line) {
            self.combining.retain(|held| *held != line);
            self.combining.push_back(line);
            if self.combining.len() > COMBINED_LINES {
                self.combining.pop_front();
            }
        }
    }

    /// Refuse a change to the clocks, where one is to be.
    fn paced(&mut self) -> Result<(), DriverError> {
        if self.knobs.refuse_paces > 0 {
            self.knobs.refuse_paces -= 1;
            return Err(DriverError::DeviceFault);
        }
        Ok(())
    }

    /// Whether what the GPU is given waits to be run.
    const fn late(&self) -> bool {
        self.knobs.late || self.order.is_some()
    }

    /// The queues a late GPU was given work on and has not run.
    fn waiting_queues(&self) -> impl Iterator<Item = Queue> + '_ {
        QUEUES
            .into_iter()
            .filter(|&queue| self.queued[queue as usize].is_some())
    }

    /// Run what a late GPU was given on `queues`, in that order, and land the
    /// interrupts it raised, answering whether any did.
    fn deliver(&mut self, queues: &[Queue]) -> bool {
        for &queue in queues {
            if let Some(job) = self.queued[queue as usize].take() {
                self.execute(&job);
            }
        }
        let pending = core::mem::take(&mut self.pending);
        self.land(pending);
        pending != 0
    }

    /// The queue a GPU of an order of its own runs next, where it was given
    /// work on any.
    fn next_run(&mut self) -> Option<Queue> {
        let waiting = self.waiting_queues().count();
        let word = self.order.as_mut()?.next_u64();
        let at = word.checked_rem(waiting as u64)?;
        self.waiting_queues().nth(usize::try_from(at).ok()?)
    }

    /// The driver looks at what the GPU raised, which one of an order of its own
    /// has every other time run a queue more by.
    fn looked_at(&mut self) {
        self.counts.looks += 1;
        let looks = core::mem::take(&mut self.knobs.runs_at_look);
        self.knobs.runs_at_look = looks.saturating_sub(1);
        if looks == 1 {
            self.deliver(&QUEUES);
        }
        let runs = self
            .order
            .as_mut()
            .is_some_and(|order| order.next_u64() & 1 != 0);
        if runs {
            if let Some(queue) = self.next_run() {
                self.deliver(&[queue]);
            }
        }
    }

    /// The CPU wrote `lines` of memory, past whatever answer waits for the driver.
    fn written(&mut self, lines: (Line, Line)) {
        self.counts.writes += 1;
        for unseen in &mut self.caches.unseen {
            unseen.push(lines);
        }
        if self.reg(regs::CTL_INT_STS) & regs::INT_SERVED == 0 && self.waiting.is_none() {
            self.unanswered = 0;
        } else {
            self.unanswered += 1;
            self.counts.unanswered = self.counts.unanswered.max(self.unanswered);
        }
    }

    /// Raise `bits` as a job's answer, late where the GPU is.
    fn raise(&mut self, bits: u32) {
        if self.late() {
            self.pending |= bits;
        } else {
            self.land(bits);
        }
    }

    fn land(&mut self, bits: u32) {
        let status = self.reg(regs::CTL_INT_STS) | bits;
        self.core.insert(regs::CTL_INT_STS.offset, status);
    }

    /// The driver flushes, drops or cleans the L2T cache as `value` says.
    fn tidy_l2t(&mut self, value: u32) {
        if value & regs::L2TCACTL_TMUWCF != 0 {
            self.combining.clear();
            if self.caches.clean == Clean::Dirty {
                self.caches.clean = Clean::Combined;
            }
        }
        if value & regs::L2TCACTL_L2TFLS == 0 {
            return;
        }
        match value & !regs::L2TCACTL_L2TFLS & !regs::L2TCACTL_TMUWCF {
            // Its dirty lines are written back before it drops them, all but
            // what has yet to reach it.
            regs::L2TCACTL_FLUSH => {
                self.tmu_dirty.retain(|line| self.combining.contains(line));
                self.caches.invalidate(L2T);
            }
            L2TCACTL_CLEAR => {
                if !self.tmu_dirty.is_empty() {
                    self.breach(Breach::Discarded);
                    self.tmu_dirty.clear();
                }
                self.caches.invalidate(L2T);
            }
            regs::L2TCACTL_CLEAN if self.caches.clean == Clean::Combined => {
                self.caches.clean = Clean::Done;
                self.tmu_dirty.clear();
            }
            _ => {}
        }
    }

    /// A job is kicked, then given to `queue`.
    fn start(&mut self, queue: Queue, kicked: fn(&mut Self) -> Kicked) {
        self.kick();
        if queue == Queue::Binner && self.beside.holds(Queue::Renderer) {
            self.counts.beside += 1;
        }
        self.beside.give(queue, self.caches.unseen.concat());
        self.give(kicked);
    }

    /// The GPU is given work: run at once, or by a late GPU once delivered.
    /// With its traffic stopped the GPU reads nothing and answers nothing.
    fn give(&mut self, kicked: fn(&mut Self) -> Kicked) {
        if self.knobs.stop_switches {
            return;
        }
        self.hung |= self.knobs.hang;
        let job = kicked(self);
        if !self.late() {
            self.execute(&job);
        } else if self.queued[job.queue() as usize].replace(job).is_some() {
            self.breach(Breach::Requeued);
        }
    }

    /// Whether the GPU's traffic flows: work a late GPU has not run, a
    /// binning waiting for its overflow pool, or a job hung.
    fn running(&self) -> bool {
        self.queued.iter().any(Option::is_some) || self.waiting.is_some() || self.hung
    }

    /// Run `job`, reading memory as it now stands, and hold what it reached to
    /// what is in hand beside it.
    fn execute(&mut self, job: &Kicked) {
        let queue = job.queue();
        self.runs = queue;
        // A clean since it was given wrote back nothing of what it writes.
        self.caches.clean = Clean::Dirty;
        match *job {
            Kicked::Bin { list, tile } => self.bin_list(list, tile),
            Kicked::Resume { pool, bytes } => self.overflow(pool, bytes),
            Kicked::Render { list } => self.render_list(list),
            Kicked::Compute(config) => self.compute(config),
        }
        let waits = queue == Queue::Binner && self.waiting.is_some();
        let Met { beside, stale } = self.beside.run(queue, !waits);
        for (met, breach) in [(beside, Breach::Beside), (stale, Breach::StaleCaches)] {
            if met {
                self.breach(breach);
            }
        }
    }

    /// Render the list between `start` and `end` over what the binning it names
    /// the tiles' lists of wrote.
    fn render_list(&mut self, (start, end): (Address, Address)) {
        let frame = self.packets(start, end).and_then(|packets| {
            let lists = packets.iter().find_map(|packet| match *packet {
                Packet::TileListBase(TileListBase(lists)) => Some(lists),
                _ => None,
            });
            let binned = lists.and_then(|lists| self.binned.remove(&lists));
            let binned = binned.ok_or(Breach::Unbinned)?;
            for &(at, len) in &binned.lists {
                if let Some(reached) = self.reach(at, len.into()) {
                    self.past_l2t(&reached, len.into(), false);
                }
            }
            Ok((self.frame(&packets, &binned)?, binned))
        });
        match frame {
            Ok((frame, binned)) => {
                self.run(&frame, &binned);
                self.counts.frames += 1;
            }
            Err(breach) => self.breach(breach),
        }
        if !self.knobs.hang {
            self.raise(regs::INT_FRDONE);
        }
    }

    /// The compute job `config` states, its program and uniforms read from
    /// memory as its threads reach them.
    fn compute(&mut self, config: [u32; 7]) {
        match csd_job(config) {
            Some(job) => {
                self.counts.dispatches += 1;
                let mut qpus = Qpus {
                    state: self,
                    tile: None,
                };
                if let Err(fault) = model::run_job(&mut qpus, &job) {
                    self.breach(Breach::Qpu(fault));
                }
            }
            None => self.breach(Breach::Dispatch),
        }
        if !self.knobs.hang {
            self.raise(regs::INT_CSDDONE);
        }
    }
}

/// The lines, by domain and number, that `len` bytes from byte `at` of the
/// carve of `domain` at `base` lie in.
fn lines(domain: u64, base: u64, at: usize, len: usize) -> RangeInclusive<(u64, u64)> {
    let line = |at: usize| (base + at as u64) / u64::from(LINE_BYTES);
    (domain, line(at))..=(domain, line(at.saturating_add(len.saturating_sub(1))))
}

/// The job the dispatcher's queued configuration `config` states, or `None`
/// where its words are out of step, a count is none or offset, or floats do
/// not propagate NaNs.
fn csd_job(config: [u32; 7]) -> Option<Job> {
    let [x, y, z, packed, batches, program, uniforms] = config;
    let count = |word: u32| (word != 0 && word.trailing_zeros() >= 16).then_some(word >> 16);
    let counts = [count(x)?, count(y)?, count(z)?];
    let size = match packed & 0xff {
        0 => 256,
        size => size,
    };
    // One a supergroup, whatever would fit: a program keeping them apart.
    let packing = Packing::of(size, packed >> 8 & 0xf == 1)?;
    let workgroups = counts.iter().map(|&n| u64::from(n)).product();
    let program = ProgramWord::of(program)?;
    let consistent =
        packed == packing.config() && u64::from(batches) + 1 == packing.batches(workgroups);
    consistent.then_some(Job {
        program,
        uniforms,
        packing,
        counts,
    })
}

/// What the QPUs reach: through the current domain the TMU's accesses, and the
/// program and uniforms the caches fetch; and the tile, where they render one.
struct Qpus<'a> {
    state: &'a mut State,
    tile: Option<&'a Tile>,
}

impl Qpus<'_> {
    /// Where `len` bytes at `address`, to be `written` or read, lie, recorded
    /// where no carve holds them all.
    fn reached(&mut self, address: u32, len: usize, written: bool) -> Option<Reached> {
        let reached = self.state.reach(address, len as u64);
        match &reached {
            // Nothing read there is used, so any work may reach it beside any.
            Some(reached) if reached.is_discarded() => {}
            Some(reached) => self.state.note(reached, (reached.at, len), written),
            None => self.state.breach(Breach::Unreached),
        }
        reached
    }

    /// Where the word read at `address` lies, recorded where no carve holds it.
    fn word(&mut self, address: u32) -> Option<Reached> {
        if !address.is_multiple_of(4) {
            return None;
        }
        self.reached(address, 4, false)
    }
}

impl Reach for Qpus<'_> {
    fn tile(&self, target: u8, pixel: (u32, u32), sample: Option<u8>) -> Option<[u32; 4]> {
        self.tile?.read(target.into(), pixel, sample)
    }

    fn load(&mut self, address: u32) -> Option<u32> {
        let reached = self.word(address)?;
        let bytes = reached.bytes.lock();
        let word = bytes.get(reached.at..)?.as_chunks::<4>().0.first()?;
        Some(u32::from_le_bytes(*word))
    }

    fn store(&mut self, address: u32, word: u32) -> Option<()> {
        if !address.is_multiple_of(4) {
            return None;
        }
        self.store_bytes(address, &word.to_le_bytes())
    }

    fn load_bytes(&mut self, address: u32, out: &mut [u8]) -> Option<()> {
        let reached = self.reached(address, out.len(), false)?;
        let bytes = reached.bytes.lock();
        out.copy_from_slice(bytes.get(reached.at..reached.at + out.len())?);
        Some(())
    }

    fn store_bytes(&mut self, address: u32, written: &[u8]) -> Option<()> {
        let reached = self.reached(address, written.len(), true)?;
        if reached.read_only() {
            // The MMU aborts the write, and the job runs on.
            self.state.breach(Breach::ReadOnly);
            return Some(());
        }
        reached
            .bytes
            .lock()
            .get_mut(reached.at..reached.at + written.len())?
            .copy_from_slice(written);
        let lines = lines(reached.domain, reached.base, reached.at, written.len());
        for line in lines.start().1..=lines.end().1 {
            self.state.tmu_dirty.insert((reached.domain, line));
            self.state.combined((reached.domain, line));
        }
        Some(())
    }
}

/// A domain of the model's.
#[derive(Debug)]
pub struct ModelDomain(u64);

/// A carve of the model's.
pub struct ModelCarve {
    domain: u64,
    address: u32,
    bytes: Arc<Mutex<Vec<u8>>>,
    state: Weak<Mutex<State>>,
}

impl ModelCarve {
    /// Record a CPU access of the `len` bytes at `offset`, `written` or read,
    /// where they lie in the carve: holding lines the TMU wrote that no clean has
    /// written back, or that work in hand reaches with either writing. The
    /// model's state is looked at before the carve's bytes are held.
    fn touched(&self, offset: usize, len: usize, written: bool) {
        let end = offset.checked_add(len);
        if len == 0 || end.is_none_or(|end| end > self.len()) {
            return;
        }
        if let Some(state) = self.state.upgrade() {
            let mut state = state.lock();
            let base = u64::from(self.address);
            if state.dirty((self.domain, base), offset, len) {
                state.breach(Breach::Uncleaned);
            }
            let lines = lines(self.domain, base, offset, len);
            let lines = (*lines.start(), *lines.end());
            if state.beside.cpu(lines, written) {
                state.breach(Breach::Beside);
            }
            if written {
                state.written(lines);
            }
        }
    }
}

impl Carve for ModelCarve {
    fn address(&self) -> u32 {
        self.address
    }

    fn len(&self) -> usize {
        self.bytes.lock().len()
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), DriverError> {
        self.touched(offset, bytes.len(), true);
        let mut held = self.bytes.lock();
        let end = offset
            .checked_add(bytes.len())
            .ok_or(DriverError::OutOfRange)?;
        held.get_mut(offset..end)
            .ok_or(DriverError::OutOfRange)?
            .copy_from_slice(bytes);
        Ok(())
    }

    fn zero(&self, offset: usize, len: usize) -> Result<(), DriverError> {
        self.touched(offset, len, true);
        let mut held = self.bytes.lock();
        let end = offset.checked_add(len).ok_or(DriverError::OutOfRange)?;
        held.get_mut(offset..end)
            .ok_or(DriverError::OutOfRange)?
            .fill(0);
        Ok(())
    }

    fn write_words(
        &self,
        words: impl IntoIterator<Item = (usize, u32)>,
    ) -> Result<(), DriverError> {
        let words: Vec<(usize, u32)> = words.into_iter().collect();
        for &(offset, _) in &words {
            self.touched(offset, 4, true);
        }
        let mut held = self.bytes.lock();
        for (offset, word) in words {
            let end = offset.checked_add(4).ok_or(DriverError::OutOfRange)?;
            held.get_mut(offset..end)
                .ok_or(DriverError::OutOfRange)?
                .copy_from_slice(&word.to_le_bytes());
        }
        Ok(())
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), DriverError> {
        self.touched(offset, out.len(), false);
        let held = self.bytes.lock();
        let end = offset
            .checked_add(out.len())
            .ok_or(DriverError::OutOfRange)?;
        out.copy_from_slice(held.get(offset..end).ok_or(DriverError::OutOfRange)?);
        Ok(())
    }
}

impl Drop for ModelCarve {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            state.lock().take_back(self.domain, self.address);
        }
    }
}

/// A client's own memory mapped into a domain.
pub struct ModelClient {
    domain: u64,
    address: u32,
    region: (ProcId, u64),
    state: Weak<Mutex<State>>,
}

impl Client for ModelClient {
    fn address(&self) -> u32 {
        self.address
    }
}

impl Drop for ModelClient {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            let mut state = state.lock();
            state.take_back(self.domain, self.address);
            let lay = (self.domain, u64::from(self.address));
            if let Some(shared) = state.clients.get_mut(&self.region) {
                shared.mapped.retain(|&at| at != lay);
            }
        }
    }
}

/// The model's register windows.
pub struct ModelWindows {
    generation: u32,
    state: Arc<Mutex<State>>,
}

impl core::fmt::Debug for ModelWindows {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ModelWindows")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl ModelWindows {
    fn live(&self, state: &mut State) -> Result<(), DriverError> {
        if state.windows == Some(self.generation) {
            Ok(())
        } else {
            state.breach(Breach::Unmapped);
            Err(DriverError::DeviceFault)
        }
    }
}

impl Windows for ModelWindows {
    fn read(&self, reg: Reg) -> Result<u32, DriverError> {
        let mut state = self.state.lock();
        self.live(&mut state)?;
        if reg == regs::CTL_INT_STS {
            state.looked_at();
        }
        Ok(match (reg.window, reg) {
            (Window::Hub, regs::HUB_IDENT1) => IDENT1,
            (Window::Core, regs::CTL_IDENT1) if state.knobs.qpuless => QPULESS_IDENT1,
            (Window::Core, regs::CTL_IDENT1) => CORE_IDENT1,
            (Window::Core, regs::CTL_L2TCACTL) if state.knobs.stuck_cache => {
                regs::L2TCACTL_L2TFLS | regs::L2TCACTL_TMUWCF
            }
            (Window::Core, regs::CTL_L2TCACTL) => 0,
            _ => state.reg(reg),
        })
    }

    fn write(&mut self, reg: Reg, value: u32) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        self.live(&mut state)?;
        if state.refuse_write {
            state.refuse_write = false;
            return Err(DriverError::DeviceFault);
        }
        if reg.window == Window::Hub {
            return Ok(());
        }
        match reg {
            regs::CTL_INT_CLR => {
                let raised = state.reg(regs::CTL_INT_STS);
                for queue in QUEUES {
                    if raised & value & queue.ends_with() != 0 {
                        state.beside.take(queue);
                        state.caches.invalidated = 0;
                    }
                }
                state.core.insert(regs::CTL_INT_STS.offset, raised & !value);
            }
            regs::CTL_INT_MSK_SET => {
                let masked = state.reg(regs::CTL_INT_MSK_SET) | value;
                state.core.insert(regs::CTL_INT_MSK_SET.offset, masked);
            }
            regs::CTL_INT_MSK_CLR => {
                let masked = state.reg(regs::CTL_INT_MSK_SET) & !value;
                state.core.insert(regs::CTL_INT_MSK_SET.offset, masked);
            }
            regs::CTL_L2TCACTL => state.tidy_l2t(value),
            regs::CTL_SLCACTL => {
                if value == regs::SLCACTL_ALL {
                    state.caches.invalidate(SLICES);
                }
            }
            regs::PCTR_CLR => {
                for (at, counter) in regs::PCTR.iter().enumerate() {
                    if (value >> at) & 1 != 0 {
                        state.core.insert(counter.offset, 0);
                    }
                }
            }
            regs::PCTR_OVERFLOW => {
                let wrapped = state.reg(regs::PCTR_OVERFLOW) & !value;
                state.core.insert(regs::PCTR_OVERFLOW.offset, wrapped);
            }
            regs::CLE_CT0QEA => {
                state.core.insert(reg.offset, value);
                state.start(Queue::Binner, Kicked::bin);
            }
            regs::CLE_CT1QEA => {
                state.core.insert(reg.offset, value);
                state.start(Queue::Renderer, Kicked::render);
            }
            regs::PTB_BPOS => {
                state.core.insert(reg.offset, value);
                // A pool of none only takes back the one a binning before had.
                if value != 0 && state.waiting.is_some() {
                    if state.beside.resume(Queue::Binner) {
                        state.breach(Breach::Beside);
                    }
                    state.give(Kicked::resume);
                }
            }
            first if first == regs::CSD_QUEUED_CFG[0] => {
                state.core.insert(reg.offset, value);
                state.start(Queue::Dispatcher, Kicked::compute);
            }
            _ => {
                state.core.insert(reg.offset, value);
            }
        }
        Ok(())
    }
}

/// The model's compile workers: the driver's own service, in process, each
/// one started counted.
pub struct ModelCompiler {
    state: Arc<Mutex<State>>,
}

impl ServiceFactory for ModelCompiler {
    type Service = CompileService;

    fn build(&mut self) -> CompileService {
        self.state.lock().counts.compiles += 1;
        CompileService
    }
}

impl Platform for Model {
    type Domain = ModelDomain;
    type Carve = ModelCarve;
    type Client = ModelClient;
    type Windows = ModelWindows;
    type Launcher = LoopbackLauncher<ModelCompiler>;
    type Sink = DiscardSink;

    /// Reaching only what was asked in whole pages, the least the kernel
    /// gives, so no test leans on more; a reach past the GPU's addresses is
    /// refused as the driver's error.
    fn domain(&self, reach: u64) -> Result<(ModelDomain, u64), DriverError> {
        let reach = reach & !(PAGE - 1);
        if !(2 * PAGE..=DEVICE_ADDRESSES).contains(&reach) {
            return Err(DriverError::OutOfRange);
        }
        let mut state = self.state.lock();
        let id = state.next_domain;
        state.next_domain += 1;
        state.counts.domains += 1;
        state.domains.insert(
            id,
            DomainState {
                reach,
                carves: BTreeMap::new(),
            },
        );
        // A table entry of four bytes a page, and the page its faults reach.
        Ok((ModelDomain(id), reach / 1024 + PAGE))
    }

    fn end_domain(&self, domain: &ModelDomain) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        if state.knobs.revoked {
            state.domains.remove(&domain.0);
            return Err(DriverError::NotFound);
        }
        let holding = state
            .domains
            .get(&domain.0)
            .is_some_and(|held| !held.carves.is_empty());
        if state.current == Current::Domain(domain.0) || holding {
            // The kernel refuses the current domain of a GPU it holds, or
            // whose windows are given back, and that is no breach.
            if holding || state.windows.is_some() {
                state.breach(Breach::EndRefused);
            }
            return Err(DriverError::Busy);
        }
        if !state.domains.contains_key(&domain.0) {
            return Err(DriverError::NotFound);
        }
        if state.knobs.fault_ends > 0 {
            state.knobs.fault_ends -= 1;
            return Err(DriverError::DeviceFault);
        }
        state.domains.remove(&domain.0);
        Ok(())
    }

    fn scarce(&self) -> bool {
        self.state.lock().knobs.scarce
    }

    fn carve(
        &self,
        domain: &ModelDomain,
        len: usize,
        access: DmaAccess,
    ) -> Result<ModelCarve, DriverError> {
        let mut state = self.state.lock();
        if state.knobs.refuse_carves > 0 {
            if state.knobs.carves_first == 0 {
                state.knobs.refuse_carves -= 1;
                return Err(DriverError::OutOfMemory);
            }
            state.knobs.carves_first -= 1;
        }
        let most = state.knobs.most_carved;
        if most.is_some_and(|most| state.carved_bytes().saturating_add(len) > most) {
            return Err(DriverError::OutOfMemory);
        }
        let held = state
            .domains
            .get_mut(&domain.0)
            .ok_or(DriverError::NotFound)?;
        // The kernel maps whole pages: a word holding a last byte is reached
        // whole, and nothing past it that a page's end would hide.
        let bytes = Arc::new(Mutex::new(vec![0u8; len.next_multiple_of(4)]));
        let address = held.hold(len, &bytes, (access, false))?;
        state.counts.carves += 1;
        Ok(ModelCarve {
            domain: domain.0,
            address,
            bytes,
            state: Arc::downgrade(&self.state),
        })
    }

    fn map_client(
        &self,
        domain: &ModelDomain,
        region: ClientRegion,
        len: usize,
    ) -> Result<ModelClient, DriverError> {
        let mut state = self.state.lock();
        if let Some(refused) = state.knobs.refuse_clients {
            return Err(refused);
        }
        let State {
            domains, clients, ..
        } = &mut *state;
        let region = (region.client, region.grant);
        let shared = clients.get_mut(&region).ok_or(DriverError::NotFound)?;
        let pages = |bytes: usize| bytes.div_ceil(PAGE_SIZE);
        if pages(shared.caches.bytes().len()) != pages(len) {
            return Err(DriverError::LengthOutOfRange);
        }
        let held = domains.get_mut(&domain.0).ok_or(DriverError::NotFound)?;
        let address = held.hold(len, &shared.memory, (DmaAccess::ReadWrite, true))?;
        shared.mapped.push((domain.0, u64::from(address)));
        Ok(ModelClient {
            domain: domain.0,
            address,
            region,
            state: Arc::downgrade(&self.state),
        })
    }

    fn select(&self, domain: Option<&ModelDomain>) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        if state.knobs.revoked {
            return Err(DriverError::NotFound);
        }
        if let Some(refused) = state.knobs.refuse_switches {
            return Err(refused);
        }
        if state.knobs.stop_switches {
            return Err(DriverError::DeviceFault);
        }
        let to = domain.map_or(Current::Grant, |domain| Current::Domain(domain.0));
        if matches!(state.current, Current::Domain(_))
            && state.current != to
            && state.caches.clean != Clean::Done
        {
            state.breach(Breach::DirtySwitch);
        }
        state.current = to;
        state.counts.selects += 1;
        Ok(())
    }

    fn reset(&self, windows: Option<ModelWindows>) -> Result<ModelWindows, Refused<ModelWindows>> {
        let mut state = self.state.lock();
        let refused = |reason| Refused {
            reason,
            reset: false,
            kept: None,
        };
        if let Some(windows) = windows {
            if state.knobs.keep_windows > 0 {
                state.knobs.keep_windows -= 1;
                return Err(Refused {
                    reason: DriverError::Busy,
                    reset: false,
                    kept: Some(windows),
                });
            }
            if windows.live(&mut state).is_err() {
                return Err(refused(DriverError::NotFound));
            }
            state.windows = None;
        }
        if state.windows.is_some() {
            state.breach(Breach::WindowsKept);
            return Err(refused(DriverError::Busy));
        }
        if state.clock == Asked::Never {
            state.breach(Breach::Unclocked);
        }
        if state.knobs.refuse_holds > 0 {
            state.knobs.refuse_holds -= 1;
            return Err(refused(DriverError::OutOfMemory));
        }
        // However the GPU comes back, the kernel releases its streams: none
        // current, none stopped, and a job queued behind the hold never runs.
        state.held = true;
        state.current = Current::None;
        state.queued = Default::default();
        state.beside.clear();
        state.hung = false;
        state.knobs.stop_switches = false;
        if state.knobs.refuse_resets > 0 {
            state.knobs.refuse_resets -= 1;
            return Err(refused(DriverError::DeviceFault));
        }
        state.held = false;
        state.generation += 1;
        state.windows = Some(state.generation);
        if state.knobs.refuse_settles > 0 {
            state.knobs.refuse_settles -= 1;
            state.refuse_write = true;
        }
        state.core.clear();
        state.hub.clear();
        state.pending = 0;
        state.binned.clear();
        state.waiting = None;
        state.caches = Caches::default();
        state.tmu_dirty.clear();
        state.combining.clear();
        state.knobs.hang = false;
        state.counts.resets += 1;
        Ok(ModelWindows {
            generation: state.generation,
            state: Arc::clone(&self.state),
        })
    }

    fn clocks(&self) -> Clocks {
        let state = self.state.lock();
        let max_hz = state.knobs.most_hz.unwrap_or(MOST_HZ);
        let hz = match state.clock {
            Asked::Work => max_hz,
            _ => max_hz / 2,
        };
        let rate = Some(ClockRate { hz, max_hz });
        Clocks {
            own: rate,
            memory: rate,
        }
    }

    fn work(&self) -> Result<Rates, DriverError> {
        let mut state = self.state.lock();
        state.clock = Asked::Work;
        state.paced()?;
        state.counts.raises += 1;
        let hz = state.knobs.most_hz.unwrap_or(MOST_HZ);
        Ok(Rates {
            own_hz: hz,
            memory_hz: Some(hz),
        })
    }

    fn rest(&self) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        if state.clock == Asked::Work {
            state.clock = Asked::Rest;
        }
        state.paced()?;
        state.counts.rests += 1;
        Ok(())
    }

    fn pause(&self, ns: u64) {
        let mut state = self.state.lock();
        state.now = state.now.saturating_add(ns);
        state.counts.pauses += 1;
    }

    fn nudge(&self) {
        let mut state = self.state.lock();
        state.counts.nudges += 1;
        state.counts.idle_nudges += u32::from(!state.beside.holds(Queue::Renderer));
        drop(state);
        self.nudged.notify_all();
    }

    fn now_ns(&self) -> u64 {
        let mut state = self.state.lock();
        state.now += 1;
        state.now
    }

    fn compile_sandbox(&self) -> ParserSandbox<LoopbackLauncher<ModelCompiler>, DiscardSink> {
        let compiler = ModelCompiler {
            state: Arc::clone(&self.state),
        };
        ParserSandbox::new(LoopbackLauncher::new(compiler), DiscardSink)
    }
}

#[cfg(test)]
#[path = "gpu_model_tests.rs"]
mod tests;
