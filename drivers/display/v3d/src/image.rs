//! The V3D's images, views, texel buffers and samplers as `lib/gpu` makes
//! them (`plans/GPU.md` GP9.7 decision 5): an image laid out as the TMU
//! derives it and zeroed where it is placed, but for one only a pass's tile
//! buffer ever holds, and each view's, texel buffer's and sampler's state
//! packed once, as it is made, for a dispatch or a draw to write beside its
//! stream. A view a pass renders to names how the tile buffer moves its
//! texels.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};

use tairix_gpu::{
    level_extent, Aspects, BufferViewDesc, Error, Format, ImageDesc, ImageUsage, ImageViewDesc,
    Loss, MemoryRequirements, SamplerDesc,
};
use tairix_spirv::Component;

use crate::backend::V3dMemory;
use crate::cl::{Decimate, ImageFormat, MemoryFormat, TileBuffer, Transfer, PADDING_STATED};
use crate::layout::{ImageLayout, Level, Shape, UTILE_STEPS};
use crate::platform::{Carve, Platform};
use crate::program::{RecordKind, ViewField};
use crate::texture::{texel_bytes, Reference, SamplerState, StateWords, Texture, TextureState};

/// The memory types an image may be placed in: the one the V3D states.
const MEMORY_TYPES: u32 = 1;

/// An image's address before it is placed: no device address is this wide.
const UNPLACED: u64 = u64::MAX;

/// An image: what it was made of, its layout, and its first byte's device
/// address once placed.
#[derive(Debug)]
pub struct V3dImage {
    desc: ImageDesc,
    layout: ImageLayout,
    address: AtomicU64,
}

impl V3dImage {
    /// An image of `desc`, laid out as the TMU derives it, and what it needs
    /// of the memory it is placed in.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a format the TMU holds no image of, and
    /// what [`ImageLayout::new`] refuses.
    pub fn new(desc: &ImageDesc) -> Result<(Self, MemoryRequirements), Error> {
        let layout = ImageLayout::new(Shape {
            texel: texel_bytes(desc.format).ok_or(Error::Unsupported)?,
            dimension: desc.dimension,
            extent: desc.extent,
            levels: desc.mip_levels,
            layers: desc.array_layers,
            multisampled: desc.samples > 1,
        })?;
        let requirements = MemoryRequirements {
            size: layout.size(),
            alignment: layout.alignment(),
            memory_types: MEMORY_TYPES,
        };
        Ok((
            Self {
                desc: *desc,
                layout,
                address: AtomicU64::new(UNPLACED),
            },
            requirements,
        ))
    }

    /// Place it at `offset` into `memory`, zeroing every byte it spans but for one
    /// no pass keeps, which none reads before it is cleared.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the memory's carve,
    /// [`Error::Unsupported`] for an image already placed, and
    /// [`Error::Lost`] for memory the context no longer holds.
    pub fn place<P: Platform>(&self, memory: &V3dMemory<P>, offset: u64) -> Result<(), Error> {
        let carve = memory.carve().ok_or(Error::Lost(Loss::Fault))?;
        let start = usize::try_from(offset).map_err(|_| Error::OutOfRange)?;
        let len = usize::try_from(self.layout.size()).map_err(|_| Error::OutOfRange)?;
        if self.address.load(Ordering::Acquire) != UNPLACED {
            return Err(Error::Unsupported);
        }
        if self.kept() {
            carve.zero(start, len).map_err(|_| Error::OutOfRange)?;
        } else if start.checked_add(len).is_none_or(|end| end > carve.len()) {
            return Err(Error::OutOfRange);
        }
        let address = u64::from(carve.address()) + offset;
        self.address
            .compare_exchange(UNPLACED, address, Ordering::Release, Ordering::Relaxed)
            .map(drop)
            .map_err(|_| Error::Unsupported)
    }

    /// Its first byte's device address, once placed.
    pub(crate) fn address(&self) -> Option<u32> {
        u32::try_from(self.address.load(Ordering::Acquire)).ok()
    }

