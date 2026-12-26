//! Registers, operands and how they are read, destinations and how results
//! are written.

use super::field::ADDRESS_BITS;

/// A register of the register file of the QPU running the instruction.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub struct Reg(u8);

impl Reg {
    /// The registers in the file, one for each read or write address.
    pub const COUNT: u8 = 1 << ADDRESS_BITS;

    /// Register `index`, if the file has one.
    #[must_use]
    pub const fn new(index: u8) -> Option<Self> {
        if index < Self::COUNT {
            Some(Self(index))
        } else {
            None
        }
    }

    /// The register a read or write address names, its bits past an
    /// address's width dropped.
    pub(super) const fn of_address(address: u8) -> Self {
        Self(address % Self::COUNT)
    }

    /// Its index in the file.
    #[must_use]
    pub const fn index(self) -> u8 {
        self.0
    }
}

/// The accumulators a thread has.
pub const ACCUMULATORS: usize = 6;

/// Where an ALU reads an operand: an accumulator, or the register file
/// through the instruction's first or second read address.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Mux {
    /// Accumulator `r0`.
    R0,
    /// Accumulator `r1`.
    R1,
    /// Accumulator `r2`.
    R2,
    /// Accumulator `r3`.
    R3,
    /// Accumulator `r4`.
    R4,
    /// Accumulator `r5`.
    R5,
    /// The register at the first read address.
    A,
    /// The second read address: a register, or a small immediate.
    B,
}

impl Mux {
    /// Every mux, by its code.
    pub const ALL: [Self; core::mem::variant_count::<Self>()] = [
        Self::R0,
        Self::R1,
        Self::R2,
        Self::R3,
        Self::R4,
        Self::R5,
        Self::A,
        Self::B,
    ];

    pub(super) const fn code(self) -> u8 {
        self as u8
    }

    /// The mux a three-bit field selects.
    pub(super) fn of(code: u8) -> Self {
        Self::ALL[usize::from(code & 7)]
    }

    /// The accumulator it reads, by its number, where it reads one.
    #[must_use]
    pub const fn accumulator(self) -> Option<u8> {
        match self {
            Self::R0 | Self::R1 | Self::R2 | Self::R3 | Self::R4 | Self::R5 => Some(self.code()),
            Self::A | Self::B => None,
        }
    }
}

/// How an operand's 32 bits are read.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Unpack {
    /// As they are.
    #[default]
    None,
    /// As a 32-bit float's absolute value.
    Abs,
    /// The low half, a 16-bit float, as a 32-bit float.
    L,
    /// The high half, a 16-bit float, as a 32-bit float.
    H,
    /// A 32-bit float converted to 16 bits, in both halves.
    Ff,
    /// The low half in both halves.
    Ll,
    /// The high half in both halves.
    Hh,
    /// The halves swapped.
    Swp,
}

impl Unpack {
    /// Every unpack.
    pub const ALL: [Self; core::mem::variant_count::<Self>()] = [
        Self::None,
        Self::Abs,
        Self::L,
        Self::H,
        Self::Ff,
        Self::Ll,
        Self::Hh,
        Self::Swp,
    ];

    /// The code a 32-bit float operand's unpack takes.
    pub(super) const fn float_code(self) -> Option<u8> {
        match self {
            Self::Abs => Some(0),
            Self::None => Some(1),
            Self::L => Some(2),
            Self::H => Some(3),
            Self::Ff | Self::Ll | Self::Hh | Self::Swp => None,
        }
    }

    /// The unpack a 32-bit float operand's two-bit code names.
    pub(super) const fn of_float(code: u8) -> Self {
        match code & 3 {
            0 => Self::Abs,
            1 => Self::None,
            2 => Self::L,
            _ => Self::H,
        }
    }

    /// The code a pair of 16-bit floats' unpack takes.
    pub(super) const fn half_code(self) -> Option<u8> {
        match self {
            Self::None => Some(0),
            Self::Ff => Some(1),
            Self::Ll => Some(2),
            Self::Hh => Some(3),
            Self::Swp => Some(4),
            Self::Abs | Self::L | Self::H => None,
        }
    }

    /// The unpack a pair of 16-bit floats' code names, if any.
    pub(super) const fn of_half(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::None),
            1 => Some(Self::Ff),
            2 => Some(Self::Ll),
            3 => Some(Self::Hh),
            4 => Some(Self::Swp),
            _ => None,
        }
    }
}

/// An operand: where it is read, and how.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Input {
    /// Where.
    pub mux: Mux,
    /// How.
    pub unpack: Unpack,
}

impl From<Mux> for Input {
    fn from(mux: Mux) -> Self {
        Self {
            mux,
            unpack: Unpack::None,
        }
    }
}

/// How a float result is written.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Pack {
    /// As a 32-bit float.
    #[default]
    None,
    /// As a 16-bit float into the low half, the high half kept.
    L,
    /// As a 16-bit float into the high half, the low half kept.
    H,
}

