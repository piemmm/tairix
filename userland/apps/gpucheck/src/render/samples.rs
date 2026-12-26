//! The samples' render work: each way a fragment reads a texture through a
//! sampler, a small picture to each. Coordinates past every edge, wrapped each
//! way or read as a border, nearest and filtered; textures of every dimension,
//! a cube filtered across its edges; offsets, and the four texels a gather
//! reads; the level a sample's derivatives give, moved by a bias, clamped, along
//! the shorter side of a footprint or given; coordinates counted in texels; and
//! a depth compared every way.
//!
//! A texel holds a number no other of its texture does, or, where a level is
//! asked for, its level's, so what is read says which was. A sample lies an
//! eighth of a texel or more from the next, a level of detail a fifth of one or
//! more from where another would be read, and one that is filtered halfway
//! between two texels, as far as may be from what a coarser weight reads. So any
//! conforming device leaves the same.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{
    AddressMode, Allocation, BindSet, BorderColor, BufferImageCopy, BufferUsage, CompareOp,
    DescriptorType, Draw, Error, Extent3d, Features, Format, FormatFeatures, Image, ImageDesc,
    ImageDimension, ImageRange, ImageSubresource, ImageUsage, ImageView, ImageViewDesc,
    LayoutBinding, Origin3d, PushConstants, RenderPipeline, Resource, SampleType, Sampler,
    SamplerDesc, SamplerType, ShaderModule, Topology, VertexBuffer, VertexStep, ViewDimension,
};
use tairix_spirv::enumerant::{
    BuiltIn, Capability, Dim, ExecutionMode, ExecutionModel, ImageFormat, ImageOperands,
    StorageClass,
};
use tairix_spirv::{
    Access, Admitted, Arg, BuildError, Builder, Component, Function, Id, ImageShape, ImageType, Op,
    Stages, Version,
};

use super::picture::Picture;
use super::small::{asked, binary, real, whole, Work, MEASURED, PLAINLY, SIDE, VIEWED};
use super::states::COMPARES;
use super::{
    attribute, built_in, in_clip_space, located, module, part, Fixed, Held, Shades, SQUARE,
};
use crate::images::{placed, resource, NEAREST};
use crate::{bytes_of, in_binding_order};

/// What a texture's texels hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Holds {
    /// A number of its own, from one.
    Numbers,
    /// Their level's number, from one.
    Levels,
    /// The same, as so many codes of a normalised byte.
    LevelCodes,
    /// Noughts and ones, as four normalised bytes.
    Bits,
    /// So many quarters as their column and one.
    Depths,
}

impl Holds {
    pub(super) const fn format(self) -> Format {
        match self {
            Self::Numbers | Self::Levels => Format::R32Uint,
            Self::LevelCodes => Format::R8Unorm,
            Self::Bits => Format::Rgba8Unorm,
            Self::Depths => Format::Depth32Float,
        }
    }

    /// How many a channel read as one is written as: nought for one written as
    /// it is.
    const fn scale(self) -> f32 {
        match self {
            Self::Numbers | Self::Levels => 0.0,
            Self::LevelCodes => 255.0,
            Self::Bits | Self::Depths => 4.0,
        }
    }
}

/// A texture sampled: what views it, its first level's texels along each axis,
/// its layers and its levels, and what they hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Texture {
    pub(super) dimension: ViewDimension,
    pub(super) extent: [u16; 3],
    pub(super) layers: u16,
    pub(super) levels: u32,
    pub(super) holds: Holds,
}

/// How a fragment samples, by its coordinates and the last of the four its
/// vertices give.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Lookup {
    /// At the level its quad's derivatives give.
    Plain,
    /// That moved by the last.
    Biased,
    /// So many texels further along each axis.
    Offset([i32; 2]),
    /// At the level the last says.
    Level,
    /// At the level a change of the last along each axis gives.
    Sloped,
    /// The four texels a filter would read.
    Gathered,
    /// Those so many further, the last as many along and as few down, or each
    /// its own.
    GatheredOffset([i32; 2]),
    GatheredComputed,
    GatheredEach([[i32; 2]; 4]),
    /// Whether its depth, the last against it, passes.
    Compared,
    /// Its coordinates counted in texels.
    Counted,
}

/// Some of a picture's pixels: the corner and extent of their rectangle, the
/// sampler they read through, and the coordinates at that corner and what each
/// pixel along and down adds, counted in texels but for a layer's, a cube's
/// direction and the last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cell {
    pub(super) rect: [u16; 4],
    pub(super) sampler: SamplerDesc,
    pub(super) from: [f32; 4],
    pub(super) across: [f32; 4],
    pub(super) down: [f32; 4],
}

/// A part of a picture: how its cells sample a texture.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Part {
    pub(super) lookup: Lookup,
    pub(super) texture: Texture,
    pub(super) cells: Vec<Cell>,
}

/// A picture, and all it takes of a device past sampling its formats.
#[derive(Clone, Debug)]
pub(super) struct Sampled {
    pub(super) name: &'static str,
    capabilities: &'static [Capability],
    features: Features,
    pub(super) parts: Vec<Part>,
}

/// Every picture's name.
pub(super) const PICTURES: [&str; 19] = [
    "the picture of wrapped texels",
    "the picture of texels mirrored once",
    "the picture of wraps filtered",
    "the picture of rows' texels",
    "the picture of a box's texels",
    "the picture of layers' texels",
    "the picture of a cube's texels",
    "the picture of cubes' texels",
    "the picture of a cube's edges filtered",
    "the picture of offset texels",
    "the picture of gathered texels",
    "the picture of texels gathered apart",
    "the picture of levels sampled",
    "the picture of rows' levels sampled",
    "the picture of footprints",
    "the picture of texels counted",
    "the picture of depths compared every way",
    "the picture of a box filtered",
    "the picture of rows filtered",
];

/// The seed every bit a texture holds is keyed from.
const SEED: u64 = 0x5a3b_1e0f;

