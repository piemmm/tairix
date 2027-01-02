//! The IR: instructions over registers of words, each of the varying class —
//! a word for each lane — or the uniform class — one word the lanes a back
//! end runs together share; blocks in structured order; and the memory
//! objects pointers are rooted in.
//!
//! A value of `n` words is a run of `n` consecutive words of one class. A
//! lane holds a scalar in a word, a 64-bit one in two, the low word first; a
//! 16-bit one in its word's low half, the high half clear; a Boolean as one
//! or zero. Every operation means what the SPIR-V instruction it was read
//! from means, every result defined as `docs/src/lib/shaderir.md` states.

use alloc::vec::Vec;

use tairix_codegen::moves::{Move, Place};
use tairix_spirv::enumerant::ImageFormat;
use tairix_spirv::Component;

/// The first slot of the virtual registers a lowered shader names: every
/// uniform slot below holds a constant's words, where they stay.
pub const VIRTUAL: u32 = 1 << 30;

/// The most words a shader's virtual registers hold together, and so the
/// slots past [`VIRTUAL`] they span.
pub const MAX_VIRTUAL_WORDS: u32 = 1 << 28;

/// A register: the first of the consecutive words a value occupies, either
/// a word for each lane or words the lanes share.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Reg(u32);

impl Reg {
    const UNIFORM: u32 = 1 << 31;

    /// The varying register at `slot`.
    #[must_use]
    pub const fn varying(slot: u32) -> Self {
        Self(slot)
    }

    /// The uniform register at `slot`.
    #[must_use]
    pub const fn uniform(slot: u32) -> Self {
        Self(slot | Self::UNIFORM)
    }

    /// Whether its words are the lanes' shared ones.
    #[must_use]
    pub const fn is_uniform(self) -> bool {
        self.0 & Self::UNIFORM != 0
    }

    /// Its first word within its class.
    #[must_use]
    pub const fn slot(self) -> u32 {
        self.0 & !Self::UNIFORM
    }

    /// The register `words` words further on.
    #[must_use]
    pub const fn at(self, words: u32) -> Self {
        Self(self.0 + words)
    }

    /// Whether, before registers are allocated, it is a constant's words.
    #[must_use]
    pub const fn is_constant(self) -> bool {
        self.is_uniform() && self.slot() < VIRTUAL
    }
}

impl Place for Reg {
    fn class(self) -> u32 {
        u32::from(self.is_uniform())
    }

    fn word(self) -> u32 {
        self.slot()
    }
}

/// The low `bits` bits.
#[must_use]
pub const fn mask(bits: u32) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1 << bits) - 1
    }
}

/// `x`, `bits` wide, sign-extended.
#[must_use]
pub const fn signed(x: u64, bits: u32) -> i64 {
    if bits == 0 || bits >= 64 {
        x.cast_signed()
    } else {
        let shift = 64 - bits;
        (x << shift).cast_signed() >> shift
    }
}

/// A scalar's first word: all of one of 32 bits or fewer.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "a register word is the low half of a lane's value"
)]
pub const fn low32(value: u64) -> u32 {
    value as u32
}

/// A 64-bit scalar's second word.
#[must_use]
pub const fn high32(value: u64) -> u32 {
    low32(value >> 32)
}

/// How a lane holds one scalar.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Num {
    /// A Boolean: one or zero.
    Bool,
    /// A 16-bit integer.
    I16,
    /// A 32-bit integer.
    I32,
    /// A 64-bit integer.
    I64,
    /// A half.
    F16,
    /// A single.
    F32,
    /// A double.
    F64,
}

impl Num {
    /// The words a lane holds it in.
    #[must_use]
    pub const fn words(self) -> u32 {
        match self {
            Self::I64 | Self::F64 => 2,
            _ => 1,
        }
    }

    /// Its width in bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        match self {
            Self::Bool => 1,
            Self::I16 | Self::F16 => 16,
            Self::I32 | Self::F32 => 32,
            Self::I64 | Self::F64 => 64,
        }
    }

    /// Whether it is a float.
    #[must_use]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::F16 | Self::F32 | Self::F64)
    }
}

/// A component-wise operation of one operand, by the SPIR-V instruction or
/// `GLSL.std.450` function it is read from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Op1 {
    /// `OpSNegate`.
    SNegate,
    /// `OpNot`.
    Not,
    /// `OpFNegate`.
    FNegate,
    /// `OpBitReverse`.
    BitReverse,
    /// `OpBitCount`.
    BitCount,
    /// `OpLogicalNot`.
    LogicalNot,
    /// `OpIsNan`.
    IsNan,
    /// `OpIsInf`.
    IsInf,
    /// `Round`.
    Round,
    /// `RoundEven`.
    RoundEven,
    /// `Trunc`.
    Trunc,
    /// `FAbs`.
    FAbs,
    /// `SAbs`.
    SAbs,
    /// `FSign`.
    FSign,
    /// `SSign`.
    SSign,
    /// `Floor`.
    Floor,
    /// `Ceil`.
    Ceil,
    /// `Fract`.
    Fract,
    /// `Radians`.
    Radians,
    /// `Degrees`.
    Degrees,
    /// `Sin`.
    Sin,
    /// `Cos`.
    Cos,
    /// `Tan`.
    Tan,
    /// `Asin`.
    Asin,
    /// `Acos`.
    Acos,
    /// `Atan`.
    Atan,
    /// `Sinh`.
    Sinh,
    /// `Cosh`.
    Cosh,
    /// `Tanh`.
    Tanh,
    /// `Asinh`.
    Asinh,
    /// `Acosh`.
    Acosh,
    /// `Atanh`.
    Atanh,
    /// `Exp`.
    Exp,
    /// `Log`.
    Log,
    /// `Exp2`.
    Exp2,
    /// `Log2`.
    Log2,
    /// `Sqrt`.
    Sqrt,
    /// `InverseSqrt`.
    InverseSqrt,
    /// `FindILsb`.
    FindILsb,
    /// `FindSMsb`.
    FindSMsb,
    /// `FindUMsb`.
    FindUMsb,
}

/// A component-wise operation of two operands of one type, by the SPIR-V
/// instruction or `GLSL.std.450` function it is read from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Op2 {
    /// `OpIAdd`.
    IAdd,
    /// `OpISub`.
    ISub,
    /// `OpIMul`.
    IMul,
    /// `OpSDiv`.
    SDiv,
    /// `OpUDiv`.
    UDiv,
    /// `OpSRem`.
    SRem,
    /// `OpSMod`.
    SMod,
    /// `OpUMod`.
    UMod,
    /// `OpBitwiseAnd`.
    BitAnd,
    /// `OpBitwiseOr`.
    BitOr,
    /// `OpBitwiseXor`.
    BitXor,
    /// `OpFAdd`.
    FAdd,
    /// `OpFSub`.
    FSub,
    /// `OpFMul`.
    FMul,
    /// `OpFDiv`.
    FDiv,
    /// `OpFRem`.
    FRem,
    /// `OpFMod`.
    FMod,
    /// `OpLogicalAnd`.
    LogicalAnd,
    /// `OpLogicalOr`.
    LogicalOr,
    /// `OpLogicalEqual`.
    LogicalEqual,
    /// `OpLogicalNotEqual`.
    LogicalNotEqual,
    /// `Atan2`.
    Atan2,
    /// `Pow`.
    Pow,
    /// `FMin`.
    FMin,
    /// `FMax`.
    FMax,
    /// `NMin`.
    NMin,
    /// `NMax`.
    NMax,
    /// `UMin`.
    UMin,
    /// `UMax`.
    UMax,
    /// `SMin`.
    SMin,
    /// `SMax`.
    SMax,
    /// `Step`.
    Step,
}

