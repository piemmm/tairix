//! Selection: each IR instruction read into machine instructions over
//! temporaries, and each block's entry and terminator into the predication
//! and branches its flow needs.
//!
//! An IR register's words are temporaries numbered as its slots, a
//! promoted private or shared word one beside them; a constant is a small
//! immediate or a uniform. A predicated block's lanes are the ones whose
//! execute register is zero; a lane leaving one for a block other than the
//! next sets it to that block's place plus one, which the block clears on
//! entry, and a lane ending sets it past every block.

use alloc::vec::Vec;

use tairix_codegen::moves::{self, Move, Place};
use tairix_collections::OrderedMap;
use tairix_shaderir::ir::{
    virtual_index, Carries, Edge, Fixed, Inst, Parts, Reg, Root, Shader, Term, VIRTUAL,
};
use tairix_spirv::{BindingKind, Component, EntryPoint, Varying};

use super::flow::Flow;
use super::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use super::regs::place_scratch_base;
use super::runs::{most_stored, Places};
use super::{filled, push, vertex, Refusal, Unsupported};
use crate::program::{
    ComputeForm, Form, FragmentForm, FragmentSetting, Record, Setting, Threads, Uniform,
    VertexForm, VertexSetting, PAYLOAD,
};
use crate::qpu::{AddOp, BranchCond, Cond, Magic, MsfIgnore, MulOp, Push, SmallImm, Update};

/// What a temporary is known to hold.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum Value {
    /// A word.
    #[default]
    Word,
    /// A half, its high half clear.
    Half,
}

/// Where a temporary must live.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum Kept {
    /// Wherever there is room.
    #[default]
    Anywhere,
    /// The register file: an SFU operation's result, a row of the VPM's, or a
    /// varying's.
    File,
    /// An accumulator but `r5`, as a rotation reads its operand.
    Rotated,
    /// `r5`, written through `r5rep`: the first lane's value in every lane.
    Replicated,
}

impl Kept {
    /// Whether it lives in an accumulator from its first write to its last
    /// read, all of them in one block and no thread switch among them.
    pub(super) const fn briefly(self) -> bool {
        matches!(self, Self::Rotated | Self::Replicated)
    }
}

/// What the allocator, and what goes over a program before it, need to know of
/// a temporary.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct TempInfo {
    /// Where it must live.
    pub kept: Kept,
    /// The uniform it was loaded from, read again rather than spilled.
    pub remat: Option<Uniform>,
    /// Whether it is never spilled: spilling made it, and spilling it again
    /// would only make another; spill code reads it; or admission proves it
    /// where it stays in a register.
    pub no_spill: bool,
    /// Whether the program's last instructions read it, which may read none
    /// of the registers a thread's successor is started with.
    pub late: bool,
    /// What it holds.
    pub holds: Value,
}

/// What a stage's lanes run as.
#[derive(Copy, Clone)]
pub(super) enum Runs<'s> {
    /// A dispatch's invocations.
    Compute(&'s ComputeForm),
    /// A draw's vertices.
    Vertex(&'s VertexSetting, VertexForm),
    /// A draw's fragments.
    Fragment(&'s FragmentSetting, &'s FragmentForm),
}

impl<'s> Runs<'s> {
    /// What a stage of `setting` compiled to run as `form` runs as.
    pub(super) fn of(setting: &'s Setting, form: &'s Form) -> Result<Self, Refusal> {
        match (setting, form) {
            (Setting::Compute(_), Form::Compute(form)) => Ok(Self::Compute(form)),
            (Setting::Vertex(setting), Form::Vertex(form)) => Ok(Self::Vertex(setting, *form)),
            (Setting::Fragment(setting), Form::Fragment(form)) => Ok(Self::Fragment(setting, form)),
            _ => Err(Refusal::Malformed),
        }
    }
}

/// What component `component` of location `location` of `varyings` holds,
/// where it is of 16 bits.
pub(super) fn narrow(varyings: &[Varying], location: u32, component: u32) -> Option<Component> {
    varyings
        .iter()
        .find(|varying| varying.index == 0 && varying.holds(location, component))
        .filter(|varying| varying.width == 16)
        .map(|varying| varying.scalar)
}

/// When a program's stores are waited for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Stores {
    /// With whatever is next collected.
    Gathered,
    /// Before anything but another access, as loads are: nothing computed while
    /// one is outstanding may be spilled.
    Settled,
}

/// A shader selected.
pub(super) struct Selected {
    /// Its machine blocks: the prologue, the IR blocks' and the end.
    pub blocks: Vec<MBlock>,
    /// Each temporary.
    pub temps: Vec<TempInfo>,
    /// The scratch slots its private variables held in memory take, and the
    /// temporary each lane's scratch is found in where they take any.
    pub scratch_slots: u32,
    pub scratch: Option<u32>,
    /// Whether it enters a last segment it does not start in: a thread switch
    /// precedes the end's, or it writes the tile buffer.
    pub switches: bool,
    /// The execute register, where any block runs predicated.
    pub exec: Option<u32>,
    /// The state records its lookups read.
    pub records: Vec<Record>,
    /// Whether its lanes read their quads' others.
    pub quads: bool,
    /// The most writes any of its TMU accesses queues, the one issuing it
    /// included: no more than a thread of the threads it runs as may.
    pub access_writes: u32,
}

/// Where a word of a lane's private or shared memory is held.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Held {
    /// In a temporary.
    Temp(u32),
    /// In the lane's scratch slot of this number.
    Scratch(u32),
}

/// What flag A holds, so a predicated write sets it only when it must.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum FlagA {
    /// Nothing known.
    Unknown,
    /// Each lane's activity: its execute register zero.
    Active,
}

/// A temporary's place for the move sequencer: its class, then its number.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Word {
    /// A temporary, or a constant's word, which nothing writes.
    pub constant: bool,
    /// Which.
    pub index: u32,
}

impl Place for Word {
    fn class(self) -> u32 {
        u32::from(self.constant)
    }

    fn word(self) -> u32 {
        self.index
    }
}

/// The shader's loops as they nest: each loop's enclosing loop, and each
/// block's innermost loop.
struct Nest {
    parent: Vec<Option<u32>>,
    innermost: Vec<Option<u32>>,
}

impl Nest {
    /// The nest of `shader`'s loops, each a run of blocks from its header
    /// to its last: a loop inside another lies within its run.
    fn of(shader: &Shader) -> Result<Self, Refusal> {
        let mut order: Vec<u32> =
            (0..u32::try_from(shader.loops.len()).map_err(|_| Refusal::Budget)?).collect();
        let span = |l: u32| {
            shader
                .loops
                .get(l as usize)
                .map_or((0, 0), |lp| (lp.header, lp.end))
        };
        order.sort_unstable_by_key(|&l| {
            let (header, end) = span(l);
            (header, core::cmp::Reverse(end))
        });
        let mut parent = filled(shader.loops.len(), None)?;
        let mut innermost = filled(shader.blocks.len(), None)?;
        let mut open: Vec<u32> = Vec::new();
        let mut next = order.iter().copied().peekable();
        for block in 0..u32::try_from(shader.blocks.len()).map_err(|_| Refusal::Budget)? {
            while open.last().is_some_and(|&l| span(l).1 < block) {
                open.pop();
            }
            while let Some(l) = next.next_if(|&l| span(l).0 == block) {
                if let Some(slot) = parent.get_mut(l as usize) {
                    *slot = open.last().copied();
                }
                push(&mut open, l)?;
            }
            if let Some(slot) = innermost.get_mut(block as usize) {
                *slot = open.last().copied();
            }
        }
        Ok(Self { parent, innermost })
    }

    /// The loops holding `block`, innermost first.
    fn around(&self, block: u32) -> impl Iterator<Item = u32> + '_ {
        let first = self.innermost.get(block as usize).copied().flatten();
        core::iter::successors(first, |&l| self.parent.get(l as usize).copied().flatten())
    }
}

/// Whether loop `lp` of `shader` holds `block`.
fn holds(shader: &Shader, lp: u32, block: u32) -> bool {
    shader
        .loops
        .get(lp as usize)
        .is_some_and(|l| (l.header..=l.end).contains(&block))
}

/// A value a divergent loop leaves, held for each lane as it left.
#[derive(Copy, Clone, Debug)]
struct Escape {
    /// The value, by its place in the shader's virtuals.
    virt: u32,
    /// The loop, by its place in the shader's loops.
    lp: u32,
    /// The first temporary holding it after the loop.
    base: u32,
}

