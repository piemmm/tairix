//! A compute pipeline (`plans/GPU.md` GP9.6): its entry point compiled by a
//! worker of its own and admitted here for its layout, the program, its
//! uniform stream and its push constants' copy carved where the GPU only
//! reads, its workgroup memory and scratch where it writes, and the entries
//! of the stream each dispatch, and each job of one, writes before it runs.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;

use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_gpu::{DescriptorType, Error, Keep, Loss, PipelineStage, SetResource, Sets};
use tairix_sandbox::{SandboxError, WorkerEnd};

use crate::admit::Layout;
use crate::backend::{error, Held, V3d, V3dContext};
use crate::compile::Refusal;
use crate::csd::{count_config, program_config, Packing, Slab};
use crate::info::LINE_BYTES;
use crate::platform::{Carve, Platform};
use crate::program::{
    invocations, Axis, Binding, Program, Uniform, MAX_SCRATCH_BYTES, MAX_WORKGROUP_BYTES,
    PREFETCH_BYTES, THREAD_SLOTS,
};
use crate::service::{self, CompileFailure, Request};
use crate::transfer::{arena_address, DISCARD_OFFSET};

/// A compute pipeline: its program, uniform stream and push constants' copy
/// in memory the GPU only reads, its workgroup memory and scratch in memory
/// of their own, and where in the stream each dispatch's values go.
pub struct V3dCompute<P: Platform> {
    /// Its code — the program, then its uniform stream, then the push
    /// constants' copy — and beside it workgroup memory, then scratch: none
    /// where it takes neither.
    held: Held<P>,
    /// The stream's entries each dispatch supplies, by offset into `code`.
    patches: Vec<(usize, Patch)>,
    /// The stream's entries each job of a dispatch supplies, its first
    /// workgroup's id along an axis, by offset into `code`.
    bases: Vec<(usize, Axis)>,
    /// Where the push constants' copy lies in `code`, where the program
    /// reads them through its address.
    push: Option<usize>,
    /// Each of the program's bindings: the bind set holding it, and the
    /// first of its descriptors there.
    slots: Vec<(usize, usize)>,
    packing: Packing,
    /// Its workgroup memory's slots, none where it takes none.
    workgroup_slots: Option<u32>,
    /// The job configuration word naming the program.
    program: u32,
    /// The uniform stream's device address.
    stream: u32,
}

impl<P: Platform> fmt::Debug for V3dCompute<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("V3dCompute")
            .field("code", &self.held.carve().map(Carve::address))
            .field("packing", &self.packing)
            .finish_non_exhaustive()
    }
}

impl<P: Platform> V3dCompute<P> {
    fn code(&self) -> Result<&P::Carve, Loss> {
        self.held.carve().ok_or(Loss::Fault)
    }

    /// The most workgroups one job of at most `limit` batches holds.
    pub(crate) fn most(&self, limit: u64) -> u64 {
        self.packing.most(limit, self.workgroup_slots)
    }

    /// Write what a dispatch of `counts` workgroups with `sets` bound
    /// supplies into the stream, and `push` into the copy the program reads
    /// whole, under one lock. An entry `sets` or `push` cannot resolve loses
    /// the context, the dispatch running no job.
    pub(crate) fn supply(
        &self,
        sets: Sets<'_, V3d<P>>,
        push: &[u32],
        counts: [u32; 3],
    ) -> Result<(), Loss> {
        let mut unresolved = false;
        let patched = self.patches.iter().map(|&(at, patch)| {
            let word = match patch {
                Patch::Push(byte) => push.get(byte as usize / 4).copied(),
                Patch::Address { binding, element } => self
                    .buffer(sets, binding, element)
                    .map(|(address, _)| address),
                Patch::Range { binding, element } => {
                    self.buffer(sets, binding, element).map(|(_, range)| range)
                }
                Patch::Workgroups(axis) => counts.get(axis as usize).copied(),
            };
            unresolved |= word.is_none();
            (at, word.unwrap_or(0))
        });
        let copied = self.push.into_iter().flat_map(|copy| {
            push.iter()
                .enumerate()
                .map(move |(i, &word)| (copy + 4 * i, word))
        });
        self.code()?
            .write_words(patched.chain(copied))
            .map_err(|_| Loss::Fault)?;
        if unresolved {
            Err(Loss::Fault)
        } else {
            Ok(())
        }
    }

