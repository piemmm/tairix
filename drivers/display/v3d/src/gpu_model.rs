//! A model of the V3D for the driver's tests, standing in for the GPU behind
//! the [`Platform`] seam: the kernel's domains, carves, switch and reset, the
//! registers the engine drives, and the control list executor running the
//! lists a transfer's frames are made of — the binner writing every tile's
//! list, the renderer loading, clearing and storing raster tiles through a
//! tile buffer, and the interrupts each raises.
//!
//! It holds the driver to the rules the hardware and the kernel set: caches
//! invalidated before every job and cleaned before a context is switched away
//! from, a rendering list only over the frame its binning wrote, no register
//! touched while the GPU is held, no reset asked for with windows kept or
//! before the clock was first asked to work, no domain ended while holding
//! memory or current on a running GPU, no job started without the clock asked
//! to work. A breach is recorded as a [`Breach`] and the job still answered,
//! so a test fails on its record rather than hanging. What the model holds of
//! the 4.2 is read from Mesa and the GPL-2.0+ `v3d` driver, so the Pi, not
//! the model, is the oracle.

use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::memory::PAGE_SIZE;
use tairix_abi::DriverError;
use tairix_rt::sync::Mutex;

use crate::backend::DEVICE_ADDRESSES;
use crate::cl::{self, Bpp, ImageFormat, MemoryFormat, Packet, TileBuffer, Transfer};
use crate::frame::{Tiling, CHUNK_BYTES, INITIAL_BLOCK, TEXEL_BYTES};
use crate::platform::{Carve, Platform, Refused, Windows};
use crate::regs::{self, Reg, Window};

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
    /// A domain ended while holding memory, or current on a running GPU.
    EndRefused,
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
    /// every job started hangs, until a reset.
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
    /// Each interrupt lands only once [`Model::deliver`] lets it, as one a
    /// job raises in its own time.
    pub late: bool,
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
}

/// Which domain the GPU reaches memory through.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Current {
    None,
    Grant,
    Domain(u64),
}

