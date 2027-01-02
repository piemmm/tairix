//! A compiled program: the words a QPU runs, the uniform stream it reads and
//! what a dispatch or draw of it needs; and what a pipeline fixes of each of
//! its stages, which one is compiled for and admitted against.

use alloc::vec::Vec;

use tairix_gpu::{Aspects, Blend, Format};
use tairix_spirv::{Interpolation, Stage};

pub use tairix_shaderir::ir::Binding;

use crate::cl::MAX_TARGETS;
use crate::csd::Packing;
pub use crate::layout::UtileStep;
use crate::texture::block_step;

/// The most instructions a program holds: with [`MAX_UNIFORMS`], what one
/// compile sandbox's answer carries.
pub const MAX_INSTRUCTIONS: usize = 1 << 19;

/// The most uniform-stream entries a program holds.
pub const MAX_UNIFORMS: usize = 1 << 18;

/// The most state records a program's lookups read: with
/// [`MAX_INSTRUCTIONS`] and [`MAX_UNIFORMS`], what one compile sandbox's
/// answer carries.
pub const MAX_RECORDS: usize = 1 << 16;

/// The lanes a QPU thread runs together: a batch.
pub const LANES: u32 = 16;

/// The most invocations a workgroup holds: the payload's index bits.
pub const MAX_WORKGROUP_INVOCATIONS: u32 = 256;

/// The invocations a workgroup of `size` holds, where they are from one to
/// [`MAX_WORKGROUP_INVOCATIONS`].
#[must_use]
pub fn invocations(size: [u32; 3]) -> Option<u32> {
    size.iter()
        .try_fold(1u32, |all, &n| all.checked_mul(n))
        .filter(|n| (1..=MAX_WORKGROUP_INVOCATIONS).contains(n))
}

/// Whether a workgroup of `size` fills whole batches, so that the hardware
/// starts every lane of each and no batch holds two workgroups' lanes.
#[must_use]
pub fn fills_batches(size: [u32; 3]) -> bool {
    invocations(size).is_some_and(|n| n.is_multiple_of(LANES))
}

/// The bits of a compute payload's last word holding an invocation's index in
/// its workgroup of `invocations`, at least six: the workgroup's place in its
/// supergroup lies in the bits from sixteen up to them.
#[must_use]
pub const fn index_bits(invocations: u32) -> u32 {
    let least = if invocations < 64 { 64 } else { invocations };
    least.next_power_of_two().trailing_zeros()
}

/// The bytes one word of every lane of a batch takes in scratch: a slot.
pub const SLOT_BYTES: u32 = LANES * 4;

/// The most workgroup memory a workgroup takes.
pub const MAX_WORKGROUP_BYTES: u32 = 16 << 10;

/// The most bytes of registers and scratch one invocation holds.
pub const MAX_INVOCATION_BYTES: u32 = 16 << 10;

/// The most scratch a thread takes: its lanes', each what an invocation holds
/// beside its lane of every register a thread of the fewest threads reaches.
pub const MAX_SCRATCH_BYTES: u32 =
    LANES * (MAX_INVOCATION_BYTES - Threads::Two.registers() as u32 * 4);

/// The bytes of a context's discard region: the widest TMU access.
pub const DISCARD_BYTES: u32 = 16;

/// The bytes past a program's last instruction the QPU may fetch ahead.
pub const PREFETCH_BYTES: u32 = 8;

/// The bytes past a uniform stream's last entry the QPU fetches ahead, a
/// stream of none included: past a carve's end, they fault.
pub const STREAM_PREFETCH_BYTES: u32 = 4;

/// The register-file registers at entry holding a compute dispatch's payload:
/// the workgroup's x and y in the job's slab, and its z there, its place in
/// its supergroup and the invocation's index.
pub const PAYLOAD: [u8; 2] = [0, 2];

/// The register at entry holding each fragment's W at its pixel's centre.
pub const CENTRE_W: u8 = 0;
/// The register at entry holding its W at the centroid of what its primitive
/// covers of the pixel.
pub const CENTROID_W: u8 = 1;
/// The register at entry holding its rasterised depth.
pub const RASTER_DEPTH: u8 = 2;

