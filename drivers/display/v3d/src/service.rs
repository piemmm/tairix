//! The compile sandbox (`plans/GPU.md` GP9.3, decision 7): an entry point
//! compiled to QPU code by a sandbox worker, the driver's own binary in a
//! worker role, and the caller-side [`compile()`] believing the program it
//! answers only once [`admit()`] has passed it for its pipeline.
//!
//! The request carries the module's bytes as this side admitted them, and
//! the worker decodes, validates, specializes, lowers and compiles them
//! itself, so nothing past the validator reads a client's module in the
//! driver. A reply answering a program of another workgroup, one admission
//! refuses, or one its grammar does not hold is a worker broken or
//! subverted, and is contained as a crash is.

use alloc::vec;
use alloc::vec::Vec;

use tairix_log::Sink;
use tairix_sandbox::wire::{Reader, WireError, Writer};
use tairix_sandbox::{
    Launcher, ParserSandbox, SandboxError, Service, Unbelieved, WorkerMemory, MAX_FRAME,
};
use tairix_spirv::{
    Admitted, Fault as DecodeFault, Module, Rule, SpecError, SpecValue, Stage, MAX_BINDINGS,
};

use crate::admit::{self, admit, Layout};
use crate::compile::{self, Refusal, Unsupported};
use crate::program::{
    Axis, Binding, Program, Record, RecordKind, Threads, Uniform, UtileStep, ViewField,
    MAX_INSTRUCTIONS, MAX_RECORDS, MAX_UNIFORMS,
};

/// The service's name, as the driver's binary in a worker role is told which
/// it serves.
pub const SERVICE: &[u8] = b"v3d-compile";

/// What a compile worker may map: a compile's working set follows its
/// module, not its frames.
pub const WORKER_MEMORY: WorkerMemory = WorkerMemory::Documents;

const OP_COMPILE: u8 = 1;

const REPLY_PROGRAM: u8 = 1;
const REPLY_REFUSED: u8 = 2;
const REPLY_MALFORMED: u8 = 3;

const REFUSED_MALFORMED: u8 = 1;
const REFUSED_BUDGET: u8 = 2;
const REFUSED_MEMORY: u8 = 3;
const REFUSED_IMAGE: u8 = 4;
const REFUSED_GROUP: u8 = 5;
const REFUSED_HALF: u8 = 6;
const REFUSED_WIDE: u8 = 7;
const REFUSED_FRAGMENT: u8 = 8;

const UNIFORM_CONSTANT: u8 = 0;
const UNIFORM_PUSH: u8 = 1;
const UNIFORM_PUSH_ADDRESS: u8 = 2;
const UNIFORM_PUSH_RANGE: u8 = 3;
const UNIFORM_ADDRESS: u8 = 4;
const UNIFORM_RANGE: u8 = 5;
const UNIFORM_GROUPS_X: u8 = 6;
const UNIFORM_GROUPS_Y: u8 = 7;
const UNIFORM_GROUPS_Z: u8 = 8;
const UNIFORM_WORKGROUP_MEMORY: u8 = 9;
const UNIFORM_SCRATCH: u8 = 10;
const UNIFORM_SCRATCH_STRIDE: u8 = 11;
const UNIFORM_DISCARD: u8 = 12;
const UNIFORM_BASE_X: u8 = 13;
const UNIFORM_BASE_Y: u8 = 14;
const UNIFORM_BASE_Z: u8 = 15;
const UNIFORM_TEXTURE: u8 = 16;
const UNIFORM_SAMPLER: u8 = 17;
const UNIFORM_VIEW: u8 = 18;

const RECORD_SAMPLED: u8 = 0;
const RECORD_TEXELS: u8 = 1;
const RECORD_SAMPLER: u8 = 2;
const RECORD_COMPARED: u8 = 3;

// Every field has a code.
const _: () = assert!(
    VIEW_FIELDS.len()
        == core::mem::variant_count::<ViewField>() - 1 + core::mem::variant_count::<UtileStep>()
);

/// Each [`ViewField`] by its code in a reply.
const VIEW_FIELDS: [ViewField; 19] = [
    ViewField::Width,
    ViewField::Height,
    ViewField::Depth,
    ViewField::Layers,
    ViewField::Levels,
    ViewField::Samples,
    ViewField::Alpha,
    ViewField::Base,
    ViewField::LayerBytes,
    ViewField::SliceBytes,
    ViewField::Utile(UtileStep::Right),
    ViewField::Utile(UtileStep::Down),
    ViewField::Utile(UtileStep::Block),
    ViewField::Utile(UtileStep::Column),
    ViewField::Utile(UtileStep::Row),
    ViewField::Utile(UtileStep::Swizzle),
    ViewField::ReferenceScale,
    ViewField::ReferenceFloor,
    ViewField::ReferenceCeiling,
];

