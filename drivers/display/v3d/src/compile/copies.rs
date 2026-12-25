//! Copies forwarded: whatever reads a temporary that only holds what another
//! place does reads that place. Selection copies wherever the IR names one
//! value twice — an input's word as a shader loads it, a result as its
//! register takes it — and the copies nothing reads any more are dropped as
//! dead.
//!
//! A temporary is one value where one instruction writes it, whole: the IR's
//! values are, and what lanes write apart is not. Its reads are reached only
//! through its writer, and so through its source's, which no path runs again
//! between the two.

use alloc::vec::Vec;

use super::mach::{Loc, MBlock, Op, Src};
use super::select::TempInfo;
use super::{filled, Refusal};
use crate::qpu::{AddOp, Unpack};

/// How often a temporary is written, as far as it matters.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Written {
    Never,
    Once,
    Again,
}

/// Every read in `blocks` of a copy forwarded to what it copies.
pub(super) fn forward(blocks: &mut [MBlock], temps: &mut [TempInfo]) -> Result<(), Refusal> {
    let mut written = filled(temps.len(), Written::Never)?;
    for inst in blocks.iter().flat_map(|block| &block.insts) {
        if let Some(Loc::Temp(t)) = inst.dst {
            let slot = written.get_mut(t as usize).ok_or(Refusal::Malformed)?;
            *slot = if *slot == Written::Never && !inst.writes_partly() {
                Written::Once
            } else {
                Written::Again
            };
        }
    }
    let once = |t: u32| written.get(t as usize) == Some(&Written::Once);
    // What each copy of one value holds. A copy lies before its reads, so one
    // of another is of what that one held.
    let mut held: Vec<Option<Src>> = filled(temps.len(), None)?;
    for inst in blocks.iter_mut().flat_map(|block| &mut block.insts) {
        for k in 0..2 {
            let (this, other) = if k == 0 {
                (inst.a, inst.b)
            } else {
                (inst.b, inst.a)
            };
            let Some(Src::Loc(Loc::Temp(t))) = this else {
                continue;
            };
            let Some(source) = held.get(t as usize).copied().flatten() else {
                continue;
            };
            match source {
                // One instruction names one small immediate, whole, and the
                // greater of two operands never one twice.
                Src::Imm(value) => {
                    let named = matches!(other, Some(Src::Imm(other))
                        if other != value || inst.op == Op::Add(AddOp::FMax));
                    if named || inst.unpack[k] != Unpack::None {
                        continue;
                    }
                }
                Src::Loc(Loc::Temp(s)) => {
                    let late = temps.get(t as usize).is_some_and(|info| info.late);
                    temps.get_mut(s as usize).ok_or(Refusal::Malformed)?.late |= late;
                }
                Src::Loc(_) => continue,
            }
            *(if k == 0 { &mut inst.a } else { &mut inst.b }) = Some(source);
        }
        if let (true, Some(Loc::Temp(t)), Some(source)) = (inst.copies(), inst.dst, inst.a) {
            let kept = match source {
                Src::Imm(_) => true,
                Src::Loc(Loc::Temp(s)) => once(s),
                Src::Loc(_) => false,
            };
            if kept && once(t) {
                *held.get_mut(t as usize).ok_or(Refusal::Malformed)? = Some(source);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "copies_tests.rs"]
mod tests;
