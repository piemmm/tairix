//! The V3D 4.2's QPU instruction set.
//!
//! An instruction is 64 bits: an [`Alu`] instruction, issuing an add and a
//! multiply operation together, or a [`Branch`]. [`Instruction::decode`] is
//! total — a word decodes to the one instruction it encodes or is refused —
//! and [`Instruction::encode`] refuses a model no word encodes. Mesa's table
//! also names `fxcd` with mux A 1 or 2 and `fycd` with 5 or 6, words its
//! packer never emits and nothing tells from mux A 0 and 4, so they are
//! refused. A model is canonical: a field its operation does not read holds
//! its fixed value, so a decoded word encodes back to itself, and an encoded
//! model decodes back to itself but for the operands of the operations that
//! [reorder them](AddOp::reorders_operands), which encoding puts in the order
//! that tells each pair apart.
//!
//! An instruction displays in the notation of Mesa's V3D disassembler, but
//! that every signal shows, `ucb` and `rot` among them, a rotation with how far;
//! opcode 187 with both muxes 2 is `iid`, which Mesa's decoder shows as V3D
//! 3.3's `vdwwt`; and magic address 44 is `tmuhscm`, which Mesa misspells.
//!
//! What `rot` and `r5rep` do is Idein's reading, as `py-videocore6` (MIT) tests
//! it and `qmkl6` (BSD-3-Clause) leans on it on a Pi 4: Mesa's compiler emits
//! neither. That a rotation takes some lanes of what the instruction before
//! wrote as they were is a Pi 4's own answer to `gpucheck`.

mod alu;
mod branch;
mod field;
mod flags;
mod op;
mod operand;
mod show;
#[cfg(test)]
mod tests;

pub use alu::{Alu, Slot};
pub use branch::{Branch, BranchCond, MsfIgnore, Target, UniformTarget};
pub use flags::{Cond, CondField, Flags, Push, Signals, Update};
pub use op::{AddOp, MulOp};
pub use operand::{
    Dest, Input, Magic, Mux, Pack, ReadB, Reg, Rotation, SmallImm, Unpack, ACCUMULATORS,
};

use field::{BRANCH_SIG, BRANCH_SIG_VALUE, OP_MUL};

/// An instruction's size in bytes: one 64-bit word.
pub const INSTRUCTION_BYTES: u32 = u64::BITS / u8::BITS;

/// One QPU instruction.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Instruction {
    /// An add and a multiply operation.
    Alu(Alu),
    /// A branch.
    Branch(Branch),
}

impl Instruction {
    /// The instruction `word` encodes.
    ///
    /// # Errors
    ///
    /// A [`Refusal`] naming the field holding what the V3D 4.2 does not
    /// define.
    pub fn decode(word: u64) -> Result<Self, Refusal> {
        if OP_MUL.get(word) != 0 {
            Alu::decode(word).map(Self::Alu)
        } else if BRANCH_SIG.get(word) == BRANCH_SIG_VALUE {
            Branch::decode(word).map(Self::Branch)
        } else {
            Err(Refusal::Operation(Unit::Mul))
        }
    }

    /// The word encoding this instruction.
    ///
    /// # Errors
    ///
    /// A [`Refusal`] naming what no word encodes.
    pub fn encode(&self) -> Result<u64, Refusal> {
        match self {
            Self::Alu(alu) => alu.encode(),
            Self::Branch(branch) => branch.encode(),
        }
    }
}

/// Which part of an instruction a refusal concerns.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Unit {
    /// The add ALU.
    Add,
    /// The multiply ALU.
    Mul,
    /// The signal that loads into the condition field's destination.
    Signal,
}

/// Why a word decodes to no instruction, or a model encodes to no word.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Refusal {
    /// An opcode and mux selection that name no operation.
    Operation(Unit),
    /// A destination an operation without one is given or one with one
    /// lacks, a register where its encoding holds a magic address or the
    /// reverse, or a magic address the V3D does not define.
    Destination(Unit),
    /// An output pack the operation does not take.
    Pack(Unit),
    /// An input unpack the operation does not take.
    Unpack(Unit),
    /// An operand the operation does not read, one it reads missing, or one
    /// it cannot take.
    Operands(Unit),
    /// `faddnf` or `fmax` of two operands of equal order, which no word
    /// encodes.
    OperandOrder,
    /// A combination of signals the V3D 4.2 does not define, the second read
    /// address holding a small immediate or not.
    Signals,
    /// A combination of conditions the condition field cannot hold.
    Flags,
    /// A small-immediate index past the ones the V3D defines.
    SmallImmediate,
    /// A rotation no reference shows the V3D taking, one without its signal or
    /// the reverse, or an operand read where a rotation's amount lies.
    Rotation,
    /// A field the instruction does not read holding other than zero.
    Unread,
    /// A branch condition the V3D does not define.
    BranchCondition,
    /// A branch's multisample-flag selection the V3D does not define.
    BranchIgnore,
    /// A uniform-stream destination the V3D does not define, or a branch
    /// target and uniform target naming two registers through one read
    /// address.
    BranchTarget,
    /// A branch target not a multiple of [`INSTRUCTION_BYTES`].
    BranchOffset,
}
