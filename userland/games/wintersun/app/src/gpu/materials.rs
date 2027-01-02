//! The grounds' tiles in a device's memory, a ground to a layer of one image and a mip
//! to a level, and what the sun lends each normal.
//!
//! A tile is made on the CPU, and none is waited for: each ground lies in its flat tone
//! from the start, and a level of it in its own texels from the frame after its tile
//! is made.

use alloc::vec::Vec;

use tairix_gpu::kit::{flat, level_copy, Kit, Picture, Staged};
use tairix_gpu::{
    Aspects, Buffer, BufferImageCopy, ClearValue, CommandBuffer, Error, Format, ImageDesc,
    ImageRange, ImageUsage, ImageView,
};
use tairix_util::mathf;
use tairix_wintersun_art::cache::{MaterialCache, TileKey};
use tairix_wintersun_art::material::{self, MaterialTile, Mip, Quality, MIP_LEVELS, TILE_SIDE};
use tairix_wintersun_world::blend::Kind as _;
use tairix_wintersun_world::ground::{Ground, GROUND_COUNT};

use crate::frame::Grounds;
use crate::light::{Atmosphere, Lighting, NORMAL_STEPS, UNSHADED};

/// What makes tiles for the engine: asked for one, it answers it, or `None` where it is
/// yet to be made, which it then sets about.
pub trait Tiles {
    /// A frame begins, its tiles made at `quality`.
    fn begin(&mut self, _quality: Quality) {}

    /// The tile of `key` at `quality`.
    fn tile(&mut self, quality: Quality, key: TileKey) -> Option<&MaterialTile>;
}

/// A tile made where it is asked for.
impl Tiles for MaterialCache {
    fn tile(&mut self, quality: Quality, key: TileKey) -> Option<&MaterialTile> {
        self.ensure(quality, key);
        self.peek(quality, &key)
    }
}

/// The most texels of tiles one frame carries to the device: a ground's every level and
/// some, so a view of many new grounds fills in over a few frames.
const FRAME_TEXELS: u32 = 2 * TILE_SIDE * TILE_SIDE;

/// The bytes of a tile's texel, and of a gain's.
const TILE_TEXEL: u32 = 4;
const TINT_TEXEL: u32 = 8;

/// The steps the sun's gains are laid out in either way.
#[allow(
    clippy::cast_possible_truncation,
    reason = "no more than a normal's byte tells apart"
)]
const STEPS: u32 = {
    assert!(NORMAL_STEPS <= 256);
    NORMAL_STEPS as u32
};

/// What both images are for.
const KEPT: ImageUsage = ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST);

/// The grounds' tiles, and the sun's gains.
#[allow(clippy::cast_possible_truncation, reason = "a handful of grounds")]
const TILES: ImageDesc = ImageDesc {
    mip_levels: MIP_LEVELS,
    array_layers: GROUND_COUNT as u32,
    usage: KEPT,
    ..flat((TILE_SIDE, TILE_SIDE), Format::Rgba8Unorm)
};
const TINTS: ImageDesc = ImageDesc {
    usage: KEPT,
    ..flat((STEPS, STEPS), Format::Rgba16Float)
};

/// The grounds' tiles, and the sun's gains.
#[derive(Debug)]
pub(super) struct Materials {
    tiles: Picture,
    tints: Picture,
    /// The quality of the tiles held, and which levels of each ground hold one.
    quality: Option<Quality>,
    held: [u8; GROUND_COUNT],
    /// What the gains held are of.
    lit: Option<Lighting>,
    /// What the frame being recorded carries here.
    copies: Vec<BufferImageCopy>,
    lights: Option<BufferImageCopy>,
}

const _: () = assert!(MIP_LEVELS <= u8::BITS, "a bit for each level");

impl Materials {
    /// Every ground in its flat tone: `commands` lay them.
    ///
    /// # Errors
    ///
    /// The device's refusal.
    pub(super) fn new(kit: &Kit, commands: &mut CommandBuffer) -> Result<Self, Error> {
        let tiles = kit.picture(&TILES)?;
        for ground in Ground::ALL {
            let flat = material::params(*ground).flat();
            let tone = [flat.r, flat.g, flat.b, flat.height].map(|code| f32::from(code) / 255.0);
            commands.clear_image(
                tiles.image(),
                ClearValue::Float(tone),
                &[ImageRange {
                    aspects: Aspects::COLOR,
                    base_level: 0,
                    levels: MIP_LEVELS,
                    base_layer: ground.id().into(),
                    layers: 1,
                }],
            )?;
        }
        Ok(Self {
            tiles,
            tints: kit.picture(&TINTS)?,
            quality: None,
            held: [0; GROUND_COUNT],
            lit: None,
            copies: Vec::new(),
            lights: None,
        })
    }

