//! The corpus's subgroup instructions, each over a value every invocation has
//! its own of, in workgroups filling a subgroup, leaving some of one unfilled
//! and spanning several: made by every invocation together and again by some of
//! them round a branch, and a scan and a broadcast by fewer at each turn of a
//! loop.
//!
//! A subgroup is its device's stated width of a workgroup's invocations, in
//! their order, so each answers the word a reference as wide leaves it.

use alloc::vec::Vec;

use tairix_spirv::enumerant::{BuiltIn, Capability, GroupOperation, Scope};
use tairix_spirv::{Arg, BuildError, Function, Id, Op};

use super::{exact, local, member, Family, Held, Io};

/// What a module asking for a subgroup's operations declares, every one.
pub const CAPABILITIES: [Capability; 4] = [
    Capability::GROUP_NON_UNIFORM,
    Capability::GROUP_NON_UNIFORM_VOTE,
    Capability::GROUP_NON_UNIFORM_ARITHMETIC,
    Capability::GROUP_NON_UNIFORM_BALLOT,
];

/// Every one in `groups` workgroups of `invocations`.
const fn grouped(name: &'static str, invocations: u32, groups: u32) -> Family {
    Family::compute(name, &CAPABILITIES, subgroups)
        .across(invocations)
        .over(groups)
}

/// Those filling a subgroup first: a device folding in a lane it never started
/// finds there what one of them left.
pub(super) const FAMILIES: &[Family] = &[
    grouped("the corpus's subgroups in workgroups of 16", 16, 3),
    grouped("the corpus's subgroups in workgroups of 5", 5, 9),
    grouped("the corpus's subgroups in workgroups of 24", 24, 2),
    grouped("the corpus's subgroups in workgroups of 64", 64, 1),
    grouped("the corpus's subgroups in workgroups of 1", 1, 17),
];

/// Invocation `at`'s own word: its bits unlike any other's.
pub(super) const fn own_word(at: u32) -> u32 {
    (at + 1).wrapping_mul(0x9e37_79b9)
}

/// Invocation `at`'s own single to add, or to choose the least or greatest of:
/// of either sign, and of sizes whose sum depends on the order it is made in.
pub(super) const fn own_term(at: u32) -> u32 {
    let sign = at % 3 % 2;
    let exponent = 127 + at * 7 % 23 - 8;
    sign << 31 | exponent << 23 | own_word(at) >> 9
}

/// Invocation `at`'s own single to multiply by: from half to two, so a
/// subgroup's product is neither past what a single holds nor too small.
pub(super) const fn own_factor(at: u32) -> u32 {
    let exponent = 126 + at % 2;
    exponent << 23 | own_word(at) >> 9
}

/// What each invocation has of its own, and the scope of what it asks.
struct Own {
    subgroup: Id,
    invocation: Id,
    word: Id,
    signed: Id,
    term: Id,
    factor: Id,
    truth: Id,
}

impl Own {
    fn read(f: &mut Function<'_>, io: &mut Io) -> Result<Self, BuildError> {
        let kit = io.kit;
        let global = io.built_in(f, (BuiltIn::GLOBAL_INVOCATION_ID, kit.uvec(3)))?;
        let invocation = member(f, global, kit.uint, 0)?;
        let word = io.own(f, own_word, invocation)?;
        let [term, factor] = [
            io.own(f, own_term, invocation)?,
            io.own(f, own_factor, invocation)?,
        ];
        let (sixteen, nought) = (f.module().uint(16)?, f.module().uint(0)?);
        let bit = f.op(Op::BITWISE_AND, kit.uint, &[word, sixteen])?;
        Ok(Self {
            subgroup: f.module().uint(Scope::SUBGROUP.0)?,
            invocation,
            word,
            signed: f.op(Op::BITCAST, kit.int, &[word])?,
            term: f.op(Op::BITCAST, kit.float, &[term])?,
            factor: f.op(Op::BITCAST, kit.float, &[factor])?,
            truth: f.op(Op::I_NOT_EQUAL, kit.boolean, &[bit, nought])?,
        })
    }
}

