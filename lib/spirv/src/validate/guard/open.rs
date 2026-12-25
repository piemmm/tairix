//! Arithmetic a host leaves open, as the guard pass writes it: an operation
//! making an integer to which SPIR-V, or Vulkan's environment for it, gives no
//! answer for some operands — a division by nought, a remainder of negatives, a
//! shift past its width, a pack of what is no number, an image's size at a level
//! it has not — written out of ones that answer every operand, as the software
//! device does; and with them a clamp whose bounds cross and a shuffle's component
//! of neither vector, of floats too, and a gather's offset past what every device
//! takes.
//!
//! A host's compiler may take what has no answer never to happen, and so a
//! bound the pass compares an index with as already met: an open operation is a
//! way past it as an unclamped index is. One whose operands are seen never to
//! leave it open is kept.
//!
//! Floats are the host's own. Vulkan answers for none that mathematics does not
//! define, and nothing a module could write prevents one; a host's arithmetic
//! makes some float of it, held where an integer is made of it.

use super::seen::{
    bits_of, extended, float, glsl, is, least_of, one, ones, power, shape, three, two, width_of,
    Constant,
};
use super::{operand_id, reserve, GuardError, Pass, Written};
use crate::encode::Arg;
use crate::enumerant::ImageOperands;
use crate::validate::{Admitted, TEXEL_OFFSETS};
use crate::{GlslStd450, Id, Instruction, Module, Op, Operand, Value};

/// The bits of a bit field's base: Vulkan's, and so every admitted module's.
const FIELD_BITS: u64 = 32;

/// The component a shuffle names neither vector by.
const NO_COMPONENT: u32 = u32::MAX;

/// What an operation is left open by.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Open {
    /// A quotient or remainder: its divisor, where `divisor`, that may be
    /// nought or a minus one its dividend overflows by; or its negatives alone.
    Division { divisor: bool },
    /// A shift by its width or more.
    Shift,
    /// A bit field past its base.
    Field,
    /// A float its integer does not hold.
    Integer,
    /// A clamp whose least is past its greatest.
    Clamp,
    /// A shuffle's component of neither vector.
    Shuffle,
    /// A gather's computed offset, its operand here, past [`TEXEL_OFFSETS`].
    Offset(usize),
    /// A normalised pack of a float that is no number.
    Pack,
    /// An image's size at a level it has not.
    Level,
}

impl Open {
    /// What `instruction` is left open by, unless its operands are seen to be
    /// ones it answers.
    pub(super) fn of(admitted: &Admitted, instruction: &Instruction) -> Option<Self> {
        let module = admitted.module();
        let id = |n| operand_id(module, instruction, n).ok();
        let op = instruction.op();
        let (open, answered) = match op {
            Op::U_DIV | Op::U_MOD | Op::S_DIV | Op::S_REM | Op::S_MOD => {
                let divides = id(2)
                    .zip(id(3))
                    .is_some_and(|operands| divides(admitted, operands, signed(op)));
                let negatives = matches!(op, Op::S_REM | Op::S_MOD);
                let open = Self::Division { divisor: !divides };
                (open, Some(divides && !negatives))
            }
            Op::SHIFT_LEFT_LOGICAL | Op::SHIFT_RIGHT_LOGICAL | Op::SHIFT_RIGHT_ARITHMETIC => {
                let width = id(0).and_then(|ty| shape(admitted, ty));
                let answered = id(3)
                    .zip(width)
                    .map(|(by, (scalar, _))| shifts(admitted, by, bits_of(scalar)));
                (Self::Shift, answered)
            }
            Op::BIT_FIELD_INSERT | Op::BIT_FIELD_S_EXTRACT | Op::BIT_FIELD_U_EXTRACT => {
                let first = field_operands(op);
                let answered = id(first)
                    .zip(id(first + 1))
                    .map(|(offset, count)| spans(admitted, offset, count));
                (Self::Field, answered)
            }
            Op::CONVERT_F_TO_U | Op::CONVERT_F_TO_S => {
                let answered = Range::of(admitted, instruction)
                    .zip(id(2))
                    .map(|(range, from)| range.holds(admitted, from));
                (Self::Integer, answered)
            }
            Op::EXT_INST if clamp_of(module, instruction).is_some() => {
                let answered = id(5)
                    .zip(id(6))
                    .map(|(least, most)| ordered(admitted, least, most));
                (Self::Clamp, answered)
            }
            Op::EXT_INST if packs(module, instruction) => {
                (Self::Pack, id(PACKED).map(|from| numbers(admitted, from)))
            }
            Op::IMAGE_QUERY_SIZE_LOD => {
                let answered = id(2)
                    .zip(id(3))
                    .map(|(image, level)| has_level(admitted, image, level));
                (Self::Level, answered)
            }
            Op::VECTOR_SHUFFLE => {
                let named = |component: &Operand| module.value(component) != NOWHERE;
                let components = module.operands(instruction).get(4..);
                let answered = components.map(|components| components.iter().all(named));
                (Self::Shuffle, answered)
            }
            Op::IMAGE_GATHER | Op::IMAGE_DREF_GATHER => {
                let at = offset_operand(module, instruction)?;
                (Self::Offset(at), id(at).map(|by| reaches(admitted, by)))
            }
            _ => return None,
        };
        (!answered.unwrap_or(false)).then_some(open)
    }
}

