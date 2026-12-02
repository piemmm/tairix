//! The warnings Debugger 2.08 writes about an instruction's operands: the
//! ARMv7-A manual's UNPREDICTABLE cases, as it sorts them, with ARMv5's
//! rules for what ARMv6 relaxed.

use super::super::listing::Warning;
use super::super::op::{
    BarrierOp, BitfieldOp, BlockOp, CoIndex, HintOp, Index, Instruction, LongOp, MultiplyOp,
    Offset, Op, Operand, TransferOp, UnaryOp,
};
use crate::cond::Condition;
use crate::encoding::check;
use crate::reg::{Reg, RegList};

const PC: Reg = Reg::PC;

/// The warning `instruction` at `address` draws, the PC an A32 instruction
/// reads being its address and eight.
pub(super) fn warning(instruction: &Instruction, address: u32) -> Option<Warning> {
    use Warning as W;
    let any_pc = |regs: &[Reg]| regs.contains(&PC);
    match instruction.op {
        Op::Data { operand, .. } | Op::Compare { operand, .. } | Op::Move { operand, .. } => {
            shifted_by_pc(operand)
        }
        Op::Multiply {
            op, rd, rn, rm, ra, ..
        } => multiply(op, [rd, rn, rm], ra),
        Op::MultiplyLong {
            op, lo, hi, rn, rm, ..
        } => multiply_long(op, [lo, hi, rn, rm]),
        Op::Arithmetic { op, rd, rn, rm } => {
            if any_pc(&[rd, rn, rm]) {
                Some(W::NotR15)
            } else {
                (op.checksum() && instruction.cond != Condition::Al).then_some(W::Unpredictable)
            }
        }
        Op::Parallel { rd, rn, rm, .. } | Op::Pack { rd, rn, rm, .. } => {
            any_pc(&[rd, rn, rm]).then_some(W::NotR15)
        }
        Op::Unary { op, rd, rm } => (op != UnaryOp::Clz && any_pc(&[rd, rm])).then_some(W::NotR15),
        Op::ReturnFromException { rn, .. } => (rn == PC).then_some(W::NotR15),
        Op::Extend { rn, rm, .. } => (rm == PC || rn == Some(PC)).then_some(W::NotR15),
        Op::Saturate { rd, rn, .. } => any_pc(&[rd, rn]).then_some(W::NotR15),
        // An extract naming R15 is warned of so; an insert or clear
        // writing it is unpredictable.
        Op::Bitfield {
            op,
            rd,
            rn,
            lsb,
            top,
        } => bitfield(op, rd, rn, lsb, top),
        Op::Exclusive {
            rd, rt, rt2, rn, ..
        } => exclusive(rd, rt, rt2, rn),
        Op::Swap { rt, rt2, rn, .. } => swap(rt, rt2, rn),
        Op::Transfer {
            op,
            rt,
            rn,
            offset,
            index,
            ..
        } => transfer(op, rt, rn, offset, index),
        Op::Dual {
            rt,
            rn,
            offset,
            index,
            ..
        } => dual(rt, rn, offset, index),
        Op::Block {
            op,
            rn,
            writeback,
            user,
            list,
            ..
        } => block(op, rn, (writeback, user), list),
        Op::CoprocessorRegisters { rt, rt2, .. } => any_pc(&[rt, rt2]).then_some(W::NotR15),
        Op::CoprocessorTransfer { rn, index, .. }
        | Op::FpaTransfer { rn, index, .. }
        | Op::FpaMultiple { rn, index, .. } => (rn == PC
            && matches!(index, CoIndex::PreIndexed | CoIndex::PostIndexed))
        .then_some(W::PcWriteback),
        Op::Branch { offset, .. } => {
            let target = i64::from(address) + 8 + i64::from(offset);
            (target < 0 || target > i64::from(u32::MAX)).then_some(W::Unpredictable)
        }
        Op::ChangeState {
            imod,
            change_mode,
            interrupts,
            mode,
        } => check::change_state(imod, change_mode, interrupts, mode).then_some(W::Unpredictable),
        Op::Hint { op, .. } => {
            let known = super::hint_known(op);
            let conditional = op == HintOp::Csdb && instruction.cond != Condition::Al;
            (!known || conditional).then_some(W::Unpredictable)
        }
        Op::Barrier { op, option } => {
            let reserved = option.trailing_zeros() >= 2;
            let isb = op == BarrierOp::Isb && option != 15;
            let named = !matches!(op, BarrierOp::Ssbb | BarrierOp::Pssbb);
            (named && (reserved || isb)).then_some(W::Unpredictable)
        }
        Op::SimdFp(op) => check::simdfp(&op, false).then_some(W::Unpredictable),
        _ => None,
    }
}

/// A multiply's: R15 named, or `Rd` alike `Rm` where the older cores
/// forbade it.
fn multiply(op: MultiplyOp, regs: [Reg; 3], ra: Option<Reg>) -> Option<Warning> {
    let [rd, rn, _] = regs;
    if regs.contains(&PC) || ra == Some(PC) {
        Some(Warning::NotR15)
    } else if matches!(op, MultiplyOp::Mul | MultiplyOp::Mla) && rd == rn {
        Some(Warning::RdIsRm)
    } else {
        None
    }
}

