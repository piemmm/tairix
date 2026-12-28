//! `SoundDMA` 1.72 (PRM 4 and 5a, the Sound system): the buffers the sound
//! system fills, their configuration and rate, the stereo images, the gain,
//! the linear handler, and the buffer fills themselves, as RISC OS 5.30
//! answers them on IOMD — and the bridge to the session's speaker.
//!
//! Each buffer the scheduler is ticked, the channel handler fills the 8-bit
//! buffer, the conversion makes the 16-bit buffer of it, and the linear
//! handler is called on that; mono and oversampling follow, then the
//! speaker. The fills are the sound device's interrupt: due by the
//! speaker's demand while the session has a speaker, so its clock paces the
//! guest's handlers, and by the monotonic clock while it has none. While
//! nothing sounds, and nothing would see a buffer, none is filled.

use alloc::vec::Vec;

use tairix_riscos_kernel::audio::{SoundDevice, Speaker, FRAME_BYTES};
use tairix_riscos_kernel::clock::{Moment, CENTISECOND_NS};
use tairix_riscos_kernel::error::BAD_PARAMETERS;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::module::{Asked, Builtin, Command, Refused, Swis};
use tairix_riscos_kernel::msgtrans::Own;
use tairix_riscos_kernel::os::{len32, Entry, Fail, Os, Regs, Target, Unwind, World};
use tairix_riscos_kernel::service;
use tairix_riscos_kernel::swi::chunk;

use crate::channels::{self, CHANNELS};
use crate::command::{number, on_off, words};
use crate::config::{self, Config, BUFFER_BYTES, MOST_SAMPLES, RATES};
use crate::convert::{self, MOST_GAIN};
use crate::messages::{self, BAD_CHANNEL, BAD_GAIN, BAD_STEREO};
use crate::output::Output;
use crate::{scheduler, shared};

/// Its SWIs, in their chunk's order: RISC OS 5.30's on IOMD, which has no
/// audio controllers.
const NAMES: &[&str] = &[
    "Configure",
    "Enable",
    "Stereo",
    "Speaker",
    "Mode",
    "LinearHandler",
    "SampleRate",
    "ReadSysInfo",
];

/// `Sound_Enable`'s and `Sound_Speaker`'s states.
const OFF: u32 = 1;
const ON: u32 = 2;
/// The stereo position `Sound_Stereo` reads with, and answers for a
/// channel it has not.
const READ_POSITION: i32 = -128;
/// The CMOS byte whose top three bits configure the sound system.
const PRINT_SOUND: u8 = 0x84;
/// The configuration's bits there.
const SYSTEM_SHIFT: u32 = 5;
/// Its oversampling bit, after the shift.
const OVERSAMPLED: u8 = 4;
/// Its 16-bit configuration, after the shift.
const SIXTEEN_BIT: u8 = 1;
/// The most `*Configure SoundSystem` takes as a number.
const MOST_SYSTEM: u32 = 7;
/// `Sound_ReadSysInfo` 1's features: the service calls of rate changes and
/// sound starting and stopping.
const FEATURES: u32 = 1;
/// A linear handler's buffer states.
mod state {
    /// The buffer holds nothing to keep.
    pub(super) const INVALID: u32 = 0;
    /// It holds the 8-bit system's sound.
    pub(super) const CONVERTED: u32 = 1;
    /// It holds silence.
    pub(super) const SILENT: u32 = 2;
}
/// The most buffers one interrupt fills: a tenth of a second at the
/// shortest buffers' fastest rate.
const MOST_FILLS: u64 = 160;
/// The most a late clock makes up, in nanoseconds, past which the fills
/// start afresh: a tenth of a second.
const MOST_BEHIND_NS: u64 = 10 * CENTISECOND_NS;