/// The registers a thread's successor may be given its payload in while the
/// thread's last instructions run: none of them reads one.
pub const ENTRY_REGISTERS: u8 = 3;

/// The components of varyings a fragment program loads at most, and a vertex
/// program gives.
pub const MAX_VARYINGS: u32 = 64;

/// The largest side of a point.
pub const MAX_POINT_SIZE: f32 = 512.0;

/// The rows a sector of the VPM holds of every vertex of a batch, each a word
/// of every lane.
pub(crate) const SECTOR_ROWS: u32 = 8;

/// The bytes a sector of the VPM takes.
pub(crate) const SECTOR_BYTES: u32 = SECTOR_ROWS * SLOT_BYTES;

/// The rows the hardware fills for a vertex program beside the numbers it
/// reads: the one word of the attribute a draw must give it, which no program
/// reads.
const ATTRIBUTE_ROWS: u32 = 1;

/// The rows of a vertex's place, which the binner reads: its position in clip
/// space, then its x and y on screen.
pub const PLACE_ROWS: u32 = 6;

/// The rows before a shaded vertex's varyings: its x, y and depth on screen
/// and one over its W.
pub const SHADED_ROWS: u32 = 4;

/// The threads a QPU's thread index counts, the most it runs, whatever the
/// program runs as: scratch holds a thread's for each of them on every QPU.
pub const THREAD_SLOTS: u32 = Threads::Four.count();

/// How many threads share a QPU while the program runs.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Threads {
    /// Two, each with 64 register-file registers.
    Two,
    /// Four, each with 32.
    Four,
}

impl Threads {
    /// How many.
    #[must_use]
    pub const fn count(self) -> u32 {
        match self {
            Self::Two => 2,
            Self::Four => 4,
        }
    }

    /// The register-file registers each thread reaches.
    #[must_use]
    pub const fn registers(self) -> u8 {
        match self {
            Self::Two => 64,
            Self::Four => 32,
        }
    }

    /// The words a thread's TMU output queue holds: the queue's shared by the
    /// threads.
    #[must_use]
    pub const fn queue_words(self) -> u32 {
        TMU_OUTPUT_WORDS / self.count()
    }

    /// The writes a thread may queue toward one TMU access before the write
    /// that issues it, that included: the input queue's shared by the threads,
    /// so no thread's unissued writes can fill it under another's.
    #[must_use]
    pub const fn access_writes(self) -> u32 {
        TMU_INPUT_SLOTS / self.count()
    }
}

/// A program as the word that starts it names it: where it lies and how it
/// runs, its float operations propagating NaNs, as IEEE has them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ProgramWord {
    /// Its first instruction's address: a whole number of instructions.
    pub code: u32,
    /// The threads it runs as.
    pub threads: Threads,
    /// Whether its first thread switch ends it.
    pub single_segment: bool,
}

/// [`ProgramWord`]'s flag: the program runs as four threads, not two.
const FOUR_THREADS: u32 = 1;
/// [`ProgramWord`]'s flag: its first thread switch ends it.
const SINGLE_SEGMENT: u32 = 1 << 1;
/// [`ProgramWord`]'s flag: its float operations propagate NaNs.
pub(crate) const PROPAGATES_NANS: u32 = 1 << 2;
/// The bits of a [`ProgramWord`] below its program's address.
const PROGRAM_FLAGS: u32 = FOUR_THREADS | SINGLE_SEGMENT | PROPAGATES_NANS;

impl ProgramWord {
    /// The word; `None` for a program off an instruction's boundary.
    #[must_use]
    pub const fn bits(self) -> Option<u32> {
        if self.code & PROGRAM_FLAGS != 0 {
            return None;
        }
        let four = match self.threads {
            Threads::Two => 0,
            Threads::Four => FOUR_THREADS,
        };
        let single = if self.single_segment {
            SINGLE_SEGMENT
        } else {
            0
        };
        Some(self.code | PROPAGATES_NANS | single | four)
    }

