//! What a stage leaves in an output it never writes, and reads of one before it
//! does. A host answers neither, so what lies there may be what another program
//! left; the software device starts every output at nought. The pass stores
//! that as each entry point starts: nought, or for a point's size one, which is
//! what a size of nought is held to where it is drawn.

use alloc::vec::Vec;

use super::seen::{is, power};
use super::{constant, note, operand_id, pointer, push, reserve, GuardError, Held, Pass};
use crate::encode::Arg;
use crate::enumerant::{BuiltIn, Decoration, StorageClass};
use crate::validate::entry::EntryPoint;
use crate::validate::types::Ty;
use crate::validate::view::Type;
use crate::validate::Admitted;
use crate::{Id, Instruction, Op, TypeId};

/// An output an entry point's function starts: a variable, or a member of one
/// that is a block of built-ins.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Output {
    function: Id,
    variable: Id,
    member: Option<u32>,
    ty: TypeId,
    /// Whether it is a point's size.
    size: bool,
}

/// Every output of `admitted`'s entry points, by its function.
fn outputs(admitted: &Admitted) -> Result<Vec<Output>, GuardError> {
    let mut outputs = Vec::new();
    let entries = admitted.entry_points();
    for entry in entries {
        let located = entry.outputs().iter().map(|varying| varying.variable);
        let named = entry.globals().iter().copied();
        for variable in located.chain(named) {
            let Some((StorageClass::OUTPUT, ty)) = pointer(admitted, variable) else {
                continue;
            };
            // One function may be several entry points', and may store only
            // what each of them lists.
            let listed = entries
                .iter()
                .filter(|other| other.function() == entry.function())
                .all(|other| lists(other, variable));
            if listed {
                members(admitted, (entry.function(), variable, ty), &mut outputs)?;
            }
        }
    }
    outputs.sort_unstable();
    outputs.dedup();
    Ok(outputs)
}

fn lists(entry: &EntryPoint, variable: Id) -> bool {
    entry.globals().binary_search(&variable).is_ok()
        || entry
            .outputs()
            .iter()
            .any(|varying| varying.variable == variable)
}

/// Add to `outputs` the output `variable` of `ty`, or each member of it a stage
/// may write where it is a block of built-ins.
fn members(
    admitted: &Admitted,
    (function, variable, ty): (Id, Id, TypeId),
    outputs: &mut Vec<Output>,
) -> Result<(), GuardError> {
    let count = match admitted.ty(ty) {
        Some(Type::Struct { members }) => members,
        _ => 0,
    };
    let built_in = |member| admitted.member(ty, member).and_then(|m| m.built_in);
    if built_in(0).is_none() {
        let own = admitted.decoration(variable, None, Decoration::BUILT_IN);
        let output = Output {
            function,
            variable,
            member: None,
            ty,
            size: own == Some(BuiltIn::POINT_SIZE.0),
        };
        return push(outputs, output);
    }
    for index in 0..count {
        let member = admitted.member(ty, index).ok_or(GuardError::Unguarded)?;
        // Declared by every block a front end writes, and named by none.
        if matches!(
            member.built_in,
            Some(BuiltIn::CLIP_DISTANCE | BuiltIn::CULL_DISTANCE)
        ) {
            continue;
        }
        let output = Output {
            function,
            variable,
            member: Some(index),
            ty: member.ty,
            size: member.built_in == Some(BuiltIn::POINT_SIZE),
        };
        push(outputs, output)?;
    }
    Ok(())
}