/// `SoundDMA`.
pub(crate) static SOUND_DMA: Builtin = Builtin {
    title: "SoundDMA",
    help_name: None,
    help_suffix: None,
    bridge: true,
    swis: Some(Swis {
        chunk: chunk::SOUND_DMA,
        prefix: "Sound",
        names: NAMES,
        handler: perform,
    }),
    services: None,
    commands: &[
        Command::new(
            "Audio",
            (1, 1),
            "*Audio turns the sound system on or off.",
            Some("Syntax: *Audio On|Off"),
            audio,
        ),
        Command::configure("SoundSystem", "SoundSystem 8bit | 16bit [oversampled] | <0-7>", sound_system),
        Command::new(
            "SoundGain",
            (1, 1),
            "*SoundGain sets the gain of the 8-bit sound system against the 16-bit one, 0 to 7 in 3 dB steps.",
            Some("Syntax: *SoundGain <0-7>"),
            sound_gain,
        ),
        Command::new(
            "Speaker",
            (1, 1),
            "*Speaker turns the internal speaker on or off.",
            Some("Syntax: *Speaker On|Off"),
            speaker,
        ),
        Command::new(
            "Stereo",
            (2, 2),
            "*Stereo sets a sound channel's place in the stereo image, -127 left to 127 right, 0 the centre.",
            Some("Syntax: *Stereo <channel> <position>"),
            stereo_command,
        ),
    ],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[],
    leaves_frames: false,
    vectors: &[],
    resources: &[messages::RESOURCE],
    code: None,
};

/// The sound device `SoundDMA` attaches.
static DEVICE: SoundDevice = SoundDevice { due, interrupt };

/// The guest code a handler calls: its address and profile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Code {
    address: u32,
    bits: Bits,
}

/// The room a buffer is worked in, held from the module's start so a fill
/// asks for none: the 8-bit buffer's bytes, the 16-bit buffer's words, its
/// frames, their oversampled double, and the bytes played.
struct Scratch {
    bytes: Vec<u8>,
    words: Vec<u32>,
    frames: Vec<[i16; 2]>,
    doubled: Vec<[i16; 2]>,
    played: Vec<u8>,
}

impl Scratch {
    /// Room for the largest buffer, or none where it cannot be had.
    fn new() -> Option<Self> {
        let most = usize::from(MOST_SAMPLES);
        Some(Self {
            bytes: tairix_util::fallible::filled(BUFFER_BYTES as usize, 0)?,
            words: tairix_util::fallible::filled(most, 0)?,
            frames: tairix_util::fallible::filled(most, [0; 2])?,
            doubled: tairix_util::fallible::filled(2 * most, [0; 2])?,
            played: tairix_util::fallible::filled(2 * FRAME_BYTES * most, 0)?,
        })
    }
}

/// When the buffers fall due by the clock.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Clock {
    /// When the count began.
    anchor: Moment,
    /// The buffers filled since.
    filled: u64,
}

impl Clock {
    /// When the next buffer of `config`'s falls due by it.
    fn next(self, config: Config) -> Moment {
        let (num, den) = config.centiseconds();
        let length = (self.filled + 1) * num;
        let part = (length % den * CENTISECOND_NS).div_ceil(den);
        Moment::from_nanos(self.anchor.nanos() + length / den * CENTISECOND_NS + part)
    }
}

/// Whether buffers fall due, and how the last fared.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Playing {
    /// Nothing sounds.
    Silent,
    /// Sound plays, the last buffer reaching the speaker or none yet tried.
    Heard,
    /// Sound plays, but the last buffer could not reach the speaker: paced
    /// by the clock, as with no speaker, until one does.
    Unheard,
}

/// Due already, whenever now is.
const AT_ONCE: Moment = Moment::START;

/// When the next buffer falls due while sound plays: at once while the
/// speaker wants sound and heard the last; by the `clock` while there is no
/// speaker, or the last buffer could not reach it; not while the speaker
/// wants nothing more yet.
fn falls_due(
    speaker: Option<Speaker>,
    heard: bool,
    clock: Clock,
    config: Config,
) -> Option<Moment> {
    match speaker {
        Some(speaker) if heard => (speaker.wanted > 0).then_some(AT_ONCE),
        _ => Some(clock.next(config)),
    }
}

/// What `Sound_Mode` sets.
#[derive(Clone, Copy)]
struct Mode {
    oversample: bool,
    mono: bool,
}

