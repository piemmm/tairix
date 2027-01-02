//! The compile sandbox's grammar: what a pipeline fixes of the stage a
//! request asks for, and the program or the refusal a reply answers. Every
//! field is read back totally, a list's count held to its bound and to what
//! the message still holds before anything is reserved.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{Blend, BlendOp, Format, MAX_VERTEX_ATTRIBUTES};
use tairix_sandbox::wire::{Reader, Refusable, WireError, Writer};
use tairix_sandbox::MAX_FRAME;
use tairix_spirv::{Interpolation, MAX_BINDINGS};

use super::CompileFailure;
use crate::cl::{BLEND_FACTORS, MAX_TARGETS};
use crate::compile::{Refusal, Unsupported};
use crate::program::{
    Attribute, Axis, Binding, ComputeForm, Form, FragmentForm, FragmentSetting, Gives, OwnBlend,
    Pixel, Program, Record, RecordKind, Setting, Tests, Threads, Uniform, UtileStep, Varying,
    VertexForm, VertexSetting, ViewField, ViewportTerm, MAX_INSTRUCTIONS, MAX_RECORDS,
    MAX_UNIFORMS, MAX_VARYINGS,
};
use crate::texture::block_phase;

pub(super) const REPLY_PROGRAM: u8 = 1;
pub(super) const REPLY_REFUSED: u8 = 2;
pub(super) const REPLY_MALFORMED: u8 = 3;

const REFUSED_MALFORMED: u8 = 1;
pub(super) const REFUSED_BUDGET: u8 = 2;
const REFUSED_MEMORY: u8 = 3;
const REFUSED_IMAGE: u8 = 4;
const REFUSED_WIDE: u8 = 5;
const REFUSED_PER_SAMPLE: u8 = 6;

/// A stage in a setting, and in the form of a program of it.
const STAGE_COMPUTE: u8 = 0;
const STAGE_VERTEX: u8 = 1;
const STAGE_FRAGMENT: u8 = 2;

/// A vertex stage's setting's flags.
const VERTEX_POINTS: u8 = 1;
const VERTEX_SHADED: u8 = 1 << 1;

/// An attribute's flags.
const ATTRIBUTE_INSTANCED: u8 = 1;
const ATTRIBUTE_ALIGNED: u8 = 1 << 1;

/// A fragment stage's setting's flags.
const FRAGMENT_MULTISAMPLE: u8 = 1;
const FRAGMENT_POINTS: u8 = 1 << 1;
const FRAGMENT_ALPHA_TO_COVERAGE: u8 = 1 << 2;
const FRAGMENT_TESTS_WRITE: u8 = 1 << 3;
const FRAGMENT_HALVES: u8 = 1 << 4;
const FRAGMENT_FLAGS: u8 = FRAGMENT_MULTISAMPLE
    | FRAGMENT_POINTS
    | FRAGMENT_ALPHA_TO_COVERAGE
    | FRAGMENT_TESTS_WRITE
    | FRAGMENT_HALVES;

/// Each thing a fragment program writes of a target, by its code in a
/// setting.
const PIXELS: [Option<Pixel>; 7] = [
    None,
    Some(Pixel::Halves { four: false }),
    Some(Pixel::Halves { four: true }),
    Some(Pixel::Words(1)),
    Some(Pixel::Words(2)),
    Some(Pixel::Words(3)),
    Some(Pixel::Words(4)),
];

/// The code of a pixel a program blends itself, which its blend follows.
const PIXEL_BLENDED: u8 = 7;

const _: () = assert!(PIXELS.len() == PIXEL_BLENDED as usize);

/// Such a blend's flags.
const BLENDED_NORMALISED: u8 = 1;

/// A compute program's form's flag.
const KEEPS_APART: u8 = 1;

/// A vertex program's form's flags.
const READS_INSTANCE: u8 = 1;
const READS_VERTEX: u8 = 1 << 1;

/// A fragment program's form's flags.
const TAKES_POINT_PLACE: u8 = 1;
const READS_CENTRE_W: u8 = 1 << 1;
const READS_QUADS: u8 = 1 << 2;

/// Each time a fragment is tested, by its code in a form.
const TESTS: [Tests; 4] = [
    Tests::Early,
    Tests::First,
    Tests::Late { own: false },
    Tests::Late { own: true },
];

/// Each way a varying varies, by its code in a form, its centroid's flag
/// apart.
const INTERPOLATIONS: [Interpolation; 3] = [
    Interpolation::Smooth,
    Interpolation::NoPerspective,
    Interpolation::Flat,
];
const VARYING_CENTROID: u8 = 1 << 7;

