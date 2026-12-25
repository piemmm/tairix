//! The guard pass (`plans/SHADER.md` SH6): a folded module as a device that
//! hands it to a host's compiler is given it. Every dynamic index into an array,
//! matrix or vector is held within the level it steps into — a read past it
//! zero, a write past it nothing — as the software device holds every access; a
//! dynamic vector component likewise. And the host is left nothing to assume:
//! every integer has the software device's answer, whatever it is computed from
//! ([`open`], [`parts`]), the module promises nothing ([`promise`]), and every
//! output starts at nought ([`outputs`]).
//!
//! Each such index is compared with what it reaches of its level, and the
//! access made through it clamped to the last element it reaches. A load's
//! value is selected to its type's null; a store, an atomic, and a composite
//! load before 1.4, whose `OpSelect` takes no composite, are predicated, their
//! block split around them. The result is admitted again and confirmed by
//! [`Guarded::new`], which trusts nothing of the pass.

use alloc::vec::Vec;

use super::allow::{class, Class, V1_4};
use super::fold::{literal, settled};
use super::memory::reach;
use super::types::{Holds, Scalar as Resolved, Ty};
use super::view::{Scalar, Type, TypeId};
use super::{Admitted, Refusal, Rule};
use crate::decode::decode_owned;
use crate::encode::{Arg, Encoder};
use crate::enumerant::{Capability, Decoration, MemoryAccess, StorageClass};
use crate::{EncodeError, Fault, Id, Instruction, Module, Op, Operand, Value, MAX_INSTRUCTIONS};

mod open;
mod outputs;
mod parts;
mod promise;
mod seen;

use open::Open;
use outputs::Output;
use parts::Parts;
use promise::Promise;
use seen::{bits_of, constant, shape};

/// Why a module could not be guarded.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GuardError {
    /// The memory guarding needs could not be had.
    OutOfMemory,
    /// The guarded module would pass a module's bounds: its bytes, its
    /// instructions or ids, or one of the validator's.
    TooLarge,
    /// The module is not [folded](Admitted::fold), so a host would evaluate a
    /// specialization its own way, or read what was never written.
    Unfolded,
    /// The validator refused the guarded module: the pass's fault.
    Refused(Refusal),
    /// The pass could not write the module, or left what [`Guarded::new`] found:
    /// its fault.
    Unguarded,
}

impl From<EncodeError> for GuardError {
    fn from(error: EncodeError) -> Self {
        match error {
            EncodeError::OutOfMemory => Self::OutOfMemory,
            EncodeError::TooLarge | EncodeError::TooLong | EncodeError::IdsExhausted => {
                Self::TooLarge
            }
            EncodeError::IdNotIssued | EncodeError::InteriorNul => Self::Unguarded,
        }
    }
}

/// An admitted module that leaves a host no index past a length, nothing to
/// assume, no output to start and nothing a fold evaluates or defines.
#[derive(Debug)]
pub struct Guarded(Admitted);

impl Guarded {
    /// `admitted`, where it is folded, every dynamic index into an array, matrix
    /// or vector and every dynamic vector component is clamped to the last
    /// element it reaches, every operation making an integer answers whatever it
    /// may be given, nothing is promised, and each entry point starts its
    /// outputs; `None` where any of it is not so.
    #[must_use]
    pub fn new(admitted: Admitted) -> Option<Self> {
        let held = |instruction: &Instruction| {
            settled(admitted.module(), instruction)
                && bounded(&admitted, instruction)
                && Open::of(&admitted, instruction).is_none()
                && !Parts::of(&admitted, instruction).is_some_and(Parts::is_open)
                && Promise::of(admitted.module(), instruction).is_none()
        };
        let every = admitted.module().instructions().iter().all(held);
        let started = outputs::started(&admitted).unwrap_or(false);
        (every && started).then_some(Self(admitted))
    }

    /// The module.
    #[must_use]
    pub const fn admitted(&self) -> &Admitted {
        &self.0
    }
}

impl Admitted {
    /// This module, a folded one, guarded: as it stands where nothing in it
    /// needs the pass, rewritten and admitted again where something does.
    ///
    /// # Errors
    ///
    /// [`GuardError::Unfolded`] for a module no fold made or would keep,
    /// [`GuardError::TooLarge`] for a guarded module past a module's bounds,
    /// [`GuardError::OutOfMemory`] for memory the host refuses, and
    /// [`GuardError::Refused`] or [`GuardError::Unguarded`] for the pass's
    /// own fault.
    pub fn guarded(self) -> Result<Guarded, GuardError> {
        let module = self.module();
        if !module.instructions().iter().all(|i| settled(module, i)) {
            return Err(GuardError::Unfolded);
        }
        let written = {
            let mut pass = Pass::new(&self)?;
            if pass.survey()? {
                Some(pass.write()?)
            } else {
                None
            }
        };
        let Some(bytes) = written else {
            return Guarded::new(self).ok_or(GuardError::Unguarded);
        };
        drop(self);
        let module = decode_owned(bytes, MAX_INSTRUCTIONS).map_err(|error| match error.fault {
            Fault::TooLarge | Fault::TooManyInstructions => GuardError::TooLarge,
            _ => GuardError::Unguarded,
        })?;
        let admitted = Self::new(module).map_err(|refusal| match refusal.rule {
            Rule::Limit(_) => GuardError::TooLarge,
            Rule::OutOfMemory => GuardError::OutOfMemory,
            _ => GuardError::Refused(refusal),
        })?;
        Guarded::new(admitted).ok_or(GuardError::Unguarded)
    }
}

/// What the pass does with one instruction.
#[derive(Copy, Clone, Debug)]
enum Plan {
    Keep,
    /// An access chain off a reached pointer, or stepping by the dynamic
    /// indexes [`Pass::steps`] holds into bounded levels.
    Chain,
    /// A copy of a reached pointer.
    Alias,
    /// A load through a reached pointer.
    Load(Nought),
    /// A store through a reached pointer.
    Store,
    /// An atomic through a reached pointer.
    Atomic,
    /// A copy between pointers either of which is reached: a load of the
    /// pointee, guarded where its source is, then a store, predicated where
    /// its target is.
    Memory {
        load: Option<Nought>,
        store: bool,
        pointee: Id,
    },
    /// A dynamic vector extraction or insertion by an index that may be past
    /// the vector.
    Vector(Index),
    /// An operation some of whose operands it has no answer for.
    Open(Open),
    /// A float split in two, of no exponent or through a reached pointer.
    Parts(Parts),
}

/// How a value read past what holds it is nought.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Nought {
    /// Its value selected by the condition.
    Select,
    /// Its value, a vector of this many components, selected by the condition
    /// splatted: before 1.4 a vector is selected a component at a time.
    Splat(u32),
    /// Predicated, its value merged with null.
    Split,
}

/// An index the pass bounds.
#[derive(Copy, Clone, Debug)]
struct Index {
    id: Id,
    /// Its type, and that type's width.
    ty: Id,
    width: u32,
    /// The length of the level it steps into.
    length: u32,
}

/// A dynamic index of an access chain into a bounded level.
#[derive(Copy, Clone, Debug)]
struct Step {
    /// Its operand, among the chain's.
    operand: usize,
    index: Index,
}

/// A type the pass names: one the module declares, or one it declares.
#[derive(Copy, Clone, Debug)]
struct Held {
    id: Id,
    fresh: bool,
}

