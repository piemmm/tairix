//! The verifier: a function every backend may compile. Each value is defined
//! once and used only where its definition dominates; every operand has the
//! type its instruction reads; every edge gives its block's parameters their
//! types; no edge enters the entry block, whose parameters are the
//! function's arguments.

use alloc::vec::Vec;

use tairix_flowgraph::{Dominators, Fault, Graph};

use crate::ir::{Block, Function, Inst, Terminator, Type, Value, MAX_ARGS};

/// Why a function is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyError {
    /// A value is defined twice, or not at all, or past the type table.
    Definition(Value),
    /// A value is used where its definition does not dominate.
    Dominance(Value),
    /// An operand or result has the wrong type.
    Type(Value),
    /// A load or store moves more than its value holds.
    Width(Value),
    /// A call or the function takes more than [`crate::ir::MAX_ARGS`].
    Arguments,
    /// An edge's arguments do not match its block's parameters.
    Edge(Block),
    /// A block is out of range, or the entry block is entered by an edge.
    Target(Block),
    /// A return does not answer what the function returns.
    Return(Block),
    /// An instruction's result and the value it defines disagree: one
    /// without the other.
    Result(Block),
    /// It has more blocks or edges than are numbered.
    TooLarge,
    /// The memory checking it takes could not be had.
    OutOfMemory,
}

impl From<Fault> for VerifyError {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Stray => Self::TooLarge,
            Fault::OutOfMemory => Self::OutOfMemory,
        }
    }
}

/// Check `func`.
///
/// # Errors
///
/// The first fault found.
pub fn verify(func: &Function) -> Result<(), VerifyError> {
    let defined = definitions(func)?;
    check_types(func)?;
    let order = order(func)?;
    for (at, block) in (0u32..).zip(&func.blocks) {
        if !order.reaches(at) {
            // Never run, never compiled past its own checks.
            continue;
        }
        let made_before = |used: Value, position: usize| {
            let made = defined.get(used.index()).copied().flatten();
            let (block, place) = made.ok_or(VerifyError::Definition(used))?;
            let before = if block == at {
                place <= position
            } else {
                order.dominates(block, at)
            };
            before.then_some(()).ok_or(VerifyError::Dominance(used))
        };
        for (position, (_, inst)) in block.insts.iter().enumerate() {
            for used in inst.uses() {
                made_before(used, position)?;
            }
        }
        for used in block.term.uses() {
            made_before(used, block.insts.len())?;
        }
    }
    Ok(())
}

/// Where each value is defined, as each is: its block, and its place in it — a block's
/// parameters before its first instruction.
fn definitions(func: &Function) -> Result<Vec<Option<(u32, usize)>>, VerifyError> {
    let count = func.types.len();
    let mut defined = Vec::new();
    defined
        .try_reserve_exact(count)
        .map_err(|_| VerifyError::OutOfMemory)?;
    defined.resize(count, None);
    let mut define = |value: Value, at: (u32, usize)| {
        let slot = defined
            .get_mut(value.index())
            .ok_or(VerifyError::Definition(value))?;
        if slot.replace(at).is_some() {
            return Err(VerifyError::Definition(value));
        }
        Ok(())
    };
    for (n, block) in (0u32..).zip(&func.blocks) {
        for &param in &block.params {
            define(param, (n, 0))?;
        }
        for (position, (value, _)) in block.insts.iter().enumerate() {
            if let Some(value) = *value {
                // After the instruction itself, so it reads none of its own.
                define(value, (n, position + 1))?;
            }
        }
    }
    match (0u32..).zip(&defined).find(|(_, at)| at.is_none()) {
        Some((value, _)) => Err(VerifyError::Definition(Value(value))),
        None => Ok(defined),
    }
}

/// Which of `func`'s blocks run before which however it goes. Its edges lead to blocks it
/// has.
fn order(func: &Function) -> Result<Dominators, VerifyError> {
    let edges = (0u32..).zip(&func.blocks).flat_map(|(from, block)| {
        let to = block.term.successors().map(|(to, _)| to.0);
        to.map(move |to| (from, to))
    });
    let graph = Graph::of(func.blocks.len(), edges)?;
    Ok(Dominators::of(&graph, &graph.reversed()?, Block::ENTRY.0)?)
}

