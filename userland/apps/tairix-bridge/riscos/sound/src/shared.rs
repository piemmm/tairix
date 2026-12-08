//! `SharedSound` 1.20: the 16-bit handlers mixed into each buffer, each at a
//! rate of its own, as RISC OS 5.30 answers them.
//!
//! `SharedSound` is `SoundDMA`'s linear handler from its start. Immediate
//! handlers are called each buffer in IRQ mode, in the order they were
//! installed, each given the flags the one before returned; callback and
//! process handlers are called on a callback into a buffer of their own,
//! which the next buffer takes in. A handler fills through the routines R8
//! lists. Where its rate is not the driver's, the data routine carries it
//! there through the one resampler, while R4 and R9 advance exactly as RISC
//! OS's stepping advances them, so a client's own accounting is unchanged;
//! the filter's reach of silence leads the first frames out.

use alloc::vec::Vec;

use tairix_abi::driver::audio::SampleFormat;
use tairix_audio::convert::{decode, encode};
use tairix_audio::resample::{FilterBank, Ratio, Resampler};
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::module::{Builtin, Services, Swis};
use tairix_riscos_kernel::msgtrans::Own;
use tairix_riscos_kernel::os::{len32, quietly, Entry, Fail, Os, Regs, Target, Unwind, World};
use tairix_riscos_kernel::service;
use tairix_riscos_kernel::swi::{chunk, os as os_swi, sound, X};

use crate::config::{BUFFER_BYTES, RATES};
use crate::dma;
use crate::messages::{
    self, BAD_DRIVER, BAD_HANDLER, DRIVER_IN_USE, HANDLER_NOT_INSTALLED, UNKNOWN_SWI,
};

/// Its SWIs, in their chunk's order.
const NAMES: &[&str] = &[
    "InstallHandler",
    "RemoveHandler",
    "HandlerInfo",
    "HandlerVolume",
    "HandlerSampleType",
    "HandlerPause",
    "SampleRate",
    "InstallDriver",
    "RemoveDriver",
    "DriverInfo",
    "DriverVolume",
    "DriverMixer",
    "CheckDriver",
    "ControlWord",
    "HandlerType",
];

/// The handler numbers there are: a fixed containment bound, each number a
/// slot a handler may take.
const MOST_HANDLERS: u32 = 32;
/// `SharedSound_InstallHandler`'s flag taking R4's type.
const TYPED: u32 = 1;
/// Handler types: called with each buffer, on a callback, or on the
/// callback after those.
const IMMEDIATE: u32 = 0;
const CALL_BACK: u32 = 1;
const PROCESS: u32 = 2;
/// A fill's flags: mix rather than overwrite; R7's volume applies; muted.
const MIX: u32 = 1;
const SCALED: u32 = 1 << 30;
const MUTED: u32 = 1 << 31;
/// A buffer whose contents must all be overwritten.
const STATE_BITS: u32 = 7;
/// A step of one frame a frame, in 8.24.
const UNITY: u32 = 1 << 24;
const STEP_SHIFT: u32 = 24;
const FRACTION: u64 = (1 << STEP_SHIFT) - 1;
/// The volume of a handler as installed.
const FULL_VOLUME: u32 = u32::MAX;
/// What `SharedSound_HandlerType` answers in R3.
const HANDLER_TYPE_WORD: u32 = 0x40;
/// The driver, `SoundDMA`'s linear handler, and the log driver of an 8-bit
/// system, by the numbers `SharedSound_InstallDriver` takes.
const LINEAR_DRIVER: u32 = 1;
const LOG_DRIVER: u32 = 2;
/// The bytes of the mixer block `SharedSound_DriverMixer` points at.
const MIXER_BYTES: u32 = 0x2C;
/// A frame's bytes: right then left, sixteen bits each.
pub(crate) const FRAME_BYTES: u32 = 4;
const CHANNELS: usize = 2;
/// The frames a fill works through at once, out and in: bounds on the room
/// it holds, not on what a call may ask.
const CHUNK: usize = 1024;
const IN_CHUNK: usize = 4096;
/// Frames of silence a conversion starts ahead by besides the filter's
/// reach, so the stepping's rounding never leaves the resampler short.
const PRIME_MARGIN: usize = 2;
/// Microseconds in a second, times the 1024 rates are counted in.
const MICROSECONDS_1024: u64 = 1_024_000_000;

