//! VIDC1's colour registers as tier 1 models them: the sixteen palette
//! registers, the border and the three cursor colours, each a colour word as
//! the VLSI data manual lays it out — red in bits 0 to 3, green 4 to 7, blue
//! 8 to 11, supremacy in 12 — and each taking effect from the next frame.
//! One changed twice in a frame is a raster effect, which tier 1 refuses.

use tairix_riscos_vdu::hardware::{Colour, COLOUR_REGISTERS};

/// The bits of a colour word VIDC1 holds.
const COLOUR_BITS: u32 = 0x1FFF;
/// The supremacy bit.
const SUPREMACY: u32 = 1 << 12;
/// A palette word's low byte, all ones for supremacy.
const SUPREME: u32 = 0xFF;

/// A colour register written, waiting for the next frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Pending {
    /// Its colour word.
    pub(crate) value: u32,
    /// How often the drivers had set it when it was written: a setting of
    /// theirs since stands, as their later write to the register would.
    pub(crate) drivers: u32,
}

/// VIDC1's colour registers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Vidc1 {
    /// Each register as the frame began with it.
    began: [u32; COLOUR_REGISTERS],
    /// What each was written with this frame.
    pending: [Option<Pending>; COLOUR_REGISTERS],
}

/// `value`'s colour as a palette word: each four-bit channel widened by
/// repeating it, as VIDC1 shows it, supremacy in its low byte.
pub(crate) const fn palette_word(value: u32) -> u32 {
    let red = (value & 0xF) * 0x11;
    let green = ((value >> 4) & 0xF) * 0x11;
    let blue = ((value >> 8) & 0xF) * 0x11;
    let supreme = if value & SUPREMACY != 0 { SUPREME } else { 0 };
    (blue << 24) | (green << 16) | (red << 8) | supreme
}

/// A palette word's colour as VIDC1 holds it: each channel's top four bits.
pub(crate) const fn colour_word(word: u32) -> u32 {
    let red = (word >> 12) & 0xF;
    let green = (word >> 20) & 0xF;
    let blue = (word >> 28) & 0xF;
    let supreme = if word & 0x80 != 0 { SUPREMACY } else { 0 };
    red | (green << 4) | (blue << 8) | supreme
}

impl Vidc1 {
    pub(crate) const fn new() -> Self {
        Self {
            began: [0; COLOUR_REGISTERS],
            pending: [None; COLOUR_REGISTERS],
        }
    }

    /// `colour`'s register written with `word`'s colour, the drivers having
    /// set it `drivers` times: false, holding nothing, where that changes it
    /// a second time this frame.
    pub(crate) fn write(&mut self, colour: Colour, word: u32, drivers: u32) -> bool {
        let index = colour.index();
        let value = word & COLOUR_BITS;
        let changed = |held: Pending| held.value != self.began[index];
        if self.pending[index].is_some_and(|held| held.value != value && changed(held)) {
            return false;
        }
        self.pending[index] = Some(Pending { value, drivers });
        true
    }

    /// Whether a register waits for the next frame.
    pub(crate) fn waiting(&self) -> bool {
        self.pending.iter().any(Option::is_some)
    }

    /// The registers written this frame, by [`Colour::index`], taken at its
    /// end.
    pub(crate) fn take(&mut self) -> [Option<Pending>; COLOUR_REGISTERS] {
        core::mem::replace(&mut self.pending, [None; COLOUR_REGISTERS])
    }

    /// Each register the drivers have set since they had set it `from`
    /// times, `to` now, and the program has not written this frame, as
    /// `shown` has it: what they set is what the program's first change of
    /// it is from.
    pub(crate) fn follow(
        &mut self,
        shown: &[Option<u32>; COLOUR_REGISTERS],
        (from, to): (&[u32; COLOUR_REGISTERS], &[u32; COLOUR_REGISTERS]),
    ) {
        for (index, began) in self.began.iter_mut().enumerate() {
            if from[index] != to[index] && self.pending[index].is_none() {
                if let Some(word) = shown[index] {
                    *began = colour_word(word);
                }
            }
        }
    }

    /// The next frame begun with each register as `shown` has it, a palette
    /// word, after the last frame's writes took effect; one no colour of the
    /// mode reads as `held`, the colour word it was last written with.
    pub(crate) fn begin(
        &mut self,
        shown: &[Option<u32>; COLOUR_REGISTERS],
        held: &[Option<u32>; COLOUR_REGISTERS],
    ) {
        for ((began, &shown), &held) in self.began.iter_mut().zip(shown).zip(held) {
            if let Some(value) = shown.map(colour_word).or(held) {
                *began = value;
            }
        }
    }
}

#[cfg(test)]
mod tests;
