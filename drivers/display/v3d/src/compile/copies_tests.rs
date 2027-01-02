use alloc::vec::Vec;

use super::forward;
use crate::compile::fixtures::{
    self, constant, given_single, gives, imm, known, lane, mov, mul, one, plain, pushing, temp,
    when,
};
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use crate::compile::select::{Kept, TempInfo};
use crate::program::Uniform;
use crate::qpu::{AddOp, BranchCond, Cond, Magic, MsfIgnore, MulOp, Pack, Push, Rotation, Unpack};

fn add(dst: u32, a: Src, b: Src) -> MInst {
    MInst::alu(Op::Add(AddOp::Add), Some(Loc::Temp(dst)), Some(a), Some(b))
}

/// `insts` with their copies forwarded, and what became of `temps`.
fn forwarded(insts: &[MInst], mut temps: Vec<TempInfo>) -> (Vec<MInst>, Vec<TempInfo>) {
    let mut blocks = one(insts.to_vec());
    forward(&mut blocks, &mut temps, None).expect("forwarded");
    (blocks.remove(0).insts, temps)
}

#[test]
fn a_read_of_a_copy_reads_what_was_copied_however_often() {
    let insts = [
        lane(0),
        mov(1, temp(0)),
        mov(2, temp(1)),
        mov(3, imm(5)),
        add(4, temp(2), temp(3)),
    ];
    let (left, _) = forwarded(&insts, plain(5));
    assert_eq!(left[2], mov(2, temp(0)));
    assert_eq!(left[4], add(4, temp(0), imm(5)));
}

/// A variable holds what it is given of a value or a constant until it is given
/// anything else, in part or whole, in its block and those only fallen into from it; a
/// copy of one that holds neither is read where it is.
#[test]
fn a_variable_is_read_as_what_it_was_last_given() {
    let insts = [
        lane(0),
        mov(1, temp(0)),
        mov(2, temp(1)),
        mov(1, imm(1)),
        add(3, temp(1), temp(2)),
        add(1, temp(1), temp(0)),
        mov(4, temp(1)),
        add(5, temp(1), temp(4)),
    ];
    let (left, _) = forwarded(&insts, plain(6));
    assert_eq!(left[2], mov(2, temp(0)), "what it held then");
    assert_eq!(left[4], add(3, imm(1), temp(0)), "and holds since");
    assert_eq!(left[5], add(1, imm(1), temp(0)));
    assert_eq!(left[6..], insts[6..], "what no copy gave it");
    let mut over = mov(1, temp(0));
    over.cond = Cond::IfA;
    let parted = [
        lane(0),
        mov(1, imm(1)),
        add(2, temp(1), temp(0)),
        over,
        add(3, temp(1), temp(0)),
    ];
    let (left, _) = forwarded(&parted, plain(4));
    assert_eq!(left[2], add(2, imm(1), temp(0)));
    assert_eq!(left[4], parted[4], "part of each");
    let block = |insts: &[MInst], exit| MBlock {
        insts: insts.to_vec(),
        exit: Some(exit),
    };
    let read = [mov(2, temp(1)), add(3, temp(1), temp(2))];
    for (fallen, first) in [
        (true, Exit::Next),
        (
            false,
            Exit::Branch {
                cond: BranchCond::AllA,
                ignore: MsfIgnore::Lane,
                target: 2,
                otherwise: None,
            },
        ),
    ] {
        let mut blocks = [
            block(&[lane(0), mov(1, imm(0))], first),
            block(&[mov(1, temp(0))], Exit::Next),
            block(&read, Exit::End),
        ];
        forward(&mut blocks, &mut plain(4), None).expect("forwarded");
        let known = [mov(2, temp(0)), add(3, temp(0), temp(0))];
        let kept = [read[0], read[1]];
        assert_eq!(blocks[2].insts, if fallen { known } else { kept });
    }
}