/// The workspace's parts, by offset.
mod layout {
    /// The table R8 points at: its flags, then the silence and data routines.
    pub(super) const TABLE: u32 = 0;
    pub(super) const SILENCE: u32 = TABLE + 4;
    pub(super) const DATA: u32 = TABLE + 8;
    /// The control word `SharedSound_ControlWord` points at.
    pub(super) const CONTROL: u32 = 12;
    /// The mixer block.
    pub(super) const MIXER: u32 = 16;
    /// The driver's name.
    pub(super) const NAME: u32 = MIXER + super::MIXER_BYTES;
    pub(super) const NAME_ROOM: u32 = 8;
    /// The module's own messages file.
    pub(super) const OWN: u32 = NAME + NAME_ROOM;
}

/// The driver's name.
const DRIVER_NAME: &[u8] = b"Linear\0";
const _: () = assert!(DRIVER_NAME.len() <= layout::NAME_ROOM as usize);

/// The routines: the driver, the two fills, the callback.
const DRIVER_ROUTINE: usize = 0;
const SILENCE_ROUTINE: usize = 1;
const DATA_ROUTINE: usize = 2;
const CALLBACK_ROUTINE: usize = 3;

/// `SharedSound`.
pub(crate) static SHARED_SOUND: Builtin = Builtin {
    title: "SharedSound",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: Some(Swis {
        chunk: chunk::SHARED_SOUND,
        prefix: "SharedSound",
        names: NAMES,
        handler: perform,
    }),
    services: Some(Services {
        numbers: &[service::SOUND],
        handler: on_service,
    }),
    commands: &[],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[
        driver_routine,
        silence_routine,
        data_routine,
        callback_routine,
    ],
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: None,
};

/// A handler's rate carried to the driver's.
struct Conversion {
    step: u32,
    bank: FilterBank,
    resampler: Resampler,
    /// Samples taken from the client the resampler has yet to read, right
    /// then left, started with the filter's reach of silence.
    pending: Vec<f32>,
}

impl Conversion {
    /// The conversion for `step`, or none where its filter cannot be had.
    fn new(step: u32) -> Option<Self> {
        let bank = FilterBank::for_ratio(Ratio::new(step, UNITY)?).ok()?;
        let resampler = Resampler::new(&bank, CHANNELS).ok()?;
        let primed = (resampler.latency_frames() + PRIME_MARGIN) * CHANNELS;
        let mut pending = Vec::new();
        pending
            .try_reserve_exact(primed + IN_CHUNK * CHANNELS)
            .ok()?;
        pending.resize(primed, 0.0);
        Some(Self {
            step,
            bank,
            resampler,
            pending,
        })
    }

    /// `input` taken and `output` filled: the frames the resampler gave,
    /// the last of them held over the rest where the input ran short.
    fn carry(&mut self, input: &[f32], output: &mut [f32]) -> usize {
        // Within the room held from the start, the oldest let go first, so a
        // client stepping faster than it is read never grows the backlog.
        let room = self.pending.capacity();
        let input = &input[input.len().saturating_sub(room)..];
        let kept = room.saturating_sub(input.len()).min(self.pending.len());
        self.pending.drain(..self.pending.len() - kept);
        self.pending.extend_from_slice(input);
        let given = match self.resampler.process(&self.bank, &self.pending, output) {
            Ok((taken, given)) => {
                self.pending.drain(..taken * CHANNELS);
                given
            }
            Err(_) => 0,
        };
        let (frames, _) = output.as_chunks_mut::<CHANNELS>();
        if let Some(&held) = given.checked_sub(1).and_then(|last| frames.get(last)) {
            frames
                .iter_mut()
                .skip(given)
                .for_each(|frame| *frame = held);
        }
        given
    }
}

/// An installed handler.
struct Handler {
    number: u32,
    code: u32,
    bits: Bits,
    parameter: u32,
    flags: u32,
    name: u32,
    kind: u32,
    /// Its rate in 1/1024 Hz, nought for the driver's.
    frequency: u32,
    volume: u32,
    conversion: Option<Conversion>,
}

/// The room the data routine works in, held from the start.
struct Scratch {
    bytes: Vec<u8>,
    input: Vec<f32>,
    output: Vec<f32>,
    words: Vec<u32>,
    frames: Vec<u32>,
}

