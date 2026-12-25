//! Entry points: each one's function, model, name and execution modes; the
//! call graph — no recursion, bounded depth, an entry point's function never
//! called; what each entry point statically uses, its interface complete;
//! and what a pipeline must provide it.

use alloc::string::String;
use alloc::vec::Vec;

use super::allow::V1_4;
use super::binding::{Binding, SampleForms, Sampling};
use super::body::{fold, Access, Needs};
use super::types::{Scalar, Ty};
use super::{
    collect, push, with_capacity, Limit, Refusal, Rule, Validator, What, MAX_CALL_DEPTH, MAX_MODES,
    MAX_SAMPLINGS, MAX_SAMPLING_WORK, NONE,
};
use crate::enumerant::{BuiltIn, Decoration, ExecutionMode, ExecutionModel, StorageClass};
use crate::{Id, Instruction, Op, Value};

/// The pipeline stage an entry point is.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Stage {
    /// A vertex shader.
    Vertex,
    /// A fragment shader.
    Fragment,
    /// A compute shader.
    Compute,
}

/// How a compute entry point's workgroup is sized.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WorkgroupSize {
    /// By its `LocalSize` execution mode.
    Fixed([u32; 3]),
    /// By the constant decorated `WorkgroupSize`, which a specialization
    /// may change.
    Constant(Id),
}

/// How a fragment input varies across its primitive.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Interpolation {
    /// Perspective-correct.
    Smooth,
    /// Linear in framebuffer space.
    NoPerspective,
    /// Not at all: the provoking vertex's value.
    Flat,
}

/// Where in its pixel a fragment input is interpolated.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InterpolationSampling {
    /// At the pixel's centre.
    Centre,
    /// Within the samples its primitive covers.
    Centroid,
    /// At the sample being shaded, the entry point shading each.
    Sample,
}

/// One location an entry point's input or output occupies.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Varying {
    /// The location.
    pub location: u32,
    /// The first 32-bit component within it.
    pub component: u32,
    /// How many 32-bit components it takes.
    pub components: u32,
    /// What each holds, and how wide it is.
    pub scalar: super::binding::Component,
    /// The width of each value, in bits.
    pub width: u32,
    /// A fragment output's blend index; zero otherwise.
    pub index: u32,
    /// The variable it is part of.
    pub variable: Id,
    /// How many 32-bit components of the variable's value precede it in
    /// declaration order, a 64-bit value taking two.
    pub offset: u32,
    /// How it is interpolated.
    pub interpolation: Interpolation,
    /// Where it is interpolated: a flat value's centre.
    pub sampling: InterpolationSampling,
}

impl Varying {
    /// Whether it holds component `component` of location `location`.
    #[must_use]
    pub const fn holds(&self, location: u32, component: u32) -> bool {
        self.location == location
            && self.component <= component
            && component - self.component < self.components
    }
}

/// An admitted entry point: what it is, and what a pipeline must provide
/// it.
#[derive(Clone, Debug)]
pub struct EntryPoint {
    pub(crate) name: String,
    pub(crate) stage: Stage,
    pub(crate) function: Id,
    pub(crate) workgroup: Option<WorkgroupSize>,
    pub(crate) bindings: Vec<Binding>,
    pub(crate) samplings: Vec<Sampling>,
    pub(crate) push_constants: Option<u32>,
    pub(crate) inputs: Vec<Varying>,
    pub(crate) outputs: Vec<Varying>,
    pub(crate) globals: Vec<Id>,
    pub(crate) early_fragment_tests: bool,
    pub(crate) per_sample: bool,
}

impl EntryPoint {
    /// Its name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its stage.
    #[must_use]
    pub const fn stage(&self) -> Stage {
        self.stage
    }

    /// Its function.
    #[must_use]
    pub const fn function(&self) -> Id {
        self.function
    }

    /// A compute entry point's workgroup size; `None` for any other.
    #[must_use]
    pub const fn workgroup(&self) -> Option<WorkgroupSize> {
        self.workgroup
    }

