//! Selection of the arithmetic: each component-wise operation as the IR
//! defines it — the software device's semantics, `docs/src/lib/shaderir.md` —
//! from the QPU's 32-bit operations, a half computed as a single and rounded
//! once (`narrow`). Integer and bit operations are exact; the transcendental
//! functions lean on the SFU.

// The arithmetic's operands keep the names its formulas give them: x and y,
// quotient q and remainder r, a sign s.
#![expect(
    clippy::many_single_char_names,
    reason = "operands named as the formulas they implement name them"
)]

use alloc::vec::Vec;

use tairix_util::mathf::single;

use tairix_shaderir::ir::{
    BitField, Cmp, Conv, Linear, Num, Op1, Op2, Op3, Pack, Reg, Relation, Shift, Wide,
};

use super::mach::{Loc, MInst, Op, Src};
use super::narrow::{Made, HIGH_HALF};
use super::select::{Copied, Kept, Sel};
use super::{imm, Refusal, Unsupported};
use crate::qpu::{AddOp, Cond, Magic, MulOp, Push, Update};

/// What a lane's word holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Kind {
    Int,
    Float,
}

/// The kind of a scalar the V3D holds in a word.
fn kind(num: Num) -> Result<Kind, Refusal> {
    match num {
        Num::Bool | Num::I16 | Num::I32 => Ok(Kind::Int),
        Num::F16 | Num::F32 => Ok(Kind::Float),
        Num::I64 | Num::F64 => Err(Refusal::Unsupported(Unsupported::Wide)),
    }
}

/// The fields of a float in its word.
struct Fields {
    sign: u32,
    magnitude: u32,
    infinity: u32,
}

const fn fields(num: Num) -> Fields {
    match num {
        Num::F16 => Fields {
            sign: 0x8000,
            magnitude: 0x7fff,
            infinity: 0x7c00,
        },
        _ => Fields {
            sign: SIGN,
            magnitude: MAGNITUDE,
            infinity: INFINITY,
        },
    }
}

/// Where a comparison leaves its answer in flag A: set where it holds, or
/// clear.
#[must_use]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Sense(bool);

impl Sense {
    const SET: Self = Self(true);
    const CLEAR: Self = Self(false);
}

pub(super) const SIGN: u32 = 0x8000_0000;
pub(super) const MAGNITUDE: u32 = 0x7fff_ffff;
pub(super) const INFINITY: u32 = 0x7f80_0000;
pub(super) const ONE: u32 = 0x3f80_0000;
const HALF: u32 = 0x3f00_0000;

/// How far short of a divisor's reciprocal [`Sel::udivmod`] takes one: past
/// what the refined estimate, the conversions and the products err by together.
const SHORT: f32 = -1.0 / 1_048_576.0;

