//! The discrete Fourier transform: a sequence a power of two long transformed in
//! place ([`Fourier`]) and one of any length twos, threes and fives make out of it
//! ([`Mixed`]), one at a time or several side by side; and a grid's rows transposed
//! so its columns can be transformed as rows.
//!
//! Every operation is done in one fixed order with the twiddles worked out
//! once, so a transform comes out bit for bit the same on every target and
//! whichever core does it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![allow(
    clippy::float_arithmetic,
    reason = "a transform is of reals, in one order on every target"
)]

extern crate alloc;

mod mixed;

use alloc::vec::Vec;
use core::f64::consts::TAU;
use core::ops::{Add, Mul, Neg, Sub};

use tairix_parallel::JobRunner;
use tairix_util::fallible;
use tairix_util::mathf::{self, real};

pub use mixed::Mixed;

/// What a transform is of: a number, or several side by side, each in a
/// transform of its own.
pub trait Number:
    Copy + Send + Sync + Add<Output = Self> + Sub<Output = Self> + Mul<Self::One, Output = Self>
{
    /// One number of it: what all of it is turned by together.
    type One: Copy + Send + Sync + Neg<Output = Self::One>;

    /// `value`, as near as one of it holds.
    fn one(value: f64) -> Self::One;
}

impl Number for f64 {
    type One = Self;

    fn one(value: f64) -> Self {
        value
    }
}

impl Number for f32 {
    type One = Self;

    fn one(value: f64) -> Self {
        mathf::single(value)
    }
}

/// `N` singles side by side, worked on together.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Lanes<const N: usize>(pub [f32; N]);

macro_rules! lanes {
    ($($trait:ident $method:ident $op:tt),*) => {$(
        impl<const N: usize> $trait for Lanes<N> {
            type Output = Self;

            #[inline]
            fn $method(mut self, other: Self) -> Self {
                for (lane, other) in self.0.iter_mut().zip(other.0) {
                    *lane $op other;
                }
                self
            }
        }
    )*};
}

lanes!(Add add +=, Sub sub -=);

impl<const N: usize> Mul<f32> for Lanes<N> {
    type Output = Self;

    #[inline]
    fn mul(mut self, by: f32) -> Self {
        for lane in &mut self.0 {
            *lane *= by;
        }
        self
    }
}

impl<const N: usize> Number for Lanes<N> {
    type One = f32;

    fn one(value: f64) -> f32 {
        mathf::single(value)
    }
}

/// A complex number, or several side by side.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Complex<T = f64> {
    /// The real part.
    pub re: T,
    /// The imaginary part.
    pub im: T,
}

impl<T> Complex<T> {
    /// The number `re + i im`.
    #[must_use]
    pub const fn new(re: T, im: T) -> Self {
        Self { re, im }
    }
}

impl<T: Number> Complex<T> {
    /// It times `by`.
    #[inline]
    #[must_use]
    pub fn turned(self, by: Complex<T::One>) -> Self {
        Self {
            re: self.re * by.re - self.im * by.im,
            im: self.re * by.im + self.im * by.re,
        }
    }

    /// It times the real `by`.
    #[inline]
    #[must_use]
    pub fn times(self, by: T::One) -> Self {
        Self {
            re: self.re * by,
            im: self.im * by,
        }
    }
}

impl<T: Neg<Output = T>> Complex<T> {
    /// Its conjugate.
    #[inline]
    #[must_use]
    pub fn conj(self) -> Self {
        Self::new(self.re, -self.im)
    }
}

impl<const N: usize> Complex<Lanes<N>> {
    /// Nought in every lane.
    pub const NOUGHT: Self = Self {
        re: Lanes([0.0; N]),
        im: Lanes([0.0; N]),
    };
}

impl Complex {
    /// Nought.
    pub const ZERO: Self = Self { re: 0.0, im: 0.0 };

    /// The quotient by `divisor`; nought for a divisor of nought.
    #[must_use]
    pub fn over(self, divisor: Self) -> Self {
        let norm = divisor.re * divisor.re + divisor.im * divisor.im;
        if norm == 0.0 {
            return Self::ZERO;
        }
        (self * divisor.conj()).times(1.0 / norm)
    }
}

impl<T: Add<Output = T>> Add for Complex<T> {
    type Output = Self;

    #[inline]
    fn add(self, other: Self) -> Self {
        Self::new(self.re + other.re, self.im + other.im)
    }
}

impl<T: Sub<Output = T>> Sub for Complex<T> {
    type Output = Self;

    #[inline]
    fn sub(self, other: Self) -> Self {
        Self::new(self.re - other.re, self.im - other.im)
    }
}

impl<T: Number<One = T>> Mul for Complex<T> {
    type Output = Self;

    #[inline]
    fn mul(self, other: Self) -> Self {
        self.turned(other)
    }
}

/// `e^(-2πik/length)` for each `k` below `count`; `None` for a length past 2³² - 1,
/// or when the heap will not hold them.
fn twiddles<T: Number>(count: usize, length: usize) -> Option<Vec<Complex<T::One>>> {
    // No longer one is counted exactly below, nor held but by a machine of its own.
    u32::try_from(length).ok()?;
    fallible::collected(
        count,
        (0..count).map(|k| {
            let angle = -TAU * real(k) / real(length);
            Complex::new(T::one(mathf::cos(angle)), T::one(mathf::sin(angle)))
        }),
    )
}

/// The transform of sequences of one length, a power of two: its twiddles
/// `e^(-2πik/n)` for every `k` below half the length.
#[derive(Debug)]
pub struct Fourier<T: Number = f64> {
    length: usize,
    twiddles: Vec<Complex<T::One>>,
}

