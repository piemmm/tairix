//! A frame as the model renders it: what its rendering list states, held to
//! the order the executor runs it in, the list each of its tiles runs, and
//! the tiles rendered over what the binner wrote.

use alloc::vec::Vec;

use super::bin::Binned;
use super::draw::Shaded;
use super::tile::{block_height, Tile};
use super::{Breach, State};
use crate::cl::{
    ClearPart, Decimate, DepthDirection, DepthType, GenericTileList, InitialBlockSize, Load,
    MemoryFormat, Packet, RenderConfig, Rendering, Store, SupertileCoordinates, TargetFormat,
    TileBuffer, TileContents, TileListBase, Transfer, MAX_TARGETS, PADDING_STATED,
};
use crate::frame::{Tiling, INITIAL_BLOCK};

/// A rendering list's frame, and the list its tiles run.
pub(super) struct Frame {
    pub(super) tiling: Tiling,
    pub(super) contents: TileContents,
    pub(super) targets: [TargetFormat; MAX_TARGETS],
    /// Each target's pixel once cleared, where the frame states one.
    pub(super) clears: [Option<u128>; MAX_TARGETS],
    pub(super) depth: DepthType,
    pub(super) depth_clear: (f32, u8),
    pub(super) early: Option<DepthDirection>,
    /// Whether the tile buffer is cleared before the first tile.
    opens: bool,
    supertiles: Vec<(u32, u32)>,
    each: EachTile,
}

/// The list every tile of a frame runs.
struct EachTile {
    loads: Vec<Transfer>,
    /// Whether what the binner assumes of its list's start is stated.
    binned: bool,
    stores: Vec<Transfer>,
    /// Whether the tile buffer is cleared once it is stored, for the next.
    clears: bool,
}

/// A run of packets being taken in turn.
struct Packets<'a>(&'a [Packet]);

impl Packets<'_> {
    fn next(&mut self) -> Option<Packet> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    /// Take the next where `taken` answers of it.
    fn when<T>(&mut self, taken: impl FnOnce(&Packet) -> Option<T>) -> Option<T> {
        let answer = taken(self.0.first()?)?;
        self.next();
        Some(answer)
    }

    /// Take `packet`, which must come next.
    fn expect(&mut self, packet: Packet) -> Result<(), Breach> {
        self.when(|next| (*next == packet).then_some(()))
            .ok_or(Breach::List)
    }

    fn done(&self) -> bool {
        self.0.is_empty()
    }

    /// The two tiles storing nothing a frame starts with (Broadcom's
    /// GFXH-1742): whether the first clears what every tile starts from.
    fn opening(&mut self) -> Result<bool, Breach> {
        let mut clears = false;
        for first in [true, false] {
            self.expect(Packet::FirstTile)?;
            self.expect(Packet::EndOfLoads)?;
            self.expect(Packet::Store(Store(None)))?;
            if first {
                clears = self.expect(Packet::ClearTileBuffers).is_ok();
            }
            self.expect(Packet::EndOfTile)?;
        }
        Ok(clears)
    }

    /// The supertiles of `tiling` named next: one or more, each once.
    fn supertiles(&mut self, tiling: &Tiling) -> Result<Vec<(u32, u32)>, Breach> {
        let mut named = Vec::new();
        while let Some(at) = self.when(|packet| match *packet {
            Packet::SupertileCoordinates(SupertileCoordinates { column, row }) => {
                Some((u32::from(column), u32::from(row)))
            }
            _ => None,
        }) {
            let within = at.0 < tiling.supertiles_x && at.1 < tiling.supertiles_y;
            if !within || named.contains(&at) {
                return Err(Breach::List);
            }
            named.push(at);
        }
        if named.is_empty() {
            return Err(Breach::List);
        }
        Ok(named)
    }
}

/// What the parts of a target's clear state so far.
#[derive(Copy, Clone, Default)]
struct Clear {
    /// How many of the pixel's bits the parts reach.
    reached: u32,
    pixel: u128,
    padded_blocks: u32,
}

impl Clear {
    fn take(&mut self, part: ClearPart) -> Result<(), Breach> {
        let (from, bits, to) = match part {
            ClearPart::First(pixel) => (0, u128::from(pixel), 56),
            ClearPart::Second(pixel) => (56, u128::from(pixel), 112),
            ClearPart::Last {
                pixel,
                padded_blocks,
            } => {
                self.padded_blocks = padded_blocks;
                (112, u128::from(pixel), 128)
            }
        };
        // Each part once and in order, the second alone left out between.
        if self.reached >= to || (from == 0) != (self.reached == 0) {
            return Err(Breach::List);
        }
        self.reached = to;
        self.pixel |= bits << from;
        Ok(())
    }

