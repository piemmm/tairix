use alloc::vec;
use alloc::vec::Vec;

use super::round_in_place;
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Src};
use crate::compile::select::{TempInfo, Value};
use crate::qpu::{AddOp, Cond, MulOp, Pack, Push, SmallImm, Unpack};

fn temp(t: u32) -> Src {
    Src::Loc(Loc::Temp(t))
}

fn imm(value: u32) -> Src {
    Src::Imm(SmallImm::of_value(value).expect("a small immediate"))
}

fn alu(op: Op, dst: u32, a: Src, b: Option<Src>) -> MInst {
    MInst::alu(op, Some(Loc::Temp(dst)), Some(a), b)
}

/// `op` of the halves in the low halves of temporaries 0 and 1, into 2.
fn of_halves(op: Op) -> MInst {
    MInst {
        unpack: [Unpack::L; 2],
        ..alu(op, 2, temp(0), Some(temp(1)))
    }
}

/// The word of temporary `t` rounded to a half, into `dst`.
fn rounded(dst: u32, t: u32) -> MInst {
    alu(Op::Add(AddOp::VfPack), dst, temp(t), Some(imm(0)))
}

/// `insts`, given temporaries 0 to 7, of which those of `halves` hold a half
/// each, once their halves are rounded in place.
fn after(insts: &[MInst], halves: &[usize]) -> Vec<MInst> {
    let mut temps = vec![TempInfo::default(); 8];
    for &t in halves {
        temps[t].holds = Value::Half;
    }
    let mut blocks = vec![MBlock {
        insts: insts.to_vec(),
        exit: Some(Exit::End),
    }];
    round_in_place(&mut blocks, &temps).expect("rounded");
    blocks.remove(0).insts
}

fn mov(dst: u32, src: Src) -> MInst {
    alu(Op::Mul(MulOp::Mov), dst, src, None)
}

/// Its result written as a half over an operand it alone reads, which starts
/// the word and is read from there.
#[test]
fn a_half_s_operation_rounds_its_own_result_over_the_operand_it_ends() {
    for op in [
        Op::Add(AddOp::FAdd),
        Op::Add(AddOp::FSub),
        Op::Mul(MulOp::FMul),
    ] {
        let insts = [of_halves(op), rounded(3, 2)];
        let over = |k: u32| {
            let mut half = of_halves(op);
            half.dst = Some(Loc::Temp(3));
            half.pack = Pack::L;
            *(if k == 0 { &mut half.a } else { &mut half.b }) = Some(temp(3));
            vec![mov(3, temp(k)), half]
        };
        assert_eq!(after(&insts, &[0, 1]), over(0), "{op:?}");
        assert_eq!(after(&insts, &[1]), over(1), "the one known clear above");
        // One read again after keeps its register.
        let read = [insts[0], insts[1], mov(4, temp(0))];
        assert_eq!(after(&read, &[0, 1])[..2], over(1)[..]);
    }
}

/// With nothing to write over, a sum is written over nought, which takes the
/// other ALU; a product is rounded apart, as that does.
#[test]
fn a_result_over_nothing_is_rounded_where_the_other_alu_is_free() {
    let insts = [of_halves(Op::Add(AddOp::FAdd)), rounded(3, 2)];
    let mut half = insts[0];
    half.dst = Some(Loc::Temp(3));
    half.pack = Pack::L;
    assert_eq!(after(&insts, &[]), [mov(3, imm(0)), half]);
    let insts = [of_halves(Op::Mul(MulOp::FMul)), rounded(3, 2)];
    assert_eq!(after(&insts, &[]), insts);
}

/// What could round to another half, or whose single is read too, stays as it
/// is: an operation of singles, a result read twice, written under a condition
/// or with a flag, a half of another block, and the word of two halves.
#[test]
fn what_is_not_the_same_half_or_is_read_whole_is_left() {
    let sum = of_halves(Op::Add(AddOp::FAdd));
    let single = MInst {
        unpack: [Unpack::L, Unpack::None],
        ..sum
    };
    let flagged = MInst {
        push: Push::Z,
        ..sum
    };
    let apart = MInst {
        cond: Cond::IfA,
        ..sum
    };
    let pair = alu(Op::Add(AddOp::VfPack), 3, temp(2), Some(temp(1)));
    for insts in [
        vec![single, rounded(3, 2)],
        vec![flagged, rounded(3, 2)],
        vec![apart, rounded(3, 2)],
        vec![sum, rounded(3, 2), mov(4, temp(2))],
        vec![sum, sum, rounded(3, 2)],
        vec![sum, pair],
    ] {
        assert_eq!(after(&insts, &[0, 1]), insts);
    }
    let mut blocks = vec![
        MBlock {
            insts: vec![sum],
            exit: Some(Exit::Next),
        },
        MBlock {
            insts: vec![rounded(3, 2)],
            exit: Some(Exit::End),
        },
    ];
    round_in_place(&mut blocks, &[TempInfo::default(); 8]).expect("rounded");
    assert_eq!(blocks[0].insts, [sum]);
    assert_eq!(blocks[1].insts, [rounded(3, 2)]);
}

/// A constant that is a half is one of its operands, and a rounding to a whole
/// number is exact whatever it rounds.
#[test]
fn a_constant_half_and_a_whole_number_round_once() {
    let one = imm(1.0f32.to_bits());
    let add = MInst {
        unpack: [Unpack::L, Unpack::None],
        ..alu(Op::Add(AddOp::FAdd), 2, temp(0), Some(one))
    };
    let made = after(&[add, rounded(3, 2)], &[0]);
    assert_eq!(made[1].pack, Pack::L);
    assert_eq!((made[1].a, made[1].b), (Some(temp(3)), Some(one)));
    let floor = alu(Op::Add(AddOp::FFloor), 2, temp(0), None);
    let made = after(&[floor, rounded(3, 2)], &[]);
    assert_eq!((made[0], made[1].pack), (mov(3, imm(0)), Pack::L));
    // The word of the least subnormal single is no half.
    let odd = MInst {
        unpack: [Unpack::L, Unpack::None],
        ..alu(Op::Add(AddOp::FAdd), 2, temp(0), Some(imm(1)))
    };
    let insts = [odd, rounded(3, 2)];
    assert_eq!(after(&insts, &[0]), insts);
}
