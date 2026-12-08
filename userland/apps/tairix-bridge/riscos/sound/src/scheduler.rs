//! `SoundScheduler` 1.34 (PRM 4, the Sound system): the queue of sound calls,
//! the tempo and the beat counter, as RISC OS 5.30 answers them.
//!
//! The queue holds [`ROOM`] units: an event takes one and each time events
//! share two more, so how events cluster changes how many fit, while
//! `Sound_QFree` counts [`GUARANTEED`] less the events queued however they
//! cluster. Times are whole beats. With the beat counter on, a period counts
//! from the last bar's start, and a time already past falls due at the next
//! buffer. A time of −1 joins the last event queued; −2 joins the end of the
//! queue, so it waits behind whatever was queued before it.
//!
//! Each buffer advances time by the tempo, in 1/4096ths of a beat. Under
//! automatic tuning that is the tempo times the buffer's length in
//! centiseconds, the fraction carried, with more than [`MOST_BEATS`] whole
//! beats taken as that many and the fraction dropped; under manual tuning it
//! is the tempo itself, through a 16-bit accumulator.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::module::{Builtin, Command, Services, Swis};
use tairix_riscos_kernel::msgtrans::Own;
use tairix_riscos_kernel::os::{len32, quietly, Entry, Fail, Os, Regs, Target, Unwind, World};
use tairix_riscos_kernel::service;
use tairix_riscos_kernel::swi::{chunk, sound, X};

use crate::config::Config;
use crate::messages::{self, BAD_CHANNEL, BAD_PARAMETERS};
use crate::{command, dma};

/// Its SWIs, in their chunk's order.
const NAMES: &[&str] = &[
    "QInit",
    "QSchedule",
    "QRemove",
    "QFree",
    "QSDispatch",
    "QTempo",
    "QBeat",
    "QInterface",
];

/// The units the queue holds.
const ROOM: u32 = 444;
/// The units a time takes besides its events.
const GROUP_UNITS: u32 = 2;
/// The most events the queue can hold: all at one time.
const MOST_EVENTS: usize = (ROOM - GROUP_UNITS) as usize;
/// The events `Sound_QFree` counts as guaranteed.
const GUARANTEED: i32 = 111;
/// The tempo a queue starts at: a beat a centisecond.
const DEFAULT_TEMPO: u32 = 0x1000;
/// The most a tempo is.
const MOST_TEMPO: u32 = 0xFFFF;
/// A beat's fraction bits.
const BEAT_SHIFT: u32 = 12;
const FRACTION: u32 = (1 << BEAT_SHIFT) - 1;
/// The most whole beats one buffer advances time by under automatic tuning.
const MOST_BEATS: u32 = 15;
/// Manual tuning's accumulator.
const MANUAL_ACCUMULATOR: u32 = 0xFFFF;
/// A bar's length is kept in sixteen bits.
const BAR_BITS: u32 = 0xFFFF;
/// `Sound_QSchedule`'s times that are not periods.
const WITH_PREVIOUS: u32 = u32::MAX;
const AT_ONCE: u32 = u32::MAX - 1;
/// The code field of a SWI event: the instruction's opcode bits.
const SWI_BITS: u32 = 0x0F00_0000;
/// A SWI's number in its instruction.
const SWI_NUMBER: u32 = 0x00FF_FFFF;
/// `*QSound`'s numbers, and the channels it takes.
const Q_SOUND_WORDS: usize = 5;
const CHANNELS: core::ops::RangeInclusive<u32> = 1..=crate::channels::CHANNELS;

/// `SoundScheduler`.
pub(crate) static SOUND_SCHEDULER: Builtin = Builtin {
    title: "SoundScheduler",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: Some(Swis {
        chunk: chunk::SOUND_SCHEDULER,
        prefix: "Sound",
        names: NAMES,
        handler: perform,
    }),
    services: Some(Services {
        numbers: &[service::SOUND],
        handler: on_service,
    }),
    commands: &[
        Command::new(
            "QSound",
            (5, 5),
            "*QSound queues a sound a number of beats on.",
            Some("Syntax: *QSound <channel> <amplitude> <pitch> <duration> <beats>"),
            q_sound,
        ),
        Command::new(
            "Tempo",
            (1, 1),
            "*Tempo sets the tempo the queue's beats pass at, &1000 a beat a centisecond.",
            Some("Syntax: *Tempo <tempo>"),
            tempo_command,
        ),
    ],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &[scheduler_routine],
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: None,
};

