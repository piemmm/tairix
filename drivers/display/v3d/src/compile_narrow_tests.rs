//! 16-bit scalars compiled and run on the QPU model (`plans/GPU.md` GP9.9),
//! held to what the software device makes of them.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_fuzzseed::Prng;
use tairix_gpu::testing::compute::SoftwareGpu;
use tairix_spirv::assemble;
use tairix_util::mathf::{from_half, to_half};

use super::mach::{MInst, Op};
use super::tests::{
    chosen, compiled_from, joined, operation, ran, ran_on, same_as_software, Model, PAST_REGISTERS,
};
use crate::program::LANES;
use crate::qpu::{AddOp, MulOp, Pack};

/// The invocations of a workgroup of [`operation`]'s.
const GROUP: usize = 64;

/// SFU estimates 2^-13 of their value out, as coarse as the refinement after
/// them must absorb.
const COARSE: u32 = 1 << 10;

/// [`operation`] of `inputs` words `%w0` on, whose body names the types `half`,
/// `short` and `ushort`, their pairs, and the results of the wide operations.
fn narrowly(inputs: usize, decorations: &str, constants: &str, body: &str) -> String {
    operation(inputs, body)
        .replacen(
            "OpCapability Shader\n",
            "OpCapability Shader\nOpCapability Int16\nOpCapability Float16\n",
            1,
        )
        .replacen(
            "%void = OpTypeVoid\n",
            &format!("{decorations}%void = OpTypeVoid\n"),
            1,
        )
        .replacen(
            "%parts = OpTypeStruct",
            &format!(
                "%half = OpTypeFloat 16
%short = OpTypeInt 16 1
%ushort = OpTypeInt 16 0
%v2half = OpTypeVector %half 2
%v2short = OpTypeVector %short 2
%halves = OpTypeStruct %half %half
%split = OpTypeStruct %half %int
%shorts = OpTypeStruct %short %short
%ushorts = OpTypeStruct %ushort %ushort
{constants}%parts = OpTypeStruct"
            ),
            1,
        )
}

/// A half spilled is the half it was, rounded before it goes to scratch.
#[test]
fn halves_past_the_register_file_spill_and_come_back() {
    let mut body = String::from("%u0 = OpUConvert %ushort %w0\n%h = OpBitcast %half %u0\n");
    let mut last = String::from("%h");
    for k in 0..PAST_REGISTERS {
        let _ = writeln!(body, "%held{k} = OpFAdd %half {last} %h");
        last = format!("%held{k}");
    }
    let sum = joined(&mut body, "OpFAdd %half", "%h", "held");
    let _ = write!(
        body,
        "%left = OpBitcast %ushort {sum}
%rw = OpUConvert %uint %left"
    );
    let text = narrowly(1, "", "", &body);
    let program = compiled_from(&assemble::admit(&text).expect("admitted"));
    assert!(program.scratch_bytes > 0, "spilled");
    // Sums over which a half loses bits at every step past the first few.
    let lanes = (0..64u16)
        .map(|k| u32::from(to_half(1.0 + f32::from(k) / 1024.0)))
        .collect();
    same_as_software(&text, &[lanes, vec![0; 64]], &[], [1, 1, 1]);
}

/// The three 16-bit values a lane's operands are: `%a`, `%b` and `%c`, the low
/// halves of words 0 to 2, of type `ty`.
fn narrowed(ty: &str) -> String {
    let mut out = String::new();
    for (k, name) in ["a", "b", "c"].into_iter().enumerate() {
        let _ = writeln!(out, "%u{name} = OpUConvert %ushort %w{k}");
        let op = if ty == "%ushort" {
            "OpCopyObject"
        } else {
            "OpBitcast"
        };
        let _ = writeln!(out, "%{name} = {op} {ty} %u{name}");
    }
    out
}

/// `%r` of type `ty` as the word `%rw`, sign-extended or not: a 16-bit value
/// alone in its low half, a Boolean one or zero.
fn widened(ty: &str) -> &'static str {
    match ty {
        "%bool" => "%rw = OpSelect %uint %r %one %zero",
        "%uint" => "%rw = OpCopyObject %uint %r",
        "%ushort" => "%rw = OpUConvert %uint %r",
        "%short" => "%rs = OpSConvert %int %r\n%rw = OpBitcast %uint %rs",
        "%half" => "%rh = OpBitcast %ushort %r\n%rw = OpUConvert %uint %rh",
        "%int" | "%float" => "%rw = OpBitcast %uint %r",
        other => panic!("{other}"),
    }
}

/// `text`, reading three words, run on the model and on the software device
/// over `lanes`: what each left.
fn both(gpu: &SoftwareGpu, text: &str, lanes: &[[u32; 3]], skew: u32) -> (Vec<u32>, Vec<u32>) {
    let module = || assemble::admit(text).unwrap_or_else(|why| panic!("{why:?} in\n{text}"));
    let program = compiled_from(&module());
    let groups = lanes.len().div_ceil(GROUP);
    let mut buffers = vec![vec![0u32; groups * GROUP]; 4];
    for (lane, words) in lanes.iter().enumerate() {
        for (buffer, &word) in buffers.iter_mut().zip(words) {
            buffer[lane] = word;
        }
    }
    let count = [u32::try_from(groups).expect("small"), 1, 1];
    let views: Vec<&[u32]> = buffers.iter().map(Vec::as_slice).collect();
    let mut expected = gpu.run(module(), &[], &views, count).expect("ran");
    let model = Model {
        sfu_skew: skew,
        ..Model::default()
    };
    let mut got = ran_on(&program, &buffers, (&[], count), model);
    let mut left = got.swap_remove(3);
    let mut right = expected.swap_remove(3);
    left.truncate(lanes.len());
    right.truncate(lanes.len());
    (left, right)
}

