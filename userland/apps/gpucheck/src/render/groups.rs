//! The groups' render work: what the vertices a device shades together, and the
//! fragments it does, compute together. Which those are is the device's, so
//! each vertex or fragment is asked only what is so of any it might be shaded
//! with, and shows a bit for each thing that was. And the one of its fragments
//! each subgroup elects adds what that subgroup makes of all of them to what
//! every other does: however they fall, what every fragment of the draw makes,
//! so one counted twice or left out, or a lane beside them counted, changes it.

use alloc::vec::Vec;

use tairix_gpu::{
    BufferUsage, DescriptorType, Draw, Error, Features, LayoutBinding, PipelineLayout,
    PushConstants, Resource, Topology,
};
use tairix_spirv::enumerant::{
    BuiltIn, Capability, Decoration, ExecutionMode, ExecutionModel, GroupOperation, Scope,
    StorageClass,
};
use tairix_spirv::{Access, Admitted, Arg, BuildError, Builder, Function, Id, Op, Stages, Version};

use super::picture::{Picture, Subject};
use super::small::{asked, whole, Work, MEASURED, PLAINLY, SIDE, VIEWED};
use super::{
    built_in, flat, in_clip_space, located, module, part, Fixed, Instance, Shades, SQUARE,
};
use crate::corpus::SUBGROUPS;
use crate::images::words_buffer;
use crate::shader::read_words;
use crate::{bytes_of, in_binding_order};

/// What each picture is called.
pub(super) const VERTICES: &str = "the picture of what vertices compute together";
pub(super) const FRAGMENTS: &str = "the picture of what fragments compute together";
pub(super) const TOTALS: &str = "the words fragments make together";
pub(super) const PICTURES: [&str; 3] = [VERTICES, FRAGMENTS, TOTALS];

/// The first version whose modules hold a subgroup's operations.
const VERSION: Version = Version { major: 1, minor: 3 };

/// The bytes of a draw's number, which it pushes: no two draws' stages are given
/// the same, so none is shaded with another's.
const PUSHED: u32 = 4;

/// A lane few subgroups lack and few begin at.
const NAMED: u32 = 3;

/// What a stage asks its subgroup with: its types, the scope it asks in, the
/// variable holding its lane, and its draw's number.
#[derive(Clone, Copy)]
struct Asking {
    uint: Id,
    boolean: Id,
    float: Id,
    ballot: Id,
    subgroup: Id,
    place: Id,
    pushed: Id,
    word: Id,
}

impl Asking {
    /// A stage's module, and what it asks with.
    fn stage() -> Result<(Builder, Self), BuildError> {
        let mut b = Builder::new(VERSION, 0)?;
        b.capability(Capability::SHADER)?;
        for capability in SUBGROUPS {
            b.capability(capability)?;
        }
        let uint = b.int(32, false)?;
        let place = built_in(
            &mut b,
            (StorageClass::INPUT, uint),
            BuiltIn::SUBGROUP_LOCAL_INVOCATION_ID,
        )?;
        b.decorate(place, Decoration::FLAT, &[])?;
        let block = b.structure(&[uint])?;
        b.decorate(block, Decoration::BLOCK, &[])?;
        b.member_decorate(block, 0, Decoration::OFFSET, &[0])?;
        let held = b.pointer(StorageClass::PUSH_CONSTANT, block)?;
        let asking = Self {
            uint,
            boolean: b.boolean()?,
            float: b.float(32)?,
            ballot: b.vector(uint, 4)?,
            subgroup: b.uint(Scope::SUBGROUP.0)?,
            place,
            pushed: b.variable(held, StorageClass::PUSH_CONSTANT)?,
            word: b.pointer(StorageClass::PUSH_CONSTANT, uint)?,
        };
        Ok((b, asking))
    }

    /// The number of the draw a stage runs for.
    fn draw(&self, f: &mut Function<'_>) -> Result<Id, BuildError> {
        let nought = f.module().uint(0)?;
        let at = f.op(Op::ACCESS_CHAIN, self.word, &[self.pushed, nought])?;
        f.op(Op::LOAD, self.uint, &[at])
    }

