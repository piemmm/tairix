//! Machine instructions: each one ALU operation or one signal, over virtual
//! temporaries until registers are allocated and the schedule pairs them into
//! QPU instructions.

use alloc::vec::Vec;

use tairix_spirv::Interpolation;

use super::{filled, Refusal};
use crate::program::Uniform;
use crate::qpu::{
    AddOp, BranchCond, Cond, Magic, MsfIgnore, MulOp, Pack, Push, Rotation, SmallImm, Unpack,
    Update,
};

/// Where a value lives: a temporary before allocation, a register after, or
/// a magic address written to.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) enum Loc {
    /// A virtual temporary.
    Temp(u32),
    /// Accumulator `r0`–`r5`.
    Acc(u8),
    /// A register-file register.
    Rf(u8),
    /// A magic address, written and never read.
    Magic(Magic),
}

impl Loc {
    /// The temporary it is, where it is one.
    pub(crate) const fn temp(self) -> Option<u32> {
        match self {
            Self::Temp(t) => Some(t),
            Self::Acc(_) | Self::Rf(_) | Self::Magic(_) => None,
        }
    }
}

/// Where the VPM row a store writes is loaded for it alone where no small
/// immediate names it: the accumulator `ldunif` loads, which admission follows
/// the uniform into.
pub(crate) const ROW: Loc = Loc::Acc(5);

/// An operand.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Src {
    /// A place's value.
    Loc(Loc),
    /// A small immediate.
    Imm(SmallImm),
}

impl Src {
    /// The temporary whose value it is, where it is one's.
    pub(crate) const fn temp(self) -> Option<u32> {
        match self {
            Self::Loc(loc) => loc.temp(),
            Self::Imm(_) => None,
        }
    }
}

/// The operation an instruction issues, and on which ALU.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Op {
    /// The add ALU's: an integer sum or difference may move to the multiply
    /// ALU's own.
    Add(AddOp),
    /// The multiply ALU's.
    Mul(MulOp),
    /// None: the instruction is its signal alone.
    None,
}

/// The signal an instruction raises.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Sig {
    /// None.
    None,
    /// The next uniform loaded into the destination.
    LdUnif(Uniform),
    /// The next word of the TMU's output loaded into the destination.
    LdTmu,
    /// The next uniform written to the TMU as a lookup's configuration word.
    WrTmuc(Uniform),
    /// The next word of a pixel the tile buffer is read of loaded into the
    /// destination, the read opened by the uniform where one is given.
    LdTile(Option<Uniform>),
    /// A thread switch, taking effect after its two delay slots.
    Thrsw,
    /// The switch into the program's last segment, where alone the tile
    /// buffer is reached: placed once, in the end's block, and nothing where
    /// the program starts there.
    LastThrsw,
    /// A varying's next component interpolated into the destination, by the
    /// W its first operand holds where it varies with perspective: one
    /// instruction here, until the schedule lays each run of them.
    Vary(Interpolation),
    /// The next varying's slope loaded into the destination, its constant
    /// landing in `r5` an instruction later: what [`Self::Vary`] is laid as.
    LdVary,
    /// The operand of the move it is raised beside, an accumulator, rotated
    /// across the lanes.
    Rot(Rotation),
}

/// One machine instruction.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct MInst {
    /// The operation.
    pub op: Op,
    /// Where its result or its signal's load goes.
    pub dst: Option<Loc>,
    /// The first operand.
    pub a: Option<Src>,
    /// The second.
    pub b: Option<Src>,
    /// Each operand's unpack.
    pub unpack: [Unpack; 2],
    /// The result's pack.
    pub pack: Pack,
    /// When it writes.
    pub cond: Cond,
    /// The flag it pushes.
    pub push: Push,
    /// How it updates flag A.
    pub update: Update,
    /// The signal.
    pub sig: Sig,
    /// The uniform its magic destination reads: a TMU access's configuration.
    pub uniform: Option<Uniform>,
}

impl MInst {
    /// `op` writing `dst` from `a` and `b`, unconditional, flags untouched.
    pub(crate) const fn alu(op: Op, dst: Option<Loc>, a: Option<Src>, b: Option<Src>) -> Self {
        Self {
            op,
            dst,
            a,
            b,
            unpack: [Unpack::None; 2],
            pack: Pack::None,
            cond: Cond::Always,
            push: Push::None,
            update: Update::None,
            sig: Sig::None,
            uniform: None,
        }
    }

    /// The signal `sig` alone, loading into `dst`.
    pub(crate) const fn signal(sig: Sig, dst: Option<Loc>) -> Self {
        Self {
            sig,
            ..Self::alu(Op::None, dst, None, None)
        }
    }

