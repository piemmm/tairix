//! An ALU instruction's signals and the condition field: each ALU's condition
//! and flag updates, or the destination of the signal that loads one.

use super::field::{COND, SIGNAL_MAGIC, SIGNAL_WADDR};
use super::{Dest, Refusal, Unit};

/// When an ALU writes its result, by each lane's flags.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Cond {
    /// Always.
    #[default]
    Always,
    /// Where flag A is set.
    IfA,
    /// Where flag B is set.
    IfB,
    /// Where flag A is clear.
    IfNa,
    /// Where flag B is clear.
    IfNb,
}

impl Cond {
    /// When the same flag says the other.
    #[must_use]
    pub const fn turned(self) -> Self {
        match self {
            Self::Always => Self::Always,
            Self::IfA => Self::IfNa,
            Self::IfB => Self::IfNb,
            Self::IfNa => Self::IfA,
            Self::IfNb => Self::IfB,
        }
    }

    /// The two-bit code of a condition other than `Always`.
    const fn code(self) -> Option<u32> {
        match self {
            Self::Always => None,
            Self::IfA => Some(0),
            Self::IfB => Some(1),
            Self::IfNa => Some(2),
            Self::IfNb => Some(3),
        }
    }

    /// The condition the low two bits of `code` name.
    const fn of(code: u32) -> Self {
        match code & 3 {
            0 => Self::IfA,
            1 => Self::IfB,
            2 => Self::IfNa,
            _ => Self::IfNb,
        }
    }
}

/// A flag push: flag A set from a property of the result.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Push {
    /// No push.
    #[default]
    None,
    /// Whether the result is zero.
    Z,
    /// Whether it is negative.
    N,
    /// Whether the operation carried.
    C,
}

impl Push {
    const fn code(self) -> u32 {
        self as u32
    }

    /// The push the low two bits of `code` name.
    const fn of(code: u32) -> Self {
        match code & 3 {
            0 => Self::None,
            1 => Self::Z,
            2 => Self::N,
            _ => Self::C,
        }
    }
}

/// A flag update: flag A combined with the result's property.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Update {
    /// No update.
    #[default]
    None,
    /// A and zero.
    AndZ,
    /// A and not zero.
    AndNz,
    /// Neither A nor not zero.
    NorNz,
    /// Neither A nor zero.
    NorZ,
    /// A and negative.
    AndN,
    /// A and not negative.
    AndNn,
    /// Neither A nor not negative.
    NorNn,
    /// Neither A nor negative.
    NorN,
    /// A and carry.
    AndC,
    /// A and no carry.
    AndNc,
    /// Neither A nor no carry.
    NorNc,
    /// Neither A nor carry.
    NorC,
}

impl Update {
    const SET: [Self; 12] = [
        Self::AndZ,
        Self::AndNz,
        Self::NorNz,
        Self::NorZ,
        Self::AndN,
        Self::AndNn,
        Self::NorNn,
        Self::NorN,
        Self::AndC,
        Self::AndNc,
        Self::NorNc,
        Self::NorC,
    ];

    /// The code of an update other than `None`, `4..=15`.
    fn code(self) -> Option<u32> {
        Self::SET
            .iter()
            .position(|update| *update == self)
            .and_then(|at| u32::try_from(at + 4).ok())
    }

    /// The update the low four bits of `code` name, codes below four naming
    /// none.
    fn of(code: u32) -> Option<Self> {
        let at = usize::try_from(code & 0xf).ok()?.checked_sub(4)?;
        Self::SET.get(at).copied()
    }
}

/// Each ALU's write condition and flag updates.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Flags {
    /// When the add ALU writes.
    pub add_cond: Cond,
    /// When the multiply ALU writes.
    pub mul_cond: Cond,
    /// The add ALU's push.
    pub add_push: Push,
    /// The multiply ALU's push.
    pub mul_push: Push,
    /// The add ALU's update.
    pub add_update: Update,
    /// The multiply ALU's update.
    pub mul_update: Update,
}

impl Flags {
    /// No condition and no flag change.
    pub const NONE: Self = Self {
        add_cond: Cond::Always,
        mul_cond: Cond::Always,
        add_push: Push::None,
        mul_push: Push::None,
        add_update: Update::None,
        mul_update: Update::None,
    };