/// The number of texel `at` of `level` of layer `layer` of `texture`, counting
/// every level's texels in turn, a level's layers together.
pub(super) fn number(texture: &Texture, (level, layer): (u32, u32), at: [u32; 3]) -> u32 {
    let before: u32 = (0..level)
        .map(|level| texels(texture, level).iter().product::<u32>())
        .sum();
    let [width, height, depth] = texels(texture, level);
    before * u32::from(texture.layers) + ((layer * depth + at[2]) * height + at[1]) * width + at[0]
}

/// Level `level`'s texels along each axis.
pub(super) fn texels(texture: &Texture, level: u32) -> [u32; 3] {
    texture
        .extent
        .map(|texels| (u32::from(texels) >> level).max(1))
}

/// The channels of texel `number` of a texture of bits.
pub(super) fn bits(number: u32) -> [f32; 4] {
    let key = tairix_mix::numbered(SEED, u64::from(number));
    [0, 1, 2, 3].map(|pair| binary(key, pair))
}

/// The depth of the texels of column `column`.
pub(super) fn depth(column: u32) -> f32 {
    real(column + 1) / 4.0
}

/// The bytes of texel `at` of `level` of layer `layer` of `texture`, and what
/// its format has none of nought.
fn texel(texture: &Texture, (level, layer): (u32, u32), at: [u32; 3]) -> [u8; 4] {
    let number = number(texture, (level, layer), at);
    match texture.holds {
        Holds::Numbers => (number + 1).to_le_bytes(),
        Holds::Levels | Holds::LevelCodes => (level + 1).to_le_bytes(),
        Holds::Bits => bits(number).map(|channel| if channel > 0.5 { u8::MAX } else { 0 }),
        Holds::Depths => depth(at[0]).to_le_bytes(),
    }
}

/// A sampler reading the nearest texel, wrapping each axis as `address` says.
const fn wrapping(address: [AddressMode; 3], border: BorderColor) -> SamplerDesc {
    SamplerDesc {
        address,
        border,
        ..NEAREST
    }
}

/// How coordinates past an edge are wrapped by each band of the pictures that
/// ask: each way beside another, along one axis and down the other, and a
/// border of each colour.
pub(super) const WRAPS: [([AddressMode; 3], BorderColor); 5] = {
    use AddressMode::{ClampToBorder, ClampToEdge, MirroredRepeat, Repeat};
    use BorderColor::{OpaqueBlack, OpaqueWhite, TransparentBlack};
    [
        ([Repeat, MirroredRepeat, ClampToBorder], TransparentBlack),
        ([MirroredRepeat, ClampToBorder, Repeat], TransparentBlack),
        ([ClampToBorder, ClampToEdge, MirroredRepeat], OpaqueWhite),
        ([ClampToEdge, Repeat, ClampToBorder], OpaqueWhite),
        ([ClampToBorder, ClampToBorder, ClampToEdge], OpaqueBlack),
    ]
};

/// `sampler`, wrapping each of those ways.
fn every_wrap(sampler: SamplerDesc) -> [SamplerDesc; WRAPS.len()] {
    WRAPS.map(|(address, border)| SamplerDesc {
        address,
        border,
        ..sampler
    })
}

/// The pixels from one band of a picture to the next.
const BAND: u16 = 8;

/// The picture's bands, each through its own of `samplers`, its coordinates
/// from `from` rising by `across` and `down`.
fn bands(
    samplers: impl IntoIterator<Item = SamplerDesc>,
    (from, across, down): ([f32; 4], [f32; 4], [f32; 4]),
) -> Vec<Cell> {
    (0..)
        .zip(samplers)
        .map(|(at, sampler)| Cell {
            rect: [0, at * BAND, 40, BAND],
            sampler,
            from,
            across,
            down,
        })
        .collect()
}

/// A texture of one level of numbers, or of bits.
const fn single(dimension: ViewDimension, extent: [u16; 3], layers: u16, holds: Holds) -> Texture {
    Texture {
        dimension,
        extent,
        layers,
        levels: 1,
        holds,
    }
}

/// The rectangle five texels by three most pictures of numbers read.
const RECTANGLE: Texture = single(ViewDimension::D2, [5, 3, 1], 1, Holds::Numbers);

/// The direction to `(s, t)`, each from less one to one, of face `face` of a
/// cube.
pub(super) const fn towards(face: u16, [s, t]: [f32; 2]) -> [f32; 3] {
    match face {
        0 => [1.0, -t, -s],
        1 => [-1.0, -t, s],
        2 => [s, 1.0, t],
        3 => [s, -1.0, -t],
        4 => [s, -t, 1.0],
        _ => [-s, -t, -1.0],
    }
}

/// A square of `wide` pixels at `corner` about the middle of face `face` of a
/// cube, of cube `cube` of many, each pixel `step` along it: a face is two
/// across.
fn facing(
    (face, cube): (u16, u16),
    (corner, wide): ([u16; 2], u16),
    step: f32,
    sampler: SamplerDesc,
) -> Cell {
    let first = -step * f32::from(wide) / 2.0;
    let from = towards(face, [first, first]);
    let past = |to: [f32; 3]| [to[0] - from[0], to[1] - from[1], to[2] - from[2], 0.0];
    Cell {
        rect: [corner[0], corner[1], wide, wide],
        sampler,
        from: [from[0], from[1], from[2], f32::from(cube)],
        across: past(towards(face, [first + step, first])),
        down: past(towards(face, [first, first + step])),
    }
}

/// Such a square to every face of each of `cubes` cubes, five side by side from
/// pixel row `top` down, wrapped each way in turn: a cube is wrapped none.
fn faces(cubes: u16, (top, wide): (u16, u16), step: f32) -> Vec<Cell> {
    (0..6 * cubes)
        .zip(every_wrap(NEAREST).into_iter().cycle())
        .map(|(at, sampler)| {
            let corner = [at % 5 * wide, top + at / 5 * wide];
            facing((at % 6, at / 6), (corner, wide), step, sampler)
        })
        .collect()
}

