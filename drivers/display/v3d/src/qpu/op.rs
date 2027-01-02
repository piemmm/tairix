//! The two ALUs' operations, and where each sits in the encoding.

use super::Unit;

/// How an operation fills its ALU's opcode and its two mux fields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Form {
    /// `base + (pack << 4) + (a << 2) + b`, both operands 32-bit floats by
    /// their unpack codes, their order free or one the opcode tells apart.
    FloatPair { base: u8, order: Order },
    /// `0b0011_0000 | (a << 2) | b`, each unpack none, low or high.
    PackHalves,
    /// One opcode, both muxes operands.
    Pair(u8),
    /// One opcode, mux B naming the operation and mux A its operand.
    Unary { opcode: u8, b: u8 },
    /// `vpmsetup`: opcode 187 with mux B 3, its operand never `r0`, which
    /// names `flnafirst` instead.
    VpmSetup,
    /// One opcode, both muxes naming the operation.
    Nullary { opcode: u8, b: u8, a: u8 },
    /// `0b1111_0000 | (unpack << 2) | group`, the unpack none, low or high,
    /// and mux B `select + pack`.
    Round { group: u8, select: u8 },
    /// As [`Form::Round`], with mux B `select` and no pack.
    Convert { group: u8, select: u8 },
    /// Opcode 252, mux B `select + pack`, no unpack.
    FromInt { select: u8 },
    /// `base + unpack`, operand A a pair of 16-bit floats.
    HalfPair(u8),
    /// The multiply ALU's `fmov`: opcode 14, mux B `(pack << 2) | unpack`
    /// for no pack or low; opcode 15, mux B the unpack, for high.
    FloatMove,
}

impl Form {
    /// The operands the form reads.
    pub(super) const fn sources(self) -> u8 {
        match self {
            Self::FloatPair { .. } | Self::PackHalves | Self::Pair(_) | Self::HalfPair(_) => 2,
            Self::Unary { .. }
            | Self::VpmSetup
            | Self::Round { .. }
            | Self::Convert { .. }
            | Self::FromInt { .. }
            | Self::FloatMove => 1,
            Self::Nullary { .. } => 0,
        }
    }
}

/// Which operand order a [`Form::FloatPair`] operation takes, by each
/// operand's `unpack * 8 + mux`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Order {
    /// Either.
    Free,
    /// The first no greater than the second.
    Ascending,
    /// The first greater than the second.
    Descending,
}

/// What an operation's write address and magic bit hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Writes {
    /// Its destination, a register or a magic address.
    Dest,
    /// A register-file destination, the magic bit fixed: set by the loads
    /// from the VPM's output segment to name it.
    Register { magic: bool },
    /// No destination: the address names which store, the magic bit clear.
    Store(u8),
    /// No destination: the address magic `nop`.
    Nothing,
}

/// An operation one of the two ALUs performs.
pub(super) trait Operation: Copy + Eq + 'static {
    /// The ALU.
    const UNIT: Unit;
    /// Every operation it has.
    const OPS: &'static [Self];
    /// Where it sits in the encoding.
    fn form(self) -> Form;
    /// What its write address holds.
    fn writes(self) -> Writes;
}

