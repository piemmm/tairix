//! A model of the V3D for the driver's tests, standing in for the GPU behind
//! the [`Platform`] seam: the kernel's domains, carves, switch and reset, the
//! registers the engine drives, the control list executor running the lists
//! a transfer's frames are made of — the binner writing every tile's list,
//! the renderer loading, clearing and storing raster tiles through a tile
//! buffer — the compute shader dispatcher running a job's program from memory
//! on the QPU [`model`], the interrupts each raises, and the
//! compile workers, the driver's own service in process.
//!
//! It holds the driver to the rules the hardware and the kernel set: caches
//! invalidated before every job and cleaned before a context is switched away
//! from, what the TMU wrote cleaned before the CPU, the control list executor
//! or the tile buffer reaches it and never invalidated away, no TMU store to
//! memory the GPU only reads, a compute job configured consistently, a
//! rendering list only over the frame its binning wrote, no binning started
//! holding the overflow pool an earlier one was given, no job queued over one
//! its queue has not run, no register touched while the GPU is held, no reset
//! asked for with windows kept or before the clock was first asked to work,
//! no domain ended while holding memory or current on a running GPU, no carve
//! of the current domain let go while the GPU runs, no job started without
//! the clock asked to work.
//! A breach is recorded as a [`Breach`] and the job still answered, so a test
//! fails on its record rather than hanging. What the model holds of the 4.2
//! is read from Mesa and the GPL-2.0+ `v3d` driver, so the Pi, not the model,
//! is the oracle.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_abi::DriverError;
use tairix_log::DiscardSink;
use tairix_rt::sync::{Condvar, Mutex};
use tairix_sandbox::loopback::{LoopbackLauncher, ServiceFactory};
use tairix_sandbox::ParserSandbox;

use crate::backend::DEVICE_ADDRESSES;
use crate::cl::{self, Bpp, ImageFormat, MemoryFormat, Packet, TileBuffer, Transfer};
use crate::csd::{Packing, FOUR_THREADS, PROPAGATES_NANS, SINGLE_SEGMENT};
use crate::frame::{Tiling, CHUNK_BYTES, INITIAL_BLOCK, TEXEL_BYTES};
use crate::model::{self, Fault, Job, Reach};
use crate::platform::{Carve, Platform, Refused, Windows};
use crate::program::Threads;
use crate::regs::{self, Reg, Window};
use crate::service::CompileService;

/// A rule the driver broke, as the model saw it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Breach {
    /// A register touched while the GPU is held or through windows given
    /// back.
    Unmapped,
    /// A job started with the caches not invalidated since the last.
    StaleCaches,
    /// A context switched away from with the caches not cleaned since its
    /// last job.
    DirtySwitch,
    /// A list held a packet out of its place.
    List,
    /// A rendering list over no frame its binning wrote, or another.
    Unbinned,
    /// An access no carve of the current domain holds.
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
    /// A TMU store to memory the GPU only reads, which the MMU drops.
    ReadOnly,
    /// The L2T dropped while it held lines the TMU wrote, which are lost.
    Discarded,
    /// Memory the TMU wrote reached by the CPU, the control list executor or
    /// the tile buffer before the caches were cleaned.
    Uncleaned,
    /// A compute job's program did what the QPU model holds undefined.
    Qpu(Fault),
    /// A job queued before the one before it on its queue had run, which a
    /// driver running one job at a time never does.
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
    /// Each binning asks for its overflow pool this many times.
    pub out_of_memory: u8,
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
    /// This many changes to the clock are refused.
    pub refuse_paces: u8,
    /// This many ends are refused as the kernel refuses one whose domain its
    /// unit could not let go, the domain kept for a later end.
    pub fault_ends: u8,
    /// What the GPU is given runs, and its interrupt lands, only once
    /// [`Model::deliver`] lets it, reading memory as it then stands, as one
    /// running in its own time does.
    pub late: bool,
    /// The core states slices holding no QPUs.
    pub qpuless: bool,
    /// This many carves are refused, as the kernel refuses one it has no
    /// memory for.
    pub refuse_carves: u8,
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
    /// Overflow pools given.
    pub overflows: u32,
    /// Nudges.
    pub nudges: u32,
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
}

