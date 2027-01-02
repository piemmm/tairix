//! The pipelines the scene is drawn with, made once for a window's encoding.

use tairix_gpu::kit::{Drawing, Kit, Program};
use tairix_gpu::{
    Blend, BlendFactor, BlendOp, ColourMask, ColourTarget, CompareOp, DepthStencilState, Error,
    Format, SampleType, SamplerType, Topology, VertexAttribute, VertexBuffer, VertexStep,
};
use tairix_shaders::draws::{Drawn, COVERING};
use tairix_spirv::SpecValue;

use super::{CAST_DEPTHS, LIGHT, MIRROR, SAMPLES};
use crate::crag::CORNER_BYTES;
use crate::shaders::switch::{BESIDE, CLOSE, MIRRORED, NIGHT, SHORE, STREAMED, SUNK, VARIED};
use crate::shaders::{self, bound, grass, land, rock, sea, solid, stars};
use crate::solid::Corner;

/// Light added to what is drawn.
const ADDED: Blend = Blend {
    source_color: BlendFactor::One,
    destination_color: BlendFactor::One,
    color: BlendOp::Add,
    source_alpha: BlendFactor::Zero,
    destination_alpha: BlendFactor::One,
    alpha: BlendOp::Add,
};

/// One of a thing for each way a switch may be: off, then on.
pub(super) type Either<T> = [T; 2];

/// What the scene is drawn with.
#[derive(Debug)]
pub(super) struct Programs {
    /// The tower and the rocks as the light sees them.
    pub(super) cast: Program,
    pub(super) rock_cast: Program,
    /// What hides the rest of the scene, depths alone: a floor the sea covers, and the land a
    /// little under itself, as it is and as the sea mirrors it.
    pub(super) floor: Program,
    pub(super) sunk: Program,
    pub(super) mirrored_sunk: Program,
    /// The land, by whether anything but turf shows in it, whether a shadow may fall on it
    /// and whether the lamp burns; and as the sea mirrors it, by the last.
    pub(super) land: Either<Either<Either<Program>>>,
    pub(super) mirrored_land: Either<Program>,
    /// The tower; and the rocks beside the eye, those a shadow may show across, and those
    /// too small to show one.
    pub(super) painted: Either<Program>,
    pub(super) mirrored_painted: Either<Program>,
    pub(super) rocks: [Either<Program>; 3],
    pub(super) mirrored_rocks: Either<Program>,
    /// The turf, by whether a shadow may fall on it.
    pub(super) grass: Either<Either<Program>>,
    /// The sea, by whether the shore shows in it.
    pub(super) sea: Either<Either<Program>>,
    pub(super) far: Program,
    pub(super) gulls: Program,
    pub(super) sky: Program,
    pub(super) stars: Program,
    pub(super) moon: Program,
    pub(super) beam: Program,
    pub(super) flare: Program,
    pub(super) halved: Program,
    pub(super) brightest: Program,
    pub(super) gather: Program,
    pub(super) spread: Program,
    pub(super) shafts: Program,
    /// By whether light streams from the sun.
    pub(super) finish: Either<Program>,
}

/// What `make` makes with a switch off, and on.
fn either<T>(mut make: impl FnMut(bool) -> Result<T, Error>) -> Result<Either<T>, Error> {
    Ok([make(false)?, make(true)?])
}

/// Everything nearer is drawn over what is farther, and at the farthest over nothing.
const fn tested(format: Format, writes: bool) -> DepthStencilState {
    DepthStencilState {
        format,
        depth_compare: CompareOp::GreaterOrEqual,
        depth_write: writes,
        stencil: None,
    }
}

const fn read(location: u32, format: Format, offset: u32) -> VertexAttribute {
    VertexAttribute {
        location,
        format,
        offset,
    }
}

