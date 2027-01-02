//! Selection of memory: pointers walked, and each load, store and atomic of a
//! buffer, the push constants, workgroup memory, a lane's scratch or a
//! variable held in registers — every scalar checked against what its pointer
//! reaches, a lane past it reading zero and writing nothing.
//!
//! A buffer's words that lie in one block are one TMU access and checked as one,
//! what its end cuts told apart; one at a place known as the program is compiled
//! is checked by what writes the stream (`plans/GPU.md` GP9.13).
//!
//! Loads queue until something needs their words, the TMU's output queue would
//! overflow, or the block ends; then one thread switch covers them all and each
//! word is collected in turn, a lane that issued nothing given zero.

use alloc::vec::Vec;

use tairix_shaderir::ir::{Atomic, Order, Plan, Reg, Root, Step};

use super::mach::{Loc, MInst, Op, Sig, Src};
use super::narrow::HIGH_HALF;
use super::runs::{accesses, most_stored, parts, Access, Holds, Place, MOST_WORDS, WORD_BYTES};
use super::select::{Copied, FlagA, Runs, Sel};
use super::survey::Held;
use super::{imm, push, Refusal, Unsupported};
use crate::program::{index_bits, invocations, Axis, Uniform, LANES, SLOT_BYTES};
use crate::qpu::{AddOp, BranchCond, Cond, Magic, MulOp, Push, Update};
use crate::texture::{
    AccessType, ACCESS_BLOCK_BYTES, ACCESS_OP, ACCESS_PAST, ACCESS_PER_LANE, ACCESS_TYPE,
};

/// A pointer's offset once it is past its object.
pub(super) const INVALID: u32 = u32::MAX;

/// The most TMU accesses outstanding at once.
const MAX_OPS: u32 = 8;

/// The most descriptors of one binding a varying element is chosen among.
pub(super) const MAX_LADDER: u32 = 64;

/// The configuration word of an access of covered lanes.
fn config(op: u32, ty: AccessType) -> u32 {
    ACCESS_PAST | ACCESS_OP.put(op) | ACCESS_PER_LANE.mask() | ACCESS_TYPE.put(ty.code())
}

/// A regular access of one 32-bit word, which `tmua` implies.
const REGULAR: u32 = 0xffff_ffff;

/// The configuration of a regular access every lane that computes makes: a
/// covered lane, or where lanes read their quads' others, each of a quad.
pub(super) const fn regular(quads: bool) -> u32 {
    if quads {
        REGULAR & !ACCESS_PER_LANE.mask()
    } else {
        REGULAR
    }
}

/// `config`, a regular access's, moving what `ty` says of each lane.
const fn of_type(config: u32, ty: AccessType) -> u32 {
    config & !ACCESS_TYPE.mask() | ACCESS_TYPE.put(ty.code())
}

/// The register an access configured by `config` is issued through, and the
/// uniform configuring it where that register implies none.
pub(super) const fn issue(config: u32) -> (Magic, Option<Uniform>) {
    if config == REGULAR {
        (Magic::Tmua, None)
    } else {
        (Magic::Tmuau, Some(Uniform::Constant(config)))
    }
}

/// What a buffer's access goes through: the space, the element of it and the
/// byte there a pointer names, and what is known of each as the program is
/// compiled.
#[derive(Copy, Clone, Debug)]
struct Through {
    space: Space,
    element: Src,
    known: Option<u32>,
    offset: Src,
    place: Place,
}

/// A load issued and not yet collected: the word it brings, which lanes read it,
/// and what it is parted into.
#[derive(Copy, Clone, Debug)]
struct Load {
    dst: u32,
    reads: Reads,
    parted: Parted,
}

/// What a word loaded holds.
#[derive(Copy, Clone, Debug)]
enum Parted {
    /// One value.
    Whole,
    /// Two 16-bit scalars, each then a temporary's.
    Halves([u32; 2]),
    /// Two half floats, each then a single in a temporary where anything reads it.
    Singles([Option<u32>; 2]),
}

impl Parted {
    /// Whether `t` is either of the two.
    fn holds(self, t: u32) -> bool {
        match self {
            Self::Whole => false,
            Self::Halves(two) => two.contains(&t),
            Self::Singles(two) => two.contains(&Some(t)),
        }
    }
}

/// Which lanes read what a load brings.
#[derive(Copy, Clone, Debug)]
enum Reads {
    /// Every one.
    All,
    /// Those this temporary is set in; another reads what goes with it.
    Issued(u32, Src),
    /// Those whose buffer holds more than `past` bytes from the access's first,
    /// this temporary being how many it does; another reads nought.
    Held { held: u32, past: u32 },
}

/// The TMU's outstanding work.
#[derive(Debug, Default)]
pub(super) struct Pending {
    loads: Vec<Load>,
    ops: u32,
    writes: bool,
}

impl Pending {
    /// Whether `src` is a word a queued load has yet to bring.
    pub(super) fn brings(&self, src: Src) -> bool {
        let Src::Loc(Loc::Temp(t)) = src else {
            return false;
        };
        self.loads
            .iter()
            .any(|load| load.dst == t || load.parted.holds(t))
    }