/// A component-wise operation of three operands of one type, by the
/// `GLSL.std.450` function it is read from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Op3 {
    /// `FClamp`.
    FClamp,
    /// `NClamp`.
    NClamp,
    /// `UClamp`.
    UClamp,
    /// `SClamp`.
    SClamp,
    /// `FMix`.
    FMix,
    /// `SmoothStep`.
    SmoothStep,
    /// `Fma`.
    Fma,
}

/// A shift of each component by the matching component of a count.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Shift {
    /// `OpShiftLeftLogical`.
    Left,
    /// `OpShiftRightLogical`.
    RightLogical,
    /// `OpShiftRightArithmetic`.
    RightArithmetic,
}

/// A component-wise comparison, answering Booleans.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Cmp {
    /// `OpIEqual`.
    IEqual,
    /// `OpINotEqual`.
    INotEqual,
    /// `OpUGreaterThan`.
    UGreater,
    /// `OpUGreaterThanEqual`.
    UGreaterEqual,
    /// `OpULessThan`.
    ULess,
    /// `OpULessThanEqual`.
    ULessEqual,
    /// `OpSGreaterThan`.
    SGreater,
    /// `OpSGreaterThanEqual`.
    SGreaterEqual,
    /// `OpSLessThan`.
    SLess,
    /// `OpSLessThanEqual`.
    SLessEqual,
    /// A float comparison: true where `ordered` and neither operand is `NaN`
    /// and the relation holds, or where unordered and either is `NaN` or it
    /// holds.
    Float {
        /// What it tests.
        relation: Relation,
        /// Whether a `NaN` makes it false rather than true.
        ordered: bool,
    },
}

/// The relation a float comparison tests.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Relation {
    /// Equal.
    Equal,
    /// Not equal.
    NotEqual,
    /// Less than.
    Less,
    /// Greater than.
    Greater,
    /// Less than or equal.
    LessEqual,
    /// Greater than or equal.
    GreaterEqual,
}

/// A component-wise conversion from one scalar to another.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Conv {
    /// A float to an unsigned integer, saturating, `NaN` as zero.
    FloatToUnsigned,
    /// A float to a signed integer, saturating, `NaN` as zero.
    FloatToSigned,
    /// A signed integer to the nearest float.
    SignedToFloat,
    /// An unsigned integer to the nearest float.
    UnsignedToFloat,
    /// An integer zero-extended or truncated.
    Unsigned,
    /// An integer sign-extended or truncated.
    Signed,
    /// A float rounded to nearest to another width.
    Float,
    /// A float rounded toward zero to another width: a conversion an
    /// admitted `FPRoundingMode RTZ` decorates.
    FloatTowardZero,
    /// A single rounded to a half and back, flushing what no normal half
    /// holds.
    QuantizeToF16,
}

/// Operations over whole vectors and matrices of floats.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Linear {
    /// `a` scaled by the scalar `b`.
    Scale {
        /// The components of `a`.
        count: u32,
    },
    /// The dot product of two vectors.
    Dot {
        /// Their components.
        n: u32,
    },
    /// A matrix `a` times the vector `b`.
    MatrixVector {
        /// The matrix's rows.
        rows: u32,
        /// Its columns.
        cols: u32,
    },
    /// The vector `a` times the matrix `b`.
    VectorMatrix {
        /// The matrix's rows, the vector's components.
        rows: u32,
        /// Its columns.
        cols: u32,
    },
    /// The matrix `a` times the matrix `b`.
    MatrixMatrix {
        /// The rows of `a`.
        rows: u32,
        /// The columns of `a`, the rows of `b`.
        inner: u32,
        /// The columns of `b`.
        cols: u32,
    },
    /// The column `a` times the row `b`.
    Outer {
        /// The components of `a`.
        rows: u32,
        /// The components of `b`.
        cols: u32,
    },
    /// The transpose of a matrix.
    Transpose {
        /// Its rows.
        rows: u32,
        /// Its columns.
        cols: u32,
    },
    /// The determinant of a square matrix.
    Determinant {
        /// Its side.
        n: u32,
    },
    /// The inverse of a square matrix.
    Inverse {
        /// Its side.
        n: u32,
    },
    /// `Length`.
    Length {
        /// The vector's components.
        n: u32,
    },
    /// `Distance`.
    Distance {
        /// The vectors' components.
        n: u32,
    },
    /// `Normalize`.
    Normalize {
        /// The vector's components.
        n: u32,
    },
    /// `Cross`.
    Cross,
    /// `a`, negated but where the dot product of `c` and `b` is less than
    /// nought: `FaceForward(N, I, Nref)`.
    FaceForward {
        /// The vectors' components.
        n: u32,
    },
    /// `a` reflected about the normal `b`.
    Reflect {
        /// The vectors' components.
        n: u32,
    },
    /// `a` refracted through the normal `b` at the ratio `c`.
    Refract {
        /// The vectors' components.
        n: u32,
        /// The ratio's scalar.
        eta: Num,
    },
}

impl Linear {
    /// The components of its result, then of each of its three operands, none
    /// for one it takes none of.
    const fn components(self) -> [u32; 4] {
        match self {
            Self::Scale { count } => [count, count, 1, 0],
            Self::Dot { n } | Self::Distance { n } => [1, n, n, 0],
            Self::MatrixVector { rows, cols } => [rows, rows * cols, cols, 0],
            Self::VectorMatrix { rows, cols } => [cols, rows, rows * cols, 0],
            Self::MatrixMatrix { rows, inner, cols } => {
                [rows * cols, rows * inner, inner * cols, 0]
            }
            Self::Outer { rows, cols } => [rows * cols, rows, cols, 0],
            Self::Transpose { rows, cols } => [rows * cols, rows * cols, 0, 0],
            Self::Determinant { n } => [1, n * n, 0, 0],
            Self::Inverse { n } => [n * n, n * n, 0, 0],
            Self::Length { n } => [1, n, 0, 0],
            Self::Normalize { n } => [n, n, 0, 0],
            Self::Cross => [3, 3, 3, 0],
            Self::FaceForward { n } => [n, n, n, n],
            Self::Reflect { n } => [n, n, n, 0],
            Self::Refract { n, .. } => [n, n, n, 1],
        }
    }
}