    /// The program `word` starts; `None` where its float operations would not
    /// propagate NaNs.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn of(word: u32) -> Option<Self> {
        if word & PROPAGATES_NANS == 0 {
            return None;
        }
        Some(Self {
            code: word & !PROGRAM_FLAGS,
            threads: if word & FOUR_THREADS == 0 {
                Threads::Two
            } else {
                Threads::Four
            },
            single_segment: word & SINGLE_SEGMENT != 0,
        })
    }
}

/// The words the TMU's output queue holds for a QPU's threads.
const TMU_OUTPUT_WORDS: u32 = 16;

/// The writes its input queue holds for them.
const TMU_INPUT_SLOTS: u32 = 16;

/// An axis of a dispatch's grid of workgroups.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Axis {
    /// x.
    X,
    /// y.
    Y,
    /// z.
    Z,
}

/// One entry of the uniform stream: a word the program reads, a constant or a
/// value the driver supplies when it dispatches the program.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Uniform {
    /// The word itself.
    Constant(u32),
    /// The push constants' word at this byte offset.
    Push(u32),
    /// The address of the push constants' copy in memory.
    PushAddress,
    /// The bytes of push constants the dispatch gives.
    PushRange,
    /// The address of a binding's descriptor: the binding by its place in
    /// [`Program::bindings`], then the descriptor.
    Address {
        /// The binding.
        binding: u32,
        /// The descriptor.
        element: u32,
    },
    /// The bytes of a binding's descriptor's range.
    Range {
        /// The binding.
        binding: u32,
        /// The descriptor.
        element: u32,
    },
    /// The address `byte` bytes into a binding's descriptor's range where that
    /// holds `bytes` more whole, and of sixteen bytes of zeros where it does not.
    Within {
        /// The binding.
        binding: u32,
        /// The descriptor.
        element: u32,
        /// How far into it.
        byte: u32,
        /// How many bytes from there, all in one block of sixteen.
        bytes: u32,
    },
    /// The dispatch's workgroups along an axis.
    Workgroups(Axis),
    /// The id along an axis of the first workgroup of the job running: a
    /// dispatch too large for one job runs as several, each a slab of its
    /// grid whose ids the payload counts from zero.
    WorkgroupBase(Axis),
    /// The address of workgroup memory: each workgroup of the job running
    /// takes [`ComputeForm::workgroup_bytes`] of it, in the order of its place in
    /// the job's slab, x fastest.
    WorkgroupMemory,
    /// The address of thread 0's scratch; each further thread's is
    /// [`Program::scratch_bytes`] on.
    Scratch,
    /// [`Program::scratch_bytes`].
    ScratchStride,
    /// The address of the context's [`DISCARD_BYTES`] of discard region,
    /// where a lane that must not access memory sends its access: every lane
    /// issues one, so each reads back a word of its own context.
    Discard,
    /// What a draw's vertices are numbered from: the hardware counts them
    /// from nought, or names them by their indices.
    VertexBase,
    /// What its instances are numbered from.
    InstanceBase,
    /// The address of the first element of an attribute, by its place in
    /// [`VertexSetting::attributes`].
    Attribute(u32),
    /// The number of the last element of an attribute its buffer holds
    /// whole; nought where it holds none, its first then lying in
    /// [`Self::Zeros`].
    AttributeLast(u32),
    /// The address of sixteen bytes of zeros, which an attribute's elements
    /// past its buffer are read from.
    Zeros,
    /// Nought where an element of an attribute lies elsewhere in its block than it
    /// would were its buffer bound at a block's start
    /// ([`Attribute::on_blocks_at`]).
    BoundOnBlocks,
    /// A term of what the viewport makes of a vertex's position.
    Viewport(ViewportTerm),
    /// A channel of a draw's blend constant.
    BlendConstant {
        /// The channel, below four.
        channel: u8,
        /// Whether it is held from nought to one.
        normalised: bool,
    },
    /// A lookup's first configuration word: the address of the state record
    /// `record` of [`Program::records`] holds, and the mask of the four words
    /// the lookup returns: a channel each, or of halves two in the first and
    /// two in the second.
    Texture {
        /// The record.
        record: u32,
        /// The words returned.
        words: u8,
    },
    /// A lookup's second configuration word: the address of the sampler state
    /// record `record` holds, whether it returns halves or 32-bit channels,
    /// the lanes it is made for, and whether the bound sampler's coordinates
    /// count texels.
    Sampler {
        /// The record.
        record: u32,
        /// Whether it returns each channel as a half float.
        halves: bool,
        /// Whether it is made for whole quads, not covered lanes alone.
        quads: bool,
    },
    /// A word of what a binding's view or texel buffer descriptor gives a
    /// program: the binding by its place in [`Program::bindings`], then the
    /// descriptor.
    View {
        /// The binding.
        binding: u32,
        /// The descriptor.
        element: u32,
        /// Which word.
        field: ViewField,
    },
}