/// What the module keeps.
pub(crate) struct Dma {
    config: Config,
    handler: Option<Code>,
    scheduler: Option<Code>,
    enabled: bool,
    stereo: [i32; CHANNELS as usize],
    gain: u8,
    mode: Mode,
    linear: Option<(Code, u32)>,
    /// The configured sound system's low two bits.
    system: u8,
    /// The configuration has changed since the last buffer.
    changed: bool,
    /// The 8-bit and 16-bit buffers.
    eight: u32,
    sixteen: u32,
    clock: Clock,
    /// Whether buffers were falling due when last asked, and whether the
    /// last reached the speaker.
    playing: Playing,
    /// The frame that ended the last buffer, which oversampling starts from.
    last: [i16; 2],
    output: Option<Output>,
    /// The room buffers are worked in; none while a fill holds it.
    scratch: Option<Scratch>,
    own: Own,
}

fn own(world: &mut World) -> Option<&mut Own> {
    world.extension::<Dma>().map(|state| &mut state.own)
}

fn raise(os: &mut Os<'_>, error: tairix_riscos_kernel::error::Error) -> Fail {
    os.own_error(own, error, &[])
}

/// The configuration, or the one a session starts with while `SoundDMA` is
/// not live.
pub(crate) fn config(os: &mut Os<'_>) -> Config {
    os.extension::<Dma>()
        .map(|state| state.config)
        .unwrap_or_default()
}

/// The channel handler at `header` forgotten, where it is `SoundDMA`'s.
pub(crate) fn forget_channel_handler(os: &mut Os<'_>, header: u32) {
    if let Some(state) = os.extension::<Dma>() {
        if state.handler.is_some_and(|code| code.address == header) {
            state.handler = None;
        }
    }
}

/// The scheduler at `header` forgotten, where it is `SoundDMA`'s.
pub(crate) fn forget_scheduler(os: &mut Os<'_>, header: u32) {
    if let Some(state) = os.extension::<Dma>() {
        if state.scheduler.is_some_and(|code| code.address == header) {
            state.scheduler = None;
        }
    }
}

/// Something may sound that did not: the buffers' due time asked again.
pub(crate) fn wake(os: &mut Os<'_>) {
    let _ = due(os);
}

/// The linear handler, if any: its code and parameter.
pub(crate) fn linear_handler(os: &mut Os<'_>) -> Option<(u32, u32)> {
    os.extension::<Dma>()?
        .linear
        .map(|(code, parameter)| (code.address, parameter))
}

fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let block = os.rma_claim(2 * BUFFER_BYTES + 16 + messages::FILE.room())?;
    os.write_word(regs.r[12], block)?;
    let eight = block;
    let sixteen = (block + BUFFER_BYTES + 15) & !15;
    os.fill(eight, BUFFER_BYTES, 0)?;
    let own = messages::FILE.place(os, block + 2 * BUFFER_BYTES + 16)?;
    let scratch = Scratch::new().ok_or_else(|| os.no_memory())?;
    let system = os.read_cmos(PRINT_SOUND)? >> SYSTEM_SHIFT;
    os.hold_extension(Dma {
        config: Config::default(),
        handler: None,
        scheduler: None,
        enabled: true,
        stereo: [0; CHANNELS as usize],
        gain: 0,
        mode: Mode {
            oversample: system & OVERSAMPLED != 0,
            mono: false,
        },
        linear: None,
        system: system & 3,
        changed: false,
        eight,
        sixteen,
        clock: Clock::default(),
        playing: Playing::Silent,
        last: [0; 2],
        output: None,
        scratch: Some(scratch),
        own,
    })?;
    os.attach_sound(&DEVICE);
    crate::issue_sound(os, &[service::sound::DMA_STARTING])
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    crate::issue_sound(os, &[service::sound::DMA_DYING])?;
    os.detach_sound();
    os.hush();
    os.close_own(own)?;
    os.release_extension::<Dma>();
    Ok(())
}

fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match offset {
        0 => configure(os, regs),
        1 => enable(os, regs),
        2 => stereo(os, regs),
        3 => {
            regs.r[0] = ON;
            Ok(())
        }
        4 => mode(os, regs),
        5 => linear(os, regs),
        6 => sample_rate(os, regs),
        7 => read_sys_info(regs),
        _ => Ok(()),
    }
}