/// A packing of a vector into one scalar, or the reverse, by the
/// `GLSL.std.450` function it is read from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Pack {
    /// `PackSnorm4x8`.
    Snorm4x8,
    /// `PackUnorm4x8`.
    Unorm4x8,
    /// `PackSnorm2x16`.
    Snorm2x16,
    /// `PackUnorm2x16`.
    Unorm2x16,
    /// `PackHalf2x16`.
    Half2x16,
    /// `UnpackSnorm4x8`.
    UnpackSnorm4x8,
    /// `UnpackUnorm4x8`.
    UnpackUnorm4x8,
    /// `UnpackSnorm2x16`.
    UnpackSnorm2x16,
    /// `UnpackUnorm2x16`.
    UnpackUnorm2x16,
    /// `UnpackHalf2x16`.
    UnpackHalf2x16,
    /// 16-bit components, a word apiece, into half as many words: a bitcast
    /// to wider components.
    Halves {
        /// The 16-bit components.
        count: u32,
    },
    /// The reverse of [`Self::Halves`].
    UnpackHalves {
        /// The 16-bit components.
        count: u32,
    },
}

impl Pack {
    /// The words of its result, then of its operand.
    const fn words(self) -> [u32; 2] {
        match self {
            Self::Snorm4x8 | Self::Unorm4x8 => [1, 4],
            Self::Snorm2x16 | Self::Unorm2x16 | Self::Half2x16 => [1, 2],
            Self::UnpackSnorm4x8 | Self::UnpackUnorm4x8 => [4, 1],
            Self::UnpackSnorm2x16 | Self::UnpackUnorm2x16 | Self::UnpackHalf2x16 => [2, 1],
            Self::Halves { count } => [count / 2, count],
            Self::UnpackHalves { count } => [count, count / 2],
        }
    }
}

/// An operation answering two results.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Wide {
    /// The sum and its carry.
    AddCarry,
    /// The difference and its borrow.
    SubBorrow,
    /// The low and high halves of the unsigned product.
    UMulExtended,
    /// The low and high halves of the signed product.
    SMulExtended,
    /// A float's fraction and its whole part, both of its sign.
    Modf,
    /// A float's significand in `[0.5, 1)` and its 32-bit exponent.
    Frexp,
}

/// An operation on the bits of an integer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BitField {
    /// `OpBitFieldInsert`.
    Insert,
    /// `OpBitFieldSExtract`.
    SExtract,
    /// `OpBitFieldUExtract`.
    UExtract,
}

/// A value an invocation is given from where it is placed among the
/// invocations of its dispatch or draw.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Builtin {
    /// `HelperInvocation`.
    HelperInvocation,
    /// `LocalInvocationId`.
    LocalInvocationId,
    /// `GlobalInvocationId`.
    GlobalInvocationId,
    /// `WorkgroupId`.
    WorkgroupId,
    /// `NumWorkgroups`.
    NumWorkgroups,
    /// `LocalInvocationIndex`.
    LocalInvocationIndex,
    /// `WorkgroupSize`.
    WorkgroupSize,
    /// `SubgroupSize`.
    SubgroupSize,
    /// `SubgroupLocalInvocationId`.
    SubgroupLocalInvocationId,
    /// `NumSubgroups`.
    NumSubgroups,
    /// `SubgroupId`.
    SubgroupId,
    /// `SubgroupEqMask`.
    SubgroupEqMask,
    /// `SubgroupGeMask`.
    SubgroupGeMask,
    /// `SubgroupGtMask`.
    SubgroupGtMask,
    /// `SubgroupLeMask`.
    SubgroupLeMask,
    /// `SubgroupLtMask`.
    SubgroupLtMask,
}

/// An atomic read-modify-write, by the SPIR-V instruction it is read from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Atomic {
    /// `OpAtomicLoad`.
    Load,
    /// `OpAtomicStore`.
    Store,
    /// `OpAtomicExchange`.
    Exchange,
    /// `OpAtomicCompareExchange`.
    CompareExchange,
    /// `OpAtomicIIncrement`.
    Increment,
    /// `OpAtomicIDecrement`.
    Decrement,
    /// `OpAtomicIAdd`.
    Add,
    /// `OpAtomicISub`.
    Sub,
    /// `OpAtomicSMin`.
    SMin,
    /// `OpAtomicUMin`.
    UMin,
    /// `OpAtomicSMax`.
    SMax,
    /// `OpAtomicUMax`.
    UMax,
    /// `OpAtomicAnd`.
    And,
    /// `OpAtomicOr`.
    Or,
    /// `OpAtomicXor`.
    Xor,
}

/// What a subgroup operation computes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Group {
    /// `OpGroupNonUniformElect`.
    Elect,
    /// `OpGroupNonUniformAll`.
    All,
    /// `OpGroupNonUniformAny`.
    Any,
    /// `OpGroupNonUniformAllEqual`.
    AllEqual {
        /// Each component's scalar.
        num: Num,
        /// How many components.
        count: u32,
    },
    /// The value of the lane `b` names.
    Broadcast {
        /// The value's words.
        words: u32,
    },
    /// The value of the first active lane.
    BroadcastFirst {
        /// The value's words.
        words: u32,
    },
    /// `OpGroupNonUniformBallot`.
    Ballot,
    /// `OpGroupNonUniformInverseBallot`.
    InverseBallot,
    /// `OpGroupNonUniformBallotBitExtract`.
    BallotBitExtract,
    /// `OpGroupNonUniformBallotBitCount`, over the lanes it scans.
    BallotBitCount(Scan),
    /// `OpGroupNonUniformBallotFindLSB`.
    BallotFindLsb,
    /// `OpGroupNonUniformBallotFindMSB`.
    BallotFindMsb,
    /// A fold.
    Fold {
        /// What it folds with.
        op: Fold,
        /// Each component's scalar.
        num: Num,
        /// How many components.
        count: u32,
        /// The lanes it folds for each lane.
        scan: Scan,
    },
}

/// The words of a ballot.
const BALLOT_WORDS: u32 = 4;

impl Group {
    /// The words of its result, of its value, and of the lane or bit it names,
    /// none for what it takes none of.
    const fn words(self) -> [u32; 3] {
        match self {
            Self::Elect => [1, 0, 0],
            Self::All | Self::Any => [1, 1, 0],
            Self::AllEqual { num, count } => [1, count * num.words(), 0],
            Self::Broadcast { words } => [words, words, 1],
            Self::BroadcastFirst { words } => [words, words, 0],
            Self::Ballot => [BALLOT_WORDS, 1, 0],
            Self::BallotBitExtract => [1, BALLOT_WORDS, 1],
            Self::InverseBallot
            | Self::BallotBitCount(_)
            | Self::BallotFindLsb
            | Self::BallotFindMsb => [1, BALLOT_WORDS, 0],
            Self::Fold { num, count, .. } => [count * num.words(), count * num.words(), 0],
        }
    }
}

/// Which lanes a subgroup fold folds for each lane.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Scan {
    /// Every active lane.
    Reduce,
    /// The active lanes up to and including this one.
    Inclusive,
    /// The active lanes before this one.
    Exclusive,
}