const UNIFORM_CONSTANT: u8 = 0;
const UNIFORM_PUSH: u8 = 1;
const UNIFORM_PUSH_ADDRESS: u8 = 2;
const UNIFORM_PUSH_RANGE: u8 = 3;
const UNIFORM_ADDRESS: u8 = 4;
const UNIFORM_RANGE: u8 = 5;
const UNIFORM_GROUPS_X: u8 = 6;
const UNIFORM_GROUPS_Y: u8 = 7;
const UNIFORM_GROUPS_Z: u8 = 8;
const UNIFORM_WORKGROUP_MEMORY: u8 = 9;
const UNIFORM_SCRATCH: u8 = 10;
const UNIFORM_SCRATCH_STRIDE: u8 = 11;
const UNIFORM_DISCARD: u8 = 12;
const UNIFORM_BASE_X: u8 = 13;
const UNIFORM_BASE_Y: u8 = 14;
const UNIFORM_BASE_Z: u8 = 15;
const UNIFORM_TEXTURE: u8 = 16;
const UNIFORM_SAMPLER: u8 = 17;
const UNIFORM_VIEW: u8 = 18;
const UNIFORM_VERTEX_BASE: u8 = 19;
const UNIFORM_INSTANCE_BASE: u8 = 20;
const UNIFORM_ATTRIBUTE: u8 = 21;
const UNIFORM_ATTRIBUTE_LAST: u8 = 22;
const UNIFORM_ZEROS: u8 = 23;
const UNIFORM_X_SCALE: u8 = 24;
const UNIFORM_Y_SCALE: u8 = 25;
const UNIFORM_Z_SCALE: u8 = 26;
const UNIFORM_Z_OFFSET: u8 = 27;
const UNIFORM_BLEND_CONSTANT: u8 = 28;
const UNIFORM_BOUND_ON_BLOCKS: u8 = 29;
/// Whether what a sampler is read for returns halves, and whether it is made for
/// whole quads.
const SAMPLER_HALVES: u8 = 1;
const SAMPLER_QUADS: u8 = 1 << 1;
/// The first of the kinds of the bytes a binding is asked for: one for each of
/// [`WITHIN_BYTES`], so that an entry takes no more than its place does.
const UNIFORM_WITHIN: u8 = 30;
/// How many a program asks for: what one access of its moves.
const WITHIN_BYTES: [u32; 5] = [2, 4, 8, 12, 16];
/// A kind no entry is of.
const UNIFORM_NONE: u8 = u8::MAX;
/// A blend constant's channel's flag: it is held from nought to one.
const CONSTANT_NORMALISED: u8 = 1 << 2;
const CONSTANT_CHANNEL: u8 = 3;

const RECORD_SAMPLED: u8 = 0;
const RECORD_TEXELS: u8 = 1;
const RECORD_SAMPLER: u8 = 2;
const RECORD_COMPARED: u8 = 3;

// Every field has a code.
const _: () = assert!(
    VIEW_FIELDS.len()
        == core::mem::variant_count::<ViewField>() - 1 + core::mem::variant_count::<UtileStep>()
);

/// Each [`ViewField`] by its code in a reply.
pub(super) const VIEW_FIELDS: [ViewField; 19] = [
    ViewField::Width,
    ViewField::Height,
    ViewField::Depth,
    ViewField::Layers,
    ViewField::Levels,
    ViewField::Samples,
    ViewField::Alpha,
    ViewField::Base,
    ViewField::LayerBytes,
    ViewField::SliceBytes,
    ViewField::Utile(UtileStep::Right),
    ViewField::Utile(UtileStep::Down),
    ViewField::Utile(UtileStep::Block),
    ViewField::Utile(UtileStep::Column),
    ViewField::Utile(UtileStep::Row),
    ViewField::Utile(UtileStep::Swizzle),
    ViewField::ReferenceScale,
    ViewField::ReferenceFloor,
    ViewField::ReferenceCeiling,
];

/// An attribute in a setting: its location, format, stride, flags and phase.
const ATTRIBUTE_BYTES: usize = 4 + 1 + 4 + 1 + 1;

/// A component a vertex stage gives in a setting: its location and place.
const GIVEN_BYTES: usize = 4 + 1;

/// The most a setting takes: a vertex stage's, its stage, flags and the counts
/// of its two lists before them.
pub(super) const MAX_SETTING_BYTES: usize = 1
    + 1
    + 4
    + MAX_VERTEX_ATTRIBUTES as usize * ATTRIBUTE_BYTES
    + 4
    + MAX_VARYINGS as usize * GIVEN_BYTES;

/// A varying in a form: its location, component and how it varies.
const VARYING_BYTES: usize = 4 + 1 + 1;