    /// The seven-bit condition field, for the combinations it can hold.
    pub(super) fn code(self) -> Result<u32, Refusal> {
        let ac = self.add_cond.code();
        let mc = self.mul_cond.code();
        let apf = self.add_push.code();
        let mpf = self.mul_push.code();
        let auf = self.add_update.code();
        let muf = self.mul_update.code();
        let code = match (ac, mc, apf != 0, mpf != 0, auf, muf) {
            (None, None, false, false, None, None) => 0,
            (None, None, true, false, None, None) => apf,
            (None, None, false, false, Some(auf), None) => auf,
            (None, None, false, true, None, None) => 0x10 | mpf,
            (None, None, false, false, None, Some(muf)) => 0x10 | muf,
            (Some(ac), None, false, _, None, None) => 0x20 | (ac << 2) | mpf,
            (None, Some(mc), _, false, None, None) => 0x30 | (mc << 2) | apf,
            (Some(ac), Some(mc), false, false, None, None) => 0x40 | (mc << 4) | ac,
            (None, Some(mc), false, false, Some(auf), None) => 0x40 | (mc << 4) | auf,
            _ => return Err(Refusal::Flags),
        };
        Ok(code)
    }

    /// The flags a seven-bit condition field holds.
    pub(super) fn of(code: u32) -> Result<Self, Refusal> {
        let update = || Update::of(code).ok_or(Refusal::Flags);
        let mut flags = Self::NONE;
        match code {
            0 => {}
            1..=3 => flags.add_push = Push::of(code),
            4..=0xf => flags.add_update = update()?,
            0x11..=0x13 => flags.mul_push = Push::of(code),
            0x14..=0x1f => flags.mul_update = update()?,
            0x20..=0x2f => {
                flags.add_cond = Cond::of(code >> 2);
                flags.mul_push = Push::of(code);
            }
            0x30..=0x3f => {
                flags.mul_cond = Cond::of(code >> 2);
                flags.add_push = Push::of(code);
            }
            0x40..=0x7f => {
                flags.mul_cond = Cond::of(code >> 4);
                if code & 0xc == 0 {
                    flags.add_cond = Cond::of(code);
                } else {
                    flags.add_update = update()?;
                }
            }
            _ => return Err(Refusal::Flags),
        }
        Ok(flags)
    }
}

/// The signals an ALU instruction raises.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Signals(u16);

impl Signals {
    /// None.
    pub const NONE: Self = Self(0);
    /// Yield the QPU to its next thread after two more instructions.
    pub const THRSW: Self = Self(1 << 0);
    /// Load the next uniform into `r5`.
    pub const LDUNIF: Self = Self(1 << 1);
    /// Load the next uniform into the signal's destination.
    pub const LDUNIFRF: Self = Self(1 << 2);
    /// Load the word at the uniform address into `r5`.
    pub const LDUNIFA: Self = Self(1 << 3);
    /// Load the word at the uniform address into the signal's destination.
    pub const LDUNIFARF: Self = Self(1 << 4);
    /// Load a TMU result into the signal's destination.
    pub const LDTMU: Self = Self(1 << 5);
    /// Load a varying's interpolation term into the signal's destination;
    /// its constant term reaches `r5` an instruction later.
    pub const LDVARY: Self = Self(1 << 6);
    /// Load a tile-buffer value into the signal's destination.
    pub const LDTLB: Self = Self(1 << 7);
    /// Load a tile-buffer value, configured by the next uniform, into the
    /// signal's destination.
    pub const LDTLBU: Self = Self(1 << 8);
    /// Mesa's `ucb`, whose effect no reference here documents.
    pub const UCB: Self = Self(1 << 9);
    /// Rotate what the multiply ALU reads up the lanes, past the last to the
    /// first, by what the second read address holds: an accumulator across all
    /// sixteen, a register-file register within each quad.
    pub const ROT: Self = Self(1 << 10);
    /// Take the next uniform as a TMU write's configuration.
    pub const WRTMUC: Self = Self(1 << 11);

    /// The signals that load into the destination the condition field holds.
    const WRITING: Self = Self(
        Self::LDUNIFRF.0
            | Self::LDUNIFARF.0
            | Self::LDTMU.0
            | Self::LDVARY.0
            | Self::LDTLB.0
            | Self::LDTLBU.0,
    );

