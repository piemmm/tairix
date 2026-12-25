//! A float split in two: `Modf` and `Frexp`, whose second part goes through a
//! pointer, and `FrexpStruct`, which keeps it beside the first.
//!
//! A host has no exponent for an infinity or for what is no number. The
//! software device answers that each stays what it is, its exponent nought, so
//! the pass splits nought in its place and answers the float's double, which is
//! an infinity or no number as it was. A part through a pointer a bounded index
//! reaches is stored only within its levels, so it is split beside the fraction
//! and stored on its own.

use super::seen::{glsl, infinity, is, three, two, width_of};
use super::{note, operand_id, GuardError, Pass};
use crate::encode::Arg;
use crate::validate::Admitted;
use crate::{GlslStd450, Id, Instruction, Op};

/// How a float is split.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct Parts {
    /// In a significand and an exponent, not a fraction and a whole number.
    exponent: bool,
    /// The float may be one of no exponent.
    open: bool,
    /// The pointer its second part goes through, where it goes through one.
    through: Option<Id>,
}

impl Parts {
    /// How `instruction` splits a float, one the pass may have to write.
    pub(super) fn of(admitted: &Admitted, instruction: &Instruction) -> Option<Self> {
        let module = admitted.module();
        let (exponent, through) = match glsl(module, instruction)? {
            GlslStd450::MODF => (false, true),
            GlslStd450::FREXP => (true, true),
            GlslStd450::FREXP_STRUCT => (true, false),
            _ => return None,
        };
        let x = operand_id(module, instruction, 4).ok()?;
        let through = if through {
            Some(operand_id(module, instruction, 5).ok()?)
        } else {
            None
        };
        Some(Self {
            exponent,
            open: exponent && !finite(admitted, x),
            through,
        })
    }

    /// Whether it leaves an exponent to the host.
    pub(super) const fn is_open(self) -> bool {
        self.open
    }

    /// The pointer its second part goes through.
    pub(super) const fn through(self) -> Option<Id> {
        self.through
    }
}

/// Whether the float `x` always has an exponent: one selected to be nought
/// where its magnitude is no less than infinity.
fn finite(admitted: &Admitted, x: Id) -> bool {
    let selected = || {
        let [within, held, zero] = three(admitted, x, Op::SELECT)?;
        let [magnitude, limit] = two(admitted, within, Op::F_ORD_LESS_THAN)?;
        let module = admitted.module();
        let absolute = module.definition(magnitude)?;
        let of = |n| operand_id(module, absolute, n).ok();
        let is_magnitude = glsl(module, absolute) == Some(GlslStd450::F_ABS) && of(4) == Some(held);
        let limit = is(admitted, limit, infinity(width_of(admitted, x)?)?);
        Some(is_magnitude && limit && is(admitted, zero, 0))
    };
    selected().unwrap_or(false)
}

