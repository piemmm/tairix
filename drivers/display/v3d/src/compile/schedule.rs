//! Scheduling and emission: each straight run of allocated machine
//! instructions paired into QPU instructions, the branches and the end laid
//! after them, and the uniform stream laid out in the order the program reads.
//!
//! Pairing is held to what the V3D 4.2 encodes — the instruction is built and
//! encoded, and a pairing it refuses is not made — and to what encoding does
//! not see: one peripheral access and one uniform read an instruction, and a
//! result read only once it is written. A thread switch is moved back so its
//! two delay slots hold the instructions before it.

use alloc::collections::BinaryHeap;
use alloc::vec::Vec;
use core::cmp::Reverse;

use tairix_inline::ArrayVec;
use tairix_shaderir::ir::Shader;

use super::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use super::regs::Allocated;
use super::{filled, push, Refusal};
use crate::program::{
    Program, Threads, Uniform, MAX_INSTRUCTIONS, MAX_SCRATCH_BYTES, MAX_UNIFORMS, SLOT_BYTES,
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
    /// `inst` taken where the instruction still encodes with it, an integer
    /// sum or difference moved to the multiply ALU where the add ALU is
    /// taken.
    fn take(&mut self, inst: MInst) -> bool {
        if self.insts.try_push(inst).is_err() {
            return false;
        }
        if build(&self.insts, false).is_some() {
            return true;
        }
        let moved = match inst.op {
            Op::Add(AddOp::Add) => Some(MulOp::Add),
            Op::Add(AddOp::Sub) => Some(MulOp::Sub),
            _ => None,
        };
        if let Some(op) =
            moved.filter(|_| inst.unpack == [Unpack::None; 2] && inst.pack == Pack::None)
        {
            if let Some(last) = self.insts.last_mut() {
                last.op = Op::Mul(op);
            }
            if build(&self.insts, false).is_some() {
                return true;
            }
        }
        self.insts.pop();
        false
    }
}

/// Whether `op` reaches a peripheral: the TMU, the SFU or a sync.
fn peripheral(inst: &MInst) -> bool {
    let magic = matches!(
        inst.dst,
        Some(Loc::Magic(m)) if m.reaches_tmu()
            || matches!(m, Magic::Syncb | Magic::Sync | Magic::Syncu)
    );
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
        )
    );
    magic || op || matches!(inst.sig, Sig::LdTmu | Sig::WrTmuc(_))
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
    // The register-file reads and the immediate the operands need.
    for inst in word {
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
    let (raddr_a, raddr_b) = match (imm, rfs.as_slice()) {
        (Some(value), []) => (Reg::new(0)?, ReadB::Imm(value)),
        (Some(value), [a]) => (Reg::new(*a)?, ReadB::Imm(value)),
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
                    Sig::WrTmuc(_) => (Signals::WRTMUC, None),
                    Sig::Thrsw | Sig::None => return None,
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
        Loc::Acc(k) => Some(usize::from(k)),
        Loc::Rf(r) => Some(6 + usize::from(r)),
        Loc::Magic(Magic::Nop) | Loc::Temp(_) => None,
        Loc::Magic(m) => Some(6 + 64 + usize::from(m as u8)),
    }
}

/// Whether an instruction keeps its order with every other such: a
/// peripheral's, or rtop's, which a `multop` sets for its `umul24`.
fn ordered(inst: &MInst) -> bool {
    peripheral(inst) || matches!(inst.op, Op::Mul(MulOp::MultOp | MulOp::UMul24))
}