/// The operation a subgroup fold folds with, by the instruction it is read
/// from.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Fold {
    /// `OpGroupNonUniformIAdd`.
    IAdd,
    /// `OpGroupNonUniformIMul`.
    IMul,
    /// `OpGroupNonUniformSMin`.
    SMin,
    /// `OpGroupNonUniformSMax`.
    SMax,
    /// `OpGroupNonUniformUMin`.
    UMin,
    /// `OpGroupNonUniformUMax`.
    UMax,
    /// `OpGroupNonUniformFAdd`.
    FAdd,
    /// `OpGroupNonUniformFMul`.
    FMul,
    /// `OpGroupNonUniformFMin`.
    FMin,
    /// `OpGroupNonUniformFMax`.
    FMax,
    /// `OpGroupNonUniformBitwiseAnd`.
    BitAnd,
    /// `OpGroupNonUniformBitwiseOr`.
    BitOr,
    /// `OpGroupNonUniformBitwiseXor`.
    BitXor,
    /// `OpGroupNonUniformLogicalAnd`.
    LogicalAnd,
    /// `OpGroupNonUniformLogicalOr`.
    LogicalOr,
    /// `OpGroupNonUniformLogicalXor`.
    LogicalXor,
}

/// A derivative taken across a quad.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Derivative {
    /// Along x.
    X,
    /// Along y.
    Y,
    /// The sum of both's magnitudes.
    Width,
}

/// How a memory access is ordered against others.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Order {
    /// Not at all.
    Relaxed,
    /// Acquiring.
    Acquire,
    /// Releasing.
    Release,
    /// Both.
    AcquireRelease,
    /// Sequentially consistent.
    SeqCst,
}

/// One step of an access chain from a pointer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Step {
    /// So many bytes further on.
    Bytes(u32),
    /// `index` times `stride` bytes further on, past its object where it is
    /// not below `length`.
    Index {
        /// The index.
        index: Reg,
        /// Its scalar, signed.
        num: Num,
        /// The bytes of each element.
        stride: u32,
        /// The count of the level it steps through, none for a runtime array:
        /// the elements times `stride` within what a pointer's offset holds.
        length: Option<u32>,
    },
    /// The descriptor `index` names, of an arrayed binding.
    Element {
        /// The index.
        index: Reg,
        /// Its scalar.
        num: Num,
    },
}

/// One scalar a load or store moves between a value and memory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Scalar {
    /// The value's word it starts at.
    pub word: u32,
    /// Its byte from the pointer.
    pub byte: u32,
    /// Its width in bits.
    pub bits: u8,
}

/// How a load or store lays a value out in memory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Plan {
    /// As the registers hold it: so many consecutive words.
    Words(u32),
    /// Scalar by scalar, as a buffer's explicit layout places them.
    Scalars {
        /// The scalars: a range of [`Shader::scalars`].
        scalars: (u32, u32),
        /// The value's words.
        words: u32,
    },
}

impl Plan {
    /// The words of the value a load or store of this plan moves.
    #[must_use]
    pub const fn words(&self) -> u32 {
        match *self {
            Self::Words(words) | Self::Scalars { words, .. } => words,
        }
    }
}

/// A memory object a pointer is rooted in.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Root {
    /// Words of every lane's own.
    Private {
        /// The first.
        first: u32,
        /// How many.
        words: u32,
    },
    /// Words the lanes run together share, the same values in every lane:
    /// what a uniform built-in holds.
    Shared {
        /// The first.
        first: u32,
        /// How many.
        words: u32,
    },
    /// Words a workgroup's invocations share.
    Workgroup {
        /// The first.
        first: u32,
        /// How many.
        words: u32,
    },
    /// One of the entry point's bindings, by its place in
    /// [`Shader::bindings`].
    Binding(u32),
    /// The push constants.
    PushConstants,
}

/// A binding the shader reaches, which a dispatch resolves through its bind
/// sets.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Binding {
    /// Its set.
    pub set: u32,
    /// Its number in the set.
    pub number: u32,
    /// Its descriptors.
    pub count: u32,
}

/// An image's dimensionality, as its type declares it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ImageDim {
    /// A row of texels.
    D1,
    /// A rectangle.
    D2,
    /// A volume.
    D3,
    /// A cube's six square faces.
    Cube,
    /// A texel buffer.
    Buffer,
}

/// What an image's type declares of it, which a back end may choose a
/// lookup's registers and a store's packing by: a view bound to it is of its
/// shape and, where it names one, its format.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ImageShape {
    /// Its dimensionality.
    pub dim: ImageDim,
    /// Whether it is an array of layers.
    pub arrayed: bool,
    /// Whether it holds several samples a texel.
    pub multisampled: bool,
    /// Its storage format: `ImageFormat::UNKNOWN` where any will do.
    pub format: ImageFormat,
}

/// An image operation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Image {
    /// What it computes.
    pub op: ImageOp,
    /// The image's binding.
    pub binding: u32,
    /// The image's declared shape.
    pub shape: ImageShape,
    /// The sampler's binding, where one is used.
    pub sampler: Option<u32>,
    /// The descriptor element of each: one word, or two for a sampled image.
    pub handle: Reg,
    /// The coordinate.
    pub coord: Reg,
    /// How many components the coordinate has, its layer included.
    pub coords: u8,
    /// The coordinate's scalar: a float, or a signed or unsigned integer.
    pub coord_num: Num,
    /// Its optional operands.
    pub operands: ImageOperands,
    /// What the image's texels read as.
    pub component: Component,
    /// Whether a half float holds as much of each word of the result as is asked for.
    pub halves: bool,
    /// Which of the result's words anything reads, a bit each.
    pub wanted: u8,
    /// The result.
    pub dst: Reg,
}

/// What an image operation computes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ImageOp {
    /// A filtered sample, the level of detail implicit unless a `Lod` or
    /// `Grad` operand gives it.
    Sample {
        /// Whether the coordinate is divided by its last component.
        projective: bool,
        /// Whether it compares against the reference.
        dref: bool,
    },
    /// `OpImageFetch`.
    Fetch,
    /// A gather of one component of four texels.
    Gather {
        /// The component, unless it compares against the reference.
        component: Option<Reg>,
        /// Whether it compares against the reference.
        dref: bool,
    },
    /// `OpImageRead`.
    Read,
    /// A texel written; the components it lacks are zero.
    Write {
        /// The texel.
        texel: Reg,
        /// Its components.
        components: u8,
    },
    /// `OpImageQuerySizeLod`.
    QuerySizeLod {
        /// The level.
        lod: Reg,
    },
    /// `OpImageQuerySize`.
    QuerySize,
    /// `OpImageQueryLevels`.
    QueryLevels,
    /// `OpImageQuerySamples`.
    QuerySamples,
    /// `OpImageQueryLod`.
    QueryLod,
}