/// Whether each entry point's function starts by storing every output it has
/// what it starts at.
pub(super) fn started(admitted: &Admitted) -> Result<bool, GuardError> {
    let outputs = outputs(admitted)?;
    let module = admitted.module();
    let instructions = module.instructions();
    for run in outputs.chunk_by(|a, b| a.function == b.function) {
        let function = run.first().map(|output| output.function);
        let body = function.and_then(|function| instructions.get(module.position(function)?..));
        let mut begun = Vec::new();
        reserve(&mut begun, run.len())?;
        begun.resize(run.len(), false);
        for instruction in body.unwrap_or(&[]).iter().filter(|i| !precedes(i.op())) {
            let id = |n| operand_id(module, instruction, n);
            let to = match instruction.op() {
                Op::ACCESS_CHAIN => continue,
                Op::STORE => names(admitted, id(0)?),
                _ => break,
            };
            let at = to.and_then(|to| {
                run.binary_search_by_key(&to, |output| (output.variable, output.member))
                    .ok()
            });
            if let Some((output, begun)) = at.and_then(|at| run.get(at).zip(begun.get_mut(at))) {
                *begun |= holds_start(admitted, id(1)?, output.size);
            }
        }
        if begun.contains(&false) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether `op` stands ahead of what a function does first.
const fn precedes(op: Op) -> bool {
    matches!(
        op,
        Op::FUNCTION | Op::LABEL | Op::VARIABLE | Op::LINE | Op::NO_LINE
    )
}

/// The variable `to` is, or the member of one it points to.
fn names(admitted: &Admitted, to: Id) -> Option<(Id, Option<u32>)> {
    let module = admitted.module();
    let definition = module.definition(to)?;
    match definition.op() {
        Op::VARIABLE => Some((to, None)),
        Op::ACCESS_CHAIN if module.operands(definition).len() == 4 => {
            let id = |n| operand_id(module, definition, n).ok();
            let (member, _) = constant(admitted, id(3)?)?;
            Some((id(2)?, Some(u32::try_from(member).ok()?)))
        }
        _ => None,
    }
}

/// Whether `value` is what an output starts at.
fn holds_start(admitted: &Admitted, value: Id, size: bool) -> bool {
    if size {
        return ONE.is_some_and(|one| is(admitted, value, one));
    }
    let definition = admitted.module().definition(value);
    definition.is_some_and(|value| value.op() == Op::CONSTANT_NULL)
}

/// A point's size of one, a 32-bit float's bits.
const ONE: Option<u64> = power(32, 0);

impl Pass<'_> {
    /// Declare what starting every output names, where they are not started:
    /// whether any is not.
    pub(super) fn need_outputs(&mut self) -> Result<bool, GuardError> {
        if started(self.admitted)? {
            return Ok(false);
        }
        self.outputs = outputs(self.admitted)?;
        for at in 0..self.outputs.len() {
            let output = self.output(at)?;
            let ty = self.declaration(output.ty)?;
            if output.size {
                self.need_constant(ty, ONE.ok_or(GuardError::Unguarded)?)?;
            } else {
                self.need_null(ty)?;
            }
            if let Some(member) = output.member {
                let index = self.need_wide()?;
                note(&mut self.constants, (index, member.into(), None))?;
                self.need_pointer(output.ty)?;
            }
        }
        Ok(true)
    }

    fn output(&self, at: usize) -> Result<Output, GuardError> {
        self.outputs.get(at).copied().ok_or(GuardError::Unguarded)
    }

    /// Declare what points to an output's member of the type `ty`.
    fn need_pointer(&mut self, ty: TypeId) -> Result<(), GuardError> {
        if self.pointers.iter().any(|&(of, _)| of == ty) {
            return Ok(());
        }
        let points = |held: &Ty| matches!(held, Ty::Pointer { class: StorageClass::OUTPUT, pointee } if *pointee == ty.index());
        let held = self.held(points)?;
        push(&mut self.pointers, (ty, held))
    }

    /// Declare each pointer type [`Self::need_pointer`] found the module lacks.
    pub(super) fn declare_pointers(&mut self) -> Result<(), GuardError> {
        for &(ty, Held { id, fresh }) in &self.pointers {
            if fresh {
                let args = [
                    Arg::Id(id),
                    Arg::Word(StorageClass::OUTPUT.0),
                    Arg::Id(self.declaration(ty)?),
                ];
                self.out.emit(Op::TYPE_POINTER, &args)?;
            }
        }
        Ok(())
    }

    /// Store what each output of the function at hand starts at, once ahead of
    /// `instruction` is what may stand ahead of a store.
    pub(super) fn start_outputs(&mut self, instruction: &Instruction) -> Result<(), GuardError> {
        let Some(function) = self.starting.filter(|_| !precedes(instruction.op())) else {
            return Ok(());
        };
        self.starting = None;
        let first = self
            .outputs
            .partition_point(|output| output.function < function);
        for at in first..self.outputs.len() {
            let output = self.output(at)?;
            if output.function != function {
                break;
            }
            let ty = self.declaration(output.ty)?;
            let value = if output.size {
                self.constant(ty, ONE.ok_or(GuardError::Unguarded)?)?
            } else {
                self.null(ty)?
            };
            let to = match output.member {
                None => output.variable,
                Some(member) => {
                    let index = self.wide.map(|held| held.id).ok_or(GuardError::Unguarded)?;
                    let index = self.constant(index, member.into())?;
                    let pointers = self.pointers.iter();
                    let ty = pointers
                        .clone()
                        .find(|&&(of, _)| of == output.ty)
                        .map(|&(_, held)| held.id)
                        .ok_or(GuardError::Unguarded)?;
                    self.make(Op::ACCESS_CHAIN, ty, &[output.variable, index])?
                }
            };
            self.out.emit(Op::STORE, &[to, value].map(Arg::Id))?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "outputs_tests.rs"]
mod tests;