/// Which domain the GPU reaches memory through.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Current {
    None,
    Grant,
    Domain(u64),
}

/// A carve as its domain holds it: its bytes, the block of device addresses
/// it takes, and whether the GPU may write it.
struct Carved {
    bytes: Arc<Mutex<Vec<u8>>>,
    block: u64,
    access: DmaAccess,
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

struct DomainState {
    /// The end of its device addresses, its first page never handed out.
    reach: u64,
    carves: BTreeMap<u64, Carved>,
}

/// What a carve's block is a power of two of, and aligned to.
const PAGE: u64 = PAGE_SIZE as u64;

impl DomainState {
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

/// What a binning wrote: its tile lists' memory and its frame.
#[derive(Copy, Clone)]
struct Binned {
    tile_alloc: u32,
    tiling: Tiling,
}

/// A binning waiting for its overflow pool.
#[derive(Copy, Clone)]
struct Waiting {
    binned: Binned,
    asks: u8,
}

/// The queues a job waits in: the binner's, the renderer's and the
/// dispatcher's.
const QUEUES: usize = 3;

/// What the driver started the GPU on, with the registers it started it with:
/// a job, or a binning resumed with its overflow pool.
#[derive(Copy, Clone)]
enum Kicked {
    /// A binning: its list's bounds and the tile memory it was given.
    Bin { list: (u32, u32), tile: TileMemory },
    /// A binning waiting for its overflow pool, given `bytes` of it at `pool`.
    Resume { pool: u32, bytes: u32 },
    /// A rendering: its list's bounds and what the binning before it wrote.
    Render {
        list: (u32, u32),
        binned: Option<Binned>,
    },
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

    /// The rendering the renderer's registers state, over what the binning
    /// before it wrote.
    fn render(state: &mut State) -> Self {
        Self::Render {
            list: (state.reg(regs::CLE_CT1QBA), state.reg(regs::CLE_CT1QEA)),
            binned: state.binned.take(),
        }
    }

    /// The compute job the dispatcher's queued configuration states.
    fn compute(state: &mut State) -> Self {
        Self::Compute(regs::CSD_QUEUED_CFG.map(|reg| state.reg(reg)))
    }