impl Pack {
    pub(super) const fn code(self) -> u8 {
        self as u8
    }

    /// The pack a code names, if any.
    pub(super) const fn of(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::None),
            1 => Some(Self::L),
            2 => Some(Self::H),
            _ => None,
        }
    }
}

/// A magic write address: an accumulator, or a unit a write starts or feeds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum Magic {
    /// Accumulator `r0`.
    R0 = 0,
    /// Accumulator `r1`.
    R1 = 1,
    /// Accumulator `r2`.
    R2 = 2,
    /// Accumulator `r3`.
    R3 = 3,
    /// Accumulator `r4`.
    R4 = 4,
    /// Accumulator `r5`, every lane of a quad the value of its first.
    R5 = 5,
    /// Nowhere: the result is dropped.
    Nop = 6,
    /// The tile buffer.
    Tlb = 7,
    /// The tile buffer, configured by the next uniform.
    Tlbu = 8,
    /// The address `ldunifa` loads from.
    Unifa = 9,
    /// The TMU register Mesa names `tmul`.
    Tmul = 10,
    /// Data a TMU write stores.
    Tmud = 11,
    /// A general-memory address, starting the TMU access.
    Tmua = 12,
    /// A general-memory address, starting the TMU access the next uniform
    /// configures.
    Tmuau = 13,
    /// The VPM.
    Vpm = 14,
    /// The VPM, set up by the next uniform.
    Vpmu = 15,
    /// A synchronisation request.
    Sync = 16,
    /// A synchronisation request, its argument the next uniform.
    Syncu = 17,
    /// A workgroup barrier.
    Syncb = 18,
    /// The reciprocal unit.
    Recip = 19,
    /// The reciprocal-square-root unit.
    Rsqrt = 20,
    /// The base-2 exponential unit.
    Exp = 21,
    /// The base-2 logarithm unit.
    Log = 22,
    /// The sine unit.
    Sin = 23,
    /// The second reciprocal-square-root unit.
    Rsqrt2 = 24,
    /// The TMU register Mesa names `tmuc`.
    Tmuc = 32,
    /// A lookup's `s` coordinate, starting it.
    Tmus = 33,
    /// A TMU lookup's `t` coordinate.
    Tmut = 34,
    /// A TMU lookup's `r` coordinate.
    Tmur = 35,
    /// A TMU lookup's array index.
    Tmui = 36,
    /// A TMU lookup's level-of-detail bias, or its explicit level.
    Tmub = 37,
    /// A TMU lookup's depth reference.
    Tmudref = 38,
    /// A TMU lookup's offsets.
    Tmuoff = 39,
    /// A cube-map lookup's `s` coordinate, starting it.
    Tmuscm = 40,
    /// A fetch's `s` coordinate, starting it.
    Tmusf = 41,
    /// An explicit-level lookup's `s` coordinate, starting it.
    Tmuslod = 42,
    /// The TMU register Mesa names `tmuhs`.
    Tmuhs = 43,
    /// The TMU register Mesa names `tmuhscm`.
    Tmuhscm = 44,
    /// The TMU register Mesa names `tmuhsf`.
    Tmuhsf = 45,
    /// The TMU register Mesa names `tmuhslod`.
    Tmuhslod = 46,
    /// `r5`, every lane of it the value of the first.
    R5rep = 55,
}

impl Magic {
    /// Whether a write to it reaches the TMU: a general access's data or
    /// address, or a lookup's coordinate, parameter or issue.
    #[must_use]
    pub const fn reaches_tmu(self) -> bool {
        matches!(
            self,
            Self::Tmul
                | Self::Tmud
                | Self::Tmua
                | Self::Tmuau
                | Self::Tmuc
                | Self::Tmus
                | Self::Tmut
                | Self::Tmur
                | Self::Tmui
                | Self::Tmub
                | Self::Tmudref
                | Self::Tmuoff
                | Self::Tmuscm
                | Self::Tmusf
                | Self::Tmuslod
                | Self::Tmuhs
                | Self::Tmuhscm
                | Self::Tmuhsf
                | Self::Tmuhslod
        )
    }

    /// The accumulator a write to it writes, by its number, where it writes
    /// one.
    #[must_use]
    pub const fn accumulator(self) -> Option<u8> {
        match self {
            Self::R0 | Self::R1 | Self::R2 | Self::R3 | Self::R4 | Self::R5 => Some(self.code()),
            Self::R5rep => Self::R5.accumulator(),
            _ => None,
        }
    }