/// The most a form takes: a fragment program's, its stage, flags, tests and
/// the count of its varyings before them.
const MAX_FORM_BYTES: usize = 1 + 1 + 1 + 4 + MAX_VARYINGS as usize * VARYING_BYTES;

/// A compute program's form: its stage, workgroup, memory and flag.
const COMPUTE_FORM_BYTES: usize = 1 + 3 * 4 + 4 + 1;
const _: () = assert!(COMPUTE_FORM_BYTES <= MAX_FORM_BYTES);

/// A reply's fixed fields: its kind, the threads, the segment, the scratch and
/// the four counts.
const REPLY_FIXED_BYTES: usize = 1 + 4 + 1 + 4 + 4 * 4;

/// A binding in a reply: its set, number and descriptors.
const BINDING_BYTES: usize = 3 * 4;

/// An instruction in a reply.
const WORD_BYTES: usize = 8;

/// The most a uniform entry takes in a reply: its kind and three words.
pub(super) const MAX_ENTRY_BYTES: usize = 1 + 3 * 4;

/// A record in a reply: its binding, descriptor and kind.
const RECORD_ENTRY_BYTES: usize = 2 * 4 + 1;

// Every program within the compiler's bounds is answered in one frame.
const _: () = assert!(
    REPLY_FIXED_BYTES
        + MAX_FORM_BYTES
        + MAX_BINDINGS * BINDING_BYTES
        + MAX_INSTRUCTIONS * WORD_BYTES
        + MAX_UNIFORMS * MAX_ENTRY_BYTES
        + MAX_RECORDS * RECORD_ENTRY_BYTES
        <= MAX_FRAME
);

/// `flag` where `holds`, else none.
const fn flag(holds: bool, flag: u8) -> u8 {
    if holds {
        flag
    } else {
        0
    }
}

/// `item`'s code among `codes`; one past them for one that has none.
fn code_of<T: PartialEq>(codes: &[T], item: &T) -> u8 {
    codes
        .iter()
        .position(|code| code == item)
        .and_then(|at| u8::try_from(at).ok())
        .unwrap_or(u8::MAX)
}

/// The item of `codes` the next byte names.
fn coded<T: Copy>(r: &mut Reader<'_>, codes: &[T]) -> Result<T, WireError> {
    codes
        .get(usize::from(r.u8()?))
        .copied()
        .ok_or(WireError::Malformed)
}

/// The next byte, a combination of the flags `all` alone.
fn flags(r: &mut Reader<'_>, all: u8) -> Result<u8, WireError> {
    Some(r.u8()?)
        .filter(|flags| flags & !all == 0)
        .ok_or(WireError::Malformed)
}

/// What a list's reading meets: a broken grammar, or no memory for it.
pub(super) enum Untaken {
    Malformed,
    NoMemory,
}

impl From<WireError> for Untaken {
    fn from(_: WireError) -> Self {
        Self::Malformed
    }
}

impl From<Untaken> for CompileFailure {
    fn from(untaken: Untaken) -> Self {
        match untaken {
            Untaken::Malformed => Self::ReplyMalformed,
            Untaken::NoMemory => Self::NoMemory,
        }
    }
}

/// A list of at most `most` items, each `least` bytes or more, read by
/// `item`: its count checked against both before anything is reserved.
pub(super) fn take_list<'a, T>(
    r: &mut Reader<'a>,
    (most, least): (usize, usize),
    item: impl Fn(&mut Reader<'a>) -> Result<T, WireError>,
) -> Result<Vec<T>, Untaken> {
    let count = r.u32()? as usize;
    if count > most || count > r.remaining() / least {
        return Err(Untaken::Malformed);
    }
    let mut items = Vec::new();
    items
        .try_reserve_exact(count)
        .map_err(|_| Untaken::NoMemory)?;
    for _ in 0..count {
        items.push(item(r)?);
    }
    Ok(items)
}

/// `list`'s count, then each of its items as `put` writes it.
fn put_list<T>(
    w: &mut Writer<Refusable>,
    list: &[T],
    mut put: impl FnMut(&mut Writer<Refusable>, &T),
) {
    w.u32(u32::try_from(list.len()).unwrap_or(u32::MAX));
    for item in list {
        put(w, item);
    }
}

