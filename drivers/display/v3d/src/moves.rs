//! The texel moves every copy and clear of an image runs (`plans/GPU.md`
//! GP9.7 decisions 2 and 3): `tairix_shaders::texels`'s programs, each laid
//! out once from its place in a carve no address is held of.

use alloc::vec::Vec;

use tairix_gpu::Error;
use tairix_log::Sink;
use tairix_sandbox::{Launcher, ParserSandbox};
use tairix_shaders::texels::{self, Move, SOURCE, TARGET, WORDS};

use crate::info::LINE_BYTES;
use crate::own::{admitted, compile};
use crate::pipeline::Laid;
use crate::platform::Carve;
use crate::program::{Binding, Program, Setting};

/// The bytes of push constants each move is given.
#[allow(clippy::cast_possible_truncation)] // eleven words: asserted below
const PUSH_BYTES: u32 = (WORDS * 4) as u32;

const _: () = assert!(WORDS * 4 == PUSH_BYTES as usize);

/// Every move compiled, each laid out from its place in a context's carve.
pub(crate) struct Moves {
    /// Each move's program and layout, at its [`Move::index`].
    programs: Vec<(Program, Laid)>,
    /// The bytes of a context's carve they take, from its start.
    bytes: u64,
}

impl Moves {
    /// Every move compiled by `sandbox`'s worker, laid out for a GPU of
    /// `qpus`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where a move could not be held or compiled for
    /// want of memory, [`Error::Unsupported`] where it takes memory the GPU
    /// writes, and what refuses it otherwise.
    pub(crate) fn compile<L: Launcher, S: Sink>(
        sandbox: &mut ParserSandbox<L, S>,
        qpus: u32,
    ) -> Result<Self, Error> {
        let bindings = [SOURCE, TARGET].map(|number| Binding {
            set: 0,
            number,
            count: 1,
        });
        let mut programs = Vec::new();
        programs
            .try_reserve_exact(texels::SET.len())
            .map_err(|_| Error::OutOfMemory)?;
        let mut bytes = 0;
        for texels in &texels::SET {
            let setting = Setting::Compute(texels.moves.workgroup());
            let module = admitted(texels.spirv)?;
            let program = compile(sandbox, &module, &setting, (&bindings, PUSH_BYTES))?;
            let laid = Laid::new(&program, bytes, PUSH_BYTES, qpus)?;
            let (read, work) = laid.extent();
            if work != 0 {
                return Err(Error::Unsupported);
            }
            bytes = read.next_multiple_of(u64::from(LINE_BYTES));
            programs.push((program, laid));
        }
        Ok(Self { programs, bytes })
    }

    /// The bytes of a context's carve they take, from its start.
    pub(crate) const fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Write every move into `carve`, a context's, its context's discard line
    /// at `discard`.
    ///
    /// # Errors
    ///
    /// [`Error::Lost`] where the carve cannot be written.
    pub(crate) fn lay<C: Carve>(&self, carve: &C, discard: u32) -> Result<(), Error> {
        self.programs
            .iter()
            .try_for_each(|(program, laid)| laid.write(program, (carve, None), discard))
    }

    /// The layout of the program making `moves`.
    pub(crate) fn laid(&self, moves: Move) -> Option<&Laid> {
        self.programs.get(moves.index()).map(|(_, laid)| laid)
    }
}

#[cfg(test)]
#[path = "moves_tests.rs"]
mod tests;
