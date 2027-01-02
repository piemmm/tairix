//! The pipelines a frame is drawn with, made once for a window's encoding, and what makes
//! the images its frames are drawn in.

use alloc::sync::Arc;

use tairix_gpu::kit::{flat, nearness, Drawing, Kit, Picture, Program};
use tairix_gpu::{
    AddressMode, BindSet, Blend, ColourTarget, CompareOp, Context, DepthStencilState, Device,
    Error, Filter, Format, ImageDesc, ImageUsage, ImageView, Resource, SampleType, Sampler,
    SamplerDesc, SamplerType, VertexAttribute, VertexBuffer, VertexStep,
};
use tairix_shaders::draws::{Drawn, COVERING};
use tairix_wintersun_art::material::MIP_LEVELS;

use super::materials::Materials;
use super::meshes::VERTEX_BYTES;
use super::pieces::CORNER_BYTES;
use super::shaders::ground::{self, Kind};
use super::shaders::{view, GROUND, PAINTED, PIECE, SKY, STRETCHED};

/// The samples each pixel is drawn by.
const SAMPLES: u32 = 4;

/// How the ground's fragments read its tiles and the sun's gains: a texel at a time.
const STEPPED: [(u32, SampleType, SamplerType); 2] = [
    (ground::TILES, SampleType::Float, SamplerType::NonFiltering),
    (ground::TINTS, SampleType::Float, SamplerType::NonFiltering),
];

/// What of a vertex of the ground is read where.
const VERTEX: [VertexAttribute; 3] = [
    words(ground::PLACE, Format::Rgba32Sint),
    words(ground::QUAD, Format::Rgba32Uint),
    words(ground::WEIGHTS, Format::Rgba32Uint),
];

/// The same of a corner of a figure's piece: no format holds three singles, so its stage
/// takes the first of four.
const CORNER: [VertexAttribute; 2] = [
    VertexAttribute {
        location: view::PLACE,
        format: Format::Rgba32Float,
        offset: 0,
    },
    VertexAttribute {
        location: view::COLOUR,
        format: Format::Rgba8Unorm,
        offset: 12,
    },
];

/// The four words at `location`, which lie in its order.
const fn words(location: u32, format: Format) -> VertexAttribute {
    VertexAttribute {
        location,
        format,
        offset: 16 * location,
    }
}

const fn buffer(stride: u32, attributes: &[VertexAttribute]) -> VertexBuffer<'_> {
    VertexBuffer {
        stride,
        step: VertexStep::Vertex,
        attributes,
    }
}

/// What a window's frames are drawn with, for as long as it is open.
#[derive(Debug)]
pub struct Passes {
    kit: Kit,
    format: Format,
    depth: Format,
    plain: Program,
    blended: Program,
    upright: Program,
    sky: Program,
    figures: Program,
    stretched: Program,
    tiled: Sampler,
    stepped: Sampler,
    smooth: Sampler,
}

/// The images frames of one extent are drawn in, on their way to a window of one extent.
#[derive(Debug)]
pub struct Targets {
    pub(super) extent: (u32, u32),
    pub(super) window: (u32, u32),
    pub(super) samples: Picture,
    pub(super) depths: Picture,
    /// The frame a window of another extent is given stretched, and it bound.
    pub(super) reduced: Option<(Picture, BindSet)>,
}

