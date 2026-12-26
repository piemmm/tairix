//! A render pipeline (`plans/GPU.md` GP9.8 decisions 5, 8, 11 and 16): three
//! programs compiled in turn by one worker — the fragment stage's, which
//! names the components of its inputs it reads; the vertex stage's, which
//! gives those alone; and the coordinate stage's, the vertex stage again,
//! which gives only where a vertex lies — and the state its draws go through,
//! its packets encoded once.
//!
//! What a pipeline is apart from the memory its programs lie in is a
//! `Drawing`: the driver's own resolve is one too.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_gpu::{
    Blend, BlendFactor, BlendOp, ColourMask, ColourTarget, CompareOp, CullMode, DepthBias,
    DepthStencilState, Error, Format, FrontFace, Keep, Loss, Multisample, PipelineStage,
    Rasterization, RenderStages, StencilFaceState, StencilOp, Topology, VertexBuffer, VertexStep,
};
use tairix_inline::ArrayVec;
use tairix_spirv::Interpolation;
use tairix_util::fallible::{collected, held};
use tairix_util::mathf::{clamp, single};

use crate::backend::{error, Core, Held, V3d, V3dContext};
use crate::cl::shader::Asked;
use crate::cl::{
    BlendConfig, BlendEnables, CentroidFlags, ColourMasks, DepthDirection, DepthOffset, FlatFlags,
    LineWidth, NoPerspectiveFlags, Packet, PointSize, SampleMask, Stages, TargetFormat,
    VaryingFlags, VertexCache, FLAGGED_VARYINGS, MAX_PACKET_BYTES, MAX_TARGETS, VARYING_RUNS,
};
use crate::info::LINE_BYTES;
use crate::pipeline::{compile, instruction_words, slots, Slots};
use crate::platform::{Carve, Platform};
use crate::program::{
    Attribute, Form, FragmentForm, FragmentSetting, Gives, OwnBlend, Pixel, Program, ProgramWord,
    Record, Setting, Tests, Threads, Uniform, Varying, VertexForm, VertexSetting, PREFETCH_BYTES,
    SECTOR_BYTES, THREAD_SLOTS,
};
use crate::target::ColourForm;

/// The packets a pipeline encodes once: which targets it blends into and how
/// each is, the runs of each of three kinds of varying flags, and one each of
/// its masks, its samples, its line's width, its point's size, its depth's
/// offset and the vertices it keeps.
const PACKED_PACKETS: usize = 1 + MAX_TARGETS + FLAGGINGS.len() * VARYING_RUNS + 6;

/// The bytes they take at most.
const PACKED_BYTES: usize = PACKED_PACKETS * MAX_PACKET_BYTES;

/// What a constant depth offset of a 16-bit depth is scaled by: the hardware
/// counts it in steps of a 24-bit one.
const STEPS_OF_16_BITS: f64 = 256.0;

/// The fewest and most batches of shaded vertices kept to be used again: the
/// 4.2 takes no fewer (Broadcom's GFXH-1744).
const CACHED: (u32, u32) = (2, 4);

/// A program as a draw runs it: where its instructions lie from its
/// pipeline's first, and what each draw writes it a stream of.
pub(crate) struct DrawProgram {
    code: u32,
    threads: Threads,
    single_segment: bool,
    pub(crate) uniforms: Vec<Uniform>,
    pub(crate) records: Vec<Record>,
    pub(crate) slots: Slots,
}

impl DrawProgram {
    /// `made`'s, its instructions — answered beside it — at `code`.
    fn of((program, slots): Made, code: u32) -> (Self, Vec<u64>) {
        let laid = Self {
            code,
            threads: program.threads,
            single_segment: program.single_segment,
            uniforms: program.uniforms,
            records: program.records,
            slots,
        };
        (laid, program.code)
    }

    /// What starts it, its pipeline's first instruction at `base`.
    pub(crate) fn word(&self, base: u32) -> Result<ProgramWord, Loss> {
        Ok(ProgramWord {
            code: base.checked_add(self.code).ok_or(Loss::Fault)?,
            threads: self.threads,
            single_segment: self.single_segment,
        })
    }

    /// The host bytes it holds past its own size.
    fn held_bytes(&self) -> u64 {
        held(&self.uniforms) + held(&self.records) + held(&self.slots)
    }
}

