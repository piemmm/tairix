//! Dead code dropped before registers are allocated: a write goes where every
//! path makes another over it before anything reads it, and a machine
//! instruction where nothing with an effect reads what it computes. The IR
//! keeps whole each instruction that makes any live word, so a vector's other
//! components, and what only they read, end here.

use alloc::vec::Vec;

use tairix_collections::BitVec;

use super::mach::{Loc, MBlock, MInst, Op, Sig};
use super::{filled, push, Refusal};
use crate::qpu::{AddOp, Magic};

/// No instruction.
const NONE: u32 = u32::MAX;

/// Whether `inst` does more than write a temporary or a flag: a peripheral
/// reached, a signal raised, or its lanes' coverage narrowed.
fn acts(inst: &MInst) -> bool {
    let written =
        matches!(inst.dst, Some(loc) if !matches!(loc, Loc::Temp(_) | Loc::Magic(Magic::Nop)));
    let signalled = !matches!(inst.sig, Sig::None | Sig::LdUnif(_) | Sig::Rot(_));
    let done = matches!(
        inst.op,
        Op::Add(AddOp::TmuWt | AddOp::VpmWt | AddOp::StVpmV | AddOp::SetMsf)
    );
    written || signalled || done
}

/// The most bits the liveness of temporaries written more than once is worked
/// out in, one for each at each block: past it every write is kept, which is
/// as sound and only slower to run.
const MAX_LIVE_BITS: usize = 1 << 26;

/// A set of temporaries for each block, a row of words apiece.
struct Rows {
    words: Vec<u64>,
    width: usize,
}

impl Rows {
    fn new(rows: usize, width: usize) -> Result<Self, Refusal> {
        let words = rows.checked_mul(width).ok_or(Refusal::Budget)?;
        Ok(Self {
            words: filled(words, 0)?,
            width,
        })
    }

    fn row(&self, at: usize) -> &[u64] {
        self.words
            .get(at * self.width..(at + 1) * self.width)
            .unwrap_or(&[])
    }

    fn row_mut(&mut self, at: usize) -> &mut [u64] {
        self.words
            .get_mut(at * self.width..(at + 1) * self.width)
            .unwrap_or(&mut [])
    }
}

/// A set's member: its word and its bit there.
const fn member(place: u32) -> (usize, u64) {
    (place as usize / 64, 1 << (place % 64))
}

/// `set` as it is before `inst`, given as it is after: the temporaries of
/// `places` read before they are next written whole.
fn before(set: &mut [u64], inst: &MInst, place: &impl Fn(Loc) -> Option<u32>) {
    let mut mark = |at: Option<u32>, live: bool| {
        if let Some((word, bit)) = at.map(member) {
            if let Some(word) = set.get_mut(word) {
                *word = if live { *word | bit } else { *word & !bit };
            }
        }
    };
    mark(inst.dst.and_then(place), inst.writes_partly());
    for loc in inst.reads() {
        mark(place(loc), true);
    }
}

/// The writes in `blocks` to temporaries, of `temps`, that every path makes
/// another over before anything reads them dropped: a variable's first value
/// where it is always given another.
pub(super) fn drop_overwritten(blocks: &mut [MBlock], temps: usize) -> Result<(), Refusal> {
    // Each temporary written more than once by its place among them: one
    // written once is read, or is dead whatever its order.
    let mut writers = filled(temps, 0u32)?;
    for inst in blocks.iter().flat_map(|block| &block.insts) {
        if let Some(Loc::Temp(t)) = inst.dst {
            let count = writers.get_mut(t as usize).ok_or(Refusal::Malformed)?;
            *count = count.saturating_add(1);
        }
    }
    let mut places = filled(temps, NONE)?;
    let mut found = 0u32;
    for (place, _) in places
        .iter_mut()
        .zip(&writers)
        .filter(|(_, &writers)| writers > 1)
    {
        *place = found;
        found += 1;
    }
    let bits = (found as usize).checked_mul(blocks.len());
    if found == 0 || bits.is_none_or(|bits| bits > MAX_LIVE_BITS) {
        return Ok(());
    }
    let place = |loc: Loc| match loc {
        Loc::Temp(t) => places.get(t as usize).copied().filter(|&at| at != NONE),
        _ => None,
    };
    let width = found.div_ceil(64) as usize;
    // What each block reads before it writes, and what it leaves of what is
    // read after it: the set before it of nothing, and of everything.
    let mut reads = Rows::new(blocks.len(), width)?;
    let mut passes = Rows::new(blocks.len(), width)?;
    for (at, block) in blocks.iter().enumerate() {
        passes.row_mut(at).fill(u64::MAX);
        for inst in block.insts.iter().rev() {
            before(reads.row_mut(at), inst, &place);
            before(passes.row_mut(at), inst, &place);
        }
    }
    let mut entered = Rows::new(blocks.len(), width)?;
    let mut left = filled(width, 0u64)?;
    let after = |left: &mut [u64], entered: &Rows, block: &MBlock, at: usize| {
        left.fill(0);
        for next in block.successors(at) {
            for (word, more) in left.iter_mut().zip(entered.row(next)) {
                *word |= more;
            }
        }
    };
    let mut changed = true;
    while changed {
        changed = false;
        for (at, block) in blocks.iter().enumerate().rev() {
            after(&mut left, &entered, block, at);
            let own = reads.row(at).iter().zip(passes.row(at));
            for ((word, more), (reads, passes)) in
                entered.row_mut(at).iter_mut().zip(&left).zip(own)
            {
                let now = reads | (more & passes);
                changed |= now != *word;
                *word = now;
            }
        }
    }
    let mut kept = Vec::new();
    for (at, block) in blocks.iter_mut().enumerate() {
        after(&mut left, &entered, block, at);
        kept.clear();
        for inst in block.insts.iter().rev() {
            let lives = inst.dst.and_then(place).is_none_or(|at| {
                let (word, bit) = member(at);
                left.get(word).is_none_or(|word| word & bit != 0)
            });
            let keeps = lives || acts(inst) || inst.writes_flags();
            push(&mut kept, keeps)?;
            if keeps {
                before(&mut left, inst, &place);
            }
        }
        let mut kept = kept.iter().rev();
        block.insts.retain(|_| kept.next() == Some(&true));
    }
    Ok(())
}