/// The 16-bit integers at the edges, and as many more of `rng`'s as make
/// `count` triples of them.
fn integers(rng: &mut Prng, count: usize) -> Vec<[u32; 3]> {
    const EDGES: [u32; 14] = [
        0, 1, 2, 3, 15, 16, 17, 255, 256, 0x7fff, 0x8000, 0x8001, 0xfffe, 0xffff,
    ];
    let mut lanes = Vec::new();
    for a in EDGES {
        for b in EDGES {
            lanes.push([a, b, EDGES[(a as usize + 3 * b as usize) % EDGES.len()]]);
        }
    }
    while lanes.len() < count {
        // The words' high halves are no part of a value.
        lanes.push([(); 3].map(|()| {
            let word = rng.next_u32();
            word & 0xffff_0000 | (word & 0xffff) >> rng.below(16)
        }));
    }
    lanes
}

#[test]
fn every_operation_of_16_bit_integers_is_the_software_device_s() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x1616);
    let lanes = integers(&mut rng, 1024);
    let glsl = |name: &str, operands: &str| format!("OpExtInst %TY %glsl {name} {operands}");
    let mut cases: Vec<(&str, &str, String)> = Vec::new();
    for ty in ["%ushort", "%short"] {
        for op in [
            "OpIAdd",
            "OpISub",
            "OpIMul",
            "OpBitwiseAnd",
            "OpBitwiseOr",
            "OpBitwiseXor",
            "OpShiftLeftLogical",
            "OpShiftRightLogical",
            "OpShiftRightArithmetic",
            "OpSDiv",
            "OpSRem",
            "OpSMod",
        ] {
            cases.push((ty, ty, format!("{op} %TY %a %b")));
        }
        for op in ["OpSNegate", "OpNot"] {
            cases.push((ty, ty, format!("{op} %TY %a")));
        }
        for op in [
            "OpShiftLeftLogical",
            "OpShiftRightLogical",
            "OpShiftRightArithmetic",
        ] {
            // Counted by a word, some past the width.
            cases.push((ty, ty, format!("{op} %TY %a %w1")));
        }
        for op in [
            "OpIEqual",
            "OpINotEqual",
            "OpULessThan",
            "OpULessThanEqual",
            "OpUGreaterThan",
            "OpUGreaterThanEqual",
            "OpSLessThan",
            "OpSLessThanEqual",
            "OpSGreaterThan",
            "OpSGreaterThanEqual",
        ] {
            cases.push((ty, "%bool", format!("{op} %bool %a %b")));
        }
        for (name, operands) in [
            ("UMin", "%a %b"),
            ("UMax", "%a %b"),
            ("SMin", "%a %b"),
            ("SMax", "%a %b"),
            ("UClamp", "%a %b %c"),
            ("SClamp", "%a %b %c"),
            ("SAbs", "%a"),
            ("SSign", "%a"),
        ] {
            cases.push((ty, ty, glsl(name, operands)));
        }
        cases.push((ty, "%float", "OpConvertUToF %float %a".into()));
        cases.push((ty, "%float", "OpConvertSToF %float %a".into()));
        cases.push((ty, "%half", "OpConvertUToF %half %a".into()));
        cases.push((ty, "%half", "OpConvertSToF %half %a".into()));
        cases.push((ty, "%uint", "OpUConvert %uint %a".into()));
        cases.push((ty, "%int", "OpSConvert %int %a".into()));
    }
    cases.push(("%ushort", "%ushort", "OpUDiv %ushort %a %b".into()));
    cases.push(("%ushort", "%ushort", "OpUMod %ushort %a %b".into()));
    cases.push(("%ushort", "%ushort", "OpUConvert %ushort %w0".into()));
    cases.push(("%ushort", "%short", "OpSConvert %short %w0".into()));
    for (ty, result, op) in cases {
        let op = op.replace("%TY", ty);
        let body = format!("{}%r = {op}\n{}", narrowed(ty), widened(result));
        let (got, expected) = both(&gpu, &narrowly(3, "", "", &body), &lanes, 0);
        for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
            assert_eq!(got, expected, "{op} of {ty} {lane:x?}");
        }
    }
}

#[test]
fn both_results_of_a_16_bit_integer_operation_are_the_software_device_s() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x1617);
    let lanes = integers(&mut rng, 512);
    for (op, of, ty) in [
        ("OpIAddCarry", "%ushorts", "%ushort"),
        ("OpISubBorrow", "%ushorts", "%ushort"),
        ("OpUMulExtended", "%ushorts", "%ushort"),
        ("OpSMulExtended", "%shorts", "%short"),
    ] {
        let body = format!(
            "{}%rr = {op} {of} %a %b
%r0 = OpCompositeExtract {ty} %rr 0
%r1 = OpCompositeExtract {ty} %rr 1
%u0 = OpUConvert %uint {}
%u1 = OpUConvert %uint {}
%sixteen = OpIMul %uint %u1 %c65536
%rw = OpIAdd %uint %u0 %sixteen",
            narrowed(ty),
            if ty == "%short" { "%h0" } else { "%r0" },
            if ty == "%short" { "%h1" } else { "%r1" },
        );
        let body = if ty == "%short" {
            body.replace(
                "%u0 = ",
                "%h0 = OpBitcast %ushort %r0\n%h1 = OpBitcast %ushort %r1\n%u0 = ",
            )
        } else {
            body
        };
        let text = narrowly(3, "", "%c65536 = OpConstant %uint 65536\n", &body);
        let (got, expected) = both(&gpu, &text, &lanes, 0);
        for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
            assert_eq!(got, expected, "{op} of {lane:x?}");
        }
    }
}