/// What the machine block being built has made, to be read again there rather than
/// made twice.
#[derive(Default)]
pub(super) struct AtHand {
    /// Uniforms, each in its temporary.
    loaded: OrderedMap<Uniform, u32>,
    /// The temporaries of 16-bit integers, each with the word its high half was
    /// cleared of.
    pub left: OrderedMap<u32, u32>,
    /// The temporaries of 16-bit scalars parted from a word, each with that word
    /// and whether it is its high half.
    pub parted: OrderedMap<u32, (u32, bool)>,
    /// How many bytes of each range scalars of one of so many bytes may start at.
    pub starts: OrderedMap<(u32, u32), u32>,
}

/// The selection of one shader.
pub(super) struct Sel<'s> {
    pub(super) shader: &'s Shader,
    pub(super) point: &'s EntryPoint,
    pub(super) flow: &'s Flow,
    pub(super) runs: Runs<'s>,
    /// Whether lanes read their quads' others, so that a lane beside a
    /// covered one of its quad computes, loads and votes as it does.
    pub(super) quads: bool,
    pub(super) threads: Threads,
    stores: Stores,
    blocks: Vec<MBlock>,
    insts: Vec<MInst>,
    pub(super) temps: Vec<TempInfo>,
    /// Each IR block's first machine block.
    first: Vec<u32>,
    /// The end's machine block.
    end: u32,
    /// The execute register, where any block runs predicated.
    exec: Option<u32>,
    pub(super) flag_a: FlagA,
    /// Whether the block being selected runs predicated.
    pub(super) divergent: bool,
    /// The IR block being selected.
    block: u32,
    /// A dispatch's payload, copied out at entry.
    pub(super) payload: Option<[Src; 2]>,
    /// Each lane's workgroup memory, found at entry where the shader takes
    /// any.
    pub(super) workgroup: Option<Src>,
    pub(super) at_hand: AtHand,
    /// What is known of how far into its block each pointer lies.
    pub(super) places: Places,
    /// Each private word's place, then each shared word's.
    pub(super) private: Vec<Held>,
    pub(super) shared: Vec<u32>,
    pub(super) scratch_slots: u32,
    /// Each lane's scratch, where any private word is held there.
    pub(super) scratch: Option<u32>,
    /// The escapes, by value then loop.
    escapes: Vec<Escape>,
    /// Each loop's escapes, by their places in `escapes`.
    by_loop: Vec<Vec<u32>>,
    nest: Nest,
    /// Each virtual's defining block.
    def_block: Vec<u32>,
    /// Each virtual word an instruction only copied a constant to.
    known: Vec<Option<u32>>,
    pub(super) switches: bool,
    /// For each block, the phis of the blocks it immediately dominates whose
    /// copies some lanes write alone: each first register and its words.
    held_phis: Vec<Vec<(Reg, u32)>>,
    /// For each block, the virtuals its entry zeroes before it may be
    /// skipped past their definitions.
    skipped: Vec<Vec<u32>>,
    /// TMU loads issued and not yet collected, and stores not yet waited for.
    pub(super) pending: super::memory::Pending,
    /// The state records the lookups read, each once, and each's place.
    pub(super) records: Vec<Record>,
    pub(super) record_index: OrderedMap<Record, u32>,
    /// The most writes any TMU access queues, the one issuing it included.
    pub(super) access_writes: u32,
}