impl Scratch {
    fn new() -> Option<Self> {
        Some(Self {
            bytes: tairix_util::fallible::filled(IN_CHUNK * FRAME_BYTES as usize, 0)?,
            input: tairix_util::fallible::filled(IN_CHUNK * CHANNELS, 0.0)?,
            output: tairix_util::fallible::filled(CHUNK * CHANNELS, 0.0)?,
            words: tairix_util::fallible::filled(CHUNK, 0)?,
            frames: tairix_util::fallible::filled(CHUNK, 0)?,
        })
    }
}

/// What the module keeps.
pub(crate) struct Shared {
    workspace: u32,
    /// The callback and process handlers' buffer, and the frames they last
    /// filled it with, nought until they have.
    callback_buffer: u32,
    callback_filled: u32,
    callback_requested: bool,
    /// Installed handlers, in the order they are called.
    handlers: Vec<Handler>,
    /// The handler being called, whose conversion the data routine uses.
    calling: Option<u32>,
    /// The conversion of fills asked for outside any handler's call.
    loose: Option<Conversion>,
    scratch: Option<Scratch>,
    own: Own,
}

impl Shared {
    fn handler(&mut self, number: u32) -> Option<&mut Handler> {
        self.handlers
            .iter_mut()
            .find(|handler| handler.number == number)
    }

    /// The numbers of the handlers of `kind`, in their order.
    fn of_kind(&self, kind: u32) -> ([u32; MOST_HANDLERS as usize], usize) {
        let mut numbers = [0; MOST_HANDLERS as usize];
        let mut count = 0;
        for handler in self.handlers.iter().filter(|handler| handler.kind == kind) {
            numbers[count] = handler.number;
            count += 1;
        }
        (numbers, count)
    }

    fn deferred(&self) -> bool {
        self.handlers
            .iter()
            .any(|handler| handler.kind == CALL_BACK || handler.kind == PROCESS)
    }
}

fn own(world: &mut World) -> Option<&mut Own> {
    world.extension::<Shared>().map(|state| &mut state.own)
}

fn raise(os: &mut Os<'_>, error: tairix_riscos_kernel::error::Error) -> Fail {
    os.own_error(own, error, &[])
}

/// `work` done with the module's state, which is there while it is live.
fn with<T>(os: &mut Os<'_>, work: impl FnOnce(&mut Shared) -> T) -> Result<T, Fail> {
    crate::with(os, work)
}

/// The driver routine `SoundDMA` calls as its linear handler, while the
/// module is live.
pub(crate) fn driver(os: &mut Os<'_>) -> Option<u32> {
    os.extension::<Shared>()?;
    os.routine_of(&SHARED_SOUND, DRIVER_ROUTINE)
}

/// Whether any handler is installed: what makes a buffer worth filling.
pub(crate) fn handling(os: &mut Os<'_>) -> bool {
    os.extension::<Shared>()
        .is_some_and(|state| !state.handlers.is_empty())
}

fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let scratch = Scratch::new().ok_or_else(|| os.no_memory())?;
    let mut handlers = Vec::new();
    if handlers.try_reserve_exact(MOST_HANDLERS as usize).is_err() {
        return Err(os.no_memory());
    }
    let callback_at = layout::OWN + messages::FILE.room();
    let workspace = os.rma_claim(callback_at + BUFFER_BYTES + 15)?;
    os.write_word(regs.r[12], workspace)?;
    os.fill(workspace, callback_at, 0)?;
    let callback_buffer = (workspace + callback_at + 15) & !15;
    os.fill(callback_buffer, BUFFER_BYTES, 0)?;
    for (offset, routine) in [
        (layout::SILENCE, SILENCE_ROUTINE),
        (layout::DATA, DATA_ROUTINE),
    ] {
        let address = os
            .routine_of(&SHARED_SOUND, routine)
            .ok_or_else(|| os.no_memory())?;
        os.write_word(workspace + offset, address)?;
    }
    os.write_bytes(workspace + layout::NAME, DRIVER_NAME)?;
    let own = messages::FILE.place(os, workspace + layout::OWN)?;
    os.hold_extension(Shared {
        workspace,
        callback_buffer,
        callback_filled: 0,
        callback_requested: false,
        handlers,
        calling: None,
        loose: None,
        scratch: Some(scratch),
        own,
    })?;
    register(os)?;
    crate::issue_sound(os, &[service::sound::SHARED_STARTING])
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    crate::issue_sound(os, &[service::sound::SHARED_DYING])?;
    let (workspace, requested) = with(os, |state| (state.workspace, state.callback_requested))?;
    if requested {
        if let Some(callback) = os.routine_of(&SHARED_SOUND, CALLBACK_ROUTINE) {
            let mut regs = Regs::default();
            regs.r[..2].copy_from_slice(&[callback, workspace]);
            quietly(os.perform(X | os_swi::REMOVE_CALLBACK, &mut regs))?;
        }
    }
    if let (Some(ours), Some((current, _))) = (driver(os), dma::linear_handler(os)) {
        if current == ours {
            let mut regs = Regs::default();
            regs.r[0] = 1;
            quietly(os.perform(X | sound::LINEAR_HANDLER, &mut regs))?;
        }
    }
    os.close_own(own)?;
    os.release_extension::<Shared>();
    Ok(())
}