    /// Whether a fragment entry point's fragments are depth and stencil
    /// tested before it runs: its `EarlyFragmentTests` mode.
    #[must_use]
    pub const fn early_fragment_tests(&self) -> bool {
        self.early_fragment_tests
    }

    /// Whether a fragment entry point is shaded once for each sample its
    /// fragment covers: it reads `SampleId` or `SamplePosition`, or an input
    /// interpolated at its sample.
    #[must_use]
    pub const fn per_sample(&self) -> bool {
        self.per_sample
    }

    /// The resource bindings it statically uses, by ascending set and
    /// binding.
    #[must_use]
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// The images it samples and the samplers it samples them through, by
    /// ascending set and binding of each.
    #[must_use]
    pub fn samplings(&self) -> &[Sampling] {
        &self.samplings
    }

    /// How many bytes of push constants it reads, if it reads any.
    #[must_use]
    pub const fn push_constants(&self) -> Option<u32> {
        self.push_constants
    }

    /// The locations its user-defined inputs occupy, by ascending location
    /// and component.
    #[must_use]
    pub fn inputs(&self) -> &[Varying] {
        &self.inputs
    }

    /// The locations its user-defined outputs occupy, by ascending index,
    /// location and component.
    #[must_use]
    pub fn outputs(&self) -> &[Varying] {
        &self.outputs
    }

    /// The module-scope variables it and its callees name, by ascending id:
    /// another entry point's are not its to need.
    #[must_use]
    pub fn globals(&self) -> &[Id] {
        &self.globals
    }

    pub(crate) fn held_bytes(&self) -> u64 {
        [
            self.name.capacity() as u64,
            tairix_util::fallible::held(&self.bindings),
            tairix_util::fallible::held(&self.samplings),
            tairix_util::fallible::held(&self.inputs),
            tairix_util::fallible::held(&self.outputs),
            tairix_util::fallible::held(&self.globals),
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }
}

/// What one function does with its callees folded in: the globals it
/// reaches and how, how it accesses through each pointer parameter, and the
/// images it samples through samplers, each by its root's slot — a global's
/// or, for its callers to resolve, a parameter's.
#[derive(Clone, Debug, Default)]
struct Effective {
    globals: Vec<(u32, Access)>,
    parameters: Vec<Access>,
    samplings: Vec<(u32, u32, SampleForms)>,
}

/// What an entry point reaches: its functions, the globals they name and
/// how, the images they sample through samplers, by the variables' slots,
/// and what they need of the model.
pub(crate) struct Reach {
    pub(crate) globals: Vec<(u32, Access)>,
    pub(crate) samplings: Vec<(u32, u32, SampleForms)>,
    pub(crate) needs: Needs,
}

impl Validator<'_> {
    /// Check every entry point and answer what each needs.
    pub(crate) fn entry_points(&mut self) -> Result<Vec<EntryPoint>, Refusal> {
        self.workgroup = self.declared_workgroup();
        let order = self.call_order()?;
        let mut work = 0;
        let effective = self.effective_accesses(&order, &mut work)?;
        self.decorations_checked()?;
        self.modes_grouped()?;
        let called = self.called()?;
        // Each entry point's walk marks the functions it reaches with its own
        // stamp, so one table serves them all.
        let mut stamps: Vec<u32> = with_capacity(self.functions.len())?;
        stamps.resize(self.functions.len(), 0);
        let mut entries: Vec<EntryPoint> = with_capacity(self.entry_points.len())?;
        let mut names: Vec<(u32, &str)> = with_capacity(self.entry_points.len())?;
        for (&at, stamp) in self.entry_points.clone().iter().zip(1u32..) {
            let instruction = self.instruction(at);
            let refuse = |rule: Rule| rule.at(instruction);
            let model = ExecutionModel(super::allow::word(self.m, instruction, 0));
            let stage = match model {
                ExecutionModel::VERTEX => Stage::Vertex,
                ExecutionModel::FRAGMENT => Stage::Fragment,
                ExecutionModel::GL_COMPUTE => Stage::Compute,
                _ => return Err(refuse(Rule::EntryPoint)),
            };
            let name = super::allow::text(self.m, instruction, 2);
            names.push((model.0, name));
            let Some(Value::Id(function)) =
                self.m.operands(instruction).get(1).map(|o| self.m.value(o))
            else {
                return Err(refuse(Rule::EntryPoint));
            };
            let index = self.function_of(function).ok_or(refuse(Rule::EntryPoint))?;
            self.entry_function(index, &called).map_err(refuse)?;
            let reach = self
                .reach(index, &effective, (&mut stamps, stamp), &mut work)
                .map_err(refuse)?;
            let interface = self.interface_list(instruction).map_err(refuse)?;
            self.complete(&reach, &interface).map_err(refuse)?;
            self.model_needs(stage, &reach).map_err(refuse)?;
            let stage_interface = self
                .stage_interface(stage, &interface, &reach.globals)
                .map_err(refuse)?;
            let (workgroup, early_fragment_tests) =
                self.modes_of(function, stage, &reach).map_err(refuse)?;
            let (bindings, push_constants) = self.resources(&reach, stage).map_err(refuse)?;
            let samplings = self.samplings(&reach).map_err(refuse)?;
            let mut globals: Vec<Id> = with_capacity(reach.globals.len())?;
            globals.extend(
                reach.globals.iter().filter_map(|&(slot, _)| {
                    self.m.definitions.get(slot as usize).map(|&(id, _)| id)
                }),
            );
            let mut owned = String::new();
            owned
                .try_reserve_exact(name.len())
                .map_err(|_| Rule::OutOfMemory.module())?;
            owned.push_str(name);
            push(
                &mut entries,
                EntryPoint {
                    name: owned,
                    stage,
                    function,
                    workgroup,
                    bindings,
                    samplings,
                    push_constants,
                    inputs: stage_interface.inputs,
                    outputs: stage_interface.outputs,
                    globals,
                    early_fragment_tests,
                    per_sample: stage_interface.per_sample,
                },
            )?;
        }
        names.sort_unstable();
        if names.windows(2).any(|w| w[0] == w[1]) {
            return Err(Rule::EntryPoint.module());
        }
        Ok(entries)
    }