/// The cells crossing each of a cube's twelve edges, `side` texels long, wrapped
/// each way in turn: a pixel to each texel along it, halfway between that and the
/// one across.
fn edges(side: u16) -> Vec<Cell> {
    // The four sides of the faces up and down, and the four edges between.
    let ends = |face: u16| {
        [
            (face, [-1.0, -1.0], [-1.0, 1.0]),
            (face, [1.0, -1.0], [1.0, 1.0]),
            (face, [-1.0, -1.0], [1.0, -1.0]),
            (face, [-1.0, 1.0], [1.0, 1.0]),
        ]
    };
    let upright = |face: u16| {
        [
            (face, [-1.0, -1.0], [-1.0, 1.0]),
            (face, [1.0, -1.0], [1.0, 1.0]),
        ]
    };
    let every = ends(2)
        .into_iter()
        .chain(ends(3))
        .chain(upright(0))
        .chain(upright(1));
    (0..)
        .zip(every)
        .zip(every_wrap(SamplerDesc::LINEAR).into_iter().cycle())
        .map(|((at, (face, first, last)), sampler)| {
            let (first, last) = (towards(face, first), towards(face, last));
            let step = |axis: usize| (last[axis] - first[axis]) / f32::from(side);
            Cell {
                rect: [0, at, side, 1],
                sampler,
                from: [first[0], first[1], first[2], 0.0],
                across: [step(0), step(1), step(2), 0.0],
                down: [0.0; 4],
            }
        })
        .collect()
}

/// How many texels a pixel crosses where level `level` is to be read: past what
/// that is, by a quarter of a level.
const RATES: [f32; 6] = [
    1.189_207_1,
    2.378_414_2,
    4.756_828_5,
    9.513_657,
    19.027_314,
    38.054_628,
];

/// Cells a pixel of which crosses so many texels as each of [`RATES`], along and
/// down alike, by what `last` says of each past its coordinates; from pixel row
/// `top`, through `sampler`.
fn rated(top: u16, sampler: SamplerDesc, last: impl Fn(u16) -> f32) -> Vec<Cell> {
    (0..5u16)
        .map(|at| {
            let rate = RATES[usize::from(at)];
            Cell {
                rect: [at * BAND, top, BAND, 4],
                sampler,
                from: [1.0, 1.0, 1.0, last(at)],
                across: [rate, 0.0, 0.0, 0.0],
                down: [0.0, rate, 0.0, 0.0],
            }
        })
        .collect()
}

/// A cell to each of so many texels as a footprint is long and one short, either
/// way about, through each of `samplers`: a fifth of a level past them.
fn footprints(samplers: &[SamplerDesc]) -> Vec<Cell> {
    const SHORT: f32 = 1.148_698_4;
    const LONG: f32 = 4.0 * SHORT;
    let cell = |(at, &sampler): (u16, &SamplerDesc), (row, [x, y]): (u16, [f32; 2])| Cell {
        rect: [at * BAND, row * BAND, BAND, BAND],
        sampler,
        from: [1.0, 1.0, 0.0, 0.0],
        across: [x, 0.0, 0.0, 0.0],
        down: [0.0, y, 0.0, 0.0],
    };
    let ways = [(0, [LONG, SHORT]), (1, [SHORT, LONG])];
    (0..)
        .zip(samplers)
        .flat_map(|each| ways.map(|way| cell(each, way)))
        .collect()
}

/// The comparisons a depth is read by, each against depths an eighth nearer
/// than each column's, as deep, and an eighth farther.
fn comparisons() -> Vec<Cell> {
    let pixel = |(at, compare): (u16, CompareOp), of: u16| {
        let (column, third) = (of / 3, of % 3);
        let against = depth(column.into()) + 0.125 * (f32::from(third) - 1.0);
        Cell {
            rect: [of, 2 * at, 1, 2],
            sampler: SamplerDesc {
                compare: Some(compare),
                ..NEAREST
            },
            from: [f32::from(column) + 0.5, 0.5, 0.0, against],
            across: [0.0; 4],
            down: [0.0; 4],
        }
    };
    (0..)
        .zip(COMPARES)
        .flat_map(|each| (0..12).map(move |of| pixel(each, of)))
        .collect()
}

/// A picture made of `parts`, asking for no more than its formats sampled.
fn picture(at: usize, parts: Vec<Part>) -> Sampled {
    Sampled {
        name: PICTURES[at],
        capabilities: &[],
        features: Features::NONE,
        parts,
    }
}

/// `cells` of `texture`, each at the level its derivatives give.
const fn plain(texture: Texture, cells: Vec<Cell>) -> Part {
    Part {
        lookup: Lookup::Plain,
        texture,
        cells,
    }
}

/// All of a picture through `sampler`, or so many of its rows from `top`.
fn rows(
    (top, tall): (u16, u16),
    sampler: SamplerDesc,
    (from, across, down): ([f32; 4], [f32; 4], [f32; 4]),
) -> Cell {
    Cell {
        rect: [0, top, SIDE, tall],
        sampler,
        from,
        across,
        down,
    }
}

/// What does not change; a texel a pixel along; and three quarters of one along
/// or down.
const STILL: [f32; 4] = [0.0; 4];
const ACROSS: [f32; 4] = [1.0, 0.0, 0.0, 0.0];
const ALONG: [f32; 4] = [0.75, 0.0, 0.0, 0.0];
const DOWN: [f32; 4] = [0.0, 0.75, 0.0, 0.0];

/// The samplers wrapping every axis one way.
const REPEATED: SamplerDesc = wrapping([AddressMode::Repeat; 3], BorderColor::TransparentBlack);
const BORDERED: SamplerDesc = wrapping([AddressMode::ClampToBorder; 3], BorderColor::OpaqueWhite);
const ONCE: SamplerDesc = wrapping(
    [AddressMode::MirrorClampToEdge; 3],
    BorderColor::TransparentBlack,
);

