//! Selection of 16-bit scalars (`plans/GPU.md` GP9.9), each held as the IR
//! holds it: in its word's low half, the high half clear.
//!
//! A half is computed as the single it is and rounded once, to the nearest
//! and a tie to even. An integer is computed in its whole word, its low half
//! its value, and the high half cleared only for what reads the word whole.

use tairix_shaderir::ir::{Num, Op1, Op2, Op3, Reg, Relation, Shift, Wide};
use tairix_util::mathf::{from_half, to_half};

use super::mach::{Loc, MInst, Op, Src};
use super::select::{literal, Sel, Value};
use super::{imm, Refusal};
use crate::qpu::{AddOp, MulOp, SmallImm, Unpack};

/// The bits of its word a 16-bit scalar is held in.
pub(super) const LOW_HALF: u32 = 0xffff;

/// How far up its word the high half lies.
pub(super) const HIGH_HALF: u32 = 16;

/// How far over the quotient [`Sel::udivmod_narrow`] takes one: 2^-19 of it,
/// past what the reciprocal and the products err by together, and short of the
/// share of a quotient of 16 bits that would reach the next whole number.
const OVER: f32 = 1.0 / 524_288.0;

/// What an operation of 16-bit integers made.
#[derive(Copy, Clone)]
pub(super) enum Made {
    /// A word as the IR holds one.
    Whole(Src),
    /// A word whose low half alone is the value.
    Low(Src),
}

impl Made {
    /// `word`, whole where its operands left its high half clear.
    const fn of(word: Src, whole: bool) -> Self {
        if whole {
            Self::Whole(word)
        } else {
            Self::Low(word)
        }
    }
}

/// `word`'s low half as a signed word.
const fn sign_extended(word: u32) -> u32 {
    ((word << HIGH_HALF).cast_signed() >> HIGH_HALF).cast_unsigned()
}

/// The single the half in `word`'s low half is.
pub(super) fn single_in(word: u32) -> f32 {
    let [low, high, _, _] = word.to_le_bytes();
    from_half(u16::from_le_bytes([low, high]))
}

