//! A compute pipeline (`plans/GPU.md` GP9.6): its entry point compiled by a
//! worker of its own and admitted here for its layout, the program, its
//! uniform stream and its push constants' copy carved where the GPU only
//! reads, its workgroup memory and scratch where it writes, and the entries
//! of the stream each dispatch, and each job of one, writes before it runs.
//! What a render pipeline makes of its stages alike — their compiling, and
//! what a run's descriptors and push constants give a program — is here too.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;

use tairix_abi::driver::DmaAccess;
use tairix_abi::memory::PAGE_SIZE;
use tairix_gpu::{Error, Keep, Loss, PipelineStage, SetResource, Sets};
use tairix_log::Sink;
use tairix_sandbox::{Launcher, ParserSandbox, SandboxError, WorkerEnd};

use crate::admit::Layout;
use crate::backend::{Held, V3d, V3dContext};
use crate::compile::{stored_words, Refusal};
use crate::csd::{count_config, Packing, Slab};
use crate::image::ViewWords;
use crate::info::LINE_BYTES;
use crate::platform::{Carve, Platform};
use crate::program::{
    Axis, Binding, Program, ProgramWord, Record, RecordKind, Setting, Threads, Uniform,
    MAX_SCRATCH_BYTES, MAX_WORKGROUP_BYTES, PREFETCH_BYTES, RECORD_BYTES, STREAM_PREFETCH_BYTES,
    THREAD_SLOTS,
};
use crate::service::{self, CompileFailure, Request};
use crate::texture::{sampler_word, texture_word, StateWords, ACCESS_BLOCK_BYTES, STATE_WORDS};
use crate::transfer::{arena_address, DISCARD_OFFSET};

/// A compute pipeline: its program, uniform stream and push constants' copy
/// in memory the GPU only reads, its workgroup memory and scratch in memory
/// of their own, and where in the stream each dispatch's values go.
pub struct V3dCompute<P: Platform> {
    /// Its code — the program, then its uniform stream, then the push
    /// constants' copy — and beside it workgroup memory, then scratch: none
    /// where it takes neither.
    held: Held<P>,
    laid: Laid,
    slots: Slots,
}

impl<P: Platform> fmt::Debug for V3dCompute<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("V3dCompute")
            .field("code", &self.held.carve().map(Carve::address))
            .field("packing", &self.laid.packing)
            .finish_non_exhaustive()
    }
}

impl<P: Platform> V3dCompute<P> {
    fn code(&self) -> Result<&P::Carve, Loss> {
        self.held.carve().ok_or(Loss::Fault)
    }

    /// The most workgroups one job of at most `limit` batches holds.
    pub(crate) fn most(&self, limit: u64) -> u64 {
        self.laid.most(limit)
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
        let bound = Bound {
            sets,
            slots: &self.slots,
        };
        self.laid.supply(self.code()?, &bound, push, counts)
    }

    /// The configuration of the job running `slab` of a dispatch.
    pub(crate) fn job(&self, slab: &Slab) -> Result<[u32; 7], Loss> {
        self.laid.job(self.code()?, slab)
    }
}

/// What a dispatch's descriptors give the program it runs, by the binding
/// and element the program names.
pub(crate) trait Descriptors {
    /// The device address and range of the memory a descriptor reaches: a
    /// buffer's range, or an image's or texel buffer's whole.
    fn memory(&self, binding: u32, element: u32) -> Option<(u32, u32)>;

    /// The words of a view or texel buffer descriptor.
    fn view(&self, binding: u32, element: u32) -> Option<ViewWords>;

    /// The state of `kind` a descriptor holds.
    fn state(&self, kind: RecordKind, binding: u32, element: u32) -> Option<StateWords>;

    /// Whether a sampler descriptor's coordinates count texels.
    fn unnormalized(&self, binding: u32, element: u32) -> Option<bool>;
}

/// Where a program's bindings lie in the sets bound for it: each one's set,
/// and the first of its descriptors there.
pub(crate) type Slots = Vec<(usize, usize)>;

/// What a dispatch or draw binds, as its program's bindings find it.
pub(crate) struct Bound<'s, P: Platform> {
    pub(crate) sets: Sets<'s, V3d<P>>,
    pub(crate) slots: &'s [(usize, usize)],
}

impl<'s, P: Platform> Bound<'s, P> {
    fn resource(&self, binding: u32, element: u32) -> Option<SetResource<'s, V3d<P>>> {
        let &(set, first) = self.slots.get(binding as usize)?;
        self.sets
            .resource(set, first.checked_add(element as usize)?)
    }
}