/// The driver made `SoundDMA`'s linear handler.
fn register(os: &mut Os<'_>) -> Result<(), Fail> {
    let workspace = with(os, |state| state.workspace)?;
    let Some(code) = driver(os) else {
        return Ok(());
    };
    let mut regs = Regs::default();
    regs.r[..3].copy_from_slice(&[1, code, workspace]);
    quietly(os.perform(X | sound::LINEAR_HANDLER, &mut regs)).map_err(Fail::Unwind)
}

fn on_service(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Unwind> {
    if regs.r[0] == service::sound::DMA_STARTING {
        quietly(register(os))?;
    }
    Ok(())
}

fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match offset {
        0 => install_handler(os, regs),
        1 => remove_handler(os, regs.r[0]),
        2 => handler_info(os, regs),
        3 => {
            let (number, volume) = (regs.r[0], regs.r[1]);
            installed(os, number, |handler| handler.volume = volume)
        }
        // HandlerSampleType, HandlerPause and CheckDriver change nothing.
        4 | 5 | 12 => Ok(()),
        6 => sample_rate(os, regs),
        7 => match regs.r[0] {
            0 | LINEAR_DRIVER | LOG_DRIVER => Ok(()),
            _ => Err(raise(os, BAD_DRIVER)),
        },
        8 => Err(raise(
            os,
            if regs.r[0] == LINEAR_DRIVER {
                DRIVER_IN_USE
            } else {
                BAD_DRIVER
            },
        )),
        9..=11 => driver_call(os, offset, regs),
        13 => {
            regs.r[0] = with(os, |state| state.workspace + layout::CONTROL)?;
            Ok(())
        }
        14 => handler_type(os, regs),
        _ => Err(raise(os, UNKNOWN_SWI)),
    }
}

/// The error a handler number outside the table or not installed meets.
fn absent(os: &mut Os<'_>, number: u32) -> Fail {
    if (1..=MOST_HANDLERS).contains(&number) {
        raise(os, HANDLER_NOT_INSTALLED)
    } else {
        raise(os, BAD_HANDLER)
    }
}

/// `work` done with the handler `number`, or the error of none.
fn installed<T>(
    os: &mut Os<'_>,
    number: u32,
    work: impl FnOnce(&mut Handler) -> T,
) -> Result<T, Fail> {
    match with(os, |state| state.handler(number).map(work))? {
        Some(answer) => Ok(answer),
        None => Err(absent(os, number)),
    }
}

/// `SharedSound_InstallHandler`: R0 the handler's number, the one it has
/// where the same code and parameter are installed already.
fn install_handler(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let bits = os.caller_bits();
    let [code, parameter, flags, name, kind] =
        [regs.r[0], regs.r[1], regs.r[2], regs.r[3], regs.r[4]];
    let number = with(os, |state| {
        if let Some(handler) = state
            .handlers
            .iter()
            .find(|handler| handler.code == code && handler.parameter == parameter)
        {
            return Some(handler.number);
        }
        let number = (1..=MOST_HANDLERS).find(|&number| state.handler(number).is_none())?;
        state.handlers.push(Handler {
            number,
            code,
            bits,
            parameter,
            flags,
            name,
            kind: if flags & TYPED != 0 { kind } else { IMMEDIATE },
            frequency: 0,
            volume: FULL_VOLUME,
            conversion: None,
        });
        Some(number)
    })?;
    regs.r[0] = number.ok_or_else(|| os.no_memory())?;
    dma::wake(os);
    Ok(())
}

