//! Exact rate conversions with no division on the hot path.
//!
//! A counter reading becomes nanoseconds, and a deadline becomes counter
//! ticks, on every clock read, dispatch and timed wait: `v · num / den` for a
//! pair fixed at boot. So the ratio is split once into its whole part and its
//! fraction rounded up to 128 bits, and each conversion is three independent
//! multiplications and their sum. Rounding the fraction up keeps the error
//! never negative and below `2⁻⁶⁴`, short of the `1/den` or more between the
//! true quotient and the next integer, so the floor is exact for every 64-bit
//! `v` (Granlund and Montgomery, "Division by invariant integers using
//! multiplication", PLDI 1994).

use core::num::NonZeroU64;

use tairix_abi::time::NANOS_PER_SEC_U64;

/// A second in nanoseconds, as a divisor.
const SECOND: NonZeroU64 = NonZeroU64::MIN.saturating_add(NANOS_PER_SEC_U64 - 1);

/// `v · num / den` rounded down, for a `num / den` fixed in advance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ratio {
    /// `⌊num / den⌋`.
    whole: u64,
    /// `⌈(num mod den) · 2¹²⁸ / den⌉`, below `2¹²⁸` since the remainder is
    /// below `den`.
    fraction: u128,
}

impl Ratio {
    /// The ratio `num / den`.
    #[must_use]
    pub const fn new(num: u64, den: NonZeroU64) -> Self {
        let divisor = den.get() as u128;
        let rest = (num % den.get()) as u128;
        let (upper, carry) = ((rest << 64) / divisor, (rest << 64) % divisor);
        let (lower, left) = ((carry << 64) / divisor, (carry << 64) % divisor);
        Self {
            whole: num / den.get(),
            fraction: ((upper << 64) | lower) + (left != 0) as u128,
        }
    }

    /// `⌊v · num / den⌋`, or `u64::MAX` where that does not fit.
    #[must_use]
    pub const fn scale(self, v: u64) -> u64 {
        let v = v as u128;
        let fraction =
            (v * (self.fraction >> 64) + ((v * (low(self.fraction) as u128)) >> 64)) >> 64;
        let total = v * self.whole as u128 + fraction;
        if total > u64::MAX as u128 {
            u64::MAX
        } else {
            low(total)
        }
    }
}

/// The low word of `x`.
// Dropping the high word is the point.
#[allow(clippy::cast_possible_truncation)]
const fn low(x: u128) -> u64 {
    x as u64
}

/// A free-running counter's rate, with both of its conversions to and from
/// nanoseconds worked out once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CounterRate {
    hz: u64,
    to_ns: Ratio,
    to_ticks: Ratio,
}

impl CounterRate {
    /// The rate of a counter at `hz`. A counter reporting none converts as
    /// one at 1 Hz, so a malformed frequency makes a wrong clock, never a
    /// division trap; [`Self::hz`] still reports the zero.
    #[must_use]
    pub const fn new(hz: u64) -> Self {
        let divisor = match NonZeroU64::new(hz) {
            Some(hz) => hz,
            None => NonZeroU64::MIN,
        };
        Self {
            hz,
            to_ns: Ratio::new(NANOS_PER_SEC_U64, divisor),
            to_ticks: Ratio::new(divisor.get(), SECOND),
        }
    }

    /// The frequency the counter reported.
    #[must_use]
    pub const fn hz(self) -> u64 {
        self.hz
    }

    /// `ticks` of the counter in nanoseconds, rounded down and saturated.
    #[must_use]
    pub const fn ticks_to_ns(self, ticks: u64) -> u64 {
        self.to_ns.scale(ticks)
    }