/// Every subgroup instruction and built-in, over workgroups of the family's
/// size.
fn subgroups(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    let kit = io.kit;
    let own = Own::read(f, io)?;
    told(f, io, own.invocation)?;
    asked(f, io, &own)?;
    let (four, nought) = (f.module().uint(4)?, f.module().uint(0)?);
    let bit = f.op(Op::BITWISE_AND, kit.uint, &[own.word, four])?;
    let some = f.op(Op::I_NOT_EQUAL, kit.boolean, &[bit, nought])?;
    f.if_then(some, |f| asked(f, io, &own))?;
    leaving(f, io, &own)
}

/// Where each invocation lies in its subgroup, and which that is.
fn told(f: &mut Function<'_>, io: &mut Io, invocation: Id) -> Result<(), BuildError> {
    let kit = io.kit;
    let masks = kit.uvec(4);
    for (case, built_in, ty) in [
        (
            "SubgroupLocalInvocationId",
            BuiltIn::SUBGROUP_LOCAL_INVOCATION_ID,
            kit.uint,
        ),
        ("SubgroupSize", BuiltIn::SUBGROUP_SIZE, kit.uint),
        ("SubgroupId", BuiltIn::SUBGROUP_ID, kit.uint),
        ("NumSubgroups", BuiltIn::NUM_SUBGROUPS, kit.uint),
        ("SubgroupEqMask", BuiltIn::SUBGROUP_EQ_MASK, masks),
        ("SubgroupGeMask", BuiltIn::SUBGROUP_GE_MASK, masks),
        ("SubgroupGtMask", BuiltIn::SUBGROUP_GT_MASK, masks),
        ("SubgroupLeMask", BuiltIn::SUBGROUP_LE_MASK, masks),
        ("SubgroupLtMask", BuiltIn::SUBGROUP_LT_MASK, masks),
    ] {
        let value = io.built_in(f, (built_in, ty))?;
        io.out_lanes(f, exact(case), (value, ty), invocation)?;
    }
    Ok(())
}

/// Every instruction once, asked by the invocations running it.
fn asked(f: &mut Function<'_>, io: &mut Io, own: &Own) -> Result<(), BuildError> {
    let kit = io.kit;
    let elected = f.op(Op::GROUP_NON_UNIFORM_ELECT, kit.boolean, &[own.subgroup])?;
    let elect = exact("GroupNonUniformElect");
    io.out_lanes(f, elect, (elected, kit.boolean), own.invocation)?;
    votes(f, io, own)?;
    broadcasts(f, io, own)?;
    let cast = f.op(
        Op::GROUP_NON_UNIFORM_BALLOT,
        kit.uvec(4),
        &[own.subgroup, own.truth],
    )?;
    let ballot = exact("GroupNonUniformBallot");
    io.out_lanes(f, ballot, (cast, kit.uvec(4)), own.invocation)?;
    // One of every lane's votes, and one of each lane's own.
    let turned = f.op(Op::NOT, kit.uint, &[own.word])?;
    let words = [own.word, turned, own.word, turned];
    let apart = f.op(Op::COMPOSITE_CONSTRUCT, kit.uvec(4), &words)?;
    for ballot in [cast, apart] {
        read(f, io, own, ballot)?;
    }
    folds(f, io, own, elected)
}

/// What a subgroup holds of each lane's truth, and whether every lane's value
/// is alike.
fn votes(f: &mut Function<'_>, io: &mut Io, own: &Own) -> Result<(), BuildError> {
    let kit = io.kit;
    let (yes, no) = (io.boolean(f, true)?, io.boolean(f, false)?);
    for (case, code) in [
        ("GroupNonUniformAll", Op::GROUP_NON_UNIFORM_ALL),
        ("GroupNonUniformAny", Op::GROUP_NON_UNIFORM_ANY),
    ] {
        for of in [own.truth, yes, no] {
            let held = f.op(code, kit.boolean, &[own.subgroup, of])?;
            io.out_lanes(f, exact(case), (held, kit.boolean), own.invocation)?;
        }
    }
    let shared = io.word(f, 0x1234_5678)?;
    let pair = kit.uvec(2);
    let alike = f.op(Op::COMPOSITE_CONSTRUCT, pair, &[shared, shared])?;
    let unlike = f.op(Op::COMPOSITE_CONSTRUCT, pair, &[shared, own.word])?;
    // Noughts of either sign, which compare alike.
    let nought = io.own(f, |at| (at % 2) << 31, own.invocation)?;
    let nought = f.op(Op::BITCAST, kit.float, &[nought])?;
    for of in [shared, own.word, alike, unlike, own.truth, nought, own.term] {
        let same = f.op(
            Op::GROUP_NON_UNIFORM_ALL_EQUAL,
            kit.boolean,
            &[own.subgroup, of],
        )?;
        let case = exact("GroupNonUniformAllEqual");
        io.out_lanes(f, case, (same, kit.boolean), own.invocation)?;
    }
    Ok(())
}