impl Pass<'_> {
    /// Declare what splitting a float as `parts` names.
    pub(super) fn need_parts(
        &mut self,
        parts: Parts,
        instruction: &Instruction,
    ) -> Result<(), GuardError> {
        let kind = self.typed(operand_id(self.module, instruction, 4)?)?;
        if parts.open {
            let infinity = infinity(self.width(kind)?).ok_or(GuardError::Unguarded)?;
            self.need_truth(kind)?;
            self.need_constant(kind, infinity)?;
            self.need_null(kind)?;
        }
        if let Some(pointer) = parts.through {
            let second = self.pointee(pointer)?;
            note(&mut self.pairs, ((kind, second), None))?;
        }
        Ok(())
    }

    /// Write `instruction`, which splits a float as `parts`.
    pub(super) fn write_parts(
        &mut self,
        parts: Parts,
        instruction: &Instruction,
    ) -> Result<(), GuardError> {
        let module = self.module;
        let id = |n| operand_id(module, instruction, n);
        let (ty, result, set, x) = (id(0)?, id(1)?, id(2)?, id(4)?);
        let kind = self.typed(x)?;
        let (mut within, mut held) = (None, x);
        if parts.open {
            let truth = self.truth(kind)?;
            let infinity = infinity(self.width(kind)?).ok_or(GuardError::Unguarded)?;
            let limit = self.constant(kind, infinity)?;
            let magnitude = self.extended((set, GlslStd450::F_ABS), kind, x)?;
            let finite = self.make(Op::F_ORD_LESS_THAN, truth, &[magnitude, limit])?;
            let zero = self.null(kind)?;
            held = self.make(Op::SELECT, kind, &[finite, x, zero])?;
            within = Some(finite);
        }
        let (pair, second) = match parts.through {
            Some(pointer) => {
                let second = self.pointee(pointer)?;
                (self.pair((kind, second))?, Some((pointer, second)))
            }
            None => (ty, None),
        };
        let split = if parts.exponent {
            GlslStd450::FREXP_STRUCT
        } else {
            GlslStd450::MODF_STRUCT
        };
        let both = self.extended((set, split), pair, held)?;
        let fraction = |pass: &mut Self, result: Id| {
            let Some(within) = within else {
                return pass.part((kind, result), both, 0);
            };
            let first = pass.out.next_id()?;
            pass.part((kind, first), both, 0)?;
            let same = pass.make(Op::F_ADD, kind, &[x, x])?;
            pass.give((Op::SELECT, kind, result), &[within, first, same])
        };
        let Some((pointer, second)) = second else {
            let own = self.out.next_id()?;
            fraction(self, own)?;
            let [ty, result, own, both] = [ty, result, own, both].map(Arg::Id);
            let insert = [ty, result, own, both, Arg::Word(0)];
            return Ok(self.out.emit(Op::COMPOSITE_INSERT, &insert)?);
        };
        fraction(self, result)?;
        let whole = self.out.next_id()?;
        self.part((second, whole), both, 1)?;
        let store = [pointer, whole].map(Arg::Id);
        if !self.is_reached(pointer) {
            return Ok(self.out.emit(Op::STORE, &store)?);
        }
        let condition = self.condition(pointer)?;
        let (_, merge) = self.open(condition)?;
        self.out.emit(Op::STORE, &store)?;
        self.close(merge).map(drop)
    }

    /// The extended instruction `inst` of the set `set`, of `x`, into an id of
    /// its own of the type `ty`.
    fn extended(&mut self, (set, inst): (Id, GlslStd450), ty: Id, x: Id) -> Result<Id, GuardError> {
        let made = self.out.next_id()?;
        let args = [
            Arg::Id(ty),
            Arg::Id(made),
            Arg::Id(set),
            Arg::Word(inst.0),
            Arg::Id(x),
        ];
        self.out.emit(Op::EXT_INST, &args)?;
        Ok(made)
    }

    /// Member `member` of `both`, of the type `ty`, into `result`.
    fn part(&mut self, (ty, result): (Id, Id), both: Id, member: u32) -> Result<(), GuardError> {
        let [ty, result, both] = [ty, result, both].map(Arg::Id);
        let args = [ty, result, both, Arg::Word(member)];
        Ok(self.out.emit(Op::COMPOSITE_EXTRACT, &args)?)
    }

    /// The structure declared to hold a float's two parts, of the types `of`.
    fn pair(&self, of: (Id, Id)) -> Result<Id, GuardError> {
        self.pairs
            .binary_search_by_key(&of, |&(of, _)| of)
            .ok()
            .and_then(|at| self.pairs.get(at)?.1)
            .ok_or(GuardError::Unguarded)
    }

    /// The type of what the pointer `pointer` points to.
    fn pointee(&self, pointer: Id) -> Result<Id, GuardError> {
        let (_, ty) = super::pointer(self.admitted, pointer).ok_or(GuardError::Unguarded)?;
        self.declaration(ty)
    }
}

#[cfg(test)]
#[path = "parts_tests.rs"]
mod tests;