/// An add-ALU operation of the V3D 4.2.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum AddOp {
    /// Float add.
    FAdd,
    /// The second float add, told from `fadd` by its operands' order.
    FAddNf,
    /// Two floats as 16-bit floats, the first in the low half and the second
    /// in the high.
    VfPack,
    /// Integer add.
    Add,
    /// Integer subtract.
    Sub,
    /// Float subtract.
    FSub,
    /// Signed minimum.
    Min,
    /// Signed maximum.
    Max,
    /// Unsigned minimum.
    UMin,
    /// Unsigned maximum.
    UMax,
    /// Shift left.
    Shl,
    /// Logical shift right.
    Shr,
    /// Arithmetic shift right.
    Asr,
    /// Rotate right.
    Ror,
    /// Float minimum.
    FMin,
    /// Float maximum.
    FMax,
    /// Minimum of each half of two pairs of 16-bit floats.
    VfMin,
    /// Bitwise and.
    And,
    /// Bitwise or.
    Or,
    /// Bitwise exclusive or.
    Xor,
    /// Add of packed integers.
    VAdd,
    /// Subtract of packed integers.
    VSub,
    /// Bitwise not.
    Not,
    /// Integer negate.
    Neg,
    /// Push flag A from the operand.
    FlaPush,
    /// Push flag B from the operand.
    FlbPush,
    /// Pop the flags.
    FlPop,
    /// Reciprocal, written directly.
    Recip,
    /// Set the multisample flags.
    SetMsf,
    /// Set the reverse flag.
    SetRevf,
    /// Nothing.
    Nop,
    /// The thread's index.
    Tidx,
    /// The lane's index.
    Eidx,
    /// The link register.
    Lr,
    /// Each lane's flag A.
    VfLa,
    /// Each lane's flag A, inverted.
    VfLna,
    /// Each lane's flag B.
    VfLb,
    /// Each lane's flag B, inverted.
    VfLnb,
    /// The fragment's x coordinate as a float.
    FxCd,
    /// The fragment's x coordinate as an integer.
    XCd,
    /// The fragment's y coordinate as a float.
    FyCd,
    /// The fragment's y coordinate as an integer.
    YCd,
    /// The multisample flags.
    Msf,
    /// The reverse flag.
    Revf,
    /// The instance's index.
    Iid,
    /// The sample's index.
    SampId,
    /// The barrier's index.
    BarrierId,
    /// Wait for the TMU's writes.
    TmuWt,
    /// Wait for the VPM's writes.
    VpmWt,
    /// Whether the lane is the first whose flag A is set.
    FlaFirst,
    /// Whether the lane is the first whose flag A is clear.
    FlnaFirst,
    /// Set up the VPM.
    VpmSetup,
    /// Load from the VPM's input segment, by vertex.
    LdVpmVIn,
    /// Load from the VPM's output segment, by vertex.
    LdVpmVOut,
    /// Load from the VPM's input segment, by dword.
    LdVpmDIn,
    /// Load from the VPM's output segment, by dword.
    LdVpmDOut,
    /// Load from the VPM, by primitive.
    LdVpmP,
    /// Reciprocal square root, written directly.
    Rsqrt,
    /// Base-2 exponential, written directly.
    Exp,
    /// Base-2 logarithm, written directly.
    Log,
    /// Sine, written directly.
    Sin,
    /// The second reciprocal square root, written directly.
    Rsqrt2,
    /// Load from the VPM's input segment, generally addressed.
    LdVpmGIn,
    /// Load from the VPM's output segment, generally addressed.
    LdVpmGOut,
    /// Float compare.
    FCmp,
    /// Maximum of each half of two pairs of 16-bit floats.
    VfMax,
    /// Round to nearest even.
    FRound,
    /// Float to signed integer, to nearest even.
    FToIn,
    /// Round toward zero.
    FTrunc,
    /// Float to signed integer, toward zero.
    FToIz,
    /// Round down.
    FFloor,
    /// Float to unsigned integer, toward zero.
    FToUz,
    /// Round up.
    FCeil,
    /// Float to a coverage mask.
    FToC,
    /// Derivative across x.
    FDx,
    /// Derivative across y.
    FDy,
    /// Store to the VPM, by vertex.
    StVpmV,
    /// Store to the VPM, by dword.
    StVpmD,
    /// Store to the VPM, by primitive.
    StVpmP,
    /// Signed integer to float.
    IToF,
    /// Leading zeros.
    Clz,
    /// Unsigned integer to float.
    UToF,
}

impl AddOp {
    /// Whether the SFU performs it, its result landing in its register during the next
    /// instruction, which stalls where it reads it.
    #[must_use]
    pub const fn is_sfu(self) -> bool {
        matches!(
            self,
            Self::Recip | Self::Rsqrt | Self::Exp | Self::Log | Self::Sin | Self::Rsqrt2
        )
    }