impl<P: Platform> Descriptors for Bound<'_, P> {
    fn memory(&self, binding: u32, element: u32) -> Option<(u32, u32)> {
        match self.resource(binding, element)? {
            SetResource::Buffer {
                memory,
                offset,
                size,
            } => Some((memory.address(offset).ok()?, u32::try_from(size).ok()?)),
            resource => view_words(&resource).map(|words| (words.address, words.range)),
        }
    }

    fn view(&self, binding: u32, element: u32) -> Option<ViewWords> {
        view_words(&self.resource(binding, element)?)
    }

    fn state(&self, kind: RecordKind, binding: u32, element: u32) -> Option<StateWords> {
        record_state(kind, &self.resource(binding, element)?)
    }

    fn unnormalized(&self, binding: u32, element: u32) -> Option<bool> {
        sampler_unnormalized(&self.resource(binding, element)?)
    }
}

/// A compiled program laid out from a place in a carve: where its code,
/// stream, push constants' copy and records lie, and the entries of the
/// stream each dispatch, and each job of one, writes. It holds no address,
/// so one layout serves the carve of any context.
pub(crate) struct Laid {
    parts: Parts,
    /// The stream's entries each dispatch supplies, by offset into the
    /// carve.
    patches: Vec<(usize, Uniform)>,
    /// The stream's entries each job of a dispatch supplies, its first
    /// workgroup's id along an axis, by offset into the carve.
    bases: Vec<(usize, Axis)>,
    /// The state records the program's lookups read, each [`RECORD_BYTES`]
    /// on from the first.
    records: Vec<Record>,
    packing: Packing,
    /// Its workgroup memory's slots, none where it takes none.
    workgroup_slots: Option<u32>,
    threads: Threads,
    single_segment: bool,
    push_bytes: u32,
}

impl Laid {
    /// `program` laid from byte `at` of a carve, given `push_bytes` of push
    /// constants by each dispatch, on a GPU of `qpus`.
    pub(crate) fn new(
        program: &Program,
        at: u64,
        push_bytes: u32,
        qpus: u32,
    ) -> Result<Self, Error> {
        let form = program.compute().ok_or(Error::Malformed)?;
        let packing = form.packing().ok_or(Error::Malformed)?;
        let workgroup_slots = packing.slots(form.workgroup_bytes);
        let workgroups = u64::from(workgroup_slots.unwrap_or(0)) * u64::from(form.workgroup_bytes);
        let parts = Parts::of(program, workgroups, push_bytes, qpus).shifted(at);
        let supplied = |by: fn(Supplier) -> bool| {
            program
                .uniforms
                .iter()
                .filter(|&&uniform| by(Supplier::of(uniform)))
                .count()
        };
        let room = |_| Error::OutOfMemory;
        let mut patches = Vec::new();
        patches
            .try_reserve_exact(supplied(|by| by == Supplier::Dispatch))
            .map_err(room)?;
        let mut bases = Vec::new();
        bases
            .try_reserve_exact(supplied(|by| matches!(by, Supplier::Job(_))))
            .map_err(room)?;
        let mut records = Vec::new();
        records
            .try_reserve_exact(program.records.len())
            .map_err(room)?;
        records.extend_from_slice(&program.records);
        let stream_at = usize::try_from(parts.stream).map_err(|_| Error::TooLarge)?;
        for (i, &uniform) in program.uniforms.iter().enumerate() {
            let at = stream_at + 4 * i;
            match Supplier::of(uniform) {
                Supplier::Pipeline => {}
                Supplier::Dispatch => patches.push((at, uniform)),
                Supplier::Job(axis) => bases.push((at, axis)),
                Supplier::Draw => return Err(Error::Malformed),
            }
        }
        Ok(Self {
            parts,
            patches,
            bases,
            records,
            packing,
            workgroup_slots,
            threads: program.threads,
            single_segment: program.single_segment,
            push_bytes,
        })
    }

    /// The host bytes it holds past its own size.
    pub(crate) const fn held_bytes(&self) -> usize {
        self.patches.capacity() * size_of::<(usize, Uniform)>()
            + self.bases.capacity() * size_of::<(usize, Axis)>()
            + self.records.capacity() * size_of::<Record>()
    }

    /// The bytes from the carve's start its memory the GPU only reads ends
    /// at, and the bytes its memory the GPU writes takes.
    pub(crate) const fn extent(&self) -> (u64, u64) {
        (self.parts.read, self.parts.work)
    }

