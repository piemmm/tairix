//! The shared cosine transforms (`plans/SOUND.md` §The shared transform): the
//! DCT-IV, the MDCT pair over it, and the DCT-II, each reached through the one
//! Fourier transform of `lib/fourier`.
//!
//! The DCT-IV and the MDCT ride a half- and a quarter-length transform, and the
//! DCT-II a half-length one over its real input (Makhoul, IEEE Trans. ASSP 28(1),
//! 1980). Every constant is worked in double precision and rounded once.

use alloc::vec::Vec;

use tairix_fourier::Mixed;
use tairix_util::fallible::filled;
use tairix_util::mathf::{cos, sin};

use crate::single;

type Complex = tairix_fourier::Complex<f32>;
type Fft = Mixed<f32>;

/// `exp(-iθ)`.
fn turn(theta: f64) -> Complex {
    Complex::new(single(cos(theta)), single(-sin(theta)))
}

/// `count` turns of `exp(-iπ(k + offset)/span)`, from `k = 0`.
fn turns(count: usize, offset: f64, span: f64) -> Option<Vec<Complex>> {
    let mut out = filled(count, Complex::default())?;
    for (slot, k) in out.iter_mut().zip(0u32..) {
        *slot = turn(core::f64::consts::PI * (f64::from(k) + offset) / span);
    }
    Some(out)
}

/// A DCT-IV of one even length `M`, over an FFT of `M / 2` points:
/// `out[m] = Σ input[k] cos(π/M (m + ½)(k + ½))`.
pub(crate) struct Dct4 {
    fft: Fft,
    /// `exp(-iπ(k + ¼)/M)`.
    pre: Vec<Complex>,
    /// `exp(-iπk/M)`.
    post: Vec<Complex>,
    folded: Vec<Complex>,
    spectrum: Vec<Complex>,
}

impl Dct4 {
    /// The DCT-IV of `len` points, or `None` for an odd length, one whose
    /// half has a prime factor above 5, or one that cannot be allocated.
    pub(crate) fn new(len: usize) -> Option<Self> {
        if len == 0 || !len.is_multiple_of(2) {
            return None;
        }
        let half = len / 2;
        let span = f64::from(u32::try_from(len).ok()?);
        Some(Self {
            fft: Fft::new(half)?,
            pre: turns(half, 0.25, span)?,
            post: turns(half, 0.0, span)?,
            folded: filled(half, Complex::default())?,
            spectrum: filled(half, Complex::default())?,
        })
    }

    /// Its length.
    pub(crate) fn len(&self) -> usize {
        2 * self.fft.len()
    }

    /// Transform `input` into `out`, each [`Self::len`] long.
    pub(crate) fn process(&mut self, input: &[f32], out: &mut [f32]) {
        let len = self.len();
        if input.len() < len || out.len() < len {
            return;
        }
        for (k, (slot, pre)) in self.folded.iter_mut().zip(&self.pre).enumerate() {
            *slot = Complex::new(input[2 * k], input[len - 1 - 2 * k]) * *pre;
        }
        let _ = self.fft.forward(&self.folded, &mut self.spectrum);
        for (j, (bin, post)) in self.spectrum.iter().zip(&self.post).enumerate() {
            let turned = *bin * *post;
            out[2 * j] = turned.re;
            out[len - 1 - 2 * j] = -turned.im;
        }
    }
}

/// The MDCT pair of one block length `2M`, `M` coefficients a block, over a
/// DCT-IV of `M` points: `X[k] = Σ x[n] cos(π/M (n + ½ + M/2)(k + ½))`, and
/// the inverse summing the same kernel without scaling.
pub(crate) struct Mdct {
    dct4: Dct4,
    work: Vec<f32>,
}

impl Mdct {
    /// The MDCT of `block` samples, `block / 2` coefficients, or `None` for a
    /// block not a multiple of four whose quarter has a prime factor above 5.
    pub(crate) fn new(block: usize) -> Option<Self> {
        if !block.is_multiple_of(4) {
            return None;
        }
        let coefficients = block / 2;
        Some(Self {
            dct4: Dct4::new(coefficients)?,
            work: filled(coefficients, 0.0)?,
        })
    }

    /// Coefficients a block, half its samples.
    pub(crate) fn coefficients(&self) -> usize {
        self.dct4.len()
    }