fn remove_handler(os: &mut Os<'_>, number: u32) -> Result<(), Fail> {
    let removed = with(os, |state| {
        let place = state
            .handlers
            .iter()
            .position(|handler| handler.number == number)?;
        state.handlers.remove(place);
        Some(())
    })?;
    removed.ok_or_else(|| absent(os, number))
}

/// `SharedSound_HandlerInfo`: the first handler's number, or the handler's
/// own details and the next one's number.
fn handler_info(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let number = regs.r[0];
    let answer = with(os, |state| {
        if number == 0 {
            return Some([
                state.handlers.first().map_or(0, |handler| handler.number),
                0,
                0,
                0,
                0,
                0,
            ]);
        }
        let place = state
            .handlers
            .iter()
            .position(|handler| handler.number == number)?;
        let handler = &state.handlers[place];
        let next = state.handlers.get(place + 1).map_or(0, |next| next.number);
        Some([
            next,
            handler.flags,
            handler.name,
            handler.frequency,
            handler.kind,
            handler.volume,
        ])
    })?;
    let answer = answer.ok_or_else(|| absent(os, number))?;
    if number == 0 {
        regs.r[0] = answer[0];
    } else {
        regs.r[..6].copy_from_slice(&answer);
    }
    Ok(())
}

/// `SharedSound_HandlerType`: the handler's type and code.
fn handler_type(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (kind, code) = installed(os, regs.r[0], |handler| (handler.kind, handler.code))?;
    regs.r[..4].copy_from_slice(&[kind, code, 0, HANDLER_TYPE_WORD]);
    Ok(())
}

/// The driver SWIs, which know only the linear driver.
fn driver_call(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    if regs.r[0] != LINEAR_DRIVER {
        return Err(raise(os, BAD_DRIVER));
    }
    let workspace = with(os, |state| state.workspace)?;
    let answer = match offset {
        9 => [0, 0, workspace + layout::NAME, FULL_VOLUME],
        10 => [0; 4],
        _ => [1, 0, MIXER_BYTES, workspace + layout::MIXER],
    };
    regs.r[..4].copy_from_slice(&answer);
    Ok(())
}

/// A sample period in 1/2^24 µs at `rate` in 1/1024 Hz.
fn period_of(rate: u32) -> u32 {
    if rate == 0 {
        return 0;
    }
    u32::try_from((MICROSECONDS_1024 << STEP_SHIFT) / u64::from(rate)).unwrap_or(u32::MAX)
}

/// The 8.24 step carrying `frequency` to the driver's `rate`, both in
/// 1/1024 Hz.
fn step_of(frequency: u32, rate: u32) -> u32 {
    if frequency == 0 || rate == 0 {
        return UNITY;
    }
    u32::try_from((u64::from(frequency) << STEP_SHIFT) / u64::from(rate)).unwrap_or(u32::MAX)
}

/// `SharedSound_SampleRate`: the driver's rate set to the nearest it has, or
/// a handler's rate set and its step answered.
fn sample_rate(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let [number, asked] = [regs.r[0], regs.r[1]];
    if number == 0 {
        if asked != 0 {
            let nearest = RATES
                .iter()
                .enumerate()
                .min_by_key(|(_, rate)| rate.per_1024.abs_diff(asked))
                .map_or(0, |(index, _)| index);
            let mut set = Regs::default();
            set.r[..2].copy_from_slice(&[3, len32(nearest) + 1]);
            quietly(os.perform(X | sound::SAMPLE_RATE, &mut set))?;
        }
        let rate = dma::config(os).rate().per_1024;
        regs.r[..4].copy_from_slice(&[0, rate, period_of(rate), 0]);
        return Ok(());
    }
    installed(os, number, |handler| handler.frequency = asked)?;
    let rate = dma::config(os).rate().per_1024;
    let step = step_of(asked, rate);
    regs.r[..4].copy_from_slice(&[step, rate, period_of(rate), step]);
    Ok(())
}

/// The volume flags a handler of `volume` is called with.
const fn volume_flags(volume: u32) -> u32 {
    let scaled = if volume == FULL_VOLUME { 0 } else { SCALED };
    let muted = if volume == 0 { MUTED } else { 0 };
    scaled | muted
}