/// A shape's corners, as they are kept.
const CORNERS: [VertexAttribute; 3] = [
    read(solid::AT, Format::Rgba32Float, 0),
    read(solid::FACING, Format::Rgba8Snorm, 16),
    read(solid::COLOUR, Format::Rgba8Unorm, 20),
];
/// Where one of it stands.
const STANDS: [VertexAttribute; 2] = [
    read(solid::STANDS, Format::Rgba32Float, 0),
    read(solid::TURNED, Format::Rgba32Float, 16),
];
/// A rock's corners, and where it lies.
const FACES: [VertexAttribute; 3] = [
    read(rock::AT, Format::Rgba32Float, 0),
    read(rock::LOOKS, Format::Rgba32Float, 16),
    read(rock::ACROSS, Format::R32Float, 32),
];
const LIES: [VertexAttribute; 2] = [
    read(rock::LIES, Format::Rgba32Float, 0),
    read(rock::TURNED, Format::Rgba32Float, 16),
];
const PLACES: [VertexAttribute; 1] = [read(land::PLACE, Format::Rg16Float, 0)];
const LAIDS: [VertexAttribute; 1] = [read(land::LAID, Format::Rgba32Float, 0)];
/// A vertex of the sea's rings, and what the sea is told of the frame.
const RINGS: [VertexAttribute; 1] = [read(sea::RING, Format::Rgba32Float, 0)];
const TOLD: [VertexAttribute; 2] = [
    read(sea::COME, Format::Rgba32Float, 0),
    read(sea::HIDES, Format::R32Float, 16),
];
/// A corner of a blade, and where its square is laid.
const BLADES: [VertexAttribute; 3] = [
    read(grass::STANDS, Format::Rg16Unorm, 0),
    read(grass::GROWS, Format::Rgba8Unorm, 4),
    read(grass::LOOKS, Format::Rgba8Unorm, 8),
];
const SQUARES: [VertexAttribute; 2] = [
    read(grass::LAID, Format::Rgba32Float, 0),
    read(grass::WAYS, Format::Rgba32Float, 16),
];
const WAYS: [VertexAttribute; 2] = [
    read(stars::WAY, Format::Rgba32Float, 0),
    read(stars::COLOUR, Format::Rgba32Float, 16),
];

const fn buffer(stride: u32, step: VertexStep, attributes: &[VertexAttribute]) -> VertexBuffer<'_> {
    VertexBuffer {
        stride,
        step,
        attributes,
    }
}

/// The buffers each kind of shape is read from: its corners, and where each of it stands.
const SOLIDS: [VertexBuffer<'_>; 2] = [
    buffer(Corner::BYTES, VertexStep::Vertex, &CORNERS),
    buffer(32, VertexStep::Instance, &STANDS),
];
const ROCKS: [VertexBuffer<'_>; 2] = [
    buffer(CORNER_BYTES, VertexStep::Vertex, &FACES),
    buffer(32, VertexStep::Instance, &LIES),
];
const PATCHES: [VertexBuffer<'_>; 2] = [
    buffer(4, VertexStep::Vertex, &PLACES),
    buffer(16, VertexStep::Instance, &LAIDS),
];
const TURF: [VertexBuffer<'_>; 2] = [
    buffer(12, VertexStep::Vertex, &BLADES),
    buffer(32, VertexStep::Instance, &SQUARES),
];
const SEAS: [VertexBuffer<'_>; 2] = [
    buffer(16, VertexStep::Vertex, &RINGS),
    buffer(20, VertexStep::Instance, &TOLD),
];
const LIGHTS: [VertexBuffer<'_>; 1] = [buffer(32, VertexStep::Instance, &WAYS)];

/// The bindings that are compared with rather than filtered: a device need filter no depths.
const COMPARED: [(u32, SampleType, SamplerType); 1] = [(
    bound::CAST,
    SampleType::UnfilterableDepth,
    SamplerType::NonFilteringComparison,
)];

/// A vertex program and the fragment program after it.
type Stages<'a> = [&'a Drawn; 2];

/// What the scene's programs have in common.
struct Making<'k> {
    kit: &'k Kit,
    depth: Format,
}