/// A queued call: its code word, the two values it is given, and the
/// profile of the code that queued it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Event {
    code: u32,
    values: [u32; 2],
    bits: Bits,
}

/// An event in the queue: when it falls due and the group of events due
/// with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Queued {
    at: u64,
    group: u32,
    event: Event,
}

/// When `Sound_QSchedule` puts an event.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum When {
    /// A period in beats from now, or from the bar's start with the counter
    /// on.
    Period(i32),
    /// With the last event queued.
    WithPrevious,
    /// At the end of the queue, due now.
    AtOnce,
}

impl When {
    const fn of(period: u32) -> Self {
        match period {
            WITH_PREVIOUS => Self::WithPrevious,
            AT_ONCE => Self::AtOnce,
            period => Self::Period(period.cast_signed()),
        }
    }
}

/// What the module keeps.
pub(crate) struct Scheduler {
    workspace: u32,
    tempo: u32,
    /// The fraction of a beat carried between buffers, in 1/4096ths.
    fraction: u32,
    /// Whole beats since the module started.
    now: u64,
    /// The bar's length, nought with the counter off; the beat within it;
    /// when the bar began.
    bar: u32,
    beat: u32,
    bar_start: u64,
    queue: VecDeque<Queued>,
    groups: u32,
    next_group: u32,
    /// The group the last event joined, and its time.
    last: Option<(u32, u64)>,
    /// The events a buffer dispatches, set aside so what they queue waits for
    /// the next buffer; room for every event is held from the start.
    due: Vec<Event>,
    /// Whether durations follow the buffer's length, as automatic tuning
    /// keeps them.
    automatic: bool,
    own: Own,
}

impl Scheduler {
    fn units(&self) -> u32 {
        len32(self.queue.len()) + GROUP_UNITS * self.groups
    }

    /// The queue emptied, the tempo its default and the counter off.
    fn reset(&mut self) {
        self.queue.clear();
        self.groups = 0;
        self.last = None;
        self.tempo = DEFAULT_TEMPO;
        self.stop_counter();
    }

    fn stop_counter(&mut self) {
        self.bar = 0;
        self.beat = 0;
        self.fraction = 0;
    }

    /// `event` queued as `when` says: whether it fitted.
    fn schedule(&mut self, when: When, event: Event) -> bool {
        match when {
            When::WithPrevious => match self.last {
                Some((group, at)) if self.queue.iter().any(|queued| queued.group == group) => {
                    self.join(group, at, event)
                }
                Some((_, at)) => self.timed(at, event),
                None => self.timed(self.now, event),
            },
            When::AtOnce => self.tail(event),
            When::Period(period) => {
                let base = if self.bar == 0 {
                    self.now
                } else {
                    self.bar_start
                };
                self.timed(base.saturating_add_signed(i64::from(period)), event)
            }
        }
    }

    /// `event` at `at`, with the events already due then or in a time of its
    /// own before the first that falls due later.
    fn timed(&mut self, at: u64, event: Event) -> bool {
        if let Some(queued) = self.queue.iter().find(|queued| queued.at == at) {
            let group = queued.group;
            return self.join(group, at, event);
        }
        let place = self
            .queue
            .iter()
            .position(|queued| queued.at > at)
            .unwrap_or(self.queue.len());
        self.open(place, at, event)
    }

    /// `event` at the end of the queue in a group of its own, due now.
    fn tail(&mut self, event: Event) -> bool {
        let place = self.queue.len();
        self.open(place, self.now, event)
    }