/// A word a view or texel buffer gives a program (`plans/GPU.md` GP9.7
/// decisions 7, 8 and 13): its sizes, what a texel past it reads as, where
/// its first level's texels lie in its image, and what a comparison's
/// reference becomes.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum ViewField {
    /// Its first level's texels across: a texel buffer's elements.
    Width,
    /// Its first level's texels down.
    Height,
    /// Its first level's slices.
    Depth,
    /// Its layers: six for each cube of a cube array.
    Layers,
    /// Its levels.
    Levels,
    /// The samples each of its texels holds.
    Samples,
    /// The fourth channel of what a texel of zeros reads as through it,
    /// whose first three are zero.
    Alpha,
    /// The byte of its first level's first texel, from its image's first.
    Base,
    /// The bytes from one of its image's layers to the next.
    LayerBytes,
    /// The bytes from one of its first level's slices to the next.
    SliceBytes,
    /// A step of the index of the utile holding a texel of its first level.
    Utile(UtileStep),
    /// What a comparison's reference is multiplied by
    /// ([`Reference`](crate::texture::Reference)).
    ReferenceScale,
    /// The least a comparison's reference is then held to.
    ReferenceFloor,
    /// The most a comparison's reference is then held to.
    ReferenceCeiling,
}

/// A term of what the viewport makes of a vertex's position: its x and y in
/// 256ths of a pixel from the viewport's centre, and its depth.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum ViewportTerm {
    /// Half its width, in 256ths of a pixel.
    XScale,
    /// Half its height, so.
    YScale,
    /// Its depth range's length.
    ZScale,
    /// Its depth range's start.
    ZOffset,
}

/// The bytes a state record takes beside the stream: a state's 24 bytes, on
/// a boundary of 32 the configuration word's flags keep clear.
pub const RECORD_BYTES: u32 = 32;

/// A state a program's lookups read beside its stream: of a binding's
/// descriptor, by the binding's place in [`Program::bindings`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Record {
    /// The binding.
    pub binding: u32,
    /// The descriptor.
    pub element: u32,
    /// Which state of it.
    pub kind: RecordKind,
}

/// Which state of a descriptor a record holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum RecordKind {
    /// A view's texture state as a sample or gather reads it.
    Sampled,
    /// A view's or texel buffer's texture state as a texel's fetch, read or
    /// write reads it.
    Texels,
    /// A depth view's texture state as a sample or gather comparing a
    /// reference reads it.
    Compared,
    /// A sampler's state.
    Sampler,
}

/// What a pipeline fixes of one of its stages.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Setting {
    /// Of a compute stage, the size of its workgroups.
    Compute([u32; 3]),
    /// Of a vertex stage.
    Vertex(VertexSetting),
    /// Of a fragment stage.
    Fragment(FragmentSetting),
}

impl Setting {
    /// The stage it is of.
    #[must_use]
    pub const fn stage(&self) -> Stage {
        match self {
            Self::Compute(_) => Stage::Compute,
            Self::Vertex(_) => Stage::Vertex,
            Self::Fragment(_) => Stage::Fragment,
        }
    }
}