    /// Which of the [`QUEUES`] the job waits in, in the order a late GPU
    /// runs them.
    const fn queue(&self) -> usize {
        match self {
            Self::Bin { .. } | Self::Resume { .. } => 0,
            Self::Render { .. } => 1,
            Self::Compute(_) => 2,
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

/// What the GPU's caches have been told since its last job: which of the
/// L2T and the slice caches were invalidated, and how far a clean has got.
#[derive(Copy, Clone, Default)]
struct Caches {
    invalidated: u8,
    clean: Clean,
}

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
    queued: [Option<Kicked>; QUEUES],
    /// A job was given while it hangs, and runs until a reset.
    hung: bool,
    caches: Caches,
    /// The carves, by domain and base, holding lines the TMU wrote that no
    /// clean has written back.
    tmu_dirty: BTreeSet<(u64, u64)>,
    binned: Option<Binned>,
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

/// The core identity a core of two slices of four QPUs states, as a Pi 4's
/// does.
pub const CORE_IDENT1: u32 = 0x0000_0420;

/// The core identity of two slices holding no QPUs.
const QPULESS_IDENT1: u32 = 0x0000_0020;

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
                next_domain: 1,
                current: Current::None,
                held: true,
                windows: None,
                refuse_write: false,
                generation: 0,
                core: BTreeMap::new(),
                hub: BTreeMap::new(),
                pending: 0,
                queued: [None; QUEUES],
                hung: false,
                caches: Caches::default(),
                tmu_dirty: BTreeSet::new(),
                binned: None,
                waiting: None,
                clock: Asked::Never,
                now: 0,
            })),
            nudged: Arc::new(Condvar::new()),
        }
    }

    /// Misbehave as `knobs` say.
    pub fn set(&self, knobs: Knobs) {
        self.state.lock().knobs = knobs;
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
        self.state
            .lock()
            .domains
            .values()
            .map(|domain| domain.carves.len())
            .sum()
    }

    /// The carves alive the GPU only reads, every domain's together.
    #[must_use]
    pub fn read_only_carves(&self) -> usize {
        self.state
            .lock()
            .domains
            .values()
            .flat_map(|domain| domain.carves.values())
            .filter(|carved| carved.access == DmaAccess::Read)
            .count()
    }

    /// The device addresses of the carves alive, every domain's together.
    #[must_use]
    pub fn carved_at(&self) -> Vec<u32> {
        self.state
            .lock()
            .domains
            .values()
            .flat_map(|domain| domain.carves.keys())
            .filter_map(|&at| u32::try_from(at).ok())
            .collect()
    }

    /// Whether the GPU's interrupt line is raised: an interrupt it raised
    /// that its mask lets through, which a GPU held raises none of.
    #[must_use]
    pub fn raised(&self) -> bool {
        let state = self.state.lock();
        !state.held && state.reg(regs::CTL_INT_STS) & !state.reg(regs::CTL_INT_MSK_SET) != 0
    }

    /// Run what a late GPU was given and land the interrupts it raised,
    /// answering whether any did.
    #[allow(
        clippy::must_use_candidate,
        reason = "called to land them; whether any landed is the caller's to ask"
    )]
    pub fn deliver(&self) -> bool {
        let mut state = self.state.lock();
        for job in core::mem::take(&mut state.queued).into_iter().flatten() {
            state.execute(job);
        }
        let pending = core::mem::take(&mut state.pending);
        state.land(pending);
        pending != 0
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

    /// Record that what is `reached` past the L2T — by the CPU, the control
    /// list executor or the tile buffer — holds lines the TMU wrote that no
    /// clean has written back.
    fn uncleaned(&mut self, reached: &Reached) {
        if self.tmu_dirty.contains(&(reached.domain, reached.base)) {
            self.breach(Breach::Uncleaned);
        }
    }

    /// Whether the current domain holds `len` bytes at `address`, which the
    /// binner reaches past the L2T.
    fn holds_past_l2t(&mut self, address: u32, len: u64) -> bool {
        let Some(reached) = self.reach(address, len) else {
            return false;
        };
        self.uncleaned(&reached);
        true
    }

    /// Where `len` bytes at `address` the control list executor or the tile
    /// buffer reaches lie, recorded where no carve holds them all.
    fn reach_past_l2t(&mut self, address: Option<u32>, len: u64) -> Option<Reached> {
        let Some(reached) = address.and_then(|address| self.reach(address, len)) else {
            self.breach(Breach::Unreached);
            return None;
        };
        self.uncleaned(&reached);
        Some(reached)
    }

    /// `len` bytes at `address`, or `None` where no carve holds them all.
    fn read_bytes(&mut self, address: Option<u32>, len: u64) -> Option<Vec<u8>> {
        let reached = self.reach_past_l2t(address, len)?;
        let end = reached.at.checked_add(usize::try_from(len).ok()?)?;
        let bytes = reached.bytes.lock();
        bytes.get(reached.at..end).map(<[u8]>::to_vec)
    }

    /// Write `words` at `address`, or record that no carve holds them all.
    fn write_words(&mut self, address: Option<u32>, words: &[u32]) {
        let len = (words.len() * TEXEL_BYTES as usize) as u64;
        let Some(reached) = self.reach_past_l2t(address, len) else {
            return;
        };
        let mut bytes = reached.bytes.lock();
        let Some(run) = bytes.get_mut(reached.at..) else {
            return;
        };
        for (texel, word) in run.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *texel = word.to_le_bytes();
        }
    }

    /// The packets of the list from `start` to `end`, or `None`, recorded.
    fn packets(&mut self, start: u32, end: u32) -> Option<Vec<Packet>> {
        let bytes = self.read_bytes(Some(start), u64::from(end.checked_sub(start)?))?;
        let mut packets = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let Ok((packet, len)) = cl::decode(&bytes[at..]) else {
                self.breach(Breach::List);
                return None;
            };
            packets.push(packet);
            at += len;
        }
        Some(packets)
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
        self.caches = Caches {
            invalidated: 0,
            clean: Clean::Dirty,
        };
    }

    /// Raise `bits` as a job's answer, late where the GPU is.
    fn raise(&mut self, bits: u32) {
        if self.knobs.late {
            self.pending |= bits;
        } else {
            self.land(bits);
        }
    }

    fn land(&mut self, bits: u32) {
        let status = self.reg(regs::CTL_INT_STS) | bits;
        self.core.insert(regs::CTL_INT_STS.offset, status);
    }

    /// A job is kicked, then given to the GPU.
    fn start(&mut self, kicked: fn(&mut Self) -> Kicked) {
        self.kick();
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
        if !self.knobs.late {
            self.execute(job);
        } else if self.queued[job.queue()].replace(job).is_some() {
            self.breach(Breach::Requeued);
        }
    }

    /// Whether the GPU's traffic flows: work a late GPU has not run, a
    /// binning waiting for its overflow pool, or a job hung.
    fn running(&self) -> bool {
        self.queued.iter().any(Option::is_some) || self.waiting.is_some() || self.hung
    }

    /// Run `job`, reading memory as it now stands.
    fn execute(&mut self, job: Kicked) {
        match job {
            Kicked::Bin { list, tile } => self.bin_list(list, tile),
            Kicked::Resume { pool, bytes } => self.overflow(pool, bytes),
            Kicked::Render { list, binned } => self.render_list(list, binned),
            Kicked::Compute(config) => self.compute(config),
        }
    }

    /// Bin the list between `start` and `end` into `tile`.
    fn bin_list(&mut self, (start, end): (u32, u32), tile: TileMemory) {
        if tile.held_pool != 0 {
            self.breach(Breach::StalePool);
        }
        let Some(packets) = self.packets(start, end) else {
            self.raise(regs::INT_FLDONE);
            return;
        };
        let binning = match packets.as_slice() {
            [Packet::Layers(1), Packet::Binning(binning), Packet::FlushVcdCache, Packet::StartTileBinning, Packet::Flush]
                if binning.targets == 1 && !binning.multisample && !binning.double_buffer =>
            {
                *binning
            }
            _ => {
                self.breach(Breach::List);
                self.raise(regs::INT_FLDONE);
                return;
            }
        };
        let Some(tiling) = Tiling::new(binning.width, binning.height, binning.bpp) else {
            self.breach(Breach::List);
            self.raise(regs::INT_FLDONE);
            return;
        };
        let tile_memory = tile.alloc_bytes >= tiling.tile_alloc_bytes()
            && self.holds_past_l2t(tile.alloc, u64::from(tiling.tile_alloc_bytes()))
            && tile.state & regs::QTS_ENABLE != 0
            && self.holds_past_l2t(
                tile.state & !regs::QTS_ENABLE,
                u64::from(tiling.tile_state_bytes()),
            );
        if !tile_memory {
            self.breach(Breach::TileMemory);
        }
        let binned = Binned {
            tile_alloc: tile.alloc,
            tiling,
        };
        if self.knobs.hang {
            return;
        }
        if self.knobs.out_of_memory > 0 {
            self.waiting = Some(Waiting { binned, asks: 1 });
            self.raise(regs::INT_OUTOMEM);
            return;
        }
        self.binned = Some(binned);
        self.raise(regs::INT_FLDONE);
    }

    /// The waiting binning resumes with `bytes` of overflow pool at `pool`.
    fn overflow(&mut self, pool: u32, bytes: u32) {
        let Some(waiting) = self.waiting else {
            return;
        };
        if bytes < CHUNK_BYTES || !self.holds_past_l2t(pool, u64::from(bytes)) {
            self.breach(Breach::TileMemory);
        }
        self.counts.overflows += 1;
        if waiting.asks < self.knobs.out_of_memory {
            self.waiting = Some(Waiting {
                asks: waiting.asks + 1,
                ..waiting
            });
            self.raise(regs::INT_OUTOMEM);
            return;
        }
        self.waiting = None;
        self.binned = Some(waiting.binned);
        self.raise(regs::INT_FLDONE);
    }

    /// Render the list between `start` and `end` over what `binned` holds.
    fn render_list(&mut self, (start, end): (u32, u32), binned: Option<Binned>) {
        if let Some(frame) = self
            .packets(start, end)
            .and_then(|packets| self.frame(&packets, binned))
        {
            self.run(&frame);
            self.counts.frames += 1;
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
                if let Err(fault) = model::run_job(&mut Qpus { state: self }, &job) {
                    self.breach(Breach::Qpu(fault));
                }
            }
            None => self.breach(Breach::Dispatch),
        }
        if !self.knobs.hang {
            self.raise(regs::INT_CSDDONE);
        }
    }

    /// The frame a rendering list's `packets` render over what its binning
    /// wrote, held to the order the executor runs them in.
    fn frame(&mut self, packets: &[Packet], binned: Option<Binned>) -> Option<Frame> {
        let parsed = binned
            .ok_or(Breach::Unbinned)
            .and_then(|binned| rendering(packets, binned).map(|parsed| (binned, parsed)));
        let (
            binned,
            Rendered {
                clear,
                tile_list: (start, end),
                supertiles,
            },
        ) = match parsed {
            Ok(parsed) => parsed,
            Err(breach) => {
                self.breach(breach);
                return None;
            }
        };
        let tile = self.packets(start, end)?;
        match tile_list(&tile, clear.is_some()) {
            Ok((load, store)) => Some(Frame {
                tiling: binned.tiling,
                supertiles,
                load,
                store,
                clear: clear.unwrap_or(0),
            }),
            Err(breach) => {
                self.breach(breach);
                None
            }
        }
    }

    /// Run every tile of `frame`, supertile by supertile, through a tile
    /// buffer the frame's clear leaves in every texel: each of a tile's rows
    /// loaded and stored as one run.
    fn run(&mut self, frame: &Frame) {
        let tiling = frame.tiling;
        let (tile_width, tile_height) = (tiling.tile_width, tiling.tile_height);
        let mut buffer = vec![frame.clear; tile_width as usize];
        let texel = |transfer: &Transfer, x: u32, y: u32| {
            y.checked_mul(transfer.stride)
                .and_then(|row| row.checked_add(x * TEXEL_BYTES))
                .and_then(|offset| transfer.address.checked_add(offset))
        };
        let span = |tile: u32, size: u32, image: u32| tile * size..((tile + 1) * size).min(image);
        for &(column, row) in &frame.supertiles {
            let tiles_x = column * tiling.supertile_width
                ..((column + 1) * tiling.supertile_width).min(tiling.tiles_x);
            let tiles_y = row * tiling.supertile_height
                ..((row + 1) * tiling.supertile_height).min(tiling.tiles_y);
            for ty in tiles_y {
                for tx in tiles_x.clone() {
                    let columns = span(tx, tile_width, tiling.width);
                    let run = &mut buffer[..(columns.end - columns.start) as usize];
                    for y in span(ty, tile_height, tiling.height) {
                        run.fill(frame.clear);
                        if let Some(load) = &frame.load {
                            let len = (run.len() * TEXEL_BYTES as usize) as u64;
                            if let Some(bytes) = self.read_bytes(texel(load, columns.start, y), len)
                            {
                                for (cell, word) in run.iter_mut().zip(bytes.as_chunks::<4>().0) {
                                    *cell = u32::from_le_bytes(*word);
                                }
                            }
                        }
                        self.write_words(texel(&frame.store, columns.start, y), run);
                    }
                }
            }
        }
    }
}