impl Sel<'_> {
    /// A fresh temporary.
    pub(super) fn temp(&mut self) -> Result<u32, Refusal> {
        let at = u32::try_from(self.temps.len()).map_err(|_| Refusal::Budget)?;
        push(&mut self.temps, TempInfo::default())?;
        Ok(at)
    }

    /// `count` fresh consecutive temporaries.
    pub(super) fn temps(&mut self, count: u32) -> Result<u32, Refusal> {
        let first = u32::try_from(self.temps.len()).map_err(|_| Refusal::Budget)?;
        for _ in 0..count {
            push(&mut self.temps, TempInfo::default())?;
        }
        Ok(first)
    }

    /// `inst` appended to the block being built, refused as malformed where
    /// it reads or writes a word a queued load has yet to bring: two operands
    /// of different small immediates, which one instruction cannot hold, the
    /// second moved into a temporary first.
    pub(super) fn emit(&mut self, mut inst: MInst) -> Result<(), Refusal> {
        // Refused rather than emitted: after allocation an earlier occupant's
        // write can hide such a read from admission.
        if self.pending.reached_by(&inst) {
            return Err(Refusal::Malformed);
        }
        if let (Some(Src::Imm(x)), Some(Src::Imm(y))) = (inst.a, inst.b) {
            if x != y {
                let t = self.temp()?;
                push(
                    &mut self.insts,
                    MInst::alu(
                        Op::Mul(MulOp::Mov),
                        Some(Loc::Temp(t)),
                        Some(Src::Imm(y)),
                        None,
                    ),
                )?;
                inst.b = Some(Src::Loc(Loc::Temp(t)));
            }
        }
        if inst.writes_flags() || inst.switches() {
            self.flag_a = FlagA::Unknown;
        }
        self.switches |= inst.sig == Sig::Thrsw;
        push(&mut self.insts, inst)
    }

    /// The block being built ended by `exit`, and the next begun.
    pub(super) fn close(&mut self, exit: Exit) -> Result<(), Refusal> {
        let insts = core::mem::take(&mut self.insts);
        push(
            &mut self.blocks,
            MBlock {
                insts,
                exit: Some(exit),
            },
        )?;
        self.at_hand = AtHand::default();
        self.flag_a = FlagA::Unknown;
        Ok(())
    }

    /// What `rest` makes in a machine block of its own, which is passed over where
    /// `cond` holds of flag A: two more than there were. Nothing is outstanding of
    /// the TMU at a block's end.
    pub(super) fn passed_over(
        &mut self,
        cond: BranchCond,
        rest: impl FnOnce(&mut Self) -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let target = self.after(PASSED_OVER_BLOCKS)?;
        let held = core::mem::take(&mut self.at_hand);
        self.close(Exit::Branch {
            cond,
            ignore: self.silent(),
            target,
            otherwise: None,
        })?;
        rest(self)?;
        self.flush()?;
        self.close(Exit::Next)?;
        self.at_hand = held;
        Ok(())
    }

    /// What `one` makes in a machine block of its own or, where `cond` holds of flag
    /// A, `other`: three more than there were. Nothing is outstanding of the TMU at a
    /// block's end.
    pub(super) fn either(
        &mut self,
        cond: BranchCond,
        one: impl FnOnce(&mut Self) -> Result<(), Refusal>,
        other: impl FnOnce(&mut Self) -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let (second, target) = (self.after(EITHER_BLOCKS - 1)?, self.after(EITHER_BLOCKS)?);
        let held = core::mem::take(&mut self.at_hand);
        self.close(Exit::Branch {
            cond,
            ignore: self.silent(),
            target: second,
            otherwise: None,
        })?;
        one(self)?;
        self.flush()?;
        self.close(Exit::Branch {
            cond: BranchCond::Always,
            ignore: MsfIgnore::None,
            target,
            otherwise: None,
        })?;
        other(self)?;
        self.flush()?;
        self.close(Exit::Next)?;
        self.at_hand = held;
        Ok(())
    }

    /// The machine block `blocks` past the one being built.
    fn after(&self, blocks: u32) -> Result<u32, Refusal> {
        let at = u32::try_from(self.blocks.len()).map_err(|_| Refusal::Budget)?;
        at.checked_add(blocks).ok_or(Refusal::Budget)
    }

    /// The value of `value`: a small immediate, or a uniform loaded.
    pub(super) fn konst(&mut self, value: u32) -> Result<Src, Refusal> {
        match SmallImm::of_value(value) {
            Some(imm) => Ok(Src::Imm(imm)),
            None => self.uniform(Uniform::Constant(value)),
        }
    }

    /// `uniform` loaded, once in a machine block.
    pub(super) fn uniform(&mut self, uniform: Uniform) -> Result<Src, Refusal> {
        if let Some(&t) = self.at_hand.loaded.get(&uniform) {
            return Ok(Src::Loc(Loc::Temp(t)));
        }
        let t = self.temp()?;
        if let Some(info) = self.temps.get_mut(t as usize) {
            info.remat = Some(uniform);
        }
        self.emit(MInst::signal(Sig::LdUnif(uniform), Some(Loc::Temp(t))))?;
        self.at_hand
            .loaded
            .try_insert(uniform, t)
            .map_err(|_| Refusal::OutOfMemory)?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// The temporary word `word` of virtual register `reg` is defined in.
    fn own_temp(reg: Reg, word: u32) -> Result<u32, Refusal> {
        let slot = reg.slot().checked_add(word).ok_or(Refusal::Malformed)?;
        slot.checked_sub(VIRTUAL).ok_or(Refusal::Malformed)
    }

    /// The temporary holding word `word` of virtual register `reg` as block
    /// `self.block` reads it: past a divergent loop it was defined in, the
    /// escape holding each lane's value as it left.
    fn temp_of(&self, reg: Reg, word: u32) -> Result<u32, Refusal> {
        let index = Self::own_temp(reg, word)?;
        let slot = reg.slot().checked_add(word).ok_or(Refusal::Malformed)?;
        if self.escapes.is_empty() {
            return Ok(index);
        }
        let virt =
            virtual_index(&self.shader.virtuals, Reg::varying(slot)).ok_or(Refusal::Malformed)?;
        let virt = u32::try_from(virt).map_err(|_| Refusal::Budget)?;
        Ok(match self.version(virt, self.block) {
            Some(escape) => {
                let held = self
                    .shader
                    .virtuals
                    .get(virt as usize)
                    .ok_or(Refusal::Malformed)?;
                escape.base + (index - held.first)
            }
            None => index,
        })
    }

    /// The escape of `virt` block `block` reads: the outermost divergent loop
    /// holding its definition but not `block`.
    fn version(&self, virt: u32, block: u32) -> Option<Escape> {
        let def = *self.def_block.get(virt as usize)?;
        let mut found = None;
        for lp in self.nest.around(def) {
            if holds(self.shader, lp, block) {
                break;
            }
            let at = self
                .escapes
                .binary_search_by_key(&(virt, lp), |e| (e.virt, e.lp))
                .ok();
            if let Some(escape) = at.and_then(|at| self.escapes.get(at)) {
                found = Some(*escape);
            }
        }
        found
    }

    /// Word `word` of `reg` as an operand.
    pub(super) fn src(&mut self, reg: Reg, word: u32) -> Result<Src, Refusal> {
        if reg.is_constant() {
            let slot = reg.slot().checked_add(word).ok_or(Refusal::Malformed)?;
            let value = *self
                .shader
                .constants
                .get(slot as usize)
                .ok_or(Refusal::Malformed)?;
            return self.konst(value);
        }
        Ok(Src::Loc(Loc::Temp(self.temp_of(reg, word)?)))
    }

    /// Word `word` of `reg`, where it is a constant's or only a copy of one.
    pub(super) fn constant(&self, reg: Reg, word: u32) -> Option<u32> {
        let slot = reg.slot().checked_add(word)?;
        if reg.is_constant() {
            return self.shader.constants.get(slot as usize).copied();
        }
        let word = slot.checked_sub(VIRTUAL)?;
        self.known.get(word as usize).copied().flatten()
    }

    /// Word `word` of `reg`, which an instruction only copies a constant to where
    /// `value` is one.
    pub(super) fn know(&mut self, reg: Reg, word: u32, value: Option<u32>) -> Result<(), Refusal> {
        let at = Self::own_temp(reg, word)?;
        *self.known.get_mut(at as usize).ok_or(Refusal::Malformed)? = value;
        Ok(())
    }

    /// Whether binding `binding` is of uniform buffers.
    pub(super) fn uniform_buffer(&self, binding: u32) -> bool {
        let Some(named) = self.shader.bindings.get(binding as usize) else {
            return false;
        };
        let used = self.point.bindings();
        used.binary_search_by_key(&(named.set, named.number), |of| (of.set, of.binding))
            .is_ok_and(|at| used[at].kind == BindingKind::UniformBuffer)
    }

    /// Word `word` of `reg` as a destination: its own temporary, wherever
    /// it is written.
    pub(super) fn dst(reg: Reg, word: u32) -> Result<Loc, Refusal> {
        if reg.is_constant() {
            return Err(Refusal::Malformed);
        }
        Ok(Loc::Temp(Self::own_temp(reg, word)?))
    }

    /// The execute register, where any block runs predicated.
    pub(super) fn exec_temp(&self) -> Option<u32> {
        self.exec
    }

    /// Flag A set to each lane's activity, where the block runs predicated.
    pub(super) fn activity(&mut self) -> Result<(), Refusal> {
        if let (Some(exec), false) = (self.exec, self.flag_a == FlagA::Active) {
            self.emit(MInst::activity(exec))?;
            self.flag_a = FlagA::Active;
        }
        Ok(())
    }

    /// `inst` made to write only the block's active lanes where it runs
    /// predicated.
    pub(super) fn guarded(&mut self, mut inst: MInst) -> Result<(), Refusal> {
        if self.divergent {
            self.activity()?;
            inst.cond = Cond::IfA;
        }
        self.emit(inst)
    }

    /// `dst = src`, written only by the active lanes where `held` says the
    /// destination holds a value lanes keep apart.
    pub(super) fn mov(&mut self, dst: Loc, src: Src, held: bool) -> Result<(), Refusal> {
        let inst = MInst::alu(Op::Mul(MulOp::Mov), Some(dst), Some(src), None);
        if held {
            self.guarded(inst)
        } else {
            self.emit(inst)
        }
    }

    /// `a op b` into a fresh temporary.
    pub(super) fn add(&mut self, op: AddOp, a: Src, b: Src) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.emit(MInst::alu(
            Op::Add(op),
            Some(Loc::Temp(t)),
            Some(a),
            Some(b),
        ))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// What `op`, which takes no operand, answers, in a fresh temporary.
    pub(super) fn add0(&mut self, op: AddOp) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.emit(MInst::alu(Op::Add(op), Some(Loc::Temp(t)), None, None))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// The lanes that vote on no branch: those no primitive covers, but where
    /// lanes read their quads' others, only those of quads it covers none of.
    /// What a lane never started holds is whatever its slot's last thread
    /// left.
    fn silent(&self) -> MsfIgnore {
        if self.quads {
            MsfIgnore::Quad
        } else {
            MsfIgnore::Lane
        }
    }

    /// `op a` into a fresh temporary.
    pub(super) fn add1(&mut self, op: AddOp, a: Src) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.emit(MInst::alu(Op::Add(op), Some(Loc::Temp(t)), Some(a), None))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// `a * b` as singles, into a fresh temporary. An integer product is
    /// [`Self::imul`]'s alone, since its `umul24` needs the `multop` before it.
    pub(super) fn fmul(&mut self, a: Src, b: Src) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.emit(MInst::alu(
            Op::Mul(MulOp::FMul),
            Some(Loc::Temp(t)),
            Some(a),
            Some(b),
        ))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// The machine block a branch to IR block `block` lands on: the end's
    /// for the place past the last block, which a skip may reach.
    pub(super) fn landing(&self, block: u32) -> Result<u32, Refusal> {
        if block as usize == self.shader.blocks.len() {
            return Ok(self.end);
        }
        self.first
            .get(block as usize)
            .copied()
            .ok_or(Refusal::Malformed)
    }

    /// The value the execute register holds for a lane waiting for IR block
    /// `block`.
    fn waiting(block: u32) -> Result<u32, Refusal> {
        block.checked_add(1).ok_or(Refusal::Budget)
    }

    /// The execute register's value for a lane that has ended.
    fn ended(&self) -> Result<u32, Refusal> {
        u32::try_from(self.shader.blocks.len() + 1).map_err(|_| Refusal::Budget)
    }

    /// `edge`'s copies, then the escapes it carries out of divergent loops,
    /// as one parallel move, each copy written only by the lanes flag A
    /// holds where `cond` says so.
    fn copies(&mut self, from: u32, edge: &Edge, cond: Cond) -> Result<(), Refusal> {
        let mut list: Vec<Move<Word>> = Vec::new();
        let mut widest = 0u32;
        for copy in &edge.copies {
            let to = Self::own_temp(copy.to, 0)?;
            let src = if copy.from.is_constant() {
                Word {
                    constant: true,
                    index: copy.from.slot(),
                }
            } else {
                Word {
                    constant: false,
                    index: self.temp_of(copy.from, 0)?,
                }
            };
            push(
                &mut list,
                Move {
                    from: src,
                    to: Word {
                        constant: false,
                        index: to,
                    },
                    words: copy.words,
                },
            )?;
            widest = widest.max(copy.words);
        }
        let left: Vec<u32> = self
            .nest
            .around(from)
            .take_while(|&lp| !holds(self.shader, lp, edge.target))
            .collect();
        for lp in left {
            for at in self.by_loop.get(lp as usize).cloned().unwrap_or_default() {
                let escape = *self.escapes.get(at as usize).ok_or(Refusal::Malformed)?;
                let held = *self
                    .shader
                    .virtuals
                    .get(escape.virt as usize)
                    .ok_or(Refusal::Malformed)?;
                let source = match self.version(escape.virt, from) {
                    Some(inner) => inner.base,
                    None => held.first,
                };
                push(
                    &mut list,
                    Move {
                        from: Word {
                            constant: false,
                            index: source,
                        },
                        to: Word {
                            constant: false,
                            index: escape.base,
                        },
                        words: held.words,
                    },
                )?;
                widest = widest.max(held.words);
            }
        }
        if list.is_empty() {
            return Ok(());
        }
        let scratch = self.temps(widest)?;
        let order = moves::sequence(
            &list,
            Word {
                constant: false,
                index: scratch,
            },
        )?;
        let cycle = scratch..scratch + widest;
        for step in order {
            for k in 0..step.words {
                let src = if step.from.constant {
                    let value = *self
                        .shader
                        .constants
                        .get((step.from.index + k) as usize)
                        .ok_or(Refusal::Malformed)?;
                    self.konst(value)?
                } else {
                    Src::Loc(Loc::Temp(step.from.index + k))
                };
                let mut inst = MInst::alu(
                    Op::Mul(MulOp::Mov),
                    Some(Loc::Temp(step.to.index + k)),
                    Some(src),
                    None,
                );
                // A cycle's scratch is written whole, so every lane reads it
                // back defined; only the copies' own destinations are kept.
                if !cycle.contains(&step.to.index) {
                    inst.cond = cond;
                }
                self.emit(inst)?;
            }
        }
        Ok(())
    }
}

