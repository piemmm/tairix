use alloc::vec::Vec;

use super::{
    allocate, intervals, merged, spillable, Failure, RangeMax, Reserved, Shape, Spilled, SwitchLost,
};
use tairix_spirv::Interpolation;

use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src, ROW};
use crate::compile::select::{Kept, Selected, TempInfo};
use crate::program::{Threads, Uniform, ENTRY_REGISTERS};
use crate::qpu::{
    AddOp, BranchCond, Cond, Magic, MsfIgnore, MulOp, Pack, Push, Rotation, SmallImm, Unpack,
};

/// More values live at once than two threads' registers hold.
const PRESSURE: u32 = 90;

/// The values two threads hold while no thread switch has been placed: the
/// register file and five accumulators.
const HELD: u32 = 64 + 5;

fn temp(t: u32) -> Loc {
    Loc::Temp(t)
}

fn read(t: u32) -> Src {
    Src::Loc(Loc::Temp(t))
}

fn imm(value: i32) -> Src {
    Src::Imm(SmallImm::of_value(value.cast_unsigned()).expect("a small immediate"))
}

/// Temporaries below `count` defined each from the last.
fn defined(count: u32) -> Vec<MInst> {
    let mut insts = Vec::new();
    insts.push(MInst::alu(Op::Add(AddOp::Eidx), Some(temp(0)), None, None));
    for t in 1..count {
        insts.push(MInst::alu(
            Op::Add(AddOp::Add),
            Some(temp(t)),
            Some(read(t - 1)),
            Some(imm(1)),
        ));
    }
    insts
}

/// Every temporary below `count` read once more into temporary `count`,
/// `last` read last of all: the interval reaching furthest, so the first
/// spilled where it may be.
fn read_back(insts: &mut Vec<MInst>, count: u32, last: u32) {
    insts.push(MInst::alu(
        Op::Add(AddOp::Add),
        Some(temp(count)),
        Some(read(0)),
        Some(imm(0)),
    ));
    for t in (1..count).filter(|&t| t != last).chain([last]) {
        insts.push(MInst::alu(
            Op::Add(AddOp::Xor),
            Some(temp(count)),
            Some(read(count)),
            Some(read(t)),
        ));
    }
}

/// `blocks` over temporaries up to `count`, `exec` the execute register.
fn selected(blocks: Vec<MBlock>, count: u32, exec: Option<u32>) -> Selected {
    Selected {
        blocks,
        temps: (0..=count).map(|_| TempInfo::default()).collect(),
        scratch_slots: 0,
        scratch: None,
        switches: false,
        exec,
        records: Vec::new(),
        quads: false,
        access_writes: 0,
    }
}

/// The program's one block of `insts`.
fn one(insts: Vec<MInst>) -> Vec<MBlock> {
    alloc::vec![MBlock {
        insts,
        exit: Some(Exit::End),
    }]
}

/// `blocks` allocated with spilling at two threads: every instruction, in
/// the blocks' order.
fn spilled(blocks: Vec<MBlock>, count: u32, exec: Option<u32>) -> Vec<MInst> {
    let allocated = allocate(selected(blocks, count, exec), Threads::Two, true)
        .unwrap_or_else(|failure| panic!("{failure:?}"));
    allocated
        .blocks
        .into_iter()
        .flat_map(|block| block.insts)
        .collect()
}

/// `insts` over temporaries up to `count`, allocated with spilling at two
/// threads: the one block's instructions.
fn allocated(insts: Vec<MInst>, count: u32) -> Vec<MInst> {
    spilled(one(insts), count, None)
}

/// Flag A pushed from `t`'s being zero.
fn test_of(t: u32) -> MInst {
    let mut test = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Magic(Magic::Nop)),
        Some(read(t)),
        None,
    );
    test.push = Push::Z;
    test
}

/// A write to `t` that flag A predicates: a read of the flag.
fn predicated(t: u32) -> MInst {
    let mut write = MInst::alu(Op::Mul(MulOp::Mov), Some(temp(t)), Some(imm(0)), None);
    write.cond = Cond::IfA;
    write
}

