//! The compile sandbox (`plans/GPU.md` GP9.3, decision 7): an entry point
//! compiled to QPU code by a sandbox worker, the driver's own binary in a
//! worker role, and the caller-side [`compile()`] believing the program it
//! answers only once [`admit()`] has passed it for its pipeline.
//!
//! The request carries what the pipeline fixes of the stage and the module's
//! bytes as this side admitted them, and the worker decodes, validates,
//! specializes, lowers and compiles them itself, so nothing past the
//! validator reads a client's module in the driver. A reply answering a
//! program admission refuses, or one its grammar does not hold, is a worker
//! broken or subverted, and is contained as a crash is.

mod wire;

use alloc::vec;
use alloc::vec::Vec;

use tairix_log::Sink;
use tairix_sandbox::wire::{Reader, WireError, Writer};
use tairix_sandbox::{
    Launcher, ParserSandbox, SandboxError, Service, Unbelieved, WorkerMemory, MAX_FRAME,
};
use tairix_spirv::{Admitted, Fault as DecodeFault, Module, Rule, SpecError, SpecValue, Stage};

use crate::admit::{self, admit, Layout};
use crate::compile::{self, Refusal};
use crate::program::{Program, Setting};
use wire::{
    answer, put_setting, refusal_of, refused, take_program, take_setting, Untaken,
    MAX_SETTING_BYTES, REPLY_MALFORMED, REPLY_PROGRAM, REPLY_REFUSED,
};

/// The service's name, as the driver's binary in a worker role is told which
/// it serves.
pub const SERVICE: &[u8] = b"v3d-compile";

/// What a compile worker may map: a compile's working set follows its
/// module, not its frames.
pub const WORKER_MEMORY: WorkerMemory = WorkerMemory::Documents;

const OP_COMPILE: u8 = 1;

/// A request's fields of no length of their own: its operation, the entry
/// point, the setting at its largest and the two counts.
const REQUEST_FIXED_BYTES: usize = 1 + 4 + MAX_SETTING_BYTES + 4 + 4;

/// A specialization value in a request: its id and its bits.
const VALUE_BYTES: usize = 4 + 8;

/// What a compile is asked for: an entry point of a module this side
/// admitted, the values its specialization constants take, and what its
/// pipeline fixes of it.
#[derive(Copy, Clone, Debug)]
pub struct Request<'a> {
    /// The module, admitted here.
    pub module: &'a Admitted,
    /// The name of its entry point of the setting's stage.
    pub entry: &'a str,
    /// The values its specialization constants take, by `SpecId`.
    pub values: &'a [SpecValue],
    /// What the pipeline fixes of the stage: a compute one's workgroup is the
    /// one `values` give the entry point.
    pub setting: &'a Setting,
}

/// Why [`compile()`] answered no program.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CompileFailure {
    /// The compiler refused the entry point.
    Refused(Refusal),
    /// No entry point of the setting's stage has the name: refused here,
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
    /// The reply broke its grammar.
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

impl From<Untaken> for Unanswered {
    fn from(untaken: Untaken) -> Self {
        match untaken {
            Untaken::Malformed => Self::Malformed,
            Untaken::NoMemory => Self::Refused(Refusal::OutOfMemory),
        }
    }
}

/// The workgroup a stage that has none is lowered for.
const ONE_INVOCATION: [u32; 3] = [1; 3];

/// The program the request asks for, compiled.
fn compiled(request: &[u8]) -> Result<Program, Unanswered> {
    let memory = |_| Unanswered::Refused(Refusal::OutOfMemory);
    let mut r = Reader::new(request);
    if r.u8()? != OP_COMPILE {
        return Err(Unanswered::Malformed);
    }
    let entry = r.u32()? as usize;
    let setting = take_setting(&mut r)?;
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
        .filter(|point| point.stage() == setting.stage())
        .ok_or(Unanswered::Malformed)?;
    let specialized = admitted.specialize(&values).map_err(|error| match error {
        SpecError::OutOfMemory => Unanswered::Refused(Refusal::OutOfMemory),
        SpecError::Budget => Unanswered::Refused(Refusal::Budget),
        _ => Unanswered::Malformed,
    })?;
    let size = match setting.stage() {
        Stage::Compute => specialized
            .workgroup_size(entry)
            .ok_or(Unanswered::Malformed)?,
        _ => ONE_INVOCATION,
    };
    if matches!(setting, Setting::Compute(fixed) if fixed != size) {
        return Err(Unanswered::Malformed);
    }
    let lanes = compile::lanes(&setting);
    let shader = tairix_shaderir::lower(&admitted, point, &specialized, size, lanes)
        .map_err(|fault| Unanswered::Refused(fault.into()))?;
    compile::compile(shader, point, &setting).map_err(Unanswered::Refused)
}

/// The worker's reply to a compile of a stage of `setting`, believed only as
/// a program admission passes for it and `layout`.
fn believed(
    reply: &[u8],
    setting: &Setting,
    layout: &Layout<'_>,
) -> Result<Program, CompileFailure> {
    let mut r = Reader::new(reply);
    let malformed = |_| CompileFailure::ReplyMalformed;
    // Outside, what decoding the reply met; inside, what the worker answered.
    let answered = match r.u8().map_err(malformed)? {
        REPLY_PROGRAM => Ok(Ok(take_program(&mut r)?)),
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
    admit(&program, setting, layout).map_err(CompileFailure::Unadmitted)?;
    Ok(program)
}

/// The request asking for the entry point `entry` of `request`'s module.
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
    put_setting(&mut w, request.setting);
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
    let stage = request.setting.stage();
    let entry = request
        .module
        .entry_points()
        .iter()
        .position(|point| point.stage() == stage && point.name() == request.entry)
        .ok_or(CompileFailure::EntryPoint)?;
    let payload = encoded(request, entry)?;
    sandbox.ask(|sandbox| {
        let reply = sandbox.request(&payload).map_err(CompileFailure::Sandbox)?;
        believed(&reply, request.setting, layout)
    })
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
