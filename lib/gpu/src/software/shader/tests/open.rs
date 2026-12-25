//! Arithmetic to which SPIR-V, or Vulkan's environment for it, gives no answer
//! for some operands: values at every edge with one another, answered by its
//! guarded form as by its source.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_spirv::Admitted;

use super::{admitted, guarded, run_module, Case, Scalar, Ty};
use crate::device_tests::{context, device};

/// Each integer's unsigned type, its signed one, and its width.
const INTEGERS: [(Scalar, Scalar, u32); 3] = [
    (Scalar::U16, Scalar::I16, 16),
    (Scalar::U32, Scalar::I32, 32),
    (Scalar::U64, Scalar::I64, 64),
];

const FLOATS: [Scalar; 3] = [Scalar::F16, Scalar::F32, Scalar::F64];

/// Hold `case`'s guarded form to what its source leaves of its lanes, and to
/// being its own guarded form.
fn alike(case: &Case) {
    let (device, _) = device();
    let context = context(&device);
    let bytes = |module: &Admitted| module.module().bytes().to_vec();
    let once = guarded(&admitted(case));
    assert_eq!(
        bytes(&once),
        bytes(&guarded(&once)),
        "guarded again:\n{}",
        case.body
    );
    let expected = run_module(&context, admitted(case), case);
    let got = run_module(&context, once, case);
    for ((input, _), (got, expected)) in case.lanes.iter().zip(got.iter().zip(&expected)) {
        assert_eq!(got, expected, "reading {input:x?} in\n{}", case.body);
    }
}

/// `value`'s low `width` bits, as the words a lane reads them by.
fn words(value: u64, width: u32) -> Vec<u32> {
    let half = u64::from(u32::MAX);
    let [low, high] = [0, 32].map(|at| u32::try_from(value >> at & half).expect("a word"));
    match width {
        16 => alloc::vec![low & 0xffff],
        32 => alloc::vec![low],
        _ => alloc::vec![low, high],
    }
}

/// Integers of `width` about nought, their ends and their width.
fn integers(width: u32) -> Vec<Vec<u32>> {
    let least = 1u64 << (width - 1);
    let around = |value: u64| [value.wrapping_sub(1), value, value.wrapping_add(1)];
    let mut held: Vec<u64> = [0, least, u64::from(width), 7, 7u64.wrapping_neg()]
        .into_iter()
        .flat_map(around)
        .collect();
    held.push(0x5a5a_a5a5_1234_fedc);
    held.into_iter().map(|value| words(value, width)).collect()
}

/// Floats of `scalar` about nought and each end of an integer, either side, with
/// what is no number and what is past every one.
fn floats(scalar: Scalar) -> Vec<Vec<u32>> {
    let numbers = [0.0, 0.5, 1.0, 1.5, 255.75, 1e9]
        .into_iter()
        .chain([15, 16, 31, 32, 63, 64].map(|power| f64::from(power).exp2()))
        .chain([f64::INFINITY, f64::NAN]);
    let coded = |number: f64| match scalar {
        Scalar::F16 => {
            #[expect(clippy::cast_possible_truncation, reason = "a half's own rounding")]
            let half = tairix_util::mathf::to_half(number as f32);
            (u64::from(half), 16)
        }
        Scalar::F32 => {
            #[expect(clippy::cast_possible_truncation, reason = "a single's own rounding")]
            let single = number as f32;
            (u64::from(single.to_bits()), 32)
        }
        _ => (number.to_bits(), 64),
    };
    let (infinite, _) = coded(f64::INFINITY);
    numbers
        .flat_map(|number| [number, -number])
        .flat_map(|number| {
            let (code, width) = coded(number);
            // Beside an infinity or a nought lies what is no edge, and past a
            // number no narrower float holds what is none.
            let beside = if number.is_finite() && number != 0.0 {
                [code - 1, code, (code + 1).min(code | infinite)]
            } else {
                [code; 3]
            };
            beside.map(|code| words(code, width))
        })
        .collect()
}

/// `case` over each of `lanes`.
fn over(case: Case, lanes: impl IntoIterator<Item = Vec<u32>>) -> Case {
    lanes
        .into_iter()
        .fold(case, |case, lane| case.lane(&lane, &[]))
}