/// The pictures of what a coordinate past an edge reads.
fn wrapped() -> [Sampled; 3] {
    let bits = single(ViewDimension::D2, [5, 3, 1], 1, Holds::Bits);
    // On an edge between two texels, and down the middle of a row.
    let halfway = ([-12.5, -2.0, 0.0, 0.0], ACROSS, [0.0, 1.0, 0.0, 0.0]);
    let all = rows((0, SIDE), ONCE, ([-12.5, -14.0, 0.0, 0.0], ALONG, DOWN));
    let linear = every_wrap(SamplerDesc::LINEAR);
    [
        picture(0, vec![plain(RECTANGLE, bands(every_wrap(NEAREST), PAST))]),
        Sampled {
            features: Features::MIRROR_CLAMP_TO_EDGE,
            ..picture(1, vec![plain(RECTANGLE, vec![all])])
        },
        picture(2, vec![plain(bits, bands(linear, halfway))]),
    ]
}

/// The pictures of what is filtered between two texels of a box, a slice either
/// side, and of a row.
fn filtered() -> [Sampled; 2] {
    let texture = |dimension, extent| single(dimension, extent, 1, Holds::Bits);
    let linear = every_wrap(SamplerDesc::LINEAR);
    let slices = ([-12.0, -2.0, -4.5, 0.0], ACROSS, [0.0, 1.0, 1.0, 0.0]);
    let halfway = ([-12.5, 0.0, 0.0, 0.0], ACROSS, STILL);
    [
        picture(
            17,
            vec![plain(
                texture(ViewDimension::D3, [5, 3, 4]),
                bands(linear, slices),
            )],
        ),
        Sampled {
            capabilities: &[Capability::SAMPLED1D],
            ..picture(
                18,
                vec![plain(
                    texture(ViewDimension::D1, [9, 1, 1]),
                    bands(linear, halfway),
                )],
            )
        },
    ]
}

/// Coordinates from well before a texture to well past it, along and in a band's
/// rows.
const PAST: ([f32; 4], [f32; 4], [f32; 4]) = ([-12.5, -2.0, 0.0, 0.0], ALONG, DOWN);

/// The pictures of textures of every other dimension.
fn dimensions() -> [Sampled; 6] {
    use ViewDimension as V;
    let nearest = || every_wrap(NEAREST);
    let numbers = |dimension, extent, layers| single(dimension, extent, layers, Holds::Numbers);
    // Two fifths of a layer a row, none near halfway between two.
    let layered = ([-12.5, -1.15, 0.0, 0.0], ALONG, [0.0, 0.4, 0.0, 0.0]);
    // Past either end of the third axis too, where the others are within.
    let deep = (
        [-12.5, -2.0, -28.0, 0.0],
        [0.75, 0.0, 1.25, 0.0],
        [0.0, 0.75, 1.0, 0.0],
    );
    let sheets = (
        [-12.5, -9.875, -1.15, 0.0],
        [0.75, 0.5, 0.0, 0.0],
        [0.0, 0.0, 0.4, 0.0],
    );
    let half_a_texel = 0.25;
    [
        Sampled {
            capabilities: &[Capability::SAMPLED1D],
            ..picture(
                3,
                vec![
                    plain(
                        numbers(V::D1, [9, 1, 1], 1),
                        bands(nearest().into_iter().take(3), (PAST.0, ALONG, STILL)),
                    ),
                    plain(
                        numbers(V::D1Array, [9, 1, 1], 3),
                        vec![rows((3 * BAND, 2 * BAND), REPEATED, layered)],
                    ),
                ],
            )
        },
        picture(
            4,
            vec![plain(numbers(V::D3, [4, 3, 5], 1), bands(nearest(), deep))],
        ),
        picture(
            5,
            vec![plain(
                numbers(V::D2Array, [5, 3, 1], 4),
                vec![rows((0, SIDE), REPEATED, sheets)],
            )],
        ),
        picture(
            6,
            vec![plain(
                numbers(V::Cube, [4, 4, 1], 6),
                faces(1, (0, BAND), half_a_texel),
            )],
        ),
        Sampled {
            capabilities: &[Capability::SAMPLED_CUBE_ARRAY],
            ..picture(
                7,
                vec![plain(
                    numbers(V::CubeArray, [4, 4, 1], 12),
                    faces(2, (0, BAND), half_a_texel),
                )],
            )
        },
        picture(
            8,
            vec![plain(single(V::Cube, [4, 4, 1], 6, Holds::Bits), edges(4))],
        ),
    ]
}

/// The pictures of texels further than a coordinate, and of four at once.
fn apart() -> [Sampled; 3] {
    use ViewDimension as V;
    let band = |lookup, texture, at: u16, sampler, (layer, last)| Part {
        lookup,
        texture,
        cells: vec![rows(
            (at * BAND, BAND),
            sampler,
            ([-12.5, -2.0, layer, last], ALONG, DOWN),
        )],
    };
    let gathered = |lookup, at| band(lookup, RECTANGLE, at, REPEATED, (0.0, 3.0));
    let sheets = single(V::D2Array, [5, 3, 1], 4, Holds::Numbers);
    // Off a face's edges, so past none of its corners, where four texels do not
    // meet.
    let cube = Part {
        lookup: Lookup::Gathered,
        texture: single(V::Cube, [4, 4, 1], 6, Holds::Numbers),
        cells: faces(1, (2 * BAND, 4), 0.25),
    };
    let own = [[-8, 7], [3, 0], [0, -5], [1, 2]];
    [
        picture(
            9,
            vec![Part {
                lookup: Lookup::Offset([-3, 5]),
                texture: RECTANGLE,
                cells: bands([REPEATED, BORDERED], PAST),
            }],
        ),
        picture(
            10,
            vec![
                gathered(Lookup::Gathered, 0),
                band(Lookup::Gathered, sheets, 1, BORDERED, (1.85, 0.0)),
                cube,
            ],
        ),
        Sampled {
            capabilities: &[Capability::IMAGE_GATHER_EXTENDED],
            ..picture(
                11,
                vec![
                    gathered(Lookup::GatheredOffset([2, -3]), 0),
                    gathered(Lookup::GatheredComputed, 1),
                    gathered(Lookup::GatheredEach(own), 2),
                ],
            )
        },
    ]
}

