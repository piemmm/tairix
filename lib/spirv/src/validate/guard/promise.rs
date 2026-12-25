//! What a module tells its host that nothing holds it to: that a sum never
//! overflows, that a loop runs only so often, that a pointer is aligned or lies
//! within its object, that a point is never reached, or that a value may be
//! computed less exactly.
//!
//! A host's compiler may take each for true, and so a bound the pass compares an
//! index with as already met, so the pass writes the module without them. Every
//! device answers as though they were never said: a point no lane was to reach
//! returns nought from its function.

use super::{arg_of, operand_id, reserve, GuardError, Pass};
use crate::encode::Arg;
use crate::enumerant::{Decoration, FunctionControl, LoopControl, MemoryAccess};
use crate::validate::view::Type;
use crate::{Id, Instruction, Module, Op, Operand, Value};

/// The decorations a value computed as it is written may not bear: each says
/// how it comes out, or lets a host compute it less exactly.
const DECORATIONS: [Decoration; 5] = [
    Decoration::RELAXED_PRECISION,
    Decoration::NO_SIGNED_WRAP,
    Decoration::NO_UNSIGNED_WRAP,
    Decoration::UNIFORM,
    Decoration::UNIFORM_ID,
];

/// What an instruction promises.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Promise {
    /// How a value comes out: a decoration, left out.
    Value,
    /// That a pointer lies within its object: a chain that does not say so.
    Within,
    /// That a pointer is aligned: an access that does not say so.
    Aligned,
    /// How often a loop runs, or that a function has no effect: a control of
    /// the bits given, which ask and promise nothing.
    Control(u32),
    /// That no lane reaches it: a return of nought.
    Unreachable,
}

impl Promise {
    /// What `instruction` promises.
    pub(super) fn of(module: &Module, instruction: &Instruction) -> Option<Self> {
        let operands = module.operands(instruction);
        let word = |n: usize| match module.value(operands.get(n)?) {
            Value::Word(word) => Some(word),
            _ => None,
        };
        let promised = |n| word(n).is_some_and(|word| DECORATIONS.contains(&Decoration(word)));
        let control = |asks: u32| {
            let held = word(2)?;
            (held & !asks != 0).then_some(Self::Control(held & asks))
        };
        match instruction.op() {
            Op::DECORATE | Op::DECORATE_ID => promised(1).then_some(Self::Value),
            Op::MEMBER_DECORATE => promised(2).then_some(Self::Value),
            Op::IN_BOUNDS_ACCESS_CHAIN => Some(Self::Within),
            Op::LOAD | Op::STORE | Op::COPY_MEMORY => {
                let masks = operands.get(first_mask(instruction.op())..).unwrap_or(&[]);
                let mut masks = masks.iter().map(|operand| module.value(operand));
                // One past an alignment is its bytes, which are not a mask.
                let first = masks.next();
                let aligned = says_aligned(first) || says_aligned(masks.next());
                aligned.then_some(Self::Aligned)
            }
            Op::LOOP_MERGE => control(LoopControl::UNROLL.0 | LoopControl::DONT_UNROLL.0),
            Op::FUNCTION => control(FunctionControl::INLINE.0 | FunctionControl::DONT_INLINE.0),
            Op::UNREACHABLE => Some(Self::Unreachable),
            _ => None,
        }
    }
}

/// Where the memory operands of `op`, a load, a store or a copy, begin.
const fn first_mask(op: Op) -> usize {
    if matches!(op, Op::LOAD) {
        3
    } else {
        2
    }
}

/// Whether the memory operand `mask` states an alignment.
fn says_aligned(mask: Option<Value<'_>>) -> bool {
    matches!(mask, Some(Value::Word(mask)) if mask & MemoryAccess::ALIGNED.0 != 0)
}

