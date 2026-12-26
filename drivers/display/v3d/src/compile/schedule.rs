//! Scheduling and emission: each straight run of allocated machine
//! instructions paired into QPU instructions, the branches and the end laid
//! after them, and the uniform stream laid out in the order the program reads.
//!
//! Pairing is held to what the V3D 4.2 encodes — the instruction is built and
//! encoded, and a pairing it refuses is not made — and to what encoding does
//! not see: one peripheral access an instruction, but for a lookup's
//! configuration word beside one of its coordinates, one uniform read, and a
//! result read, or rotated, only once it is there to be. A thread switch, a
//! branch and the program's end are each moved back so that their delay slots
//! hold the instructions before them.

use alloc::collections::BinaryHeap;
use alloc::vec::Vec;
use core::cmp::Reverse;

use tairix_inline::ArrayVec;
use tairix_spirv::Interpolation;

use super::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use super::regs::Allocated;
use super::{filled, push, Refusal};
use crate::program::{
    Binding, Form, Program, Threads, Uniform, ENTRY_REGISTERS, MAX_INSTRUCTIONS, MAX_SCRATCH_BYTES,
    MAX_UNIFORMS, SLOT_BYTES,
};
use crate::qpu::{
    AddOp, Alu, Branch, BranchCond, CondField, Dest, Flags, Input, Instruction, Magic, MsfIgnore,
    MulOp, Mux, Pack, ReadB, Reg, Signals, Slot, Target, UniformTarget, Unpack,
};

/// The instructions a branch's delay slots take.
const BRANCH_SLOTS: usize = 3;

/// The instructions a thread switch's delay slots take.
const SWITCH_SLOTS: usize = 2;

/// The most machine instructions a QPU instruction holds: an add and a
/// multiply operation, and the uniform and TMU loads beside them.
const WORD_INSTS: usize = 4;

/// The candidates a word refuses before it is closed. A word holds at most
/// [`WORD_INSTS`], so past a few refusals the rest wait for the next word
/// rather than cost a trial each.
const TRIALS: u32 = 16;

/// The places the dependence tables follow: the accumulators, the register
/// file, then the magic addresses.
const PLACES: usize = 6 + 64 + 64;

/// An instruction being built: its machine instructions.
#[derive(Clone, Default)]
struct Word {
    insts: ArrayVec<MInst, WORD_INSTS>,
}

impl Word {
    /// `inst` taken where the instruction still encodes with it, on its own
    /// ALU or, where that is taken, on the other as the operation doing the
    /// same there: an integer's sum or difference on the multiply ALU, and a
    /// move as a value's or with itself on the add ALU.
    fn take(&mut self, inst: MInst) -> bool {
        if self.insts.try_push(inst).is_err() {
            return false;
        }
        if build(&self.insts, false).is_some() {
            return true;
        }
        let moved = match inst.op {
            // The multiply ALU alone rotates.
            _ if inst.rotates() => None,
            Op::Add(AddOp::Add) => Some((Op::Mul(MulOp::Add), inst.b)),
            Op::Add(AddOp::Sub) => Some((Op::Mul(MulOp::Sub), inst.b)),
            Op::Mul(MulOp::Mov) => Some((Op::Add(AddOp::Or), inst.a)),
            _ => None,
        };
        if let Some((op, b)) =
            moved.filter(|_| inst.unpack == [Unpack::None; 2] && inst.pack == Pack::None)
        {
            if let Some(last) = self.insts.last_mut() {
                (last.op, last.b) = (op, b);
            }
            if build(&self.insts, false).is_some() {
                return true;
            }
        }
        self.insts.pop();
        false
    }
}

/// Whether `inst` hands the TMU or the barrier work.
fn starts_work(inst: &MInst) -> bool {
    matches!(
        inst.dst,
        Some(Loc::Magic(m)) if m.reaches_tmu()
            || matches!(m, Magic::Syncb | Magic::Sync | Magic::Syncu)
    ) || matches!(inst.sig, Sig::WrTmuc(_))
}

/// Whether `inst` reaches a peripheral: the TMU, the SFU, the VPM, the tile
/// buffer or a sync.
fn peripheral(inst: &MInst) -> bool {
    let tile = matches!(inst.dst, Some(Loc::Magic(Magic::Tlb | Magic::Tlbu)));
    let op = matches!(
        inst.op,
        Op::Add(
            AddOp::Recip
                | AddOp::Rsqrt
                | AddOp::Exp
                | AddOp::Log
                | AddOp::Sin
                | AddOp::Rsqrt2
                | AddOp::TmuWt
                | AddOp::LdVpmVIn
                | AddOp::StVpmV
                | AddOp::VpmWt
        )
    );
    starts_work(inst) || tile || op || matches!(inst.sig, Sig::LdTmu | Sig::LdTile(_))
}