    /// What it was made of.
    pub(crate) const fn desc(&self) -> &ImageDesc {
        &self.desc
    }

    /// Whether anything reads what a pass leaves in it.
    fn kept(&self) -> bool {
        !self.desc.usage.contains(ImageUsage::TRANSIENT)
    }

    /// How it is laid out.
    pub(crate) const fn layout(&self) -> &ImageLayout {
        &self.layout
    }

    fn level(&self, level: u32) -> Option<&Level> {
        self.layout.levels().get(level as usize)
    }

    /// The padded height of `level` in UIF blocks, and the rows of texels of
    /// each; `None` for one tiled otherwise.
    fn uif_blocks(&self, level: u32) -> Option<(u32, u32)> {
        let level = self.level(level)?;
        let (_, rows) = self.layout.shape().texel.block();
        matches!(level.tiling, MemoryFormat::Uif | MemoryFormat::UifXor)
            .then_some((level.padded_height / rows, rows))
    }

    /// The padded height of `level` in UIF blocks, where it lies far enough past
    /// what a frame of `height` pixels implies to be stated as its tiles are cleared.
    pub(crate) fn stated_padding(&self, level: u32, height: u32) -> u32 {
        self.uif_blocks(level)
            .filter(|&(blocks, rows)| {
                blocks.saturating_sub(height.div_ceil(rows)) >= PADDING_STATED
            })
            .map_or(0, |(blocks, _)| blocks)
    }

    /// Level `level` of layer `layer` moved to or from `buffer`, its texels held
    /// as `format`, blue first where so said, its samples as `decimate` has
    /// them. `None` past the GPU's addresses.
    pub(crate) fn moved(
        &self,
        (level, layer): (u32, u32),
        buffer: TileBuffer,
        (format, blue_first): (ImageFormat, bool),
        decimate: Decimate,
    ) -> Option<Transfer> {
        let laid = self.level(level)?;
        let layers = u64::from(layer) * self.layout.layer_stride();
        let address = u64::from(self.address()?) + layers + laid.offset;
        let pitch = match laid.tiling {
            MemoryFormat::Raster => laid.stride,
            _ => self
                .uif_blocks(level)
                .map_or(0, |(blocks, _)| blocks.into()),
        };
        Some(Transfer {
            buffer,
            memory: laid.tiling,
            format,
            blue_first,
            decimate,
            pitch: u32::try_from(pitch).ok()?,
            address: u32::try_from(address).ok()?,
        })
    }
}

/// What a view or texel buffer gives a program's stream beside its states
/// (`plans/GPU.md` GP9.7 decisions 7 and 8), and the memory an atomic on one
/// of its texels reaches.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ViewWords {
    width: u32,
    height: u32,
    depth: u32,
    layers: u32,
    levels: u32,
    samples: u32,
    alpha: u32,
    base: u32,
    layer_bytes: u32,
    slice_bytes: u32,
    utile: [u32; UTILE_STEPS],
    reference_scale: u32,
    reference_floor: u32,
    reference_ceiling: u32,
    /// Its image's or buffer's first byte's device address.
    pub address: u32,
    /// The bytes from there its image or texels span.
    pub range: u32,
}

impl ViewWords {
    /// The words of a view of `desc` of the image `of`, laid out as
    /// `layout` and placed at `address`; `None` for one past the GPU's
    /// addresses or a level the layout lacks.
    #[must_use]
    pub fn of_view(
        (layout, address): (&ImageLayout, u32),
        of: &ImageDesc,
        desc: &ImageViewDesc,
    ) -> Option<Self> {
        let range = &desc.range;
        let level = layout.levels().get(range.base_level as usize)?;
        let extent = level_extent(of.extent, of.dimension, range.base_level);
        let word = |bytes: u64| u32::try_from(bytes).ok();
        let base = level.offset + u64::from(range.base_layer) * layout.layer_stride();
        // Zero for a view no comparison reads, whose comparison is refused
        // before it runs.
        let reference = Reference::of(desc.format, range.aspects);
        let reference_word = |of: fn(Reference) -> f32| reference.map_or(0, |r| of(r).to_bits());
        Some(Self {
            width: extent.width,
            height: extent.height,
            depth: extent.depth,
            layers: range.layers,
            levels: range.levels,
            samples: of.samples,
            alpha: zero_alpha(desc.format, range.aspects),
            base: word(base)?,
            layer_bytes: word(layout.layer_stride())?,
            slice_bytes: word(level.slice_bytes)?,
            utile: level.utile_steps(layout.shape().texel).unwrap_or_default(),
            reference_scale: reference_word(|r| r.scale),
            reference_floor: reference_word(|r| r.floor),
            reference_ceiling: reference_word(|r| r.ceiling),
            address,
            range: word(layout.size())?,
        })
    }

