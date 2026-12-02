//! The sound system's output on its way to the session's speaker: each
//! buffer's frames, signed 16-bit stereo, carried from their own rate to the
//! speaker's by the one resampler, then played.

use alloc::vec::Vec;

use tairix_abi::driver::audio::SampleFormat;
use tairix_audio::convert::{decode, encode};
use tairix_audio::resample::{FilterBank, Ratio, Resampler};
use tairix_riscos_kernel::audio::{CHANNELS, SAMPLE_BYTES};
use tairix_riscos_kernel::os::Os;

/// The resampler from one rate to the speaker's, and the room it works in.
pub(crate) struct Output {
    /// The buffers' rate exactly, numerator over denominator, in hertz.
    from: (u32, u32),
    /// The speaker's rate, in hertz.
    to: u32,
    bank: FilterBank,
    resampler: Resampler,
    input: Vec<f32>,
    resampled: Vec<f32>,
    bytes: Vec<u8>,
}

impl Output {
    /// The stage carrying `from`, numerator over denominator in hertz, to
    /// `to` hertz, or none where its filter cannot be had.
    pub(crate) fn new(from: (u32, u32), to: u32) -> Option<Self> {
        let ratio = Ratio::new(from.0, from.1.checked_mul(to)?)?;
        let bank = FilterBank::for_ratio(ratio).ok()?;
        let resampler = Resampler::new(&bank, CHANNELS).ok()?;
        Some(Self {
            from,
            to,
            bank,
            resampler,
            input: Vec::new(),
            resampled: Vec::new(),
            bytes: Vec::new(),
        })
    }

    /// Whether the stage carries `from` to `to`.
    pub(crate) fn carries(&self, from: (u32, u32), to: u32) -> bool {
        self.from == from && self.to == to
    }

    /// `frames`, signed 16-bit little-endian stereo, carried to the
    /// speaker's rate and played: whether they were. What the stage has no
    /// room for is dropped, as a speaker short of memory would.
    pub(crate) fn play(&mut self, os: &mut Os<'_>, frames: &[u8]) -> bool {
        let samples = frames.len() / SAMPLE_BYTES;
        if !refilled(&mut self.input, samples) {
            return false;
        }
        let decoded = decode(SampleFormat::S16, frames, &mut self.input);
        let room = self.resampler.max_output_frames(decoded / CHANNELS) * CHANNELS;
        if !refilled(&mut self.resampled, room) {
            return false;
        }
        let Ok((_, produced)) =
            self.resampler
                .process(&self.bank, &self.input[..decoded], &mut self.resampled)
        else {
            return false;
        };
        let samples = produced * CHANNELS;
        self.bytes.clear();
        if self.bytes.try_reserve(samples * SAMPLE_BYTES).is_err() {
            return false;
        }
        self.bytes.resize(samples * SAMPLE_BYTES, 0);
        let written = encode(
            SampleFormat::S16,
            &self.resampled[..samples],
            &mut self.bytes,
        );
        os.play(&self.bytes[..written]);
        true
    }
}

/// `buffer` made `len` samples long, or false where it cannot be.
fn refilled(buffer: &mut Vec<f32>, len: usize) -> bool {
    buffer.clear();
    if buffer.try_reserve(len).is_err() {
        return false;
    }
    buffer.resize(len, 0.0);
    true
}