/// A block the pass splits.
#[derive(Copy, Clone, Debug)]
struct Split {
    label: Id,
    /// The label its last segment takes, which a successor's `OpPhi` names in
    /// its place.
    last: Id,
    /// How many accesses split it.
    count: u32,
    /// Its `OpLoopMerge`'s position where it is a loop header: that stays at
    /// its head, the rest of it moving to a block of its own, as the merge
    /// must stand in the block a back edge returns to.
    merge: Option<u32>,
}

/// A guard under way: what its survey found, then the module being written.
struct Pass<'a> {
    admitted: &'a Admitted,
    module: &'a Module,
    out: Encoder,
    /// Each instruction defining a pointer a bounded index reaches, by
    /// ascending position.
    reached: Vec<u32>,
    /// Each block split, by ascending label once surveyed.
    splits: Vec<Split>,
    boolean: Option<Held>,
    /// A 32-bit integer type, a 16-bit index is widened to.
    wide: Option<Held>,
    /// Boolean vectors of two, three and four components.
    vectors: [Option<Held>; 3],
    /// Each constant declared, by its type and its value, which each component
    /// of a vector takes.
    constants: Vec<(Id, u64, Option<Id>)>,
    /// Each null declared, by its type.
    nulls: Vec<(Id, Option<Id>)>,
    /// Each structure declared, by its two members' types.
    pairs: Vec<((Id, Id), Option<Id>)>,
    /// The arithmetic capabilities a value the pass selects or merges needs
    /// that the module does not declare.
    capabilities: Vec<Capability>,
    /// The outputs entry points are to start, by function, and the types
    /// that point to members of them.
    outputs: Vec<Output>,
    pointers: Vec<(TypeId, Held)>,
    /// The function whose outputs wait to be started.
    starting: Option<Id>,
    /// The type the function at hand returns a value of.
    returns: Option<Id>,
    /// The dynamic bounded indexes of the access chain at hand.
    steps: Vec<Step>,
    /// The operands of the instruction being written.
    args: Vec<Arg<'a>>,
    /// The condition each reached pointer is within its levels on, by its
    /// definition's ascending position.
    conditions: Vec<(u32, Id)>,
    /// The block being written where it is split, the splits it has left, the
    /// segment being written, and whether its head waits to be moved.
    block: Option<Split>,
    left: u32,
    segment: Option<Id>,
    head: bool,
    /// Each sampled image the block being written, where it is split, has made
    /// so far, by its ascending position: the id it was last made as, and in
    /// which segment.
    sampled: Vec<(u32, Id, Option<Id>)>,
}

impl<'a> Pass<'a> {
    fn new(admitted: &'a Admitted) -> Result<Self, GuardError> {
        Ok(Self {
            admitted,
            module: admitted.module(),
            out: Encoder::rewriting(admitted.module())?,
            reached: Vec::new(),
            splits: Vec::new(),
            boolean: None,
            wide: None,
            vectors: [None; 3],
            constants: Vec::new(),
            nulls: Vec::new(),
            pairs: Vec::new(),
            capabilities: Vec::new(),
            outputs: Vec::new(),
            pointers: Vec::new(),
            starting: None,
            returns: None,
            steps: Vec::new(),
            args: Vec::new(),
            conditions: Vec::new(),
            block: None,
            left: 0,
            segment: None,
            head: false,
            sampled: Vec::new(),
        })
    }

    /// Find what the pass must do, declaring the ids of every type, label,
    /// constant and null it will name: whether it must do anything.
    fn survey(&mut self) -> Result<bool, GuardError> {
        let module = self.module;
        let mut any = self.need_outputs()?;
        let mut block: Option<(Id, u32, Option<u32>)> = None;
        for (position, instruction) in (0u32..).zip(module.instructions()) {
            any |= self.need_promise(instruction)?;
            match instruction.op() {
                Op::FUNCTION => {
                    self.enter(instruction)?;
                    continue;
                }
                Op::LABEL => {
                    block = module.result(instruction).map(|label| (label, 0, None));
                    continue;
                }
                Op::LOOP_MERGE => {
                    if let Some((_, _, merge)) = block.as_mut() {
                        *merge = Some(position);
                    }
                    continue;
                }
                op if terminates(op) => {
                    if let Some((label, count, merge)) = block.take().filter(|b| b.1 > 0) {
                        let last = self.out.next_id()?;
                        push(
                            &mut self.splits,
                            Split {
                                label,
                                last,
                                count,
                                merge,
                            },
                        )?;
                    }
                    continue;
                }
                _ => {}
            }
            let splits = match self.plan(instruction)? {
                Plan::Keep => continue,
                Plan::Chain => {
                    for at in 0..self.steps.len() {
                        let step = self.steps.get(at).copied().ok_or(GuardError::Unguarded)?;
                        self.need_clamp(step.index)?;
                    }
                    push(&mut self.reached, position)?;
                    0
                }
                Plan::Alias => {
                    push(&mut self.reached, position)?;
                    0
                }
                Plan::Load(form) => {
                    self.need_nought(operand_id(module, instruction, 0)?, form)?;
                    u32::from(form == Nought::Split)
                }
                Plan::Store => 1,
                Plan::Atomic => {
                    if let Some(ty) = module.result_type(instruction) {
                        self.need_null(ty)?;
                    }
                    1
                }
                Plan::Memory {
                    load,
                    store,
                    pointee,
                } => {
                    if let Some(form) = load {
                        self.need_nought(pointee, form)?;
                    }
                    u32::from(store) + u32::from(load == Some(Nought::Split))
                }
                Plan::Vector(index) => {
                    self.need_clamp(index)?;
                    if instruction.op() == Op::VECTOR_EXTRACT_DYNAMIC {
                        self.need_null(operand_id(module, instruction, 0)?)?;
                    }
                    0
                }
                Plan::Open(open) => {
                    self.need_open(open, instruction)?;
                    0
                }
                Plan::Parts(parts) => {
                    self.need_parts(parts, instruction)?;
                    u32::from(parts.through().is_some_and(|to| self.is_reached(to)))
                }
            };
            any = true;
            if splits > 0 {
                let (_, count, _) = block.as_mut().ok_or(GuardError::Unguarded)?;
                *count += splits;
            }
        }
        self.settle()?;
        Ok(any)
    }

    /// Order what the survey found and give each constant and null its id.
    fn settle(&mut self) -> Result<(), GuardError> {
        self.splits.sort_unstable_by_key(|split| split.label);
        self.constants
            .sort_unstable_by_key(|&(ty, value, _)| (ty, value));
        self.constants
            .dedup_by_key(|&mut (ty, value, _)| (ty, value));
        self.nulls.sort_unstable_by_key(|&(ty, _)| ty);
        self.nulls.dedup_by_key(|&mut (ty, _)| ty);
        self.pairs.sort_unstable_by_key(|&(of, _)| of);
        self.pairs.dedup_by_key(|&mut (of, _)| of);
        for (_, _, id) in &mut self.constants {
            *id = Some(self.out.next_id()?);
        }
        for (_, id) in &mut self.nulls {
            *id = Some(self.out.next_id()?);
        }
        for (_, id) in &mut self.pairs {
            *id = Some(self.out.next_id()?);
        }
        Ok(())
    }