/// Whether `inst` gives the TMU a lookup's data, coordinate or parameter,
/// issuing nothing.
fn feeds_lookup(inst: &MInst) -> bool {
    matches!(
        inst.dst,
        Some(Loc::Magic(
            Magic::Tmud
                | Magic::Tmut
                | Magic::Tmur
                | Magic::Tmui
                | Magic::Tmub
                | Magic::Tmudref
                | Magic::Tmuoff
        ))
    )
}

fn sfu(inst: &MInst) -> bool {
    matches!(
        inst.op,
        Op::Add(AddOp::Recip | AddOp::Rsqrt | AddOp::Exp | AddOp::Log | AddOp::Sin | AddOp::Rsqrt2)
    )
}

/// The uniform it reads, if any.
fn reads_uniform(inst: &MInst) -> Option<Uniform> {
    match inst.sig {
        Sig::LdUnif(uniform) | Sig::WrTmuc(uniform) => Some(uniform),
        Sig::LdTile(opening) => opening,
        _ => inst.uniform,
    }
}

fn mux_of(loc: Loc) -> Option<Mux> {
    match loc {
        Loc::Acc(0) => Some(Mux::R0),
        Loc::Acc(1) => Some(Mux::R1),
        Loc::Acc(2) => Some(Mux::R2),
        Loc::Acc(3) => Some(Mux::R3),
        Loc::Acc(4) => Some(Mux::R4),
        Loc::Acc(5) => Some(Mux::R5),
        _ => None,
    }
}

fn dest_of(loc: Loc) -> Option<Dest> {
    match loc {
        Loc::Acc(k) => {
            let magic = [
                Magic::R0,
                Magic::R1,
                Magic::R2,
                Magic::R3,
                Magic::R4,
                Magic::R5,
            ];
            magic.get(usize::from(k)).copied().map(Dest::Magic)
        }
        Loc::Rf(r) => Reg::new(r).map(Dest::Reg),
        Loc::Magic(m) => Some(Dest::Magic(m)),
        Loc::Temp(_) => None,
    }
}

/// The QPU instruction a word's machine instructions make, if it encodes.
#[expect(
    clippy::too_many_lines,
    reason = "one instruction's every field, from the machine instructions in it"
)]
fn build(word: &[MInst], thrsw: bool) -> Option<Alu> {
    let mut add = Slot::<AddOp>::NOP;
    let mut mul = Slot::<MulOp>::NOP;
    let mut flags = Flags::NONE;
    let mut signals = if thrsw { Signals::THRSW } else { Signals::NONE };
    let mut sig_dest: Option<Dest> = None;
    let mut rfs: ArrayVec<u8, 2> = ArrayVec::new();
    let mut imm = None;
    let mut rotation = None;
    // The register-file reads and the immediate the operands need, or how far
    // one is rotated in its place.
    for inst in word {
        if let Sig::Rot(by) = inst.sig {
            rotation = Some(by);
            signals = signals | Signals::ROT;
        }
        for src in [inst.a, inst.b].into_iter().flatten() {
            match src {
                Src::Loc(Loc::Rf(r)) => {
                    if !rfs.contains(&r) {
                        rfs.try_push(r).ok()?;
                    }
                }
                Src::Imm(value) => match imm {
                    None => imm = Some(value),
                    Some(other) if other == value => {}
                    Some(_) => return None,
                },
                Src::Loc(Loc::Acc(_)) => {}
                Src::Loc(_) => return None,
            }
        }
    }
    let second = match (rotation, imm) {
        (Some(by), None) => Some(ReadB::Rotate(by)),
        (None, Some(value)) => Some(ReadB::Imm(value)),
        (None, None) => None,
        (Some(_), Some(_)) => return None,
    };
    let (raddr_a, raddr_b) = match (second, rfs.as_slice()) {
        (Some(second), []) => (Reg::new(0)?, second),
        (Some(second), [a]) => (Reg::new(*a)?, second),
        (None, []) => (Reg::new(0)?, ReadB::Reg(Reg::new(0)?)),
        (None, [a]) => (Reg::new(*a)?, ReadB::Reg(Reg::new(0)?)),
        (None, [a, b]) => (Reg::new(*a)?, ReadB::Reg(Reg::new(*b)?)),
        _ => return None,
    };
    let input = |src: Src, unpack: Unpack| -> Option<Input> {
        let mux = match src {
            Src::Loc(Loc::Rf(r)) => {
                if raddr_a.index() == r
                    && !(matches!(raddr_b, ReadB::Reg(b) if b.index() == r)
                        && rfs.first() != Some(&r))
                {
                    Mux::A
                } else {
                    Mux::B
                }
            }
            Src::Loc(loc) => mux_of(loc)?,
            Src::Imm(_) => Mux::B,
        };
        Some(Input { mux, unpack })
    };
    for inst in word {
        let a = match inst.a {
            Some(src) => Some(input(src, inst.unpack[0])?),
            None => None,
        };
        let b = match inst.b {
            Some(src) => Some(input(src, inst.unpack[1])?),
            None => None,
        };
        match inst.op {
            Op::Add(op) => {
                if add.op != AddOp::Nop {
                    return None;
                }
                add = Slot {
                    op,
                    dest: inst.dst.and_then(dest_of),
                    pack: inst.pack,
                    a,
                    b,
                };
                flags.add_cond = inst.cond;
                flags.add_push = inst.push;
                flags.add_update = inst.update;
            }
            Op::Mul(op) => {
                if mul.op != MulOp::Nop {
                    return None;
                }
                mul = Slot {
                    op,
                    dest: inst.dst.and_then(dest_of),
                    pack: inst.pack,
                    a,
                    b,
                };
                flags.mul_cond = inst.cond;
                flags.mul_push = inst.push;
                flags.mul_update = inst.update;
            }
            Op::None => {
                let (sig, dest) = match inst.sig {
                    Sig::LdUnif(_) => match inst.dst {
                        Some(Loc::Acc(5)) => (Signals::LDUNIF, None),
                        Some(loc) => (Signals::LDUNIFRF, Some(dest_of(loc)?)),
                        None => return None,
                    },
                    Sig::LdTmu => (Signals::LDTMU, Some(dest_of(inst.dst?)?)),
                    Sig::LdVary => (Signals::LDVARY, Some(dest_of(inst.dst?)?)),
                    Sig::LdTile(None) => (Signals::LDTLB, Some(dest_of(inst.dst?)?)),
                    Sig::LdTile(Some(_)) => (Signals::LDTLBU, Some(dest_of(inst.dst?)?)),
                    Sig::WrTmuc(_) => (Signals::WRTMUC, None),
                    Sig::Thrsw | Sig::LastThrsw | Sig::Vary(_) | Sig::Rot(_) | Sig::None => {
                        return None
                    }
                };
                if signals.contains(sig) || (dest.is_some() && sig_dest.is_some()) {
                    return None;
                }
                signals = signals | sig;
                if dest.is_some() {
                    sig_dest = dest;
                }
            }
        }
    }
    let cond = match sig_dest {
        Some(dest) => {
            if flags != Flags::NONE {
                return None;
            }
            CondField::SignalDest(dest)
        }
        None => CondField::Flags(flags),
    };
    let alu = Alu {
        add,
        mul,
        raddr_a,
        raddr_b,
        signals,
        cond,
    };
    Instruction::Alu(alu).encode().ok().map(|_| alu)
}