/// A request's fixed fields: its operation, the entry point and the two
/// counts.
const REQUEST_FIXED_BYTES: usize = 1 + 4 + 4 + 4;

/// A specialization value in a request: its id and its bits.
const VALUE_BYTES: usize = 4 + 8;

/// A reply's fixed fields: its kind, the threads, the segment, the
/// workgroup's size, its memory, the scratch and the four counts.
const REPLY_FIXED_BYTES: usize = 1 + 4 + 1 + 3 * 4 + 4 + 4 + 4 * 4;

/// A binding in a reply: its set, number and descriptors.
const BINDING_BYTES: usize = 3 * 4;

/// An instruction in a reply.
const WORD_BYTES: usize = 8;

/// The most a uniform entry takes in a reply: its kind, two words and a
/// field.
const MAX_ENTRY_BYTES: usize = 1 + 2 * 4 + 1;

/// A record in a reply: its binding, descriptor and kind.
const RECORD_ENTRY_BYTES: usize = 2 * 4 + 1;

// Every program within the compiler's bounds is answered in one frame.
const _: () = assert!(
    REPLY_FIXED_BYTES
        + MAX_BINDINGS * BINDING_BYTES
        + MAX_INSTRUCTIONS * WORD_BYTES
        + MAX_UNIFORMS * MAX_ENTRY_BYTES
        + MAX_RECORDS * RECORD_ENTRY_BYTES
        <= MAX_FRAME
);

/// What a compile is asked for: an entry point of a module this side
/// admitted, the values its specialization constants take, and the
/// workgroup they give it.
#[derive(Copy, Clone, Debug)]
pub struct Request<'a> {
    /// The module, admitted here.
    pub module: &'a Admitted,
    /// The name of its compute entry point.
    pub entry: &'a str,
    /// The values its specialization constants take, by `SpecId`.
    pub values: &'a [SpecValue],
    /// The size of workgroup `values` give the entry point.
    pub workgroup: [u32; 3],
}

/// Why [`compile()`] answered no program.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CompileFailure {
    /// The compiler refused the entry point.
    Refused(Refusal),
    /// No compute entry point of the module has the name: refused here,
    /// unsent.
    EntryPoint,
    /// The module and its specialization are past what a request carries:
    /// refused here, unsent.
    TooLarge,
    /// The sandbox failed: the worker crashed, could not be started, or did
    /// not answer in time.
    Sandbox(SandboxError),
    /// The worker called the request malformed.
    RequestRefused,
    /// The reply broke its grammar, or answered a program of another
    /// workgroup's size.
    ReplyMalformed,
    /// The reply answered a program admission refuses.
    Unadmitted(admit::Refusal),
    /// There was no memory here for the request or the answer.
    NoMemory,
}

impl Unbelieved for CompileFailure {
    fn unbelieved(&self) -> bool {
        // This side admitted the module it sent, so a worker calling the
        // request malformed cannot be believed either.
        matches!(
            self,
            Self::RequestRefused | Self::ReplyMalformed | Self::Unadmitted(_)
        )
    }
}

/// The service the sandboxed worker runs: decode the module, compile its
/// entry point, and answer the program or the refusal. Total: every failure
/// is a typed reply.
#[derive(Debug, Default)]
pub struct CompileService;

impl Service for CompileService {
    fn handle(&mut self, request: &[u8]) -> Vec<u8> {
        match compiled(request) {
            Ok(program) => answer(&program),
            Err(Unanswered::Refused(refusal)) => refused(refusal),
            Err(Unanswered::Malformed) => vec![REPLY_MALFORMED],
        }
    }
}

/// Why the worker answered no program.
enum Unanswered {
    Refused(Refusal),
    Malformed,
}

impl From<WireError> for Unanswered {
    fn from(_: WireError) -> Self {
        Self::Malformed
    }
}