    /// Stage in `frame` what of `grounds`' tiles are not held and `source` has, as far as
    /// a frame carries, and the gains of `light` where others are held.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where they do not fit.
    pub(super) fn hold(
        &mut self,
        frame: &mut Staged,
        (grounds, source): (&Grounds, &mut dyn Tiles),
        light: &Atmosphere,
    ) -> Result<(), Error> {
        source.begin(grounds.quality());
        if self.quality != Some(grounds.quality()) {
            self.quality = Some(grounds.quality());
            self.held = [0; GROUND_COUNT];
        }
        let mut room = FRAME_TEXELS;
        for ground in grounds.drawn() {
            let held = &mut self.held[usize::from(ground.id())];
            for key in grounds.tiles(ground) {
                let texels = key.mip.side() * key.mip.side();
                if *held & level_bit(key.mip) != 0 || texels > room {
                    continue;
                }
                let Some(tile) = source.tile(grounds.quality(), key) else {
                    continue;
                };
                self.copies.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
                self.copies.push(tile_copy(frame.len(), key));
                frame.words(
                    tile.texels()
                        .iter()
                        .map(|texel| u32::from_le_bytes([texel.r, texel.g, texel.b, texel.height])),
                )?;
                room -= texels;
                *held |= level_bit(key.mip);
            }
        }
        let (tints, lighting) = light.tints();
        if self.lit != lighting {
            frame.align(TINT_TEXEL as usize)?;
            let from = (frame.len(), TINT_TEXEL);
            self.lights = Some(level_copy(&TINTS, (0, 0), from));
            for tint in tints {
                let [red, green, blue] = [tint.r, tint.g, tint.b].map(gain);
                frame.words([red | green << 16, blue])?;
            }
            self.lit = lighting;
        }
        Ok(())
    }

    /// Record in `commands` what [`Self::hold`] staged in `staged` carried here.
    ///
    /// # Errors
    ///
    /// The refusal of a copy recorded.
    pub(super) fn carry(&self, commands: &mut CommandBuffer, staged: &Buffer) -> Result<(), Error> {
        if !self.copies.is_empty() {
            commands.copy_buffer_to_image(staged, self.tiles.image(), &self.copies)?;
        }
        if let Some(lights) = &self.lights {
            commands.copy_buffer_to_image(
                staged,
                self.tints.image(),
                core::slice::from_ref(lights),
            )?;
        }
        Ok(())
    }

    /// The frame that was to carry them here is queued.
    pub(super) fn carried(&mut self) {
        self.copies.clear();
        self.lights = None;
    }

    /// Forget what a frame that was never queued was to carry here.
    pub(super) fn forget(&mut self) {
        for copy in self.copies.drain(..) {
            let ground = self.held.get_mut(copy.image.base_layer as usize);
            if let (Some(held), Some(mip)) = (ground, Mip::new(copy.image.level)) {
                *held &= !level_bit(mip);
            }
        }
        if self.lights.take().is_some() {
            self.lit = None;
        }
    }

    /// Whether every tile `grounds` are read from is held.
    pub(super) fn whole(&self, grounds: &Grounds) -> bool {
        self.quality == Some(grounds.quality())
            && grounds.drawn().all(|ground| {
                let held = self.held[usize::from(ground.id())];
                grounds
                    .tiles(ground)
                    .all(|key| held & level_bit(key.mip) != 0)
            })
    }

    /// Every ground's tiles.
    pub(super) const fn tiles(&self) -> &ImageView {
        self.tiles.view()
    }

    /// The sun's gains.
    pub(super) const fn tints(&self) -> &ImageView {
        self.tints.view()
    }
}

/// The bit of a ground's that says it holds `mip`.
const fn level_bit(mip: Mip) -> u8 {
    1 << mip.level()
}

/// The copy of the tile of `key`, staged from byte `at`, to its place.
fn tile_copy(at: u64, key: TileKey) -> BufferImageCopy {
    let place = (key.mip.level(), key.ground.id().into());
    level_copy(&TILES, place, (at, TILE_TEXEL))
}

/// What `code` of [`UNSHADED`] multiplies a channel by, a half, which holds each whole.
fn gain(code: u8) -> u32 {
    mathf::to_half(f32::from(code) / f32::from(UNSHADED)).into()
}