/// The table slot of a place an instruction writes or reads, where it is one
/// the tables follow: nothing writes `-`, and no temporary is left.
fn place(loc: Loc) -> Option<usize> {
    match loc {
        Loc::Magic(Magic::R5rep) => place(Loc::Acc(5)),
        Loc::Acc(k) => Some(usize::from(k)),
        Loc::Rf(r) => Some(6 + usize::from(r)),
        Loc::Magic(Magic::Nop) | Loc::Temp(_) => None,
        Loc::Magic(m) => Some(6 + 64 + usize::from(m as u8)),
    }
}

/// Whether an instruction keeps its order with every other such: a
/// peripheral's; rtop's, which a `multop` sets for its `umul24`; or the
/// lanes' coverage's, which an access and the tile buffer take as it stands.
fn ordered(inst: &MInst) -> bool {
    peripheral(inst)
        || matches!(
            inst.op,
            Op::Mul(MulOp::MultOp | MulOp::UMul24) | Op::Add(AddOp::Msf | AddOp::SetMsf)
        )
}

/// The words a rotation waits after what wrote its operand, however it did: an
/// instruction writes its lanes four a clock, so the next would take the last
/// of them as they were into the first.
const ROTATED: u32 = 2;

/// A run's dependences: each instruction's successors with the words they wait
/// after it, how many it waits on itself, and the first word it may run in
/// after what ran before the run.
struct Graph {
    /// Each instruction's successors, from `first[i]` to `first[i + 1]`.
    first: Vec<u32>,
    successors: Vec<(u32, u32)>,
    waits: Vec<u32>,
    earliest: Vec<u32>,
}