/// A texture of `levels` levels, each of whose texels holds its number.
const fn levelled(dimension: ViewDimension, extent: [u16; 3], layers: u16, levels: u32) -> Texture {
    Texture {
        levels,
        ..single(dimension, extent, layers, Holds::Levels)
    }
}

/// Rows 32 to 35 of the picture of levels: which of a cube's its derivatives
/// give, and which its slopes.
fn cube_levels() -> [Part; 2] {
    let cube = levelled(ViewDimension::Cube, [32, 32, 1], 6, 6);
    // A pixel crosses so many texels of a face as each rate says; and, given its
    // slopes, the middle of the first.
    let across = |at: u16| 2.0 * RATES[usize::from(at)] / 32.0;
    let cells = [0u16, 1, 2].map(|at| {
        let corner = [at * BAND, 32];
        facing((3 * at % 5, 0), (corner, 4), across(at), NEAREST)
    });
    let sloped = Cell {
        rect: [3 * BAND, 32, 4, 4],
        from: [1.0, 0.0, 0.0, across(2)],
        across: STILL,
        down: STILL,
        sampler: NEAREST,
    };
    [
        plain(cube, cells.into()),
        Part {
            lookup: Lookup::Sloped,
            texture: cube,
            cells: vec![sloped],
        },
    ]
}

/// The pictures of which level is read.
fn levels() -> [Sampled; 3] {
    use ViewDimension as V;
    let square = levelled(V::D2, [16, 16, 1], 1, 5);
    let row = levelled(V::D1, [16, 1, 1], 1, 5);
    let sheets = levelled(V::D2Array, [16, 16, 1], 2, 5);
    let deep = levelled(V::D3, [8, 8, 8], 1, 4);
    let part = |lookup, texture, cells| Part {
        lookup,
        texture,
        cells,
    };
    let clamped = SamplerDesc {
        lod_bias: 1.0,
        lod_min: 1.75,
        lod_max: 3.25,
        ..NEAREST
    };
    let nearer = SamplerDesc {
        lod_bias: -1.5,
        ..NEAREST
    };
    let given = |at: u16| f32::from(at) * 0.7 - 0.7;
    let rate = |at: u16| RATES[usize::from(at)];
    let none = |_| 0.0;
    let [cubes, sloped] = cube_levels();
    let rows_apart = rated(8, NEAREST, none)
        .into_iter()
        .map(|cell| Cell {
            down: STILL,
            ..cell
        })
        .collect();
    let footprinted = [1, 2, 4].map(|most| SamplerDesc {
        max_anisotropy: most,
        ..SamplerDesc::LINEAR
    });
    [
        picture(
            12,
            vec![
                plain(square, rated(0, NEAREST, none)),
                part(
                    Lookup::Biased,
                    square,
                    rated(4, NEAREST, |at| if at < 2 { 1.0 } else { -2.0 }),
                ),
                plain(square, rated(8, clamped, none)),
                part(Lookup::Level, square, rated(12, NEAREST, given)),
                part(
                    Lookup::Sloped,
                    square,
                    rated(16, NEAREST, |at| rate(at) / 16.0),
                ),
                plain(deep, rated(20, NEAREST, none)),
                part(
                    Lookup::Sloped,
                    deep,
                    rated(24, NEAREST, |at| rate(at) / 8.0),
                ),
                plain(sheets, rated(28, NEAREST, none)),
                plain(square, rated(36, nearer, none)),
                cubes,
                sloped,
            ],
        ),
        Sampled {
            capabilities: &[Capability::SAMPLED1D],
            ..picture(
                13,
                vec![
                    plain(row, rated(0, NEAREST, none)),
                    part(Lookup::Level, row, rated(4, NEAREST, given)),
                    plain(levelled(V::D1Array, [16, 1, 1], 2, 5), rows_apart),
                ],
            )
        },
        Sampled {
            features: Features::SAMPLER_ANISOTROPY,
            ..picture(
                14,
                vec![plain(
                    Texture {
                        holds: Holds::LevelCodes,
                        ..square
                    },
                    footprints(&footprinted),
                )],
            )
        },
    ]
}

/// Every picture.
pub(super) fn sampled() -> Vec<Sampled> {
    let counted = [NEAREST, BORDERED].map(|sampler| SamplerDesc {
        unnormalized: true,
        lod_max: 0.0,
        ..sampler
    });
    let counted = Part {
        lookup: Lookup::Counted,
        texture: RECTANGLE,
        cells: bands(counted, PAST),
    };
    let compared = Part {
        lookup: Lookup::Compared,
        texture: single(ViewDimension::D2, [4, 1, 1], 1, Holds::Depths),
        cells: comparisons(),
    };
    wrapped()
        .into_iter()
        .chain(dimensions())
        .chain(apart())
        .chain(levels())
        .chain([picture(15, vec![counted]), picture(16, vec![compared])])
        .chain(filtered())
        .collect()
}

/// How many of a fragment's coordinates a texture of `dimension` is read by.
const fn axes(dimension: ViewDimension) -> u32 {
    match dimension {
        ViewDimension::D1 => 1,
        ViewDimension::D1Array | ViewDimension::D2 => 2,
        ViewDimension::D2Array | ViewDimension::D3 | ViewDimension::Cube => 3,
        ViewDimension::CubeArray => 4,
    }
}

