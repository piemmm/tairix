use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::f32::consts::PI;
use core::ops::RangeInclusive;

use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_spirv::assemble;

use super::tests::{compiled_from, operation, ran_on, Model};
use crate::program::LANES;

/// The workgroups of 64 each case runs.
const GROUPS: u32 = 4;

/// The lanes those hold.
const RUN: usize = 256;

/// The lanes of an exact case given the special values.
const SPECIAL_LANES: usize = 64;

/// How many steps of a single the SFU's reciprocal and root may miss theirs by and what is
/// made of them still lie within its bound.
const COARSE: u32 = 1;

const SPECIALS: [f32; 20] = [
    0.0,
    -0.0,
    1.0,
    -1.0,
    0.5,
    -0.5,
    1.5,
    -2.5,
    3.0,
    f32::INFINITY,
    f32::NEG_INFINITY,
    f32::NAN,
    f32::MAX,
    -f32::MAX,
    f32::MIN_POSITIVE,
    -f32::MIN_POSITIVE,
    f32::from_bits(1),
    f32::from_bits(0x8000_0001),
    f32::from_bits(0x007f_ffff),
    f32::from_bits(0x807f_ffff),
];

/// How far a lane's result may lie from the reference's.
#[derive(Copy, Clone, Debug)]
enum Bound {
    /// The same word: an integer or a truth value.
    Word,
    /// The same bits, every `NaN` alike.
    Exact,
    /// The same number, nothing asked where an operand is a `NaN`: GLSL leaves open which
    /// a minimum, a maximum or a clamp then answers.
    Picked,
    /// Within this many ULPs.
    Ulps(u64),
    /// Vulkan's exponential: 3 + 2|x| ULPs of the truth, `x` the operand.
    Exponential,
    /// Vulkan's logarithm: 3 ULPs of the truth outside `[0.5, 2]`, 2^-21 of
    /// it inside.
    Logarithm,
    /// Within this of the reference.
    Absolute(f32),
    /// Within this of the reference, scaled by its magnitude past one: a
    /// function whose precision Vulkan inherits from a formula, held only to
    /// computing that formula where it is well conditioned.
    Close(f32),
    /// Vulkan's quotient: 2.5 ULPs of the truth for a divisor of magnitude
    /// `[2^-126, 2^126]`, a nonzero over a zero the signed infinity, nothing
    /// asked of a `NaN` or an infinity.
    Quotient,
    /// A square root: within this many ULPs, a zero of a zero and infinity of
    /// infinity, nothing asked below zero, where GLSL leaves it undefined.
    Root(u64),
    /// An inverse square root: within this many ULPs, a zero of infinity,
    /// nothing asked at or below zero.
    InverseRoot(u64),
}

/// One operation, its operands and its bound.
struct Case {
    name: &'static str,
    /// SPIR-V defining `%rw` from the floats `%a`, `%b` and `%c` (and the
    /// words `%w0` to `%w2` they are).
    expr: String,
    /// A lane's operands, as words.
    draw: fn(&mut Prng) -> [u32; 3],
    bound: Bound,
    /// Whether the first lanes are given the special values.
    specials: bool,
    /// The result, where it is not the software device's.
    reference: Option<fn(f32, f32, f32) -> f32>,
}

fn words([a, b, c]: [f32; 3]) -> [u32; 3] {
    [a.to_bits(), b.to_bits(), c.to_bits()]
}

/// A subnormal of either sign.
fn subnormal(rng: &mut Prng) -> f32 {
    f32::from_bits((rng.next_u32() & 0x807f_ffff) | 1)
}

/// A finite nonzero float of either sign, a third of them subnormal.
fn finite(rng: &mut Prng) -> f32 {
    if rng.below(3) == 0 {
        subnormal(rng)
    } else {
        normal(rng, -126..=127)
    }
}

/// `word` as a lane may read it, a subnormal flushed to a zero of its sign.
fn flushed(word: u32) -> u32 {
    if f32::from_bits(word).is_subnormal() {
        word & 0x8000_0000
    } else {
        word
    }
}