/// An attribute of a pipeline's vertices: the vertex buffer holding it, where
/// it starts there, and what it is.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Fed {
    pub(crate) buffer: usize,
    pub(crate) offset: u32,
    pub(crate) attribute: Attribute,
}

/// What a draw's tests are to the early depth buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct DepthUse {
    /// Whether the buffer may drop what it hides of the draw: its depth is
    /// tested, before its program runs, and nothing but the depth's test may
    /// change what is held.
    pub(crate) culls: bool,
    /// The way its comparison goes; none for one only the depth held passes,
    /// or nothing.
    pub(crate) way: Option<DepthDirection>,
    /// Whether the buffer takes its depths: those of a draw going neither way
    /// move nothing, and it would take a failing fragment's.
    pub(crate) taken: bool,
    /// Whether what it writes may be nearer than what was held, and farther.
    pub(crate) moves: [bool; 2],
}

/// The state a pipeline's draws go through.
pub(crate) struct DrawState {
    /// The packets no draw of the pipeline changes, encoded.
    pub(crate) packed: ArrayVec<u8, PACKED_BYTES>,
    /// What its primitives and fragments go through, its use of the early
    /// depth buffer apart.
    pub(crate) stages: Stages,
    pub(crate) compare: CompareOp,
    pub(crate) stencil: Option<[StencilFaceState; 2]>,
    /// Where the tile buffer's blends read the draw's constant, whether it is
    /// held from nought to one.
    pub(crate) constant: Option<Normalised>,
    pub(crate) depth: DepthUse,
    /// Whether its tests, which may drop or write something, must be made
    /// before its fragment program runs.
    pub(crate) tested_first: bool,
    pub(crate) topology: Topology,
    pub(crate) restart: bool,
    /// Whether none of its primitives or their samples can be drawn.
    pub(crate) nothing: bool,
}

/// Whether a blend constant is held from nought to one.
pub(crate) type Normalised = bool;

/// Everything of a render pipeline but the memory its programs lie in.
pub(crate) struct Drawing {
    pub(crate) coordinate: DrawProgram,
    pub(crate) vertex: DrawProgram,
    pub(crate) fragment: DrawProgram,
    pub(crate) attributes: Vec<Fed>,
    pub(crate) state: DrawState,
    pub(crate) asked: Asked,
    /// The components of varyings its fragment stage loads.
    pub(crate) varyings: u8,
    /// The VPM a batch of each vertex stage's takes, the coordinate stage's
    /// first.
    pub(crate) sectors: [u8; 2],
    pub(crate) push_bytes: u32,
    /// Whether a program reads the push constants' copy.
    pub(crate) copies_push: bool,
    /// The scratch each thread of any of its programs takes.
    pub(crate) scratch_bytes: u32,
    /// Whether its coordinate stage writes scratch, and whether any stage
    /// writes memory at all, through the TMU's cache.
    pub(crate) bins_dirty: bool,
    pub(crate) draws_dirty: bool,
}

/// The state a pipeline is described with, whoever describes it.
pub(crate) struct Described<'a> {
    pub(crate) vertex_buffers: &'a [VertexBuffer<'a>],
    pub(crate) topology: Topology,
    pub(crate) restart: bool,
    pub(crate) rasterization: Rasterization,
    pub(crate) depth_stencil: Option<DepthStencilState>,
    pub(crate) multisample: Multisample,
    /// Each colour target and the channels its draws write of it.
    pub(crate) targets: ArrayVec<(ColourTarget, ColourMask), MAX_TARGETS>,
}

/// A program compiled, and where its bindings lie in the sets a draw binds.
pub(crate) type Made = (Program, Slots);

/// A pipeline's programs as its worker compiled them, each vertex stage's
/// with the rows of the VPM it writes.
struct Compiled {
    coordinate: (Made, u32),
    vertex: (Made, u32),
    fragment: Made,
}

/// A pipeline made: its drawing, its programs' instructions — the coordinate
/// stage's, the vertex stage's and the fragment stage's, laid as the drawing
/// has them — and the bytes of their memory's start they end at.
pub(crate) struct Laid {
    pub(crate) drawing: Drawing,
    code: [Vec<u64>; 3],
    pub(crate) end: u64,
}