/// Where a bit field's offset lies among its operands, its count after.
const fn field_operands(op: Op) -> usize {
    if matches!(op, Op::BIT_FIELD_INSERT) {
        4
    } else {
        3
    }
}

const NOWHERE: Value<'static> = Value::Word(NO_COMPONENT);

/// Whether `op`, a division or remainder, is of signed values.
const fn signed(op: Op) -> bool {
    !matches!(op, Op::U_DIV | Op::U_MOD)
}

/// Whether the divisor `b` of the dividend `a` is always one they divide by: a
/// constant, or one selected to be one where it is not.
fn divides(admitted: &Admitted, (a, b): (Id, Id), signed: bool) -> bool {
    let Some(width) = width_of(admitted, b) else {
        return false;
    };
    if let Some(constant) = Constant::of(admitted, b) {
        let minus = |bits| signed && bits == ones(width);
        return constant.components().all(|bits| bits != 0 && !minus(bits));
    }
    let equals = |id, value, bits| {
        two(admitted, id, Op::I_EQUAL)
            .is_some_and(|[compared, with]| compared == value && is(admitted, with, bits))
    };
    let Some([unsaid, one, by]) = three(admitted, b, Op::SELECT) else {
        return false;
    };
    let chosen = if signed {
        two(admitted, unsaid, Op::LOGICAL_OR).is_some_and(|[none, past]| {
            equals(none, by, 0)
                && two(admitted, past, Op::LOGICAL_AND).is_some_and(|[least, minus]| {
                    equals(least, a, least_of(width)) && equals(minus, by, ones(width))
                })
        })
    } else {
        equals(unsaid, by, 0)
    };
    chosen && is(admitted, one, 1)
}

/// Whether the shift `by` is always less than `width`: a constant, one masked
/// below it, or one selected to be nought where it is not.
fn shifts(admitted: &Admitted, by: Id, width: u32) -> bool {
    let below = |id| {
        Constant::of(admitted, id)
            .is_some_and(|constant| constant.components().all(|bits| bits < width.into()))
    };
    let masked =
        two(admitted, by, Op::BITWISE_AND).is_some_and(|[one, other]| below(one) || below(other));
    let selected = || {
        let [within, held, zero] = three(admitted, by, Op::SELECT)?;
        let [compared, most] = two(admitted, within, Op::U_LESS_THAN)?;
        Some(compared == held && is(admitted, most, width.into()) && is(admitted, zero, 0))
    };
    below(by) || masked || selected().unwrap_or(false)
}