    /// Write `program`, which it lays out, into `code`, and the stream's
    /// entries the pipeline writes: its parts the GPU writes in `work`, its
    /// context's discard line at `discard`.
    pub(crate) fn write<C: Carve>(
        &self,
        program: &Program,
        (code, work): (&C, Option<&C>),
        discard: u32,
    ) -> Result<(), Error> {
        let broken = Error::Lost(Loss::Fault);
        let fixed = Fixed::of(program, &self.parts, self.push_bytes, (code, work), discard)?;
        let start = usize::try_from(self.parts.code).map_err(|_| broken)?;
        let stream_at = usize::try_from(self.parts.stream).map_err(|_| broken)?;
        let instructions =
            instruction_words(&program.code).map(move |(at, word)| (start + at, word));
        let stream = program
            .uniforms
            .iter()
            .enumerate()
            .map(|(i, &uniform)| (stream_at + 4 * i, fixed.word(uniform)));
        code.write_words(instructions.chain(stream))
            .map_err(|_| broken)
    }

    /// The most workgroups one job of at most `limit` batches holds.
    pub(crate) fn most(&self, limit: u64) -> u64 {
        self.packing.most(limit, self.workgroup_slots)
    }

    /// Write what a dispatch of `counts` workgroups with `descriptors`
    /// bound supplies into the stream in `code`, and `push` into the copy
    /// the program reads whole. An entry `descriptors` or `push` cannot
    /// resolve loses the context, the dispatch running no job.
    pub(crate) fn supply<C: Carve>(
        &self,
        code: &C,
        descriptors: &impl Descriptors,
        push: &[u32],
        counts: [u32; 3],
    ) -> Result<(), Loss> {
        let (mut unresolved, mut stateless) = (false, false);
        let narrow = |offset: u64| usize::try_from(offset).map_err(|_| Loss::Fault);
        let copy = self.parts.push.map(narrow).transpose()?;
        let first = narrow(self.parts.records)?;
        let at = |offset: u64| {
            let offset = u32::try_from(offset).ok();
            offset
                .and_then(|offset| code.address().checked_add(offset))
                .ok_or(Loss::Fault)
        };
        let records = at(self.parts.records)?;
        let zeros = at(self.parts.zeros)?;
        let patched = self.patches.iter().map(|&(at, uniform)| {
            let word = match uniform {
                Uniform::Workgroups(axis) => counts.get(axis as usize).copied(),
                uniform => {
                    let beside = ((&*self.records, records), zeros);
                    given(uniform, descriptors, push, beside)
                }
            };
            unresolved |= word.is_none();
            (at, word.unwrap_or(0))
        });
        let copied = copy.into_iter().flat_map(|copy| {
            push.iter()
                .enumerate()
                .map(move |(i, &word)| (copy + 4 * i, word))
        });
        let states = self.records.iter().enumerate().flat_map(|(k, record)| {
            let state = descriptors.state(record.kind, record.binding, record.element);
            stateless |= state.is_none();
            let at = first + k * RECORD_BYTES as usize;
            let words = state.unwrap_or([0; STATE_WORDS]).into_iter().enumerate();
            words.map(move |(i, word)| (at + 4 * i, word))
        });
        code.write_words(patched.chain(copied).chain(states))
            .map_err(|_| Loss::Fault)?;
        if unresolved || stateless {
            Err(Loss::Fault)
        } else {
            Ok(())
        }
    }