impl Laid {
    /// Write its programs into `carve`.
    pub(crate) fn write<C: Carve>(&self, carve: &C) -> Result<(), Error> {
        let drawing = &self.drawing;
        let programs = [&drawing.coordinate, &drawing.vertex, &drawing.fragment];
        let words = programs
            .into_iter()
            .zip(&self.code)
            .flat_map(|(laid, code)| {
                let start = laid.code as usize;
                instruction_words(code).map(move |(at, word)| (start + at, word))
            });
        carve
            .write_words(words)
            .map_err(|_| Error::Lost(Loss::Fault))
    }
}

impl<'a> Described<'a> {
    /// What `stages` describe, or the device's refusal of a target it renders
    /// none of.
    fn of(stages: RenderStages<'a>) -> Result<Self, Error> {
        let mut targets = ArrayVec::new();
        for (at, target) in stages.targets().iter().enumerate() {
            targets
                .try_push((*target, stages.writes(at)))
                .map_err(|_| Error::TooMany)?;
        }
        Ok(Self {
            vertex_buffers: stages.vertex_buffers(),
            topology: stages.topology(),
            restart: stages.primitive_restart(),
            rasterization: stages.rasterization(),
            depth_stencil: stages.depth_stencil(),
            multisample: stages.multisample(),
            targets,
        })
    }

    fn points(&self) -> bool {
        self.topology == Topology::Points
    }

    /// Each target its draws blend into, and how: in their fragment stage
    /// where the tile buffer's own blend would leave what no texel of the
    /// target's holds, or where its one constant is held for another's.
    fn blends(&self) -> Result<[Option<Blending>; MAX_TARGETS], Error> {
        let mut blends = [None; MAX_TARGETS];
        for (blending, (target, written)) in blends.iter_mut().zip(&self.targets) {
            let Some(blend) = target.blend.filter(|_| *written != ColourMask::NONE) else {
                continue;
            };
            let form = ColourForm::of(target.format)
                .filter(ColourForm::blends)
                .ok_or(Error::Unsupported)?;
            let (normalised, channels) = (form.normalised(), target.format.channels());
            let own = OwnBlend {
                blend,
                normalised,
                channels: u8::try_from(channels).map_err(|_| Error::Unsupported)?,
            };
            let by_tile = if channels == 4 {
                Some(blend)
            } else {
                by_whole_alpha(blend, normalised)
            };
            *blending = Some(Blending {
                own,
                by_tile: by_tile.filter(|blend| form.blends_by_tile(blend)),
            });
        }
        let held = tile_constant(&blends) == Some(true);
        for blending in blends.iter_mut().flatten() {
            if held && !blending.own.normalised {
                blending.by_tile = blending.by_tile.filter(|blend| !blend.reads_constant());
            }
        }
        Ok(blends)
    }

    /// What its fragment stage is compiled for, its targets blended into as
    /// `blends` says.
    fn fragment(&self, blends: &[Option<Blending>; MAX_TARGETS]) -> Result<FragmentSetting, Error> {
        let first = match self.targets.first() {
            Some((target, _)) => {
                let form = ColourForm::of(target.format).ok_or(Error::Unsupported)?;
                form.target
            }
            None => TargetFormat::UNUSED,
        };
        let spare = if first.floats() {
            Pixel::Halves { four: false }
        } else {
            Pixel::Words(1)
        };
        let mut targets = [None; MAX_TARGETS];
        let described = self.targets.iter().zip(blends);
        for (pixel, ((target, written), blending)) in targets.iter_mut().zip(described) {
            let form = ColourForm::of(target.format).ok_or(Error::Unsupported)?;
            if *written == ColourMask::NONE {
                continue;
            }
            let channels = target.format.channels();
            *pixel = Some(match blending {
                Some(Blending { own, by_tile: None }) => Pixel::Blended(*own),
                // The tile blends by the alpha it is given, whether or not its
                // texels keep one.
                _ if form.blends() => Pixel::Halves {
                    four: channels > 2 || blending.is_some(),
                },
                _ => Pixel::Words(u8::try_from(channels).map_err(|_| Error::Unsupported)?),
            });
        }
        Ok(FragmentSetting {
            targets,
            spare,
            multisample: self.multisample.samples > 1,
            points: self.points(),
            alpha_to_coverage: self.multisample.alpha_to_coverage,
            tests_write: self.depth_stencil.is_some_and(|state| state.writes()),
        })
    }