/// For each block, the phis some lanes may reach unwritten — of a predicated
/// block, which lanes that have ended pass too, or given by copies some lanes write
/// alone: along a predicated edge, or on either side of a uniform choice, which
/// predicates its copies by the choice — listed at the nearest of their
/// block's dominators outside every loop the block is not in: it precedes
/// every copy, and runs once however often a loop the block follows repeats.
fn held_phis(shader: &Shader, flow: &Flow, nest: &Nest) -> Result<Vec<Vec<(Reg, u32)>>, Refusal> {
    let mut held: Vec<Vec<(Reg, u32)>> = filled(shader.blocks.len(), Vec::new())?;
    let predicated = |at: usize| flow.divergent.get(at).copied().unwrap_or(false);
    for (at, block) in shader.blocks.iter().enumerate() {
        let apart =
            predicated(at) || matches!(block.term, Term::Conditional { .. } | Term::Switch { .. });
        for edge in block.term.edges() {
            if !apart && !predicated(edge.target as usize) {
                continue;
            }
            let mut dominator = *flow
                .idom
                .get(edge.target as usize)
                .ok_or(Refusal::Malformed)?;
            while let Some(left) = nest
                .around(dominator)
                .filter(|&lp| !holds(shader, lp, edge.target))
                .last()
            {
                let header = shader
                    .loops
                    .get(left as usize)
                    .ok_or(Refusal::Malformed)?
                    .header;
                dominator = *flow.idom.get(header as usize).ok_or(Refusal::Malformed)?;
            }
            let list = held.get_mut(dominator as usize).ok_or(Refusal::Malformed)?;
            for copy in &edge.copies {
                if !list.iter().any(|&(reg, _)| reg == copy.to) {
                    push(list, (copy.to, copy.words))?;
                }
            }
        }
    }
    Ok(held)
}

/// Every private word held in scratch: those of a variable some access
/// reaches through a pointer not constant.
fn scratch_words(shader: &Shader) -> Result<Vec<bool>, Refusal> {
    let mut scratch = filled(shader.private_words as usize, false)?;
    let mut mark = |root: Root, ptr: Reg| {
        if let Root::Private { first, words } = root {
            if !ptr.is_constant() {
                for w in first..first.saturating_add(words) {
                    if let Some(slot) = scratch.get_mut(w as usize) {
                        *slot = true;
                    }
                }
            }
        }
    };
    for block in &shader.blocks {
        for inst in &block.insts {
            match *inst {
                Inst::Load { root, ptr, .. } | Inst::Store { root, ptr, .. } => mark(root, ptr),
                Inst::Atomic { root, ptr, .. } | Inst::ArrayLength { root, ptr, .. } => {
                    mark(root, ptr);
                }
                _ => {}
            }
        }
    }
    Ok(scratch)
}

/// The most block visits listing the landings each block lies in, over
/// every landing together: a bound on the work deeply nested loops make.
const MAX_LANDING_STEPS: usize = 1 << 24;

/// The values used: each with the block it is used in.
type Uses = Vec<(u32, u32)>;

/// Each virtual's defining block, a phi's its own, its uses, and the values
/// each divergent loop leaves; the blocks and uses only where a divergent
/// loop or a skip landing inside a loop needs them.
fn escapes(
    shader: &mut Shader,
    flow: &Flow,
    nest: &Nest,
    first_free: u32,
) -> Result<(Vec<u32>, Uses, Vec<Escape>, u32), Refusal> {
    let virtuals = shader.virtuals.len();
    let mut def_block = filled(virtuals, u32::MAX)?;
    let divergent_loops: Vec<u32> = (0u32..)
        .zip(&shader.loops)
        .filter(|(_, lp)| {
            flow.divergent
                .get(lp.header as usize)
                .copied()
                .unwrap_or(false)
        })
        .map(|(at, _)| at)
        .collect();
    let landing = flow.skip.iter().flatten().any(|skip| skip.to <= skip.last);
    if divergent_loops.is_empty() && !landing {
        return Ok((def_block, Vec::new(), Vec::new(), first_free));
    }
    let index = |virtuals: &[tairix_shaderir::ir::Virtual], reg: Reg| -> Option<usize> {
        (!reg.is_constant())
            .then(|| virtual_index(virtuals, reg))
            .flatten()
    };
    let shader_virtuals = shader.virtuals.clone();
    let blocks = core::mem::take(&mut shader.blocks);
    let mut steps = core::mem::take(&mut shader.steps);
    let mut images = core::mem::take(&mut shader.images);
    let mut uses: Vec<(u32, u32)> = Vec::new();
    let mut failed = false;
    let mut blocks = blocks;
    let mut parts = Parts {
        steps: &mut steps,
        images: &mut images,
        plans: &shader.plans,
    };
    for (at, block) in (0u32..).zip(blocks.iter_mut()) {
        for inst in &mut block.insts {
            inst.visit(&mut parts, &mut |reg, named| {
                if let Some(v) = index(&shader_virtuals, *reg) {
                    if named.written {
                        if let Some(slot) = def_block.get_mut(v) {
                            *slot = at;
                        }
                    } else {
                        failed |= u32::try_from(v)
                            .ok()
                            .is_none_or(|v| push(&mut uses, (v, at)).is_err());
                    }
                }
            });
        }
        for edge in block.term.edges() {
            for copy in &edge.copies {
                if let Some(v) = index(&shader_virtuals, copy.to) {
                    if let Some(slot) = def_block.get_mut(v) {
                        *slot = edge.target;
                    }
                }
                if let Some(v) = index(&shader_virtuals, copy.from) {
                    failed |= u32::try_from(v)
                        .ok()
                        .is_none_or(|v| push(&mut uses, (v, at)).is_err());
                }
            }
        }
        let choice = match &block.term {
            Term::Conditional { cond, .. } => Some(*cond),
            Term::Switch { selector, .. } => Some(*selector),
            Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => None,
        };
        if let Some(v) = choice.and_then(|reg| index(&shader_virtuals, reg)) {
            failed |= u32::try_from(v)
                .ok()
                .is_none_or(|v| push(&mut uses, (v, at)).is_err());
        }
    }
    shader.blocks = blocks;
    shader.steps = steps;
    shader.images = images;
    if failed {
        return Err(Refusal::OutOfMemory);
    }
    let (list, unused) = escaping(shader, flow, nest, &def_block, &uses, first_free)?;
    Ok((def_block, uses, list, unused))
}