/// The state, or the error of a module with none.
fn state<'a>(os: &'a mut Os<'_>) -> Result<&'a mut Dma, Fail> {
    if os.extension::<Dma>().is_none() {
        return Err(os.no_memory());
    }
    os.extension::<Dma>().ok_or(Fail::Error(0))
}

/// The configuration made `next`: `Service_Sound` 8 where the rate or the
/// buffer changed, the next buffer told of any change.
fn reconfigure(os: &mut Os<'_>, next: Config) -> Result<(), Fail> {
    let before = state(os)?.config;
    if next == before {
        return Ok(());
    }
    let dma = state(os)?;
    dma.config = next;
    dma.changed = true;
    if next.rate != before.rate {
        dma.output = None;
    }
    if next.rate != before.rate || next.samples != before.samples {
        crate::issue_sound(
            os,
            &[
                service::sound::CONFIG_CHANGING,
                next.rate().per_1024,
                u32::from(next.samples),
            ],
        )?;
    }
    Ok(())
}

/// `Sound_Configure`: the channels, samples, period, channel handler and
/// scheduler set where not nought, R0 to R4 what they were.
fn configure(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let bits = os.caller_bits();
    let dma = state(os)?;
    let before = dma.config;
    let previous = [
        u32::from(before.channels),
        u32::from(before.samples),
        before.rate().period,
        dma.handler.map_or(0, |code| code.address),
        dma.scheduler.map_or(0, |code| code.address),
    ];
    let channels = if regs.r[0] == 0 {
        before.channels
    } else {
        config::channels(regs.r[0])
    };
    let requested = if regs.r[1] == 0 {
        u32::from(before.samples)
    } else {
        regs.r[1]
    };
    let rate = if regs.r[2] == 0 {
        before.rate
    } else {
        config::nearest(regs.r[2].cast_signed())
    };
    if regs.r[3] != 0 {
        dma.handler = Some(Code {
            address: regs.r[3],
            bits,
        });
    }
    if regs.r[4] != 0 {
        dma.scheduler = Some(Code {
            address: regs.r[4],
            bits,
        });
    }
    let next = Config {
        channels,
        samples: config::samples(requested, channels),
        rate,
    };
    regs.r[..5].copy_from_slice(&previous);
    reconfigure(os, next)?;
    wake(os);
    Ok(())
}

/// `Sound_Enable`: 1 off, 2 on, anything else reading; R0 the state before.
/// Turning sound on is told before its first buffer, off after its last.
fn enable(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let dma = state(os)?;
    let before = dma.enabled;
    let after = match regs.r[0] {
        OFF => false,
        ON => true,
        _ => before,
    };
    dma.enabled = after;
    regs.r[0] = if before { ON } else { OFF };
    match (before, after) {
        (false, true) => {
            crate::issue_sound(os, &[service::sound::ENABLED])?;
            wake(os);
        }
        (true, false) => {
            crate::issue_sound(os, &[service::sound::DISABLED])?;
            os.hush();
        }
        _ => {}
    }
    Ok(())
}

/// `Sound_Stereo`: channel R0's position set to R1's, and the channels a
/// whole configuration's width on from it; R1 the position before.
fn stereo(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let dma = state(os)?;
    let channel = regs.r[0];
    if !(1..=CHANNELS).contains(&channel) {
        regs.r[1] = READ_POSITION.cast_unsigned();
        return Ok(());
    }
    let index = (channel - 1) as usize;
    let before = dma.stereo[index];
    let wanted = regs.r[1].cast_signed();
    if (-127..=127).contains(&wanted) {
        let width = usize::from(dma.config.channels);
        for slot in dma.stereo.iter_mut().skip(index).step_by(width) {
            *slot = wanted;
        }
    }
    regs.r[1] = before.cast_unsigned();
    Ok(())
}

