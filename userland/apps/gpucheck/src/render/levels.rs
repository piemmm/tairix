//! The levels' render work: every level of an image of two layers, down to one
//! texel, a target of its own in either, of a format of every size of texel: so
//! each way a device lays a level out is drawn into, and read back into a pass
//! keeping what it holds. A level is cleared and some of its pixels drawn, and
//! then, kept, more of them, in half their channels. And the far corner of a
//! target as wide as every device draws, and of one as tall, drawn through a
//! viewport of all of it.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::{
    Aspects, ClearValue, ColourAttachment, ColourMask, Error, Extent3d, Format, ImageDesc,
    ImageDimension, ImageRange, ImageUsage, ImageView, ImageViewDesc, Load, Origin3d, Pass,
    ShaderModule, ViewDimension, Viewport,
};
use tairix_spirv::Component;

use super::picture::{Picture, Subject};
use super::small::{asked, binary, count, covering, place, seen, Work, LAYER, SIDE, VIEW};
use super::{
    attached, draw, oblong, painting, rect, target, Held, Instance, Shades, COLOUR, ONE_SAMPLE,
    SQUARE,
};
use crate::images::{packed, placed};

/// A format of each size of texel, from one byte to sixteen.
pub(super) const FORMATS: [Format; 5] = [
    Format::R8Unorm,
    Format::Rg8Unorm,
    Format::Rgba8Unorm,
    Format::Rgba16Float,
    Format::Rgba32Float,
];

/// How many levels and layers each image has: as many as its side halves to.
pub(super) const LEVELS: u32 = SIDE.ilog2() + 1;
pub(super) const LAYERS: u32 = 2;

/// What each level is cleared to, and the channels its second pass writes.
pub(super) const GROUND: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
pub(super) const REDRAWN: ColourMask = ColourMask::RED.with(ColourMask::BLUE);

/// Each target drawn at its far corner: what its picture is called, and its
/// texels across and down, as many along one as every device draws.
pub(super) const REACHES: [(&str, [u16; 2]); 2] = [
    ("the picture of a wide target's corner", [4096, 64]),
    ("the picture of a tall target's corner", [64, 4096]),
];

/// Every picture's name.
pub(super) const PICTURES: [&str; 2] = [REACHES[0].0, REACHES[1].0];

/// The seed every pixel's colour is keyed from.
const SEED: u64 = 0x1e5e_7a3d;

/// The side of level `level`.
pub(super) fn side(level: u32) -> u16 {
    (SIDE >> level).max(1)
}

/// What pass `pass` draws of pixel `(x, y)` of level `level` of layer `layer`:
/// nothing of half of them.
pub(super) fn drawn((layer, level): (u32, u32), pass: u32, (x, y): (u16, u16)) -> Option<[f32; 4]> {
    let of = u64::from(layer * LEVELS + level) * 2 + u64::from(pass);
    let at = u64::from(y) * u64::from(SIDE) + u64::from(x);
    let key = tairix_mix::numbered(SEED + of, at);
    (binary(key, 4) > 0.5).then(|| [0, 1, 2, 3].map(|pair| binary(key, pair)))
}

/// Every level of every layer, a layer's together.
fn every_level() -> impl Iterator<Item = (u32, u32)> {
    (0..LAYERS).flat_map(|layer| (0..LEVELS).map(move |level| (layer, level)))
}

/// What the passes draw: every pixel of theirs, and those of each level's two.
type Drawn = (Held, Vec<[Range<u32>; 2]>);

/// The pixels each pass draws of each level, held one after another.
fn pixels(work: &Work<'_>) -> Result<Drawn, Error> {
    let mut held: Vec<Instance> = Vec::new();
    let mut passes = Vec::new();
    for of in every_level() {
        let across = side(of.1);
        passes.push([0, 1].map(|pass| {
            let first = count(&held);
            let pixels = (0..across).flat_map(|y| (0..across).map(move |x| (x, y)));
            held.extend(pixels.filter_map(|(x, y)| {
                Some(Instance {
                    rect: [f32::from(x), f32::from(y), 1.0, 1.0],
                    colour: drawn(of, pass, (x, y))?,
                    depth: 0.5,
                })
            }));
            first..count(&held)
        }));
    }
    Ok((work.hold(held.into_iter())?, passes))
}

