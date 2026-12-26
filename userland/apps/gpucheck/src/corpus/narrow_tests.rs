//! The narrow families' answers on the software device held to what 16 bits
//! give, worked out here in integers and singles of the host's; and every half
//! given or answered exactly held to being one no rounding tells apart.

use alloc::vec::Vec;

use tairix_util::mathf::{from_half, quantized_to_half};

use super::*;
use crate::corpus::tests::left;
use crate::corpus::FOLD;

/// Every pair the integer families' instructions are given.
fn pairs() -> impl Iterator<Item = (u16, u16)> {
    PAIRS.into_iter().flat_map(|pair| {
        let [left, right] = pair.map(|values| values.map(low));
        left.into_iter().zip(right)
    })
}

/// The low half of `value`, an integer of either sign.
fn low(value: i32) -> u16 {
    let [low, high, ..] = value.to_le_bytes();
    u16::from_le_bytes([low, high])
}

/// An instruction, and what it answers of two.
type Answers<T, By, R> = (&'static str, fn(T, By) -> R);

const INTEGERS: &str = "the corpus's narrow integers";
const EDGES: &str = "the corpus's narrow integers at their edges";

fn signed(value: i32) -> u32 {
    i32::from(i16::try_from(value).expect("within 16 bits")).cast_unsigned()
}

#[test]
fn an_integer_s_answers_are_16_bits() {
    let unsigned: [Answers<u16, u16, u16>; 10] = [
        ("IAdd", u16::wrapping_add),
        ("ISub", u16::wrapping_sub),
        ("IMul", u16::wrapping_mul),
        ("UDiv", |a, b| a / b),
        ("UMod", |a, b| a % b),
        ("Not", |a, _| !a),
        ("BitwiseOr", |a, b| a | b),
        ("BitwiseAnd", |a, b| a & b),
        ("UMin", u16::min),
        ("UMax", u16::max),
    ];
    for (case, answers) in unsigned {
        let right: Vec<u32> = pairs().map(|(a, b)| answers(a, b).into()).collect();
        assert_eq!(left(INTEGERS, case), right, "{case}");
    }
    let signs: [Answers<i16, i16, i16>; 9] = [
        ("SDiv", |a, b| a / b),
        ("SRem", |a, b| a % b),
        ("SMod", |a, b| (a % b + b) % b),
        ("SNegate", |a, _| -a),
        ("BitwiseXor", |a, b| a ^ b),
        ("SAbs", |a, _| a.abs()),
        ("SSign", |a, _| a.signum()),
        ("SMin", i16::min),
        ("SMax", i16::max),
    ];
    for (case, answers) in signs {
        let right: Vec<u32> = pairs()
            .map(|(a, b)| signed(answers(a.cast_signed(), b.cast_signed()).into()))
            .collect();
        assert_eq!(left(INTEGERS, case), right, "{case}");
    }
    let shifts: [Answers<u16, u32, u32>; 3] = [
        ("ShiftLeftLogical", |a, by| (a << by).into()),
        ("ShiftRightLogical", |a, by| (a >> by).into()),
        ("ShiftRightArithmetic", |a, by| {
            signed((a.cast_signed() >> by).into())
        }),
    ];
    for (case, answers) in shifts {
        let of = pairs().zip(SHIFTS.into_iter().cycle());
        let right: Vec<u32> = of.map(|((a, _), by)| answers(a, by)).collect();
        assert_eq!(left(INTEGERS, case), right, "{case}");
    }
    let orders: [Answers<u16, u16, bool>; 10] = [
        ("IEqual", |a, b| a == b),
        ("INotEqual", |a, b| a != b),
        ("UGreaterThan", |a, b| a > b),
        ("UGreaterThanEqual", |a, b| a >= b),
        ("ULessThan", |a, b| a < b),
        ("ULessThanEqual", |a, b| a <= b),
        ("SGreaterThan", |a, b| a.cast_signed() > b.cast_signed()),
        ("SGreaterThanEqual", |a, b| {
            a.cast_signed() >= b.cast_signed()
        }),
        ("SLessThan", |a, b| a.cast_signed() < b.cast_signed()),
        ("SLessThanEqual", |a, b| a.cast_signed() <= b.cast_signed()),
    ];
    for (case, holds) in orders {
        let right: Vec<u32> = pairs().map(|(a, b)| holds(a, b).into()).collect();
        assert_eq!(left(INTEGERS, case), right, "{case}");
    }
}

/// Both results of each operation of two, the first of four pairs and then the
/// second; and the squares beside them.
#[test]
fn an_integer_s_two_results_are_16_bits_each() {
    let parts = |word: u32| [word & 0xffff, word >> 16];
    let of = |answers: &dyn Fn(u16, u16) -> [u32; 2]| -> Vec<u32> {
        let both: Vec<[u32; 2]> = pairs().map(|(a, b)| answers(a, b)).collect();
        both.chunks(4)
            .flat_map(|four| [0, 1].map(|at| four.iter().map(move |both| both[at])))
            .flatten()
            .collect()
    };
    let wide = |a: u16, b: u16| (u32::from(a), u32::from(b));
    assert_eq!(
        left(INTEGERS, "IAddCarry"),
        of(&|a, b| {
            let (a, b) = wide(a, b);
            parts(a + b)
        })
    );
    assert_eq!(
        left(INTEGERS, "ISubBorrow"),
        of(&|a, b| [a.wrapping_sub(b).into(), (a < b).into()])
    );
    assert_eq!(
        left(INTEGERS, "UMulExtended"),
        of(&|a, b| {
            let (a, b) = wide(a, b);
            parts(a * b)
        })
    );
    assert_eq!(
        left(INTEGERS, "SMulExtended"),
        of(&|a, b| {
            let product = i32::from(a.cast_signed()) * i32::from(b.cast_signed());
            [
                signed(low(product).cast_signed().into()),
                signed(product >> 16),
            ]
        })
    );
    let squares = SQUARED.map(|word| word.wrapping_mul(word));
    assert_eq!(left(INTEGERS, "IMul of words"), squares.repeat(8));
}

#[test]
fn an_integer_is_selected_and_clamped_as_16_bits() {
    let less = |(a, b): (u16, u16)| {
        let below = a.cast_signed() < b.cast_signed();
        u32::from(if below { a } else { b })
    };
    let right: Vec<u32> = pairs().map(less).collect();
    assert_eq!(left(INTEGERS, "Select"), right);
    assert_eq!(left(INTEGERS, "UClamp"), [0x9000, 0x9000, 0x8001, 0x1234]);
    assert_eq!(left(INTEGERS, "SClamp"), [-256, -1, -256, 256].map(signed));
}

/// What the seam answers where 16 bits leave it open: nought of a division by
/// it and of a shift by the width or more, and a quotient that overflows wrapped.
#[test]
fn an_integer_at_its_edges_answers_as_the_seam_states() {
    for case in ["UDiv by nought", "UMod by nought"] {
        assert_eq!(left(EDGES, case), [0; 4], "{case}");
    }
    for (case, right) in [
        ("SDiv at its edges", [-32768, 0, -2, 0]),
        ("SRem at its edges", [0, 0, -1, 0]),
        ("SMod at its edges", [0, 0, 2, 0]),
        ("SRem of each sign", [1, -1, 7, -1]),
        ("SMod of each sign", [-2, -1, -293, 1]),
        ("ShiftRightArithmetic past its width", [0, 0, 0, -1]),
    ] {
        assert_eq!(left(EDGES, case), right.map(signed), "{case}");
    }
    assert_eq!(
        left(EDGES, "ShiftLeftLogical past its width"),
        [0, 0, 0, 0x8000]
    );
    assert_eq!(
        left(EDGES, "ShiftRightLogical past its width"),
        [0, 0, 0, 1]
    );
}

/// Whether `value` is a half exactly, neither past the largest nor short of the
/// least normal one.
fn is_half(value: f32) -> bool {
    let bits = value.to_bits();
    quantized_to_half(bits) == bits && (bits << 1 == 0 || value.abs() >= from_half(0x0400))
}

#[test]
fn halves_answered_exactly_are_halves_exactly() {
    let given = |[left, right]: [[f32; 4]; 2]| left.into_iter().zip(right);
    for (a, b) in given(WHOLE).chain(given(PARTED)) {
        assert!(is_half(a) && is_half(b), "{a} and {b}");
    }
    let lying = LYING.as_flattened();
    let others = lying.iter().chain(&BESIDE).chain(&[1.0]);
    let any = lying
        .iter()
        .flat_map(|&a| others.clone().flat_map(move |&b| [(a, b), (b, a)]));
    for (a, b) in given(WHOLE).chain(any) {
        let wide = (f64::from(a), f64::from(b));
        for (answered, exactly) in [
            (a + b, wide.0 + wide.1),
            (a - b, wide.0 - wide.1),
            (a * b, wide.0 * wide.1),
        ] {
            assert_eq!(f64::from(answered).to_bits(), exactly.to_bits());
            assert!(is_half(answered), "{answered} of {a} and {b}");
        }
    }
}

/// Each half is taken from the half of the word it lies in: a program that read
/// the other half, or either term for the other, would leave another word.
#[test]
fn a_half_is_the_one_it_is_wherever_it_lies() {
    const LIE: &str = "the corpus's halves where they lie";
    let [first, second] = LYING;
    let across = [second[1], second[0], second[3], second[2]];
    let sums: [Answers<f32, f32, f32>; 3] = [
        ("FAdd", |a, b| a + b),
        ("FSub", |a, b| a - b),
        ("FMul", |a, b| a * b),
    ];
    for (case, answers) in sums {
        let of = |beside: [f32; 4]| {
            [
                (first, second),
                (first, across),
                (first, beside),
                (beside, first),
            ]
        };
        let right: Vec<u32> = of([1.0; 4])
            .into_iter()
            .chain(of(BESIDE))
            .flat_map(|(a, b)| a.into_iter().zip(b))
            .map(|(a, b)| answers(a, b).to_bits())
            .collect();
        assert_eq!(left(LIE, case), right, "{case}");
    }
    let all = [first, BESIDE];
    let word = |[low, high]: [u32; 2]| {
        let of = |pick: u32| u32::from(to_half(all.as_flattened()[pick as usize]));
        of(low) | of(high) << 16
    };
    assert_eq!(left(LIE, "PackHalf2x16"), REPACKED.map(word));
}

/// Halves held at once are each their own bits: three and so many ones.
#[test]
fn a_half_held_is_its_own_bits() {
    let all = (1..=CROWD).rev().fold(0u32, |all, ones| {
        let half = to_half(3.0 + f32::from(u8::try_from(ones).expect("few")));
        all.wrapping_mul(FOLD).wrapping_add(half.into())
    });
    assert_eq!(left("the corpus's halves held at once", "Bitcast"), [all]);
}

/// The words a buffer of 16-bit values is left holding: those stored at the
/// places stored to, a single rounded to the nearest half or the one nearer
/// nought, and every other as it was.
#[test]
fn a_16_bit_value_stored_leaves_its_neighbours() {
    let mut halves: Vec<u16> = bytes_of(&STORED)
        .chunks(2)
        .map(|half| u16::from_le_bytes([half[0], half[1]]))
        .collect();
    // Of the integers, the last and the last but two.
    (halves[7], halves[5]) = (0xbeef, 0xbeef);
    // The three signed ones, the half in the fourth's place left.
    halves[8..11].copy_from_slice(&[0xffff, 0x0123, 0x8ad0]);
    // The third of the four halves; of the pairs the last, and the first's
    // second.
    halves[14] = 0xe600;
    halves[22..24].copy_from_slice(&[0x3800, 0xe600]);
    halves[17] = 0xe600;
    // To the nearest, then toward nought.
    let rounded = [
        [
            [0x3c00, 0x3c02, 0xbc02, 0x7bff],
            [0x34cd, 0xb99a, 0x63d1, 0x080e],
            [0x3c00, 0x3c02, 0xbc02, 0x4001],
            [0x3e02, 0x3e04, 0xbe02, 0x3ea6],
        ],
        [
            [0x3c00, 0x3c01, 0xbc01, 0x7bff],
            [0x34cc, 0xb999, 0x63d0, 0x080d],
            [0x3c00, 0x3c01, 0xbc01, 0x4000],
            [0x3e01, 0x3e04, 0xbe01, 0x3ea5],
        ],
    ];
    halves[40..].copy_from_slice(rounded.as_flattened().as_flattened());
    let right: Vec<u32> = halves
        .chunks(2)
        .map(|pair| u32::from(pair[0]) | u32::from(pair[1]) << 16)
        .collect();
    assert_eq!(left("the corpus's narrow memory", "Store"), right);
}

/// Each value given, widened: what a structure's bytes hold at each place, an
/// integer's sign carried past it.
#[test]
fn what_a_kernel_is_given_is_read_at_its_place() {
    let half = |code: u16| from_half(code).to_bits();
    let common = [
        half(0x3e00),
        half(0xc200),
        half(0x5640),
        0x9abc,
        signed(-32767),
        signed(32767),
        signed(32767),
        half(0xb400),
        signed(-2),
    ];
    for (name, vector) in [
        (
            "the corpus's narrow uniforms",
            [0x8888, 0x9999, 0xaaaa, 0xbbbb],
        ),
        (
            "the corpus's narrow push constants",
            [0x4444, 0x5555, 0xffff, 0x7777],
        ),
    ] {
        let mut right = Vec::from(common);
        right.extend(vector);
        right.push(vector[2]);
        assert_eq!(left(name, "Load"), right, "{name}");
    }
}