    /// The configuration of the job running `slab` of a dispatch, the carve
    /// at `code`, its first workgroup's ids written into the stream where the
    /// program reads them.
    pub(crate) fn job<C: Carve>(&self, code: &C, slab: &Slab) -> Result<[u32; 7], Loss> {
        if !self.bases.is_empty() {
            code.write_words(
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
        let at = |offset: u64| {
            u32::try_from(offset)
                .ok()
                .and_then(|offset| code.address().checked_add(offset))
                .ok_or(Loss::Fault)
        };
        let program = ProgramWord {
            code: at(self.parts.code)?,
            threads: self.threads,
            single_segment: self.single_segment,
        }
        .bits()
        .ok_or(Loss::Fault)?;
        Ok([
            count_config(x),
            count_config(y),
            count_config(z),
            self.packing.config(),
            batches,
            program,
            at(self.parts.stream)?,
        ])
    }
}

/// The words a view or texel buffer `resource` gives a program; `None` for
/// a descriptor of neither.
fn view_words<P: Platform>(resource: &SetResource<'_, V3d<P>>) -> Option<ViewWords> {
    match *resource {
        SetResource::Image(view) | SetResource::ImageSampler(view, _) => Some(view.words),
        SetResource::TexelBuffer(texels) => Some(texels.words),
        SetResource::Buffer { .. } | SetResource::Sampler(_) => None,
    }
}

/// Whether `resource`'s sampler's coordinates count texels; `None` for a
/// descriptor of no sampler.
fn sampler_unnormalized<P: Platform>(resource: &SetResource<'_, V3d<P>>) -> Option<bool> {
    let (SetResource::Sampler(sampler) | SetResource::ImageSampler(_, sampler)) = *resource else {
        return None;
    };
    Some(sampler.unnormalized)
}

/// The state of `kind` `resource` packs; `None` for a descriptor holding no
/// state of the kind.
fn record_state<P: Platform>(
    kind: RecordKind,
    resource: &SetResource<'_, V3d<P>>,
) -> Option<StateWords> {
    match (kind, resource) {
        (RecordKind::Sampled, SetResource::Image(view) | SetResource::ImageSampler(view, _)) => {
            Some(view.sampled)
        }
        (RecordKind::Texels, SetResource::Image(view) | SetResource::ImageSampler(view, _)) => {
            Some(view.texels)
        }
        (RecordKind::Compared, SetResource::Image(view) | SetResource::ImageSampler(view, _)) => {
            view.compared
        }
        (RecordKind::Texels, SetResource::TexelBuffer(texels)) => Some(texels.state),
        (
            RecordKind::Sampler,
            SetResource::Sampler(sampler) | SetResource::ImageSampler(_, sampler),
        ) => Some(sampler.state),
        _ => None,
    }
}

/// The word a run's `push` constants or `descriptors` give `uniform`, the
/// state records its program names lying in turn from device address `at` and
/// sixteen bytes of zeros at `zeros`: `None` for one neither gives, or that they
/// lack.
pub(crate) fn given(
    uniform: Uniform,
    descriptors: &impl Descriptors,
    push: &[u32],
    ((records, at), zeros): ((&[Record], u32), u32),
) -> Option<u32> {
    match uniform {
        Uniform::Push(byte) => push.get(byte as usize / 4).copied(),
        Uniform::Address { binding, element } => descriptors
            .memory(binding, element)
            .map(|(address, _)| address),
        Uniform::Range { binding, element } => {
            descriptors.memory(binding, element).map(|(_, range)| range)
        }
        Uniform::Within {
            binding,
            element,
            byte,
            bytes,
        } => descriptors
            .memory(binding, element)
            .map(|(address, range)| {
                let end = byte.checked_add(bytes);
                let within = end.filter(|&end| end <= range);
                within.map_or(zeros, |_| address.wrapping_add(byte))
            }),
        Uniform::Sampler {
            record,
            halves,
            quads,
        } => {
            let named = records.get(record as usize)?;
            let unnormalized = descriptors.unnormalized(named.binding, named.element)?;
            Some(sampler_word(
                record_address(at, record)?,
                halves,
                unnormalized,
                quads,
            ))
        }
        Uniform::View {
            binding,
            element,
            field,
        } => descriptors
            .view(binding, element)
            .map(|words| words.get(field)),
        _ => None,
    }
}

/// Who writes an entry of the uniform stream.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Supplier {
    /// The pipeline, as it is made.
    Pipeline,
    /// Each dispatch.
    Dispatch,
    /// Each job of a dispatch: its first workgroup's id along the axis.
    Job(Axis),
    /// Each draw, which a dispatch makes none of.
    Draw,
}

/// The device address of state record `record` of those from `at` on.
pub(crate) fn record_address(at: u32, record: u32) -> Option<u32> {
    at.checked_add(record.checked_mul(RECORD_BYTES)?)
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
            | Uniform::Discard
            | Uniform::Texture { .. } => Self::Pipeline,
            Uniform::Push(_)
            | Uniform::Sampler { .. }
            | Uniform::View { .. }
            | Uniform::Address { .. }
            | Uniform::Range { .. }
            | Uniform::Within { .. }
            | Uniform::Workgroups(_) => Self::Dispatch,
            Uniform::WorkgroupBase(axis) => Self::Job(axis),
            Uniform::VertexBase
            | Uniform::InstanceBase
            | Uniform::Attribute(_)
            | Uniform::AttributeLast(_)
            | Uniform::Zeros
            | Uniform::BoundOnBlocks
            | Uniform::Viewport(_)
            | Uniform::BlendConstant { .. } => Self::Draw,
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
    /// The device address of its first state record.
    records: u32,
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
        let workgroup_bytes = program.compute().map_or(0, |form| form.workgroup_bytes);
        Ok(Self {
            push: part(Some(code), parts.push)?,
            push_bytes,
            workgroup_memory: part(work, taken(workgroup_bytes, 0))?,
            scratch: part(work, taken(program.scratch_bytes, parts.scratch))?,
            scratch_stride: program.scratch_bytes,
            discard,
            records: part(Some(code), Some(parts.records))?,
        })
    }