    /// What the pass does with `instruction`, the dynamic bounded indexes of
    /// an access chain left in [`Self::steps`].
    fn plan(&mut self, instruction: &Instruction) -> Result<Plan, GuardError> {
        let module = self.module;
        let id = |n| operand_id(module, instruction, n);
        Ok(match instruction.op() {
            Op::ACCESS_CHAIN | Op::IN_BOUNDS_ACCESS_CHAIN => {
                self.find_steps(instruction)?;
                if self.steps.is_empty() && !self.is_reached(id(2)?) {
                    Plan::Keep
                } else {
                    Plan::Chain
                }
            }
            Op::COPY_OBJECT => {
                if self.is_reached(id(2)?) {
                    Plan::Alias
                } else {
                    Plan::Keep
                }
            }
            Op::LOAD => {
                if self.is_reached(id(2)?) {
                    Plan::Load(self.form(id(0)?)?)
                } else {
                    Plan::Keep
                }
            }
            Op::STORE => {
                if self.is_reached(id(0)?) {
                    Plan::Store
                } else {
                    Plan::Keep
                }
            }
            op if atomic(op) => {
                let pointer = if module.result_type(instruction).is_some() {
                    2
                } else {
                    0
                };
                if self.is_reached(id(pointer)?) {
                    Plan::Atomic
                } else {
                    Plan::Keep
                }
            }
            Op::COPY_MEMORY => {
                let (target, source) = (id(0)?, id(1)?);
                let (store, load) = (self.is_reached(target), self.is_reached(source));
                if !store && !load {
                    return Ok(Plan::Keep);
                }
                let (_, pointee) = pointer(self.admitted, source).ok_or(GuardError::Unguarded)?;
                let pointee = self.declaration(pointee)?;
                Plan::Memory {
                    load: if load {
                        Some(self.form(pointee)?)
                    } else {
                        None
                    },
                    store,
                    pointee,
                }
            }
            Op::VECTOR_EXTRACT_DYNAMIC => self.vector_index(id(2)?, id(3)?)?,
            Op::VECTOR_INSERT_DYNAMIC => self.vector_index(id(2)?, id(4)?)?,
            _ => match (
                Open::of(self.admitted, instruction),
                Parts::of(self.admitted, instruction),
            ) {
                (Some(open), _) => Plan::Open(open),
                (None, Some(parts))
                    if parts.is_open() || parts.through().is_some_and(|to| self.is_reached(to)) =>
                {
                    Plan::Parts(parts)
                }
                _ => Plan::Keep,
            },
        })
    }

    /// Fill [`Self::steps`] with the dynamic indexes of the access chain
    /// `chain` into levels the pass bounds.
    fn find_steps(&mut self, chain: &Instruction) -> Result<(), GuardError> {
        self.steps.clear();
        let (admitted, module) = (self.admitted, self.module);
        let (class, mut ty) =
            pointer(admitted, operand_id(module, chain, 2)?).ok_or(GuardError::Unguarded)?;
        if !guarded_class(class) {
            return Ok(());
        }
        for (operand, index) in module.operands(chain).iter().enumerate().skip(3) {
            let Value::Id(index) = module.value(index) else {
                return Err(GuardError::Unguarded);
            };
            let (length, next) = level(admitted, ty, index).ok_or(GuardError::Unguarded)?;
            if let Some(length) = length.filter(|&length| !clamped(admitted, index, length)) {
                let (ty, width) = integer(admitted, index).ok_or(GuardError::Unguarded)?;
                let index = Index {
                    id: index,
                    ty,
                    width,
                    length,
                };
                push(&mut self.steps, Step { operand, index })?;
            }
            if let Some(next) = next {
                ty = next;
            }
        }
        Ok(())
    }

    /// A dynamic vector operation's plan: the vector `vector` indexed by
    /// `index`, kept where `index` is always within it.
    fn vector_index(&self, vector: Id, index: Id) -> Result<Plan, GuardError> {
        let admitted = self.admitted;
        let Some(Type::Vector { count, .. }) =
            value_type(admitted, vector).and_then(|t| admitted.ty(t))
        else {
            return Err(GuardError::Unguarded);
        };
        if clamped(admitted, index, count) {
            return Ok(Plan::Keep);
        }
        let (ty, width) = integer(admitted, index).ok_or(GuardError::Unguarded)?;
        Ok(Plan::Vector(Index {
            id: index,
            ty,
            width,
            length: count,
        }))
    }

    /// How a value of `ty` is nought where it is read past what holds it.
    fn form(&self, ty: Id) -> Result<Nought, GuardError> {
        let modern = self.module.version() >= V1_4;
        let of = self.admitted.type_id(ty).ok_or(GuardError::Unguarded)?;
        Ok(match self.admitted.ty(of).ok_or(GuardError::Unguarded)? {
            Type::Vector { count, .. } if !modern => Nought::Splat(count),
            Type::Array { .. } | Type::Struct { .. } | Type::Matrix { .. } if !modern => {
                Nought::Split
            }
            _ => Nought::Select,
        })
    }

    /// Whether `id` is a pointer a bounded index reaches.
    fn is_reached(&self, id: Id) -> bool {
        self.module
            .position(id)
            .and_then(|at| u32::try_from(at).ok())
            .is_some_and(|at| self.reached.binary_search(&at).is_ok())
    }

    /// The id declaring the type `ty`.
    fn declaration(&self, ty: TypeId) -> Result<Id, GuardError> {
        self.admitted
            .kept
            .types
            .get(ty.index() as usize)
            .and_then(|info| info.id)
            .ok_or(GuardError::Unguarded)
    }

    fn need_nought(&mut self, ty: Id, form: Nought) -> Result<(), GuardError> {
        self.need_null(ty)?;
        if let Nought::Splat(count) = form {
            self.need_vector(count)?;
        }
        Ok(())
    }

    /// Declare what clamping `index` names: the Boolean type, a 32-bit
    /// integer type for a narrower index, and the bound and last element.
    fn need_clamp(&mut self, index: Index) -> Result<(), GuardError> {
        self.need_bool()?;
        let (ty, width) = if index.width == 16 {
            (self.need_wide()?, 32)
        } else {
            (index.ty, index.width)
        };
        let bound = reach(index.length, width);
        let last = bound.checked_sub(1).ok_or(GuardError::Unguarded)?;
        for value in [bound, last] {
            note(&mut self.constants, (ty, value, None))?;
        }
        Ok(())
    }

    /// Declare the null of `ty`, and the arithmetic capability for each
    /// 16-bit type it holds the module does not declare: a value selected or
    /// merged is computed with, where a load alone only moves it.
    fn need_null(&mut self, ty: Id) -> Result<(), GuardError> {
        let holds = self
            .admitted
            .type_id(ty)
            .and_then(|of| self.admitted.kept.types.get(of.index() as usize))
            .map(|info| info.holds)
            .ok_or(GuardError::Unguarded)?;
        for (narrow, capability) in [
            (Holds::INT16, Capability::INT16),
            (Holds::FLOAT16, Capability::FLOAT16),
        ] {
            if holds.contains(narrow)
                && self
                    .admitted
                    .capabilities()
                    .binary_search(&capability)
                    .is_err()
                && !self.capabilities.contains(&capability)
            {
                push(&mut self.capabilities, capability)?;
            }
        }
        note(&mut self.nulls, (ty, None))
    }

    fn need_bool(&mut self) -> Result<Id, GuardError> {
        if let Some(held) = self.boolean {
            return Ok(held.id);
        }
        let held = self.held(|ty| matches!(ty, Ty::Scalar(Resolved::Bool)))?;
        self.boolean = Some(held);
        Ok(held.id)
    }

    fn need_wide(&mut self) -> Result<Id, GuardError> {
        if let Some(held) = self.wide {
            return Ok(held.id);
        }
        let held = match self.find(int32(false)).or_else(|| self.find(int32(true))) {
            Some(id) => Held { id, fresh: false },
            None => Held {
                id: self.out.next_id()?,
                fresh: true,
            },
        };
        self.wide = Some(held);
        Ok(held.id)
    }

