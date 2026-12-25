//! The programs a hardware backend copies and clears texels with
//! (`plans/GPU.md` GP9.7 decision 2): each moves texels of one size from the
//! side it reads to the side it writes, one invocation a texel, as the
//! unsigned integer format of that size, so a move is bit for bit whatever
//! format the texels hold. A backend's texture unit reads and writes each
//! side in its own layout, and a clear is a move from the one texel its
//! source repeats.
//!
//! Its source is bound at [`SOURCE`], read by texel with no format named —
//! a uniform texel buffer or a sampled image — and its target at
//! [`TARGET`], a storage texel buffer or storage image of the move's format.
//! Its push constants are its [`Push`]'s words.

use tairix_spirv::enumerant::{
    BuiltIn, Capability, Decoration, Dim, ExecutionMode, ExecutionModel, ImageFormat,
    ImageOperands, StorageClass,
};
use tairix_spirv::{Admitted, Arg, BuildError, Builder, Function, Id, ImageType, Op, Version};

/// How a side of a move reaches its texels.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Side {
    /// A row of texels: a buffer's, a 1D image's level, or the one a clear
    /// repeats. Texel `(x, y, z)` is element `base + z·image + y·row +
    /// x·step` of its words `[base, step, row, image]`.
    Row,
    /// The layers of a 2D image's level: texel `(x, y, z)` is layer `z`'s
    /// texel `(x, y)` past the origin its words `[x, y, z, _]` name.
    Layers,
    /// The slices of a 3D image's level, placed as layers are.
    Volume,
}

impl Side {
    const ALL: [Self; 3] = [Self::Row, Self::Layers, Self::Volume];

    /// The dimension and arrayedness of the image it binds.
    const fn dim(self) -> (Dim, bool) {
        match self {
            Self::Row => (Dim::BUFFER, false),
            Self::Layers => (Dim::DIM_2D, true),
            Self::Volume => (Dim::DIM_3D, false),
        }
    }
}

/// What a move's texels travel as: the unsigned integer format of their
/// size.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Texel {
    /// One byte.
    R8,
    /// Two bytes.
    R16,
    /// Four bytes.
    R32,
    /// Eight bytes.
    Rg32,
    /// Sixteen bytes.
    Rgba32,
}

impl Texel {
    const ALL: [Self; 5] = [Self::R8, Self::R16, Self::R32, Self::Rg32, Self::Rgba32];

    /// The texel of `bytes` bytes; `None` for a size no texel has.
    #[must_use]
    pub const fn of_bytes(bytes: u32) -> Option<Self> {
        match bytes {
            1 => Some(Self::R8),
            2 => Some(Self::R16),
            4 => Some(Self::R32),
            8 => Some(Self::Rg32),
            16 => Some(Self::Rgba32),
            _ => None,
        }
    }

    const fn format(self) -> ImageFormat {
        match self {
            Self::R8 => ImageFormat::R8UI,
            Self::R16 => ImageFormat::R16UI,
            Self::R32 => ImageFormat::R32UI,
            Self::Rg32 => ImageFormat::RG32UI,
            Self::Rgba32 => ImageFormat::RGBA32UI,
        }
    }
}

/// One move: the side it reads, the side it writes, and what its texels
/// travel as.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Move {
    /// The side it reads.
    pub from: Side,
    /// The side it writes.
    pub to: Side,
    /// What its texels travel as.
    pub texel: Texel,
}

impl Move {
    /// The workgroup it runs in: a row of 64 invocations where both sides
    /// are rows, a square of [`crate::GROUP`] otherwise.
    #[must_use]
    pub const fn workgroup(self) -> [u32; 3] {
        if matches!((self.from, self.to), (Side::Row, Side::Row)) {
            [crate::GROUP * crate::GROUP, 1, 1]
        } else {
            [crate::GROUP, crate::GROUP, 1]
        }
    }

    /// Its place in [`SET`].
    #[must_use]
    pub const fn index(self) -> usize {
        ((self.from as usize * Side::ALL.len()) + self.to as usize) * Texel::ALL.len()
            + self.texel as usize
    }
}