    /// Every add operation.
    pub const ALL: [Self; core::mem::variant_count::<Self>()] = [
        Self::FAdd,
        Self::FAddNf,
        Self::VfPack,
        Self::Add,
        Self::Sub,
        Self::FSub,
        Self::Min,
        Self::Max,
        Self::UMin,
        Self::UMax,
        Self::Shl,
        Self::Shr,
        Self::Asr,
        Self::Ror,
        Self::FMin,
        Self::FMax,
        Self::VfMin,
        Self::And,
        Self::Or,
        Self::Xor,
        Self::VAdd,
        Self::VSub,
        Self::Not,
        Self::Neg,
        Self::FlaPush,
        Self::FlbPush,
        Self::FlPop,
        Self::Recip,
        Self::SetMsf,
        Self::SetRevf,
        Self::Nop,
        Self::Tidx,
        Self::Eidx,
        Self::Lr,
        Self::VfLa,
        Self::VfLna,
        Self::VfLb,
        Self::VfLnb,
        Self::FxCd,
        Self::XCd,
        Self::FyCd,
        Self::YCd,
        Self::Msf,
        Self::Revf,
        Self::Iid,
        Self::SampId,
        Self::BarrierId,
        Self::TmuWt,
        Self::VpmWt,
        Self::FlaFirst,
        Self::FlnaFirst,
        Self::VpmSetup,
        Self::LdVpmVIn,
        Self::LdVpmVOut,
        Self::LdVpmDIn,
        Self::LdVpmDOut,
        Self::LdVpmP,
        Self::Rsqrt,
        Self::Exp,
        Self::Log,
        Self::Sin,
        Self::Rsqrt2,
        Self::LdVpmGIn,
        Self::LdVpmGOut,
        Self::FCmp,
        Self::VfMax,
        Self::FRound,
        Self::FToIn,
        Self::FTrunc,
        Self::FToIz,
        Self::FFloor,
        Self::FToUz,
        Self::FCeil,
        Self::FToC,
        Self::FDx,
        Self::FDy,
        Self::StVpmV,
        Self::StVpmD,
        Self::StVpmP,
        Self::IToF,
        Self::Clz,
        Self::UToF,
    ];

    /// Its name in Mesa's notation.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::FAdd => "fadd",
            Self::FAddNf => "faddnf",
            Self::VfPack => "vfpack",
            Self::Add => "add",
            Self::Sub => "sub",
            Self::FSub => "fsub",
            Self::Min => "min",
            Self::Max => "max",
            Self::UMin => "umin",
            Self::UMax => "umax",
            Self::Shl => "shl",
            Self::Shr => "shr",
            Self::Asr => "asr",
            Self::Ror => "ror",
            Self::FMin => "fmin",
            Self::FMax => "fmax",
            Self::VfMin => "vfmin",
            Self::And => "and",
            Self::Or => "or",
            Self::Xor => "xor",
            Self::VAdd => "vadd",
            Self::VSub => "vsub",
            Self::Not => "not",
            Self::Neg => "neg",
            Self::FlaPush => "flapush",
            Self::FlbPush => "flbpush",
            Self::FlPop => "flpop",
            Self::Recip => "recip",
            Self::SetMsf => "setmsf",
            Self::SetRevf => "setrevf",
            Self::Nop => "nop",
            Self::Tidx => "tidx",
            Self::Eidx => "eidx",
            Self::Lr => "lr",
            Self::VfLa => "vfla",
            Self::VfLna => "vflna",
            Self::VfLb => "vflb",
            Self::VfLnb => "vflnb",
            Self::FxCd => "fxcd",
            Self::XCd => "xcd",
            Self::FyCd => "fycd",
            Self::YCd => "ycd",
            Self::Msf => "msf",
            Self::Revf => "revf",
            Self::Iid => "iid",
            Self::SampId => "sampid",
            Self::BarrierId => "barrierid",
            Self::TmuWt => "tmuwt",
            Self::VpmWt => "vpmwt",
            Self::FlaFirst => "flafirst",
            Self::FlnaFirst => "flnafirst",
            Self::VpmSetup => "vpmsetup",
            Self::LdVpmVIn => "ldvpmv_in",
            Self::LdVpmVOut => "ldvpmv_out",
            Self::LdVpmDIn => "ldvpmd_in",
            Self::LdVpmDOut => "ldvpmd_out",
            Self::LdVpmP => "ldvpmp",
            Self::Rsqrt => "rsqrt",
            Self::Exp => "exp",
            Self::Log => "log",
            Self::Sin => "sin",
            Self::Rsqrt2 => "rsqrt2",
            Self::LdVpmGIn => "ldvpmg_in",
            Self::LdVpmGOut => "ldvpmg_out",
            Self::FCmp => "fcmp",
            Self::VfMax => "vfmax",
            Self::FRound => "fround",
            Self::FToIn => "ftoin",
            Self::FTrunc => "ftrunc",
            Self::FToIz => "ftoiz",
            Self::FFloor => "ffloor",
            Self::FToUz => "ftouz",
            Self::FCeil => "fceil",
            Self::FToC => "ftoc",
            Self::FDx => "fdx",
            Self::FDy => "fdy",
            Self::StVpmV => "stvpmv",
            Self::StVpmD => "stvpmd",
            Self::StVpmP => "stvpmp",
            Self::IToF => "itof",
            Self::Clz => "clz",
            Self::UToF => "utof",
        }
    }

    /// Whether the encoding tells it from another operation only by its
    /// operands' order, so that encoding may give them in the other order.
    #[must_use]
    pub fn reorders_operands(self) -> bool {
        matches!(
            self.form(),
            Form::FloatPair {
                order: Order::Ascending | Order::Descending,
                ..
            }
        )
    }
}