/// For each block, the virtuals to zero at its entry before it may be
/// skipped: those defined in what a skip passes over and read where it lands.
/// A skip stopped at its loop's latch lands in blocks the skipped block still
/// dominates, so they may read what it passed; the list is the first block's
/// skipping to that latch, whose entry precedes every other's. A phi is
/// written along the edges into its block, before that block's entry, so the
/// first block's own phis are whole there and never listed, while a phi
/// copied along an edge from what the skip passes into where it lands is —
/// but for one `held` makes whole before the skip, which lanes leaving the
/// loop wrote alone and still hold.
fn skipped(
    shader: &Shader,
    flow: &Flow,
    def_block: &[u32],
    uses: &[(u32, u32)],
    held: &[Vec<(Reg, u32)>],
) -> Result<Vec<Vec<u32>>, Refusal> {
    let blocks = shader.blocks.len();
    // The first block skipping to each landing, and the last its runs reach.
    let mut lands: Vec<Option<(u32, u32)>> = filled(blocks, None)?;
    for (at, skip) in (0u32..).zip(&flow.skip) {
        let Some(skip) = skip.filter(|skip| skip.to <= skip.last) else {
            continue;
        };
        let slot = lands.get_mut(skip.to as usize).ok_or(Refusal::Malformed)?;
        *slot = Some(slot.map_or((at, skip.last), |(first, last)| {
            (first.min(at), last.max(skip.last))
        }));
    }
    let mut within: Vec<Vec<u32>> = filled(blocks, Vec::new())?;
    let mut steps = 0usize;
    for (to, land) in (0u32..).zip(&lands) {
        let Some((_, last)) = *land else {
            continue;
        };
        for b in to..=last {
            steps += 1;
            if steps > MAX_LANDING_STEPS {
                return Err(Refusal::Budget);
            }
            push(within.get_mut(b as usize).ok_or(Refusal::Malformed)?, to)?;
        }
    }
    let mut phi = filled(shader.virtuals.len(), false)?;
    for block in &shader.blocks {
        for edge in block.term.edges() {
            for copy in &edge.copies {
                if let Some(slot) =
                    virtual_index(&shader.virtuals, copy.to).and_then(|v| phi.get_mut(v))
                {
                    *slot = true;
                }
            }
        }
    }
    let mut zero: Vec<Vec<u32>> = filled(blocks, Vec::new())?;
    for &(virt, block) in uses {
        let def = def_block.get(virt as usize).copied().unwrap_or(u32::MAX);
        let is_phi = phi.get(virt as usize).copied().unwrap_or(false);
        for &to in within.get(block as usize).map_or(&[][..], Vec::as_slice) {
            if let Some(Some((first, _))) = lands.get(to as usize) {
                let passed = (*first..to).contains(&def) && !(is_phi && def == *first);
                if passed {
                    push(
                        zero.get_mut(*first as usize).ok_or(Refusal::Malformed)?,
                        virt,
                    )?;
                }
            }
        }
    }
    // The block whose terminator makes each phi whole, where `held` lists it.
    let mut whole_at = filled(shader.virtuals.len(), u32::MAX)?;
    for (at, list) in (0u32..).zip(held) {
        for &(reg, _) in list {
            let virt = virtual_index(&shader.virtuals, reg).ok_or(Refusal::Malformed)?;
            *whole_at.get_mut(virt).ok_or(Refusal::Malformed)? = at;
        }
    }
    // The phis copied along edges from what a skip passes into where it
    // lands: on the skip's path no copy writes them.
    for (from, block) in (0u32..).zip(&shader.blocks) {
        for edge in block.term.edges() {
            for &to in within
                .get(edge.target as usize)
                .map_or(&[][..], Vec::as_slice)
            {
                let Some(Some((first, _))) = lands.get(to as usize) else {
                    continue;
                };
                if !(*first..to).contains(&from) {
                    continue;
                }
                for copy in &edge.copies {
                    let virt =
                        virtual_index(&shader.virtuals, copy.to).ok_or(Refusal::Malformed)?;
                    if whole_at.get(virt).is_some_and(|&at| at < *first) {
                        continue;
                    }
                    let virt = u32::try_from(virt).map_err(|_| Refusal::Budget)?;
                    push(
                        zero.get_mut(*first as usize).ok_or(Refusal::Malformed)?,
                        virt,
                    )?;
                }
            }
        }
    }
    for list in &mut zero {
        list.sort_unstable();
        list.dedup();
    }
    Ok(zero)
}