/// The binding of the side a move reads.
pub const SOURCE: u32 = 0;

/// The binding of the side a move writes.
pub const TARGET: u32 = 1;

const FROM: u32 = 0;
const TO: u32 = 4;
const EXTENT: u32 = 8;
const KEEP: u32 = 10;
/// The push constants' words.
pub const WORDS: usize = 11;

/// What a move is given.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Push {
    /// Where its source's texels lie: its side's words.
    pub from: [u32; 4],
    /// Where its target's lie.
    pub to: [u32; 4],
    /// The texels it moves across and down: as many invocations along the
    /// third axis as it dispatches each move.
    pub extent: [u32; 2],
    /// The bits of each target texel a move of [`Texel::R32`] keeps: a
    /// depth's beside the stencil it writes, or a stencil's beside the
    /// depth. Nought writes the whole texel.
    pub keep: u32,
}

impl Push {
    /// The push constants, in the module's order.
    #[must_use]
    pub const fn words(&self) -> [u32; WORDS] {
        let mut words = [0; WORDS];
        let mut at = 0;
        while at < self.from.len() {
            words[FROM as usize + at] = self.from[at];
            words[TO as usize + at] = self.to[at];
            at += 1;
        }
        words[EXTENT as usize] = self.extent[0];
        words[EXTENT as usize + 1] = self.extent[1];
        words[KEEP as usize] = self.keep;
        words
    }
}

/// One module of the set: the stem of its file under `spv/`, the move it
/// makes, and the module as committed.
#[derive(Copy, Clone, Debug)]
pub struct Texels {
    /// Its file's stem.
    pub name: &'static str,
    /// The move it makes.
    pub moves: Move,
    /// The module as committed.
    pub spirv: &'static [u8],
}

macro_rules! texels {
    ($($from:ident $From:ident $to:ident $To:ident;)*) => {
        [$(
            texels!(@one $from $From $to $To r8 R8),
            texels!(@one $from $From $to $To r16 R16),
            texels!(@one $from $From $to $To r32 R32),
            texels!(@one $from $From $to $To rg32 Rg32),
            texels!(@one $from $From $to $To rgba32 Rgba32),
        )*]
    };
    (@one $from:ident $From:ident $to:ident $To:ident $texel:ident $Texel:ident) => {
        Texels {
            name: concat!(
                "texels_", stringify!($from), "_", stringify!($to), "_", stringify!($texel)
            ),
            moves: Move {
                from: Side::$From,
                to: Side::$To,
                texel: Texel::$Texel,
            },
            spirv: include_bytes!(concat!(
                "../spv/texels_", stringify!($from), "_", stringify!($to), "_",
                stringify!($texel), ".spv"
            )),
        }
    };
}

/// Every move, each at its [`Move::index`].
pub const SET: [Texels; 45] = texels! {
    row Row row Row;
    row Row layers Layers;
    row Row volume Volume;
    layers Layers row Row;
    layers Layers layers Layers;
    layers Layers volume Volume;
    volume Volume row Row;
    volume Volume layers Layers;
    volume Volume volume Volume;
};

/// The ids `moves`'s body reads.
struct Kit {
    uint: Id,
    int: Id,
    v3uint: Id,
    v4uint: Id,
    coords: Id,
    boolean: Id,
    global: Id,
    push: Id,
    field: Id,
    source: (Id, Id),
    target: (Id, Id),
}

