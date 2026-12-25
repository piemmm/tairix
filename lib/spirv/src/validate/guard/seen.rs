//! What a value is seen to be whatever its module is given: a constant, or
//! what an instruction makes of others — the shapes the pass writes to hold a
//! value to what an operation answers, and its check looks for.

use super::operand_id;
use crate::validate::view::{Scalar, Type};
use crate::validate::Admitted;
use crate::{GlslStd450, Id, Instruction, Module, Op, Value};

/// A constant scalar or vector: each component's bits.
#[derive(Copy, Clone)]
pub(super) struct Constant {
    scalar: Scalar,
    pub(super) bits: [u64; 4],
    count: usize,
}

impl Constant {
    pub(super) fn of(admitted: &Admitted, id: Id) -> Option<Self> {
        let module = admitted.module();
        let definition = module.definition(id)?;
        let (scalar, count) = shape(admitted, module.result_type(definition)?)?;
        let mut constant = Self {
            scalar,
            bits: [0; 4],
            count: usize::try_from(count).ok()?,
        };
        let operands = module.operands(definition).get(2..).unwrap_or(&[]);
        match definition.op() {
            Op::CONSTANT_NULL => {}
            Op::CONSTANT => {
                let Value::Number(number) = module.value(operands.first()?) else {
                    return None;
                };
                constant.bits[0] = number & ones(bits_of(scalar));
            }
            Op::CONSTANT_COMPOSITE => {
                for (bits, constituent) in constant.bits.iter_mut().zip(operands) {
                    let Value::Id(constituent) = module.value(constituent) else {
                        return None;
                    };
                    let [first, ..] = Self::of(admitted, constituent)?.bits;
                    *bits = first;
                }
            }
            _ => return None,
        }
        Some(constant)
    }

    pub(super) fn components(&self) -> impl Iterator<Item = u64> + '_ {
        self.bits.iter().copied().take(self.count)
    }

    /// Whether each component's number is at most `other`'s.
    pub(super) fn at_most(&self, other: &Self) -> bool {
        self.components()
            .zip(other.components())
            .all(|(least, most)| match self.scalar {
                Scalar::Bool => false,
                Scalar::Int { signed: false, .. } => least <= most,
                Scalar::Int { width, .. } => extended(least, width) <= extended(most, width),
                Scalar::Float { width } => match (float(least, width), float(most, width)) {
                    (Some(least), Some(most)) => least <= most,
                    _ => false,
                },
            })
    }
}

/// The value of the constant integer `id`, within its width, and the width.
pub(super) fn constant(admitted: &Admitted, id: Id) -> Option<(u64, u32)> {
    let constant = Constant::of(admitted, id)?;
    match constant.scalar {
        Scalar::Int { width, .. } if constant.count == 1 => Some((constant.bits[0], width)),
        _ => None,
    }
}

/// Whether `id` is a constant each of whose components is `bits`.
pub(super) fn is(admitted: &Admitted, id: Id, bits: u64) -> bool {
    Constant::of(admitted, id)
        .is_some_and(|constant| constant.components().all(|held| held == bits))
}

/// The scalar the type `ty` declares is of, and how many.
pub(super) fn shape(admitted: &Admitted, ty: Id) -> Option<(Scalar, u32)> {
    match admitted.ty(admitted.type_id(ty)?)? {
        Type::Scalar(scalar) => Some((scalar, 1)),
        Type::Vector { scalar, count } => Some((scalar, count)),
        _ => None,
    }
}

/// The bits of each component of the value `id`.
pub(super) fn width_of(admitted: &Admitted, id: Id) -> Option<u32> {
    let module = admitted.module();
    let (scalar, _) = shape(admitted, module.result_type(module.definition(id)?)?)?;
    Some(bits_of(scalar))
}

/// The bits a component of the type `scalar` has.
pub(super) const fn bits_of(scalar: Scalar) -> u32 {
    match scalar {
        Scalar::Bool => 1,
        Scalar::Int { width, .. } | Scalar::Float { width } => width,
    }
}