/// What the running lanes alone are given a variable holds for them, until which those are
/// may have changed; what other lanes are told apart by it holds for none.
#[test]
fn a_variable_given_running_lanes_is_read_as_that_while_they_run() {
    const EXEC: u32 = 5;
    let given = |src| when(Cond::IfA, mov(1, src));
    let insts = [
        lane(0),
        mov(EXEC, imm(0)),
        MInst::activity(EXEC),
        given(temp(0)),
        add(2, temp(1), imm(1)),
        given(imm(7)),
        add(3, temp(1), imm(1)),
        when(Cond::IfA, mov(EXEC, imm(2))),
        add(4, temp(1), imm(1)),
        pushing(AddOp::Xor, temp(0), imm(1), Push::Z),
        given(temp(0)),
        add(4, temp(1), imm(1)),
    ];
    let mut blocks = one(insts.to_vec());
    forward(&mut blocks, &mut plain(6), Some(EXEC)).expect("forwarded");
    let left = &blocks[0].insts;
    assert_eq!(left[2], insts[2], "the lanes are told by it");
    assert_eq!(left[4], add(2, temp(0), imm(1)));
    assert_eq!(left[6], add(3, temp(1), imm(1)), "two immediates in one");
    assert_eq!(left[7..], insts[7..]);
}

/// What two constants come to is a constant loaded, unless it is then written over in part:
/// that is no constant, whatever it starts as.
#[test]
fn a_constant_written_over_in_part_is_none() {
    let (three, seven) = (3.0f32.to_bits(), 7.5f32.to_bits());
    let product = 22.5f32.to_bits();
    let insts = [
        lane(0),
        constant(1, three),
        constant(2, seven),
        mul(3, temp(1), temp(2)),
    ];
    let temps = [
        TempInfo::default(),
        known(three),
        known(seven),
        TempInfo::default(),
    ];
    let (left, held) = forwarded(&insts, temps.to_vec());
    assert_eq!(left[3], constant(3, product));
    assert_eq!(held[3].remat, Some(Uniform::Constant(product)));
    let over = when(Cond::IfA, mov(3, temp(0)));
    let (left, held) = forwarded(&[&insts[..], &[over]].concat(), temps.to_vec());
    assert_eq!(left[3..], [insts[3], over]);
    assert_eq!(held[3].remat, None);
}

/// What a run of writes makes, none read among them, is one value: a choice
/// written over what it is chosen over, as its last write leaves it.
#[test]
fn what_a_run_of_writes_makes_is_one_value() {
    let mut over = mov(1, temp(0));
    over.cond = Cond::IfA;
    let insts = [
        lane(0),
        mov(1, imm(0)),
        over,
        mov(2, temp(1)),
        add(3, temp(1), temp(2)),
        mov(4, temp(0)),
        mov(4, imm(1)),
        add(5, temp(4), temp(4)),
    ];
    let (left, _) = forwarded(&insts, plain(6));
    assert_eq!(
        left[4],
        add(3, temp(1), temp(1)),
        "the choice, not what it is over"
    );
    assert_eq!(left[7], add(5, imm(1), imm(1)));
}

/// `op` of `a`, read as `unpack` says, and `b`.
fn unpacked(op: Op, dst: u32, a: (Src, Unpack), b: Option<Src>) -> MInst {
    MInst {
        unpack: [a.1, Unpack::None],
        ..MInst::alu(op, Some(Loc::Temp(dst)), Some(a.0), b)
    }
}

fn single(dst: u32, of: u32, half: Unpack) -> MInst {
    unpacked(Op::Mul(MulOp::FMov), dst, (temp(of), half), None)
}

/// An operation that takes a half reads the word holding it, whichever half it
/// is, through the copies between; one that takes none reads its single.
#[test]
fn a_half_is_read_by_the_operation_wanting_it() {
    let fadd = Op::Add(AddOp::FAdd);
    let insts = [
        lane(0),
        single(1, 0, Unpack::L),
        single(2, 0, Unpack::H),
        mov(3, temp(2)),
        unpacked(fadd, 4, (temp(1), Unpack::None), Some(temp(3))),
        add(5, temp(1), temp(3)),
    ];
    let (left, _) = forwarded(&insts, plain(6));
    assert_eq!(left[3], single(3, 0, Unpack::H));
    let mut both = insts[4];
    (both.a, both.b) = (Some(temp(0)), Some(temp(0)));
    both.unpack = [Unpack::L, Unpack::H];
    assert_eq!(left[4], both);
    assert_eq!(left[5], insts[5], "an integer's sum takes words");
}

