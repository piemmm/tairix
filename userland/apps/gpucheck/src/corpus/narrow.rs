//! The corpus's narrow widths: arithmetic over 16-bit integers and over
//! halves, the conversions between them and words, and 16-bit values a kernel
//! reads and writes in its buffer, and is given in a uniform buffer and by push
//! constants.
//!
//! Each is computed four at once. An integer is read from the low half of a
//! word whose high half is noise, so one a device leaves there shows; and each
//! answer is widened before it is written. A half is given as its bits, so
//! nothing depends on how a device rounds, but where a conversion says how.

use alloc::vec;
use alloc::vec::Vec;

use tairix_gpu::{BufferUsage, ContextDesc, Device, Error, QueueCapabilities, Resource};
use tairix_spirv::enumerant::{Capability, Decoration, FPRoundingMode, StorageClass};
use tairix_spirv::{Admitted, Arg, BuildError, Builder, Function, GlslStd450, Id, Op};
use tairix_util::mathf::to_half;

use super::{
    folded, laid, local, member, through_buffer, Before, Dispatched, Family, Held, Io, Kit, CROWD,
};
use crate::{buffer, bytes_of, family, near};

pub(super) const FAMILIES: &[Family] = &[
    Family::compute(
        "the corpus's narrow integers",
        &[Capability::INT16],
        integers,
    ),
    Family::compute(
        "the corpus's narrow integers at their edges",
        &[Capability::INT16],
        edges,
    ),
    Family::compute("the corpus's halves", &[Capability::FLOAT16], halves),
    Family::compute(
        "the corpus's halves where they lie",
        &[Capability::FLOAT16],
        lying,
    ),
    Family::compute(
        "the corpus's halves held at once",
        &[Capability::INT16, Capability::FLOAT16],
        crowded,
    ),
    Family::compute(
        "the corpus's functions of halves",
        &[Capability::FLOAT16],
        functions,
    ),
    Family::compute(
        "the corpus's narrow conversions",
        &[Capability::INT16, Capability::FLOAT16],
        conversions,
    ),
    Family::compute(
        "the corpus's narrow memory",
        &[Capability::STORAGE_BUFFER16_BIT_ACCESS],
        memory,
    )
    .beginning(Before {
        ty: stored,
        words: &STORED,
    }),
    Family::compute(
        "the corpus's narrow uniforms",
        &[Capability::UNIFORM_AND_STORAGE_BUFFER16_BIT_ACCESS],
        |f, io| given(f, io, Given::Uniform),
    )
    .given(Given::Uniform),
    Family::compute(
        "the corpus's narrow push constants",
        &[Capability::STORAGE_PUSH_CONSTANT16],
        |f, io| given(f, io, Given::Pushed),
    )
    .given(Given::Pushed),
];

/// How a half's answer is held: within so many of its units in the last place,
/// each a single's times this.
const HALF_UNIT: u32 = 1 << 13;

/// Within `units` of a half's in the last place.
const fn units(units: u32) -> Held {
    Held::Ulps(units * HALF_UNIT)
}

/// A kind of number 16 bits wide.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Narrow {
    Unsigned,
    Signed,
    Half,
}

impl Narrow {
    fn one(self, b: &mut Builder) -> Result<Id, BuildError> {
        match self {
            Self::Unsigned => b.int(16, false),
            Self::Signed => b.int(16, true),
            Self::Half => b.float(16),
        }
    }

    /// The vector of `count` of them; one, for a count of one.
    fn vector(self, b: &mut Builder, count: u32) -> Result<Id, BuildError> {
        let one = self.one(b)?;
        if count == 1 {
            Ok(one)
        } else {
            b.vector(one, count)
        }
    }

    /// What converts `count` of them to 32 bits and back, and what they then
    /// are.
    const fn widened(self, kit: &Kit, count: u32) -> (Op, Id) {
        let (op, one, vector) = match self {
            Self::Unsigned => (Op::U_CONVERT, kit.uint, kit.uvec(count as usize)),
            Self::Signed => (Op::S_CONVERT, kit.int, kit.ivec(count as usize)),
            Self::Half => (Op::F_CONVERT, kit.float, kit.vec(count as usize)),
        };
        (op, if count == 1 { one } else { vector })
    }
}

/// Write `value`, `count` numbers of `kind`, as `case`'s answer.
fn out(
    f: &mut Function<'_>,
    io: &mut Io,
    (case, held): (&'static str, Held),
    (value, kind, count): (Id, Narrow, u32),
) -> Result<(), BuildError> {
    let (widen, ty) = kind.widened(&io.kit, count);
    let wide = f.op(widen, ty, &[value])?;
    io.out(f, (case, held), (wide, ty))
}

/// What the word an integer is read from holds past it.
const NOISE: u32 = 0xa5c3_0000;

/// Four 16-bit integers of `kind`, each the low half of one of `values`.
fn read(
    f: &mut Function<'_>,
    io: &mut Io,
    kind: Narrow,
    values: [i32; 4],
) -> Result<Id, BuildError> {
    let words = io.uints(
        f,
        &values.map(|value| NOISE | value.cast_unsigned() & 0xffff),
    )?;
    let ty = kind.vector(f.module(), 4)?;
    let (narrows, _) = kind.widened(&io.kit, 4);
    f.op(narrows, ty, &[words])
}

/// The words holding the halves nearest `values`, two each.
fn packed(values: [f32; 4]) -> [u32; 2] {
    let [first, second, third, fourth] = values.map(|value| u32::from(to_half(value)));
    [first | second << 16, third | fourth << 16]
}

/// Four halves, those nearest `values`.
fn read_halves(f: &mut Function<'_>, io: &mut Io, values: [f32; 4]) -> Result<Id, BuildError> {
    let words = io.uints(f, &packed(values))?;
    let ty = Narrow::Half.vector(f.module(), 4)?;
    f.op(Op::BITCAST, ty, &[words])
}

/// The singles those halves are, their words unpacked.
fn read_unpacked(f: &mut Function<'_>, io: &mut Io, values: [f32; 4]) -> Result<Id, BuildError> {
    let pair = io.kit.vec(2);
    let mut pairs = [pair; 2];
    for (slot, word) in pairs.iter_mut().zip(packed(values)) {
        let word = io.word(f, word)?;
        *slot = f.glsl(GlslStd450::UNPACK_HALF2X16, pair, &[word])?;
    }
    f.op(Op::COMPOSITE_CONSTRUCT, io.kit.vec(4), &pairs)
}

/// One instruction over four at once: its case, how its answer is held, its op,
/// what it answers, and its operands.
type Row<'a> = (&'static str, Held, Op, Narrow, &'a [Id]);

/// Each of `rows`, written in turn.
fn rows(f: &mut Function<'_>, io: &mut Io, rows: &[Row<'_>]) -> Result<(), BuildError> {
    for &(case, held, op, kind, operands) in rows {
        let ty = kind.vector(f.module(), 4)?;
        let value = f.op(op, ty, operands)?;
        out(f, io, (case, held), (value, kind, 4))?;
    }
    Ok(())
}

