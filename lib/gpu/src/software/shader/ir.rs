//! The program a tile runs: `lib/shaderir`'s instructions over registers
//! allocated as planes of a word per lane or words the tile shares, its
//! blocks' edges and their sequenced copies filed flat, and its bindings
//! placed among their sets' descriptors.

use alloc::vec::Vec;

use tairix_codegen::moves::Move;
pub(crate) use tairix_shaderir::ir::{
    Atomic, BitField, Builtin, Carries, Cmp, Conv, Derivative, Fixed, Fold, Given, Group, Image,
    ImageOp, Inst, Linear, Num, Op1, Op2, Op3, Order, Pack, Plan, Port, Reg, Relation, Root,
    Scalar, Scan, Shift, Step, Wide,
};

/// The lanes a tile runs at once: the width of a register plane and of a
/// lane mask.
pub(crate) const LANES: usize = 64;

/// What one lane's run of `inst` costs, in words it reads, computes or
/// writes, and never less than one: what the work meter is charged, so a
/// deadline is checked in proportion to time spent.
pub(crate) fn work(inst: &Inst, program: &Program) -> u64 {
    let words = match *inst {
        Inst::Copy { words, .. } | Inst::Zero { words, .. } | Inst::Select { words, .. } => words,
        Inst::Map1 { num, count, .. }
        | Inst::Map2 { num, count, .. }
        | Inst::Map3 { num, count, .. }
        | Inst::Shift { num, count, .. }
        | Inst::Compare { num, count, .. }
        | Inst::Wide { num, count, .. }
        | Inst::BitField { num, count, .. }
        | Inst::Ldexp { num, count, .. }
        | Inst::Derivative { num, count, .. } => count.saturating_mul(num.words()),
        Inst::Convert {
            from, to, count, ..
        } => count.saturating_mul(from.words().max(to.words())),
        Inst::AnyAll { count, .. } => count,
        Inst::Linear { op, num, .. } => linear_work(op).saturating_mul(num.words()),
        Inst::Pack { op, .. } => pack_work(op),
        Inst::Extract { count, per, .. } | Inst::Insert { count, per, .. } => {
            count.saturating_mul(per)
        }
        Inst::Chain {
            steps: (first, last),
            ..
        } => last.saturating_sub(first),
        Inst::Load { plan, .. } | Inst::Store { plan, .. } => {
            program.plans.get(plan as usize).map_or(1, Plan::words)
        }
        Inst::Image(at) => program
            .images
            .get(at as usize)
            .map_or(1, |image| image_work(image.op)),
        Inst::Group { op, .. } => group_work(op),
        Inst::ArrayLength { .. }
        | Inst::Atomic { .. }
        | Inst::TexelPointer { .. }
        | Inst::Fence(_) => 1,
    };
    u64::from(words.max(1))
}

/// The products and sums one lane's run of `op` takes, at least: a
/// determinant and an inverse by cofactors bounded by the side's cube and
/// fourth power.
const fn linear_work(op: Linear) -> u32 {
    match op {
        Linear::Scale { count: n }
        | Linear::Dot { n }
        | Linear::Length { n }
        | Linear::Distance { n }
        | Linear::Normalize { n } => n,
        Linear::MatrixVector { rows, cols }
        | Linear::VectorMatrix { rows, cols }
        | Linear::Outer { rows, cols }
        | Linear::Transpose { rows, cols } => rows.saturating_mul(cols),
        Linear::MatrixMatrix { rows, inner, cols } => {
            rows.saturating_mul(inner).saturating_mul(cols)
        }
        Linear::Determinant { n } => n.saturating_mul(n).saturating_mul(n),
        Linear::Inverse { n } => n.saturating_mul(n).saturating_mul(n).saturating_mul(n),
        Linear::Cross => 6,
        Linear::FaceForward { n } | Linear::Reflect { n } | Linear::Refract { n, .. } => {
            n.saturating_mul(3)
        }
    }
}

const fn pack_work(op: Pack) -> u32 {
    match op {
        Pack::Halves { count } | Pack::UnpackHalves { count } => count,
        _ => 4,
    }
}

/// The texel words one lane's run of `op` decodes at most: a filtered sample
/// reads eight texels at each of two levels.
const fn image_work(op: ImageOp) -> u32 {
    match op {
        ImageOp::Sample { .. } | ImageOp::Gather { .. } | ImageOp::QueryLod => 64,
        ImageOp::Fetch | ImageOp::Read | ImageOp::Write { .. } => 8,
        ImageOp::QuerySizeLod { .. }
        | ImageOp::QuerySize
        | ImageOp::QueryLevels
        | ImageOp::QuerySamples => 4,
    }
}

const fn group_work(op: Group) -> u32 {
    match op {
        Group::AllEqual { num, count } | Group::Fold { num, count, .. } => {
            count.saturating_mul(num.words())
        }
        Group::Broadcast { words } | Group::BroadcastFirst { words } => words,
        Group::Ballot
        | Group::InverseBallot
        | Group::BallotBitExtract
        | Group::BallotBitCount(_)
        | Group::BallotFindLsb
        | Group::BallotFindMsb => 4,
        Group::Elect | Group::All | Group::Any => 1,
    }
}