impl Part {
    /// The shape a module declares of its texture, and how that is sampled.
    fn declared(&self) -> (ImageShape, SampleType, SamplerType) {
        use ViewDimension as V;
        let dimension = self.texture.dimension;
        let dim = match dimension {
            V::D1 | V::D1Array => Dim::DIM_1D,
            V::D2 | V::D2Array => Dim::DIM_2D,
            V::D3 => Dim::DIM_3D,
            V::Cube | V::CubeArray => Dim::CUBE,
        };
        let (component, sample, sampler) = match self.texture.holds {
            Holds::Numbers | Holds::Levels => {
                (Component::Uint, SampleType::Uint, SamplerType::Integer)
            }
            Holds::LevelCodes | Holds::Bits => {
                (Component::Float, SampleType::Float, SamplerType::Filtering)
            }
            Holds::Depths => (
                Component::Float,
                SampleType::UnfilterableDepth,
                SamplerType::NonFilteringComparison,
            ),
        };
        let shape = ImageShape {
            dim,
            arrayed: matches!(dimension, V::D1Array | V::D2Array | V::CubeArray),
            multisampled: false,
            component,
            format: ImageFormat::UNKNOWN,
        };
        let sampler = if self.lookup == Lookup::Counted {
            SamplerType::Unnormalized
        } else {
            sampler
        };
        (shape, sample, sampler)
    }

    /// The four a corner of `cell` is given, `along` and `down` of its
    /// rectangle: as the lookup reads them.
    fn given(&self, cell: &Cell, [along, down]: [f32; 2]) -> [f32; 4] {
        use ViewDimension as V;
        let [_, _, width, height] = cell.rect.map(f32::from);
        let mut at: [f32; 4] = core::array::from_fn(|axis| {
            cell.from[axis] + cell.across[axis] * along * width + cell.down[axis] * down * height
        });
        let spans = match self.texture.dimension {
            V::D1 | V::D1Array => 1,
            V::D2 | V::D2Array => 2,
            V::D3 => 3,
            V::Cube | V::CubeArray => 0,
        };
        if self.lookup != Lookup::Counted {
            for (axis, texels) in at.iter_mut().zip(self.texture.extent).take(spans) {
                *axis /= f32::from(texels);
            }
        }
        at
    }

    /// Its fragment stage: its lookup, and what that reads as words.
    fn stage(&self) -> Result<Admitted, BuildError> {
        let (shape, ..) = self.declared();
        let mut b = Builder::new(Version::OLDEST, 0)?;
        b.capability(Capability::SHADER)?;
        match self.texture.dimension {
            ViewDimension::D1 | ViewDimension::D1Array => b.capability(Capability::SAMPLED1D)?,
            ViewDimension::CubeArray => b.capability(Capability::SAMPLED_CUBE_ARRAY)?,
            _ => {}
        }
        if matches!(
            self.lookup,
            Lookup::GatheredComputed | Lookup::GatheredEach(_)
        ) {
            b.capability(Capability::IMAGE_GATHER_EXTENDED)?;
        }
        let (float, uint) = (b.float(32)?, b.int(32, false)?);
        let (v4, v4uint) = (b.vector(float, 4)?, b.vector(uint, 4)?);
        let whole = shape.component == Component::Uint;
        let image = b.image(&ImageType {
            sampled: if whole { uint } else { float },
            dim: shape.dim,
            depth: u32::from(self.lookup == Lookup::Compared),
            arrayed: shape.arrayed,
            multisampled: false,
            storage: false,
            format: shape.format,
        })?;
        let sampled = b.sampled_image(image)?;
        let texture = resource(&mut b, sampled, 0)?;
        let given = located(&mut b, (StorageClass::INPUT, v4), 0)?;
        let written = located(&mut b, (StorageClass::OUTPUT, v4uint), 0)?;
        let (void, main) = (b.void()?, b.id()?);
        b.define(main, void, &[], |f, _| {
            let texture = f.op(Op::LOAD, sampled, &[texture])?;
            let given = f.op(Op::LOAD, v4, &[given])?;
            let read = self.read(f, texture, given, if whole { v4uint } else { v4 })?;
            let shown = if whole {
                read
            } else {
                let (scale, half) = (
                    f.module().real(self.texture.holds.scale())?,
                    f.module().real(0.5)?,
                );
                let halves = f.op(Op::COMPOSITE_CONSTRUCT, v4, &[half; 4])?;
                let scaled = f.op(Op::VECTOR_TIMES_SCALAR, v4, &[read, scale])?;
                let nearest = f.op(Op::F_ADD, v4, &[scaled, halves])?;
                f.op(Op::CONVERT_F_TO_U, v4uint, &[nearest])?
            };
            f.emit(Op::STORE, &[written, shown])?;
            f.emit(Op::RETURN, &[])
        })?;
        b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[given, written])?;
        b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
        b.finish()
    }

    /// What its lookup reads of `texture` as a `result`, given the four `given`.
    fn read(
        &self,
        f: &mut Function<'_>,
        texture: Id,
        given: Id,
        result: Id,
    ) -> Result<Id, BuildError> {
        let float = f.module().float(32)?;
        let int = f.module().int(32, true)?;
        let v2int = f.module().vector(int, 2)?;
        let mut parts = [given; 4];
        for (at, part) in (0..).zip(&mut parts) {
            let of = [Arg::Id(given), Arg::Word(at)];
            *part = f.op_args(Op::COMPOSITE_EXTRACT, float, &of)?;
        }
        let axes = axes(self.texture.dimension);
        let last = parts[3];
        let coordinate = if axes == 1 {
            parts[0]
        } else {
            let vector = f.module().vector(float, axes)?;
            f.op(Op::COMPOSITE_CONSTRUCT, vector, &parts[..axes as usize])?
        };
        let nought = f.module().real(0.0)?;
        let offset = |f: &mut Function<'_>, [x, y]: [i32; 2]| {
            let b = f.module();
            let parts = [b.sint(x)?, b.sint(y)?];
            b.constant_composite(v2int, &parts)
        };
        let of = [Arg::Id(texture), Arg::Id(coordinate)];
        let with = |more: &[Arg<'static>]| [&of[..], more].concat();
        let word = |operands: ImageOperands| Arg::Word(operands.0);
        let first = Arg::Id(f.module().sint(0)?);
        match self.lookup {
            Lookup::Plain => f.op_args(Op::IMAGE_SAMPLE_IMPLICIT_LOD, result, &of),
            Lookup::Biased => {
                let operands = with(&[word(ImageOperands::BIAS), Arg::Id(last)]);
                f.op_args(Op::IMAGE_SAMPLE_IMPLICIT_LOD, result, &operands)
            }
            Lookup::Offset(by) => {
                let by = Arg::Id(offset(f, by)?);
                let operands = with(&[word(ImageOperands::CONST_OFFSET), by]);
                f.op_args(Op::IMAGE_SAMPLE_IMPLICIT_LOD, result, &operands)
            }
            Lookup::Level | Lookup::Counted => {
                let level = if self.lookup == Lookup::Level {
                    last
                } else {
                    nought
                };
                let operands = with(&[word(ImageOperands::LOD), Arg::Id(level)]);
                f.op_args(Op::IMAGE_SAMPLE_EXPLICIT_LOD, result, &operands)
            }
            Lookup::Sloped => {
                // On the first face of a cube, what is along it is its third
                // axis; what is down, as elsewhere, the second.
                let along = if self.texture.dimension == ViewDimension::Cube {
                    [nought, nought, last]
                } else {
                    [last, nought, nought]
                };
                let vector = f.module().vector(float, axes)?;
                let slope = |f: &mut Function<'_>, by: [Id; 3]| {
                    f.op(Op::COMPOSITE_CONSTRUCT, vector, &by[..axes as usize])
                };
                let along = Arg::Id(slope(f, along)?);
                let down = Arg::Id(slope(f, [nought, last, nought])?);
                let operands = with(&[word(ImageOperands::GRAD), along, down]);
                f.op_args(Op::IMAGE_SAMPLE_EXPLICIT_LOD, result, &operands)
            }
            Lookup::Gathered => f.op_args(Op::IMAGE_GATHER, result, &with(&[first])),
            Lookup::GatheredOffset(by) => {
                let by = Arg::Id(offset(f, by)?);
                let operands = with(&[first, word(ImageOperands::CONST_OFFSET), by]);
                f.op_args(Op::IMAGE_GATHER, result, &operands)
            }
            Lookup::GatheredComputed => {
                let along = f.op(Op::CONVERT_F_TO_S, int, &[last])?;
                let up = f.op(Op::S_NEGATE, int, &[along])?;
                let by = f.op(Op::COMPOSITE_CONSTRUCT, v2int, &[along, up])?;
                let operands = with(&[first, word(ImageOperands::OFFSET), Arg::Id(by)]);
                f.op_args(Op::IMAGE_GATHER, result, &operands)
            }
            Lookup::GatheredEach(each) => {
                let mut all = [nought; 4];
                for (to, by) in all.iter_mut().zip(each) {
                    *to = offset(f, by)?;
                }
                let four = f.module().uint(4)?;
                let array = f.module().array(v2int, four)?;
                let all = Arg::Id(f.module().constant_composite(array, &all)?);
                let operands = with(&[first, word(ImageOperands::CONST_OFFSETS), all]);
                f.op_args(Op::IMAGE_GATHER, result, &operands)
            }
            Lookup::Compared => {
                let level = Arg::Id(nought);
                let operands = with(&[Arg::Id(last), word(ImageOperands::LOD), level]);
                let passed = f.op_args(Op::IMAGE_SAMPLE_DREF_EXPLICIT_LOD, float, &operands)?;
                let one = f.module().real(1.0)?;
                let parts = [passed, nought, nought, one];
                f.op(Op::COMPOSITE_CONSTRUCT, result, &parts)
            }
        }
    }
}