    /// The functions in an order that puts every callee before its callers,
    /// refusing recursion and a chain of calls past the bound.
    fn call_order(&self) -> Result<Vec<u32>, Refusal> {
        let n = self.functions.len();
        // 0: unvisited, 1: on the walk, 2: done.
        let mut state: Vec<u8> = with_capacity(n)?;
        state.resize(n, 0);
        let mut depth: Vec<u32> = with_capacity(n)?;
        depth.resize(n, 0);
        let mut order: Vec<u32> = with_capacity(n)?;
        let mut stack: Vec<(u32, usize)> = with_capacity(n)?;
        for start in 0..super::scan::len_u32(&self.functions) {
            if state[start as usize] != 0 {
                continue;
            }
            state[start as usize] = 1;
            stack.push((start, 0));
            while let Some(&(f, next)) = stack.last() {
                let calls = self
                    .facts
                    .get(f as usize)
                    .map_or(&[][..], |facts| &facts.calls);
                if let Some(&callee) = calls.get(next) {
                    if let Some(top) = stack.last_mut() {
                        top.1 += 1;
                    }
                    match state.get(callee as usize) {
                        Some(1) => {
                            return Err(
                                Rule::Recursion.at(self.instruction(self.functions[f as usize].at))
                            )
                        }
                        Some(0) => {
                            state[callee as usize] = 1;
                            stack.push((callee, 0));
                        }
                        Some(_) => {}
                        None => {
                            return Err(
                                Rule::Call.at(self.instruction(self.functions[f as usize].at))
                            )
                        }
                    }
                    continue;
                }
                let deepest = calls
                    .iter()
                    .map(|&c| depth[c as usize])
                    .max()
                    .map_or(1, |d| d + 1);
                if deepest as usize > MAX_CALL_DEPTH {
                    return Err(Rule::Limit(Limit::CallDepth)
                        .at(self.instruction(self.functions[f as usize].at)));
                }
                depth[f as usize] = deepest;
                state[f as usize] = 2;
                order.push(f);
                stack.pop();
            }
        }
        Ok(order)
    }