/// Every temporary below `count` read again into temporary `count` by writes
/// flag A predicates, as a block running predicated reads them.
fn read_back_predicated(insts: &mut Vec<MInst>, count: u32) {
    insts.push(MInst::alu(
        Op::Add(AddOp::Add),
        Some(temp(count)),
        Some(read(0)),
        Some(imm(0)),
    ));
    for t in 1..count {
        let mut xor = MInst::alu(
            Op::Add(AddOp::Xor),
            Some(temp(count)),
            Some(read(count)),
            Some(read(t)),
        );
        xor.cond = Cond::IfA;
        insts.push(xor);
    }
}

/// `count` values defined after the execute register, temporary `count + 1`.
fn defined_under(count: u32) -> Vec<MInst> {
    let mut insts = alloc::vec![MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(temp(count + 1)),
        Some(imm(0)),
        None,
    )];
    insts.extend(defined(count));
    insts
}

/// That flag A, wherever `code` reads it, was pushed since the last thread
/// switch, and every push is the first's: the activity's, pushed again.
fn holds_activity(code: &[MInst]) {
    let first = code
        .iter()
        .find(|inst| inst.writes_flags())
        .expect("a push");
    let mut pushed = false;
    for inst in code {
        assert!(
            !inst.reads_flags() || pushed,
            "a flag read with no push since a thread switch:\n{code:#?}"
        );
        if inst.writes_flags() {
            assert_eq!(inst, first, "a push not of the activity");
            pushed = true;
        }
        if inst.sig == Sig::Thrsw {
            pushed = false;
        }
    }
    assert!(
        code.iter().any(|inst| inst.sig == Sig::Thrsw),
        "nothing was spilled"
    );
}

#[test]
fn no_spill_code_parts_a_flag_from_the_write_it_predicates() {
    let victim = PRESSURE - 1;
    let mut insts = defined(PRESSURE);
    insts.push(test_of(1));
    // A predicated write is a read of what it keeps: its fill would land
    // between the test and the write, and the fill's thread switch loses the
    // flag.
    insts.push(predicated(victim));
    read_back(&mut insts, PRESSURE, victim);
    let code = allocated(insts, PRESSURE);
    let pushed = code
        .iter()
        .position(|inst| inst.push == Push::Z)
        .expect("the test");
    let used = code
        .iter()
        .position(|inst| inst.cond == Cond::IfA)
        .expect("the write");
    assert!(
        !code[pushed..used].iter().any(|inst| inst.sig == Sig::Thrsw),
        "a thread switch between the flag's test and its use"
    );
    assert!(
        code.iter().any(|inst| inst.sig == Sig::Thrsw),
        "something else was spilled"
    );
}

#[test]
fn no_spill_store_parts_a_flag_from_its_reader() {
    let victim = PRESSURE;
    let mut insts = defined(PRESSURE);
    insts.push(test_of(1));
    // Defined while the flag waits for its reader: a store after it would
    // land between them.
    insts.push(MInst::alu(
        Op::Add(AddOp::Add),
        Some(temp(victim)),
        Some(read(2)),
        Some(imm(1)),
    ));
    insts.push(predicated(3));
    read_back(&mut insts, PRESSURE + 1, victim);
    let code = allocated(insts, PRESSURE + 1);
    let pushed = code
        .iter()
        .position(|inst| inst.push == Push::Z)
        .expect("the test");
    let used = code
        .iter()
        .position(|inst| inst.cond == Cond::IfA)
        .expect("the reader");
    assert!(
        !code[pushed..used].iter().any(|inst| inst.sig == Sig::Thrsw),
        "a thread switch between the flag's test and its reader"
    );
}