/// `setting` written.
pub(super) fn put_setting(w: &mut Writer<Refusable>, setting: &Setting) {
    match setting {
        Setting::Compute(size) => {
            w.u8(STAGE_COMPUTE);
            for &axis in size {
                w.u32(axis);
            }
        }
        Setting::Vertex(VertexSetting {
            attributes,
            points,
            gives,
        }) => {
            w.u8(STAGE_VERTEX);
            let (shaded, given) = match gives {
                Gives::Place => (false, &[][..]),
                Gives::Shaded(given) => (true, given.as_slice()),
            };
            w.u8(flag(*points, VERTEX_POINTS) | flag(shaded, VERTEX_SHADED));
            put_list(w, attributes, |w, attribute| {
                w.u32(attribute.location);
                w.u8(code_of(&Format::ALL, &attribute.format));
                w.u32(attribute.stride);
                w.u8(flag(attribute.instanced, ATTRIBUTE_INSTANCED)
                    | flag(attribute.aligned, ATTRIBUTE_ALIGNED));
                w.u8(attribute.phase);
            });
            put_list(w, given, |w, &(location, component)| {
                w.u32(location);
                w.u8(component);
            });
        }
        Setting::Fragment(FragmentSetting {
            targets,
            halves,
            multisample,
            points,
            alpha_to_coverage,
            tests_write,
        }) => {
            w.u8(STAGE_FRAGMENT);
            w.u8(flag(*multisample, FRAGMENT_MULTISAMPLE)
                | flag(*points, FRAGMENT_POINTS)
                | flag(*alpha_to_coverage, FRAGMENT_ALPHA_TO_COVERAGE)
                | flag(*tests_write, FRAGMENT_TESTS_WRITE)
                | flag(*halves, FRAGMENT_HALVES));
            for pixel in targets {
                put_pixel(w, *pixel);
            }
        }
    }
}

/// What a fragment program writes of a target written.
fn put_pixel(w: &mut Writer<Refusable>, pixel: Option<Pixel>) {
    let Some(Pixel::Blended(OwnBlend {
        blend,
        normalised,
        channels,
    })) = pixel
    else {
        w.u8(code_of(&PIXELS, &pixel));
        return;
    };
    w.u8(PIXEL_BLENDED);
    for factor in [
        blend.source_color,
        blend.destination_color,
        blend.source_alpha,
        blend.destination_alpha,
    ] {
        w.u8(code_of(&BLEND_FACTORS, &factor));
    }
    for op in [blend.color, blend.alpha] {
        w.u8(code_of(&BlendOp::ALL, &op));
    }
    w.u8(flag(normalised, BLENDED_NORMALISED));
    w.u8(channels);
}

/// What the next fields say a fragment program writes of a target.
fn take_pixel(r: &mut Reader<'_>) -> Result<Option<Pixel>, WireError> {
    let code = r.u8()?;
    if let Some(pixel) = PIXELS.get(usize::from(code)) {
        return Ok(*pixel);
    }
    if code != PIXEL_BLENDED {
        return Err(WireError::Malformed);
    }
    let mut factor = || coded(r, &BLEND_FACTORS);
    let (source_color, destination_color) = (factor()?, factor()?);
    let (source_alpha, destination_alpha) = (factor()?, factor()?);
    let (color, alpha) = (coded(r, &BlendOp::ALL)?, coded(r, &BlendOp::ALL)?);
    Ok(Some(Pixel::Blended(OwnBlend {
        blend: Blend {
            source_color,
            destination_color,
            color,
            source_alpha,
            destination_alpha,
            alpha,
        },
        normalised: flags(r, BLENDED_NORMALISED)? != 0,
        channels: Some(r.u8()?)
            .filter(|channels| (1..=4).contains(channels))
            .ok_or(WireError::Malformed)?,
    })))
}

/// The setting a request's fields hold.
pub(super) fn take_setting(r: &mut Reader<'_>) -> Result<Setting, Untaken> {
    Ok(match r.u8()? {
        STAGE_COMPUTE => Setting::Compute([r.u32()?, r.u32()?, r.u32()?]),
        STAGE_VERTEX => {
            let how = flags(r, VERTEX_POINTS | VERTEX_SHADED)?;
            let attributes =
                take_list(r, (MAX_VERTEX_ATTRIBUTES as usize, ATTRIBUTE_BYTES), |r| {
                    let location = r.u32()?;
                    let format = coded(r, &Format::ALL)?;
                    let stride = r.u32()?;
                    let how = flags(r, ATTRIBUTE_INSTANCED | ATTRIBUTE_ALIGNED)?;
                    let phase = r.u8()?;
                    if block_phase(phase.into()) != phase {
                        return Err(WireError::Malformed);
                    }
                    Ok(Attribute {
                        location,
                        format,
                        stride,
                        instanced: how & ATTRIBUTE_INSTANCED != 0,
                        aligned: how & ATTRIBUTE_ALIGNED != 0,
                        phase,
                    })
                })?;
            let given = take_list(r, (MAX_VARYINGS as usize, GIVEN_BYTES), |r| {
                Ok((r.u32()?, r.u8()?))
            })?;
            Setting::Vertex(VertexSetting {
                attributes,
                points: how & VERTEX_POINTS != 0,
                gives: match (how & VERTEX_SHADED != 0, given.is_empty()) {
                    (true, _) => Gives::Shaded(given),
                    (false, true) => Gives::Place,
                    (false, false) => return Err(Untaken::Malformed),
                },
            })
        }
        STAGE_FRAGMENT => {
            let how = flags(r, FRAGMENT_FLAGS)?;
            let mut targets = [None; MAX_TARGETS];
            for pixel in &mut targets {
                *pixel = take_pixel(r)?;
            }
            Setting::Fragment(FragmentSetting {
                targets,
                halves: how & FRAGMENT_HALVES != 0,
                multisample: how & FRAGMENT_MULTISAMPLE != 0,
                points: how & FRAGMENT_POINTS != 0,
                alpha_to_coverage: how & FRAGMENT_ALPHA_TO_COVERAGE != 0,
                tests_write: how & FRAGMENT_TESTS_WRITE != 0,
            })
        }
        _ => return Err(Untaken::Malformed),
    })
}

