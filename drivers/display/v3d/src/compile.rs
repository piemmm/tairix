//! The QPU compiler (`plans/GPU.md` GP9.3): an entry point's
//! [`ir::Shader`](tairix_shaderir::ir::Shader) into a [`Program`].
//!
//! Selection reads each IR instruction into machine instructions over
//! temporaries — a divergent branch's lanes kept apart by an execute register
//! and predicated writes, an access past what its pointer reaches read as
//! zero and written as nothing — registers are allocated by linear scan over
//! the program's own order, four threads first and two after, and each
//! straight run is scheduled into QPU instructions under the V3D 4.2's
//! sequence rules. What the compiler returns is untrusted until the driver
//! admits it (`admit`).

mod flow;
mod image;
mod mach;
mod math;
mod memory;
mod regs;
mod schedule;
mod select;

pub(crate) use image::writes;

use alloc::vec::Vec;

use tairix_codegen::moves;
use tairix_shaderir::ir::Shader;
use tairix_shaderir::{bounded, Fault, Lanes};

use crate::program::{invocations, Program, Threads, LANES, MAX_WORKGROUP_BYTES};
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
    /// A subgroup operation, which GP9.10 brings.
    Group,
    /// A 16-bit scalar, which GP9.9 brings.
    Half,
    /// A 64-bit scalar, which the V3D never runs.
    Wide,
    /// A vertex or fragment stage's operation, which GP9.8 brings.
    Fragment,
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

/// The lanes a batch runs together hold one workgroup's invocations alone
/// exactly when a workgroup fills whole batches.
#[must_use]
pub fn lanes(workgroup_size: [u32; 3]) -> Lanes {
    match invocations(workgroup_size) {
        Some(n) if n % LANES == 0 => Lanes::OneWorkgroup,
        _ => Lanes::ManyWorkgroups,
    }
}

/// `shader`, lowered with [`lanes`]'s answer for its workgroup's size,
/// compiled.
///
/// # Errors
///
/// A [`Refusal`]: a broken front-end guarantee, a bound passed — a workgroup
/// past [`MAX_WORKGROUP_INVOCATIONS`](crate::program::MAX_WORKGROUP_INVOCATIONS),
/// its memory past [`MAX_WORKGROUP_BYTES`] or a thread's scratch past
/// [`MAX_SCRATCH_BYTES`](crate::program::MAX_SCRATCH_BYTES) among them —
/// memory not had, or an operation the V3D does not run.
pub fn compile(mut shader: Shader) -> Result<Program, Refusal> {
    if invocations(shader.workgroup_size).is_none()
        || shader.workgroup_words > MAX_WORKGROUP_BYTES / 4
    {
        return Err(Refusal::Budget);
    }
    let flow = flow::Flow::of(&shader)?;
    for threads in [Threads::Four, Threads::Two] {
        let selected = select::select(&mut shader, &flow, threads)?;
        // A lookup queuing more writes than a thread's share of the TMU's
        // input queue holds runs on fewer threads.
        if selected.access_writes > threads.access_writes() {
            continue;
        }
        let spill = threads == Threads::Two;
        match regs::allocate(selected, threads, spill) {
            Ok(allocated) => return schedule::program(allocated, &shader, threads),
            Err(regs::Failure::Exhausted) if !spill => {}
            Err(regs::Failure::Exhausted) => return Err(Refusal::Budget),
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
#[path = "compile_divergence_tests.rs"]
mod divergence_tests;

#[cfg(test)]
#[path = "compile_image_tests.rs"]
mod image_tests;
