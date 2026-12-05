//! Selection of memory: pointers walked, and each load, store and atomic of a
//! buffer, the push constants, workgroup memory, a lane's scratch or a
//! variable held in registers — every scalar checked against what its pointer
//! reaches, a lane past it reading zero and writing nothing.
//!
//! A TMU access is one 32-bit scalar, so each is checked alone. Loads queue
//! until something needs their words, the TMU's output queue would overflow,
//! or the block ends; then one thread switch covers them all and each word is
//! collected in turn, a lane that issued nothing given zero.

use alloc::vec::Vec;

use tairix_shaderir::ir::{Atomic, Order, Plan, Reg, Root, Step};

use super::mach::{Loc, MInst, Op, Sig, Src};
use super::select::{FlagA, Held, Sel};
use super::{imm, push, Refusal, Unsupported};
use crate::program::{Axis, Uniform, LANES};
use crate::qpu::{AddOp, Cond, Magic, MulOp, Push, Update};

/// A pointer's offset once it is past its object.
const INVALID: u32 = u32::MAX;

/// The most TMU accesses outstanding at once.
const MAX_OPS: u32 = 8;

/// The most descriptors of one binding a varying element is chosen among.
const MAX_LADDER: u32 = 64;

/// The TMU's configuration word: all ones but the operation, per-pixel
/// lanes and the data's type.
fn config(op: u32, vec2: bool) -> u32 {
    let ty = if vec2 { 2 } else { 7 };
    0xffff_ff00 | (op << 3) | (1 << 7) | ty
}

/// A regular access of one 32-bit word, which `tmua` implies.
const REGULAR: u32 = 0xffff_ffff;

/// A load issued and not yet collected: its destination, and the temporary
/// set where the lane issued it.
#[derive(Copy, Clone, Debug)]
struct Load {
    dst: u32,
    issued: Option<u32>,
}

/// The TMU's outstanding work.
#[derive(Debug, Default)]
pub(super) struct Pending {
    loads: Vec<Load>,
    ops: u32,
    writes: bool,
}

impl Pending {
    fn holds(&self, temp: u32) -> bool {
        self.loads.iter().any(|load| load.dst == temp)
    }

    /// Whether any load waits to be collected.
    pub(super) fn has_loads(&self) -> bool {
        !self.loads.is_empty()
    }
}

/// Where an access goes: a binding's descriptor, the push constants' copy or
/// workgroup memory.
#[derive(Copy, Clone, Debug)]
enum Space {
    Binding(u32),
    Push,
    Workgroup { first: u32, words: u32 },
}