    fn need_vector(&mut self, count: u32) -> Result<(), GuardError> {
        let slot = vector_slot(count)?;
        if self.vectors.get(slot).copied().flatten().is_some() {
            return Ok(());
        }
        let fresh_bool = {
            self.need_bool()?;
            self.boolean.is_some_and(|held| held.fresh)
        };
        let held = if fresh_bool {
            Held {
                id: self.out.next_id()?,
                fresh: true,
            }
        } else {
            self.held(
                |ty| matches!(ty, Ty::Vector { scalar: Resolved::Bool, count: c } if *c == count),
            )?
        };
        if let Some(entry) = self.vectors.get_mut(slot) {
            *entry = Some(held);
        }
        Ok(())
    }

    /// The type the module declares that `wanted` takes, or a fresh id for
    /// one the pass declares.
    fn held(&mut self, wanted: impl Fn(&Ty) -> bool) -> Result<Held, GuardError> {
        Ok(match self.find(wanted) {
            Some(id) => Held { id, fresh: false },
            None => Held {
                id: self.out.next_id()?,
                fresh: true,
            },
        })
    }

    fn find(&self, wanted: impl Fn(&Ty) -> bool) -> Option<Id> {
        self.admitted
            .kept
            .types
            .iter()
            .find(|info| info.id.is_some() && wanted(&info.ty))
            .and_then(|info| info.id)
    }

    /// Write the guarded module.
    fn write(mut self) -> Result<Vec<u8>, GuardError> {
        let module = self.module;
        let (mut capabilities, mut declared) = (false, false);
        for (position, instruction) in (0u32..).zip(module.instructions()) {
            let op = instruction.op();
            if op != Op::CAPABILITY && !capabilities {
                capabilities = true;
                for &capability in &self.capabilities {
                    self.out.emit(Op::CAPABILITY, &[Arg::Word(capability.0)])?;
                }
            }
            if op == Op::FUNCTION && !declared {
                declared = true;
                self.declare()?;
            }
            self.instruction(position, instruction)?;
        }
        Ok(self.out.finish())
    }

    /// Declare every type, constant and null the pass names that the module
    /// does not.
    fn declare(&mut self) -> Result<(), GuardError> {
        let boolean = self.boolean.map(|held| held.id);
        if let Some(Held { id, fresh: true }) = self.boolean {
            self.out.emit(Op::TYPE_BOOL, &[Arg::Id(id)])?;
        }
        if let Some(Held { id, fresh: true }) = self.wide {
            self.out
                .emit(Op::TYPE_INT, &[Arg::Id(id), Arg::Word(32), Arg::Word(0)])?;
        }
        for (count, held) in (2u32..).zip(self.vectors) {
            if let (Some(Held { id, fresh: true }), Some(boolean)) = (held, boolean) {
                self.out.emit(
                    Op::TYPE_VECTOR,
                    &[Arg::Id(id), Arg::Id(boolean), Arg::Word(count)],
                )?;
            }
        }
        for &(ty, value, id) in &self.constants {
            let id = id.ok_or(GuardError::Unguarded)?;
            if component_type(self.module, ty).is_some() {
                continue;
            }
            let scalar = if self.wide.is_some_and(|held| held.fresh && held.id == ty) {
                Scalar::Int {
                    width: 32,
                    signed: false,
                }
            } else {
                match self
                    .admitted
                    .type_id(ty)
                    .and_then(|of| self.admitted.ty(of))
                {
                    Some(Type::Scalar(scalar)) => scalar,
                    _ => return Err(GuardError::Unguarded),
                }
            };
            let value = literal(scalar, value).ok_or(GuardError::Unguarded)?;
            self.out
                .emit(Op::CONSTANT, &[Arg::Id(ty), Arg::Id(id), value])?;
        }
        for &(ty, value, id) in &self.constants {
            let Some(component) = component_type(self.module, ty) else {
                continue;
            };
            let Some(Type::Vector { count, .. }) = self
                .admitted
                .type_id(ty)
                .and_then(|of| self.admitted.ty(of))
            else {
                return Err(GuardError::Unguarded);
            };
            let component = declared(&self.constants, (component, value))?;
            let id = id.ok_or(GuardError::Unguarded)?;
            let args = [ty, id, component, component, component, component].map(Arg::Id);
            let used = args
                .get(..vector_slot(count)? + 4)
                .ok_or(GuardError::Unguarded)?;
            self.out.emit(Op::CONSTANT_COMPOSITE, used)?;
        }
        for &(ty, id) in &self.nulls {
            let id = id.ok_or(GuardError::Unguarded)?;
            self.out
                .emit(Op::CONSTANT_NULL, &[Arg::Id(ty), Arg::Id(id)])?;
        }
        for &((first, second), id) in &self.pairs {
            let id = id.ok_or(GuardError::Unguarded)?;
            self.out
                .emit(Op::TYPE_STRUCT, &[id, first, second].map(Arg::Id))?;
        }
        self.declare_pointers()
    }

    fn instruction(&mut self, position: u32, instruction: &Instruction) -> Result<(), GuardError> {
        let module = self.module;
        let op = instruction.op();
        self.start_outputs(instruction)?;
        match op {
            Op::FUNCTION => {
                self.enter(instruction)?;
                self.starting = module.result(instruction);
                return self.keep(instruction);
            }
            Op::DECORATE if self.bars_combining(instruction) => return Ok(()),
            Op::LABEL => return self.label(instruction),
            Op::PHI => return self.phi(instruction),
            Op::LINE | Op::NO_LINE => return Ok(self.out.copy(module, instruction)?),
            Op::LOOP_MERGE if self.block.is_some_and(|split| split.merge.is_some()) => {
                return Ok(());
            }
            _ => {}
        }
        if self.head {
            self.head = false;
            self.move_head()?;
        }
        if terminates(op) && self.left != 0 {
            return Err(GuardError::Unguarded);
        }
        if op == Op::SAMPLED_IMAGE && self.block.is_some() {
            let made = module.result(instruction).ok_or(GuardError::Unguarded)?;
            push(&mut self.sampled, (position, made, self.segment))?;
        }
        match self.plan(instruction)? {
            Plan::Keep => self.keep(instruction),
            Plan::Chain => self.chain(position, instruction),
            Plan::Alias => {
                let condition = self.condition(operand_id(module, instruction, 2)?)?;
                self.out.copy(module, instruction)?;
                push(&mut self.conditions, (position, condition))
            }
            Plan::Load(form) => {
                let pointer = operand_id(module, instruction, 2)?;
                let condition = self.condition(pointer)?;
                let loaded = (
                    operand_id(module, instruction, 0)?,
                    operand_id(module, instruction, 1)?,
                    pointer,
                );
                let masks = module.operands(instruction).get(3..).unwrap_or(&[]);
                self.guarded_load(form, loaded, condition, masks)
            }
            Plan::Store => {
                let condition = self.condition(operand_id(module, instruction, 0)?)?;
                let (_, merge) = self.open(condition)?;
                self.keep(instruction)?;
                self.close(merge).map(drop)
            }
            Plan::Atomic => self.atomic(instruction),
            Plan::Memory {
                load,
                store,
                pointee,
            } => self.memory(instruction, (load, store), pointee),
            Plan::Vector(index) => self.vector(instruction, index),
            Plan::Open(open) => self.write_open(open, instruction),
            Plan::Parts(parts) => self.write_parts(parts, instruction),
        }
    }