/// What a pipeline fixes of its vertex stage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VertexSetting {
    /// The attributes its vertices are read from.
    pub attributes: Vec<Attribute>,
    /// Whether it draws points, so gives the size of each.
    pub points: bool,
    /// What it gives of each vertex.
    pub gives: Gives,
}

impl VertexSetting {
    /// The rows of the VPM a program of it writes for each vertex.
    #[must_use]
    pub fn rows(&self) -> u32 {
        let fixed = match &self.gives {
            Gives::Place => PLACE_ROWS,
            Gives::Shaded(varyings) => {
                SHADED_ROWS.saturating_add(u32::try_from(varyings.len()).unwrap_or(u32::MAX))
            }
        };
        fixed.saturating_add(u32::from(self.points))
    }
}

/// What a vertex stage gives of each vertex.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Gives {
    /// Where it lies, which the binner reads.
    Place,
    /// Where it lies on screen and these components of its outputs, each of a
    /// location, which the renderer reads.
    Shaded(Vec<(u32, u8)>),
}

/// An attribute a vertex stage's vertices are read from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Attribute {
    /// The location it feeds.
    pub location: u32,
    /// Its format.
    pub format: Format,
    /// The bytes from one element to the next.
    pub stride: u32,
    /// Whether each instance steps it, not each vertex.
    pub instanced: bool,
    /// Whether each of its elements starts a whole number of words into its
    /// memory.
    pub aligned: bool,
    /// How far into its block its first element starts where its buffer is bound at
    /// a block's start.
    pub phase: u8,
}

impl Attribute {
    /// The number of the last element `bytes` from the first's start hold
    /// whole; `None` where they hold none.
    #[must_use]
    pub fn last(&self, bytes: u64) -> Option<u32> {
        let element = self.format.copy_bytes(Aspects::COLOR)?;
        let past = bytes.checked_sub(u64::from(element))?;
        let last = past.checked_div(u64::from(self.stride)).unwrap_or(0);
        Some(u32::try_from(last).unwrap_or(u32::MAX))
    }

    /// Whether, its first element lying at `address`, every one lies in its block
    /// as it would were its buffer bound at a block's start.
    #[must_use]
    pub const fn on_blocks_at(&self, address: u32) -> bool {
        address
            .wrapping_sub(self.phase as u32)
            .is_multiple_of(block_step(self.stride))
    }
}

/// What a pipeline fixes of its fragment stage.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a part of the pipeline's state the stage is compiled for apart"
)]
pub struct FragmentSetting {
    /// What it writes of a pixel of each colour target; `None` of one it
    /// leaves as it is.
    pub targets: [Option<Pixel>; MAX_TARGETS],
    /// Whether the first's pixels are written as half floats, not as words:
    /// as one its pipeline masks is, where a program leaves every target as it
    /// is and its depth to the hardware.
    pub halves: bool,
    /// Whether a pixel holds four samples.
    pub multisample: bool,
    /// Whether it draws points, each fragment's place on whose square the
    /// hardware gives.
    pub points: bool,
    /// Whether its first target's alpha narrows its coverage.
    pub alpha_to_coverage: bool,
    /// Whether testing a fragment may change the depth or stencil held. Where
    /// it may not, one that fails is dropped before its program runs whatever
    /// the program would have left of it.
    pub tests_write: bool,
}

/// What a fragment program writes of a pixel of a colour target.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Pixel {
    /// Its first channels as half floats: two, or all four.
    Halves {
        /// Whether all four.
        four: bool,
    },
    /// So many of its first channels, one to four, a word each.
    Words(u8),
    /// All four as half floats, blended over what the tile holds of it: of
    /// each of its samples, where it has four.
    Blended(OwnBlend),
}

impl Pixel {
    /// How many of its first channels it writes.
    #[must_use]
    pub const fn channels(self) -> u8 {
        match self {
            Self::Halves { four: false } => 2,
            Self::Halves { four: true } | Self::Blended(_) => 4,
            Self::Words(channels) => channels,
        }
    }
}