/// The optional operands of an image operation, each a register where
/// given.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ImageOperands {
    /// The depth reference.
    pub dref: Option<Reg>,
    /// The level-of-detail bias.
    pub bias: Option<Reg>,
    /// The level of detail.
    pub lod: Option<Reg>,
    /// The derivatives along x then y, each `coords - layered` floats.
    pub grad: Option<(Reg, Reg)>,
    /// The texel offset.
    pub offset: Option<Reg>,
    /// Four offsets of a gather, each two signed integers.
    pub offsets: Option<Reg>,
    /// The sample.
    pub sample: Option<Reg>,
}

// A shader holds up to the instruction budget of these, each as large as the
// largest variant.
const _: () = assert!(size_of::<Inst>() <= 40);

/// One instruction.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Inst {
    /// Words copied.
    Copy {
        /// Where they go.
        dst: Reg,
        /// Where they are.
        src: Reg,
        /// How many.
        words: u32,
    },
    /// Words zeroed.
    Zero {
        /// The first.
        dst: Reg,
        /// How many.
        words: u32,
    },
    /// An operation of one operand over its components.
    Map1 {
        /// The operation.
        op: Op1,
        /// Each component's scalar.
        num: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// The operand.
        a: Reg,
    },
    /// An operation of two operands over their components.
    Map2 {
        /// The operation.
        op: Op2,
        /// Each component's scalar.
        num: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// The first operand.
        a: Reg,
        /// The second.
        b: Reg,
    },
    /// An operation of three operands over their components.
    Map3 {
        /// The operation.
        op: Op3,
        /// Each component's scalar.
        num: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// The first operand.
        a: Reg,
        /// The second.
        b: Reg,
        /// The third.
        c: Reg,
    },
    /// Each component of `a` shifted by the matching component of `b`.
    Shift {
        /// The shift.
        op: Shift,
        /// Each component's scalar.
        num: Num,
        /// Each count's scalar.
        by: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// What is shifted.
        a: Reg,
        /// By how much.
        b: Reg,
    },
    /// A comparison of each component, answering Booleans.
    Compare {
        /// The comparison.
        op: Cmp,
        /// Each component's scalar.
        num: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// The first operand.
        a: Reg,
        /// The second.
        b: Reg,
    },
    /// A conversion of each component.
    Convert {
        /// The conversion.
        op: Conv,
        /// The scalar converted from.
        from: Num,
        /// The scalar converted to.
        to: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// What is converted.
        a: Reg,
    },
    /// `a` where `cond` holds and `b` where it does not: a Boolean for the
    /// whole value where `per` is `words`, else one per `per`-word component.
    Select {
        /// The result.
        dst: Reg,
        /// What decides.
        cond: Reg,
        /// Where it holds.
        a: Reg,
        /// Where it does not.
        b: Reg,
        /// The value's words.
        words: u32,
        /// Each component's words.
        per: u32,
    },
    /// Whether all, or any, of a Boolean vector's components hold.
    AnyAll {
        /// All rather than any.
        all: bool,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// The vector.
        a: Reg,
    },
    /// An operation over whole vectors and matrices of floats.
    Linear {
        /// The operation.
        op: Linear,
        /// The floats' scalar.
        num: Num,
        /// The result.
        dst: Reg,
        /// The first operand.
        a: Reg,
        /// The second, where it takes one.
        b: Reg,
        /// The third, where it takes one.
        c: Reg,
    },
    /// A packing, or its reverse.
    Pack {
        /// The packing.
        op: Pack,
        /// The result.
        dst: Reg,
        /// What is packed or unpacked.
        a: Reg,
    },
    /// Two results of `count` components of `num`.
    Wide {
        /// The operation.
        op: Wide,
        /// Each component's scalar.
        num: Num,
        /// How many components.
        count: u32,
        /// The first result.
        dst: Reg,
        /// The second.
        second: Reg,
        /// The first operand.
        a: Reg,
        /// The second, where it takes one.
        b: Reg,
    },
    /// `base` and, to insert, `insert`, over bits `offset..offset + bits`.
    BitField {
        /// The operation.
        op: BitField,
        /// Each component's scalar.
        num: Num,
        /// The scalar of `offset`.
        by: Num,
        /// The scalar of `bits`.
        bits_by: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// The integer.
        base: Reg,
        /// What is inserted, where it inserts.
        insert: Reg,
        /// The first bit.
        offset: Reg,
        /// How many bits.
        bits: Reg,
    },
    /// `a` scaled by two to the integer `b`'s power.
    Ldexp {
        /// Each component's scalar.
        num: Num,
        /// The exponent's scalar.
        by: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// The significand.
        a: Reg,
        /// The exponent.
        b: Reg,
    },
    /// Component `index` of a vector; zero past its end.
    Extract {
        /// The result.
        dst: Reg,
        /// The vector.
        vector: Reg,
        /// The index.
        index: Reg,
        /// The index's scalar.
        by: Num,
        /// The vector's components.
        count: u32,
        /// Each component's words.
        per: u32,
    },
    /// A vector with component `index` replaced by `value`, unchanged past
    /// its end.
    Insert {
        /// The result.
        dst: Reg,
        /// The vector.
        vector: Reg,
        /// The component.
        value: Reg,
        /// The index.
        index: Reg,
        /// The index's scalar.
        by: Num,
        /// The vector's components.
        count: u32,
        /// Each component's words.
        per: u32,
    },
    /// The pointer `base` walked through `steps`, a range of
    /// [`Shader::steps`].
    Chain {
        /// The result.
        dst: Reg,
        /// The pointer.
        base: Reg,
        /// Its steps.
        steps: (u32, u32),
    },
    /// A load through `ptr` laid out as its plan says.
    Load {
        /// The result.
        dst: Reg,
        /// What `ptr` is rooted in.
        root: Root,
        /// The pointer: its descriptor element and byte offset.
        ptr: Reg,
        /// Its plan, by its place in [`Shader::plans`].
        plan: u32,
    },
    /// A store through `ptr` laid out as its plan says.
    Store {
        /// What is stored.
        src: Reg,
        /// What `ptr` is rooted in.
        root: Root,
        /// The pointer: its descriptor element and byte offset.
        ptr: Reg,
        /// Its plan, by its place in [`Shader::plans`].
        plan: u32,
    },
    /// The elements of the runtime array closing the block `ptr` points to.
    ArrayLength {
        /// The result.
        dst: Reg,
        /// What `ptr` is rooted in.
        root: Root,
        /// The pointer.
        ptr: Reg,
        /// The bytes of the block before the array.
        offset: u32,
        /// Each element's bytes.
        stride: u32,
    },
    /// An atomic read-modify-write of the word `ptr` points to.
    Atomic {
        /// The operation.
        op: Atomic,
        /// How it is ordered.
        order: Order,
        /// What `ptr` is rooted in.
        root: Root,
        /// The pointer.
        ptr: Reg,
        /// What the word held, where it answers that.
        dst: Reg,
        /// The value, or a compare-exchange's new value.
        a: Reg,
        /// A compare-exchange's comparand, else `a`.
        b: Reg,
    },
    /// A pointer to a texel of a storage image.
    TexelPointer {
        /// The result.
        dst: Reg,
        /// The image's binding.
        image: u32,
        /// Its declared shape.
        shape: ImageShape,
        /// Its descriptor element.
        handle: Reg,
        /// The coordinate.
        coord: Reg,
        /// Its components.
        coords: u8,
        /// The sample.
        sample: Reg,
    },
    /// The image operation at this place in [`Shader::images`].
    Image(u32),
    /// A subgroup operation.
    Group {
        /// The operation.
        op: Group,
        /// The result.
        dst: Reg,
        /// The value.
        a: Reg,
        /// The lane or bit it names, where it names one, else `a`.
        b: Reg,
    },
    /// A derivative of each component across a quad.
    Derivative {
        /// Which.
        op: Derivative,
        /// Whether each lane takes its own rather than its quad's.
        fine: bool,
        /// Each component's scalar.
        num: Num,
        /// How many components.
        count: u32,
        /// The result.
        dst: Reg,
        /// The value.
        a: Reg,
    },
    /// A memory barrier.
    Fence(Order),
}

