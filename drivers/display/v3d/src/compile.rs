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

mod blend;
mod copies;
mod dead;
mod flow;
mod fragment;
mod group;
mod halves;
mod image;
mod join;
mod mach;
mod math;
mod memory;
mod narrow;
mod regs;
mod runs;
mod schedule;
mod select;
mod vertex;

pub(crate) use image::writes;

use alloc::vec::Vec;

use mach::{Loc, MBlock};
use select::{Runs, Selected, Stores};
use tairix_codegen::moves;
use tairix_shaderir::ir::{Inst, Shader};
use tairix_shaderir::{bounded, Fault, Lanes};
use tairix_spirv::EntryPoint;

use crate::program::{
    fills_batches, invocations, ComputeForm, Form, Program, Setting, Threads, CENTRE_W,
    MAX_WORKGROUP_BYTES,
};
use crate::qpu::SmallImm;

/// The most items any list the compiler builds holds.
const MAX_ITEMS: usize = 1 << 26;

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
    /// The threads it runs as: the fewer, the more registers each has.
    threads: Threads,
    /// Whether what its registers do not hold is spilled.
    spills: bool,
    stores: Stores,
}

/// Each, the fastest first.
const ATTEMPTS: [Attempt; 3] = [
    Attempt {
        threads: Threads::Four,
        spills: false,
        stores: Stores::Gathered,
    },
    Attempt {
        threads: Threads::Two,
        spills: true,
        stores: Stores::Gathered,
    },
    Attempt {
        threads: Threads::Two,
        spills: true,
        stores: Stores::Settled,
    },
];

/// `shader`, `point`'s, selected to run as `runs` says for `attempt`, its
/// straight runs joined, what nothing needs of them dropped, and halves
/// rounded as what is rounded is computed.
fn selected(
    (shader, point): (&mut Shader, &EntryPoint),
    flow: &flow::Flow,
    runs: Runs<'_>,
    attempt: Attempt,
) -> Result<Selected, Refusal> {
    let run = (attempt.threads, attempt.stores);
    let mut selected = select::select((shader, point), flow, runs, run)?;
    selected.blocks = join::join(selected.blocks)?;
    let temps = selected.temps.len();
    dead::drop_overwritten(&mut selected.blocks, temps)?;
    copies::forward(&mut selected.blocks, &mut selected.temps)?;
    dead::drop_dead(&mut selected.blocks, temps)?;
    halves::round_in_place(&mut selected.blocks, &selected.temps)?;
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
    let mut form = form(&mut shader, point, setting)?;
    let flow = flow::Flow::of(&shader)?;
    for attempt in ATTEMPTS {
        let Attempt {
            threads, spills, ..
        } = attempt;
        let runs = Runs::of(setting, &form)?;
        let selected = selected((&mut shader, point), &flow, runs, attempt)?;
        // A lookup queuing more writes than a thread's share of the TMU's
        // input queue holds runs on fewer threads.
        if selected.access_writes > threads.access_writes() {
            continue;
        }
        if let Form::Fragment(form) = &mut form {
            form.centre_w = reads_centre_w(&selected.blocks);
        }
        match regs::allocate(selected, threads, spills) {
            Ok(allocated) => return schedule::program(allocated, &shader.bindings, threads, form),
            Err(regs::Failure::Exhausted) => {}
            Err(regs::Failure::Refused(refusal)) => return Err(refusal),
        }
    }
    Err(Refusal::Budget)
}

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
