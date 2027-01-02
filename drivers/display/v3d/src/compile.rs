//! The QPU compiler (`plans/GPU.md` GP9.3): an entry point's
//! [`ir::Shader`](tairix_shaderir::ir::Shader) into a [`Program`] for what its
//! pipeline fixes of its stage.
//!
//! What a pipeline takes of a stage decides which of its outputs are kept,
//! and with them what of it is compiled. Selection reads each IR instruction
//! into machine instructions over temporaries — a divergent branch's lanes
//! kept apart by an execute register and predicated writes, an access past
//! what its pointer reaches read as zero and written as nothing, and what the
//! stage is fed and gives read and written at its start and its end —
//! registers are allocated by linear scan over the program's own order, four
//! threads first and two after, and each straight run is scheduled into QPU
//! instructions under the V3D 4.2's sequence rules. What the compiler returns
//! is untrusted until the driver admits it (`admit`).

mod again;
mod blend;
mod copies;
mod dead;
mod flags;
mod flow;
mod folds;
mod fragment;
mod graph;
mod group;
mod halves;
mod image;
mod join;
mod lookups;
mod mach;
mod math;
mod memory;
mod narrow;
mod nest;
mod order;
mod picks;
mod regs;
mod runs;
mod schedule;
mod select;
mod survey;
mod turns;
mod vertex;

pub(crate) use image::{stored_words, writes};

use alloc::vec::Vec;

use mach::{Loc, MBlock};
use select::{Runs, Selected, Stores};
use survey::Survey;
use tairix_codegen::moves;
use tairix_flowgraph as flowgraph;
use tairix_shaderir::ir::{Inst, Shader};
use tairix_shaderir::{bounded, Fault, Lanes};
use tairix_spirv::EntryPoint;

use crate::program::{
    fills_batches, invocations, ComputeForm, Form, Program, Setting, Threads, CENTRE_W,
    MAX_INSTRUCTIONS, MAX_WORKGROUP_BYTES,
};
use crate::qpu::SmallImm;

/// The most items any list the compiler builds holds.
const MAX_ITEMS: usize = 1 << 26;

/// The most machine instructions a shader is selected into, and the most temporaries its own
/// values take: several programs' worth, as much of what is selected is then dropped.
const MAX_SELECTED: usize = 4 * MAX_INSTRUCTIONS;

/// Why a shader was not compiled.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// A guarantee found broken: the front end's, or the compiler's own.
    Malformed,
    /// Past a fixed bound.
    Budget,
    /// The memory compiling takes could not be had.
    OutOfMemory,
    /// An operation the V3D does not run.
    Unsupported(Unsupported),
}

/// An operation the V3D does not run.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Unsupported {
    /// An image operation the V3D runs none of: a write of a storage image
    /// declaring no format, which its packing is chosen by.
    Image,
    /// A 64-bit scalar, which the V3D never runs.
    Wide,
    /// A fragment stage run once for each sample it covers, not each pixel.
    PerSample,
}

impl From<Fault> for Refusal {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Malformed => Self::Malformed,
            Fault::Budget => Self::Budget,
            Fault::OutOfMemory => Self::OutOfMemory,
        }
    }
}

impl From<flowgraph::Fault> for Refusal {
    fn from(fault: flowgraph::Fault) -> Self {
        match fault {
            flowgraph::Fault::Stray => Self::Malformed,
            flowgraph::Fault::OutOfMemory => Self::OutOfMemory,
        }
    }
}

impl From<moves::Refusal> for Refusal {
    fn from(refusal: moves::Refusal) -> Self {
        match refusal {
            moves::Refusal::Overlap => Self::Malformed,
            moves::Refusal::OutOfMemory => Self::OutOfMemory,
        }
    }
}

/// `item` pushed onto `list`, refused past the compiler's bound on a list.
fn push<T>(list: &mut Vec<T>, item: T) -> Result<(), Refusal> {
    bounded::push(list, item, MAX_ITEMS).map_err(Refusal::from)
}

/// `len` copies of `value`.
fn filled<T: Clone>(len: usize, value: T) -> Result<Vec<T>, Refusal> {
    if len > MAX_ITEMS {
        return Err(Refusal::Budget);
    }
    bounded::filled(len, value).map_err(Refusal::from)
}

/// The small immediate of an integer from -16 to 15.
fn imm(value: i32) -> Result<SmallImm, Refusal> {
    SmallImm::of_value(value.cast_unsigned()).ok_or(Refusal::Malformed)
}

/// The lanes a stage of `setting` is lowered for: those a batch runs together
/// hold one workgroup's invocations alone exactly where a workgroup fills
/// whole batches.
#[must_use]
pub fn lanes(setting: &Setting) -> Lanes {
    match setting {
        Setting::Compute(size) if fills_batches(*size) => Lanes::OneWorkgroup,
        _ => Lanes::ManyWorkgroups,
    }
}