/// A word a half was moved into alone is no more than that half.
#[test]
fn a_half_moved_into_a_word_of_its_own_is_read_where_it_lay() {
    let mut temps = plain(8);
    temps[1].remat = Some(Uniform::Constant(0xffff));
    temps[2].remat = Some(Uniform::Constant(16));
    let of = |op, dst, by| unpacked(Op::Add(op), dst, (temp(0), Unpack::None), Some(temp(by)));
    let insts = [
        lane(0),
        of(AddOp::And, 3, 1),
        of(AddOp::Shr, 4, 2),
        mov(5, temp(4)),
        single(6, 3, Unpack::L),
        single(7, 5, Unpack::L),
    ];
    let (left, _) = forwarded(&insts, temps.clone());
    assert_eq!(left[4], single(6, 0, Unpack::L));
    assert_eq!(left[5], single(7, 0, Unpack::H));
    // Another mask or shift moves no half.
    temps[1].remat = Some(Uniform::Constant(0xff));
    temps[2].remat = Some(Uniform::Constant(8));
    let (left, _) = forwarded(&insts, temps);
    assert_eq!(left[4], insts[4]);
    assert_eq!(left[5], single(7, 4, Unpack::L));
}

/// The greater of a value and itself has no encoding, and a flag is taken of a
/// word, not of a float.
#[test]
fn a_half_is_not_read_where_it_cannot_be() {
    let greater = Op::Add(AddOp::FMax);
    let mut test = mov(3, temp(1));
    test.push = Push::Z;
    let insts = [
        lane(0),
        single(1, 0, Unpack::L),
        unpacked(greater, 2, (temp(1), Unpack::None), Some(temp(1))),
        test,
    ];
    let (left, _) = forwarded(&insts, plain(4));
    let mut first = insts[2];
    (first.a, first.unpack[0]) = (Some(temp(0)), Unpack::L);
    assert_eq!(left[2], first, "one operand alone");
    assert_eq!(left[3], test);
}

/// A register is what it is where it is read: only temporaries and small
/// immediates are forwarded.
#[test]
fn a_register_s_copy_is_read_where_it_was_taken() {
    let insts = [mov(0, Src::Loc(Loc::Rf(2))), add(1, temp(0), temp(0))];
    let (left, _) = forwarded(&insts, plain(2));
    assert_eq!(left, insts);
}

/// An instruction names one small immediate, and reads it whole.
#[test]
fn an_immediate_goes_only_where_an_instruction_can_name_it() {
    let mut halved = add(5, temp(0), temp(1));
    halved.unpack[0] = Unpack::L;
    let insts = [
        mov(0, imm(1)),
        mov(1, imm(2)),
        add(2, temp(0), temp(1)),
        add(3, temp(0), temp(0)),
        add(4, imm(2), temp(1)),
        halved,
    ];
    let (left, _) = forwarded(&insts, plain(6));
    assert_eq!(left[2], add(2, imm(1), temp(1)), "the first alone");
    assert_eq!(left[3], add(3, imm(1), imm(1)));
    assert_eq!(left[4], add(4, imm(2), imm(2)));
    let mut kept = halved;
    kept.b = Some(imm(2));
    assert_eq!(left[5], kept, "an unpacked operand stays");
}

/// What the program's last instructions read is read there all the same once
/// it is what was copied.
#[test]
fn what_is_read_late_through_a_copy_is_read_late() {
    let mut temps = plain(3);
    temps[1].late = true;
    let store = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Magic(Magic::Tlb)),
        Some(temp(1)),
        None,
    );
    let (left, temps) = forwarded(&[lane(0), mov(1, temp(0)), store], temps);
    assert_eq!(left[2].a, Some(temp(0)));
    assert!(temps[0].late);
}

