//! `WaveSynth` 1.25: the beep, voice 1, as RISC OS 5.30 sounds it.
//!
//! A 256-entry logarithmic sine, clipped at full scale, read at the top byte
//! of the channel's 16-bit phase before each step, under an envelope kept in
//! the control block: a level whose fraction is ten bits in the attack and
//! release, fourteen in the decay and eighteen in the sustain, each stage
//! moving the same amount a centisecond, so the decay runs at a sixteenth
//! of the attack's rate, the sustain at a sixteenth of the decay's and the
//! release at the attack's. Each step of the level takes two from the logarithm's
//! magnitude, as a step of the amplitude does. The table is the one the
//! recordings show; how the level moves within a buffer is our own.

use tairix_riscos_kernel::module::{Builtin, Code};
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::config::MOST_SAMPLES;
use crate::log;
use crate::voice::{self, entry, flag, BuiltinVoice, Fill};
use crate::voices::{self, Sccb, VoiceModule};

/// The table's first quarter: magnitudes rising to full scale.
const QUARTER: [u8; 64] = [
    0x40, 0x68, 0x80, 0x8C, 0x9A, 0xA2, 0xA8, 0xAE, 0xB6, 0xBC, 0xC0, 0xC4, 0xC6, 0xCA, 0xCC, 0xD0,
    0xD2, 0xD4, 0xD8, 0xDA, 0xDE, 0xE0, 0xE0, 0xE2, 0xE4, 0xE4, 0xE6, 0xE8, 0xE8, 0xEA, 0xEA, 0xEC,
    0xEE, 0xEE, 0xF0, 0xF0, 0xF2, 0xF2, 0xF4, 0xF4, 0xF4, 0xF6, 0xF6, 0xF8, 0xF8, 0xF8, 0xFA, 0xFA,
    0xFA, 0xFC, 0xFC, 0xFC, 0xFC, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE,
];

const TABLE_LEN: usize = 256;

/// The whole cycle: the quarter mirrored, the second half negative.
const TABLE: [u8; TABLE_LEN] = {
    let mut table = [0; TABLE_LEN];
    let mut index = 0;
    while index < TABLE_LEN {
        let within = index % (TABLE_LEN / 2);
        let magnitude = if within < QUARTER.len() {
            QUARTER[within]
        } else {
            QUARTER[TABLE_LEN / 2 - 1 - within]
        };
        table[index] = if index < TABLE_LEN / 2 {
            magnitude
        } else {
            magnitude | 1
        };
        index += 1;
    }
    table
};

/// The envelope's stages, as the control block keeps them.
mod stage {
    pub(super) const ATTACK: u32 = 0x40;
    pub(super) const DECAY: u32 = 0x48;
    pub(super) const SUSTAIN: u32 = 0x50;
    pub(super) const RELEASE: u32 = 0x58;
    pub(super) const DONE: u32 = 0x60;
}

/// The level the attack rises to and the decay falls to.
const PEAK: u32 = 0x7F;
const HOLD: u32 = 0x70;
/// What a stage's level moves by in a buffer of 208 samples of 48 µs, in
/// that stage's fraction.
const STEP: u64 = 0x6A00;
const STEP_MICROSECONDS: u64 = 208 * 48;

/// The control block's words the voice keeps: the table, the level's
/// fraction, the level, the stage.
mod word {
    pub(super) const TABLE: usize = 4;
    pub(super) const FRACTION: usize = 5;
    pub(super) const LEVEL: usize = 6;
    pub(super) const STAGE: usize = 7;
}

/// `WaveSynth`'s voices.
pub(crate) struct WaveSynth;

impl VoiceModule for WaveSynth {
    const VOICES: &'static [&'static BuiltinVoice] = &[&BEEP];

    fn module() -> &'static Builtin {
        &WAVE_SYNTH
    }
}

const BEEP: BuiltinVoice = BuiltinVoice {
    name: "WaveSynth-Beep",
    fill: beep,
};

const ROUTINES: [Code; voice::ROUTINES] = voices::routines::<WaveSynth>();

/// `WaveSynth`.
pub(crate) static WAVE_SYNTH: Builtin = Builtin {
    title: "WaveSynth",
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
    code: Some(voices::emit::<WaveSynth>),
};

/// Where the guest's copy of the table is, which the control block names.
struct Table(u32);

fn init(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let table = os.rma_claim_with(&TABLE)?;
    os.write_word(regs.r[12], table)?;
    os.hold_extension(Table(table))?;
    voices::install::<WaveSynth>(os)
}

fn finalise(os: &mut Os<'_>, _regs: &mut Regs) -> Result<(), Fail> {
    voices::remove::<WaveSynth>(os)?;
    os.release_extension::<Table>();
    Ok(())
}

/// The fraction bits of `stage`'s level.
const fn shift(stage: u32) -> u32 {
    match stage {
        stage::DECAY => 14,
        stage::SUSTAIN => 18,
        _ => 10,
    }
}