/// What a handler is called with besides its buffer and flags.
#[derive(Clone, Copy)]
struct Call {
    code: u32,
    bits: Bits,
    parameter: u32,
    volume: u32,
    step: u32,
}

/// The handlers of `kind` called in turn over `base` to `end` in `entry`,
/// from `flags`: the flags the last returned.
fn call_handlers(
    os: &mut Os<'_>,
    kind: u32,
    (base, end): (u32, u32),
    mut flags: u32,
    rate: u32,
    entry: Entry,
) -> Result<u32, Fail> {
    let (numbers, count, table) = with(os, |state| {
        let (numbers, count) = state.of_kind(kind);
        (numbers, count, state.workspace + layout::TABLE)
    })?;
    let period = period_of(rate);
    for &number in &numbers[..count] {
        let call = with(os, |state| {
            state.handler(number).map(|handler| Call {
                code: handler.code,
                bits: handler.bits,
                parameter: handler.parameter,
                volume: handler.volume,
                step: step_of(handler.frequency, rate),
            })
        })?;
        let Some(call) = call else {
            continue;
        };
        let mut regs = Regs::default();
        regs.r[..9].copy_from_slice(&[
            call.parameter,
            base,
            end,
            (flags & !(SCALED | MUTED)) | volume_flags(call.volume),
            rate,
            period,
            call.step,
            call.volume,
            table,
        ]);
        // An immediate handler may interrupt a callback handler, so the one
        // interrupted is the one being called again after.
        let interrupted = with(os, |state| state.calling.replace(number))?;
        let called = os.call(
            Target {
                address: call.code,
                bits: call.bits,
            },
            &mut regs,
            entry,
        );
        with(os, |state| state.calling = interrupted)?;
        called?;
        flags = regs.r[3];
    }
    Ok(flags)
}

/// `SoundDMA`'s buffer from `base` to `end` in the state `buffer_state`, at
/// `rate` in 1/1024 Hz: the immediate handlers called over it, the callback
/// handlers' last buffer taken in, and their next asked for.
///
/// # Errors
///
/// Control leaving a handler.
pub(crate) fn fill(
    os: &mut Os<'_>,
    base: u32,
    end: u32,
    buffer_state: u32,
    rate: u32,
) -> Result<(), Fail> {
    let flags = call_handlers(os, IMMEDIATE, (base, end), buffer_state, rate, Entry::Irq)?;
    let (filled, buffer, deferred, requested, workspace) = with(os, |state| {
        (
            core::mem::take(&mut state.callback_filled),
            state.callback_buffer,
            state.deferred(),
            state.callback_requested,
            state.workspace,
        )
    })?;
    if filled != 0 {
        let frames = filled.min(end.saturating_sub(base) / FRAME_BYTES);
        take_in(os, buffer, base, frames, flags & (STATE_BITS | MIX) != 0)?;
    }
    if deferred && !requested {
        if let Some(callback) = os.routine_of(&SHARED_SOUND, CALLBACK_ROUTINE) {
            let mut regs = Regs::default();
            regs.r[..2].copy_from_slice(&[callback, workspace]);
            os.perform(X | os_swi::ADD_CALLBACK, &mut regs)?;
            with(os, |state| state.callback_requested = true)?;
        }
    }
    Ok(())
}

/// `frames` of the callback buffer at `from` into the buffer at `to`, mixed
/// where `mix`.
fn take_in(os: &mut Os<'_>, from: u32, to: u32, frames: u32, mix: bool) -> Result<(), Fail> {
    let Some(mut scratch) = with(os, |state| state.scratch.take())? else {
        return Ok(());
    };
    let moved = take_in_with(os, &mut scratch, (from, to), frames, mix);
    with(os, |state| state.scratch = Some(scratch))?;
    moved
}

fn take_in_with(
    os: &mut Os<'_>,
    scratch: &mut Scratch,
    (from, to): (u32, u32),
    frames: u32,
    mix: bool,
) -> Result<(), Fail> {
    let mut done = 0;
    while done < frames {
        let count = (frames - done).min(len32(CHUNK)) as usize;
        let offset = done * FRAME_BYTES;
        let (incoming, existing) = (&mut scratch.frames[..count], &mut scratch.words[..count]);
        os.read_words(from + offset, incoming)?;
        if mix {
            os.read_words(to + offset, existing)?;
            for (word, &frame) in existing.iter_mut().zip(incoming.iter()) {
                *word = mixed(*word, frame);
            }
            os.write_words(to + offset, existing)?;
        } else {
            os.write_words(to + offset, incoming)?;
        }
        done += len32(count);
    }
    Ok(())
}