/// The program the request asks for, compiled.
fn compiled(request: &[u8]) -> Result<Program, Unanswered> {
    let memory = |_| Unanswered::Refused(Refusal::OutOfMemory);
    let mut r = Reader::new(request);
    if r.u8()? != OP_COMPILE {
        return Err(Unanswered::Malformed);
    }
    let entry = r.u32()? as usize;
    let count = r.u32()? as usize;
    if count > r.remaining() / VALUE_BYTES {
        return Err(Unanswered::Malformed);
    }
    let mut values = Vec::new();
    values.try_reserve_exact(count).map_err(memory)?;
    for _ in 0..count {
        values.push(SpecValue {
            id: r.u32()?,
            bits: r.u64()?,
        });
    }
    let bytes = r.bytes(MAX_FRAME)?;
    if !r.is_exhausted() {
        return Err(Unanswered::Malformed);
    }
    // This side's caller admitted these bytes: only memory is a reason the
    // worker's decode, validation or specialization may refuse them.
    let module = Module::decode(bytes).map_err(|e| match e.fault {
        DecodeFault::OutOfMemory => Unanswered::Refused(Refusal::OutOfMemory),
        _ => Unanswered::Malformed,
    })?;
    let admitted = Admitted::new(module).map_err(|refusal| match refusal.rule {
        Rule::OutOfMemory => Unanswered::Refused(Refusal::OutOfMemory),
        _ => Unanswered::Malformed,
    })?;
    let point = admitted
        .entry_points()
        .get(entry)
        .filter(|point| point.stage() == Stage::Compute)
        .ok_or(Unanswered::Malformed)?;
    let specialized = admitted.specialize(&values).map_err(|error| match error {
        SpecError::OutOfMemory => Unanswered::Refused(Refusal::OutOfMemory),
        SpecError::Budget => Unanswered::Refused(Refusal::Budget),
        _ => Unanswered::Malformed,
    })?;
    let size = specialized
        .workgroup_size(entry)
        .ok_or(Unanswered::Malformed)?;
    let shader = tairix_shaderir::lower(&admitted, point, &specialized, size, compile::lanes(size))
        .map_err(|fault| Unanswered::Refused(fault.into()))?;
    compile::compile(shader).map_err(Unanswered::Refused)
}

/// The reply refusing a compile for `refusal`.
fn refused(refusal: Refusal) -> Vec<u8> {
    let code = match refusal {
        Refusal::Malformed => REFUSED_MALFORMED,
        Refusal::Budget => REFUSED_BUDGET,
        Refusal::OutOfMemory => REFUSED_MEMORY,
        Refusal::Unsupported(Unsupported::Image) => REFUSED_IMAGE,
        Refusal::Unsupported(Unsupported::Group) => REFUSED_GROUP,
        Refusal::Unsupported(Unsupported::Half) => REFUSED_HALF,
        Refusal::Unsupported(Unsupported::Wide) => REFUSED_WIDE,
        Refusal::Unsupported(Unsupported::Fragment) => REFUSED_FRAGMENT,
    };
    vec![REPLY_REFUSED, code]
}

/// The refusal `code` names.
const fn refusal_of(code: u8) -> Option<Refusal> {
    Some(match code {
        REFUSED_MALFORMED => Refusal::Malformed,
        REFUSED_BUDGET => Refusal::Budget,
        REFUSED_MEMORY => Refusal::OutOfMemory,
        REFUSED_IMAGE => Refusal::Unsupported(Unsupported::Image),
        REFUSED_GROUP => Refusal::Unsupported(Unsupported::Group),
        REFUSED_HALF => Refusal::Unsupported(Unsupported::Half),
        REFUSED_WIDE => Refusal::Unsupported(Unsupported::Wide),
        REFUSED_FRAGMENT => Refusal::Unsupported(Unsupported::Fragment),
        _ => return None,
    })
}

/// The bytes `uniform` takes in a reply.
const fn entry_bytes(uniform: Uniform) -> usize {
    match uniform {
        Uniform::Constant(_) | Uniform::Push(_) | Uniform::Sampler { .. } => 1 + 4,
        Uniform::Texture { .. } => 1 + 4 + 1,
        Uniform::Address { .. } | Uniform::Range { .. } => 1 + 2 * 4,
        Uniform::View { .. } => MAX_ENTRY_BYTES,
        Uniform::PushAddress
        | Uniform::PushRange
        | Uniform::Workgroups(_)
        | Uniform::WorkgroupBase(_)
        | Uniform::WorkgroupMemory
        | Uniform::Scratch
        | Uniform::ScratchStride
        | Uniform::Discard => 1,
    }
}