/// Every instruction's operands of the types it reads, every edge matching
/// its block, and every return the function's.
fn check_types(func: &Function) -> Result<(), VerifyError> {
    let ty = |value: Value| func.types.get(value.index()).copied();
    let want = |value: Value, expected: Type| {
        if ty(value) == Some(expected) {
            Ok(())
        } else {
            Err(VerifyError::Type(value))
        }
    };
    let entry_params = func.blocks.first().map_or(0, |entry| entry.params.len());
    if entry_params > MAX_ARGS {
        return Err(VerifyError::Arguments);
    }
    for (n, block) in func.blocks.iter().enumerate() {
        let here = Block(u32::try_from(n).unwrap_or(u32::MAX));
        for (defines, inst) in &block.insts {
            let result = match *inst {
                Inst::Const { ty, imm } => {
                    if ty.wrap(imm) != imm {
                        return Err(VerifyError::Result(here));
                    }
                    Some(ty)
                }
                Inst::Unary { a, .. } => ty(a),
                Inst::Binary { a, b, .. } => {
                    want(b, ty(a).ok_or(VerifyError::Type(a))?)?;
                    ty(a)
                }
                Inst::Icmp { a, b, .. } => {
                    want(b, ty(a).ok_or(VerifyError::Type(a))?)?;
                    Some(Type::I32)
                }
                Inst::Select { cond, a, b } => {
                    want(cond, Type::I32)?;
                    want(b, ty(a).ok_or(VerifyError::Type(a))?)?;
                    ty(a)
                }
                Inst::Extend { a, .. } => {
                    want(a, Type::I32)?;
                    Some(Type::I64)
                }
                Inst::Reduce { a } => {
                    want(a, Type::I64)?;
                    Some(Type::I32)
                }
                Inst::Load {
                    width,
                    ty: loaded,
                    base,
                    ..
                } => {
                    want(base, Type::I64)?;
                    if width.bits() > loaded.bits() {
                        return Err(VerifyError::Width(base));
                    }
                    Some(loaded)
                }
                Inst::Store {
                    width, value, base, ..
                } => {
                    want(base, Type::I64)?;
                    let held = ty(value).ok_or(VerifyError::Type(value))?;
                    if width.bits() > held.bits() {
                        return Err(VerifyError::Width(value));
                    }
                    None
                }
                Inst::Call {
                    table,
                    ref args,
                    ret,
                    ..
                } => {
                    want(table, Type::I64)?;
                    if args.len() > MAX_ARGS {
                        return Err(VerifyError::Arguments);
                    }
                    // A helper takes a word of either type, but of this
                    // function.
                    if let Some(&arg) = args.iter().find(|&&arg| ty(arg).is_none()) {
                        return Err(VerifyError::Definition(arg));
                    }
                    ret
                }
            };
            match (*defines, result) {
                (Some(value), Some(result)) => want(value, result)?,
                (None, None) => {}
                (Some(_), None) | (None, Some(_)) => return Err(VerifyError::Result(here)),
            }
        }
        check_edges(func, here, &block.term)?;
    }
    Ok(())
}

/// The block's terminator: edges to blocks there are, giving their
/// parameters' types, and returns of the function's type.
fn check_edges(func: &Function, here: Block, term: &Terminator) -> Result<(), VerifyError> {
    let ty = |value: Value| func.types.get(value.index()).copied();
    if let Terminator::Branch { cond, .. } = *term {
        if ty(cond) != Some(Type::I32) {
            return Err(VerifyError::Type(cond));
        }
    }
    if let Terminator::Return { value } = *term {
        let answered = value.map(ty);
        return match (func.ret, answered) {
            (None, None) => Ok(()),
            (Some(expected), Some(Some(got))) if expected == got => Ok(()),
            _ => Err(VerifyError::Return(here)),
        };
    }
    for (target, args) in term.successors() {
        if target.index() == 0 {
            return Err(VerifyError::Target(target));
        }
        let block = func
            .blocks
            .get(target.index())
            .ok_or(VerifyError::Target(target))?;
        if block.params.len() != args.len() {
            return Err(VerifyError::Edge(target));
        }
        for (&param, &arg) in block.params.iter().zip(args) {
            if ty(param) != ty(arg) || ty(arg).is_none() {
                return Err(VerifyError::Edge(target));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "verify_tests.rs"]
mod tests;