/// `t` moved three lanes up into `dst`.
fn turned(dst: u32, t: u32) -> MInst {
    let mut turned = mov(dst, temp(t));
    turned.sig = Sig::Rot(Rotation::up(3).expect("three lanes"));
    turned
}

/// What a rotation makes is not what it was made of, wherever that lives.
#[test]
fn a_rotation_is_no_copy() {
    let insts = [
        lane(0),
        turned(1, 0),
        mov(2, temp(1)),
        add(3, temp(2), temp(0)),
    ];
    let (left, _) = forwarded(&insts, plain(4));
    assert_eq!(left[2], mov(2, temp(1)));
    assert_eq!(left[3], add(3, temp(1), temp(0)));
}

/// A rotation reads what was put in an accumulator for it, and what lives in
/// one alone is read there and no later.
#[test]
fn what_crosses_the_lanes_is_read_where_it_was_put() {
    let turned = turned(2, 1);
    let insts = [
        lane(0),
        mov(1, temp(0)),
        turned,
        mov(3, temp(2)),
        mov(4, temp(1)),
        add(5, temp(3), temp(4)),
    ];
    let mut temps = plain(6);
    temps[1].kept = Kept::Rotated;
    let (left, _) = forwarded(&insts, temps);
    assert_eq!(left[2], turned, "not what the accumulator was filled from");
    assert_eq!(left[3], mov(3, temp(2)));
    assert_eq!(left[5], add(5, temp(2), temp(4)), "its copy, not itself");
}

/// Temporary 1 a single and 2 the single above it; 3 the first negated; and 4 that by the
/// second, which is the negation of the two's product.
fn negated() -> [MInst; 6] {
    [
        lane(0),
        fixtures::single(1, 0),
        add(7, temp(0), imm(1)),
        fixtures::single(2, 7),
        fixtures::add(AddOp::FSub, 3, imm(0), temp(1)),
        mul(4, temp(3), temp(2)),
    ]
}

/// Where in what [`negated`] makes the product lies.
const PRODUCT: usize = 5;

/// A product of a negation all of whose readers take it as readily is made of what was
/// negated, and they take its negation: a sum the difference, a difference the sum, and a
/// product, a copy or a sum of its own what reads them in turn.
#[test]
fn a_negation_goes_through_a_product_to_what_takes_it() {
    let sum = |dst, a, b| fixtures::add(AddOp::FAdd, dst, temp(a), temp(b));
    let less = |dst, a, b| fixtures::add(AddOp::FSub, dst, temp(a), temp(b));
    for (name, readers) in [
        ("a sum", [sum(5, 1, 4)].as_slice()),
        ("a difference", &[less(5, 1, 4)]),
        (
            "a product in a sum",
            &[mul(6, temp(4), temp(2)), sum(5, 6, 1)],
        ),
        ("a copy in a sum", &[mov(6, temp(4)), sum(5, 1, 6)]),
        ("twice it in a sum", &[sum(6, 4, 4), sum(5, 6, 1)]),
        ("its square", &[mul(6, temp(4), temp(4)), sum(5, 6, 1)]),
    ] {
        let mut insts = negated().to_vec();
        insts.extend(readers);
        insts.push(given_single(5));
        let (left, temps) = forwarded(&insts, plain(8));
        let made = left[PRODUCT];
        assert_eq!((made.a, made.b), (Some(temp(1)), Some(temp(2))), "{name}");
        assert_eq!(
            gives(&left, temps.len(), None),
            gives(&insts, 8, None),
            "{name}"
        );
        // What takes it reads the product, not the negation put beside it.
        let Some(Loc::Temp(whole)) = made.dst else {
            panic!("{name}: a temporary");
        };
        let reads = |inst: &&MInst| inst.reads().any(|loc| loc == Loc::Temp(whole));
        assert!(left.iter().filter(reads).count() > 1, "{name}");
    }
}