fn put_form(w: &mut Writer<Refusable>, form: &Form) {
    match form {
        Form::Compute(ComputeForm {
            workgroup_size,
            workgroup_bytes,
            apart,
        }) => {
            w.u8(STAGE_COMPUTE);
            for &axis in workgroup_size {
                w.u32(axis);
            }
            w.u32(*workgroup_bytes);
            w.u8(flag(*apart, KEEPS_APART));
        }
        Form::Vertex(VertexForm { instance, vertex }) => {
            w.u8(STAGE_VERTEX);
            w.u8(flag(*instance, READS_INSTANCE) | flag(*vertex, READS_VERTEX));
        }
        Form::Fragment(FragmentForm {
            varyings,
            point_place,
            centre_w,
            quads,
            tests,
        }) => {
            w.u8(STAGE_FRAGMENT);
            w.u8(flag(*point_place, TAKES_POINT_PLACE)
                | flag(*centre_w, READS_CENTRE_W)
                | flag(*quads, READS_QUADS));
            w.u8(code_of(&TESTS, tests));
            put_list(w, varyings, |w, varying| {
                w.u32(varying.location);
                w.u8(varying.component);
                w.u8(code_of(&INTERPOLATIONS, &varying.interpolation)
                    | flag(varying.centroid, VARYING_CENTROID));
            });
        }
    }
}

fn take_form(r: &mut Reader<'_>) -> Result<Form, Untaken> {
    Ok(match r.u8()? {
        STAGE_COMPUTE => Form::Compute(ComputeForm {
            workgroup_size: [r.u32()?, r.u32()?, r.u32()?],
            workgroup_bytes: r.u32()?,
            apart: flags(r, KEEPS_APART)? != 0,
        }),
        STAGE_VERTEX => {
            let how = flags(r, READS_INSTANCE | READS_VERTEX)?;
            Form::Vertex(VertexForm {
                instance: how & READS_INSTANCE != 0,
                vertex: how & READS_VERTEX != 0,
            })
        }
        STAGE_FRAGMENT => {
            let how = flags(r, TAKES_POINT_PLACE | READS_CENTRE_W | READS_QUADS)?;
            let tests = coded(r, &TESTS)?;
            let varyings = take_list(r, (MAX_VARYINGS as usize, VARYING_BYTES), |r| {
                let (location, component, how) = (r.u32()?, r.u8()?, r.u8()?);
                Ok(Varying {
                    location,
                    component,
                    interpolation: *INTERPOLATIONS
                        .get(usize::from(how & !VARYING_CENTROID))
                        .ok_or(WireError::Malformed)?,
                    centroid: how & VARYING_CENTROID != 0,
                })
            })?;
            Form::Fragment(FragmentForm {
                varyings,
                point_place: how & TAKES_POINT_PLACE != 0,
                centre_w: how & READS_CENTRE_W != 0,
                quads: how & READS_QUADS != 0,
                tests,
            })
        }
        _ => return Err(Untaken::Malformed),
    })
}

/// The reply refusing a compile for `refusal`.
pub(super) fn refused(refusal: Refusal) -> Vec<u8> {
    let code = match refusal {
        Refusal::Malformed => REFUSED_MALFORMED,
        Refusal::Budget => REFUSED_BUDGET,
        Refusal::OutOfMemory => REFUSED_MEMORY,
        Refusal::Unsupported(Unsupported::Image) => REFUSED_IMAGE,
        Refusal::Unsupported(Unsupported::Wide) => REFUSED_WIDE,
        Refusal::Unsupported(Unsupported::PerSample) => REFUSED_PER_SAMPLE,
    };
    vec![REPLY_REFUSED, code]
}