/// What a rendering list renders over `binned`: a fill's clear, where its
/// tile list lies and the supertiles it names, held to the order the
/// executor runs them in.
fn rendering(packets: &[Packet], binned: Binned) -> Result<Rendered, Breach> {
    let mut rest = packets.iter().copied();
    let mut next = || rest.next();
    let (Some(Packet::Rendering(rendering)), mut packet) = (next(), next()) else {
        return Err(Breach::List);
    };
    let mut clear = None;
    if let Some(Packet::ClearColour {
        target: 0,
        low,
        next: 0,
    }) = packet
    {
        clear = Some(low);
        packet = next();
    }
    let (
        Some(Packet::RenderTarget(target)),
        Some(Packet::DepthStencilClear { .. }),
        Some(Packet::InitialBlockSize {
            size,
            auto_chained: true,
        }),
        Some(Packet::TileListBase(base)),
        Some(Packet::Supertiles(supertiles)),
    ) = (packet, next(), next(), next(), next())
    else {
        return Err(Breach::List);
    };
    let tiling = binned.tiling;
    let agrees = u32::from(rendering.width) == tiling.width
        && u32::from(rendering.height) == tiling.height
        && rendering.targets == 1
        && rendering.bpp == Bpp::Bits32
        && target.bpp == Bpp::Bits32
        && target.kind == cl::InternalType::U8
        && u32::from(supertiles.width) == tiling.supertile_width
        && u32::from(supertiles.height) == tiling.supertile_height
        && u32::from(supertiles.frame_width) == tiling.supertiles_x
        && u32::from(supertiles.frame_height) == tiling.supertiles_y
        && u32::from(supertiles.frame_width_tiles) == tiling.tiles_x
        && u32::from(supertiles.frame_height_tiles) == tiling.tiles_y;
    if size != INITIAL_BLOCK {
        return Err(Breach::List);
    }
    if base != binned.tile_alloc || !agrees {
        return Err(Breach::Unbinned);
    }
    // Two tiles storing nothing, the first clearing a fill's tile buffer.
    for clears in [clear.is_some(), false] {
        let opening = [
            next() == Some(Packet::TileCoordinates { column: 0, row: 0 }),
            next() == Some(Packet::EndOfLoads),
            next() == Some(Packet::StoreNone),
            !clears
                || next()
                    == Some(Packet::ClearTileBuffers {
                        colour: true,
                        depth_stencil: true,
                    }),
            next() == Some(Packet::EndOfTile),
        ];
        if opening.contains(&false) {
            return Err(Breach::List);
        }
    }
    let (Some(Packet::FlushVcdCache), Some(Packet::GenericTileList { start, end })) =
        (next(), next())
    else {
        return Err(Breach::List);
    };
    let mut named = Vec::new();
    loop {
        match next() {
            Some(Packet::SupertileCoordinates { column, row }) => {
                named.push((u32::from(column), u32::from(row)));
            }
            Some(Packet::EndOfRendering) => break,
            _ => return Err(Breach::List),
        }
    }
    let mut wanted: Vec<_> = tiling.supertiles().collect();
    let mut given = named.clone();
    wanted.sort_unstable();
    given.sort_unstable();
    if next().is_some() || wanted != given {
        return Err(Breach::List);
    }
    Ok(Rendered {
        clear,
        tile_list: (start, end),
        supertiles: named,
    })
}