/// `Sound_Mode`: 0 reads the 16-bit system's configuration, 1 sets
/// oversampling and 3 mono, each R1 the state before; others change nothing.
fn mode(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let dma = state(os)?;
    match regs.r[0] {
        0 => {
            regs.r[0] = 1;
            regs.r[1] = u32::from(dma.system)
                | (u32::from(dma.mode.oversample) << 4)
                | (u32::from(dma.mode.mono) << 5);
        }
        1 => {
            let before = dma.mode.oversample;
            dma.mode.oversample = regs.r[1] != 0;
            regs.r[1] = u32::from(before);
            if before != dma.mode.oversample {
                dma.changed = true;
                dma.output = None;
            }
        }
        3 => {
            let before = dma.mode.mono;
            dma.mode.mono = regs.r[1] != 0;
            regs.r[1] = u32::from(before);
        }
        _ => {}
    }
    Ok(())
}

/// `Sound_LinearHandler`: 0 reads the linear handler, 1 sets it, each
/// answering the one before; others change nothing.
fn linear(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let bits = os.caller_bits();
    let dma = state(os)?;
    let before = dma.linear;
    match regs.r[0] {
        0 => {}
        1 => {
            dma.linear = (regs.r[1] != 0).then_some((
                Code {
                    address: regs.r[1],
                    bits,
                },
                regs.r[2],
            ));
        }
        _ => return Ok(()),
    }
    [regs.r[1], regs.r[2]] =
        before.map_or([0, u32::MAX], |(code, parameter)| [code.address, parameter]);
    wake(os);
    Ok(())
}

/// The rate index `Sound_SampleRate` takes, 1 to 21, as an index into
/// [`RATES`].
fn rate_index(index: u32) -> Option<usize> {
    let index = usize::try_from(index).ok()?;
    (1..=RATES.len()).contains(&index).then(|| index - 1)
}

/// `Sound_SampleRate`: 0 the rates' count, 1 the current, 2 one rate, 3 a
/// rate set.
fn sample_rate(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let current = state(os)?.config;
    match regs.r[0] {
        0 => regs.r[1] = len32(RATES.len()),
        1 => {
            regs.r[1] = len32(current.rate) + 1;
            regs.r[2] = current.rate().per_1024;
        }
        2 => {
            let index = rate_index(regs.r[1]).ok_or_else(|| os.error(BAD_PARAMETERS))?;
            regs.r[2] = RATES[index].per_1024;
        }
        3 => {
            let index = rate_index(regs.r[1]).ok_or_else(|| os.error(BAD_PARAMETERS))?;
            regs.r[1] = len32(current.rate) + 1;
            regs.r[2] = current.rate().per_1024;
            reconfigure(
                os,
                Config {
                    rate: index,
                    ..current
                },
            )?;
        }
        _ => return Err(os.error(BAD_PARAMETERS)),
    }
    Ok(())
}

/// `Sound_ReadSysInfo`: 0 and 1 answered, others left as they came.
#[expect(clippy::unnecessary_wraps, reason = "a SWI's signature")]
fn read_sys_info(regs: &mut Regs) -> Result<(), Fail> {
    match regs.r[0] {
        0 => [regs.r[0], regs.r[1]] = [0, 0],
        1 => [regs.r[0], regs.r[1]] = [0, FEATURES],
        _ => {}
    }
    Ok(())
}

/// Whether anything would see the next buffer: a sounding channel, a
/// scheduled event or running beat, a handler RISC OS would call.
fn audible(os: &mut Os<'_>) -> bool {
    let Some(dma) = os.extension::<Dma>() else {
        return false;
    };
    let (handler, scheduler, linear, channels) =
        (dma.handler, dma.scheduler, dma.linear, dma.config.channels);
    let own_handler = channels::header(os);
    let handler_sounds = match handler {
        None => false,
        Some(code) if Some(code.address) == own_handler => channels::sounding(os, channels),
        Some(_) => true,
    };
    let scheduler_sounds = match scheduler {
        None => false,
        Some(code) if Some(code.address) == scheduler::header(os) => scheduler::pending(os),
        Some(_) => true,
    };
    let linear_sounds = match linear {
        None => false,
        Some((code, _)) if Some(code.address) == shared::driver(os) => shared::handling(os),
        Some(_) => true,
    };
    handler_sounds || scheduler_sounds || linear_sounds
}