    /// Each function's accesses with its callees' folded in: what a callee
    /// does through a pointer parameter is charged to the argument's root,
    /// and refused where that root forbids it.
    fn effective_accesses(
        &self,
        order: &[u32],
        work: &mut usize,
    ) -> Result<Vec<Effective>, Refusal> {
        let mut effective: Vec<Effective> = with_capacity(self.functions.len())?;
        effective.resize(self.functions.len(), Effective::default());
        for &f in order {
            let Some(facts) = self.facts.get(f as usize) else {
                continue;
            };
            let mut globals = collect(facts.globals.iter().copied())?;
            let mut parameters = collect(facts.parameters.iter().copied())?;
            for argument in &facts.arguments {
                let through = effective
                    .get(argument.callee as usize)
                    .and_then(|e| e.parameters.get(argument.parameter as usize))
                    .copied()
                    .unwrap_or(Access::NONE);
                let forbid = if argument.texels {
                    self.texel_root(argument.root.slot).forbid
                } else {
                    argument.root.forbid
                };
                let refused = Access::from_bits(through.bits() & forbid.bits());
                if refused != Access::NONE {
                    let rule = if refused.contains(Access::WRITE) {
                        Rule::NotWritable
                    } else {
                        Rule::NotReadable
                    };
                    return Err(Refusal {
                        word: argument.word,
                        rule,
                    });
                }
                let root = argument.root.slot;
                let def = self.defs.get(root as usize).copied();
                match def.map(|d| (d.what, d.scope)) {
                    Some((What::Variable, NONE)) => push(&mut globals, (root, through))?,
                    Some((What::Parameter, _)) => {
                        let index =
                            self.m.definitions.get(root as usize).and_then(|&(_, i)| {
                                i.checked_sub(self.functions[f as usize].at + 1)
                            });
                        if let Some(slot) = index.and_then(|i| parameters.get_mut(i as usize)) {
                            *slot = slot.with(through);
                        }
                    }
                    _ => {}
                }
            }
            globals.sort_unstable_by_key(|&(slot, _)| slot);
            fold(&mut globals);
            let samplings = self.effective_samplings(f, &effective, work)?;
            if let Some(slot) = effective.get_mut(f as usize) {
                *slot = Effective {
                    globals,
                    parameters,
                    samplings,
                };
            }
        }
        Ok(effective)
    }

    /// Function `f`'s samplings with its callees' through its arguments
    /// resolved: a sampling a callee makes of an image or sampler its
    /// parameter points to is charged to what the call passes there.
    fn effective_samplings(
        &self,
        f: u32,
        effective: &[Effective],
        work: &mut usize,
    ) -> Result<Vec<(u32, u32, SampleForms)>, Refusal> {
        let Some(facts) = self.facts.get(f as usize) else {
            return Ok(Vec::new());
        };
        let at = |rule: Rule| match self.functions.get(f as usize) {
            Some(function) => rule.at(self.instruction(function.at)),
            None => rule.module(),
        };
        let mut samplings = Gathered::new(collect(facts.samplings.iter().copied())?, work);
        for call in facts.arguments.chunk_by(|a, b| a.word == b.word) {
            let Some(first) = call.first() else {
                continue;
            };
            let Some(callee) = effective.get(first.callee as usize) else {
                continue;
            };
            samplings.charge(callee.samplings.len()).map_err(at)?;
            // A call's arguments are in its callee's parameters' order.
            let through = |slot: u32| -> Option<u32> {
                let Some(index) = self.parameter_index(first.callee, slot) else {
                    return Some(slot);
                };
                let passed = call
                    .binary_search_by_key(&index, |a| a.parameter as usize)
                    .ok()?;
                call.get(passed).map(|a| a.root.slot)
            };
            for &(image, sampler, forms) in &callee.samplings {
                if self.parameter_index(first.callee, image).is_none()
                    && self.parameter_index(first.callee, sampler).is_none()
                {
                    continue;
                }
                let resolved = through(image).zip(through(sampler)).ok_or(Refusal {
                    word: first.word,
                    rule: Rule::OpaqueUse,
                })?;
                samplings.add((resolved.0, resolved.1, forms)).map_err(at)?;
            }
        }
        samplings.finish().map_err(at)
    }

