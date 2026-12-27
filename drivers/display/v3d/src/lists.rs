//! The two lists every frame runs, whatever it renders: a transfer's texels
//! or a pass's draws. The binning list opens and closes round what the frame
//! draws, which writes every tile a list of its own; the rendering list
//! states what the tile buffer holds and is cleared to, names the supertiles
//! the frame's area meets, and has each of their tiles run one list more: its
//! buffers loaded, its own list run, its buffers stored.
//!
//! The order is Mesa's drivers' (MIT), whose first two tiles store nothing.

use tairix_gpu::Rect;
use tairix_inline::ArrayVec;

use crate::cl::{
    Address, Binning, ClearPart, DepthDirection, DepthType, GenericTileList, InitialBlockSize,
    ListWriter, Load, Packet, RenderConfig, Rendering, Store, SupertileCoordinates, Supertiles,
    TargetFormat, TileContents, TileListBase, Transfer, Unencodable, MAX_TARGETS,
    MOVE_PACKET_BYTES, RENDER_CONFIG_PACKET_BYTES, SUPERTILE_PACKET_BYTES,
};
use crate::frame::{Tiling, INITIAL_BLOCK, LIST_BLOCK, MAX_SUPERTILES};
use crate::info::LINE_BYTES;
use crate::platform::Carve;

/// A list as the executor is given it: its first byte and the byte past its
/// last, which starts it.
pub type Span = (Address, Address);

/// A frame's two lists.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Lists {
    /// The binning list.
    pub bin: Span,
    /// The rendering list.
    pub render: Span,
}

/// The most buffers of the tile a frame loads: each target's and the depth's.
pub const MAX_LOADS: usize = MAX_TARGETS + 1;

/// The most it stores: each target's twice, its samples averaged first, and
/// the depth's.
pub const MAX_STORES: usize = 2 * MAX_TARGETS + 1;

/// The bytes a binning list takes beside what its frame draws.
pub const BINNING_BYTES: usize = 32;

/// The most bytes a frame's other lists take: each packet's at its most, and
/// the starts' alignment.
pub const RENDERING_BYTES: usize = {
    let moves = (MAX_LOADS + MAX_STORES) * MOVE_PACKET_BYTES;
    let configured = (3 + 3 * MAX_TARGETS) * RENDER_CONFIG_PACKET_BYTES;
    let supertiles = MAX_SUPERTILES as usize * SUPERTILE_PACKET_BYTES;
    2 * LINE_BYTES as usize + moves + configured + supertiles + 128
};

/// What a clear leaves in a colour target.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Clear {
    /// Its pixel, as the tile buffer holds it.
    pub pixel: u128,
    /// What [`ClearPart::Last`] states of the image the target is stored to.
    pub padded_blocks: u32,
}

/// A frame as its lists state it.
#[derive(Clone, Debug)]
pub struct FrameLists {
    /// Its size and tiles.
    pub tiling: Tiling,
    /// What each tile holds.
    pub contents: TileContents,
    /// How each target is held.
    pub targets: [TargetFormat; MAX_TARGETS],
    /// What a clear leaves in each target it states one of.
    pub clears: [Option<Clear>; MAX_TARGETS],
    /// How depth is held.
    pub depth: DepthType,
    /// What a clear leaves in depth and stencil.
    pub depth_clear: (f32, u8),
    /// Whether every buffer is cleared before each tile, those it then loads
    /// among them.
    pub cleared: bool,
    /// The way the early depth buffer goes, where the frame has one.
    pub early: Option<DepthDirection>,
    /// The pixels its supertiles are named by.
    pub area: Rect,
    /// What each tile loads.
    pub loads: ArrayVec<Transfer, MAX_LOADS>,
    /// What each stores, in turn.
    pub stores: ArrayVec<Transfer, MAX_STORES>,
    /// Whether it draws anything.
    pub draws: bool,
}

/// What depth and stencil are cleared to where nothing says: as far as depth
/// goes, and nought.
pub const FARTHEST: (f32, u8) = (1.0, 0);

impl FrameLists {
    /// The lists of a frame tiled as `tiling` holding `contents`, its supertiles
    /// those `area` meets, which has no depth and clears, moves and draws nothing
    /// until told to.
    #[must_use]
    pub const fn new(tiling: Tiling, contents: TileContents, area: Rect) -> Self {
        Self {
            tiling,
            contents,
            targets: [TargetFormat::UNUSED; MAX_TARGETS],
            clears: [None; MAX_TARGETS],
            depth: DepthType::F32,
            depth_clear: FARTHEST,
            cleared: false,
            early: None,
            area,
            loads: ArrayVec::new(),
            stores: ArrayVec::new(),
            draws: false,
        }
    }