/// How an instruction or a terminator names a register.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Named {
    /// Its words from the one named on: none for an operand its operation
    /// takes none of.
    pub words: u32,
    /// Whether it writes them.
    pub written: bool,
}

/// What a shader's instructions name registers through beside themselves.
#[derive(Debug)]
pub struct Parts<'a> {
    /// Every access chain's steps.
    pub steps: &'a mut [Step],
    /// Each image instruction's operation.
    pub images: &'a mut [Image],
    /// Each load and store's plan.
    pub plans: &'a [Plan],
}

/// The same, read alone.
#[derive(Copy, Clone, Debug)]
pub struct Beside<'a> {
    /// Every access chain's steps.
    pub steps: &'a [Step],
    /// Each image instruction's operation.
    pub images: &'a [Image],
    /// Each load and store's plan.
    pub plans: &'a [Plan],
}

impl Shader {
    /// The words its virtual registers take, each register's from its own first.
    #[must_use]
    pub fn virtual_words(&self) -> u32 {
        self.virtuals.last().map_or(0, |v| v.first + v.words)
    }

    /// What its instructions name registers through beside themselves.
    #[must_use]
    pub fn beside(&self) -> Beside<'_> {
        Beside {
            steps: &self.steps,
            images: &self.images,
            plans: &self.plans,
        }
    }
}

/// A walk over the registers an instruction names.
type Visitor<'v> = &'v mut dyn FnMut(&mut Reg, Named);

impl Step {
    /// The register it indexes by, and how many words of it.
    fn index(&mut self) -> Option<(&mut Reg, u32)> {
        match self {
            Self::Index { index, num, .. } | Self::Element { index, num } => {
                Some((index, num.words()))
            }
            Self::Bytes(_) => None,
        }
    }
}

fn read(f: Visitor<'_>, reg: &mut Reg, words: u32) {
    f(
        reg,
        Named {
            words,
            written: false,
        },
    );
}

fn write(f: Visitor<'_>, reg: &mut Reg, words: u32) {
    f(
        reg,
        Named {
            words,
            written: true,
        },
    );
}

/// The words of a pointer: its descriptor element and byte offset.
pub(crate) const POINTER_WORDS: u32 = 2;

impl Inst {
    /// Each register it names, as [`Self::visit`] has them, no more than read.
    pub fn names(mut self, beside: Beside<'_>, f: &mut dyn FnMut(Reg, Named)) {
        let mut seen = |reg: &mut Reg, named| f(*reg, named);
        match &mut self {
            Self::Chain { dst, base, steps } => {
                read(&mut seen, base, POINTER_WORDS);
                let taken = beside.steps.get(steps.0 as usize..steps.1 as usize);
                for &(mut step) in taken.into_iter().flatten() {
                    if let Some((index, words)) = step.index() {
                        read(&mut seen, index, words);
                    }
                }
                write(&mut seen, dst, POINTER_WORDS);
            }
            Self::Image(at) => {
                if let Some(&(mut image)) = beside.images.get(*at as usize) {
                    image.visit(&mut seen);
                }
            }
            other => other.visit(
                &mut Parts {
                    steps: &mut [],
                    images: &mut [],
                    plans: beside.plans,
                },
                &mut seen,
            ),
        }
    }

