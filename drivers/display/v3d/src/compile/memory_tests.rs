use alloc::vec;

use super::{Load, Pending, Reads};
use crate::compile::mach::{Loc, MInst, Op, Src};
use crate::qpu::{AddOp, MulOp};

/// `dst = op a`, of temporaries.
fn of(dst: u32, a: u32) -> MInst {
    MInst::alu(
        Op::Add(AddOp::Neg),
        Some(Loc::Temp(dst)),
        Some(Src::Loc(Loc::Temp(a))),
        None,
    )
}

#[test]
fn an_instruction_reaches_a_queued_load_s_word_by_reading_or_writing_it() {
    let bringing = |dst, halves| Pending {
        loads: vec![Load {
            dst,
            reads: Reads::All,
            halves,
        }],
        ops: 1,
        writes: false,
    };
    let queued = bringing(5, None);
    assert!(queued.reached_by(&of(7, 5)), "read");
    assert!(queued.reached_by(&of(5, 7)), "written");
    let kept = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Temp(7)),
        Some(Src::Loc(Loc::Temp(6))),
        Some(Src::Loc(Loc::Temp(5))),
    );
    assert!(queued.reached_by(&kept), "read as the second operand");
    assert!(!queued.reached_by(&of(7, 6)), "neither");
    assert!(!Pending::default().reached_by(&of(7, 5)), "nothing queued");
    // What parts a word in two brings either half.
    let parted = bringing(4, Some([5, 6]));
    for half in [5, 6] {
        assert!(parted.reached_by(&of(7, half)), "{half} read");
        assert!(parted.reached_by(&of(half, 7)), "{half} written");
    }
    assert!(!parted.reached_by(&of(7, 8)), "neither half");
}
