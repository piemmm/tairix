//! Selection of the arithmetic: each component-wise operation as the IR
//! defines it — the software device's semantics, `docs/src/lib/shaderir.md` —
//! from the QPU's 32-bit operations. Integer and bit operations are exact;
//! the transcendental functions lean on the SFU.

// The arithmetic's operands keep the names its formulas give them: x and y,
// quotient q and remainder r, a sign s.
#![expect(
    clippy::many_single_char_names,
    reason = "operands named as the formulas they implement name them"
)]

use tairix_shaderir::ir::{
    BitField, Cmp, Conv, Linear, Num, Op1, Op2, Op3, Pack, Reg, Relation, Shift, Wide,
};

use super::mach::{Loc, MInst, Op, Src};
use super::select::Sel;
use super::{imm, Refusal, Unsupported};
use crate::qpu::{AddOp, Cond, Magic, MulOp, Push, Unpack, Update};

/// What a 32-bit lane word holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Kind {
    Int,
    Float,
}

/// The kind of a scalar the V3D holds in a word.
fn kind(num: Num) -> Result<Kind, Refusal> {
    match num {
        Num::Bool | Num::I32 => Ok(Kind::Int),
        Num::F32 => Ok(Kind::Float),
        Num::I16 | Num::F16 => Err(Refusal::Unsupported(Unsupported::Half)),
        Num::I64 | Num::F64 => Err(Refusal::Unsupported(Unsupported::Wide)),
    }
}

/// Where a comparison leaves its answer in flag A: set where it holds, or
/// clear.
#[must_use]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Sense(bool);

impl Sense {
    const SET: Self = Self(true);
    const CLEAR: Self = Self(false);
}

const SIGN: u32 = 0x8000_0000;
const MAGNITUDE: u32 = 0x7fff_ffff;
const INFINITY: u32 = 0x7f80_0000;
const ONE: u32 = 0x3f80_0000;
const HALF: u32 = 0x3f00_0000;
const CANONICAL_NAN: u32 = 0x7fc0_0000;