impl Graph {
    /// The dependences of `run`, each on the last instruction that orders
    /// it: the last writer of each place it reads or writes, the readers
    /// since of each place it writes, and the last of the flag writers,
    /// ordered instructions and uniform reads before it. The rest follow by
    /// transitivity, so the edges are linear in the run.
    fn of(run: &[MInst]) -> Result<Self, Refusal> {
        let len = u32::try_from(run.len()).map_err(|_| Refusal::Budget)?;
        let mut edges: Vec<(u32, u32, u32)> = Vec::new();
        let mut writer: [Option<(u32, bool)>; PLACES] = [None; PLACES];
        // Each place's readers since its last write, newest first: a chain
        // through `reads`, each link a reader and the link before it.
        let mut newest: [Option<u32>; PLACES] = [None; PLACES];
        let mut reads: Vec<(u32, Option<u32>)> = Vec::new();
        let mut flag_writer: Option<u32> = None;
        let mut flag_readers: Vec<u32> = Vec::new();
        // The last ordered instruction, and whether it configures a lookup.
        let mut last_ordered: Option<(u32, bool)> = None;
        let mut last_uniform = None;
        let mut earliest = filled(run.len(), 0u32)?;
        for ((i, inst), soonest) in (0..len).zip(run).zip(&mut earliest) {
            let kept = inst.dst.filter(|_| inst.writes_partly());
            let write = inst.dst.and_then(place);
            let written = |loc| place(loc).is_none_or(|p| matches!(writer.get(p), Some(Some(_))));
            if inst.rotates() && !inst.reads().all(written) {
                // The word before the run may have written it.
                *soonest = ROTATED - 1;
            }
            // An SFU's result lands two instructions on: what reads or
            // overwrites it waits that long.
            let after = |(at, sfu): (u32, bool)| (at, if sfu { 2 } else { 1 });
            for loc in inst.reads().chain(kept) {
                if let Some(w) = place(loc).and_then(|p| writer.get(p).copied().flatten()) {
                    let (at, latency) = after(w);
                    let latency = if inst.rotates() { ROTATED } else { latency };
                    push(&mut edges, (at, i, latency))?;
                }
            }
            if let Some(p) = write {
                if let Some(w) = writer.get(p).copied().flatten() {
                    let (at, latency) = after(w);
                    push(&mut edges, (at, i, latency))?;
                }
                let mut link = newest.get(p).copied().flatten();
                while let Some(at) = link {
                    let &(r, before) = reads.get(at as usize).ok_or(Refusal::Malformed)?;
                    push(&mut edges, (r, i, 0))?;
                    link = before;
                }
            }
            if inst.reads_flags() || inst.writes_flags() {
                if let Some(w) = flag_writer {
                    push(&mut edges, (w, i, 1))?;
                }
            }
            if inst.writes_flags() {
                for &r in &flag_readers {
                    push(&mut edges, (r, i, 0))?;
                }
            }
            if ordered(inst) {
                let configures = matches!(inst.sig, Sig::WrTmuc(_));
                if let Some((o, configured)) = last_ordered.replace((i, configures)) {
                    let latency = u32::from(!(configured && feeds_lookup(inst)));
                    push(&mut edges, (o, i, latency))?;
                }
            }
            if reads_uniform(inst).is_some() {
                if let Some(u) = last_uniform.replace(i) {
                    push(&mut edges, (u, i, 1))?;
                }
            }
            for p in inst.reads().chain(kept).filter_map(place) {
                let link = u32::try_from(reads.len()).map_err(|_| Refusal::Budget)?;
                let last = newest.get_mut(p).ok_or(Refusal::Malformed)?;
                push(&mut reads, (i, last.replace(link)))?;
            }
            if let Some(p) = write {
                *writer.get_mut(p).ok_or(Refusal::Malformed)? = Some((i, sfu(inst)));
                *newest.get_mut(p).ok_or(Refusal::Malformed)? = None;
            }
            if inst.reads_flags() {
                push(&mut flag_readers, i)?;
            }
            if inst.writes_flags() {
                flag_writer = Some(i);
                flag_readers.clear();
            }
        }
        Self::laid(earliest, &edges)
    }

    /// The dependences of instructions each `earliest` in its word, each of
    /// `edges` one's, another's that waits on it, and how long.
    fn laid(earliest: Vec<u32>, edges: &[(u32, u32, u32)]) -> Result<Self, Refusal> {
        let mut first = filled(earliest.len() + 1, 0u32)?;
        let mut waits = filled(earliest.len(), 0u32)?;
        for &(from, to, _) in edges {
            *first.get_mut(from as usize + 1).ok_or(Refusal::Malformed)? += 1;
            *waits.get_mut(to as usize).ok_or(Refusal::Malformed)? += 1;
        }
        for at in 1..first.len() {
            let before = first.get(at - 1).copied().unwrap_or(0);
            if let Some(slot) = first.get_mut(at) {
                *slot += before;
            }
        }
        let mut fill = first.clone();
        let mut successors = filled(edges.len(), (0u32, 0u32))?;
        for &(from, to, latency) in edges {
            let slot = fill.get_mut(from as usize).ok_or(Refusal::Malformed)?;
            *successors
                .get_mut(*slot as usize)
                .ok_or(Refusal::Malformed)? = (to, latency);
            *slot += 1;
        }
        Ok(Self {
            first,
            successors,
            waits,
            earliest,
        })
    }

    fn successors(&self, i: u32) -> &[(u32, u32)] {
        let from = self.first.get(i as usize).copied().unwrap_or(0) as usize;
        let to = self.first.get(i as usize + 1).copied().unwrap_or(0) as usize;
        self.successors.get(from..to).unwrap_or(&[])
    }
}