    /// Whether `decoration` keeps an operation the pass writes out of others from
    /// being combined with them, which says nothing of an integer and only the
    /// operation as it stood could bear.
    fn bars_combining(&self, decoration: &Instruction) -> bool {
        let module = self.module;
        let bars = Value::Word(Decoration::NO_CONTRACTION.0);
        let operands = module.operands(decoration);
        operands.get(1).map(|operand| module.value(operand)) == Some(bars)
            && operand_id(module, decoration, 0)
                .ok()
                .and_then(|target| module.definition(target))
                .is_some_and(|operation| Open::of(self.admitted, operation).is_some())
    }

    fn label(&mut self, instruction: &Instruction) -> Result<(), GuardError> {
        let label = self
            .module
            .result(instruction)
            .ok_or(GuardError::Unguarded)?;
        self.block = self.split_of(label);
        self.left = self.block.map_or(0, |split| split.count);
        self.head = self.block.is_some_and(|split| split.merge.is_some());
        self.segment = Some(label);
        self.sampled.clear();
        Ok(self.out.copy(self.module, instruction)?)
    }

    /// The sampled image `instruction` takes, made again in its own segment where
    /// a split has left it in an earlier one: a sampled image is taken only in
    /// the block that makes it. `None` where the one it names stands.
    fn made_here(&mut self, instruction: &Instruction) -> Result<Option<Id>, GuardError> {
        if self.block.is_none() {
            return Ok(None);
        }
        let module = self.module;
        let Some((named, made)) = operand_id(module, instruction, SAMPLED)
            .ok()
            .and_then(|named| Some((named, module.definition(named)?)))
            .filter(|(_, made)| made.op() == Op::SAMPLED_IMAGE)
        else {
            return Ok(None);
        };
        let at = module
            .position(named)
            .and_then(|at| u32::try_from(at).ok())
            .and_then(|at| self.sampled.binary_search_by_key(&at, |held| held.0).ok())
            .ok_or(GuardError::Unguarded)?;
        let (_, id, segment) = self.sampled.get_mut(at).ok_or(GuardError::Unguarded)?;
        if *segment != self.segment {
            let again = self.out.next_id()?;
            let part = |n| operand_id(module, made, n).map(Arg::Id);
            let args = [part(0)?, Arg::Id(again), part(2)?, part(3)?];
            self.out.emit(Op::SAMPLED_IMAGE, &args)?;
            (*id, *segment) = (again, self.segment);
        }
        Ok((*id != named).then_some(*id))
    }

    /// Write `instruction` with the arguments held, but for the sampled image it
    /// takes, which is `sampled` where that is one.
    fn emit_held(
        &mut self,
        instruction: &Instruction,
        sampled: Option<Id>,
    ) -> Result<(), GuardError> {
        if let Some(sampled) = sampled {
            *self.args.get_mut(SAMPLED).ok_or(GuardError::Unguarded)? = Arg::Id(sampled);
        }
        Ok(self.out.emit(instruction.op(), &self.args)?)
    }

    fn split_of(&self, label: Id) -> Option<Split> {
        let at = self
            .splits
            .binary_search_by_key(&label, |split| split.label)
            .ok()?;
        self.splits.get(at).copied()
    }

    /// An `OpPhi`, each parent split named by its last segment.
    fn phi(&mut self, instruction: &Instruction) -> Result<(), GuardError> {
        let module = self.module;
        let operands = module.operands(instruction);
        let parent = |n: usize, operand: &Operand| match module.value(operand) {
            Value::Id(label) if n >= 3 && n % 2 == 1 => Some(label),
            _ => None,
        };
        let moved = operands.iter().enumerate().any(|(n, operand)| {
            parent(n, operand).is_some_and(|label| self.split_of(label).is_some())
        });
        if !moved {
            return Ok(self.out.copy(module, instruction)?);
        }
        self.args.clear();
        reserve(&mut self.args, operands.len())?;
        for (n, operand) in operands.iter().enumerate() {
            let arg = match parent(n, operand).and_then(|label| self.split_of(label)) {
                Some(split) => Arg::Id(split.last),
                None => arg_of(module, *operand),
            };
            self.args.push(arg);
        }
        Ok(self.out.emit(Op::PHI, &self.args)?)
    }

    /// Move a split loop header's body to a block of its own, its merge
    /// instruction staying at its head; a loop that was its own continue
    /// target continues at the block its body moves to.
    fn move_head(&mut self) -> Result<(), GuardError> {
        let module = self.module;
        let split = self.block.ok_or(GuardError::Unguarded)?;
        let merge = split
            .merge
            .and_then(|at| module.instructions().get(at as usize))
            .ok_or(GuardError::Unguarded)?;
        let body = self.out.next_id()?;
        self.set_kept(merge)?;
        if let Some(Arg::Id(target)) = self.args.get_mut(1) {
            if *target == split.label {
                *target = body;
            }
        }
        self.out.emit(Op::LOOP_MERGE, &self.args)?;
        self.out.emit(Op::BRANCH, &[Arg::Id(body)])?;
        self.out.emit(Op::LABEL, &[Arg::Id(body)])?;
        self.segment = Some(body);
        Ok(())
    }

    /// The condition the reached pointer `pointer` is within its levels on.
    fn condition(&self, pointer: Id) -> Result<Id, GuardError> {
        let at = self
            .module
            .position(pointer)
            .and_then(|at| u32::try_from(at).ok())
            .ok_or(GuardError::Unguarded)?;
        let found = self
            .conditions
            .binary_search_by_key(&at, |&(position, _)| position)
            .map_err(|_| GuardError::Unguarded)?;
        self.conditions
            .get(found)
            .map(|&(_, condition)| condition)
            .ok_or(GuardError::Unguarded)
    }

    /// An access chain, its dynamic bounded indexes clamped, and the
    /// condition it is within its levels on.
    fn chain(&mut self, position: u32, chain: &Instruction) -> Result<(), GuardError> {
        let module = self.module;
        let base = operand_id(module, chain, 2)?;
        let mut condition = if self.is_reached(base) {
            Some(self.condition(base)?)
        } else {
            None
        };
        for at in 0..self.steps.len() {
            let step = self.steps.get(at).copied().ok_or(GuardError::Unguarded)?;
            let (within, clamped) = self.clamp(step.index)?;
            condition = Some(match condition {
                Some(earlier) => self.and(earlier, within)?,
                None => within,
            });
            if let Some(entry) = self.steps.get_mut(at) {
                entry.index.id = clamped;
            }
        }
        let operands = module.operands(chain);
        self.args.clear();
        reserve(&mut self.args, operands.len())?;
        let mut steps = self.steps.iter().peekable();
        for (n, operand) in operands.iter().enumerate() {
            let arg = match steps.next_if(|step| step.operand == n) {
                Some(step) => Arg::Id(step.index.id),
                None => arg_of(module, *operand),
            };
            self.args.push(arg);
        }
        self.out.emit(Op::ACCESS_CHAIN, &self.args)?;
        push(
            &mut self.conditions,
            (position, condition.ok_or(GuardError::Unguarded)?),
        )
    }