    /// The words of a texel buffer of `elements` texels of `format` at
    /// `address`, `size` bytes long.
    #[must_use]
    pub fn of_texels(address: u32, (elements, size): (u32, u32), format: Format) -> Self {
        Self {
            width: elements,
            height: 1,
            depth: 1,
            layers: 1,
            levels: 1,
            samples: 1,
            alpha: zero_alpha(format, Aspects::COLOR),
            address,
            range: size,
            ..Self::default()
        }
    }

    /// The word `field` names.
    #[must_use]
    pub const fn get(&self, field: ViewField) -> u32 {
        match field {
            ViewField::Width => self.width,
            ViewField::Height => self.height,
            ViewField::Depth => self.depth,
            ViewField::Layers => self.layers,
            ViewField::Levels => self.levels,
            ViewField::Samples => self.samples,
            ViewField::Alpha => self.alpha,
            ViewField::Base => self.base,
            ViewField::LayerBytes => self.layer_bytes,
            ViewField::SliceBytes => self.slice_bytes,
            ViewField::Utile(step) => self.utile[step as usize],
            ViewField::ReferenceScale => self.reference_scale,
            ViewField::ReferenceFloor => self.reference_floor,
            ViewField::ReferenceCeiling => self.reference_ceiling,
        }
    }
}

/// The fourth channel of what a texel of zeros of `format` reads as through
/// `aspects`: the zero it holds, or the one a texel lacking it reads as.
fn zero_alpha(format: Format, aspects: Aspects) -> u32 {
    let one = |component: Component| {
        if component == Component::Float {
            1.0f32.to_bits()
        } else {
            1
        }
    };
    if aspects == Aspects::DEPTH {
        1.0f32.to_bits()
    } else if aspects == Aspects::STENCIL {
        1
    } else if format.channels() == 4 {
        0
    } else {
        one(format.component())
    }
}

/// A view: its texture state to sample through, to access texels through —
/// which differ for a cube array alone — and, of a depth, to compare through,
/// and its words; and the part of its image it sees, which a pass renders to.
#[derive(Debug)]
pub struct V3dView {
    image: Arc<V3dImage>,
    /// Its first level and layer.
    first: (u32, u32),
    /// The state a sample reads.
    pub sampled: StateWords,
    /// The state a texel access reads.
    pub texels: StateWords,
    /// The state a comparison reads: a depth view's alone.
    pub compared: Option<StateWords>,
    /// What it gives a program's stream.
    pub words: ViewWords,
}

impl V3dView {
    /// A view of `desc` of `image`, an image of `of`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an image not placed, or a view the TMU
    /// reads no texture of.
    pub fn new(image: &Arc<V3dImage>, of: &ImageDesc, desc: &ImageViewDesc) -> Result<Self, Error> {
        let address = image.address().ok_or(Error::Unsupported)?;
        let state = |kind| {
            TextureState::of_view((&image.layout, address), of, desc, kind)
                .and_then(|state| state.pack())
                .ok_or(Error::Unsupported)
        };
        let compares = Texture::compared(desc.format, desc.range.aspects).is_some();
        Ok(Self {
            image: Arc::clone(image),
            first: (desc.range.base_level, desc.range.base_layer),
            sampled: state(RecordKind::Sampled)?,
            texels: state(RecordKind::Texels)?,
            compared: compares.then(|| state(RecordKind::Compared)).transpose()?,
            words: ViewWords::of_view((&image.layout, address), of, desc)
                .ok_or(Error::Unsupported)?,
        })
    }
}