/// The picture of every level of either layer of an image of `format`, each
/// pixel coloured by `stage`.
fn levels(
    work: &Work<'_>,
    format: Format,
    (stage, (pixels, passes)): (&ShaderModule, &Drawn),
) -> Result<Vec<Picture>, Error> {
    let context = work.context;
    let across = u32::from(SIDE);
    let (memory, image) = placed(
        context,
        &ImageDesc {
            dimension: ImageDimension::D2,
            format,
            extent: Extent3d {
                width: across,
                height: across,
                depth: 1,
            },
            mip_levels: LEVELS,
            array_layers: LAYERS,
            samples: 1,
            usage: ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC),
        },
    )?;
    let [first, second] = [ColourMask::ALL, REDRAWN].map(|mask| {
        let targets = [target(format, None, mask)];
        work.pipeline(Shades::Own(stage), &targets, (None, ONE_SAMPLE))
    });
    let pipelines = [first?, second?];
    let views: Vec<ImageView> = every_level()
        .map(|(layer, level)| {
            let range = ImageRange {
                aspects: Aspects::COLOR,
                base_level: level,
                levels: 1,
                base_layer: layer,
                layers: 1,
            };
            let desc = ImageViewDesc {
                format,
                dimension: ViewDimension::D2,
                range,
            };
            context.create_image_view(&image, &desc)
        })
        .collect::<Result<_, _>>()?;
    let mut commands = context.command_buffer();
    for (((_, level), view), passes) in every_level().zip(&views).zip(passes) {
        let across = u32::from(side(level));
        let loads = [Load::Clear(ClearValue::Float(GROUND)), Load::Keep];
        for ((places, load), pipeline) in passes.iter().zip(loads).zip(&pipelines) {
            let pass = Pass {
                colour: &[ColourAttachment {
                    view,
                    resolve: None,
                    load,
                }],
                depth_stencil: None,
                area: rect(across, across),
            };
            let layers = [(pipeline, places.clone())];
            work.lay_squares(&mut commands, &pass, pixels, &layers)?;
        }
    }
    work.run(&commands)?;
    let bytes = format.copy_bytes(Aspects::COLOR).ok_or(Error::Malformed)?;
    let left = every_level()
        .map(|(layer, level)| {
            let across = side(level);
            let mut copy = packed(0, (Aspects::COLOR, level, 1), (across.into(), bytes));
            copy.image.base_layer = layer;
            Ok(Picture {
                of: Subject::Level(format, layer, level),
                side: across,
                samples: 1,
                sample_bytes: bytes,
                bytes: work.copied(&image, copy)?,
            })
        })
        .collect();
    drop(memory);
    left
}

/// The colour place `at` of the far corner of target `reach` is drawn.
pub(super) fn cornered(reach: usize, at: u32) -> [f32; 4] {
    let key = tairix_mix::numbered(SEED - 1 - reach as u64, u64::from(at));
    [binary(key, 0), binary(key, 1), binary(key, 2), 1.0]
}

/// The picture of the far corner of target `reach` of [`REACHES`], each of its
/// places coloured by `stage`.
fn corner(work: &Work<'_>, stage: &ShaderModule, reach: usize) -> Result<Picture, Error> {
    let (name, [width, height]) = REACHES[reach];
    let usage = ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::TRANSFER_SRC);
    let drawn = oblong(work.context, (COLOUR, [width, height], 1), usage)?;
    let view = Viewport {
        width: width.into(),
        height: height.into(),
        ..VIEW
    };
    let [left, top] = [width, height].map(|of| of - SIDE);
    let instances = work.hold((0..LAYER).map(|at| {
        let [x, y, across, down] = covering(place(at));
        Instance {
            rect: seen(
                &view,
                [x + f32::from(left), y + f32::from(top), across, down],
            ),
            colour: cornered(reach, at),
            depth: 0.5,
        }
    }))?;
    let targets = [target(COLOUR, None, ColourMask::ALL)];
    let pipeline = work.pipeline(Shades::Own(stage), &targets, (None, ONE_SAMPLE))?;
    let all = rect(width.into(), height.into());
    let pass = Pass {
        colour: &[attached(&drawn, Load::Clear(ClearValue::Float(GROUND)))],
        depth_stencil: None,
        area: all,
    };
    let bound = work.bound(&instances);
    let mut commands = work.context.command_buffer();
    commands.render_pass(&pass, |drawer| {
        let places = draw(&pipeline, &bound, (view, all), 0);
        drawer.draw(&places, 0..SQUARE, 0..LAYER)
    })?;
    work.run(&commands)?;
    let bytes = COLOUR.copy_bytes(Aspects::COLOR).ok_or(Error::Malformed)?;
    let mut copy = packed(0, (Aspects::COLOR, 0, 1), (SIDE.into(), bytes));
    copy.origin = Origin3d {
        x: left.into(),
        y: top.into(),
        z: 0,
    };
    Ok(Picture {
        of: Subject::Named(name),
        side: SIDE,
        samples: 1,
        sample_bytes: bytes,
        bytes: work.copied(&drawn.image, copy)?,
    })
}

/// The far corners, and the levels of an image of each format the device states
/// as a target.
pub(super) fn pictures(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let stage = painting(work.context, (Component::Float, 1))?;
    let mut left = Vec::new();
    for reach in 0..REACHES.len() {
        left.push(corner(work, &stage, reach)?);
    }
    let drawn = pixels(work)?;
    for format in FORMATS {
        if work.states(format, asked(1)) {
            left.extend(levels(work, format, (&stage, &drawn))?);
        }
    }
    Ok(left)
}

#[cfg(test)]
#[path = "levels_tests.rs"]
mod tests;