    /// `index` compared with what it reaches of its level, and clamped to the
    /// last element it reaches: the comparison and the clamped index. A
    /// 16-bit index is widened first, sign-extended as the signed count an
    /// access chain reads.
    fn clamp(&mut self, index: Index) -> Result<(Id, Id), GuardError> {
        let (value, ty, width) = if index.width == 16 {
            let wide = self.wide.map(|held| held.id).ok_or(GuardError::Unguarded)?;
            let widened = self.out.next_id()?;
            self.out.emit(
                Op::S_CONVERT,
                &[Arg::Id(wide), Arg::Id(widened), Arg::Id(index.id)],
            )?;
            (widened, wide, 32)
        } else {
            (index.id, index.ty, index.width)
        };
        let bound = reach(index.length, width);
        let last = bound.checked_sub(1).ok_or(GuardError::Unguarded)?;
        let (bound, last) = (self.constant(ty, bound)?, self.constant(ty, last)?);
        let boolean = self
            .boolean
            .map(|held| held.id)
            .ok_or(GuardError::Unguarded)?;
        let within = self.out.next_id()?;
        self.out.emit(
            Op::U_LESS_THAN,
            &[
                Arg::Id(boolean),
                Arg::Id(within),
                Arg::Id(value),
                Arg::Id(bound),
            ],
        )?;
        let clamped = self.out.next_id()?;
        self.out.emit(
            Op::SELECT,
            &[
                Arg::Id(ty),
                Arg::Id(clamped),
                Arg::Id(within),
                Arg::Id(value),
                Arg::Id(last),
            ],
        )?;
        Ok((within, clamped))
    }

    fn and(&mut self, a: Id, b: Id) -> Result<Id, GuardError> {
        let boolean = self
            .boolean
            .map(|held| held.id)
            .ok_or(GuardError::Unguarded)?;
        let both = self.out.next_id()?;
        self.out.emit(
            Op::LOGICAL_AND,
            &[Arg::Id(boolean), Arg::Id(both), Arg::Id(a), Arg::Id(b)],
        )?;
        Ok(both)
    }

    fn constant(&self, ty: Id, value: u64) -> Result<Id, GuardError> {
        declared(&self.constants, (ty, value))
    }

    fn null(&self, ty: Id) -> Result<Id, GuardError> {
        let at = self
            .nulls
            .binary_search_by_key(&ty, |&(of, _)| of)
            .map_err(|_| GuardError::Unguarded)?;
        self.nulls
            .get(at)
            .and_then(|&(_, id)| id)
            .ok_or(GuardError::Unguarded)
    }

    /// A load of `ty` into `result` through `pointer`, within its levels on
    /// `condition`, with the memory operands `masks`: zero past them.
    fn guarded_load(
        &mut self,
        form: Nought,
        (ty, result, pointer): (Id, Id, Id),
        condition: Id,
        masks: &[Operand],
    ) -> Result<(), GuardError> {
        let loaded = self.out.next_id()?;
        if form == Nought::Split {
            let (then, merge) = self.open(condition)?;
            self.load((ty, loaded, pointer), masks)?;
            let before = self.close(merge)?;
            let null = self.null(ty)?;
            let merged = [ty, result, loaded, then, null, before].map(Arg::Id);
            return Ok(self.out.emit(Op::PHI, &merged)?);
        }
        self.load((ty, loaded, pointer), masks)?;
        self.or_nought(form, (ty, result), (condition, loaded))
    }

    /// `value`, of `ty`, into `result` where `condition` holds, else nought: a
    /// type [`Self::form`] selects rather than splits for, as `form` says.
    fn or_nought(
        &mut self,
        form: Nought,
        (ty, result): (Id, Id),
        (condition, value): (Id, Id),
    ) -> Result<(), GuardError> {
        let chooser = match form {
            Nought::Splat(count) => self.splat(condition, count)?,
            Nought::Select => condition,
            Nought::Split => return Err(GuardError::Unguarded),
        };
        let null = self.null(ty)?;
        let selected = [ty, result, chooser, value, null].map(Arg::Id);
        Ok(self.out.emit(Op::SELECT, &selected)?)
    }

    fn load(
        &mut self,
        (ty, result, pointer): (Id, Id, Id),
        masks: &[Operand],
    ) -> Result<(), GuardError> {
        self.args.clear();
        reserve(&mut self.args, 3)?;
        self.args.extend([ty, result, pointer].map(Arg::Id));
        self.push_masks(masks)?;
        Ok(self.out.emit(Op::LOAD, &self.args)?)
    }

    /// `condition` as a Boolean vector of `count` components.
    fn splat(&mut self, condition: Id, count: u32) -> Result<Id, GuardError> {
        let ty = self
            .vectors
            .get(vector_slot(count)?)
            .copied()
            .flatten()
            .ok_or(GuardError::Unguarded)?
            .id;
        let splat = self.out.next_id()?;
        let args = [ty, splat, condition, condition, condition, condition].map(Arg::Id);
        let used = args
            .get(..vector_slot(count)? + 4)
            .ok_or(GuardError::Unguarded)?;
        self.out.emit(Op::COMPOSITE_CONSTRUCT, used)?;
        Ok(splat)
    }

    /// Open a construct predicated on `condition`: the segment so far ends in
    /// a branch to its then-block, which is opened. Answers the then-block's
    /// label and the merge's, the block's last segment's for its last split.
    fn open(&mut self, condition: Id) -> Result<(Id, Id), GuardError> {
        let split = self.block.ok_or(GuardError::Unguarded)?;
        self.left = self.left.checked_sub(1).ok_or(GuardError::Unguarded)?;
        let merge = if self.left == 0 {
            split.last
        } else {
            self.out.next_id()?
        };
        let then = self.out.next_id()?;
        self.out
            .emit(Op::SELECTION_MERGE, &[Arg::Id(merge), Arg::Word(0)])?;
        self.out.emit(
            Op::BRANCH_CONDITIONAL,
            &[Arg::Id(condition), Arg::Id(then), Arg::Id(merge)],
        )?;
        self.out.emit(Op::LABEL, &[Arg::Id(then)])?;
        Ok((then, merge))
    }

    /// Close the construct [`Self::open`] began at `merge`, which is opened:
    /// answers the segment that branched to it.
    fn close(&mut self, merge: Id) -> Result<Id, GuardError> {
        self.out.emit(Op::BRANCH, &[Arg::Id(merge)])?;
        self.out.emit(Op::LABEL, &[Arg::Id(merge)])?;
        self.segment.replace(merge).ok_or(GuardError::Unguarded)
    }

    /// An atomic through a reached pointer, predicated; its value, where it
    /// has one, merged with zero.
    fn atomic(&mut self, instruction: &Instruction) -> Result<(), GuardError> {
        let module = self.module;
        let result_type = module.result_type(instruction);
        let pointer = operand_id(
            module,
            instruction,
            if result_type.is_some() { 2 } else { 0 },
        )?;
        let condition = self.condition(pointer)?;
        let (then, merge) = self.open(condition)?;
        let Some(ty) = result_type else {
            self.out.copy(module, instruction)?;
            return self.close(merge).map(drop);
        };
        let result = module.result(instruction).ok_or(GuardError::Unguarded)?;
        let fresh = self.out.next_id()?;
        let operands = module.operands(instruction);
        self.args.clear();
        reserve(&mut self.args, operands.len())?;
        for (n, operand) in operands.iter().enumerate() {
            self.args.push(if n == 1 {
                Arg::Id(fresh)
            } else {
                arg_of(module, *operand)
            });
        }
        self.out.emit(instruction.op(), &self.args)?;
        let before = self.close(merge)?;
        let null = self.null(ty)?;
        let merged = [ty, result, fresh, then, null, before].map(Arg::Id);
        Ok(self.out.emit(Op::PHI, &merged)?)
    }