    /// Which functions some call names, by index.
    fn called(&self) -> Result<Vec<bool>, Refusal> {
        let mut called: Vec<bool> = with_capacity(self.functions.len())?;
        called.resize(self.functions.len(), false);
        for &callee in self.facts.iter().flat_map(|facts| &facts.calls) {
            if let Some(slot) = called.get_mut(callee as usize) {
                *slot = true;
            }
        }
        Ok(called)
    }

    /// An entry point's function: no parameters, no result, and called by
    /// nothing.
    fn entry_function(&self, index: usize, called: &[bool]) -> Result<(), Rule> {
        let f = self.functions.get(index).ok_or(Rule::EntryPoint)?;
        let returns = self
            .m
            .result_type(self.instruction(f.at))
            .ok_or(Rule::EntryPoint)
            .and_then(|t| self.type_index(t))?;
        if f.parameters != 0 || !matches!(self.ty(returns).ty, Ty::Void) {
            return Err(Rule::EntryPoint);
        }
        if called.get(index).copied().unwrap_or(true) {
            return Err(Rule::EntryPoint);
        }
        Ok(())
    }

    /// What the call tree from function `index` names and needs, the
    /// functions it reaches marked `stamp` in `stamps`.
    fn reach(
        &self,
        index: usize,
        effective: &[Effective],
        (stamps, stamp): (&mut [u32], u32),
        work: &mut usize,
    ) -> Result<Reach, Rule> {
        let mut pending: Vec<u32> = Vec::new();
        push(&mut pending, u32::try_from(index).unwrap_or(NONE)).map_err(|r| r.rule)?;
        let mut globals: Vec<(u32, Access)> = Vec::new();
        let mut samplings = Gathered::new(Vec::new(), work);
        let mut needs = Needs::NONE;
        while let Some(f) = pending.pop() {
            if core::mem::replace(stamps.get_mut(f as usize).ok_or(Rule::Call)?, stamp) == stamp {
                continue;
            }
            if let Some(own) = effective.get(f as usize) {
                for &entry in &own.globals {
                    push(&mut globals, entry).map_err(|r| r.rule)?;
                }
                samplings.charge(own.samplings.len())?;
                // One through a parameter is its callers', resolved there.
                let global = |slot: u32| self.parameter_index(f, slot).is_none();
                for &entry in &own.samplings {
                    if global(entry.0) && global(entry.1) {
                        samplings.add(entry)?;
                    }
                }
            }
            if let Some(facts) = self.facts.get(f as usize) {
                needs = needs.with(facts.needs);
                for &callee in &facts.calls {
                    push(&mut pending, callee).map_err(|r| r.rule)?;
                }
            }
        }
        globals.sort_unstable_by_key(|&(slot, _)| slot);
        fold(&mut globals);
        Ok(Reach {
            globals,
            samplings: samplings.finish()?,
            needs,
        })
    }