/// Every pair of `one` and `other`.
fn pairs(one: &[Vec<u32>], other: &[Vec<u32>]) -> Vec<Vec<u32>> {
    one.iter()
        .flat_map(|one| other.iter().map(move |other| [&one[..], other].concat()))
        .collect()
}

/// `pairs`, each three together as the pairs of a vector's components.
fn vectors(pairs: &[Vec<u32>]) -> Vec<Vec<u32>> {
    pairs
        .as_chunks::<3>()
        .0
        .iter()
        .map(|components| {
            let half = components[0].len() / 2;
            let part = |from: usize| {
                components
                    .iter()
                    .flat_map(move |pair| pair[from..from + half].iter())
            };
            part(0).chain(part(half)).copied().collect()
        })
        .collect()
}

#[test]
fn a_division_is_answered_alike_guarded() {
    for (unsigned, signed, width) in INTEGERS {
        let held = integers(width);
        let divided = pairs(&held, &held);
        for (op, scalar) in [
            ("UDiv", unsigned),
            ("UMod", unsigned),
            ("SDiv", signed),
            ("SRem", signed),
            ("SMod", signed),
            // Signed of unsigned types.
            ("SRem", unsigned),
            ("SMod", unsigned),
        ] {
            let ty = scalar.ty();
            let body = |ty: Ty| format!("%r = Op{op} {} %a %b", ty.name());
            alike(&over(Case::new(&[ty, ty], ty, &body(ty)), divided.clone()));
            let three = Ty::V(scalar, 3);
            let case = Case::new(&[three, three], three, &body(three));
            alike(&over(case, vectors(&divided)));
            // By a constant, whose sign and value are known.
            for by in [1i64, 3, 89, -1, -2, -7] {
                if op.starts_with('U') && by < 0 {
                    continue;
                }
                let by = if op.starts_with('U') || scalar == unsigned {
                    by.unsigned_abs().cast_signed()
                } else {
                    by
                };
                let decls = format!("%k = OpConstant {} {by}", ty.name());
                let body = format!("%r = Op{op} {} %a %k", ty.name());
                let case = Case::new(&[ty], ty, &body).decls(&decls);
                alike(&over(case, held.clone()));
            }
        }
    }
}

#[test]
fn a_shift_is_answered_alike_guarded() {
    for (unsigned, signed, width) in INTEGERS {
        for (by, _, by_width) in INTEGERS {
            for (op, scalar) in [
                ("ShiftLeftLogical", unsigned),
                ("ShiftRightLogical", unsigned),
                ("ShiftRightArithmetic", signed),
            ] {
                let mut amounts = integers(by_width);
                amounts.extend([width - 1, width, width + 1].map(|by| words(by.into(), by_width)));
                let shifts = pairs(&integers(width), &amounts);
                let (ty, by) = (scalar.ty(), by.ty());
                let body = format!("%r = Op{op} {} %a %b", ty.name());
                alike(&over(Case::new(&[ty, by], ty, &body), shifts.clone()));
                let decls = format!("%k = OpConstant {} {}", by.name(), width - 1);
                let masked = format!(
                    "%m = OpBitwiseAnd {} %b %k\n%r = Op{op} {} %a %m",
                    by.name(),
                    ty.name()
                );
                let case = Case::new(&[ty, by], ty, &masked).decls(&decls);
                alike(&over(case, shifts));
            }
        }
    }
}