    /// Each register it names, every one it reads before those it writes: an
    /// access chain's step indices, an image operation's operands and what a
    /// load or store moves found through `parts`.
    #[expect(clippy::too_many_lines, reason = "one arm per instruction")]
    pub fn visit(&mut self, parts: &mut Parts<'_>, f: Visitor<'_>) {
        let plan_words = |plan: u32| parts.plans.get(plan as usize).map_or(0, Plan::words);
        match self {
            Inst::Copy { dst, src, words } => {
                read(f, src, *words);
                write(f, dst, *words);
            }
            Inst::Zero { dst, words } => write(f, dst, *words),
            Inst::Map1 {
                op,
                num,
                count,
                dst,
                a,
            } => {
                let words = *count * num.words();
                read(f, a, words);
                let answers = match op {
                    Op1::IsNan | Op1::IsInf => *count,
                    _ => words,
                };
                write(f, dst, answers);
            }
            Inst::Convert {
                from,
                to,
                count,
                dst,
                a,
                ..
            } => {
                read(f, a, *count * from.words());
                write(f, dst, *count * to.words());
            }
            Inst::AnyAll { count, dst, a, .. } => {
                read(f, a, *count);
                write(f, dst, 1);
            }
            Inst::Pack { op, dst, a } => {
                let [packed, words] = op.words();
                read(f, a, words);
                write(f, dst, packed);
            }
            Inst::Derivative {
                num, count, dst, a, ..
            } => {
                read(f, a, *count * num.words());
                write(f, dst, *count * num.words());
            }
            Inst::Map2 {
                num,
                count,
                dst,
                a,
                b,
                ..
            } => {
                let words = *count * num.words();
                read(f, a, words);
                read(f, b, words);
                write(f, dst, words);
            }
            Inst::Shift {
                num,
                by,
                count,
                dst,
                a,
                b,
                ..
            }
            | Inst::Ldexp {
                num,
                by,
                count,
                dst,
                a,
                b,
            } => {
                read(f, a, *count * num.words());
                read(f, b, *count * by.words());
                write(f, dst, *count * num.words());
            }
            Inst::Compare {
                num,
                count,
                dst,
                a,
                b,
                ..
            } => {
                read(f, a, *count * num.words());
                read(f, b, *count * num.words());
                write(f, dst, *count);
            }
            Inst::Group { op, dst, a, b } => {
                let [answers, value, named] = op.words();
                read(f, a, value);
                read(f, b, named);
                write(f, dst, answers);
            }
            Inst::Map3 {
                num,
                count,
                dst,
                a,
                b,
                c,
                ..
            } => {
                let words = *count * num.words();
                read(f, a, words);
                read(f, b, words);
                read(f, c, words);
                write(f, dst, words);
            }
            Inst::Linear {
                op,
                num,
                dst,
                a,
                b,
                c,
            } => {
                let [answers, x, y, z] = op.components();
                let third = match op {
                    Linear::Refract { eta, .. } => *eta,
                    _ => *num,
                };
                read(f, a, x * num.words());
                read(f, b, y * num.words());
                read(f, c, z * third.words());
                write(f, dst, answers * num.words());
            }
            Inst::Select {
                dst,
                cond,
                a,
                b,
                words,
                per,
            } => {
                read(f, cond, *words / (*per).max(1));
                read(f, a, *words);
                read(f, b, *words);
                write(f, dst, *words);
            }
            Inst::Wide {
                op,
                num,
                count,
                dst,
                second,
                a,
                b,
            } => {
                let words = *count * num.words();
                let (other, beside) = match op {
                    Wide::Modf => (0, words),
                    Wide::Frexp => (0, *count),
                    _ => (words, words),
                };
                read(f, a, words);
                read(f, b, other);
                write(f, dst, words);
                write(f, second, beside);
            }
            Inst::BitField {
                op,
                num,
                by,
                bits_by,
                count,
                dst,
                base,
                insert,
                offset,
                bits,
            } => {
                let words = *count * num.words();
                read(f, base, words);
                read(f, insert, if *op == BitField::Insert { words } else { 0 });
                read(f, offset, by.words());
                read(f, bits, bits_by.words());
                write(f, dst, words);
            }
            Inst::Extract {
                dst,
                vector,
                index,
                by,
                count,
                per,
            } => {
                read(f, vector, *count * *per);
                read(f, index, by.words());
                write(f, dst, *per);
            }
            Inst::Insert {
                dst,
                vector,
                value,
                index,
                by,
                count,
                per,
            } => {
                read(f, vector, *count * *per);
                read(f, value, *per);
                read(f, index, by.words());
                write(f, dst, *count * *per);
            }
            Inst::Chain { dst, base, steps } => {
                read(f, base, POINTER_WORDS);
                let taken = parts.steps.get_mut(steps.0 as usize..steps.1 as usize);
                let taken = taken.into_iter().flatten().filter_map(Step::index);
                for (index, words) in taken {
                    read(f, index, words);
                }
                write(f, dst, POINTER_WORDS);
            }
            Inst::Load { dst, ptr, plan, .. } => {
                read(f, ptr, POINTER_WORDS);
                write(f, dst, plan_words(*plan));
            }
            Inst::ArrayLength { dst, ptr, .. } => {
                read(f, ptr, POINTER_WORDS);
                write(f, dst, 1);
            }
            Inst::Store { src, ptr, plan, .. } => {
                read(f, src, plan_words(*plan));
                read(f, ptr, POINTER_WORDS);
            }
            Inst::Atomic {
                op, ptr, dst, a, b, ..
            } => {
                let value = !matches!(op, Atomic::Load | Atomic::Increment | Atomic::Decrement);
                read(f, ptr, POINTER_WORDS);
                read(f, a, u32::from(value));
                read(f, b, u32::from(*op == Atomic::CompareExchange));
                write(f, dst, 1);
            }
            Inst::TexelPointer {
                dst,
                shape,
                handle,
                coord,
                coords,
                sample,
                ..
            } => {
                read(f, handle, 1);
                read(f, coord, u32::from(*coords));
                read(f, sample, u32::from(shape.multisampled));
                write(f, dst, POINTER_WORDS);
            }
            Inst::Image(at) => {
                if let Some(image) = parts.images.get_mut(*at as usize) {
                    image.visit(f);
                }
            }
            Inst::Fence(_) => {}
        }
    }
}

impl ImageDim {
    /// The axes a position within one of its layers has: a cube's direction's
    /// three.
    const fn axes(self) -> u32 {
        match self {
            Self::D1 | Self::Buffer => 1,
            Self::D2 => 2,
            Self::D3 | Self::Cube => 3,
        }
    }
}

impl Image {
    /// The words of its result.
    #[must_use]
    pub const fn answers(&self) -> u8 {
        match self.op {
            ImageOp::Write { .. } => 0,
            ImageOp::Sample { dref: true, .. } | ImageOp::QueryLevels | ImageOp::QuerySamples => 1,
            ImageOp::QueryLod => 2,
            // A size is answered as a coordinate of so many components.
            ImageOp::QuerySizeLod { .. } | ImageOp::QuerySize => self.coords,
            ImageOp::Sample { .. } | ImageOp::Fetch | ImageOp::Gather { .. } | ImageOp::Read => 4,
        }
    }

    fn visit(&mut self, f: Visitor<'_>) {
        read(f, &mut self.handle, 1 + u32::from(self.sampler.is_some()));
        let coord = match self.op {
            ImageOp::QuerySizeLod { .. }
            | ImageOp::QuerySize
            | ImageOp::QueryLevels
            | ImageOp::QuerySamples => 0,
            _ => u32::from(self.coords),
        };
        read(f, &mut self.coord, coord);
        let axes = self.shape.dim.axes();
        let o = &mut self.operands;
        for (reg, words) in [
            (&mut o.dref, 1),
            (&mut o.bias, 1),
            (&mut o.lod, 1),
            (&mut o.offset, axes),
            (&mut o.offsets, GATHERED_OFFSET_WORDS),
            (&mut o.sample, 1),
        ] {
            if let Some(reg) = reg {
                read(f, reg, words);
            }
        }
        if let Some((x, y)) = &mut o.grad {
            read(f, x, axes);
            read(f, y, axes);
        }
        match &mut self.op {
            ImageOp::Write { texel, components } => read(f, texel, u32::from(*components)),
            ImageOp::Gather {
                component: Some(component),
                ..
            } => read(f, component, 1),
            ImageOp::QuerySizeLod { lod } => read(f, lod, 1),
            _ => {}
        }
        let answers = u32::from(self.answers());
        if answers > 0 {
            write(f, &mut self.dst, answers);
        }
    }
}

/// The words of a gather's four offsets, each of two components.
const GATHERED_OFFSET_WORDS: u32 = 8;

impl Term {
    /// Each register it names, an edge's copies writing their destinations.
    pub fn visit(&mut self, f: Visitor<'_>) {
        let edge = |e: &mut Edge, f: Visitor<'_>| {
            for m in &mut e.copies {
                read(f, &mut m.from, m.words);
                write(f, &mut m.to, m.words);
            }
        };
        match self {
            Term::Branch(e) | Term::Barrier(e) => edge(e, f),
            Term::Conditional { cond, then, other } => {
                read(f, cond, 1);
                edge(then, f);
                edge(other, f);
            }
            Term::Switch {
                selector,
                wide,
                edges,
                ..
            } => {
                read(f, selector, 1 + u32::from(*wide));
                for e in edges {
                    edge(e, f);
                }
            }
            Term::Exit | Term::Kill => {}
        }
    }

    /// Each edge its lanes leave by.
    pub fn edges(&self) -> impl Iterator<Item = &Edge> {
        let (one, two, many): (Option<&Edge>, Option<&Edge>, &[Edge]) = match self {
            Self::Branch(edge) | Self::Barrier(edge) => (Some(edge), None, &[]),
            Self::Conditional { then, other, .. } => (Some(then), Some(other), &[]),
            Self::Switch { edges, .. } => (None, None, edges),
            Self::Exit | Self::Kill => (None, None, &[]),
        };
        one.into_iter().chain(two).chain(many)
    }

    /// [`Self::edges`], each to be changed.
    pub fn edges_mut(&mut self) -> impl Iterator<Item = &mut Edge> {
        let (one, two, many): (Option<&mut Edge>, Option<&mut Edge>, &mut [Edge]) = match self {
            Self::Branch(edge) | Self::Barrier(edge) => (Some(edge), None, &mut []),
            Self::Conditional { then, other, .. } => (Some(then), Some(other), &mut []),
            Self::Switch { edges, .. } => (None, None, edges),
            Self::Exit | Self::Kill => (None, None, &mut []),
        };
        one.into_iter().chain(two).chain(many)
    }
}

