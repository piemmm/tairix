//! The string `StringLib` plucks and `Percussion` strikes, as RISC OS 5.30
//! sounds it: every sample of their notes the recordings hold is the one
//! this makes.
//!
//! A string is a period of 128 steps (Karplus and Strong, "Digital Synthesis
//! of Plucked-String and Drum Timbres", Computer Music Journal 7(2), 1983),
//! read by a phase and smoothed whole on a clock that takes no notice of its
//! pitch: each step mixed with its neighbours, the more the softer the voice.
//! A drum's smoothing also turns steps over at random, so no pitch is left,
//! and it is read at a rate of its own. Each note starts from the same steps,
//! at a level its amplitude gives, and the same random sequence.
//!
//! Two clocks move each four samples. The centisecond counts out the note,
//! which stops dead as it ends; the four samples it falls on move the
//! smoothing's clock no further.

use alloc::vec::Vec;
use core::marker::PhantomData;

use tairix_riscos_kernel::os::{len32, Fail, Os, Regs};

use crate::channels::{self, CHANNELS};
use crate::config::{Rate, MOST_SAMPLES};
use crate::dma;
use crate::log;
use crate::voice::{entry, flag, Fill};
use crate::voices::{self, Sccb, VoiceModule};

/// A string's steps.
const STEPS: usize = 128;
/// The phase's bits below a step.
const STEP_SHIFT: u32 = 9;
/// The steps a string starts with above nought, the first in the low bit.
const START: u128 = 0xF800_157F_8ABF_D5FF_C02A_AAA8_7FFF_FD55;
/// The taps of the 32-bit shift register a drum's steps are turned over by,
/// and what a stroke starts it at.
const TAPS: u32 = 0x1D87_2B41;
const SEED: u32 = 0xFAAF_EAD5;

/// The samples the clocks move at.
const GROUP: usize = 4;
/// A clock's whole turn, and where a note starts it: half way.
const TURN: u32 = 0x1_0000;
const HALF: u16 = 0x8000;
/// The microseconds a turn of each clock takes: the centisecond, a string's
/// smoothing, and a drum's, in which it is read through once.
const CENTISECOND: u64 = 10_000;
const STRING_SMOOTHED: u64 = 20_000;
const DRUM_SMOOTHED: u64 = 12_288;
const MICROSECONDS: u64 = 1_000_000;

/// What sets one voice's string apart.
#[derive(Clone, Copy)]
pub(crate) struct Kind {
    /// The power of two each neighbour is divided by as it is mixed in.
    pub(crate) blend: u32,
    /// Whether it is a drum.
    pub(crate) drum: bool,
}

/// How fast a voice's clocks and a drum's phase move at a sample rate, in
/// 65536ths of a turn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Pace {
    /// The centisecond's clock, each four samples.
    centisecond: u16,
    /// The smoothing's clock, each four samples.
    smoothing: u16,
    /// A drum's phase, each sample.
    drum: u16,
}

impl Pace {
    fn of(kind: Kind, rate: &Rate) -> Self {
        let (num, den) = rate.hz;
        let halves = |samples: usize, turn: u64| {
            2 * u64::from(TURN) * samples as u64 * MICROSECONDS * u64::from(den)
                / (u64::from(num) * turn)
        };
        let narrow = |moved: u64| u16::try_from(moved).unwrap_or(u16::MAX);
        let smoothed = if kind.drum {
            DRUM_SMOOTHED
        } else {
            STRING_SMOOTHED
        };
        Self {
            centisecond: narrow(halves(GROUP, CENTISECOND) / 2),
            smoothing: narrow(halves(GROUP, smoothed) / 2),
            drum: narrow(halves(1, DRUM_SMOOTHED).div_ceil(2)),
        }
    }
}

/// `clock` counted down by `by`: whether it has come round.
const fn come_round(clock: &mut u16, by: u16) -> bool {
    let (left, round) = clock.overflowing_sub(by);
    *clock = left;
    round
}

/// The level of a string's first steps at `amplitude`: its logarithm's
/// magnitude at the top of a word, and the excess RISC OS's own working
/// leaves in the bottom.
fn level(amplitude: u8) -> i32 {
    let chord = u32::from(amplitude >> 4);
    (i32::from(log::magnitude(amplitude << 1)) << log::LIN_TO_LOG_SHIFT)
        + (chord << chord >> 1).cast_signed()
}

/// A channel's string.
#[derive(Clone, Copy)]
struct Line {
    steps: [i32; STEPS],
    /// The last step's level before the last smoothing, which the next mixes
    /// into the first.
    last: i32,
    /// The phase, which a note takes up where the one before left it.
    phase: u16,
    /// The clocks, as what is left of their turns.
    centisecond: u16,
    smoothing: u16,
    /// What is left of the note, in 65536ths of a centisecond.
    left: u32,
    random: u32,
}

impl Line {
    const STILL: Self = Self {
        steps: [0; STEPS],
        last: 0,
        phase: 0,
        centisecond: 0,
        smoothing: 0,
        left: 0,
        random: 0,
    };