/// What a rendering list renders.
struct Rendered {
    clear: Option<u32>,
    tile_list: (u32, u32),
    supertiles: Vec<(u32, u32)>,
}

/// A tile list's load, where it has one, and its store, both of raster
/// texels: a copy's loads, a fill's does not.
fn tile_list(packets: &[Packet], fill: bool) -> Result<(Option<Transfer>, Transfer), Breach> {
    let (load, store) = match packets {
        [Packet::TileCoordinatesImplicit, Packet::Load(load), Packet::EndOfLoads, Packet::BranchToImplicitTileList, Packet::Store(store), Packet::EndOfTile, Packet::Return] => {
            (Some(*load), *store)
        }
        [Packet::TileCoordinatesImplicit, Packet::EndOfLoads, Packet::BranchToImplicitTileList, Packet::Store(store), Packet::EndOfTile, Packet::Return] => {
            (None, *store)
        }
        _ => return Err(Breach::List),
    };
    let raster = |transfer: &Transfer| {
        transfer.buffer == TileBuffer::Colour(0)
            && transfer.memory == MemoryFormat::Raster
            && transfer.format == ImageFormat::Rgba8Ui
            && transfer.decimate == cl::Decimate::SampleZero
    };
    if !raster(&store) || load.as_ref().is_some_and(|load| !raster(load)) || load.is_some() == fill
    {
        return Err(Breach::List);
    }
    Ok((load, store))
}