    /// The global variables an entry point's interface lists, by slot and
    /// ascending: before 1.4 only inputs and outputs, from 1.4 none twice.
    fn interface_list(&self, instruction: &Instruction) -> Result<Vec<u32>, Rule> {
        let operands = self.m.operands(instruction).get(3..).unwrap_or(&[]);
        let mut list: Vec<u32> = with_capacity(operands.len()).map_err(|r| r.rule)?;
        let old = self.enabled.version < V1_4;
        for operand in operands {
            let Value::Id(id) = self.m.value(operand) else {
                return Err(Rule::Interface);
            };
            let def = self.def(id)?;
            if def.what != What::Variable || def.scope != NONE {
                return Err(Rule::Interface);
            }
            let class = self.class_of(id)?;
            if old && !matches!(class, StorageClass::INPUT | StorageClass::OUTPUT) {
                return Err(Rule::Interface);
            }
            list.push(
                self.slot(id)
                    .map_or(NONE, |s| u32::try_from(s).unwrap_or(NONE)),
            );
        }
        list.sort_unstable();
        let before = list.len();
        list.dedup();
        if !old && list.len() != before {
            return Err(Rule::Interface);
        }
        Ok(list)
    }

    /// The storage class of the variable `id`.
    pub(crate) fn class_of(&self, id: Id) -> Result<StorageClass, Rule> {
        match self.ty(self.value_type(id)?).ty {
            Ty::Pointer { class, .. } => Ok(class),
            _ => Err(Rule::WrongKind(id)),
        }
    }

    /// Every global the call tree names is listed: from 1.4 every one,
    /// before it every input and output.
    fn complete(&self, reach: &Reach, interface: &[u32]) -> Result<(), Rule> {
        let old = self.enabled.version < V1_4;
        for &(slot, _) in &reach.globals {
            let Some(&(id, _)) = self.m.definitions.get(slot as usize) else {
                continue;
            };
            let class = self.class_of(id)?;
            let covered = !old || matches!(class, StorageClass::INPUT | StorageClass::OUTPUT);
            if covered && interface.binary_search(&slot).is_err() {
                return Err(Rule::Interface);
            }
        }
        Ok(())
    }

    /// What the call tree does that only some models may: a fragment's
    /// derivatives and discards, a compute shader's workgroup memory and
    /// barriers, no output from a compute shader.
    fn model_needs(&self, stage: Stage, reach: &Reach) -> Result<(), Rule> {
        if reach.needs.contains(Needs::FRAGMENT) && stage != Stage::Fragment {
            return Err(Rule::ExecutionModel);
        }
        if reach.needs.contains(Needs::COMPUTE) && stage != Stage::Compute {
            return Err(Rule::ExecutionModel);
        }
        for &(slot, _) in &reach.globals {
            let Some(&(id, _)) = self.m.definitions.get(slot as usize) else {
                continue;
            };
            let class = self.class_of(id)?;
            let refused = match class {
                StorageClass::WORKGROUP => stage != Stage::Compute,
                StorageClass::OUTPUT => stage == Stage::Compute,
                StorageClass::INPUT => stage == Stage::Compute && !self.built_in_variable(id),
                _ => false,
            };
            if refused {
                return Err(Rule::ExecutionModel);
            }
        }
        Ok(())
    }

    /// Whether the variable `id` is a built-in or a block of them.
    pub(crate) fn built_in_variable(&self, id: Id) -> bool {
        self.decorated(id, Decoration::BUILT_IN)
            || self
                .value_type(id)
                .ok()
                .and_then(|p| match self.ty(p).ty {
                    Ty::Pointer { pointee, .. } => Some(pointee),
                    _ => None,
                })
                .is_some_and(|t| {
                    self.ty(self.innermost(t))
                        .holds
                        .contains(super::types::Holds::BUILT_IN)
                })
    }

    /// Refuse an execution mode naming anything but an entry point's
    /// function, then order the modes by the function each names.
    fn modes_grouped(&mut self) -> Result<(), Refusal> {
        let mut functions: Vec<Id> = collect(self.entry_points.iter().filter_map(|&at| {
            match self
                .m
                .operands(self.instruction(at))
                .get(1)
                .map(|o| self.m.value(o))
            {
                Some(Value::Id(function)) => Some(function),
                _ => None,
            }
        }))?;
        functions.sort_unstable();
        for &(target, at) in &self.modes {
            if functions.binary_search(&target).is_err() {
                let instruction = self.instruction(at);
                let mode = ExecutionMode(super::allow::word(self.m, instruction, 1));
                return Err(Rule::ExecutionMode(mode).at(instruction));
            }
        }
        self.modes.sort_unstable();
        Ok(())
    }