    /// The device address and range of descriptor `element` of the program's
    /// binding `binding` among `sets`.
    fn buffer(&self, sets: Sets<'_, V3d<P>>, binding: u32, element: u32) -> Option<(u32, u32)> {
        let &(set, first) = self.slots.get(binding as usize)?;
        match sets.resource(set, first.checked_add(element as usize)?)? {
            SetResource::Buffer {
                memory,
                offset,
                size,
            } => Some((
                memory
                    .carve()?
                    .address()
                    .checked_add(u32::try_from(offset).ok()?)?,
                u32::try_from(size).ok()?,
            )),
            _ => None,
        }
    }

    /// The configuration of the job running `slab` of a dispatch, its first
    /// workgroup's ids written into the stream where the program reads them.
    pub(crate) fn job(&self, slab: &Slab) -> Result<[u32; 7], Loss> {
        if !self.bases.is_empty() {
            self.code()?
                .write_words(
                    self.bases
                        .iter()
                        .map(|&(at, axis)| (at, slab.first[axis as usize])),
                )
                .map_err(|_| Loss::Fault)?;
        }
        let [x, y, z] = slab.counts;
        let workgroups = u64::from(x) * u64::from(y) * u64::from(z);
        let batches = self
            .packing
            .batches(workgroups)
            .checked_sub(1)
            .and_then(|less_one| u32::try_from(less_one).ok())
            .ok_or(Loss::Fault)?;
        Ok([
            count_config(x),
            count_config(y),
            count_config(z),
            self.packing.config(),
            batches,
            self.program,
            self.stream,
        ])
    }
}

/// Who writes an entry of the uniform stream.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Supplier {
    /// The pipeline, as it is made.
    Pipeline,
    /// Each dispatch.
    Dispatch(Patch),
    /// Each job of a dispatch: its first workgroup's id along the axis.
    Job(Axis),
}

/// An entry of the uniform stream each dispatch writes, as its
/// [`Uniform`] namesake describes it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Patch {
    Push(u32),
    Address { binding: u32, element: u32 },
    Range { binding: u32, element: u32 },
    Workgroups(Axis),
}

impl Supplier {
    const fn of(uniform: Uniform) -> Self {
        match uniform {
            Uniform::Constant(_)
            | Uniform::PushAddress
            | Uniform::PushRange
            | Uniform::WorkgroupMemory
            | Uniform::Scratch
            | Uniform::ScratchStride
            | Uniform::Discard => Self::Pipeline,
            Uniform::Push(byte) => Self::Dispatch(Patch::Push(byte)),
            Uniform::Address { binding, element } => {
                Self::Dispatch(Patch::Address { binding, element })
            }
            Uniform::Range { binding, element } => {
                Self::Dispatch(Patch::Range { binding, element })
            }
            Uniform::Workgroups(axis) => Self::Dispatch(Patch::Workgroups(axis)),
            Uniform::WorkgroupBase(axis) => Self::Job(axis),
        }
    }
}

/// The values of the entries a pipeline writes as it is made.
struct Fixed {
    push: u32,
    push_bytes: u32,
    workgroup_memory: u32,
    scratch: u32,
    scratch_stride: u32,
    discard: u32,
}

impl Fixed {
    /// The values for `program`, its parts lying as `parts` has them in `code`
    /// and `work`, its context's discard line at `discard`: a part it does not
    /// take is named by the discard line instead.
    fn of<C: Carve>(
        program: &Program,
        parts: &Parts,
        push_bytes: u32,
        (code, work): (&C, Option<&C>),
        discard: u32,
    ) -> Result<Self, Error> {
        let part = |carve: Option<&C>, offset: Option<u64>| match (carve, offset) {
            (Some(carve), Some(offset)) => u32::try_from(offset)
                .ok()
                .and_then(|offset| carve.address().checked_add(offset))
                .ok_or(Error::Lost(Loss::Fault)),
            _ => Ok(discard),
        };
        let taken = |bytes: u32, offset: u64| (bytes != 0).then_some(offset);
        Ok(Self {
            push: part(Some(code), parts.push)?,
            push_bytes,
            workgroup_memory: part(work, taken(program.workgroup_bytes, 0))?,
            scratch: part(work, taken(program.scratch_bytes, parts.scratch))?,
            scratch_stride: program.scratch_bytes,
            discard,
        })
    }

    /// What the pipeline writes for `uniform`: its value, or nought where
    /// each dispatch or job writes it.
    const fn word(&self, uniform: Uniform) -> u32 {
        match uniform {
            Uniform::Constant(word) => word,
            Uniform::PushAddress => self.push,
            Uniform::PushRange => self.push_bytes,
            Uniform::WorkgroupMemory => self.workgroup_memory,
            Uniform::Scratch => self.scratch,
            Uniform::ScratchStride => self.scratch_stride,
            Uniform::Discard => self.discard,
            Uniform::Push(_)
            | Uniform::Address { .. }
            | Uniform::Range { .. }
            | Uniform::Workgroups(_)
            | Uniform::WorkgroupBase(_) => 0,
        }
    }
}