/// Each of `cases`, a comparison of the same two, written in turn.
fn compared(
    f: &mut Function<'_>,
    io: &mut Io,
    cases: &[(&'static str, Op)],
    both: &[Id],
) -> Result<(), BuildError> {
    let ty = io.kit.bvec(4);
    for &(case, op) in cases {
        let value = f.op(op, ty, both)?;
        io.out(f, (case, Held::Exact), (value, ty))?;
    }
    Ok(())
}

/// One `GLSL.std.450` instruction over four at once, as [`Row`].
type GlslRow<'a> = (&'static str, Held, GlslStd450, Narrow, &'a [Id]);

/// Each of `rows`, written in turn.
fn glsl(f: &mut Function<'_>, io: &mut Io, rows: &[GlslRow<'_>]) -> Result<(), BuildError> {
    for &(case, held, inst, kind, operands) in rows {
        let ty = kind.vector(f.module(), 4)?;
        let value = f.glsl(inst, ty, operands)?;
        out(f, io, (case, held), (value, kind, 4))?;
    }
    Ok(())
}

/// Two of each, whose sums, products and shifts pass 16 bits and whose signs
/// are each way round.
const PAIRS: [[[i32; 4]; 2]; 2] = [
    [
        [0x9abc, 0xffff, 0x8001, 0x1234],
        [0x0007, 0xffff, 0x7fff, 0x0100],
    ],
    [
        [0x7fff, 0x0000, 0x00ff, 0xc350],
        [0x0003, 0x0009, 0x8000, 0x0141],
    ],
];

/// What each shifts by.
const SHIFTS: [u32; 4] = [5, 1, 15, 8];

/// Integer arithmetic, shifts and comparisons, and the integer `GLSL.std.450`
/// instructions.
fn integers(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    use Narrow::{Signed, Unsigned};
    for [left, right] in PAIRS {
        let both = [read(f, io, Unsigned, left)?, read(f, io, Unsigned, right)?];
        let signs = [read(f, io, Signed, left)?, read(f, io, Signed, right)?];
        calculated(f, io, (both, signs))?;
        extended(f, io, (both, signs))?;
        ordered(f, io, (both, signs))?;
    }
    clamped(f, io)
}

/// Arithmetic of two unsigned and two signed, and each shifted.
fn calculated(
    f: &mut Function<'_>,
    io: &mut Io,
    (both, signs): ([Id; 2], [Id; 2]),
) -> Result<(), BuildError> {
    use Narrow::{Signed, Unsigned};
    let exact = Held::Exact;
    let counts = io.uints(f, &SHIFTS)?;
    let short = read(f, io, Unsigned, SHIFTS.map(u32::cast_signed))?;
    let (left, right, signed) = ([both[0], counts], [both[0], short], [signs[0], short]);
    rows(
        f,
        io,
        &[
            ("IAdd", exact, Op::I_ADD, Unsigned, &both),
            ("ISub", exact, Op::I_SUB, Unsigned, &both),
            ("IMul", exact, Op::I_MUL, Unsigned, &both),
            ("UDiv", exact, Op::U_DIV, Unsigned, &both),
            ("UMod", exact, Op::U_MOD, Unsigned, &both),
            ("SDiv", exact, Op::S_DIV, Signed, &signs),
            ("SRem", exact, Op::S_REM, Signed, &signs),
            ("SMod", exact, Op::S_MOD, Signed, &signs),
            ("SNegate", exact, Op::S_NEGATE, Signed, &signs[..1]),
            ("Not", exact, Op::NOT, Unsigned, &both[..1]),
            ("BitwiseOr", exact, Op::BITWISE_OR, Unsigned, &both),
            ("BitwiseXor", exact, Op::BITWISE_XOR, Signed, &signs),
            ("BitwiseAnd", exact, Op::BITWISE_AND, Unsigned, &both),
            (
                "ShiftLeftLogical",
                exact,
                Op::SHIFT_LEFT_LOGICAL,
                Unsigned,
                &left,
            ),
            (
                "ShiftRightLogical",
                exact,
                Op::SHIFT_RIGHT_LOGICAL,
                Unsigned,
                &right,
            ),
            (
                "ShiftRightArithmetic",
                exact,
                Op::SHIFT_RIGHT_ARITHMETIC,
                Signed,
                &signed,
            ),
        ],
    )?;
    glsl(
        f,
        io,
        &[
            ("SAbs", exact, GlslStd450::S_ABS, Signed, &signs[..1]),
            ("SSign", exact, GlslStd450::S_SIGN, Signed, &signs[..1]),
        ],
    )
}

/// Words whose squares take every byte of them.
const SQUARED: [u32; 4] = [0x89ab_cdef, 0xffff_fff1, 0x7654_3211, 0x0102_0305];

/// The operations of two results, each just after the squares of words, of
/// which it holds nothing.
fn extended(
    f: &mut Function<'_>,
    io: &mut Io,
    (both, signs): ([Id; 2], [Id; 2]),
) -> Result<(), BuildError> {
    use Narrow::{Signed, Unsigned};
    let wide = io.kit.uvec(4);
    let words = io.uints(f, &SQUARED)?;
    for (case, op, kind, of) in [
        ("IAddCarry", Op::I_ADD_CARRY, Unsigned, both),
        ("ISubBorrow", Op::I_SUB_BORROW, Unsigned, both),
        ("UMulExtended", Op::U_MUL_EXTENDED, Unsigned, both),
        ("SMulExtended", Op::S_MUL_EXTENDED, Signed, signs),
    ] {
        let four = kind.vector(f.module(), 4)?;
        let pair = f.module().structure(&[four, four])?;
        let squares = f.op(Op::I_MUL, wide, &[words, words])?;
        let answered = f.op(op, pair, &of)?;
        for index in 0..2 {
            let part = member(f, answered, four, index)?;
            out(f, io, (case, Held::Exact), (part, kind, 4))?;
        }
        io.out(f, ("IMul of words", Held::Exact), (squares, wide))?;
    }
    Ok(())
}

/// Two unsigned and two signed compared, and one of them chosen.
fn ordered(
    f: &mut Function<'_>,
    io: &mut Io,
    (both, signs): ([Id; 2], [Id; 2]),
) -> Result<(), BuildError> {
    use Narrow::{Signed, Unsigned};
    let exact = Held::Exact;
    compared(
        f,
        io,
        &[
            ("IEqual", Op::I_EQUAL),
            ("INotEqual", Op::I_NOT_EQUAL),
            ("UGreaterThan", Op::U_GREATER_THAN),
            ("UGreaterThanEqual", Op::U_GREATER_THAN_EQUAL),
            ("ULessThan", Op::U_LESS_THAN),
            ("ULessThanEqual", Op::U_LESS_THAN_EQUAL),
        ],
        &both,
    )?;
    compared(
        f,
        io,
        &[
            ("SGreaterThan", Op::S_GREATER_THAN),
            ("SGreaterThanEqual", Op::S_GREATER_THAN_EQUAL),
            ("SLessThan", Op::S_LESS_THAN),
            ("SLessThanEqual", Op::S_LESS_THAN_EQUAL),
        ],
        &signs,
    )?;
    let less = f.op(Op::S_LESS_THAN, io.kit.bvec(4), &signs)?;
    let of = [less, both[0], both[1]];
    rows(f, io, &[("Select", exact, Op::SELECT, Unsigned, &of)])?;
    glsl(
        f,
        io,
        &[
            ("UMin", exact, GlslStd450::U_MIN, Unsigned, &both),
            ("UMax", exact, GlslStd450::U_MAX, Unsigned, &both),
            ("SMin", exact, GlslStd450::S_MIN, Signed, &signs),
            ("SMax", exact, GlslStd450::S_MAX, Signed, &signs),
        ],
    )
}

/// The bounds the first of [`PAIRS`] are held within, unsigned and signed.
const WITHIN: [[i32; 2]; 2] = [[0x0100, 0x9000], [-256, 256]];

/// Four held within bounds, unsigned and signed.
fn clamped(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    for (case, inst, kind, [least, most]) in [
        ("UClamp", GlslStd450::U_CLAMP, Narrow::Unsigned, WITHIN[0]),
        ("SClamp", GlslStd450::S_CLAMP, Narrow::Signed, WITHIN[1]),
    ] {
        let of = [
            read(f, io, kind, PAIRS[0][0])?,
            read(f, io, kind, [least; 4])?,
            read(f, io, kind, [most; 4])?,
        ];
        glsl(f, io, &[(case, Held::Exact, inst, kind, &of)])?;
    }
    Ok(())
}

/// What the seam answers and SPIR-V, or Vulkan's environment for it, does not: a
/// division by nought or whose quotient overflows, remainders of negatives, and
/// a shift by its width or more.
fn edges(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    use Narrow::{Signed, Unsigned};
    const LEAST: i32 = i16::MIN as i32;
    let exact = Held::Exact;
    let edge = [
        read(f, io, Signed, [LEAST, 7, -7, LEAST])?,
        read(f, io, Signed, [-1, 0, 3, 0])?,
    ];
    let signs = [
        read(f, io, Signed, [7, -7, 7, -1])?,
        read(f, io, Signed, [-3, -3, -300, 2])?,
    ];
    let by_nought = [
        read(f, io, Unsigned, [0x9abc, 0, 1, 0xffff])?,
        read(f, io, Unsigned, [0; 4])?,
    ];
    let moved = [
        read(f, io, Unsigned, [1, 0x8000, 0xffff, 0x9235])?,
        read(f, io, Unsigned, [16, 17, 0xffff, 15])?,
    ];
    let filled = [
        read(f, io, Signed, [-1, LEAST, 5, -64])?,
        io.uints(f, &[16, 33, u32::MAX, 15])?,
    ];
    rows(
        f,
        io,
        &[
            ("UDiv by nought", exact, Op::U_DIV, Unsigned, &by_nought),
            ("UMod by nought", exact, Op::U_MOD, Unsigned, &by_nought),
            ("SDiv at its edges", exact, Op::S_DIV, Signed, &edge),
            ("SRem at its edges", exact, Op::S_REM, Signed, &edge),
            ("SMod at its edges", exact, Op::S_MOD, Signed, &edge),
            ("SRem of each sign", exact, Op::S_REM, Signed, &signs),
            ("SMod of each sign", exact, Op::S_MOD, Signed, &signs),
            (
                "ShiftLeftLogical past its width",
                exact,
                Op::SHIFT_LEFT_LOGICAL,
                Unsigned,
                &moved,
            ),
            (
                "ShiftRightLogical past its width",
                exact,
                Op::SHIFT_RIGHT_LOGICAL,
                Unsigned,
                &moved,
            ),
            (
                "ShiftRightArithmetic past its width",
                exact,
                Op::SHIFT_RIGHT_ARITHMETIC,
                Signed,
                &filled,
            ),
        ],
    )
}

/// Halves whose sums, differences and products are halves themselves.
const WHOLE: [[f32; 4]; 2] = [[1.75, -1024.0, 0.015_625, 100.5], [-0.375, 3.0, 5.0, -0.5]];

/// Halves whose sums, differences and products are none.
const PARTED: [[f32; 4]; 2] = [
    [1.999_023_4, 0.333_251_95, -7.890_625, 1023.5],
    [1.000_976_6, 3.142_578_1, 0.100_036_62, 0.800_292_97],
];

/// Halves any two of which add, subtract and multiply to a half: two to each
/// word of either vector.
const LYING: [[f32; 4]; 2] = [[1.75, -2.5, 0.5, 6.0], [0.25, 3.0, -1.5, 2.0]];

/// Halves of no word given.
const BESIDE: [f32; 4] = [1.5, -0.25, 8.0, 3.0];

/// `picks` of `first`'s and `second`'s components, a vector of `ty`.
fn picked(
    f: &mut Function<'_>,
    ty: Id,
    (first, second): (Id, Id),
    picks: &[u32],
) -> Result<Id, BuildError> {
    let mut args = vec![Arg::Id(first), Arg::Id(second)];
    args.extend(picks.iter().map(|&pick| Arg::Word(pick)));
    f.op_args(Op::VECTOR_SHUFFLE, ty, &args)
}

/// The sums, differences and products of `left` and `right`, vectors of `ty`
/// whose components lie two to a word: of each and its own, of each and the
/// other half of its own's word, and of `left` and `beside` either way round.
fn joined(
    f: &mut Function<'_>,
    ty: Id,
    [left, right]: [Id; 2],
    beside: Id,
) -> Result<Vec<(&'static str, Id)>, BuildError> {
    let across = picked(f, ty, (right, right), &[1, 0, 3, 2])?;
    let mut made = Vec::new();
    for (case, op) in [
        ("FAdd", Op::F_ADD),
        ("FSub", Op::F_SUB),
        ("FMul", Op::F_MUL),
    ] {
        for of in [
            [left, right],
            [left, across],
            [left, beside],
            [beside, left],
        ] {
            made.push((case, f.op(op, ty, &of)?));
        }
    }
    Ok(made)
}

/// Halves computed with from either half of the word holding them, beside
/// another so held and beside one that is not: as halves, as the singles a word
/// unpacks to, and packed two to a word again.
fn lying(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    let (exact, kit) = (Held::Exact, io.kit);
    let half = Narrow::Half.one(f.module())?;
    let four = Narrow::Half.vector(f.module(), 4)?;
    let one = f.module().constant(half, to_half(1.0).into())?;
    let ones = f.module().constant_composite(four, &[one; 4])?;
    let halves = [read_halves(f, io, LYING[0])?, read_halves(f, io, LYING[1])?];
    for (case, made) in joined(f, four, halves, ones)? {
        out(f, io, (case, exact), (made, Narrow::Half, 4))?;
    }
    let singles = [
        read_unpacked(f, io, LYING[0])?,
        read_unpacked(f, io, LYING[1])?,
    ];
    let beside = io.floats(f, &BESIDE)?;
    for (case, made) in joined(f, kit.vec(4), singles, beside)? {
        io.out(f, (case, exact), (made, kit.vec(4)))?;
    }
    for picks in REPACKED {
        let two = picked(f, kit.vec(2), (singles[0], beside), &picks)?;
        let word = f.glsl(GlslStd450::PACK_HALF2X16, kit.uint, &[two])?;
        io.out(f, ("PackHalf2x16", exact), (word, kit.uint))?;
    }
    Ok(())
}

/// Which two of [`LYING`]'s first four and of [`BESIDE`] each word is packed
/// from.
const REPACKED: [[u32; 2]; 6] = [[1, 2], [0, 3], [1, 3], [0, 2], [4, 0], [1, 5]];

/// [`CROWD`] halves, each one more than the last, held from the first made until
/// the last is read, whose bits are then each its own alone.
fn crowded(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    let (half, uint) = (Narrow::Half.one(f.module())?, io.kit.uint);
    let short = Narrow::Unsigned.one(f.module())?;
    let singles = [io.float(f, 3.0)?, io.float(f, 1.0)?];
    let (first, step) = (
        f.op(Op::F_CONVERT, half, &singles[..1])?,
        f.op(Op::F_CONVERT, half, &singles[1..])?,
    );
    let mut held = Vec::new();
    let mut last = first;
    for _ in 0..CROWD {
        last = f.op(Op::F_ADD, half, &[last, step])?;
        held.push(last);
    }
    let all = folded(f, uint, &held, |f, value| {
        let bits = f.op(Op::BITCAST, short, &[value])?;
        f.op(Op::U_CONVERT, uint, &[bits])
    })?;
    io.out(f, ("Bitcast", Held::Exact), (all, uint))
}

/// Arithmetic and comparisons of halves, and what multiplies vectors and
/// matrices of them.
fn halves(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    use Narrow::Half;
    for ([left, right], held) in [(WHOLE, Held::Exact), (PARTED, units(1))] {
        let both = [read_halves(f, io, left)?, read_halves(f, io, right)?];
        rows(
            f,
            io,
            &[
                ("FAdd", held, Op::F_ADD, Half, &both),
                ("FSub", held, Op::F_SUB, Half, &both),
                ("FMul", held, Op::F_MUL, Half, &both),
                ("FNegate", Held::Exact, Op::F_NEGATE, Half, &both[..1]),
                ("FDiv", units(3), Op::F_DIV, Half, &both),
            ],
        )?;
        compared(
            f,
            io,
            &[
                ("FOrdEqual", Op::F_ORD_EQUAL),
                ("FUnordEqual", Op::F_UNORD_EQUAL),
                ("FOrdNotEqual", Op::F_ORD_NOT_EQUAL),
                ("FUnordNotEqual", Op::F_UNORD_NOT_EQUAL),
                ("FOrdLessThan", Op::F_ORD_LESS_THAN),
                ("FUnordLessThan", Op::F_UNORD_LESS_THAN),
                ("FOrdGreaterThan", Op::F_ORD_GREATER_THAN),
                ("FUnordGreaterThan", Op::F_UNORD_GREATER_THAN),
                ("FOrdLessThanEqual", Op::F_ORD_LESS_THAN_EQUAL),
                ("FUnordLessThanEqual", Op::F_UNORD_LESS_THAN_EQUAL),
                ("FOrdGreaterThanEqual", Op::F_ORD_GREATER_THAN_EQUAL),
                ("FUnordGreaterThanEqual", Op::F_UNORD_GREATER_THAN_EQUAL),
            ],
            &both,
        )?;
        compared(
            f,
            io,
            &[("IsNan", Op::IS_NAN), ("IsInf", Op::IS_INF)],
            &both[..1],
        )?;
    }
    let divided = [
        read_halves(f, io, [7.75, -7.75, 5.5, -0.75])?,
        read_halves(f, io, [2.0, 2.0, -1.5, 0.5])?,
    ];
    rows(
        f,
        io,
        &[
            ("FRem", units(1), Op::F_REM, Half, &divided),
            ("FMod", units(1), Op::F_MOD, Half, &divided),
        ],
    )?;
    let (first, second) = (
        read_halves(f, io, [2.0, -1.0, 0.5, 3.0])?,
        read_halves(f, io, [0.0, 3.0, 1.0, 0.25])?,
    );
    let half = Half.one(f.module())?;
    let four = Half.vector(f.module(), 4)?;
    let square = f.module().matrix(four, 4)?;
    let matrix = f.op(
        Op::COMPOSITE_CONSTRUCT,
        square,
        &[first, second, second, first],
    )?;
    let scale = member(f, second, half, 1)?;
    let dot = f.op(Op::DOT, half, &[first, second])?;
    out(f, io, ("Dot", Held::Exact), (dot, Half, 1))?;
    rows(
        f,
        io,
        &[
            (
                "VectorTimesScalar",
                Held::Exact,
                Op::VECTOR_TIMES_SCALAR,
                Half,
                &[first, scale],
            ),
            (
                "MatrixTimesVector",
                Held::Exact,
                Op::MATRIX_TIMES_VECTOR,
                Half,
                &[matrix, first],
            ),
            (
                "VectorTimesMatrix",
                Held::Exact,
                Op::VECTOR_TIMES_MATRIX,
                Half,
                &[second, matrix],
            ),
        ],
    )?;
    let product = f.op(Op::MATRIX_TIMES_MATRIX, square, &[matrix, matrix])?;
    for column in 0..4 {
        let column = member(f, product, four, column)?;
        out(f, io, ("MatrixTimesMatrix", Held::Exact), (column, Half, 4))?;
    }
    Ok(())
}

/// The `GLSL.std.450` instructions of halves, each to what Vulkan states of it
/// for them.
fn functions(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    use Narrow::Half;
    let exact = Held::Exact;
    let mixed = read_halves(f, io, [7.75, -7.75, 1.75, -0.375])?;
    let ties = read_halves(f, io, [2.5, -3.5, 0.75, 500.25])?;
    let ends = [
        read_halves(f, io, [1.0, -2.0, 0.5, -8.0])?,
        read_halves(f, io, [3.0, 2.0, 1.0, 8.0])?,
    ];
    let half = read_halves(f, io, [0.5; 4])?;
    let powers = io.ints(f, &[3, -2, 0, 10])?;
    let range = [mixed, ends[0], ends[1]];
    glsl(
        f,
        io,
        &[
            ("RoundEven", exact, GlslStd450::ROUND_EVEN, Half, &[ties]),
            ("Trunc", exact, GlslStd450::TRUNC, Half, &[mixed]),
            ("Floor", exact, GlslStd450::FLOOR, Half, &[mixed]),
            ("Ceil", exact, GlslStd450::CEIL, Half, &[mixed]),
            ("Fract", exact, GlslStd450::FRACT, Half, &[mixed]),
            ("FAbs", exact, GlslStd450::F_ABS, Half, &[mixed]),
            ("FSign", exact, GlslStd450::F_SIGN, Half, &[mixed]),
            ("FMin", exact, GlslStd450::F_MIN, Half, &[mixed, ties]),
            ("FMax", exact, GlslStd450::F_MAX, Half, &[mixed, ties]),
            ("NMin", exact, GlslStd450::N_MIN, Half, &[mixed, ties]),
            ("NMax", exact, GlslStd450::N_MAX, Half, &[mixed, ties]),
            ("FClamp", exact, GlslStd450::F_CLAMP, Half, &range),
            ("NClamp", exact, GlslStd450::N_CLAMP, Half, &range),
            ("Step", exact, GlslStd450::STEP, Half, &[ends[0], mixed]),
            (
                "FMix",
                units(1),
                GlslStd450::F_MIX,
                Half,
                &[ends[0], ends[1], half],
            ),
            (
                "SmoothStep",
                units(8),
                GlslStd450::SMOOTH_STEP,
                Half,
                &[ends[0], ends[1], mixed],
            ),
            ("Fma", exact, GlslStd450::FMA, Half, &[mixed, half, ends[1]]),
            ("Ldexp", exact, GlslStd450::LDEXP, Half, &[mixed, powers]),
        ],
    )?;
    let four = Half.vector(f.module(), 4)?;
    let (ints, whole) = (io.kit.ivec(4), local(f, four)?);
    let fraction = f.glsl(GlslStd450::MODF, four, &[mixed, whole])?;
    out(f, io, ("Modf", exact), (fraction, Half, 4))?;
    let whole = f.op(Op::LOAD, four, &[whole])?;
    out(f, io, ("Modf", exact), (whole, Half, 4))?;
    // Its whole part alone, its fraction left.
    let parts = f.module().structure(&[four, four])?;
    let parts = f.glsl(GlslStd450::MODF_STRUCT, parts, &[mixed])?;
    let whole = member(f, parts, four, 1)?;
    out(f, io, ("ModfStruct", exact), (whole, Half, 4))?;
    let parts = f.module().structure(&[four, ints])?;
    let parts = f.glsl(GlslStd450::FREXP_STRUCT, parts, &[mixed])?;
    let significand = member(f, parts, four, 0)?;
    out(f, io, ("FrexpStruct", exact), (significand, Half, 4))?;
    let exponent = member(f, parts, ints, 1)?;
    io.out(f, ("FrexpStruct", exact), (exponent, ints))?;
    approximated(f, io)
}

/// Those Vulkan holds to an error, each at arguments within the range it is
/// stated over; what is inherited from another, to what its formula carries.
fn approximated(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    use Narrow::Half;
    let angles = read_halves(f, io, [0.5, -1.25, 3.0, 0.125])?;
    let ratios = read_halves(f, io, [0.25, -0.5, 0.75, 0.125])?;
    let above = read_halves(f, io, [3.0, 10.0, 0.25, 500.0])?;
    let powers = read_halves(f, io, [1.25, -2.5, 0.75, 3.0])?;
    glsl(
        f,
        io,
        &[
            ("Sin", Held::Within(7), GlslStd450::SIN, Half, &[angles]),
            ("Cos", Held::Within(7), GlslStd450::COS, Half, &[angles]),
            ("Atan", units(6), GlslStd450::ATAN, Half, &[ratios]),
            ("Asin", units(12), GlslStd450::ASIN, Half, &[ratios]),
            ("Exp2", units(8), GlslStd450::EXP2, Half, &[powers]),
            ("Log2", units(4), GlslStd450::LOG2, Half, &[above]),
            ("Sqrt", units(6), GlslStd450::SQRT, Half, &[above]),
            (
                "InverseSqrt",
                units(3),
                GlslStd450::INVERSE_SQRT,
                Half,
                &[above],
            ),
        ],
    )?;
    let one = Half.one(f.module())?;
    let length = f.glsl(GlslStd450::LENGTH, one, &[angles])?;
    out(f, io, ("Length", units(8)), (length, Half, 1))?;
    glsl(
        f,
        io,
        &[
            (
                "Normalize",
                units(16),
                GlslStd450::NORMALIZE,
                Half,
                &[angles],
            ),
            (
                "Reflect",
                units(8),
                GlslStd450::REFLECT,
                Half,
                &[ratios, powers],
            ),
        ],
    )
}

/// Conversions between 16-bit integers, halves, words and singles; and the bits
/// of one read as another.
fn conversions(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    use Narrow::{Half, Signed, Unsigned};
    let exact = Held::Exact;
    let kit = io.kit;
    let unsigned = read(f, io, Unsigned, [2047, 0, 65504, 1000])?;
    let signed = read(f, io, Signed, [-2047, 32, -32768, -1])?;
    let whole = read_halves(f, io, [1023.5, 0.75, 500.25, 100.5])?;
    let below = read_halves(f, io, [-1023.5, -0.75, 500.25, -32768.0])?;
    // Halves exactly.
    let singles = io.floats(f, &WHOLE[0])?;
    // Past what 16 bits hold, and short of it.
    let far = io.floats(f, &[70000.0, -3.5, 65535.0, 12.25])?;
    let deep = io.floats(f, &[40000.0, -40000.0, -32768.0, -12.25])?;
    let words = io.uints(f, &[0x0001_2345, 0xffff_8000, 7, 0x8000_ffff])?;
    let ints = io.ints(f, &[-2048, 1024, -7, 2047])?;
    rows(
        f,
        io,
        &[
            ("FConvert", exact, Op::F_CONVERT, Half, &[singles]),
            ("ConvertUToF", exact, Op::CONVERT_U_TO_F, Half, &[unsigned]),
            ("ConvertSToF", exact, Op::CONVERT_S_TO_F, Half, &[signed]),
            ("ConvertSToF", exact, Op::CONVERT_S_TO_F, Half, &[ints]),
            ("ConvertFToU", exact, Op::CONVERT_F_TO_U, Unsigned, &[whole]),
            ("ConvertFToS", exact, Op::CONVERT_F_TO_S, Signed, &[below]),
            (
                "ConvertFToU past 16 bits",
                exact,
                Op::CONVERT_F_TO_U,
                Unsigned,
                &[far],
            ),
            (
                "ConvertFToS past 16 bits",
                exact,
                Op::CONVERT_F_TO_S,
                Signed,
                &[deep],
            ),
            ("UConvert", exact, Op::U_CONVERT, Unsigned, &[words]),
            ("SConvert", exact, Op::S_CONVERT, Signed, &[words]),
            ("Bitcast", exact, Op::BITCAST, Unsigned, &[signed]),
            ("Bitcast", exact, Op::BITCAST, Unsigned, &[whole]),
        ],
    )?;
    for (case, op, ty, of) in [
        ("UConvert", Op::U_CONVERT, kit.uvec(4), signed),
        ("SConvert", Op::S_CONVERT, kit.ivec(4), unsigned),
        ("ConvertUToF", Op::CONVERT_U_TO_F, kit.vec(4), unsigned),
        ("ConvertSToF", Op::CONVERT_S_TO_F, kit.vec(4), signed),
        ("ConvertFToU", Op::CONVERT_F_TO_U, kit.uvec(4), whole),
        ("ConvertFToS", Op::CONVERT_F_TO_S, kit.ivec(4), below),
    ] {
        let value = f.op(op, ty, &[of])?;
        io.out(f, (case, exact), (value, ty))?;
    }
    // The bits of a half as it is made are its own alone.
    let both = [read_halves(f, io, WHOLE[0])?, read_halves(f, io, WHOLE[1])?];
    let four = Half.vector(f.module(), 4)?;
    for (op, of) in [
        (Op::F_ADD, &both[..]),
        (Op::F_SUB, &both),
        (Op::F_MUL, &both),
        (Op::CONVERT_S_TO_F, &[signed]),
    ] {
        let made = f.op(op, four, of)?;
        let bits = ("Bitcast", exact, Op::BITCAST, Unsigned, &[made][..]);
        rows(f, io, &[bits])?;
    }
    // Two of 16 bits are one word, and back.
    let word = io.word(f, super::numbers::HALVES)?;
    let pair = Half.vector(f.module(), 2)?;
    let halves = f.op(Op::BITCAST, pair, &[word])?;
    out(f, io, ("Bitcast", exact), (halves, Half, 2))?;
    let again = f.op(Op::BITCAST, kit.uint, &[halves])?;
    io.out(f, ("Bitcast", exact), (again, kit.uint))
}

/// How a 16-bit value lies among its neighbours in [`stored`]: a member's place,
/// its bytes from the structure's start, and what it is.
const COUNTS: u32 = 0;
const TRIPLE: u32 = 1;
const LONE: u32 = 2;
const QUAD: u32 = 3;
const PAIRS_AT: u32 = 4;
const TERMS: u32 = 5;
const ROUNDED: u32 = 6;

/// How many of its values each array of [`stored`] holds.
const COUNTED: u32 = 8;
const PAIRED: u32 = 4;
const JOINED: u32 = 4;
const ROUNDS: u32 = 8;

/// The words [`stored`] starts as: no half among them a subnormal, an infinity
/// or a NaN.
const STORED: [u32; 36] = [
    0x1111_8001,
    0x2222_ffff,
    0x3333_0001,
    0x4444_7fff,
    0xfffe_8000,
    0x3c00_1234,
    0xc200_3e00,
    0x5640_b400,
    0x4100_3c01,
    0xbc00_4400,
    0x4900_4880,
    0xd000_3555,
    // Halves whose sums are ties, and one nearer the greater.
    0x3c01_3c00,
    0x4000_bc01,
    0x1000_1000,
    0x1600_9000,
    // And their products.
    0x3c03_3c01,
    0x3c01_bc01,
    0x3e00_3e00,
    0x3ea4_3e00,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
    0x5a5a_5a5a,
];

/// What a buffer of 16-bit values begins with: eight integers; three signed ones
/// and a half in the fourth's place; four halves; four pairs of them; the terms
/// of four sums and of four products; and eight arrays of four, to be stored each
/// way a conversion rounds.
fn stored(b: &mut Builder) -> Result<Id, BuildError> {
    let (ushort, half) = (Narrow::Unsigned.one(b)?, Narrow::Half.one(b)?);
    let triple = Narrow::Signed.vector(b, 3)?;
    let (pair, quad) = (Narrow::Half.vector(b, 2)?, Narrow::Half.vector(b, 4)?);
    let counts = strided(b, (ushort, COUNTED), 2)?;
    let pairs = strided(b, (pair, PAIRED), 4)?;
    let terms = strided(b, (quad, JOINED), 8)?;
    let rounded = strided(b, (quad, ROUNDS), 8)?;
    laid(
        b,
        &[
            (counts, 0),
            (triple, 16),
            (half, 22),
            (quad, 24),
            (pairs, 32),
            (terms, 48),
            (rounded, 80),
        ],
    )
}

/// An array of `count` of `of`, each `stride` bytes past the last.
fn strided(b: &mut Builder, (of, count): (Id, u32), stride: u32) -> Result<Id, BuildError> {
    let length = b.uint(count)?;
    let array = b.array(of, length)?;
    b.decorate(array, Decoration::ARRAY_STRIDE, &[stride])?;
    Ok(array)
}

/// Singles a half rounds two ways: ties either side of an even half, of each
/// sign, and one short of what would round past the largest.
const TIES: [f32; 4] = [
    1.0 + 1.0 / 2048.0,
    1.0 + 3.0 / 2048.0,
    -1.0 - 3.0 / 2048.0,
    65_519.0,
];

/// Singles between halves, each nearer the one farther from nought.
const BETWEEN: [f32; 4] = [0.3, -0.7, 1000.4, 0.000_123_7];

/// The pointer to what `at` reaches in the structure a buffer of 16-bit values
/// begins with, a value of `ty`.
fn reach(f: &mut Function<'_>, io: &Io, ty: Id, at: &[Id]) -> Result<Id, BuildError> {
    let pointer = f.module().pointer(StorageClass::STORAGE_BUFFER, ty)?;
    let first = f.module().uint(0)?;
    let mut path = vec![io.kit.words, first];
    path.extend_from_slice(at);
    f.op(Op::ACCESS_CHAIN, pointer, &path)
}

/// 16-bit values read and written in a buffer, alone and as vectors, at places
/// known and computed, by a kernel that may only move and convert them; and
/// singles stored as halves, rounded each way a conversion names, those given
/// and those an addition or a multiplication makes just before, which a device
/// may round itself. What the buffer holds afterwards is held whole, so a
/// neighbour written over shows.
fn memory(f: &mut Function<'_>, io: &mut Io) -> Result<(), BuildError> {
    use Narrow::{Half, Signed, Unsigned};
    let exact = Held::Exact;
    let b = f.module();
    let (ushort, short, half) = (Unsigned.one(b)?, Signed.one(b)?, Half.one(b)?);
    let (triple, pair) = (Signed.vector(b, 3)?, Half.vector(b, 2)?);
    let quad = Half.vector(b, 4)?;
    let members = [COUNTS, TRIPLE, LONE, QUAD, PAIRS_AT].map(|member| b.uint(member));
    let [counts, triples, lone, quads, pairs] = members;
    let (counts, triples, lone) = (counts?, triples?, lone?);
    let (quads, pairs) = (quads?, pairs?);
    let (known, computed) = (f.module().uint(1)?, io.word(f, 2)?);
    for (at, kind, ty, count) in [
        (&[counts, known][..], Unsigned, ushort, 1),
        (&[counts, computed], Unsigned, ushort, 1),
        (&[triples], Signed, triple, 3),
        (&[triples, computed], Signed, short, 1),
        (&[lone], Half, half, 1),
        (&[quads], Half, quad, 4),
        (&[quads, computed], Half, half, 1),
        (&[pairs, known], Half, pair, 2),
        (&[pairs, computed], Half, pair, 2),
    ] {
        let from = reach(f, io, ty, at)?;
        let value = f.op(Op::LOAD, ty, &[from])?;
        out(f, io, ("Load", exact), (value, kind, count))?;
    }
    let (last, late) = (f.module().uint(COUNTED - 1)?, io.word(f, COUNTED - 3)?);
    let kit = io.kit;
    let word = io.word(f, 0xdead_beef)?;
    let signed = io.ints(f, &[-1, 0x7_0123, -30_000])?;
    let singles = io.floats(f, &[0.5, -1536.0])?;
    let next = f.module().uint(PAIRED - 1)?;
    for (at, (narrow, ty), value) in [
        (&[counts, last][..], (Op::U_CONVERT, ushort), word),
        (&[counts, late], (Op::U_CONVERT, ushort), word),
        (&[triples], (Op::S_CONVERT, triple), signed),
        (&[pairs, next], (Op::F_CONVERT, pair), singles),
    ] {
        let into = reach(f, io, ty, at)?;
        let value = f.op(narrow, ty, &[value])?;
        f.emit(Op::STORE, &[into, value])?;
    }
    let nought = f.module().uint(0)?;
    let into = reach(f, io, half, &[quads, computed])?;
    let single = member(f, singles, kit.float, 1)?;
    let value = f.op(Op::F_CONVERT, half, &[single])?;
    f.emit(Op::STORE, &[into, value])?;
    let into = reach(f, io, half, &[pairs, nought, known])?;
    f.emit(Op::STORE, &[into, value])?;
    rounded(f, io, quad)
}

/// Singles stored as `quad`s of halves each way a conversion rounds: ties and
/// others given, and sums and products of halves, exact as singles.
fn rounded(f: &mut Function<'_>, io: &mut Io, quad: Id) -> Result<(), BuildError> {
    let four = io.kit.vec(4);
    let given = [io.floats(f, &TIES)?, io.floats(f, &BETWEEN)?];
    let (terms, rounded) = (f.module().uint(TERMS)?, f.module().uint(ROUNDED)?);
    let mut wide = [given[0]; JOINED as usize];
    for (at, wide) in (0..).zip(&mut wide) {
        let at = f.module().uint(at)?;
        let from = reach(f, io, quad, &[terms, at])?;
        let halves = f.op(Op::LOAD, quad, &[from])?;
        *wide = f.op(Op::F_CONVERT, four, &[halves])?;
    }
    let mut places = 0..ROUNDS;
    for way in [FPRoundingMode::RTE, FPRoundingMode::RTZ] {
        // Made again for each, so that one conversion alone reads it.
        let sum = f.op(Op::F_ADD, four, &wide[..2])?;
        let product = f.op(Op::F_MUL, four, &wide[2..])?;
        for (single, at) in given.into_iter().chain([sum, product]).zip(&mut places) {
            let at = f.module().uint(at)?;
            let into = reach(f, io, quad, &[rounded, at])?;
            let value = f.op(Op::F_CONVERT, quad, &[single])?;
            f.module()
                .decorate(value, Decoration::FP_ROUNDING_MODE, &[way.0])?;
            f.emit(Op::STORE, &[into, value])?;
        }
    }
    Ok(())
}

/// What a kernel is given beside its buffer: 16-bit values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Given {
    /// In a uniform buffer, bound past its own.
    Uniform,
    /// By push constants.
    Pushed,
}