    /// Whether `inst` reads or writes a word a queued load has yet to bring.
    /// The register is the load's only once its word is collected, so either
    /// would act on whatever the register last held.
    pub(super) fn reached_by(&self, inst: &MInst) -> bool {
        !self.loads.is_empty()
            && inst
                .reads()
                .chain(inst.dst)
                .any(|loc| self.brings(Src::Loc(loc)))
    }

    /// Whether any load waits to be collected.
    pub(super) fn has_loads(&self) -> bool {
        !self.loads.is_empty()
    }

    /// A load into `dst` queued, each lane `issued` holds zero in reading
    /// `instead`.
    pub(super) fn queue(&mut self, dst: u32, issued: Option<(u32, Src)>) -> Result<(), Refusal> {
        let reads = issued.map_or(Reads::All, |(issued, instead)| {
            Reads::Issued(issued, instead)
        });
        let load = Load {
            dst,
            reads,
            parted: Parted::Whole,
        };
        push(&mut self.loads, load)
    }

    /// A load into `dst` queued of a lookup's word of two halves, each then a single of
    /// its own.
    pub(super) fn queue_singles(
        &mut self,
        dst: u32,
        singles: [Option<u32>; 2],
    ) -> Result<(), Refusal> {
        let load = Load {
            dst,
            reads: Reads::All,
            parted: Parted::Singles(singles),
        };
        push(&mut self.loads, load)
    }