impl<T: Number> Fourier<T> {
    /// The transform of sequences `length` long; `None` for a length that is
    /// not a power of two, one past 2³¹, or when the heap will not hold its
    /// twiddles.
    #[must_use]
    pub fn new(length: usize) -> Option<Self> {
        if !length.is_power_of_two() {
            return None;
        }
        let twiddles = twiddles::<T>(length / 2, length)?;
        Some(Self { length, twiddles })
    }

    /// How long the sequences are.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.length
    }

    /// Whether they are of nothing, which none is.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// `values` transformed in place, `X_k = Σ x_j e^(-2πijk/n)`, unscaled;
    /// `None`, leaving them as they were, when they are not its length.
    pub fn forward(&self, values: &mut [Complex<T>]) -> Option<()> {
        self.transform(values, false)
    }

    /// `values` transformed back in place, `x_j = (1/n) Σ X_k e^(2πijk/n)`;
    /// `None`, leaving them as they were, when they are not its length.
    pub fn inverse(&self, values: &mut [Complex<T>]) -> Option<()> {
        self.backward(values)?;
        let scale = T::one(1.0 / real(self.length));
        for value in values.iter_mut() {
            *value = value.times(scale);
        }
        Some(())
    }

    /// `values` transformed back in place, `x_j = Σ X_k e^(2πijk/n)`, unscaled;
    /// `None`, leaving them as they were, when they are not its length.
    pub fn backward(&self, values: &mut [Complex<T>]) -> Option<()> {
        self.transform(values, true)
    }

    /// Cooley and Tukey's iterative transform: the values set in
    /// bit-reversed order, then combined in butterflies of doubling span.
    fn transform(&self, values: &mut [Complex<T>], backward: bool) -> Option<()> {
        let length = self.length;
        if values.len() != length {
            return None;
        }
        if length < 2 {
            return Some(());
        }
        let bits = length.trailing_zeros();
        for index in 0..length {
            let reversed = index.reverse_bits() >> (usize::BITS - bits);
            if reversed > index {
                values.swap(index, reversed);
            }
        }
        let mut span = 1;
        while span < length {
            let stride = length / (2 * span);
            for start in (0..length).step_by(2 * span) {
                for offset in 0..span {
                    let twiddle = *self.twiddles.get(offset * stride)?;
                    let twiddle = if backward {
                        Complex::new(twiddle.re, -twiddle.im)
                    } else {
                        twiddle
                    };
                    let (low, high) = (start + offset, start + offset + span);
                    let carried = values.get(high)?.turned(twiddle);
                    let kept = *values.get(low)?;
                    values[low] = kept + carried;
                    values[high] = kept - carried;
                }
            }
            span *= 2;
        }
        Some(())
    }
}

/// The signed frequency of bin `index` of a transform `length` long, in
/// cycles over the length: `0, 1, …, n/2 - 1, -n/2, …, -1`.
#[must_use]
pub fn frequency(index: usize, length: usize) -> f64 {
    if 2 * index < length {
        real(index)
    } else {
        real(index) - real(length)
    }
}

/// Transform each row of `values`, `fourier`'s length apiece, in bands of `per`
/// rows across `runner`: [forward](Fourier::forward), or where `inverse` as
/// [`Fourier::inverse`] undoes it. `None` when the rows are not its length.
pub fn rows<T: Number>(
    fourier: &Fourier<T>,
    values: &mut [Complex<T>],
    (per, inverse): (usize, bool),
    runner: &dyn JobRunner,
) -> Option<()> {
    let length = fourier.len();
    if length == 0 || !values.len().is_multiple_of(length) {
        return None;
    }
    let failed = tairix_parallel::fold_bands(
        runner,
        values,
        (0, per.max(1).saturating_mul(length)),
        false,
        &|_, band| {
            band.chunks_mut(length).any(|row| {
                if inverse {
                    fourier.inverse(row).is_none()
                } else {
                    fourier.forward(row).is_none()
                }
            })
        },
        &|one, other| one || other,
    );
    (!failed).then_some(())
}

/// Rows of the transpose of `from`, a grid of `rows` rows by `columns`
/// columns, written into `to` from its row `first`: each row of the
/// transpose is one of `from`'s columns, and `to` holds as many of them as
/// it has room for, in bands of `per` across `runner`. `None` when the grids
/// are not the size they are said to be.
pub fn transposed<T: Number>(
    from: &[Complex<T>],
    (rows, columns): (usize, usize),
    to: &mut [Complex<T>],
    (first, per): (usize, usize),
    runner: &dyn JobRunner,
) -> Option<()> {
    let wanted = to.len().checked_div(rows)?;
    if from.len() != rows.checked_mul(columns)?
        || !to.len().is_multiple_of(rows)
        || first.checked_add(wanted)? > columns
    {
        return None;
    }
    let per = per.max(1);
    let apiece = per.saturating_mul(rows);
    tairix_parallel::for_each_band(runner, to, (0, apiece), &|band, values| {
        // A source row at a time, the band's columns side by side in it
        // rather than a whole row apart down each.
        let start = first + band * per;
        let lines = values.len() / rows;
        for row in 0..rows {
            let at = row * columns + start;
            let across = from.get(at..at + lines).unwrap_or_default();
            for (line, &value) in across.iter().enumerate() {
                if let Some(slot) = values.get_mut(line * rows + row) {
                    *slot = value;
                }
            }
        }
    });
    Some(())
}

#[cfg(test)]
mod tests;