/// Where anything asks for the negation itself, or more than one value is written there, it
/// is made where it was.
#[test]
fn a_negation_something_asks_for_is_made() {
    let out = given_single(5);
    let sum = |a: Src, b: Src| fixtures::add(AddOp::FAdd, 5, a, b);
    let less = |a: Src, b: Src| fixtures::add(AddOp::FSub, 5, a, b);
    let half = |inst: MInst| MInst {
        unpack: [Unpack::L, Unpack::None],
        ..inst
    };
    let pushes = MInst {
        push: Push::N,
        ..sum(temp(4), temp(1))
    };
    let packs = MInst {
        pack: Pack::L,
        ..sum(temp(4), temp(1))
    };
    for (name, readers) in [
        ("given", [mov(5, temp(4))].as_slice()),
        ("less another", &[less(temp(4), temp(1))]),
        ("twice", &[sum(temp(4), temp(4))]),
        ("by another", &[mul(5, temp(4), temp(1))]),
        (
            "the greater",
            &[fixtures::add(AddOp::FMax, 5, temp(4), temp(1))],
        ),
        ("what pushes", &[pushes]),
        ("what packs", &[packs]),
        ("a half", &[half(sum(temp(4), temp(1)))]),
        (
            "the other way round",
            &[less(temp(1), temp(4)), less(temp(4), temp(1))],
        ),
        (
            "one way of two",
            &[sum(temp(1), temp(4)), when(Cond::IfA, mov(5, temp(4)))],
        ),
    ] {
        let mut insts = negated().to_vec();
        insts.extend(readers);
        insts.push(out);
        let (left, _) = forwarded(&insts, plain(8));
        assert_eq!(left[PRODUCT], negated()[PRODUCT], "{name}");
    }
    // Where it is written again, a lane at a time.
    let mut insts = negated().to_vec();
    insts.push(pushing(AddOp::Xor, temp(0), imm(1), Push::Z));
    insts.push(when(Cond::IfA, mul(4, temp(1), temp(1))));
    insts.extend([sum(temp(1), temp(4)), out]);
    let (left, temps) = forwarded(&insts, plain(8));
    assert_eq!(left[PRODUCT], negated()[PRODUCT]);
    assert_eq!(gives(&left, temps.len(), None), gives(&insts, 8, None));
}

/// What a loop's next round reads is made more often than it is written, so a sum that reads
/// it there takes no product's sign from it.
#[test]
fn a_negation_a_loop_brings_round_is_made() {
    let block = |insts: &[MInst], exit| MBlock {
        insts: insts.to_vec(),
        exit: Some(exit),
    };
    let sum = |dst, a, b| fixtures::add(AddOp::FAdd, dst, temp(a), temp(b));
    let mut first = negated().to_vec();
    first.push(mov(6, temp(1)));
    // 5 is read a round before it is made, and only sums read either.
    let round = [sum(6, 1, 5), sum(5, 4, 4)];
    let mut blocks = [block(&first, Exit::Next), block(&round, Exit::End)];
    forward(&mut blocks, &mut plain(8), None).expect("forwarded");
    assert_eq!(blocks[0].insts[PRODUCT], negated()[PRODUCT]);
}

/// A constant is one whole word: a half of it is not it, nor is a half of a negation the
/// negation of one.
#[test]
fn a_half_of_what_is_known_is_not_it() {
    let one = 1.0f32.to_bits();
    let mut temps = plain(8);
    temps[3] = known(one);
    let half = |mut inst: MInst| {
        inst.unpack[1] = Unpack::L;
        inst
    };
    let by = half(mul(4, temp(1), temp(3)));
    let insts = [lane(0), fixtures::single(1, 0), constant(3, one), by];
    let (left, _) = forwarded(&insts, temps);
    assert_eq!(left[3], by);

    let sum = half(fixtures::add(AddOp::FAdd, 5, temp(2), temp(3)));
    let mut insts = negated().to_vec();
    insts.push(sum);
    let (left, _) = forwarded(&insts, plain(8));
    assert_eq!(left[PRODUCT + 1], sum);
}