#[test]
fn a_bit_field_is_answered_alike_guarded() {
    let bases = [0u32, u32::MAX, 0x8000_0001, 0x1234_5678];
    for (offsets, counts) in [
        (Scalar::U32, Scalar::U32),
        (Scalar::I32, Scalar::I32),
        (Scalar::U16, Scalar::I32),
        (Scalar::I64, Scalar::U16),
    ] {
        let places = |scalar: Scalar| -> Vec<Vec<u32>> {
            let of = |&&(unsigned, signed, _): &&(Scalar, Scalar, u32)| {
                scalar == unsigned || scalar == signed
            };
            let (_, _, width) = INTEGERS.iter().find(of).expect("an integer");
            [0u64, 1, 5, 31, 32, 33, 40, u64::MAX]
                .map(|at| words(at, *width))
                .into()
        };
        let spans = pairs(&places(offsets), &places(counts));
        let (at, many) = (offsets.ty(), counts.ty());
        let inserted: Vec<Vec<u32>> = bases
            .iter()
            .flat_map(|&base| {
                spans
                    .iter()
                    .map(move |span| [&[base, !base][..], span].concat())
            })
            .collect();
        let u32s = [Ty::U32, Ty::U32, at, many];
        let case = Case::new(&u32s, Ty::U32, "%r = OpBitFieldInsert %uint %a %b %c %d");
        alike(&over(case, inserted));
        for (op, ty) in [("S", Ty::I32), ("U", Ty::U32)] {
            let extracted: Vec<Vec<u32>> = bases
                .iter()
                .flat_map(|&base| spans.iter().map(move |span| [&[base][..], span].concat()))
                .collect();
            let body = format!("%r = OpBitField{op}Extract {} %a %b %c", ty.name());
            alike(&over(Case::new(&[ty, at, many], ty, &body), extracted));
        }
    }
}

#[test]
fn an_integer_of_a_float_is_answered_alike_guarded() {
    for from in FLOATS {
        let held = floats(from);
        for (unsigned, signed, _) in INTEGERS {
            for (op, to) in [("U", unsigned), ("S", signed)] {
                let body = |to: Ty| format!("%r = OpConvertFTo{op} {} %a", to.name());
                let (of, ty) = (from.ty(), to.ty());
                alike(&over(Case::new(&[of], ty, &body(ty)), held.clone()));
                let (four, made) = (Ty::V(from, 4), Ty::V(to, 4));
                let lanes = held.as_chunks::<4>().0.iter().map(|four| four.concat());
                alike(&over(Case::new(&[four], made, &body(made)), lanes));
            }
        }
    }
}

/// What is no number packs as nought, and an infinity as the nearest end.
#[test]
fn a_pack_is_answered_alike_guarded() {
    let held = floats(Scalar::F32);
    for (inst, count) in [
        ("PackSnorm4x8", 4),
        ("PackUnorm4x8", 4),
        ("PackSnorm2x16", 2),
        ("PackUnorm2x16", 2),
        ("PackHalf2x16", 2),
    ] {
        let body = format!("%r = OpExtInst %uint %glsl {inst} %a");
        let lanes = held.chunks_exact(count).map(<[Vec<u32>]>::concat);
        let from = Ty::V(Scalar::F32, u32::try_from(count).expect("a few"));
        alike(&over(Case::new(&[from], Ty::U32, &body), lanes));
    }
}

#[test]
fn a_clamp_whose_bounds_cross_is_answered_alike_guarded() {
    let clamp = |inst: &str, ty: Ty| -> String {
        format!("%r = OpExtInst {} %glsl {inst} %a %b %c", ty.name())
    };
    let triples = |held: &[Vec<u32>]| -> Vec<Vec<u32>> {
        let few: Vec<Vec<u32>> = held.iter().step_by(held.len() / 7).cloned().collect();
        pairs(&few, &pairs(&few, &few))
    };
    for (unsigned, signed, width) in INTEGERS {
        for (inst, scalar) in [("UClamp", unsigned), ("SClamp", signed)] {
            let ty = scalar.ty();
            let case = Case::new(&[ty; 3], ty, &clamp(inst, ty));
            alike(&over(case, triples(&integers(width))));
        }
    }
    for scalar in FLOATS {
        for inst in ["FClamp", "NClamp"] {
            let ty = scalar.ty();
            let case = Case::new(&[ty; 3], ty, &clamp(inst, ty));
            alike(&over(case, triples(&floats(scalar))));
        }
    }
}

#[test]
fn a_shuffle_of_neither_vector_is_answered_alike_guarded() {
    let none = "0xFFFFFFFF";
    let (two, three, four) = (
        Ty::V(Scalar::U32, 2),
        Ty::V(Scalar::U32, 3),
        Ty::V(Scalar::U32, 4),
    );
    let lane = alloc::vec![1u32, 2, 3, 4, 5];
    for (ty, components) in [
        (two, format!("{none} 4")),
        (two, format!("{none} {none}")),
        (three, format!("3 {none} 0")),
        (four, format!("{none} 1 {none} 2")),
        (four, "4 3 2 1".into()),
    ] {
        let body = format!("%r = OpVectorShuffle {} %a %b {components}", ty.name());
        let case = Case::new(&[three, two], ty, &body);
        alike(&over(case, [lane.clone()]));
    }
}