    /// Begin its binning list, answering its first byte: what it draws comes
    /// next.
    ///
    /// # Errors
    ///
    /// Why a packet has no encoding, [`Unencodable::Full`] among them.
    pub fn open_binning<C: Carve>(
        &self,
        list: &mut ListWriter<'_, C>,
    ) -> Result<Address, Unencodable> {
        let start = list.address()?;
        list.push(Packet::OneLayer)?;
        list.push(Binning {
            width: self.tiling.width,
            height: self.tiling.height,
            contents: self.contents,
            initial_block: INITIAL_BLOCK,
            block: LIST_BLOCK,
        })?;
        list.push(Packet::FlushVcdCache)?;
        list.push(Packet::StartTileBinning)?;
        Ok(start)
    }

    /// End its binning list, answering the byte past it.
    ///
    /// # Errors
    ///
    /// As [`Self::open_binning`].
    pub fn close_binning<C: Carve>(list: &mut ListWriter<'_, C>) -> Result<Address, Unencodable> {
        list.push(Packet::Flush)?;
        list.address()
    }

    /// Write the list its tiles run, then its rendering list, over tiles
    /// binned into the memory at `tile_alloc`: the rendering list.
    ///
    /// # Errors
    ///
    /// As [`Self::open_binning`].
    pub fn write_rendering<C: Carve>(
        &self,
        tile_alloc: Address,
        list: &mut ListWriter<'_, C>,
    ) -> Result<Span, Unencodable> {
        list.align(LINE_BYTES)?;
        let each = self.write_tile(list)?;
        list.align(LINE_BYTES)?;
        let start = list.address()?;
        self.configure(tile_alloc, list)?;
        // Two tiles storing nothing before any other (Broadcom's GFXH-1742),
        // the first clearing what every tile starts as.
        for clears in [self.cleared, false] {
            list.push(Packet::FirstTile)?;
            list.push(Packet::EndOfLoads)?;
            list.push(Store(None))?;
            if clears {
                list.push(Packet::ClearTileBuffers)?;
            }
            list.push(Packet::EndOfTile)?;
        }
        list.push(Packet::FlushVcdCache)?;
        list.push(GenericTileList {
            start: each.0,
            end: each.1,
        })?;
        for (column, row) in self.tiling.supertiles(self.area) {
            list.push(SupertileCoordinates {
                column: byte(column)?,
                row: byte(row)?,
            })?;
        }
        list.push(Packet::EndOfRendering)?;
        Ok((start, list.address()?))
    }

    /// The list every tile runs.
    fn write_tile<C: Carve>(&self, list: &mut ListWriter<'_, C>) -> Result<Span, Unencodable> {
        let start = list.address()?;
        list.push(Packet::ImplicitTile)?;
        for &load in &self.loads {
            list.push(Load(load))?;
        }
        list.push(Packet::EndOfLoads)?;
        if self.draws {
            list.push(Packet::TriangleList)?;
            list.push(Packet::FirstInstance)?;
        }
        list.push(Packet::BranchToImplicitTileList)?;
        for &store in &self.stores {
            list.push(Store(Some(store)))?;
        }
        // A tile stores something, if only nothing.
        if self.stores.is_empty() {
            list.push(Store(None))?;
        }
        // A tile nothing draws into leaves what it was cleared to.
        if self.draws && self.cleared {
            list.push(Packet::ClearTileBuffers)?;
        }
        list.push(Packet::EndOfTile)?;
        list.push(Packet::Return)?;
        Ok((start, list.address()?))
    }

    /// What the tile buffer holds of the frame, and how its tiles are grouped
    /// and where their lists lie.
    fn configure<C: Carve>(
        &self,
        tile_alloc: Address,
        list: &mut ListWriter<'_, C>,
    ) -> Result<(), Unencodable> {
        let tiling = &self.tiling;
        // The frame's own part comes before every other, and its depth's and
        // stencil's clear after them.
        list.push(RenderConfig::Frame(Rendering {
            width: short(tiling.width)?,
            height: short(tiling.height)?,
            contents: self.contents,
            early_depth: self.early,
            depth: self.depth,
        }))?;
        for ((target, clear), form) in (0u8..).zip(self.clears).zip(self.targets) {
            let Some(Clear {
                pixel,
                padded_blocks,
            }) = clear
            else {
                continue;
            };
            for part in ClearPart::of_pixel(pixel, form.bpp, padded_blocks) {
                list.push(RenderConfig::ColourClear { target, part })?;
            }
        }
        list.push(RenderConfig::Targets(self.targets))?;
        let (depth, stencil) = self.depth_clear;
        list.push(RenderConfig::DepthStencilClear { depth, stencil })?;
        list.push(InitialBlockSize(INITIAL_BLOCK))?;
        list.push(TileListBase(tile_alloc))?;
        list.push(Supertiles {
            width: short(tiling.supertile_width)?,
            height: short(tiling.supertile_height)?,
            frame_width: byte(tiling.supertiles_x)?,
            frame_height: byte(tiling.supertiles_y)?,
            frame_width_tiles: short(tiling.tiles_x)?,
            frame_height_tiles: short(tiling.tiles_y)?,
        })
    }
}

fn short(value: u32) -> Result<u16, Unencodable> {
    u16::try_from(value).map_err(|_| Unencodable::Range)
}

fn byte(value: u32) -> Result<u8, Unencodable> {
    u8::try_from(value).map_err(|_| Unencodable::Range)
}