/// A straight run without thread switches, list-scheduled into words: each
/// word takes, in the run's order, every instruction ready by then that
/// fits, an instruction ready once all it waits on are placed far enough
/// before.
fn schedule_run(run: &[MInst]) -> Result<Vec<Word>, Refusal> {
    let mut graph = Graph::of(run)?;
    let mut waits = core::mem::take(&mut graph.waits);
    let mut earliest = core::mem::take(&mut graph.earliest);
    // Ready by this word, by place in the run; and ready only at a later
    // word, by that word.
    let mut ready: BinaryHeap<Reverse<u32>> = BinaryHeap::new();
    let mut later: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::new();
    let mut refused: Vec<u32> = Vec::new();
    for heap_room in [ready.try_reserve(run.len()), later.try_reserve(run.len())] {
        heap_room.map_err(|_| Refusal::OutOfMemory)?;
    }
    refused
        .try_reserve(run.len())
        .map_err(|_| Refusal::OutOfMemory)?;
    for ((i, &w), &at) in (0u32..).zip(&waits).zip(&earliest) {
        if w == 0 {
            later.push(Reverse((at, i)));
        }
    }
    let mut words: Vec<Word> = Vec::new();
    let mut left = run.len();
    while left > 0 {
        let cycle = u32::try_from(words.len()).map_err(|_| Refusal::Budget)?;
        while let Some(&Reverse((at, i))) = later.peek() {
            if at > cycle {
                break;
            }
            later.pop();
            ready.push(Reverse(i));
        }
        let mut word = Word::default();
        let mut used_uniform = false;
        // A peripheral reached, and whether only by a configuration word.
        let mut used_peripheral = None;
        let mut trials = 0;
        while let Some(Reverse(i)) = ready.pop() {
            let inst = *run.get(i as usize).ok_or(Refusal::Malformed)?;
            let joins = used_peripheral == Some(true) && feeds_lookup(&inst);
            let busy = (reads_uniform(&inst).is_some() && used_uniform)
                || (peripheral(&inst) && used_peripheral.is_some() && !joins);
            if busy || !word.take(inst) {
                // Alone it must encode: a selection defect otherwise.
                if word.insts.is_empty() {
                    return Err(Refusal::Malformed);
                }
                refused.push(i);
                trials += 1;
                if trials == TRIALS {
                    break;
                }
                continue;
            }
            left -= 1;
            used_uniform |= reads_uniform(&inst).is_some();
            if peripheral(&inst) {
                used_peripheral = Some(matches!(inst.sig, Sig::WrTmuc(_)));
            }
            for &(next, latency) in graph.successors(i) {
                let at = earliest.get_mut(next as usize).ok_or(Refusal::Malformed)?;
                *at = (*at).max(cycle + latency);
                let wait = waits.get_mut(next as usize).ok_or(Refusal::Malformed)?;
                *wait = wait.checked_sub(1).ok_or(Refusal::Malformed)?;
                if *wait == 0 {
                    // Every successor lies after `i`, so one ready by this
                    // word is still to come in it.
                    if *at <= cycle {
                        ready.push(Reverse(next));
                    } else {
                        later.push(Reverse((*at, next)));
                    }
                }
            }
        }
        ready.extend(refused.drain(..).map(Reverse));
        push(&mut words, word)?;
    }
    Ok(words)
}

/// Where a varying's slope is loaded, and its product with W left.
const SLOPE: Loc = Loc::Acc(0);
const SCALED: Loc = Loc::Acc(1);
/// Where a varying's constant lands, an instruction after its slope's load.
const CONSTANT: Loc = Loc::Acc(5);

/// `run`'s components of varyings interpolated, one a word: each slope loaded
/// a word after the one before, multiplied by its W in the next word and
/// added to its constant in the one after, which lands there and is replaced
/// by the next component's.
fn interpolated(run: &[MInst]) -> Result<Vec<Word>, Refusal> {
    let mut words = filled(run.len() + 2, Word::default())?;
    let from = |loc: Loc| Some(Src::Loc(loc));
    for (k, inst) in run.iter().enumerate() {
        let Sig::Vary(how) = inst.sig else {
            return Err(Refusal::Malformed);
        };
        let load = MInst::signal(Sig::LdVary, Some(SLOPE));
        let fmul = Op::Mul(MulOp::FMul);
        let scale = match how {
            Interpolation::Smooth => Some(MInst::alu(fmul, Some(SCALED), from(SLOPE), inst.a)),
            Interpolation::NoPerspective => Some(MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(SCALED),
                from(SLOPE),
                None,
            )),
            Interpolation::Flat => None,
        };
        let sum = match how {
            Interpolation::Flat => (AddOp::Or, CONSTANT),
            Interpolation::Smooth | Interpolation::NoPerspective => (AddOp::FAdd, SCALED),
        };
        let sum = MInst::alu(Op::Add(sum.0), inst.dst, from(sum.1), from(CONSTANT));
        for (at, step) in (k..).zip([Some(load), scale, Some(sum)]) {
            let word = words.get_mut(at).ok_or(Refusal::Malformed)?;
            if step.is_some_and(|step| !word.take(step)) {
                return Err(Refusal::Malformed);
            }
        }
    }
    Ok(words)
}