#[test]
fn no_spill_code_parts_a_multop_from_its_umul24() {
    let victim = PRESSURE - 1;
    let mut insts = defined(PRESSURE);
    // The product of the victim and another: the umul24 reads the victim
    // again, so its fill would land after the multop set rtop.
    insts.push(MInst::alu(
        Op::Mul(MulOp::MultOp),
        Some(Loc::Magic(Magic::Nop)),
        Some(read(victim)),
        Some(read(1)),
    ));
    insts.push(MInst::alu(
        Op::Mul(MulOp::UMul24),
        Some(temp(2)),
        Some(read(victim)),
        Some(read(1)),
    ));
    read_back(&mut insts, PRESSURE, victim);
    let code = allocated(insts, PRESSURE);
    // The spills' base, placed first, takes a product of its own.
    let set = code
        .iter()
        .rposition(|inst| inst.op == Op::Mul(MulOp::MultOp))
        .expect("the multop");
    let read = set
        + code[set..]
            .iter()
            .position(|inst| inst.op == Op::Mul(MulOp::UMul24))
            .expect("the umul24");
    assert!(
        !code[set..read].iter().any(|inst| inst.sig == Sig::Thrsw),
        "a thread switch between the multop and its umul24"
    );
}

#[test]
fn a_value_defined_in_a_tmu_window_is_stored_past_the_window() {
    // One value more than the registers hold, the last defined inside a
    // window: the first spilled, in the round that places the spills' base.
    let victim = HELD;
    let mut insts = defined(HELD);
    insts.push(MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Magic(Magic::Tmud)),
        Some(imm(7)),
        None,
    ));
    insts.push(MInst::alu(
        Op::Add(AddOp::Add),
        Some(Loc::Magic(Magic::Tmua)),
        Some(read(1)),
        Some(read(2)),
    ));
    insts.push(MInst::alu(
        Op::Add(AddOp::Add),
        Some(temp(victim)),
        Some(read(HELD - 1)),
        Some(imm(1)),
    ));
    for _ in 0..12 {
        insts.push(MInst::alu(
            Op::Add(AddOp::Add),
            Some(temp(3)),
            Some(read(3)),
            Some(imm(1)),
        ));
    }
    insts.push(MInst::alu(
        Op::Add(AddOp::TmuWt),
        Some(Loc::Magic(Magic::Nop)),
        None,
        None,
    ));
    read_back(&mut insts, HELD + 1, victim);
    let code = allocated(insts, HELD + 1);
    let opened = code
        .iter()
        .position(|inst| inst.dst == Some(Loc::Magic(Magic::Tmud)) && inst.a == Some(imm(7)))
        .expect("the window's store");
    let closed = opened
        + code[opened..]
            .iter()
            .position(|inst| inst.op == Op::Add(AddOp::TmuWt))
            .expect("the window's wait");
    assert!(
        !code[opened..closed]
            .iter()
            .any(|inst| inst.sig == Sig::Thrsw),
        "spill code inside the window:\n{:#?}",
        &code[opened..=closed]
    );
    assert!(
        code[closed..].iter().any(|inst| inst.sig == Sig::Thrsw),
        "the victim was spilled after the window"
    );
}

/// Whether `code` switches threads between any write of flag A or rtop and
/// what reads it next.
fn parts_a_pair(code: &[MInst]) -> bool {
    let reads = |inst: &MInst| inst.reads_flags() || inst.reads_rtop();
    let mut held = false;
    let mut lost = false;
    for inst in code {
        held &= !inst.switches();
        lost |= reads(inst) && !held;
        held |= inst.writes_flags() || inst.sets_rtop();
    }
    lost
}

/// Values that nothing but a product's second instruction, or a write a flag
/// predicates, reads again are more than the registers hold: each is loaded
/// before the first instruction of the two, and nothing comes between them.
#[test]
fn a_value_read_beside_a_flag_or_rtop_is_loaded_before_either_is_written() {
    let product = |t: u32| {
        let with = |op, dst| MInst::alu(Op::Mul(op), Some(dst), Some(read(t)), Some(imm(3)));
        [
            with(MulOp::MultOp, Loc::Magic(Magic::Nop)),
            with(MulOp::UMul24, temp(PRESSURE + 1)),
        ]
    };
    let chosen = |t: u32| {
        let mut chosen = add(PRESSURE + 1, read(t), imm(0));
        chosen.cond = Cond::IfA;
        [test_of(0), chosen]
    };
    for pair in [&product as &dyn Fn(u32) -> [MInst; 2], &chosen] {
        let mut insts = defined(PRESSURE);
        insts.push(add(PRESSURE + 1, read(0), imm(0)));
        insts.push(add(PRESSURE, read(0), imm(0)));
        for t in 1..PRESSURE {
            insts.extend(pair(t));
            insts.push(add(PRESSURE, read(PRESSURE), read(PRESSURE + 1)));
        }
        insts.push(stored(PRESSURE));
        let code = allocated(insts, PRESSURE + 1);
        assert!(code.iter().any(MInst::switches), "nothing was spilled");
        assert!(!parts_a_pair(&code), "{code:#?}");
    }
}