/// The driver routine, for guest code that calls `SharedSound` as a linear
/// handler: R1 to R2 the buffer, R3 its state, R4 the rate.
fn driver_routine(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    fill(os, regs.r[1], regs.r[2], regs.r[3], regs.r[4])
}

/// The callback: the callback handlers, then the process handlers, called
/// into the callback buffer for the next buffer to take in.
fn callback_routine(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    let buffer = with(os, |state| {
        state.callback_requested = false;
        state.callback_buffer
    })?;
    let config = dma::config(os);
    let (frames, rate) = (u32::from(config.samples), config.rate().per_1024);
    let end = buffer + frames * FRAME_BYTES;
    let mut flags = 0;
    for kind in [CALL_BACK, PROCESS] {
        flags = call_handlers(os, kind, (buffer, end), flags, rate, Entry::SupervisorIrq)?;
    }
    if flags & MIX != 0 {
        with(os, |state| state.callback_filled = frames)?;
    }
    Ok(())
}

/// The halves of a frame word, right then left.
const fn halves(word: u32) -> [i16; 2] {
    let [left, right] = crate::convert::split(word);
    [right, left]
}

const fn joined([right, left]: [i16; 2]) -> u32 {
    crate::convert::join([left, right])
}

/// `sample` scaled by the low sixteen bits of `by`.
const fn scale(sample: i16, by: u32) -> i16 {
    crate::convert::saturated((sample as i32 * (by & 0xFFFF).cast_signed()) >> 16)
}

/// `frame` scaled half by half by `volume`'s halves.
const fn scaled(frame: u32, volume: u32) -> u32 {
    let [right, left] = halves(frame);
    joined([scale(right, volume), scale(left, volume >> 16)])
}

/// Two frames added, each half saturating.
const fn mixed(a: u32, b: u32) -> u32 {
    let ([ar, al], [br, bl]) = (halves(a), halves(b));
    joined([ar.saturating_add(br), al.saturating_add(bl)])
}

/// `frame` put over `existing` as `flags` say.
fn put(existing: u32, frame: u32, flags: u32, volume: u32) -> u32 {
    let frame = if flags & SCALED != 0 {
        scaled(frame, volume)
    } else {
        frame
    };
    if flags & MIX != 0 {
        mixed(existing, frame)
    } else {
        frame
    }
}

/// The silence routine: zeros over R1 to R2, or nothing where mixing.
fn silence_routine(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (out, end, flags) = (regs.r[1], regs.r[2], regs.r[3]);
    let length = end.saturating_sub(out) & !(FRAME_BYTES - 1);
    if flags & MIX == 0 {
        os.fill(out, length, 0)?;
    }
    regs.r[0] = flags | 1;
    regs.r[1] = out + length;
    Ok(())
}

/// The data routine's registers.
#[derive(Clone, Copy)]
struct DataCall {
    out: u32,
    end: u32,
    flags: u32,
    src: u32,
    src_end: u32,
    step: u32,
    volume: u32,
    accumulator: u32,
}

/// The data routine: R4 to R5 stepped by R6 into R1 to R2, as R3 says, from
/// R9's fraction.
fn data_routine(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let call = DataCall {
        out: regs.r[1],
        end: regs.r[2],
        flags: regs.r[3],
        src: regs.r[4],
        src_end: regs.r[5],
        step: regs.r[6],
        volume: regs.r[7],
        accumulator: regs.r[9],
    };
    let (out, src, accumulator) = if call.flags & MUTED != 0 {
        silence_routine(os, regs)?;
        (regs.r[1], call.src, call.accumulator)
    } else {
        step_through(os, call)?
    };
    regs.r[0] = call.flags | 1;
    regs.r[1] = out;
    regs.r[4] = src;
    regs.r[9] = accumulator;
    Ok(())
}

/// The outputs before the stepping from `accumulator` by `step` reads past
/// `available` frames or takes more than [`IN_CHUNK`], at most `most`.
fn outputs(most: u64, available: u64, accumulator: u64, step: u64) -> u64 {
    if available == 0 {
        return 0;
    }
    if step == 0 {
        return most;
    }
    let reach = available << STEP_SHIFT;
    let readable = if reach > accumulator {
        (reach - accumulator - 1) / step + 1
    } else {
        0
    };
    let room = ((IN_CHUNK as u64) << STEP_SHIFT).saturating_sub(accumulator) / step;
    most.min(readable).min(room)
}