impl Sel<'_> {
    /// Every queued load collected and every write waited for.
    pub(super) fn flush(&mut self) -> Result<(), Refusal> {
        if self.pending.loads.is_empty() && !self.pending.writes {
            return Ok(());
        }
        self.emit(MInst::signal(Sig::Thrsw, None))?;
        let loads = core::mem::take(&mut self.pending.loads);
        for load in &loads {
            self.emit(MInst::signal(Sig::LdTmu, Some(Loc::Temp(load.dst))))?;
        }
        for load in loads {
            if let Some(issued) = load.issued {
                self.zero_test(Src::Loc(Loc::Temp(issued)))?;
                let mut zero = MInst::alu(
                    Op::Mul(MulOp::Mov),
                    Some(Loc::Temp(load.dst)),
                    Some(Src::Imm(imm(0)?)),
                    None,
                );
                zero.cond = Cond::IfA;
                self.emit(zero)?;
            }
        }
        if self.pending.writes {
            self.emit(MInst::alu(
                Op::Add(AddOp::TmuWt),
                Some(Loc::Magic(Magic::Nop)),
                None,
                None,
            ))?;
        }
        self.pending.ops = 0;
        self.pending.writes = false;
        Ok(())
    }

    /// The queue flushed if one more access of `words` returned words would
    /// overflow it, or if any of `reads` is a word it has yet to collect.
    fn room(&mut self, words: u32, reads: &[Src]) -> Result<(), Refusal> {
        let waiting = u32::try_from(self.pending.loads.len()).map_err(|_| Refusal::Budget)?;
        let needed = reads.iter().any(|src| match src {
            Src::Loc(Loc::Temp(t)) => self.pending.holds(*t),
            _ => false,
        });
        if needed || waiting + words > self.threads.queue_words() || self.pending.ops >= MAX_OPS {
            self.flush()?;
        }
        Ok(())
    }

    /// Flag A narrowed to the block's active lanes where it runs predicated.
    fn and_active(&mut self) -> Result<(), Refusal> {
        if let (true, Some(exec)) = (self.divergent, self.exec_temp()) {
            let mut inst = MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Magic(Magic::Nop)),
                Some(Src::Loc(Loc::Temp(exec))),
                None,
            );
            inst.update = Update::AndZ;
            self.emit(inst)?;
        }
        Ok(())
    }

    /// Each of `data` written for the next access, ahead of its guard: the
    /// guard's flag lives to the address, and spill code cannot fill a value
    /// read while it does.
    fn tmu_data(&mut self, data: &[Src]) -> Result<(), Refusal> {
        for &word in data {
            self.emit(MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Magic(Magic::Tmud)),
                Some(word),
                None,
            ))?;
        }
        Ok(())
    }

    /// One TMU access of `address`, its data written already, sent to the
    /// discard region by the lanes flag A does not hold where `guard` says
    /// so; `cfg` its configuration; `dst` the word it returns, if any.
    fn access(
        &mut self,
        (base, byte): (Src, Src),
        cfg: u32,
        guard: bool,
        dst: Option<u32>,
    ) -> Result<(), Refusal> {
        let issued = if guard && dst.is_some() {
            let t = self.temp()?;
            self.emit(MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Temp(t)),
                Some(Src::Imm(imm(0)?)),
                None,
            ))?;
            let mut set = MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Temp(t)),
                Some(Src::Imm(imm(1)?)),
                None,
            );
            set.cond = Cond::IfA;
            self.emit(set)?;
            Some(t)
        } else {
            None
        };
        let magic = if cfg == REGULAR {
            Magic::Tmua
        } else {
            Magic::Tmuau
        };
        // Every lane issues the access, so none reads back what the TMU last
        // held for another.
        let mut addr = if guard {
            let sum = self.add(AddOp::Add, base, byte)?;
            let Src::Loc(Loc::Temp(at)) = sum else {
                return Err(Refusal::Malformed);
            };
            let discard = self.uniform(Uniform::Discard)?;
            let mut away = MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Temp(at)),
                Some(discard),
                None,
            );
            away.cond = Cond::IfNa;
            self.emit(away)?;
            MInst::alu(
                Op::Mul(MulOp::Mov),
                Some(Loc::Magic(magic)),
                Some(sum),
                None,
            )
        } else {
            MInst::alu(
                Op::Add(AddOp::Add),
                Some(Loc::Magic(magic)),
                Some(base),
                Some(byte),
            )
        };
        if cfg != REGULAR {
            addr.uniform = Some(Uniform::Constant(cfg));
        }
        self.emit(addr)?;
        self.pending.ops += 1;
        match dst {
            Some(dst) => push(&mut self.pending.loads, Load { dst, issued })?,
            None => self.pending.writes = true,
        }
        Ok(())
    }

    /// The pointer `reg`'s element and offset.
    fn pointer(&mut self, reg: Reg) -> Result<(Src, Src), Refusal> {
        Ok((self.src(reg, 0)?, self.src(reg, 1)?))
    }

    /// The constant word `word` of `reg`, where it is a constant.
    fn constant(&self, reg: Reg, word: u32) -> Option<u32> {
        reg.is_constant()
            .then(|| {
                self.shader
                    .constants
                    .get((reg.slot() + word) as usize)
                    .copied()
            })
            .flatten()
    }

    /// `offset + by`, past its object where it was already, or where the
    /// sum leaves what a pointer holds.
    fn advance(&mut self, offset: Src, by: Src) -> Result<Src, Refusal> {
        let sum = self.temp()?;
        let mut add = MInst::alu(
            Op::Add(AddOp::Add),
            Some(Loc::Temp(sum)),
            Some(offset),
            Some(by),
        );
        add.push = Push::C;
        self.emit(add)?;
        let inv = self.konst(INVALID)?;
        let sum_src = Src::Loc(Loc::Temp(sum));
        let mut not_inv = MInst::alu(
            Op::Add(AddOp::Xor),
            Some(Loc::Magic(Magic::Nop)),
            Some(sum_src),
            Some(inv),
        );
        not_inv.update = Update::NorZ;
        self.emit(not_inv)?;
        let mut was = MInst::alu(
            Op::Add(AddOp::Xor),
            Some(Loc::Magic(Magic::Nop)),
            Some(offset),
            Some(inv),
        );
        was.update = Update::AndNz;
        self.emit(was)?;
        self.pick(sum_src, inv)
    }

    pub(super) fn chain(&mut self, dst: Reg, base: Reg, steps: (u32, u32)) -> Result<(), Refusal> {
        let shader = self.shader;
        let steps = shader
            .steps
            .get(steps.0 as usize..steps.1 as usize)
            .ok_or(Refusal::Malformed)?;
        // A pointer walked from a word a queued load brings waits for it.
        let mut reads = alloc::vec![self.src(base, 0)?, self.src(base, 1)?];
        for step in steps {
            if let Step::Index { index, .. } | Step::Element { index, .. } = *step {
                reads.push(self.src(index, 0)?);
            }
        }
        self.room(0, &reads)?;
        let (mut element, mut offset) = self.pointer(base)?;
        for step in steps {
            match *step {
                Step::Bytes(bytes) => {
                    let b = self.konst(bytes)?;
                    offset = self.advance(offset, b)?;
                }
                Step::Element { index, num } => {
                    if num.words() != 1 {
                        return Err(Refusal::Unsupported(Unsupported::Wide));
                    }
                    element = self.src(index, 0)?;
                }
                Step::Index {
                    index,
                    num,
                    stride,
                    length,
                } => {
                    if num.words() != 1 {
                        return Err(Refusal::Unsupported(Unsupported::Wide));
                    }
                    let value = self.src(index, 0)?;
                    let s = self.konst(stride)?;
                    offset = match length {
                        Some(length) => {
                            // Within a level the product is the level's bytes
                            // at most, so the word holds it.
                            let product = self.imul(value, s)?;
                            let moved = self.advance(offset, product)?;
                            let l = self.konst(length)?;
                            let mut inside = MInst::alu(
                                Op::Add(AddOp::Sub),
                                Some(Loc::Magic(Magic::Nop)),
                                Some(value),
                                Some(l),
                            );
                            inside.push = Push::C;
                            self.emit(inside)?;
                            let inv = self.konst(INVALID)?;
                            self.pick(moved, inv)?
                        }
                        None => self.advance_wide(offset, value, stride)?,
                    };
                }
            }
        }
        let (d0, d1) = (Self::dst(dst, 0)?, Self::dst(dst, 1)?);
        self.mov(d0, element, false)?;
        self.mov(d1, offset, false)
    }

    /// `offset + value * stride` for a signed index and an unsigned stride,
    /// in 64 bits: past its object for a sum below zero or past a pointer.
    fn advance_wide(&mut self, offset: Src, value: Src, stride: u32) -> Result<Src, Refusal> {
        let s = self.konst(stride)?;
        let (lo, hi) = self.umul_wide(value, s)?;
        let thirty_one = self.konst(31)?;
        let negative = self.add(AddOp::Asr, value, thirty_one)?;
        let correction = self.add(AddOp::And, negative, s)?;
        let hi = self.add(AddOp::Sub, hi, correction)?;
        let sum = self.temp()?;
        let mut add = MInst::alu(
            Op::Add(AddOp::Add),
            Some(Loc::Temp(sum)),
            Some(offset),
            Some(lo),
        );
        add.push = Push::C;
        self.emit(add)?;
        let carry = self.pick(Src::Imm(imm(1)?), Src::Imm(imm(0)?))?;
        let hi = self.add(AddOp::Add, hi, carry)?;
        let inv = self.konst(INVALID)?;
        let sum_src = Src::Loc(Loc::Temp(sum));
        self.zero_test(hi)?;
        let mut not_inv = MInst::alu(
            Op::Add(AddOp::Xor),
            Some(Loc::Magic(Magic::Nop)),
            Some(sum_src),
            Some(inv),
        );
        not_inv.update = Update::AndNz;
        self.emit(not_inv)?;
        let mut was = MInst::alu(
            Op::Add(AddOp::Xor),
            Some(Loc::Magic(Magic::Nop)),
            Some(offset),
            Some(inv),
        );
        was.update = Update::AndNz;
        self.emit(was)?;
        self.pick(sum_src, inv)
    }

    /// The address and range of the descriptor `element` names of binding
    /// `binding`: chosen lane by lane where the element varies.
    fn descriptor(
        &mut self,
        binding: u32,
        element: Src,
        known: Option<u32>,
    ) -> Result<(Src, Src), Refusal> {
        let count = self
            .shader
            .bindings
            .get(binding as usize)
            .ok_or(Refusal::Malformed)?
            .count;
        let known = known.or(if count == 1 && element == Src::Imm(imm(0)?) {
            Some(0)
        } else {
            None
        });
        if let Some(e) = known {
            if e < count {
                let a = self.uniform(Uniform::Address {
                    binding,
                    element: e,
                })?;
                let r = self.uniform(Uniform::Range {
                    binding,
                    element: e,
                })?;
                return Ok((a, r));
            }
            let zero = Src::Imm(imm(0)?);
            return Ok((zero, zero));
        }
        if count > MAX_LADDER {
            return Err(Refusal::Budget);
        }
        // An element past the binding reaches nothing: a range of zero.
        let mut address = Src::Imm(imm(0)?);
        let mut range = Src::Imm(imm(0)?);
        for e in 0..count {
            let a = self.uniform(Uniform::Address {
                binding,
                element: e,
            })?;
            let r = self.uniform(Uniform::Range {
                binding,
                element: e,
            })?;
            let k = self.konst(e)?;
            let mut test = MInst::alu(
                Op::Add(AddOp::Xor),
                Some(Loc::Magic(Magic::Nop)),
                Some(element),
                Some(k),
            );
            test.push = Push::Z;
            self.emit(test)?;
            address = self.pick(a, address)?;
            range = self.pick(r, range)?;
        }
        Ok((address, range))
    }

    /// The base address and range of `space` for each lane, given the
    /// pointer's element and, where the pointer is constant, its value.
    fn base(
        &mut self,
        space: Space,
        element: Src,
        known: Option<u32>,
    ) -> Result<(Src, Src), Refusal> {
        match space {
            Space::Binding(binding) => self.descriptor(binding, element, known),
            Space::Push => Ok((
                self.uniform(Uniform::PushAddress)?,
                self.uniform(Uniform::PushRange)?,
            )),
            Space::Workgroup { first, words } => {
                let base = self.workgroup_base()?;
                let at = self.konst(first * 4)?;
                let base = self.add(AddOp::Add, base, at)?;
                Ok((base, self.konst(words * 4)?))
            }
        }
    }

    /// Flag A set where a scalar of four bytes at byte `scalar` past
    /// `offset` lies within `range` bytes, aligned, and the lane is active;
    /// the scalar's byte returned.
    fn within(&mut self, offset: Src, scalar: u32, range: Src) -> Result<Src, Refusal> {
        let byte = self.temp()?;
        let s = self.konst(scalar)?;
        let mut add = MInst::alu(
            Op::Add(AddOp::Add),
            Some(Loc::Temp(byte)),
            Some(offset),
            Some(s),
        );
        add.push = Push::C;
        self.emit(add)?;
        let byte_src = Src::Loc(Loc::Temp(byte));
        // The scalar's starts within the range: max(range, 3) - 3, none
        // below a word.
        let three = Src::Imm(imm(3)?);
        let floor = self.add(AddOp::UMax, range, three)?;
        let starts = self.add(AddOp::Sub, floor, three)?;
        let mut inside = MInst::alu(
            Op::Add(AddOp::Sub),
            Some(Loc::Magic(Magic::Nop)),
            Some(byte_src),
            Some(starts),
        );
        inside.update = Update::NorNc;
        self.emit(inside)?;
        let mut aligned = MInst::alu(
            Op::Add(AddOp::And),
            Some(Loc::Magic(Magic::Nop)),
            Some(byte_src),
            Some(three),
        );
        aligned.update = Update::AndZ;
        self.emit(aligned)?;
        self.and_active()?;
        Ok(byte_src)
    }

    /// A scalar of a buffer, the push constants' copy or workgroup memory
    /// loaded into `dst`.
    fn load_scalar(
        &mut self,
        space: Space,
        (element, known): (Src, Option<u32>),
        offset: Src,
        scalar: u32,
        dst: u32,
    ) -> Result<(), Refusal> {
        self.room(1, &[element, offset])?;
        let (base, range) = self.base(space, element, known)?;
        let byte = self.within(offset, scalar, range)?;
        self.access((base, byte), REGULAR, true, Some(dst))
    }

    /// `value` stored as a scalar.
    fn store_scalar(
        &mut self,
        space: Space,
        (element, known): (Src, Option<u32>),
        offset: Src,
        scalar: u32,
        value: Src,
    ) -> Result<(), Refusal> {
        self.room(0, &[element, offset, value])?;
        self.tmu_data(&[value])?;
        let (base, range) = self.base(space, element, known)?;
        let byte = self.within(offset, scalar, range)?;
        self.access((base, byte), REGULAR, true, None)
    }

    /// Each lane's scratch slot `slot`.
    fn slot_address(&mut self, slot: Src) -> Result<Src, Refusal> {
        let base = self.scratch_base()?;
        let six = self.konst(6)?;
        let bytes = self.add(AddOp::Shl, slot, six)?;
        self.add(AddOp::Add, base, bytes)
    }

    /// The scratch slot of a held word `first + offset / 4 + k`.
    fn held_slot(&mut self, first_slot: u32, offset: Src, k: u32) -> Result<Src, Refusal> {
        let two = Src::Imm(imm(2)?);
        let index = self.add(AddOp::Shr, offset, two)?;
        let at = self.konst(first_slot + k)?;
        self.add(AddOp::Add, index, at)
    }

    /// Flag A set where an access of `n` words at byte `offset` lies within a
    /// held variable of `words` words, aligned, and the lane is active.
    fn held_valid(&mut self, offset: Src, words: u32, n: u32) -> Result<(), Refusal> {
        let room = words.checked_sub(n);
        let limit = match room {
            Some(room) => room * 4 + 1,
            None => 0,
        };
        let l = self.konst(limit)?;
        let mut inside = MInst::alu(
            Op::Add(AddOp::Sub),
            Some(Loc::Magic(Magic::Nop)),
            Some(offset),
            Some(l),
        );
        inside.push = Push::C;
        self.emit(inside)?;
        let three = Src::Imm(imm(3)?);
        let mut aligned = MInst::alu(
            Op::Add(AddOp::And),
            Some(Loc::Magic(Magic::Nop)),
            Some(offset),
            Some(three),
        );
        aligned.update = Update::AndZ;
        self.emit(aligned)?;
        self.and_active()
    }

    /// The private or shared word a constant pointer reaches: its temporary,
    /// or `None` past the variable.
    fn held_word(&self, root: Root, offset: u32, k: u32, n: u32) -> Result<Option<Held>, Refusal> {
        let (first, words, shared) = match root {
            Root::Private { first, words } => (first, words, false),
            Root::Shared { first, words } => (first, words, true),
            _ => return Err(Refusal::Malformed),
        };
        if offset == INVALID || !offset.is_multiple_of(4) || offset / 4 + n > words {
            return Ok(None);
        }
        let at = (first + offset / 4 + k) as usize;
        if shared {
            return self
                .shared
                .get(at)
                .map(|&t| Some(Held::Temp(t)))
                .ok_or(Refusal::Malformed);
        }
        self.private
            .get(at)
            .copied()
            .map(Some)
            .ok_or(Refusal::Malformed)
    }

    pub(super) fn load(
        &mut self,
        dst: Reg,
        root: Root,
        ptr: Reg,
        plan: u32,
    ) -> Result<(), Refusal> {
        let plan = self
            .shader
            .plans
            .get(plan as usize)
            .ok_or(Refusal::Malformed)?
            .clone();
        match root {
            Root::Private { .. } | Root::Shared { .. } => {
                self.load_held(dst, root, ptr, plan.words())
            }
            Root::Workgroup { first, words } => {
                let n = plan.words();
                let (_, offset) = self.pointer(ptr)?;
                for k in 0..n {
                    let d = Self::dst(dst, k)?;
                    let Loc::Temp(t) = d else {
                        return Err(Refusal::Malformed);
                    };
                    self.room(1, &[offset])?;
                    let base = self.workgroup_base()?;
                    let at = self.konst(first * 4 + k * 4)?;
                    let base = self.add(AddOp::Add, base, at)?;
                    self.held_valid(offset, words, n)?;
                    self.access((base, offset), REGULAR, true, Some(t))?;
                }
                Ok(())
            }
            Root::Binding(binding) => self.load_scalars(dst, Space::Binding(binding), ptr, &plan),
            Root::PushConstants => {
                if let (Some(_), Some(offset)) = (self.constant(ptr, 0), self.constant(ptr, 1)) {
                    return self.load_push_constant(dst, offset, &plan);
                }
                self.load_scalars(dst, Space::Push, ptr, &plan)
            }
        }
    }

    /// Each scalar of `plan` loaded from `space`.
    fn load_scalars(
        &mut self,
        dst: Reg,
        space: Space,
        ptr: Reg,
        plan: &Plan,
    ) -> Result<(), Refusal> {
        let known = self.constant(ptr, 0);
        let (element, offset) = self.pointer(ptr)?;
        for (word, byte) in self.scalars(plan)? {
            let d = Self::dst(dst, word)?;
            let Loc::Temp(t) = d else {
                return Err(Refusal::Malformed);
            };
            self.load_scalar(space, (element, known), offset, byte, t)?;
        }
        Ok(())
    }

    /// The word and byte of each 32-bit scalar `plan` moves.
    fn scalars(&self, plan: &Plan) -> Result<Vec<(u32, u32)>, Refusal> {
        let mut out = Vec::new();
        match *plan {
            Plan::Words(n) => {
                for k in 0..n {
                    push(&mut out, (k, k * 4))?;
                }
            }
            Plan::Scalars(first, last) => {
                let laid = self
                    .shader
                    .scalars
                    .get(first as usize..last as usize)
                    .ok_or(Refusal::Malformed)?;
                for scalar in laid {
                    match scalar.bits {
                        32 => push(&mut out, (scalar.word, scalar.byte))?,
                        64 => return Err(Refusal::Unsupported(Unsupported::Wide)),
                        _ => return Err(Refusal::Unsupported(Unsupported::Half)),
                    }
                }
            }
        }
        Ok(out)
    }

    /// Push constants at a constant offset: each scalar a uniform, which the
    /// driver gives as zero past what the dispatch gave.
    fn load_push_constant(&mut self, dst: Reg, offset: u32, plan: &Plan) -> Result<(), Refusal> {
        for (word, byte) in self.scalars(plan)? {
            let d = Self::dst(dst, word)?;
            let value = match offset.checked_add(byte) {
                Some(at) if offset != INVALID => self.uniform(Uniform::Push(at))?,
                _ => Src::Imm(imm(0)?),
            };
            self.mov(d, value, false)?;
        }
        Ok(())
    }

    /// A load of `n` words of a private or shared variable.
    fn load_held(&mut self, dst: Reg, root: Root, ptr: Reg, n: u32) -> Result<(), Refusal> {
        if let (Some(_), Some(offset)) = (self.constant(ptr, 0), self.constant(ptr, 1)) {
            for k in 0..n {
                let d = Self::dst(dst, k)?;
                match self.held_word(root, offset, k, n)? {
                    Some(Held::Temp(t)) => self.mov(d, Src::Loc(Loc::Temp(t)), false)?,
                    Some(Held::Scratch(slot)) => {
                        let Loc::Temp(t) = d else {
                            return Err(Refusal::Malformed);
                        };
                        let s = self.konst(slot)?;
                        self.room(1, &[])?;
                        let address = self.slot_address(s)?;
                        self.access((address, Src::Imm(imm(0)?)), REGULAR, false, Some(t))?;
                    }
                    None => self.mov(d, Src::Imm(imm(0)?), false)?,
                }
            }
            return Ok(());
        }
        let (_, offset) = self.pointer(ptr)?;
        match root {
            Root::Private { first, words } => {
                let Some(Held::Scratch(first_slot)) = self.private.get(first as usize).copied()
                else {
                    return Err(Refusal::Malformed);
                };
                for k in 0..n {
                    let d = Self::dst(dst, k)?;
                    let Loc::Temp(t) = d else {
                        return Err(Refusal::Malformed);
                    };
                    self.room(1, &[offset])?;
                    let slot = self.held_slot(first_slot, offset, k)?;
                    let address = self.slot_address(slot)?;
                    self.held_valid(offset, words, n)?;
                    self.access((address, Src::Imm(imm(0)?)), REGULAR, true, Some(t))?;
                }
                Ok(())
            }
            Root::Shared { first, words } => {
                // Words the lanes share: chosen lane by lane.
                for k in 0..n {
                    let mut acc = Src::Imm(imm(0)?);
                    for start in 0..=words.saturating_sub(n) {
                        let at = self.konst(start * 4)?;
                        let mut test = MInst::alu(
                            Op::Add(AddOp::Xor),
                            Some(Loc::Magic(Magic::Nop)),
                            Some(offset),
                            Some(at),
                        );
                        test.push = Push::Z;
                        self.emit(test)?;
                        let t = *self
                            .shared
                            .get((first + start + k) as usize)
                            .ok_or(Refusal::Malformed)?;
                        acc = self.pick(Src::Loc(Loc::Temp(t)), acc)?;
                    }
                    let d = Self::dst(dst, k)?;
                    self.mov(d, acc, false)?;
                }
                Ok(())
            }
            _ => Err(Refusal::Malformed),
        }
    }

    pub(super) fn store(
        &mut self,
        src: Reg,
        root: Root,
        ptr: Reg,
        plan: u32,
    ) -> Result<(), Refusal> {
        let plan = self
            .shader
            .plans
            .get(plan as usize)
            .ok_or(Refusal::Malformed)?
            .clone();
        match root {
            Root::Private { .. } | Root::Shared { .. } => {
                self.store_held(src, root, ptr, plan.words())
            }
            Root::Workgroup { first, words } => {
                let n = plan.words();
                let (_, offset) = self.pointer(ptr)?;
                for k in 0..n {
                    let value = self.src(src, k)?;
                    self.room(0, &[offset, value])?;
                    self.tmu_data(&[value])?;
                    let base = self.workgroup_base()?;
                    let at = self.konst(first * 4 + k * 4)?;
                    let base = self.add(AddOp::Add, base, at)?;
                    self.held_valid(offset, words, n)?;
                    self.access((base, offset), REGULAR, true, None)?;
                }
                Ok(())
            }
            Root::Binding(binding) => {
                let known = self.constant(ptr, 0);
                let (element, offset) = self.pointer(ptr)?;
                for (word, byte) in self.scalars(&plan)? {
                    let value = self.src(src, word)?;
                    self.store_scalar(
                        Space::Binding(binding),
                        (element, known),
                        offset,
                        byte,
                        value,
                    )?;
                }
                Ok(())
            }
            // The push constants are read-only: a store to them writes nothing.
            Root::PushConstants => Ok(()),
        }
    }

    /// A store of `n` words to a private or shared variable.
    fn store_held(&mut self, src: Reg, root: Root, ptr: Reg, n: u32) -> Result<(), Refusal> {
        if let (Some(_), Some(offset)) = (self.constant(ptr, 0), self.constant(ptr, 1)) {
            for k in 0..n {
                let value = self.src(src, k)?;
                match self.held_word(root, offset, k, n)? {
                    Some(Held::Temp(t)) => self.mov(Loc::Temp(t), value, true)?,
                    Some(Held::Scratch(slot)) => {
                        self.room(0, &[value])?;
                        self.tmu_data(&[value])?;
                        let s = self.konst(slot)?;
                        let address = self.slot_address(s)?;
                        self.flag_a = FlagA::Unknown;
                        self.activity()?;
                        let guard = self.divergent;
                        self.access((address, Src::Imm(imm(0)?)), REGULAR, guard, None)?;
                    }
                    None => {}
                }
            }
            return Ok(());
        }
        let (_, offset) = self.pointer(ptr)?;
        match root {
            Root::Private { first, words } => {
                let Some(Held::Scratch(first_slot)) = self.private.get(first as usize).copied()
                else {
                    return Err(Refusal::Malformed);
                };
                for k in 0..n {
                    let value = self.src(src, k)?;
                    self.room(0, &[offset, value])?;
                    self.tmu_data(&[value])?;
                    let slot = self.held_slot(first_slot, offset, k)?;
                    let address = self.slot_address(slot)?;
                    self.held_valid(offset, words, n)?;
                    self.access((address, Src::Imm(imm(0)?)), REGULAR, true, None)?;
                }
                Ok(())
            }
            Root::Shared { first, words } => {
                for k in 0..n {
                    let value = self.src(src, k)?;
                    for start in 0..=words.saturating_sub(n) {
                        let at = self.konst(start * 4)?;
                        let mut test = MInst::alu(
                            Op::Add(AddOp::Xor),
                            Some(Loc::Magic(Magic::Nop)),
                            Some(offset),
                            Some(at),
                        );
                        test.push = Push::Z;
                        self.emit(test)?;
                        self.and_active()?;
                        let t = *self
                            .shared
                            .get((first + start + k) as usize)
                            .ok_or(Refusal::Malformed)?;
                        let mut write =
                            MInst::alu(Op::Mul(MulOp::Mov), Some(Loc::Temp(t)), Some(value), None);
                        write.cond = Cond::IfA;
                        self.emit(write)?;
                    }
                }
                Ok(())
            }
            _ => Err(Refusal::Malformed),
        }
    }

    pub(super) fn array_length(
        &mut self,
        dst: Reg,
        root: Root,
        ptr: Reg,
        offset: u32,
        stride: u32,
    ) -> Result<(), Refusal> {
        let Root::Binding(binding) = root else {
            return Err(Refusal::Malformed);
        };
        let d = Self::dst(dst, 0)?;
        if stride == 0 {
            return self.mov(d, Src::Imm(imm(0)?), false);
        }
        let known = self.constant(ptr, 0);
        let (element, start) = self.pointer(ptr)?;
        let (_, range) = self.descriptor(binding, element, known)?;
        let o = self.konst(offset)?;
        let from = self.add(AddOp::Add, start, o)?;
        // range - from, saturating: max(range, from) - from.
        let top = self.add(AddOp::UMax, range, from)?;
        let rest = self.add(AddOp::Sub, top, from)?;
        let (count, _) = self.udivmod_by(rest, stride)?;
        let inv = self.konst(INVALID)?;
        let mut test = MInst::alu(
            Op::Add(AddOp::Xor),
            Some(Loc::Magic(Magic::Nop)),
            Some(start),
            Some(inv),
        );
        test.push = Push::Z;
        self.emit(test)?;
        let r = self.pick(Src::Imm(imm(0)?), count)?;
        self.mov(d, r, false)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the IR instruction's own operands"
    )]
    pub(super) fn atomic(
        &mut self,
        op: Atomic,
        order: Order,
        root: Root,
        ptr: Reg,
        dst: Reg,
        a: Reg,
        b: Reg,
    ) -> Result<(), Refusal> {
        let space = match root {
            Root::Binding(binding) => Space::Binding(binding),
            Root::Workgroup { first, words } => Space::Workgroup { first, words },
            _ => return Err(Refusal::Malformed),
        };
        if matches!(
            order,
            Order::Release | Order::AcquireRelease | Order::SeqCst
        ) {
            self.pending.writes = true;
            self.flush()?;
        }
        let known = self.constant(ptr, 0);
        let (element, offset) = self.pointer(ptr)?;
        match op {
            Atomic::Load => {
                let d = Self::dst(dst, 0)?;
                let Loc::Temp(t) = d else {
                    return Err(Refusal::Malformed);
                };
                self.atomic_load(space, (element, known), offset, t)?;
            }
            Atomic::Store => {
                let value = self.src(a, 0)?;
                self.atomic_store(space, (element, known), offset, value)?;
            }
            _ => {
                let value = self.src(a, 0)?;
                let (code, data): (u32, Vec<Src>) = match op {
                    Atomic::Exchange => (2, alloc::vec![value]),
                    Atomic::CompareExchange => {
                        let comparand = self.src(b, 0)?;
                        (3, alloc::vec![comparand, value])
                    }
                    Atomic::Increment => (0, alloc::vec![Src::Imm(imm(1)?)]),
                    Atomic::Decrement => (0, alloc::vec![Src::Imm(imm(-1)?)]),
                    Atomic::Add => (0, alloc::vec![value]),
                    Atomic::Sub => {
                        let negated = self.add1(AddOp::Neg, value)?;
                        (0, alloc::vec![negated])
                    }
                    Atomic::SMin => (6, alloc::vec![value]),
                    Atomic::UMin => (4, alloc::vec![value]),
                    Atomic::SMax => (7, alloc::vec![value]),
                    Atomic::UMax => (5, alloc::vec![value]),
                    Atomic::And => (8, alloc::vec![value]),
                    Atomic::Or => (9, alloc::vec![value]),
                    Atomic::Xor => (10, alloc::vec![value]),
                    Atomic::Load | Atomic::Store => return Err(Refusal::Malformed),
                };
                let d = Self::dst(dst, 0)?;
                let Loc::Temp(t) = d else {
                    return Err(Refusal::Malformed);
                };
                let mut reads = data.clone();
                reads.push(element);
                reads.push(offset);
                self.room(1, &reads)?;
                self.tmu_data(&data)?;
                let (base, range) = self.base(space, element, known)?;
                let byte = self.within_space(space, offset, range)?;
                self.access(
                    (base, byte),
                    config(code, op == Atomic::CompareExchange),
                    true,
                    Some(t),
                )?;
            }
        }
        if matches!(
            order,
            Order::Acquire | Order::AcquireRelease | Order::SeqCst
        ) {
            self.flush()?;
        }
        Ok(())
    }

    /// Flag A set where a word at `offset` of `space` lies within it; the
    /// byte returned.
    fn within_space(&mut self, space: Space, offset: Src, range: Src) -> Result<Src, Refusal> {
        match space {
            Space::Workgroup { words, .. } => {
                self.held_valid(offset, words, 1)?;
                Ok(offset)
            }
            _ => self.within(offset, 0, range),
        }
    }

    fn atomic_load(
        &mut self,
        space: Space,
        (element, known): (Src, Option<u32>),
        offset: Src,
        dst: u32,
    ) -> Result<(), Refusal> {
        self.room(1, &[element, offset])?;
        let (base, range) = self.base(space, element, known)?;
        let byte = self.within_space(space, offset, range)?;
        self.access((base, byte), REGULAR, true, Some(dst))
    }

    fn atomic_store(
        &mut self,
        space: Space,
        (element, known): (Src, Option<u32>),
        offset: Src,
        value: Src,
    ) -> Result<(), Refusal> {
        self.room(0, &[element, offset, value])?;
        self.tmu_data(&[value])?;
        let (base, range) = self.base(space, element, known)?;
        let byte = self.within_space(space, offset, range)?;
        self.access((base, byte), REGULAR, true, None)
    }

    pub(super) fn fence(&mut self, order: Order) -> Result<(), Refusal> {
        if order == Order::Relaxed {
            return Ok(());
        }
        self.pending.writes = true;
        self.flush()
    }

    /// A barrier across the workgroup's lanes: every access drained, then
    /// the barrier's request, which blocks at the thread switch after it.
    pub(super) fn barrier(&mut self) -> Result<(), Refusal> {
        self.pending.writes = true;
        self.flush()?;
        self.emit(MInst::alu(
            Op::Add(AddOp::BarrierId),
            Some(Loc::Magic(Magic::Syncb)),
            None,
            None,
        ))?;
        self.emit(MInst::signal(Sig::Thrsw, None))
    }

    /// The local invocation index: the payload's top bits.
    fn local_index(&mut self) -> Result<Src, Refusal> {
        let shift = 32 - self.index_bits();
        let s = self.konst(shift)?;
        let p = Src::Loc(Loc::Temp(self.payload[1]));
        self.add(AddOp::Shr, p, s)
    }

    /// The bits the payload gives the local invocation index.
    fn index_bits(&self) -> u32 {
        self.invocations
            .max(64)
            .next_power_of_two()
            .trailing_zeros()
    }

    /// Each lane's workgroup memory: the batch's first workgroup slot, past
    /// the workgroups before the lane's own in the batch.
    fn workgroup_base(&mut self) -> Result<Src, Refusal> {
        let sixteen = self.konst(16)?;
        let p = Src::Loc(Loc::Temp(self.payload[1]));
        let shifted = self.add(AddOp::Shr, p, sixteen)?;
        let mask = self.konst((1u32 << (16 - self.index_bits())) - 1)?;
        let in_batch = self.add(AddOp::And, shifted, mask)?;
        let bytes = self.konst(self.shader.workgroup_words * 4)?;
        let offset = self.imul(in_batch, bytes)?;
        let base = self.uniform(Uniform::WorkgroupMemory)?;
        self.add(AddOp::Add, base, offset)
    }

    /// Each lane's scratch: its thread's, then its lane's word in a slot.
    fn scratch_base(&mut self) -> Result<Src, Refusal> {
        let base = self.uniform(Uniform::Scratch)?;
        let stride = self.uniform(Uniform::ScratchStride)?;
        let tidx = self.temp()?;
        self.emit(MInst::alu(
            Op::Add(AddOp::Tidx),
            Some(Loc::Temp(tidx)),
            None,
            None,
        ))?;
        let thread = self.imul(Src::Loc(Loc::Temp(tidx)), stride)?;
        let eidx = self.temp()?;
        self.emit(MInst::alu(
            Op::Add(AddOp::Eidx),
            Some(Loc::Temp(eidx)),
            None,
            None,
        ))?;
        let two = Src::Imm(imm(2)?);
        let lane = self.add(AddOp::Shl, Src::Loc(Loc::Temp(eidx)), two)?;
        let base = self.add(AddOp::Add, base, thread)?;
        self.add(AddOp::Add, base, lane)
    }

    /// Every private word held in scratch zeroed.
    pub(super) fn zero_scratch(&mut self) -> Result<(), Refusal> {
        for slot in 0..self.scratch_slots {
            self.room(0, &[])?;
            self.tmu_data(&[Src::Imm(imm(0)?)])?;
            let s = self.konst(slot)?;
            let address = self.slot_address(s)?;
            self.access((address, Src::Imm(imm(0)?)), REGULAR, false, None)?;
        }
        Ok(())
    }

    /// The workgroup's memory zeroed by its invocations, a word apiece in
    /// turn, then a barrier so none reads before all have written.
    pub(super) fn zero_workgroup(&mut self) -> Result<(), Refusal> {
        let words = self.shader.workgroup_words;
        if words == 0 {
            return Ok(());
        }
        let size = self.invocations;
        let index = self.local_index()?;
        let base = self.workgroup_base()?;
        let two = Src::Imm(imm(2)?);
        for round in 0..words.div_ceil(size) {
            self.room(0, &[])?;
            self.tmu_data(&[Src::Imm(imm(0)?)])?;
            let step = self.konst(round * size)?;
            let w = self.add(AddOp::Add, index, step)?;
            let limit = self.konst(words)?;
            let mut inside = MInst::alu(
                Op::Add(AddOp::Sub),
                Some(Loc::Magic(Magic::Nop)),
                Some(w),
                Some(limit),
            );
            inside.push = Push::C;
            self.emit(inside)?;
            let bytes = self.add(AddOp::Shl, w, two)?;
            self.access((base, bytes), REGULAR, true, None)?;
        }
        self.barrier()
    }

    /// Each built-in the shader is given, written where it is held.
    #[expect(clippy::too_many_lines, reason = "one arm per built-in")]
    pub(super) fn give_builtins(&mut self) -> Result<(), Refusal> {
        use tairix_shaderir::ir::Builtin;
        for given in self.shader.given.clone() {
            let [sx, sy, sz] = self.shader.workgroup_size;
            let mut values: Vec<Src> = Vec::new();
            match given.which {
                Builtin::LocalInvocationIndex => push(&mut values, self.local_index()?)?,
                Builtin::LocalInvocationId | Builtin::GlobalInvocationId => {
                    let index = self.local_index()?;
                    let (y_and_z, x) = self.udivmod_by(index, sx)?;
                    let (z, y) = self.udivmod_by(y_and_z, sy)?;
                    let local = [x, y, z];
                    if given.which == Builtin::LocalInvocationId {
                        for v in local {
                            push(&mut values, v)?;
                        }
                    } else {
                        let ids = self.workgroup_ids()?;
                        for ((id, size), l) in ids.into_iter().zip([sx, sy, sz]).zip(local) {
                            let s = self.konst(size)?;
                            let scaled = self.imul(id, s)?;
                            push(&mut values, self.add(AddOp::Add, scaled, l)?)?;
                        }
                    }
                }
                Builtin::WorkgroupId => {
                    for v in self.workgroup_ids()? {
                        push(&mut values, v)?;
                    }
                }
                Builtin::NumWorkgroups => {
                    for axis in [Axis::X, Axis::Y, Axis::Z] {
                        push(&mut values, self.uniform(Uniform::Workgroups(axis))?)?;
                    }
                }
                Builtin::WorkgroupSize => {
                    for size in [sx, sy, sz] {
                        push(&mut values, self.konst(size)?)?;
                    }
                }
                Builtin::SubgroupSize => push(&mut values, self.konst(LANES)?)?,
                Builtin::NumSubgroups => {
                    push(&mut values, self.konst(self.invocations.div_ceil(LANES))?)?;
                }
                Builtin::SubgroupId => {
                    let index = self.local_index()?;
                    let four = Src::Imm(imm(4)?);
                    push(&mut values, self.add(AddOp::Shr, index, four)?)?;
                }
                Builtin::SubgroupLocalInvocationId => {
                    let t = self.temp()?;
                    self.emit(MInst::alu(
                        Op::Add(AddOp::Eidx),
                        Some(Loc::Temp(t)),
                        None,
                        None,
                    ))?;
                    push(&mut values, Src::Loc(Loc::Temp(t)))?;
                }
                Builtin::SubgroupEqMask
                | Builtin::SubgroupGeMask
                | Builtin::SubgroupGtMask
                | Builtin::SubgroupLeMask
                | Builtin::SubgroupLtMask => {
                    let eidx = self.temp()?;
                    self.emit(MInst::alu(
                        Op::Add(AddOp::Eidx),
                        Some(Loc::Temp(eidx)),
                        None,
                        None,
                    ))?;
                    let e = Src::Loc(Loc::Temp(eidx));
                    let one = Src::Imm(imm(1)?);
                    let bit = self.add(AddOp::Shl, one, e)?;
                    let below = self.add(AddOp::Sub, bit, one)?;
                    let lanes = self.konst(0xffff)?;
                    let mask = match given.which {
                        Builtin::SubgroupEqMask => bit,
                        Builtin::SubgroupLtMask => below,
                        Builtin::SubgroupLeMask => self.add(AddOp::Or, below, bit)?,
                        Builtin::SubgroupGtMask => {
                            let le = self.add(AddOp::Or, below, bit)?;
                            let not = self.add1(AddOp::Not, le)?;
                            self.add(AddOp::And, not, lanes)?
                        }
                        _ => {
                            let not = self.add1(AddOp::Not, below)?;
                            self.add(AddOp::And, not, lanes)?
                        }
                    };
                    push(&mut values, mask)?;
                    for _ in 1..4 {
                        push(&mut values, Src::Imm(imm(0)?))?;
                    }
                }
                Builtin::HelperInvocation => {
                    return Err(Refusal::Unsupported(Unsupported::Fragment))
                }
            }
            for (k, value) in (0u32..).zip(values) {
                match self.held_word(given.root, 0, k, 1)? {
                    Some(Held::Temp(t)) => self.mov(Loc::Temp(t), value, false)?,
                    Some(Held::Scratch(slot)) => {
                        self.room(0, &[value])?;
                        self.tmu_data(&[value])?;
                        let s = self.konst(slot)?;
                        let address = self.slot_address(s)?;
                        self.access((address, Src::Imm(imm(0)?)), REGULAR, false, None)?;
                    }
                    None => return Err(Refusal::Malformed),
                }
            }
        }
        Ok(())
    }

    /// The lane's workgroup's id along each axis, from the payload.
    fn workgroup_ids(&mut self) -> Result<[Src; 3], Refusal> {
        let low = self.konst(0xffff)?;
        let sixteen = self.konst(16)?;
        let p0 = Src::Loc(Loc::Temp(self.payload[0]));
        let p1 = Src::Loc(Loc::Temp(self.payload[1]));
        let x = self.add(AddOp::And, p0, low)?;
        let y = self.add(AddOp::Shr, p0, sixteen)?;
        let z = self.add(AddOp::And, p1, low)?;
        Ok([x, y, z])
    }
}