    /// One more TMU access outstanding, a store where it returns nothing.
    pub(super) fn issued(&mut self, stores: bool) {
        self.ops += 1;
        self.writes |= stores;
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
            let (instead, cond) = match load.reads {
                Reads::All => (None, Cond::Always),
                Reads::Issued(issued, instead) => {
                    self.zero_test(Src::Loc(Loc::Temp(issued)))?;
                    (Some(instead), Cond::IfA)
                }
                Reads::Held { held, past } => {
                    let past = self.konst(past)?;
                    let held = Some(Src::Loc(Loc::Temp(held)));
                    self.flags(Op::Add(AddOp::Sub), past, held, Push::C)?;
                    (Some(Src::Imm(imm(0)?)), Cond::IfNa)
                }
            };
            if let Some(instead) = instead {
                let mut replaced = MInst::alu(
                    Op::Mul(MulOp::Mov),
                    Some(Loc::Temp(load.dst)),
                    Some(instead),
                    None,
                );
                replaced.cond = cond;
                self.emit(replaced)?;
            }
            match load.parted {
                Parted::Whole => {}
                Parted::Halves(halves) => self.part_halves(load.dst, halves)?,
                Parted::Singles(singles) => self.part_singles(load.dst, singles)?,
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

    /// The queue flushed where any of `reads` is a word it has yet to bring:
    /// what an access computes on has arrived first.
    pub(super) fn collect(&mut self, reads: &[Src]) -> Result<(), Refusal> {
        if reads.iter().any(|&src| self.pending.brings(src)) {
            self.flush()?;
        }
        Ok(())
    }

    /// The queue flushed if one more access of `words` returned words would
    /// overflow it, else [`Self::collect`]ed for `reads`.
    pub(super) fn room(&mut self, words: u32, reads: &[Src]) -> Result<(), Refusal> {
        let waiting = u32::try_from(self.pending.loads.len()).map_err(|_| Refusal::Budget)?;
        if waiting + words > self.attempt.threads.queue_words() || self.pending.ops >= MAX_OPS {
            return self.flush();
        }
        self.collect(reads)
    }

    /// Flag A narrowed to the block's active lanes where it runs predicated.
    pub(super) fn and_active(&mut self) -> Result<(), Refusal> {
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

    /// Flag A narrowed to covered lanes where lanes read their quads' others:
    /// an atomic is made by none beside them, which reads back nought.
    fn and_covered(&mut self) -> Result<(), Refusal> {
        if !self.quads {
            return Ok(());
        }
        self.covers_nothing(Push::None, Update::AndNz)
    }

    /// The configuration of a regular access every lane that computes makes.
    fn regular(&self) -> u32 {
        regular(self.quads)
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
        at: (Src, Src),
        cfg: u32,
        guard: bool,
        dst: Option<u32>,
    ) -> Result<(), Refusal> {
        let issued = match dst {
            Some(_) if guard => Some(self.issued()?),
            _ => None,
        };
        self.send(at, cfg, guard)?;
        if let Some(dst) = dst {
            return self.pending.queue(dst, issued);
        }
        self.pending.writes = true;
        Ok(())
    }

    /// The temporary set in the lanes flag A holds, and what another reads where
    /// one issues a load.
    fn issued(&mut self) -> Result<(u32, Src), Refusal> {
        let nought = Src::Imm(imm(0)?);
        let Src::Loc(Loc::Temp(issued)) = self.pick(Src::Imm(imm(1)?), nought)? else {
            return Err(Refusal::Malformed);
        };
        Ok((issued, nought))
    }

    /// The write that issues an access of `base + byte`, or of the discard region
    /// by the lanes flag A does not hold where `guard` says so.
    fn send(&mut self, (base, byte): (Src, Src), cfg: u32, guard: bool) -> Result<(), Refusal> {
        // Every lane issues the access, so none reads back what the TMU last
        // held for another.
        if guard {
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
            self.send_to(sum, cfg)
        } else {
            let sent = MInst::alu(Op::Add(AddOp::Add), None, Some(base), Some(byte));
            self.sent(sent, cfg)
        }
    }

    /// The write that issues an access of `at`.
    fn send_to(&mut self, at: Src, cfg: u32) -> Result<(), Refusal> {
        let sent = MInst::alu(Op::Mul(MulOp::Mov), None, Some(at), None);
        self.sent(sent, cfg)
    }

    /// `address`, computing where an access lies, written to issue it.
    fn sent(&mut self, mut address: MInst, cfg: u32) -> Result<(), Refusal> {
        let (magic, uniform) = issue(cfg);
        address.dst = Some(Loc::Magic(magic));
        address.uniform = uniform;
        self.emit(address)?;
        self.pending.ops += 1;
        Ok(())
    }

    /// The pointer `reg`'s element and offset.
    fn pointer(&mut self, reg: Reg) -> Result<(Src, Src), Refusal> {
        let mut word = |word| match self.constant(reg, word) {
            Some(value) => self.konst(value),
            None => self.src(reg, word),
        };
        Ok((word(0)?, word(1)?))
    }

    /// What an access of `space` through `ptr` goes through.
    fn through(&mut self, space: Space, ptr: Reg) -> Result<Through, Refusal> {
        let known = self.constant(ptr, 0);
        let (element, offset) = self.pointer(ptr)?;
        Ok(Through {
            space,
            element,
            known,
            offset,
            place: self.survey.places.pointer(self.shader, ptr),
        })
    }

    /// Whether what `space` holds ends where a block does, so that it holds a
    /// block it holds any of whole.
    fn ends_on_blocks(&self, space: Space) -> bool {
        match space {
            Space::Binding(binding) => self.uniform_buffer(binding),
            Space::Push | Space::Workgroup { .. } => false,
        }
    }

    /// `offset + by`, past its object where it was already, or where the
    /// sum leaves what a pointer holds.
    fn advance(&mut self, offset: Src, by: Src) -> Result<Src, Refusal> {
        if let (Some(offset), Some(by)) = (self.literal(offset), self.literal(by)) {
            let sum = offset.checked_add(by).filter(|_| offset != INVALID);
            return self.konst(sum.unwrap_or(INVALID));
        }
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
        for step in steps {
            if let Step::Index { index, .. } | Step::Element { index, .. } = *step {
                let index = self.src(index, 0)?;
                self.collect(&[index])?;
            }
        }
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
                    let value = self.extended(num, index, 0)?;
                    let s = self.konst(stride)?;
                    offset = match length {
                        Some(length) => {
                            // Within a level the product is the level's bytes
                            // at most, so the word holds it.
                            let product = self.imul(value, s)?;
                            let whole = |&from: &u32| {
                                let bytes = u64::from(length) * u64::from(stride);
                                u64::from(from) + bytes <= u64::from(INVALID)
                            };
                            let moved = match self.literal(offset).filter(whole) {
                                Some(0) => product,
                                Some(_) => self.add(AddOp::Add, product, offset)?,
                                None => self.advance(offset, product)?,
                            };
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
                        None => match self.literal(offset) {
                            Some(INVALID) => offset,
                            Some(from) if stride > 1 => self.advance_from(from, value, stride)?,
                            _ => self.advance_wide(offset, value, stride)?,
                        },
                    };
                }
            }
        }
        for (word, value) in [(0, element), (1, offset)] {
            self.know(dst, word, self.literal(value).map(Copied::Constant))?;
            self.mov(Self::dst(dst, word)?, value, false)?;
        }
        Ok(())
    }

    /// [`Self::advance_wide`] from an offset known as `from`, a pointer's, by a
    /// stride past one: the indexes whose sum a pointer holds are one run of
    /// `below` before nought and `above` after, both short of a sign, so one
    /// comparison tells them.
    fn advance_from(&mut self, from: u32, value: Src, stride: u32) -> Result<Src, Refusal> {
        let (below, above) = (from / stride, (INVALID - 1 - from) / stride);
        let place = if below == 0 {
            value
        } else {
            let below = self.konst(below)?;
            self.add(AddOp::Add, value, below)?
        };
        let stride = self.konst(stride)?;
        let mut sum = self.imul(value, stride)?;
        if from != 0 {
            let from = self.konst(from)?;
            sum = self.add(AddOp::Add, sum, from)?;
        }
        let last = self.konst(below + above)?;
        let mut past = MInst::alu(
            Op::Add(AddOp::Sub),
            Some(Loc::Magic(Magic::Nop)),
            Some(last),
            Some(place),
        );
        past.push = Push::C;
        self.emit(past)?;
        let inv = self.konst(INVALID)?;
        self.pick(inv, sum)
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

    /// The base address and range each lane's access goes `through`.
    fn base(&mut self, through: &Through) -> Result<(Src, Src), Refusal> {
        match through.space {
            Space::Binding(binding) => self.descriptor(binding, through.element, through.known),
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

    /// How many bytes of `range` a scalar of `bytes` may start at: all but its
    /// last, and none of fewer than it takes. Worked out once in a machine
    /// block.
    fn starts(&mut self, range: Src, bytes: u32) -> Result<Src, Refusal> {
        let rest = bytes - 1;
        if let Some(range) = self.literal(range) {
            return self.konst(range.saturating_sub(rest));
        }
        let Src::Loc(Loc::Temp(of)) = range else {
            return Err(Refusal::Malformed);
        };
        if let Some(&held) = self.at_hand.starts.get(&(of, bytes)) {
            return Ok(Src::Loc(Loc::Temp(held)));
        }
        let rest = self.konst(rest)?;
        let floor = self.add(AddOp::UMax, range, rest)?;
        let starts = self.add(AddOp::Sub, floor, rest)?;
        if let Src::Loc(Loc::Temp(held)) = starts {
            self.at_hand
                .starts
                .try_insert((of, bytes), held)
                .map_err(|_| Refusal::OutOfMemory)?;
        }
        Ok(starts)
    }

    /// Flag A set where the `bytes` bytes at byte `scalar` past `offset` lie
    /// within `range` bytes, a whole number of them in unless `aligned` says they
    /// are known to, and the lane is active; the first's byte returned.
    fn within(
        &mut self,
        offset: Src,
        (scalar, bytes): (u32, u32),
        range: Src,
        aligned: bool,
    ) -> Result<Src, Refusal> {
        let starts = self.starts(range, bytes)?;
        let below = Op::Add(AddOp::Sub);
        let byte = self.past(offset, scalar)?;
        self.flags(below, byte, Some(starts), Push::C)?;
        if scalar != 0 {
            // Past a pointer's reach the sum comes round, to less than what was
            // added.
            let scalar = self.konst(scalar)?;
            self.update(below, byte, Some(scalar), Update::AndNc)?;
        }
        if !aligned {
            let rest = self.konst(bytes - 1)?;
            self.update(Op::Add(AddOp::And), byte, Some(rest), Update::AndZ)?;
        }
        self.and_active()?;
        Ok(byte)
    }

    /// `offset + bytes`.
    fn past(&mut self, offset: Src, bytes: u32) -> Result<Src, Refusal> {
        if bytes == 0 {
            return Ok(offset);
        }
        let bytes = self.konst(bytes)?;
        self.add(AddOp::Add, offset, bytes)
    }

    /// The place of what `access` moves `through` a pointer, where that is known as
    /// the program is compiled: what writes the stream holds it to the buffer.
    fn known_place(&self, through: &Through, access: &Access) -> Option<Uniform> {
        let Space::Binding(binding) = through.space else {
            return None;
        };
        let byte = self
            .literal(through.offset)?
            .checked_add(access.byte)
            .filter(|byte| byte.is_multiple_of(access.unit()))?;
        Some(Uniform::Within {
            binding,
            element: through.known?,
            byte,
            bytes: access.bytes(),
        })
    }

    /// Each scalar of `plan` loaded from `space`, the words that lie together at
    /// once.
    fn load_scalars(
        &mut self,
        dst: Reg,
        space: Space,
        ptr: Reg,
        plan: &Plan,
    ) -> Result<(), Refusal> {
        let through = self.through(space, ptr)?;
        let blocks = self.ends_on_blocks(space);
        // The stream's writer gives an access's bytes whole or none of them.
        let known = through.known.is_some() && self.literal(through.offset).is_some();
        let most = if known && !blocks { 1 } else { MOST_WORDS };
        for access in accesses(parts(self.shader, plan)?, through.place, most)? {
            let mut loads = self.brought(dst, &access)?;
            let config = of_type(self.regular(), access.ty());
            if let Some(at) = self.known_place(&through, &access) {
                self.room(access.words(), &[])?;
                let at = self.uniform(at)?;
                self.send_to(at, config)?;
            } else {
                self.room(access.words(), &[through.element, through.offset])?;
                let (base, range) = self.base(&through)?;
                let aligned = through.place.ahead(access.byte).aligns(access.unit());
                let first = (access.byte, access.unit());
                let byte = self.within(through.offset, first, range, aligned)?;
                if blocks || access.words() == 1 {
                    let (issued, instead) = self.issued()?;
                    for load in &mut loads {
                        load.reads = Reads::Issued(issued, instead);
                    }
                } else {
                    let held = self.held_past(range, byte)?;
                    for (load, past) in loads.iter_mut().zip((0..).step_by(4)) {
                        load.reads = Reads::Held { held, past };
                    }
                }
                self.send((base, byte), config, true)?;
            }
            for load in loads {
                push(&mut self.pending.loads, load)?;
            }
        }
        Ok(())
    }

    /// How many bytes of `range` lie from `byte` on in the lanes flag A holds,
    /// none in another.
    fn held_past(&mut self, range: Src, byte: Src) -> Result<u32, Refusal> {
        let Src::Loc(Loc::Temp(held)) = self.add(AddOp::Sub, range, byte)? else {
            return Err(Refusal::Malformed);
        };
        let nought = Src::Imm(imm(0)?);
        let mut none = MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Temp(held)),
            Some(nought),
            None,
        );
        none.cond = Cond::IfNa;
        self.emit(none)?;
        Ok(held)
    }

    /// The loads that bring what `access` moves of `dst`, each its word or, of two
    /// halves, one of its own they are parted from.
    fn brought(&mut self, dst: Reg, access: &Access) -> Result<Vec<Load>, Refusal> {
        let own = |word| match Self::dst(dst, word)? {
            Loc::Temp(t) => Ok(t),
            _ => Err(Refusal::Malformed),
        };
        let mut loads = Vec::new();
        for &holds in &access.holds {
            let (dst, parted) = match holds {
                Holds::Word(word) | Holds::Half(word) => (own(word)?, Parted::Whole),
                Holds::Halves([low, high]) => {
                    (self.temp()?, Parted::Halves([own(low)?, own(high)?]))
                }
            };
            let load = Load {
                dst,
                reads: Reads::All,
                parted,
            };
            push(&mut loads, load)?;
        }
        Ok(loads)
    }

    /// Each scalar of `plan` stored to `space`, the words that lie together at
    /// once.
    fn store_scalars(
        &mut self,
        src: Reg,
        space: Space,
        ptr: Reg,
        plan: &Plan,
    ) -> Result<(), Refusal> {
        let through = self.through(space, ptr)?;
        let most = most_stored(self.attempt.threads);
        let all = accesses(parts(self.shader, plan)?, through.place, most)?;
        for access in &all {
            self.write(src, &through, &access.holds)?;
            let (base, range) = self.base(&through)?;
            let aligned = through.place.ahead(access.byte).aligns(access.unit());
            let bytes = (access.byte, access.bytes());
            let byte = self.within(through.offset, bytes, range, aligned)?;
            self.access((base, byte), of_type(REGULAR, access.ty()), true, None)?;
        }
        if all.iter().any(|access| access.words() > 1) {
            self.store_cut(src, &through, &all)?;
        }
        Ok(())
    }

    /// `holds` of `src` written for the next access, what brings any of it or
    /// `through` collected first.
    fn write(&mut self, src: Reg, through: &Through, holds: &[Holds]) -> Result<(), Refusal> {
        let mut reads = Vec::new();
        push(&mut reads, through.element)?;
        push(&mut reads, through.offset)?;
        for &held in holds {
            let words = match held {
                Holds::Word(word) | Holds::Half(word) => [word; 2],
                Holds::Halves(halves) => halves,
            };
            for word in words {
                push(&mut reads, self.src(src, word)?)?;
            }
        }
        self.room(0, &reads)?;
        let mut data = Vec::new();
        for &held in holds {
            let word = match held {
                Holds::Word(word) => self.src(src, word)?,
                // The TMU takes a 16-bit scalar of its word's low half.
                Holds::Half(word) => self.low_half(src, word)?,
                Holds::Halves(halves) => self.joined_halves(src, halves)?,
            };
            push(&mut data, word)?;
        }
        self.tmu_data(&data)
    }

    /// The runs of `all` stored again a word at a time, for the lanes whose run its
    /// buffer's end cuts. No run passes its block, so an end where a block's is cuts
    /// none, and every lane passes this over.
    fn store_cut(&mut self, src: Reg, through: &Through, all: &[Access]) -> Result<(), Refusal> {
        self.flush()?;
        let (_, range) = self.base(through)?;
        let within = self.konst(ACCESS_BLOCK_BYTES - 1)?;
        self.flags(Op::Add(AddOp::And), range, Some(within), Push::Z)?;
        self.passed_over(BranchCond::AllA, |sel| {
            for run in all.iter().filter(|access| access.words() > 1) {
                for (held, on) in run.holds.iter().zip((0..).step_by(4)) {
                    sel.write(src, through, core::slice::from_ref(held))?;
                    let (base, range) = sel.base(through)?;
                    let word = (run.byte + on, WORD_BYTES);
                    let byte = sel.within(through.offset, word, range, true)?;
                    sel.access((base, byte), REGULAR, true, None)?;
                }
            }
            Ok(())
        })
    }

    /// Each lane's word of scratch slot `slot`: its scratch, and how far on.
    fn slot(&mut self, slot: u32) -> Result<(Src, Src), Refusal> {
        let base = self.scratch_base()?;
        let bytes = slot.checked_mul(SLOT_BYTES).ok_or(Refusal::Budget)?;
        Ok((base, self.konst(bytes)?))
    }

    /// The word each lane holds in its scratch slot `slot` loaded into `dst`.
    pub(super) fn load_slot(&mut self, slot: u32, dst: u32) -> Result<(), Refusal> {
        self.room(1, &[])?;
        let place = self.slot(slot)?;
        self.load_at(place, dst)
    }

    /// The word a base and its offset address in every lane loaded into
    /// `dst`, the queue having room for it.
    pub(super) fn load_at(&mut self, place: (Src, Src), dst: u32) -> Result<(), Refusal> {
        self.access(place, self.regular(), false, Some(dst))
    }

    /// The words `access` moves of what lies `at` in every lane, each a word of
    /// memory whole, loaded into those of `into` they are.
    pub(super) fn load_words(
        &mut self,
        at: Src,
        access: &Access,
        into: [u32; MOST_WORDS],
    ) -> Result<(), Refusal> {
        self.room(access.words(), &[at])?;
        let byte = self.konst(access.byte)?;
        self.send((at, byte), of_type(self.regular(), access.ty()), false)?;
        for holds in &access.holds {
            let Holds::Word(word) = *holds else {
                return Err(Refusal::Malformed);
            };
            let dst = *into.get(word as usize).ok_or(Refusal::Malformed)?;
            self.pending.queue(dst, None)?;
        }
        Ok(())
    }

    /// Each lane's scratch as far on as the slots before byte `offset` of a
    /// variable held there, a word to each.
    fn moved_on(&mut self, offset: Src) -> Result<Src, Refusal> {
        let base = self.scratch_base()?;
        let slots = self.konst(SLOT_BYTES / WORD_BYTES)?;
        let bytes = self.imul(offset, slots)?;
        self.add(AddOp::Add, base, bytes)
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
        let at = first + offset / 4 + k;
        let held = if shared {
            Held::Temp(self.shared(at)?)
        } else {
            let private = self.survey.private.get(at as usize);
            *private.ok_or(Refusal::Malformed)?
        };
        Ok(Some(held))
    }

    /// The temporary the lanes' shared word `word` is held in.
    fn shared(&self, word: u32) -> Result<u32, Refusal> {
        let shared = &self.survey.shared;
        let temp = shared.start.checked_add(word);
        temp.filter(|temp| shared.contains(temp))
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

    /// Push constants at a constant offset: each scalar a uniform the driver
    /// writes from the dispatch's push constants, or a half of one.
    fn load_push_constant(&mut self, dst: Reg, offset: u32, plan: &Plan) -> Result<(), Refusal> {
        for part in parts(self.shader, plan)? {
            let d = Self::dst(dst, part.word)?;
            let at = offset
                .checked_add(part.byte)
                .filter(|at| offset != INVALID && at.is_multiple_of(part.bytes));
            let value = match at {
                Some(at) => {
                    let within = at % WORD_BYTES;
                    let word = self.uniform(Uniform::Push(at - within))?;
                    if part.bytes == WORD_BYTES {
                        word
                    } else if within == 0 {
                        self.cut(word)?
                    } else {
                        let down = self.konst(HIGH_HALF)?;
                        self.add(AddOp::Shr, word, down)?
                    }
                }
                None => Src::Imm(imm(0)?),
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
                    Some(Held::Temp(t)) => {
                        let axes = self.placed.into_iter().zip([Copied::Column, Copied::Row]);
                        let mut of = axes.filter(|&(placed, _)| placed == Some(t));
                        self.know(dst, k, of.next().map(|(_, of)| of))?;
                        self.mov(d, Src::Loc(Loc::Temp(t)), false)?;
                    }
                    Some(Held::Scratch(slot)) => {
                        let Loc::Temp(t) = d else {
                            return Err(Refusal::Malformed);
                        };
                        self.load_slot(slot, t)?;
                    }
                    None => self.mov(d, Src::Imm(imm(0)?), false)?,
                }
            }
            return Ok(());
        }
        let (_, offset) = self.pointer(ptr)?;
        match root {
            Root::Private { first, words } => {
                let first = self.survey.private.get(first as usize);
                let Some(&Held::Scratch(first_slot)) = first else {
                    return Err(Refusal::Malformed);
                };
                self.collect(&[offset])?;
                let from = self.moved_on(offset)?;
                for k in 0..n {
                    let d = Self::dst(dst, k)?;
                    let Loc::Temp(t) = d else {
                        return Err(Refusal::Malformed);
                    };
                    self.room(1, &[offset])?;
                    let (_, on) = self.slot(first_slot + k)?;
                    self.held_valid(offset, words, n)?;
                    let config = self.regular();
                    self.access((from, on), config, true, Some(t))?;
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
                        let t = self.shared(first + start + k)?;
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
            Root::Private { .. } => self.store_held(src, root, ptr, plan.words()),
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
            Root::Binding(binding) => self.store_scalars(src, Space::Binding(binding), ptr, &plan),
            // Read-only: the front end admits no store to either.
            Root::Shared { .. } | Root::PushConstants => Err(Refusal::Malformed),
        }
    }

    /// A store of `n` words to a private variable.
    fn store_held(&mut self, src: Reg, root: Root, ptr: Reg, n: u32) -> Result<(), Refusal> {
        if let (Some(_), Some(offset)) = (self.constant(ptr, 0), self.constant(ptr, 1)) {
            for k in 0..n {
                let value = self.src(src, k)?;
                match self.held_word(root, offset, k, n)? {
                    Some(Held::Temp(t)) => {
                        self.collect(&[value])?;
                        self.mov(Loc::Temp(t), value, true)?;
                    }
                    Some(Held::Scratch(slot)) => {
                        self.room(0, &[value])?;
                        self.tmu_data(&[value])?;
                        let place = self.slot(slot)?;
                        self.flag_a = FlagA::Unknown;
                        self.activity()?;
                        let (config, guard) = (self.regular(), self.divergent);
                        self.access(place, config, guard, None)?;
                    }
                    None => {}
                }
            }
            return Ok(());
        }
        let (_, offset) = self.pointer(ptr)?;
        let Root::Private { first, words } = root else {
            return Err(Refusal::Malformed);
        };
        let first = self.survey.private.get(first as usize);
        let Some(&Held::Scratch(first_slot)) = first else {
            return Err(Refusal::Malformed);
        };
        self.collect(&[offset])?;
        let from = self.moved_on(offset)?;
        for k in 0..n {
            let value = self.src(src, k)?;
            self.room(0, &[offset, value])?;
            self.tmu_data(&[value])?;
            let (_, on) = self.slot(first_slot + k)?;
            self.held_valid(offset, words, n)?;
            let config = self.regular();
            self.access((from, on), config, true, None)?;
        }
        Ok(())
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
        let stride = self.konst(stride)?;
        let (count, _) = self.udivmod(rest, stride)?;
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
        let through = self.through(space, ptr)?;
        match op {
            Atomic::Load => {
                let d = Self::dst(dst, 0)?;
                let Loc::Temp(t) = d else {
                    return Err(Refusal::Malformed);
                };
                self.atomic_load(&through, t)?;
            }
            Atomic::Store => {
                let value = self.src(a, 0)?;
                self.atomic_store(&through, value)?;
            }
            _ => {
                let (value, comparand) = (self.src(a, 0)?, self.src(b, 0)?);
                self.room(1, &[value, comparand, through.element, through.offset])?;
                let code = match op {
                    Atomic::Increment | Atomic::Decrement | Atomic::Add | Atomic::Sub => 0,
                    Atomic::Exchange => 2,
                    Atomic::CompareExchange => 3,
                    Atomic::UMin => 4,
                    Atomic::UMax => 5,
                    Atomic::SMin => 6,
                    Atomic::SMax => 7,
                    Atomic::And => 8,
                    Atomic::Or => 9,
                    Atomic::Xor => 10,
                    Atomic::Load | Atomic::Store => return Err(Refusal::Malformed),
                };
                let operand = match op {
                    Atomic::Increment => Src::Imm(imm(1)?),
                    Atomic::Decrement => Src::Imm(imm(-1)?),
                    Atomic::Sub => self.add1(AddOp::Neg, value)?,
                    _ => value,
                };
                let d = Self::dst(dst, 0)?;
                let Loc::Temp(t) = d else {
                    return Err(Refusal::Malformed);
                };
                let compare = op == Atomic::CompareExchange;
                let data = [comparand, operand];
                self.tmu_data(if compare { &data } else { &data[1..] })?;
                let (base, range) = self.base(&through)?;
                let byte = self.within_space(&through, range)?;
                self.and_covered()?;
                // Every lane issues it, those beside a covered one of their
                // quad on the discard region, so each reads back its own.
                let ty = if compare {
                    AccessType::Pair
                } else {
                    AccessType::Word
                };
                let mut config = config(code, ty);
                if self.quads {
                    config &= !ACCESS_PER_LANE.mask();
                }
                self.access((base, byte), config, true, Some(t))?;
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

    /// Flag A set where the word an atomic goes `through` lies within `range`;
    /// its byte returned.
    fn within_space(&mut self, through: &Through, range: Src) -> Result<Src, Refusal> {
        let offset = through.offset;
        if let Space::Workgroup { words, .. } = through.space {
            self.held_valid(offset, words, 1)?;
            return Ok(offset);
        }
        let aligned = through.place.aligns(WORD_BYTES);
        self.within(offset, (0, WORD_BYTES), range, aligned)
    }

    fn atomic_load(&mut self, through: &Through, dst: u32) -> Result<(), Refusal> {
        self.room(1, &[through.element, through.offset])?;
        let (base, range) = self.base(through)?;
        let byte = self.within_space(through, range)?;
        self.and_covered()?;
        self.access((base, byte), self.regular(), true, Some(dst))
    }

    fn atomic_store(&mut self, through: &Through, value: Src) -> Result<(), Refusal> {
        self.room(0, &[through.element, through.offset, value])?;
        self.tmu_data(&[value])?;
        let (base, range) = self.base(through)?;
        let byte = self.within_space(through, range)?;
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
        let [_, placed] = self.payload.ok_or(Refusal::Malformed)?;
        let shift = 32 - index_bits(self.invocations()?);
        let s = self.konst(shift)?;
        self.add(AddOp::Shr, placed, s)
    }

    /// The workgroup's invocations.
    fn invocations(&self) -> Result<u32, Refusal> {
        invocations(self.shader.workgroup_size).ok_or(Refusal::Budget)
    }

    /// Each lane's workgroup memory, found once at entry: the slot of its
    /// workgroup's place in the job's slab, x fastest, which no other
    /// workgroup of the job shares.
    pub(super) fn place_workgroup(&mut self) -> Result<(), Refusal> {
        if self.shader.workgroup_words == 0 {
            return Ok(());
        }
        let [x, y, z] = self.slab_ids()?;
        let across = self.uniform(Uniform::Workgroups(Axis::X))?;
        let down = self.uniform(Uniform::Workgroups(Axis::Y))?;
        // The grid's counts serve every slab: one spans the whole of each
        // axis before the one it is cut along, and one id of each after.
        let rows_before = self.imul(z, down)?;
        let row = self.add(AddOp::Add, rows_before, y)?;
        let row_start = self.imul(row, across)?;
        let place = self.add(AddOp::Add, row_start, x)?;
        let bytes = self.konst(self.shader.workgroup_words * 4)?;
        let offset = self.imul(place, bytes)?;
        let base = self.uniform(Uniform::WorkgroupMemory)?;
        self.workgroup = Some(self.add(AddOp::Add, base, offset)?);
        Ok(())
    }

    /// Each lane's workgroup memory, as [`Sel::place_workgroup`] found it.
    fn workgroup_base(&self) -> Result<Src, Refusal> {
        self.workgroup.ok_or(Refusal::Malformed)
    }

    /// Each lane's scratch, which the program starts by finding.
    fn scratch_base(&self) -> Result<Src, Refusal> {
        let base = self.scratch.ok_or(Refusal::Malformed)?;
        Ok(Src::Loc(Loc::Temp(base)))
    }

    /// Every private word held in scratch zeroed.
    pub(super) fn zero_scratch(&mut self) -> Result<(), Refusal> {
        for slot in 0..self.survey.scratch_slots {
            self.room(0, &[])?;
            self.tmu_data(&[Src::Imm(imm(0)?)])?;
            let place = self.slot(slot)?;
            self.access(place, self.regular(), false, None)?;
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
        let size = self.invocations()?;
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
    pub(super) fn give_builtins(&mut self) -> Result<(), Refusal> {
        use tairix_shaderir::ir::Builtin;
        for given in self.shader.given.clone() {
            let [sx, sy, sz] = self.shader.workgroup_size;
            let mut values: Vec<Src> = Vec::new();
            match given.which {
                Builtin::LocalInvocationIndex => push(&mut values, self.local_index()?)?,
                Builtin::LocalInvocationId | Builtin::GlobalInvocationId => {
                    let index = self.local_index()?;
                    let (across, down) = (self.konst(sx)?, self.konst(sy)?);
                    let (y_and_z, x) = self.udivmod_narrow(index, across)?;
                    let (z, y) = self.udivmod_narrow(y_and_z, down)?;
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
                    let batches = self.invocations()?.div_ceil(LANES);
                    push(&mut values, self.konst(batches)?)?;
                }
                Builtin::SubgroupId => {
                    let index = self.local_index()?;
                    let four = Src::Imm(imm(4)?);
                    push(&mut values, self.add(AddOp::Shr, index, four)?)?;
                }
                Builtin::SubgroupLocalInvocationId => push(&mut values, self.subgroup_place()?)?,
                Builtin::SubgroupEqMask
                | Builtin::SubgroupGeMask
                | Builtin::SubgroupGtMask
                | Builtin::SubgroupLeMask
                | Builtin::SubgroupLtMask => {
                    let lane = self.subgroup_place()?;
                    let one = Src::Imm(imm(1)?);
                    let bit = self.add(AddOp::Shl, one, lane)?;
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
                    self.covers_nothing(Push::Z, Update::None)?;
                    push(
                        &mut values,
                        self.pick(Src::Imm(imm(1)?), Src::Imm(imm(0)?))?,
                    )?;
                }
            }
            for (k, value) in (0u32..).zip(values) {
                let held = self
                    .held_word(given.root, 0, k, 1)?
                    .ok_or(Refusal::Malformed)?;
                self.give(held, value)?;
            }
        }
        Ok(())
    }

    /// Each lane's place in its subgroup: its own, but where a batch holds
    /// several workgroups each less than one, its invocation's index.
    fn subgroup_place(&mut self) -> Result<Src, Refusal> {
        let shared = matches!(self.runs, Runs::Compute(form)
            if form.packing().is_some_and(|packing| packing.groups() > 1));
        if shared {
            self.local_index()
        } else {
            self.add0(AddOp::Eidx)
        }
    }

    /// `value` written where every lane holds it before its blocks run.
    pub(super) fn give(&mut self, held: Held, value: Src) -> Result<(), Refusal> {
        match held {
            Held::Temp(t) => self.mov(Loc::Temp(t), value, false),
            Held::Scratch(slot) => {
                self.room(0, &[value])?;
                self.tmu_data(&[value])?;
                let place = self.slot(slot)?;
                self.access(place, self.regular(), false, None)
            }
        }
    }

    /// The lane's workgroup's ids in the job's slab of the grid: the
    /// payload's.
    fn slab_ids(&mut self) -> Result<[Src; 3], Refusal> {
        let low = self.konst(0xffff)?;
        let sixteen = self.konst(16)?;
        let [p0, p1] = self.payload.ok_or(Refusal::Malformed)?;
        Ok([
            self.add(AddOp::And, p0, low)?,
            self.add(AddOp::Shr, p0, sixteen)?,
            self.add(AddOp::And, p1, low)?,
        ])
    }

    /// The lane's workgroup's id along each axis: its id in the job's slab,
    /// counted from the slab's first.
    fn workgroup_ids(&mut self) -> Result<[Src; 3], Refusal> {
        let mut ids = self.slab_ids()?;
        for (id, axis) in ids.iter_mut().zip([Axis::X, Axis::Y, Axis::Z]) {
            let first = self.uniform(Uniform::WorkgroupBase(axis))?;
            *id = self.add(AddOp::Add, *id, first)?;
        }
        Ok(ids)
    }
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