    /// `ns` in ticks of the counter, rounded down and saturated.
    #[must_use]
    pub const fn ns_to_ticks(self, ns: u64) -> u64 {
        self.to_ticks.scale(ns)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;

    /// What [`Ratio::scale`] must answer, by 128-bit division.
    fn divided(v: u64, num: u64, den: u64) -> u64 {
        u64::try_from(u128::from(v) * u128::from(num) / u128::from(den)).unwrap_or(u64::MAX)
    }

    /// Operands at the edges the rounded fraction must hold across: the ends
    /// of the range, both sides of every power of two, the clock rates the
    /// ports run at, and the second.
    fn edges() -> std::vec::Vec<u64> {
        let mut edges = std::vec![0, 1, 2, 3, u64::MAX, u64::MAX - 1, NANOS_PER_SEC_U64];
        for bit in 1..64 {
            let power = 1u64 << bit;
            edges.extend([power - 1, power, power + 1]);
        }
        edges.extend([
            19_200_000,
            24_000_000,
            54_000_000,
            62_500_000,
            1_000_000_000,
            2_399_999_999,
            3_000_000_007,
        ]);
        edges
    }

    #[test]
    fn a_ratio_scales_to_the_exact_floor_or_saturates() {
        let edges = edges();
        let stride = if cfg!(miri) { 16 } else { 1 };
        for &num in edges.iter().step_by(stride) {
            for &den in edges.iter().step_by(stride).filter(|&&den| den != 0) {
                let ratio = Ratio::new(num, NonZeroU64::new(den).unwrap());
                for &v in edges.iter().step_by(stride) {
                    assert_eq!(ratio.scale(v), divided(v, num, den), "{v} · {num} / {den}");
                }
            }
        }
    }

    #[test]
    fn a_ratio_agrees_with_division_on_random_operands() {
        let mut prng = tairix_fuzzseed::Prng::new(tairix_fuzzseed::start(
            "ratio_scale",
            tairix_fuzzseed::FUZZ_SEED_ENV,
        ));
        for _ in 0..if cfg!(miri) { 64 } else { 200_000 } {
            // Narrowed operands reach the quotients that fit, which full-width
            // ones mostly saturate past.
            let mut operand = || prng.next_u64() >> (prng.next_u32() % 64);
            let (v, num, den) = (operand(), operand(), operand().max(1));
            let ratio = Ratio::new(num, NonZeroU64::new(den).unwrap());
            assert_eq!(ratio.scale(v), divided(v, num, den), "{v} · {num} / {den}");
        }
    }

    #[test]
    fn a_counter_rate_converts_both_ways_against_its_frequency() {
        let rate = CounterRate::new(1_000_000);
        assert_eq!(rate.hz(), 1_000_000);
        assert_eq!(rate.ns_to_ticks(1_000_000), 1_000);
        assert_eq!(rate.ticks_to_ns(1_000), 1_000_000);
        let cntfrq = CounterRate::new(24_000_000);
        assert_eq!(cntfrq.ns_to_ticks(NANOS_PER_SEC_U64), 24_000_000);
        assert_eq!(cntfrq.ticks_to_ns(24_000_000), NANOS_PER_SEC_U64);
        // Each direction rounds down: a tick of a 24 MHz counter is 41⅔ ns.
        assert_eq!(cntfrq.ticks_to_ns(1), 41);
        assert_eq!(cntfrq.ns_to_ticks(41), 0);
        assert_eq!(cntfrq.ns_to_ticks(42), 1);
    }

    #[test]
    fn a_counter_rate_saturates_rather_than_wrapping() {
        assert_eq!(
            CounterRate::new(1_000_000_000).ns_to_ticks(u64::MAX),
            u64::MAX
        );
        assert_eq!(CounterRate::new(1).ticks_to_ns(u64::MAX), u64::MAX);
        assert_eq!(CounterRate::new(u64::MAX).ns_to_ticks(u64::MAX), u64::MAX);
    }

    #[test]
    fn a_counter_reporting_no_rate_converts_as_one_at_one_hertz() {
        let stopped = CounterRate::new(0);
        assert_eq!(stopped.hz(), 0);
        assert_eq!(stopped.ticks_to_ns(3), 3 * NANOS_PER_SEC_U64);
        assert_eq!(stopped.ns_to_ticks(NANOS_PER_SEC_U64), 1);
    }
}