/// The refusal `code` names.
pub(super) const fn refusal_of(code: u8) -> Option<Refusal> {
    Some(match code {
        REFUSED_MALFORMED => Refusal::Malformed,
        REFUSED_BUDGET => Refusal::Budget,
        REFUSED_MEMORY => Refusal::OutOfMemory,
        REFUSED_IMAGE => Refusal::Unsupported(Unsupported::Image),
        REFUSED_WIDE => Refusal::Unsupported(Unsupported::Wide),
        REFUSED_PER_SAMPLE => Refusal::Unsupported(Unsupported::PerSample),
        _ => return None,
    })
}

/// The bytes `uniform` takes in a reply.
pub(super) const fn entry_bytes(uniform: Uniform) -> usize {
    match uniform {
        Uniform::Constant(_)
        | Uniform::Push(_)
        | Uniform::Attribute(_)
        | Uniform::AttributeLast(_) => 1 + 4,
        Uniform::Texture { .. } | Uniform::Sampler { .. } => 1 + 4 + 1,
        Uniform::BlendConstant { .. } => 1 + 1,
        Uniform::Address { .. } | Uniform::Range { .. } => 1 + 2 * 4,
        Uniform::View { .. } => 1 + 2 * 4 + 1,
        Uniform::Within { .. } => MAX_ENTRY_BYTES,
        Uniform::PushAddress
        | Uniform::PushRange
        | Uniform::Workgroups(_)
        | Uniform::WorkgroupBase(_)
        | Uniform::WorkgroupMemory
        | Uniform::Scratch
        | Uniform::ScratchStride
        | Uniform::Discard
        | Uniform::VertexBase
        | Uniform::InstanceBase
        | Uniform::Zeros
        | Uniform::BoundOnBlocks
        | Uniform::Viewport(_) => 1,
    }
}

/// The reply answering `program`, or refusing it past a frame.
pub(super) fn answer(program: &Program) -> Vec<u8> {
    let entries = program.uniforms.iter().fold(0usize, |all, &uniform| {
        all.saturating_add(entry_bytes(uniform))
    });
    let len = [
        MAX_FORM_BYTES,
        program.bindings.len().saturating_mul(BINDING_BYTES),
        program.code.len().saturating_mul(WORD_BYTES),
        entries,
        program.records.len().saturating_mul(RECORD_ENTRY_BYTES),
    ]
    .into_iter()
    .fold(REPLY_FIXED_BYTES, usize::saturating_add);
    if len > MAX_FRAME || program.records.len() > MAX_RECORDS {
        return refused(Refusal::Budget);
    }
    let mut buffer = Vec::new();
    if buffer.try_reserve_exact(len).is_err() {
        return refused(Refusal::OutOfMemory);
    }
    let mut w = Writer::refusable_in(buffer);
    w.u8(REPLY_PROGRAM);
    w.u32(program.threads.count());
    w.u8(u8::from(program.single_segment));
    put_form(&mut w, &program.form);
    w.u32(program.scratch_bytes);
    put_list(&mut w, &program.bindings, |w, binding| {
        w.u32(binding.set);
        w.u32(binding.number);
        w.u32(binding.count);
    });
    put_list(&mut w, &program.code, |w, &word| w.u64(word));
    put_list(&mut w, &program.uniforms, |w, &uniform| {
        put_uniform(w, uniform);
    });
    put_list(&mut w, &program.records, |w, record| {
        w.u32(record.binding);
        w.u32(record.element);
        w.u8(match record.kind {
            RecordKind::Sampled => RECORD_SAMPLED,
            RecordKind::Texels => RECORD_TEXELS,
            RecordKind::Sampler => RECORD_SAMPLER,
            RecordKind::Compared => RECORD_COMPARED,
        });
    });
    w.finish().unwrap_or_else(|| refused(Refusal::OutOfMemory))
}

