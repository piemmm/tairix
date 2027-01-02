use super::{fold, Comes, Known, SIGN};
use crate::compile::fixtures::{add, mov, temp, when};
use crate::compile::mach::{Loc, MInst, Op, Src};
use crate::qpu::{AddOp, Cond, MulOp, Pack, Push, Unpack};

/// Of an operand no word is known of and that negates nothing.
const ANY: Known = Known {
    word: None,
    negates: None,
};

fn is(single: f32) -> Known {
    Known {
        word: Some(single.to_bits()),
        ..ANY
    }
}

/// The negation of temporary `t`.
fn less(t: u32) -> Known {
    Known {
        negates: Some((temp(t), Unpack::None)),
        ..ANY
    }
}

fn mul(a: Src, b: Src) -> MInst {
    let out = Some(Loc::Temp(9));
    MInst::alu(Op::Mul(MulOp::FMul), out, Some(a), Some(b))
}

fn sum(a: Src, b: Src) -> MInst {
    add(AddOp::FAdd, 9, a, b)
}

fn difference(a: Src, b: Src) -> MInst {
    add(AddOp::FSub, 9, a, b)
}

const A: Src = Src::Loc(Loc::Temp(1));
const B: Src = Src::Loc(Loc::Temp(2));

#[test]
fn a_constant_that_changes_nothing_leaves_the_other_operand() {
    let copies = |k: usize| Comes::To(mov(9, [A, B][k]));
    for (inst, known, comes) in [
        (mul(A, B), [is(1.0), ANY], copies(1)),
        (mul(A, B), [ANY, is(1.0)], copies(0)),
        (sum(A, B), [is(-0.0), ANY], copies(1)),
        (sum(A, B), [ANY, is(0.0)], copies(0)),
        (difference(A, B), [ANY, is(0.0)], copies(0)),
        (difference(A, B), [is(0.0), ANY], Comes::Same),
        (mul(A, B), [ANY, is(0.0)], Comes::Word(0)),
        (mul(A, B), [is(-0.0), ANY], Comes::Word(0)),
        (mul(A, B), [ANY, is(2.0)], Comes::Same),
        (mul(A, B), [ANY, is(-1.0)], Comes::Same),
    ] {
        assert_eq!(fold(&inst, known, false), comes, "{inst:?} {known:?}");
    }
    let integers = [AddOp::Add, AddOp::Sub].map(|op| add(op, 9, A, B));
    for inst in integers {
        assert_eq!(fold(&inst, [ANY, is(0.0)], false), copies(0));
    }
    assert_eq!(fold(&integers[0], [is(0.0), ANY], false), copies(1));
    assert_eq!(fold(&integers[1], [is(0.0), ANY], false), Comes::Same);
}

/// The reciprocal of a constant is one, where that is a number an ALU keeps whole.
#[test]
fn the_reciprocal_of_a_constant_is_a_constant() {
    let recip = MInst::alu(Op::Add(AddOp::Recip), Some(Loc::Temp(9)), Some(A), None);
    for (of, made) in [(1.0, 1.0), (-4.0, -0.25), (3.0, 1.0 / 3.0)] {
        let word = Comes::Word(f32::to_bits(made));
        assert_eq!(fold(&recip, [is(of), ANY], false), word, "{of}");
    }
    for of in [0.0, -0.0, f32::INFINITY, f32::NAN, f32::MAX, 1e-40] {
        assert_eq!(fold(&recip, [is(of), ANY], false), Comes::Same, "{of}");
    }
    assert_eq!(fold(&recip, [ANY, ANY], false), Comes::Same);
}

/// A half is copied as the single it is read as.
#[test]
fn a_half_left_alone_is_moved_as_a_single() {
    let mut inst = mul(A, B);
    inst.unpack[0] = Unpack::H;
    let Comes::To(copy) = fold(&inst, [ANY, is(1.0)], false) else {
        panic!("a copy");
    };
    assert_eq!(copy.op, Op::Mul(MulOp::FMov));
    assert_eq!((copy.a, copy.unpack[0]), (Some(A), Unpack::H));
    assert_eq!(copy.b, None);
}