/// The stepping run over the call's buffers: where the output, the source
/// and the fraction end.
fn step_through(os: &mut Os<'_>, call: DataCall) -> Result<(u32, u32, u32), Fail> {
    let Some(mut scratch) = with(os, |state| state.scratch.take())? else {
        return Ok((call.out, call.src, call.accumulator));
    };
    let mut conversion = if call.step == UNITY || call.step == 0 {
        None
    } else {
        with(os, |state| match state.calling {
            Some(number) => state
                .handler(number)
                .and_then(|handler| handler.conversion.take()),
            None => state.loose.take(),
        })?
        .filter(|conversion| conversion.step == call.step)
        .or_else(|| Conversion::new(call.step))
    };
    let stepped = step_with(os, call, &mut scratch, conversion.as_mut());
    with(os, |state| {
        state.scratch = Some(scratch);
        if let Some(conversion) = conversion {
            match state.calling {
                Some(number) => {
                    if let Some(handler) = state.handler(number) {
                        handler.conversion = Some(conversion);
                    }
                }
                None => state.loose = Some(conversion),
            }
        }
    })?;
    stepped
}

fn step_with(
    os: &mut Os<'_>,
    call: DataCall,
    scratch: &mut Scratch,
    mut conversion: Option<&mut Conversion>,
) -> Result<(u32, u32, u32), Fail> {
    let (mut out, mut src, mut accumulator) = (call.out, call.src, u64::from(call.accumulator));
    let step = u64::from(call.step);
    loop {
        let room = u64::from(call.end.saturating_sub(out) / FRAME_BYTES).min(CHUNK as u64);
        let available = u64::from(call.src_end.saturating_sub(src) / FRAME_BYTES);
        let count = outputs(room, available, accumulator, step);
        if count == 0 {
            break;
        }
        let total = accumulator + count * step;
        let consumed = total >> STEP_SHIFT;
        let Ok(n) = usize::try_from(count) else {
            break;
        };
        let frames = &mut scratch.frames[..n];
        let skipped = u32::try_from(accumulator >> STEP_SHIFT).unwrap_or(u32::MAX);
        let first = src.wrapping_add(skipped.wrapping_mul(FRAME_BYTES));
        if call.step == UNITY {
            os.read_words(first, frames)?;
        } else if call.step == 0 {
            let frame = os.read_word(first)?;
            frames.fill(frame);
        } else {
            // The frames a step's whole part passes over are skipped, as
            // stepping skips them.
            let passed = consumed.saturating_sub(u64::from(skipped));
            let real = passed.min(available.saturating_sub(u64::from(skipped))) as usize;
            let bytes = &mut scratch.bytes[..real * FRAME_BYTES as usize];
            os.read_bytes(first, bytes)?;
            let input = &mut scratch.input[..passed as usize * CHANNELS];
            input.fill(0.0);
            decode(SampleFormat::S16, bytes, input);
            let output = &mut scratch.output[..n * CHANNELS];
            output.fill(0.0);
            if let Some(conversion) = conversion.as_deref_mut() {
                conversion.carry(input, output);
            }
            let encoded = &mut scratch.bytes[..n * FRAME_BYTES as usize];
            encode(SampleFormat::S16, output, encoded);
            for (frame, &bytes) in frames.iter_mut().zip(encoded.as_chunks::<4>().0) {
                *frame = u32::from_le_bytes(bytes);
            }
        }
        let existing = &mut scratch.words[..n];
        if call.flags & MIX != 0 {
            os.read_words(out, existing)?;
        }
        for (word, &frame) in existing.iter_mut().zip(frames.iter()) {
            *word = put(*word, frame, call.flags, call.volume);
        }
        os.write_words(out, existing)?;
        out += len32(n) * FRAME_BYTES;
        let consumed = u32::try_from(consumed).unwrap_or(u32::MAX);
        src = src.wrapping_add(consumed.wrapping_mul(FRAME_BYTES));
        accumulator = total & FRACTION;
    }
    Ok((out, src, u32::try_from(accumulator).unwrap_or(0)))
}

#[cfg(test)]
mod tests;
