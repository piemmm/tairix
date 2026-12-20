//! The texel moves every copy and clear of an image runs (`plans/GPU.md`
//! GP9.7 decisions 2 and 3): `tairix_shaders::texels`'s programs compiled
//! once, as the driver starts, through one sandbox, and admitted as any
//! program is. Each is laid out once, from its place in a carve no address
//! is held of, so a context only writes them into a carve of its own beside
//! its arena, where the GPU reads them alone.

use alloc::vec::Vec;

use tairix_abi::DriverError;
use tairix_shaders::texels::{self, Move, SOURCE, TARGET, WORDS};
use tairix_spirv::{Admitted, Module};

use crate::admit::Layout;
use crate::info::LINE_BYTES;
use crate::pipeline::Laid;
use crate::platform::{Carve, Platform};
use crate::program::{Binding, Program};
use crate::service::{self, CompileFailure, Request};

/// The bytes of push constants each move is given.
#[allow(clippy::cast_possible_truncation)] // eleven words: asserted below
const PUSH_BYTES: u32 = (WORDS * 4) as u32;

const _: () = assert!(WORDS * 4 == PUSH_BYTES as usize);

/// Every move compiled, each laid out from its place in a context's carve.
pub(crate) struct Moves {
    /// Each move's program and layout, at its [`Move::index`].
    programs: Vec<(Program, Laid)>,
    /// The bytes a context's carve of them takes.
    bytes: usize,
}

impl Moves {
    /// Every move compiled through one sandbox of `platform`'s, laid out for
    /// a GPU of `qpus`.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfMemory`] where a move could not be held or
    /// compiled for want of memory, and [`DriverError::Unsupported`] where
    /// one is refused, its compile fails, or it takes memory the GPU writes.
    pub(crate) fn compile<P: Platform>(platform: &P, qpus: u32) -> Result<Self, DriverError> {
        let mut sandbox = platform.compile_sandbox();
        let bindings = [SOURCE, TARGET].map(|number| Binding {
            set: 0,
            number,
            count: 1,
        });
        let layout = Layout {
            bindings: &bindings,
            max_workgroup_bytes: 0,
            max_scratch_bytes: 0,
            push_bytes: PUSH_BYTES,
        };
        let mut programs = Vec::new();
        programs
            .try_reserve_exact(texels::SET.len())
            .map_err(|_| DriverError::OutOfMemory)?;
        let mut at = 0;
        for texels in &texels::SET {
            let module = Module::decode(texels.spirv)
                .ok()
                .and_then(|module| Admitted::new(module).ok())
                .ok_or(DriverError::Unsupported)?;
            let request = Request {
                module: &module,
                entry: "main",
                values: &[],
                workgroup: texels.moves.workgroup(),
            };
            let program = service::compile(&mut sandbox, &request, &layout).map_err(refused)?;
            let laid =
                Laid::new(&program, at, PUSH_BYTES, qpus).map_err(|refused| match refused {
                    tairix_gpu::Error::OutOfMemory => DriverError::OutOfMemory,
                    _ => DriverError::Unsupported,
                })?;
            let (read, work) = laid.extent();
            if work != 0 {
                return Err(DriverError::Unsupported);
            }
            at = read.next_multiple_of(u64::from(LINE_BYTES));
            programs.push((program, laid));
        }
        Ok(Self {
            programs,
            bytes: usize::try_from(at).map_err(|_| DriverError::Unsupported)?,
        })
    }

    /// The bytes a context's carve of them takes.
    pub(crate) const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Write every move into `carve`, a context's carve of [`Self::bytes`],
    /// its context's discard line at `discard`.
    ///
    /// # Errors
    ///
    /// [`tairix_gpu::Error::Lost`] where the carve cannot be written.
    pub(crate) fn lay<C: Carve>(&self, carve: &C, discard: u32) -> Result<(), tairix_gpu::Error> {
        self.programs
            .iter()
            .try_for_each(|(program, laid)| laid.write(program, (carve, None), discard))
    }

    /// The layout of the program making `moves`.
    pub(crate) fn laid(&self, moves: Move) -> Option<&Laid> {
        self.programs.get(moves.index()).map(|(_, laid)| laid)
    }
}

/// The driver's error for a move that would not compile.
fn refused(failure: CompileFailure) -> DriverError {
    match failure {
        CompileFailure::NoMemory
        | CompileFailure::Refused(crate::compile::Refusal::OutOfMemory) => DriverError::OutOfMemory,
        CompileFailure::Sandbox(sandbox) if sandbox.out_of_memory() => DriverError::OutOfMemory,
        _ => DriverError::Unsupported,
    }
}

#[cfg(test)]
#[path = "moves_tests.rs"]
mod tests;