    /// Its vertices' attributes, in the order its programs number them.
    fn attributes(&self) -> Result<Vec<Fed>, Error> {
        let count = self.vertex_buffers.iter().map(|b| b.attributes.len()).sum();
        let mut fed = Vec::new();
        fed.try_reserve_exact(count)
            .map_err(|_| Error::OutOfMemory)?;
        for (at, buffer) in self.vertex_buffers.iter().enumerate() {
            // A draw binds the buffer at a multiple of its widest alignment.
            let bound = buffer
                .attributes
                .iter()
                .map(|attribute| attribute.format.attribute_alignment())
                .fold(1, u32::max);
            fed.extend(buffer.attributes.iter().map(|attribute| {
                Fed {
                    buffer: at,
                    offset: attribute.offset,
                    attribute: Attribute {
                        location: attribute.location,
                        format: attribute.format,
                        stride: buffer.stride,
                        instanced: buffer.step == VertexStep::Instance,
                        aligned: [bound, buffer.stride, attribute.offset]
                            .iter()
                            .all(|bytes| bytes.is_multiple_of(4)),
                    },
                }
            }));
        }
        Ok(fed)
    }

    /// Its three programs, each compiled in turn by `compile` for what it is
    /// told: the fragment stage's first.
    fn compiled(
        &self,
        fed: &[Fed],
        fragment: FragmentSetting,
        mut compile: impl FnMut(&Setting) -> Result<Made, Error>,
    ) -> Result<Compiled, Error> {
        let fragment = compile(&Setting::Fragment(fragment))?;
        let read = fragment.0.fragment().ok_or(Error::Malformed)?;
        let given = read.varyings.iter().map(|v| (v.location, v.component));
        let given = collected(read.varyings.len(), given).ok_or(Error::OutOfMemory)?;
        let attributes = collected(fed.len(), fed.iter().map(|fed| fed.attribute));
        let mut setting = VertexSetting {
            attributes: attributes.ok_or(Error::OutOfMemory)?,
            points: self.points(),
            gives: Gives::Shaded(given),
        };
        let rows = setting.rows();
        let shading = Setting::Vertex(setting);
        let vertex = (compile(&shading)?, rows);
        let Setting::Vertex(shading) = shading else {
            return Err(Error::Malformed);
        };
        setting = VertexSetting {
            gives: Gives::Place,
            ..shading
        };
        let rows = setting.rows();
        let coordinate = (compile(&Setting::Vertex(setting))?, rows);
        Ok(Compiled {
            coordinate,
            vertex,
            fragment,
        })
    }

    /// The pipeline of it, its programs compiled by `compile` and laid from
    /// byte `at` of their memory on, given `push_bytes` of push constants by
    /// each draw, on `core`.
    pub(crate) fn laid(
        &self,
        compile: impl FnMut(&Setting) -> Result<Made, Error>,
        at: u64,
        (push_bytes, core): (u32, Core),
    ) -> Result<Laid, Error> {
        let attributes = self.attributes()?;
        let blends = self.blends()?;
        let setting = self.fragment(&blends)?;
        let Compiled {
            coordinate: (coordinate, place_rows),
            vertex: (vertex, shaded_rows),
            fragment,
        } = self.compiled(&attributes, setting, compile)?;
        let (&Form::Vertex(places), &Form::Vertex(shades), Form::Fragment(form)) =
            (&coordinate.0.form, &vertex.0.form, &fragment.0.form)
        else {
            return Err(Error::Malformed);
        };
        let mut sectors = [0u8; 2];
        for (sectors, taken) in sectors
            .iter_mut()
            .zip([places.sectors(place_rows), shades.sectors(shaded_rows)])
        {
            *sectors = u8::try_from(taken).map_err(|_| Error::TooLarge)?;
        }
        let state = self.state(form, &blends, (sectors, core.vpm_bytes))?;
        let asked = asked(places, shades, form, &setting);
        let varyings = u8::try_from(form.varyings.len()).map_err(|_| Error::TooLarge)?;
        let programs = [&coordinate.0, &vertex.0, &fragment.0];
        let copies_push = programs
            .iter()
            .any(|program| program.uniforms.contains(&Uniform::PushAddress));
        let scratch = programs.map(|program| program.scratch_bytes);
        let mut starts = [0u32; 3];
        let mut end = at;
        for (start, program) in starts.iter_mut().zip(programs) {
            let line = end.next_multiple_of(LINE_BYTES.into());
            *start = u32::try_from(line).map_err(|_| Error::TooLarge)?;
            end = line + program.code.len() as u64 * 8 + u64::from(PREFETCH_BYTES);
        }
        let (coordinate, places_code) = DrawProgram::of(coordinate, starts[0]);
        let (vertex, shades_code) = DrawProgram::of(vertex, starts[1]);
        let (fragment, fragment_code) = DrawProgram::of(fragment, starts[2]);
        Ok(Laid {
            drawing: Drawing {
                coordinate,
                vertex,
                fragment,
                attributes,
                state,
                asked,
                varyings,
                sectors,
                push_bytes,
                copies_push,
                scratch_bytes: scratch.into_iter().fold(0, u32::max),
                bins_dirty: scratch[0] > 0,
                draws_dirty: scratch[1..].iter().any(|&bytes| bytes > 0),
            },
            code: [places_code, shades_code, fragment_code],
            end,
        })
    }