    /// Flag A pushed from each lane's activity: set where the execute
    /// register `exec` is zero, as it is in every lane running.
    pub(crate) const fn activity(exec: u32) -> Self {
        Self {
            push: Push::Z,
            ..Self::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Magic(Magic::Nop)),
                Some(Src::Loc(Loc::Temp(exec))),
                None,
            )
        }
    }

    /// Whether it switches threads, which loses the accumulators, flag A and
    /// rtop.
    pub(crate) fn switches(&self) -> bool {
        matches!(self.sig, Sig::Thrsw | Sig::LastThrsw)
    }

    /// Whether it does nothing but copy its operand, whole.
    pub(crate) fn copies(&self) -> bool {
        self.moves() && self.cond == Cond::Always
    }

    /// Whether it does nothing but that in the lanes it writes.
    pub(crate) fn moves(&self) -> bool {
        self.op == Op::Mul(MulOp::Mov)
            && self.sig == Sig::None
            && self.unpack == [Unpack::None; 2]
            && self.pack == Pack::None
            && !self.writes_flags()
    }

    /// Whether it writes flag A.
    pub(crate) fn writes_flags(&self) -> bool {
        self.push != Push::None || self.update != Update::None
    }

    /// Whether it reads flag A.
    pub(crate) fn reads_flags(&self) -> bool {
        self.cond != Cond::Always
            || self.update != Update::None
            || matches!(self.op, Op::Add(AddOp::FlaFirst | AddOp::FlnaFirst))
    }

    /// Whether it rotates its operand across the lanes.
    pub(crate) fn rotates(&self) -> bool {
        matches!(self.sig, Sig::Rot(_))
    }

    /// Whether it reads rtop: a `umul24` adds the cross terms its `multop`
    /// left there.
    pub(crate) fn reads_rtop(&self) -> bool {
        self.op == Op::Mul(MulOp::UMul24)
    }

    /// Whether it sets rtop whole.
    pub(crate) fn sets_rtop(&self) -> bool {
        self.op == Op::Mul(MulOp::MultOp) && self.cond == Cond::Always
    }

    /// The temporaries and registers it reads.
    pub(crate) fn reads(&self) -> impl Iterator<Item = Loc> + '_ {
        [self.a, self.b]
            .into_iter()
            .flatten()
            .filter_map(|src| match src {
                Src::Loc(loc) => Some(loc),
                Src::Imm(_) => None,
            })
    }

    /// Whether its write keeps the old value in some lanes: a conditional
    /// write, or a pack into half the word.
    pub(crate) fn writes_partly(&self) -> bool {
        self.cond != Cond::Always || self.pack != Pack::None
    }
}

/// How a block ends.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Exit {
    /// Into the next block.
    Next,
    /// To block `target` where `cond` holds over the lanes' flag A, those
    /// `ignore` names not voting; where it does not, to `otherwise` or into
    /// the next block.
    Branch {
        /// When it is taken.
        cond: BranchCond,
        /// Which lanes do not vote.
        ignore: MsfIgnore,
        /// The block.
        target: u32,
        /// Where an untaken branch goes, if not into the next block.
        otherwise: Option<u32>,
    },
    /// The program's end.
    End,
}

/// A block of machine instructions.
#[derive(Clone, Debug, Default)]
pub(crate) struct MBlock {
    /// Its instructions.
    pub insts: Vec<MInst>,
    /// How it ends.
    pub exit: Option<Exit>,
}

impl MBlock {
    /// The blocks control passes to from this one, the block at `at`.
    pub(crate) fn successors(&self, at: usize) -> impl Iterator<Item = usize> {
        let (first, second) = match self.exit {
            Some(Exit::Next) | None => (Some(at + 1), None),
            Some(Exit::Branch {
                cond: BranchCond::Always,
                target,
                ..
            }) => (Some(target as usize), None),
            Some(Exit::Branch {
                target, otherwise, ..
            }) => (
                Some(target as usize),
                Some(otherwise.map_or(at + 1, |o| o as usize)),
            ),
            Some(Exit::End) => (None, None),
        };
        first.into_iter().chain(second)
    }
}

/// How many instructions of `blocks` write each of `temps` temporaries.
pub(super) fn writers(blocks: &[MBlock], temps: usize) -> Result<Vec<u32>, Refusal> {
    counted(blocks, temps, |inst| [inst.dst.and_then(Loc::temp), None])
}

/// How many of their operands read each.
pub(super) fn readers(blocks: &[MBlock], temps: usize) -> Result<Vec<u32>, Refusal> {
    counted(blocks, temps, |inst| {
        [inst.a, inst.b].map(|src| src.and_then(Src::temp))
    })
}

fn counted(
    blocks: &[MBlock],
    temps: usize,
    names: impl Fn(&MInst) -> [Option<u32>; 2],
) -> Result<Vec<u32>, Refusal> {
    let mut counts = filled(temps, 0u32)?;
    let insts = blocks.iter().flat_map(|block| &block.insts);
    for t in insts.flat_map(names).flatten() {
        let count = counts.get_mut(t as usize).ok_or(Refusal::Malformed)?;
        *count = count.saturating_add(1);
    }
    Ok(counts)
}