impl Kit {
    fn declared(b: &mut Builder, moves: Move) -> Result<Self, BuildError> {
        let (uint, int, boolean) = (b.int(32, false)?, b.int(32, true)?, b.boolean()?);
        let (v3uint, v4uint) = (b.vector(uint, 3)?, b.vector(uint, 4)?);
        let coords = b.vector(int, 3)?;
        let input = b.pointer(StorageClass::INPUT, v3uint)?;
        let global = b.variable(input, StorageClass::INPUT)?;
        b.decorate(
            global,
            Decoration::BUILT_IN,
            &[BuiltIn::GLOBAL_INVOCATION_ID.0],
        )?;
        let block = b.structure(&[uint; WORDS])?;
        b.decorate(block, Decoration::BLOCK, &[])?;
        for (member, offset) in (0..).zip((0..).step_by(4)).take(WORDS) {
            b.member_decorate(block, member, Decoration::OFFSET, &[offset])?;
        }
        let block_ptr = b.pointer(StorageClass::PUSH_CONSTANT, block)?;
        let push = b.variable(block_ptr, StorageClass::PUSH_CONSTANT)?;
        let field = b.pointer(StorageClass::PUSH_CONSTANT, uint)?;
        let image = |b: &mut Builder, side: Side, storage: Option<Texel>| {
            let (dim, arrayed) = side.dim();
            b.image(&ImageType {
                sampled: uint,
                dim,
                depth: 0,
                arrayed,
                multisampled: false,
                storage: storage.is_some(),
                format: storage.map_or(ImageFormat::UNKNOWN, Texel::format),
            })
        };
        let source_t = image(b, moves.from, None)?;
        let target_t = image(b, moves.to, Some(moves.texel))?;
        Ok(Self {
            uint,
            int,
            v3uint,
            v4uint,
            coords,
            boolean,
            global,
            push,
            field,
            source: (source_t, resource(b, source_t, SOURCE)?),
            target: (target_t, resource(b, target_t, TARGET)?),
        })
    }

    /// Push field `index`.
    fn field(&self, f: &mut Function<'_>, index: u32) -> Result<Id, BuildError> {
        let at = f.module().uint(index)?;
        let pointer = f.op(Op::ACCESS_CHAIN, self.field, &[self.push, at])?;
        f.op(Op::LOAD, self.uint, &[pointer])
    }

    /// Where texel `place` of `side` lies, its words from push field
    /// `words`: an element's index, or a texel's coordinates.
    fn coordinate(
        &self,
        f: &mut Function<'_>,
        side: Side,
        words: u32,
        place: [Id; 3],
    ) -> Result<Id, BuildError> {
        if side == Side::Row {
            let mut index = self.field(f, words)?;
            for (axis, pitch) in place.into_iter().zip(words + 1..) {
                let pitch = self.field(f, pitch)?;
                let along = f.op(Op::I_MUL, self.uint, &[axis, pitch])?;
                index = f.op(Op::I_ADD, self.uint, &[index, along])?;
            }
            return f.op(Op::BITCAST, self.int, &[index]);
        }
        let mut axes = place;
        for (axis, origin) in axes.iter_mut().zip(words..) {
            let origin = self.field(f, origin)?;
            let sum = f.op(Op::I_ADD, self.uint, &[origin, *axis])?;
            *axis = f.op(Op::BITCAST, self.int, &[sum])?;
        }
        f.op(Op::COMPOSITE_CONSTRUCT, self.coords, &axes)
    }

    /// The source's texel at `at`: a row's element, or an image's texel of
    /// the level its view begins at.
    fn fetch(&self, f: &mut Function<'_>, side: Side, at: Id) -> Result<Id, BuildError> {
        let image = f.op(Op::LOAD, self.source.0, &[self.source.1])?;
        if side == Side::Row {
            return f.op(Op::IMAGE_FETCH, self.v4uint, &[image, at]);
        }
        let level = f.module().sint(0)?;
        f.op_args(
            Op::IMAGE_FETCH,
            self.v4uint,
            &[
                Arg::Id(image),
                Arg::Id(at),
                Arg::Word(ImageOperands::LOD.0),
                Arg::Id(level),
            ],
        )
    }

