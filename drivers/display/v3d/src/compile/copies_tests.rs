use alloc::vec;
use alloc::vec::Vec;

use super::forward;
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Src};
use crate::compile::select::TempInfo;
use crate::qpu::{AddOp, Cond, Magic, MulOp, SmallImm, Unpack};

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

/// A temporary lanes write apart, or that two instructions write, holds no
/// one value: neither it nor a copy of it is read as another's.
#[test]
fn what_is_written_apart_or_twice_is_read_where_it_is() {
    let mut half = mov(1, temp(0));
    half.cond = Cond::IfA;
    let insts = [
        lane(0),
        mov(1, imm(0)),
        half,
        mov(2, temp(1)),
        add(3, temp(1), temp(2)),
        mov(4, temp(0)),
        mov(4, imm(1)),
        add(5, temp(4), temp(4)),
    ];
    let (left, _) = forwarded(&insts, plain(6));
    assert_eq!(left, insts);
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