/// What an instruction reads beside its operands: the last instruction before
/// it in its block writing flag A, and setting rtop, where it reads either.
#[derive(Copy, Clone)]
struct Before {
    flag: u32,
    rtop: u32,
}

/// The instructions of `blocks` nothing needs dropped, `temps` the
/// temporaries they name.
pub(super) fn drop_dead(blocks: &mut [MBlock], temps: usize) -> Result<(), Refusal> {
    let total: usize = blocks.iter().map(|block| block.insts.len()).sum();
    let mut before = Vec::new();
    // Each temporary's writers, a chain through `writers` newest first.
    let mut newest = filled(temps, NONE)?;
    let mut writers: Vec<(u32, u32)> = Vec::new();
    let mut live = BitVec::try_with_len(total, false).map_err(|_| Refusal::OutOfMemory)?;
    let mut pending: Vec<u32> = Vec::new();
    let mut insts: Vec<&MInst> = Vec::new();
    for block in blocks.iter() {
        let (mut flag, mut rtop) = (NONE, NONE);
        for inst in &block.insts {
            let at = u32::try_from(insts.len()).map_err(|_| Refusal::Budget)?;
            push(&mut insts, inst)?;
            push(
                &mut before,
                Before {
                    flag: if inst.reads_flags() { flag } else { NONE },
                    rtop: if inst.reads_rtop() { rtop } else { NONE },
                },
            )?;
            if let Some(Loc::Temp(t)) = inst.dst {
                let newest = newest.get_mut(t as usize).ok_or(Refusal::Malformed)?;
                let link = u32::try_from(writers.len()).map_err(|_| Refusal::Budget)?;
                push(&mut writers, (at, core::mem::replace(newest, link)))?;
            }
            if inst.writes_flags() {
                flag = at;
            }
            if inst.sets_rtop() {
                rtop = at;
            }
            if acts(inst) {
                push(&mut pending, at)?;
            }
        }
        // The flag its branch or the next block may read.
        if flag != NONE {
            push(&mut pending, flag)?;
        }
    }
    while let Some(at) = pending.pop() {
        if live.set(at as usize, true) != Some(false) {
            continue;
        }
        let inst = insts.get(at as usize).ok_or(Refusal::Malformed)?;
        let Before { flag, rtop } = *before.get(at as usize).ok_or(Refusal::Malformed)?;
        for source in [flag, rtop] {
            if source != NONE {
                push(&mut pending, source)?;
            }
        }
        let kept = inst.dst.filter(|_| inst.writes_partly());
        for loc in inst.reads().chain(kept) {
            let Loc::Temp(t) = loc else {
                continue;
            };
            let slot = newest.get_mut(t as usize).ok_or(Refusal::Malformed)?;
            // Its every writer is pending once followed, so its chain is
            // walked once.
            let mut link = core::mem::replace(slot, NONE);
            while link != NONE {
                let &(writer, older) = writers.get(link as usize).ok_or(Refusal::Malformed)?;
                push(&mut pending, writer)?;
                link = older;
            }
        }
    }
    drop(insts);
    let mut at = 0usize;
    for block in blocks {
        block.insts.retain(|_| {
            at += 1;
            live.get(at - 1) == Some(true)
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "dead_tests.rs"]
mod tests;