/// A value read or written between a write of flag A and what reads it is
/// spilled once nothing else may be; one the write alone reads, or that is
/// written after, as soon as any.
#[test]
fn a_value_used_while_a_flag_is_held_is_spilled_last() {
    let mut chosen = add(4, read(1), imm(0));
    chosen.cond = Cond::IfA;
    let blocks = one(alloc::vec![
        lane(0),
        lane(1),
        lane(2),
        lane(4),
        test_of(0),
        add(3, read(2), imm(0)),
        chosen,
        add(5, read(3), read(4)),
        stored(5),
    ]);
    let temps = [TempInfo::default(); 6];
    let lost = SwitchLost::of(&blocks, None).expect("followed");
    let shape = Shape::of(&blocks, &temps, &lost).expect("a shape");
    let when = spillable(&blocks, &shape, &lost, temps.len()).expect("ranked");
    let (soon, late) = (Spilled::Freely, Spilled::Last);
    assert_eq!(when, [soon, late, late, late, late, soon]);
}

/// `insts`, one value more than the registers hold once `second` completes
/// what `mov` starts of the last: the first spilled, and what lies about
/// `second` once it was.
fn about_a_word_completed(first: &[MInst], second: MInst) -> [MInst; 3] {
    let victim = HELD;
    let mut insts = defined(HELD);
    insts.extend(first);
    insts.push(MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(temp(victim)),
        Some(read(2)),
        None,
    ));
    insts.push(second);
    read_back(&mut insts, HELD + 1, victim);
    let code = allocated(insts, HELD + 1);
    let at = code
        .iter()
        .position(MInst::writes_partly)
        .expect("what completes it");
    [code[at - 1], code[at], code[at + 1]]
}

/// A word written whole and in part straight after is one value: a half
/// rounded over another, stored once and never read again between, and one a
/// flag chooses, which no spill code may part from the flag.
#[test]
fn a_word_completed_straight_after_is_spilled_as_one() {
    let victim = HELD;
    let rounded = MInst {
        pack: Pack::L,
        unpack: [Unpack::L; 2],
        ..MInst::alu(
            Op::Add(AddOp::FAdd),
            Some(temp(victim)),
            Some(read(victim)),
            Some(read(3)),
        )
    };
    let flag = [test_of(1)];
    for (first, second) in [(&[][..], rounded), (&flag, predicated(victim))] {
        let [started, completed, stored] = about_a_word_completed(first, second);
        assert_eq!(
            (started.op, started.dst),
            (Op::Mul(MulOp::Mov), completed.dst),
            "{second:?}"
        );
        assert_eq!(
            (stored.dst, stored.a),
            (Some(Loc::Magic(Magic::Tmud)), completed.dst.map(Src::Loc)),
            "{second:?}"
        );
    }
}

#[test]
fn four_threads_with_nothing_they_may_spill_leave_two_threads_to_try() {
    // More values than four threads hold, each read while a test's flag waits
    // for its reader: none may be spilled, and two threads hold them all.
    let count = 50;
    let mut insts = defined(count);
    insts.push(test_of(1));
    read_back(&mut insts, count, count - 1);
    insts.push(predicated(count));
    let fresh = || selected(one(insts.clone()), count, None);
    assert_eq!(
        allocate(fresh(), Threads::Four, false).err(),
        Some(Failure::Exhausted)
    );
    assert!(allocate(fresh(), Threads::Two, true).is_ok());
}