/// A constant operand is folded into the operation: a divisor's reciprocal, a
/// shift's count, and a small negative number as an immediate.
#[test]
fn a_16_bit_integer_and_a_constant_make_what_the_software_device_makes() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x1618);
    let lanes = integers(&mut rng, 1024);
    for value in [0i32, 1, 2, 3, 7, 10, 15, 16, 255, 256, 641, 0x7fff] {
        for signed in [value, -value, -0x8000] {
            let bits = signed & 0xffff;
            let constants =
                format!("%ku = OpConstant %ushort {bits}\n%ks = OpConstant %short {signed}\n");
            for (ty, op) in [
                ("%ushort", "OpUDiv %ushort %a %ku"),
                ("%ushort", "OpUMod %ushort %a %ku"),
                ("%short", "OpSDiv %short %a %ks"),
                ("%short", "OpSRem %short %a %ks"),
                ("%short", "OpSMod %short %a %ks"),
                ("%short", "OpIAdd %short %a %ks"),
                ("%short", "OpIMul %short %ks %a"),
                ("%ushort", "OpBitwiseAnd %ushort %a %ku"),
                ("%ushort", "OpBitwiseXor %ushort %a %ku"),
                ("%short", "OpShiftLeftLogical %short %a %ku"),
                ("%short", "OpShiftRightArithmetic %short %a %ku"),
                ("%short", "OpExtInst %short %glsl SMax %a %ks"),
            ] {
                let body = format!("{}%r = {op}\n{}", narrowed(ty), widened(ty));
                let (got, expected) = both(&gpu, &narrowly(3, "", &constants, &body), &lanes, 0);
                for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
                    assert_eq!(got, expected, "{op} of {lane:x?} and {signed}");
                }
            }
        }
    }
}

/// The quotient by way of singles is the whole one of every dividend about a
/// multiple of every divisor, whatever the reciprocal's estimate errs by.
#[test]
fn a_16_bit_quotient_is_exact_about_every_multiple() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x1619);
    let mut lanes = Vec::new();
    for divisor in 1..=0xffffu32 {
        let most = 0xffff / divisor;
        let times = 1 + u32::try_from(rng.below(most as usize)).expect("small");
        let near = divisor * if divisor % 3 == 0 { most } else { times };
        lanes.push([near - u32::from(divisor % 2 == 0), divisor, 0]);
    }
    let body = format!(
        "{}%q = OpUDiv %ushort %a %b
%m = OpUMod %ushort %a %b
%uq = OpUConvert %uint %q
%um = OpUConvert %uint %m
%high = OpIMul %uint %um %c65536
%rw = OpIAdd %uint %uq %high",
        narrowed("%ushort")
    );
    let text = narrowly(3, "", "%c65536 = OpConstant %uint 65536\n", &body);
    for skew in [0, COARSE] {
        let (got, expected) = both(&gpu, &text, &lanes, skew);
        for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
            assert_eq!(got, expected, "{lane:?}, estimates {skew} out");
        }
    }
}

/// Every half, 65,536 of them.
fn every_half() -> Vec<[u32; 3]> {
    (0..=0xffff).map(|half| [half, 0, 0]).collect()
}

/// Whether `got` is the half `expected`, any `NaN` for one.
fn same_half(got: u32, expected: u32) -> bool {
    let nan = |half: u32| half & 0x7fff > 0x7c00;
    got == expected || (got >> 16 == 0 && nan(got) && nan(expected))
}

fn same_single(got: u32, expected: u32) -> bool {
    got == expected || (f32::from_bits(got).is_nan() && f32::from_bits(expected).is_nan())
}

/// Each operation whose result Vulkan defines to the bit, of every half.
#[test]
fn every_half_makes_what_the_software_device_makes_of_it() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let lanes = every_half();
    let glsl = |name: &str| format!("OpExtInst %half %glsl {name} %a");
    for (result, op) in [
        ("%half", "OpFNegate %half %a".into()),
        ("%half", glsl("FAbs")),
        ("%half", glsl("FSign")),
        ("%half", glsl("Floor")),
        ("%half", glsl("Ceil")),
        ("%half", glsl("Trunc")),
        ("%half", glsl("Round")),
        ("%half", glsl("RoundEven")),
        ("%half", glsl("Fract")),
        ("%half", "OpFAdd %half %a %a".into()),
        ("%half", "OpFMul %half %a %a".into()),
        ("%bool", "OpIsNan %bool %a".into()),
        ("%bool", "OpIsInf %bool %a".into()),
        ("%float", "OpFConvert %float %a".into()),
        ("%int", "OpConvertFToS %int %a".into()),
        ("%uint", "OpConvertFToU %uint %a".into()),
        ("%short", "OpConvertFToS %short %a".into()),
        ("%ushort", "OpConvertFToU %ushort %a".into()),
    ] {
        let body = format!("{}%r = {op}\n{}", narrowed("%half"), widened(result));
        let (got, expected) = both(&gpu, &narrowly(3, "", "", &body), &lanes, 0);
        for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
            let same = match result {
                "%half" => same_half(got, expected),
                "%float" => same_single(got, expected),
                _ => got == expected,
            };
            assert!(same, "{op} of {:#06x}: {got:#x} for {expected:#x}", lane[0]);
        }
    }
}

/// Every single about where a half rounds: each half, the tie past it, and the
/// singles beside that tie, of either sign.
fn about_every_half() -> Vec<[u32; 3]> {
    let mut lanes = Vec::new();
    for half in 0..0x7c00u16 {
        let this = f64::from(from_half(half));
        // Past the largest is where the next would lie.
        let next = if half == 0x7bff {
            65_536.0
        } else {
            f64::from(from_half(half + 1))
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a tie of halves is a single"
        )]
        let tie = f64::midpoint(this, next) as f32;
        let sign = (u32::from(half) % 2) << 31;
        for bits in [
            from_half(half).to_bits(),
            tie.to_bits() - 1,
            tie.to_bits(),
            tie.to_bits() + 1,
        ] {
            lanes.push([bits | sign, 0, 0]);
        }
    }
    for special in [
        f32::INFINITY,
        f32::NAN,
        f32::MAX,
        f32::MIN_POSITIVE,
        65_520.0,
    ] {
        lanes.push([special.to_bits(), 0, 0]);
        lanes.push([(-special).to_bits(), 0, 0]);
    }
    lanes
}