/// Whether `word` holds an instruction `of` is true of.
fn holds(word: &Word, of: impl Fn(&MInst) -> bool) -> bool {
    word.insts.iter().any(of)
}

/// Whether a thread switch may be raised in the first of `words` and take
/// effect after the two behind it: an SFU's result would land past it, and a
/// varying's constant.
fn switches(words: &[Word]) -> bool {
    let (Some(first), slots) = (words.first(), words.get(1..).unwrap_or(&[])) else {
        return false;
    };
    let lands_late = |inst: &MInst| sfu(inst) || inst.sig == Sig::LdVary;
    build(&first.insts, true).is_some() && !slots.iter().any(|word| holds(word, lands_late))
}

/// Whether the two switches into the last segment may be raised in the first
/// two of `words`.
fn enters_last(words: &[Word]) -> bool {
    switches(words)
        && words
            .get(1)
            .is_none_or(|second| build(&second.insts, true).is_some())
}

/// Whether the switch ending the thread may be raised in the first of
/// `words`: none of them writes the register file or reads what the thread's
/// successor is started with, waits for the VPM, starts work or leaves an
/// SFU's result to land; the first alone reads the stream, and the last waits
/// for no store.
fn ends(words: &[Word]) -> bool {
    let barred = |slot: usize, inst: &MInst| {
        let entry = |loc: Loc| matches!(loc, Loc::Rf(r) if r < ENTRY_REGISTERS);
        matches!(inst.dst, Some(Loc::Rf(_)))
            || inst.reads().any(entry)
            || (slot > 0 && reads_uniform(inst).is_some())
            || inst.op == Op::Add(AddOp::VpmWt)
            || (slot == SWITCH_SLOTS && inst.op == Op::Add(AddOp::TmuWt))
            || inst.sig == Sig::LdVary
            || starts_work(inst)
            || sfu(inst)
    };
    switches(words)
        && !words
            .iter()
            .enumerate()
            .any(|(slot, word)| holds(word, |inst| barred(slot, inst)))
}

/// A block being laid: its words, the thread switches among them, and where
/// the program's last switch lies.
struct Laying<'p> {
    words: Vec<Word>,
    switches: Vec<usize>,
    /// Its first word's place in the program.
    base: usize,
    /// The last switch's place in the program, this block's or one before.
    last_switch: &'p mut Option<usize>,
    /// How many of its first words nothing may be moved among: a varying's
    /// constant lasts one.
    fixed: usize,
}

impl Laying<'_> {
    /// `run`, which it empties, scheduled into further words.
    fn schedule(&mut self, run: &mut Vec<MInst>) -> Result<(), Refusal> {
        self.words.extend(schedule_run(run)?);
        run.clear();
        Ok(())
    }

    /// The first word past the last switch's delay slots.
    fn settled(&self) -> usize {
        self.last_switch
            .map_or(0, |at| (at + SWITCH_SLOTS + 1).saturating_sub(self.base))
    }

    /// Words of nothing up to `len`.
    fn pad(&mut self, len: usize) -> Result<(), Refusal> {
        while self.words.len() < len {
            push(&mut self.words, Word::default())?;
        }
        Ok(())
    }

    /// A switch raised in the furthest back of the last words `may` answers
    /// for, given those from it on, so its delay slots are as full as they
    /// may be; else in a word of its own. Answers which.
    fn raise(&mut self, may: impl Fn(&[Word]) -> bool) -> Result<usize, Refusal> {
        let (len, settled) = (self.words.len(), self.settled());
        let at = (1..=SWITCH_SLOTS + 1)
            .rev()
            .filter_map(|back| len.checked_sub(back))
            .find(|&at| at >= settled && self.words.get(at..).is_some_and(&may))
            .unwrap_or(len.max(settled));
        self.pad(at + SWITCH_SLOTS + 1)?;
        push(&mut self.switches, at)?;
        *self.last_switch = Some(self.base + at);
        Ok(at)
    }

    /// The branch deciding `cond` over the lanes `ignore` leaves laid after
    /// the words, but for as many of the last as may run in its delay slots:
    /// how many.
    fn branch(&mut self, cond: BranchCond, ignore: MsfIgnore) -> Result<usize, Refusal> {
        let decided = cond != BranchCond::Always;
        self.pad(self.settled())?;
        let first = self.settled().max(self.fixed);
        let stays =
            |inst: &MInst| reads_uniform(inst).is_some() || (decided && inst.writes_flags());
        let mut riding = self
            .words
            .get(first..)
            .unwrap_or(&[])
            .iter()
            .rev()
            .take(BRANCH_SLOTS)
            .take_while(|word| !holds(word, stays))
            .count();
        // An SFU's result lands before the first instruction branched to.
        if riding == BRANCH_SLOTS && self.words.last().is_some_and(|word| holds(word, sfu)) {
            riding -= 1;
        }
        // No branch voting over the lanes' coverage follows its narrowing.
        let before = self.words.len() - riding;
        let narrows = |inst: &MInst| inst.op == Op::Add(AddOp::SetMsf);
        let votes = decided && ignore != MsfIgnore::None;
        if votes
            && before
                .checked_sub(1)
                .and_then(|last| self.words.get(last))
                .is_some_and(|word| holds(word, narrows))
        {
            push(&mut self.words, Word::default())?;
            if let Some(moved) = self.words.get_mut(before..) {
                moved.rotate_right(1);
            }
        }
        Ok(riding)
    }
}