    /// The string plucked, or struck, at `amplitude`.
    fn strike(&mut self, kind: Kind, amplitude: u8) {
        let level = level(amplitude);
        for (index, step) in self.steps.iter_mut().enumerate() {
            *step = if (START >> index) & 1 == 1 {
                level
            } else {
                -level
            };
        }
        self.last = -level;
        self.random = SEED;
        self.smooth(kind);
    }

    /// `length` of the note to go, the clocks started afresh.
    fn time(&mut self, length: u32) {
        self.left = length;
        self.centisecond = HALF;
        self.smoothing = HALF;
    }

    /// Every step mixed with its neighbours, in place.
    fn smooth(&mut self, kind: Kind) {
        let mut before = self.last;
        let mut first = 0;
        for index in 0..STEPS {
            let here = self.steps[index];
            let after = self.steps.get(index + 1).copied().unwrap_or(first);
            let mixed = here
                .wrapping_sub(here >> (kind.blend - 1))
                .wrapping_add(before >> kind.blend)
                .wrapping_add(after >> kind.blend);
            if index == 0 {
                first = mixed;
            }
            self.steps[index] = if kind.drum && self.toss() {
                mixed.wrapping_neg()
            } else {
                mixed
            };
            before = here;
        }
        self.last = before;
    }

    /// The generator's next bit.
    const fn toss(&mut self) -> bool {
        let out = self.random >> 31 == 1;
        self.random = (self.random << 1) ^ if out { TAPS } else { 0 };
        out
    }

    /// The string's next samples at `step` of phase each, as `volume`'s
    /// linear-to-log table holds them, into `codes`: whether the note goes on
    /// after them, those past its end left as they were.
    fn sound(&mut self, kind: Kind, pace: Pace, step: u16, volume: u8, codes: &mut [u8]) -> bool {
        for group in codes.chunks_mut(GROUP) {
            if come_round(&mut self.centisecond, pace.centisecond) {
                let Some(left) = self.left.checked_sub(TURN) else {
                    return false;
                };
                self.left = left;
            } else if come_round(&mut self.smoothing, pace.smoothing) {
                self.smooth(kind);
            }
            for code in group {
                self.phase = self.phase.wrapping_add(step);
                let level = self.steps[usize::from(self.phase >> STEP_SHIFT)];
                let index = crate::low_half(level.cast_unsigned() >> log::LIN_TO_LOG_SHIFT);
                *code = log::lin_to_log(index, volume);
            }
        }
        true
    }
}

/// What a module of these voices keeps: each channel's string.
struct Lines<M> {
    lines: Vec<Line>,
    of: PhantomData<M>,
}

/// A voice module's start: its strings, still, and its voices installed.
///
/// # Errors
///
/// No memory, or what installing a voice meets.
pub(crate) fn init<M: VoiceModule + 'static>(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let lines = tairix_util::fallible::filled(CHANNELS as usize, Line::STILL)
        .ok_or_else(|| os.no_memory())?;
    os.write_word(regs.r[12], 0)?;
    os.hold_extension(Lines::<M> {
        lines,
        of: PhantomData,
    })?;
    voices::install::<M>(os)
}

/// A voice module's end.
///
/// # Errors
///
/// What removing a voice meets.
pub(crate) fn finalise<M: VoiceModule + 'static>(
    os: &mut Os<'_>,
    _regs: &mut Regs,
) -> Result<(), Fail> {
    voices::remove::<M>(os)?;
    os.release_extension::<Lines<M>>();
    Ok(())
}

/// A string's entries: struck on a gate on, which is silent itself; sounded
/// on a fill, and on a smooth change, which gives the note a new length where
/// it asks one; silenced, its length forgotten, on a gate off.
///
/// # Errors
///
/// Where the control block or the buffer cannot be read or written.
pub(crate) fn fill<M: VoiceModule + 'static>(
    os: &mut Os<'_>,
    fill: &Fill,
    kind: Kind,
) -> Result<u8, Fail> {
    let samples = voices::samples(fill).min(usize::from(MOST_SAMPLES));
    let mut codes = [0; MOST_SAMPLES as usize];
    let codes = &mut codes[..samples];
    let sounding = if fill.entry == entry::GATE_OFF {
        Sccb::forget_duration(os, fill)?;
        false
    } else {
        let sccb = Sccb::read(os, fill)?;
        let pace = Pace::of(kind, dma::config(os).rate());
        let volume = channels::system_volume(os);
        let length = sccb
            .duration()
            .wrapping_mul(len32(samples.div_ceil(GROUP)))
            .wrapping_mul(u32::from(pace.centisecond));
        let channel = usize::try_from(fill.channel).unwrap_or(usize::MAX);
        match os
            .extension::<Lines<M>>()
            .and_then(|kept| kept.lines.get_mut(channel))
        {
            None => false,
            Some(line) if fill.entry == entry::GATE_ON => {
                line.strike(kind, sccb.amplitude());
                line.time(length);
                true
            }
            Some(line) => {
                if fill.entry == entry::UPDATE && sccb.duration() != 0 {
                    line.time(length);
                }
                let step = if kind.drum {
                    pace.drum
                } else {
                    sccb.increment()
                };
                line.sound(kind, pace, step, volume, codes)
            }
        }
    };
    voices::write(os, fill, codes)?;
    Ok(if sounding {
        flag::ACTIVE
    } else {
        flag::STOPPED
    })
}

#[cfg(test)]
mod tests;