/// The lanes a broadcast names: some run, some do not, and some are past the
/// narrower subgroups.
const NAMED: [u32; 5] = [0, 3, 7, 15, 16];

/// A lane's value in every other: one named, and the first.
fn broadcasts(f: &mut Function<'_>, io: &mut Io, own: &Own) -> Result<(), BuildError> {
    let kit = io.kit;
    let several = f.op(
        Op::COMPOSITE_CONSTRUCT,
        kit.uvec(3),
        &[own.word, own.invocation, own.word],
    )?;
    for (value, ty) in [(own.word, kit.uint), (several, kit.uvec(3))] {
        for named in NAMED {
            let lane = f.module().uint(named)?;
            let given = f.op(
                Op::GROUP_NON_UNIFORM_BROADCAST,
                ty,
                &[own.subgroup, value, lane],
            )?;
            let case = exact("GroupNonUniformBroadcast");
            io.out_lanes(f, case, (given, ty), own.invocation)?;
        }
        let given = f.op(
            Op::GROUP_NON_UNIFORM_BROADCAST_FIRST,
            ty,
            &[own.subgroup, value],
        )?;
        let case = exact("GroupNonUniformBroadcastFirst");
        io.out_lanes(f, case, (given, ty), own.invocation)?;
    }
    Ok(())
}

/// Every reading of `ballot`.
fn read(f: &mut Function<'_>, io: &mut Io, own: &Own, ballot: Id) -> Result<(), BuildError> {
    let kit = io.kit;
    let (subgroup, invocation) = (own.subgroup, own.invocation);
    let ours = f.op(
        Op::GROUP_NON_UNIFORM_INVERSE_BALLOT,
        kit.boolean,
        &[subgroup, ballot],
    )?;
    let case = exact("GroupNonUniformInverseBallot");
    io.out_lanes(f, case, (ours, kit.boolean), invocation)?;
    // A bit each names of its own, some past the subgroup's.
    let last = f.module().uint(127)?;
    let named = f.op(Op::BITWISE_AND, kit.uint, &[own.word, last])?;
    for at in [io.word(f, 5)?, named] {
        let bit = f.op(
            Op::GROUP_NON_UNIFORM_BALLOT_BIT_EXTRACT,
            kit.boolean,
            &[subgroup, ballot, at],
        )?;
        let case = exact("GroupNonUniformBallotBitExtract");
        io.out_lanes(f, case, (bit, kit.boolean), invocation)?;
    }
    for scan in SCANS {
        let counted = f.op_args(
            Op::GROUP_NON_UNIFORM_BALLOT_BIT_COUNT,
            kit.uint,
            &[Arg::Id(subgroup), Arg::Word(scan.0), Arg::Id(ballot)],
        )?;
        let case = exact("GroupNonUniformBallotBitCount");
        io.out_lanes(f, case, (counted, kit.uint), invocation)?;
    }
    for (case, code) in [
        (
            "GroupNonUniformBallotFindLSB",
            Op::GROUP_NON_UNIFORM_BALLOT_FIND_LSB,
        ),
        (
            "GroupNonUniformBallotFindMSB",
            Op::GROUP_NON_UNIFORM_BALLOT_FIND_MSB,
        ),
    ] {
        let found = f.op(code, kit.uint, &[subgroup, ballot])?;
        io.out_lanes(f, exact(case), (found, kit.uint), invocation)?;
    }
    Ok(())
}

/// What a fold folds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Over {
    Word,
    Signed,
    Term,
    Factor,
    Truth,
}