/// The envelope: its stage and its level in that stage's fixed point.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Envelope {
    stage: u32,
    value: u64,
}

impl Envelope {
    const fn of(sccb: &Sccb) -> Self {
        let stage = sccb.0[word::STAGE];
        let value = ((sccb.0[word::LEVEL] as u64) << shift(stage)) | sccb.0[word::FRACTION] as u64;
        Self { stage, value }
    }

    const fn at(stage: u32, level: u32) -> Self {
        Self {
            stage,
            value: (level as u64) << shift(stage),
        }
    }

    /// A falling stage from the top of `level`, so it holds that level for
    /// most of a step, as the recordings do.
    const fn top(stage: u32, level: u32) -> Self {
        Self {
            stage,
            value: ((level as u64 + 1) << shift(stage)) - 1,
        }
    }

    const fn level(&self) -> u32 {
        // Within the peak, so the low word is the whole of it.
        let [b0, b1, b2, b3, ..] = (self.value >> shift(self.stage)).to_le_bytes();
        u32::from_le_bytes([b0, b1, b2, b3])
    }

    /// The release, from the level the envelope has reached and its
    /// fraction's low byte.
    fn release(&mut self) {
        if self.stage < stage::RELEASE {
            let low = self.value & 0xFF;
            *self = Self::at(stage::RELEASE, self.level());
            self.value |= low;
        }
    }

    /// Where the stage moves towards, and whether it rises.
    const fn bound(&self) -> (u64, bool) {
        match self.stage {
            stage::ATTACK => ((PEAK as u64) << shift(stage::ATTACK), true),
            stage::DECAY => ((HOLD as u64) << shift(stage::DECAY), false),
            _ => (0, false),
        }
    }

    /// The value `moved` of a buffer's move on, held at the stage's bound.
    fn moved(&self, moved: u64) -> u64 {
        let (bound, rising) = self.bound();
        if rising {
            (self.value + moved).min(bound)
        } else {
            self.value.saturating_sub(moved).max(bound)
        }
    }

    /// The envelope after a buffer moved it by `step`: the stage after its
    /// bound where it reached it.
    fn after(&self, step: u64) -> Self {
        let value = self.moved(step);
        if value != self.bound().0 {
            return Self {
                stage: self.stage,
                value,
            };
        }
        match self.stage {
            stage::ATTACK => Self::top(stage::DECAY, PEAK),
            stage::DECAY => Self::top(stage::SUSTAIN, HOLD),
            _ => Self::at(stage::DONE, 0),
        }
    }
}

/// What a stage moves by over `samples` samples of `period` µs.
fn step(samples: usize, period: u32) -> u64 {
    STEP * samples as u64 * u64::from(period) / STEP_MICROSECONDS
}

/// The beep's entries: a buffer of it, started on a gate on and released on
/// a gate off or once its duration has run down.
fn beep(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    let mut sccb = Sccb::read(os, fill)?;
    let mut envelope = match fill.entry {
        entry::GATE_ON => Envelope::at(stage::ATTACK, 0),
        _ => Envelope::of(&sccb),
    };
    if fill.entry == entry::GATE_OFF || sccb.run_down() {
        envelope.release();
    }
    let samples = voices::samples(fill).min(usize::from(MOST_SAMPLES));
    let quiet = voices::loudness(os, &sccb);
    let increment = u32::from(sccb.increment());
    let mut phase = sccb.0[1] >> 16;
    let moving = step(samples, fill.period);
    let mut codes = [0; MOST_SAMPLES as usize];
    for (k, code) in codes[..samples].iter_mut().enumerate() {
        let level = if envelope.stage == stage::DONE {
            0
        } else {
            let partial = moving * k as u64 / samples as u64;
            u32::try_from(envelope.moved(partial) >> shift(envelope.stage)).unwrap_or(u32::MAX)
        };
        let shortfall = u16::try_from(PEAK.saturating_sub(level))
            .unwrap_or(u16::MAX)
            .saturating_mul(2);
        *code = log::attenuated(
            TABLE[(phase >> 8) as usize],
            shortfall.saturating_add(quiet),
        );
        phase = (phase + increment) & 0xFFFF;
    }
    voices::write(os, fill, &codes[..samples])?;
    let after = if envelope.stage == stage::DONE {
        envelope
    } else {
        envelope.after(moving)
    };
    let died = after.stage == stage::DONE;
    let table = os.extension::<Table>().map_or(0, |table| table.0);
    sccb.0[1] = if died { 0 } else { (phase << 16) | increment };
    sccb.0[word::TABLE] = table;
    sccb.0[word::FRACTION] =
        u32::try_from(after.value & ((1 << shift(after.stage)) - 1)).unwrap_or(0);
    sccb.0[word::LEVEL] = after.level();
    sccb.0[word::STAGE] = after.stage;
    sccb.write(os, fill)?;
    Ok(if died { flag::STOPPED } else { flag::ACTIVE })
}

#[cfg(test)]
mod tests;