    /// The pixel of a target of `bits`, where the parts state it whole and
    /// nothing past it.
    fn pixel(&self, bits: u32) -> Result<u128, Breach> {
        let stated = self.reached >= bits.min(112) || self.reached == 56 && bits == 32;
        let past = bits < u128::BITS && self.pixel >> bits != 0;
        if stated && !past && (bits < u128::BITS || self.reached == u128::BITS) {
            Ok(self.pixel)
        } else {
            Err(Breach::List)
        }
    }
}

impl State {
    /// The frame the rendering list of `packets` renders over what its
    /// binning wrote.
    pub(super) fn frame(&mut self, packets: &[Packet], binned: &Binned) -> Result<Frame, Breach> {
        let list = packets.iter().find_map(|packet| match *packet {
            Packet::GenericTileList(list) => Some(list),
            _ => None,
        });
        let GenericTileList { start, end } = list.ok_or(Breach::List)?;
        let each = tile_list(&self.packets(start, end)?)?;
        rendering(packets, binned, each)
    }

    /// Render every tile `frame` names over what `binned` holds.
    pub(super) fn run(&mut self, frame: &Frame, binned: &Binned) {
        let mut tile = match Tile::new(frame) {
            Ok(tile) => tile,
            Err(breach) => {
                self.breach(breach);
                return;
            }
        };
        let mut draws = self.shaded(binned);
        if frame.early.is_none() && draws.iter().any(Shaded::uses_early_depth) {
            self.breach(Breach::EarlyDepth);
        }
        if frame.opens {
            tile.clear();
        }
        let tiling = &frame.tiling;
        for &(column, row) in &frame.supertiles {
            let within = |at: u32, size: u32, all: u32| at * size..((at + 1) * size).min(all);
            for ty in within(row, tiling.supertile_height, tiling.tiles_y) {
                for tx in within(column, tiling.supertile_width, tiling.tiles_x) {
                    tile.begin((tx * tiling.tile_width, ty * tiling.tile_height));
                    for load in &frame.each.loads {
                        tile.load(self, load);
                    }
                    tile.loaded();
                    for draw in &mut draws {
                        draw.paint(self, &mut tile);
                    }
                    for store in &frame.each.stores {
                        tile.store(self, store);
                    }
                    if frame.each.clears {
                        tile.clear();
                    }
                }
            }
        }
    }
}

/// The frame the rendering list of `packets` renders over what `binned`
/// holds, each of its tiles running `each`, held to the order the executor
/// runs its packets in.
fn rendering(packets: &[Packet], binned: &Binned, each: EachTile) -> Result<Frame, Breach> {
    let mut rest = Packets(packets);
    let Some(Packet::RenderConfig(RenderConfig::Frame(rendering))) = rest.next() else {
        return Err(Breach::List);
    };
    let mut clears = [None::<Clear>; MAX_TARGETS];
    while let Some((target, part)) = rest.when(|packet| match *packet {
        Packet::RenderConfig(RenderConfig::ColourClear { target, part }) => Some((target, part)),
        _ => None,
    }) {
        clears
            .get_mut(usize::from(target))
            .ok_or(Breach::List)?
            .get_or_insert_default()
            .take(part)?;
    }
    let (
        Some(Packet::RenderConfig(RenderConfig::Targets(targets))),
        Some(Packet::RenderConfig(RenderConfig::DepthStencilClear { depth, stencil })),
        Some(Packet::InitialBlockSize(InitialBlockSize(INITIAL_BLOCK))),
        Some(Packet::TileListBase(TileListBase(base))),
        Some(Packet::Supertiles(supertiles)),
    ) = (
        rest.next(),
        rest.next(),
        rest.next(),
        rest.next(),
        rest.next(),
    )
    else {
        return Err(Breach::List);
    };
    let tiling = binned.tiling;
    let agrees = [
        (u32::from(rendering.width), tiling.width),
        (u32::from(rendering.height), tiling.height),
        (u32::from(supertiles.width), tiling.supertile_width),
        (u32::from(supertiles.height), tiling.supertile_height),
        (u32::from(supertiles.frame_width), tiling.supertiles_x),
        (u32::from(supertiles.frame_height), tiling.supertiles_y),
        (u32::from(supertiles.frame_width_tiles), tiling.tiles_x),
        (u32::from(supertiles.frame_height_tiles), tiling.tiles_y),
        (base, binned.tile_alloc),
    ]
    .iter()
    .all(|(stated, binned)| stated == binned);
    if !agrees || rendering.contents != binned.contents {
        return Err(Breach::Unbinned);
    }
    let opens = rest.opening()?;
    rest.expect(Packet::FlushVcdCache)?;
    let Some(Packet::GenericTileList(_)) = rest.next() else {
        return Err(Breach::List);
    };
    let supertiles = rest.supertiles(&tiling)?;
    rest.expect(Packet::EndOfRendering)?;
    if !rest.done() {
        return Err(Breach::List);
    }
    let mut pixels = [None; MAX_TARGETS];
    for ((pixel, clear), form) in pixels.iter_mut().zip(&clears).zip(targets) {
        *pixel = clear
            .map(|clear| clear.pixel(form.bpp.bytes() * u8::BITS))
            .transpose()?;
    }
    let Rendering {
        contents,
        early_depth,
        depth: depth_type,
        ..
    } = rendering;
    let frame = Frame {
        tiling,
        contents,
        targets,
        clears: pixels,
        depth: depth_type,
        depth_clear: (depth, stencil),
        early: early_depth,
        opens,
        supertiles,
        each,
    };
    frame.check(&clears, !binned.draws.is_empty())?;
    Ok(frame)
}

