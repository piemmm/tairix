//! What the driver runs of its own: the texel moves every copy and clear of
//! an image is made by, the draw that averages a pass's samples where the
//! tile buffer would average past the pass's area, and the fragment stage of
//! a pipeline given none.
//!
//! All but the last are compiled once as the driver starts, through one
//! sandbox, and admitted as any program is. Each is laid out holding no
//! address, so a context only has them written into a carve of its own, where
//! the GPU reads them alone.

use alloc::vec::Vec;

use tairix_abi::DriverError;
use tairix_gpu::{
    ColourMask, ColourTarget, CullMode, Error, Format, FrontFace, Multisample, Rasterization,
    Topology,
};
use tairix_inline::ArrayVec;
use tairix_log::Sink;
use tairix_sandbox::{Launcher, ParserSandbox};
use tairix_shaders::draws::{Drawn, COVERING, NOTHING, RESOLVE, RESOLVED};
use tairix_spirv::{Admitted, EntryPoint, Module};

use crate::admit::Layout;
use crate::backend::Core;
use crate::compile::stored_words;
use crate::image::{V3dView, ViewWords};
use crate::moves::Moves;
use crate::pipeline::{failure, Descriptors, Slots};
use crate::platform::{Carve, Platform};
use crate::program::{Binding, Program, RecordKind, Setting};
use crate::render::{Described, Drawing, Laid, Made};
use crate::service::{self, Request};
use crate::texture::StateWords;

/// Every program of the driver's own.
pub(crate) struct OwnPrograms {
    pub(crate) moves: Moves,
    /// What averages a pass's samples within its area.
    resolve: Laid,
    /// The fragment stage of a pipeline given none, compiled for each.
    nothing: Admitted,
}

/// A module of the driver's own, as committed, admitted.
pub(crate) fn admitted(spirv: &[u8]) -> Result<Admitted, Error> {
    let module = Module::decode(spirv).map_err(|_| Error::Malformed)?;
    Admitted::new(module).map_err(|_| Error::Malformed)
}

/// The entry point `main` of `module`, one of the driver's own, compiled for
/// `setting` by `sandbox`'s worker: a program reaching descriptors of
/// `bindings` and `push_bytes` of push constants, and taking no memory of its
/// own.
pub(crate) fn compile<L: Launcher, S: Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    module: &Admitted,
    setting: &Setting,
    (bindings, push_bytes): (&[Binding], u32),
) -> Result<Program, Error> {
    let declared = |binding: &Binding| {
        let mut points = module.entry_points().iter().flat_map(EntryPoint::bindings);
        points.find(|b| (b.set, b.binding) == (binding.set, binding.number))
    };
    let mut stores = Vec::new();
    stores
        .try_reserve_exact(bindings.len())
        .map_err(|_| Error::OutOfMemory)?;
    stores.extend(
        bindings
            .iter()
            .map(|b| declared(b).map_or(0, |b| stored_words(b.kind))),
    );
    let layout = Layout {
        bindings,
        stores: &stores,
        max_workgroup_bytes: 0,
        max_scratch_bytes: 0,
        push_bytes,
    };
    let request = Request {
        module,
        entry: "main",
        values: &[],
        setting,
    };
    service::compile(sandbox, &request, &layout).map_err(failure)
}

/// The driver's error for a program of its own it could not make.
pub(crate) const fn unmade(refused: Error) -> DriverError {
    match refused {
        Error::OutOfMemory => DriverError::OutOfMemory,
        _ => DriverError::Unsupported,
    }
}

impl OwnPrograms {
    /// Every program compiled through one sandbox of `platform`'s, laid out
    /// for `core`.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfMemory`] where one could not be held or compiled for
    /// want of memory, and what refuses one otherwise.
    pub(crate) fn compile<P: Platform>(platform: &P, core: Core) -> Result<Self, Error> {
        let mut sandbox = platform.compile_sandbox();
        let moves = Moves::compile(&mut sandbox, core.qpus)?;
        let resolve = resolve(&mut sandbox, moves.bytes(), core)?;
        Ok(Self {
            moves,
            resolve,
            nothing: admitted(NOTHING.spirv)?,
        })
    }