/// The reply answering `program`, or refusing it past a frame.
fn answer(program: &Program) -> Vec<u8> {
    let entries = program.uniforms.iter().fold(0usize, |all, &uniform| {
        all.saturating_add(entry_bytes(uniform))
    });
    let len = [
        program.bindings.len().saturating_mul(BINDING_BYTES),
        program.code.len().saturating_mul(WORD_BYTES),
        entries,
        program.records.len().saturating_mul(RECORD_ENTRY_BYTES),
    ]
    .into_iter()
    .fold(REPLY_FIXED_BYTES, usize::saturating_add);
    let counts = (
        u32::try_from(program.bindings.len()),
        u32::try_from(program.code.len()),
        u32::try_from(program.uniforms.len()),
        u32::try_from(program.records.len()),
    );
    let (Ok(bindings), Ok(code), Ok(uniforms), Ok(records)) = counts else {
        return refused(Refusal::Budget);
    };
    if len > MAX_FRAME || program.records.len() > MAX_RECORDS {
        return refused(Refusal::Budget);
    }
    let Some(mut w) = Writer::try_with_capacity(len) else {
        return refused(Refusal::OutOfMemory);
    };
    w.u8(REPLY_PROGRAM);
    w.u32(program.threads.count());
    w.u8(u8::from(program.single_segment));
    for axis in program.workgroup_size {
        w.u32(axis);
    }
    w.u32(program.workgroup_bytes);
    w.u32(program.scratch_bytes);
    w.u32(bindings);
    for binding in &program.bindings {
        w.u32(binding.set);
        w.u32(binding.number);
        w.u32(binding.count);
    }
    w.u32(code);
    for &word in &program.code {
        w.u64(word);
    }
    w.u32(uniforms);
    for &uniform in &program.uniforms {
        put_uniform(&mut w, uniform);
    }
    w.u32(records);
    for record in &program.records {
        w.u32(record.binding);
        w.u32(record.element);
        w.u8(match record.kind {
            RecordKind::Sampled => RECORD_SAMPLED,
            RecordKind::Texels => RECORD_TEXELS,
            RecordKind::Sampler => RECORD_SAMPLER,
            RecordKind::Compared => RECORD_COMPARED,
        });
    }
    w.finish()
}

/// `field`'s code in a reply.
fn field_code(field: ViewField) -> u8 {
    VIEW_FIELDS
        .iter()
        .position(|&f| f == field)
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(u8::MAX)
}

fn put_uniform(w: &mut Writer, uniform: Uniform) {
    match uniform {
        Uniform::Texture { record, channels } => {
            w.u8(UNIFORM_TEXTURE);
            w.u32(record);
            w.u8(channels);
            return;
        }
        Uniform::View {
            binding,
            element,
            field,
        } => {
            w.u8(UNIFORM_VIEW);
            w.u32(binding);
            w.u32(element);
            w.u8(field_code(field));
            return;
        }
        _ => {}
    }
    let (kind, words) = match uniform {
        Uniform::Constant(word) => (UNIFORM_CONSTANT, [Some(word), None]),
        Uniform::Push(byte) => (UNIFORM_PUSH, [Some(byte), None]),
        Uniform::PushAddress => (UNIFORM_PUSH_ADDRESS, [None; 2]),
        Uniform::PushRange => (UNIFORM_PUSH_RANGE, [None; 2]),
        Uniform::Address { binding, element } => (UNIFORM_ADDRESS, [Some(binding), Some(element)]),
        Uniform::Range { binding, element } => (UNIFORM_RANGE, [Some(binding), Some(element)]),
        Uniform::Workgroups(Axis::X) => (UNIFORM_GROUPS_X, [None; 2]),
        Uniform::Workgroups(Axis::Y) => (UNIFORM_GROUPS_Y, [None; 2]),
        Uniform::Workgroups(Axis::Z) => (UNIFORM_GROUPS_Z, [None; 2]),
        Uniform::WorkgroupBase(Axis::X) => (UNIFORM_BASE_X, [None; 2]),
        Uniform::WorkgroupBase(Axis::Y) => (UNIFORM_BASE_Y, [None; 2]),
        Uniform::WorkgroupBase(Axis::Z) => (UNIFORM_BASE_Z, [None; 2]),
        Uniform::WorkgroupMemory => (UNIFORM_WORKGROUP_MEMORY, [None; 2]),
        Uniform::Scratch => (UNIFORM_SCRATCH, [None; 2]),
        Uniform::ScratchStride => (UNIFORM_SCRATCH_STRIDE, [None; 2]),
        Uniform::Discard => (UNIFORM_DISCARD, [None; 2]),
        Uniform::Sampler { record } => (UNIFORM_SAMPLER, [Some(record), None]),
        Uniform::Texture { .. } | Uniform::View { .. } => return,
    };
    w.u8(kind);
    for word in words.into_iter().flatten() {
        w.u32(word);
    }
}