impl Sel<'_> {
    pub(super) fn f(&mut self, value: f32) -> Result<Src, Refusal> {
        self.konst(value.to_bits())
    }

    fn i(&mut self, value: u32) -> Result<Src, Refusal> {
        self.konst(value)
    }

    /// `op a` on the add ALU, its result an SFU's, so in the register file.
    pub(super) fn sfu(&mut self, op: AddOp, a: Src) -> Result<Src, Refusal> {
        let t = self.temp()?;
        if let Some(info) = self.temps.get_mut(t as usize) {
            info.kept = Kept::File;
        }
        self.emit(MInst::alu(Op::Add(op), Some(Loc::Temp(t)), Some(a), None))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// Flag A pushed from `op` of `a` and `b`, the result dropped.
    pub(super) fn flags(
        &mut self,
        op: Op,
        a: Src,
        b: Option<Src>,
        push: Push,
    ) -> Result<(), Refusal> {
        let mut inst = MInst::alu(op, Some(Loc::Magic(Magic::Nop)), Some(a), b);
        inst.push = push;
        self.emit(inst)
    }

    /// Flag A updated by `op` of `a` and `b`.
    pub(super) fn update(
        &mut self,
        op: Op,
        a: Src,
        b: Option<Src>,
        update: Update,
    ) -> Result<(), Refusal> {
        let mut inst = MInst::alu(op, Some(Loc::Magic(Magic::Nop)), Some(a), b);
        inst.update = update;
        self.emit(inst)
    }

    /// `when` where flag A is set, else `otherwise`.
    pub(super) fn pick(&mut self, when: Src, otherwise: Src) -> Result<Src, Refusal> {
        let t = self.temp()?;
        self.emit(MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Temp(t)),
            Some(otherwise),
            None,
        ))?;
        let mut over = MInst::alu(Op::Mul(MulOp::Mov), Some(Loc::Temp(t)), Some(when), None);
        over.cond = Cond::IfA;
        self.emit(over)?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// `when` where a comparison of `sense` holds, `otherwise` where it fails.
    pub(super) fn choose(
        &mut self,
        sense: Sense,
        when: Src,
        otherwise: Src,
    ) -> Result<Src, Refusal> {
        if sense == Sense::SET {
            self.pick(when, otherwise)
        } else {
            self.pick(otherwise, when)
        }
    }

    /// A Boolean: whether a comparison of `sense` holds.
    fn truth(&mut self, sense: Sense) -> Result<Src, Refusal> {
        self.choose(sense, Src::Imm(imm(1)?), Src::Imm(imm(0)?))
    }

    /// Flag A set where `value` is zero.
    pub(super) fn zero_test(&mut self, value: Src) -> Result<(), Refusal> {
        self.flags(Op::Mul(MulOp::Mov), value, None, Push::Z)
    }

    /// Flag A set where `value` and `other` are the same word.
    pub(super) fn equal_test(&mut self, value: Src, other: Src) -> Result<(), Refusal> {
        self.flags(Op::Add(AddOp::Xor), value, Some(other), Push::Z)
    }

    /// Flag A left as the integer comparison `op` of `a` and `b` answers it,
    /// in the answered sense.
    fn icmp(&mut self, op: Cmp, a: Src, b: Src) -> Result<Sense, Refusal> {
        let (inst, x, y, push, sense) = match op {
            Cmp::IEqual => (AddOp::Xor, a, b, Push::Z, true),
            Cmp::INotEqual => (AddOp::Xor, a, b, Push::Z, false),
            Cmp::ULess => (AddOp::Sub, a, b, Push::C, true),
            Cmp::UGreaterEqual => (AddOp::Sub, a, b, Push::C, false),
            Cmp::UGreater => (AddOp::Sub, b, a, Push::C, true),
            Cmp::ULessEqual => (AddOp::Sub, b, a, Push::C, false),
            // A signed minimum carries where its second operand is the less.
            Cmp::SLess => (AddOp::Min, b, a, Push::C, true),
            Cmp::SGreaterEqual => (AddOp::Min, b, a, Push::C, false),
            Cmp::SGreater => (AddOp::Min, a, b, Push::C, true),
            Cmp::SLessEqual => (AddOp::Min, a, b, Push::C, false),
            Cmp::Float { .. } => return Err(Refusal::Malformed),
        };
        self.flags(Op::Add(inst), x, Some(y), push)?;
        Ok(if sense { Sense::SET } else { Sense::CLEAR })
    }

    /// Flag A left as the float comparison answers it, in the answered sense.
    /// `fcmp x, y` zeroes where `x == y`, goes negative where `x < y` and
    /// carries where `x <= y`, none of them for an unordered pair.
    pub(super) fn fcmp(
        &mut self,
        relation: Relation,
        ordered: bool,
        a: Src,
        b: Src,
    ) -> Result<Sense, Refusal> {
        let fc = Op::Add(AddOp::FCmp);
        let (set, clear) = (|()| Sense::SET, |()| Sense::CLEAR);
        match (relation, ordered) {
            (Relation::Equal, true) => self.flags(fc, a, Some(b), Push::Z).map(set),
            (Relation::NotEqual, false) => self.flags(fc, a, Some(b), Push::Z).map(clear),
            (Relation::Equal, false) | (Relation::NotEqual, true) => {
                self.flags(fc, a, Some(b), Push::N)?;
                self.update(fc, b, Some(a), Update::NorN)?;
                Ok(if relation == Relation::Equal {
                    Sense::SET
                } else {
                    Sense::CLEAR
                })
            }
            (Relation::Less, true) => self.flags(fc, a, Some(b), Push::N).map(set),
            (Relation::Less, false) => self.flags(fc, b, Some(a), Push::C).map(clear),
            (Relation::Greater, true) => self.flags(fc, b, Some(a), Push::N).map(set),
            (Relation::Greater, false) => self.flags(fc, a, Some(b), Push::C).map(clear),
            (Relation::LessEqual, true) => self.flags(fc, a, Some(b), Push::C).map(set),
            (Relation::LessEqual, false) => self.flags(fc, b, Some(a), Push::N).map(clear),
            (Relation::GreaterEqual, true) => self.flags(fc, b, Some(a), Push::C).map(set),
            (Relation::GreaterEqual, false) => self.flags(fc, a, Some(b), Push::N).map(clear),
        }
    }

    /// `x`, a float of `num`, without its sign.
    pub(super) fn magnitude(&mut self, num: Num, x: Src) -> Result<Src, Refusal> {
        let m = self.i(fields(num).magnitude)?;
        self.add(AddOp::And, x, m)
    }

    /// Flag A set where `x`, a float of `num`, is a `NaN`.
    fn nan_test_of(&mut self, num: Num, x: Src) -> Result<(), Refusal> {
        let abs = self.magnitude(num, x)?;
        let inf = self.i(fields(num).infinity)?;
        self.flags(Op::Add(AddOp::Sub), inf, Some(abs), Push::C)
    }

    /// Flag A set where the single `x` is a `NaN`.
    fn nan_test(&mut self, x: Src) -> Result<(), Refusal> {
        self.nan_test_of(Num::F32, x)
    }

    /// `x`, or zero where it is a `NaN`: how the rounding functions answer one.
    fn nan_to_zero(&mut self, x: Src) -> Result<Src, Refusal> {
        self.nan_test(x)?;
        self.pick(Src::Imm(imm(0)?), x)
    }

    /// `a * b`, the low 32 bits: a shift by a power of two.
    pub(super) fn imul(&mut self, a: Src, b: Src) -> Result<Src, Refusal> {
        for (x, by) in [(a, self.literal(b)), (b, self.literal(a))] {
            if let Some(by) = by.filter(|by| by.is_power_of_two()) {
                return self.shifted(x, by.trailing_zeros());
            }
        }
        self.emit(MInst::alu(
            Op::Mul(MulOp::MultOp),
            Some(Loc::Magic(Magic::Nop)),
            Some(a),
            Some(b),
        ))?;
        let t = self.temp()?;
        self.emit(MInst::alu(
            Op::Mul(MulOp::UMul24),
            Some(Loc::Temp(t)),
            Some(a),
            Some(b),
        ))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// `x` shifted left by `by` bits.
    fn shifted(&mut self, x: Src, by: u32) -> Result<Src, Refusal> {
        if by == 0 {
            return Ok(x);
        }
        let by = self.i(by)?;
        self.add(AddOp::Shl, x, by)
    }

    /// The unsigned 64-bit product of `a` and `b`: its low then high word.
    pub(super) fn umul_wide(&mut self, a: Src, b: Src) -> Result<(Src, Src), Refusal> {
        let sixteen = self.i(16)?;
        let low16 = self.i(0xffff)?;
        let (al, ah) = (
            self.add(AddOp::And, a, low16)?,
            self.add(AddOp::Shr, a, sixteen)?,
        );
        let (bl, bh) = (
            self.add(AddOp::And, b, low16)?,
            self.add(AddOp::Shr, b, sixteen)?,
        );
        // Each piece's own multop sets rtop to its cross terms, zero for
        // sixteen-bit pieces: a umul24 alone would add whatever rtop held.
        let ll = self.imul(al, bl)?;
        let lh = self.imul(al, bh)?;
        let hl = self.imul(ah, bl)?;
        let hh = self.imul(ah, bh)?;
        // The middle sum may carry into bit 32.
        let mid = self.add(AddOp::Add, lh, hl)?;
        self.flags(Op::Add(AddOp::Sub), mid, Some(lh), Push::C)?;
        let carry = self.truth(Sense::SET)?;
        let carry = self.add(AddOp::Shl, carry, sixteen)?;
        let mid_low = self.add(AddOp::Shl, mid, sixteen)?;
        let low = self.add(AddOp::Add, ll, mid_low)?;
        self.flags(Op::Add(AddOp::Sub), low, Some(ll), Push::C)?;
        let low_carry = self.truth(Sense::SET)?;
        let mid_high = self.add(AddOp::Shr, mid, sixteen)?;
        let high = self.add(AddOp::Add, hh, mid_high)?;
        let high = self.add(AddOp::Add, high, carry)?;
        let high = self.add(AddOp::Add, high, low_carry)?;
        Ok((low, high))
    }

    /// `a / b` and `a % b`, unsigned, where `b` is known to be zero, which gives
    /// zeros, or a power of two.
    pub(super) fn udivmod_known(&mut self, a: Src, b: Src) -> Result<Option<(Src, Src)>, Refusal> {
        let zero = Src::Imm(imm(0)?);
        match self.literal(b) {
            Some(0) => Ok(Some((zero, zero))),
            Some(d) if d.is_power_of_two() => {
                let shift = self.i(d.trailing_zeros())?;
                let quotient = self.add(AddOp::Shr, a, shift)?;
                let mask = self.i(d - 1)?;
                let rest = self.add(AddOp::And, a, mask)?;
                Ok(Some((quotient, rest)))
            }
            _ => Ok(None),
        }
    }

    /// The single nearest `1 / b` for a word `b` that is not zero, `over` of it
    /// more: the SFU's estimate, refined once, where `b` is not known.
    pub(super) fn reciprocal(&mut self, b: Src, over: f32) -> Result<Src, Refusal> {
        if let Some(d) = self.literal(b) {
            return self.f(single((1.0 + f64::from(over)) / f64::from(d)));
        }
        let by = self.add1(AddOp::UToF, b)?;
        let estimate = self.sfu(AddOp::Recip, by)?;
        let product = self.fmul(by, estimate)?;
        let two = self.f(2.0 + over)?;
        let step = self.add(AddOp::FSub, two, product)?;
        self.fmul(estimate, step)
    }

    /// `(a, b)`, a quotient and a remainder, both zero where the divisor `by`
    /// is.
    pub(super) fn unless_by_zero(
        &mut self,
        by: Src,
        (a, b): (Src, Src),
    ) -> Result<(Src, Src), Refusal> {
        if self.literal(by).is_some_and(|by| by != 0) {
            return Ok((a, b));
        }
        let zero = Src::Imm(imm(0)?);
        self.zero_test(by)?;
        Ok((self.pick(zero, a)?, self.pick(zero, b)?))
    }

    /// `a / b` and `a % b`, unsigned: both zero for a zero divisor. Two
    /// quotients through singles, the first of `a` and the second of what that
    /// leaves, each taken a little short ([`SHORT`]) and so never over: the
    /// first leaves the divisor and 2<sup>13</sup> at most, and the second less
    /// than two divisors.
    pub(super) fn udivmod(&mut self, a: Src, b: Src) -> Result<(Src, Src), Refusal> {
        if let Some(known) = self.udivmod_known(a, b)? {
            return Ok(known);
        }
        let share = self.reciprocal(b, SHORT)?;
        let part = |sel: &mut Self, of: Src| {
            let dividend = sel.add1(AddOp::UToF, of)?;
            let quotient = sel.fmul(dividend, share)?;
            let quotient = sel.add1(AddOp::FToUz, quotient)?;
            let taken = sel.imul(quotient, b)?;
            Ok::<_, Refusal>((quotient, sel.add(AddOp::Sub, of, taken)?))
        };
        let (first, rest) = part(self, a)?;
        let (second, rest) = part(self, rest)?;
        let quotient = self.add(AddOp::Add, first, second)?;
        let next = self.add(AddOp::Add, quotient, Src::Imm(imm(1)?))?;
        let less = self.temp()?;
        let mut last = MInst::alu(
            Op::Add(AddOp::Sub),
            Some(Loc::Temp(less)),
            Some(rest),
            Some(b),
        );
        last.push = Push::C;
        self.emit(last)?;
        let quotient = self.pick(quotient, next)?;
        let rest = self.pick(rest, Src::Loc(Loc::Temp(less)))?;
        self.unless_by_zero(b, (quotient, rest))
    }

    /// `|x|` of a signed integer: the greater of it and its negative.
    pub(super) fn iabs(&mut self, x: Src) -> Result<Src, Refusal> {
        if let Some(word) = self.literal(x) {
            return self.i(word.cast_signed().unsigned_abs());
        }
        let negative = self.add1(AddOp::Neg, x)?;
        self.add(AddOp::Max, x, negative)
    }

    /// `x` negated where `negate`'s word is all ones.
    fn apply_sign(&mut self, x: Src, negate: Src) -> Result<Src, Refusal> {
        let flipped = self.add(AddOp::Xor, x, negate)?;
        self.add(AddOp::Sub, flipped, negate)
    }

    /// `a` divided by `b` as `op` says, both signed, their magnitudes divided
    /// by `divided`.
    pub(super) fn signed_div(
        &mut self,
        op: Op2,
        (a, b): (Src, Src),
        divided: impl FnOnce(&mut Self, Src, Src) -> Result<(Src, Src), Refusal>,
    ) -> Result<Src, Refusal> {
        let thirty_one = self.i(31)?;
        let (aa, ab) = (self.iabs(a)?, self.iabs(b)?);
        let (q, r) = divided(self, aa, ab)?;
        let sa = self.add(AddOp::Asr, a, thirty_one)?;
        let sb = self.add(AddOp::Asr, b, thirty_one)?;
        match op {
            Op2::SDiv => {
                let s = self.add(AddOp::Xor, sa, sb)?;
                self.apply_sign(q, s)
            }
            Op2::SRem => self.apply_sign(r, sa),
            _ => {
                // The floored modulo takes the divisor's sign.
                let rem = self.apply_sign(r, sa)?;
                let differ = self.add(AddOp::Xor, sa, sb)?;
                self.zero_test(rem)?;
                let zero = Src::Imm(imm(0)?);
                let nonzero_sign = self.pick(zero, differ)?;
                self.zero_test(nonzero_sign)?;
                let adjusted = self.add(AddOp::Add, rem, b)?;
                self.pick(rem, adjusted)
            }
        }
    }

    /// `1 / x`, the SFU's where `x` is not known: within the bound Vulkan sets of what is
    /// made of it.
    pub(super) fn recip(&mut self, x: Src) -> Result<Src, Refusal> {
        match self.literal(x).map(|x| 1.0 / f32::from_bits(x)) {
            Some(known) if known.is_normal() => self.f(known),
            _ => self.sfu(AddOp::Recip, x),
        }
    }

    /// One over the square root of `x`, the SFU's.
    fn rsqrt(&mut self, x: Src) -> Result<Src, Refusal> {
        self.sfu(AddOp::Rsqrt, x)
    }

    pub(super) fn sqrt(&mut self, x: Src) -> Result<Src, Refusal> {
        let r = self.rsqrt(x)?;
        let s = self.fmul(x, r)?;
        // A zero, a subnormal the SFU reads as one, and infinity make the
        // product a NaN: the first two root to a zero of their sign, the last
        // to itself.
        let inf = self.i(INFINITY)?;
        let exponent = self.add(AddOp::And, x, inf)?;
        let sm = self.i(SIGN)?;
        let sign = self.add(AddOp::And, x, sm)?;
        self.zero_test(exponent)?;
        let s = self.pick(sign, s)?;
        self.flags(Op::Add(AddOp::Xor), x, Some(inf), Push::Z)?;
        self.pick(x, s)
    }

    fn exp2(&mut self, x: Src) -> Result<Src, Refusal> {
        self.sfu(AddOp::Exp, x)
    }

    pub(super) fn log2(&mut self, x: Src) -> Result<Src, Refusal> {
        self.sfu(AddOp::Log, x)
    }

    /// `sin(pi * t)`'s argument folded to `[-0.5, 0.5]`, its sign flipped for
    /// an odd turn: the SFU's sine is of `pi` times its operand.
    fn sin_turns(&mut self, t: Src) -> Result<Src, Refusal> {
        let p = self.add1(AddOp::FRound, t)?;
        let rest = self.add(AddOp::FSub, t, p)?;
        let s = self.sfu(AddOp::Sin, rest)?;
        let turns = self.add1(AddOp::FToIn, p)?;
        let thirty_one = self.i(31)?;
        let flip = self.add(AddOp::Shl, turns, thirty_one)?;
        self.add(AddOp::Xor, s, flip)
    }

    fn sin(&mut self, x: Src, cos: bool) -> Result<Src, Refusal> {
        let inv_pi = self.f(core::f32::consts::FRAC_1_PI)?;
        let mut t = self.fmul(x, inv_pi)?;
        if cos {
            let half = self.f(0.5)?;
            t = self.add(AddOp::FAdd, t, half)?;
        }
        self.sin_turns(t)
    }

    pub(super) fn div(&mut self, a: Src, b: Src) -> Result<Src, Refusal> {
        let r = self.recip(b)?;
        if self.literal(a) == Some(ONE) {
            return Ok(r);
        }
        self.fmul(a, r)
    }

    /// `atan(x)` over all reals: a polynomial on `[-1, 1]`, and
    /// `pi/2 - atan(1/x)` beyond.
    fn atan(&mut self, x: Src) -> Result<Src, Refusal> {
        let m = self.i(MAGNITUDE)?;
        let ax = self.add(AddOp::And, x, m)?;
        let one = self.f(1.0)?;
        let inv = self.recip(ax)?;
        let beyond = self.fcmp(Relation::Greater, true, ax, one)?;
        let z = self.choose(beyond, inv, ax)?;
        let zz = self.fmul(z, z)?;
        // Hastings' odd polynomial for [-1, 1], within 1e-5 of atan: far
        // inside the 4096 ULP Vulkan allows.
        let coefficients = [
            0.052_653_3_f32,
            -0.116_432_1,
            0.193_543_5,
            -0.332_623_4,
            0.999_977_2,
        ];
        let mut acc = self.f(-0.011_721_2)?;
        for c in coefficients {
            let p = self.fmul(acc, zz)?;
            let cv = self.f(c)?;
            acc = self.add(AddOp::FAdd, p, cv)?;
        }
        let at = self.fmul(acc, z)?;
        let half_pi = self.f(core::f32::consts::FRAC_PI_2)?;
        let reflected = self.add(AddOp::FSub, half_pi, at)?;
        let beyond = self.fcmp(Relation::Greater, true, ax, one)?;
        let magnitude = self.choose(beyond, reflected, at)?;
        let sign_mask = self.i(SIGN)?;
        let sign = self.add(AddOp::And, x, sign_mask)?;
        self.add(AddOp::Or, magnitude, sign)
    }

    fn atan2(&mut self, y: Src, x: Src) -> Result<Src, Refusal> {
        let q = self.div(y, x)?;
        let base = self.atan(q)?;
        let pi = self.f(core::f32::consts::PI)?;
        let zero = self.f(0.0)?;
        // x < 0 shifts by pi toward y's sign.
        let sign_mask = self.i(SIGN)?;
        let ysign = self.add(AddOp::And, y, sign_mask)?;
        let shift = self.add(AddOp::Or, pi, ysign)?;
        let shifted = self.add(AddOp::FAdd, base, shift)?;
        let left = self.fcmp(Relation::Less, true, x, zero)?;
        let r = self.choose(left, shifted, base)?;
        // x == 0: +-pi/2 by y's sign, where the quotient is no number.
        let half_pi = self.f(core::f32::consts::FRAC_PI_2)?;
        let vertical = self.add(AddOp::Or, half_pi, ysign)?;
        let upright = self.fcmp(Relation::Equal, true, x, zero)?;
        self.choose(upright, vertical, r)
    }

    fn exp(&mut self, x: Src) -> Result<Src, Refusal> {
        let k = self.f(core::f32::consts::LOG2_E)?;
        let t = self.fmul(x, k)?;
        self.exp2(t)
    }

    fn ln(&mut self, x: Src) -> Result<Src, Refusal> {
        let l = self.log2(x)?;
        let k = self.f(core::f32::consts::LN_2)?;
        self.fmul(l, k)
    }

    /// `x`, a float of `num`, negated.
    fn negated(&mut self, num: Num, x: Src) -> Result<Src, Refusal> {
        let s = self.i(fields(num).sign)?;
        self.add(AddOp::Xor, x, s)
    }

    /// The single-component float function `op` of a word of `num`: of its
    /// bits alone where they say it, else of the single it is.
    fn float1(&mut self, op: Op1, num: Num, x: Src) -> Result<Src, Refusal> {
        match op {
            Op1::FNegate => self.negated(num, x),
            Op1::FAbs => self.magnitude(num, x),
            Op1::IsNan => {
                self.nan_test_of(num, x)?;
                self.truth(Sense::SET)
            }
            Op1::IsInf => {
                let abs = self.magnitude(num, x)?;
                let inf = self.i(fields(num).infinity)?;
                self.flags(Op::Add(AddOp::Xor), abs, Some(inf), Push::Z)?;
                self.truth(Sense::SET)
            }
            _ => {
                let x = self.single_of(num, x)?;
                let r = self.single1(op, x)?;
                self.rounded(num, r)
            }
        }
    }

    /// The function `op` of the single `x`.
    #[expect(clippy::too_many_lines, reason = "one arm per function")]
    fn single1(&mut self, op: Op1, x: Src) -> Result<Src, Refusal> {
        let half = || 0.5f32;
        Ok(match op {
            Op1::Trunc => {
                let r = self.add1(AddOp::FTrunc, x)?;
                self.nan_to_zero(r)?
            }
            Op1::Floor => {
                let r = self.add1(AddOp::FFloor, x)?;
                self.nan_to_zero(r)?
            }
            Op1::Ceil => {
                let r = self.add1(AddOp::FCeil, x)?;
                self.nan_to_zero(r)?
            }
            Op1::RoundEven => {
                let r = self.add1(AddOp::FRound, x)?;
                self.nan_to_zero(r)?
            }
            Op1::Round => {
                // Halves toward positive infinity, decided on x - floor(x).
                let down = self.add1(AddOp::FFloor, x)?;
                let rest = self.add(AddOp::FSub, x, down)?;
                let hv = self.f(half())?;
                let one = self.f(1.0)?;
                let up = self.add(AddOp::FAdd, down, one)?;
                let half_up = self.fcmp(Relation::GreaterEqual, true, rest, hv)?;
                let r = self.choose(half_up, up, down)?;
                self.nan_to_zero(r)?
            }
            Op1::Fract => {
                let down = self.add1(AddOp::FFloor, x)?;
                self.add(AddOp::FSub, x, down)?
            }
            Op1::FSign => {
                let zero = self.f(0.0)?;
                let one = self.i(ONE)?;
                let s = self.i(SIGN)?;
                let neg = self.add(AddOp::Or, one, s)?;
                let negative = self.fcmp(Relation::Less, true, x, zero)?;
                let r = self.choose(negative, neg, zero)?;
                let positive = self.fcmp(Relation::Greater, true, x, zero)?;
                self.choose(positive, one, r)?
            }
            Op1::Radians => {
                let k = self.f(core::f32::consts::PI / 180.0)?;
                self.fmul(x, k)?
            }
            Op1::Degrees => {
                let k = self.f(180.0 / core::f32::consts::PI)?;
                self.fmul(x, k)?
            }
            Op1::Sin => self.sin(x, false)?,
            Op1::Cos => self.sin(x, true)?,
            Op1::Tan => {
                let s = self.sin(x, false)?;
                let c = self.sin(x, true)?;
                self.div(s, c)?
            }
            Op1::Atan => self.atan(x)?,
            Op1::Asin | Op1::Acos => {
                let one = self.f(1.0)?;
                let xx = self.fmul(x, x)?;
                let rest = self.add(AddOp::FSub, one, xx)?;
                let root = self.sqrt(rest)?;
                if op == Op1::Asin {
                    self.atan2(x, root)?
                } else {
                    self.atan2(root, x)?
                }
            }
            Op1::Sinh | Op1::Cosh | Op1::Tanh => {
                let e = self.exp(x)?;
                let one = self.f(1.0)?;
                let inv = self.div(one, e)?;
                let half = self.f(0.5)?;
                match op {
                    Op1::Sinh => {
                        let d = self.add(AddOp::FSub, e, inv)?;
                        self.fmul(d, half)?
                    }
                    Op1::Cosh => {
                        let s = self.add(AddOp::FAdd, e, inv)?;
                        self.fmul(s, half)?
                    }
                    _ => {
                        let d = self.add(AddOp::FSub, e, inv)?;
                        let s = self.add(AddOp::FAdd, e, inv)?;
                        let t = self.div(d, s)?;
                        // Past the exponential's range the ratio is +-1.
                        let ten = self.f(10.0)?;
                        let m = self.i(MAGNITUDE)?;
                        let ax = self.add(AddOp::And, x, m)?;
                        let sm = self.i(SIGN)?;
                        let sign = self.add(AddOp::And, x, sm)?;
                        let unit = self.add(AddOp::Or, one, sign)?;
                        let far = self.fcmp(Relation::Greater, true, ax, ten)?;
                        self.choose(far, unit, t)?
                    }
                }
            }
            Op1::Asinh | Op1::Acosh => {
                let one = self.f(1.0)?;
                let xx = self.fmul(x, x)?;
                let inner = if op == Op1::Asinh {
                    self.add(AddOp::FAdd, xx, one)?
                } else {
                    self.add(AddOp::FSub, xx, one)?
                };
                let root = self.sqrt(inner)?;
                let sum = self.add(AddOp::FAdd, x, root)?;
                self.ln(sum)?
            }
            Op1::Atanh => {
                let one = self.f(1.0)?;
                let up = self.add(AddOp::FAdd, one, x)?;
                let down = self.add(AddOp::FSub, one, x)?;
                let q = self.div(up, down)?;
                let l = self.ln(q)?;
                let h = self.f(0.5)?;
                self.fmul(l, h)?
            }
            Op1::Exp => self.exp(x)?,
            Op1::Log => self.ln(x)?,
            Op1::Exp2 => self.exp2(x)?,
            Op1::Log2 => self.log2(x)?,
            Op1::Sqrt => self.sqrt(x)?,
            Op1::InverseSqrt => self.rsqrt(x)?,
            _ => return Err(Refusal::Malformed),
        })
    }

    /// The single-component integer function `op`.
    pub(super) fn int1(&mut self, op: Op1, x: Src) -> Result<Src, Refusal> {
        Ok(match op {
            Op1::SNegate => self.add1(AddOp::Neg, x)?,
            Op1::Not => self.add1(AddOp::Not, x)?,
            Op1::LogicalNot => {
                let one = Src::Imm(imm(1)?);
                self.add(AddOp::Xor, x, one)?
            }
            Op1::SAbs => self.iabs(x)?,
            Op1::SSign => {
                let thirty_one = self.i(31)?;
                let neg = self.add(AddOp::Asr, x, thirty_one)?;
                self.zero_test(x)?;
                let zero = Src::Imm(imm(0)?);
                let one = Src::Imm(imm(1)?);
                let pos = self.add(AddOp::Or, neg, one)?;
                self.pick(zero, pos)?
            }
            Op1::BitCount => self.popcount(x)?,
            Op1::BitReverse => self.bit_reverse(x)?,
            Op1::FindILsb => {
                // The lowest set bit alone, then its place by leading zeros.
                let neg = self.add1(AddOp::Neg, x)?;
                let lowest = self.add(AddOp::And, x, neg)?;
                let lz = self.add1(AddOp::Clz, lowest)?;
                let thirty_one = self.i(31)?;
                let at = self.add(AddOp::Sub, thirty_one, lz)?;
                self.zero_test(x)?;
                let none = self.i(u32::MAX)?;
                self.pick(none, at)?
            }
            Op1::FindUMsb => {
                let lz = self.add1(AddOp::Clz, x)?;
                let thirty_one = self.i(31)?;
                self.add(AddOp::Sub, thirty_one, lz)?
            }
            Op1::FindSMsb => {
                let thirty_one = self.i(31)?;
                let s = self.add(AddOp::Asr, x, thirty_one)?;
                let v = self.add(AddOp::Xor, x, s)?;
                let lz = self.add1(AddOp::Clz, v)?;
                self.add(AddOp::Sub, thirty_one, lz)?
            }
            _ => return Err(Refusal::Malformed),
        })
    }

    fn popcount(&mut self, x: Src) -> Result<Src, Refusal> {
        let one = Src::Imm(imm(1)?);
        let two = Src::Imm(imm(2)?);
        let four = Src::Imm(imm(4)?);
        let m1 = self.i(0x5555_5555)?;
        let m2 = self.i(0x3333_3333)?;
        let m4 = self.i(0x0f0f_0f0f)?;
        let s = self.add(AddOp::Shr, x, one)?;
        let s = self.add(AddOp::And, s, m1)?;
        let v = self.add(AddOp::Sub, x, s)?;
        let a = self.add(AddOp::And, v, m2)?;
        let b = self.add(AddOp::Shr, v, two)?;
        let b = self.add(AddOp::And, b, m2)?;
        let v = self.add(AddOp::Add, a, b)?;
        let s = self.add(AddOp::Shr, v, four)?;
        let v = self.add(AddOp::Add, v, s)?;
        let v = self.add(AddOp::And, v, m4)?;
        let eight = self.i(8)?;
        let sixteen = self.i(16)?;
        let s = self.add(AddOp::Shr, v, eight)?;
        let v = self.add(AddOp::Add, v, s)?;
        let s = self.add(AddOp::Shr, v, sixteen)?;
        let v = self.add(AddOp::Add, v, s)?;
        let m = self.i(0x3f)?;
        self.add(AddOp::And, v, m)
    }

    fn bit_reverse(&mut self, x: Src) -> Result<Src, Refusal> {
        let sixteen = self.i(16)?;
        let mut v = self.add(AddOp::Ror, x, sixteen)?;
        for (shift, mask) in [
            (8u32, 0x00ff_00ffu32),
            (4, 0x0f0f_0f0f),
            (2, 0x3333_3333),
            (1, 0x5555_5555),
        ] {
            let s = self.i(shift)?;
            let m = self.i(mask)?;
            let lo = self.add(AddOp::And, v, m)?;
            let lo = self.add(AddOp::Shl, lo, s)?;
            let hi = self.add(AddOp::Shr, v, s)?;
            let hi = self.add(AddOp::And, hi, m)?;
            v = self.add(AddOp::Or, lo, hi)?;
        }
        Ok(v)
    }

    pub(super) fn map1(
        &mut self,
        op: Op1,
        num: Num,
        count: u32,
        dst: Reg,
        a: Reg,
    ) -> Result<(), Refusal> {
        let k = kind(num)?;
        for c in 0..count {
            let made = match (k, num) {
                (_, Num::I16) => self.narrow1(op, a, c)?,
                (Kind::Float, _) => {
                    let x = self.src(a, c)?;
                    Made::Whole(self.float1(op, num, x)?)
                }
                (Kind::Int, _) => {
                    let x = self.src(a, c)?;
                    Made::Whole(self.int1(op, x)?)
                }
            };
            self.put(dst, c, made)?;
        }
        Ok(())
    }

    /// `x`, a float of `num`, as a float operation reads it, a subnormal
    /// flushed to a zero of its sign: no half is a subnormal single.
    fn flushed(&mut self, num: Num, x: Src) -> Result<Src, Refusal> {
        if num == Num::F16 {
            return Ok(x);
        }
        // A product by one is folded to what it is of, which keeps one.
        self.add(AddOp::FMin, x, x)
    }

    /// GLSL's minimum or maximum of singles, as [`Self::fminmax_of`] has it.
    pub(super) fn fminmax(&mut self, x: Src, y: Src, max: bool) -> Result<Src, Refusal> {
        self.fminmax_of(Num::F32, x, y, max)
    }

    /// GLSL's minimum or maximum of floats of `num`: `y` where it is the lesser
    /// (greater), else `x`. The comparison reads a subnormal as a zero, so a
    /// selection answered as a result is [`Self::flushed`] the same way.
    fn fminmax_of(&mut self, num: Num, x: Src, y: Src, max: bool) -> Result<Src, Refusal> {
        let (left, right) = (self.single_of(num, x)?, self.single_of(num, y)?);
        let other = if max {
            self.fcmp(Relation::Less, true, left, right)?
        } else {
            self.fcmp(Relation::Less, true, right, left)?
        };
        self.choose(other, y, x)
    }

    /// The lesser (greater) of the singles `x` and `y` as the hardware picks it, which
    /// answers either where one is a `NaN`: GLSL leaves which open.
    pub(super) fn least(&mut self, x: Src, y: Src, max: bool) -> Result<Src, Refusal> {
        if x == y {
            return self.flushed(Num::F32, x);
        }
        self.add(if max { AddOp::FMax } else { AddOp::FMin }, x, y)
    }

    /// GLSL's numeric minimum or maximum of floats of `num`: of a `NaN` and a
    /// number, the number.
    fn nminmax(&mut self, num: Num, x: Src, y: Src, max: bool) -> Result<Src, Refusal> {
        let r = self.fminmax_of(num, x, y, max)?;
        self.nan_test_of(num, y)?;
        let r = self.pick(x, r)?;
        self.nan_test_of(num, x)?;
        self.pick(y, r)
    }

    /// The function `op` of `x` and `y`, words of `num`.
    fn float2(&mut self, op: Op2, num: Num, x: Src, y: Src) -> Result<Src, Refusal> {
        let max = matches!(op, Op2::FMax | Op2::NMax);
        let chosen = match op {
            Op2::FMin | Op2::FMax if num == Num::F32 => return self.least(x, y, max),
            Op2::FMin | Op2::FMax => self.fminmax_of(num, x, y, max)?,
            Op2::NMin | Op2::NMax => self.nminmax(num, x, y, max)?,
            _ => {
                let (x, y) = (self.single_of(num, x)?, self.single_of(num, y)?);
                let r = self.single2(op, x, y)?;
                return self.rounded(num, r);
            }
        };
        self.flushed(num, chosen)
    }

    /// The function `op` of the singles `x` and `y`.
    fn single2(&mut self, op: Op2, x: Src, y: Src) -> Result<Src, Refusal> {
        Ok(match op {
            Op2::FAdd => self.add(AddOp::FAdd, x, y)?,
            Op2::FSub => self.add(AddOp::FSub, x, y)?,
            Op2::FMul => self.fmul(x, y)?,
            Op2::FDiv => self.div(x, y)?,
            Op2::FRem | Op2::FMod => {
                let q = self.div(x, y)?;
                let whole = if op == Op2::FRem {
                    self.add1(AddOp::FTrunc, q)?
                } else {
                    self.add1(AddOp::FFloor, q)?
                };
                let back = self.fmul(whole, y)?;
                self.add(AddOp::FSub, x, back)?
            }
            Op2::Atan2 => self.atan2(x, y)?,
            Op2::Pow => {
                let l = self.log2(x)?;
                let p = self.fmul(y, l)?;
                self.exp2(p)?
            }
            Op2::Step => {
                let zero = self.f(0.0)?;
                let one = self.f(1.0)?;
                let below = self.fcmp(Relation::Less, true, y, x)?;
                self.choose(below, zero, one)?
            }
            _ => return Err(Refusal::Malformed),
        })
    }

    pub(super) fn map2(
        &mut self,
        op: Op2,
        num: Num,
        count: u32,
        dst: Reg,
        a: Reg,
        b: Reg,
    ) -> Result<(), Refusal> {
        let k = kind(num)?;
        for c in 0..count {
            if num == Num::I16 {
                let made = self.narrow2(op, (a, b), c)?;
                self.put(dst, c, made)?;
                continue;
            }
            let x = self.src(a, c)?;
            let r = match op {
                Op2::IAdd => {
                    let y = self.src(b, c)?;
                    self.add(AddOp::Add, x, y)?
                }
                Op2::ISub => {
                    let y = self.src(b, c)?;
                    self.add(AddOp::Sub, x, y)?
                }
                Op2::IMul => {
                    let y = self.src(b, c)?;
                    self.imul(x, y)?
                }
                Op2::UDiv | Op2::UMod => {
                    let y = self.src(b, c)?;
                    let (q, r) = self.udivmod(x, y)?;
                    if op == Op2::UDiv {
                        q
                    } else {
                        r
                    }
                }
                Op2::SDiv | Op2::SRem | Op2::SMod => {
                    let y = self.src(b, c)?;
                    self.signed_div(op, (x, y), Self::udivmod)?
                }
                Op2::BitAnd | Op2::LogicalAnd => {
                    let y = self.src(b, c)?;
                    self.add(AddOp::And, x, y)?
                }
                Op2::BitOr | Op2::LogicalOr => {
                    let y = self.src(b, c)?;
                    self.add(AddOp::Or, x, y)?
                }
                Op2::BitXor | Op2::LogicalNotEqual => {
                    let y = self.src(b, c)?;
                    self.add(AddOp::Xor, x, y)?
                }
                Op2::LogicalEqual => {
                    let y = self.src(b, c)?;
                    let d = self.add(AddOp::Xor, x, y)?;
                    let one = Src::Imm(imm(1)?);
                    self.add(AddOp::Xor, d, one)?
                }
                Op2::UMin | Op2::UMax | Op2::SMin | Op2::SMax => {
                    let y = self.src(b, c)?;
                    let inst = match op {
                        Op2::UMin => AddOp::UMin,
                        Op2::UMax => AddOp::UMax,
                        Op2::SMin => AddOp::Min,
                        _ => AddOp::Max,
                    };
                    self.add(inst, x, y)?
                }
                _ if k == Kind::Float => {
                    let y = self.src(b, c)?;
                    self.float2(op, num, x, y)?
                }
                _ => return Err(Refusal::Malformed),
            };
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the IR instruction's own operands"
    )]
    pub(super) fn map3(
        &mut self,
        op: Op3,
        num: Num,
        count: u32,
        dst: Reg,
        a: Reg,
        b: Reg,
        c3: Reg,
    ) -> Result<(), Refusal> {
        kind(num)?;
        for c in 0..count {
            if num == Num::I16 {
                let made = self.narrow3(op, (a, b, c3), c)?;
                self.put(dst, c, made)?;
                continue;
            }
            let (x, y, z) = (self.src(a, c)?, self.src(b, c)?, self.src(c3, c)?);
            let r = match op {
                Op3::FClamp if num == Num::F32 => {
                    let lo = self.least(x, y, true)?;
                    self.least(lo, z, false)?
                }
                Op3::FClamp => {
                    let lo = self.fminmax_of(num, x, y, true)?;
                    let r = self.fminmax_of(num, lo, z, false)?;
                    self.flushed(num, r)?
                }
                Op3::NClamp => {
                    let lo = self.nminmax(num, x, y, true)?;
                    let r = self.nminmax(num, lo, z, false)?;
                    self.flushed(num, r)?
                }
                Op3::UClamp => {
                    let lo = self.add(AddOp::UMax, x, y)?;
                    self.add(AddOp::UMin, lo, z)?
                }
                Op3::SClamp => {
                    let lo = self.add(AddOp::Max, x, y)?;
                    self.add(AddOp::Min, lo, z)?
                }
                Op3::FMix | Op3::SmoothStep | Op3::Fma => {
                    let x = self.single_of(num, x)?;
                    let y = self.single_of(num, y)?;
                    let z = self.single_of(num, z)?;
                    let r = self.single3(op, x, y, z)?;
                    self.rounded(num, r)?
                }
            };
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
        }
        Ok(())
    }

    /// The function `op` of the singles `x`, `y` and `z`.
    fn single3(&mut self, op: Op3, x: Src, y: Src, z: Src) -> Result<Src, Refusal> {
        Ok(match op {
            Op3::FMix => {
                let one = self.f(1.0)?;
                let inv = self.add(AddOp::FSub, one, z)?;
                let p = self.fmul(x, inv)?;
                let q = self.fmul(y, z)?;
                self.add(AddOp::FAdd, p, q)?
            }
            Op3::SmoothStep => {
                let span = match (self.literal(x), self.literal(y)) {
                    (Some(from), Some(to)) => f32::from_bits(to) - f32::from_bits(from),
                    _ => 0.0,
                };
                let past = self.add(AddOp::FSub, z, x)?;
                let zero = self.f(0.0)?;
                let one = self.f(1.0)?;
                let t = if span.is_normal() {
                    let span = self.f(span)?;
                    self.div(past, span)?
                } else {
                    let span = self.add(AddOp::FSub, y, x)?;
                    let t = self.div(past, span)?;
                    self.nan_to_zero(t)?
                };
                let t = self.least(t, zero, true)?;
                let t = self.least(t, one, false)?;
                let two = self.f(2.0)?;
                let three = self.f(3.0)?;
                let tt = self.fmul(t, t)?;
                let twice = self.fmul(two, t)?;
                let rest = self.add(AddOp::FSub, three, twice)?;
                self.fmul(tt, rest)?
            }
            Op3::Fma => {
                let p = self.fmul(x, y)?;
                self.add(AddOp::FAdd, p, z)?
            }
            _ => return Err(Refusal::Malformed),
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the IR instruction's own operands"
    )]
    pub(super) fn shift(
        &mut self,
        op: Shift,
        num: Num,
        by: Num,
        count: u32,
        dst: Reg,
        a: Reg,
        b: Reg,
    ) -> Result<(), Refusal> {
        kind(num)?;
        kind(by)?;
        let zero = Src::Imm(imm(0)?);
        for c in 0..count {
            let y = self.src(b, c)?;
            // A count of the width or more gives zero.
            let known = self.literal(y);
            if known.is_some_and(|count| count >= num.bits()) {
                self.put(dst, c, Made::Whole(zero))?;
                continue;
            }
            let shifted = if num == Num::I16 {
                self.narrow_shift(op, (a, c), y)?
            } else {
                let x = self.src(a, c)?;
                let inst = match op {
                    Shift::Left => AddOp::Shl,
                    Shift::RightLogical => AddOp::Shr,
                    Shift::RightArithmetic => AddOp::Asr,
                };
                Made::Whole(self.add(inst, x, y)?)
            };
            let made = if known.is_some() {
                shifted
            } else {
                let width = self.i(num.bits())?;
                self.flags(Op::Add(AddOp::Sub), y, Some(width), Push::C)?;
                match shifted {
                    Made::Whole(r) => Made::Whole(self.pick(r, zero)?),
                    Made::Low(r) => Made::Low(self.pick(r, zero)?),
                }
            };
            self.put(dst, c, made)?;
        }
        Ok(())
    }

    pub(super) fn compare(
        &mut self,
        op: Cmp,
        num: Num,
        count: u32,
        dst: Reg,
        a: Reg,
        b: Reg,
    ) -> Result<(), Refusal> {
        kind(num)?;
        for c in 0..count {
            let sense = if let Cmp::Float { relation, ordered } = op {
                let (x, y) = (self.single(num, a, c)?, self.single(num, b, c)?);
                self.fcmp(relation, ordered, x, y)?
            } else {
                let (x, y) = if num == Num::I16 {
                    let signed = matches!(
                        op,
                        Cmp::SLess | Cmp::SLessEqual | Cmp::SGreater | Cmp::SGreaterEqual
                    );
                    self.narrow_compared(signed, (a, b), c)?
                } else {
                    (self.src(a, c)?, self.src(b, c)?)
                };
                self.icmp(op, x, y)?
            };
            let r = self.truth(sense)?;
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
        }
        Ok(())
    }

    /// The single `x` converted to an integer of `bits` bits, extended into its
    /// word: saturated at the bounds, `NaN` as zero, truncated between.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a bound past a single's precision rounds to the power of two it is one short of"
    )]
    fn float_to_int(&mut self, x: Src, signed: bool, bits: u32) -> Result<Src, Refusal> {
        let most = u32::MAX >> (32 - bits + u32::from(signed));
        let high = self.f(most as f32)?;
        let most = self.i(most)?;
        if signed {
            let least = i32::MIN >> (32 - bits);
            let low = self.f(least as f32)?;
            let least = self.i(least.cast_unsigned())?;
            let t = self.add1(AddOp::FToIz, x)?;
            let under = self.fcmp(Relation::LessEqual, true, x, low)?;
            let t = self.choose(under, least, t)?;
            let over = self.fcmp(Relation::GreaterEqual, true, x, high)?;
            let t = self.choose(over, most, t)?;
            self.nan_test(x)?;
            self.pick(Src::Imm(imm(0)?), t)
        } else {
            let zero_f = self.f(0.0)?;
            let t = self.add1(AddOp::FToUz, x)?;
            let none = self.fcmp(Relation::LessEqual, false, x, zero_f)?;
            let zero = Src::Imm(imm(0)?);
            let t = self.choose(none, zero, t)?;
            let over = self.fcmp(Relation::GreaterEqual, true, x, high)?;
            self.choose(over, most, t)
        }
    }

    /// The single `x` as the nearest half and back, a half no normal one is
    /// flushed to a zero of its sign.
    fn quantize(&mut self, x: Src) -> Result<Src, Refusal> {
        let half = self.rounded(Num::F16, x)?;
        let back = self.unpack_half(half, false)?;
        let sign_mask = self.i(SIGN)?;
        let sign = self.add(AddOp::And, x, sign_mask)?;
        let exponent = self.i(fields(Num::F16).infinity)?;
        self.flags(Op::Add(AddOp::And), half, Some(exponent), Push::Z)?;
        self.pick(sign, back)
    }

    /// Component `c` of `a`, a Boolean or an integer of `from`, converted by
    /// `op` to a word of `to`.
    fn convert_integer(
        &mut self,
        op: Conv,
        (from, to): (Num, Num),
        a: Reg,
        c: u32,
    ) -> Result<Made, Refusal> {
        if from == Num::Bool || to == Num::Bool {
            let x = self.src(a, c)?;
            return Ok(Made::Whole(self.add(AddOp::And, x, Src::Imm(imm(1)?))?));
        }
        Ok(match (op, to) {
            (_, Num::I16) => Made::Low(self.low_half(a, c)?),
            (Conv::Signed, _) => Made::Whole(self.extended(from, a, c)?),
            _ => Made::Whole(self.src(a, c)?),
        })
    }

    pub(super) fn convert(
        &mut self,
        op: Conv,
        from: Num,
        to: Num,
        count: u32,
        dst: Reg,
        a: Reg,
    ) -> Result<(), Refusal> {
        kind(from)?;
        kind(to)?;
        for c in 0..count {
            let made = match op {
                Conv::FloatToUnsigned | Conv::FloatToSigned => match self.copy_of(a, c) {
                    // A place in a frame is less than any integer holds.
                    Some(Copied::Column) => Made::Whole(self.add0(AddOp::XCd)?),
                    Some(Copied::Row) => Made::Whole(self.add0(AddOp::YCd)?),
                    _ => {
                        let x = self.single(from, a, c)?;
                        let signed = op == Conv::FloatToSigned;
                        let r = self.float_to_int(x, signed, to.bits())?;
                        if signed && to == Num::I16 {
                            Made::Low(r)
                        } else {
                            Made::Whole(r)
                        }
                    }
                },
                Conv::SignedToFloat => {
                    let x = self.extended(from, a, c)?;
                    let r = self.add1(AddOp::IToF, x)?;
                    Made::Whole(self.rounded(to, r)?)
                }
                Conv::UnsignedToFloat => {
                    let x = self.src(a, c)?;
                    let r = if from == Num::Bool {
                        let one = self.f(1.0)?;
                        let one = self.rounded(to, one)?;
                        self.zero_test(x)?;
                        self.pick(Src::Imm(imm(0)?), one)?
                    } else {
                        let r = self.add1(AddOp::UToF, x)?;
                        self.rounded(to, r)?
                    };
                    Made::Whole(r)
                }
                Conv::Unsigned | Conv::Signed => self.convert_integer(op, (from, to), a, c)?,
                Conv::Float => {
                    let x = self.single(from, a, c)?;
                    Made::Whole(self.rounded(to, x)?)
                }
                Conv::FloatTowardZero => {
                    let x = self.single(from, a, c)?;
                    // Every half is a single.
                    Made::Whole(if to == Num::F16 {
                        self.rounded_toward_zero(x)?
                    } else {
                        x
                    })
                }
                Conv::QuantizeToF16 => {
                    let x = self.src(a, c)?;
                    Made::Whole(self.quantize(x)?)
                }
            };
            self.put(dst, c, made)?;
        }
        Ok(())
    }

    pub(super) fn select_value(
        &mut self,
        dst: Reg,
        cond: Reg,
        a: Reg,
        b: Reg,
        words: u32,
        per: u32,
    ) -> Result<(), Refusal> {
        if per == 0 {
            return Err(Refusal::Malformed);
        }
        for w in 0..words {
            let decider = if per == words { 0 } else { w / per };
            let cv = self.src(cond, decider)?;
            let (x, y) = (self.src(a, w)?, self.src(b, w)?);
            self.zero_test(cv)?;
            let r = self.pick(y, x)?;
            let d = Self::dst(dst, w)?;
            self.mov(d, r, false)?;
        }
        Ok(())
    }

    pub(super) fn any_all(
        &mut self,
        all: bool,
        count: u32,
        dst: Reg,
        a: Reg,
    ) -> Result<(), Refusal> {
        let mut acc = self.src(a, 0)?;
        for c in 1..count {
            let x = self.src(a, c)?;
            acc = self.add(if all { AddOp::And } else { AddOp::Or }, acc, x)?;
        }
        let d = Self::dst(dst, 0)?;
        self.mov(d, acc, false)
    }

    /// The single `r` as component `k` of `dst`, a float of `num`.
    fn give_float(&mut self, dst: Reg, k: u32, num: Num, r: Src) -> Result<(), Refusal> {
        let r = self.rounded(num, r)?;
        let d = Self::dst(dst, k)?;
        self.mov(d, r, false)
    }

    /// The sum, a single, of the products of `n` components of `a` and `b`,
    /// floats of `num`, each reached from its first by its stride.
    fn dot(
        &mut self,
        num: Num,
        (a, b): (Reg, Reg),
        n: u32,
        (sa, sb): (u32, u32),
        (oa, ob): (u32, u32),
    ) -> Result<Src, Refusal> {
        let mut acc = None;
        for k in 0..n {
            let x = self.single(num, a, oa + k * sa)?;
            let y = self.single(num, b, ob + k * sb)?;
            let p = self.fmul(x, y)?;
            acc = Some(match acc {
                None => p,
                Some(s) => self.add(AddOp::FAdd, s, p)?,
            });
        }
        acc.ok_or(Refusal::Malformed)
    }

    #[expect(clippy::too_many_lines, reason = "one arm per operation")]
    pub(super) fn linear(
        &mut self,
        op: Linear,
        num: Num,
        dst: Reg,
        a: Reg,
        b: Reg,
        c: Reg,
    ) -> Result<(), Refusal> {
        if kind(num)? != Kind::Float {
            return Err(Refusal::Malformed);
        }
        match op {
            Linear::Scale { count } => {
                let s = self.single(num, b, 0)?;
                for k in 0..count {
                    let x = self.single(num, a, k)?;
                    let r = self.fmul(x, s)?;
                    self.give_float(dst, k, num, r)?;
                }
            }
            Linear::Dot { n } => {
                let r = self.dot(num, (a, b), n, (1, 1), (0, 0))?;
                self.give_float(dst, 0, num, r)?;
            }
            Linear::MatrixVector { rows, cols } => {
                // Column-major: element (r, c) at c * rows + r.
                for r in 0..rows {
                    let v = self.dot(num, (a, b), cols, (rows, 1), (r, 0))?;
                    self.give_float(dst, r, num, v)?;
                }
            }
            Linear::VectorMatrix { rows, cols } => {
                for col in 0..cols {
                    let v = self.dot(num, (a, b), rows, (1, 1), (0, col * rows))?;
                    self.give_float(dst, col, num, v)?;
                }
            }
            Linear::MatrixMatrix { rows, inner, cols } => {
                for col in 0..cols {
                    for r in 0..rows {
                        let v = self.dot(num, (a, b), inner, (rows, 1), (r, col * inner))?;
                        self.give_float(dst, col * rows + r, num, v)?;
                    }
                }
            }
            Linear::Outer { rows, cols } => {
                for col in 0..cols {
                    for r in 0..rows {
                        let x = self.single(num, a, r)?;
                        let y = self.single(num, b, col)?;
                        let v = self.fmul(x, y)?;
                        self.give_float(dst, col * rows + r, num, v)?;
                    }
                }
            }
            Linear::Transpose { rows, cols } => {
                for col in 0..cols {
                    for r in 0..rows {
                        let x = self.src(a, col * rows + r)?;
                        let d = Self::dst(dst, r * cols + col)?;
                        self.mov(d, x, false)?;
                    }
                }
            }
            Linear::Determinant { n } => {
                let words = self.square(num, a, n)?;
                let r = self.det_of(&words, n)?;
                self.give_float(dst, 0, num, r)?;
            }
            Linear::Inverse { n } => self.inverse(num, dst, a, n)?,
            Linear::Length { n } => {
                let s = self.dot(num, (a, a), n, (1, 1), (0, 0))?;
                let r = self.sqrt(s)?;
                self.give_float(dst, 0, num, r)?;
            }
            Linear::Distance { n } => {
                let mut acc = None;
                for k in 0..n {
                    let x = self.single(num, a, k)?;
                    let y = self.single(num, b, k)?;
                    let diff = self.add(AddOp::FSub, x, y)?;
                    let sq = self.fmul(diff, diff)?;
                    acc = Some(match acc {
                        None => sq,
                        Some(s) => self.add(AddOp::FAdd, s, sq)?,
                    });
                }
                let r = self.sqrt(acc.ok_or(Refusal::Malformed)?)?;
                self.give_float(dst, 0, num, r)?;
            }
            Linear::Normalize { n } => {
                let s = self.dot(num, (a, a), n, (1, 1), (0, 0))?;
                let inv = self.rsqrt(s)?;
                for k in 0..n {
                    let x = self.single(num, a, k)?;
                    let r = self.fmul(x, inv)?;
                    self.give_float(dst, k, num, r)?;
                }
            }
            Linear::Cross => {
                for (k, (i, j)) in (0u32..).zip([(1u32, 2u32), (2, 0), (0, 1)]) {
                    let (ai, aj) = (self.single(num, a, i)?, self.single(num, a, j)?);
                    let (bi, bj) = (self.single(num, b, i)?, self.single(num, b, j)?);
                    let p = self.fmul(ai, bj)?;
                    let q = self.fmul(aj, bi)?;
                    let r = self.add(AddOp::FSub, p, q)?;
                    self.give_float(dst, k, num, r)?;
                }
            }
            Linear::FaceForward { n } => {
                let dp = self.dot(num, (c, b), n, (1, 1), (0, 0))?;
                let zero = self.f(0.0)?;
                let facing = self.fcmp(Relation::Less, true, dp, zero)?;
                let keep_flag = self.truth(facing)?;
                for k in 0..n {
                    let x = self.src(a, k)?;
                    let neg = self.negated(num, x)?;
                    self.zero_test(keep_flag)?;
                    let r = self.pick(neg, x)?;
                    let d = Self::dst(dst, k)?;
                    self.mov(d, r, false)?;
                }
            }
            Linear::Reflect { n } => {
                let dp = self.dot(num, (b, a), n, (1, 1), (0, 0))?;
                let two = self.f(2.0)?;
                let s = self.fmul(two, dp)?;
                for k in 0..n {
                    let (i, nn) = (self.single(num, a, k)?, self.single(num, b, k)?);
                    let p = self.fmul(s, nn)?;
                    let r = self.add(AddOp::FSub, i, p)?;
                    self.give_float(dst, k, num, r)?;
                }
            }
            Linear::Refract { n, eta } => {
                if kind(eta)? != Kind::Float {
                    return Err(Refusal::Malformed);
                }
                let e = self.single(eta, c, 0)?;
                let ni = self.dot(num, (b, a), n, (1, 1), (0, 0))?;
                let one = self.f(1.0)?;
                let ni2 = self.fmul(ni, ni)?;
                let rest = self.add(AddOp::FSub, one, ni2)?;
                let e2 = self.fmul(e, e)?;
                let t = self.fmul(e2, rest)?;
                let k = self.add(AddOp::FSub, one, t)?;
                let root = self.sqrt(k)?;
                let eni = self.fmul(e, ni)?;
                let s = self.add(AddOp::FAdd, eni, root)?;
                let zero = self.f(0.0)?;
                let total = self.fcmp(Relation::Less, true, k, zero)?;
                let total = self.truth(total)?;
                for w in 0..n {
                    let (i, nn) = (self.single(num, a, w)?, self.single(num, b, w)?);
                    let p = self.fmul(e, i)?;
                    let q = self.fmul(s, nn)?;
                    let r = self.add(AddOp::FSub, p, q)?;
                    let r = self.rounded(num, r)?;
                    self.zero_test(total)?;
                    let r = self.pick(r, Src::Imm(imm(0)?))?;
                    let d = Self::dst(dst, w)?;
                    self.mov(d, r, false)?;
                }
            }
        }
        Ok(())
    }

    /// The elements, as singles, of the `n`-square column-major matrix of
    /// floats of `num` at `a`.
    fn square(&mut self, num: Num, a: Reg, n: u32) -> Result<Vec<Src>, Refusal> {
        let mut words = Vec::new();
        for k in 0..n * n {
            super::push(&mut words, self.single(num, a, k)?)?;
        }
        Ok(words)
    }

    /// The determinant of the `n`-square column-major matrix `m`, by cofactor
    /// expansion along its first column.
    fn det_of(&mut self, m: &[Src], n: u32) -> Result<Src, Refusal> {
        let at = |r: u32, c: u32| {
            m.get((c * n + r) as usize)
                .copied()
                .ok_or(Refusal::Malformed)
        };
        match n {
            1 => at(0, 0),
            2 => {
                let p = self.fmul(at(0, 0)?, at(1, 1)?)?;
                let q = self.fmul(at(0, 1)?, at(1, 0)?)?;
                self.add(AddOp::FSub, p, q)
            }
            _ => {
                let mut acc: Option<Src> = None;
                for r in 0..n {
                    let mut minor = Vec::new();
                    for c in 1..n {
                        for rr in 0..n {
                            if rr != r {
                                super::push(&mut minor, at(rr, c)?)?;
                            }
                        }
                    }
                    let sub = self.det_of(&minor, n - 1)?;
                    let term = self.fmul(at(r, 0)?, sub)?;
                    acc = Some(match acc {
                        None => term,
                        Some(s) if r % 2 == 1 => self.add(AddOp::FSub, s, term)?,
                        Some(s) => self.add(AddOp::FAdd, s, term)?,
                    });
                }
                acc.ok_or(Refusal::Malformed)
            }
        }
    }

    /// The inverse of the `n`-square column-major matrix at `a`: its
    /// adjugate over its determinant.
    fn inverse(&mut self, num: Num, dst: Reg, a: Reg, n: u32) -> Result<(), Refusal> {
        let m = self.square(num, a, n)?;
        let det = self.det_of(&m, n)?;
        let one = self.f(1.0)?;
        let inv_det = self.div(one, det)?;
        for r in 0..n {
            for c in 0..n {
                // Element (r, c) of the inverse is the cofactor of (c, r).
                let mut minor = Vec::new();
                for cc in 0..n {
                    for rr in 0..n {
                        if rr != c && cc != r {
                            super::push(
                                &mut minor,
                                m.get((cc * n + rr) as usize)
                                    .copied()
                                    .ok_or(Refusal::Malformed)?,
                            )?;
                        }
                    }
                }
                let cof = if n == 1 {
                    one
                } else {
                    self.det_of(&minor, n - 1)?
                };
                let cof = if (r + c) % 2 == 1 {
                    let s = self.i(SIGN)?;
                    self.add(AddOp::Xor, cof, s)?
                } else {
                    cof
                };
                let v = self.fmul(cof, inv_det)?;
                self.give_float(dst, c * n + r, num, v)?;
            }
        }
        Ok(())
    }

    /// `round(clamp(x, lo, 1) * scale)` as an integer: a normalized packing's
    /// component.
    pub(super) fn norm_component(
        &mut self,
        x: Src,
        signed: bool,
        scale: f32,
    ) -> Result<Src, Refusal> {
        let lo = self.f(if signed { -1.0 } else { 0.0 })?;
        let one = self.f(1.0)?;
        let c = self.fminmax(x, lo, true)?;
        let c = self.fminmax(c, one, false)?;
        let c = self.nan_to_zero(c)?;
        let s = self.f(scale)?;
        let v = self.fmul(c, s)?;
        // Round half away from zero, as the packing functions define.
        let half = self.i(HALF)?;
        let sign_mask = self.i(SIGN)?;
        let sign = self.add(AddOp::And, v, sign_mask)?;
        let offset = self.add(AddOp::Or, half, sign)?;
        let shifted = self.add(AddOp::FAdd, v, offset)?;
        self.add1(AddOp::FToIz, shifted)
    }

    /// The integer `code`, of `bits` bits, as a share of the largest so
    /// wide: a normalized channel, a signed one's never below minus one.
    pub(super) fn share(&mut self, code: Src, bits: u32, signed: bool) -> Result<Src, Refusal> {
        let value = self.add1(if signed { AddOp::IToF } else { AddOp::UToF }, code)?;
        let step = self.f(1.0 / norm_scale(bits, signed))?;
        let share = self.fmul(value, step)?;
        if !signed {
            return Ok(share);
        }
        let least = self.f(-1.0)?;
        self.fminmax(share, least, true)
    }

    pub(super) fn pack(&mut self, op: Pack, dst: Reg, a: Reg) -> Result<(), Refusal> {
        let d0 = Self::dst(dst, 0)?;
        match op {
            Pack::Snorm4x8 | Pack::Unorm4x8 | Pack::Snorm2x16 | Pack::Unorm2x16 => {
                let (n, bits, signed) = match op {
                    Pack::Snorm4x8 => (4u32, 8u32, true),
                    Pack::Unorm4x8 => (4, 8, false),
                    Pack::Snorm2x16 => (2, 16, true),
                    _ => (2, 16, false),
                };
                let scale = norm_scale(bits, signed);
                let mask = self.i((1u32 << bits) - 1)?;
                let mut acc: Option<Src> = None;
                for k in 0..n {
                    let x = self.src(a, k)?;
                    let v = self.norm_component(x, signed, scale)?;
                    let v = self.add(AddOp::And, v, mask)?;
                    let s = self.i(k * bits)?;
                    let v = self.add(AddOp::Shl, v, s)?;
                    acc = Some(match acc {
                        None => v,
                        Some(p) => self.add(AddOp::Or, p, v)?,
                    });
                }
                self.mov(d0, acc.ok_or(Refusal::Malformed)?, false)
            }
            Pack::Half2x16 => {
                let (low, high) = (self.src(a, 0)?, self.src(a, 1)?);
                let r = self.halves(low, high)?;
                self.mov(d0, r, false)
            }
            Pack::UnpackSnorm4x8
            | Pack::UnpackUnorm4x8
            | Pack::UnpackSnorm2x16
            | Pack::UnpackUnorm2x16 => {
                let (n, bits, signed) = match op {
                    Pack::UnpackSnorm4x8 => (4u32, 8u32, true),
                    Pack::UnpackUnorm4x8 => (4, 8, false),
                    Pack::UnpackSnorm2x16 => (2, 16, true),
                    _ => (2, 16, false),
                };
                let packed = self.src(a, 0)?;
                for k in 0..n {
                    let up = self.i(32 - (k + 1) * bits)?;
                    let down = self.i(32 - bits)?;
                    let v = self.add(AddOp::Shl, packed, up)?;
                    let v = self.add(if signed { AddOp::Asr } else { AddOp::Shr }, v, down)?;
                    let r = self.share(v, bits, signed)?;
                    let d = Self::dst(dst, k)?;
                    self.mov(d, r, false)?;
                }
                Ok(())
            }
            Pack::UnpackHalf2x16 => {
                let packed = self.src(a, 0)?;
                let lo = self.unpack_half(packed, false)?;
                let hi = self.unpack_half(packed, true)?;
                let d1 = Self::dst(dst, 1)?;
                self.mov(d0, lo, false)?;
                self.mov(d1, hi, false)
            }
            Pack::Halves { count } => {
                let up = self.i(HIGH_HALF)?;
                for k in 0..count / 2 {
                    let low = self.src(a, 2 * k)?;
                    let high = self.low_half(a, 2 * k + 1)?;
                    let high = self.add(AddOp::Shl, high, up)?;
                    let r = self.add(AddOp::Or, low, high)?;
                    self.mov(Self::dst(dst, k)?, r, false)?;
                }
                Ok(())
            }
            Pack::UnpackHalves { count } => {
                let down = self.i(HIGH_HALF)?;
                for k in 0..count {
                    let packed = self.src(a, k / 2)?;
                    let r = if k % 2 == 0 {
                        self.cut(packed)?
                    } else {
                        self.add(AddOp::Shr, packed, down)?
                    };
                    self.mov(Self::dst(dst, k)?, r, false)?;
                }
                Ok(())
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the IR instruction's own operands"
    )]
    pub(super) fn wide(
        &mut self,
        op: Wide,
        num: Num,
        count: u32,
        dst: Reg,
        second: Reg,
        a: Reg,
        b: Reg,
    ) -> Result<(), Refusal> {
        kind(num)?;
        for c in 0..count {
            if num == Num::I16 {
                let (first, other) = self.narrow_wide(op, (a, b), c)?;
                self.put(dst, c, first)?;
                self.put(second, c, other)?;
                continue;
            }
            let x = self.single(num, a, c)?;
            let (first, other) = match op {
                Wide::AddCarry => {
                    let y = self.src(b, c)?;
                    let s = self.add(AddOp::Add, x, y)?;
                    self.flags(Op::Add(AddOp::Sub), s, Some(x), Push::C)?;
                    (s, self.truth(Sense::SET)?)
                }
                Wide::SubBorrow => {
                    let y = self.src(b, c)?;
                    let d = self.add(AddOp::Sub, x, y)?;
                    self.flags(Op::Add(AddOp::Sub), x, Some(y), Push::C)?;
                    (d, self.truth(Sense::SET)?)
                }
                Wide::UMulExtended => {
                    let y = self.src(b, c)?;
                    self.umul_wide(x, y)?
                }
                Wide::SMulExtended => {
                    let y = self.src(b, c)?;
                    let (lo, hi) = self.umul_wide(x, y)?;
                    // The signed high word: subtract each operand where the
                    // other is negative.
                    let thirty_one = self.i(31)?;
                    let sx = self.add(AddOp::Asr, x, thirty_one)?;
                    let sy = self.add(AddOp::Asr, y, thirty_one)?;
                    let tx = self.add(AddOp::And, sx, y)?;
                    let ty = self.add(AddOp::And, sy, x)?;
                    let hi = self.add(AddOp::Sub, hi, tx)?;
                    (lo, self.add(AddOp::Sub, hi, ty)?)
                }
                Wide::Modf => {
                    let whole = self.add1(AddOp::FTrunc, x)?;
                    let frac = self.add(AddOp::FSub, x, whole)?;
                    let sm = self.i(SIGN)?;
                    let sign = self.add(AddOp::And, x, sm)?;
                    let m = self.i(MAGNITUDE)?;
                    let fm = self.add(AddOp::And, frac, m)?;
                    let frac = self.add(AddOp::Or, fm, sign)?;
                    // An infinity's fraction is zero of its sign.
                    let abs = self.add(AddOp::And, x, m)?;
                    let inf = self.i(INFINITY)?;
                    self.flags(Op::Add(AddOp::Xor), abs, Some(inf), Push::Z)?;
                    let frac = self.pick(sign, frac)?;
                    (self.rounded(num, frac)?, self.rounded(num, whole)?)
                }
                Wide::Frexp => {
                    // Normal singles: the exponent field less 126, the
                    // significand rescaled into [0.5, 1).
                    let m = self.i(MAGNITUDE)?;
                    let abs = self.add(AddOp::And, x, m)?;
                    let twenty_three = self.i(23)?;
                    let field = self.add(AddOp::Shr, abs, twenty_three)?;
                    let bias = self.i(126)?;
                    let e = self.add(AddOp::Sub, field, bias)?;
                    let keep = self.i(0x807f_ffff)?;
                    let sig = self.add(AddOp::And, x, keep)?;
                    let half = self.i(HALF)?;
                    let sig = self.add(AddOp::Or, sig, half)?;
                    // A zero, and a subnormal flushed to one, give a zero of
                    // its sign and exponent 0; an infinity and a NaN keep
                    // themselves.
                    let zero = Src::Imm(imm(0)?);
                    let sm = self.i(SIGN)?;
                    let sign = self.add(AddOp::And, x, sm)?;
                    self.zero_test(field)?;
                    let sig = self.pick(sign, sig)?;
                    let e = self.pick(zero, e)?;
                    let inf = self.i(INFINITY)?;
                    self.flags(Op::Add(AddOp::Sub), abs, Some(inf), Push::C)?;
                    // Flag A: finite.
                    let sig = self.pick(sig, x)?;
                    let e = self.pick(e, zero)?;
                    (self.rounded(num, sig)?, e)
                }
            };
            let d = Self::dst(dst, c)?;
            self.mov(d, first, false)?;
            let s = Self::dst(second, c)?;
            self.mov(s, other, false)?;
        }
        Ok(())
    }

    pub(super) fn bitfield(
        &mut self,
        op: BitField,
        (num, count): (Num, u32),
        dst: Reg,
        (base, insert): (Reg, Reg),
        ((offset, by), (bits, bits_by)): ((Reg, Num), (Reg, Num)),
    ) -> Result<(), Refusal> {
        // The validator admits them of words alone.
        if num != Num::I32 {
            return Err(Refusal::Malformed);
        }
        for num in [by, bits_by] {
            kind(num)?;
        }
        for c in 0..count {
            let x = self.src(base, c)?;
            let off = self.src(offset, 0)?;
            let n = self.src(bits, 0)?;
            let thirty_two = self.i(32)?;
            // The span past the offset, clipped to the word: min(n, 32 - off).
            let room = self.add(AddOp::Sub, thirty_two, off)?;
            let span = self.add(AddOp::UMin, n, room)?;
            // A mask of `span` bits; shifting by 32 gives zero, so build
            // it as ~0 >> (32 - span) with a zero span handled after.
            let all = self.i(u32::MAX)?;
            let gap = self.add(AddOp::Sub, thirty_two, span)?;
            let low_mask = self.add(AddOp::Shr, all, gap)?;
            let r = match op {
                BitField::Insert => {
                    let ins = self.src(insert, c)?;
                    let field = self.add(AddOp::Shl, low_mask, off)?;
                    let not_field = self.add1(AddOp::Not, field)?;
                    let kept = self.add(AddOp::And, x, not_field)?;
                    let moved = self.add(AddOp::Shl, ins, off)?;
                    let moved = self.add(AddOp::And, moved, field)?;
                    self.add(AddOp::Or, kept, moved)?
                }
                BitField::UExtract => {
                    let down = self.add(AddOp::Shr, x, off)?;
                    self.add(AddOp::And, down, low_mask)?
                }
                BitField::SExtract => {
                    // Move the field to the top, then back down arithmetically.
                    let top = self.add(AddOp::Sub, thirty_two, off)?;
                    let top = self.add(AddOp::Sub, top, span)?;
                    let up = self.add(AddOp::Shl, x, top)?;
                    self.add(AddOp::Asr, up, gap)?
                }
            };
            // An offset past the word or a field of no bits.
            let base_or_zero = if op == BitField::Insert {
                x
            } else {
                Src::Imm(imm(0)?)
            };
            self.zero_test(span)?;
            let r = self.pick(base_or_zero, r)?;
            self.flags(Op::Add(AddOp::Sub), off, Some(thirty_two), Push::C)?;
            let r = self.pick(r, base_or_zero)?;
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
        }
        Ok(())
    }

    pub(super) fn ldexp(
        &mut self,
        num: Num,
        by: Num,
        count: u32,
        dst: Reg,
        a: Reg,
        b: Reg,
    ) -> Result<(), Refusal> {
        kind(num)?;
        kind(by)?;
        for c in 0..count {
            let x = self.single(num, a, c)?;
            let e = self.extended(by, b, c)?;
            // On the exponent field: clamped so the sum never wraps, an
            // overflow infinity, an underflow zero of the sign.
            let m = self.i(MAGNITUDE)?;
            let abs = self.add(AddOp::And, x, m)?;
            let twenty_three = self.i(23)?;
            let field = self.add(AddOp::Shr, abs, twenty_three)?;
            let lo = self.i((-512i32).cast_unsigned())?;
            let hi = self.i(512)?;
            let e = self.add(AddOp::Max, e, lo)?;
            let e = self.add(AddOp::Min, e, hi)?;
            let sum = self.add(AddOp::Add, field, e)?;
            let mant_mask = self.i(0x807f_ffff)?;
            let kept = self.add(AddOp::And, x, mant_mask)?;
            let placed = self.add(AddOp::Shl, sum, twenty_three)?;
            let r = self.add(AddOp::Or, kept, placed)?;
            let sm = self.i(SIGN)?;
            let sign = self.add(AddOp::And, x, sm)?;
            let inf = self.i(INFINITY)?;
            let signed_inf = self.add(AddOp::Or, inf, sign)?;
            let max_field = self.i(254)?;
            self.flags(Op::Add(AddOp::Min), sum, Some(max_field), Push::C)?;
            // Flag A: the field passes 254.
            let r = self.pick(signed_inf, r)?;
            let one = Src::Imm(imm(1)?);
            self.flags(Op::Add(AddOp::Min), one, Some(sum), Push::C)?;
            // Flag A: the field falls below one.
            let r = self.pick(sign, r)?;
            // A zero, and a subnormal flushed to one, give a zero of its
            // sign; infinities and NaNs keep themselves.
            self.zero_test(field)?;
            let r = self.pick(sign, r)?;
            self.flags(Op::Add(AddOp::Sub), abs, Some(inf), Push::C)?;
            let r = self.pick(r, x)?;
            self.give_float(dst, c, num, r)?;
        }
        Ok(())
    }

    pub(super) fn extract(
        &mut self,
        dst: Reg,
        vector: Reg,
        index: Reg,
        by: Num,
        count: u32,
        per: u32,
    ) -> Result<(), Refusal> {
        kind(by)?;
        let i = self.src(index, 0)?;
        for w in 0..per {
            let mut acc = Src::Imm(imm(0)?);
            for c in 0..count {
                let k = self.konst(c)?;
                self.flags(Op::Add(AddOp::Xor), i, Some(k), Push::Z)?;
                let v = self.src(vector, c * per + w)?;
                acc = self.pick(v, acc)?;
            }
            let d = Self::dst(dst, w)?;
            self.mov(d, acc, false)?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the IR instruction's own operands"
    )]
    pub(super) fn insert(
        &mut self,
        dst: Reg,
        vector: Reg,
        value: Reg,
        index: Reg,
        by: Num,
        count: u32,
        per: u32,
    ) -> Result<(), Refusal> {
        kind(by)?;
        let i = self.src(index, 0)?;
        for c in 0..count {
            let k = self.konst(c)?;
            for w in 0..per {
                let old = self.src(vector, c * per + w)?;
                let new = self.src(value, w)?;
                self.flags(Op::Add(AddOp::Xor), i, Some(k), Push::Z)?;
                let r = self.pick(new, old)?;
                let d = Self::dst(dst, c * per + w)?;
                self.mov(d, r, false)?;
            }
        }
        Ok(())
    }
}

/// The largest value a normalized packing's component of `bits` bits
/// holds: the scale between it and `[0, 1]` or `[-1, 1]`.
fn norm_scale(bits: u32, signed: bool) -> f32 {
    f32::from(u16::MAX >> (16 - bits + u32::from(signed)))
}