    /// `value`, a word, folded by `code` as `scan` says.
    fn fold(
        &self,
        f: &mut Function<'_>,
        (code, scan): (Op, GroupOperation),
        value: Id,
    ) -> Result<Id, BuildError> {
        let ty = if code == Op::GROUP_NON_UNIFORM_F_ADD {
            self.float
        } else {
            self.uint
        };
        let operands = [Arg::Id(self.subgroup), Arg::Word(scan.0), Arg::Id(value)];
        f.op_args(code, ty, &operands)
    }

    fn reduced(&self, f: &mut Function<'_>, code: Op, value: Id) -> Result<Id, BuildError> {
        self.fold(f, (code, GroupOperation::REDUCE), value)
    }

    /// Whether `a` is `b`, words both.
    fn same(&self, f: &mut Function<'_>, a: Id, b: Id) -> Result<Id, BuildError> {
        f.op(Op::I_EQUAL, self.boolean, &[a, b])
    }

    /// How many of `ballot` `scan` counts.
    fn counted(
        &self,
        f: &mut Function<'_>,
        ballot: Id,
        scan: GroupOperation,
    ) -> Result<Id, BuildError> {
        let operands = [Arg::Id(self.subgroup), Arg::Word(scan.0), Arg::Id(ballot)];
        f.op_args(Op::GROUP_NON_UNIFORM_BALLOT_BIT_COUNT, self.uint, &operands)
    }

    /// What is so of a subgroup whose every lane has a word `own`, that no other
    /// of its draw's has, and was itself given `drawn`, its draw's number.
    fn asked(&self, f: &mut Function<'_>, (own, drawn): (Id, Id)) -> Result<Vec<Id>, BuildError> {
        let mut held = self.of_lanes(f)?;
        held.extend(self.of_words(f, (own, drawn))?);
        Ok(held)
    }

    /// What is so of which lanes compute together, whatever they hold.
    fn of_lanes(&self, f: &mut Function<'_>) -> Result<Vec<Id>, BuildError> {
        let Self {
            uint,
            boolean,
            float,
            subgroup,
            ..
        } = *self;
        let yes = f.module().constant_bool(boolean, true)?;
        let (nought, one) = (f.module().uint(0)?, f.module().uint(1)?);
        let place = f.op(Op::LOAD, uint, &[self.place])?;
        let every = f.op(Op::GROUP_NON_UNIFORM_BALLOT, self.ballot, &[subgroup, yes])?;
        let lanes = part(f, uint, every, 0)?;
        let find = |f: &mut Function<'_>, code| f.op(code, uint, &[subgroup, every]);
        let lowest = find(f, Op::GROUP_NON_UNIFORM_BALLOT_FIND_LSB)?;
        let highest = find(f, Op::GROUP_NON_UNIFORM_BALLOT_FIND_MSB)?;
        let count = self.counted(f, every, GroupOperation::REDUCE)?;
        let before = self.counted(f, every, GroupOperation::EXCLUSIVE_SCAN)?;
        let mut held = Vec::new();
        // It is among those voting, and the first of them is the one elected.
        held.push(f.op(
            Op::GROUP_NON_UNIFORM_INVERSE_BALLOT,
            boolean,
            &[subgroup, every],
        )?);
        let elected = f.op(Op::GROUP_NON_UNIFORM_ELECT, boolean, &[subgroup])?;
        let first = self.same(f, place, lowest)?;
        held.push(f.op(Op::LOGICAL_EQUAL, boolean, &[elected, first])?);
        // As many are folded as voted, and those before it are.
        let folded = self.reduced(f, Op::GROUP_NON_UNIFORM_I_ADD, one)?;
        held.push(self.same(f, folded, count)?);
        let scanned = (Op::GROUP_NON_UNIFORM_I_ADD, GroupOperation::EXCLUSIVE_SCAN);
        let folded = self.fold(f, scanned, one)?;
        held.push(self.same(f, folded, before)?);
        // The lanes folded are those that voted, each once.
        let bit = f.op(Op::SHIFT_LEFT_LOGICAL, uint, &[one, place])?;
        for code in [
            Op::GROUP_NON_UNIFORM_I_ADD,
            Op::GROUP_NON_UNIFORM_BITWISE_OR,
            Op::GROUP_NON_UNIFORM_BITWISE_XOR,
        ] {
            let folded = self.reduced(f, code, bit)?;
            held.push(self.same(f, folded, lanes)?);
        }
        for (code, end) in [
            (Op::GROUP_NON_UNIFORM_U_MIN, lowest),
            (Op::GROUP_NON_UNIFORM_U_MAX, highest),
        ] {
            let folded = self.reduced(f, code, place)?;
            held.push(self.same(f, folded, end)?);
        }
        let given = f.op(
            Op::GROUP_NON_UNIFORM_BROADCAST_FIRST,
            uint,
            &[subgroup, place],
        )?;
        held.push(self.same(f, given, lowest)?);
        // A lane named answers where it runs, and nought where it does not.
        let named = f.module().uint(NAMED)?;
        let given = f.op(
            Op::GROUP_NON_UNIFORM_BROADCAST,
            uint,
            &[subgroup, place, named],
        )?;
        let runs = f.op(
            Op::GROUP_NON_UNIFORM_BALLOT_BIT_EXTRACT,
            boolean,
            &[subgroup, every, named],
        )?;
        let owed = f.op(Op::SELECT, uint, &[runs, named, nought])?;
        held.push(self.same(f, given, owed)?);
        held.push(f.op(Op::GROUP_NON_UNIFORM_ALL, boolean, &[subgroup, yes])?);
        let no = f.module().constant_bool(boolean, false)?;
        let any = f.op(Op::GROUP_NON_UNIFORM_ANY, boolean, &[subgroup, no])?;
        held.push(f.op(Op::LOGICAL_NOT, boolean, &[any])?);
        let unit = f.module().real(1.0)?;
        let sum = self.reduced(f, Op::GROUP_NON_UNIFORM_F_ADD, unit)?;
        let real = f.op(Op::CONVERT_U_TO_F, float, &[count])?;
        held.push(f.op(Op::F_ORD_EQUAL, boolean, &[sum, real])?);
        Ok(held)
    }