/// Whether anything sounds, the clock anchored afresh where sound starts.
fn sounding(os: &mut Os<'_>) -> Option<bool> {
    let enabled = os.extension::<Dma>()?.enabled;
    let sounding = enabled && audible(os);
    let now = os.moment();
    let dma = os.extension::<Dma>()?;
    match (sounding, dma.playing) {
        (true, Playing::Silent) => {
            dma.clock = Clock {
                anchor: now,
                filled: 0,
            };
            dma.playing = Playing::Heard;
        }
        (false, _) => dma.playing = Playing::Silent,
        (true, Playing::Heard | Playing::Unheard) => {}
    }
    Some(sounding)
}

/// When the next buffer falls due, as [`falls_due`] has it; never while
/// nothing sounds.
fn due(os: &mut Os<'_>) -> Option<Moment> {
    if !sounding(os)? {
        return None;
    }
    let speaker = os.speaker();
    let dma = os.extension::<Dma>()?;
    let heard = dma.playing == Playing::Heard;
    falls_due(speaker, heard, dma.clock, dma.config)
}

/// The buffers due filled. None is begun while one is being filled, as the
/// DMA raises no interrupt until its buffer is done: guest code a fill calls
/// may enable interrupts, and the fill it interrupted catches up on what fell
/// due meanwhile.
fn interrupt(os: &mut Os<'_>) -> Result<(), Unwind> {
    if os
        .extension::<Dma>()
        .is_some_and(|dma| dma.scratch.is_none())
    {
        return Ok(());
    }
    let now = os.moment();
    for _ in 0..MOST_FILLS {
        let Some(dma) = os.extension::<Dma>() else {
            break;
        };
        let next = dma.clock.next(dma.config);
        if now.nanos().saturating_sub(next.nanos()) > MOST_BEHIND_NS {
            dma.clock = Clock {
                anchor: now,
                filled: 0,
            };
        }
        match due(os) {
            Some(at) if at <= now => {}
            _ => break,
        }
        if let Err(Fail::Unwind(unwind)) = fill(os) {
            return Err(unwind);
        }
        if let Some(dma) = os.extension::<Dma>() {
            dma.clock.filled += 1;
        }
    }
    // A speaker that wants nothing yet is no silence: only nothing sounding is.
    if sounding(os) == Some(false) {
        os.hush();
    }
    Ok(())
}

/// One buffer filled and played, worked in the module's scratch, which a
/// fill borrows for its length.
fn fill(os: &mut Os<'_>) -> Result<(), Fail> {
    let Some(mut scratch) = state(os)?.scratch.take() else {
        return Ok(());
    };
    let filled = fill_in(os, &mut scratch);
    if let Some(dma) = os.extension::<Dma>() {
        dma.scratch = Some(scratch);
    }
    filled
}