/// The list every tile runs, of `packets`.
fn tile_list(packets: &[Packet]) -> Result<EachTile, Breach> {
    let mut rest = Packets(packets);
    rest.expect(Packet::ImplicitTile)?;
    let mut loads = Vec::new();
    while let Some(load) = rest.when(|packet| match *packet {
        Packet::Load(Load(load)) => Some(load),
        _ => None,
    }) {
        loads.push(load);
    }
    rest.expect(Packet::EndOfLoads)?;
    let binned = rest.expect(Packet::TriangleList).is_ok();
    if binned {
        rest.expect(Packet::FirstInstance)?;
    }
    rest.expect(Packet::BranchToImplicitTileList)?;
    let mut stores = Vec::new();
    while let Some(store) = rest.when(|packet| match *packet {
        Packet::Store(Store(Some(store))) => Some(store),
        _ => None,
    }) {
        stores.push(store);
    }
    // A tile stores something, if only nothing.
    if stores.is_empty() {
        rest.expect(Packet::Store(Store(None)))?;
    }
    let clears = rest.expect(Packet::ClearTileBuffers).is_ok();
    rest.expect(Packet::EndOfTile)?;
    rest.expect(Packet::Return)?;
    if !rest.done() {
        return Err(Breach::List);
    }
    Ok(EachTile {
        loads,
        binned,
        stores,
        clears,
    })
}

impl Frame {
    /// How many columns of pixels its supertiles span: what it moves of a row.
    pub(super) fn across(&self) -> u32 {
        let supertile = self.tiling.supertile_width * self.tiling.tile_width;
        let columns = self.supertiles.iter().map(|&(column, _)| column);
        let first = columns.clone().min().unwrap_or(0) * supertile;
        let end = columns.max().map_or(0, |last| (last + 1) * supertile);
        end.min(self.tiling.width).saturating_sub(first)
    }

    /// Refuse it where its targets are not what its tiles are sized for, it
    /// moves one buffer twice, states a clear's padding otherwise than its
    /// stores' or, where it `draws`, leaves what the binner assumes unstated;
    /// or where its early depth buffer would load wrong.
    fn check(&self, clears: &[Option<Clear>; MAX_TARGETS], draws: bool) -> Result<(), Breach> {
        let EachTile {
            loads,
            binned,
            stores,
            ..
        } = &self.each;
        let (held, past) = self
            .targets
            .split_at_checked(self.contents.targets.into())
            .ok_or(Breach::List)?;
        let widest = held.iter().map(|form| form.bpp).max();
        let twice = |moves: &[Transfer]| {
            let place = |at: &Transfer| (at.buffer, at.decimate == Decimate::Four);
            (1..moves.len()).any(|at| moves[..at].iter().any(|m| place(m) == place(&moves[at])))
        };
        if widest != Some(self.contents.bpp)
            || past.iter().any(|&form| form != TargetFormat::UNUSED)
            || twice(loads)
            || twice(stores)
            || (draws && !binned)
        {
            return Err(Breach::List);
        }
        for (target, clear) in (0u8..).zip(clears) {
            let Some(clear) = clear else {
                continue;
            };
            let stored = stores.iter().find(|store| {
                store.buffer == TileBuffer::Colour(target)
                    && store.decimate != Decimate::Four
                    && matches!(store.memory, MemoryFormat::Uif | MemoryFormat::UifXor)
            });
            let padding = match stored {
                Some(store) => {
                    let block = block_height(store).ok_or(Breach::List)?;
                    let implied = self.tiling.height.div_ceil(block);
                    let far = store.pitch.saturating_sub(implied) >= PADDING_STATED;
                    if far {
                        store.pitch
                    } else {
                        0
                    }
                }
                None => 0,
            };
            if clear.padded_blocks != padding {
                return Err(Breach::List);
            }
        }
        // Broadcom's GFXH-1918: depths loaded into the early depth buffer are
        // wrong where a side is odd or four samples are of 16 bits.
        let loads_depth = loads
            .iter()
            .any(|load| matches!(load.buffer, TileBuffer::Depth | TileBuffer::DepthStencil));
        let odd = !self.tiling.width.is_multiple_of(2) || !self.tiling.height.is_multiple_of(2);
        let narrow = self.depth == DepthType::D16 && self.contents.multisample;
        if self.early.is_some() && loads_depth && (odd || narrow) {
            return Err(Breach::EarlyDepth);
        }
        Ok(())
    }
}
