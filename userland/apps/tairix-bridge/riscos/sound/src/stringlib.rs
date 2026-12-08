//! `StringLib` 1.20: four plucked strings, voices 2 to 5 — Soft, Pluck, Steel
//! and Hard.
//!
//! Each is a delay line a period long, filled with noise when the string is
//! plucked and fed back through the average of neighbouring samples (Karplus
//! and Strong, "Digital Synthesis of Plucked-String and Drum Timbres",
//! Computer Music Journal 7(2), 1983); the voices differ in how bright the
//! noise they start from is. RISC OS draws that noise from a generator that
//! runs on between notes, so no two of its notes are alike and none can be
//! reproduced: these are pitched, sustained and cut off as the recorded ones
//! are, a note stopping dead when its duration ends.

use alloc::vec::Vec;

use tairix_riscos_kernel::module::{Builtin, Code};
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::channels::CHANNELS;
use crate::config::MOST_SAMPLES;
use crate::log;
use crate::voice::{self, entry, flag, BuiltinVoice, Fill};
use crate::voices::{self, Noise, Sccb, VoiceModule};

/// The longest delay line: a period of a pitch past hearing's lowest at the
/// fastest rate. Lower pitches sound at this one.
const MOST_LINE: usize = 4096;
/// The shortest.
const LEAST_LINE: usize = 2;
/// A cycle, in the increment's fraction.
const CYCLE: u32 = 0x1_0000;
/// The loudest linear sample.
const FULL: i32 = log::magnitude(0xFE) as i32;
/// The generator's seed, so a session's strings are its own each run.
const SEED: u64 = 0x5354_5249_4E47_4C49;

/// How bright the noise a string starts from is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Excitation {
    /// Four draws averaged, at half strength.
    Soft,
    /// Two draws averaged.
    Pluck,
    /// A draw.
    Steel,
    /// A draw's sign, at full strength.
    Hard,
}

/// `StringLib`'s voices.
pub(crate) struct StringLib;

impl VoiceModule for StringLib {
    const VOICES: &'static [&'static BuiltinVoice] = &[&SOFT, &PLUCK, &STEEL, &HARD];

    fn module() -> &'static Builtin {
        &STRING_LIB
    }
}

const SOFT: BuiltinVoice = BuiltinVoice {
    name: "StringLib-Soft",
    fill: soft,
};
const PLUCK: BuiltinVoice = BuiltinVoice {
    name: "StringLib-Pluck",
    fill: pluck,
};
const STEEL: BuiltinVoice = BuiltinVoice {
    name: "StringLib-Steel",
    fill: steel,
};
const HARD: BuiltinVoice = BuiltinVoice {
    name: "StringLib-Hard",
    fill: hard,
};

fn soft(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    string(os, fill, Excitation::Soft)
}

fn pluck(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    string(os, fill, Excitation::Pluck)
}

fn steel(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    string(os, fill, Excitation::Steel)
}

fn hard(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    string(os, fill, Excitation::Hard)
}

const ROUTINES: [Code; voice::ROUTINES] = voices::routines::<StringLib>();

/// `StringLib`.
pub(crate) static STRING_LIB: Builtin = Builtin {
    title: "StringLib",
    help_name: None,
    help_suffix: None,
    bridge: false,
    swis: None,
    services: None,
    commands: &[],
    init: Some(init),
    finalise: Some(finalise),
    start: None,
    routines: &ROUTINES,
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: Some(voices::emit::<StringLib>),
};

/// A channel's string.
struct Line {
    samples: Vec<i16>,
    length: usize,
    position: usize,
}

/// What the module keeps: a string for each channel and the noise.
struct Strings {
    lines: Vec<Line>,
    noise: Noise,
}

impl Strings {
    fn new() -> Option<Self> {
        let mut lines = Vec::new();
        lines.try_reserve_exact(CHANNELS as usize).ok()?;
        for _ in 0..CHANNELS {
            lines.push(Line {
                samples: tairix_util::fallible::filled(MOST_LINE, 0)?,
                length: LEAST_LINE,
                position: 0,
            });
        }
        Some(Self {
            lines,
            noise: Noise::new(SEED),
        })
    }

    /// A sample of `excitation`'s noise.
    fn excite(&mut self, excitation: Excitation) -> i32 {
        let noise = &mut self.noise;
        match excitation {
            Excitation::Soft => {
                (noise.draw(FULL) + noise.draw(FULL) + noise.draw(FULL) + noise.draw(FULL)) / 8
            }
            Excitation::Pluck => i32::midpoint(noise.draw(FULL), noise.draw(FULL)),
            Excitation::Steel => noise.draw(FULL),
            Excitation::Hard => FULL * noise.draw(FULL).signum(),
        }
    }
}

fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let strings = Strings::new().ok_or_else(|| os.no_memory())?;
    os.write_word(regs.r[12], 0)?;
    os.hold_extension(strings)?;
    voices::install::<StringLib>(os)
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    voices::remove::<StringLib>(os)?;
    os.release_extension::<Strings>();
    Ok(())
}

/// The delay line's length for `increment`: a period.
fn period(increment: u32) -> usize {
    if increment == 0 {
        return MOST_LINE;
    }
    let samples = (CYCLE + increment / 2) / increment;
    (samples as usize).clamp(LEAST_LINE, MOST_LINE)
}

/// A string's entries: plucked on a gate on, sounding while its duration
/// lasts, stopped dead at its end or on a gate off.
fn string(os: &mut Os<'_>, fill: &Fill, excitation: Excitation) -> Result<u8, Fail> {
    let mut sccb = Sccb::read(os, fill)?;
    let samples = voices::samples(fill).min(usize::from(MOST_SAMPLES));
    let mut codes = [0; MOST_SAMPLES as usize];
    let stopping = fill.entry == entry::GATE_OFF || sccb.run_down();
    let channel = usize::try_from(fill.channel).unwrap_or(usize::MAX);
    if !stopping {
        let quiet = voices::loudness(os, &sccb);
        let length = period(sccb.increment());
        let plucked = fill.entry == entry::GATE_ON;
        let sounded = os.extension::<Strings>().and_then(|strings| {
            let mut line = core::mem::replace(
                strings.lines.get_mut(channel)?,
                Line {
                    samples: Vec::new(),
                    length: 0,
                    position: 0,
                },
            );
            if plucked {
                for sample in &mut line.samples[..length] {
                    *sample = crate::convert::saturated(strings.excite(excitation));
                }
                line.position = 0;
            }
            line.length = length;
            line.position %= length;
            for code in &mut codes[..samples] {
                let here = line.position;
                let next = (here + 1) % length;
                let out = i32::from(line.samples[here]);
                let next_sample = i32::from(line.samples[next]);
                line.samples[here] = crate::convert::saturated(i32::midpoint(out, next_sample));
                line.position = next;
                *code = log::attenuated(log::code_of(out), quiet);
            }
            strings.lines[channel] = line;
            Some(())
        });
        if sounded.is_none() {
            codes.fill(0);
        }
    }
    voices::write(os, fill, &codes[..samples])?;
    sccb.write(os, fill)?;
    Ok(if stopping {
        flag::STOPPED
    } else {
        flag::ACTIVE
    })
}

#[cfg(test)]
mod tests;