/// A block's words, the thread switches among them, and its branches.
struct Laid {
    words: Vec<Word>,
    switches: Vec<usize>,
    branches: ArrayVec<(BranchCond, MsfIgnore, u32), 2>,
    /// How many of its last words run in its first branch's delay slots.
    riding: usize,
}

impl Laid {
    /// The instructions it takes.
    fn len(&self) -> usize {
        self.words.len() + self.branches.len() * (1 + BRANCH_SLOTS) - self.riding
    }
}

/// An instruction laid out: an ALU instruction, or a branch to a block
/// whose offsets are known once every block is.
enum Emitted {
    Alu(Alu),
    Branch {
        cond: BranchCond,
        ignore: MsfIgnore,
        /// The block, and its first instruction.
        target: (usize, usize),
        /// The branch's own uniform: its offset in the stream.
        uniform: usize,
    },
}

/// `block` laid out from `base` on in the program, whose last switch so far
/// is `last_switch`: its runs scheduled, its thread switches raised — the one
/// into the last segment only where the program `enters` it — then its
/// branches or the thread's end.
fn lay_block(
    block: &MBlock,
    base: usize,
    last_switch: &mut Option<usize>,
    enters: bool,
) -> Result<Laid, Refusal> {
    let mut laying = Laying {
        words: Vec::new(),
        switches: Vec::new(),
        base,
        last_switch,
        fixed: 0,
    };
    let mut run: Vec<MInst> = Vec::new();
    let mut insts = block.insts.iter().copied().peekable();
    while let Some(inst) = insts.next() {
        match inst.sig {
            Sig::Thrsw => {
                laying.schedule(&mut run)?;
                laying.raise(switches)?;
            }
            Sig::LastThrsw => {
                laying.schedule(&mut run)?;
                if enters {
                    let first = laying.raise(enters_last)?;
                    push(&mut laying.switches, first + 1)?;
                }
            }
            Sig::Vary(_) => {
                laying.schedule(&mut run)?;
                let mut varyings = Vec::new();
                push(&mut varyings, inst)?;
                while let Some(next) = insts.next_if(|next| matches!(next.sig, Sig::Vary(_))) {
                    push(&mut varyings, next)?;
                }
                laying.words.extend(interpolated(&varyings)?);
                laying.fixed = laying.words.len();
            }
            _ => push(&mut run, inst)?,
        }
    }
    laying.schedule(&mut run)?;
    let mut branches = ArrayVec::new();
    let mut riding = 0;
    match block.exit {
        Some(Exit::Next) | None => {
            // An SFU's result lands before the next block's first instruction.
            if laying.words.last().is_some_and(|word| holds(word, sfu)) {
                laying.pad(laying.words.len() + 1)?;
            }
        }
        Some(Exit::Branch {
            cond,
            ignore,
            target,
            otherwise,
        }) => {
            riding = laying.branch(cond, ignore)?;
            let other = otherwise.map(|other| (BranchCond::Always, MsfIgnore::None, other));
            for branch in [Some((cond, ignore, target)), other].into_iter().flatten() {
                branches.try_push(branch).map_err(|_| Refusal::Malformed)?;
            }
        }
        Some(Exit::End) => {
            laying.raise(ends)?;
        }
    }
    Ok(Laid {
        words: laying.words,
        switches: laying.switches,
        branches,
        riding,
    })
}

/// Every block laid out, `enters` whether the program enters a last segment
/// it did not start in, and each block's first instruction.
fn lay_out(blocks: &[MBlock], enters: bool) -> Result<(Vec<Laid>, Vec<usize>), Refusal> {
    let mut laid: Vec<Laid> = Vec::new();
    let mut starts = Vec::new();
    let mut ip = 0usize;
    let mut last_switch: Option<usize> = None;
    for block in blocks {
        let block = lay_block(block, ip, &mut last_switch, enters)?;
        push(&mut starts, ip)?;
        ip += block.len();
        if ip > MAX_INSTRUCTIONS {
            return Err(Refusal::Budget);
        }
        push(&mut laid, block)?;
    }
    Ok((laid, starts))
}

/// Every instruction in place, the uniform stream in the order the program
/// reads it, and each block's first uniform.
struct Stream {
    code: Vec<Emitted>,
    uniforms: Vec<Uniform>,
    block_uniforms: Vec<usize>,
}