/// A block: its instructions, then where its lanes go.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Block {
    /// Its instructions, in order.
    pub insts: Vec<Inst>,
    /// Where its lanes go next.
    pub term: Term,
}

/// Where a block's lanes go next.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Term {
    /// Along one edge.
    Branch(Edge),
    /// Along one edge where a Boolean holds and another where it does not.
    Conditional {
        /// The Boolean.
        cond: Reg,
        /// Where it holds.
        then: Edge,
        /// Where it does not.
        other: Edge,
    },
    /// Along the edge of the selector's case, else the default's.
    Switch {
        /// The selector, zero-extended where it is narrow.
        selector: Reg,
        /// Whether it is 64 bits wide.
        wide: bool,
        /// One edge for each block it reaches.
        edges: Vec<Edge>,
        /// Each case's literal, as the selector holds it, and its edge.
        cases: Vec<(u64, u32)>,
        /// The default's edge.
        default: u32,
    },
    /// The lanes end: their entry point returned or reached what cannot be.
    Exit,
    /// The lanes are discarded: a fragment's kill or termination.
    Kill,
    /// A barrier across the workgroup's lanes, then the edge.
    Barrier(Edge),
}

/// An edge: the block it reaches, by its place, and its phis' copies, one
/// parallel move a back end sequences in its own places.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Edge {
    /// The block.
    pub target: u32,
    /// The copies, every source read before any destination is written.
    pub copies: Vec<Move<Reg>>,
}

/// A loop: its header's block, and its continue construct's last.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Loop {
    /// The header.
    pub header: u32,
    /// The continue construct's last block.
    pub end: u32,
}

/// A virtual register: a value's words.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Virtual {
    /// Its first word past [`VIRTUAL`].
    pub first: u32,
    /// Its words, one at least.
    pub words: u32,
    /// Whether its class is uniform.
    pub uniform: bool,
}

/// The virtual register `reg` is a word of, by its place in `virtuals`, or
/// `None` for a constant's or any register past them.
#[must_use]
pub fn virtual_index(virtuals: &[Virtual], reg: Reg) -> Option<usize> {
    let slot = reg.slot();
    if !(VIRTUAL..VIRTUAL + MAX_VIRTUAL_WORDS).contains(&slot) {
        return None;
    }
    let word = slot - VIRTUAL;
    let after = virtuals.partition_point(|v| v.first <= word);
    let index = after.checked_sub(1)?;
    let held = virtuals.get(index)?;
    (word < held.first + held.words).then_some(index)
}

/// A built-in written into the lanes' memory before they run.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Given {
    /// Which.
    pub which: Builtin,
    /// Where.
    pub root: Root,
}

/// A built-in a vertex or fragment stage's fixed function feeds its
/// invocations or takes from them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Fixed {
    /// `VertexIndex`.
    VertexIndex,
    /// `InstanceIndex`.
    InstanceIndex,
    /// `Position`.
    Position,
    /// `PointSize`.
    PointSize,
    /// `FragCoord`.
    FragCoord,
    /// `FrontFacing`.
    FrontFacing,
    /// `PointCoord`.
    PointCoord,
    /// `SampleMask`.
    SampleMask,
    /// `SampleId`.
    SampleId,
    /// `SamplePosition`.
    SamplePosition,
    /// `FragDepth`.
    FragDepth,
}

/// What a port carries: a fixed-function built-in, or a location's run of
/// components under a fragment output's blend index.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Carries {
    /// A built-in.
    Fixed(Fixed),
    /// A location's components.
    Located {
        /// The location.
        location: u32,
        /// Its first component.
        component: u32,
        /// A fragment output's blend index.
        index: u32,
    },
}

/// A value a vertex or fragment invocation is fed or gives back: words of
/// each lane's private memory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Port {
    /// What it carries.
    pub carries: Carries,
    /// Its first word.
    pub first: u32,
    /// How many.
    pub words: u32,
}

/// An entry point lowered: what every back end lowers from.
#[derive(Debug)]
pub struct Shader {
    /// The blocks in structured order: each construct's before its merge, a
    /// loop's construct before its continue construct before its merge, and
    /// each block after every block branching to it but round a loop, so
    /// every edge but a loop's back edge leads forward.
    pub blocks: Vec<Block>,
    /// The loops among them.
    pub loops: Vec<Loop>,
    /// Each virtual register, in the order of its words.
    pub virtuals: Vec<Virtual>,
    /// Every access chain's steps.
    pub steps: Vec<Step>,
    /// Each image instruction's operation, apart so every instruction is
    /// not as large as the largest.
    pub images: Vec<Image>,
    /// Each load and store's plan, made once for each type and layout.
    pub plans: Vec<Plan>,
    /// The scalars of every explicit-layout plan.
    pub scalars: Vec<Scalar>,
    /// The bindings it reaches, by set and binding.
    pub bindings: Vec<Binding>,
    /// The built-ins its lanes are given.
    pub given: Vec<Given>,
    /// What a vertex or fragment stage's fixed function feeds it before its
    /// lanes run.
    pub inputs: Vec<Port>,
    /// What the fixed function reads back after.
    pub outputs: Vec<Port>,
    /// The constants' words: the uniform registers below [`VIRTUAL`].
    pub constants: Vec<u32>,
    /// The words of private memory each lane uses.
    pub private_words: u32,
    /// The words of shared memory the lanes run together use.
    pub shared_words: u32,
    /// The words of workgroup memory a workgroup uses.
    pub workgroup_words: u32,
    /// The workgroup size it was lowered for.
    pub workgroup_size: [u32; 3],
}

impl Shader {
    /// An empty shader for workgroups of `workgroup_size`.
    pub(crate) const fn new(workgroup_size: [u32; 3]) -> Self {
        Self {
            blocks: Vec::new(),
            loops: Vec::new(),
            virtuals: Vec::new(),
            steps: Vec::new(),
            images: Vec::new(),
            plans: Vec::new(),
            scalars: Vec::new(),
            bindings: Vec::new(),
            given: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            constants: Vec::new(),
            private_words: 0,
            shared_words: 0,
            workgroup_words: 0,
            workgroup_size,
        }
    }
}