fn take_uniform(r: &mut Reader<'_>) -> Result<Uniform, WireError> {
    Ok(match r.u8()? {
        UNIFORM_CONSTANT => Uniform::Constant(r.u32()?),
        UNIFORM_PUSH => Uniform::Push(r.u32()?),
        UNIFORM_PUSH_ADDRESS => Uniform::PushAddress,
        UNIFORM_PUSH_RANGE => Uniform::PushRange,
        UNIFORM_ADDRESS => Uniform::Address {
            binding: r.u32()?,
            element: r.u32()?,
        },
        UNIFORM_RANGE => Uniform::Range {
            binding: r.u32()?,
            element: r.u32()?,
        },
        UNIFORM_GROUPS_X => Uniform::Workgroups(Axis::X),
        UNIFORM_GROUPS_Y => Uniform::Workgroups(Axis::Y),
        UNIFORM_GROUPS_Z => Uniform::Workgroups(Axis::Z),
        UNIFORM_BASE_X => Uniform::WorkgroupBase(Axis::X),
        UNIFORM_BASE_Y => Uniform::WorkgroupBase(Axis::Y),
        UNIFORM_BASE_Z => Uniform::WorkgroupBase(Axis::Z),
        UNIFORM_WORKGROUP_MEMORY => Uniform::WorkgroupMemory,
        UNIFORM_SCRATCH => Uniform::Scratch,
        UNIFORM_SCRATCH_STRIDE => Uniform::ScratchStride,
        UNIFORM_DISCARD => Uniform::Discard,
        UNIFORM_TEXTURE => Uniform::Texture {
            record: r.u32()?,
            channels: r.u8()?,
        },
        UNIFORM_SAMPLER => Uniform::Sampler { record: r.u32()? },
        UNIFORM_VIEW => Uniform::View {
            binding: r.u32()?,
            element: r.u32()?,
            field: *VIEW_FIELDS
                .get(usize::from(r.u8()?))
                .ok_or(WireError::Malformed)?,
        },
        _ => return Err(WireError::Malformed),
    })
}

fn take_record(r: &mut Reader<'_>) -> Result<Record, WireError> {
    Ok(Record {
        binding: r.u32()?,
        element: r.u32()?,
        kind: match r.u8()? {
            RECORD_SAMPLED => RecordKind::Sampled,
            RECORD_TEXELS => RecordKind::Texels,
            RECORD_SAMPLER => RecordKind::Sampler,
            RECORD_COMPARED => RecordKind::Compared,
            _ => return Err(WireError::Malformed),
        },
    })
}

fn take_binding(r: &mut Reader<'_>) -> Result<Binding, WireError> {
    Ok(Binding {
        set: r.u32()?,
        number: r.u32()?,
        count: r.u32()?,
    })
}

/// A list of at most `most` items, each `least` bytes or more, read by
/// `item`: its count checked against both before anything is reserved.
fn take_list<'a, T>(
    r: &mut Reader<'a>,
    (most, least): (usize, usize),
    item: impl Fn(&mut Reader<'a>) -> Result<T, WireError>,
) -> Result<Vec<T>, CompileFailure> {
    let malformed = |_| CompileFailure::ReplyMalformed;
    let count = r.u32().map_err(malformed)? as usize;
    if count > most || count > r.remaining() / least {
        return Err(CompileFailure::ReplyMalformed);
    }
    let mut items = Vec::new();
    items
        .try_reserve_exact(count)
        .map_err(|_| CompileFailure::NoMemory)?;
    for _ in 0..count {
        items.push(item(r).map_err(malformed)?);
    }
    Ok(items)
}