/// What `shader`, entered at `point`, runs as in a pipeline fixing `setting`:
/// what of it the pipeline takes no part of dropped first.
fn form(shader: &mut Shader, point: &EntryPoint, setting: &Setting) -> Result<Form, Refusal> {
    if point.stage() != setting.stage() {
        return Err(Refusal::Malformed);
    }
    match setting {
        Setting::Compute(size) => {
            if shader.workgroup_size != *size {
                return Err(Refusal::Malformed);
            }
            let workgroup_bytes = shader
                .workgroup_words
                .checked_mul(4)
                .filter(|&bytes| bytes <= MAX_WORKGROUP_BYTES && invocations(*size).is_some())
                .ok_or(Refusal::Budget)?;
            shader.keep_outputs(|_| true)?;
            // A subgroup is one workgroup's, so its lanes share a batch with no
            // other's.
            let mut insts = shader.blocks.iter().flat_map(|block| &block.insts);
            let apart = insts.any(|inst| matches!(inst, Inst::Group { .. }));
            Ok(Form::Compute(ComputeForm {
                workgroup_size: *size,
                workgroup_bytes,
                apart,
            }))
        }
        Setting::Vertex(setting) => vertex::form(shader, setting).map(Form::Vertex),
        Setting::Fragment(setting) => fragment::form(shader, point, setting).map(Form::Fragment),
    }
}

/// One way a program is tried.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Attempt {
    /// Whether the lookups of a run are asked for together, all they are worked out of held
    /// at once.
    gathered: bool,
    /// Whether what is worked out twice is worked out once, what is tested and chosen made
    /// where it is wanted, and each run ordered before registers are given. All of it may
    /// hold more at once, and what is spilled comes back to the lanes that ask for it alone,
    /// which a value crossing them may not.
    packed: bool,
    /// The threads it runs as: the fewer, the more registers each has.
    threads: Threads,
    /// Whether what its registers do not hold is spilled, past the uniforms read again.
    spills: bool,
    stores: Stores,
}

/// Each: at four threads with all of it, and with each lookup asked for as it is come to; at
/// two threads with all of it, and with no pass that holds more at once, what then does not
/// fit spilled; and last so, its stores waited for before anything but another access.
const ATTEMPTS: [Attempt; 5] = {
    let four = Attempt {
        gathered: true,
        packed: true,
        threads: Threads::Four,
        spills: false,
        stores: Stores::Gathered,
    };
    let four_apart = Attempt {
        gathered: false,
        ..four
    };
    let two = Attempt {
        threads: Threads::Two,
        ..four
    };
    let spilled = Attempt {
        gathered: false,
        packed: false,
        spills: true,
        ..two
    };
    let settled = Attempt {
        stores: Stores::Settled,
        ..spilled
    };
    [four, four_apart, two, spilled, settled]
};

/// The shader `survey` is of selected to run as `runs` says for `attempt`: its straight runs
/// joined, copies read through, what nothing needs dropped and halves rounded as what is
/// rounded is computed; and where it is to be packed, the rest of what [`Attempt::packed`]
/// says.
fn selected(survey: &Survey<'_>, runs: Runs<'_>, attempt: Attempt) -> Result<Selected, Refusal> {
    let mut selected = select::select(survey, runs, attempt)?;
    selected.blocks = join::join(selected.blocks)?;
    let exec = selected.exec;
    dead::drop_overwritten(&mut selected.blocks, selected.temps.len(), (exec, false))?;
    copies::forward(&mut selected.blocks, &mut selected.temps, exec)?;
    let temps = selected.temps.len();
    dead::drop_overwritten(&mut selected.blocks, temps, (exec, true))?;
    if attempt.packed {
        again::forward(&mut selected.blocks, &mut selected.temps)?;
    }
    dead::drop_dead(&mut selected.blocks, temps)?;
    if attempt.packed {
        flags::settle(&mut selected.blocks, &selected.temps)?;
        dead::drop_dead(&mut selected.blocks, temps)?;
        picks::settle(&mut selected.blocks, &mut selected.temps)?;
    }
    halves::round_in_place(&mut selected.blocks, &selected.temps)?;
    if attempt.packed {
        order::order(&mut selected.blocks, &selected.temps, attempt.threads)?;
    }
    Ok(selected)
}

/// Whether `blocks`, no register of which is allocated, read W at each
/// pixel's centre from where the hardware leaves it.
fn reads_centre_w(blocks: &[MBlock]) -> bool {
    blocks.first().is_some_and(|first| {
        first
            .insts
            .iter()
            .any(|inst| inst.reads().any(|loc| loc == Loc::Rf(CENTRE_W)))
    })
}

/// The program `attempt` makes of the shader `survey` is of, or `None` where it holds more
/// at once than its threads have room for, or comes to more than a program may.
fn tried(
    survey: &Survey<'_>,
    setting: &Setting,
    form: Form,
    attempt: Attempt,
) -> Result<Option<Program>, Refusal> {
    match made(survey, setting, form, attempt) {
        // What one way reads over and over another holds.
        Err(Refusal::Budget) => Ok(None),
        made => made,
    }
}

