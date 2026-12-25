//! The software device's lowering: `lib/shaderir`'s shader for its tiles'
//! lanes, then each edge's copies sequenced and registers allocated into the
//! program a tile runs.

mod regs;

use tairix_shaderir::{Fault, Lanes};
use tairix_spirv::{Admitted, EntryPoint, Specialized};

use super::ir::{owns_tiles, Program};
use crate::Error;

impl From<Fault> for Error {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Malformed => Self::Malformed,
            Fault::Budget => Self::TooLarge,
            Fault::OutOfMemory => Self::OutOfMemory,
        }
    }
}

/// The program entry point `entry` of `admitted` lowers to, under
/// `specialized`'s constants, run in workgroups of `workgroup`: a vertex or
/// fragment stage's invocations are workgroups of one.
pub(crate) fn lower(
    admitted: &Admitted,
    entry: &EntryPoint,
    specialized: &Specialized,
    workgroup: [u32; 3],
) -> Result<Program, Fault> {
    let invocations = workgroup.iter().fold(1u32, |n, &s| n.saturating_mul(s));
    let lanes = if owns_tiles(usize::try_from(invocations).unwrap_or(usize::MAX)) {
        Lanes::OneWorkgroup
    } else {
        Lanes::ManyWorkgroups
    };
    let mut shader = tairix_shaderir::lower(admitted, entry, specialized, workgroup, lanes)?;
    shader.keep_outputs(|_| true)?;
    let mut program = regs::allocate(shader)?;
    program.trim();
    Ok(program)
}

#[cfg(test)]
#[path = "lower_tests.rs"]
mod tests;