/// Where each part of a pipeline's memory lies, in bytes from its carve's
/// start, each part on a line of its own.
struct Parts {
    /// The uniform stream, past the program and what the QPU fetches ahead.
    stream: u64,
    /// The push constants' copy, past the stream, where the program reads it.
    push: Option<u64>,
    /// The memory the GPU only reads, whole.
    read: u64,
    /// Scratch, past every workgroup memory slot.
    scratch: u64,
    /// The memory the GPU writes, whole.
    work: u64,
}

impl Parts {
    fn of(program: &Program, slots: Option<u32>, push_bytes: u32, qpus: u32) -> Self {
        let line = u64::from(LINE_BYTES);
        let code = program.code.len() as u64 * 8 + u64::from(PREFETCH_BYTES);
        let stream = code.next_multiple_of(line);
        let stream_end = stream + program.uniforms.len() as u64 * 4;
        let push = program
            .uniforms
            .contains(&Uniform::PushAddress)
            .then(|| stream_end.next_multiple_of(line));
        let workgroups = u64::from(slots.unwrap_or(0)) * u64::from(program.workgroup_bytes);
        let scratch = workgroups.next_multiple_of(line);
        // Each thread index of every QPU has a thread's scratch.
        let threads = u64::from(THREAD_SLOTS) * u64::from(qpus);
        let scratch_bytes = threads * u64::from(program.scratch_bytes);
        Self {
            stream,
            push,
            read: push.map_or(stream_end, |push| push + u64::from(push_bytes)),
            scratch,
            work: if scratch_bytes == 0 {
                workgroups
            } else {
                scratch + scratch_bytes
            },
        }
    }
}

/// The pipeline `stage` names in `context`, compiled by a worker of its own
/// and admitted for its layout, the memory it keeps charged through `keep`
/// before any is made.
pub(crate) fn create<P: Platform>(
    backend: &V3d<P>,
    context: &Arc<V3dContext<P>>,
    stage: PipelineStage<'_>,
    keep: &Keep<'_>,
) -> Result<V3dCompute<P>, Error> {
    let own = context.own().ok_or(Error::Lost(Loss::Fault))?;
    let platform = &backend.shared.platform;
    let push_bytes = stage.push_constants().bytes;
    let program = compile(platform, stage, push_bytes)?;
    let size = invocations(program.workgroup_size).ok_or(Error::Malformed)?;
    let packing = Packing::of(size).ok_or(Error::Malformed)?;
    let workgroup_slots = packing.slots(program.workgroup_bytes);
    let parts = Parts::of(&program, workgroup_slots, push_bytes, backend.qpus);

    let supplied = |by: fn(Supplier) -> bool| {
        program
            .uniforms
            .iter()
            .filter(|&&uniform| by(Supplier::of(uniform)))
            .count()
    };
    let per_dispatch = supplied(|by| matches!(by, Supplier::Dispatch(_)));
    let per_job = supplied(|by| matches!(by, Supplier::Job(_)));
    let host = per_dispatch * size_of::<(usize, Patch)>()
        + per_job * size_of::<(usize, Axis)>()
        + program.bindings.len() * size_of::<(usize, usize)>();
    let page = PAGE_SIZE as u64;
    let upkeep = keep.charge(
        parts.read.next_multiple_of(page) + parts.work.next_multiple_of(page) + host as u64,
    )?;
    let mut patches = Vec::new();
    let mut bases = Vec::new();
    let mut slots = Vec::new();
    let room = |_| Error::OutOfMemory;
    patches.try_reserve_exact(per_dispatch).map_err(room)?;
    bases.try_reserve_exact(per_job).map_err(room)?;
    slots
        .try_reserve_exact(program.bindings.len())
        .map_err(room)?;
    for binding in &program.bindings {
        let set = usize::try_from(binding.set).map_err(|_| Error::Malformed)?;
        let first = stage
            .first_descriptor(set, binding.number)
            .ok_or(Error::Malformed)?;
        slots.push((set, first));
    }

    let mut held = Held::new(context)?;
    held.pay(upkeep);
    let length = |bytes: u64| usize::try_from(bytes).map_err(|_| Error::TooLarge);
    held.keep(
        platform
            .carve(&own.domain, length(parts.read)?, DmaAccess::Read)
            .map_err(error)?,
    );
    if parts.work != 0 {
        held.keep_beside(
            platform
                .carve(&own.domain, length(parts.work)?, DmaAccess::ReadWrite)
                .map_err(error)?,
        );
    }
    let broken = Error::Lost(Loss::Fault);
    let code = held.carve().ok_or(broken)?;
    let discard = arena_address(own.arena.address(), DISCARD_OFFSET).map_err(|_| broken)?;
    let fixed = Fixed::of(&program, &parts, push_bytes, (code, held.beside()), discard)?;
    let stream_at = length(parts.stream)?;
    let stream = program
        .uniforms
        .iter()
        .enumerate()
        .map(|(i, &uniform)| (stream_at + 4 * i, uniform));
    for (at, uniform) in stream.clone() {
        match Supplier::of(uniform) {
            Supplier::Pipeline => {}
            Supplier::Dispatch(patch) => patches.push((at, patch)),
            Supplier::Job(axis) => bases.push((at, axis)),
        }
    }
    let written = stream.map(|(at, uniform)| (at, fixed.word(uniform)));
    code.write_words(instruction_words(&program.code).chain(written))
        .map_err(|_| broken)?;
    Ok(V3dCompute {
        program: program_config(code.address(), program.threads, program.single_segment),
        stream: code
            .address()
            .checked_add(u32::try_from(parts.stream).map_err(|_| broken)?)
            .ok_or(broken)?,
        push: parts.push.map(length).transpose()?,
        held,
        patches,
        bases,
        slots,
        packing,
        workgroup_slots,
    })
}