    /// `event` after the last of `group`'s events.
    fn join(&mut self, group: u32, at: u64, event: Event) -> bool {
        if self.units() + 1 > ROOM {
            return false;
        }
        let place = self
            .queue
            .iter()
            .rposition(|queued| queued.group == group)
            .map_or(self.queue.len(), |last| last + 1);
        self.queue.insert(place, Queued { at, group, event });
        self.last = Some((group, at));
        true
    }

    /// `event` opening a group of its own at `place`.
    fn open(&mut self, place: usize, at: u64, event: Event) -> bool {
        if self.units() + 1 + GROUP_UNITS > ROOM {
            return false;
        }
        let group = self.next_group;
        self.next_group = self.next_group.wrapping_add(1);
        self.queue.insert(place, Queued { at, group, event });
        self.groups += 1;
        self.last = Some((group, at));
        true
    }

    /// A buffer's advance of time under `config`, and the beat counter with
    /// it.
    fn advance(&mut self, config: &Config) {
        let beats = if self.automatic {
            let (length, per) = config.centiseconds();
            let step = u64::from(self.tempo) * length / per;
            let total = u64::from(self.fraction) + step;
            let whole = total >> BEAT_SHIFT;
            if whole > u64::from(MOST_BEATS) {
                self.fraction = 0;
                MOST_BEATS
            } else {
                self.fraction = u32::try_from(total & u64::from(FRACTION)).unwrap_or(0);
                u32::try_from(whole).unwrap_or(MOST_BEATS)
            }
        } else {
            let total = (self.fraction + self.tempo) & MANUAL_ACCUMULATOR;
            self.fraction = total & FRACTION;
            total >> BEAT_SHIFT
        };
        self.now += u64::from(beats);
        if self.bar != 0 && beats != 0 {
            self.beat += beats;
            if self.beat >= self.bar {
                self.beat = 0;
                self.bar_start = self.now;
            }
        }
    }

    /// The events fallen due, out of the queue and into [`Self::due`].
    fn take_due(&mut self) {
        self.due.clear();
        while self
            .queue
            .front()
            .is_some_and(|queued| queued.at <= self.now)
        {
            let Some(queued) = self.queue.pop_front() else {
                break;
            };
            if self
                .queue
                .front()
                .is_none_or(|next| next.group != queued.group)
            {
                self.groups -= 1;
            }
            self.due.push(queued.event);
        }
    }
}

fn own(world: &mut World) -> Option<&mut Own> {
    world.extension::<Scheduler>().map(|state| &mut state.own)
}

fn raise(os: &mut Os<'_>, error: tairix_riscos_kernel::error::Error) -> Fail {
    os.own_error(own, error, &[])
}

/// `work` done with the module's state, which is there while it is live.
fn with<T>(os: &mut Os<'_>, work: impl FnOnce(&mut Scheduler) -> T) -> Result<T, Fail> {
    crate::with(os, work)
}

/// The scheduler's header, while the module is live: what `SoundDMA` knows as
/// its own.
pub(crate) fn header(os: &mut Os<'_>) -> Option<u32> {
    os.extension::<Scheduler>().map(|state| state.workspace)
}

/// Whether the next buffer matters to the scheduler: an event queued or the
/// beat counting.
pub(crate) fn pending(os: &mut Os<'_>) -> bool {
    os.extension::<Scheduler>()
        .is_some_and(|state| !state.queue.is_empty() || state.bar != 0)
}

fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let mut queue = VecDeque::new();
    let mut due = Vec::new();
    if queue.try_reserve_exact(MOST_EVENTS).is_err() || due.try_reserve_exact(MOST_EVENTS).is_err()
    {
        return Err(os.no_memory());
    }
    let workspace = os.rma_claim(4 + messages::FILE.room())?;
    os.write_word(regs.r[12], workspace)?;
    let own = messages::FILE.place(os, workspace + 4)?;
    let code = os
        .routine_of(&SOUND_SCHEDULER, 0)
        .ok_or_else(|| os.no_memory())?;
    os.write_word(workspace, code)?;
    os.hold_extension(Scheduler {
        workspace,
        tempo: DEFAULT_TEMPO,
        fraction: 0,
        now: 0,
        bar: 0,
        beat: 0,
        bar_start: 0,
        queue,
        groups: 0,
        next_group: 0,
        last: None,
        due,
        automatic: true,
        own,
    })?;
    register(os, workspace)?;
    crate::issue_sound(os, &[service::sound::SCHEDULER_STARTING])
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    crate::issue_sound(os, &[service::sound::SCHEDULER_DYING])?;
    if let Some(header) = header(os) {
        dma::forget_scheduler(os, header);
    }
    os.close_own(own)?;
    os.release_extension::<Scheduler>();
    Ok(())
}

/// The scheduler at `header` registered with `SoundDMA`.
fn register(os: &mut Os<'_>, header: u32) -> Result<(), Fail> {
    let mut regs = Regs::default();
    regs.r[4] = header;
    quietly(os.perform(X | sound::CONFIGURE, &mut regs)).map_err(Fail::Unwind)
}

