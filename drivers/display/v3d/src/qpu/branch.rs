//! Branches: where execution and the uniform stream go, and when.

use super::field::{
    BRANCH_ADDR_HIGH, BRANCH_ADDR_LOW, BRANCH_BDI, BRANCH_BDU, BRANCH_COND, BRANCH_MSFIGN,
    BRANCH_RESERVED, BRANCH_SIG, BRANCH_SIG_VALUE, BRANCH_UB, RADDR_A,
};
use super::{Refusal, Reg, INSTRUCTION_BYTES};

/// When a branch is taken, by the active lanes' flag A.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum BranchCond {
    /// Always.
    #[default]
    Always,
    /// Where lane 0's flag A is set.
    A0,
    /// Where lane 0's flag A is clear.
    Na0,
    /// Where every lane's flag A is set.
    AllA,
    /// Where any lane's flag A is clear.
    AnyNa,
    /// Where any lane's flag A is set.
    AnyA,
    /// Where every lane's flag A is clear.
    AllNa,
}

impl BranchCond {
    /// What it is where each lane's flag says the other.
    #[must_use]
    pub const fn turned(self) -> Self {
        match self {
            Self::Always => Self::Always,
            Self::A0 => Self::Na0,
            Self::Na0 => Self::A0,
            Self::AllA => Self::AllNa,
            Self::AllNa => Self::AllA,
            Self::AnyA => Self::AnyNa,
            Self::AnyNa => Self::AnyA,
        }
    }

    const fn code(self) -> u32 {
        match self {
            Self::Always => 0,
            Self::A0 => 2,
            Self::Na0 => 3,
            Self::AllA => 4,
            Self::AnyNa => 5,
            Self::AnyA => 6,
            Self::AllNa => 7,
        }
    }

    const fn of(code: u32) -> Result<Self, Refusal> {
        match code {
            0 => Ok(Self::Always),
            2 => Ok(Self::A0),
            3 => Ok(Self::Na0),
            4 => Ok(Self::AllA),
            5 => Ok(Self::AnyNa),
            6 => Ok(Self::AnyA),
            7 => Ok(Self::AllNa),
            _ => Err(Refusal::BranchCondition),
        }
    }
}

/// Which lanes' conditions a branch ignores, by their multisample flags.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum MsfIgnore {
    /// None.
    #[default]
    None,
    /// A lane none of whose multisample flags is set: Mesa's `p`.
    Lane,
    /// A quad none of whose multisample flags is set: Mesa's `q`.
    Quad,
}

impl MsfIgnore {
    const fn code(self) -> u32 {
        self as u32
    }

    const fn of(code: u32) -> Result<Self, Refusal> {
        match code {
            0 => Ok(Self::None),
            1 => Ok(Self::Lane),
            2 => Ok(Self::Quad),
            _ => Err(Refusal::BranchIgnore),
        }
    }
}

/// Where execution goes when a branch is taken.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Target {
    /// To an address in bytes, a multiple of [`INSTRUCTION_BYTES`].
    Absolute(u32),
    /// By an offset in bytes from the instruction after the branch's delay
    /// slots, a multiple of [`INSTRUCTION_BYTES`].
    Relative(i32),
    /// To the link register.
    LinkReg,
    /// To the address a register holds, through the first read address.
    Reg(Reg),
}

/// Where the uniform stream goes when a branch is taken.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum UniformTarget {
    /// To the address the next uniform holds.
    Absolute,
    /// By the offset the next uniform holds.
    Relative,
    /// To the link register.
    LinkReg,
    /// To the address a register holds, through the first read address.
    Reg(Reg),
}

/// A branch.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Branch {
    /// When it is taken.
    pub cond: BranchCond,
    /// Which lanes' conditions it ignores.
    pub ignore: MsfIgnore,
    /// Where execution goes.
    pub target: Target,
    /// Where the uniform stream goes, if it moves.
    pub uniforms: Option<UniformTarget>,
}

/// The offset's first bit the low address field holds: an instruction's size
/// keeps the bits below it clear.
const LOW_SHIFT: u32 = INSTRUCTION_BYTES.trailing_zeros();
/// The high address field holds the offset's top byte.
const HIGH_SHIFT: u32 = u32::BITS - u8::BITS;

impl Branch {
    pub(super) fn encode(&self) -> Result<u64, Refusal> {
        let mut word = BRANCH_SIG.put(BRANCH_SIG_VALUE)
            | BRANCH_COND.put(self.cond.code())
            | BRANCH_MSFIGN.put(self.ignore.code());
        let mut reg = None;
        let (bdi, offset) = match self.target {
            Target::Absolute(address) => (0, Some(address)),
            Target::Relative(offset) => (1, Some(offset.cast_unsigned())),
            Target::LinkReg => (2, None),
            Target::Reg(target) => {
                reg = Some(target);
                (3, None)
            }
        };
        word |= BRANCH_BDI.put(bdi);
        if let Some(offset) = offset {
            if offset % INSTRUCTION_BYTES != 0 {
                return Err(Refusal::BranchOffset);
            }
            word |= BRANCH_ADDR_LOW.put(offset >> LOW_SHIFT)
                | BRANCH_ADDR_HIGH.put(offset >> HIGH_SHIFT);
        }
        if let Some(uniforms) = self.uniforms {
            let bdu = match uniforms {
                UniformTarget::Absolute => 0,
                UniformTarget::Relative => 1,
                UniformTarget::LinkReg => 2,
                UniformTarget::Reg(target) => {
                    if reg.is_some_and(|reg| reg != target) {
                        return Err(Refusal::BranchTarget);
                    }
                    reg = Some(target);
                    3
                }
            };
            word |= BRANCH_UB.put(1) | BRANCH_BDU.put(bdu);
        }
        if let Some(reg) = reg {
            word |= RADDR_A.put(reg.index().into());
        }
        Ok(word)
    }

    pub(super) fn decode(word: u64) -> Result<Self, Refusal> {
        if word & BRANCH_RESERVED != 0 {
            return Err(Refusal::Unread);
        }
        let cond = BranchCond::of(BRANCH_COND.get(word))?;
        let ignore = MsfIgnore::of(BRANCH_MSFIGN.get(word))?;
        let offset =
            (BRANCH_ADDR_LOW.get(word) << LOW_SHIFT) | (BRANCH_ADDR_HIGH.get(word) << HIGH_SHIFT);
        let reg = RADDR_A.reg(word);
        let mut reads_reg = false;
        let target = match BRANCH_BDI.get(word) {
            0 => Target::Absolute(offset),
            1 => Target::Relative(offset.cast_signed()),
            2 => Target::LinkReg,
            _ => {
                reads_reg = true;
                Target::Reg(reg)
            }
        };
        if matches!(target, Target::LinkReg | Target::Reg(_)) && offset != 0 {
            return Err(Refusal::Unread);
        }
        let uniforms = if BRANCH_UB.get(word) == 0 {
            if BRANCH_BDU.get(word) != 0 {
                return Err(Refusal::Unread);
            }
            None
        } else {
            Some(match BRANCH_BDU.get(word) {
                0 => UniformTarget::Absolute,
                1 => UniformTarget::Relative,
                2 => UniformTarget::LinkReg,
                3 => {
                    reads_reg = true;
                    UniformTarget::Reg(reg)
                }
                _ => return Err(Refusal::BranchTarget),
            })
        };
        if !reads_reg && reg != Reg::default() {
            return Err(Refusal::Unread);
        }
        Ok(Self {
            cond,
            ignore,
            target,
            uniforms,
        })
    }
}