    /// `texel` with the target texel's bits [`Push::keep`] names kept, read
    /// from `target` at `at` only where it names any.
    fn kept(
        &self,
        f: &mut Function<'_>,
        (target, at): (Id, Id),
        texel: Id,
    ) -> Result<Id, BuildError> {
        let keep = self.field(f, KEEP)?;
        let word = f.op_args(
            Op::COMPOSITE_EXTRACT,
            self.uint,
            &[Arg::Id(texel), Arg::Word(0)],
        )?;
        let pointer = f.module().pointer(StorageClass::FUNCTION, self.uint)?;
        let written = f.local(pointer)?;
        f.emit(Op::STORE, &[written, word])?;
        let zero = f.module().uint(0)?;
        let keeps = f.op(Op::I_NOT_EQUAL, self.boolean, &[keep, zero])?;
        f.if_then(keeps, |f| {
            let old = f.op(Op::IMAGE_READ, self.v4uint, &[target, at])?;
            let old = f.op_args(
                Op::COMPOSITE_EXTRACT,
                self.uint,
                &[Arg::Id(old), Arg::Word(0)],
            )?;
            let held = f.op(Op::BITWISE_AND, self.uint, &[old, keep])?;
            let fresh_bits = f.op(Op::NOT, self.uint, &[keep])?;
            let fresh = f.op(Op::BITWISE_AND, self.uint, &[word, fresh_bits])?;
            let merged = f.op(Op::BITWISE_OR, self.uint, &[held, fresh])?;
            f.emit(Op::STORE, &[written, merged])
        })?;
        let word = f.op(Op::LOAD, self.uint, &[written])?;
        f.op_args(
            Op::COMPOSITE_INSERT,
            self.v4uint,
            &[Arg::Id(word), Arg::Id(texel), Arg::Word(0)],
        )
    }
}

/// A uniform-constant variable of `ty` at set 0, `binding`.
pub(crate) fn resource(b: &mut Builder, ty: Id, binding: u32) -> Result<Id, BuildError> {
    let pointer = b.pointer(StorageClass::UNIFORM_CONSTANT, ty)?;
    let variable = b.variable(pointer, StorageClass::UNIFORM_CONSTANT)?;
    b.decorate(variable, Decoration::DESCRIPTOR_SET, &[0])?;
    b.decorate(variable, Decoration::BINDING, &[binding])?;
    Ok(variable)
}

/// The module making `moves`, as its source writes it.
///
/// # Errors
///
/// The builder's refusal.
pub fn build(moves: Move) -> Result<Admitted, BuildError> {
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    if moves.from == Side::Row {
        b.capability(Capability::SAMPLED_BUFFER)?;
    }
    if moves.to == Side::Row {
        b.capability(Capability::IMAGE_BUFFER)?;
    }
    if matches!(moves.texel, Texel::R8 | Texel::R16 | Texel::Rg32) {
        b.capability(Capability::STORAGE_IMAGE_EXTENDED_FORMATS)?;
    }
    let kit = Kit::declared(&mut b, moves)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let id = f.op(Op::LOAD, kit.v3uint, &[kit.global])?;
        let mut place = [id; 3];
        for (axis, at) in place.iter_mut().zip(0..) {
            *axis = f.op_args(
                Op::COMPOSITE_EXTRACT,
                kit.uint,
                &[Arg::Id(id), Arg::Word(at)],
            )?;
        }
        let (across, down) = (kit.field(f, EXTENT)?, kit.field(f, EXTENT + 1)?);
        let right = f.op(Op::U_GREATER_THAN_EQUAL, kit.boolean, &[place[0], across])?;
        let below = f.op(Op::U_GREATER_THAN_EQUAL, kit.boolean, &[place[1], down])?;
        let outside = f.op(Op::LOGICAL_OR, kit.boolean, &[right, below])?;
        f.if_then(outside, |f| f.emit(Op::RETURN, &[]))?;
        let from = kit.coordinate(f, moves.from, FROM, place)?;
        let to = kit.coordinate(f, moves.to, TO, place)?;
        let texel = kit.fetch(f, moves.from, from)?;
        let target = f.op(Op::LOAD, kit.target.0, &[kit.target.1])?;
        let written = if moves.texel == Texel::R32 {
            kit.kept(f, (target, to), texel)?
        } else {
            texel
        };
        f.emit(Op::IMAGE_WRITE, &[target, to, written])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::GL_COMPUTE, main, "main", &[kit.global])?;
    b.execution_mode(main, ExecutionMode::LOCAL_SIZE, &moves.workgroup())?;
    b.finish()
}

#[cfg(test)]
#[path = "texels_tests.rs"]
mod tests;
