//! Subgroup operations: what a batch's lanes compute together, a batch being a
//! subgroup — sixteen of a workgroup's invocations, or the vertices or the four
//! quads of fragments the hardware shades at once.
//!
//! The V3D 4.2 folds and votes over its lanes by nothing but a rotation of one
//! accumulator across them, so every operation is made of those. A lane taking
//! no part is given what changes no answer before any other reads it: what the
//! hardware left in one it never started may be another context's, and
//! admission lets nothing cross the lanes until it is written over.

use alloc::vec::Vec;

use tairix_shaderir::ir::{Fold, Group, Num, Op1, Reg, Relation, Scan};

use super::mach::{Loc, MInst, Op, Sig, Src};
use super::select::{Kept, Runs, Sel};
use super::{imm, push, Refusal, Unsupported};
use crate::program::{fills_batches, LANES};
use crate::qpu::{AddOp, Cond, Magic, MulOp, Push, Rotation, Update};

/// The lanes a scan in no order takes in at each step, and a fold of several
/// words: as many as it has already, from so many lanes below.
const STEPS: [u8; 4] = [1, 2, 4, 8];

/// What a fold of one word takes in, three at a step: a rotation waits on what
/// it rotates, and three of the same wait once.
const STRIDES: [u8; 6] = [1, 2, 3, 4, 8, 12];

/// The most words folded side by side, each in an accumulator of its own.
const ABREAST: usize = 4;

/// The bits of a ballot's first word that name a batch's lanes; its others name
/// none.
const MEMBERS: u32 = (1 << LANES) - 1;

/// A batch's lanes, as a rotation counts them.
const BATCH: u8 = 16;
const _: () = assert!(BATCH as u32 == LANES);

/// What a fold combines two values by.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum By {
    /// An operation of the add ALU's.
    Add(AddOp),
    /// A product of words.
    Product,
    /// A product of singles.
    FloatProduct,
}

/// What `op` combines by, and the value it leaves another unchanged.
const fn folding(op: Fold) -> (By, u32) {
    match op {
        Fold::IAdd => (By::Add(AddOp::Add), 0),
        Fold::IMul => (By::Product, 1),
        Fold::SMin => (By::Add(AddOp::Min), i32::MAX.cast_unsigned()),
        Fold::SMax => (By::Add(AddOp::Max), i32::MIN.cast_unsigned()),
        Fold::UMin => (By::Add(AddOp::UMin), u32::MAX),
        Fold::UMax => (By::Add(AddOp::UMax), 0),
        Fold::FAdd => (By::Add(AddOp::FAdd), 0.0f32.to_bits()),
        Fold::FMul => (By::FloatProduct, 1.0f32.to_bits()),
        Fold::FMin => (By::Add(AddOp::FMin), f32::INFINITY.to_bits()),
        Fold::FMax => (By::Add(AddOp::FMax), f32::NEG_INFINITY.to_bits()),
        Fold::BitAnd => (By::Add(AddOp::And), u32::MAX),
        Fold::LogicalAnd => (By::Add(AddOp::And), 1),
        Fold::BitOr | Fold::LogicalOr => (By::Add(AddOp::Or), 0),
        Fold::BitXor | Fold::LogicalXor => (By::Add(AddOp::Xor), 0),
    }
}

/// Where flag A says a lane takes part.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Part {
    Set,
    Clear,
}

/// A temporary as an operand.
const fn read(t: u32) -> Src {
    Src::Loc(Loc::Temp(t))
}