/// The bytes of one of a vertex buffer's elements: a pixel's corner, and the
/// four given there.
const STRIDE: u32 = 24;

/// The vertex stage: each corner at its pixel, and the four it is given.
fn placing() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let float = b.float(32)?;
    let (v2, v4) = (b.vector(float, 2)?, b.vector(float, 4)?);
    let (input, output) = (StorageClass::INPUT, StorageClass::OUTPUT);
    let corner = located(&mut b, (input, v2), 0)?;
    let four = located(&mut b, (input, v4), 1)?;
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let passed = located(&mut b, (output, v4), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let corner = f.op(Op::LOAD, v2, &[corner])?;
        let pixel = [part(f, float, corner, 0)?, part(f, float, corner, 1)?];
        let middle = f.module().real(0.5)?;
        let place = in_clip_space(f, (VIEWED, pixel), (middle, None))?;
        f.emit(Op::STORE, &[position, place])?;
        let given = f.op(Op::LOAD, v4, &[four])?;
        f.emit(Op::STORE, &[passed, given])?;
        f.emit(Op::RETURN, &[])
    })?;
    let interface = [corner, four, position, passed];
    b.entry_point(ExecutionModel::VERTEX, main, "main", &interface)?;
    b.finish()
}

/// A texture made and filled, and a view of all of it.
struct Made {
    _memory: Allocation,
    _image: Image,
    view: ImageView,
}