/// A blend a fragment program makes itself. What it leaves past what its
/// target's texels hold, the tile holds to them as it is written.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OwnBlend {
    /// Its equations, which read no second source.
    pub blend: Blend,
    /// Whether its target is normalised, its fragment's values held from nought
    /// to one before they are blended.
    pub normalised: bool,
    /// The channels its target's texels keep: an alpha they do not is held as
    /// one.
    pub channels: u8,
}

/// A component of a varying a fragment program loads.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Varying {
    /// Its location.
    pub location: u32,
    /// The component.
    pub component: u8,
    /// How it varies across its primitive.
    pub interpolation: Interpolation,
    /// Whether it is interpolated at the centroid of what its primitive
    /// covers of the pixel, not at the pixel's centre.
    pub centroid: bool,
}

/// When a fragment's samples are tested against the depth and stencil held.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Tests {
    /// Before its program runs, or after it: nothing it leaves tells which.
    Early,
    /// Before its program runs, as its stage asks: it writes memory, or drops
    /// samples its tests have already written the depths or stencils of.
    First,
    /// Where its program writes its depth to the tile buffer.
    Late {
        /// Whether the depth is the program's own, not its primitive's.
        own: bool,
    },
}

/// The samples of a pixel holding more than one.
pub const SAMPLES: u8 = 4;

/// An access a fragment program makes of the tile buffer, opened by a byte of
/// configuration.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TileAccess {
    /// What the tile holds of its pixel of a colour target, read back as four
    /// half floats.
    Read {
        /// The target.
        target: u8,
        /// Whether each sample's in turn, not the pixel's one.
        by_sample: bool,
    },
    /// Its depth, which tests its samples.
    Depth {
        /// Whether the depth is the program's own, not its primitive's.
        own: bool,
    },
    /// Its pixel of a colour target.
    Colour {
        /// The target.
        target: u8,
        /// What it writes of it.
        pixel: Pixel,
        /// Whether each sample's in turn, not one value for all of them.
        by_sample: bool,
    },
    /// A pixel of the first colour target, which its pipeline masks whole, so
    /// of any value: a fragment must write something of the tile.
    Masked {
        /// Whether as half floats, not a word.
        halves: bool,
    },
}

/// The configuration byte the tile buffer's first access takes where none is
/// given: four half floats of the first colour target, one value a pixel.
pub const DEFAULT_TILE_CONFIG: u8 = 0xff;

/// The uniform an access configured by `config` opens with: its byte, and the
/// default's for each access after it.
#[must_use]
pub const fn tile_opening(config: u8) -> u32 {
    let default = DEFAULT_TILE_CONFIG;
    u32::from_le_bytes([config, default, default, default])
}

impl TileAccess {
    /// One value for every sample of the pixel.
    const PER_PIXEL: u8 = 1 << 2;
    /// The bits telling a depth, halves and words apart.
    #[cfg(any(test, feature = "test-support"))]
    const KIND: u8 = 3 << 6;
    const DEPTH: u8 = 2 << 6;
    const OWN_DEPTH: u8 = 1 << 3;
    const HALVES: u8 = 3 << 6;
    /// The first of a pair of halves is the low one.
    const LOW_FIRST: u8 = 1 << 1;
    const FOUR_HALVES: u8 = 1;
    /// The targets are numbered from the last.
    const LAST_TARGET: u8 = 7;

    /// The byte opening it.
    #[must_use]
    pub const fn config(self) -> u8 {
        const ALL: Pixel = Pixel::Halves { four: true };
        match self {
            Self::Depth { own } => {
                let own = if own { Self::OWN_DEPTH } else { 0 };
                Self::DEPTH | Self::PER_PIXEL | own
            }
            Self::Read { target, by_sample } => Self::colour(target, ALL, by_sample),
            Self::Colour {
                target,
                pixel,
                by_sample,
            } => Self::colour(target, pixel, by_sample),
            Self::Masked { halves: true } => Self::colour(0, Pixel::Halves { four: false }, false),
            Self::Masked { halves: false } => Self::colour(0, Pixel::Words(1), false),
        }
    }