    /// The bytes a context's carve of them takes.
    pub(crate) const fn bytes(&self) -> u64 {
        self.resolve.end
    }

    /// Write them into `carve`, a context's carve of [`Self::bytes`], its
    /// context's discard line at `discard`.
    ///
    /// # Errors
    ///
    /// [`Error::Lost`] where the carve cannot be written.
    pub(crate) fn lay<C: Carve>(&self, carve: &C, discard: u32) -> Result<(), Error> {
        self.moves.lay(carve, discard)?;
        self.resolve.write(carve)
    }

    /// What averages a pass's samples: its programs lie in each context's
    /// carve.
    pub(crate) const fn resolve(&self) -> &Drawing {
        &self.resolve.drawing
    }

    /// The fragment stage a pipeline given none runs, compiled for `setting`
    /// by `sandbox`'s worker.
    pub(crate) fn nothing<L: Launcher, S: Sink>(
        &self,
        sandbox: &mut ParserSandbox<L, S>,
        setting: &Setting,
    ) -> Result<Made, Error> {
        let program = compile(sandbox, &self.nothing, setting, (&[], 0))?;
        Ok((program, Slots::new()))
    }
}

/// What averages a pass's samples, laid from byte `at` of a context's carve:
/// a triangle covering the frame, each pixel within its scissor the mean of
/// its samples. Any format averaged is held as half floats, so one serves
/// them all.
fn resolve<L: Launcher, S: Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    at: u64,
    core: Core,
) -> Result<Laid, Error> {
    let target = ColourTarget {
        format: Format::Rgba8Unorm,
        blend: None,
        write_mask: ColourMask::ALL,
    };
    let mut targets = ArrayVec::new();
    targets
        .try_push((target, ColourMask::ALL))
        .map_err(|_| Error::TooMany)?;
    let described = Described {
        vertex_buffers: &[],
        topology: Topology::Triangles,
        restart: false,
        rasterization: Rasterization {
            cull: CullMode::None,
            front_face: FrontFace::CounterClockwise,
            depth_bias: None,
            depth_clamp: false,
            line_width: 1.0,
        },
        depth_stencil: None,
        multisample: Multisample {
            samples: 1,
            mask: u32::MAX,
            alpha_to_coverage: false,
        },
        targets,
    };
    let read = [Binding {
        set: 0,
        number: RESOLVED,
        count: 1,
    }];
    let compile = |setting: &Setting| {
        let (Drawn { spirv, .. }, bindings): (_, &[Binding]) = match setting {
            Setting::Fragment(_) => (RESOLVE, &read),
            _ => (COVERING, &[]),
        };
        let program = compile(sandbox, &admitted(spirv)?, setting, (bindings, 0))?;
        Ok((program, Slots::new()))
    };
    described.laid(compile, at, (0, core))
}

/// The image [`OwnPrograms::resolve`] reads the samples of, as its fragment
/// stage's one binding finds it.
#[derive(Copy, Clone)]
pub(crate) struct Resolved<'a>(pub(crate) &'a V3dView);

impl Resolved<'_> {
    fn bound(&self, binding: u32, element: u32) -> Option<&V3dView> {
        ((binding, element) == (0, 0)).then_some(self.0)
    }
}

impl Descriptors for Resolved<'_> {
    fn memory(&self, binding: u32, element: u32) -> Option<(u32, u32)> {
        self.view(binding, element)
            .map(|words| (words.address, words.range))
    }

    fn view(&self, binding: u32, element: u32) -> Option<ViewWords> {
        self.bound(binding, element).map(|view| view.words)
    }

    fn state(&self, kind: RecordKind, binding: u32, element: u32) -> Option<StateWords> {
        let view = self.bound(binding, element)?;
        match kind {
            RecordKind::Texels => Some(view.texels),
            RecordKind::Sampled => Some(view.sampled),
            RecordKind::Compared | RecordKind::Sampler => None,
        }
    }

    fn unnormalized(&self, _: u32, _: u32) -> Option<bool> {
        None
    }
}

#[cfg(test)]
#[path = "own_tests.rs"]
mod tests;