/// One buffer filled and played in `scratch`.
fn fill_in(os: &mut Os<'_>, scratch: &mut Scratch) -> Result<(), Fail> {
    let dma = state(os)?;
    let config = dma.config;
    let changed = core::mem::take(&mut dma.changed);
    let (handler, scheduler, linear) = (dma.handler, dma.scheduler, dma.linear);
    let (eight, sixteen, gain, stereo) = (dma.eight, dma.sixteen, dma.gain, dma.stereo);
    let oversampled = config.oversampled(dma.mode.oversample);
    if let Some(code) = scheduler {
        if Some(code.address) == scheduler::header(os) {
            scheduler::tick(os)?;
        } else {
            let entry = os.read_word(code.address)?;
            let mut regs = Regs::default();
            regs.r[12] = code.address;
            call(os, entry, code.bits, &mut regs)?;
        }
    }
    let length = config.buffer_bytes();
    let samples = usize::from(config.samples);
    let words = &mut scratch.words[..samples];
    words.fill(0);
    let mut buffer_state = state::INVALID;
    if let Some(code) = handler {
        let mut regs = Regs::default();
        regs.r[4] = length;
        regs.r[6] = config.word(oversampled, changed);
        regs.r[8] = config.rate().period;
        regs.r[9] = code.address;
        regs.r[10] = eight + length;
        regs.r[11] = u32::from(config.channels);
        regs.r[12] = eight;
        if Some(code.address) == channels::header(os) {
            channels::fill(os, &regs)?;
        } else {
            let entry = os.read_word(code.address)?;
            call(os, entry, code.bits, &mut regs)?;
        }
        let bytes = &mut scratch.bytes[..length as usize];
        os.read_bytes(eight, bytes)?;
        buffer_state = if convert::convert(bytes, config.channels, &stereo, gain, words) {
            state::CONVERTED
        } else {
            state::SILENT
        };
    }
    if let Some((code, parameter)) = linear {
        let rate = config.rate().per_1024;
        let end = sixteen + shared::FRAME_BYTES * u32::from(config.samples);
        if Some(code.address) == shared::driver(os) {
            if shared::handling(os) {
                os.write_words(sixteen, words)?;
                shared::fill(os, sixteen, end, buffer_state, rate)?;
                os.read_words(sixteen, words)?;
            }
        } else {
            os.write_words(sixteen, words)?;
            let mut regs = Regs::default();
            regs.r[..5].copy_from_slice(&[parameter, sixteen, end, buffer_state, rate]);
            call(os, code.address, code.bits, &mut regs)?;
            os.read_words(sixteen, words)?;
        }
    }
    speak(os, scratch, samples, config, oversampled);
    Ok(())
}

/// Guest code at `address` under `bits` called in IRQ mode with `regs`.
fn call(os: &mut Os<'_>, address: u32, bits: Bits, regs: &mut Regs) -> Result<(), Fail> {
    os.call(Target { address, bits }, regs, Entry::Irq)?;
    Ok(())
}

/// The buffer's first `samples` words in `scratch` mixed down where mono,
/// oversampled where it is, and played through the speaker, if the session
/// has one.
fn speak(
    os: &mut Os<'_>,
    scratch: &mut Scratch,
    samples: usize,
    config: Config,
    oversampled: bool,
) {
    let Some(speaker) = os.speaker() else {
        return;
    };
    let Some(dma) = os.extension::<Dma>() else {
        return;
    };
    let frames = &mut scratch.frames[..samples];
    for (frame, &word) in frames.iter_mut().zip(&scratch.words[..samples]) {
        *frame = convert::split(word);
    }
    if dma.mode.mono {
        convert::mono(frames);
    }
    let (num, den) = config.rate().hz;
    let (played, from): (&[[i16; 2]], (u32, u32)) = if oversampled {
        let doubled = &mut scratch.doubled[..2 * samples];
        convert::oversample(frames, &mut dma.last, doubled);
        (doubled, (2 * num, den))
    } else {
        dma.last = frames.last().copied().unwrap_or_default();
        (frames, (num, den))
    };
    let bytes = &mut scratch.played[..FRAME_BYTES * played.len()];
    for (pair, frame) in bytes
        .as_chunks_mut::<FRAME_BYTES>()
        .0
        .iter_mut()
        .zip(played)
    {
        let ([l0, l1], [r0, r1]) = (frame[0].to_le_bytes(), frame[1].to_le_bytes());
        *pair = [l0, l1, r0, r1];
    }
    if !dma
        .output
        .as_ref()
        .is_some_and(|output| output.carries(from, speaker.rate))
    {
        dma.output = Output::new(from, speaker.rate);
    }
    let heard = match dma.output.take() {
        Some(mut output) => {
            let played = output.play(os, bytes);
            if let Some(dma) = os.extension::<Dma>() {
                dma.output = Some(output);
            }
            played
        }
        None => false,
    };
    if let Some(dma) = os.extension::<Dma>() {
        dma.playing = if heard {
            Playing::Heard
        } else {
            Playing::Unheard
        };
    }
}

/// `*Audio`: the sound system on or off.
fn audio(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let words = words(os, regs.r[0], usize::MAX)?;
    let on = words
        .first()
        .and_then(|word| on_off(word))
        .ok_or_else(|| raise(os, messages::BAD_PARAMETERS))?;
    let mut enable_regs = Regs::default();
    enable_regs.r[0] = if on { ON } else { OFF };
    enable(os, &mut enable_regs)
}