    /// A copy between pointers either of which is reached, as a load of
    /// `pointee` then a store, each guarded where its pointer is reached.
    fn memory(
        &mut self,
        instruction: &Instruction,
        (load, store): (Option<Nought>, bool),
        pointee: Id,
    ) -> Result<(), GuardError> {
        let module = self.module;
        let (target, source) = (
            operand_id(module, instruction, 0)?,
            operand_id(module, instruction, 1)?,
        );
        let (to, from) = masks(module, module.operands(instruction).get(2..).unwrap_or(&[]))?;
        let value = self.out.next_id()?;
        match load {
            Some(form) => {
                let condition = self.condition(source)?;
                self.guarded_load(form, (pointee, value, source), condition, from)?;
            }
            None => self.load((pointee, value, source), from)?,
        }
        let merge = if store {
            let condition = self.condition(target)?;
            Some(self.open(condition)?.1)
        } else {
            None
        };
        self.args.clear();
        reserve(&mut self.args, 2)?;
        self.args.extend([target, value].map(Arg::Id));
        self.push_masks(to)?;
        self.out.emit(Op::STORE, &self.args)?;
        match merge {
            Some(merge) => self.close(merge).map(drop),
            None => Ok(()),
        }
    }

    /// A dynamic vector extraction past its vector zero, an insertion past it
    /// the vector unchanged.
    fn vector(&mut self, instruction: &Instruction, index: Index) -> Result<(), GuardError> {
        let module = self.module;
        let id = |n| operand_id(module, instruction, n);
        let (ty, result, vector) = (id(0)?, id(1)?, id(2)?);
        let (within, clamped) = self.clamp(index)?;
        if instruction.op() == Op::VECTOR_EXTRACT_DYNAMIC {
            let extracted = self.out.next_id()?;
            let extract = [ty, extracted, vector, clamped].map(Arg::Id);
            self.out.emit(Op::VECTOR_EXTRACT_DYNAMIC, &extract)?;
            let selected = [ty, result, within, extracted, self.null(ty)?].map(Arg::Id);
            return Ok(self.out.emit(Op::SELECT, &selected)?);
        }
        let component = component_type(module, ty).ok_or(GuardError::Unguarded)?;
        let (held, kept) = (self.out.next_id()?, self.out.next_id()?);
        let extract = [component, held, vector, clamped].map(Arg::Id);
        self.out.emit(Op::VECTOR_EXTRACT_DYNAMIC, &extract)?;
        let selected = [component, kept, within, id(3)?, held].map(Arg::Id);
        self.out.emit(Op::SELECT, &selected)?;
        let insert = [ty, result, vector, kept, clamped].map(Arg::Id);
        Ok(self.out.emit(Op::VECTOR_INSERT_DYNAMIC, &insert)?)
    }

    /// `op` of `args`, of the type `ty`, into an id of its own.
    fn make(&mut self, op: Op, ty: Id, args: &[Id]) -> Result<Id, GuardError> {
        let made = self.out.next_id()?;
        self.give((op, ty, made), args)?;
        Ok(made)
    }

    fn give(&mut self, (op, ty, result): Written, args: &[Id]) -> Result<(), GuardError> {
        self.args.clear();
        reserve(&mut self.args, 2 + args.len())?;
        self.args.extend([ty, result].map(Arg::Id));
        self.args.extend(args.iter().copied().map(Arg::Id));
        Ok(self.out.emit(op, &self.args)?)
    }

    /// The type of the value `id`.
    fn typed(&self, id: Id) -> Result<Id, GuardError> {
        self.module
            .definition(id)
            .and_then(|definition| self.module.result_type(definition))
            .ok_or(GuardError::Unguarded)
    }

    /// The bits of each component of the type `ty`.
    fn width(&self, ty: Id) -> Result<u32, GuardError> {
        shape(self.admitted, ty)
            .map(|(scalar, _)| bits_of(scalar))
            .ok_or(GuardError::Unguarded)
    }

    /// Declare what comparing values of the type `ty` answers.
    fn need_truth(&mut self, ty: Id) -> Result<(), GuardError> {
        match shape(self.admitted, ty) {
            Some((_, 1)) => self.need_bool().map(drop),
            Some((_, count)) => self.need_vector(count),
            None => Err(GuardError::Unguarded),
        }
    }

    /// What [`Self::need_truth`] declared.
    fn truth(&self, ty: Id) -> Result<Id, GuardError> {
        let held: Option<Held> = match shape(self.admitted, ty) {
            Some((_, 1)) => self.boolean,
            Some((_, count)) => self.vectors.get(vector_slot(count)?).copied().flatten(),
            None => None,
        };
        held.map(|held| held.id).ok_or(GuardError::Unguarded)
    }

    /// Declare a constant of the type `ty`, each of its components `value`.
    fn need_constant(&mut self, ty: Id, value: u64) -> Result<(), GuardError> {
        if let Some(component) = component_type(self.module, ty) {
            note(&mut self.constants, (component, value, None))?;
        }
        note(&mut self.constants, (ty, value, None))
    }
}

/// The constant among `constants`, in order, of a type and value.
fn declared(constants: &[(Id, u64, Option<Id>)], of: (Id, u64)) -> Result<Id, GuardError> {
    constants
        .binary_search_by_key(&of, |&(ty, value, _)| (ty, value))
        .ok()
        .and_then(|at| constants.get(at)?.2)
        .ok_or(GuardError::Unguarded)
}

/// Whether every dynamic index of `instruction` into a bounded level, and its
/// dynamic vector component, is clamped to the last element it reaches.
fn bounded(admitted: &Admitted, instruction: &Instruction) -> bool {
    let module = admitted.module();
    let id = |n| operand_id(module, instruction, n).ok();
    match instruction.op() {
        Op::ACCESS_CHAIN | Op::IN_BOUNDS_ACCESS_CHAIN => chain_bounded(admitted, instruction),
        Op::VECTOR_EXTRACT_DYNAMIC => vector_bounded(admitted, id(2), id(3)),
        Op::VECTOR_INSERT_DYNAMIC => vector_bounded(admitted, id(2), id(4)),
        _ => true,
    }
}

fn chain_bounded(admitted: &Admitted, chain: &Instruction) -> bool {
    let module = admitted.module();
    let Some((class, mut ty)) = operand_id(module, chain, 2)
        .ok()
        .and_then(|base| pointer(admitted, base))
    else {
        return false;
    };
    if !guarded_class(class) {
        return true;
    }
    for operand in module.operands(chain).get(3..).unwrap_or(&[]) {
        let Value::Id(index) = module.value(operand) else {
            return false;
        };
        let Some((length, next)) = level(admitted, ty, index) else {
            return false;
        };
        if length.is_some_and(|length| !clamped(admitted, index, length)) {
            return false;
        }
        if let Some(next) = next {
            ty = next;
        }
    }
    true
}

fn vector_bounded(admitted: &Admitted, vector: Option<Id>, index: Option<Id>) -> bool {
    let (Some(vector), Some(index)) = (vector, index) else {
        return false;
    };
    match value_type(admitted, vector).and_then(|ty| admitted.ty(ty)) {
        Some(Type::Vector { count, .. }) => clamped(admitted, index, count),
        _ => false,
    }
}