impl Passes {
    /// Every pass that draws a window whose frames are encoded as `format`, on `device` in
    /// `context`.
    ///
    /// # Errors
    ///
    /// The device's refusal of a program or a sampler: one that cannot draw a frame
    /// refuses some part of it here.
    pub(super) fn new(
        (device, context): (&Device, &Arc<Context>),
        format: Format,
    ) -> Result<Self, Error> {
        let kit = Kit::new(device, context)?;
        // In twenty-four bits a step a thousand cells off, where the fog has closed two
        // thirds of the view, is a quarter of a cell.
        let depth = nearness(device)?;
        // How a stage's fragments are laid over what the samples hold.
        let onto = |[vertex, fragment]: [Drawn; 2], blend| Drawing {
            samples: SAMPLES,
            ..Drawing::new(
                vertex.spirv,
                Some(fragment.spirv),
                Some(ColourTarget::new(format, blend)),
            )
        };
        let tested = |depth_compare, depth_write| {
            Some(DepthStencilState {
                format: depth,
                depth_compare,
                depth_write,
                stencil: None,
            })
        };
        let [plain, blended, upright] = GROUND.map(|(kind, stages)| {
            // A plain quad has one ground, whose weight is all of it.
            let read = match kind {
                Kind::Plain => &VERTEX[..2],
                Kind::Blended | Kind::Upright => &VERTEX,
            };
            kit.program(&Drawing {
                buffers: &[buffer(VERTEX_BYTES, read)],
                depths: tested(CompareOp::Greater, true),
                sampled: &STEPPED,
                ..onto(stages, None)
            })
        });
        let sky = kit.program(&Drawing {
            // It lies at the farthest depth, which only what nothing covers holds.
            depths: tested(CompareOp::GreaterOrEqual, false),
            ..onto([COVERING, SKY], None)
        })?;
        let figures = kit.program(&Drawing {
            buffers: &[buffer(CORNER_BYTES, &CORNER)],
            depths: tested(CompareOp::Greater, false),
            // By its own alpha, which leaves the window opaque.
            ..onto([PIECE, PAINTED], Some(Blend::STRAIGHT_OVER))
        })?;
        let stretched = kit.program(&Drawing {
            samples: 1,
            ..onto([COVERING, STRETCHED], None)
        })?;
        let nearest = SamplerDesc {
            mag_filter: Filter::Nearest,
            min_filter: Filter::Nearest,
            mipmap_filter: Filter::Nearest,
            ..SamplerDesc::LINEAR
        };
        #[allow(
            clippy::cast_precision_loss,
            reason = "a handful of levels, which a single counts exactly"
        )]
        let coarsest = (MIP_LEVELS - 1) as f32;
        let context = kit.context();
        Ok(Self {
            plain: plain?,
            blended: blended?,
            upright: upright?,
            sky,
            figures,
            stretched,
            tiled: context.create_sampler(&SamplerDesc {
                address: [AddressMode::Repeat; 3],
                lod_max: coarsest,
                ..nearest
            })?,
            stepped: context.create_sampler(&nearest)?,
            smooth: context.create_sampler(&SamplerDesc::LINEAR)?,
            kit,
            format,
            depth,
        })
    }

    /// What they are made by.
    pub(super) const fn kit(&self) -> &Kit {
        &self.kit
    }

    /// The ground's, of `kind`.
    pub(super) const fn ground(&self, kind: Kind) -> &Program {
        match kind {
            Kind::Plain => &self.plain,
            Kind::Blended => &self.blended,
            Kind::Upright => &self.upright,
        }
    }

    pub(super) const fn sky(&self) -> &Program {
        &self.sky
    }

    pub(super) const fn figures(&self) -> &Program {
        &self.figures
    }

    pub(super) const fn stretched(&self) -> &Program {
        &self.stretched
    }

    /// `materials` bound as the ground's fragments sample them, whichever kind they are of.
    pub(super) fn bind(&self, materials: &Materials) -> Result<BindSet, Error> {
        self.plain.bind(
            &self.kit,
            &[
                (
                    ground::TILES,
                    Resource::ImageSampler(materials.tiles(), &self.tiled),
                ),
                (
                    ground::TINTS,
                    Resource::ImageSampler(materials.tints(), &self.stepped),
                ),
            ],
        )
    }

    /// The images frames `extent` pixels across and down are drawn in for a window
    /// `window` pixels.
    ///
    /// # Errors
    ///
    /// The device's refusal of an image or its memory.
    pub fn targets(&self, extent: (u32, u32), window: (u32, u32)) -> Result<Targets, Error> {
        // No pass but the frame's own reads what its samples hold.
        let drawn = |usage: ImageUsage, format| ImageDesc {
            samples: SAMPLES,
            usage: usage.with(ImageUsage::TRANSIENT),
            ..flat(extent, format)
        };
        let samples = drawn(ImageUsage::COLOR_ATTACHMENT, self.format);
        let depths = drawn(ImageUsage::DEPTH_STENCIL_ATTACHMENT, self.depth);
        let reduced = if extent == window {
            None
        } else {
            let picture = self.kit.picture(&ImageDesc {
                usage: ImageUsage::COLOR_ATTACHMENT.with(ImageUsage::SAMPLED),
                ..flat(extent, self.format)
            })?;
            let bound = self.stretch(picture.view())?;
            Some((picture, bound))
        };
        Ok(Targets {
            extent,
            window,
            samples: self.kit.picture(&samples)?,
            depths: self.kit.picture(&depths)?,
            reduced,
        })
    }

    /// `frame` bound as the stretching stage samples it.
    fn stretch(&self, frame: &ImageView) -> Result<BindSet, Error> {
        let bound = Resource::ImageSampler(frame, &self.smooth);
        self.stretched.bind(&self.kit, &[(view::FRAME, bound)])
    }

    /// An image to draw the frames of a window `size` pixels onto without one.
    ///
    /// # Errors
    ///
    /// The device's refusal of it or its memory.
    pub fn canvas(&self, size: (u32, u32)) -> Result<Picture, Error> {
        self.kit.picture(&ImageDesc {
            usage: ImageUsage::COLOR_ATTACHMENT,
            ..flat(size, self.format)
        })
    }
}