    /// The `2M` samples `coefficients`' `M` make, unwindowed, into `out`.
    pub(crate) fn inverse(&mut self, coefficients: &[f32], out: &mut [f32]) {
        let m = self.coefficients();
        if coefficients.len() < m || out.len() < 2 * m {
            return;
        }
        self.dct4.process(coefficients, &mut self.work);
        let quarter = m / 2;
        let u = &self.work;
        for (n, sample) in out[..2 * m].iter_mut().enumerate() {
            *sample = if n < quarter {
                u[n + quarter]
            } else if n < m + quarter {
                -u[m + quarter - 1 - n]
            } else {
                -u[n - m - quarter]
            };
        }
    }

    /// The `M` coefficients `samples`' `2M` make, already windowed, into
    /// `out`: the direction the aliasing-cancellation test checks the inverse
    /// against, which no decoder runs.
    #[cfg(test)]
    pub(crate) fn forward(&mut self, samples: &[f32], out: &mut [f32]) {
        let coefficients = self.coefficients();
        if samples.len() < 2 * coefficients || out.len() < coefficients {
            return;
        }
        let quarter = coefficients / 2;
        let (first, rest) = samples[..2 * coefficients].split_at(quarter);
        let (second, rest) = rest.split_at(quarter);
        let (third, fourth) = rest.split_at(quarter);
        let (folded_back, folded_front) = self.work.split_at_mut(quarter);
        for (i, slot) in folded_back.iter_mut().enumerate() {
            *slot = -third[quarter - 1 - i] - fourth[i];
        }
        for (i, slot) in folded_front.iter_mut().enumerate() {
            *slot = first[i] - second[quarter - 1 - i];
        }
        self.dct4.process(&self.work, out);
    }
}

/// A DCT-II of one even length `N`, over an FFT of `N / 2` points of its real
/// input: `out[m] = Σ input[k] cos(πm(2k + 1)/(2N))`.
pub(crate) struct Dct2 {
    fft: Fft,
    /// `exp(-2πim/N)`, for `m` up to `N / 2`.
    split: Vec<Complex>,
    /// `exp(-iπm/(2N))`, for each `m`.
    shift: Vec<Complex>,
    packed: Vec<Complex>,
    spectrum: Vec<Complex>,
}

impl Dct2 {
    /// The DCT-II of `len` points, or `None` for an odd length, one whose
    /// half has a prime factor above 5, or one that cannot be allocated.
    pub(crate) fn new(len: usize) -> Option<Self> {
        if len == 0 || !len.is_multiple_of(2) {
            return None;
        }
        let half = len / 2;
        let span = f64::from(u32::try_from(len).ok()?);
        Some(Self {
            fft: Fft::new(half)?,
            split: turns(half + 1, 0.0, span / 2.0)?,
            shift: turns(len, 0.0, 2.0 * span)?,
            packed: filled(half, Complex::default())?,
            spectrum: filled(half, Complex::default())?,
        })
    }

    /// Its length.
    pub(crate) fn len(&self) -> usize {
        2 * self.fft.len()
    }

    /// Transform `input` into `out`, each [`Self::len`] long.
    pub(crate) fn process(&mut self, input: &[f32], out: &mut [f32]) {
        let len = self.len();
        let half = len / 2;
        if input.len() < len || out.len() < len {
            return;
        }
        // The even samples ascending, then the odd ones descending, packed in
        // pairs as one complex sequence of half the length.
        let reordered = |at: usize| {
            if at < half {
                input[2 * at]
            } else {
                input[2 * (len - 1 - at) + 1]
            }
        };
        for (k, slot) in self.packed.iter_mut().enumerate() {
            *slot = Complex::new(reordered(2 * k), reordered(2 * k + 1));
        }
        let _ = self.fft.forward(&self.packed, &mut self.spectrum);
        let full = |m: usize| {
            let z = self.spectrum[m % half];
            let mirror = self.spectrum[(half - m % half) % half].conj();
            let even = (z + mirror).times(0.5);
            let odd = (z - mirror).times(0.5);
            // Times `-i`.
            even + self.split[m] * Complex::new(odd.im, -odd.re)
        };
        for (m, sample) in out[..len].iter_mut().enumerate() {
            let bin = if m <= half {
                full(m)
            } else {
                full(len - m).conj()
            };
            *sample = (self.shift[m] * bin).re;
        }
    }
}

#[cfg(test)]
#[path = "transform_tests.rs"]
mod tests;