impl Pass<'_> {
    /// `instruction` as it stands, but for what it promises.
    pub(super) fn keep(&mut self, instruction: &Instruction) -> Result<(), GuardError> {
        let op = match Promise::of(self.module, instruction) {
            None => {
                let Some(sampled) = self.made_here(instruction)? else {
                    return Ok(self.out.copy(self.module, instruction)?);
                };
                self.set_args(self.module.operands(instruction))?;
                return self.emit_held(instruction, Some(sampled));
            }
            Some(Promise::Value) => return Ok(()),
            Some(Promise::Unreachable) => return self.leave(),
            Some(Promise::Within) => Op::ACCESS_CHAIN,
            Some(Promise::Aligned | Promise::Control(_)) => instruction.op(),
        };
        self.set_kept(instruction)?;
        Ok(self.out.emit(op, &self.args)?)
    }

    /// Return from the function at hand, nought where it returns a value.
    fn leave(&mut self) -> Result<(), GuardError> {
        let Some(ty) = self.returns else {
            return Ok(self.out.emit(Op::RETURN, &[])?);
        };
        let null = self.null(ty)?;
        Ok(self.out.emit(Op::RETURN_VALUE, &[Arg::Id(null)])?)
    }

    /// The arguments of `instruction`: as they stand, but for an alignment and
    /// what a control promises.
    pub(super) fn set_kept(&mut self, instruction: &Instruction) -> Result<(), GuardError> {
        let operands = self.module.operands(instruction);
        let op = instruction.op();
        match Promise::of(self.module, instruction) {
            Some(Promise::Aligned) => {
                let (named, masks) = operands
                    .split_at_checked(first_mask(op))
                    .ok_or(GuardError::Unguarded)?;
                self.set_args(named)?;
                self.push_masks(masks)
            }
            Some(Promise::Control(asks)) => {
                self.set_args(operands)?;
                // A function's type follows its control, and a loop's counts.
                self.args.truncate(if op == Op::FUNCTION { 4 } else { 3 });
                *self.args.get_mut(2).ok_or(GuardError::Unguarded)? = Arg::Word(asks);
                Ok(())
            }
            _ => self.set_args(operands),
        }
    }

    /// The arguments of the instruction being written: `operands` as they stand.
    pub(super) fn set_args(&mut self, operands: &[Operand]) -> Result<(), GuardError> {
        let module = self.module;
        self.args.clear();
        reserve(&mut self.args, operands.len())?;
        let args = operands.iter().map(|&operand| arg_of(module, operand));
        self.args.extend(args);
        Ok(())
    }

    /// The memory operands `masks` after the arguments held, but for an
    /// alignment.
    pub(super) fn push_masks(&mut self, masks: &[Operand]) -> Result<(), GuardError> {
        reserve(&mut self.args, masks.len())?;
        let mut masks = masks.iter().map(|mask| self.module.value(mask));
        while let Some(mask) = masks.next() {
            let Value::Word(held) = mask else {
                return Err(GuardError::Unguarded);
            };
            if says_aligned(Some(mask)) {
                masks.next();
            }
            self.args.push(Arg::Word(held & !MemoryAccess::ALIGNED.0));
        }
        Ok(())
    }

    /// Note the type of what `function`, an `OpFunction`, returns, where it
    /// returns a value.
    pub(super) fn enter(&mut self, function: &Instruction) -> Result<(), GuardError> {
        let ty: Id = operand_id(self.module, function, 0)?;
        let of = self.admitted.type_id(ty).ok_or(GuardError::Unguarded)?;
        let void = matches!(self.admitted.ty(of), Some(Type::Void));
        self.returns = (!void).then_some(ty);
        Ok(())
    }

    /// Whether `instruction` promises something, what the pass writes without
    /// it declared.
    pub(super) fn need_promise(&mut self, instruction: &Instruction) -> Result<bool, GuardError> {
        let promise = Promise::of(self.module, instruction);
        if let (Some(Promise::Unreachable), Some(ty)) = (promise, self.returns) {
            self.need_null(ty)?;
        }
        Ok(promise.is_some())
    }
}

#[cfg(test)]
#[path = "promise_tests.rs"]
mod tests;