/// `texture`, every level of it filled.
fn made(work: &Work<'_>, texture: &Texture) -> Result<Made, Error> {
    use ViewDimension as V;
    let format = texture.holds.format();
    let bytes = format
        .copy_bytes(format.aspects())
        .ok_or(Error::Malformed)?;
    let size = usize::try_from(bytes).map_err(|_| Error::TooLarge)?;
    let layers = u32::from(texture.layers);
    let extent = |[width, height, depth]: [u32; 3]| Extent3d {
        width,
        height,
        depth,
    };
    let (memory, image) = placed(
        work.context,
        &ImageDesc {
            dimension: match texture.dimension {
                V::D1 | V::D1Array => ImageDimension::D1,
                V::D3 => ImageDimension::D3,
                _ => ImageDimension::D2,
            },
            format,
            extent: extent(texels(texture, 0)),
            mip_levels: texture.levels,
            array_layers: layers,
            samples: 1,
            usage: ImageUsage::SAMPLED.with(ImageUsage::TRANSFER_DST),
        },
    )?;
    let (mut held, mut regions) = (Vec::new(), Vec::new());
    for level in 0..texture.levels {
        let [width, height, depth] = texels(texture, level);
        regions.push(BufferImageCopy {
            buffer_offset: u64::try_from(held.len()).map_err(|_| Error::TooLarge)?,
            bytes_per_row: width * bytes,
            rows_per_image: height,
            image: ImageSubresource {
                aspect: format.aspects(),
                level,
                base_layer: 0,
                layers,
            },
            origin: Origin3d { x: 0, y: 0, z: 0 },
            extent: extent([width, height, depth]),
        });
        for at in 0..layers * depth * height * width {
            let (row, x) = (at / width, at % width);
            let (slice, y) = (row / height, row % height);
            let (layer, z) = (slice / depth, slice % depth);
            let bytes = texel(texture, (level, layer), [x, y, z]);
            held.extend(bytes.into_iter().take(size));
        }
        // A copy starts a word in, whatever a texel takes.
        held.resize(held.len().next_multiple_of(4), 0);
    }
    let (_staging, filled) = work.holding(&held, BufferUsage::TRANSFER_SRC)?;
    let mut commands = work.context.command_buffer();
    commands.copy_buffer_to_image(&filled, &image, &regions)?;
    work.copy(&commands)?;
    let view = work.context.create_image_view(
        &image,
        &ImageViewDesc {
            format,
            dimension: texture.dimension,
            range: ImageRange {
                aspects: format.aspects(),
                base_level: 0,
                levels: texture.levels,
                base_layer: 0,
                layers,
            },
        },
    )?;
    Ok(Made {
        _memory: memory,
        _image: image,
        view,
    })
}

/// A part ready to draw: its pipeline, its corners, and which of its sets each
/// cell reads through.
struct Ready {
    pipeline: RenderPipeline,
    corners: Held,
    sets: Vec<BindSet>,
    through: Vec<usize>,
    _texture: Made,
    _samplers: Vec<Sampler>,
}

impl Part {
    fn ready(&self, work: &Work<'_>, vertex: &ShaderModule) -> Result<Ready, Error> {
        let context = work.context;
        let (shape, sample, sampler) = self.declared();
        let layout = context.create_bind_set_layout(&[LayoutBinding {
            binding: 0,
            kind: DescriptorType::CombinedImageSampler(shape, sample, sampler),
            count: 1,
            access: Access::READ,
            stages: Stages::FRAGMENT,
        }])?;
        let laid_out = context.create_pipeline_layout(&[&layout], PushConstants::NONE)?;
        let fragment = module(context, self.stage())?;
        let pipeline = work.varied(&Fixed {
            shades: Shades::Both(vertex, &fragment),
            layout: Some(&laid_out),
            vertex_buffers: &[VertexBuffer {
                stride: STRIDE,
                step: VertexStep::Vertex,
                attributes: &[
                    attribute(0, Format::Rg32Float, 0),
                    attribute(1, Format::Rgba32Float, 8),
                ],
            }],
            ..Fixed::plain(Topology::TriangleStrip, &[whole(MEASURED)])
        })?;
        let texture = made(work, &self.texture)?;
        let mut descriptions: Vec<SamplerDesc> = Vec::new();
        let (mut through, mut words) = (Vec::new(), Vec::new());
        for cell in &self.cells {
            let known = descriptions.iter().position(|of| *of == cell.sampler);
            through.push(known.unwrap_or(descriptions.len()));
            if known.is_none() {
                descriptions.push(cell.sampler);
            }
            let [left, top, width, height] = cell.rect.map(f32::from);
            for [along, down] in [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]] {
                words.extend([left + along * width, top + down * height].map(f32::to_bits));
                words.extend(self.given(cell, [along, down]).map(f32::to_bits));
            }
        }
        let samplers: Vec<Sampler> = descriptions
            .iter()
            .map(|of| context.create_sampler(of))
            .collect::<Result<_, _>>()?;
        let sets: Vec<BindSet> = samplers
            .iter()
            .map(|sampler| {
                let resources = [Resource::ImageSampler(&texture.view, sampler)];
                context.create_bind_set(&layout, &in_binding_order(&resources))
            })
            .collect::<Result<_, _>>()?;
        Ok(Ready {
            pipeline,
            corners: work.holding(&bytes_of(&words), BufferUsage::VERTEX)?,
            sets,
            through,
            _texture: texture,
            _samplers: samplers,
        })
    }
}

impl Sampled {
    /// Whether `work`'s device states all it takes.
    fn stated(&self, work: &Work<'_>) -> bool {
        let sampled = |part: &Part| {
            let mut uses = FormatFeatures::SAMPLED;
            if part.declared().2 == SamplerType::Filtering {
                uses = uses.with(FormatFeatures::FILTERED);
            }
            work.states(part.texture.holds.format(), uses)
        };
        self.capabilities.iter().all(|&of| work.runs(of))
            && work.offers(self.features)
            && self.parts.iter().all(sampled)
    }

    fn left(&self, work: &Work<'_>, vertex: &ShaderModule) -> Result<Vec<Picture>, Error> {
        let parts: Vec<Ready> = self
            .parts
            .iter()
            .map(|part| part.ready(work, vertex))
            .collect::<Result<_, _>>()?;
        work.measured(self.name, |drawer| {
            for part in &parts {
                let bound = [(&part.corners.1, 0)];
                for (at, &through) in (0..).zip(&part.through) {
                    let sets = [part.sets.get(through).ok_or(Error::TooMany)?];
                    let cell = Draw {
                        sets: &sets,
                        ..PLAINLY.draw(&part.pipeline, &bound)
                    };
                    drawer.draw(&cell, SQUARE * at..SQUARE * (at + 1), 0..1)?;
                }
            }
            Ok(())
        })
    }
}

/// What each picture's samples read, of those the device states all of.
pub(super) fn pictures(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    if !work.states(MEASURED, asked(1)) {
        return Ok(Vec::new());
    }
    let vertex = module(work.context, placing())?;
    let mut left = Vec::new();
    for sampled in sampled() {
        if sampled.stated(work) {
            left.extend(sampled.left(work, &vertex)?);
        }
    }
    Ok(left)
}

#[cfg(test)]
#[path = "samples_tests.rs"]
mod tests;
