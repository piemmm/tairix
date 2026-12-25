//! The software device's texel codec, for a model of another device whose
//! tile buffer moves texels to and from memory: what each format holds is
//! one definition whichever device draws it.

use crate::software::texel::{decode, encode, Plane, Srgb};
use crate::Format;

/// The codec, its sRGB transfer tabulated.
pub struct Texels(Srgb);

impl Texels {
    /// It, its tables made.
    #[must_use]
    pub fn new() -> Self {
        Self(Srgb::new())
    }

    /// The colour texel of `format` stored as `raw`, its words little-endian
    /// and its first lowest, as a shader reads it: a float's bits, an
    /// integer's value, nought for a channel the format lacks and one for its
    /// alpha.
    #[must_use]
    pub fn read(&self, format: Format, raw: [u32; 4]) -> [u32; 4] {
        decode(format, Plane::Colour, raw, &self.0)
    }

    /// The colour texel of `format` that holds `value`, as a shader holds it.
    #[must_use]
    pub fn write(&self, format: Format, value: [u32; 4]) -> [u32; 4] {
        encode(format, Plane::Colour, value, &self.0)
    }
}

impl Default for Texels {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Debug for Texels {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Texels").finish_non_exhaustive()
    }
}
