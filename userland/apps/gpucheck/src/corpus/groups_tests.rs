//! What the subgroup families leave, worked out here from what a subgroup is,
//! at each width a device held to them may run; and that they tell a fold of
//! other lanes, or of the same in another order.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_gpu::DEFAULT_SUBGROUP_SIZE;

use super::super::run;
use super::super::tests::{differences, grouping, left_by};
use super::*;

/// The widths the families are held at here: the V3D's, and the software
/// device's own.
const WIDTHS: [u32; 2] = [16, DEFAULT_SUBGROUP_SIZE];

/// The subgroups `width` wide of `family`'s workgroups: the invocations of each.
fn subgroups_of(family: &Family, width: u32) -> Vec<Range<u32>> {
    let mut all = Vec::new();
    for group in 0..family.groups {
        let (first, past) = (group * family.invocations, (group + 1) * family.invocations);
        let starts = (first..past).step_by(width as usize);
        all.extend(starts.map(|start| start..past.min(start + width)));
    }
    all
}

/// A fold of words: its instruction, what each invocation folds, what combines
/// two and what leaves another unchanged.
type Fold = (&'static str, fn(u32) -> u32, fn(u32, u32) -> u32, u32);

/// What each invocation of `family` answers of `fold` made by those `takes`
/// chooses, the rest a nought: its subgroup's, the scan up to it and the scan
/// before it, one run after another.
fn folded_by(
    family: &Family,
    width: u32,
    (_, own, by, identity): Fold,
    takes: fn(u32) -> bool,
) -> Vec<u32> {
    let count = (family.invocations * family.groups) as usize;
    let mut answers = alloc::vec![0; 3 * count];
    for lanes in subgroups_of(family, width) {
        let taking: Vec<u32> = lanes.filter(|&at| takes(at)).collect();
        let mut so_far = identity;
        for &at in &taking {
            answers[2 * count + at as usize] = so_far;
            so_far = by(so_far, own(at));
            answers[count + at as usize] = so_far;
        }
        for &at in &taking {
            answers[at as usize] = so_far;
        }
    }
    answers
}

fn float(by: fn(f32, f32) -> f32, x: u32, y: u32) -> u32 {
    by(f32::from_bits(x), f32::from_bits(y)).to_bits()
}

const FOLDED: [Fold; 5] = [
    ("GroupNonUniformIMul", own_word, u32::wrapping_mul, 1),
    ("GroupNonUniformUMin", own_word, |x, y| x.min(y), u32::MAX),
    ("GroupNonUniformBitwiseXor", own_word, |x, y| x ^ y, 0),
    (
        "GroupNonUniformFMul",
        own_factor,
        |x, y| float(|x, y| x * y, x, y),
        0x3f80_0000,
    ),
    (
        "GroupNonUniformSMin",
        own_word,
        |x, y| x.cast_signed().min(y.cast_signed()).cast_unsigned(),
        i32::MAX.cast_unsigned(),
    ),
];

#[test]
fn a_fold_is_of_a_subgroup_s_own_invocations_in_their_order() {
    for width in WIDTHS {
        let device = grouping(width);
        for family in FAMILIES {
            for fold in FOLDED {
                let every = folded_by(family, width, fold, |_| true);
                let some = folded_by(family, width, fold, |at| own_word(at) & 4 != 0);
                assert_eq!(
                    left_by(&device, family.name, fold.0),
                    [every, some].concat(),
                    "{} of {}, {width} wide",
                    fold.0,
                    family.name
                );
            }
        }
    }
}

/// A subgroup's sum and product are each another in another order, so a device
/// folding them so is told.
#[test]
fn a_fold_made_in_another_order_is_told() {
    let add = |x, y| float(|x, y| x + y, x, y);
    let multiply = |x, y| float(|x, y| x * y, x, y);
    let of = |lanes: &[u32], own: fn(u32) -> u32, by: &dyn Fn(u32, u32) -> u32| {
        let values: Vec<u32> = lanes.iter().map(|&at| own(at)).collect();
        values.into_iter().reduce(by).expect("a lane")
    };
    let sixteen: Vec<u32> = (0..16).collect();
    let back: Vec<u32> = (0..16).rev().collect();
    // As a tree of halves takes them: each lane beside the one half the batch on.
    let halves: Vec<u32> = (0..8).flat_map(|at| [at, at + 8]).collect();
    for other in [back, halves] {
        assert_ne!(
            of(&sixteen, own_term, &add),
            of(&other, own_term, &add),
            "{other:?}"
        );
        assert_ne!(
            of(&sixteen, own_factor, &multiply),
            of(&other, own_factor, &multiply),
            "{other:?}"
        );
    }
    // Nor is any too small or large for a device to keep.
    let most: u32 = FAMILIES
        .iter()
        .map(|family| family.invocations * family.groups)
        .max()
        .expect("a family");
    for own in [own_term, own_factor] {
        assert!((0..most).all(|at| f32::from_bits(own(at)).is_normal()));
    }
}

/// A device is held to a reference as wide as it: one of another width leaves
/// other words in every family.
#[test]
fn a_device_is_held_to_subgroups_as_wide_as_its_own() {
    let [narrow, wide] = WIDTHS.map(|width| run(&grouping(width)).expect("the corpus runs"));
    assert_eq!(differences(&narrow, &narrow), []);
    let told: Vec<&str> = differences(&narrow, &wide)
        .iter()
        .map(|difference| match difference {
            crate::Difference::Corpus { family, .. } => *family,
            other => panic!("{other}"),
        })
        .collect();
    let named: Vec<&str> = FAMILIES.iter().map(|family| family.name).collect();
    assert_eq!(told, named);
    let mut info = grouping(16).info().clone();
    assert_eq!(crate::reference_width(&info), 16);
    info.capabilities
        .retain(|capability| !CAPABILITIES.contains(capability));
    assert_eq!(crate::reference_width(&info), DEFAULT_SUBGROUP_SIZE);
}

/// Which nought a float's fold is, a device may choose; every other word is
/// held whole.
#[test]
fn a_float_s_fold_alone_holds_either_nought() {
    for family in FAMILIES {
        for (_, output) in family.build().expect("built").outputs {
            let real = output.case.starts_with("GroupNonUniformF");
            let held = if real { Held::Ulps(0) } else { Held::Exact };
            assert_eq!(output.held, held, "{}", output.case);
        }
    }
}