impl Sel<'_> {
    /// The subgroup operation `op`.
    pub(super) fn group(&mut self, op: Group, dst: Reg, a: Reg, b: Reg) -> Result<(), Refusal> {
        match op {
            Group::Elect => {
                self.first()?;
                let elected = self.pick(Src::Imm(imm(1)?), Src::Imm(imm(0)?))?;
                self.give_words(dst, &[elected])
            }
            Group::All | Group::Any => {
                let vote = self.src(a, 0)?;
                let (by, identity) = folding(if op == Group::All {
                    Fold::LogicalAnd
                } else {
                    Fold::LogicalOr
                });
                let identity = self.konst(identity)?;
                let held = self.partaking(&[vote], identity)?;
                let all = self.folded(by, &held)?;
                self.give_held(dst, &all)
            }
            Group::AllEqual { num, count } => self.all_equal(num, count, dst, a),
            Group::Broadcast { words } => self.broadcast(words, dst, a, b),
            Group::BroadcastFirst { words } => {
                let values = self.words_of(a, words)?;
                let first = self.as_the_first(&values)?;
                self.give_words(dst, &first)
            }
            Group::Ballot => self.ballot(dst, a),
            Group::InverseBallot
            | Group::BallotBitExtract
            | Group::BallotBitCount(_)
            | Group::BallotFindLsb
            | Group::BallotFindMsb => {
                let answer = self.read_ballot(op, a, b)?;
                self.give_words(dst, &[answer])
            }
            Group::Fold {
                op,
                num,
                count,
                scan,
            } => self.fold((op, num, count), scan, dst, a),
        }
    }

    /// Whether every lane of a batch is a running invocation's: a workgroup
    /// fills whole batches, and none has parted from the rest.
    fn whole(&self) -> bool {
        self.started() && !self.divergent
    }

    /// Whether the hardware starts every lane of a batch.
    fn started(&self) -> bool {
        matches!(self.runs, Runs::Compute(form) if fills_batches(form.workgroup_size))
    }

    /// Each word of `reg`, of `words`.
    fn words_of(&mut self, reg: Reg, words: u32) -> Result<Vec<Src>, Refusal> {
        let mut values = Vec::new();
        for k in 0..words {
            push(&mut values, self.src(reg, k)?)?;
        }
        Ok(values)
    }

    /// A fresh temporary living in accumulators alone, as `kept` says.
    fn briefly(&mut self, kept: Kept) -> Result<u32, Refusal> {
        let t = self.temp()?;
        let info = self.temps.get_mut(t as usize).ok_or(Refusal::Malformed)?;
        (info.kept, info.no_spill) = (kept, true);
        Ok(t)
    }

    /// `src` written to `t` by the lanes `cond` holds in.
    fn put_where(&mut self, cond: Cond, t: u32, src: Src) -> Result<(), Refusal> {
        let dst = Some(Loc::Temp(t));
        let mut inst = MInst::alu(Op::Mul(MulOp::Mov), dst, Some(src), None);
        inst.cond = cond;
        self.emit(inst)
    }

    /// Flag A set, or clear, where a lane takes part: one running, and covering
    /// something of its pixel or started at all; `None` where every lane does.
    fn part(&mut self) -> Result<Option<Part>, Refusal> {
        if self.whole() {
            return Ok(None);
        }
        if !self.divergent {
            self.covers_nothing(Push::Z, Update::None)?;
            return Ok(Some(Part::Clear));
        }
        self.activity()?;
        if !self.started() {
            self.covers_nothing(Push::None, Update::AndNz)?;
        }
        Ok(Some(Part::Set))
    }

    /// Flag A left holding where a lane takes part and `op` of `a` and `b` is
    /// zero, or is not, as `zero` says: the condition it holds that as.
    fn part_where(
        &mut self,
        op: Op,
        (a, b): (Src, Option<Src>),
        zero: bool,
    ) -> Result<Cond, Refusal> {
        let update = match self.part()? {
            None => {
                self.flags(op, a, b, Push::Z)?;
                return Ok(if zero { Cond::IfA } else { Cond::IfNa });
            }
            Some(Part::Set) if zero => Update::AndZ,
            Some(Part::Set) => Update::AndNz,
            Some(Part::Clear) if zero => Update::NorNz,
            Some(Part::Clear) => Update::NorZ,
        };
        self.update(op, a, b, update)?;
        Ok(Cond::IfA)
    }

    /// Flag A set in the first lane taking part, and in no other.
    fn first(&mut self) -> Result<(), Refusal> {
        let (first, update) = match self.part()? {
            None => return self.first_lane(),
            Some(Part::Set) => (AddOp::FlaFirst, Update::AndZ),
            Some(Part::Clear) => (AddOp::FlnaFirst, Update::NorNz),
        };
        // What it answers the other lanes no reference states: only not one.
        let first = self.add0(first)?;
        let one = Some(Src::Imm(imm(1)?));
        self.update(Op::Add(AddOp::Xor), first, one, update)
    }

    /// Flag A set in a batch's first lane alone.
    fn first_lane(&mut self) -> Result<(), Refusal> {
        let nowhere = Some(Loc::Magic(Magic::Nop));
        let mut test = MInst::alu(Op::Add(AddOp::Eidx), nowhere, None, None);
        test.push = Push::Z;
        self.emit(test)
    }

    /// `values` each in an accumulator of its own, `identity` in every lane
    /// taking no part.
    fn partaking(&mut self, values: &[Src], identity: Src) -> Result<Vec<u32>, Refusal> {
        let mut held = Vec::new();
        for _ in values {
            push(&mut held, self.briefly(Kept::Rotated)?)?;
        }
        if self.whole() {
            for (&t, &value) in held.iter().zip(values) {
                self.put_where(Cond::Always, t, value)?;
            }
            return Ok(held);
        }
        for &t in &held {
            self.put_where(Cond::Always, t, identity)?;
        }
        let cond = match self.part()? {
            Some(Part::Clear) => Cond::IfNa,
            _ => Cond::IfA,
        };
        for (&t, &value) in held.iter().zip(values) {
            self.put_where(cond, t, value)?;
        }
        Ok(held)
    }

    /// The accumulator `t` rotated up `lanes` lanes into `dst`.
    fn rotate(&mut self, dst: u32, t: u32, lanes: u8) -> Result<(), Refusal> {
        let by = Rotation::up(lanes).ok_or(Refusal::Malformed)?;
        let to = Some(Loc::Temp(dst));
        let mut inst = MInst::alu(Op::Mul(MulOp::Mov), to, Some(read(t)), None);
        inst.sig = Sig::Rot(by);
        self.emit(inst)
    }

    /// The accumulator `t` rotated up `lanes` lanes.
    fn rotated(&mut self, t: u32, lanes: u8) -> Result<Src, Refusal> {
        let to = self.temp()?;
        self.rotate(to, t, lanes)?;
        Ok(read(to))
    }

    /// The first lane's word of `from` in every lane.
    fn spread(&mut self, from: Src) -> Result<Src, Refusal> {
        let every = self.briefly(Kept::Replicated)?;
        self.put_where(Cond::Always, every, from)?;
        self.copied(every)
    }

    /// Lane `lane`'s word of the accumulator `t` in every lane, in `r5`.
    fn shown(&mut self, t: u32, lane: u8) -> Result<u32, Refusal> {
        let every = self.briefly(Kept::Replicated)?;
        if lane == 0 {
            self.put_where(Cond::Always, every, read(t))?;
        } else {
            self.rotate(every, t, BATCH - lane)?;
        }
        Ok(every)
    }

    /// The accumulator `t` copied where it may be read at any time.
    fn copied(&mut self, t: u32) -> Result<Src, Refusal> {
        let word = self.temp()?;
        self.put_where(Cond::Always, word, read(t))?;
        Ok(read(word))
    }

    /// `x` and `y` combined by `by` into `t`, by the lanes `cond` holds in.
    fn combine(&mut self, by: By, (x, y): (Src, Src), t: u32, cond: Cond) -> Result<(), Refusal> {
        let op = match by {
            By::Add(op) => Op::Add(op),
            By::FloatProduct => Op::Mul(MulOp::FMul),
            By::Product => {
                self.emit(MInst::alu(
                    Op::Mul(MulOp::MultOp),
                    Some(Loc::Magic(Magic::Nop)),
                    Some(x),
                    Some(y),
                ))?;
                Op::Mul(MulOp::UMul24)
            }
        };
        let mut inst = MInst::alu(op, Some(Loc::Temp(t)), Some(x), Some(y));
        inst.cond = cond;
        self.emit(inst)
    }

    /// Each of `held` folded by `by` over all sixteen lanes, in every one, by
    /// what no order of them changes.
    fn folded(&mut self, by: By, held: &[u32]) -> Result<Vec<u32>, Refusal> {
        let steps = if held.len() == 1 && by != By::Product {
            STRIDES.chunks(3)
        } else {
            STEPS.chunks(1)
        };
        let mut all = Vec::new();
        for ups in steps {
            let from = if all.is_empty() { held } else { &all };
            all = self.met(by, from, ups)?;
        }
        Ok(all)
    }

    /// Each of `held` combined by `by` with its own word from each of `ups` lanes
    /// below.
    fn met(&mut self, by: By, held: &[u32], ups: &[u8]) -> Result<Vec<u32>, Refusal> {
        let mut met = Vec::new();
        for _ in held {
            push(&mut met, self.briefly(Kept::Rotated)?)?;
        }
        for (k, &up) in ups.iter().enumerate() {
            let mut below = Vec::new();
            for &t in held {
                push(&mut below, self.rotated(t, up)?)?;
            }
            let so_far = if k == 0 { held } else { &met };
            for ((&t, &had), below) in met.iter().zip(so_far).zip(below) {
                self.combine(by, (below, read(had)), t, Cond::Always)?;
            }
        }
        Ok(met)
    }

    /// `t` folded by `by` over the lanes in their order from `identity`, in
    /// every lane: the first lane shown each in turn.
    fn folded_in_turn(&mut self, by: By, t: u32, identity: Src) -> Result<Src, Refusal> {
        let all = self.temp()?;
        self.combine(by, (identity, read(t)), all, Cond::Always)?;
        for lane in 1..BATCH {
            let next = self.rotated(t, BATCH - lane)?;
            self.combine(by, (read(all), next), all, Cond::Always)?;
        }
        self.spread(read(all))
    }

    /// Each of `held` folded by `by` over the lanes up to each and it, by what
    /// no order of them changes.
    fn scanned(&mut self, by: By, held: &[u32]) -> Result<(), Refusal> {
        let lane = self.add0(AddOp::Eidx)?;
        for up in STEPS {
            let mut below = Vec::new();
            for &t in held {
                push(&mut below, self.rotated(t, up)?)?;
            }
            // Flag A set in the lanes with none so far below, which are done.
            let reach = Some(Src::Imm(imm(up.into())?));
            self.flags(Op::Add(AddOp::Sub), lane, reach, Push::N)?;
            for (&t, below) in held.iter().zip(below) {
                self.combine(by, (below, read(t)), t, Cond::IfNa)?;
            }
        }
        Ok(())
    }

    /// Each of `held` folded by `by` over the lanes below each, and it unless
    /// `scan` leaves it out, in their order from `identity`: every lane is shown
    /// each in turn, and takes those it folds.
    fn scanned_in_turn(
        &mut self,
        by: By,
        scan: Scan,
        held: &[u32],
        identity: Src,
    ) -> Result<Vec<u32>, Refusal> {
        let mut sums = Vec::new();
        for _ in held {
            let sum = self.temp()?;
            self.put_where(Cond::Always, sum, identity)?;
            push(&mut sums, sum)?;
        }
        let lane = self.add0(AddOp::Eidx)?;
        let first = u8::from(scan == Scan::Exclusive);
        for least in first..BATCH {
            // Flag A set in the lanes below `least`, which fold none this far up.
            let bound = Some(Src::Imm(imm(least.into())?));
            self.flags(Op::Add(AddOp::Sub), lane, bound, Push::N)?;
            for (&t, &sum) in held.iter().zip(&sums) {
                let next = self.shown(t, least - first)?;
                self.combine(by, (read(sum), read(next)), sum, Cond::IfNa)?;
            }
        }
        Ok(sums)
    }

    /// Each of `held` moved up a lane, `identity` in the first.
    fn raised(&mut self, held: &[u32], identity: Src) -> Result<Vec<u32>, Refusal> {
        let mut raised = Vec::new();
        for &t in held {
            let to = self.briefly(Kept::Rotated)?;
            self.rotate(to, t, 1)?;
            push(&mut raised, to)?;
        }
        self.first_lane()?;
        for &t in &raised {
            self.put_where(Cond::IfA, t, identity)?;
        }
        Ok(raised)
    }

    /// The components of `a` folded as `scan` says.
    fn fold(
        &mut self,
        (op, num, count): (Fold, Num, u32),
        scan: Scan,
        dst: Reg,
        a: Reg,
    ) -> Result<(), Refusal> {
        match num {
            Num::Bool | Num::I32 | Num::F32 => {}
            Num::I64 | Num::F64 => return Err(Refusal::Unsupported(Unsupported::Wide)),
            Num::I16 | Num::F16 => return Err(Refusal::Malformed),
        }
        let values = self.words_of(a, count)?;
        let (by, identity) = folding(op);
        let identity = self.konst(identity)?;
        let extreme = matches!(op, Fold::FMin | Fold::FMax);
        let held = if extreme {
            self.numbers(&values, identity)?
        } else {
            self.partaking(&values, identity)?
        };
        let in_turn = matches!(op, Fold::FAdd | Fold::FMul);
        match (scan, in_turn) {
            (Scan::Reduce, true) => {
                let mut all = Vec::new();
                for &t in &held {
                    push(&mut all, self.folded_in_turn(by, t, identity)?)?;
                }
                self.give_words(dst, &all)
            }
            (Scan::Reduce, false) => {
                let folded = self.folded(by, &held)?;
                if !extreme {
                    return self.give_held(dst, &folded);
                }
                // Each lane met the zeros of either sign in an order of its
                // own, and every lane is owed one answer.
                let mut all = Vec::new();
                for t in folded {
                    push(&mut all, self.spread(read(t))?)?;
                }
                self.give_words(dst, &all)
            }
            (Scan::Inclusive | Scan::Exclusive, true) => {
                let sums = self.scanned_in_turn(by, scan, &held, identity)?;
                self.give_held(dst, &sums)
            }
            (Scan::Inclusive, false) => {
                self.scanned(by, &held)?;
                self.give_held(dst, &held)
            }
            (Scan::Exclusive, false) => {
                let held = self.raised(&held, identity)?;
                self.scanned(by, &held)?;
                self.give_held(dst, &held)
            }
        }
    }

    /// [`Self::partaking`], `identity` in place of a `NaN` too: which of one and a
    /// number the ALU's minimum and maximum answer no reference states.
    fn numbers(&mut self, values: &[Src], identity: Src) -> Result<Vec<u32>, Refusal> {
        let mut held = Vec::new();
        for &value in values {
            let t = self.briefly(Kept::Rotated)?;
            self.put_where(Cond::Always, t, identity)?;
            let itself = (value, Some(value));
            let cond = self.part_where(Op::Add(AddOp::FCmp), itself, true)?;
            self.put_where(cond, t, value)?;
            push(&mut held, t)?;
        }
        Ok(held)
    }

    /// Each of `values` as the first lane taking part holds it, in every lane.
    fn as_the_first(&mut self, values: &[Src]) -> Result<Vec<Src>, Refusal> {
        let mut answers = Vec::new();
        for some in values.chunks(ABREAST) {
            if self.whole() {
                for &value in some {
                    push(&mut answers, self.spread(value)?)?;
                }
                continue;
            }
            let mut held = Vec::new();
            for _ in some {
                let t = self.briefly(Kept::Rotated)?;
                self.put_where(Cond::Always, t, Src::Imm(imm(0)?))?;
                push(&mut held, t)?;
            }
            self.first()?;
            for (&t, &value) in held.iter().zip(some) {
                self.put_where(Cond::IfA, t, value)?;
            }
            for t in self.folded(By::Add(AddOp::Or), &held)? {
                push(&mut answers, self.copied(t)?)?;
            }
        }
        Ok(answers)
    }

    /// The `words` of `a` as the lane `b` names holds them, noughts where it
    /// takes no part or is past the batch.
    fn broadcast(&mut self, words: u32, dst: Reg, a: Reg, b: Reg) -> Result<(), Refusal> {
        // The validator admits a constant alone, which specializing fixes.
        let lane = self.constant(b, 0).ok_or(Refusal::Malformed)?;
        let nought = Src::Imm(imm(0)?);
        let lane = u8::try_from(lane).ok().filter(|&lane| lane < BATCH);
        let mut answers = Vec::new();
        let Some(lane) = lane else {
            for _ in 0..words {
                push(&mut answers, nought)?;
            }
            return self.give_words(dst, &answers);
        };
        let values = self.words_of(a, words)?;
        for some in values.chunks(ABREAST) {
            for t in self.partaking(some, nought)? {
                let every = self.shown(t, lane)?;
                push(&mut answers, self.copied(every)?)?;
            }
        }
        self.give_words(dst, &answers)
    }

    /// Whether every lane taking part holds the same in each component of `a`:
    /// floats as they compare, a `NaN` like nothing.
    fn all_equal(&mut self, num: Num, count: u32, dst: Reg, a: Reg) -> Result<(), Refusal> {
        let float = match num {
            Num::Bool | Num::I32 => false,
            Num::F32 => true,
            Num::I64 | Num::F64 => return Err(Refusal::Unsupported(Unsupported::Wide)),
            Num::I16 | Num::F16 => return Err(Refusal::Malformed),
        };
        let (nought, one) = (Src::Imm(imm(0)?), Src::Imm(imm(1)?));
        let values = self.words_of(a, count)?;
        let first = self.as_the_first(&values)?;
        // Nought where each component is the first lane's.
        let mut differs = None;
        for (&value, &first) in values.iter().zip(&first) {
            let apart = if float {
                let same = self.fcmp(Relation::Equal, true, value, first)?;
                self.choose(same, nought, one)?
            } else {
                self.add(AddOp::Xor, value, first)?
            };
            differs = Some(match differs {
                None => apart,
                Some(so_far) => self.add(AddOp::Or, so_far, apart)?,
            });
        }
        let differs = differs.ok_or(Refusal::Malformed)?;
        let t = self.briefly(Kept::Rotated)?;
        self.put_where(Cond::Always, t, one)?;
        let cond = self.part_where(Op::Mul(MulOp::Mov), (differs, None), false)?;
        self.put_where(cond, t, nought)?;
        let all = self.folded(By::Add(AddOp::And), &[t])?;
        self.give_held(dst, &all)
    }

    /// A bit for each lane whose Boolean `a` holds, in the place of the lane.
    fn ballot(&mut self, dst: Reg, a: Reg) -> Result<(), Refusal> {
        let vote = self.src(a, 0)?;
        let lane = self.add0(AddOp::Eidx)?;
        let bit = self.add(AddOp::Shl, Src::Imm(imm(1)?), lane)?;
        let nought = Src::Imm(imm(0)?);
        let t = self.briefly(Kept::Rotated)?;
        self.put_where(Cond::Always, t, nought)?;
        let cond = self.part_where(Op::Mul(MulOp::Mov), (vote, None), false)?;
        self.put_where(cond, t, bit)?;
        let cast = self.folded(By::Add(AddOp::Or), &[t])?;
        let cast = *cast.first().ok_or(Refusal::Malformed)?;
        self.give_words(dst, &[read(cast), nought, nought, nought])
    }

    /// What `op` reads of the ballot `a`, whose bits past the batch's lanes
    /// name none: what each lane answers of its own copy.
    fn read_ballot(&mut self, op: Group, a: Reg, b: Reg) -> Result<Src, Refusal> {
        let word = self.src(a, 0)?;
        let members = self.konst(MEMBERS)?;
        let one = Src::Imm(imm(1)?);
        let held = self.add(AddOp::And, word, members)?;
        match op {
            Group::InverseBallot | Group::BallotBitExtract => {
                let at = if op == Group::InverseBallot {
                    self.add0(AddOp::Eidx)?
                } else {
                    // Any bit past the batch's is as one just past them.
                    let (at, past) = (self.src(b, 0)?, self.konst(LANES)?);
                    self.add(AddOp::UMin, at, past)?
                };
                let down = self.add(AddOp::Shr, held, at)?;
                self.add(AddOp::And, down, one)
            }
            Group::BallotBitCount(Scan::Reduce) => self.int1(Op1::BitCount, held),
            Group::BallotBitCount(scan) => {
                let lane = self.add0(AddOp::Eidx)?;
                let first = if scan == Scan::Inclusive {
                    Src::Imm(imm(2)?)
                } else {
                    one
                };
                let past = self.add(AddOp::Shl, first, lane)?;
                let below = self.add(AddOp::Sub, past, one)?;
                let held = self.add(AddOp::And, held, below)?;
                self.int1(Op1::BitCount, held)
            }
            Group::BallotFindLsb => self.int1(Op1::FindILsb, held),
            Group::BallotFindMsb => self.int1(Op1::FindUMsb, held),
            _ => Err(Refusal::Malformed),
        }
    }

    /// What each of `held` holds as `dst`'s words.
    fn give_held(&mut self, dst: Reg, held: &[u32]) -> Result<(), Refusal> {
        let mut values = Vec::new();
        for &t in held {
            push(&mut values, read(t))?;
        }
        self.give_words(dst, &values)
    }

    /// `values` as `dst`'s words, noughts in a lane beside a primitive where
    /// its quad reads it: it takes part in no subgroup operation.
    fn give_words(&mut self, dst: Reg, values: &[Src]) -> Result<(), Refusal> {
        if !self.quads {
            for (k, &value) in (0u32..).zip(values) {
                self.mov(Self::dst(dst, k)?, value, false)?;
            }
            return Ok(());
        }
        let mut words = Vec::new();
        for _ in values {
            let t = self.temp()?;
            self.put_where(Cond::Always, t, Src::Imm(imm(0)?))?;
            push(&mut words, t)?;
        }
        self.covers_nothing(Push::Z, Update::None)?;
        for (&t, &value) in words.iter().zip(values) {
            self.put_where(Cond::IfNa, t, value)?;
        }
        for (k, &t) in (0u32..).zip(&words) {
            self.mov(Self::dst(dst, k)?, read(t), false)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "group_tests.rs"]
mod tests;