/// Where the uniform buffer is bound.
const UNIFORM_AT: u32 = 1;

/// The words a kernel is given.
const GIVEN: [u32; 12] = [
    0xc200_3e00,
    0x9abc_5640,
    0x7fff_8001,
    0xfffe_b400,
    0x1111_8000,
    0x3333_2222,
    0x5555_4444,
    0x7777_ffff,
    0x9999_8888,
    0xbbbb_aaaa,
    0xdddd_cccc,
    0x0001_eeee,
];

impl Given {
    const fn class(self) -> StorageClass {
        match self {
            Self::Uniform => StorageClass::UNIFORM,
            Self::Pushed => StorageClass::PUSH_CONSTANT,
        }
    }

    /// The bytes between its vectors: a uniform buffer's arrays are strided by
    /// sixteen at least.
    const fn stride(self) -> u32 {
        match self {
            Self::Uniform => 16,
            Self::Pushed => 8,
        }
    }
}

/// Every value a kernel is `given`, read: three halves and an integer in the
/// fourth's place, a pair, one of each, and a vector and one of its components
/// at places computed.
fn given(f: &mut Function<'_>, io: &mut Io, given: Given) -> Result<(), BuildError> {
    use Narrow::{Half, Signed, Unsigned};
    let class = given.class();
    let b = f.module();
    let (ushort, short, half) = (Unsigned.one(b)?, Signed.one(b)?, Half.one(b)?);
    let (triple, pair) = (Half.vector(b, 3)?, Signed.vector(b, 2)?);
    let quad = Unsigned.vector(b, 4)?;
    let quads = strided(b, (quad, 32 / given.stride()), given.stride())?;
    let block = laid(
        b,
        &[
            (triple, 0),
            (ushort, 6),
            (pair, 8),
            (half, 12),
            (short, 14),
            (quads, 16),
        ],
    )?;
    b.decorate(block, Decoration::BLOCK, &[])?;
    let variable = io.global(f, (block, class))?;
    if given == Given::Uniform {
        let b = f.module();
        b.decorate(variable, Decoration::DESCRIPTOR_SET, &[0])?;
        b.decorate(variable, Decoration::BINDING, &[UNIFORM_AT])?;
    }
    let (row, column) = (io.word(f, 1)?, io.word(f, 2)?);
    let members = [0, 1, 2, 3, 4, 5].map(|member| f.module().uint(member));
    let [triples, lone, pairs, single, last, all] = members;
    let (triples, lone, pairs) = (triples?, lone?, pairs?);
    let (single, last, all) = (single?, last?, all?);
    for (at, kind, ty, count) in [
        (&[triples][..], Half, triple, 3),
        (&[lone], Unsigned, ushort, 1),
        (&[pairs], Signed, pair, 2),
        (&[pairs, row], Signed, short, 1),
        (&[single], Half, half, 1),
        (&[last], Signed, short, 1),
        (&[all, row], Unsigned, quad, 4),
        (&[all, row, column], Unsigned, ushort, 1),
    ] {
        let pointer = f.module().pointer(class, ty)?;
        let mut path = vec![variable];
        path.extend_from_slice(at);
        let from = f.op(Op::ACCESS_CHAIN, pointer, &path)?;
        let value = f.op(Op::LOAD, ty, &[from])?;
        out(f, io, ("Load", Held::Exact), (value, kind, count))?;
    }
    Ok(())
}