impl Making<'_> {
    /// A program of the scene's own pass.
    fn scene<'a>(&self, [vertex, fragment]: Stages<'a>) -> Drawing<'a> {
        Drawing {
            depths: Some(tested(self.depth, true)),
            samples: SAMPLES,
            sampled: &COMPARED,
            ..Drawing::new(
                vertex.spirv,
                Some(fragment.spirv),
                Some(ColourTarget::new(LIGHT, None)),
            )
        }
    }

    /// One reading `buffers`, by the `switches` of its vertices and of its fragments.
    fn part(
        &self,
        stages: Stages<'_>,
        buffers: &[VertexBuffer<'_>],
        switches: [&[SpecValue]; 2],
    ) -> Result<Program, Error> {
        self.kit.program(&Drawing {
            buffers,
            switches,
            ..self.scene(stages)
        })
    }

    /// The same as the sea mirrors it, by day and by night: one sample to a pixel, and no
    /// shadow cast across it. Its fragments know the first `knows` switches.
    fn mirrored(
        &self,
        stages: Stages<'_>,
        buffers: &[VertexBuffer<'_>],
        knows: usize,
    ) -> Result<Either<Program>, Error> {
        either(|night| {
            self.kit.program(&Drawing {
                buffers,
                samples: 1,
                target: Some(ColourTarget::new(MIRROR, None)),
                switches: [
                    &on([(MIRRORED, true)]),
                    &on([(NIGHT, night), (MIRRORED, true), (VARIED, true)])[..knows],
                ],
                ..self.scene(stages)
            })
        })
    }

    /// What `vertex` makes of `buffers` by its `switches`, its depths alone, in a pass of so
    /// many `samples` onto `format`.
    fn hiding(
        &self,
        (vertex, switches): (&Drawn, &[SpecValue]),
        buffers: &[VertexBuffer<'_>],
        (format, samples): (Format, u32),
    ) -> Result<Program, Error> {
        let target = ColourTarget {
            write_mask: ColourMask::NONE,
            ..ColourTarget::new(format, None)
        };
        self.kit.program(&Drawing {
            buffers,
            depths: Some(tested(self.depth, true)),
            samples,
            switches: [switches, &[]],
            ..Drawing::new(vertex.spirv, None, Some(target))
        })
    }

    /// The rocks, by day and by night: `beside` the eye or not, and `close` enough for a
    /// shadow to show across one.
    fn rocks(&self, beside: bool, close: bool) -> Result<Either<Program>, Error> {
        either(|night| {
            let of = on([(CLOSE, close), (NIGHT, night), (BESIDE, beside)]);
            self.part(ROCK, &ROCKS, [&on([(CLOSE, close)]), &of])
        })
    }

    /// A light, hidden by what stands before it and hiding nothing itself.
    fn light(
        &self,
        stages: Stages<'_>,
        buffers: &[VertexBuffer<'_>],
        blend: Blend,
    ) -> Result<Program, Error> {
        self.kit.program(&Drawing {
            buffers,
            depths: Some(tested(self.depth, false)),
            topology: Topology::TriangleStrip,
            target: Some(ColourTarget::new(LIGHT, Some(blend))),
            ..self.scene(stages)
        })
    }

    /// What the light sees of a shape.
    fn cast(&self, vertex: &Drawn, buffers: &[VertexBuffer<'_>]) -> Result<Program, Error> {
        self.kit.program(&Drawing {
            buffers,
            depths: Some(tested(CAST_DEPTHS, true)),
            ..Drawing::new(vertex.spirv, None, None)
        })
    }

    /// One that makes an image of another.
    fn image(
        &self,
        fragment: &Drawn,
        format: Format,
        blend: Option<Blend>,
    ) -> Result<Program, Error> {
        let target = Some(ColourTarget::new(format, blend));
        self.kit
            .program(&Drawing::new(COVERING.spirv, Some(fragment.spirv), target))
    }
}

const LAND: Stages<'_> = [&shaders::LAND_VERTEX, &shaders::LAND_FRAGMENT];
const PAINTED: Stages<'_> = [&shaders::SOLID_VERTEX, &shaders::PAINTED];
const ROCK: Stages<'_> = [&shaders::ROCK_VERTEX, &shaders::ROCK];
const SEA: Stages<'_> = [&shaders::SEA_VERTEX, &shaders::SEA_FRAGMENT];
const GRASS: Stages<'_> = [&shaders::GRASS_VERTEX, &shaders::SHOWN];
const FAR: Stages<'_> = [&shaders::FAR_VERTEX, &shaders::SHOWN];
const GULLS: Stages<'_> = [&shaders::GULL_VERTEX, &shaders::SHOWN];

impl Programs {
    pub(super) fn new(kit: &Kit, depth: Format, window: Format) -> Result<Self, Error> {
        let making = Making { kit, depth };
        let corners = [
            buffer(Corner::BYTES, VertexStep::Vertex, &CORNERS[..1]),
            buffer(32, VertexStep::Instance, &STANDS[..1]),
        ];
        let faces = [
            buffer(CORNER_BYTES, VertexStep::Vertex, &FACES[..1]),
            buffer(32, VertexStep::Instance, &LIES),
        ];
        Ok(Self {
            cast: making.cast(&shaders::CAST, &corners)?,
            rock_cast: making.cast(&shaders::ROCK_CAST, &faces)?,
            floor: making.hiding((&shaders::SEA_FLOOR, &[]), &[], (LIGHT, SAMPLES))?,
            sunk: making.hiding(
                (&shaders::LAND_VERTEX, &on([(SUNK, true)])),
                &PATCHES,
                (LIGHT, SAMPLES),
            )?,
            mirrored_sunk: making.hiding(
                (&shaders::LAND_VERTEX, &on([(SUNK, true), (MIRRORED, true)])),
                &PATCHES,
                (MIRROR, 1),
            )?,
            land: either(|varied| {
                either(|close| {
                    either(|night| {
                        let of = on([(VARIED, varied), (CLOSE, close), (NIGHT, night)]);
                        making.part(LAND, &PATCHES, [&[], &of])
                    })
                })
            })?,
            mirrored_land: making.mirrored(LAND, &PATCHES, 3)?,
            painted: either(|night| {
                let of = on([(CLOSE, true), (NIGHT, night)]);
                making.part(PAINTED, &SOLIDS, [&[], &of])
            })?,
            mirrored_painted: making.mirrored(PAINTED, &SOLIDS, 1)?,
            rocks: [
                making.rocks(true, true)?,
                making.rocks(false, true)?,
                making.rocks(false, false)?,
            ],
            mirrored_rocks: making.mirrored(ROCK, &ROCKS, 1)?,
            grass: either(|close| {
                either(|night| {
                    let of = on([(CLOSE, close), (NIGHT, night)]);
                    making.part(GRASS, &TURF, [&of, &[]])
                })
            })?,
            sea: either(|shore| {
                either(|night| {
                    let of = on([(SHORE, shore), (NIGHT, night)]);
                    making.part(SEA, &SEAS, [&[], &of])
                })
            })?,
            far: making.part(FAR, &SOLIDS[..1], [&[], &[]])?,
            gulls: making.part(GULLS, &[], [&[], &[]])?,
            sky: kit.program(&Drawing {
                depths: Some(tested(depth, false)),
                ..making.scene([&shaders::SKY_VERTEX, &shaders::SKY_FRAGMENT])
            })?,
            stars: making.light([&shaders::STAR_VERTEX, &shaders::STAR], &LIGHTS, ADDED)?,
            moon: making.light(
                [&shaders::MOON_VERTEX, &shaders::MOON],
                &LIGHTS,
                Blend::STRAIGHT_OVER,
            )?,
            beam: making.light([&shaders::BEAM_VERTEX, &shaders::BEAM], &[], ADDED)?,
            flare: making.light([&shaders::FLARE_VERTEX, &shaders::FLARE], &[], ADDED)?,
            halved: making.image(&shaders::HALVED, MIRROR, None)?,
            brightest: making.image(&shaders::BRIGHTEST, LIGHT, None)?,
            gather: making.image(&shaders::GATHER, LIGHT, None)?,
            spread: making.image(&shaders::SPREAD, LIGHT, Some(ADDED))?,
            shafts: making.image(&shaders::SHAFTS, LIGHT, None)?,
            finish: either(|streamed| {
                let target = Some(ColourTarget::new(window, None));
                kit.program(&Drawing {
                    switches: [&[], &on([(STREAMED, streamed)])],
                    ..Drawing::new(COVERING.spirv, Some(shaders::FINISH.spirv), target)
                })
            })?,
        })
    }
}

/// The switches `which`, each on where it says.
fn on<const N: usize>(which: [(u32, bool); N]) -> [SpecValue; N] {
    which.map(|(id, on)| SpecValue {
        id,
        bits: u64::from(on),
    })
}