/// Whether the bits a field of `count` from `offset` takes always lie in its
/// base: both constants, or each selected to.
fn spans(admitted: &Admitted, offset: Id, count: Id) -> bool {
    let constant = |id| Constant::of(admitted, id).map(|constant| constant.bits[0]);
    if let (Some(offset), Some(count)) = (constant(offset), constant(count)) {
        return offset
            .checked_add(count)
            .is_some_and(|end| end <= FIELD_BITS);
    }
    let selected = || {
        let [within, from, zero] = three(admitted, offset, Op::SELECT)?;
        let [compared, bits] = two(admitted, within, Op::U_LESS_THAN)?;
        let starts = compared == from && is(admitted, bits, FIELD_BITS) && is(admitted, zero, 0);
        let [inside, some, none] = three(admitted, count, Op::SELECT)?;
        let [fits, asked, room] = three(admitted, some, Op::SELECT)?;
        let [counted, limit] = two(admitted, fits, Op::U_LESS_THAN)?;
        let [bits, start] = two(admitted, room, Op::I_SUB)?;
        let start = one(admitted, start, Op::S_CONVERT).unwrap_or(start);
        let ends = inside == within
            && is(admitted, none, 0)
            && (counted, limit, start) == (asked, room, offset)
            && is(admitted, bits, FIELD_BITS);
        Some(starts && ends)
    };
    selected().unwrap_or(false)
}

/// Whether the clamp's constant `least` is at most its constant `most`.
fn ordered(admitted: &Admitted, least: Id, most: Id) -> bool {
    match (Constant::of(admitted, least), Constant::of(admitted, most)) {
        (Some(least), Some(most)) => least.at_most(&most),
        _ => false,
    }
}

/// The floats an integer type holds once each is truncated, and what the rest
/// are held to.
#[derive(Copy, Clone)]
struct Range {
    /// The float's width.
    float: u32,
    /// The greatest float the integers' least is made of, and the least float
    /// past their greatest, in its bits; infinities where it holds neither.
    low: u64,
    high: u64,
    /// The integers' least and greatest.
    least: u64,
    most: u64,
}

impl Range {
    /// Of `instruction`, a conversion from a float to an integer.
    fn of(admitted: &Admitted, instruction: &Instruction) -> Option<Self> {
        let module = admitted.module();
        let (to, _) = shape(admitted, operand_id(module, instruction, 0).ok()?)?;
        let float = width_of(admitted, operand_id(module, instruction, 2).ok()?)?;
        let width = bits_of(to);
        Some(if instruction.op() == Op::CONVERT_F_TO_S {
            Self {
                float,
                low: power(float, width - 1)? | least_of(float),
                high: power(float, width - 1)?,
                least: least_of(width),
                most: ones(width - 1),
            }
        } else {
            Self {
                float,
                low: 0,
                high: power(float, width)?,
                least: 0,
                most: ones(width),
            }
        })
    }

    /// Whether `from` always lies in it: clamped to constants that do, or
    /// selected to be nought where it does not.
    fn holds(&self, admitted: &Admitted, from: Id) -> bool {
        let selected = || {
            let [within, held, zero] = three(admitted, from, Op::SELECT)?;
            let [above, below] = two(admitted, within, Op::LOGICAL_AND)?;
            let [one, low] = two(admitted, above, Op::F_ORD_GREATER_THAN)?;
            let [other, high] = two(admitted, below, Op::F_ORD_LESS_THAN)?;
            let bounds = is(admitted, low, self.low) && is(admitted, high, self.high);
            Some((one, other) == (held, held) && bounds && is(admitted, zero, 0))
        };
        self.clamped(admitted, from).unwrap_or(false) || selected().unwrap_or(false)
    }

    fn clamped(&self, admitted: &Admitted, from: Id) -> Option<bool> {
        let module = admitted.module();
        let clamp = module.definition(from)?;
        let id = |n| operand_id(module, clamp, n).ok();
        if glsl(module, clamp) != Some(GlslStd450::N_CLAMP) {
            return Some(false);
        }
        let (least, most) = (id(5)?, id(6)?);
        if !ordered(admitted, least, most) {
            return Some(false);
        }
        let value = |bits| float(bits, self.float);
        let (low, high) = (value(self.low)?, value(self.high)?);
        let above = Constant::of(admitted, least)?
            .components()
            .all(|bits| value(bits).is_some_and(|least| least >= low && least > f64::NEG_INFINITY));
        let below = Constant::of(admitted, most)?
            .components()
            .all(|bits| value(bits).is_some_and(|most| most < high));
        Some(above && below)
    }
}