impl Operation for AddOp {
    const UNIT: Unit = Unit::Add;
    const OPS: &'static [Self] = &Self::ALL;

    fn form(self) -> Form {
        let float = |base, order| Form::FloatPair { base, order };
        let round = |group, select| Form::Round { group, select };
        let convert = |group, select| Form::Convert { group, select };
        let unary = |b| Form::Unary { opcode: 186, b };
        let nullary = |b, a| Form::Nullary { opcode: 187, b, a };
        let load = |b| Form::Unary { opcode: 188, b };
        match self {
            Self::FAdd => float(0, Order::Ascending),
            Self::FAddNf => float(0, Order::Descending),
            Self::VfPack => Form::PackHalves,
            Self::Add => Form::Pair(56),
            Self::Sub => Form::Pair(60),
            Self::FSub => float(64, Order::Free),
            Self::Min => Form::Pair(120),
            Self::Max => Form::Pair(121),
            Self::UMin => Form::Pair(122),
            Self::UMax => Form::Pair(123),
            Self::Shl => Form::Pair(124),
            Self::Shr => Form::Pair(125),
            Self::Asr => Form::Pair(126),
            Self::Ror => Form::Pair(127),
            Self::FMin => float(128, Order::Ascending),
            Self::FMax => float(128, Order::Descending),
            Self::VfMin => Form::HalfPair(176),
            Self::And => Form::Pair(181),
            Self::Or => Form::Pair(182),
            Self::Xor => Form::Pair(183),
            Self::VAdd => Form::Pair(184),
            Self::VSub => Form::Pair(185),
            Self::Not => unary(0),
            Self::Neg => unary(1),
            Self::FlaPush => unary(2),
            Self::FlbPush => unary(3),
            Self::FlPop => unary(4),
            Self::Recip => unary(5),
            Self::SetMsf => unary(6),
            Self::SetRevf => unary(7),
            Self::Nop => nullary(0, 0),
            Self::Tidx => nullary(0, 1),
            Self::Eidx => nullary(0, 2),
            Self::Lr => nullary(0, 3),
            Self::VfLa => nullary(0, 4),
            Self::VfLna => nullary(0, 5),
            Self::VfLb => nullary(0, 6),
            Self::VfLnb => nullary(0, 7),
            Self::FxCd => nullary(1, 0),
            Self::XCd => nullary(1, 3),
            Self::FyCd => nullary(1, 4),
            Self::YCd => nullary(1, 7),
            Self::Msf => nullary(2, 0),
            Self::Revf => nullary(2, 1),
            Self::Iid => nullary(2, 2),
            Self::SampId => nullary(2, 3),
            Self::BarrierId => nullary(2, 4),
            Self::TmuWt => nullary(2, 5),
            Self::VpmWt => nullary(2, 6),
            Self::FlaFirst => nullary(2, 7),
            Self::FlnaFirst => nullary(3, 0),
            Self::VpmSetup => Form::VpmSetup,
            Self::LdVpmVIn | Self::LdVpmVOut => load(0),
            Self::LdVpmDIn | Self::LdVpmDOut => load(1),
            Self::LdVpmP => load(2),
            Self::Rsqrt => load(3),
            Self::Exp => load(4),
            Self::Log => load(5),
            Self::Sin => load(6),
            Self::Rsqrt2 => load(7),
            Self::LdVpmGIn | Self::LdVpmGOut => Form::Pair(189),
            Self::FCmp => float(192, Order::Free),
            Self::VfMax => Form::HalfPair(240),
            Self::FRound => round(1, 0),
            Self::FToIn => convert(1, 3),
            Self::FTrunc => round(1, 4),
            Self::FToIz => convert(1, 7),
            Self::FFloor => round(2, 0),
            Self::FToUz => convert(2, 3),
            Self::FCeil => round(2, 4),
            Self::FToC => convert(2, 7),
            Self::FDx => round(3, 0),
            Self::FDy => round(3, 4),
            Self::StVpmV | Self::StVpmD | Self::StVpmP => Form::Pair(248),
            Self::IToF => Form::FromInt { select: 0 },
            Self::Clz => Form::Unary { opcode: 252, b: 3 },
            Self::UToF => Form::FromInt { select: 4 },
        }
    }