/// The folds, and what each folds.
const FOLDS: [(&str, Op, Over); 16] = [
    (
        "GroupNonUniformIAdd",
        Op::GROUP_NON_UNIFORM_I_ADD,
        Over::Word,
    ),
    (
        "GroupNonUniformIMul",
        Op::GROUP_NON_UNIFORM_I_MUL,
        Over::Word,
    ),
    (
        "GroupNonUniformSMin",
        Op::GROUP_NON_UNIFORM_S_MIN,
        Over::Signed,
    ),
    (
        "GroupNonUniformSMax",
        Op::GROUP_NON_UNIFORM_S_MAX,
        Over::Signed,
    ),
    (
        "GroupNonUniformUMin",
        Op::GROUP_NON_UNIFORM_U_MIN,
        Over::Word,
    ),
    (
        "GroupNonUniformUMax",
        Op::GROUP_NON_UNIFORM_U_MAX,
        Over::Word,
    ),
    (
        "GroupNonUniformBitwiseAnd",
        Op::GROUP_NON_UNIFORM_BITWISE_AND,
        Over::Word,
    ),
    (
        "GroupNonUniformBitwiseOr",
        Op::GROUP_NON_UNIFORM_BITWISE_OR,
        Over::Word,
    ),
    (
        "GroupNonUniformBitwiseXor",
        Op::GROUP_NON_UNIFORM_BITWISE_XOR,
        Over::Word,
    ),
    (
        "GroupNonUniformFAdd",
        Op::GROUP_NON_UNIFORM_F_ADD,
        Over::Term,
    ),
    (
        "GroupNonUniformFMul",
        Op::GROUP_NON_UNIFORM_F_MUL,
        Over::Factor,
    ),
    (
        "GroupNonUniformFMin",
        Op::GROUP_NON_UNIFORM_F_MIN,
        Over::Term,
    ),
    (
        "GroupNonUniformFMax",
        Op::GROUP_NON_UNIFORM_F_MAX,
        Over::Term,
    ),
    (
        "GroupNonUniformLogicalAnd",
        Op::GROUP_NON_UNIFORM_LOGICAL_AND,
        Over::Truth,
    ),
    (
        "GroupNonUniformLogicalOr",
        Op::GROUP_NON_UNIFORM_LOGICAL_OR,
        Over::Truth,
    ),
    (
        "GroupNonUniformLogicalXor",
        Op::GROUP_NON_UNIFORM_LOGICAL_XOR,
        Over::Truth,
    ),
];

/// Every lane's fold, and each lane's of those up to it and of those before it.
const SCANS: [GroupOperation; 3] = [
    GroupOperation::REDUCE,
    GroupOperation::INCLUSIVE_SCAN,
    GroupOperation::EXCLUSIVE_SCAN,
];

/// Every fold and scan of one value a lane, and of several a lane those that
/// add, multiply, choose and hold.
fn folds(f: &mut Function<'_>, io: &mut Io, own: &Own, elected: Id) -> Result<(), BuildError> {
    let kit = io.kit;
    for (case, code, over) in FOLDS {
        let value = match over {
            Over::Word => (own.word, kit.uint),
            Over::Signed => (own.signed, kit.int),
            Over::Term => (own.term, kit.float),
            Over::Factor => (own.factor, kit.float),
            Over::Truth => (own.truth, kit.boolean),
        };
        fold(f, io, own, ((case, code), value, elected))?;
        let several = match code {
            Op::GROUP_NON_UNIFORM_I_ADD => Some((kit.uvec(4), 4)),
            Op::GROUP_NON_UNIFORM_S_MAX => Some((kit.ivec(2), 2)),
            Op::GROUP_NON_UNIFORM_F_ADD | Op::GROUP_NON_UNIFORM_F_MIN => Some((kit.vec(3), 3)),
            Op::GROUP_NON_UNIFORM_LOGICAL_OR => Some((kit.bvec(4), 4)),
            _ => None,
        };
        if let Some((ty, count)) = several {
            let parts = parted(f, (value, over, count))?;
            let several = f.op(Op::COMPOSITE_CONSTRUCT, ty, &parts)?;
            fold(f, io, own, ((case, code), (several, ty), elected))?;
        }
    }
    Ok(())
}

/// What turns one part of a vector into the next.
const TURNED: u32 = 0x0101_4821;