#[test]
fn a_single_is_rounded_to_the_half_its_mode_names() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let lanes = about_every_half();
    let converted = format!(
        "%a = OpBitcast %float %w0\n%r = OpFConvert %half %a\n{}",
        widened("%half")
    );
    let (got, expected) = both(&gpu, &narrowly(3, "", "", &converted), &lanes, 0);
    let held = |mode: &str, (got, expected): (u32, u32), single: u32| {
        assert!(
            same_half(got, expected),
            "{mode} of {:?}: {got:#x} for {expected:#x}",
            f32::from_bits(single)
        );
    };
    for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
        held("either", (got, expected), lane[0]);
    }
    // A mode names what a conversion stores, and nothing else reads it.
    let singles: Vec<u32> = lanes.iter().map(|lane| lane[0]).collect();
    let words = u32::try_from(singles.len()).expect("small");
    for mode in ["RTE", "RTZ"] {
        let text = stored(
            64,
            &[
                ("StorageBuffer", "%left", "%half_block", Some(0)),
                ("StorageBuffer", "%at", "%word_block", Some(1)),
            ],
            (
                &format!(
                    "OpDecorate %r FPRoundingMode {mode}
OpDecorate %halves ArrayStride 2
OpMemberDecorate %half_block 0 Offset 0
OpDecorate %half_block Block
"
                ),
                "%halves = OpTypeRuntimeArray %half
%half_block = OpTypeStruct %halves
%p_half = OpTypePointer StorageBuffer %half
",
            ),
            "%pi = OpAccessChain %p_uint %at %u0 %x
%i = OpLoad %uint %pi
%a = OpBitcast %float %i
%r = OpFConvert %half %a
%to = OpAccessChain %p_half %left %u0 %x
OpStore %to %r",
        );
        let module = || assemble::admit(&text).unwrap_or_else(|why| panic!("{why:?} in\n{text}"));
        let buffers = [vec![0; singles.len().div_ceil(2)], singles.clone()];
        let groups = [words.div_ceil(64), 1, 1];
        let views: Vec<&[u32]> = buffers.iter().map(Vec::as_slice).collect();
        let expected = gpu.run(module(), &[], &views, groups).expect("ran");
        let got = ran(&compiled_from(&module()), &buffers, &[], groups);
        let halves = |word: u32| [word & 0xffff, word >> 16];
        let pairs = got[0].iter().zip(&expected[0]);
        let each =
            pairs.flat_map(|(&got, &expected)| halves(got).into_iter().zip(halves(expected)));
        for (&single, pair) in singles.iter().zip(each) {
            held(mode, pair, single);
        }
    }
    let quantized =
        "%a = OpBitcast %float %w0\n%r = OpQuantizeToF16 %float %a\n%rw = OpBitcast %uint %r";
    let packed = "%a = OpBitcast %float %w0
%two = OpCompositeConstruct %v2float %a %a
%rw = OpExtInst %uint %glsl PackHalf2x16 %two";
    for (name, body) in [("QuantizeToF16", quantized), ("PackHalf2x16", packed)] {
        let (got, expected) = both(&gpu, &narrowly(3, "", "", body), &lanes, 0);
        for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
            let halves = |word: u32| [word & 0xffff, word >> 16];
            let same = if name == "PackHalf2x16" {
                halves(got)
                    .into_iter()
                    .zip(halves(expected))
                    .all(|(got, expected)| same_half(got, expected))
            } else {
                same_single(got, expected)
            };
            assert!(
                same,
                "{name} of {:?}: {got:#x} for {expected:#x}",
                f32::from_bits(lane[0])
            );
        }
    }
}

/// Halves of any bits, at the edges as often as not.
fn halves(rng: &mut Prng, count: usize) -> Vec<[u32; 3]> {
    const EDGES: [u32; 16] = [
        0x0000, 0x8000, 0x0001, 0x8001, 0x03ff, 0x0400, 0x3c00, 0xbc00, 0x3800, 0x7bff, 0xfbff,
        0x7c00, 0xfc00, 0x7e00, 0x4248, 0x3555,
    ];
    (0..count)
        .map(|_| {
            [(); 3].map(|()| {
                if rng.below(3) == 0 {
                    *rng.pick(&EDGES)
                } else {
                    rng.next_u32() & 0xffff
                }
            })
        })
        .collect()
}

#[test]
fn halves_make_what_the_software_device_makes_of_them() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x161a);
    let lanes = halves(&mut rng, 8192);
    let glsl = |name: &str, operands: &str| format!("OpExtInst %half %glsl {name} {operands}");
    let mut cases = vec![
        ("%half", String::from("OpFAdd %half %a %b")),
        ("%half", String::from("OpFSub %half %a %b")),
        ("%half", String::from("OpFMul %half %a %b")),
    ];
    for name in ["FMin", "FMax", "NMin", "NMax", "Step"] {
        cases.push(("%half", glsl(name, "%a %b")));
    }
    for name in ["FClamp", "NClamp"] {
        cases.push(("%half", glsl(name, "%a %b %c")));
    }
    for op in [
        "OpFOrdEqual",
        "OpFUnordEqual",
        "OpFOrdNotEqual",
        "OpFUnordNotEqual",
        "OpFOrdLessThan",
        "OpFUnordLessThan",
        "OpFOrdGreaterThan",
        "OpFUnordGreaterThan",
        "OpFOrdLessThanEqual",
        "OpFUnordLessThanEqual",
        "OpFOrdGreaterThanEqual",
        "OpFUnordGreaterThanEqual",
    ] {
        cases.push(("%bool", format!("{op} %bool %a %b")));
    }
    for (result, op) in cases {
        let body = format!("{}%r = {op}\n{}", narrowed("%half"), widened(result));
        let (got, expected) = both(&gpu, &narrowly(3, "", "", &body), &lanes, 0);
        for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
            let same = if result == "%half" {
                same_half(got, expected)
            } else {
                got == expected
            };
            assert!(same, "{op} of {lane:x?}: {got:#x} for {expected:#x}");
        }
    }
}

/// How many halves lie from `a` to `b`, the zeros one.
fn halves_apart(a: u32, b: u32) -> u32 {
    let place = |half: u32| {
        let magnitude = i32::try_from(half & 0x7fff).expect("small");
        if half & 0x8000 == 0 {
            magnitude
        } else {
            -magnitude
        }
    };
    place(a).abs_diff(place(b))
}

