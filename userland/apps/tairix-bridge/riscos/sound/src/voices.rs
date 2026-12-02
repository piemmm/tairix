//! The ROM's voice modules — `WaveSynth`, `StringLib` and Percussion — and what
//! they share: their voices installed into `SoundChannels`' first free slots as
//! they start and removed as they die, and the routines their headers' stubs
//! call. A `SoundChannels` started again has lost them, as RISC OS 5.30's has,
//! until each voice module is started again.

use alloc::vec::Vec;

use tairix_mix::SplitMix64;
use tairix_riscos_kernel::memory::MemoryError;
use tairix_riscos_kernel::module::{Builtin, Code};
use tairix_riscos_kernel::os::{quietly, Fail, Os, Regs};
use tairix_riscos_kernel::swi::{sound, X};

use crate::config::BUFFER_BYTES;
use crate::voice::{self, entry, BuiltinVoice, Fill, ROUTINES};
use crate::{channels, log};
use crate::{percussion, stringlib, wavesynth};

/// A module of built-in voices.
pub(crate) trait VoiceModule {
    /// Its voices, in the order they take slots.
    const VOICES: &'static [&'static BuiltinVoice];

    /// The module.
    fn module() -> &'static Builtin;
}

/// The built-in voice whose header is at `address`, if one is.
pub(crate) fn builtin_at(os: &mut Os<'_>, address: u32) -> Option<&'static BuiltinVoice> {
    within::<wavesynth::WaveSynth>(os, address)
        .or_else(|| within::<stringlib::StringLib>(os, address))
        .or_else(|| within::<percussion::Percussion>(os, address))
}

fn within<M: VoiceModule>(os: &Os<'_>, address: u32) -> Option<&'static BuiltinVoice> {
    (0..M::VOICES.len())
        .find(|&index| voice::header_of(os, M::module(), M::VOICES, index) == Some(address))
        .map(|index| M::VOICES[index])
}

/// The module's voices not yet in a slot installed in the first free ones.
///
/// # Errors
///
/// Control leaving `SoundChannels`.
pub(crate) fn install<M: VoiceModule>(os: &mut Os<'_>) -> Result<(), Fail> {
    for index in 0..M::VOICES.len() {
        let Some(header) = voice::header_of(os, M::module(), M::VOICES, index) else {
            continue;
        };
        if channels::slot_of(os, header).is_none() {
            let mut regs = Regs::default();
            regs.r[0] = header;
            quietly(os.perform(X | sound::INSTALL_VOICE, &mut regs))?;
        }
    }
    Ok(())
}

/// The module's voices taken out of their slots.
///
/// # Errors
///
/// Control leaving `SoundChannels`.
pub(crate) fn remove<M: VoiceModule>(os: &mut Os<'_>) -> Result<(), Fail> {
    for index in 0..M::VOICES.len() {
        let slot = voice::header_of(os, M::module(), M::VOICES, index)
            .and_then(|header| channels::slot_of(os, header));
        if let Some(slot) = slot {
            let mut regs = Regs::default();
            regs.r[1] = slot;
            quietly(os.perform(X | sound::REMOVE_VOICE, &mut regs))?;
        }
    }
    Ok(())
}

/// A voice module's guest code: its voices' headers.
///
/// # Errors
///
/// `HostFull` where an entry lies beyond a branch's reach.
pub(crate) fn emit<M: VoiceModule>(first: i32) -> Result<Vec<u32>, MemoryError> {
    voice::emit(M::VOICES, first)
}

/// The samples a fill writes on its channel.
pub(crate) fn samples(fill: &Fill) -> usize {
    if fill.step == 0 {
        return 0;
    }
    let span = fill.end.saturating_sub(fill.start);
    usize::try_from(span.div_ceil(fill.step)).unwrap_or(0)
}

/// `codes` written as the channel's samples, one in every [`Fill::step`]
/// bytes from its first.
///
/// # Errors
///
/// Where the buffer cannot be written.
pub(crate) fn write(os: &mut Os<'_>, fill: &Fill, codes: &[u8]) -> Result<(), Fail> {
    if codes.is_empty() || fill.step == 0 {
        return Ok(());
    }
    if fill.step == 1 {
        return os.write_bytes(fill.start, codes);
    }
    let step = usize::try_from(fill.step).unwrap_or(usize::MAX);
    let span = codes.len().saturating_sub(1).saturating_mul(step) + 1;
    let mut buffer = [0; BUFFER_BYTES as usize];
    let Some(buffer) = buffer.get_mut(..span) else {
        return Ok(());
    };
    os.read_bytes(fill.start, buffer)?;
    for (byte, &code) in buffer.iter_mut().step_by(step).zip(codes) {
        *byte = code;
    }
    os.write_bytes(fill.start, buffer)
}

/// What a channel's amplitude and the system's volume take from each of a
/// voice's codes.
pub(crate) fn loudness(os: &mut Os<'_>, sccb: &Sccb) -> u16 {
    log::attenuation(sccb.amplitude()) + log::attenuation(channels::system_volume(os))
}

/// The noise the voices that start from noise draw: a session's own, the
/// same each run.
pub(crate) struct Noise(SplitMix64);

impl Noise {
    pub(crate) const fn new(seed: u64) -> Self {
        Self(SplitMix64::new(seed))
    }

    /// A draw from −`most` to `most`.
    pub(crate) fn draw(&mut self, most: i32) -> i32 {
        let unit = i64::from((self.0.next_u64() >> 32) as u32);
        let span = 2 * i64::from(most.max(0)) + 1;
        ((unit * span) >> 32) as i32 - most.max(0)
    }
}

/// The words of a control block a voice reads: the first, the pitch, the
/// timbre, the duration, then the voice's own four.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Sccb(pub(crate) [u32; SCCB_WORDS]);

/// The control block's words a voice reads and writes.
pub(crate) const SCCB_WORDS: usize = 8;

impl Sccb {
    /// The block at `fill`'s channel's.
    pub(crate) fn read(os: &mut Os<'_>, fill: &Fill) -> Result<Self, Fail> {
        let mut words = [0; SCCB_WORDS];
        os.read_words(fill.sccb, &mut words)?;
        Ok(Self(words))
    }

    /// The block written back.
    pub(crate) fn write(&self, os: &mut Os<'_>, fill: &Fill) -> Result<(), Fail> {
        os.write_words(fill.sccb, &self.0)
    }

    /// The channel's amplitude, 0 to 127.
    pub(crate) const fn amplitude(&self) -> u8 {
        (self.0[0] & 0x7F) as u8
    }

    /// The pitch's increment, in 1/65536ths of a cycle a sample.
    pub(crate) const fn increment(&self) -> u32 {
        self.0[1] & 0xFFFF
    }

    /// The buffers the sound has left, counted down by its voice: whether it
    /// has run out once this buffer's is taken.
    pub(crate) fn run_down(&mut self) -> bool {
        self.0[3] = self.0[3].wrapping_sub(1);
        self.0[3].cast_signed() < 0
    }
}

/// A voice module's routine for `ENTRY`, which its stubs call.
fn routine<M: VoiceModule, const ENTRY: u32>(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    voice::routine(os, regs, M::module(), M::VOICES, ENTRY)
}

/// A voice module's routines, in its stubs' order.
pub(crate) const fn routines<M: VoiceModule>() -> [Code; ROUTINES] {
    [
        routine::<M, { entry::FILL }>,
        routine::<M, { entry::UPDATE }>,
        routine::<M, { entry::GATE_ON }>,
        routine::<M, { entry::GATE_OFF }>,
        routine::<M, { entry::INSTANTIATE }>,
        routine::<M, { entry::FREE }>,
    ]
}