/// A float of either sign, its exponent in `exponents`.
fn normal(rng: &mut Prng, exponents: RangeInclusive<i32>) -> f32 {
    let span = usize::try_from(exponents.end() - exponents.start() + 1).expect("a range");
    let exponent = exponents.start() + i32::try_from(rng.below(span)).expect("small");
    let biased = u32::try_from(exponent + 127).expect("a normal exponent");
    let sign = u32::try_from(rng.below(2)).expect("a bit") << 31;
    f32::from_bits(sign | biased << 23 | (rng.next_u32() & 0x007f_ffff))
}

fn positive(rng: &mut Prng, exponents: RangeInclusive<i32>) -> f32 {
    normal(rng, exponents).abs()
}

/// A float in `[lo, hi]`.
#[expect(clippy::cast_precision_loss, reason = "24 bits, exactly a single's")]
fn between(rng: &mut Prng, lo: f32, hi: f32) -> f32 {
    let unit = (rng.next_u32() >> 8) as f32 / (1u32 << 24) as f32;
    lo + (hi - lo) * unit
}

fn float(line: &str) -> String {
    format!("{line}\n%rw = OpBitcast %uint %r")
}

fn truth(line: &str) -> String {
    format!("{line}\n%rw = OpSelect %uint %r %one %zero")
}

fn op1(op: &str) -> String {
    float(&format!("%r = {op} %float %a"))
}

fn op2(op: &str) -> String {
    float(&format!("%r = {op} %float %a %b"))
}

fn ext(function: &str, operands: &str) -> String {
    float(&format!(
        "%r = OpExtInst %float %glsl {function} {operands}"
    ))
}

fn compare(op: &str) -> String {
    truth(&format!("%r = {op} %bool %a %b"))
}

fn exact(name: &'static str, expr: String, draw: fn(&mut Prng) -> [u32; 3]) -> Case {
    Case {
        name,
        expr,
        draw,
        bound: Bound::Exact,
        specials: true,
        reference: None,
    }
}

/// [`exact`] of a result that is a word, not a float.
fn word(name: &'static str, expr: String, draw: fn(&mut Prng) -> [u32; 3]) -> Case {
    Case {
        bound: Bound::Word,
        ..exact(name, expr, draw)
    }
}

/// A bounded case whose first lanes are given the special values.
fn special(
    name: &'static str,
    expr: String,
    draw: fn(&mut Prng) -> [u32; 3],
    bound: Bound,
) -> Case {
    Case {
        specials: true,
        ..bounded(name, expr, draw, bound)
    }
}

fn bounded(
    name: &'static str,
    expr: String,
    draw: fn(&mut Prng) -> [u32; 3],
    bound: Bound,
) -> Case {
    Case {
        name,
        expr,
        draw,
        bound,
        specials: false,
        reference: None,
    }
}