#[test]
fn spill_code_where_flag_a_holds_each_lane_s_activity_pushes_it_again() {
    // More values than two threads hold, each read by a write each lane's
    // activity predicates: every thread switch the spill code makes is
    // followed by the activity pushed again from the execute register.
    let exec = PRESSURE + 1;
    let mut insts = defined_under(PRESSURE);
    insts.push(MInst::activity(exec));
    read_back_predicated(&mut insts, PRESSURE);
    holds_activity(&spilled(one(insts), exec, Some(exec)));
}

#[test]
fn no_activity_is_pushed_again_once_the_execute_register_changes() {
    // Written after its push, the execute register no longer makes what flag
    // A holds: nothing read under the flag may be spilled.
    let exec = PRESSURE + 1;
    let mut insts = defined_under(PRESSURE);
    insts.push(MInst::activity(exec));
    insts.push(MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(temp(exec)),
        Some(imm(1)),
        None,
    ));
    read_back_predicated(&mut insts, PRESSURE);
    let selected = selected(one(insts), exec, Some(exec));
    assert_eq!(
        allocate(selected, Threads::Two, true).err(),
        Some(Failure::Exhausted)
    );
}

#[test]
fn a_block_entered_holding_each_lane_s_activity_spills_under_it() {
    // A divergent block's skip: the activity pushed before the branch, the
    // body after it reading the flag with no push of its own.
    let exec = PRESSURE + 1;
    let mut entry = defined_under(PRESSURE);
    entry.push(MInst::activity(exec));
    let mut body = Vec::new();
    read_back_predicated(&mut body, PRESSURE);
    let blocks = alloc::vec![
        MBlock {
            insts: entry,
            exit: Some(Exit::Branch {
                cond: BranchCond::AllNa,
                ignore: MsfIgnore::Lane,
                target: 2,
                otherwise: None,
            }),
        },
        MBlock {
            insts: body,
            exit: Some(Exit::Next),
        },
        MBlock {
            insts: Vec::new(),
            exit: Some(Exit::End),
        },
    ];
    holds_activity(&spilled(blocks, exec, Some(exec)));
}

#[test]
fn a_block_one_way_into_which_holds_another_flag_spills_nothing_under_it() {
    // Entered from a test's branch and from a push of the activity: flag A
    // holds the activity on one way in alone, so no push of it may restore it.
    let exec = PRESSURE + 1;
    let mut entry = defined_under(PRESSURE);
    entry.push(test_of(1));
    let mut body = Vec::new();
    read_back_predicated(&mut body, PRESSURE);
    let blocks = alloc::vec![
        MBlock {
            insts: entry,
            exit: Some(Exit::Branch {
                cond: BranchCond::AnyA,
                ignore: MsfIgnore::Lane,
                target: 2,
                otherwise: None,
            }),
        },
        MBlock {
            insts: alloc::vec![MInst::activity(exec)],
            exit: Some(Exit::Next),
        },
        MBlock {
            insts: body,
            exit: Some(Exit::End),
        },
    ];
    assert_eq!(
        allocate(selected(blocks, exec, Some(exec)), Threads::Two, true).err(),
        Some(Failure::Exhausted)
    );
}

#[test]
fn a_flag_read_two_blocks_on_keeps_spill_code_from_between() {
    // A test, then a value defined after it and read last of all: the
    // furthest reaching once the registers are full, its store's thread
    // switch would land where the flag waits for a reader two blocks on, past
    // one that touches no flag. The values read after the reader are spilled
    // instead.
    let late = PRESSURE + 1;
    let mut first = defined(PRESSURE);
    first.push(test_of(1));
    first.push(MInst::alu(
        Op::Add(AddOp::Add),
        Some(temp(late)),
        Some(read(2)),
        Some(imm(1)),
    ));
    let between = alloc::vec![MInst::alu(
        Op::Add(AddOp::Add),
        Some(temp(PRESSURE)),
        Some(read(0)),
        Some(imm(0)),
    )];
    let mut last = alloc::vec![predicated(PRESSURE)];
    read_back(&mut last, PRESSURE, PRESSURE - 1);
    last.push(MInst::alu(
        Op::Add(AddOp::Xor),
        Some(temp(PRESSURE)),
        Some(read(PRESSURE)),
        Some(read(late)),
    ));
    let blocks = alloc::vec![
        MBlock {
            insts: first,
            exit: Some(Exit::Next),
        },
        MBlock {
            insts: between,
            exit: Some(Exit::Next),
        },
        MBlock {
            insts: last,
            exit: Some(Exit::End),
        },
    ];
    let code = spilled(blocks, late, None);
    let pushed = code
        .iter()
        .position(|inst| inst.push == Push::Z)
        .expect("the test");
    let read = code
        .iter()
        .position(|inst| inst.cond == Cond::IfA)
        .expect("the reader");
    assert!(
        !code[pushed..read].iter().any(|inst| inst.sig == Sig::Thrsw),
        "a thread switch between the test and its reader two blocks on"
    );
    assert!(
        code.iter().any(|inst| inst.sig == Sig::Thrsw),
        "nothing was spilled"
    );
}