impl V3dView {
    /// Its image.
    pub(crate) fn image(&self) -> &V3dImage {
        &self.image
    }

    /// Whether anything reads what a pass leaves in its image.
    pub(crate) fn kept(&self) -> bool {
        self.image.kept()
    }

    /// Its first level and layer, a rendered view's one of each.
    pub(crate) const fn first(&self) -> (u32, u32) {
        self.first
    }

    /// Its first level's pixels across and down.
    pub(crate) const fn extent(&self) -> (u32, u32) {
        (self.words.width, self.words.height)
    }

    /// As [`V3dImage::stated_padding`] of its first level.
    pub(crate) fn stated_padding(&self, height: u32) -> u32 {
        self.image.stated_padding(self.first.0, height)
    }

    /// The samples a texel of its image holds.
    pub(crate) fn samples(&self) -> u32 {
        self.image.desc.samples
    }

    /// Its first level and layer moved to or from `buffer`, held as `texels`
    /// says: every sample where it holds four, or those of a tile of four
    /// averaged where `averaged`. `None` past the GPU's addresses.
    pub(crate) fn moved(
        &self,
        buffer: TileBuffer,
        texels: (ImageFormat, bool),
        averaged: bool,
    ) -> Option<Transfer> {
        let decimate = match (self.samples(), averaged) {
            (1, false) => Decimate::SampleZero,
            (1, true) => Decimate::Four,
            _ => Decimate::All,
        };
        self.image.moved(self.first, buffer, texels, decimate)
    }
}

/// A texel buffer: its texture state and its words.
#[derive(Debug)]
pub struct V3dBufferView {
    /// The state a texel access reads.
    pub state: StateWords,
    /// What it gives a program's stream.
    pub words: ViewWords,
}

impl V3dBufferView {
    /// A texel buffer of `desc` at `offset` into `memory`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfRange`] past the GPU's addresses, [`Error::Unsupported`]
    /// for a format the TMU reads no texture of, more texels than its state
    /// holds or an address off its alignment, and [`Error::Lost`] for memory
    /// the context no longer holds.
    pub fn new<P: Platform>(
        memory: &V3dMemory<P>,
        offset: u64,
        desc: &BufferViewDesc,
    ) -> Result<Self, Error> {
        let carve = memory.carve().ok_or(Error::Lost(Loss::Fault))?;
        let address =
            u32::try_from(u64::from(carve.address()) + offset).map_err(|_| Error::OutOfRange)?;
        let texel = texel_bytes(desc.format).ok_or(Error::Unsupported)?;
        let elements =
            u32::try_from(desc.size / u64::from(texel.get())).map_err(|_| Error::Unsupported)?;
        let state = TextureState::of_texels(address, elements, (desc.format, Aspects::COLOR))
            .and_then(|state| state.pack())
            .ok_or(Error::Unsupported)?;
        let size = elements
            .checked_mul(texel.get())
            .ok_or(Error::Unsupported)?;
        Ok(Self {
            state,
            words: ViewWords::of_texels(address, (elements, size), desc.format),
        })
    }
}

/// A sampler: its state, and whether its coordinates count texels, which a
/// lookup's configuration word carries.
#[derive(Debug)]
pub struct V3dSampler {
    /// The state a sample reads.
    pub state: StateWords,
    /// Whether its coordinates count texels.
    pub unnormalized: bool,
}

impl V3dSampler {
    /// A sampler of `desc`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a state no sampler of the TMU holds.
    pub fn new(desc: &SamplerDesc) -> Result<Self, Error> {
        Ok(Self {
            state: SamplerState::of(desc).pack().ok_or(Error::Unsupported)?,
            unnormalized: desc.unnormalized,
        })
    }
}

#[cfg(test)]
#[path = "image_tests.rs"]
pub(crate) mod tests;