    /// The state its draws go through, their fragments of `form` and blended
    /// as `blends` says, their vertex stages' batches taking `sectors` each of
    /// `vpm_bytes` of VPM.
    fn state(
        &self,
        form: &FragmentForm,
        blends: &[Option<Blending>; MAX_TARGETS],
        (sectors, vpm_bytes): ([u8; 2], u32),
    ) -> Result<DrawState, Error> {
        let mut packed = ArrayVec::new();
        let mut pack = |packet: Packet| {
            let mut bytes = [0; MAX_PACKET_BYTES];
            let len = packet.encode(&mut bytes).map_err(|_| Error::Unsupported)?;
            bytes[..len]
                .iter()
                .try_for_each(|&byte| packed.try_push(byte))
                .map_err(|_| Error::TooLarge)
        };
        let raster = &self.rasterization;
        let triangles = matches!(
            self.topology,
            Topology::Triangles | Topology::TriangleStrip | Topology::TriangleFan
        );
        let drawn = |dropped: CullMode| {
            !triangles || (raster.cull != dropped && raster.cull != CullMode::Both)
        };
        let faces = [
            (drawn(CullMode::Front), Stages::FRONT_FACES),
            (drawn(CullMode::Back), Stages::BACK_FACES),
        ];
        let mut stages = Stages::NONE;
        let mut set = |on: bool, stage: Stages| {
            if on {
                stages = stages.with(stage);
            }
        };
        for (on, stage) in faces {
            set(on, stage);
        }
        set(
            raster.front_face == FrontFace::CounterClockwise,
            Stages::COUNTER_CLOCKWISE_FRONT,
        );
        set(self.multisample.samples > 1, Stages::FOUR_SAMPLES);
        let bias = raster.depth_bias.filter(|_| triangles);
        set(bias.is_some(), Stages::DEPTH_OFFSET);
        let (compare, writes, stencil) = self
            .depth_stencil
            .map_or((CompareOp::Always, false, None), |state| {
                (state.depth_compare, state.depth_write, state.stencil)
            });
        set(writes, Stages::DEPTH_WRITE);
        set(stencil.is_some(), Stages::STENCIL);
        let constant = tile_constant(blends);
        let blends = tile_blends(blends)?;
        set(!blends.is_empty(), Stages::BLEND);
        if !blends.is_empty() {
            let blended = blends.iter().fold(0, |all, blend| all | blend.targets);
            pack(BlendEnables(blended).into())?;
        }
        for &blend in &blends {
            pack(blend.into())?;
        }
        let mut masks = [ColourMask::NONE; MAX_TARGETS];
        for (mask, (_, written)) in masks.iter_mut().zip(&self.targets) {
            *mask = *written;
        }
        pack(ColourMasks(masks).into())?;
        let samples = self.samples();
        pack(SampleMask(samples).into())?;
        pack_interpolation(&form.varyings, &mut pack)?;
        pack(
            LineWidth {
                pixels: raster.line_width,
            }
            .into(),
        )?;
        // What no vertex says the size of is a pixel.
        pack(PointSize { pixels: 1.0 }.into())?;
        if let Some(bias) = bias {
            let format = self.depth_stencil.map(|state| state.format);
            pack(offset(bias, format).into())?;
        }
        let cached = |sectors: u8| cached(sectors, vpm_bytes);
        pack(
            VertexCache {
                binning: cached(sectors[0]),
                rendering: cached(sectors[1]),
            }
            .into(),
        )?;
        Ok(DrawState {
            packed,
            stages,
            compare,
            stencil,
            constant,
            depth: depth_use(compare, writes, stencil, form.tests),
            tested_first: form.tests == Tests::First
                && (writes || stencil.is_some() || compare != CompareOp::Always),
            topology: self.topology,
            restart: self.restart,
            nothing: samples == 0 || faces.iter().all(|(on, _)| !on),
        })
    }

