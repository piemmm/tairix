//! The transform of a length that is no power of two: the sum written out, in each precision
//! and however many at once, and the same as the one in place where both take the length.

use alloc::vec::Vec;

use super::Mixed;
use crate::tests::{close, naive, values};
use crate::{Complex, Fourier, Lanes};
use tairix_util::mathf::{real, single};

/// Every length to 128 but those another prime divides, and the codecs' own past it.
fn lengths() -> impl Iterator<Item = usize> {
    let small = (1..=128).filter(|&length| Mixed::<f64>::new(length).is_some());
    small.chain([240, 480, 960, 1024, 2048])
}

#[test]
fn a_transform_of_any_length_it_takes_is_the_sum_written_out() {
    for length in lengths() {
        let input = values(length, 11);
        let wanted = naive(&input);
        let mixed = Mixed::new(length).expect("a transform");
        assert_eq!(mixed.len(), length);
        let mut out = alloc::vec![Complex::ZERO; length];
        assert!(mixed.forward(&input, &mut out).is_some());
        assert!(close(&out, &wanted, 1e-9 * real(length)), "length {length}");

        // In singles, by themselves and side by side.
        let narrow = |value: &Complex| Complex::new(single(value.re), single(value.im));
        let singles: Vec<Complex<f32>> = input.iter().map(narrow).collect();
        let mut alone = alloc::vec![Complex::default(); length];
        let mixed = Mixed::<f32>::new(length).expect("a transform");
        assert!(mixed.forward(&singles, &mut alone).is_some());
        let wide = |value: &Complex<f32>| Complex::new(f64::from(value.re), f64::from(value.im));
        let widened: Vec<Complex> = alone.iter().map(wide).collect();
        assert!(
            close(&widened, &wanted, 2e-6 * real(length)),
            "length {length}"
        );

        let beside =
            |value: &Complex<f32>| Complex::new(Lanes([value.re, 0.0]), Lanes([value.im, 0.0]));
        let pairs: Vec<_> = singles.iter().map(beside).collect();
        let mut together = alloc::vec![Complex::<Lanes<2>>::NOUGHT; length];
        let mixed = Mixed::<Lanes<2>>::new(length).expect("a transform");
        assert!(mixed.forward(&pairs, &mut together).is_some());
        for (one, both) in alone.iter().zip(&together) {
            assert_eq!((one.re, one.im), (both.re.0[0], both.im.0[0]));
            assert!(both.re.0[1] == 0.0 && both.im.0[1] == 0.0, "a lane leaks");
        }
    }
}

#[test]
fn it_agrees_with_the_one_in_place() {
    for length in [1, 2, 64, 512] {
        let input = values(length, 2);
        let mut placed = input.clone();
        let fourier = Fourier::new(length).expect("a transform");
        assert!(fourier.forward(&mut placed).is_some());
        let mut out = alloc::vec![Complex::ZERO; length];
        let mixed = Mixed::new(length).expect("a transform");
        assert!(mixed.forward(&input, &mut out).is_some());
        assert!(
            close(&out, &placed, 1e-11 * real(length)),
            "length {length}"
        );
    }
}

#[test]
fn a_length_another_prime_divides_has_none_and_another_s_is_refused() {
    for length in [0, 7, 14, 44, 49, 1 << 33] {
        assert!(Mixed::<f64>::new(length).is_none(), "{length}");
    }
    let mixed = Mixed::<f64>::new(6).expect("a transform");
    let mut out = alloc::vec![Complex::new(3.0, 4.0); 6];
    let before = out.clone();
    for length in [0, 5, 7] {
        assert!(mixed.forward(&values(length, 1), &mut out).is_none());
    }
    assert!(mixed.forward(&values(6, 1), &mut out[..5]).is_none());
    assert_eq!(out, before);
}