    /// What is so of `own` and `drawn`, words of each lane's as [`Self::asked`]
    /// says.
    fn of_words(
        &self,
        f: &mut Function<'_>,
        (own, drawn): (Id, Id),
    ) -> Result<Vec<Id>, BuildError> {
        let Self {
            uint,
            boolean,
            subgroup,
            ..
        } = *self;
        let (nought, one) = (f.module().uint(0)?, f.module().uint(1)?);
        let mut held = Vec::new();
        // What a scan reaches is what is before it and its own.
        let add = Op::GROUP_NON_UNIFORM_I_ADD;
        let through = self.fold(f, (add, GroupOperation::INCLUSIVE_SCAN), own)?;
        let past = self.fold(f, (add, GroupOperation::EXCLUSIVE_SCAN), own)?;
        let between = f.op(Op::I_SUB, uint, &[through, past])?;
        held.push(self.same(f, between, own)?);
        // Every one of them is this draw's, and was given so.
        held.push(f.op(Op::GROUP_NON_UNIFORM_ALL_EQUAL, boolean, &[subgroup, drawn])?);
        let draw = self.draw(f)?;
        held.push(self.same(f, drawn, draw)?);
        // Those going round a branch take no part in what the rest compute: these
        // are as many as voted for it, and the first of them the one elected.
        let odd = f.op(Op::BITWISE_AND, uint, &[own, one])?;
        let odd = f.op(Op::I_NOT_EQUAL, boolean, &[odd, nought])?;
        let odds = f.op(Op::GROUP_NON_UNIFORM_BALLOT, self.ballot, &[subgroup, odd])?;
        let count = self.counted(f, odds, GroupOperation::REDUCE)?;
        let lowest = f.op(
            Op::GROUP_NON_UNIFORM_BALLOT_FIND_LSB,
            uint,
            &[subgroup, odds],
        )?;
        let word = f.module().pointer(StorageClass::FUNCTION, uint)?;
        let (many, first) = (f.local(word)?, f.local(word)?);
        f.emit(Op::STORE, &[many, count])?;
        f.emit(Op::STORE, &[first, one])?;
        f.if_then(odd, |f| {
            let some = self.reduced(f, Op::GROUP_NON_UNIFORM_I_ADD, one)?;
            f.emit(Op::STORE, &[many, some])?;
            let elected = f.op(Op::GROUP_NON_UNIFORM_ELECT, boolean, &[subgroup])?;
            let place = f.op(Op::LOAD, uint, &[self.place])?;
            let lowest = self.same(f, place, lowest)?;
            let so = f.op(Op::LOGICAL_EQUAL, boolean, &[elected, lowest])?;
            let so = f.op(Op::SELECT, uint, &[so, one, nought])?;
            f.emit(Op::STORE, &[first, so])
        })?;
        for (kept, owed) in [(many, count), (first, one)] {
            let left = f.op(Op::LOAD, uint, &[kept])?;
            held.push(self.same(f, left, owed)?);
        }
        Ok(held)
    }

