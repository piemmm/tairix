//! Percussion 1.19: four drums, voices 6 to 9 — Soft, Medium, Snare and
//! Noise — each a burst of noise struck at its own level and falling away
//! at its own rate, which are the recordings'. RISC OS draws the noise from
//! a generator that runs on between strokes, so no stroke can be
//! reproduced; a stroke stops dead when its duration ends, as theirs do.

use tairix_riscos_kernel::module::{Builtin, Code};
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::config::MOST_SAMPLES;
use crate::log;
use crate::voice::{self, entry, flag, BuiltinVoice, Fill};
use crate::voices::{self, Noise, Sccb, VoiceModule};

/// The generator's seed, so a session's strokes are its own each run.
const SEED: u64 = 0x5045_5243_5553_5349;
/// A level's fraction bits: enough that a sample's fall keeps its
/// precision at the fastest rate.
const LEVEL_SHIFT: u32 = 16;
/// Microseconds in a centisecond, which the rates are given in.
const CENTISECOND: u64 = 10_000;
/// The control block's word the falling level is kept in.
const LEVEL_WORD: usize = 5;

/// A drum: the code it is struck at and what its level falls by a
/// centisecond, in 1/65536ths of a code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Drum {
    struck: u8,
    fall: u32,
}

/// `Percussion`'s voices.
pub(crate) struct Percussion;

impl VoiceModule for Percussion {
    const VOICES: &'static [&'static BuiltinVoice] = &[&SOFT, &MEDIUM, &SNARE, &NOISE];

    fn module() -> &'static Builtin {
        &PERCUSSION
    }
}

const SOFT: BuiltinVoice = BuiltinVoice {
    name: "Percussion-Soft",
    fill: soft,
};
const MEDIUM: BuiltinVoice = BuiltinVoice {
    name: "Percussion-Medium",
    fill: medium,
};
const SNARE: BuiltinVoice = BuiltinVoice {
    name: "Percussion-Snare",
    fill: snare,
};
const NOISE: BuiltinVoice = BuiltinVoice {
    name: "Percussion-Noise",
    fill: noise,
};

/// The drums: where the recordings' strokes start and how fast they fall.
const SOFT_DRUM: Drum = Drum {
    struck: 0xEC,
    fall: 707_789,
};
const MEDIUM_DRUM: Drum = Drum {
    struck: 0xF6,
    fall: 327_680,
};
const SNARE_DRUM: Drum = Drum {
    struck: 0xFA,
    fall: 157_286,
};
const NOISE_DRUM: Drum = Drum {
    struck: 0xFC,
    fall: 78_643,
};

fn soft(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    drum(os, fill, SOFT_DRUM)
}

fn medium(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    drum(os, fill, MEDIUM_DRUM)
}

fn snare(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    drum(os, fill, SNARE_DRUM)
}

fn noise(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    drum(os, fill, NOISE_DRUM)
}

/// What `drum`'s level falls by a sample of `period` µs.
fn fall(drum: Drum, period: u32) -> u32 {
    u32::try_from(u64::from(drum.fall) * u64::from(period) / CENTISECOND).unwrap_or(u32::MAX)
}

const ROUTINES: [Code; voice::ROUTINES] = voices::routines::<Percussion>();

/// `Percussion`.
pub(crate) static PERCUSSION: Builtin = Builtin {
    title: "Percussion",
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
    code: Some(voices::emit::<Percussion>),
};

fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    os.write_word(regs.r[12], 0)?;
    os.hold_extension(Noise::new(SEED))?;
    voices::install::<Percussion>(os)
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    voices::remove::<Percussion>(os)?;
    os.release_extension::<Noise>();
    Ok(())
}

/// A drum's entries: struck on a gate on, falling away while its duration
/// lasts, stopped dead at its end, on a gate off or once silent.
fn drum(os: &mut Os<'_>, fill: &Fill, drum: Drum) -> Result<u8, Fail> {
    let mut sccb = Sccb::read(os, fill)?;
    let samples = voices::samples(fill).min(usize::from(MOST_SAMPLES));
    let mut codes = [0; MOST_SAMPLES as usize];
    let mut level = if fill.entry == entry::GATE_ON {
        u32::from(drum.struck) << LEVEL_SHIFT
    } else {
        sccb.0[LEVEL_WORD]
    };
    let mut stopping = fill.entry == entry::GATE_OFF || sccb.run_down();
    if !stopping {
        let quiet = voices::loudness(os, &sccb);
        let falls_by = fall(drum, fill.period);
        if let Some(noise) = os.extension::<Noise>() {
            for code in &mut codes[..samples] {
                let at = (level >> LEVEL_SHIFT).to_le_bytes()[0] & 0xFE;
                let drawn = noise.draw(i32::from(log::magnitude(at)));
                *code = log::attenuated(log::code_of(drawn), quiet);
                level = level.saturating_sub(falls_by);
            }
        }
        stopping = level == 0;
    }
    voices::write(os, fill, &codes[..samples])?;
    sccb.0[LEVEL_WORD] = level;
    sccb.write(os, fill)?;
    Ok(if stopping {
        flag::STOPPED
    } else {
        flag::ACTIVE
    })
}

#[cfg(test)]
mod tests;