/// `*Speaker`: accepted, as RISC OS 5.30 on IOMD accepts it, to no effect.
fn speaker(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let words = words(os, regs.r[0], usize::MAX)?;
    words
        .first()
        .and_then(|word| on_off(word))
        .map(|_| ())
        .ok_or_else(|| raise(os, messages::BAD_PARAMETERS))
}

/// `*Stereo`: a channel's stereo position.
fn stereo_command(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let words = words(os, regs.r[0], usize::MAX)?;
    let mut values = [0i64; 2];
    for (value, word) in values.iter_mut().zip(&words) {
        *value = number(word).ok_or_else(|| raise(os, messages::BAD_PARAMETERS))?;
    }
    let [channel, position] = values;
    if !(1..=i64::from(CHANNELS)).contains(&channel) {
        return Err(raise(os, BAD_CHANNEL));
    }
    if !(-127..=127).contains(&position) {
        return Err(raise(os, BAD_STEREO));
    }
    let mut stereo_regs = Regs::default();
    stereo_regs.r[0] = u32::try_from(channel).map_err(|_| raise(os, BAD_CHANNEL))?;
    stereo_regs.r[1] = i32::try_from(position)
        .map_err(|_| raise(os, BAD_STEREO))?
        .cast_unsigned();
    stereo(os, &mut stereo_regs)
}

/// `*SoundGain`: the 8-bit system's gain.
fn sound_gain(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let words = words(os, regs.r[0], usize::MAX)?;
    let gain = words
        .first()
        .and_then(|word| {
            let (value, used) =
                tairix_obey::number::read_unsigned(word, tairix_obey::number::Reading::plain(10))
                    .ok()?;
            (used == word.len()).then_some(value)
        })
        .ok_or_else(|| raise(os, messages::BAD_PARAMETERS))?;
    let gain = u8::try_from(gain)
        .ok()
        .filter(|&gain| gain <= MOST_GAIN)
        .ok_or_else(|| raise(os, BAD_GAIN))?;
    state(os)?.gain = gain;
    Ok(())
}

/// `*Configure SoundSystem`: the configured sound system, read at the next
/// start.
fn sound_system(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let cmos = os.read_cmos(PRINT_SOUND)?;
    let low = cmos & ((1 << SYSTEM_SHIFT) - 1);
    match Asked::of(regs.r[0]) {
        Asked::Syntax => os.write_line(b"SoundSystem 8bit | 16bit [oversampled] | <0-7>"),
        Asked::Status => {
            let system = cmos >> SYSTEM_SHIFT;
            let mut value = alloc::string::String::from(if system & 3 == SIXTEEN_BIT {
                "16bit"
            } else {
                "8bit"
            });
            if system & OVERSAMPLED != 0 {
                value.push_str(" oversampled");
            }
            os.write_status(b"SoundSystem", value.as_bytes(), b"\n\r")
        }
        Asked::Set(tail) => {
            let words = words(os, tail, usize::MAX)?;
            let system = match words.as_slice() {
                [word] if word.eq_ignore_ascii_case(b"8bit") => 0,
                [word] if word.eq_ignore_ascii_case(b"16bit") => SIXTEEN_BIT,
                [word, quality]
                    if word.eq_ignore_ascii_case(b"16bit")
                        && quality.eq_ignore_ascii_case(b"oversampled") =>
                {
                    SIXTEEN_BIT | OVERSAMPLED
                }
                [word] => {
                    let value = number(word).ok_or(Refused::NumberNeeded.fail())?;
                    u8::try_from(value)
                        .ok()
                        .filter(|&value| u32::from(value) <= MOST_SYSTEM)
                        .ok_or(Refused::TooBig.fail())?
                }
                _ => return Err(Refused::NumberNeeded.fail()),
            };
            os.write_cmos(PRINT_SOUND, low | system << SYSTEM_SHIFT)
        }
    }
}

#[cfg(test)]
mod tests;