/// The stream of `laid`.
fn emit(laid: &[Laid], starts: &[usize]) -> Result<Stream, Refusal> {
    let mut code: Vec<Emitted> = Vec::new();
    let mut uniforms: Vec<Uniform> = Vec::new();
    let mut block_uniforms: Vec<usize> = Vec::new();
    let nop = build(&[], false).ok_or(Refusal::Malformed)?;
    for block in laid {
        push(&mut block_uniforms, uniforms.len())?;
        let mut switches_at = block.switches.iter().copied().peekable();
        let before = block.words.len() - block.riding;
        let mut alus = block.words.iter().enumerate().map(|(k, word)| {
            let thrsw = switches_at.next_if_eq(&k).is_some();
            build(&word.insts, thrsw).ok_or(Refusal::Malformed)
        });
        for (alu, word) in alus.by_ref().zip(&block.words).take(before) {
            push(&mut code, Emitted::Alu(alu?))?;
            for uniform in word.insts.iter().filter_map(reads_uniform) {
                push(&mut uniforms, uniform)?;
            }
        }
        for &(cond, ignore, target) in &block.branches {
            let first = *starts.get(target as usize).ok_or(Refusal::Malformed)?;
            push(
                &mut code,
                Emitted::Branch {
                    cond,
                    ignore,
                    target: (target as usize, first),
                    uniform: uniforms.len(),
                },
            )?;
            // Its offset in the stream, once every block's first is known.
            push(&mut uniforms, Uniform::Constant(0))?;
            // The words riding the first branch leave none for the second.
            for _ in 0..BRANCH_SLOTS {
                let alu = alus.next().unwrap_or(Ok(nop))?;
                push(&mut code, Emitted::Alu(alu))?;
            }
        }
    }
    if uniforms.len() > MAX_UNIFORMS {
        return Err(Refusal::Budget);
    }
    Ok(Stream {
        code,
        uniforms,
        block_uniforms,
    })
}

/// The difference `to - from`, scaled to `unit` bytes, as a branch offset.
fn offset(to: usize, from: usize, unit: i64) -> Result<i32, Refusal> {
    let to = i64::try_from(to).map_err(|_| Refusal::Budget)?;
    let from = i64::try_from(from).map_err(|_| Refusal::Budget)?;
    i32::try_from((to - from) * unit).map_err(|_| Refusal::Budget)
}

/// Every instruction encoded, each branch's instruction offset taken from
/// the instruction after its delay slots and its uniform offset from the
/// uniform after its own.
fn encode(
    code: &[Emitted],
    uniforms: &mut [Uniform],
    block_uniforms: &[usize],
) -> Result<Vec<u64>, Refusal> {
    let mut words = Vec::new();
    for (ip, slot) in code.iter().enumerate() {
        let instruction = match *slot {
            Emitted::Alu(alu) => Instruction::Alu(alu),
            Emitted::Branch {
                cond,
                ignore,
                target: (block, first),
                uniform,
            } => {
                let to_uniform = *block_uniforms.get(block).ok_or(Refusal::Malformed)?;
                let skip = offset(to_uniform, uniform + 1, 4)?;
                *uniforms.get_mut(uniform).ok_or(Refusal::Malformed)? =
                    Uniform::Constant(skip.cast_unsigned());
                Instruction::Branch(Branch {
                    cond,
                    ignore,
                    target: Target::Relative(offset(first, ip + 1 + BRANCH_SLOTS, 8)?),
                    uniforms: Some(UniformTarget::Relative),
                })
            }
        };
        push(
            &mut words,
            instruction.encode().map_err(|_| Refusal::Malformed)?,
        )?;
    }
    Ok(words)
}

/// The program `allocated` is, laid out and encoded, which reaches
/// `bindings` and runs as `form`.
pub(super) fn program(
    allocated: Allocated,
    bindings: &[Binding],
    threads: Threads,
    form: Form,
) -> Result<Program, Refusal> {
    let Allocated {
        blocks,
        scratch_slots,
        switches,
        records,
    } = allocated;
    let (laid, starts) = lay_out(&blocks, switches)?;
    let Stream {
        code,
        mut uniforms,
        block_uniforms,
    } = emit(&laid, &starts)?;
    let words = encode(&code, &mut uniforms, &block_uniforms)?;
    let mut reached = Vec::new();
    for binding in bindings {
        push(&mut reached, *binding)?;
    }
    Ok(Program {
        code: words,
        uniforms,
        threads,
        single_segment: !switches,
        bindings: reached,
        records,
        scratch_bytes: scratch_slots
            .checked_mul(SLOT_BYTES)
            .filter(|&bytes| bytes <= MAX_SCRATCH_BYTES)
            .ok_or(Refusal::Budget)?,
        form,
    })
}

#[cfg(test)]
#[path = "schedule_tests.rs"]
mod tests;