#[test]
fn a_range_maximum_is_every_run_s_greatest() {
    // Every run of every list up to a few powers of two long, against a scan.
    for len in 0..40u32 {
        let values: Vec<u32> = (0..len).map(|k| (k * 37 + 11) % 23).collect();
        let max = RangeMax::of(values.clone()).expect("built");
        for lo in 0..=values.len() {
            for hi in 0..=values.len() {
                let want = values.get(lo..hi).and_then(|run| run.iter().copied().max());
                assert_eq!(max.max(lo, hi), want, "{len} values, from {lo} to {hi}");
            }
        }
    }
}

/// `insts` over `temps`, allocated at four threads: the one block's
/// instructions.
fn placed(insts: Vec<MInst>, temps: Vec<TempInfo>) -> Vec<MInst> {
    let selected = Selected {
        temps,
        ..selected(one(insts), 0, None)
    };
    let mut allocated =
        allocate(selected, Threads::Four, false).unwrap_or_else(|failure| panic!("{failure:?}"));
    allocated.blocks.remove(0).insts
}

fn lane(t: u32) -> MInst {
    MInst::alu(Op::Add(AddOp::Eidx), Some(temp(t)), None, None)
}

fn add(dst: u32, a: Src, b: Src) -> MInst {
    MInst::alu(Op::Add(AddOp::Add), Some(temp(dst)), Some(a), Some(b))
}

/// `value` stored through the TMU: what keeps it live until here.
fn stored(value: u32) -> MInst {
    MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Magic(Magic::Tlb)),
        Some(read(value)),
        None,
    )
}

/// An operand read for the last time leaves its register to the result, so a
/// chain takes one.
#[test]
fn a_result_takes_the_register_its_operand_leaves() {
    let mut insts = defined(12);
    insts.push(stored(11));
    let temps = alloc::vec![TempInfo::default(); 12];
    let left = placed(insts, temps);
    for inst in &left[..12] {
        assert_eq!(inst.dst, Some(Loc::Acc(0)));
    }
}

/// A copy of a value read nowhere past it is that value: nothing moves.
#[test]
fn a_copy_of_a_value_that_ends_there_is_no_move() {
    let copy = |dst, src| MInst::alu(Op::Mul(MulOp::Mov), Some(temp(dst)), Some(read(src)), None);
    let moves = |insts| {
        let temps = alloc::vec![TempInfo::default(); 5];
        placed(insts, temps)
            .iter()
            .filter(|inst| {
                inst.op == Op::Mul(MulOp::Mov) && !matches!(inst.dst, Some(Loc::Magic(_)))
            })
            .count()
    };
    // Among others live beside it, so chance would not place it alike.
    let over = alloc::vec![
        lane(0),
        lane(1),
        lane(2),
        copy(3, 1),
        add(4, read(3), read(0)),
        add(4, read(4), read(2)),
        stored(4),
    ];
    assert_eq!(moves(over), 0);
    let kept = alloc::vec![
        lane(0),
        lane(1),
        lane(2),
        copy(3, 1),
        add(3, read(3), read(0)),
        add(4, read(1), read(2)),
        stored(3),
        stored(4),
    ];
    assert_eq!(moves(kept), 1, "one still read is moved from");
}