    /// The byte opening an access of `pixel` of target `target`.
    const fn colour(target: u8, pixel: Pixel, by_sample: bool) -> u8 {
        let kind = match pixel {
            Pixel::Halves { four: false } => Self::HALVES | Self::LOW_FIRST,
            Pixel::Halves { four: true } | Pixel::Blended(_) => {
                Self::HALVES | Self::LOW_FIRST | Self::FOUR_HALVES
            }
            Pixel::Words(channels) => channels.saturating_sub(1),
        };
        let each = if by_sample { 0 } else { Self::PER_PIXEL };
        (Self::LAST_TARGET - target) << 3 | each | kind
    }

    /// The access the byte `config` opens, a read where `reads`; `None` for one
    /// no program of the driver's opens an access by. Nothing of the byte says
    /// that a colour is masked.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn of(config: u8, reads: bool) -> Option<Self> {
        let target = Self::LAST_TARGET - (config >> 3 & 7);
        let by_sample = config & Self::PER_PIXEL == 0;
        let colour = |pixel| Self::Colour {
            target,
            pixel,
            by_sample,
        };
        let access = match config & Self::KIND {
            _ if reads => Self::Read { target, by_sample },
            Self::DEPTH => Self::Depth {
                own: config & Self::OWN_DEPTH != 0,
            },
            Self::HALVES => colour(Pixel::Halves {
                four: config & Self::FOUR_HALVES != 0,
            }),
            0 => colour(Pixel::Words((config & 3) + 1)),
            _ => return None,
        };
        (access.config() == config).then_some(access)
    }

    /// The values each of its instructions moves: one a word, or two as
    /// halves of one. A blended pixel's are halves of one before they are
    /// written, a read's as they come, and a masked pixel's whatever they are.
    #[must_use]
    pub const fn part_words(self) -> u8 {
        match self {
            Self::Colour {
                pixel: Pixel::Halves { .. },
                ..
            } => 2,
            Self::Colour { .. } | Self::Depth { .. } | Self::Read { .. } | Self::Masked { .. } => 1,
        }
    }

    /// The instructions it takes.
    #[must_use]
    pub const fn parts(self) -> u8 {
        let (parts, by_sample) = match self {
            Self::Depth { .. } | Self::Masked { .. } => (1, false),
            Self::Read { by_sample, .. } => (2, by_sample),
            Self::Colour {
                pixel, by_sample, ..
            } => match pixel {
                Pixel::Words(channels) => (channels, by_sample),
                Pixel::Halves { .. } | Pixel::Blended(_) => (pixel.channels() / 2, by_sample),
            },
        };
        if by_sample {
            parts * SAMPLES
        } else {
            parts
        }
    }
}

impl Tests {
    /// Whether they are made where its program writes its depth.
    #[must_use]
    pub const fn late(self) -> bool {
        matches!(self, Self::Late { .. })
    }
}

impl FragmentSetting {
    /// Whether it reads back what the tile holds of any.
    #[must_use]
    pub fn reads_tile(&self) -> bool {
        self.targets
            .iter()
            .any(|pixel| matches!(pixel, Some(Pixel::Blended(_))))
    }

    /// The accesses of the tile buffer a program of it makes whose fragments
    /// are tested as `tests` says, in turn: every read before any write, and
    /// one write at least.
    pub fn tile_accesses(&self, tests: Tests) -> impl Iterator<Item = TileAccess> {
        let by_sample = self.multisample;
        let targets = || (0u8..).zip(self.targets);
        let reads = targets()
            .filter(|(_, pixel)| matches!(pixel, Some(Pixel::Blended(_))))
            .map(move |(target, _)| TileAccess::Read { target, by_sample });
        let depth = match tests {
            Tests::Early | Tests::First => None,
            Tests::Late { own } => Some(TileAccess::Depth { own }),
        };
        let nothing = depth.is_none() && self.targets.iter().all(Option::is_none);
        let masked = nothing.then_some(TileAccess::Masked {
            halves: self.halves,
        });
        let colours = targets().filter_map(move |(target, pixel)| {
            let pixel = pixel?;
            Some(TileAccess::Colour {
                target,
                pixel,
                by_sample: by_sample && matches!(pixel, Pixel::Blended(_)),
            })
        });
        reads.chain(depth).chain(colours).chain(masked)
    }
}