#[test]
fn an_exponent_is_answered_alike_guarded() {
    for scalar in FLOATS {
        let held = floats(scalar);
        let threes: Vec<Vec<u32>> = held
            .as_chunks::<3>()
            .0
            .iter()
            .map(|three| three.concat())
            .collect();
        for (of, exponents, lanes) in [
            (scalar.ty(), Ty::I32, &held),
            (Ty::V(scalar, 3), Ty::V(Scalar::I32, 3), &threes),
        ] {
            let (x, e) = (of.name(), exponents.name());
            let decls = format!(
                "%both = OpTypeStruct {x} {e}\n%e_ptr = OpTypePointer Private {e}\n%through = OpVariable %e_ptr Private"
            );
            let beside = "%s = OpExtInst %both %glsl FrexpStruct %a\n%r = OpCompositeExtract";
            let through = format!("%s = OpExtInst {x} %glsl Frexp %a %through\n%e = OpLoad {e} %through\n%r = OpCopyObject");
            for (body, ty) in [
                (format!("{beside} {x} %s 0"), of),
                (format!("{beside} {e} %s 1"), exponents),
                (format!("{through} {x} %s"), of),
                (format!("{through} {e} %e"), exponents),
            ] {
                let case = Case::new(&[of], ty, &body)
                    .decls(&decls)
                    .interface("%through");
                alike(&over(case, lanes.iter().cloned()));
            }
        }
    }
}

/// What a float is split in, stored through an index past a list, is stored
/// nowhere in it.
#[test]
fn a_part_past_its_list_is_stored_nowhere_guarded() {
    let decls = "%u4 = OpConstant %uint 4
%f7 = OpConstant %float 7.0
%i7 = OpConstant %int 7
%floats = OpTypeArray %float %u4
%ints = OpTypeArray %int %u4
%sevens = OpConstantComposite %floats %f7 %f7 %f7 %f7
%whole_sevens = OpConstantComposite %ints %i7 %i7 %i7 %i7
%floats_ptr = OpTypePointer Private %floats
%ints_ptr = OpTypePointer Private %ints
%float_ptr = OpTypePointer Private %float
%int_ptr = OpTypePointer Private %int
%some_floats = OpVariable %floats_ptr Private
%some_ints = OpVariable %ints_ptr Private";
    let lanes: Vec<Vec<u32>> = [2.75f32, -9.5, f32::INFINITY]
        .into_iter()
        .flat_map(|x| [0u32, 3, 4, 5, 1 << 31, u32::MAX].map(|at| alloc::vec![x.to_bits(), at]))
        .collect();
    let four = Ty::V(Scalar::U32, 4);
    for (inst, list, start, of) in [
        ("Modf", "%some_floats", "%sevens", "%float"),
        ("Frexp", "%some_ints", "%whole_sevens", "%int"),
    ] {
        let pointer = format!("{of}_ptr");
        let mut body = format!(
            "OpStore {list} {start}\n%p = OpAccessChain {pointer} {list} %b\n%s = OpExtInst %float %glsl {inst} %a %p\n"
        );
        for (at, k) in ["%zero", "%one", "%k2", "%k3"].iter().enumerate() {
            let _ = writeln!(
                body,
                "%p{at} = OpAccessChain {pointer} {list} {k}\n%v{at} = OpLoad {of} %p{at}\n%w{at} = OpBitcast %uint %v{at}"
            );
        }
        for (r, ty) in [
            ("%r = OpCompositeConstruct %v4uint %w0 %w1 %w2 %w3", four),
            ("%r = OpCopyObject %float %s", Ty::F32),
        ] {
            let decls = format!("%k2 = OpConstant %uint 2\n%k3 = OpConstant %uint 3\n{decls}");
            let case = Case::new(&[Ty::F32, Ty::U32], ty, &format!("{body}{r}"));
            let case = case.decls(&decls).interface("%some_floats %some_ints");
            alike(&over(case, lanes.clone()));
        }
    }
}
