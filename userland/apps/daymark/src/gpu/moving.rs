//! What changes from one frame to the next: the sea's images and the sky's, one set for
//! each frame under way.

use alloc::vec::Vec;

use tairix_gpu::kit::{flat, level_copy, Held, Kit, Picture};
use tairix_gpu::{
    BindSet, BufferUsage, CommandBuffer, Error, Extent3d, Format, ImageDesc, ImageDimension,
    ImageUsage, Resource,
};

use super::lasting::Lasting;
use super::Passes;
use crate::grade::{self, Mixed};
use crate::scene::Frame;
use crate::sea::{self, Halvings, Lift, Texel, Tilt, LIFTING, SQUARES};
use crate::shaders::bound;
use crate::sky::DOME;

/// The images they are, in the order they are written.
const IMAGES: usize = LIFTING + SQUARES + 1;

/// The grade every frame is finished by.
#[derive(Debug)]
pub(super) struct Grade {
    desc: ImageDesc,
    picture: Picture,
}

/// The bytes of one of its places.
const PLACE_BYTES: u32 = 4;

impl Grade {
    pub(super) fn new(kit: &Kit) -> Result<Self, Error> {
        let side = u32::try_from(grade::SIDE).map_err(|_| Error::TooLarge)?;
        let desc = ImageDesc {
            dimension: ImageDimension::D3,
            extent: Extent3d {
                width: side,
                height: side,
                depth: side,
            },
            usage: ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST),
            ..flat((side, side), Format::Rgb10A2Unorm)
        };
        Ok(Self {
            picture: kit.picture(&desc)?,
            desc,
        })
    }

    pub(super) const fn picture(&self) -> &Picture {
        &self.picture
    }

    /// The bytes it takes.
    fn bytes(&self) -> u64 {
        let Extent3d {
            width,
            height,
            depth,
        } = self.desc.extent;
        [width, height, depth, PLACE_BYTES]
            .map(u64::from)
            .iter()
            .product()
    }
}

/// What one frame's sea and sky are in, and everything bound with them.
#[derive(Debug)]
pub(super) struct Moving {
    near: Held,
    /// What each image is, and the bytes of a texel of it.
    descs: [(ImageDesc, u32); IMAGES],
    images: [Picture; IMAGES],
    pub(super) land: BindSet,
    pub(super) sunk: BindSet,
    pub(super) painted: BindSet,
    pub(super) rocks: BindSet,
    pub(super) far: BindSet,
    pub(super) grass: BindSet,
    pub(super) sky: BindSet,
}

/// The images of a sea whose shortest waves are summed at `side` and the sky over it.
fn described(side: usize) -> Result<[(ImageDesc, u32); IMAGES], Error> {
    let small = |of: usize| u32::try_from(of).map_err(|_| Error::TooLarge);
    let square = |side: u32, levels, format| ImageDesc {
        mip_levels: levels,
        usage: ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST),
        ..flat((side, side), format)
    };
    let sides = sea::sides(side);
    let halved = |which: usize, format| {
        let side = small(sides[which])?;
        Ok::<_, Error>(square(side, sea::levels(side), format))
    };
    let dome = square(small(DOME)?, 1, Format::Rgba16Float);
    let mut descs = [(dome, Lift::BYTES); IMAGES];
    let (lifts, tilts) = descs.split_at_mut(LIFTING);
    for (which, desc) in lifts.iter_mut().enumerate() {
        *desc = (halved(which, Format::Rgba16Float)?, Lift::BYTES);
    }
    for (which, desc) in tilts.iter_mut().take(SQUARES).enumerate() {
        *desc = (halved(which, Format::Rgba8Snorm)?, Tilt::BYTES);
    }
    Ok(descs)
}

/// The bytes of `level` of an image of `desc`, `each` a texel's.
fn bytes_of((desc, each): &(ImageDesc, u32), level: u32) -> u64 {
    let copy = level_copy(desc, (level, 0), (0, *each));
    u64::from(copy.bytes_per_row) * u64::from(copy.rows_per_image)
}

/// `picture` as it is read through `sampler`.
fn through<'a>(picture: &'a Picture, sampler: &'a tairix_gpu::Sampler) -> Resource<'a> {
    Resource::ImageSampler(picture.view(), sampler)
}

