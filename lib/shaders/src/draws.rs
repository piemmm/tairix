//! The programs a hardware backend draws with itself (`plans/GPU.md` GP9.8
//! decisions 5 and 12): the fragment stage of a pipeline a client gives none,
//! and what averages a four-sample image's pixels into another where the
//! device's own resolve would touch pixels past those asked for.

use tairix_spirv::enumerant::{
    BuiltIn, Capability, Decoration, Dim, ExecutionMode, ExecutionModel, ImageFormat,
    ImageOperands, StorageClass,
};
use tairix_spirv::{Admitted, Arg, BuildError, Builder, ImageType, Op, Version};

/// The binding, of set 0, of the four-sample image [`SET`]'s resolve reads.
pub const RESOLVED: u32 = 0;

/// The samples of each pixel it averages.
const SAMPLES: i32 = 4;

/// One module of the set.
#[derive(Copy, Clone, Debug)]
pub struct Drawn {
    /// Its file's stem under `spv/`.
    pub name: &'static str,
    /// The source that builds it.
    pub build: fn() -> Result<Admitted, BuildError>,
    /// The module as committed.
    pub spirv: &'static [u8],
}

/// A vertex stage whose three vertices' one triangle covers its viewport.
pub const COVERING: Drawn = Drawn {
    name: "draw_covering",
    build: covering,
    spirv: include_bytes!("../spv/draw_covering.spv"),
};

/// A fragment stage that writes nothing.
pub const NOTHING: Drawn = Drawn {
    name: "draw_nothing",
    build: nothing,
    spirv: include_bytes!("../spv/draw_nothing.spv"),
};

/// A fragment stage writing the mean of its pixel's four samples of the image
/// bound at [`RESOLVED`].
pub const RESOLVE: Drawn = Drawn {
    name: "draw_resolve",
    build: resolve,
    spirv: include_bytes!("../spv/draw_resolve.spv"),
};

/// Every module.
pub const SET: [Drawn; 3] = [COVERING, NOTHING, RESOLVE];

fn covering() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (int, boolean, float) = (b.int(32, true)?, b.boolean()?, b.float(32)?);
    let v4 = b.vector(float, 4)?;
    let input = b.pointer(StorageClass::INPUT, int)?;
    let index = b.variable(input, StorageClass::INPUT)?;
    b.decorate(index, Decoration::BUILT_IN, &[BuiltIn::VERTEX_INDEX.0])?;
    let output = b.pointer(StorageClass::OUTPUT, v4)?;
    let position = b.variable(output, StorageClass::OUTPUT)?;
    b.decorate(position, Decoration::BUILT_IN, &[BuiltIn::POSITION.0])?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let at = f.op(Op::LOAD, int, &[index])?;
        // Each side of the triangle is twice the viewport's, from one corner.
        let (near, far) = (f.module().real(-1.0)?, f.module().real(3.0)?);
        let mut axis = |vertex: i32| {
            let which = f.module().sint(vertex)?;
            let is = f.op(Op::I_EQUAL, boolean, &[at, which])?;
            f.op(Op::SELECT, float, &[is, far, near])
        };
        let (x, y) = (axis(1)?, axis(2)?);
        let (zero, one) = (f.module().real(0.0)?, f.module().real(1.0)?);
        let place = f.op(Op::COMPOSITE_CONSTRUCT, v4, &[x, y, zero, one])?;
        f.emit(Op::STORE, &[position, place])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::VERTEX, main, "main", &[index, position])?;
    b.finish()
}

fn nothing() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| f.emit(Op::RETURN, &[]))?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[])?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

fn resolve() -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let (int, float) = (b.int(32, true)?, b.float(32)?);
    let (v2int, v2, v4) = (b.vector(int, 2)?, b.vector(float, 2)?, b.vector(float, 4)?);
    let input = b.pointer(StorageClass::INPUT, v4)?;
    let place = b.variable(input, StorageClass::INPUT)?;
    b.decorate(place, Decoration::BUILT_IN, &[BuiltIn::FRAG_COORD.0])?;
    let output = b.pointer(StorageClass::OUTPUT, v4)?;
    let colour = b.variable(output, StorageClass::OUTPUT)?;
    b.decorate(colour, Decoration::LOCATION, &[0])?;
    let image = b.image(&ImageType {
        sampled: float,
        dim: Dim::DIM_2D,
        depth: 0,
        arrayed: false,
        multisampled: true,
        storage: false,
        format: ImageFormat::UNKNOWN,
    })?;
    let source = crate::texels::resource(&mut b, image, RESOLVED)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let at = f.op(Op::LOAD, v4, &[place])?;
        let at = f.op_args(
            Op::VECTOR_SHUFFLE,
            v2,
            &[Arg::Id(at), Arg::Id(at), Arg::Word(0), Arg::Word(1)],
        )?;
        let at = f.op(Op::CONVERT_F_TO_S, v2int, &[at])?;
        let held = f.op(Op::LOAD, image, &[source])?;
        let mut sum = None;
        for sample in 0..SAMPLES {
            let which = f.module().sint(sample)?;
            let texel = f.op_args(
                Op::IMAGE_FETCH,
                v4,
                &[
                    Arg::Id(held),
                    Arg::Id(at),
                    Arg::Word(ImageOperands::SAMPLE.0),
                    Arg::Id(which),
                ],
            )?;
            sum = Some(match sum {
                None => texel,
                Some(sum) => f.op(Op::F_ADD, v4, &[sum, texel])?,
            });
        }
        if let Some(sum) = sum {
            let share = f.module().real(0.25)?;
            let mean = f.op(Op::VECTOR_TIMES_SCALAR, v4, &[sum, share])?;
            f.emit(Op::STORE, &[colour, mean])?;
        }
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[place, colour])?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

#[cfg(test)]
#[path = "draws_tests.rs"]
mod tests;
