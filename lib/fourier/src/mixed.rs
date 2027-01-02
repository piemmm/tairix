//! The transform of sequences of any length made of twos, threes and fives.

use alloc::vec::Vec;

use tairix_util::fallible;

use super::{twiddles, Complex, Number};

/// The forward transform of sequences of one length, which twos, threes and fives multiply
/// to, out of place: Cooley and Tukey's, a radix of each stage's own, four where it may be.
#[derive(Debug)]
pub struct Mixed<T: Number = f64> {
    /// Each stage's radix and the length below it, outermost first.
    stages: Vec<(usize, usize)>,
    /// `e^(-2πik/n)` for each `k` below the length.
    twiddles: Vec<Complex<T::One>>,
}

impl<T: Number> Mixed<T> {
    /// The transform of sequences `length` long; `None` for an empty one, one some other
    /// prime divides, one past 2³² - 1, or when the heap will not hold its twiddles.
    #[must_use]
    pub fn new(length: usize) -> Option<Self> {
        if length == 0 {
            return None;
        }
        let mut stages = Vec::new();
        let mut rest = length;
        while rest > 1 {
            let radix = [4, 2, 3, 5]
                .into_iter()
                .find(|&radix| rest.is_multiple_of(radix))?;
            rest /= radix;
            fallible::try_push(&mut stages, (radix, rest)).ok()?;
        }
        Some(Self {
            stages,
            twiddles: twiddles::<T>(length, length)?,
        })
    }

    /// How long the sequences are.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.twiddles.len()
    }

    /// Whether they are of nothing, which none is.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.twiddles.is_empty()
    }

    /// `input` transformed into `out`, `X_k = Σ x_j e^(-2πijk/n)`, unscaled; `None`, `out`
    /// as it was, when either is not its length.
    pub fn forward(&self, input: &[Complex<T>], out: &mut [Complex<T>]) -> Option<()> {
        let length = self.len();
        if input.len() != length || out.len() != length {
            return None;
        }
        if self.stages.is_empty() {
            out.copy_from_slice(input);
        } else {
            self.work(out, input, 1, &self.stages);
        }
        Some(())
    }

    fn work(
        &self,
        out: &mut [Complex<T>],
        input: &[Complex<T>],
        stride: usize,
        stages: &[(usize, usize)],
    ) {
        let Some((&(radix, below), inner)) = stages.split_first() else {
            return;
        };
        if below == 1 {
            for (slot, value) in out.iter_mut().zip(input.iter().step_by(stride)) {
                *slot = *value;
            }
        } else {
            for (at, part) in out.chunks_exact_mut(below).enumerate() {
                self.work(part, &input[at * stride..], stride * radix, inner);
            }
        }
        match radix {
            2 => self.by_two(out, stride, below),
            3 => self.by_three(out, stride, below),
            4 => self.by_four(out, stride, below),
            _ => self.by_five(out, stride, below),
        }
    }

    fn by_two(&self, out: &mut [Complex<T>], stride: usize, m: usize) {
        let (low, high) = out.split_at_mut(m);
        for (k, (low, high)) in low.iter_mut().zip(high.iter_mut()).enumerate() {
            let turned = high.turned(self.twiddles[k * stride]);
            *high = *low - turned;
            *low = *low + turned;
        }
    }

    fn by_three(&self, out: &mut [Complex<T>], stride: usize, m: usize) {
        let (half, third) = (T::one(0.5), self.twiddles[stride * m].im);
        for k in 0..m {
            let one = out[k + m].turned(self.twiddles[k * stride]);
            let two = out[k + 2 * m].turned(self.twiddles[2 * k * stride]);
            let sum = one + two;
            let apart = (one - two).times(third);
            let middle = out[k] - sum.times(half);
            out[k] = out[k] + sum;
            out[k + 2 * m] = Complex::new(middle.re + apart.im, middle.im - apart.re);
            out[k + m] = Complex::new(middle.re - apart.im, middle.im + apart.re);
        }
    }

    fn by_four(&self, out: &mut [Complex<T>], stride: usize, m: usize) {
        for k in 0..m {
            let one = out[k + m].turned(self.twiddles[k * stride]);
            let two = out[k + 2 * m].turned(self.twiddles[2 * k * stride]);
            let three = out[k + 3 * m].turned(self.twiddles[3 * k * stride]);
            let (even, odd) = (out[k] + two, out[k] - two);
            let (sum, apart) = (one + three, one - three);
            out[k + 2 * m] = even - sum;
            out[k] = even + sum;
            out[k + m] = Complex::new(odd.re + apart.im, odd.im - apart.re);
            out[k + 3 * m] = Complex::new(odd.re - apart.im, odd.im + apart.re);
        }
    }

    fn by_five(&self, out: &mut [Complex<T>], stride: usize, m: usize) {
        let fifth = self.twiddles[stride * m];
        let second = self.twiddles[2 * stride * m];
        for k in 0..m {
            let none = out[k];
            let one = out[k + m].turned(self.twiddles[k * stride]);
            let two = out[k + 2 * m].turned(self.twiddles[2 * k * stride]);
            let three = out[k + 3 * m].turned(self.twiddles[3 * k * stride]);
            let four = out[k + 4 * m].turned(self.twiddles[4 * k * stride]);
            let (outer, outer_apart) = (one + four, one - four);
            let (inner, inner_apart) = (two + three, two - three);
            out[k] = none + outer + inner;
            let near = none + outer.times(fifth.re) + inner.times(second.re);
            let across = Complex::new(
                outer_apart.im * fifth.im + inner_apart.im * second.im,
                outer_apart.re * -fifth.im - inner_apart.re * second.im,
            );
            out[k + m] = near - across;
            out[k + 4 * m] = near + across;
            let far = none + outer.times(second.re) + inner.times(fifth.re);
            let across = Complex::new(
                outer_apart.im * -second.im + inner_apart.im * fifth.im,
                outer_apart.re * second.im - inner_apart.re * fifth.im,
            );
            out[k + 2 * m] = far + across;
            out[k + 3 * m] = far - across;
        }
    }
}

#[cfg(test)]
#[path = "mixed_tests.rs"]
mod tests;