impl Moving {
    pub(super) fn new(
        (passes, lasting, cast): (&Passes, &Lasting, &Picture),
        side: usize,
    ) -> Result<Self, Error> {
        let Passes {
            kit,
            programs,
            samplers,
            grade,
            ..
        } = passes;
        let descs = described(side)?;
        let bytes: u64 = descs
            .iter()
            .flat_map(|held| (0..held.0.mip_levels).map(|level| bytes_of(held, level)))
            .sum();
        let near = kit.near_buffer(bytes + grade.bytes(), BufferUsage::TRANSFER_SRC)?;
        let mut images = Vec::new();
        images
            .try_reserve_exact(IMAGES)
            .map_err(|_| Error::OutOfMemory)?;
        for (desc, _) in &descs {
            images.push(kit.picture(desc)?);
        }
        let images: [Picture; IMAGES] = images.try_into().map_err(|_| Error::Stale)?;
        let dome = (bound::DOME, through(&images[IMAGES - 1], &samplers.held));
        let grain = (bound::GRAIN, through(&lasting.grain, &samplers.slanted));
        let lit = (bound::LIT, through(&lasting.lit, &samplers.held));
        let cast = (bound::CAST, through(cast, &samplers.compared));
        let land = [
            (bound::HEIGHTS, through(&lasting.heights, &samplers.held)),
            (bound::GROUND, through(&lasting.ground, &samplers.held)),
            (bound::COVER, through(&lasting.cover, &samplers.held)),
            grain,
            dome,
            lit,
            cast,
        ];
        Ok(Self {
            land: programs.land[0][0][0].bind(kit, &land)?,
            sunk: programs.sunk.bind(kit, &[land[0], dome])?,
            painted: programs.painted[0].bind(kit, &[grain, dome, cast])?,
            rocks: programs.rocks[0][0].bind(kit, &[grain, dome, lit, cast])?,
            far: programs.far.bind(kit, &[dome])?,
            grass: programs.grass[0][0].bind(kit, &[land[0], land[2], dome, lit, cast])?,
            sky: programs.sky.bind(
                kit,
                &[
                    dome,
                    (bound::CLOUDS, through(&lasting.clouds, &samplers.tiled)),
                ],
            )?,
            near,
            descs,
            images,
        })
    }

    /// Everything the sea reads bound, `mirror` among it.
    pub(super) fn sea(
        &self,
        (passes, lasting): (&Passes, &Lasting),
        mirror: &Picture,
    ) -> Result<BindSet, Error> {
        let [first_lift, second_lift, first_tilt, second_tilt, third_tilt, dome] = &self.images;
        let samplers = &passes.samplers;
        passes.programs.sea[0][0].bind(
            &passes.kit,
            &[
                (bound::HEIGHTS, through(&lasting.heights, &samplers.held)),
                (bound::COVER, through(&lasting.cover, &samplers.held)),
                (bound::GRAIN, through(&lasting.grain, &samplers.tiled)),
                (bound::DOME, through(dome, &samplers.held)),
                (bound::LIFTS[0], through(first_lift, &samplers.tiled)),
                (bound::LIFTS[1], through(second_lift, &samplers.tiled)),
                (bound::TILTS[0], through(first_tilt, &samplers.tiled)),
                (bound::TILTS[1], through(second_tilt, &samplers.tiled)),
                (bound::TILTS[2], through(third_tilt, &samplers.tiled)),
                (bound::LIT, through(&lasting.lit, &samplers.held)),
                (bound::MIRROR, through(mirror, &samplers.held)),
            ],
        )
    }

    /// Write `frame`'s sea and sky where the device reads them, and have `commands` carry
    /// them into their images; and its colours into `grade` where `mixed`, what those the
    /// device has are mixed of, is not what they are.
    pub(super) fn carry(
        &self,
        frame: &Frame,
        (grade, mixed): (&Grade, Option<Mixed>),
        commands: &mut CommandBuffer,
    ) -> Result<(), Error> {
        let lifts = frame.surface.lifts.iter().map(Halvings::bytes);
        let tilts = frame.surface.tilts.iter().map(Halvings::bytes);
        let dome = frame.dome.texels.as_flattened().as_flattened();
        let parts = lifts.chain(tilts).chain([dome]);
        let mut at = 0;
        for ((held, bytes), image) in self.descs.iter().zip(parts).zip(&self.images) {
            let (desc, each) = held;
            self.near.put(at, bytes)?;
            let mut copies = Vec::new();
            copies
                .try_reserve_exact(desc.mip_levels as usize)
                .map_err(|_| Error::OutOfMemory)?;
            for level in 0..desc.mip_levels {
                copies.push(level_copy(desc, (level, 0), (at, *each)));
                at += bytes_of(held, level);
            }
            commands.copy_buffer_to_image(self.near.buffer(), image.image(), &copies)?;
        }
        if frame.mixed != mixed {
            self.near.put(at, frame.grade.as_flattened())?;
            let copy = level_copy(&grade.desc, (0, 0), (at, PLACE_BYTES));
            let onto = grade.picture.image();
            commands.copy_buffer_to_image(self.near.buffer(), onto, &[copy])?;
        }
        Ok(())
    }
}
