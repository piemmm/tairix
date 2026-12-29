//! `StringLib` 1.20: four plucked strings, voices 2 to 5 — Soft, Pluck, Steel
//! and Hard — which differ in how fast their brightness dies away.

use tairix_riscos_kernel::module::{Builtin, Code};
use tairix_riscos_kernel::os::{Fail, Os};

use crate::strings::{self, Kind};
use crate::voice::{self, BuiltinVoice, Fill};
use crate::voices::{self, VoiceModule};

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
    sound(os, fill, 2)
}

fn pluck(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    sound(os, fill, 3)
}

fn steel(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    sound(os, fill, 4)
}

fn hard(os: &mut Os<'_>, fill: &Fill) -> Result<u8, Fail> {
    sound(os, fill, 5)
}

/// A voice whose neighbours are mixed in at one part in two to the power
/// `blend`.
fn sound(os: &mut Os<'_>, fill: &Fill, blend: u32) -> Result<u8, Fail> {
    strings::fill::<StringLib>(os, fill, Kind { blend, drum: false })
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
    init: Some(strings::init::<StringLib>),
    finalise: Some(strings::finalise::<StringLib>),
    start: None,
    routines: &ROUTINES,
    leaves_frames: false,
    vectors: &[],
    resources: &[],
    code: Some(voices::emit::<StringLib>),
};