    /// Whether every lane of a quad beside the primitive answers nought where
    /// those of it answer one: what is so of each operation that answers
    /// otherwise than any lane beside one does.
    fn asked_of_quads(&self, f: &mut Function<'_>, helper: Id) -> Result<Vec<Id>, BuildError> {
        let Self {
            uint,
            boolean,
            float,
            subgroup,
            ..
        } = *self;
        let yes = f.module().constant_bool(boolean, true)?;
        let (nought, one) = (f.module().uint(0)?, f.module().uint(1)?);
        let helper = f.op(Op::LOAD, boolean, &[helper])?;
        let beside = f.op(Op::SELECT, uint, &[helper, one, nought])?;
        let voted = f.op(Op::GROUP_NON_UNIFORM_ANY, boolean, &[subgroup, yes])?;
        let every = f.op(Op::GROUP_NON_UNIFORM_BALLOT, self.ballot, &[subgroup, yes])?;
        let lanes = part(f, uint, every, 0)?;
        let cast = f.op(Op::I_NOT_EQUAL, boolean, &[lanes, nought])?;
        let given = f.op(
            Op::GROUP_NON_UNIFORM_BROADCAST_FIRST,
            uint,
            &[subgroup, one],
        )?;
        let given = self.same(f, given, one)?;
        let mut held = Vec::new();
        for answered in [voted, cast, given] {
            let answered = f.op(Op::SELECT, uint, &[answered, one, nought])?;
            let either = f.op(Op::I_ADD, uint, &[answered, beside])?;
            let real = f.op(Op::CONVERT_U_TO_F, float, &[either])?;
            let apart = f.op(Op::FWIDTH, float, &[real])?;
            let level = f.module().real(0.0)?;
            held.push(f.op(Op::F_ORD_EQUAL, boolean, &[apart, level])?);
        }
        Ok(held)
    }

    /// A word of a bit for each of `held`.
    fn told(&self, f: &mut Function<'_>, held: &[Id]) -> Result<Id, BuildError> {
        let nought = f.module().uint(0)?;
        let mut word = nought;
        for (at, &so) in (0u32..).zip(held) {
            let bit = f.module().uint(1 << at)?;
            let bit = f.op(Op::SELECT, self.uint, &[so, bit, nought])?;
            word = f.op(Op::BITWISE_OR, self.uint, &[word, bit])?;
        }
        Ok(word)
    }
}

/// How many vertices each draw of points shades, a row of the picture each: as
/// many as a device might shade together, fewer, and more.
pub(super) const SHADED: [u32; 14] = [16, 1, 5, 16, 3, 15, 2, 20, 4, 16, 7, 9, 17, 8];

/// How far apart draws of points number their vertices: farther than any has.
const NUMBERED: u32 = 256;

/// The vertices of draw `draw` of points.
pub(super) fn shaded(draw: u32) -> core::ops::Range<u32> {
    let first = (draw + 1) * NUMBERED;
    let count = SHADED.get(draw as usize).copied().unwrap_or(0);
    first..first + count
}