/// The functions computed as singles, within a half's last place of the truth
/// rounded: each over operands it is well conditioned for.
#[test]
fn a_function_of_halves_is_the_truth_s_half_or_the_one_beside_it() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x161b);
    let mut drawn = |least: f32, most: f32| {
        let unit = f32::from(u16::try_from(rng.next_u32() >> 16).expect("16 bits")) / 65_536.0;
        u32::from(to_half(least + (most - least) * unit))
    };
    let glsl = |name: &str, operands: &str| format!("OpExtInst %half %glsl {name} {operands}");
    let ranges: Vec<(String, [(f32, f32); 3])> = vec![
        (
            "OpFDiv %half %a %b".into(),
            [(-100.0, 100.0), (0.5, 30.0), (0.0, 1.0)],
        ),
        (
            glsl("Sqrt", "%a"),
            [(0.0, 60_000.0), (0.0, 1.0), (0.0, 1.0)],
        ),
        (
            glsl("InverseSqrt", "%a"),
            [(0.01, 1000.0), (0.0, 1.0), (0.0, 1.0)],
        ),
        (glsl("Exp2", "%a"), [(-14.0, 15.0), (0.0, 1.0), (0.0, 1.0)]),
        (glsl("Exp", "%a"), [(-9.0, 11.0), (0.0, 1.0), (0.0, 1.0)]),
        (
            glsl("Log2", "%a"),
            [(0.01, 60_000.0), (0.0, 1.0), (0.0, 1.0)],
        ),
        (
            glsl("Radians", "%a"),
            [(-360.0, 360.0), (0.0, 1.0), (0.0, 1.0)],
        ),
        (glsl("Degrees", "%a"), [(-7.0, 7.0), (0.0, 1.0), (0.0, 1.0)]),
        (
            glsl("FMix", "%a %b %c"),
            [(0.0, 100.0), (0.0, 100.0), (0.0, 1.0)],
        ),
        (
            glsl("Fma", "%a %b %c"),
            [(0.0, 100.0), (0.0, 100.0), (0.0, 100.0)],
        ),
        (
            glsl("SmoothStep", "%a %b %c"),
            [(0.0, 0.25), (0.5, 1.0), (0.0, 1.0)],
        ),
    ];
    for (op, of) in ranges {
        let lanes: Vec<[u32; 3]> = (0..2048)
            .map(|_| of.map(|(least, most)| drawn(least, most)))
            .collect();
        let body = format!("{}%r = {op}\n{}", narrowed("%half"), widened("%half"));
        for skew in [0, COARSE] {
            let (got, expected) = both(&gpu, &narrowly(3, "", "", &body), &lanes, skew);
            for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
                assert!(
                    halves_apart(got, expected) <= 1,
                    "{op} of {:?}: {:?} for {:?}",
                    lane.map(|half| from_half(u16::try_from(half).expect("16 bits"))),
                    from_half(u16::try_from(got).expect("16 bits")),
                    from_half(u16::try_from(expected).expect("16 bits")),
                );
            }
        }
    }
}

/// The vector and matrix operations, and those of two results, of halves.
#[test]
fn vectors_of_halves_are_rounded_once() {
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x161c);
    let mut drawn = || {
        let word = rng.next_u32();
        u32::from(to_half(
            f32::from(i8::try_from(word >> 24 & 0x7f).expect("seven bits")) / 16.0,
        )) | (word & 0x8000)
    };
    let lanes: Vec<[u32; 3]> = (0..1024).map(|_| [(); 3].map(|()| drawn())).collect();
    let decls = "%v3half = OpTypeVector %half 3
%m2 = OpTypeMatrix %v2half 2
%half_one = OpConstant %half 1.5
%k2 = OpConstant %int 2
";
    let made = "%p = OpCompositeConstruct %v3half %a %b %c
%q = OpCompositeConstruct %v3half %c %half_one %a
%m = OpCompositeConstruct %v2half %a %b
%n = OpCompositeConstruct %v2half %half_one %c
%square = OpCompositeConstruct %m2 %m %n
";
    let part = |n: u32| format!("%r = OpCompositeExtract %half %all {n}");
    let glsl =
        |of: &str, name: &str, operands: &str| format!("OpExtInst {of} %glsl {name} {operands}");
    for (op, after) in [
        (String::from("%r = OpDot %half %p %q"), String::new()),
        (
            String::from("%all = OpVectorTimesScalar %v3half %p %c"),
            part(1),
        ),
        (
            String::from("%all = OpMatrixTimesVector %v2half %square %m"),
            part(1),
        ),
        (
            String::from("%all = OpVectorTimesMatrix %v2half %m %square"),
            part(0),
        ),
        (
            format!("%r = {}", glsl("%half", "Determinant", "%square")),
            String::new(),
        ),
        (
            format!("%r = {}", glsl("%half", "Length", "%p")),
            String::new(),
        ),
        (
            format!("%r = {}", glsl("%half", "Distance", "%p %q")),
            String::new(),
        ),
        (
            format!("%all = {}", glsl("%v3half", "Cross", "%p %q")),
            part(2),
        ),
        (
            format!("%all = {}", glsl("%v3half", "Reflect", "%p %q")),
            part(0),
        ),
        (
            format!("%r = {}", glsl("%half", "Ldexp", "%a %k2")),
            String::new(),
        ),
        (
            format!("%all = {}", glsl("%halves", "ModfStruct", "%a")),
            part(0),
        ),
        (
            format!("%all = {}", glsl("%halves", "ModfStruct", "%a")),
            part(1),
        ),
        (
            format!("%all = {}", glsl("%split", "FrexpStruct", "%a")),
            part(0),
        ),
    ] {
        let body = format!(
            "{}{made}{op}\n{after}\n{}",
            narrowed("%half"),
            widened("%half")
        );
        let (got, expected) = both(&gpu, &narrowly(3, "", decls, &body), &lanes, 0);
        for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
            assert!(
                halves_apart(got, expected) <= 1,
                "{op} of {lane:x?}: {got:#x} for {expected:#x}"
            );
        }
    }
}

