//! Percussion 1.19: four drums, voices 6 to 9 — Soft, Medium, Snare and
//! Noise — which differ in how fast they die away.

use tairix_riscos_kernel::module::{Builtin, Code};
use tairix_riscos_kernel::os::{Fail, Os};

use crate::strings::{self, Kind};
use crate::voice::{self, BuiltinVoice, Fill};
use crate::voices::{self, VoiceModule};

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

fn soft(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    sound(os, fill, 3)
}

fn medium(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    sound(os, fill, 4)
}

fn snare(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    sound(os, fill, 5)
}

fn noise(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    sound(os, fill, 6)
}

/// A voice whose neighbours are mixed in at one part in two to the power
/// `blend`.
fn sound(os: &mut Os<'_>, fill: &Fill, blend: u32) -> Result<u8, Fail> {
    strings::fill::<Percussion>(os, fill, Kind { blend, drum: true })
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
    init: Some(strings::init::<Percussion>),
    finalise: Some(strings::finalise::<Percussion>),
    start: None,
    routines: &ROUTINES,
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: Some(voices::emit::<Percussion>),
};