/// The vertex stage of a point for each vertex, in a row of its draw's own:
/// what it asked and its number passed on; and the fragment stage showing them.
fn pointing() -> Result<[Admitted; 2], BuildError> {
    let (input, output) = (StorageClass::INPUT, StorageClass::OUTPUT);
    let (mut b, asking) = Asking::stage()?;
    let Asking { uint, float, .. } = asking;
    let (int, v4) = (b.int(32, true)?, b.vector(float, 4)?);
    let index = built_in(&mut b, (input, int), BuiltIn::VERTEX_INDEX)?;
    let position = built_in(&mut b, (output, v4), BuiltIn::POSITION)?;
    let size = built_in(&mut b, (output, float), BuiltIn::POINT_SIZE)?;
    let passed = flat(&mut b, (output, asking.ballot), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let own = f.op(Op::LOAD, int, &[index])?;
        let own = f.op(Op::BITCAST, uint, &[own])?;
        let (many, one) = (f.module().uint(NUMBERED)?, f.module().uint(1)?);
        let drawn = f.op(Op::U_DIV, uint, &[own, many])?;
        let drawn = f.op(Op::I_SUB, uint, &[drawn, one])?;
        let held = asking.asked(f, (own, drawn))?;
        let word = asking.told(f, &held)?;
        let column = f.op(Op::U_MOD, uint, &[own, many])?;
        let half = f.module().real(0.5)?;
        let mut pixel = [column, asking.draw(f)?];
        for axis in &mut pixel {
            let twice = f.op(Op::I_ADD, uint, &[*axis, *axis])?;
            let real = f.op(Op::CONVERT_U_TO_F, float, &[twice])?;
            *axis = f.op(Op::F_ADD, float, &[real, half])?;
        }
        let place = in_clip_space(f, (VIEWED, pixel), (half, None))?;
        f.emit(Op::STORE, &[position, place])?;
        let unit = f.module().real(1.0)?;
        f.emit(Op::STORE, &[size, unit])?;
        let shown = f.op(
            Op::COMPOSITE_CONSTRUCT,
            asking.ballot,
            &[word, own, drawn, one],
        )?;
        f.emit(Op::STORE, &[passed, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(
        ExecutionModel::VERTEX,
        main,
        "main",
        &[asking.place, index, position, size, passed],
    )?;
    let vertex = b.finish()?;
    let mut b = Builder::new(Version::OLDEST, 0)?;
    b.capability(Capability::SHADER)?;
    let uint = b.int(32, false)?;
    let v4uint = b.vector(uint, 4)?;
    let passed = flat(&mut b, (input, v4uint), 0)?;
    let written = located(&mut b, (output, v4uint), 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let shown = f.op(Op::LOAD, v4uint, &[passed])?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &[passed, written])?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    Ok([vertex, b.finish()?])
}

/// The words a draw's fragments make together: how many they are, their sum,
/// what is in an odd number of them, and the greatest.
const MADE: u32 = 4;

/// The fragment stage of a draw: what each asked of its subgroup, reading its
/// quads where `quads`, its pixel's number and its draw's; and what its
/// subgroup makes of its pixels' numbers added to what its draw does by the one
/// elected.
fn totalling(quads: bool) -> Result<Admitted, BuildError> {
    let input = StorageClass::INPUT;
    let (mut b, asking) = Asking::stage()?;
    let Asking {
        uint,
        boolean,
        float,
        subgroup,
        ..
    } = asking;
    let v4 = b.vector(float, 4)?;
    let colour = flat(&mut b, (input, v4), 0)?;
    let place = built_in(&mut b, (input, v4), BuiltIn::FRAG_COORD)?;
    let written = located(&mut b, (StorageClass::OUTPUT, asking.ballot), 0)?;
    let helper = if quads {
        let helper = built_in(&mut b, (input, boolean), BuiltIn::HELPER_INVOCATION)?;
        Some(helper)
    } else {
        None
    };
    let (words, word) = words_buffer(&mut b, uint, 0)?;
    let (void, main) = (b.void()?, b.id()?);
    b.define(main, void, &[], |f, _| {
        let lies = f.op(Op::LOAD, v4, &[place])?;
        let mut pixel = [lies; 2];
        for (at, axis) in (0..).zip(&mut pixel) {
            let along = part(f, float, lies, at)?;
            *axis = f.op(Op::CONVERT_F_TO_U, uint, &[along])?;
        }
        let (side, one) = (f.module().uint(SIDE.into())?, f.module().uint(1)?);
        let row = f.op(Op::I_MUL, uint, &[pixel[1], side])?;
        let own = f.op(Op::I_ADD, uint, &[row, pixel[0]])?;
        let own = f.op(Op::I_ADD, uint, &[own, one])?;
        let shade = f.op(Op::LOAD, v4, &[colour])?;
        let red = part(f, float, shade, 0)?;
        let drawn = f.op(Op::CONVERT_F_TO_U, uint, &[red])?;
        let mut held = asking.asked(f, (own, drawn))?;
        if let Some(helper) = helper {
            held.extend(asking.asked_of_quads(f, helper)?);
        }
        let word_of = asking.told(f, &held)?;
        let makes = [
            (Op::GROUP_NON_UNIFORM_I_ADD, one, Op::ATOMIC_I_ADD),
            (Op::GROUP_NON_UNIFORM_I_ADD, own, Op::ATOMIC_I_ADD),
            (Op::GROUP_NON_UNIFORM_BITWISE_XOR, own, Op::ATOMIC_XOR),
            (Op::GROUP_NON_UNIFORM_U_MAX, own, Op::ATOMIC_U_MAX),
        ];
        let mut made = [own; MADE as usize];
        for (into, (fold, of, _)) in made.iter_mut().zip(makes) {
            *into = asking.reduced(f, fold, of)?;
        }
        let elected = f.op(Op::GROUP_NON_UNIFORM_ELECT, boolean, &[subgroup])?;
        let draw = asking.draw(f)?;
        f.if_then(elected, |f| {
            let (many, nought) = (f.module().uint(MADE)?, f.module().uint(0)?);
            let first = f.op(Op::I_MUL, uint, &[draw, many])?;
            for (at, (value, (_, _, adds))) in (0..).zip(made.into_iter().zip(makes)) {
                let at = f.module().uint(at)?;
                let at = f.op(Op::I_ADD, uint, &[first, at])?;
                let of = f.op(Op::ACCESS_CHAIN, word, &[words, nought, at])?;
                let (device, unordered) = (f.module().uint(1)?, f.module().uint(0)?);
                f.op(adds, uint, &[of, device, unordered, value])?;
            }
            Ok(())
        })?;
        let shown = [word_of, own, drawn, one];
        let shown = f.op(Op::COMPOSITE_CONSTRUCT, asking.ballot, &shown)?;
        f.emit(Op::STORE, &[written, shown])?;
        f.emit(Op::RETURN, &[])
    })?;
    let interface: Vec<Id> = [asking.place, colour, place, written]
        .into_iter()
        .chain(helper)
        .collect();
    b.entry_point(ExecutionModel::FRAGMENT, main, "main", &interface)?;
    b.execution_mode(main, ExecutionMode::ORIGIN_UPPER_LEFT, &[])?;
    b.finish()
}

/// The rectangles each draw of a half of the picture covers, from its corner:
/// one of whole quads, many of parts of one, thin ones, and one pixel.
const COVERED: [&[[u8; 4]]; 4] = [
    &[[0, 0, 24, 12]],
    &[
        [25, 1, 1, 1],
        [29, 1, 3, 1],
        [35, 1, 1, 3],
        [25, 5, 3, 3],
        [30, 5, 2, 3],
        [35, 6, 3, 2],
        [26, 9, 4, 1],
        [33, 9, 1, 2],
        [37, 9, 3, 3],
    ],
    &[[1, 13, 38, 1], [1, 15, 1, 4]],
    &[[5, 17, 1, 1]],
];

/// The rows of a half: the first's stage reads its quads, and the second's does
/// not.
const HALF: u16 = SIDE / 2;

/// Each draw of fragments: whether its stage reads its quads, and the rectangles
/// it covers.
pub(super) fn drawn() -> impl Iterator<Item = (bool, Vec<Instance>)> {
    [(true, 0), (false, HALF)]
        .into_iter()
        .flat_map(|(quads, down)| COVERED.iter().map(move |covered| (quads, down, *covered)))
        .zip(0u8..)
        .map(|((quads, down, covered), draw)| {
            let instances = covered.iter().map(|&[x, y, width, height]| Instance {
                rect: [
                    f32::from(x),
                    f32::from(down) + f32::from(y),
                    f32::from(width),
                    f32::from(height),
                ],
                colour: [f32::from(draw), 0.0, 0.0, 1.0],
                depth: 0.5,
            });
            (quads, instances.collect())
        })
}

/// The draws' words as a picture: a texel to each draw, and one left as it was.
const TOTALLED: u16 = 3;

/// The points' picture.
fn points(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let context = work.context;
    let [vertex, fragment] = pointing().map_err(|_| Error::Malformed)?;
    let (vertex, fragment) = (module(context, Ok(vertex))?, module(context, Ok(fragment))?);
    let layout = pushing(work, &[], Stages::VERTEX)?;
    let drawn = work.varied(&Fixed {
        shades: Shades::Both(&vertex, &fragment),
        layout: Some(&layout),
        vertex_buffers: &[],
        ..Fixed::plain(Topology::Points, &[whole(MEASURED)])
    })?;
    work.measured(VERTICES, |drawer| {
        for draw in (0..).take(SHADED.len()) {
            let points = Draw {
                push_constants: &u32::to_le_bytes(draw),
                ..PLAINLY.draw(&drawn, &[])
            };
            drawer.draw(&points, shaded(draw), 0..1)?;
        }
        Ok(())
    })
}

/// The layout of a pipeline of `sets` whose `stages` are pushed their draw's
/// number.
fn pushing(
    work: &Work<'_>,
    sets: &[&tairix_gpu::BindSetLayout],
    stages: Stages,
) -> Result<PipelineLayout, Error> {
    let pushed = PushConstants {
        bytes: PUSHED,
        stages,
    };
    work.context.create_pipeline_layout(sets, pushed)
}

/// The fragments' pictures: what each asked, and what each draw's make.
fn fragments(work: &Work<'_>) -> Result<Vec<Picture>, Error> {
    let context = work.context;
    let set_layout = context.create_bind_set_layout(&[LayoutBinding {
        binding: 0,
        kind: DescriptorType::StorageBuffer,
        count: 1,
        access: Access::READ.with(Access::WRITE),
        stages: Stages::FRAGMENT,
    }])?;
    let layout = pushing(work, &[&set_layout], Stages::FRAGMENT)?;
    let texels = u32::from(TOTALLED) * u32::from(TOTALLED);
    let size = texels * MADE * 4;
    let made = work.holding(&alloc::vec![0; size as usize], BufferUsage::STORAGE)?;
    let resources = [Resource::Buffer {
        buffer: &made.1,
        offset: 0,
        size: size.into(),
    }];
    let set = context.create_bind_set(&set_layout, &in_binding_order(&resources))?;
    let pipeline = |quads| {
        let fragment = module(context, totalling(quads))?;
        work.varied(&Fixed {
            shades: Shades::Own(&fragment),
            layout: Some(&layout),
            ..Fixed::plain(Topology::TriangleStrip, &[whole(MEASURED)])
        })
    };
    let (reading, alone) = (pipeline(true)?, pipeline(false)?);
    let draws: Vec<(bool, Vec<Instance>)> = drawn().collect();
    let instances = work.hold(draws.iter().flat_map(|(_, covered)| covered).copied())?;
    let bound = work.bound(&instances);
    let mut left = work.measured(FRAGMENTS, |drawer| {
        let mut first = 0;
        for (draw, (quads, covered)) in (0u32..).zip(&draws) {
            let past = first + super::small::count(covered);
            let sets = [&set];
            let rectangles = Draw {
                sets: &sets,
                push_constants: &draw.to_le_bytes(),
                ..PLAINLY.draw(if *quads { &reading } else { &alone }, &bound)
            };
            drawer.draw(&rectangles, 0..SQUARE, first..past)?;
            first = past;
        }
        Ok(())
    })?;
    left.push(Picture {
        of: Subject::Named(TOTALS),
        side: TOTALLED,
        samples: 1,
        sample_bytes: MADE * 4,
        bytes: bytes_of(&read_words(&made.0, texels * MADE)?),
    });
    Ok(left)
}

/// What a draw's stages compute together, where the device states they may.
pub(super) fn pictures(work: &Work<'_>, left: &mut Vec<Picture>) -> Result<(), Error> {
    let every = SUBGROUPS.iter().all(|&capability| work.runs(capability));
    if !every || !work.states(MEASURED, asked(1)) {
        return Ok(());
    }
    left.extend(points(work)?);
    if work.offers(Features::FRAGMENT_STORES) {
        left.extend(fragments(work)?);
    }
    Ok(())
}

#[cfg(test)]
#[path = "groups_tests.rs"]
mod tests;