    fn writes(self) -> Writes {
        match self {
            Self::Nop => Writes::Nothing,
            Self::LdVpmVIn | Self::LdVpmDIn | Self::LdVpmGIn | Self::LdVpmP => {
                Writes::Register { magic: false }
            }
            Self::LdVpmVOut | Self::LdVpmDOut | Self::LdVpmGOut => Writes::Register { magic: true },
            Self::StVpmV => Writes::Store(0),
            Self::StVpmD => Writes::Store(1),
            Self::StVpmP => Writes::Store(2),
            _ => Writes::Dest,
        }
    }
}

/// A multiply-ALU operation of the V3D 4.2.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MulOp {
    /// Integer add.
    Add,
    /// Integer subtract.
    Sub,
    /// Unsigned 24-bit multiply.
    UMul24,
    /// Multiply of each half of two pairs of 16-bit floats.
    VfMul,
    /// Signed 24-bit multiply.
    SMul24,
    /// Writes the register the next `umul24` completes a 32-bit multiply
    /// with.
    MultOp,
    /// Float move, through its unpack and pack.
    FMov,
    /// Nothing.
    Nop,
    /// Move.
    Mov,
    /// Float multiply.
    FMul,
}

impl MulOp {
    /// Every multiply operation.
    pub const ALL: [Self; core::mem::variant_count::<Self>()] = [
        Self::Add,
        Self::Sub,
        Self::UMul24,
        Self::VfMul,
        Self::SMul24,
        Self::MultOp,
        Self::FMov,
        Self::Nop,
        Self::Mov,
        Self::FMul,
    ];

    /// Its name in Mesa's notation.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Sub => "sub",
            Self::UMul24 => "umul24",
            Self::VfMul => "vfmul",
            Self::SMul24 => "smul24",
            Self::MultOp => "multop",
            Self::FMov => "fmov",
            Self::Nop => "nop",
            Self::Mov => "mov",
            Self::FMul => "fmul",
        }
    }
}

impl Operation for MulOp {
    const UNIT: Unit = Unit::Mul;
    const OPS: &'static [Self] = &Self::ALL;

    fn form(self) -> Form {
        match self {
            Self::Add => Form::Pair(1),
            Self::Sub => Form::Pair(2),
            Self::UMul24 => Form::Pair(3),
            Self::VfMul => Form::HalfPair(4),
            Self::SMul24 => Form::Pair(9),
            Self::MultOp => Form::Pair(10),
            Self::FMov => Form::FloatMove,
            Self::Nop => Form::Nullary {
                opcode: 15,
                b: 4,
                a: 0,
            },
            Self::Mov => Form::Unary { opcode: 15, b: 7 },
            Self::FMul => Form::FloatPair {
                base: 16,
                order: Order::Free,
            },
        }
    }

    fn writes(self) -> Writes {
        if self == Self::Nop {
            Writes::Nothing
        } else {
            Writes::Dest
        }
    }
}