/// Where the computed offset of `instruction`, a gather, lies among its
/// operands: first past their mask, as a gather takes none a bit below names.
fn offset_operand(module: &Module, instruction: &Instruction) -> Option<usize> {
    const MASK: usize = 5;
    let Value::Word(mask) = module.value(module.operands(instruction).get(MASK)?) else {
        return None;
    };
    (mask & ImageOperands::OFFSET.0 != 0).then_some(MASK + 1)
}

/// The least and the greatest offset every device takes, as a component's bits.
const OFFSETS: [u64; 2] = [
    TEXEL_OFFSETS.start().cast_unsigned() as u64,
    TEXEL_OFFSETS.end().cast_unsigned() as u64,
];

/// Whether the offset `by` is always one every device takes: a constant of
/// such, or one selected to be the nearest where it is not.
fn reaches(admitted: &Admitted, by: Id) -> bool {
    let [least, most] = OFFSETS;
    if let Some(constant) = Constant::of(admitted, by) {
        let mut components = constant.components();
        return components.all(|bits| {
            i32::try_from(extended(bits, 32)).is_ok_and(|offset| TEXEL_OFFSETS.contains(&offset))
        });
    }
    let selected = || {
        let [above, high, raised] = three(admitted, by, Op::SELECT)?;
        let [compared, limit] = two(admitted, above, Op::S_GREATER_THAN)?;
        let lowered = compared == raised && is(admitted, limit, most) && is(admitted, high, most);
        let [below, low, offset] = three(admitted, raised, Op::SELECT)?;
        let [compared, limit] = two(admitted, below, Op::S_LESS_THAN)?;
        let lifted = compared == offset && is(admitted, limit, least) && is(admitted, low, least);
        Some(lowered && lifted)
    };
    selected().unwrap_or(false)
}

/// Where a pack names what it packs.
const PACKED: usize = 4;

/// Whether `instruction` makes an integer of floats held to one or below.
fn packs(module: &Module, instruction: &Instruction) -> bool {
    matches!(
        glsl(module, instruction),
        Some(
            GlslStd450::PACK_SNORM4X8
                | GlslStd450::PACK_UNORM4X8
                | GlslStd450::PACK_SNORM2X16
                | GlslStd450::PACK_UNORM2X16
        )
    )
}

/// Whether each component of the floats `from` is always a number: a constant of
/// numbers, or one selected to be nought where it is none.
fn numbers(admitted: &Admitted, from: Id) -> bool {
    let constant = || {
        let width = width_of(admitted, from)?;
        let constant = Constant::of(admitted, from)?;
        let mut components = constant.components();
        Some(components.all(|bits| float(bits, width).is_some()))
    };
    let selected = || {
        let [some, held, zero] = three(admitted, from, Op::SELECT)?;
        let [compared, nought] = two(admitted, some, Op::F_ORD_NOT_EQUAL)?;
        Some(compared == held && is(admitted, nought, 0) && is(admitted, zero, 0))
    };
    constant().or_else(selected).unwrap_or(false)
}

/// Whether `image` always has the level `level`: its first, or one selected to
/// be that where the image has none such.
fn has_level(admitted: &Admitted, image: Id, level: Id) -> bool {
    let selected = || {
        let [within, held, first] = three(admitted, level, Op::SELECT)?;
        let [compared, levels] = two(admitted, within, Op::U_LESS_THAN)?;
        let counted = one(admitted, levels, Op::IMAGE_QUERY_LEVELS)?;
        Some((compared, counted) == (held, image) && is(admitted, first, 0))
    };
    is(admitted, level, 0) || selected().unwrap_or(false)
}

/// The clamp `instruction` is; `None` for another.
fn clamp_of(module: &Module, instruction: &Instruction) -> Option<GlslStd450> {
    glsl(module, instruction).filter(|inst| {
        matches!(
            *inst,
            GlslStd450::F_CLAMP | GlslStd450::U_CLAMP | GlslStd450::S_CLAMP | GlslStd450::N_CLAMP
        )
    })
}