/// `r5` holds a VPM row from its load to its store, so a uniform live across
/// them lies elsewhere.
#[test]
fn a_uniform_live_across_a_row_lies_out_of_its_way() {
    let uniform = Uniform::Push(0);
    let mut temps = alloc::vec![TempInfo::default(); 3];
    temps[0].remat = Some(uniform);
    let load = MInst::signal(Sig::LdUnif(uniform), Some(temp(0)));
    let row = MInst::signal(Sig::LdUnif(Uniform::Constant(16)), Some(ROW));
    let store = MInst::alu(
        Op::Add(AddOp::StVpmV),
        None,
        Some(Src::Loc(ROW)),
        Some(read(1)),
    );
    let across = placed(
        alloc::vec![
            lane(1),
            load,
            row,
            store,
            add(2, read(0), read(1)),
            stored(2),
        ],
        temps.clone(),
    );
    assert_ne!(across[1].dst, Some(ROW));
    assert_eq!(across[2].dst, Some(ROW));
    let before = placed(
        alloc::vec![
            lane(1),
            load,
            add(2, read(0), read(1)),
            row,
            store,
            stored(2),
        ],
        temps,
    );
    assert_eq!(before[1].dst, Some(ROW), "one over before it takes it");
}

/// What a varying's load leaves in the accumulators is its own: a value live
/// across one lies in the register file, and what the program's last
/// instructions read past the registers the next thread is started with.
#[test]
fn a_value_live_across_a_varying_or_read_last_lies_where_it_is_kept() {
    let vary = |t| MInst {
        a: Some(Src::Loc(Loc::Rf(0))),
        ..MInst::signal(Sig::Vary(Interpolation::Smooth), Some(temp(t)))
    };
    let mut temps = alloc::vec![TempInfo::default(); 4];
    temps[1].kept = Kept::File;
    temps[1].late = true;
    temps[2].kept = Kept::File;
    let last = MInst::signal(Sig::LastThrsw, None);
    let left = placed(
        alloc::vec![
            lane(0),
            vary(1),
            vary(2),
            add(3, read(0), read(2)),
            last,
            stored(1),
            stored(3),
        ],
        temps,
    );
    let rf = |inst: &MInst| match inst.dst {
        Some(Loc::Rf(at)) => at,
        other => panic!("{other:?}"),
    };
    let _ = rf(&left[0]);
    assert!(rf(&left[1]) >= ENTRY_REGISTERS);
}

/// What stands in for a spilled value lies where the value had to: an SFU's
/// result, which goes to scratch from the register file alone, and what the
/// program's last instructions read, past the registers the next thread is
/// started with.
#[test]
fn what_stands_in_for_a_spilled_value_lies_where_it_had_to() {
    let mut insts = defined(PRESSURE);
    insts[1] = MInst::alu(Op::Add(AddOp::Exp), Some(temp(1)), Some(read(0)), None);
    read_back(&mut insts, PRESSURE, 2);
    insts.push(MInst::signal(Sig::LastThrsw, None));
    insts.extend([stored(PRESSURE), stored(1)]);
    let mut selected = selected(one(insts), PRESSURE, None);
    selected.temps[1].kept = Kept::File;
    selected.temps[1].late = true;
    let left = allocate(selected, Threads::Two, true)
        .unwrap_or_else(|failure| panic!("{failure:?}"))
        .blocks
        .remove(0)
        .insts;
    let wrote = left.iter().find(|inst| inst.op == Op::Add(AddOp::Exp));
    let wrote = wrote.and_then(|inst| inst.dst).expect("computed");
    assert!(matches!(wrote, Loc::Rf(_)), "{wrote:?}");
    let last = left.last().and_then(|inst| inst.a.or(inst.b));
    let kept = Some(Src::Loc(wrote)) == last;
    assert!(!kept, "spilled between");
    assert!(
        matches!(last, Some(Src::Loc(Loc::Rf(at))) if at >= ENTRY_REGISTERS),
        "{last:?}"
    );
}

/// `t` moved a lane up into `dst`.
fn turned(dst: u32, t: u32) -> MInst {
    let mut inst = MInst::alu(Op::Mul(MulOp::Mov), Some(temp(dst)), Some(read(t)), None);
    inst.sig = Sig::Rot(Rotation::up(1).expect("a lane"));
    inst
}