/// The values each divergent loop leaves: for each use outside a loop
/// holding its value's definition, the loops it is used past, each a run of
/// temporaries from `first_free` on.
fn escaping(
    shader: &Shader,
    flow: &Flow,
    nest: &Nest,
    def_block: &[u32],
    uses: &[(u32, u32)],
    first_free: u32,
) -> Result<(Vec<Escape>, u32), Refusal> {
    let mut found: Vec<(u32, u32)> = Vec::new();
    for &(virt, use_block) in uses {
        let def = def_block.get(virt as usize).copied().unwrap_or(u32::MAX);
        for lp in nest.around(def) {
            if holds(shader, lp, use_block) {
                break;
            }
            let header = shader
                .loops
                .get(lp as usize)
                .ok_or(Refusal::Malformed)?
                .header;
            if flow
                .divergent
                .get(header as usize)
                .copied()
                .unwrap_or(false)
            {
                push(&mut found, (virt, lp))?;
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    let mut free = first_free;
    let mut list = Vec::new();
    for (virt, lp) in found {
        let words = shader
            .virtuals
            .get(virt as usize)
            .ok_or(Refusal::Malformed)?
            .words;
        push(
            &mut list,
            Escape {
                virt,
                lp,
                base: free,
            },
        )?;
        free = free.checked_add(words).ok_or(Refusal::Budget)?;
    }
    Ok((list, free))
}

/// The machine blocks [`Sel::passed_over`] adds, and [`Sel::either`].
const PASSED_OVER_BLOCKS: u32 = 2;
pub(super) const EITHER_BLOCKS: u32 = 3;

/// Each IR block's first machine block, after `entry` of the prologue's, and the
/// end's: a block takes an entry check where it may be skipped, a case test for
/// each of a uniform switch's literals, and what each store that joins words
/// passes over, each of `most` at most.
fn machine_blocks(
    shader: &Shader,
    flow: &Flow,
    entry: u32,
    (places, most): (&Places, usize),
) -> Result<(Vec<u32>, u32), Refusal> {
    let mut first = Vec::new();
    let mut next = entry;
    for (at, block) in shader.blocks.iter().enumerate() {
        push(&mut first, next)?;
        let divergent = flow.divergent.get(at).copied().unwrap_or(false);
        let mut count = 1u32;
        if flow.skip.get(at).copied().flatten().is_some() {
            count += 1;
        }
        if let (
            false,
            Term::Switch {
                cases,
                selector,
                edges,
                ..
            },
        ) = (divergent, &block.term)
        {
            if selector.is_uniform() && edges.len() > 1 {
                count += u32::try_from(cases.len()).map_err(|_| Refusal::Budget)?;
            }
        }
        for inst in &block.insts {
            if places.joins(shader, inst, most)? {
                count = count
                    .checked_add(PASSED_OVER_BLOCKS)
                    .ok_or(Refusal::Budget)?;
            }
        }
        next = next.checked_add(count).ok_or(Refusal::Budget)?;
    }
    Ok((first, next))
}

/// `shader`, `point`'s, selected to run as `runs` says, on `threads`, its stores
/// waited for as `stores` says.
pub(super) fn select(
    (shader, point): (&mut Shader, &EntryPoint),
    flow: &Flow,
    runs: Runs<'_>,
    (threads, stores): (Threads, Stores),
) -> Result<Selected, Refusal> {
    let virtual_words = shader.virtuals.last().map_or(0, |v| v.first + v.words);
    let scratch = scratch_words(shader)?;
    let private_base = virtual_words;
    let shared_base = private_base
        .checked_add(shader.private_words)
        .ok_or(Refusal::Budget)?;
    let fixed = shared_base
        .checked_add(shader.shared_words)
        .ok_or(Refusal::Budget)?;
    let nest = Nest::of(shader)?;
    let (def_block, uses, escapes, first_free) = escapes(shader, flow, &nest, fixed)?;
    let shader: &Shader = shader;
    let held = held_phis(shader, flow, &nest)?;
    let skipped = skipped(shader, flow, &def_block, &uses, &held)?;
    drop(uses);

    let mut private = Vec::new();
    let mut slots = 0u32;
    for (w, in_scratch) in (0u32..).zip(&scratch) {
        let held = if *in_scratch {
            slots += 1;
            Held::Scratch(slots - 1)
        } else {
            Held::Temp(private_base + w)
        };
        push(&mut private, held)?;
    }
    let shared = (shared_base..fixed).collect();

    let places = Places::of(shader, virtual_words)?;
    let entry = match runs {
        Runs::Vertex(setting, _) => vertex::entry_blocks(shader, setting)?,
        Runs::Compute(_) | Runs::Fragment(..) => 1,
    };
    let (first, end) = machine_blocks(shader, flow, entry, (&places, most_stored(threads)))?;
    let mut by_loop: Vec<Vec<u32>> = filled(shader.loops.len(), Vec::new())?;
    for (at, escape) in (0u32..).zip(&escapes) {
        push(
            by_loop
                .get_mut(escape.lp as usize)
                .ok_or(Refusal::Malformed)?,
            at,
        )?;
    }
    let (fragment, quads) = match runs {
        Runs::Fragment(_, form) => (true, form.quads),
        Runs::Compute(_) | Runs::Vertex(..) => (false, false),
    };
    Sel {
        shader,
        point,
        flow,
        runs,
        quads,
        threads,
        stores,
        blocks: Vec::new(),
        insts: Vec::new(),
        temps: filled(first_free as usize, TempInfo::default())?,
        first,
        end,
        exec: None,
        flag_a: FlagA::Unknown,
        divergent: false,
        block: 0,
        payload: None,
        workgroup: None,
        at_hand: AtHand::default(),
        places,
        private,
        shared,
        scratch_slots: slots,
        scratch: None,
        by_loop,
        nest,
        escapes,
        def_block,
        known: filled(virtual_words as usize, None)?,
        switches: fragment,
        held_phis: held,
        skipped,
        pending: super::memory::Pending::default(),
        records: Vec::new(),
        record_index: OrderedMap::new(),
        access_writes: 0,
    }
    .selected()
}

impl Sel<'_> {
    /// The shader selected, from its prologue to its end.
    fn selected(mut self) -> Result<Selected, Refusal> {
        self.scratch = self.scratch_temp()?;
        self.prologue()?;
        self.numbered(0)?;
        for at in 0..self.shader.blocks.len() {
            self.select_block(u32::try_from(at).map_err(|_| Refusal::Budget)?)?;
            self.numbered(at + 1)?;
        }
        self.epilogue()?;
        if let Some(base) = self.scratch {
            place_scratch_base(&mut self.blocks, &mut self.temps, base)?;
        }
        Ok(Selected {
            blocks: self.blocks,
            temps: self.temps,
            scratch_slots: self.scratch_slots,
            scratch: self.scratch,
            switches: self.switches,
            exec: self.exec,
            records: self.records,
            quads: self.quads,
            access_writes: self.access_writes,
        })
    }

    /// Refused unless IR block `at`, or the end where there is none, starts the
    /// machine block it was numbered: every branch was aimed by the numbering.
    fn numbered(&self, at: usize) -> Result<(), Refusal> {
        let numbered = self.first.get(at).copied().unwrap_or(self.end);
        if self.blocks.len() == numbered as usize {
            Ok(())
        } else {
            Err(Refusal::Malformed)
        }
    }

    /// Where each lane's scratch is to be found, where any private word is held
    /// there: spill code reads it too, so it is never spilled.
    fn scratch_temp(&mut self) -> Result<Option<u32>, Refusal> {
        if self.scratch_slots == 0 {
            return Ok(None);
        }
        let base = self.temp()?;
        self.temps
            .get_mut(base as usize)
            .ok_or(Refusal::Malformed)?
            .no_spill = true;
        Ok(Some(base))
    }

    /// What the hardware left in register `rf` as the thread started, copied
    /// out before anything else is written there.
    pub(super) fn entered(&mut self, rf: u8) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.mov(Loc::Temp(t), Src::Loc(Loc::Rf(rf)), false)?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// Whether each private word is one of what the stage is fed, and so
    /// written before its blocks run.
    fn fed(&self) -> Result<Vec<bool>, Refusal> {
        let mut fed = filled(self.private.len(), false)?;
        for port in &self.shader.inputs {
            for word in port.first..port.first.saturating_add(port.words) {
                *fed.get_mut(word as usize).ok_or(Refusal::Malformed)? = true;
            }
        }
        Ok(fed)
    }

    /// What the thread is started with copied out, the execute register
    /// cleared, every promoted variable zeroed, the stage given its inputs
    /// and built-ins, and a workgroup's memory zeroed for its invocations.
    fn prologue(&mut self) -> Result<(), Refusal> {
        let varyings = match self.runs {
            Runs::Compute(_) => {
                let [first, second] = PAYLOAD;
                self.payload = Some([self.entered(first)?, self.entered(second)?]);
                None
            }
            Runs::Vertex(..) => None,
            Runs::Fragment(_, form) => Some(self.varyings(form)?),
        };
        if self.flow.divergent.iter().any(|&d| d) {
            let exec = self.temp()?;
            self.mov(Loc::Temp(exec), Src::Imm(super::imm(0)?), false)?;
            self.exec = Some(exec);
        }
        for (held, fed) in self.private.clone().into_iter().zip(self.fed()?) {
            if let (Held::Temp(t), false) = (held, fed) {
                self.mov(Loc::Temp(t), Src::Imm(super::imm(0)?), false)?;
            }
        }
        for t in self.shared.clone() {
            self.mov(Loc::Temp(t), Src::Imm(super::imm(0)?), false)?;
        }
        // A value a divergent loop leaves is written by the lanes leaving
        // alone, so its register is whole before any of them does.
        for escape in self.escapes.clone() {
            let words = self
                .shader
                .virtuals
                .get(escape.virt as usize)
                .ok_or(Refusal::Malformed)?
                .words;
            for k in 0..words {
                self.mov(Loc::Temp(escape.base + k), Src::Imm(super::imm(0)?), false)?;
            }
        }
        self.zero_scratch()?;
        self.give_builtins()?;
        match self.runs {
            Runs::Compute(_) => {
                self.place_workgroup()?;
                self.zero_workgroup()?;
            }
            Runs::Vertex(setting, form) => self.fetch(setting, form)?,
            Runs::Fragment(setting, _) => {
                self.feed(setting, varyings.ok_or(Refusal::Malformed)?)?;
            }
        }
        // Its stores are collected before the first block, as every block's
        // accesses are before it ends.
        self.flush()?;
        self.close(Exit::Next)
    }

    /// One IR block: its entry, its instructions and its terminator.
    fn select_block(&mut self, at: u32) -> Result<(), Refusal> {
        let shader = self.shader;
        let block = shader.blocks.get(at as usize).ok_or(Refusal::Malformed)?;
        self.block = at;
        self.divergent = self
            .flow
            .divergent
            .get(at as usize)
            .copied()
            .unwrap_or(false);
        self.entry(at)?;
        for inst in &block.insts {
            self.select_inst(inst)?;
        }
        self.terminate(at, &block.term)
    }

    /// The lanes waiting for block `at` enabled, the block skipped where no
    /// lane runs it; a converged block's lanes all enabled.
    fn entry(&mut self, at: u32) -> Result<(), Refusal> {
        let Some(exec) = self.exec else {
            return Ok(());
        };
        if !self.divergent {
            if self.flow.rejoins.get(at as usize).copied().unwrap_or(false) {
                return self.mov(Loc::Temp(exec), Src::Imm(super::imm(0)?), false);
            }
            return Ok(());
        }
        let shader = self.shader;
        // Each block's entry is selected once, so its list is taken.
        let zero = self
            .skipped
            .get_mut(at as usize)
            .map(core::mem::take)
            .unwrap_or_default();
        for virt in zero {
            let held = shader
                .virtuals
                .get(virt as usize)
                .ok_or(Refusal::Malformed)?;
            for k in 0..held.words {
                self.mov(Loc::Temp(held.first + k), Src::Imm(super::imm(0)?), false)?;
            }
        }
        let waiting = self.konst(Self::waiting(at)?)?;
        let mut test = MInst::alu(
            Op::Add(AddOp::Xor),
            Some(Loc::Magic(Magic::Nop)),
            Some(Src::Loc(Loc::Temp(exec))),
            Some(waiting),
        );
        test.push = Push::Z;
        self.emit(test)?;
        let mut enable = MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Temp(exec)),
            Some(Src::Imm(super::imm(0)?)),
            None,
        );
        enable.cond = Cond::IfA;
        self.emit(enable)?;
        if let Some(skip) = self.flow.skip.get(at as usize).copied().flatten() {
            self.flag_a = FlagA::Unknown;
            self.activity()?;
            let target = self.landing(skip.to)?;
            self.close(Exit::Branch {
                cond: BranchCond::AllNa,
                ignore: self.silent(),
                target,
                otherwise: None,
            })?;
            self.flag_a = FlagA::Active;
        } else {
            self.flag_a = FlagA::Unknown;
        }
        Ok(())
    }

    /// Block `at`'s terminator, the phis it dominates that lanes write apart
    /// made whole first.
    fn terminate(&mut self, at: u32, term: &Term) -> Result<(), Refusal> {
        self.flush()?;
        for (reg, words) in self.held_phis.get(at as usize).cloned().unwrap_or_default() {
            for k in 0..words {
                let d = Self::dst(reg, k)?;
                self.mov(d, Src::Imm(super::imm(0)?), false)?;
            }
        }
        if let Term::Barrier(_) = term {
            self.barrier()?;
        }
        // A choice that varies splits the lanes even from a converged block.
        let splits = match term {
            Term::Conditional { cond, .. } => !cond.is_uniform(),
            Term::Switch {
                selector, edges, ..
            } => edges.len() > 1 && !selector.is_uniform(),
            Term::Branch(_) | Term::Barrier(_) | Term::Exit | Term::Kill => false,
        };
        if self.divergent || splits {
            return self.terminate_divergent(at, term);
        }
        let next = at + 1;
        match term {
            Term::Branch(edge) | Term::Barrier(edge) => {
                self.copies(at, edge, Cond::Always)?;
                self.jump(edge.target, next)
            }
            Term::Conditional { cond, then, other } => {
                let value = self.src(*cond, 0)?;
                let mut test = MInst::alu(
                    Op::Mul(MulOp::Mov),
                    Some(Loc::Magic(Magic::Nop)),
                    Some(value),
                    None,
                );
                test.push = Push::Z;
                self.emit(test)?;
                // Flag A is set where the condition is false.
                self.copies(at, then, Cond::IfNa)?;
                self.copies(at, other, Cond::IfA)?;
                let (taken, cond, fall) = if then.target == next {
                    (other.target, BranchCond::AnyA, None)
                } else if other.target == next {
                    (then.target, BranchCond::AnyNa, None)
                } else {
                    (
                        other.target,
                        BranchCond::AnyA,
                        Some(self.landing(then.target)?),
                    )
                };
                let target = self.landing(taken)?;
                self.close(Exit::Branch {
                    cond,
                    ignore: self.silent(),
                    target,
                    otherwise: fall,
                })
            }
            Term::Switch {
                selector,
                wide,
                edges,
                cases,
                default,
            } => {
                // Every case of a switch of one edge takes it, so it is a branch
                // whatever its selector.
                if let [edge] = edges.as_slice() {
                    self.copies(at, edge, Cond::Always)?;
                    self.jump(edge.target, next)
                } else {
                    self.switch_uniform(at, *selector, *wide, edges, cases, *default)
                }
            }
            Term::Exit | Term::Kill => {
                if *term == Term::Kill {
                    self.discard()?;
                }
                if self.flow.barrier {
                    if let Some(exec) = self.exec {
                        let ended = self.konst(self.ended()?)?;
                        self.mov(Loc::Temp(exec), ended, false)?;
                    }
                    return self.close(Exit::Next);
                }
                let end = self.end;
                if at as usize + 1 == self.shader.blocks.len() {
                    return self.close(Exit::Next);
                }
                self.close(Exit::Branch {
                    cond: BranchCond::Always,
                    ignore: MsfIgnore::None,
                    target: end,
                    otherwise: None,
                })
            }
        }
    }

    /// An unconditional jump to IR block `target`, nothing where it is the
    /// next.
    fn jump(&mut self, target: u32, next: u32) -> Result<(), Refusal> {
        if target == next {
            return self.close(Exit::Next);
        }
        let landing = self.landing(target)?;
        self.close(Exit::Branch {
            cond: BranchCond::Always,
            ignore: MsfIgnore::None,
            target: landing,
            otherwise: None,
        })
    }

    /// A uniform switch: each literal tested in turn, its edge's copies made
    /// and its block branched to where it matches.
    fn switch_uniform(
        &mut self,
        at: u32,
        selector: Reg,
        wide: bool,
        edges: &[Edge],
        cases: &[(u64, u32)],
        default: u32,
    ) -> Result<(), Refusal> {
        if wide {
            return Err(Refusal::Unsupported(Unsupported::Wide));
        }
        let value = self.src(selector, 0)?;
        for &(literal, edge) in cases {
            let edge = edges.get(edge as usize).ok_or(Refusal::Malformed)?;
            let literal = u32::try_from(literal).map_err(|_| Refusal::Malformed)?;
            let k = self.konst(literal)?;
            let mut test = MInst::alu(
                Op::Add(AddOp::Xor),
                Some(Loc::Magic(Magic::Nop)),
                Some(value),
                Some(k),
            );
            test.push = Push::Z;
            self.emit(test)?;
            self.copies(at, edge, Cond::IfA)?;
            let target = self.landing(edge.target)?;
            self.close(Exit::Branch {
                cond: BranchCond::AnyA,
                ignore: self.silent(),
                target,
                otherwise: None,
            })?;
        }
        let edge = edges.get(default as usize).ok_or(Refusal::Malformed)?;
        self.copies(at, edge, Cond::Always)?;
        self.jump(edge.target, at + 1)
    }

    /// A predicated block's terminator: each edge's lanes given their copies
    /// and their next block, a loop's header branched back to while any
    /// lane waits for it.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per terminator, then the loop's branch back"
    )]
    fn terminate_divergent(&mut self, at: u32, term: &Term) -> Result<(), Refusal> {
        let exec = self.exec.ok_or(Refusal::Malformed)?;
        let next = at + 1;
        let mut back = None;
        // Where the block may branch back, a lane leaving for the next block
        // waits for it: execution returns to the header before reaching it.
        let returns = term.edges().any(|edge| edge.target <= at);
        let mut leave = |sel: &mut Self, edge: &Edge, explicit: bool| -> Result<(), Refusal> {
            sel.copies(at, edge, Cond::IfA)?;
            if explicit || returns || edge.target != next {
                let to = sel.konst(Self::waiting(edge.target)?)?;
                let mut set =
                    MInst::alu(Op::Mul(MulOp::Mov), Some(Loc::Temp(exec)), Some(to), None);
                set.cond = Cond::IfA;
                sel.emit(set)?;
            }
            if edge.target <= at {
                back = Some(edge.target);
            }
            Ok(())
        };
        match term {
            Term::Branch(edge) | Term::Barrier(edge) => {
                self.activity()?;
                leave(self, edge, false)?;
            }
            Term::Conditional { cond, then, other } => {
                let value = self.src(*cond, 0)?;
                for (edge, update) in [(then, Update::AndNz), (other, Update::AndZ)] {
                    self.flag_a = FlagA::Unknown;
                    self.activity()?;
                    let mut test = MInst::alu(
                        Op::Mul(MulOp::Mov),
                        Some(Loc::Magic(Magic::Nop)),
                        Some(value),
                        None,
                    );
                    test.update = update;
                    self.emit(test)?;
                    leave(self, edge, false)?;
                }
            }
            Term::Switch {
                selector,
                wide,
                edges,
                cases,
                default,
            } => {
                if *wide {
                    return Err(Refusal::Unsupported(Unsupported::Wide));
                }
                let value = self.src(*selector, 0)?;
                for &(literal, edge) in cases {
                    let edge = edges.get(edge as usize).ok_or(Refusal::Malformed)?;
                    let literal = u32::try_from(literal).map_err(|_| Refusal::Malformed)?;
                    let k = self.konst(literal)?;
                    self.flag_a = FlagA::Unknown;
                    self.activity()?;
                    let mut test = MInst::alu(
                        Op::Add(AddOp::Xor),
                        Some(Loc::Magic(Magic::Nop)),
                        Some(value),
                        Some(k),
                    );
                    test.update = Update::AndZ;
                    self.emit(test)?;
                    // Every matched lane leaves, so the default sees only the rest.
                    leave(self, edge, true)?;
                }
                let edge = edges.get(*default as usize).ok_or(Refusal::Malformed)?;
                self.flag_a = FlagA::Unknown;
                self.activity()?;
                leave(self, edge, false)?;
            }
            Term::Exit | Term::Kill => {
                self.activity()?;
                if *term == Term::Kill {
                    self.discard()?;
                }
                let ended = self.konst(self.ended()?)?;
                let mut set = MInst::alu(
                    Op::Mul(MulOp::Mov),
                    Some(Loc::Temp(exec)),
                    Some(ended),
                    None,
                );
                set.cond = Cond::IfA;
                self.emit(set)?;
            }
        }
        if let Some(header) = back {
            let waiting = self.konst(Self::waiting(header)?)?;
            let mut test = MInst::alu(
                Op::Add(AddOp::Xor),
                Some(Loc::Magic(Magic::Nop)),
                Some(Src::Loc(Loc::Temp(exec))),
                Some(waiting),
            );
            test.push = Push::Z;
            self.emit(test)?;
            let target = self.landing(header)?;
            return self.close(Exit::Branch {
                cond: BranchCond::AnyA,
                ignore: self.silent(),
                target,
                otherwise: None,
            });
        }
        self.close(Exit::Next)
    }

    /// The end's block, which every lane reaches: what the stage gives
    /// written, and the thread ended.
    fn epilogue(&mut self) -> Result<(), Refusal> {
        self.divergent = false;
        match self.runs {
            Runs::Compute(_) => self.enter_last()?,
            Runs::Vertex(setting, _) => self.give_vertices(setting)?,
            Runs::Fragment(setting, form) => self.give_fragments(setting, form)?,
        }
        self.close(Exit::End)
    }

    /// Every access collected and the program's last segment entered.
    pub(super) fn enter_last(&mut self) -> Result<(), Refusal> {
        self.flush()?;
        self.emit(MInst::signal(Sig::LastThrsw, None))
    }

    /// The private word `word` as the lanes' blocks left it: one held in
    /// scratch there once the queue is flushed.
    pub(super) fn left(&mut self, word: u32) -> Result<Src, Refusal> {
        match *self.private.get(word as usize).ok_or(Refusal::Malformed)? {
            Held::Temp(t) => Ok(Src::Loc(Loc::Temp(t))),
            Held::Scratch(slot) => {
                let t = self.temp()?;
                self.load_slot(slot, t)?;
                Ok(Src::Loc(Loc::Temp(t)))
            }
        }
    }

    /// The words of the built-in `which` as the lanes' blocks left them, none
    /// where the stage writes no such output.
    pub(super) fn left_fixed(&mut self, which: Fixed) -> Result<Vec<Src>, Refusal> {
        let port = self
            .shader
            .outputs
            .iter()
            .find(|port| port.carries == Carries::Fixed(which))
            .copied();
        let mut words = Vec::new();
        for word in 0..port.map_or(0, |port| port.words) {
            let word = port.map_or(0, |port| port.first).saturating_add(word);
            push(&mut words, self.left(word)?)?;
        }
        Ok(words)
    }

    /// Component `component` of location `location` as the lanes' blocks left
    /// it; `None` where the stage writes no such output.
    pub(super) fn left_at(
        &mut self,
        location: u32,
        component: u32,
    ) -> Result<Option<Src>, Refusal> {
        let word = self.shader.outputs.iter().find_map(|port| {
            let Carries::Located {
                location: at,
                component: first,
                index: 0,
            } = port.carries
            else {
                return None;
            };
            let within = component.checked_sub(first)?;
            (at == location && within < port.words).then_some(port.first + within)
        });
        word.map(|word| self.left(word)).transpose()
    }

    /// One IR instruction: queued loads collected first, and stores where they
    /// are settled, unless it is an access, which collects them only where it
    /// needs their words.
    #[expect(clippy::too_many_lines, reason = "one arm per IR instruction")]
    fn select_inst(&mut self, inst: &Inst) -> Result<(), Refusal> {
        let access = matches!(
            inst,
            Inst::Load { .. } | Inst::Store { .. } | Inst::Atomic { .. } | Inst::Chain { .. }
        );
        if !access && (self.stores == Stores::Settled || self.pending.has_loads()) {
            self.flush()?;
        }
        match *inst {
            Inst::Copy { dst, src, words } => {
                for k in 0..words {
                    let known = self.constant(src, k);
                    let s = match known {
                        Some(value) => self.konst(value)?,
                        None => self.src(src, k)?,
                    };
                    self.know(dst, k, known)?;
                    self.mov(Self::dst(dst, k)?, s, false)?;
                }
                Ok(())
            }
            Inst::Zero { dst, words } => {
                for k in 0..words {
                    let d = Self::dst(dst, k)?;
                    self.mov(d, Src::Imm(super::imm(0)?), false)?;
                }
                Ok(())
            }
            Inst::Map1 {
                op,
                num,
                count,
                dst,
                a,
            } => self.map1(op, num, count, dst, a),
            Inst::Map2 {
                op,
                num,
                count,
                dst,
                a,
                b,
            } => self.map2(op, num, count, dst, a, b),
            Inst::Map3 {
                op,
                num,
                count,
                dst,
                a,
                b,
                c,
            } => self.map3(op, num, count, dst, a, b, c),
            Inst::Shift {
                op,
                num,
                by,
                count,
                dst,
                a,
                b,
            } => self.shift(op, num, by, count, dst, a, b),
            Inst::Compare {
                op,
                num,
                count,
                dst,
                a,
                b,
            } => self.compare(op, num, count, dst, a, b),
            Inst::Convert {
                op,
                from,
                to,
                count,
                dst,
                a,
            } => self.convert(op, from, to, count, dst, a),
            Inst::Select {
                dst,
                cond,
                a,
                b,
                words,
                per,
            } => self.select_value(dst, cond, a, b, words, per),
            Inst::AnyAll { all, count, dst, a } => self.any_all(all, count, dst, a),
            Inst::Linear {
                op,
                num,
                dst,
                a,
                b,
                c,
            } => self.linear(op, num, dst, a, b, c),
            Inst::Pack { op, dst, a } => self.pack(op, dst, a),
            Inst::Wide {
                op,
                num,
                count,
                dst,
                second,
                a,
                b,
            } => self.wide(op, num, count, dst, second, a, b),
            Inst::BitField {
                op,
                num,
                by,
                bits_by,
                count,
                dst,
                base,
                insert,
                offset,
                bits,
            } => {
                let taken = ((offset, by), (bits, bits_by));
                self.bitfield(op, (num, count), dst, (base, insert), taken)
            }
            Inst::Ldexp {
                num,
                by,
                count,
                dst,
                a,
                b,
            } => self.ldexp(num, by, count, dst, a, b),
            Inst::Extract {
                dst,
                vector,
                index,
                by,
                count,
                per,
            } => self.extract(dst, vector, index, by, count, per),
            Inst::Insert {
                dst,
                vector,
                value,
                index,
                by,
                count,
                per,
            } => self.insert(dst, vector, value, index, by, count, per),
            Inst::Chain { dst, base, steps } => self.chain(dst, base, steps),
            Inst::Load {
                dst,
                root,
                ptr,
                plan,
            } => self.load(dst, root, ptr, plan),
            Inst::Store {
                src,
                root,
                ptr,
                plan,
            } => self.store(src, root, ptr, plan),
            Inst::ArrayLength {
                dst,
                root,
                ptr,
                offset,
                stride,
            } => self.array_length(dst, root, ptr, offset, stride),
            Inst::Atomic {
                op,
                order,
                root,
                ptr,
                dst,
                a,
                b,
            } => self.atomic(op, order, root, ptr, dst, a, b),
            Inst::Fence(order) => self.fence(order),
            Inst::TexelPointer {
                dst,
                image,
                shape,
                handle,
                coord,
                coords,
                sample,
            } => self.texel_pointer(dst, (image, shape), handle, (coord, coords), sample),
            Inst::Image(at) => {
                let image = *self
                    .shader
                    .images
                    .get(at as usize)
                    .ok_or(Refusal::Malformed)?;
                self.image(&image)
            }
            Inst::Group { op, dst, a, b } => self.group(op, dst, a, b),
            Inst::Derivative {
                op,
                num,
                count,
                dst,
                a,
                fine: _,
            } => self.derivative(op, num, count, dst, a),
        }
    }
}