impl Sel<'_> {
    /// The word `x` is, where it is a constant's.
    pub(super) fn literal(&self, x: Src) -> Option<u32> {
        literal(x, &self.temps)
    }

    /// The single a word's low half is, or its high.
    pub(super) fn unpack_half(&mut self, x: Src, high: bool) -> Result<Src, Refusal> {
        let t = self.temp()?;
        let mut inst = MInst::alu(Op::Mul(MulOp::FMov), Some(Loc::Temp(t)), Some(x), None);
        inst.unpack = [if high { Unpack::H } else { Unpack::L }, Unpack::None];
        self.emit(inst)?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// The word of the halves nearest the singles `low` and `high`.
    pub(super) fn halves(&mut self, low: Src, high: Src) -> Result<Src, Refusal> {
        self.add(AddOp::VfPack, low, high)
    }

    /// The single the word `x`, a float of `num`, is.
    pub(super) fn single_of(&mut self, num: Num, x: Src) -> Result<Src, Refusal> {
        if num != Num::F16 {
            return Ok(x);
        }
        if let Some(word) = self.literal(x) {
            return self.f(single_in(word));
        }
        if let Src::Loc(Loc::Temp(t)) = x {
            if let Some(&(word, high)) = self.at_hand.parted.get(&t) {
                return self.unpack_half(Src::Loc(Loc::Temp(word)), high);
            }
            self.temps
                .get_mut(t as usize)
                .ok_or(Refusal::Malformed)?
                .holds = Value::Half;
        }
        self.unpack_half(x, false)
    }

    /// The single component `c` of `reg`, floats of `num`, is.
    pub(super) fn single(&mut self, num: Num, reg: Reg, c: u32) -> Result<Src, Refusal> {
        let x = self.src(reg, c)?;
        self.single_of(num, x)
    }

    /// The single `x` as a word of `num` holds the nearest to it.
    pub(super) fn rounded(&mut self, num: Num, x: Src) -> Result<Src, Refusal> {
        if num != Num::F16 {
            return Ok(x);
        }
        match x {
            Src::Imm(value) => self.konst(to_half(f32::from_bits(value.value())).into()),
            Src::Loc(_) => self.halves(x, Src::Imm(imm(0)?)),
        }
    }

    /// The single `x` as the half nearest it toward zero: the nearest, or the
    /// one a step nearer zero where that lies past it.
    pub(super) fn rounded_toward_zero(&mut self, x: Src) -> Result<Src, Refusal> {
        let nearest = self.rounded(Num::F16, x)?;
        let reached = self.magnitude(Num::F16, nearest)?;
        let reached = self.unpack_half(reached, false)?;
        let held = self.magnitude(Num::F32, x)?;
        let nearer = self.add(AddOp::Sub, nearest, Src::Imm(imm(1)?))?;
        let past = self.fcmp(Relation::Less, true, held, reached)?;
        self.choose(past, nearer, nearest)
    }

    /// Component `c` of `reg`, a 16-bit integer, for what reads its low half
    /// alone, and whether its high half is clear: the word as what made it left
    /// it, where that is at hand.
    fn low(&mut self, reg: Reg, c: u32) -> Result<(Src, bool), Refusal> {
        if let Some(word) = self.constant(reg, c) {
            // An immediate, where it is a small one below nought.
            if let Some(value) = SmallImm::of_value(sign_extended(word)) {
                return Ok((Src::Imm(value), value.value() == word));
            }
        }
        let x = self.src(reg, c)?;
        let left = match x {
            Src::Loc(Loc::Temp(t)) => self.at_hand.left.get(&t).copied(),
            _ => None,
        };
        Ok(match left {
            Some(left) => (Src::Loc(Loc::Temp(left)), false),
            None => (x, true),
        })
    }

    /// Component `c` of `reg`, a 16-bit integer, for what reads its low half
    /// alone.
    pub(super) fn low_half(&mut self, reg: Reg, c: u32) -> Result<Src, Refusal> {
        self.low(reg, c).map(|(x, _)| x)
    }

    /// Component `c` of `reg`, a 16-bit integer, at the top of its word: such
    /// words lie in the order of the integers, both signed.
    fn aligned(&mut self, reg: Reg, c: u32) -> Result<Src, Refusal> {
        let x = self.low_half(reg, c)?;
        if let Some(word) = self.literal(x) {
            return self.konst(word << HIGH_HALF);
        }
        let up = self.konst(HIGH_HALF)?;
        self.add(AddOp::Shl, x, up)
    }

    /// The word whose low half `x` holds at its top.
    fn lowered(&mut self, x: Src) -> Result<Made, Refusal> {
        let down = self.konst(HIGH_HALF)?;
        self.add(AddOp::Shr, x, down).map(Made::Whole)
    }

    /// Component `c` of `reg`, an integer of `num`, as a signed word.
    pub(super) fn extended(&mut self, num: Num, reg: Reg, c: u32) -> Result<Src, Refusal> {
        if num != Num::I16 {
            return self.src(reg, c);
        }
        let x = self.low_half(reg, c)?;
        self.extend(x)
    }

    /// The 16-bit integer in `x`'s low half as a signed word.
    pub(super) fn extend(&mut self, x: Src) -> Result<Src, Refusal> {
        if let Some(word) = self.literal(x) {
            return self.konst(sign_extended(word));
        }
        let by = self.konst(HIGH_HALF)?;
        let top = self.add(AddOp::Shl, x, by)?;
        self.add(AddOp::Asr, top, by)
    }

    /// `made` given as component `c` of `dst`.
    pub(super) fn put(&mut self, dst: Reg, c: u32, made: Made) -> Result<(), Refusal> {
        let d = Self::dst(dst, c)?;
        let word = match made {
            Made::Whole(word) => word,
            Made::Low(word) => {
                // Dropped as dead where nothing reads the word whole.
                let whole = self.cut(word)?;
                if let (Loc::Temp(at), Src::Loc(Loc::Temp(left))) = (d, word) {
                    self.at_hand
                        .left
                        .try_insert(at, left)
                        .map_err(|_| Refusal::OutOfMemory)?;
                }
                whole
            }
        };
        self.mov(d, word, false)
    }

    /// `x`, its high half cleared.
    pub(super) fn cut(&mut self, x: Src) -> Result<Src, Refusal> {
        let low = self.konst(LOW_HALF)?;
        self.add(AddOp::And, x, low)
    }

    /// The 16-bit scalars in the low half of `word` and its high given to `into`,
    /// each for what reads it whole: what reads its low half alone finds it in the
    /// word.
    pub(super) fn part_halves(&mut self, word: u32, into: [u32; 2]) -> Result<(), Refusal> {
        let [low, high] = into;
        let (mask, down) = (self.konst(LOW_HALF)?, self.konst(HIGH_HALF)?);
        for (t, op, by) in [(low, AddOp::And, mask), (high, AddOp::Shr, down)] {
            self.emit(MInst::alu(
                Op::Add(op),
                Some(Loc::Temp(t)),
                Some(Src::Loc(Loc::Temp(word))),
                Some(by),
            ))?;
            self.at_hand
                .parted
                .try_insert(t, (word, t == high))
                .map_err(|_| Refusal::OutOfMemory)?;
        }
        self.at_hand
            .left
            .try_insert(low, word)
            .map_err(|_| Refusal::OutOfMemory)?;
        Ok(())
    }

    /// `word`'s two half floats as singles into the temporaries `into`, the low first: none
    /// for one nothing reads.
    pub(super) fn part_singles(
        &mut self,
        word: u32,
        into: [Option<u32>; 2],
    ) -> Result<(), Refusal> {
        for (t, half) in into.into_iter().zip([Unpack::L, Unpack::H]) {
            let Some(t) = t else {
                continue;
            };
            let mut single = MInst::alu(
                Op::Mul(MulOp::FMov),
                Some(Loc::Temp(t)),
                Some(Src::Loc(Loc::Temp(word))),
                None,
            );
            single.unpack = [half, Unpack::None];
            self.emit(single)?;
        }
        Ok(())
    }

    /// The word whose low half and high components `low` and `high` of `reg`,
    /// 16-bit scalars, are.
    pub(super) fn joined_halves(
        &mut self,
        reg: Reg,
        [low, high]: [u32; 2],
    ) -> Result<Src, Refusal> {
        let high = self.aligned(reg, high)?;
        let (low, clear) = self.low(reg, low)?;
        if let (Some(low), Some(high)) = (self.literal(low), self.literal(high)) {
            return self.konst(low & LOW_HALF | high);
        }
        let low = if clear { low } else { self.cut(low)? };
        self.add(AddOp::Or, low, high)
    }

    /// The low 32 bits of `a * b`, each a signed word of 24 bits at most.
    fn mul24(&mut self, a: Src, b: Src) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.emit(MInst::alu(
            Op::Mul(MulOp::SMul24),
            Some(Loc::Temp(t)),
            Some(a),
            Some(b),
        ))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// `a / b` and `a % b` of words no wider than 16 bits, both zero for a zero
    /// divisor: through singles, which hold either exactly, the whole part of a
    /// quotient taken a little over ([`OVER`]).
    pub(super) fn udivmod_narrow(&mut self, a: Src, b: Src) -> Result<(Src, Src), Refusal> {
        if let Some(known) = self.udivmod_known(a, b)? {
            return Ok(known);
        }
        let dividend = self.add1(AddOp::UToF, a)?;
        let share = self.reciprocal(b, OVER)?;
        let over = self.fmul(dividend, share)?;
        let quotient = self.add1(AddOp::FToIz, over)?;
        let taken = self.mul24(quotient, b)?;
        let rest = self.add(AddOp::Sub, a, taken)?;
        self.unless_by_zero(b, (quotient, rest))
    }

    /// `op` of component `c` of `a`, a 16-bit integer.
    pub(super) fn narrow1(&mut self, op: Op1, a: Reg, c: u32) -> Result<Made, Refusal> {
        Ok(match op {
            Op1::SNegate => {
                let x = self.low_half(a, c)?;
                Made::Low(self.add1(AddOp::Neg, x)?)
            }
            Op1::Not => {
                let (x, whole) = self.low(a, c)?;
                let low = self.konst(LOW_HALF)?;
                Made::of(self.add(AddOp::Xor, x, low)?, whole)
            }
            Op1::SAbs => {
                let x = self.aligned(a, c)?;
                let x = self.iabs(x)?;
                self.lowered(x)?
            }
            Op1::SSign => {
                let x = self.aligned(a, c)?;
                Made::Low(self.int1(op, x)?)
            }
            // The validator admits the operations on bits of words alone.
            _ => return Err(Refusal::Malformed),
        })
    }

    /// `op` of component `c` of `left` and `right`, 16-bit integers.
    pub(super) fn narrow2(
        &mut self,
        op: Op2,
        (left, right): (Reg, Reg),
        c: u32,
    ) -> Result<Made, Refusal> {
        Ok(match op {
            Op2::IAdd | Op2::ISub | Op2::IMul => {
                let (x, y) = (self.low_half(left, c)?, self.low_half(right, c)?);
                Made::Low(match op {
                    Op2::IAdd => self.add(AddOp::Add, x, y)?,
                    Op2::ISub => self.add(AddOp::Sub, x, y)?,
                    _ => self.mul24(x, y)?,
                })
            }
            Op2::UDiv | Op2::UMod => {
                let (x, y) = (self.src(left, c)?, self.src(right, c)?);
                let (quotient, rest) = self.udivmod_narrow(x, y)?;
                Made::Whole(if op == Op2::UDiv { quotient } else { rest })
            }
            Op2::SDiv | Op2::SRem | Op2::SMod => {
                let x = self.extended(Num::I16, left, c)?;
                let y = self.extended(Num::I16, right, c)?;
                Made::Low(self.signed_div(op, (x, y), Self::udivmod_narrow)?)
            }
            Op2::BitAnd | Op2::BitOr | Op2::BitXor => {
                let ((x, first), (y, second)) = (self.low(left, c)?, self.low(right, c)?);
                match op {
                    Op2::BitAnd => Made::of(self.add(AddOp::And, x, y)?, first || second),
                    Op2::BitOr => Made::of(self.add(AddOp::Or, x, y)?, first && second),
                    _ => Made::of(self.add(AddOp::Xor, x, y)?, first && second),
                }
            }
            Op2::UMin | Op2::UMax => {
                let (x, y) = (self.src(left, c)?, self.src(right, c)?);
                let least = op == Op2::UMin;
                Made::Whole(self.add(if least { AddOp::UMin } else { AddOp::UMax }, x, y)?)
            }
            Op2::SMin | Op2::SMax => {
                let (x, y) = (self.aligned(left, c)?, self.aligned(right, c)?);
                let least = op == Op2::SMin;
                let r = self.add(if least { AddOp::Min } else { AddOp::Max }, x, y)?;
                self.lowered(r)?
            }
            _ => return Err(Refusal::Malformed),
        })
    }

    /// `op` of component `c` of `of`, `low` and `high`, 16-bit integers.
    pub(super) fn narrow3(
        &mut self,
        op: Op3,
        (of, low, high): (Reg, Reg, Reg),
        c: u32,
    ) -> Result<Made, Refusal> {
        Ok(match op {
            Op3::UClamp => {
                let x = self.src(of, c)?;
                let (low, high) = (self.src(low, c)?, self.src(high, c)?);
                let x = self.add(AddOp::UMax, x, low)?;
                Made::Whole(self.add(AddOp::UMin, x, high)?)
            }
            Op3::SClamp => {
                let x = self.aligned(of, c)?;
                let (low, high) = (self.aligned(low, c)?, self.aligned(high, c)?);
                let x = self.add(AddOp::Max, x, low)?;
                let x = self.add(AddOp::Min, x, high)?;
                self.lowered(x)?
            }
            _ => return Err(Refusal::Malformed),
        })
    }

    /// Component `c` of `a`, a 16-bit integer, shifted by `by`, less than its
    /// width.
    pub(super) fn narrow_shift(
        &mut self,
        op: Shift,
        (a, c): (Reg, u32),
        by: Src,
    ) -> Result<Made, Refusal> {
        Ok(match op {
            Shift::Left => {
                let x = self.low_half(a, c)?;
                Made::Low(self.add(AddOp::Shl, x, by)?)
            }
            Shift::RightLogical => {
                let x = self.src(a, c)?;
                Made::Whole(self.add(AddOp::Shr, x, by)?)
            }
            Shift::RightArithmetic => {
                let x = self.aligned(a, c)?;
                let x = self.add(AddOp::Asr, x, by)?;
                self.lowered(x)?
            }
        })
    }

    /// Component `c` of `a` and `b`, 16-bit integers, as words whose
    /// comparison, signed or not, is theirs.
    pub(super) fn narrow_compared(
        &mut self,
        signed: bool,
        (a, b): (Reg, Reg),
        c: u32,
    ) -> Result<(Src, Src), Refusal> {
        if signed {
            Ok((self.aligned(a, c)?, self.aligned(b, c)?))
        } else {
            Ok((self.src(a, c)?, self.src(b, c)?))
        }
    }

    /// Both results of `op` of component `c` of `left` and `right`, 16-bit integers.
    pub(super) fn narrow_wide(
        &mut self,
        op: Wide,
        (left, right): (Reg, Reg),
        c: u32,
    ) -> Result<(Made, Made), Refusal> {
        let (x, y) = if op == Wide::SMulExtended {
            let x = self.extended(Num::I16, left, c)?;
            (x, self.extended(Num::I16, right, c)?)
        } else {
            (self.src(left, c)?, self.src(right, c)?)
        };
        // Each is whole in a word: its low half the first result, its high the
        // second, but a borrow, which is its sign.
        let both = match op {
            Wide::AddCarry => self.add(AddOp::Add, x, y)?,
            Wide::SubBorrow => self.add(AddOp::Sub, x, y)?,
            Wide::UMulExtended | Wide::SMulExtended => self.mul24(x, y)?,
            Wide::Modf | Wide::Frexp => return Err(Refusal::Malformed),
        };
        let second = if op == Wide::SubBorrow {
            let sign = self.konst(31)?;
            Made::Whole(self.add(AddOp::Shr, both, sign)?)
        } else {
            self.lowered(both)?
        };
        Ok((Made::Low(both), second))
    }
}