pub(super) fn put_uniform(w: &mut Writer<Refusable>, uniform: Uniform) {
    match uniform {
        Uniform::Texture { record, words } => {
            w.u8(UNIFORM_TEXTURE);
            w.u32(record);
            w.u8(words);
            return;
        }
        Uniform::Sampler {
            record,
            halves,
            quads,
        } => {
            w.u8(UNIFORM_SAMPLER);
            w.u32(record);
            w.u8(flag(halves, SAMPLER_HALVES) | flag(quads, SAMPLER_QUADS));
            return;
        }
        Uniform::View {
            binding,
            element,
            field,
        } => {
            w.u8(UNIFORM_VIEW);
            w.u32(binding);
            w.u32(element);
            w.u8(code_of(&VIEW_FIELDS, &field));
            return;
        }
        Uniform::BlendConstant {
            channel,
            normalised,
        } => {
            w.u8(UNIFORM_BLEND_CONSTANT);
            w.u8(channel | flag(normalised, CONSTANT_NORMALISED));
            return;
        }
        Uniform::Within {
            binding,
            element,
            byte,
            bytes,
        } => {
            let kinds = (UNIFORM_WITHIN..).zip(WITHIN_BYTES);
            let kind = kinds.into_iter().find(|&(_, of)| of == bytes);
            w.u8(kind.map_or(UNIFORM_NONE, |(kind, _)| kind));
            w.u32(binding);
            w.u32(element);
            w.u32(byte);
            return;
        }
        _ => {}
    }
    let (kind, words) = match uniform {
        Uniform::Constant(word) => (UNIFORM_CONSTANT, [Some(word), None]),
        Uniform::Push(byte) => (UNIFORM_PUSH, [Some(byte), None]),
        Uniform::PushAddress => (UNIFORM_PUSH_ADDRESS, [None; 2]),
        Uniform::PushRange => (UNIFORM_PUSH_RANGE, [None; 2]),
        Uniform::Address { binding, element } => (UNIFORM_ADDRESS, [Some(binding), Some(element)]),
        Uniform::Range { binding, element } => (UNIFORM_RANGE, [Some(binding), Some(element)]),
        Uniform::Workgroups(Axis::X) => (UNIFORM_GROUPS_X, [None; 2]),
        Uniform::Workgroups(Axis::Y) => (UNIFORM_GROUPS_Y, [None; 2]),
        Uniform::Workgroups(Axis::Z) => (UNIFORM_GROUPS_Z, [None; 2]),
        Uniform::WorkgroupBase(Axis::X) => (UNIFORM_BASE_X, [None; 2]),
        Uniform::WorkgroupBase(Axis::Y) => (UNIFORM_BASE_Y, [None; 2]),
        Uniform::WorkgroupBase(Axis::Z) => (UNIFORM_BASE_Z, [None; 2]),
        Uniform::WorkgroupMemory => (UNIFORM_WORKGROUP_MEMORY, [None; 2]),
        Uniform::Scratch => (UNIFORM_SCRATCH, [None; 2]),
        Uniform::ScratchStride => (UNIFORM_SCRATCH_STRIDE, [None; 2]),
        Uniform::Discard => (UNIFORM_DISCARD, [None; 2]),
        Uniform::VertexBase => (UNIFORM_VERTEX_BASE, [None; 2]),
        Uniform::InstanceBase => (UNIFORM_INSTANCE_BASE, [None; 2]),
        Uniform::Attribute(attribute) => (UNIFORM_ATTRIBUTE, [Some(attribute), None]),
        Uniform::AttributeLast(attribute) => (UNIFORM_ATTRIBUTE_LAST, [Some(attribute), None]),
        Uniform::Zeros => (UNIFORM_ZEROS, [None; 2]),
        Uniform::BoundOnBlocks => (UNIFORM_BOUND_ON_BLOCKS, [None; 2]),
        Uniform::Viewport(ViewportTerm::XScale) => (UNIFORM_X_SCALE, [None; 2]),
        Uniform::Viewport(ViewportTerm::YScale) => (UNIFORM_Y_SCALE, [None; 2]),
        Uniform::Viewport(ViewportTerm::ZScale) => (UNIFORM_Z_SCALE, [None; 2]),
        Uniform::Viewport(ViewportTerm::ZOffset) => (UNIFORM_Z_OFFSET, [None; 2]),
        Uniform::Texture { .. }
        | Uniform::Sampler { .. }
        | Uniform::View { .. }
        | Uniform::BlendConstant { .. }
        | Uniform::Within { .. } => return,
    };
    w.u8(kind);
    for word in words.into_iter().flatten() {
        w.u32(word);
    }
}