/// Two 16-bit scalars and the word a bitcast makes of them, each way.
#[test]
fn a_bitcast_packs_and_unpacks_a_word_of_two() {
    let body = "%pair = OpBitcast %v2half %w0
%x0 = OpCompositeExtract %half %pair 0
%x1 = OpCompositeExtract %half %pair 1
%sum = OpFAdd %half %x0 %x1
%back = OpCompositeConstruct %v2half %sum %x0
%packed = OpBitcast %uint %back
%ints = OpBitcast %v2short %w1
%i0 = OpCompositeExtract %short %ints 0
%i1 = OpCompositeExtract %short %ints 1
%twice = OpIAdd %short %i1 %i1
%swapped = OpCompositeConstruct %v2short %twice %i0
%whole = OpBitcast %uint %swapped
%rw = OpBitwiseXor %uint %packed %whole";
    let mut rng = Prng::new(0x161d);
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    // Numbers, so that no sum's `NaN` tells two devices apart.
    let half = |word: u32| {
        u32::from(to_half(f32::from(
            i16::try_from(word % 1000).expect("small"),
        )))
    };
    let lanes: Vec<[u32; 3]> = (0..256)
        .map(|_| {
            let word = rng.next_u32();
            [half(word) | half(word >> 16) << 16, rng.next_u32(), 0]
        })
        .collect();
    let (got, expected) = both(&gpu, &narrowly(3, "", "", body), &lanes, 0);
    assert_eq!(got, expected);
}

/// Buffers of 16-bit integers, of 16-bit integers and of words, and 16-bit
/// integers of push constants: a class, a name, a type and a binding each.
const OUT: Global = ("StorageBuffer", "%out", "%short_block", Some(0));
const IN: Global = ("StorageBuffer", "%in", "%short_block", Some(1));
const AT: Global = ("StorageBuffer", "%at", "%word_block", Some(2));
const PUSH: Global = ("PushConstant", "%push", "%push_block", None);