impl Sel<'_> {
    fn f(&mut self, value: f32) -> Result<Src, Refusal> {
        self.konst(value.to_bits())
    }

    fn i(&mut self, value: u32) -> Result<Src, Refusal> {
        self.konst(value)
    }

    /// `op a` on the add ALU, its result an SFU's, so in the register file.
    fn sfu(&mut self, op: AddOp, a: Src) -> Result<Src, Refusal> {
        let t = self.temp()?;
        if let Some(info) = self.temps.get_mut(t as usize) {
            info.rf_only = true;
        }
        self.emit(MInst::alu(Op::Add(op), Some(Loc::Temp(t)), Some(a), None))?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// Flag A pushed from `op` of `a` and `b`, the result dropped.
    fn flags(&mut self, op: Op, a: Src, b: Option<Src>, push: Push) -> Result<(), Refusal> {
        let mut inst = MInst::alu(op, Some(Loc::Magic(Magic::Nop)), Some(a), b);
        inst.push = push;
        self.emit(inst)
    }

    /// Flag A updated by `op` of `a` and `b`.
    fn update(&mut self, op: Op, a: Src, b: Option<Src>, update: Update) -> Result<(), Refusal> {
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
    fn choose(&mut self, sense: Sense, when: Src, otherwise: Src) -> Result<Src, Refusal> {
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
    fn fcmp(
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

    /// Flag A set where `x` is a `NaN`.
    fn nan_test(&mut self, x: Src) -> Result<(), Refusal> {
        let m = self.i(MAGNITUDE)?;
        let abs = self.add(AddOp::And, x, m)?;
        let inf = self.i(INFINITY)?;
        self.flags(Op::Add(AddOp::Sub), inf, Some(abs), Push::C)
    }

    /// `x`, or zero where it is a `NaN`: how the rounding functions answer one.
    fn nan_to_zero(&mut self, x: Src) -> Result<Src, Refusal> {
        self.nan_test(x)?;
        self.pick(Src::Imm(imm(0)?), x)
    }

    /// `a * b`, the low 32 bits.
    pub(super) fn imul(&mut self, a: Src, b: Src) -> Result<Src, Refusal> {
        self.emit(MInst::alu(
            Op::Mul(MulOp::MultOp),
            Some(Loc::Magic(Magic::Nop)),
            Some(a),
            Some(b),
        ))?;
        self.mul(MulOp::UMul24, a, b)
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

    /// `a / b` and `a % b`, unsigned: both zero for a zero divisor.
    fn udivmod(&mut self, a: Src, b: Src) -> Result<(Src, Src), Refusal> {
        let zero = Src::Imm(imm(0)?);
        let one = Src::Imm(imm(1)?);
        // A divisor of the top bit: the quotient is at most one.
        let top_q = {
            self.flags(Op::Add(AddOp::Sub), a, Some(b), Push::C)?;
            self.truth(Sense::CLEAR)?
        };
        let top_r = {
            let take = self.imul(top_q, b)?;
            self.add(AddOp::Sub, a, take)?
        };
        // Below it, binary long division: the remainder stays below the
        // divisor, so its doubling never leaves the word.
        let q = self.temp()?;
        let r = self.temp()?;
        self.emit(MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Temp(q)),
            Some(a),
            None,
        ))?;
        self.emit(MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Temp(r)),
            Some(zero),
            None,
        ))?;
        let thirty_one = self.i(31)?;
        for _ in 0..32 {
            let (qs, rs) = (Src::Loc(Loc::Temp(q)), Src::Loc(Loc::Temp(r)));
            let top = self.add(AddOp::Shr, qs, thirty_one)?;
            let doubled = self.add(AddOp::Shl, rs, one)?;
            self.emit(MInst::alu(
                Op::Add(AddOp::Or),
                Some(Loc::Temp(r)),
                Some(doubled),
                Some(top),
            ))?;
            self.emit(MInst::alu(
                Op::Add(AddOp::Shl),
                Some(Loc::Temp(q)),
                Some(qs),
                Some(one),
            ))?;
            self.flags(Op::Add(AddOp::Sub), rs, Some(b), Push::C)?;
            let mut take = MInst::alu(Op::Add(AddOp::Sub), Some(Loc::Temp(r)), Some(rs), Some(b));
            take.cond = Cond::IfNa;
            self.emit(take)?;
            let mut bit = MInst::alu(Op::Add(AddOp::Or), Some(Loc::Temp(q)), Some(qs), Some(one));
            bit.cond = Cond::IfNa;
            self.emit(bit)?;
        }
        let (qs, rs) = (Src::Loc(Loc::Temp(q)), Src::Loc(Loc::Temp(r)));
        let big = self.i(SIGN)?;
        self.flags(Op::Add(AddOp::Sub), b, Some(big), Push::C)?;
        // Flag A: the divisor is below the top bit.
        let q = self.pick(qs, top_q)?;
        let r = self.pick(rs, top_r)?;
        self.zero_test(b)?;
        let q = self.pick(zero, q)?;
        let r = self.pick(zero, r)?;
        Ok((q, r))
    }

    /// `a / d` and `a % d` for a constant divisor: a multiply by its magic
    /// number where it is not a power of two (Granlund and Montgomery).
    pub(super) fn udivmod_by(&mut self, a: Src, d: u32) -> Result<(Src, Src), Refusal> {
        let zero = Src::Imm(imm(0)?);
        if d == 0 {
            return Ok((zero, zero));
        }
        if d.is_power_of_two() {
            let shift = self.i(d.trailing_zeros())?;
            let q = self.add(AddOp::Shr, a, shift)?;
            let m = self.i(d - 1)?;
            let r = self.add(AddOp::And, a, m)?;
            return Ok((q, r));
        }
        let (magic, shift, add) = magic_u32(d);
        let m = self.i(magic)?;
        let (_, high) = self.umul_wide(a, m)?;
        let q = if add {
            let diff = self.add(AddOp::Sub, a, high)?;
            let one = Src::Imm(imm(1)?);
            let half = self.add(AddOp::Shr, diff, one)?;
            let sum = self.add(AddOp::Add, half, high)?;
            let s = self.i(shift - 1)?;
            self.add(AddOp::Shr, sum, s)?
        } else {
            let s = self.i(shift)?;
            self.add(AddOp::Shr, high, s)?
        };
        let dd = self.i(d)?;
        let back = self.imul(q, dd)?;
        let r = self.add(AddOp::Sub, a, back)?;
        Ok((q, r))
    }

    /// Unsigned division and remainder of `a` by `b`'s word `k`.
    fn udiv_any(&mut self, a: Src, b: Reg, k: u32) -> Result<(Src, Src), Refusal> {
        if b.is_constant() {
            let slot = (b.slot() + k) as usize;
            let d = *self.shader.constants.get(slot).ok_or(Refusal::Malformed)?;
            return self.udivmod_by(a, d);
        }
        let bv = self.src(b, k)?;
        self.udivmod(a, bv)
    }

    /// `|x|` of a signed integer, and flag-free: `(x ^ s) - s`.
    fn iabs(&mut self, x: Src) -> Result<Src, Refusal> {
        let thirty_one = self.i(31)?;
        let s = self.add(AddOp::Asr, x, thirty_one)?;
        let flipped = self.add(AddOp::Xor, x, s)?;
        self.add(AddOp::Sub, flipped, s)
    }

    /// `x` negated where `negate`'s word is all ones.
    fn apply_sign(&mut self, x: Src, negate: Src) -> Result<Src, Refusal> {
        let flipped = self.add(AddOp::Xor, x, negate)?;
        self.add(AddOp::Sub, flipped, negate)
    }

    fn signed_div(&mut self, op: Op2, a: Src, b: Reg, k: u32) -> Result<Src, Refusal> {
        let bv = self.src(b, k)?;
        let thirty_one = self.i(31)?;
        let (aa, ab) = (self.iabs(a)?, self.iabs(bv)?);
        let (q, r) = if b.is_constant() {
            let slot = (b.slot() + k) as usize;
            let d = *self.shader.constants.get(slot).ok_or(Refusal::Malformed)?;
            self.udivmod_by(aa, d.cast_signed().unsigned_abs())?
        } else {
            self.udivmod(aa, ab)?
        };
        let sa = self.add(AddOp::Asr, a, thirty_one)?;
        let sb = self.add(AddOp::Asr, bv, thirty_one)?;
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
                let adjusted = self.add(AddOp::Add, rem, bv)?;
                self.pick(rem, adjusted)
            }
        }
    }

    /// `1 / x` for a quotient: the SFU's reciprocal sharpened by one Newton
    /// step, the SFU's own answer kept where the step has nothing to sharpen.
    fn recip(&mut self, x: Src) -> Result<Src, Refusal> {
        let r = self.sfu(AddOp::Recip, x)?;
        let two = self.f(2.0)?;
        let prod = self.mul(MulOp::FMul, x, r)?;
        let step = self.add(AddOp::FSub, two, prod)?;
        let sharp = self.mul(MulOp::FMul, r, step)?;
        self.nan_test(sharp)?;
        self.pick(r, sharp)
    }

    fn rsqrt(&mut self, x: Src) -> Result<Src, Refusal> {
        let y = self.sfu(AddOp::Rsqrt, x)?;
        let half = self.f(0.5)?;
        let three_halves = self.f(1.5)?;
        // x * y first, a root no single overflows or underflows: x * y * y
        // squared first leaves the normal range at either end of it.
        let xy = self.mul(MulOp::FMul, x, y)?;
        let xyy = self.mul(MulOp::FMul, xy, y)?;
        let t = self.mul(MulOp::FMul, half, xyy)?;
        let s = self.add(AddOp::FSub, three_halves, t)?;
        let sharp = self.mul(MulOp::FMul, y, s)?;
        self.nan_test(sharp)?;
        self.pick(y, sharp)
    }

    fn sqrt(&mut self, x: Src) -> Result<Src, Refusal> {
        let r = self.rsqrt(x)?;
        let s = self.mul(MulOp::FMul, x, r)?;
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

    fn log2(&mut self, x: Src) -> Result<Src, Refusal> {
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
        let mut t = self.mul(MulOp::FMul, x, inv_pi)?;
        if cos {
            let half = self.f(0.5)?;
            t = self.add(AddOp::FAdd, t, half)?;
        }
        self.sin_turns(t)
    }

    fn div(&mut self, a: Src, b: Src) -> Result<Src, Refusal> {
        let r = self.recip(b)?;
        self.mul(MulOp::FMul, a, r)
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
        let zz = self.mul(MulOp::FMul, z, z)?;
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
            let p = self.mul(MulOp::FMul, acc, zz)?;
            let cv = self.f(c)?;
            acc = self.add(AddOp::FAdd, p, cv)?;
        }
        let at = self.mul(MulOp::FMul, acc, z)?;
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
        let t = self.mul(MulOp::FMul, x, k)?;
        self.exp2(t)
    }

    fn ln(&mut self, x: Src) -> Result<Src, Refusal> {
        let l = self.log2(x)?;
        let k = self.f(core::f32::consts::LN_2)?;
        self.mul(MulOp::FMul, l, k)
    }

    /// The single-component float function `op`.
    #[expect(clippy::too_many_lines, reason = "one arm per function")]
    fn float1(&mut self, op: Op1, x: Src) -> Result<Src, Refusal> {
        let half = || 0.5f32;
        Ok(match op {
            Op1::FNegate => {
                let s = self.i(SIGN)?;
                self.add(AddOp::Xor, x, s)?
            }
            Op1::FAbs => {
                let m = self.i(MAGNITUDE)?;
                self.add(AddOp::And, x, m)?
            }
            Op1::IsNan => {
                self.nan_test(x)?;
                self.truth(Sense::SET)?
            }
            Op1::IsInf => {
                let m = self.i(MAGNITUDE)?;
                let abs = self.add(AddOp::And, x, m)?;
                let inf = self.i(INFINITY)?;
                self.flags(Op::Add(AddOp::Xor), abs, Some(inf), Push::Z)?;
                self.truth(Sense::SET)?
            }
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
                self.mul(MulOp::FMul, x, k)?
            }
            Op1::Degrees => {
                let k = self.f(180.0 / core::f32::consts::PI)?;
                self.mul(MulOp::FMul, x, k)?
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
                let xx = self.mul(MulOp::FMul, x, x)?;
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
                        self.mul(MulOp::FMul, d, half)?
                    }
                    Op1::Cosh => {
                        let s = self.add(AddOp::FAdd, e, inv)?;
                        self.mul(MulOp::FMul, s, half)?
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
                let xx = self.mul(MulOp::FMul, x, x)?;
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
                self.mul(MulOp::FMul, l, h)?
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
    fn int1(&mut self, op: Op1, x: Src) -> Result<Src, Refusal> {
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
            let x = self.src(a, c)?;
            let r = match (k, op) {
                (Kind::Float, _) | (_, Op1::IsNan | Op1::IsInf) => self.float1(op, x)?,
                (Kind::Int, _) => self.int1(op, x)?,
            };
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
        }
        Ok(())
    }

    /// `x` as a float operation reads it, a subnormal flushed to a zero of
    /// its sign.
    fn flushed(&mut self, x: Src) -> Result<Src, Refusal> {
        let one = self.f(1.0)?;
        self.mul(MulOp::FMul, x, one)
    }

    /// GLSL's minimum or maximum of floats: `y` where it is the lesser
    /// (greater), else `x`. The comparison reads a subnormal as a zero, so a
    /// selection answered as a result is [`Self::flushed`] the same way.
    fn fminmax(&mut self, x: Src, y: Src, max: bool) -> Result<Src, Refusal> {
        let other = if max {
            self.fcmp(Relation::Less, true, x, y)?
        } else {
            self.fcmp(Relation::Less, true, y, x)?
        };
        self.choose(other, y, x)
    }

    /// GLSL's numeric minimum or maximum: of a `NaN` and a number, the
    /// number.
    fn nminmax(&mut self, x: Src, y: Src, max: bool) -> Result<Src, Refusal> {
        let r = self.fminmax(x, y, max)?;
        self.nan_test(y)?;
        let r = self.pick(x, r)?;
        self.nan_test(x)?;
        self.pick(y, r)
    }

    fn float2(&mut self, op: Op2, x: Src, y: Src) -> Result<Src, Refusal> {
        Ok(match op {
            Op2::FAdd => self.add(AddOp::FAdd, x, y)?,
            Op2::FSub => self.add(AddOp::FSub, x, y)?,
            Op2::FMul => self.mul(MulOp::FMul, x, y)?,
            Op2::FDiv => self.div(x, y)?,
            Op2::FRem | Op2::FMod => {
                let q = self.div(x, y)?;
                let whole = if op == Op2::FRem {
                    self.add1(AddOp::FTrunc, q)?
                } else {
                    self.add1(AddOp::FFloor, q)?
                };
                let back = self.mul(MulOp::FMul, whole, y)?;
                self.add(AddOp::FSub, x, back)?
            }
            Op2::Atan2 => self.atan2(x, y)?,
            Op2::Pow => {
                let l = self.log2(x)?;
                let p = self.mul(MulOp::FMul, y, l)?;
                self.exp2(p)?
            }
            Op2::FMin | Op2::FMax | Op2::NMin | Op2::NMax => {
                let max = matches!(op, Op2::FMax | Op2::NMax);
                let r = if matches!(op, Op2::FMin | Op2::FMax) {
                    self.fminmax(x, y, max)?
                } else {
                    self.nminmax(x, y, max)?
                };
                self.flushed(r)?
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
                    let (q, r) = self.udiv_any(x, b, c)?;
                    if op == Op2::UDiv {
                        q
                    } else {
                        r
                    }
                }
                Op2::SDiv | Op2::SRem | Op2::SMod => self.signed_div(op, x, b, c)?,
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
                    self.float2(op, x, y)?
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
            let (x, y, z) = (self.src(a, c)?, self.src(b, c)?, self.src(c3, c)?);
            let r = match op {
                Op3::FClamp => {
                    let lo = self.fminmax(x, y, true)?;
                    let r = self.fminmax(lo, z, false)?;
                    self.flushed(r)?
                }
                Op3::NClamp => {
                    let lo = self.nminmax(x, y, true)?;
                    let r = self.nminmax(lo, z, false)?;
                    self.flushed(r)?
                }
                Op3::UClamp => {
                    let lo = self.add(AddOp::UMax, x, y)?;
                    self.add(AddOp::UMin, lo, z)?
                }
                Op3::SClamp => {
                    let lo = self.add(AddOp::Max, x, y)?;
                    self.add(AddOp::Min, lo, z)?
                }
                Op3::FMix => {
                    let one = self.f(1.0)?;
                    let inv = self.add(AddOp::FSub, one, z)?;
                    let p = self.mul(MulOp::FMul, x, inv)?;
                    let q = self.mul(MulOp::FMul, y, z)?;
                    self.add(AddOp::FAdd, p, q)?
                }
                Op3::SmoothStep => {
                    let span = self.add(AddOp::FSub, y, x)?;
                    let num = self.add(AddOp::FSub, z, x)?;
                    let t = self.div(num, span)?;
                    let zero = self.f(0.0)?;
                    let one = self.f(1.0)?;
                    let t = self.fminmax(t, zero, true)?;
                    let t = self.fminmax(t, one, false)?;
                    let t = self.nan_to_zero(t)?;
                    let two = self.f(2.0)?;
                    let three = self.f(3.0)?;
                    let tt = self.mul(MulOp::FMul, t, t)?;
                    let twice = self.mul(MulOp::FMul, two, t)?;
                    let rest = self.add(AddOp::FSub, three, twice)?;
                    self.mul(MulOp::FMul, tt, rest)?
                }
                Op3::Fma => {
                    let p = self.mul(MulOp::FMul, x, y)?;
                    self.add(AddOp::FAdd, p, z)?
                }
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
        for c in 0..count {
            let (x, y) = (self.src(a, c)?, self.src(b, c)?);
            let inst = match op {
                Shift::Left => AddOp::Shl,
                Shift::RightLogical => AddOp::Shr,
                Shift::RightArithmetic => AddOp::Asr,
            };
            let shifted = self.add(inst, x, y)?;
            // A count of the width or more gives zero.
            let width = self.i(32)?;
            self.flags(Op::Add(AddOp::Sub), y, Some(width), Push::C)?;
            let zero = Src::Imm(imm(0)?);
            let r = self.pick(shifted, zero)?;
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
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
            let (x, y) = (self.src(a, c)?, self.src(b, c)?);
            let sense = match op {
                Cmp::Float { relation, ordered } => self.fcmp(relation, ordered, x, y)?,
                _ => self.icmp(op, x, y)?,
            };
            let r = self.truth(sense)?;
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
        }
        Ok(())
    }

    /// A float converted to an integer: saturated at the bounds, `NaN` as
    /// zero, truncated between.
    fn float_to_int(&mut self, x: Src, signed: bool) -> Result<Src, Refusal> {
        if signed {
            let low = self.f(-2_147_483_648.0)?;
            let high = self.f(2_147_483_647.0)?;
            let t = self.add1(AddOp::FToIz, x)?;
            let under = self.fcmp(Relation::LessEqual, true, x, low)?;
            let min = self.i(0x8000_0000)?;
            let t = self.choose(under, min, t)?;
            let over = self.fcmp(Relation::GreaterEqual, true, x, high)?;
            let max = self.i(0x7fff_ffff)?;
            let t = self.choose(over, max, t)?;
            self.nan_test(x)?;
            self.pick(Src::Imm(imm(0)?), t)
        } else {
            let zero_f = self.f(0.0)?;
            let high = self.f(4_294_967_295.0)?;
            let t = self.add1(AddOp::FToUz, x)?;
            let none = self.fcmp(Relation::LessEqual, false, x, zero_f)?;
            let zero = Src::Imm(imm(0)?);
            let t = self.choose(none, zero, t)?;
            let over = self.fcmp(Relation::GreaterEqual, true, x, high)?;
            let max = self.i(u32::MAX)?;
            self.choose(over, max, t)
        }
    }

    /// A single rounded to the nearest half and back, a half no normal half
    /// holds flushed to zero of its sign: integer work on its fields.
    fn quantize(&mut self, x: Src) -> Result<Src, Refusal> {
        let sign_mask = self.i(SIGN)?;
        let sign = self.add(AddOp::And, x, sign_mask)?;
        let m = self.i(MAGNITUDE)?;
        let abs = self.add(AddOp::And, x, m)?;
        // Round the 23-bit mantissa to 10 bits, ties to even, on the
        // magnitude's bits: a carry steps the exponent as a half's does.
        let thirteen = self.i(13)?;
        let one = Src::Imm(imm(1)?);
        let lsb = self.add(AddOp::Shr, abs, thirteen)?;
        let lsb = self.add(AddOp::And, lsb, one)?;
        let bias = self.i(0x0fff)?;
        let biased = self.add(AddOp::Add, abs, bias)?;
        let rounded = self.add(AddOp::Add, biased, lsb)?;
        let keep = self.i(0xffff_e000)?;
        let rounded = self.add(AddOp::And, rounded, keep)?;
        // Past the half's largest finite value: infinity.
        let inf = self.i(INFINITY)?;
        let top = self.i(0x477f_e000)?;
        self.flags(Op::Add(AddOp::Sub), top, Some(rounded), Push::C)?;
        let r = self.pick(inf, rounded)?;
        // Just below the half's least normal value a single rounds as a
        // subnormal half, at bit 14: up to the least normal from 0x387fe000,
        // and flushed to zero below.
        let least = self.i(0x3880_0000)?;
        self.flags(Op::Add(AddOp::Sub), r, Some(least), Push::C)?;
        let r = self.pick(least, r)?;
        let threshold = self.i(0x387f_e000)?;
        self.flags(Op::Add(AddOp::Sub), abs, Some(threshold), Push::C)?;
        let zero = Src::Imm(imm(0)?);
        let r = self.pick(zero, r)?;
        // An infinity keeps; a NaN keeps quiet with its top payload bits.
        self.flags(Op::Add(AddOp::Sub), inf, Some(abs), Push::C)?;
        let quiet = self.i(0x0040_0000)?;
        let payload = self.i(0xffff_e000)?;
        let nan = self.add(AddOp::And, abs, payload)?;
        let nan = self.add(AddOp::Or, nan, quiet)?;
        let r = self.pick(nan, r)?;
        self.flags(Op::Add(AddOp::Xor), abs, Some(inf), Push::Z)?;
        let r = self.pick(inf, r)?;
        self.add(AddOp::Or, r, sign)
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
            let x = self.src(a, c)?;
            let r = match op {
                Conv::FloatToUnsigned => self.float_to_int(x, false)?,
                Conv::FloatToSigned => self.float_to_int(x, true)?,
                Conv::SignedToFloat => self.add1(AddOp::IToF, x)?,
                Conv::UnsignedToFloat => {
                    if from == Num::Bool {
                        let one = self.i(ONE)?;
                        self.zero_test(x)?;
                        let zero = Src::Imm(imm(0)?);
                        self.pick(zero, one)?
                    } else {
                        self.add1(AddOp::UToF, x)?
                    }
                }
                Conv::Unsigned | Conv::Signed => {
                    if from == Num::Bool || to == Num::Bool {
                        let one = Src::Imm(imm(1)?);
                        self.add(AddOp::And, x, one)?
                    } else {
                        x
                    }
                }
                Conv::Float | Conv::FloatTowardZero => {
                    // A single to a single: itself, a NaN canonical.
                    self.nan_test(x)?;
                    let nan = self.i(CANONICAL_NAN)?;
                    self.pick(nan, x)?
                }
                Conv::QuantizeToF16 => self.quantize(x)?,
            };
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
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

    fn dot(
        &mut self,
        a: Reg,
        b: Reg,
        n: u32,
        (sa, sb): (u32, u32),
        (oa, ob): (u32, u32),
    ) -> Result<Src, Refusal> {
        let mut acc = None;
        for k in 0..n {
            let x = self.src(a, oa + k * sa)?;
            let y = self.src(b, ob + k * sb)?;
            let p = self.mul(MulOp::FMul, x, y)?;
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
                let s = self.src(b, 0)?;
                for k in 0..count {
                    let x = self.src(a, k)?;
                    let r = self.mul(MulOp::FMul, x, s)?;
                    let d = Self::dst(dst, k)?;
                    self.mov(d, r, false)?;
                }
            }
            Linear::Dot { n } => {
                let r = self.dot(a, b, n, (1, 1), (0, 0))?;
                let d = Self::dst(dst, 0)?;
                self.mov(d, r, false)?;
            }
            Linear::MatrixVector { rows, cols } => {
                // Column-major: element (r, c) at c * rows + r.
                for r in 0..rows {
                    let v = self.dot(a, b, cols, (rows, 1), (r, 0))?;
                    let d = Self::dst(dst, r)?;
                    self.mov(d, v, false)?;
                }
            }
            Linear::VectorMatrix { rows, cols } => {
                for col in 0..cols {
                    let v = self.dot(a, b, rows, (1, 1), (0, col * rows))?;
                    let d = Self::dst(dst, col)?;
                    self.mov(d, v, false)?;
                }
            }
            Linear::MatrixMatrix { rows, inner, cols } => {
                for col in 0..cols {
                    for r in 0..rows {
                        let v = self.dot(a, b, inner, (rows, 1), (r, col * inner))?;
                        let d = Self::dst(dst, col * rows + r)?;
                        self.mov(d, v, false)?;
                    }
                }
            }
            Linear::Outer { rows, cols } => {
                for col in 0..cols {
                    for r in 0..rows {
                        let x = self.src(a, r)?;
                        let y = self.src(b, col)?;
                        let v = self.mul(MulOp::FMul, x, y)?;
                        let d = Self::dst(dst, col * rows + r)?;
                        self.mov(d, v, false)?;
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
                let r = self.determinant(a, n)?;
                let d = Self::dst(dst, 0)?;
                self.mov(d, r, false)?;
            }
            Linear::Inverse { n } => self.inverse(dst, a, n)?,
            Linear::Length { n } => {
                let s = self.dot(a, a, n, (1, 1), (0, 0))?;
                let r = self.sqrt(s)?;
                let d = Self::dst(dst, 0)?;
                self.mov(d, r, false)?;
            }
            Linear::Distance { n } => {
                let mut acc = None;
                for k in 0..n {
                    let x = self.src(a, k)?;
                    let y = self.src(b, k)?;
                    let diff = self.add(AddOp::FSub, x, y)?;
                    let sq = self.mul(MulOp::FMul, diff, diff)?;
                    acc = Some(match acc {
                        None => sq,
                        Some(s) => self.add(AddOp::FAdd, s, sq)?,
                    });
                }
                let r = self.sqrt(acc.ok_or(Refusal::Malformed)?)?;
                let d = Self::dst(dst, 0)?;
                self.mov(d, r, false)?;
            }
            Linear::Normalize { n } => {
                let s = self.dot(a, a, n, (1, 1), (0, 0))?;
                let inv = self.rsqrt(s)?;
                for k in 0..n {
                    let x = self.src(a, k)?;
                    let r = self.mul(MulOp::FMul, x, inv)?;
                    let d = Self::dst(dst, k)?;
                    self.mov(d, r, false)?;
                }
            }
            Linear::Cross => {
                for (k, (i, j)) in [(1u32, 2u32), (2, 0), (0, 1)].into_iter().enumerate() {
                    let (ai, aj) = (self.src(a, i)?, self.src(a, j)?);
                    let (bi, bj) = (self.src(b, i)?, self.src(b, j)?);
                    let p = self.mul(MulOp::FMul, ai, bj)?;
                    let q = self.mul(MulOp::FMul, aj, bi)?;
                    let r = self.add(AddOp::FSub, p, q)?;
                    let d = Self::dst(dst, u32::try_from(k).map_err(|_| Refusal::Malformed)?)?;
                    self.mov(d, r, false)?;
                }
            }
            Linear::FaceForward { n } => {
                let dp = self.dot(c, b, n, (1, 1), (0, 0))?;
                let zero = self.f(0.0)?;
                let facing = self.fcmp(Relation::Less, true, dp, zero)?;
                let keep_flag = self.truth(facing)?;
                for k in 0..n {
                    let x = self.src(a, k)?;
                    let s = self.i(SIGN)?;
                    let neg = self.add(AddOp::Xor, x, s)?;
                    self.zero_test(keep_flag)?;
                    let r = self.pick(neg, x)?;
                    let d = Self::dst(dst, k)?;
                    self.mov(d, r, false)?;
                }
            }
            Linear::Reflect { n } => {
                let dp = self.dot(b, a, n, (1, 1), (0, 0))?;
                let two = self.f(2.0)?;
                let s = self.mul(MulOp::FMul, two, dp)?;
                for k in 0..n {
                    let (i, nn) = (self.src(a, k)?, self.src(b, k)?);
                    let p = self.mul(MulOp::FMul, s, nn)?;
                    let r = self.add(AddOp::FSub, i, p)?;
                    let d = Self::dst(dst, k)?;
                    self.mov(d, r, false)?;
                }
            }
            Linear::Refract { n, eta } => {
                if kind(eta)? != Kind::Float {
                    return Err(Refusal::Malformed);
                }
                let e = self.src(c, 0)?;
                let ni = self.dot(b, a, n, (1, 1), (0, 0))?;
                let one = self.f(1.0)?;
                let ni2 = self.mul(MulOp::FMul, ni, ni)?;
                let rest = self.add(AddOp::FSub, one, ni2)?;
                let e2 = self.mul(MulOp::FMul, e, e)?;
                let t = self.mul(MulOp::FMul, e2, rest)?;
                let k = self.add(AddOp::FSub, one, t)?;
                let root = self.sqrt(k)?;
                let eni = self.mul(MulOp::FMul, e, ni)?;
                let s = self.add(AddOp::FAdd, eni, root)?;
                let zero = self.f(0.0)?;
                let total = self.fcmp(Relation::Less, true, k, zero)?;
                let total = self.truth(total)?;
                for w in 0..n {
                    let (i, nn) = (self.src(a, w)?, self.src(b, w)?);
                    let p = self.mul(MulOp::FMul, e, i)?;
                    let q = self.mul(MulOp::FMul, s, nn)?;
                    let r = self.add(AddOp::FSub, p, q)?;
                    self.zero_test(total)?;
                    let zero_f = self.f(0.0)?;
                    let r = self.pick(r, zero_f)?;
                    let d = Self::dst(dst, w)?;
                    self.mov(d, r, false)?;
                }
            }
        }
        Ok(())
    }

    /// The determinant of the `n`-square column-major matrix at `a`, by
    /// cofactor expansion along its first column.
    fn determinant(&mut self, a: Reg, n: u32) -> Result<Src, Refusal> {
        let mut words = alloc::vec::Vec::new();
        for k in 0..n * n {
            super::push(&mut words, self.src(a, k)?)?;
        }
        self.det_of(&words, n)
    }

    fn det_of(&mut self, m: &[Src], n: u32) -> Result<Src, Refusal> {
        let at = |r: u32, c: u32| {
            m.get((c * n + r) as usize)
                .copied()
                .ok_or(Refusal::Malformed)
        };
        match n {
            1 => at(0, 0),
            2 => {
                let p = self.mul(MulOp::FMul, at(0, 0)?, at(1, 1)?)?;
                let q = self.mul(MulOp::FMul, at(0, 1)?, at(1, 0)?)?;
                self.add(AddOp::FSub, p, q)
            }
            _ => {
                let mut acc: Option<Src> = None;
                for r in 0..n {
                    let mut minor = alloc::vec::Vec::new();
                    for c in 1..n {
                        for rr in 0..n {
                            if rr != r {
                                super::push(&mut minor, at(rr, c)?)?;
                            }
                        }
                    }
                    let sub = self.det_of(&minor, n - 1)?;
                    let term = self.mul(MulOp::FMul, at(r, 0)?, sub)?;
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
    fn inverse(&mut self, dst: Reg, a: Reg, n: u32) -> Result<(), Refusal> {
        let mut m = alloc::vec::Vec::new();
        for k in 0..n * n {
            super::push(&mut m, self.src(a, k)?)?;
        }
        let det = self.det_of(&m, n)?;
        let one = self.f(1.0)?;
        let inv_det = self.div(one, det)?;
        for r in 0..n {
            for c in 0..n {
                // Element (r, c) of the inverse is the cofactor of (c, r).
                let mut minor = alloc::vec::Vec::new();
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
                let v = self.mul(MulOp::FMul, cof, inv_det)?;
                let d = Self::dst(dst, c * n + r)?;
                self.mov(d, v, false)?;
            }
        }
        Ok(())
    }

    /// The float a word's low or high half holds, as a single.
    fn unpack_half(&mut self, x: Src, high: bool) -> Result<Src, Refusal> {
        let t = self.temp()?;
        let mut inst = MInst::alu(Op::Mul(MulOp::FMov), Some(Loc::Temp(t)), Some(x), None);
        inst.unpack = [if high { Unpack::H } else { Unpack::L }, Unpack::None];
        self.emit(inst)?;
        Ok(Src::Loc(Loc::Temp(t)))
    }

    /// `round(clamp(x, lo, 1) * scale)` as an integer: a normalized packing's
    /// component.
    fn norm_component(&mut self, x: Src, signed: bool, scale: f32) -> Result<Src, Refusal> {
        let lo = self.f(if signed { -1.0 } else { 0.0 })?;
        let one = self.f(1.0)?;
        let c = self.fminmax(x, lo, true)?;
        let c = self.fminmax(c, one, false)?;
        let c = self.nan_to_zero(c)?;
        let s = self.f(scale)?;
        let v = self.mul(MulOp::FMul, c, s)?;
        // Round half away from zero, as the packing functions define.
        let half = self.i(HALF)?;
        let sign_mask = self.i(SIGN)?;
        let sign = self.add(AddOp::And, v, sign_mask)?;
        let offset = self.add(AddOp::Or, half, sign)?;
        let shifted = self.add(AddOp::FAdd, v, offset)?;
        self.add1(AddOp::FToIz, shifted)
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
                let (lo, hi) = (self.src(a, 0)?, self.src(a, 1)?);
                let qlo = self.quantize_bits(lo)?;
                let qhi = self.quantize_bits(hi)?;
                let sixteen = self.i(16)?;
                let hi_shift = self.add(AddOp::Shl, qhi, sixteen)?;
                let r = self.add(AddOp::Or, qlo, hi_shift)?;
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
                    let f = self.add1(if signed { AddOp::IToF } else { AddOp::UToF }, v)?;
                    let scale = norm_scale(bits, signed);
                    let s = self.f(scale)?;
                    let q = self.div(f, s)?;
                    let r = if signed {
                        let neg_one = self.f(-1.0)?;
                        self.fminmax(q, neg_one, true)?
                    } else {
                        q
                    };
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
            Pack::Halves { .. } | Pack::UnpackHalves { .. } => {
                Err(Refusal::Unsupported(Unsupported::Half))
            }
        }
    }

    /// A single as a half's 16 bits, rounded to nearest, ties to even, a
    /// subnormal half kept: integer work on its fields.
    fn quantize_bits(&mut self, x: Src) -> Result<Src, Refusal> {
        let sixteen = self.i(16)?;
        let thirteen = self.i(13)?;
        let twenty_three = self.i(23)?;
        let one = Src::Imm(imm(1)?);
        let sign_bit = self.i(0x8000)?;
        let shifted = self.add(AddOp::Shr, x, sixteen)?;
        let sign = self.add(AddOp::And, shifted, sign_bit)?;
        let m = self.i(MAGNITUDE)?;
        let abs = self.add(AddOp::And, x, m)?;
        // A normal half: rebias, round at bit 13.
        let rebias = self.i(0x3800_0000)?;
        let normal = self.add(AddOp::Sub, abs, rebias)?;
        let lsb = self.add(AddOp::Shr, abs, thirteen)?;
        let lsb = self.add(AddOp::And, lsb, one)?;
        let bias = self.i(0x0fff)?;
        let normal = self.add(AddOp::Add, normal, bias)?;
        let normal = self.add(AddOp::Add, normal, lsb)?;
        let normal = self.add(AddOp::Shr, normal, thirteen)?;
        // A subnormal half: the significand shifted by 126 less the
        // exponent, rounded to nearest, ties to even.
        let field = self.add(AddOp::Shr, abs, twenty_three)?;
        let mant_mask = self.i(0x007f_ffff)?;
        let implicit = self.i(0x0080_0000)?;
        let sig = self.add(AddOp::And, abs, mant_mask)?;
        let sig = self.add(AddOp::Or, sig, implicit)?;
        let k126 = self.i(126)?;
        let shift = self.add(AddOp::Sub, k126, field)?;
        let kept = self.add(AddOp::Shr, sig, shift)?;
        let all = self.i(u32::MAX)?;
        let low_mask = self.add(AddOp::Shl, all, shift)?;
        let low_mask = self.add1(AddOp::Not, low_mask)?;
        let rest = self.add(AddOp::And, sig, low_mask)?;
        let shift_less = self.add(AddOp::Sub, shift, one)?;
        let halfway = self.add(AddOp::Shl, one, shift_less)?;
        let odd = self.add(AddOp::And, kept, one)?;
        let tie_up = self.add(AddOp::Add, rest, odd)?;
        self.flags(Op::Add(AddOp::Sub), halfway, Some(tie_up), Push::C)?;
        let up = self.truth(Sense::SET)?;
        let sub = self.add(AddOp::Add, kept, up)?;
        let least = self.i(0x3880_0000)?;
        self.flags(Op::Add(AddOp::Sub), abs, Some(least), Push::C)?;
        let h = self.pick(sub, normal)?;
        // Below every subnormal half: zero.
        let floor = self.i(0x3300_0000)?;
        self.flags(Op::Add(AddOp::Sub), abs, Some(floor), Push::C)?;
        let h = self.pick(Src::Imm(imm(0)?), h)?;
        // Rounded past the largest finite half: infinity.
        let inf_h = self.i(0x7c00)?;
        let top = self.i(0x477f_efff)?;
        self.flags(Op::Add(AddOp::Sub), top, Some(abs), Push::C)?;
        let h = self.pick(inf_h, h)?;
        // A NaN: quiet, its payload's top bits kept.
        let inf = self.i(INFINITY)?;
        self.flags(Op::Add(AddOp::Sub), inf, Some(abs), Push::C)?;
        let payload = self.add(AddOp::Shr, abs, thirteen)?;
        let pm = self.i(0x03ff)?;
        let payload = self.add(AddOp::And, payload, pm)?;
        let quiet = self.i(0x7e00)?;
        let nan = self.add(AddOp::Or, quiet, payload)?;
        let h = self.pick(nan, h)?;
        self.add(AddOp::Or, h, sign)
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
            let x = self.src(a, c)?;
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
                    (frac, whole)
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
                    (sig, e)
                }
            };
            let d = Self::dst(dst, c)?;
            self.mov(d, first, false)?;
            let s = Self::dst(second, c)?;
            self.mov(s, other, false)?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the IR instruction's own operands"
    )]
    pub(super) fn bitfield(
        &mut self,
        op: BitField,
        num: Num,
        by: Num,
        count: u32,
        dst: Reg,
        base: Reg,
        insert: Reg,
        offset: Reg,
        bits: Reg,
    ) -> Result<(), Refusal> {
        kind(num)?;
        kind(by)?;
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
            let x = self.src(a, c)?;
            let e = self.src(b, c)?;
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
            let d = Self::dst(dst, c)?;
            self.mov(d, r, false)?;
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
const fn norm_scale(bits: u32, signed: bool) -> f32 {
    match (bits, signed) {
        (8, true) => 127.0,
        (8, false) => 255.0,
        (16, true) => 32767.0,
        _ => 65535.0,
    }
}

/// The magic number, shift and whether the sum-halving step is needed for
/// an unsigned division by `d`, neither zero nor a power of two: the
/// least `2^(32+s) / d` rounded up that a 32-bit multiply-high holds
/// (Granlund and Montgomery, "Division by Invariant Integers using
/// Multiplication", 1994).
fn magic_u32(d: u32) -> (u32, u32, bool) {
    let d64 = u64::from(d);
    let s = 32 - (d - 1).leading_zeros();
    // m = ceil(2^(32+s) / d), 33 bits at most.
    let m = (1u128 << (32 + s)).div_ceil(u128::from(d64));
    if m < (1u128 << 32) {
        (u32::try_from(m).unwrap_or(0), s, false)
    } else {
        let low = u32::try_from(m - (1u128 << 32)).unwrap_or(0);
        (low, s, true)
    }
}