/// Where a block's lanes go next.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Term {
    Branch(u32),
    Conditional {
        cond: Reg,
        then: u32,
        other: u32,
    },
    /// The selector's case among `cases`, else `default`.
    Switch {
        selector: Reg,
        wide: bool,
        cases: (u32, u32),
        default: u32,
    },
    /// The lanes end: their entry point returned or reached what cannot be.
    Exit,
    /// The lanes are discarded: a fragment's kill or termination.
    Kill,
    /// A barrier across the workgroup's tiles, then the edge.
    Barrier(u32),
}

/// One edge a terminator takes: the block it reaches and the phi copies it
/// makes on the way, in order.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Edge {
    pub(crate) target: u32,
    pub(crate) copies: (u32, u32),
}

/// A block: its instructions and its terminator.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Block {
    pub(crate) insts: (u32, u32),
    pub(crate) term: Term,
}

/// A binding the program reaches, placed among its set's descriptors, which
/// a dispatch resolves through its bind sets.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Placed {
    pub(crate) binding: tairix_shaderir::ir::Binding,
    /// Where its first descriptor lies among its set's, once the pipeline's
    /// layout places it.
    pub(crate) first: u32,
}

/// Whether a workgroup of `invocations` takes tiles of its own: one of more
/// than half a tile does, and smaller ones share a tile.
pub(crate) const fn owns_tiles(invocations: usize) -> bool {
    invocations > LANES / 2
}

/// A lowered entry point.
#[derive(Debug)]
pub(crate) struct Program {
    pub(crate) insts: Vec<Inst>,
    pub(crate) blocks: Vec<Block>,
    pub(crate) edges: Vec<Edge>,
    pub(crate) moves: Vec<Move<Reg>>,
    /// Each switch case's literal and the edge it takes.
    pub(crate) cases: Vec<(u64, u32)>,
    pub(crate) steps: Vec<Step>,
    /// Each image instruction's operation, apart so every instruction is
    /// not as large as the largest.
    pub(crate) images: Vec<Image>,
    pub(crate) plans: Vec<Plan>,
    pub(crate) scalars: Vec<Scalar>,
    pub(crate) bindings: Vec<Placed>,
    /// The descriptors its bindings read, all together.
    pub(crate) descriptors: u64,
    pub(crate) given: Vec<Given>,
    /// A vertex or fragment stage's ports: what its fixed function feeds
    /// before the tile runs, and what it reads back after.
    pub(crate) inputs: Vec<Port>,
    pub(crate) outputs: Vec<Port>,
    /// The constants the uniform registers start with, from slot zero.
    pub(crate) constants: Vec<u32>,
    /// How many words of planes, uniform registers, private memory, shared
    /// memory and workgroup memory a tile and its workgroup use.
    pub(crate) varying_words: u32,
    pub(crate) uniform_words: u32,
    pub(crate) private_words: u32,
    pub(crate) shared_words: u32,
    pub(crate) workgroup_words: u32,
    pub(crate) workgroup_size: [u32; 3],
    /// Whether a block ends at a barrier, where a workgroup's tiles wait on
    /// one another, so each keeps its own memory meanwhile.
    pub(crate) barriers: bool,
}

/// A program's tables free as long as they are large, so no fair lock is held
/// as they go.
#[cfg(test)]
impl Drop for Program {
    fn drop(&mut self) {
        crate::fair::held::note_drop();
    }
}

impl Program {
    /// A program of nothing for workgroups of `workgroup_size`, which an
    /// interpreter's test runs one instruction of at a time.
    #[cfg(test)]
    pub(crate) const fn empty(workgroup_size: [u32; 3]) -> Self {
        Self {
            insts: Vec::new(),
            blocks: Vec::new(),
            edges: Vec::new(),
            moves: Vec::new(),
            cases: Vec::new(),
            steps: Vec::new(),
            images: Vec::new(),
            plans: Vec::new(),
            scalars: Vec::new(),
            bindings: Vec::new(),
            descriptors: 0,
            given: Vec::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            constants: Vec::new(),
            varying_words: 0,
            uniform_words: 0,
            private_words: 0,
            shared_words: 0,
            workgroup_words: 0,
            workgroup_size,
            barriers: false,
        }
    }

    pub(crate) fn inst_range(&self, range: (u32, u32)) -> &[Inst] {
        self.insts
            .get(range.0 as usize..range.1 as usize)
            .unwrap_or(&[])
    }

    /// Its tables given back what they grew past their entries, as it is held
    /// and charged for as long as its pipeline lives.
    pub(crate) fn trim(&mut self) {
        use tairix_util::fallible::trim;
        trim(&mut self.insts);
        trim(&mut self.blocks);
        trim(&mut self.edges);
        trim(&mut self.moves);
        trim(&mut self.cases);
        trim(&mut self.steps);
        trim(&mut self.images);
        trim(&mut self.plans);
        trim(&mut self.scalars);
        trim(&mut self.bindings);
        trim(&mut self.given);
        trim(&mut self.inputs);
        trim(&mut self.outputs);
        trim(&mut self.constants);
    }

    /// The bytes of memory it holds past its own size.
    pub(crate) fn held_bytes(&self) -> u64 {
        use tairix_util::fallible::held;
        [
            held(&self.insts),
            held(&self.blocks),
            held(&self.edges),
            held(&self.moves),
            held(&self.cases),
            held(&self.steps),
            held(&self.images),
            held(&self.plans),
            held(&self.scalars),
            held(&self.bindings),
            held(&self.given),
            held(&self.inputs),
            held(&self.outputs),
            held(&self.constants),
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }
}