/// What a stage reaches: its storage class, its name, its type and where it is
/// bound.
type Global = (&'static str, &'static str, &'static str, Option<u32>);

/// A stage of `size` invocations whose 16-bit types and `decls` are declared,
/// reaching `globals`.
fn stored(size: u32, globals: &[Global], (decorations, decls): (&str, &str), body: &str) -> String {
    let (mut interface, mut bound, mut variables) = (String::new(), String::new(), String::new());
    for (class, name, ty, binding) in globals {
        let _ = write!(interface, " {name}");
        if let Some(binding) = binding {
            let _ = write!(
                bound,
                "OpDecorate {name} DescriptorSet 0\nOpDecorate {name} Binding {binding}\n"
            );
        }
        let _ = write!(
            variables,
            "{name}_p = OpTypePointer {class} {ty}\n{name} = OpVariable {name}_p {class}\n"
        );
    }
    format!(
        r#"OpCapability Shader
OpCapability Int16
OpCapability Float16
OpCapability StorageBuffer16BitAccess
OpCapability UniformAndStorageBuffer16BitAccess
OpCapability StoragePushConstant16
OpExtension "SPV_KHR_storage_buffer_storage_class"
OpExtension "SPV_KHR_16bit_storage"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid{interface}
OpExecutionMode %main LocalSize {size} 1 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %shorts ArrayStride 2
OpDecorate %words ArrayStride 4
OpDecorate %eight ArrayStride 2
OpMemberDecorate %short_block 0 Offset 0
OpDecorate %short_block Block
OpMemberDecorate %word_block 0 Offset 0
OpDecorate %word_block Block
OpMemberDecorate %push_block 0 Offset 0
OpDecorate %push_block Block
{bound}{decorations}%void = OpTypeVoid
%fn = OpTypeFunction %void
%bool = OpTypeBool
%uint = OpTypeInt 32 0
%int = OpTypeInt 32 1
%float = OpTypeFloat 32
%ushort = OpTypeInt 16 0
%short = OpTypeInt 16 1
%half = OpTypeFloat 16
%v3uint = OpTypeVector %uint 3
%pv3 = OpTypePointer Input %v3uint
%gid = OpVariable %pv3 Input
%u0 = OpConstant %uint 0
%u1 = OpConstant %uint 1
%u2 = OpConstant %uint 2
%u3 = OpConstant %uint 3
%u8 = OpConstant %uint 8
%shorts = OpTypeRuntimeArray %ushort
%short_block = OpTypeStruct %shorts
%p_ushort = OpTypePointer StorageBuffer %ushort
%words = OpTypeRuntimeArray %uint
%word_block = OpTypeStruct %words
%p_uint = OpTypePointer StorageBuffer %uint
%eight = OpTypeArray %ushort %u8
%push_block = OpTypeStruct %eight
%p_push = OpTypePointer PushConstant %ushort
{decls}{variables}%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3uint %gid
%x = OpCompositeExtract %uint %id 0
{body}
OpReturn
OpFunctionEnd
"#
    )
}

/// `count` words of `rng`'s.
fn noise(rng: &mut Prng, count: usize) -> Vec<u32> {
    (0..count).map(|_| rng.next_u32()).collect()
}

/// A 16-bit scalar is loaded and stored alone, whichever half of its word it
/// is: its neighbour is kept, what lies past its buffer reads zero, and a store
/// there writes nothing.
#[test]
fn a_16_bit_scalar_in_memory_is_reached_alone() {
    let body = "%pi = OpAccessChain %p_uint %at %u0 %x
%i = OpLoad %uint %pi
%from = OpAccessChain %p_ushort %in %u0 %i
%v = OpLoad %ushort %from
%more = OpIAdd %ushort %v %v
%to = OpAccessChain %p_ushort %out %u0 %i
OpStore %to %more";
    let text = stored(32, &[OUT, IN, AT], ("", ""), body);
    let mut rng = Prng::new(0x1620);
    // Every other scalar, each word's first or its second, then past the end.
    let mut at: Vec<u32> = (0..16).map(|k| 2 * k + (k / 3) % 2).collect();
    at.extend([
        32,
        33,
        34,
        63,
        64,
        0x7fff_ffff,
        0x8000_0000,
        0x8000_0001,
        0xffff_fffe,
        0xffff_ffff,
        0x4000_0000,
        0x4000_0001,
        0x1000,
        35,
        36,
        37,
    ]);
    let buffers = [noise(&mut rng, 16), noise(&mut rng, 16), at];
    same_as_software(&text, &buffers, &[], [1, 1, 1]);
}

/// A value of several 16-bit scalars is laid in a buffer as its layout places
/// each, in a storage buffer and a uniform one.
#[test]
fn a_structure_of_16_bit_scalars_lies_as_its_layout_says() {
    for class in ["StorageBuffer", "Uniform"] {
        let decorations = "OpDecorate %mixed Block
OpMemberDecorate %mixed 0 Offset 0
OpMemberDecorate %mixed 1 Offset 8
OpMemberDecorate %mixed 2 Offset 14
OpMemberDecorate %mixed 3 Offset 16
OpDecorate %pairs ArrayStride 16
OpDecorate %into Block
OpMemberDecorate %into 0 Offset 2
OpMemberDecorate %into 1 Offset 8
OpMemberDecorate %into 2 Offset 6
OpMemberDecorate %into 3 Offset 16
OpDecorate %close ArrayStride 4
";
        let decls = "%v3half = OpTypeVector %half 3
%v2short = OpTypeVector %short 2
%pairs = OpTypeArray %v2short %u2
%close = OpTypeArray %v2short %u2
%mixed = OpTypeStruct %half %v3half %ushort %pairs
%into = OpTypeStruct %half %v3half %ushort %close
";
        let globals = [
            ("StorageBuffer", "%left", "%into", Some(0)),
            (class, "%held", "%mixed", Some(1)),
        ];
        let body = "%all = OpLoad %mixed %held
%a = OpCompositeExtract %half %all 0
%b = OpCompositeExtract %v3half %all 1
%c = OpCompositeExtract %ushort %all 2
%d0 = OpCompositeExtract %v2short %all 3 0
%d1 = OpCompositeExtract %v2short %all 3 1
%d = OpCompositeConstruct %close %d1 %d0
%made = OpCompositeConstruct %into %a %b %c %d
OpStore %left %made";
        let text = stored(1, &globals, (decorations, decls), body);
        let mut rng = Prng::new(0x1621);
        let buffers = [noise(&mut rng, 8), noise(&mut rng, 12)];
        same_as_software(&text, &buffers, &[], [1, 1, 1]);
    }
}

/// Two 16-bit integers stored at once are each as computed, whatever lies past the
/// low half of the word each is computed in, and as constant ones are.
#[test]
fn a_pair_of_16_bit_integers_is_stored_as_each_was_computed() {
    let decorations = "OpDecorate %pairs ArrayStride 4
OpMemberDecorate %pair_block 0 Offset 0
OpDecorate %pair_block Block
";
    let decls = "%v2ushort = OpTypeVector %ushort 2
%pairs = OpTypeRuntimeArray %v2ushort
%pair_block = OpTypeStruct %pairs
%p_pair = OpTypePointer StorageBuffer %v2ushort
%u16 = OpConstant %uint 16
%sall = OpConstant %ushort 65535
%sone = OpConstant %ushort 1
%sfive = OpConstant %ushort 5
%known = OpConstantComposite %v2ushort %sall %sone
";
    let body = "%pa = OpAccessChain %p_ushort %in %u0 %x
%a = OpLoad %ushort %pa
%less = OpISub %ushort %a %sall
%more = OpIMul %ushort %a %sfive
%pair = OpCompositeConstruct %v2ushort %less %more
%to = OpAccessChain %p_pair %left %u0 %x
%held = OpLoad %v2ushort %to
%both = OpISub %v2ushort %pair %held
OpStore %to %both
%later = OpIAdd %uint %x %u16
%beside = OpAccessChain %p_pair %left %u0 %later
OpStore %beside %known";
    let globals = [("StorageBuffer", "%left", "%pair_block", Some(0)), IN];
    let text = stored(16, &globals, (decorations, decls), body);
    let mut rng = Prng::new(0x1622);
    let buffers = [noise(&mut rng, 32), noise(&mut rng, 8)];
    same_as_software(&text, &buffers, &[], [1, 1, 1]);
}

/// Push constants of 16 bits, each half of a word, at a place the compiler
/// knows and at one it does not.
#[test]
fn a_push_constant_of_16_bits_is_either_half_of_its_word() {
    let mut body = String::from("%sum0 = OpUConvert %ushort %x\n");
    for k in 0..4 {
        let _ = write!(
            body,
            "%pk{k} = OpAccessChain %p_push %push %u0 %k{k}
%c{k} = OpLoad %ushort %pk{k}
%three{k} = OpIMul %ushort %sum{k} %sthree
%sum{n} = OpBitwiseXor %ushort %three{k} %c{k}\n",
            n = k + 1
        );
    }
    body.push_str(
        "%pd = OpAccessChain %p_push %push %u0 %x
%d = OpLoad %ushort %pd
%hd = OpBitcast %half %d
%hc = OpBitcast %half %c3
%hs = OpFMul %half %hd %hc
%hb = OpBitcast %ushort %hs
%to = OpAccessChain %p_ushort %out %u0 %x
%all = OpBitwiseXor %ushort %sum4 %hb
OpStore %to %all",
    );
    let decls = "%k0 = OpConstant %uint 0
%k1 = OpConstant %uint 1
%k2 = OpConstant %uint 6
%k3 = OpConstant %uint 7
%sthree = OpConstant %ushort 3
";
    let text = stored(16, &[OUT, PUSH], ("", decls), &body);
    // Halves, so that their products are numbers, and past the eight nothing.
    let push: Vec<u32> = (0..4u32)
        .map(|k| (0x3c00 + k * 0x123) | ((0x4000 + k * 0x77) << 16))
        .collect();
    same_as_software(&text, &[vec![0; 8]], &push, [1, 1, 1]);
}

/// What a 16-bit integer's word holds past its low half where it is not read
/// whole never shows: neither past a branch, nor in what a loop leaves each
/// lane, nor as an index, a selector or a wider integer.
#[test]
fn a_16_bit_integer_is_whole_wherever_its_word_is_read() {
    let body = "%s = OpUConvert %ushort %w0
%t = OpUConvert %ushort %w1
%sum = OpIAdd %ushort %s %t
%product = OpIMul %ushort %sum %t
%less = OpISub %ushort %s %product
OpBranch %head
%head = OpLabel
%n = OpPhi %ushort %s0 %entry %nn %next
%kept = OpPhi %ushort %less %entry %grown %next
OpLoopMerge %done %next None
OpBranch %turn
%turn = OpLabel
%grown = OpIMul %ushort %kept %s7
%nn = OpIAdd %ushort %n %s1
%odd = OpBitwiseAnd %ushort %grown %s3
%stop = OpIEqual %bool %odd %s1
OpBranchConditional %stop %done %more
%more = OpLabel
%long = OpUGreaterThan %bool %nn %s9
OpBranchConditional %long %done %next
%next = OpLabel
OpBranch %head
%done = OpLabel
%left = OpPhi %ushort %grown %turn %nn %more
%shifted = OpShiftLeftLogical %ushort %left %s1
%wide = OpUConvert %uint %shifted
%signed = OpBitcast %short %shifted
%long_signed = OpSConvert %int %signed
%bits = OpBitcast %uint %long_signed
OpSelectionMerge %after None
OpSwitch %shifted %other 2 %two 4 %four 65534 %last
%two = OpLabel
OpBranch %after
%four = OpLabel
OpBranch %after
%last = OpLabel
OpBranch %after
%other = OpLabel
OpBranch %after
%after = OpLabel
%which = OpPhi %uint %one %two %c4 %four %c5 %last %wide %other
%both = OpBitwiseXor %uint %which %bits
%small = OpUDiv %ushort %shifted %s9
%small_wide = OpUConvert %uint %small
%rw = OpIAdd %uint %both %small_wide";
    let constants = "%s0 = OpConstant %ushort 0
%s1 = OpConstant %ushort 1
%s3 = OpConstant %ushort 3
%s7 = OpConstant %ushort 7
%s9 = OpConstant %ushort 9
%c4 = OpConstant %uint 4
%c5 = OpConstant %uint 5
";
    let gpu = SoftwareGpu::new(LANES).expect("a software device");
    let mut rng = Prng::new(0x1622);
    let lanes = integers(&mut rng, 512);
    let (got, expected) = both(&gpu, &narrowly(3, "", constants, body), &lanes, 0);
    for ((lane, got), expected) in lanes.iter().zip(got).zip(expected) {
        assert_eq!(got, expected, "{lane:x?}");
    }
}

/// How many of `insts` `of` is true of.
fn count(insts: &[MInst], of: impl Fn(&MInst) -> bool) -> usize {
    insts.iter().filter(|inst| of(inst)).count()
}

/// An operation of halves is one operation of the ALU, as of singles: each
/// operand read as a half by it, its result rounded by it, and nothing beside
/// it but where a word must be made whole for what follows.
#[test]
fn an_operation_of_halves_takes_no_more_than_one_of_singles() {
    // A polynomial, its operands each a stored half or the last result.
    let body = |ty: &str| {
        let mut body = narrowed("%half");
        if ty == "%float" {
            body = String::from(
                "%a = OpBitcast %float %w0\n%b = OpBitcast %float %w1\n%c = OpBitcast %float %w2\n",
            );
        }
        let _ = writeln!(body, "%s0 = OpFMul {ty} %a %b");
        for k in 0..6 {
            let _ = write!(
                body,
                "%t{k} = OpFAdd {ty} %s{k} %c\n%s{n} = OpFMul {ty} %t{k} %a\n",
                n = k + 1
            );
        }
        let _ = write!(body, "%r = OpFSub {ty} %s6 %b\n{}", widened(ty));
        body
    };
    let arithmetic = |inst: &MInst| {
        matches!(
            inst.op,
            Op::Add(AddOp::FAdd | AddOp::FSub) | Op::Mul(MulOp::FMul)
        )
    };
    let singles = chosen(&narrowly(3, "", "", &body("%float")));
    let halves = chosen(&narrowly(3, "", "", &body("%half")));
    assert_eq!(count(&singles, arithmetic), 14);
    assert_eq!(count(&halves, arithmetic), 14);
    // Its first product is written over nothing it may take the place of,
    // since both its operands are read again.
    let rounded = |inst: &MInst| arithmetic(inst) && inst.pack == Pack::L;
    assert_eq!(count(&halves, rounded), 13, "{halves:#?}");
    let unpacked = |inst: &MInst| inst.op == Op::Mul(MulOp::FMov);
    assert_eq!(count(&halves, unpacked), 0, "{halves:#?}");
    let apart = |inst: &MInst| inst.op == Op::Add(AddOp::VfPack);
    assert_eq!(count(&halves, apart), 1, "{halves:#?}");
}

/// Halves packed in words, and a colour's as the tile holds them, are read
/// where they lie.
#[test]
fn a_packed_half_is_read_where_it_lies() {
    let body = "%pair = OpExtInst %v2float %glsl UnpackHalf2x16 %w0
%other = OpExtInst %v2float %glsl UnpackHalf2x16 %w1
%sum = OpFAdd %v2float %pair %other
%product = OpFMul %v2float %sum %pair
%rw = OpExtInst %uint %glsl PackHalf2x16 %product";
    let insts = chosen(&operation(3, body));
    let apart = |inst: &MInst| inst.op == Op::Mul(MulOp::FMov);
    assert_eq!(count(&insts, apart), 0, "{insts:#?}");
    let packed = |inst: &MInst| inst.op == Op::Add(AddOp::VfPack);
    assert_eq!(count(&insts, packed), 1);
    same_as_software(
        &operation(3, body),
        &[
            vec![0x3e00_bc00; GROUP],
            vec![0x4248_0001; GROUP],
            vec![0; GROUP],
            vec![0; GROUP],
        ],
        &[],
        [1, 1, 1],
    );
}