    /// The execution modes set for `function`, each admitted for `stage`
    /// and set once, those the model requires present; a compute entry
    /// point's workgroup size, and whether a fragment entry point's tests
    /// run early.
    fn modes_of(
        &self,
        function: Id,
        stage: Stage,
        reach: &Reach,
    ) -> Result<(Option<WorkgroupSize>, bool), Rule> {
        let start = self.modes.partition_point(|&(target, _)| target < function);
        let own = self.modes.get(start..).unwrap_or(&[]);
        let own = own
            .get(..own.partition_point(|&(target, _)| target == function))
            .unwrap_or(&[]);
        if own.len() > MAX_MODES {
            return Err(Rule::Limit(Limit::Modes));
        }
        let mut set: Vec<ExecutionMode> = with_capacity(own.len()).map_err(|r| r.rule)?;
        let mut workgroup = None;
        for &(_, at) in own {
            let instruction = self.instruction(at);
            let mode = ExecutionMode(super::allow::word(self.m, instruction, 1));
            if instruction.op() == Op::EXECUTION_MODE_ID {
                return Err(Rule::ExecutionMode(mode));
            }
            let admitted = match stage {
                Stage::Fragment => matches!(
                    mode,
                    ExecutionMode::ORIGIN_UPPER_LEFT
                        | ExecutionMode::EARLY_FRAGMENT_TESTS
                        | ExecutionMode::DEPTH_REPLACING
                        | ExecutionMode::DEPTH_GREATER
                        | ExecutionMode::DEPTH_LESS
                        | ExecutionMode::DEPTH_UNCHANGED
                ),
                Stage::Compute => mode == ExecutionMode::LOCAL_SIZE,
                Stage::Vertex => false,
            };
            if !admitted {
                return Err(Rule::ExecutionMode(mode));
            }
            if mode == ExecutionMode::LOCAL_SIZE {
                let size = [2, 3, 4].map(|n| super::allow::word(self.m, instruction, n));
                if size.contains(&0) {
                    return Err(Rule::ExecutionMode(mode));
                }
                workgroup = Some(WorkgroupSize::Fixed(size));
            }
            push(&mut set, mode).map_err(|r| r.rule)?;
        }
        set.sort_unstable();
        if let Some(pair) = set.windows(2).find(|w| w[0] == w[1]) {
            return Err(Rule::ExecutionMode(pair[0]));
        }
        let has = |mode| set.binary_search(&mode).is_ok();
        match stage {
            Stage::Fragment => {
                if !has(ExecutionMode::ORIGIN_UPPER_LEFT) {
                    return Err(Rule::ExecutionMode(ExecutionMode::ORIGIN_UPPER_LEFT));
                }
                let depth = [
                    ExecutionMode::DEPTH_GREATER,
                    ExecutionMode::DEPTH_LESS,
                    ExecutionMode::DEPTH_UNCHANGED,
                ];
                if depth.into_iter().filter(|&m| has(m)).count() > 1 {
                    return Err(Rule::ExecutionMode(ExecutionMode::DEPTH_UNCHANGED));
                }
                if self.names_output(reach, BuiltIn::FRAG_DEPTH)
                    && !has(ExecutionMode::DEPTH_REPLACING)
                {
                    return Err(Rule::ExecutionMode(ExecutionMode::DEPTH_REPLACING));
                }
                Ok((None, has(ExecutionMode::EARLY_FRAGMENT_TESTS)))
            }
            Stage::Compute => {
                if let Some(constant) = self.workgroup_constant() {
                    return Ok((Some(WorkgroupSize::Constant(constant)), false));
                }
                workgroup
                    .map(|size| (Some(size), false))
                    .ok_or(Rule::ExecutionMode(ExecutionMode::LOCAL_SIZE))
            }
            Stage::Vertex => Ok((None, false)),
        }
    }

    /// The constant decorated `WorkgroupSize`.
    pub(crate) const fn workgroup_constant(&self) -> Option<Id> {
        self.workgroup
    }