#[test]
fn what_is_done_to_constants_is_a_constant() {
    let word = |single: f32| Comes::Word(single.to_bits());
    for (inst, x, y, comes) in [
        (sum(A, B), 1.5, 2.25, word(3.75)),
        (difference(A, B), 1.5, 2.25, word(-0.75)),
        (mul(A, B), 1.5, 2.25, word(3.375)),
        (add(AddOp::FMin, 9, A, B), 1.5, 2.25, word(1.5)),
        (add(AddOp::FMax, 9, A, B), 1.5, 2.25, word(2.25)),
        // An ALU keeps no number so small, nor one past the greatest.
        (mul(A, B), 1e-30, 1e-10, Comes::Same),
        (mul(A, B), 1e30, 1e20, Comes::Same),
        (add(AddOp::FMin, 9, A, B), f32::NAN, 1.0, Comes::Same),
    ] {
        assert_eq!(fold(&inst, [is(x), is(y)], false), comes, "{x} {y}");
    }
    let negated = add(AddOp::Xor, 9, A, B);
    let sign = Known {
        word: Some(SIGN),
        ..ANY
    };
    assert_eq!(fold(&negated, [is(2.5), sign], false), word(-2.5));
}

/// A sum takes a negation as the difference, a product of two as of what they negate, and a
/// negation of one as what that was of.
#[test]
fn a_negation_is_taken_by_what_reads_it() {
    let sign = Known {
        word: Some(SIGN),
        ..ANY
    };
    for (inst, known, comes) in [
        (sum(A, B), [ANY, less(5)], difference(A, temp(5))),
        (sum(A, B), [less(5), ANY], difference(B, temp(5))),
        (sum(A, B), [less(5), less(6)], difference(A, temp(6))),
        (difference(A, B), [ANY, less(5)], sum(A, temp(5))),
        (mul(A, B), [less(5), less(6)], mul(temp(5), temp(6))),
        (add(AddOp::Xor, 9, A, B), [less(5), sign], mov(9, temp(5))),
    ] {
        assert_eq!(fold(&inst, known, false), Comes::To(comes), "{known:?}");
    }
    for inst in [mul(A, B), difference(A, B)] {
        assert_eq!(fold(&inst, [less(5), ANY], false), Comes::Same);
    }
}

/// Where its readers take a negation as readily, one is carried through to them.
#[test]
fn a_negation_is_carried_to_what_takes_it() {
    for (inst, known, comes) in [
        (mul(A, B), [less(5), ANY], mul(temp(5), B)),
        (mul(A, B), [ANY, less(5)], mul(A, temp(5))),
        (mul(A, B), [ANY, is(-1.0)], mov(9, A)),
        (mul(A, B), [is(-1.0), ANY], mov(9, B)),
        (sum(A, B), [less(5), less(6)], sum(temp(5), temp(6))),
        (difference(A, B), [less(5), ANY], sum(temp(5), B)),
    ] {
        assert_eq!(fold(&inst, known, true), Comes::Negated(comes), "{known:?}");
    }
}

/// What also pushes a flag, or is written as a half, is what it is; what writes only some
/// lanes writes them still.
#[test]
fn what_does_more_than_its_sum_is_left() {
    let known = [ANY, is(0.0)];
    let pushing = MInst {
        push: Push::Z,
        ..sum(A, B)
    };
    let packed = MInst {
        pack: Pack::L,
        ..sum(A, B)
    };
    for inst in [pushing, packed] {
        assert_eq!(fold(&inst, known, false), Comes::Same);
    }
    let some = when(Cond::IfA, sum(A, B));
    let copied = Comes::To(when(Cond::IfA, mov(9, A)));
    assert_eq!(fold(&some, known, false), copied);
}
