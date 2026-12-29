//! TAIRiX Bridge's sound system (`plans/RISCOS-EMULATOR.md` §11.1): RISC OS
//! 5.30's `SoundDMA`, `SoundChannels`, `SoundScheduler` and `SharedSound`, and the
//! `WaveSynth`, `StringLib` and Percussion voices, over guest memory, their
//! output carried to the session's speaker. [`MODULES`] is all a session
//! needs of it.
//!
//! - `log`: the eight-bit system's logarithmic samples and the
//!   volume-scaled tables its voices scale by.
//! - `pitch`: `Sound_Pitch`'s increments and the tuning they are read
//!   under.
//! - `config`: `SoundDMA`'s rates, channels and buffers, and what follows
//!   from them.
//! - `convert`: the 8-bit buffer converted into the 16-bit one, and what
//!   follows the linear handler.
//! - `strings`: the string `StringLib` plucks and Percussion strikes.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

/// `word`'s low half: a value proven to fit a halfword, or a 16-bit field
/// taken from a word.
pub(crate) const fn low_half(word: u32) -> u16 {
    let [low, high, ..] = word.to_le_bytes();
    u16::from_le_bytes([low, high])
}

/// `Service_Sound` issued with R0 and the registers after R1 `words`.
///
/// # Errors
///
/// What unwinds the service's claimants.
pub(crate) fn issue_sound(
    os: &mut tairix_riscos_kernel::os::Os<'_>,
    words: &[u32],
) -> Result<(), tairix_riscos_kernel::os::Fail> {
    let mut regs = tairix_riscos_kernel::os::Regs::default();
    regs.r[1] = tairix_riscos_kernel::service::SOUND;
    if let Some((&reason, rest)) = words.split_first() {
        regs.r[0] = reason;
        regs.r[2..2 + rest.len()].copy_from_slice(rest);
    }
    os.service(&mut regs)
        .map_err(tairix_riscos_kernel::os::Fail::Unwind)
}

/// `work` done with a module's state `S`, which is there while it is live.
///
/// # Errors
///
/// No memory, where the module's state is not there.
pub(crate) fn with<S: core::any::Any, T>(
    os: &mut tairix_riscos_kernel::os::Os<'_>,
    work: impl FnOnce(&mut S) -> T,
) -> Result<T, tairix_riscos_kernel::os::Fail> {
    match os.extension::<S>() {
        Some(state) => Ok(work(state)),
        None => Err(os.no_memory()),
    }
}

mod channels;
mod command;
mod config;
mod convert;
mod dma;
mod log;
mod messages;
mod output;
mod percussion;
mod pitch;
mod scheduler;
mod shared;
mod stringlib;
mod strings;
mod voice;
mod voices;
mod wavesynth;

use tairix_riscos_kernel::module::Builtin;

/// The sound modules, in the ROM's order, for a session to provide.
pub static MODULES: [&Builtin; 7] = [
    &dma::SOUND_DMA,
    &channels::SOUND_CHANNELS,
    &scheduler::SOUND_SCHEDULER,
    &wavesynth::WAVE_SYNTH,
    &stringlib::STRING_LIB,
    &percussion::PERCUSSION,
    &shared::SHARED_SOUND,
];