/// Whether `index` is within a level of `length` whatever it is computed
/// from: a constant within what it reaches, or a value selected below what it
/// reaches by a comparison with it, else the last element.
fn clamped(admitted: &Admitted, index: Id, length: u32) -> bool {
    if let Some((value, width)) = constant(admitted, index) {
        return value < reach(length, width);
    }
    let module = admitted.module();
    let Some(select) = module
        .definition(index)
        .filter(|instruction| instruction.op() == Op::SELECT)
    else {
        return false;
    };
    let id = |instruction: &Instruction, n: usize| operand_id(module, instruction, n).ok();
    let (Some(within), Some(value), Some(last)) = (id(select, 2), id(select, 3), id(select, 4))
    else {
        return false;
    };
    let Some(compare) = module
        .definition(within)
        .filter(|instruction| instruction.op() == Op::U_LESS_THAN)
    else {
        return false;
    };
    let (Some(compared), Some(bound)) = (id(compare, 2), id(compare, 3)) else {
        return false;
    };
    match (constant(admitted, bound), constant(admitted, last)) {
        (Some((bound, width)), Some((last, _))) => {
            compared == value && bound == reach(length, width) && last.checked_add(1) == Some(bound)
        }
        _ => false,
    }
}

/// Whether the pass bounds indexes into memory of `class`: any but a handle's.
/// A device bounds a buffer by the range it was bound, never by what its module
/// declares of it, and Vulkan answers no index past that.
const fn guarded_class(class: StorageClass) -> bool {
    matches!(
        class,
        StorageClass::FUNCTION
            | StorageClass::PRIVATE
            | StorageClass::WORKGROUP
            | StorageClass::PUSH_CONSTANT
            | StorageClass::INPUT
            | StorageClass::OUTPUT
            | StorageClass::UNIFORM
            | StorageClass::STORAGE_BUFFER
    )
}

/// Stepping into `ty` by `index`: the length of the level a dynamic index is
/// bounded by — an array's, a matrix's columns, a vector's components, none for
/// an array as long as its buffer — and the type stepped to, where there is
/// one; `None` for a type an access chain may not step into here.
fn level(admitted: &Admitted, ty: TypeId, index: Id) -> Option<(Option<u32>, Option<TypeId>)> {
    Some(match admitted.ty(ty)? {
        Type::Array { element, length } => (Some(length), Some(element)),
        Type::RuntimeArray { element } => (None, Some(element)),
        Type::Matrix {
            column, columns, ..
        } => (Some(columns), Some(column)),
        Type::Vector { count, .. } => (Some(count), None),
        Type::Struct { .. } => {
            let (member, _) = constant(admitted, index)?;
            let member = u32::try_from(member).ok()?;
            (None, Some(admitted.member_type(ty, member)?))
        }
        _ => return None,
    })
}

/// The type of the value `id`.
fn value_type(admitted: &Admitted, id: Id) -> Option<TypeId> {
    let module = admitted.module();
    admitted.type_id(module.result_type(module.definition(id)?)?)
}

/// The integer type of the value `id`, and its width.
fn integer(admitted: &Admitted, id: Id) -> Option<(Id, u32)> {
    let module = admitted.module();
    let ty = module.result_type(module.definition(id)?)?;
    match admitted.ty(admitted.type_id(ty)?)? {
        Type::Scalar(Scalar::Int { width, .. }) => Some((ty, width)),
        _ => None,
    }
}

/// The storage class and pointee of the pointer `id`.
fn pointer(admitted: &Admitted, id: Id) -> Option<(StorageClass, TypeId)> {
    match admitted.ty(value_type(admitted, id)?)? {
        Type::Pointer { class, pointee } => Some((class, pointee)),
        _ => None,
    }
}

/// The component type the vector type `ty` declares.
fn component_type(module: &Module, ty: Id) -> Option<Id> {
    let vector = module.definition(ty)?;
    match module.value(module.operands(vector).get(1)?) {
        Value::Id(component) => Some(component),
        _ => None,
    }
}

/// The id operand `n` of `instruction` names.
fn operand_id(module: &Module, instruction: &Instruction, n: usize) -> Result<Id, GuardError> {
    match module
        .operands(instruction)
        .get(n)
        .map(|operand| module.value(operand))
    {
        Some(Value::Id(id)) => Ok(id),
        _ => Err(GuardError::Unguarded),
    }
}

/// `operand` written again as it stands.
fn arg_of(module: &Module, operand: Operand) -> Arg<'_> {
    match module.value(&operand) {
        Value::Id(id) => Arg::Id(id),
        Value::Word(word) => Arg::Word(word),
        Value::Number(number) => match u32::try_from(number) {
            Ok(word) if operand.words == 1 => Arg::Word(word),
            _ => Arg::Wide(number),
        },
        Value::Text(text) => Arg::Text(text),
    }
}

/// A copy's memory operands, as its target's and its source's: its first
/// mask with its parameter, then its second where it has one, else the first
/// again.
fn masks<'m>(
    module: &Module,
    operands: &'m [Operand],
) -> Result<(&'m [Operand], &'m [Operand]), GuardError> {
    let Some(first) = operands.first() else {
        return Ok((&[], &[]));
    };
    let Value::Word(mask) = module.value(first) else {
        return Err(GuardError::Unguarded);
    };
    let end = if mask & MemoryAccess::ALIGNED.0 != 0 {
        2
    } else {
        1
    };
    let (target, rest) = operands
        .split_at_checked(end)
        .ok_or(GuardError::Unguarded)?;
    Ok((target, if rest.is_empty() { target } else { rest }))
}

/// Whether a type is the 32-bit integer of `signed`.
fn int32(signed: bool) -> impl Fn(&Ty) -> bool {
    move |ty| matches!(ty, Ty::Scalar(Resolved::Int { width: 32, signed: s }) if *s == signed)
}

/// Whether `op` ends a block.
fn terminates(op: Op) -> bool {
    matches!(class(op), Some(Class::Body(typing)) if typing.terminates())
}

/// Whether `op` is an atomic the pass may predicate.
const fn atomic(op: Op) -> bool {
    matches!(
        op,
        Op::ATOMIC_LOAD
            | Op::ATOMIC_STORE
            | Op::ATOMIC_EXCHANGE
            | Op::ATOMIC_COMPARE_EXCHANGE
            | Op::ATOMIC_I_INCREMENT
            | Op::ATOMIC_I_DECREMENT
            | Op::ATOMIC_I_ADD
            | Op::ATOMIC_I_SUB
            | Op::ATOMIC_S_MIN
            | Op::ATOMIC_U_MIN
            | Op::ATOMIC_S_MAX
            | Op::ATOMIC_U_MAX
            | Op::ATOMIC_AND
            | Op::ATOMIC_OR
            | Op::ATOMIC_XOR
    )
}

/// Where the Boolean vector of `count` components is kept.
const fn vector_slot(count: u32) -> Result<usize, GuardError> {
    match count {
        2 => Ok(0),
        3 => Ok(1),
        4 => Ok(2),
        _ => Err(GuardError::Unguarded),
    }
}

/// An operation to write, and its result's type and id.
type Written = (Op, Id, Id);

/// Where an instruction taking a sampled image names it.
const SAMPLED: usize = 2;

fn push<T>(list: &mut Vec<T>, item: T) -> Result<(), GuardError> {
    reserve(list, 1)?;
    list.push(item);
    Ok(())
}

/// Note `item` in `list`, put in order without its repeats whenever it is full
/// and made longer only once half of it differs: never much longer than what
/// differs in it, however often each is noted.
fn note<T: Ord>(list: &mut Vec<T>, item: T) -> Result<(), GuardError> {
    if list.len() == list.capacity() {
        list.sort_unstable();
        list.dedup();
        if list.len() >= list.capacity() / 2 {
            reserve(list, list.len().max(16))?;
        }
    }
    list.push(item);
    Ok(())
}

fn reserve<T>(list: &mut Vec<T>, additional: usize) -> Result<(), GuardError> {
    list.try_reserve(additional)
        .map_err(|_| GuardError::OutOfMemory)
}

#[cfg(test)]
#[path = "guard_tests.rs"]
mod tests;