/// A long multiply's: R15 named, the halves alike, or `RdLo` alike `Rm`
/// where the older cores forbade it.
fn multiply_long(op: LongOp, regs: [Reg; 4]) -> Option<Warning> {
    let [lo, hi, rn, _] = regs;
    let early = matches!(
        op,
        LongOp::Umull | LongOp::Umlal | LongOp::Smull | LongOp::Smlal
    );
    if regs.contains(&PC) {
        Some(Warning::NotR15)
    } else if lo == hi {
        Some(Warning::RdLoIsRdHi)
    } else if early && lo == rn {
        Some(Warning::RdLoIsRm)
    } else {
        None
    }
}

/// A bit-field instruction's: an extract naming R15 is warned of so; an
/// insert or clear writing it is unpredictable.
fn bitfield(op: BitfieldOp, rd: Reg, rn: Option<Reg>, lsb: u8, top: u8) -> Option<Warning> {
    if !matches!(op, BitfieldOp::Sbfx | BitfieldOp::Ubfx) {
        return (rd == PC || check::bitfield(op, lsb, top)).then_some(Warning::Unpredictable);
    }
    if rd == PC || rn == Some(PC) {
        Some(Warning::NotR15)
    } else {
        check::bitfield(op, lsb, top).then_some(Warning::Unpredictable)
    }
}

/// An exclusive's: R15 named, a pair from an odd register, or the status
/// register one it transfers or addresses.
fn exclusive(rd: Option<Reg>, rt: Reg, rt2: Option<Reg>, rn: Reg) -> Option<Warning> {
    if [rt, rn].contains(&PC) || rd == Some(PC) || rt2 == Some(PC) {
        Some(Warning::NotR15)
    } else if rt2.is_some() && rt.number() & 1 != 0 {
        Some(Warning::OddPair)
    } else if rd == Some(rn) {
        Some(Warning::RdIsRn)
    } else if rd.is_some() && (rd == Some(rt) || rd == rt2) {
        Some(Warning::RdIsRm)
    } else {
        None
    }
}

/// A swap's: R15 named, or the base one it transfers.
fn swap(rt: Reg, rt2: Reg, rn: Reg) -> Option<Warning> {
    if [rt, rt2, rn].contains(&PC) {
        Some(Warning::NotR15)
    } else if rn == rt2 {
        Some(Warning::RmIsRn)
    } else {
        (rn == rt).then_some(Warning::RdIsRn)
    }
}

/// A doubleword transfer's: writing back to R15 or to a register of the
/// pair, or a post-indexed offset of the base.
fn dual(rt: Reg, rn: Reg, offset: Offset, index: Index) -> Option<Warning> {
    let writeback = index != Index::Offset;
    let pair = Reg::field(rt.number() + 1);
    if writeback && rn == PC {
        Some(Warning::PcWriteback)
    } else if writeback && (rn == rt || rn == pair) {
        Some(Warning::RdIsRn)
    } else {
        (index == Index::PostIndexed && register(offset) == Some(rn)).then_some(Warning::RmIsRn)
    }
}

/// A block transfer's, with its writeback and `^`. With the PC in the
/// list, `^` is a return's, not the user bank's.
fn block(op: BlockOp, rn: Reg, (writeback, user): (bool, bool), list: RegList) -> Option<Warning> {
    let user_bank = user && !list.contains(PC);
    if rn == PC {
        Some(Warning::NotR15)
    } else if writeback && user_bank {
        Some(Warning::WritebackAndUser)
    } else if writeback && list.contains(rn) {
        Some(Warning::RnInList)
    } else {
        (op == BlockOp::Stm && list.contains(PC)).then_some(Warning::StoresPc)
    }
}

/// The register an offset adds, if it is one.
const fn register(offset: Offset) -> Option<Reg> {
    match offset {
        Offset::Register { rm, .. } => Some(rm),
        Offset::Immediate(_) => None,
    }
}

/// A shift by R15.
const fn shifted_by_pc(operand: Operand) -> Option<Warning> {
    match operand {
        Operand::Shifted { rs, .. } if rs.number() == 15 => Some(Warning::ShiftByR15),
        _ => None,
    }
}

/// A single transfer's warning.
fn transfer(op: TransferOp, rt: Reg, rn: Reg, offset: Offset, index: Index) -> Option<Warning> {
    use TransferOp as T;
    let after = index == Index::PostIndexed || op.unprivileged();
    let writeback = after || index == Index::PreIndexed;
    let byte = matches!(op, T::Ldrb | T::Strb | T::Ldrbt | T::Strbt);
    let word = matches!(op, T::Ldr | T::Str | T::Ldrt | T::Strt);
    if writeback && rn == PC {
        Some(Warning::PcWriteback)
    } else if writeback && rn == rt {
        Some(Warning::RdIsRn)
    } else if rt == PC && byte {
        Some(Warning::BytePc)
    } else if after && register(offset) == Some(rn) {
        Some(Warning::RmIsRn)
    } else if rt == PC && word && op.stores() {
        Some(Warning::StoresPc)
    } else {
        (rt == PC && !word).then_some(Warning::NotR15)
    }
}