    /// What the pipeline writes for `uniform`: its value, or nought where
    /// each dispatch, job or draw writes it.
    fn word(&self, uniform: Uniform) -> u32 {
        match uniform {
            Uniform::Texture { record, words } => record_address(self.records, record)
                .map_or(0, |address| texture_word(address, words)),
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
            | Uniform::Within { .. }
            | Uniform::Workgroups(_)
            | Uniform::WorkgroupBase(_)
            | Uniform::Sampler { .. }
            | Uniform::View { .. }
            | Uniform::VertexBase
            | Uniform::InstanceBase
            | Uniform::Attribute(_)
            | Uniform::AttributeLast(_)
            | Uniform::Zeros
            | Uniform::BoundOnBlocks
            | Uniform::Viewport(_)
            | Uniform::BlendConstant { .. } => 0,
        }
    }
}

/// Where each part of a pipeline's memory lies, in bytes from its carve's
/// start, each part on a line of its own.
#[derive(Copy, Clone, Debug)]
struct Parts {
    /// The program.
    code: u64,
    /// The uniform stream, past the program and what the QPU fetches ahead.
    stream: u64,
    /// The push constants' copy, past the stream and what the QPU fetches
    /// ahead, where the program reads it.
    push: Option<u64>,
    /// The state records, past the copy, on a line of their own.
    records: u64,
    /// Sixteen bytes of zeros, past the records, where the program may read them.
    zeros: u64,
    /// The memory the GPU only reads, whole.
    read: u64,
    /// Scratch, past every workgroup memory slot.
    scratch: u64,
    /// The memory the GPU writes, whole.
    work: u64,
}

impl Parts {
    /// The parts of `program`, given `push_bytes` of push constants, its
    /// workgroup memory's slots `workgroups` bytes together, on a GPU of
    /// `qpus`.
    fn of(program: &Program, workgroups: u64, push_bytes: u32, qpus: u32) -> Self {
        let line = u64::from(LINE_BYTES);
        let code = program.code.len() as u64 * 8 + u64::from(PREFETCH_BYTES);
        let stream = code.next_multiple_of(line);
        let stream_end =
            stream + program.uniforms.len() as u64 * 4 + u64::from(STREAM_PREFETCH_BYTES);
        let push = program
            .uniforms
            .contains(&Uniform::PushAddress)
            .then(|| stream_end.next_multiple_of(line));
        let copy_end = push.map_or(stream_end, |push| push + u64::from(push_bytes));
        let records = copy_end.next_multiple_of(line);
        let records_end = records + program.records.len() as u64 * u64::from(RECORD_BYTES);
        let read = if program.records.is_empty() {
            copy_end
        } else {
            records_end
        };
        let checked = |uniform: &Uniform| matches!(uniform, Uniform::Within { .. });
        let zeros = read.next_multiple_of(u64::from(ACCESS_BLOCK_BYTES));
        let scratch = workgroups.next_multiple_of(line);
        // Each thread index of every QPU has a thread's scratch.
        let threads = u64::from(THREAD_SLOTS) * u64::from(qpus);
        let scratch_bytes = threads * u64::from(program.scratch_bytes);
        Self {
            code: 0,
            stream,
            push,
            records,
            zeros,
            read: if program.uniforms.iter().any(checked) {
                zeros + u64::from(ACCESS_BLOCK_BYTES)
            } else {
                read
            },
            scratch,
            work: if scratch_bytes == 0 {
                workgroups
            } else {
                scratch + scratch_bytes
            },
        }
    }