/// What `attempt` makes, refused where that is more than a program may come to.
fn made(
    survey: &Survey<'_>,
    setting: &Setting,
    mut form: Form,
    attempt: Attempt,
) -> Result<Option<Program>, Refusal> {
    let Attempt {
        threads, spills, ..
    } = attempt;
    let selected = selected(survey, Runs::of(setting, &form)?, attempt)?;
    // The TMU's input queue is shared out among a program's threads.
    if selected.access_writes > threads.access_writes() {
        return Ok(None);
    }
    if let Form::Fragment(form) = &mut form {
        form.centre_w = reads_centre_w(&selected.blocks);
    }
    match regs::allocate(selected, threads, spills) {
        Ok(allocated) => {
            schedule::program(allocated, &survey.shader.bindings, threads, form).map(Some)
        }
        Err(regs::Failure::Exhausted) => Ok(None),
        Err(regs::Failure::Refused(refusal)) => Err(refusal),
    }
}

/// Whether `four`, a program of four threads, is as soon done as `two`, of two: where it is
/// longer by no more than a sixteenth. What a thread waits for of the TMU the others fill,
/// and two all but fill it (`plans/GPU.md` GP9.20 decision 4).
fn sooner(four: &Program, two: &Program) -> bool {
    four.code.len() * 16 <= two.code.len() * 17
}

/// `shader`, `point`'s entry point lowered with [`lanes`]'s answer for
/// `setting`, compiled for a pipeline fixing it.
///
/// # Errors
///
/// A [`Refusal`]: a broken front-end guarantee, a bound passed — a workgroup
/// past [`MAX_WORKGROUP_INVOCATIONS`](crate::program::MAX_WORKGROUP_INVOCATIONS),
/// its memory past [`MAX_WORKGROUP_BYTES`], a thread's scratch past
/// [`MAX_SCRATCH_BYTES`](crate::program::MAX_SCRATCH_BYTES) or more varyings
/// than [`MAX_VARYINGS`](crate::program::MAX_VARYINGS) among them — memory not
/// had, or an operation the V3D does not run.
pub fn compile(
    mut shader: Shader,
    point: &EntryPoint,
    setting: &Setting,
) -> Result<Program, Refusal> {
    let form = form(&mut shader, point, setting)?;
    let survey = Survey::of(&shader, point, setting)?;
    let tried = |attempt| tried(&survey, setting, form.clone(), attempt);
    let [four, four_apart, two, rest @ ..] = ATTEMPTS;
    if let Some(program) = tried(four)? {
        return Ok(program);
    }
    match (tried(four_apart)?, tried(two)?) {
        (Some(four), Some(two)) => return Ok(if sooner(&four, &two) { four } else { two }),
        (Some(program), None) | (None, Some(program)) => return Ok(program),
        (None, None) => {}
    }
    for attempt in rest {
        if let Some(program) = tried(attempt)? {
            return Ok(program);
        }
    }
    Err(Refusal::Budget)
}

/// How many ways [`compile`] may try a program ([`compile_as`]).
#[cfg(any(test, feature = "test-support"))]
pub const WAYS: usize = ATTEMPTS.len();

/// What the `way`th way of trying it makes of the program [`compile`] would, or `None`
/// where it holds more at once than its threads have room for.
///
/// # Errors
///
/// As [`compile`], and [`Refusal::Malformed`] where there is no such way.
#[cfg(any(test, feature = "test-support"))]
pub fn compile_as(
    way: usize,
    mut shader: Shader,
    point: &EntryPoint,
    setting: &Setting,
) -> Result<Option<Program>, Refusal> {
    let attempt = *ATTEMPTS.get(way).ok_or(Refusal::Malformed)?;
    let form = form(&mut shader, point, setting)?;
    let survey = Survey::of(&shader, point, setting)?;
    tried(&survey, setting, form, attempt)
}

#[cfg(test)]
mod fixtures;

#[cfg(test)]
mod passes_tests;

#[cfg(test)]
#[path = "compile_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "compile_float_tests.rs"]
mod float_tests;

#[cfg(test)]
#[path = "compile_memory_tests.rs"]
mod memory_tests;

#[cfg(test)]
#[path = "compile_narrow_tests.rs"]
mod narrow_tests;

#[cfg(test)]
#[path = "compile_divergence_tests.rs"]
mod divergence_tests;

#[cfg(test)]
#[path = "compile_image_tests.rs"]
pub(crate) mod image_tests;

#[cfg(test)]
#[path = "compile_fragment_tests.rs"]
mod fragment_stage_tests;

#[cfg(test)]
#[path = "compile_sampling_tests.rs"]
mod sampling_tests;

#[cfg(test)]
#[path = "compile_vertex_tests.rs"]
mod vertex_stage_tests;
