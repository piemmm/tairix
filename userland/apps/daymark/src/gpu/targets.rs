//! The images frames of one size are drawn in on their way to a window.

use alloc::vec::Vec;

use tairix_gpu::kit::{flat, Picture};
use tairix_gpu::{BindSet, Error, ImageDesc, ImageUsage, ImageView, Resource};

use super::{Passes, LIGHT, MIRROR, SAMPLES};
use crate::shaders::bound;

/// How many times the glow is gathered smaller, from a quarter of the scene's size each way.
const GATHERED: usize = 5;

/// The eighths of a frame's sides what the sea mirrors is drawn at, and the sizes it is kept
/// at, each half the last: where waves throw what neighbouring pixels see far apart, each is
/// given the mean of all between.
const MIRRORED_AT: u32 = 3;
const MIRRORED: u32 = 6;

/// One size of what the sea mirrors: as it is drawn in, and as the next is made of it.
#[derive(Debug)]
pub(super) struct Level {
    pub(super) extent: (u32, u32),
    pub(super) view: ImageView,
    pub(super) read: BindSet,
}

/// What the sea mirrors.
#[derive(Debug)]
pub(super) struct Mirror {
    /// Every size of it.
    pub(super) picture: Picture,
    pub(super) depths: Picture,
    /// Each of them, the largest first.
    pub(super) levels: Vec<Level>,
}

impl Mirror {
    fn new(passes: &Passes, extent: (u32, u32)) -> Result<Self, Error> {
        let (kit, held) = (&passes.kit, &passes.samplers.held);
        let count = MIRRORED.min(extent.0.min(extent.1).max(1).ilog2() + 1);
        let desc = ImageDesc {
            mip_levels: count,
            usage: ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::SAMPLED),
            ..flat(extent, MIRROR)
        };
        let picture = kit.picture(&desc)?;
        let mut levels = Vec::new();
        levels
            .try_reserve_exact(count as usize)
            .map_err(|_| Error::OutOfMemory)?;
        for level in 0..count {
            let view = kit.view(picture.image(), &desc, (level, 1))?;
            let seen = [(bound::SEEN, Resource::ImageSampler(&view, held))];
            levels.push(Level {
                extent: ((extent.0 >> level).max(1), (extent.1 >> level).max(1)),
                read: passes.programs.halved.bind(kit, &seen)?,
                view,
            });
        }
        Ok(Self {
            picture,
            depths: kit.picture(&ImageDesc {
                usage: ImageUsage::DEPTH_STENCIL_ATTACHMENT.with(ImageUsage::TRANSIENT),
                ..flat(extent, passes.depth)
            })?,
            levels,
        })
    }
}

/// An image and it bound for whatever is made of it.
#[derive(Debug)]
pub(super) struct Stage {
    pub(super) extent: (u32, u32),
    pub(super) picture: Picture,
    pub(super) read: BindSet,
}

/// The images.
#[derive(Debug)]
pub struct Targets {
    pub(super) extent: (u32, u32),
    pub(super) samples: Picture,
    pub(super) depths: Picture,
    pub(super) mirror: Mirror,
    pub(super) light: Stage,
    /// What is bright of it, each half the size of the last from a quarter of its own.
    pub(super) glow: Vec<Stage>,
    pub(super) shafts: Picture,
    pub(super) finish: BindSet,
    /// What the sea reads in each of the frames under way, the mirror among it.
    pub(super) seas: Vec<BindSet>,
}

/// So many eighths of an extent, and never none.
fn eighths((width, height): (u32, u32), of: u32) -> (u32, u32) {
    let part = |side: u32| (side.saturating_mul(of) / 8).max(1);
    (part(width), part(height))
}

/// Half of an extent, and never none.
fn half(extent: (u32, u32)) -> (u32, u32) {
    eighths(extent, 4)
}

impl Targets {
    pub(super) fn new(passes: &Passes, extent: (u32, u32)) -> Result<Self, Error> {
        let (kit, programs, held) = (&passes.kit, &passes.programs, &passes.samplers.held);
        let (grade, depth) = (passes.grade.picture(), passes.depth);
        let made = |extent, format| {
            kit.picture(&ImageDesc {
                usage: ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::SAMPLED),
                ..flat(extent, format)
            })
        };
        // No pass but the one that draws them reads what these hold.
        let passing = |extent, samples, usage: ImageUsage, format| {
            kit.picture(&ImageDesc {
                samples,
                usage: usage.with(ImageUsage::TRANSIENT),
                ..flat(extent, format)
            })
        };
        let stage = |extent| {
            let picture = made(extent, LIGHT)?;
            let from = Resource::ImageSampler(picture.view(), held);
            Ok::<_, Error>(Stage {
                extent,
                read: programs.gather.bind(kit, &[(bound::SEEN, from)])?,
                picture,
            })
        };
        let light = stage(extent)?;
        let mut glow = Vec::new();
        glow.try_reserve_exact(GATHERED)
            .map_err(|_| Error::OutOfMemory)?;
        let mut size = half(extent);
        for _ in 0..GATHERED {
            size = half(size);
            glow.push(stage(size)?);
        }
        let shafts = made(glow[0].extent, LIGHT)?;
        let finish = programs.finish[0].bind(
            kit,
            &[
                (
                    bound::SEEN,
                    Resource::ImageSampler(light.picture.view(), held),
                ),
                (
                    bound::GLOW,
                    Resource::ImageSampler(glow[0].picture.view(), held),
                ),
                (bound::STREAMS, Resource::ImageSampler(shafts.view(), held)),
                (bound::GRADE, Resource::ImageSampler(grade.view(), held)),
            ],
        )?;
        let colour = ImageUsage::COLOR_ATTACHMENT;
        let depths = ImageUsage::DEPTH_STENCIL_ATTACHMENT;
        Ok(Self {
            extent,
            samples: passing(extent, SAMPLES, colour, LIGHT)?,
            depths: passing(extent, SAMPLES, depths, depth)?,
            mirror: Mirror::new(passes, eighths(extent, MIRRORED_AT))?,
            light,
            glow,
            shafts,
            finish,
            seas: Vec::new(),
        })
    }

    /// The extent of the frames drawn in them.
    #[must_use]
    pub const fn extent(&self) -> (u32, u32) {
        self.extent
    }
}