    /// The first constant the decorations name `WorkgroupSize`; a second is
    /// refused with the decorations.
    fn declared_workgroup(&self) -> Option<Id> {
        self.decorations
            .iter()
            .find(|d| {
                d.decoration == Decoration::BUILT_IN
                    && d.member == NONE
                    && BuiltIn(self.parameter(d, 0)) == BuiltIn::WORKGROUP_SIZE
            })
            .map(|d| d.target)
    }

    /// Whether the call tree names the output built-in `built_in`.
    fn names_output(&self, reach: &Reach, built_in: BuiltIn) -> bool {
        reach.globals.iter().any(|&(slot, _)| {
            self.m
                .definitions
                .get(slot as usize)
                .is_some_and(|&(id, _)| {
                    self.class_of(id) == Ok(StorageClass::OUTPUT)
                        && (self.decoration_value_of(id, NONE, Decoration::BUILT_IN)
                            == Some(built_in.0)
                            || self.struct_built_in(id, built_in))
                })
        })
    }

    /// Whether the variable `id` holds a block with a member that is
    /// `built_in`.
    fn struct_built_in(&self, id: Id, built_in: BuiltIn) -> bool {
        let Some(block) = self
            .value_type(id)
            .ok()
            .and_then(|p| match self.ty(p).ty {
                Ty::Pointer { pointee, .. } => Some(self.innermost(pointee)),
                _ => None,
            })
            .filter(|&t| self.ty(t).holds.contains(super::types::Holds::BUILT_IN))
            .and_then(|t| self.ty(t).id)
        else {
            return false;
        };
        self.decorations_of(block).iter().any(|d| {
            d.decoration == Decoration::BUILT_IN
                && d.member != NONE
                && self.parameter(d, 0) == built_in.0
        })
    }

    /// Whether `ty` is a three-component 32-bit integer vector.
    pub(crate) fn uvec3_like(&self, ty: u32) -> bool {
        matches!(
            self.ty(ty).ty,
            Ty::Vector {
                scalar: Scalar::Int { width: 32, .. },
                count: 3
            }
        )
    }
}

/// Samplings gathered under the module's sampling work, merged each time the
/// list reaches twice the bound, so it never holds much past it.
struct Gathered<'w> {
    list: Vec<(u32, u32, SampleForms)>,
    work: &'w mut usize,
}

impl<'w> Gathered<'w> {
    const fn new(list: Vec<(u32, u32, SampleForms)>, work: &'w mut usize) -> Self {
        Self { list, work }
    }

    /// Charge `examined` samplings to the module's work.
    fn charge(&mut self, examined: usize) -> Result<(), Rule> {
        *self.work = self.work.saturating_add(examined);
        if *self.work > MAX_SAMPLING_WORK {
            return Err(Rule::Limit(Limit::SamplingWork));
        }
        Ok(())
    }

    fn add(&mut self, sampling: (u32, u32, SampleForms)) -> Result<(), Rule> {
        if self.list.len() >= 2 * MAX_SAMPLINGS {
            self.merge()?;
        }
        push(&mut self.list, sampling).map_err(|refusal| refusal.rule)
    }

    fn merge(&mut self) -> Result<(), Rule> {
        merge_samplings(&mut self.list);
        if self.list.len() > MAX_SAMPLINGS {
            return Err(Rule::Limit(Limit::Samplings));
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<(u32, u32, SampleForms)>, Rule> {
        self.merge()?;
        Ok(self.list)
    }
}

/// Sort `samplings` and keep one of each pair of an image and a sampler, its
/// forms all of theirs.
fn merge_samplings(samplings: &mut Vec<(u32, u32, SampleForms)>) {
    samplings.sort_unstable_by_key(|&(image, sampler, _)| (image, sampler));
    samplings.dedup_by(|later, kept| {
        let same = (later.0, later.1) == (kept.0, kept.1);
        if same {
            kept.2 = kept.2.with(later.2);
        }
        same
    });
}