/// A family's kernel `module` run on `device` once over its buffer starting as
/// `start`, `given` what it reads beside: the words it left.
pub(super) fn dispatch(
    device: &Device,
    (module, given): (Admitted, Given),
    start: &[u8],
) -> Result<Vec<u32>, Error> {
    let near = near(device)?;
    let compute = family(device, QueueCapabilities::COMPUTE)?;
    let context = device.create_context(&ContextDesc::default())?;
    let bytes = bytes_of(&GIVEN);
    let held = u64::try_from(bytes.len())
        .map_err(|_| Error::TooLarge)?
        .next_multiple_of(device.info().limits.uniform_buffer_size_alignment);
    let (memory, uniform) = buffer(&context, (near, held), BufferUsage::UNIFORM)?;
    memory.write(0, &bytes)?;
    let pushed: &[u8] = match given {
        Given::Uniform => &[],
        Given::Pushed => &bytes,
    };
    let dispatched = Dispatched::new(&context, module, (&[], pushed.len()))?;
    through_buffer(&context, near, start, |words, size| {
        let whole = |buffer, size| Resource::Buffer {
            buffer,
            offset: 0,
            size,
        };
        let words = whole(words, size);
        match given {
            Given::Uniform => {
                let bound = [words, whole(&uniform, held)];
                dispatched.run(&context, compute, (&bound, pushed))
            }
            Given::Pushed => dispatched.run(&context, compute, (&[words], pushed)),
        }
    })
}

#[cfg(test)]
#[path = "narrow_tests.rs"]
mod tests;