/// `width` bits, all set.
pub(super) const fn ones(width: u32) -> u64 {
    match u64::MAX.checked_shr(64u32.saturating_sub(width)) {
        Some(ones) => ones,
        None => 0,
    }
}

/// The least signed integer of `width` bits; and a float's sign.
pub(super) const fn least_of(width: u32) -> u64 {
    1 << (width.saturating_sub(1) & 63)
}

/// `bits`, a signed integer of `width`, widened.
pub(super) const fn extended(bits: u64, width: u32) -> i64 {
    let past = 64u32.saturating_sub(width) & 63;
    (bits << past).cast_signed() >> past
}

/// The bits of a float's exponent and fraction, of `width`.
const fn float_parts(width: u32) -> Option<(u32, u32)> {
    Some(match width {
        16 => (5, 10),
        32 => (8, 23),
        64 => (11, 52),
        _ => return None,
    })
}

/// The bits of a float of `width` past every number.
pub(super) const fn infinity(width: u32) -> Option<u64> {
    match float_parts(width) {
        Some((exponents, fraction)) => Some(ones(exponents) << fraction),
        None => None,
    }
}

/// Two to the power `exponent` as a float of `width`, or infinity where it has
/// none so great.
pub(super) const fn power(width: u32, exponent: u32) -> Option<u64> {
    let Some((exponents, fraction)) = float_parts(width) else {
        return None;
    };
    let biased = ones(exponents - 1) + exponent as u64;
    if biased < ones(exponents) {
        Some(biased << fraction)
    } else {
        infinity(width)
    }
}

/// The number the float `code` of `width` holds; `None` for none, and for one
/// below the normal ones, which no bound is.
pub(super) fn float(code: u64, width: u32) -> Option<f64> {
    let (exponents, fraction) = float_parts(width)?;
    let (exponent, held) = (code >> fraction & ones(exponents), code & ones(fraction));
    let sign = if code & least_of(width) == 0 {
        1.0
    } else {
        -1.0
    };
    if exponent == ones(exponents) {
        return (held == 0).then_some(sign * f64::INFINITY);
    }
    if exponent == 0 {
        return (held == 0).then_some(0.0);
    }
    let double = (exponent + 1023 - ones(exponents - 1)) << 52 | held << (52 - fraction);
    Some(sign * f64::from_bits(double))
}

/// The extended instruction `instruction` is, where it is one.
pub(super) fn glsl(module: &Module, instruction: &Instruction) -> Option<GlslStd450> {
    if instruction.op() != Op::EXT_INST {
        return None;
    }
    match module.value(module.operands(instruction).get(3)?) {
        Value::Word(number) => Some(GlslStd450(number)),
        _ => None,
    }
}

/// Operand `n` of `id`, made by `op`, past its type and itself.
fn made_of(admitted: &Admitted, id: Id, op: Op, n: usize) -> Option<Id> {
    let module = admitted.module();
    let definition = module.definition(id).filter(|made| made.op() == op)?;
    operand_id(module, definition, 2 + n).ok()
}

/// The operand of `id`, made by `op` of one.
pub(super) fn one(admitted: &Admitted, id: Id, op: Op) -> Option<Id> {
    made_of(admitted, id, op, 0)
}

/// The operands of `id`, made by `op` of two.
pub(super) fn two(admitted: &Admitted, id: Id, op: Op) -> Option<[Id; 2]> {
    Some([made_of(admitted, id, op, 0)?, made_of(admitted, id, op, 1)?])
}

/// The operands of `id`, made by `op` of three.
pub(super) fn three(admitted: &Admitted, id: Id, op: Op) -> Option<[Id; 3]> {
    let [first, second] = two(admitted, id, op)?;
    Some([first, second, made_of(admitted, id, op, 2)?])
}