    /// Every magic address.
    pub const ALL: [Self; core::mem::variant_count::<Self>()] = [
        Self::R0,
        Self::R1,
        Self::R2,
        Self::R3,
        Self::R4,
        Self::R5,
        Self::Nop,
        Self::Tlb,
        Self::Tlbu,
        Self::Unifa,
        Self::Tmul,
        Self::Tmud,
        Self::Tmua,
        Self::Tmuau,
        Self::Vpm,
        Self::Vpmu,
        Self::Sync,
        Self::Syncu,
        Self::Syncb,
        Self::Recip,
        Self::Rsqrt,
        Self::Exp,
        Self::Log,
        Self::Sin,
        Self::Rsqrt2,
        Self::Tmuc,
        Self::Tmus,
        Self::Tmut,
        Self::Tmur,
        Self::Tmui,
        Self::Tmub,
        Self::Tmudref,
        Self::Tmuoff,
        Self::Tmuscm,
        Self::Tmusf,
        Self::Tmuslod,
        Self::Tmuhs,
        Self::Tmuhscm,
        Self::Tmuhsf,
        Self::Tmuhslod,
        Self::R5rep,
    ];

    /// Its six-bit write address.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Each six-bit write address's magic address, from the discriminants.
    const BY_CODE: [Option<Self>; 64] = {
        let mut table = [None; 64];
        let mut at = 0;
        while at < Self::ALL.len() {
            table[Self::ALL[at].code() as usize] = Some(Self::ALL[at]);
            at += 1;
        }
        table
    };

    /// The magic address `code` names, if the V3D defines one.
    #[must_use]
    pub fn of(code: u8) -> Option<Self> {
        Self::BY_CODE.get(usize::from(code)).copied().flatten()
    }
}

/// Where a result is written.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Dest {
    /// A register-file register.
    Reg(Reg),
    /// A magic address.
    Magic(Magic),
}

impl Dest {
    /// The six-bit address and whether it is magic.
    pub(super) const fn code(self) -> (u8, bool) {
        match self {
            Self::Reg(reg) => (reg.index(), false),
            Self::Magic(magic) => (magic.code(), true),
        }
    }

    /// The destination a write address names, magic or not: a magic address
    /// only if the V3D defines one.
    pub(super) fn of(address: u8, magic: bool) -> Option<Self> {
        if magic {
            Magic::of(address).map(Self::Magic)
        } else {
            Some(Self::Reg(Reg::of_address(address)))
        }
    }
}

/// One of the 48 values the second read address can hold in place of a
/// register: the integers `-16..=15`, and the powers of two from `2^-8` to
/// `2^7` as 32-bit floats.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SmallImm(u8);

impl SmallImm {
    /// The values there are.
    pub const COUNT: u8 = 48;

    /// The value at `index`, if there is one.
    #[must_use]
    pub const fn new(index: u8) -> Option<Self> {
        if index < Self::COUNT {
            Some(Self(index))
        } else {
            None
        }
    }

    /// The immediate whose 32 bits are `value`, if there is one.
    #[must_use]
    pub fn of_value(value: u32) -> Option<Self> {
        (0..Self::COUNT).map(Self).find(|imm| imm.value() == value)
    }

    /// Its index.
    #[must_use]
    pub const fn index(self) -> u8 {
        self.0
    }

    /// Its 32 bits.
    #[must_use]
    pub const fn value(self) -> u32 {
        const ONE: u32 = 0x3f80_0000;
        const MANTISSA_BITS: u32 = 23;
        let index = self.0 as u32;
        match index {
            0..=15 => index,
            16..=31 => index.wrapping_sub(32),
            _ => ONE.wrapping_add(index.wrapping_sub(40) << MANTISSA_BITS),
        }
    }
}

/// How far up the lanes `rot` moves each value the multiply ALU reads: by so
/// many from 1 to 15, by as many down, or by what `r5` holds. No reference
/// shows a rotation by none or by sixteen.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Rotation(u8);

impl Rotation {
    /// By what `r5` holds.
    pub const BY_R5: Self = Self(0);

    /// The codes there are: the small immediates' of the integers from -16.
    const CODES: u8 = 32;

    /// The rotation the second read address holding `code` asks for, if there
    /// is one.
    #[must_use]
    pub const fn new(code: u8) -> Option<Self> {
        if code < Self::CODES && code != Self::CODES / 2 {
            Some(Self(code))
        } else {
            None
        }
    }

    /// The rotation up by `lanes`, from 1 to 15.
    #[must_use]
    pub const fn up(lanes: u8) -> Option<Self> {
        if lanes == 0 || lanes >= Self::CODES / 2 {
            None
        } else {
            Some(Self(lanes))
        }
    }

    /// The code the second read address holds.
    #[must_use]
    pub const fn code(self) -> u8 {
        self.0
    }

    /// The lanes each value moves up, past the last to the first: `None` by
    /// what `r5` holds.
    #[must_use]
    pub const fn lanes(self) -> Option<u8> {
        if self.0 == Self::BY_R5.0 {
            None
        } else {
            Some(self.0 % (Self::CODES / 2))
        }
    }
}

/// What the second read address holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ReadB {
    /// A register's address.
    Reg(Reg),
    /// A small immediate, which a signal puts in its place.
    Imm(SmallImm),
    /// How far the multiply ALU's operands are rotated, which `rot` puts in
    /// its place: no operand reads it.
    Rotate(Rotation),
}

impl Default for ReadB {
    fn default() -> Self {
        Self::Reg(Reg::default())
    }
}