impl Pass<'_> {
    /// Declare what writing `instruction`, left `open`, names.
    pub(super) fn need_open(
        &mut self,
        open: Open,
        instruction: &Instruction,
    ) -> Result<(), GuardError> {
        let (module, op) = (self.module, instruction.op());
        let id = |n| operand_id(module, instruction, n);
        let ty = id(0)?;
        match open {
            Open::Division { divisor } => {
                if divisor {
                    let (of, by) = (self.typed(id(2)?)?, self.typed(id(3)?)?);
                    self.need_truth(by)?;
                    self.need_null(by)?;
                    self.need_constant(by, 1)?;
                    if signed(op) {
                        let width = self.width(by)?;
                        self.need_constant(of, least_of(width))?;
                        self.need_constant(by, ones(width))?;
                    }
                    if matches!(op, Op::U_DIV | Op::S_DIV) {
                        self.need_null(ty)?;
                    }
                }
                if op == Op::S_MOD {
                    self.need_truth(ty)?;
                    self.need_null(ty)?;
                }
                Ok(())
            }
            Open::Shift => {
                let by = self.typed(id(3)?)?;
                self.need_truth(by)?;
                let width = self.width(ty)?;
                self.need_constant(by, width.into())?;
                self.need_null(by)?;
                self.need_null(ty)
            }
            Open::Field => {
                self.need_bool()?;
                let first = field_operands(op);
                for n in [first, first + 1] {
                    let ty = self.typed(id(n)?)?;
                    self.need_constant(ty, FIELD_BITS)?;
                    self.need_null(ty)?;
                }
                Ok(())
            }
            Open::Integer => {
                let range = Range::of(self.admitted, instruction).ok_or(GuardError::Unguarded)?;
                let from = self.typed(id(2)?)?;
                self.need_truth(from)?;
                self.need_constant(from, range.low)?;
                self.need_constant(from, range.high)?;
                self.need_null(from)?;
                self.need_constant(ty, range.least)?;
                self.need_constant(ty, range.most)?;
                self.need_null(ty)
            }
            Open::Clamp => Ok(()),
            Open::Shuffle => self.need_null(ty),
            Open::Offset(at) => {
                let by = self.typed(id(at)?)?;
                self.need_truth(by)?;
                let [least, most] = OFFSETS;
                self.need_constant(by, least)?;
                self.need_constant(by, most)
            }
            Open::Pack => {
                let from = self.typed(id(PACKED)?)?;
                self.need_truth(from)?;
                self.need_null(from)
            }
            Open::Level => {
                let level = self.typed(id(3)?)?;
                self.need_truth(level)?;
                self.need_null(level)?;
                self.need_nought(ty, self.form(ty)?)
            }
        }
    }

    /// Write `instruction`, left `open`, as what answers it for every operand.
    pub(super) fn write_open(
        &mut self,
        open: Open,
        instruction: &Instruction,
    ) -> Result<(), GuardError> {
        let module = self.module;
        let id = |n| operand_id(module, instruction, n);
        let result = (instruction.op(), id(0)?, id(1)?);
        match open {
            Open::Division { divisor } => self.divide(result, (id(2)?, id(3)?), divisor),
            Open::Shift => self.shift(result, (id(2)?, id(3)?)),
            Open::Field => self.field(result, instruction),
            Open::Integer => self.integer(result, instruction),
            Open::Clamp => self.clamp_apart(result, instruction),
            Open::Shuffle => self.shuffle(result, instruction),
            Open::Offset(at) => self.gather(instruction, (at, id(at)?)),
            Open::Pack => self.pack(instruction, id(PACKED)?),
            Open::Level => self.size(result, (id(2)?, id(3)?)),
        }
    }

    /// A quotient or remainder of `a` by `b`: by nought it is nought, and the
    /// least value by minus one is itself, with nothing left.
    fn divide(
        &mut self,
        (op, ty, result): Written,
        (a, b): (Id, Id),
        divisor: bool,
    ) -> Result<(), GuardError> {
        let (mut none, mut by) = (None, b);
        if divisor {
            let (of, kind) = (self.typed(a)?, self.typed(b)?);
            let (truth, zero) = (self.truth(kind)?, self.null(kind)?);
            let nought = self.make(Op::I_EQUAL, truth, &[b, zero])?;
            let mut unsaid = nought;
            if signed(op) {
                let width = self.width(kind)?;
                let (least, minus) = (
                    self.constant(of, least_of(width))?,
                    self.constant(kind, ones(width))?,
                );
                let least = self.make(Op::I_EQUAL, truth, &[a, least])?;
                let minus = self.make(Op::I_EQUAL, truth, &[b, minus])?;
                let past = self.make(Op::LOGICAL_AND, truth, &[least, minus])?;
                unsaid = self.make(Op::LOGICAL_OR, truth, &[nought, past])?;
            }
            let one = self.constant(kind, 1)?;
            by = self.make(Op::SELECT, kind, &[unsaid, one, b])?;
            none = Some(nought);
        }
        match (op, none) {
            (Op::U_DIV | Op::S_DIV, Some(none)) => {
                let quotient = self.make(op, ty, &[a, by])?;
                let zero = self.null(ty)?;
                self.give((Op::SELECT, ty, result), &[none, zero, quotient])
            }
            (Op::U_MOD, Some(_)) => self.give((op, ty, result), &[a, by]),
            (Op::S_REM | Op::S_MOD, _) => {
                let quotient = self.make(Op::S_DIV, ty, &[a, by])?;
                let whole = self.make(Op::I_MUL, ty, &[quotient, by])?;
                if op == Op::S_REM {
                    return self.give((Op::I_SUB, ty, result), &[a, whole]);
                }
                // What is left has the dividend's sign, and is to have the
                // divisor's.
                let left = self.make(Op::I_SUB, ty, &[a, whole])?;
                let (truth, zero) = (self.truth(ty)?, self.null(ty)?);
                let moved = if self.positive(b)? {
                    self.make(Op::S_LESS_THAN, truth, &[left, zero])?
                } else {
                    let signs = self.make(Op::BITWISE_XOR, ty, &[left, by])?;
                    let unlike = self.make(Op::S_LESS_THAN, truth, &[signs, zero])?;
                    let some = self.make(Op::I_NOT_EQUAL, truth, &[left, zero])?;
                    self.make(Op::LOGICAL_AND, truth, &[unlike, some])?
                };
                let sum = self.make(Op::I_ADD, ty, &[left, by])?;
                self.give((Op::SELECT, ty, result), &[moved, sum, left])
            }
            _ => Err(GuardError::Unguarded),
        }
    }

    /// A shift of `base` by `by`: nought by its width or more.
    fn shift(&mut self, (op, ty, result): Written, (base, by): (Id, Id)) -> Result<(), GuardError> {
        let kind = self.typed(by)?;
        let width = self.width(ty)?;
        let width = self.constant(kind, width.into())?;
        let truth = self.truth(kind)?;
        let within = self.make(Op::U_LESS_THAN, truth, &[by, width])?;
        let zero = self.null(kind)?;
        let held = self.make(Op::SELECT, kind, &[within, by, zero])?;
        let shifted = self.make(op, ty, &[base, held])?;
        let zero = self.null(ty)?;
        self.give((Op::SELECT, ty, result), &[within, shifted, zero])
    }

    /// A bit field: of as many of its bits as its base has from its offset, and
    /// of none where that lies past the base.
    fn field(
        &mut self,
        (op, ty, result): Written,
        instruction: &Instruction,
    ) -> Result<(), GuardError> {
        let module = self.module;
        let id = |n| operand_id(module, instruction, n);
        let first = field_operands(op);
        let (offset, count) = (id(first)?, id(first + 1)?);
        let (kind, counts) = (self.typed(offset)?, self.typed(count)?);
        let truth = self.need_bool()?;
        let bits = self.constant(kind, FIELD_BITS)?;
        let within = self.make(Op::U_LESS_THAN, truth, &[offset, bits])?;
        let zero = self.null(kind)?;
        let start = self.make(Op::SELECT, kind, &[within, offset, zero])?;
        let beside = if self.width(kind)? == self.width(counts)? {
            start
        } else {
            self.make(Op::S_CONVERT, counts, &[start])?
        };
        let bits = self.constant(counts, FIELD_BITS)?;
        let room = self.make(Op::I_SUB, counts, &[bits, beside])?;
        let fits = self.make(Op::U_LESS_THAN, truth, &[count, room])?;
        let some = self.make(Op::SELECT, counts, &[fits, count, room])?;
        let none = self.null(counts)?;
        let taken = self.make(Op::SELECT, counts, &[within, some, none])?;
        if op == Op::BIT_FIELD_INSERT {
            self.give((op, ty, result), &[id(2)?, id(3)?, start, taken])
        } else {
            self.give((op, ty, result), &[id(2)?, start, taken])
        }
    }

    /// An integer made of a float: the type's nearest where it holds none so
    /// far, and nought of what is no number.
    fn integer(
        &mut self,
        (op, ty, result): Written,
        instruction: &Instruction,
    ) -> Result<(), GuardError> {
        let range = Range::of(self.admitted, instruction).ok_or(GuardError::Unguarded)?;
        let from = operand_id(self.module, instruction, 2)?;
        let kind = self.typed(from)?;
        let truth = self.truth(kind)?;
        let low = self.constant(kind, range.low)?;
        let above = self.make(Op::F_ORD_GREATER_THAN, truth, &[from, low])?;
        let high = self.constant(kind, range.high)?;
        let below = self.make(Op::F_ORD_LESS_THAN, truth, &[from, high])?;
        let within = self.make(Op::LOGICAL_AND, truth, &[above, below])?;
        let zero = self.null(kind)?;
        let held = self.make(Op::SELECT, kind, &[within, from, zero])?;
        let made = self.make(op, ty, &[held])?;
        let most = self.constant(ty, range.most)?;
        let past = self.make(Op::SELECT, ty, &[below, made, most])?;
        let (least, zero) = (self.constant(ty, range.least)?, self.null(ty)?);
        let under = self.make(Op::SELECT, ty, &[below, least, zero])?;
        self.give((Op::SELECT, ty, result), &[above, past, under])
    }

    /// A clamp as the greater of its value and its least, then the lesser of
    /// that and its greatest.
    fn clamp_apart(
        &mut self,
        (op, ty, result): Written,
        instruction: &Instruction,
    ) -> Result<(), GuardError> {
        let module = self.module;
        let id = |n| operand_id(module, instruction, n);
        let (set, value, least, most) = (id(2)?, id(4)?, id(5)?, id(6)?);
        let clamp = clamp_of(module, instruction).ok_or(GuardError::Unguarded)?;
        let (greater, lesser) = match clamp {
            GlslStd450::F_CLAMP => (GlslStd450::F_MAX, GlslStd450::F_MIN),
            GlslStd450::U_CLAMP => (GlslStd450::U_MAX, GlslStd450::U_MIN),
            GlslStd450::S_CLAMP => (GlslStd450::S_MAX, GlslStd450::S_MIN),
            _ => (GlslStd450::N_MAX, GlslStd450::N_MIN),
        };
        let raised = self.out.next_id()?;
        for (result, inst, [one, other]) in [
            (raised, greater, [value, least]),
            (result, lesser, [raised, most]),
        ] {
            let args = [
                Arg::Id(ty),
                Arg::Id(result),
                Arg::Id(set),
                Arg::Word(inst.0),
                Arg::Id(one),
                Arg::Id(other),
            ];
            self.out.emit(op, &args)?;
        }
        Ok(())
    }

    /// A shuffle: each component of neither vector nought.
    fn shuffle(
        &mut self,
        (op, ty, result): Written,
        instruction: &Instruction,
    ) -> Result<(), GuardError> {
        let module = self.module;
        let components = module.operands(instruction).get(4..).unwrap_or(&[]);
        let named = |component: &Operand| match module.value(component) {
            Value::Word(NO_COMPONENT) => Ok(None),
            Value::Word(component) => Ok(Some(component)),
            _ => Err(GuardError::Unguarded),
        };
        let (first, second) = (
            operand_id(module, instruction, 2)?,
            operand_id(module, instruction, 3)?,
        );
        let (held, zero) = (self.out.next_id()?, self.null(ty)?);
        self.args.clear();
        reserve(&mut self.args, 4 + components.len())?;
        self.args.extend([ty, held, first, second].map(Arg::Id));
        for component in components {
            self.args.push(Arg::Word(named(component)?.unwrap_or(0)));
        }
        self.out.emit(op, &self.args)?;
        // The components of what was made, then those of nought.
        let past = u32::try_from(components.len()).map_err(|_| GuardError::TooLarge)?;
        self.args.clear();
        self.args.extend([ty, result, held, zero].map(Arg::Id));
        for (at, component) in (0..past).zip(components) {
            let from = if named(component)?.is_some() {
                at
            } else {
                past
            };
            self.args.push(Arg::Word(from));
        }
        Ok(self.out.emit(op, &self.args)?)
    }

    /// A gather, its offset `by`, operand `at`, held to the nearest every device
    /// takes.
    fn gather(
        &mut self,
        instruction: &Instruction,
        (at, by): (usize, Id),
    ) -> Result<(), GuardError> {
        let kind = self.typed(by)?;
        let truth = self.truth(kind)?;
        let [least, most] = OFFSETS;
        let (least, most) = (self.constant(kind, least)?, self.constant(kind, most)?);
        let below = self.make(Op::S_LESS_THAN, truth, &[by, least])?;
        let raised = self.make(Op::SELECT, kind, &[below, least, by])?;
        let above = self.make(Op::S_GREATER_THAN, truth, &[raised, most])?;
        let held = self.make(Op::SELECT, kind, &[above, most, raised])?;
        let sampled = self.made_here(instruction)?;
        self.set_args(self.module.operands(instruction))?;
        *self.args.get_mut(at).ok_or(GuardError::Unguarded)? = Arg::Id(held);
        self.emit_held(instruction, sampled)
    }

    /// A normalised pack of the floats `from`, nought for each that is no number.
    fn pack(&mut self, instruction: &Instruction, from: Id) -> Result<(), GuardError> {
        let kind = self.typed(from)?;
        let (truth, zero) = (self.truth(kind)?, self.null(kind)?);
        let some = self.make(Op::F_ORD_NOT_EQUAL, truth, &[from, zero])?;
        let held = self.make(Op::SELECT, kind, &[some, from, zero])?;
        self.set_args(self.module.operands(instruction))?;
        *self.args.get_mut(PACKED).ok_or(GuardError::Unguarded)? = Arg::Id(held);
        Ok(self.out.emit(instruction.op(), &self.args)?)
    }

    /// The size of `image` at `level`: nought at a level it has not.
    fn size(
        &mut self,
        (op, ty, result): Written,
        (image, level): (Id, Id),
    ) -> Result<(), GuardError> {
        let kind = self.typed(level)?;
        let (truth, first) = (self.truth(kind)?, self.null(kind)?);
        let levels = self.make(Op::IMAGE_QUERY_LEVELS, kind, &[image])?;
        let within = self.make(Op::U_LESS_THAN, truth, &[level, levels])?;
        let held = self.make(Op::SELECT, kind, &[within, level, first])?;
        let size = self.make(op, ty, &[image, held])?;
        self.or_nought(self.form(ty)?, (ty, result), (within, size))
    }

    /// Whether `id` is a constant of signed integers above nought.
    fn positive(&self, id: Id) -> Result<bool, GuardError> {
        let negative = least_of(self.width(self.typed(id)?)?);
        Ok(Constant::of(self.admitted, id).is_some_and(|constant| {
            let mut components = constant.components();
            components.all(|bits| bits != 0 && bits & negative == 0)
        }))
    }
}

#[cfg(test)]
#[path = "open_tests.rs"]
mod tests;
