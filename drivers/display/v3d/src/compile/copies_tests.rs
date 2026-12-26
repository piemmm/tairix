use alloc::vec;
use alloc::vec::Vec;

use super::forward;
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use crate::compile::select::{Kept, TempInfo};
use crate::program::Uniform;
use crate::qpu::{AddOp, Cond, Magic, MulOp, Push, Rotation, SmallImm, Unpack};

fn temp(t: u32) -> Src {
    Src::Loc(Loc::Temp(t))
}

fn imm(value: i32) -> Src {
    Src::Imm(SmallImm::of_value(value.cast_unsigned()).expect("a small immediate"))
}

fn mov(dst: u32, src: Src) -> MInst {
    MInst::alu(Op::Mul(MulOp::Mov), Some(Loc::Temp(dst)), Some(src), None)
}

fn add(dst: u32, a: Src, b: Src) -> MInst {
    MInst::alu(Op::Add(AddOp::Add), Some(Loc::Temp(dst)), Some(a), Some(b))
}

fn lane(dst: u32) -> MInst {
    MInst::alu(Op::Add(AddOp::Eidx), Some(Loc::Temp(dst)), None, None)
}

/// `insts` with their copies forwarded, and what became of `temps`.
fn forwarded(insts: &[MInst], mut temps: Vec<TempInfo>) -> (Vec<MInst>, Vec<TempInfo>) {
    let mut blocks = vec![MBlock {
        insts: insts.to_vec(),
        exit: Some(Exit::End),
    }];
    forward(&mut blocks, &mut temps).expect("forwarded");
    (blocks.remove(0).insts, temps)
}

fn plain(count: usize) -> Vec<TempInfo> {
    vec![TempInfo::default(); count]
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

/// A temporary written again once it has been read, or in another block, holds
/// no one value: neither it nor a copy of it is read as another's.
#[test]
fn what_is_written_after_it_is_read_or_elsewhere_is_read_where_it_is() {
    let insts = [
        lane(0),
        mov(1, temp(0)),
        mov(2, temp(1)),
        mov(1, imm(1)),
        add(3, temp(1), temp(2)),
    ];
    let (left, _) = forwarded(&insts, plain(4));
    assert_eq!(left[2], mov(2, temp(1)), "what it held then");
    assert_eq!(left[4], insts[4]);
    let block = |insts: &[MInst], exit| MBlock {
        insts: insts.to_vec(),
        exit: Some(exit),
    };
    let mut blocks = [
        block(&[lane(0), mov(1, imm(0))], Exit::Next),
        block(&[mov(1, temp(0))], Exit::Next),
        block(&[mov(2, temp(1)), add(3, temp(1), temp(2))], Exit::End),
    ];
    let before = blocks.clone();
    forward(&mut blocks, &mut plain(4)).expect("forwarded");
    for (after, before) in blocks.iter().zip(&before) {
        assert_eq!(after.insts, before.insts);
    }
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