    /// The samples its fragments may cover, as the hardware counts them.
    fn samples(&self) -> u8 {
        let Multisample { samples, mask, .. } = self.multisample;
        if samples > 1 {
            mask.to_le_bytes()[0] & SampleMask::EVERY
        } else if mask & 1 != 0 {
            SampleMask::EVERY
        } else {
            0
        }
    }
}

/// The batches of vertices of `sectors` each kept shaded in half of `vpm_bytes`
/// of VPM, one more being shaded, so binning and rendering never wait on each
/// other for room.
fn cached(sectors: u8, vpm_bytes: u32) -> u8 {
    let batches = vpm_bytes / 2 / (u32::from(sectors.max(1)) * SECTOR_BYTES);
    let kept = batches.saturating_sub(1).clamp(CACHED.0, CACHED.1);
    // Four at most.
    kept.to_le_bytes()[0]
}

/// What the hardware is asked for by programs told `places` and `shades` of
/// their vertices and running as `form` over their fragments, whose pipeline
/// fixes `setting`.
fn asked(
    places: VertexForm,
    shades: VertexForm,
    form: &FragmentForm,
    setting: &FragmentSetting,
) -> Asked {
    [
        (setting.points, Asked::POINT_SIZE),
        (places.vertex, Asked::COORDINATE_VERTEX),
        (places.instance, Asked::COORDINATE_INSTANCE),
        (shades.vertex, Asked::VERTEX_VERTEX),
        (shades.instance, Asked::VERTEX_INSTANCE),
        (
            form.tests.late(),
            Asked::WRITES_DEPTH.with(Asked::LATE_TESTS),
        ),
        (form.centre_w, Asked::CENTRE_W),
        (!form.point_place, Asked::NO_POINT_PLACE),
        (setting.reads_tile(), Asked::ONE_PRIMITIVE),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .fold(Asked::NONE, |all, (_, asked)| all.with(asked))
}

/// How a target is blended into.
#[derive(Copy, Clone, Debug)]
struct Blending {
    /// As the fragment stage blends it.
    own: OwnBlend,
    /// As the tile buffer does; `None` where the fragment stage must.
    by_tile: Option<Blend>,
}

/// Whether the constant `blends` have the tile buffer read is held from nought
/// to one, as it is where any of them is into a normalised target; `None` where
/// none reads it.
fn tile_constant(blends: &[Option<Blending>; MAX_TARGETS]) -> Option<Normalised> {
    blends
        .iter()
        .flatten()
        .filter(|blending| blending.by_tile.is_some_and(|blend| blend.reads_constant()))
        .map(|blending| blending.own.normalised)
        .reduce(|any, normalised| any || normalised)
}

/// Each blend of `blends` the tile buffer makes, with the targets it is of.
fn tile_blends(
    blends: &[Option<Blending>; MAX_TARGETS],
) -> Result<ArrayVec<BlendConfig, MAX_TARGETS>, Error> {
    let mut made = ArrayVec::<BlendConfig, MAX_TARGETS>::new();
    for (at, blending) in blends.iter().enumerate() {
        let Some(blend) = blending.and_then(|blending| blending.by_tile) else {
            continue;
        };
        let bit = 1 << at;
        if let Some(held) = made.iter_mut().find(|held| held.blend == blend) {
            held.targets |= bit;
        } else {
            let first = BlendConfig {
                targets: bit,
                blend,
            };
            made.try_push(first).map_err(|_| Error::TooMany)?;
        }
    }
    Ok(made)
}

/// `blend` into a target, `normalised` or not, whose texels keep no alpha, which
/// reads as one: the tile holds whatever it was given there, here the source's,
/// and nothing reads it. `None` where no factor of one source says it: a colour
/// saturated against a whole alpha is scaled by the least of its own and nought,
/// which is nought but of a negative one.
fn by_whole_alpha(blend: Blend, normalised: bool) -> Option<Blend> {
    let saturates = |factor| factor == BlendFactor::SourceAlphaSaturate;
    let scaled = [blend.source_color, blend.destination_color];
    if !normalised && scaled.into_iter().any(saturates) {
        return None;
    }
    let known = |factor| match factor {
        BlendFactor::DestinationAlpha => BlendFactor::One,
        BlendFactor::OneMinusDestinationAlpha | BlendFactor::SourceAlphaSaturate => {
            BlendFactor::Zero
        }
        factor => factor,
    };
    Some(Blend {
        source_color: known(blend.source_color),
        destination_color: known(blend.destination_color),
        source_alpha: BlendFactor::One,
        destination_alpha: BlendFactor::Zero,
        alpha: BlendOp::Add,
        ..blend
    })
}

/// A kind of varying flags: whether a varying has it, the packet stating a run
/// of them, and the one clearing every one.
type Flagging = (fn(&Varying) -> bool, fn(VaryingFlags) -> Packet, Packet);

/// Each kind.
const FLAGGINGS: [Flagging; 3] = [
    (
        |varying| matches!(varying.interpolation, Interpolation::Flat),
        |flags| Packet::FlatFlags(FlatFlags(flags)),
        Packet::NoFlat,
    ),
    (
        |varying| matches!(varying.interpolation, Interpolation::NoPerspective),
        |flags| Packet::NoPerspectiveFlags(NoPerspectiveFlags(flags)),
        Packet::EveryPerspective,
    ),
    (
        |varying| varying.centroid,
        |flags| Packet::CentroidFlags(CentroidFlags(flags)),
        Packet::NoCentroid,
    ),
];

/// Hand `pack` how each of `varyings` is interpolated: for each kind of flag, a
/// packet a run holding any, or the one clearing every one.
fn pack_interpolation(
    varyings: &[Varying],
    pack: &mut impl FnMut(Packet) -> Result<(), Error>,
) -> Result<(), Error> {
    for (has, packet, none) in FLAGGINGS {
        let mut alone = true;
        for (run, varyings) in (0u8..).zip(varyings.chunks(FLAGGED_VARYINGS as usize)) {
            let flags = varyings
                .iter()
                .rev()
                .fold(0, |flags, varying| flags << 1 | u32::from(has(varying)));
            if flags != 0 {
                pack(packet(VaryingFlags { run, flags, alone }))?;
                alone = false;
            }
        }
        if alone {
            pack(none)?;
        }
    }
    Ok(())
}

/// The depth offset `bias` of a depth buffer of `format`.
fn offset(bias: DepthBias, format: Option<Format>) -> DepthOffset {
    let steps = if format == Some(Format::Depth16Unorm) {
        STEPS_OF_16_BITS
    } else {
        1.0
    };
    // Past a single's range the offset is past any depth as it is.
    let finite = |value| single(clamp(value, f32::MIN.into(), f32::MAX.into()));
    DepthOffset {
        factor: finite(bias.slope),
        units: finite(bias.constant * steps),
        limit: finite(bias.clamp),
    }
}

/// What a draw comparing depths by `compare`, writing them where `writes` and
/// tested against `stencil` when `tests` says, is to the early depth buffer.
fn depth_use(
    compare: CompareOp,
    writes: bool,
    stencil: Option<[StencilFaceState; 2]>,
    tests: Tests,
) -> DepthUse {
    use DepthDirection::{Greater, Less};
    let (way, compared) = match compare {
        CompareOp::Less | CompareOp::LessOrEqual => (Some(Less), true),
        CompareOp::Greater | CompareOp::GreaterOrEqual => (Some(Greater), true),
        CompareOp::Equal | CompareOp::Never => (None, true),
        CompareOp::NotEqual | CompareOp::Always => (None, false),
    };
    // What a hidden sample's stencil test would write must be what is held.
    let still = stencil.is_none_or(|faces| {
        faces
            .iter()
            .all(|face| face.compare == CompareOp::Always && face.depth_fail == StencilOp::Keep)
    });
    DepthUse {
        culls: compared && still && !tests.late(),
        way,
        taken: writes && way.is_some(),
        moves: [Less, Greater].map(|to| writes && (!compared || way == Some(to))),
    }
}

impl Drawing {
    /// Each of its programs, the coordinate stage's first and the fragment
    /// stage's last.
    pub(crate) const fn programs(&self) -> [&DrawProgram; 3] {
        [&self.coordinate, &self.vertex, &self.fragment]
    }

    /// The scratch its threads take together on `core`: each thread index of
    /// every QPU a thread's.
    fn scratch(&self, core: Core) -> u64 {
        u64::from(THREAD_SLOTS) * u64::from(core.qpus) * u64::from(self.scratch_bytes)
    }

    /// The host bytes it holds past its own size.
    fn held_bytes(&self) -> u64 {
        self.programs()
            .iter()
            .fold(held(&self.attributes), |bytes, program| {
                bytes + program.held_bytes()
            })
    }
}

/// A render pipeline: its programs in memory the GPU only reads, and beside it
/// the scratch its threads take.
pub struct V3dRender<P: Platform> {
    held: Held<P>,
    drawing: Drawing,
}

impl<P: Platform> fmt::Debug for V3dRender<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("V3dRender")
            .field("code", &self.held.carve().map(Carve::address))
            .field("topology", &self.drawing.state.topology)
            .finish_non_exhaustive()
    }
}