/// `stage`'s entry point compiled by a worker of its own, which the program
/// is admitted from only once it keeps to `stage`'s layout's buffer bindings
/// and `push_bytes` of push constants.
fn compile<P: Platform>(
    platform: &P,
    stage: PipelineStage<'_>,
    push_bytes: u32,
) -> Result<Program, Error> {
    let bindings = buffer_bindings(stage)?;
    let layout = Layout {
        bindings: &bindings,
        max_workgroup_bytes: MAX_WORKGROUP_BYTES,
        max_scratch_bytes: MAX_SCRATCH_BYTES,
        push_bytes,
    };
    let request = Request {
        module: stage.module(),
        entry: stage.entry_point(),
        values: stage.values(),
        workgroup: stage.workgroup(),
    };
    service::compile(&mut platform.compile_sandbox(), &request, &layout).map_err(failure)
}

/// The buffer bindings of `stage`'s layout, set by set: the only bindings a
/// program reaches, so one naming any other is refused admission.
fn buffer_bindings(stage: PipelineStage<'_>) -> Result<Vec<Binding>, Error> {
    let mut bindings = Vec::new();
    for (set, layout) in stage.sets().enumerate() {
        let set = u32::try_from(set).map_err(|_| Error::TooLarge)?;
        for binding in layout {
            if matches!(
                binding.kind,
                DescriptorType::UniformBuffer | DescriptorType::StorageBuffer
            ) {
                bindings.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
                bindings.push(Binding {
                    set,
                    number: binding.binding,
                    count: binding.count,
                });
            }
        }
    }
    Ok(bindings)
}

/// Each of `code`'s instructions as memory holds it, two little-endian
/// words, by byte offset.
fn instruction_words(code: &[u64]) -> impl Iterator<Item = (usize, u32)> + '_ {
    code.iter().enumerate().flat_map(|(i, instruction)| {
        let [b0, b1, b2, b3, b4, b5, b6, b7] = instruction.to_le_bytes();
        [
            (8 * i, u32::from_le_bytes([b0, b1, b2, b3])),
            (8 * i + 4, u32::from_le_bytes([b4, b5, b6, b7])),
        ]
    })
}

/// What `lib/gpu` is told of a compile that answered no program.
fn failure(failure: CompileFailure) -> Error {
    match failure {
        CompileFailure::Refused(Refusal::OutOfMemory) | CompileFailure::NoMemory => {
            Error::OutOfMemory
        }
        CompileFailure::Sandbox(sandbox) if sandbox.out_of_memory() => Error::OutOfMemory,
        // Past a bound, or so long compiling its worker ran out of time.
        CompileFailure::Refused(Refusal::Budget)
        | CompileFailure::TooLarge
        | CompileFailure::Sandbox(
            SandboxError::RequestTooLarge
            | SandboxError::WorkerFailed(WorkerEnd::OverBound | WorkerEnd::Killed),
        ) => Error::TooLarge,
        CompileFailure::Refused(Refusal::Malformed) => Error::Malformed,
        CompileFailure::EntryPoint => Error::EntryPoint,
        CompileFailure::Refused(Refusal::Unsupported(_))
        | CompileFailure::Sandbox(_)
        | CompileFailure::RequestRefused
        | CompileFailure::ReplyMalformed
        | CompileFailure::Unadmitted(_) => Error::Unsupported,
    }
}

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod tests;