/// What a program runs as, and what the hardware starting it is told.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Form {
    /// For a dispatch's workgroups.
    Compute(ComputeForm),
    /// For a draw's vertices.
    Vertex(VertexForm),
    /// For a draw's fragments.
    Fragment(FragmentForm),
}

/// What starting a compute program takes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ComputeForm {
    /// Its workgroup's size.
    pub workgroup_size: [u32; 3],
    /// The workgroup memory each workgroup takes, in bytes.
    pub workgroup_bytes: u32,
    /// Whether no two workgroups share a batch, whose lanes compute together.
    pub apart: bool,
}

impl ComputeForm {
    /// How its workgroups are packed; `None` where the V3D runs none their
    /// size.
    #[must_use]
    pub fn packing(&self) -> Option<Packing> {
        Packing::of(invocations(self.workgroup_size)?, self.apart)
    }
}

/// The numbers a vertex program reads, which the hardware fills rows of the
/// VPM with in this order, the instance's first.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VertexForm {
    /// Its instance's.
    pub instance: bool,
    /// Its vertex's.
    pub vertex: bool,
}

impl VertexForm {
    /// The row holding its instance's number.
    pub const INSTANCE_ROW: u32 = 0;

    /// The row holding its vertex's number.
    #[must_use]
    pub const fn vertex_row(self) -> u32 {
        self.instance as u32
    }

    /// The rows the program reads: its numbers.
    #[must_use]
    pub const fn numbers(self) -> u32 {
        self.instance as u32 + self.vertex as u32
    }

    /// The sectors of the VPM a batch of it takes writing `rows` rows, which
    /// lie over those the hardware fills.
    #[must_use]
    pub const fn sectors(self, rows: u32) -> u32 {
        let filled = self.numbers() + ATTRIBUTE_ROWS;
        let most = if rows > filled { rows } else { filled };
        most.div_ceil(SECTOR_ROWS)
    }
}

/// What starting a fragment program takes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FragmentForm {
    /// The components of varyings it loads, in the order it loads them.
    pub varyings: Vec<Varying>,
    /// Whether a point's place comes before them, two more.
    pub point_place: bool,
    /// Whether it reads its W at its pixel's centre.
    pub centre_w: bool,
    /// Whether its lanes read their quads' others, by a derivative or a
    /// lookup finding its own level.
    pub quads: bool,
    /// When its samples are tested.
    pub tests: Tests,
}

impl FragmentForm {
    /// The varyings it loads, a point's place among them.
    #[must_use]
    pub fn loads(&self) -> usize {
        self.varyings.len() + if self.point_place { 2 } else { 0 }
    }
}

/// A compiled program.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Program {
    /// Its instructions.
    pub code: Vec<u64>,
    /// The uniform stream, in the order the program reads it.
    pub uniforms: Vec<Uniform>,
    /// The threads it runs as.
    pub threads: Threads,
    /// Whether it runs to its end with no thread switch before the last: its
    /// first thread switch ends it.
    pub single_segment: bool,
    /// The bindings its uniforms name, by set and number.
    pub bindings: Vec<Binding>,
    /// The state records its lookups read, each [`RECORD_BYTES`] on from the
    /// one before.
    pub records: Vec<Record>,
    /// The scratch each thread takes, in bytes: a whole number of slots.
    pub scratch_bytes: u32,
    /// What it runs as.
    pub form: Form,
}

impl Program {
    /// What starting it as a compute program takes, if it is one.
    #[must_use]
    pub const fn compute(&self) -> Option<&ComputeForm> {
        match &self.form {
            Form::Compute(form) => Some(form),
            Form::Vertex(_) | Form::Fragment(_) => None,
        }
    }

    /// What starting it as a fragment program takes, if it is one.
    #[must_use]
    pub const fn fragment(&self) -> Option<&FragmentForm> {
        match &self.form {
            Form::Fragment(form) => Some(form),
            Form::Compute(_) | Form::Vertex(_) => None,
        }
    }
}