fn on_service(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Unwind> {
    match regs.r[0] {
        service::sound::DMA_STARTING => {
            if let Some(header) = header(os) {
                quietly(register(os, header))?;
            }
        }
        service::sound::AUTO_TUNING => {
            let automatic = regs.r[2] == service::sound::AUTO_ON;
            if let Some(state) = os.extension::<Scheduler>() {
                state.automatic = automatic;
            }
        }
        _ => {}
    }
    Ok(())
}

fn perform(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match offset {
        0 => with(os, |state| {
            state.reset();
            regs.r[0] = 0;
        }),
        1 => q_schedule(os, regs),
        2 => {
            [regs.r[0], regs.r[1]] = [u32::MAX, 0];
            Ok(())
        }
        3 => with(os, |state| {
            regs.r[0] = GUARANTEED
                .wrapping_sub(len32(state.queue.len()).cast_signed())
                .cast_unsigned();
        }),
        4 => {
            regs.r[..3].fill(0);
            Ok(())
        }
        5 => with(os, |state| regs.r[0] = tempo(state, regs.r[0])),
        6 => q_beat(os, regs),
        7 => {
            let workspace = with(os, |state| state.workspace)?;
            let code = os.read_word(workspace)?;
            regs.r[..4].copy_from_slice(&[workspace, code, code, 0]);
            Ok(())
        }
        _ => Err(os.no_such_swi(chunk::SOUND_SCHEDULER + offset)),
    }
}

/// `event` queued as `period` says, and `SoundDMA` told: whether it fitted.
fn schedule(os: &mut Os<'_>, period: u32, event: Event) -> Result<bool, Fail> {
    let fitted = with(os, |state| state.schedule(When::of(period), event))?;
    if fitted {
        dma::wake(os);
    }
    Ok(fitted)
}

/// `Sound_QSchedule`: R1's call with R2 and R3 queued at R0; R0 nought, or
/// negative where the queue is full.
fn q_schedule(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let event = Event {
        code: regs.r[1],
        values: [regs.r[2], regs.r[3]],
        bits: os.caller_bits(),
    };
    regs.r[0] = if schedule(os, regs.r[0], event)? {
        0
    } else {
        u32::MAX
    };
    Ok(())
}

/// `Sound_QTempo`'s work: the tempo set where `asked` is a tempo, the tempo
/// before answered. A word too large to be one leaves it be.
fn tempo(state: &mut Scheduler, asked: u32) -> u32 {
    let before = state.tempo;
    if asked != 0 && asked.cast_signed() <= MOST_TEMPO.cast_signed() {
        state.tempo = asked & MOST_TEMPO;
    }
    before
}

/// `Sound_QBeat`: the beat or the bar's length read, the counter turned off,
/// or turned on with a bar of R0's low sixteen bits.
fn q_beat(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let asked = regs.r[0].cast_signed();
    let (answer, counting) = with(os, |state| (state.beat_call(asked), state.bar != 0))?;
    regs.r[0] = answer;
    if counting {
        dma::wake(os);
    }
    Ok(())
}

impl Scheduler {
    /// `Sound_QBeat`'s work for R0 `asked`: what it answers.
    fn beat_call(&mut self, asked: i32) -> u32 {
        match asked {
            0 => self.beat,
            -1 => self.bar,
            // R0's successor overflowing turns the counter off, as a
            // negative does.
            i32::MIN..=-2 | i32::MAX => {
                let before = self.bar;
                self.stop_counter();
                before
            }
            bar => {
                let before = self.bar;
                let bar = bar.cast_unsigned() & BAR_BITS;
                if bar == 0 {
                    self.stop_counter();
                } else {
                    if before == 0 {
                        self.beat = 0;
                        self.fraction = 0;
                        self.bar_start = self.now;
                    }
                    self.bar = bar;
                }
                before
            }
        }
    }
}

/// A buffer's tick: time advanced and every event fallen due dispatched in
/// its order.
///
/// # Errors
///
/// Control leaving an event's code.
pub(crate) fn tick(os: &mut Os<'_>) -> Result<(), Fail> {
    let config = dma::config(os);
    let mut due = with(os, |state| {
        state.advance(&config);
        state.take_due();
        core::mem::take(&mut state.due)
    })?;
    let dispatched = due.iter().try_for_each(|&event| dispatch(os, event));
    due.clear();
    if let Some(state) = os.extension::<Scheduler>() {
        state.due = due;
    }
    dispatched
}

/// `event` performed: a packed sound, the SWI its code word names, or the
/// code it points at.
fn dispatch(os: &mut Os<'_>, event: Event) -> Result<(), Fail> {
    let [first, second] = event.values;
    let mut regs = Regs::default();
    let swi = if event.code == 0 {
        Some(sound::CONTROL_PACKED)
    } else if event.code & SWI_BITS == SWI_BITS {
        Some(event.code & SWI_NUMBER)
    } else {
        None
    };
    if let Some(swi) = swi {
        regs.r[..2].copy_from_slice(&[first, second]);
        return quietly(os.perform(X | swi, &mut regs)).map_err(Fail::Unwind);
    }
    regs.r[..4].copy_from_slice(&[0, event.code, first, second]);
    os.call(
        Target {
            address: event.code,
            bits: event.bits,
        },
        &mut regs,
        Entry::Irq,
    )?;
    Ok(())
}

/// The scheduler's code, for guest code that calls it through the header.
fn scheduler_routine(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    tick(os)
}

/// The words of a command's tail as words' worth of unsigned numbers: none
/// where one is not.
fn numbers<const N: usize>(os: &mut Os<'_>, tail: u32) -> Result<Option<[u32; N]>, Fail> {
    let words = command::words(os, tail, N)?;
    let mut values = [0; N];
    for (value, word) in values.iter_mut().zip(&words) {
        match command::number(word).and_then(|number| u32::try_from(number).ok()) {
            Some(number) => *value = number,
            None => return Ok(None),
        }
    }
    Ok((words.len() == N).then_some(values))
}

/// `*QSound`: a packed sound queued its beats on.
fn q_sound(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some([channel, amplitude, pitch, duration, beats]) =
        numbers::<Q_SOUND_WORDS>(os, regs.r[0])?
    else {
        return Err(raise(os, BAD_PARAMETERS));
    };
    if !CHANNELS.contains(&channel) {
        return Err(raise(os, BAD_CHANNEL));
    }
    let event = Event {
        code: 0,
        values: [amplitude << 16 | channel, duration << 16 | pitch],
        bits: Bits::Bit32,
    };
    schedule(os, beats, event).map(|_| ())
}

/// `*Tempo`: `Sound_QTempo` with the number given.
fn tempo_command(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let Some([asked]) = numbers::<1>(os, regs.r[0])? else {
        return Err(raise(os, BAD_PARAMETERS));
    };
    with(os, |state| {
        tempo(state, asked);
    })
}

#[cfg(test)]
mod tests;