    /// The same parts of memory the GPU only reads, laid from byte `at` of
    /// it, a line's start.
    const fn shifted(self, at: u64) -> Self {
        Self {
            code: self.code + at,
            stream: self.stream + at,
            push: match self.push {
                Some(push) => Some(push + at),
                None => None,
            },
            records: self.records + at,
            zeros: self.zeros + at,
            read: self.read + at,
            ..self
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
    let setting = Setting::Compute(stage.workgroup());
    let program = compile(&mut platform.compile_sandbox(), stage, &setting)?;
    let laid = Laid::new(&program, 0, push_bytes, backend.core.qpus)?;
    let slots = slots(&program, stage)?;
    let (read, work) = laid.extent();
    let host = laid.held_bytes() + slots.capacity() * size_of::<(usize, usize)>();
    let page = PAGE_SIZE as u64;
    let upkeep =
        keep.charge(read.next_multiple_of(page) + work.next_multiple_of(page) + host as u64)?;
    let mut held = Held::new(context)?;
    held.pay(upkeep);
    let length = |bytes: u64| usize::try_from(bytes).map_err(|_| Error::TooLarge);
    held.keep(own.carve(platform, length(read)?, DmaAccess::Read)?);
    if work != 0 {
        held.keep_beside(own.carve(platform, length(work)?, DmaAccess::ReadWrite)?);
    }
    let broken = Error::Lost(Loss::Fault);
    let code = held.carve().ok_or(broken)?;
    let discard = arena_address(own.arena.address(), DISCARD_OFFSET).map_err(|_| broken)?;
    laid.write(&program, (code, held.beside()), discard)?;
    Ok(V3dCompute { held, laid, slots })
}

/// `stage`'s entry point compiled for `setting` by `sandbox`'s worker, which
/// the program is admitted from only once it keeps to `stage`'s layout's
/// bindings and push constants.
pub(crate) fn compile<L: Launcher, S: Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    stage: PipelineStage<'_>,
    setting: &Setting,
) -> Result<Program, Error> {
    let (bindings, stores) = bindings(stage)?;
    let layout = Layout {
        bindings: &bindings,
        stores: &stores,
        max_workgroup_bytes: MAX_WORKGROUP_BYTES,
        max_scratch_bytes: MAX_SCRATCH_BYTES,
        push_bytes: stage.push_constants().bytes,
    };
    let request = Request {
        module: stage.module(),
        entry: stage.entry_point(),
        values: stage.values(),
        setting,
    };
    service::compile(sandbox, &request, &layout).map_err(failure)
}

/// Where each of `program`'s bindings, one compiled from `stage`, lies in the
/// sets `stage`'s layout names.
pub(crate) fn slots(program: &Program, stage: PipelineStage<'_>) -> Result<Slots, Error> {
    let mut slots = Vec::new();
    slots
        .try_reserve_exact(program.bindings.len())
        .map_err(|_| Error::OutOfMemory)?;
    for binding in &program.bindings {
        let set = usize::try_from(binding.set).map_err(|_| Error::Malformed)?;
        let first = stage
            .first_descriptor(set, binding.number)
            .ok_or(Error::Malformed)?;
        slots.push((set, first));
    }
    Ok(slots)
}

/// The bindings of `stage`'s layout, set by set: the only bindings a program
/// reaches, so one naming any other is refused admission. A descriptor a
/// dispatch binds of a kind the program reads no word of loses the context
/// at the dispatch, which runs no job. And the words a texel written through
/// each takes.
fn bindings(stage: PipelineStage<'_>) -> Result<(Vec<Binding>, Vec<u8>), Error> {
    let (mut bindings, mut stores) = (Vec::new(), Vec::new());
    for (set, layout) in stage.sets().enumerate() {
        let set = u32::try_from(set).map_err(|_| Error::TooLarge)?;
        for binding in layout {
            bindings.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            bindings.push(Binding {
                set,
                number: binding.binding,
                count: binding.count,
            });
            stores.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
            stores.push(stored_words(binding.kind.kind()));
        }
    }
    Ok((bindings, stores))
}

/// Each of `code`'s instructions as memory holds it, two little-endian
/// words, by byte offset.
pub(crate) fn instruction_words(code: &[u64]) -> impl Iterator<Item = (usize, u32)> + '_ {
    code.iter().enumerate().flat_map(|(i, instruction)| {
        let [b0, b1, b2, b3, b4, b5, b6, b7] = instruction.to_le_bytes();
        [
            (8 * i, u32::from_le_bytes([b0, b1, b2, b3])),
            (8 * i + 4, u32::from_le_bytes([b4, b5, b6, b7])),
        ]
    })
}

/// What `lib/gpu` is told of a compile that answered no program.
pub(crate) fn failure(failure: CompileFailure) -> Error {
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