/// Every operation of the battery.
#[expect(clippy::too_many_lines, reason = "one entry an operation")]
fn cases() -> Vec<Case> {
    let wide: fn(&mut Prng) -> [u32; 3] = |rng| {
        words([
            normal(rng, -40..=40),
            normal(rng, -40..=40),
            normal(rng, -40..=40),
        ])
    };
    let rounding: fn(&mut Prng) -> [u32; 3] = |rng| {
        let x = between(rng, -1000.0, 1000.0);
        let x = if rng.below(4) == 0 {
            x.floor() + 0.5
        } else {
            x
        };
        words([x, 0.0, 0.0])
    };
    let converted: fn(&mut Prng) -> [u32; 3] = |rng| {
        let x = between(rng, -5e9, 5e9);
        let x = if rng.below(4) == 0 {
            between(rng, -100.0, 100.0)
        } else {
            x
        };
        words([x, 0.0, 0.0])
    };
    let any_word: fn(&mut Prng) -> [u32; 3] = |rng| [rng.next_u32() >> rng.below(32), 0, 0];
    let split: fn(&mut Prng) -> [u32; 3] = |rng| words([finite(rng), 0.0, 0.0]);
    let scaled: fn(&mut Prng) -> [u32; 3] = |rng| {
        let x = finite(rng);
        let by = i32::try_from(rng.below(601)).expect("small") - 300;
        [x.to_bits(), by.cast_unsigned(), 0]
    };
    let quotient: fn(&mut Prng) -> [u32; 3] =
        |rng| words([normal(rng, -30..=30), normal(rng, -30..=30), 0.0]);
    let root: fn(&mut Prng) -> [u32; 3] = |rng| words([positive(rng, -126..=127), 0.0, 0.0]);
    let logarithm: fn(&mut Prng) -> [u32; 3] = |rng| {
        let x = if rng.below(4) == 0 {
            between(rng, 0.5, 2.0)
        } else {
            positive(rng, -126..=127)
        };
        words([x, 0.0, 0.0])
    };
    let angle: fn(&mut Prng) -> [u32; 3] = |rng| words([between(rng, -PI, PI), 0.0, 0.0]);
    let slopes: fn(&mut Prng) -> [u32; 3] =
        |rng| words([normal(rng, -20..=20), normal(rng, -20..=20), 0.0]);
    vec![
        exact("FAdd", op2("OpFAdd"), wide),
        exact("FSub", op2("OpFSub"), wide),
        exact("FMul", op2("OpFMul"), wide),
        exact("FNegate", op1("OpFNegate"), wide),
        exact("FAbs", ext("FAbs", "%a"), wide),
        exact("FSign", ext("FSign", "%a"), wide),
        exact("Floor", ext("Floor", "%a"), rounding),
        exact("Ceil", ext("Ceil", "%a"), rounding),
        exact("Trunc", ext("Trunc", "%a"), rounding),
        exact("Round", ext("Round", "%a"), rounding),
        exact("RoundEven", ext("RoundEven", "%a"), rounding),
        exact("Fract", ext("Fract", "%a"), rounding),
        special("FMin", ext("FMin", "%a %b"), wide, Bound::Picked),
        special("FMax", ext("FMax", "%a %b"), wide, Bound::Picked),
        exact("NMin", ext("NMin", "%a %b"), wide),
        exact("NMax", ext("NMax", "%a %b"), wide),
        special("FClamp", ext("FClamp", "%a %b %c"), wide, Bound::Picked),
        exact("NClamp", ext("NClamp", "%a %b %c"), wide),
        exact("Step", ext("Step", "%a %b"), wide),
        word("IsNan", truth("%r = OpIsNan %bool %a"), wide),
        word("IsInf", truth("%r = OpIsInf %bool %a"), wide),
        word("FOrdLessThan", compare("OpFOrdLessThan"), wide),
        word(
            "FOrdGreaterThanEqual",
            compare("OpFOrdGreaterThanEqual"),
            wide,
        ),
        word("FOrdEqual", compare("OpFOrdEqual"), wide),
        word("FOrdNotEqual", compare("OpFOrdNotEqual"), wide),
        word("FUnordLessThan", compare("OpFUnordLessThan"), wide),
        word("FUnordNotEqual", compare("OpFUnordNotEqual"), wide),
        word(
            "ConvertFToS",
            String::from("%r = OpConvertFToS %int %a\n%rw = OpBitcast %uint %r"),
            converted,
        ),
        word(
            "ConvertFToU",
            String::from("%rw = OpConvertFToU %uint %a"),
            converted,
        ),
        exact(
            "ConvertSToF",
            float("%ai = OpBitcast %int %w0\n%r = OpConvertSToF %float %ai"),
            any_word,
        ),
        exact(
            "ConvertUToF",
            float("%r = OpConvertUToF %float %w0"),
            any_word,
        ),
        exact(
            "Ldexp",
            float("%e = OpBitcast %int %w1\n%r = OpExtInst %float %glsl Ldexp %a %e"),
            scaled,
        ),
        exact(
            "Frexp",
            float("%s = OpExtInst %parts %glsl FrexpStruct %a\n%r = OpCompositeExtract %float %s 0"),
            split,
        ),
        word(
            "Frexp exponent",
            String::from("%s = OpExtInst %parts %glsl FrexpStruct %a\n%e = OpCompositeExtract %int %s 1\n%rw = OpBitcast %uint %e"),
            split,
        ),
        bounded("Radians", ext("Radians", "%a"), wide, Bound::Ulps(1)),
        bounded("Degrees", ext("Degrees", "%a"), wide, Bound::Ulps(1)),
        special("FDiv", op2("OpFDiv"), quotient, Bound::Quotient),
        // Inherited from 1 / inversesqrt: 2 + 2.5 ULPs of the truth.
        special("Sqrt", ext("Sqrt", "%a"), root, Bound::Root(5)),
        special(
            "InverseSqrt",
            ext("InverseSqrt", "%a"),
            root,
            Bound::InverseRoot(2),
        ),
        bounded(
            "Exp2",
            ext("Exp2", "%a"),
            |rng| words([between(rng, -125.0, 127.0), 0.0, 0.0]),
            Bound::Exponential,
        ),
        bounded(
            "Exp",
            ext("Exp", "%a"),
            |rng| words([between(rng, -86.0, 88.0), 0.0, 0.0]),
            Bound::Exponential,
        ),
        bounded("Log2", ext("Log2", "%a"), logarithm, Bound::Logarithm),
        bounded("Log", ext("Log", "%a"), logarithm, Bound::Logarithm),
        bounded(
            "Sin",
            ext("Sin", "%a"),
            angle,
            Bound::Absolute(1.0 / 2048.0),
        ),
        bounded(
            "Cos",
            ext("Cos", "%a"),
            angle,
            Bound::Absolute(1.0 / 2048.0),
        ),
        bounded("Atan", ext("Atan", "%a"), slopes, Bound::Ulps(4096)),
        bounded("Atan2", ext("Atan2", "%a %b"), slopes, Bound::Ulps(4096)),
        bounded(
            "Tan",
            ext("Tan", "%a"),
            |rng| words([between(rng, -1.4, 1.4), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Asin",
            ext("Asin", "%a"),
            |rng| words([between(rng, -1.0, 1.0), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Acos",
            ext("Acos", "%a"),
            |rng| words([between(rng, -1.0, 1.0), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Sinh",
            ext("Sinh", "%a"),
            |rng| words([between(rng, -10.0, 10.0), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Cosh",
            ext("Cosh", "%a"),
            |rng| words([between(rng, -10.0, 10.0), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Tanh",
            ext("Tanh", "%a"),
            |rng| words([between(rng, -20.0, 20.0), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Asinh",
            ext("Asinh", "%a"),
            |rng| words([between(rng, -100.0, 100.0), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Acosh",
            ext("Acosh", "%a"),
            |rng| words([between(rng, 1.0, 100.0), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Atanh",
            ext("Atanh", "%a"),
            |rng| words([between(rng, -0.99, 0.99), 0.0, 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "Pow",
            ext("Pow", "%a %b"),
            |rng| words([between(rng, 0.1, 10.0), between(rng, -5.0, 5.0), 0.0]),
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "FMix",
            ext("FMix", "%a %b %c"),
            |rng| {
                words([
                    between(rng, 0.0, 1000.0),
                    between(rng, 0.0, 1000.0),
                    between(rng, 0.0, 1.0),
                ])
            },
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "SmoothStep",
            ext("SmoothStep", "%a %b %c"),
            |rng| {
                let lo = between(rng, -10.0, 0.0);
                let hi = lo + between(rng, 1.0, 10.0);
                words([lo, hi, between(rng, lo - 1.0, hi + 1.0)])
            },
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "FRem",
            op2("OpFRem"),
            |rng| {
                let y = between(rng, 0.5, 10.0);
                let y = if rng.below(2) == 0 { y } else { -y };
                words([between(rng, -100.0, 100.0), y, 0.0])
            },
            Bound::Close(1.0 / 1024.0),
        ),
        bounded(
            "FMod",
            op2("OpFMod"),
            |rng| {
                let y = between(rng, 0.5, 10.0);
                let y = if rng.below(2) == 0 { y } else { -y };
                words([between(rng, -100.0, 100.0), y, 0.0])
            },
            Bound::Close(1.0 / 1024.0),
        ),
        // Inherited from a product and a sum, each rounded.
        Case {
            name: "Fma",
            expr: ext("Fma", "%a %b %c"),
            draw: |rng| {
                words([
                    between(rng, -100.0, 100.0),
                    between(rng, -100.0, 100.0),
                    between(rng, -100.0, 100.0),
                ])
            },
            bound: Bound::Exact,
            specials: false,
            reference: Some(|a, b, c| a * b + c),
        },
    ]
}

/// Each packing of floats about those it keeps, and each unpacking of a word,
/// a component at a time.
fn packings() -> Vec<Case> {
    let kept: fn(&mut Prng) -> [u32; 3] = |rng| words([(); 3].map(|()| between(rng, -1.25, 1.25)));
    let any_word: fn(&mut Prng) -> [u32; 3] = |rng| [rng.next_u32(), 0, 0];
    let mut cases = Vec::new();
    for (name, packed) in [
        ("PackSnorm4x8", "%v4float %a %b %c %a"),
        ("PackUnorm4x8", "%v4float %a %b %c %a"),
        ("PackSnorm2x16", "%v2float %a %b"),
        ("PackUnorm2x16", "%v2float %a %b"),
        ("PackHalf2x16", "%v2float %a %b"),
    ] {
        let expr =
            format!("%v = OpCompositeConstruct {packed}\n%rw = OpExtInst %uint %glsl {name} %v");
        cases.push(word(name, expr, kept));
    }
    for (name, count, bound) in [
        ("UnpackSnorm4x8", 4, Bound::Ulps(1)),
        ("UnpackUnorm4x8", 4, Bound::Ulps(1)),
        ("UnpackSnorm2x16", 2, Bound::Ulps(1)),
        ("UnpackUnorm2x16", 2, Bound::Ulps(1)),
        ("UnpackHalf2x16", 2, Bound::Exact),
    ] {
        for component in 0..count {
            let expr = float(&format!(
                "%v = OpExtInst %v{count}float %glsl {name} %w0\n%r = OpCompositeExtract %float %v {component}"
            ));
            cases.push(bounded(name, expr, any_word, bound));
        }
    }
    cases
}

/// `bits` placed on one line with the integers: neighbours one apart, the
/// two zeros at one place.
fn ordered(bits: u32) -> i64 {
    let magnitude = i64::from(bits & 0x7fff_ffff);
    if bits >> 31 == 0 {
        magnitude
    } else {
        -magnitude
    }
}

fn ulps(a: u32, b: u32) -> u64 {
    ordered(a).abs_diff(ordered(b))
}

/// Whether `got` lies within `bound` of `want`, answered of `operands`; a lane whose
/// reference result is denormal is held to nothing.
#[expect(clippy::cast_possible_truncation, reason = "a small whole number")]
#[expect(clippy::cast_sign_loss, reason = "a magnitude")]
fn within(bound: Bound, got: u32, want: u32, operands: [f32; 3]) -> bool {
    let [x, y, _] = operands;
    if let Bound::Word = bound {
        return got == want;
    }
    let (found, sought) = (f32::from_bits(got), f32::from_bits(want));
    // A subnormal result may be flushed.
    if sought.is_subnormal() && found == 0.0 {
        return true;
    }
    match bound {
        Bound::Quotient if y == 0.0 && x != 0.0 && x.is_finite() => {
            return found.is_infinite()
                && found.is_sign_negative() == (x.is_sign_negative() != y.is_sign_negative());
        }
        Bound::Quotient
            if !x.is_finite() || !(2.0f32.powi(-126)..=2.0f32.powi(126)).contains(&y.abs()) =>
        {
            return true;
        }
        Bound::Picked if operands.iter().any(|operand| operand.is_nan()) => return true,
        Bound::Root(_) if x.is_nan() || x < 0.0 => return true,
        Bound::Root(_) if x == 0.0 => return found == 0.0,
        Bound::Root(_) if x.is_infinite() => return found == f32::INFINITY,
        Bound::InverseRoot(_) if x.is_nan() || x <= 0.0 => return true,
        Bound::InverseRoot(_) if x.is_infinite() => return found == 0.0,
        _ => {}
    }
    if sought.is_nan() || found.is_nan() {
        return sought.is_nan() && found.is_nan();
    }
    let apart = (f64::from(found) - f64::from(sought)).abs();
    match bound {
        Bound::Word | Bound::Exact => got == want,
        Bound::Picked => got == want || apart == 0.0,
        // 2.5 ULPs of the truth: 3 of the correctly rounded quotient.
        Bound::Quotient => ulps(got, want) <= 3,
        Bound::Ulps(n) | Bound::Root(n) | Bound::InverseRoot(n) => ulps(got, want) <= n,
        Bound::Exponential => ulps(got, want) <= (3.5 + 2.0 * f64::from(x).abs()).floor() as u64,
        Bound::Logarithm => {
            if (0.5..=2.0).contains(&x) {
                apart <= f64::from(2.0f32.powi(-21)) + f64::from(2.0f32.powi(-25))
            } else {
                ulps(got, want) <= 3
            }
        }
        Bound::Absolute(most) => apart <= f64::from(most),
        Bound::Close(most) => apart <= f64::from(most) * f64::from(sought.abs().max(1.0)),
    }
}

/// `case` run on the model, its SFU exact and coarse, every lane held to its
/// bound: each lane that is not, described.
fn misses(case: &Case, gpu: &SoftwareGpu, seed: u64) -> Vec<String> {
    let mut rng = Prng::new(seed);
    let mut buffers = vec![vec![0u32; RUN]; 4];
    for lane in 0..RUN {
        let operands = if case.specials && lane < SPECIAL_LANES {
            let pick = |k: usize| SPECIALS[k % SPECIALS.len()].to_bits();
            [pick(lane), pick(lane * 7 + 3), pick(lane * 5 + 1)]
        } else {
            (case.draw)(&mut rng)
        };
        for (buffer, word) in buffers.iter_mut().zip(operands) {
            buffer[lane] = word;
        }
    }
    let text = operation(
        3,
        &format!(
            "%a = OpBitcast %float %w0\n%b = OpBitcast %float %w1\n%c = OpBitcast %float %w2\n{}",
            case.expr
        ),
    );
    let admitted =
        || assemble::admit(&text).unwrap_or_else(|refusal| panic!("{refusal:?} in\n{text}"));
    let program = compiled_from(&admitted());
    let truth = |buffers: &[Vec<u32>]| -> Vec<u32> {
        if let Some(reference) = case.reference {
            (0..RUN)
                .map(|lane| {
                    let operand = |k: usize| f32::from_bits(buffers[k][lane]);
                    reference(operand(0), operand(1), operand(2)).to_bits()
                })
                .collect()
        } else {
            let views: Vec<&[u32]> = buffers.iter().map(Vec::as_slice).collect();
            let mut ran = gpu
                .run(admitted(), &[], &views, [GROUPS, 1, 1])
                .expect("ran");
            ran.swap_remove(3)
        }
    };
    // A lane may read a subnormal operand as a zero of its sign, so it may
    // instead agree with the truth over those zeros; an operand the case
    // reads as a word is no float to flush.
    let as_word = |k: usize| case.expr.contains(&format!("%w{k}"));
    let zeroed: Vec<Vec<u32>> = (0..buffers.len())
        .map(|k| {
            if k < 3 && !as_word(k) {
                buffers[k].iter().map(|&w| flushed(w)).collect()
            } else {
                buffers[k].clone()
            }
        })
        .collect();
    let expected = truth(&buffers);
    let expected_zeroed = if zeroed == buffers {
        expected.clone()
    } else {
        truth(&zeroed)
    };
    let mut misses = Vec::new();
    for skew in [0, COARSE] {
        let model = Model {
            sfu_skew: skew,
            ..Model::default()
        };
        let got = ran_on(&program, &buffers, (&[], [GROUPS, 1, 1]), model);
        for lane in 0..RUN {
            let operands = [0, 1, 2].map(|k| f32::from_bits(buffers[k][lane]));
            let flushed = [0, 1, 2].map(|k| f32::from_bits(zeroed[k][lane]));
            if !within(case.bound, got[3][lane], expected[lane], operands)
                && !within(case.bound, got[3][lane], expected_zeroed[lane], flushed)
            {
                misses.push(format!(
                    "{} (SFU skew {skew}) of {:?}: {:?} ({:#x}) for {:?} ({:#x})",
                    case.name,
                    [0, 1, 2].map(|k| f32::from_bits(buffers[k][lane])),
                    f32::from_bits(got[3][lane]),
                    got[3][lane],
                    f32::from_bits(expected[lane]),
                    expected[lane],
                ));
            }
        }
    }
    misses
}

#[test]
fn every_float_operation_lies_within_its_bound_of_the_software_device() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut all = Vec::new();
    for (seed, case) in (1u64..).zip(cases().into_iter().chain(packings())) {
        all.extend(misses(&case, &gpu, seed));
    }
    assert!(
        all.is_empty(),
        "{} lanes out of bound:\n{}",
        all.len(),
        all.join("\n")
    );
}