/// A run's dependences: each instruction's successors with the instructions
/// they wait after it, and how many it waits on itself.
struct Graph {
    /// Each instruction's successors, from `first[i]` to `first[i + 1]`.
    first: Vec<u32>,
    successors: Vec<(u32, u32)>,
    waits: Vec<u32>,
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
        let (mut last_ordered, mut last_uniform) = (None, None);
        for (i, inst) in (0..len).zip(run) {
            let kept = inst.dst.filter(|_| inst.writes_partly());
            let write = inst.dst.and_then(place);
            // An SFU's result lands two instructions on: what reads or
            // overwrites it waits that long.
            let after = |(at, sfu): (u32, bool)| (at, if sfu { 2 } else { 1 });
            for loc in inst.reads().chain(kept) {
                if let Some(w) = place(loc).and_then(|p| writer.get(p).copied().flatten()) {
                    let (at, latency) = after(w);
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
                if let Some(o) = last_ordered.replace(i) {
                    push(&mut edges, (o, i, 1))?;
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
        let mut first = filled(run.len() + 1, 0u32)?;
        let mut waits = filled(run.len(), 0u32)?;
        for &(from, to, _) in &edges {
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
        for &(from, to, latency) in &edges {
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
    let mut earliest = filled(run.len(), 0u32)?;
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
    for (i, &w) in (0u32..).zip(&waits) {
        if w == 0 {
            ready.push(Reverse(i));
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
        let mut used_peripheral = false;
        let mut trials = 0;
        while let Some(Reverse(i)) = ready.pop() {
            let inst = *run.get(i as usize).ok_or(Refusal::Malformed)?;
            let busy = (reads_uniform(&inst).is_some() && used_uniform)
                || (peripheral(&inst) && used_peripheral);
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
            used_peripheral |= peripheral(&inst);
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

/// A block's machine instructions scheduled, its thread switches placed:
/// each moved back up to two words, where those words may run in its delay
/// slots and the signal merges, else given words of its own.
fn schedule_block(
    block: &MBlock,
    last_switch: &mut Option<usize>,
    base: usize,
) -> Result<(Vec<Word>, Vec<usize>), Refusal> {
    let mut words: Vec<Word> = Vec::new();
    let mut switches: Vec<usize> = Vec::new();
    let mut run: Vec<MInst> = Vec::new();
    let mut place_switch =
        |words: &mut Vec<Word>, switches: &mut Vec<usize>| -> Result<(), Refusal> {
            let n = words.len();
            let earliest = last_switch.map_or(0, |s| s + 3);
            for back in [SWITCH_SLOTS, 1, 0] {
                let Some(at) = n.checked_sub(back + 1) else {
                    continue;
                };
                if base + at < earliest {
                    continue;
                }
                let slots_ok = words
                    .get(at + 1..)
                    .is_some_and(|slots| slots.iter().all(|w| !w.insts.iter().any(sfu)));
                let merges = words
                    .get(at)
                    .is_some_and(|w| build(&w.insts, true).is_some());
                if slots_ok && merges {
                    for _ in 0..(SWITCH_SLOTS - back) {
                        push(words, Word::default())?;
                    }
                    push(switches, at)?;
                    *last_switch = Some(base + at);
                    return Ok(());
                }
            }
            while base + words.len() < earliest {
                push(words, Word::default())?;
            }
            let at = words.len();
            push(words, Word::default())?;
            for _ in 0..SWITCH_SLOTS {
                push(words, Word::default())?;
            }
            push(switches, at)?;
            *last_switch = Some(base + at);
            Ok(())
        };
    for inst in &block.insts {
        if inst.sig == Sig::Thrsw {
            words.extend(schedule_run(&run)?);
            run.clear();
            place_switch(&mut words, &mut switches)?;
        } else {
            push(&mut run, *inst)?;
        }
    }
    words.extend(schedule_run(&run)?);
    Ok((words, switches))
}

/// A block's words, the thread switches among them, and its branches.
struct Laid {
    words: Vec<Word>,
    switches: Vec<usize>,
    branches: Vec<(BranchCond, MsfIgnore, u32)>,
    end: bool,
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

/// The instructions the end takes: the last switch and its slots where any
/// switch came before, then the switch ending the thread and its two.
const fn end_words(switches: bool) -> usize {
    if switches {
        6
    } else {
        3
    }
}

/// Every block scheduled, a branch padded out of a thread switch's delay
/// slots and the end placed three past the last switch.
fn lay_out(blocks: &[MBlock], switches: bool) -> Result<Vec<Laid>, Refusal> {
    let mut laid: Vec<Laid> = Vec::new();
    let mut ip = 0usize;
    let mut last_switch: Option<usize> = None;
    for block in blocks {
        let (mut words, block_switches) = schedule_block(block, &mut last_switch, ip)?;
        let mut branches = Vec::new();
        let mut end = false;
        match block.exit {
            Some(Exit::Next) | None => {}
            Some(Exit::Branch {
                cond,
                ignore,
                target,
                otherwise,
            }) => {
                push(&mut branches, (cond, ignore, target))?;
                if let Some(other) = otherwise {
                    push(&mut branches, (BranchCond::Always, MsfIgnore::None, other))?;
                }
            }
            Some(Exit::End) => end = true,
        }
        if !branches.is_empty() || end {
            while last_switch.is_some_and(|s| ip + words.len() < s + 3) {
                push(&mut words, Word::default())?;
            }
        }
        ip += words.len() + branches.len() * (1 + BRANCH_SLOTS);
        if end {
            ip += end_words(switches);
        }
        if ip > MAX_INSTRUCTIONS {
            return Err(Refusal::Budget);
        }
        push(
            &mut laid,
            Laid {
                words,
                switches: block_switches,
                branches,
                end,
            },
        )?;
    }
    Ok(laid)
}

/// Each block's first instruction.
fn starts(laid: &[Laid], switches: bool) -> Result<Vec<usize>, Refusal> {
    let mut starts = Vec::new();
    let mut at = 0usize;
    for block in laid {
        push(&mut starts, at)?;
        at += block.words.len() + block.branches.len() * (1 + BRANCH_SLOTS);
        if block.end {
            at += end_words(switches);
        }
    }
    Ok(starts)
}

/// Every instruction in place, the uniform stream in the order the program
/// reads it, and each block's first uniform.
struct Stream {
    code: Vec<Emitted>,
    uniforms: Vec<Uniform>,
    block_uniforms: Vec<usize>,
}

/// The stream of `laid`.
fn emit(laid: &[Laid], starts: &[usize], switches: bool) -> Result<Stream, Refusal> {
    let mut code: Vec<Emitted> = Vec::new();
    let mut uniforms: Vec<Uniform> = Vec::new();
    let mut block_uniforms: Vec<usize> = Vec::new();
    let nop = build(&[], false).ok_or(Refusal::Malformed)?;
    let nop_thrsw = build(&[], true).ok_or(Refusal::Malformed)?;
    for block in laid {
        push(&mut block_uniforms, uniforms.len())?;
        let mut switches_at = block.switches.iter().copied().peekable();
        for (k, word) in block.words.iter().enumerate() {
            let thrsw = switches_at.next_if_eq(&k).is_some();
            let alu = build(&word.insts, thrsw).ok_or(Refusal::Malformed)?;
            for inst in &word.insts {
                if let Some(uniform) = reads_uniform(inst) {
                    push(&mut uniforms, uniform)?;
                }
            }
            push(&mut code, Emitted::Alu(alu))?;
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
            for _ in 0..BRANCH_SLOTS {
                push(&mut code, Emitted::Alu(nop))?;
            }
        }
        if block.end {
            if switches {
                push(&mut code, Emitted::Alu(nop_thrsw))?;
                push(&mut code, Emitted::Alu(nop_thrsw))?;
                push(&mut code, Emitted::Alu(nop))?;
            }
            push(&mut code, Emitted::Alu(nop_thrsw))?;
            push(&mut code, Emitted::Alu(nop))?;
            push(&mut code, Emitted::Alu(nop))?;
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

/// The program `allocated` is, laid out and encoded.
pub(super) fn program(
    allocated: Allocated,
    shader: &Shader,
    threads: Threads,
) -> Result<Program, Refusal> {
    let Allocated {
        blocks,
        scratch_slots,
        switches,
        records,
    } = allocated;
    let laid = lay_out(&blocks, switches)?;
    let starts = starts(&laid, switches)?;
    let Stream {
        code,
        mut uniforms,
        block_uniforms,
    } = emit(&laid, &starts, switches)?;
    let words = encode(&code, &mut uniforms, &block_uniforms)?;
    let mut bindings = Vec::new();
    for binding in &shader.bindings {
        push(&mut bindings, *binding)?;
    }
    Ok(Program {
        code: words,
        uniforms,
        threads,
        single_segment: !switches,
        bindings,
        records,
        workgroup_size: shader.workgroup_size,
        workgroup_bytes: shader
            .workgroup_words
            .checked_mul(4)
            .ok_or(Refusal::Budget)?,
        scratch_bytes: scratch_slots
            .checked_mul(SLOT_BYTES)
            .filter(|&bytes| bytes <= MAX_SCRATCH_BYTES)
            .ok_or(Refusal::Budget)?,
    })
}

#[cfg(test)]
#[path = "schedule_tests.rs"]
mod tests;