/// What crosses the lanes lives in accumulators, `r5` where it is spread and
/// another where it is rotated, whatever else is live; a row of the VPM has
/// `r5` between one spread and the next.
#[test]
fn what_crosses_the_lanes_is_given_its_accumulators_first() {
    let row = MInst::signal(Sig::LdUnif(Uniform::Constant(16)), Some(ROW));
    let store = |value| {
        MInst::alu(
            Op::Add(AddOp::StVpmV),
            None,
            Some(Src::Loc(ROW)),
            Some(read(value)),
        )
    };
    let copy = |dst, src| MInst::alu(Op::Mul(MulOp::Mov), Some(temp(dst)), Some(read(src)), None);
    // Five short values first, which would have every accumulator.
    let insts = alloc::vec![
        lane(0),
        lane(1),
        lane(2),
        lane(3),
        lane(4),
        copy(5, 0),
        turned(6, 5),
        copy(7, 6),
        copy(8, 7),
        row,
        store(8),
        copy(9, 1),
        turned(10, 9),
        add(11, read(2), read(10)),
        add(12, read(4), read(8)),
        row,
        store(11),
        add(13, read(12), read(3)),
        stored(13),
    ];
    let mut temps = alloc::vec![TempInfo::default(); 14];
    for (t, kept) in [
        (5, Kept::Rotated),
        (7, Kept::Replicated),
        (9, Kept::Rotated),
        (10, Kept::Replicated),
    ] {
        (temps[t].kept, temps[t].no_spill) = (kept, true);
    }
    let left = placed(insts, temps);
    let rotations: Vec<&MInst> = left.iter().filter(|inst| inst.rotates()).collect();
    assert_eq!(rotations.len(), 2);
    for inst in &rotations {
        assert!(matches!(inst.a, Some(Src::Loc(Loc::Acc(0..5)))), "{inst:?}");
    }
    let spread = Some(Loc::Magic(Magic::R5rep));
    assert_eq!(rotations[1].dst, spread);
    assert_eq!(left.iter().filter(|inst| inst.dst == spread).count(), 2);
    let r5 = Src::Loc(Loc::Acc(5));
    let readers = left
        .iter()
        .filter(|inst| inst.reads().any(|loc| Src::Loc(loc) == r5));
    assert_eq!(readers.count(), 4, "each spread's, and each row's");
}

/// Each accumulator's runs are in order and apart, whichever of the rows and
/// the values spoken for comes first.
#[test]
fn what_is_spoken_for_is_in_order_and_apart() {
    let copy = |dst, src| MInst::alu(Op::Mul(MulOp::Mov), Some(temp(dst)), Some(read(src)), None);
    let row = MInst::signal(Sig::LdUnif(Uniform::Constant(16)), Some(ROW));
    let store = MInst::alu(
        Op::Add(AddOp::StVpmV),
        None,
        Some(Src::Loc(ROW)),
        Some(read(0)),
    );
    let mut insts = alloc::vec![lane(0)];
    let mut temps = alloc::vec![TempInfo::default(); 9];
    for k in 0..4 {
        temps[1 + 2 * k as usize].kept = Kept::Replicated;
        insts.extend([copy(1 + 2 * k, 0), copy(2 + 2 * k, 1 + 2 * k)]);
        insts.extend([row, store]);
    }
    let blocks = one(insts);
    let lost = SwitchLost::of(&blocks, None).expect("followed");
    let shape = Shape::of(&blocks, &temps, &lost).expect("a shape");
    let live = intervals(&blocks, &shape, temps.len()).expect("intervals");
    let reserved = Reserved::of(&shape.rows, &live, &temps).expect("spoken for");
    let runs = &reserved.runs[5];
    assert_eq!(runs.len(), 8);
    assert!(runs.is_sorted_by(|a, b| a.1 <= b.0), "{runs:?}");
    assert!(reserved.runs[..5].iter().all(Vec::is_empty));
    assert_eq!(
        merged(alloc::vec![(4, 6), (0, 1), (6, 9), (2, 3)]),
        [(0, 1), (2, 3), (4, 9)]
    );
}