pub(super) fn take_uniform(r: &mut Reader<'_>) -> Result<Uniform, WireError> {
    Ok(match r.u8()? {
        UNIFORM_CONSTANT => Uniform::Constant(r.u32()?),
        UNIFORM_PUSH => Uniform::Push(r.u32()?),
        UNIFORM_PUSH_ADDRESS => Uniform::PushAddress,
        UNIFORM_PUSH_RANGE => Uniform::PushRange,
        UNIFORM_ADDRESS => Uniform::Address {
            binding: r.u32()?,
            element: r.u32()?,
        },
        UNIFORM_RANGE => Uniform::Range {
            binding: r.u32()?,
            element: r.u32()?,
        },
        UNIFORM_GROUPS_X => Uniform::Workgroups(Axis::X),
        UNIFORM_GROUPS_Y => Uniform::Workgroups(Axis::Y),
        UNIFORM_GROUPS_Z => Uniform::Workgroups(Axis::Z),
        UNIFORM_BASE_X => Uniform::WorkgroupBase(Axis::X),
        UNIFORM_BASE_Y => Uniform::WorkgroupBase(Axis::Y),
        UNIFORM_BASE_Z => Uniform::WorkgroupBase(Axis::Z),
        UNIFORM_WORKGROUP_MEMORY => Uniform::WorkgroupMemory,
        UNIFORM_SCRATCH => Uniform::Scratch,
        UNIFORM_SCRATCH_STRIDE => Uniform::ScratchStride,
        UNIFORM_DISCARD => Uniform::Discard,
        UNIFORM_TEXTURE => Uniform::Texture {
            record: r.u32()?,
            words: r.u8()?,
        },
        UNIFORM_SAMPLER => {
            let record = r.u32()?;
            let how = flags(r, SAMPLER_HALVES | SAMPLER_QUADS)?;
            Uniform::Sampler {
                record,
                halves: how & SAMPLER_HALVES != 0,
                quads: how & SAMPLER_QUADS != 0,
            }
        }
        UNIFORM_VIEW => Uniform::View {
            binding: r.u32()?,
            element: r.u32()?,
            field: coded(r, &VIEW_FIELDS)?,
        },
        UNIFORM_VERTEX_BASE => Uniform::VertexBase,
        UNIFORM_INSTANCE_BASE => Uniform::InstanceBase,
        UNIFORM_ATTRIBUTE => Uniform::Attribute(r.u32()?),
        UNIFORM_ATTRIBUTE_LAST => Uniform::AttributeLast(r.u32()?),
        UNIFORM_ZEROS => Uniform::Zeros,
        UNIFORM_BOUND_ON_BLOCKS => Uniform::BoundOnBlocks,
        UNIFORM_X_SCALE => Uniform::Viewport(ViewportTerm::XScale),
        UNIFORM_Y_SCALE => Uniform::Viewport(ViewportTerm::YScale),
        UNIFORM_Z_SCALE => Uniform::Viewport(ViewportTerm::ZScale),
        UNIFORM_Z_OFFSET => Uniform::Viewport(ViewportTerm::ZOffset),
        UNIFORM_BLEND_CONSTANT => {
            let how = flags(r, CONSTANT_CHANNEL | CONSTANT_NORMALISED)?;
            Uniform::BlendConstant {
                channel: how & CONSTANT_CHANNEL,
                normalised: how & CONSTANT_NORMALISED != 0,
            }
        }
        kind => {
            let width = kind.checked_sub(UNIFORM_WITHIN).map(usize::from);
            let bytes = width.and_then(|width| WITHIN_BYTES.get(width).copied());
            Uniform::Within {
                bytes: bytes.ok_or(WireError::Malformed)?,
                binding: r.u32()?,
                element: r.u32()?,
                byte: r.u32()?,
            }
        }
    })
}

pub(super) fn take_record(r: &mut Reader<'_>) -> Result<Record, WireError> {
    Ok(Record {
        binding: r.u32()?,
        element: r.u32()?,
        kind: match r.u8()? {
            RECORD_SAMPLED => RecordKind::Sampled,
            RECORD_TEXELS => RecordKind::Texels,
            RECORD_SAMPLER => RecordKind::Sampler,
            RECORD_COMPARED => RecordKind::Compared,
            _ => return Err(WireError::Malformed),
        },
    })
}

fn take_binding(r: &mut Reader<'_>) -> Result<Binding, WireError> {
    Ok(Binding {
        set: r.u32()?,
        number: r.u32()?,
        count: r.u32()?,
    })
}

/// The program a reply's fields hold.
pub(super) fn take_program(r: &mut Reader<'_>) -> Result<Program, Untaken> {
    let count = r.u32()?;
    let threads = [Threads::Two, Threads::Four]
        .into_iter()
        .find(|threads| threads.count() == count)
        .ok_or(Untaken::Malformed)?;
    let single_segment = coded(r, &[false, true])?;
    let form = take_form(r)?;
    let scratch_bytes = r.u32()?;
    let bindings = take_list(r, (MAX_BINDINGS, BINDING_BYTES), take_binding)?;
    let code = take_list(r, (MAX_INSTRUCTIONS, WORD_BYTES), Reader::u64)?;
    let uniforms = take_list(r, (MAX_UNIFORMS, 1), take_uniform)?;
    let records = take_list(r, (MAX_RECORDS, RECORD_ENTRY_BYTES), take_record)?;
    Ok(Program {
        code,
        uniforms,
        threads,
        single_segment,
        bindings,
        records,
        scratch_bytes,
        form,
    })
}