/// A carve as its domain holds it: its bytes, and the block of device
/// addresses it takes.
struct Carved {
    bytes: Arc<Mutex<Vec<u8>>>,
    block: u64,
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
    /// Interrupts raised late, still to land.
    pending: u32,
    caches: Caches,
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
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

/// The hub identity a V3D 4.2 of one core states.
pub const IDENT1: u32 = 0x0000_0124;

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
                pending: 0,
                caches: Caches::default(),
                binned: None,
                waiting: None,
                clock: Asked::Never,
                now: 0,
            })),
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

    /// Let the interrupts a late GPU raised land, answering whether any did.
    #[allow(
        clippy::must_use_candidate,
        reason = "called to land them; whether any landed is the caller's to ask"
    )]
    pub fn deliver(&self) -> bool {
        let mut state = self.state.lock();
        let pending = core::mem::take(&mut state.pending);
        state.land(pending);
        pending != 0
    }

    /// Raise `bits`, as a GPU answering what it was never given does.
    pub fn raise_stray(&self, bits: u32) {
        self.state.lock().land(bits);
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
        self.core.get(&reg.offset).copied().unwrap_or(0)
    }

    fn current_domain(&self) -> Option<&DomainState> {
        match self.current {
            Current::Domain(id) => self.domains.get(&id),
            Current::None | Current::Grant => None,
        }
    }

    /// The bytes at `address` of the current domain: the carve holding
    /// `len` of them there, and where they start in it.
    fn reach(&self, address: u32, len: u64) -> Option<(Arc<Mutex<Vec<u8>>>, usize)> {
        let domain = self.current_domain()?;
        let (&start, carved) = domain.carves.range(..=u64::from(address)).next_back()?;
        let at = usize::try_from(u64::from(address) - start).ok()?;
        let end = at.checked_add(usize::try_from(len).ok()?)?;
        (end <= carved.bytes.lock().len()).then(|| (Arc::clone(&carved.bytes), at))
    }

    /// `len` bytes at `address`, or `None` where no carve holds them all.
    fn read_bytes(&mut self, address: Option<u32>, len: u64) -> Option<Vec<u8>> {
        let Some((bytes, at)) = address.and_then(|address| self.reach(address, len)) else {
            self.breach(Breach::Unreached);
            return None;
        };
        let len = usize::try_from(len).ok()?;
        let bytes = bytes.lock();
        Some(bytes[at..at + len].to_vec())
    }

    /// Write `words` at `address`, or record that no carve holds them all.
    fn write_words(&mut self, address: Option<u32>, words: &[u32]) {
        let len = (words.len() * TEXEL_BYTES as usize) as u64;
        let Some((bytes, at)) = address.and_then(|address| self.reach(address, len)) else {
            self.breach(Breach::Unreached);
            return;
        };
        let mut bytes = bytes.lock();
        for (texel, word) in bytes[at..].as_chunks_mut::<4>().0.iter_mut().zip(words) {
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

    fn bin(&mut self) {
        self.kick();
        // With its traffic stopped the binner reads nothing and answers
        // nothing.
        if self.knobs.stop_switches {
            return;
        }
        let (start, end) = (self.reg(regs::CLE_CT0QBA), self.reg(regs::CLE_CT0QEA));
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
        let tile_alloc = self.reg(regs::CLE_CT0QMA);
        let tile_state = self.reg(regs::CLE_CT0QTS);
        let tile_memory = self.reg(regs::CLE_CT0QMS) >= tiling.tile_alloc_bytes()
            && self
                .reach(tile_alloc, u64::from(tiling.tile_alloc_bytes()))
                .is_some()
            && tile_state & regs::QTS_ENABLE != 0
            && self
                .reach(
                    tile_state & !regs::QTS_ENABLE,
                    u64::from(tiling.tile_state_bytes()),
                )
                .is_some();
        if !tile_memory {
            self.breach(Breach::TileMemory);
        }
        let binned = Binned { tile_alloc, tiling };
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

    /// The binner was given its overflow pool.
    fn overflow(&mut self, bytes: u32) {
        let Some(waiting) = self.waiting else {
            return;
        };
        if bytes == 0 {
            return;
        }
        let pool = self.reg(regs::PTB_BPOA);
        if bytes < CHUNK_BYTES || self.reach(pool, u64::from(bytes)).is_none() {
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

    fn render(&mut self) {
        self.kick();
        if self.knobs.stop_switches {
            return;
        }
        let (start, end) = (self.reg(regs::CLE_CT1QBA), self.reg(regs::CLE_CT1QEA));
        let binned = self.binned.take();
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

impl Carve for ModelCarve {
    fn address(&self) -> u32 {
        self.address
    }

    fn len(&self) -> usize {
        self.bytes.lock().len()
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), DriverError> {
        let mut held = self.bytes.lock();
        let end = offset
            .checked_add(bytes.len())
            .ok_or(DriverError::OutOfRange)?;
        held.get_mut(offset..end)
            .ok_or(DriverError::OutOfRange)?
            .copy_from_slice(bytes);
        Ok(())
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), DriverError> {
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
            if let Some(domain) = state.lock().domains.get_mut(&self.domain) {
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
            (Window::Core, regs::CTL_L2TCACTL) if state.knobs.stuck_cache => {
                regs::L2TCACTL_L2TFLS | regs::L2TCACTL_TMUWCF
            }
            (Window::Core, regs::CTL_L2TCACTL) | (Window::Hub, _) => 0,
            (Window::Core, _) => state.reg(reg),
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
                        regs::L2TCACTL_FLUSH => state.caches.invalidated |= L2T,
                        regs::L2TCACTL_CLEAN if state.caches.clean == Clean::Combined => {
                            state.caches.clean = Clean::Done;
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
            regs::CLE_CT0QEA => {
                state.core.insert(reg.offset, value);
                state.bin();
            }
            regs::CLE_CT1QEA => {
                state.core.insert(reg.offset, value);
                state.render();
            }
            regs::PTB_BPOS => {
                state.core.insert(reg.offset, value);
                state.overflow(value);
            }
            _ => {
                state.core.insert(reg.offset, value);
            }
        }
        Ok(())
    }
}

impl Platform for Model {
    type Domain = ModelDomain;
    type Carve = ModelCarve;
    type Windows = ModelWindows;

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

    fn carve(&self, domain: &ModelDomain, len: usize) -> Result<ModelCarve, DriverError> {
        let mut state = self.state.lock();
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
            },
        );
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
        // current, none stopped.
        state.held = true;
        state.current = Current::None;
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
        state.pending = 0;
        state.binned = None;
        state.waiting = None;
        state.caches = Caches::default();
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
    }

    fn now_ns(&self) -> u64 {
        let mut state = self.state.lock();
        state.now += 1;
        state.now
    }
}

#[cfg(test)]
#[path = "gpu_model_tests.rs"]
mod tests;