/// The program a reply's fields hold.
fn take_program(r: &mut Reader<'_>) -> Result<Program, CompileFailure> {
    let malformed = |_| CompileFailure::ReplyMalformed;
    let count = r.u32().map_err(malformed)?;
    let threads = [Threads::Two, Threads::Four]
        .into_iter()
        .find(|threads| threads.count() == count)
        .ok_or(CompileFailure::ReplyMalformed)?;
    let single_segment = match r.u8().map_err(malformed)? {
        0 => false,
        1 => true,
        _ => return Err(CompileFailure::ReplyMalformed),
    };
    let mut workgroup_size = [0; 3];
    for axis in &mut workgroup_size {
        *axis = r.u32().map_err(malformed)?;
    }
    let workgroup_bytes = r.u32().map_err(malformed)?;
    let scratch_bytes = r.u32().map_err(malformed)?;
    let bindings = take_list(r, (MAX_BINDINGS, BINDING_BYTES), take_binding)?;
    let code = take_list(r, (MAX_INSTRUCTIONS, WORD_BYTES), Reader::u64)?;
    let uniforms = take_list(r, (MAX_UNIFORMS, 1), take_uniform)?;
    let records = take_list(r, (MAX_RECORDS, RECORD_ENTRY_BYTES), take_record)?;
    Ok(Program {
        code,
        uniforms,
        threads,
        single_segment,
        bindings,
        records,
        workgroup_size,
        workgroup_bytes,
        scratch_bytes,
    })
}

/// The worker's reply to a compile of `request`, believed only as a program
/// of its workgroup that admission passes for `layout`.
fn believed(
    reply: &[u8],
    request: &Request<'_>,
    layout: &Layout<'_>,
) -> Result<Program, CompileFailure> {
    let mut r = Reader::new(reply);
    let malformed = |_| CompileFailure::ReplyMalformed;
    // Outside, what decoding the reply met; inside, what the worker answered.
    let answered = match r.u8().map_err(malformed)? {
        REPLY_PROGRAM => take_program(&mut r).map(Ok),
        REPLY_REFUSED => refusal_of(r.u8().map_err(malformed)?)
            .map(|refusal| Err(CompileFailure::Refused(refusal)))
            .ok_or(CompileFailure::ReplyMalformed),
        REPLY_MALFORMED => Ok(Err(CompileFailure::RequestRefused)),
        _ => Err(CompileFailure::ReplyMalformed),
    }?;
    if !r.is_exhausted() {
        return Err(CompileFailure::ReplyMalformed);
    }
    let program = answered?;
    if program.workgroup_size != request.workgroup {
        return Err(CompileFailure::ReplyMalformed);
    }
    admit(&program, layout).map_err(CompileFailure::Unadmitted)?;
    Ok(program)
}

/// The request asking for the compute entry point `entry` of `request`'s
/// module.
fn encoded(request: &Request<'_>, entry: usize) -> Result<Vec<u8>, CompileFailure> {
    let bytes = request.module.module().bytes();
    let len = request
        .values
        .len()
        .checked_mul(VALUE_BYTES)
        .and_then(|values| values.checked_add(bytes.len()))
        .and_then(|len| len.checked_add(REQUEST_FIXED_BYTES))
        .filter(|&len| len <= MAX_FRAME)
        .ok_or(CompileFailure::TooLarge)?;
    let entry = u32::try_from(entry).map_err(|_| CompileFailure::TooLarge)?;
    let count = u32::try_from(request.values.len()).map_err(|_| CompileFailure::TooLarge)?;
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|_| CompileFailure::NoMemory)?;
    let mut w = Writer::refusable_in(buffer);
    w.u8(OP_COMPILE);
    w.u32(entry);
    w.u32(count);
    for value in request.values {
        w.u32(value.id);
        w.u64(value.bits);
    }
    w.bytes(bytes);
    w.finish().ok_or(CompileFailure::NoMemory)
}

/// `request`'s entry point compiled in the sandboxed worker, answered only
/// once the program is admitted here for `layout`.
///
/// # Errors
///
/// [`CompileFailure`]: no such entry point, the request past a frame, the
/// sandbox failed, the compiler refused, or the reply could not be believed
/// — which retires the worker.
pub fn compile<L: Launcher, S: Sink>(
    sandbox: &mut ParserSandbox<L, S>,
    request: &Request<'_>,
    layout: &Layout<'_>,
) -> Result<Program, CompileFailure> {
    let entry = request
        .module
        .entry_points()
        .iter()
        .position(|point| point.stage() == Stage::Compute && point.name() == request.entry)
        .ok_or(CompileFailure::EntryPoint)?;
    let payload = encoded(request, entry)?;
    sandbox.ask(|sandbox| {
        let reply = sandbox.request(&payload).map_err(CompileFailure::Sandbox)?;
        believed(&reply, request, layout)
    })
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