impl<P: Platform> V3dRender<P> {
    /// Everything of it but where its programs lie.
    pub(crate) const fn drawing(&self) -> &Drawing {
        &self.drawing
    }

    /// Where its programs lie, and its scratch where it takes any.
    pub(crate) fn placed(&self) -> Result<(u32, Option<u32>), Loss> {
        let code = self.held.carve().ok_or(Loss::Fault)?;
        Ok((code.address(), self.held.beside().map(Carve::address)))
    }
}

/// The render pipeline `stages` describe in `context`, its programs compiled
/// by one worker of its own and admitted for its layout, the memory it keeps
/// charged through `keep` before any is made.
pub(crate) fn create<P: Platform>(
    backend: &V3d<P>,
    context: &Arc<V3dContext<P>>,
    stages: RenderStages<'_>,
    keep: &Keep<'_>,
) -> Result<V3dRender<P>, Error> {
    let own = context.own().ok_or(Error::Lost(Loss::Fault))?;
    let platform = &backend.shared.platform;
    let (vertex, fragment) = (stages.vertex(), stages.fragment());
    let mut sandbox = platform.compile_sandbox();
    let compile = |setting: &Setting| {
        let stage = if matches!(setting, Setting::Fragment(_)) {
            fragment
        } else {
            Some(vertex)
        };
        match stage {
            Some(stage) => {
                let program = compile(&mut sandbox, stage, setting)?;
                let slots = slots(&program, stage)?;
                Ok((program, slots))
            }
            None => backend.shared.programs.nothing(&mut sandbox, setting),
        }
    };
    let given = (vertex.push_constants().bytes, backend.core);
    let mut laid = Described::of(stages)?.laid(compile, 0, given)?;
    // Its worker ends before the pipeline's own memory is made.
    drop(sandbox);
    let drawing = &mut laid.drawing;
    drawing.draws_dirty |= fragment.is_some_and(|stage: PipelineStage<'_>| stage.writes_memory());
    let scratch = drawing.scratch(backend.core);
    let page = PAGE_SIZE as u64;
    let upkeep = keep.charge(
        laid.end.next_multiple_of(page)
            + scratch.next_multiple_of(page)
            + laid.drawing.held_bytes(),
    )?;
    let mut held = Held::new(context)?;
    held.pay(upkeep);
    let carve = |bytes: u64, access| {
        let bytes = usize::try_from(bytes).map_err(|_| Error::TooLarge)?;
        platform.carve(&own.domain, bytes, access).map_err(error)
    };
    held.keep(carve(laid.end, DmaAccess::Read)?);
    if scratch != 0 {
        held.keep_beside(carve(scratch, DmaAccess::ReadWrite)?);
    }
    laid.write(held.carve().ok_or(Error::Lost(Loss::Fault))?)?;
    Ok(V3dRender {
        held,
        drawing: laid.drawing,
    })
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