/// A rendering list's frame, as the model runs it.
struct Frame {
    tiling: Tiling,
    supertiles: Vec<(u32, u32)>,
    load: Option<Transfer>,
    store: Transfer,
    clear: u32,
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
    let packing = Packing::of(size)?;
    let workgroups = counts.iter().map(|&n| u64::from(n)).product();
    let consistent = packed == packing.config()
        && u64::from(batches) + 1 == packing.batches(workgroups)
        && program & PROPAGATES_NANS != 0;
    consistent.then_some(Job {
        code: program & !0x7,
        uniforms,
        threads: if program & FOUR_THREADS == 0 {
            Threads::Two
        } else {
            Threads::Four
        },
        single_segment: program & SINGLE_SEGMENT != 0,
        packing,
        counts,
    })
}

/// What the QPUs reach through the current domain: the TMU's accesses, and
/// the program and uniforms the caches fetch.
struct Qpus<'a> {
    state: &'a mut State,
}

impl Qpus<'_> {
    /// Where `len` bytes at `address` lie, recorded where no carve holds
    /// them all.
    fn reached(&mut self, address: u32, len: u64) -> Option<Reached> {
        let reached = self.state.reach(address, len);
        if reached.is_none() {
            self.state.breach(Breach::Unreached);
        }
        reached
    }

    /// Where the word at `address` lies, recorded where no carve holds it.
    fn word(&mut self, address: u32) -> Option<Reached> {
        if !address.is_multiple_of(4) {
            return None;
        }
        self.reached(address, 4)
    }
}