/// `count` values unlike one another made of `value`.
fn parted(
    f: &mut Function<'_>,
    ((value, ty), over, count): ((Id, Id), Over, usize),
) -> Result<Vec<Id>, BuildError> {
    let mut parts = Vec::new();
    let mut last = value;
    for at in 0..count {
        if at > 0 {
            let (code, by) = match over {
                Over::Word => (Op::BITWISE_XOR, Some(f.module().uint(TURNED)?)),
                Over::Signed => {
                    let by = f.module().sint(TURNED.cast_signed())?;
                    (Op::BITWISE_XOR, Some(by))
                }
                Over::Term | Over::Factor => (Op::F_NEGATE, None),
                Over::Truth => (Op::LOGICAL_NOT, None),
            };
            let operands: Vec<Id> = core::iter::once(last).chain(by).collect();
            last = f.op(code, ty, &operands)?;
        }
        parts.push(last);
    }
    Ok(parts)
}

/// One fold every way, its answer each lane's own. The first lane's scan of
/// those before it is the fold's identity: an infinity for a minimum or a
/// maximum, so that lane answers its own value instead.
fn fold(
    f: &mut Function<'_>,
    io: &mut Io,
    own: &Own,
    ((case, code), (value, ty), elected): ((&'static str, Op), (Id, Id), Id),
) -> Result<(), BuildError> {
    let kit = io.kit;
    let real = ty == kit.float || ty == kit.vec(3);
    // Which nought a sum is, a device may choose.
    let held = if real { Held::Ulps(0) } else { Held::Exact };
    let unbounded = code == Op::GROUP_NON_UNIFORM_F_MIN || code == Op::GROUP_NON_UNIFORM_F_MAX;
    for scan in SCANS {
        let mut answer = f.op_args(
            code,
            ty,
            &[Arg::Id(own.subgroup), Arg::Word(scan.0), Arg::Id(value)],
        )?;
        if unbounded && scan == GroupOperation::EXCLUSIVE_SCAN {
            let first = if ty == kit.float {
                elected
            } else {
                f.op(Op::COMPOSITE_CONSTRUCT, kit.bvec(3), &[elected; 3])?
            };
            answer = f.op(Op::SELECT, ty, &[first, value, answer])?;
        }
        io.out_lanes(f, (case, held), (answer, ty), own.invocation)?;
    }
    Ok(())
}

/// Folds in a loop each lane leaves after one to four turns, summed over them.
fn leaving(f: &mut Function<'_>, io: &mut Io, own: &Own) -> Result<(), BuildError> {
    let kit = io.kit;
    let (turn, total) = (local(f, kit.uint)?, local(f, kit.uint)?);
    let (nought, one, three) = (
        f.module().uint(0)?,
        f.module().uint(1)?,
        f.module().uint(3)?,
    );
    let last = f.op(Op::BITWISE_AND, kit.uint, &[own.word, three])?;
    f.emit(Op::STORE, &[turn, nought])?;
    f.emit(Op::STORE, &[total, nought])?;
    f.while_loop(
        |f| {
            let at = f.op(Op::LOAD, kit.uint, &[turn])?;
            f.op(Op::U_LESS_THAN_EQUAL, kit.boolean, &[at, last])
        },
        |f| {
            let sum = f.op_args(
                Op::GROUP_NON_UNIFORM_I_ADD,
                kit.uint,
                &[
                    Arg::Id(own.subgroup),
                    Arg::Word(GroupOperation::INCLUSIVE_SCAN.0),
                    Arg::Id(own.word),
                ],
            )?;
            let first = f.op(
                Op::GROUP_NON_UNIFORM_BROADCAST_FIRST,
                kit.uint,
                &[own.subgroup, own.word],
            )?;
            let mixed = f.op(Op::BITWISE_XOR, kit.uint, &[sum, first])?;
            let (held, times) = (f.op(Op::LOAD, kit.uint, &[total])?, f.module().uint(31)?);
            let held = f.op(Op::I_MUL, kit.uint, &[held, times])?;
            let held = f.op(Op::I_ADD, kit.uint, &[held, mixed])?;
            f.emit(Op::STORE, &[total, held])
        },
        |f| {
            let at = f.op(Op::LOAD, kit.uint, &[turn])?;
            let next = f.op(Op::I_ADD, kit.uint, &[at, one])?;
            f.emit(Op::STORE, &[turn, next])
        },
    )?;
    let left = f.op(Op::LOAD, kit.uint, &[total])?;
    let case = exact("GroupNonUniformIAdd");
    io.out_lanes(f, case, (left, kit.uint), own.invocation)
}

#[cfg(test)]
#[path = "groups_tests.rs"]
mod tests;