    /// Whether every signal of `other` is raised.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether a signal loads into the condition field's destination.
    #[must_use]
    pub const fn writes(self) -> bool {
        self.0 & Self::WRITING.0 != 0
    }

    /// The five-bit signal field for these signals, the second read address
    /// holding a small immediate or not.
    pub(super) fn code(self, imm: bool) -> Result<u32, Refusal> {
        SIGNAL_MAP
            .iter()
            .position(|entry| *entry == Some((self, imm)))
            .and_then(|at| u32::try_from(at).ok())
            .ok_or(Refusal::Signals)
    }

    /// The signals a five-bit signal field names, and whether the second
    /// read address then holds a small immediate.
    pub(super) fn of(code: u32) -> Result<(Self, bool), Refusal> {
        usize::try_from(code)
            .ok()
            .and_then(|at| SIGNAL_MAP.get(at).copied().flatten())
            .ok_or(Refusal::Signals)
    }
}

impl core::ops::BitOr for Signals {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

const fn sig(bits: u16, imm: bool) -> (Signals, bool) {
    (Signals(bits), imm)
}

/// The V3D 4.2's signal combinations by code, with whether each puts a small
/// immediate in the second read address.
const SIGNAL_MAP: [Option<(Signals, bool)>; 32] = {
    const T: u16 = Signals::THRSW.0;
    const U: u16 = Signals::LDUNIF.0;
    const M: u16 = Signals::LDTMU.0;
    const V: u16 = Signals::LDVARY.0;
    const W: u16 = Signals::WRTMUC.0;
    [
        Some(sig(0, false)),
        Some(sig(T, false)),
        Some(sig(U, false)),
        Some(sig(T | U, false)),
        Some(sig(M, false)),
        Some(sig(T | M, false)),
        Some(sig(M | U, false)),
        Some(sig(T | M | U, false)),
        Some(sig(V, false)),
        Some(sig(T | V, false)),
        Some(sig(V | U, false)),
        Some(sig(T | V | U, false)),
        Some(sig(Signals::LDUNIFRF.0, false)),
        Some(sig(T | Signals::LDUNIFRF.0, false)),
        Some(sig(V, true)),
        Some(sig(0, true)),
        Some(sig(Signals::LDTLB.0, false)),
        Some(sig(Signals::LDTLBU.0, false)),
        Some(sig(W, false)),
        Some(sig(T | W, false)),
        Some(sig(V | W, false)),
        Some(sig(T | V | W, false)),
        Some(sig(Signals::UCB.0, false)),
        Some(sig(Signals::ROT.0, false)),
        Some(sig(Signals::LDUNIFA.0, false)),
        Some(sig(Signals::LDUNIFARF.0, false)),
        None,
        None,
        None,
        None,
        None,
        Some(sig(M, true)),
    ]
};

/// What an ALU instruction's condition field holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CondField {
    /// Each ALU's condition and flag updates.
    Flags(Flags),
    /// Where the instruction's loading signal writes: an instruction with one
    /// has no conditions.
    SignalDest(Dest),
}

impl Default for CondField {
    fn default() -> Self {
        Self::Flags(Flags::NONE)
    }
}

impl CondField {
    /// The condition field in place, in an instruction raising `signals`: a
    /// loading signal's destination where one is raised, and only then.
    pub(super) fn encode(self, signals: Signals) -> Result<u64, Refusal> {
        match (self, signals.writes()) {
            (Self::Flags(flags), false) => flags.code().map(|code| COND.put(code)),
            (Self::SignalDest(dest), true) => {
                let (address, magic) = dest.code();
                Ok(SIGNAL_WADDR.put(address.into()) | SIGNAL_MAGIC.put(magic.into()))
            }
            (Self::Flags(_), true) | (Self::SignalDest(_), false) => {
                Err(Refusal::Destination(Unit::Signal))
            }
        }
    }

    /// What the condition field of `word`, raising `signals`, holds.
    pub(super) fn decode(word: u64, signals: Signals) -> Result<Self, Refusal> {
        if signals.writes() {
            Dest::of(SIGNAL_WADDR.byte(word), SIGNAL_MAGIC.get(word) != 0)
                .map(Self::SignalDest)
                .ok_or(Refusal::Destination(Unit::Signal))
        } else {
            Flags::of(COND.get(word)).map(Self::Flags)
        }
    }
}