impl Reach for Qpus<'_> {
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
        let reached = self.reached(address, out.len() as u64)?;
        let bytes = reached.bytes.lock();
        out.copy_from_slice(bytes.get(reached.at..reached.at + out.len())?);
        Some(())
    }

    fn store_bytes(&mut self, address: u32, written: &[u8]) -> Option<()> {
        let reached = self.reached(address, written.len() as u64)?;
        if reached.access == DmaAccess::Read {
            // The MMU aborts the write, and the job runs on.
            self.state.breach(Breach::ReadOnly);
            return Some(());
        }
        reached
            .bytes
            .lock()
            .get_mut(reached.at..reached.at + written.len())?
            .copy_from_slice(written);
        self.state.tmu_dirty.insert((reached.domain, reached.base));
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
    /// Record a CPU access of lines the TMU wrote that no clean has written
    /// back, the model's state looked at before the carve's bytes are held.
    fn touched(&self) {
        if let Some(state) = self.state.upgrade() {
            let mut state = state.lock();
            if state
                .tmu_dirty
                .contains(&(self.domain, u64::from(self.address)))
            {
                state.breach(Breach::Uncleaned);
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
        self.touched();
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
        self.touched();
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
        self.touched();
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
        self.touched();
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
            let mut state = state.lock();
            if state.current == Current::Domain(self.domain) && state.running() {
                state.breach(Breach::BusyRelease);
            }
            if let Some(domain) = state.domains.get_mut(&self.domain) {
                domain.carves.remove(&u64::from(self.address));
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
                let status = state.reg(regs::CTL_INT_STS) & !value;
                state.core.insert(regs::CTL_INT_STS.offset, status);
            }
            regs::CTL_INT_MSK_SET => {
                let masked = state.reg(regs::CTL_INT_MSK_SET) | value;
                state.core.insert(regs::CTL_INT_MSK_SET.offset, masked);
            }
            regs::CTL_INT_MSK_CLR => {
                let masked = state.reg(regs::CTL_INT_MSK_SET) & !value;
                state.core.insert(regs::CTL_INT_MSK_SET.offset, masked);
            }
            regs::CTL_L2TCACTL => {
                if value & regs::L2TCACTL_TMUWCF != 0 && state.caches.clean == Clean::Dirty {
                    state.caches.clean = Clean::Combined;
                }
                if value & regs::L2TCACTL_L2TFLS != 0 {
                    match value & !regs::L2TCACTL_L2TFLS & !regs::L2TCACTL_TMUWCF {
                        regs::L2TCACTL_FLUSH => {
                            if !state.tmu_dirty.is_empty() {
                                state.breach(Breach::Discarded);
                                state.tmu_dirty.clear();
                            }
                            state.caches.invalidated |= L2T;
                        }
                        regs::L2TCACTL_CLEAN if state.caches.clean == Clean::Combined => {
                            state.caches.clean = Clean::Done;
                            state.tmu_dirty.clear();
                        }
                        _ => {}
                    }
                }
            }
            regs::CTL_SLCACTL => {
                if value == regs::SLCACTL_ALL {
                    state.caches.invalidated |= SLICES;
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
                state.start(Kicked::bin);
            }
            regs::CLE_CT1QEA => {
                state.core.insert(reg.offset, value);
                state.start(Kicked::render);
            }
            regs::PTB_BPOS => {
                state.core.insert(reg.offset, value);
                // A pool of none only takes back the one a binning before had.
                if value != 0 && state.waiting.is_some() {
                    state.give(Kicked::resume);
                }
            }
            first if first == regs::CSD_QUEUED_CFG[0] => {
                state.core.insert(reg.offset, value);
                state.start(Kicked::compute);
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

    fn carve(
        &self,
        domain: &ModelDomain,
        len: usize,
        access: DmaAccess,
    ) -> Result<ModelCarve, DriverError> {
        let mut state = self.state.lock();
        if state.knobs.refuse_carves > 0 {
            state.knobs.refuse_carves -= 1;
            return Err(DriverError::OutOfMemory);
        }
        let held = state
            .domains
            .get_mut(&domain.0)
            .ok_or(DriverError::NotFound)?;
        let block = (len as u64)
            .div_ceil(PAGE)
            .max(1)
            .checked_next_power_of_two()
            .and_then(|pages| pages.checked_mul(PAGE))
            .ok_or(DriverError::OutOfMemory)?;
        let at = held.place(block).ok_or(DriverError::OutOfMemory)?;
        let address = u32::try_from(at).map_err(|_| DriverError::OutOfMemory)?;
        let bytes = Arc::new(Mutex::new(vec![0u8; len]));
        held.carves.insert(
            at,
            Carved {
                bytes: Arc::clone(&bytes),
                block,
                access,
            },
        );
        state.counts.carves += 1;
        Ok(ModelCarve {
            domain: domain.0,
            address,
            bytes,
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
        state.queued = [None; QUEUES];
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
        state.binned = None;
        state.waiting = None;
        state.caches = Caches::default();
        state.tmu_dirty.clear();
        state.knobs.hang = false;
        state.counts.resets += 1;
        Ok(ModelWindows {
            generation: state.generation,
            state: Arc::clone(&self.state),
        })
    }

    fn pace(&self, working: bool) -> Result<(), DriverError> {
        let mut state = self.state.lock();
        state.clock = match (working, state.clock) {
            (true, _) => Asked::Work,
            (false, Asked::Never) => Asked::Never,
            (false, Asked::Work | Asked::Rest) => Asked::Rest,
        };
        if state.knobs.refuse_paces > 0 {
            state.knobs.refuse_paces -= 1;
            return Err(DriverError::DeviceFault);
        }
        if working {
            state.counts.raises += 1;
        } else {
            state.counts.rests += 1;
        }
        Ok(())
    }

    fn pause(&self, ns: u64) {
        let mut state = self.state.lock();
        state.now = state.now.saturating_add(ns);
        state.counts.pauses += 1;
    }

    fn nudge(&self) {
        self.state.lock().counts.nudges += 1;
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
