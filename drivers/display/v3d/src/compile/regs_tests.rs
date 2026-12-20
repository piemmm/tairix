use alloc::vec::Vec;

use super::{allocate, Failure, RangeMax};
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use crate::compile::select::{Selected, TempInfo};
use crate::program::Threads;
use crate::qpu::{AddOp, BranchCond, Cond, Magic, MsfIgnore, MulOp, Push, SmallImm};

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
        switches: false,
        exec,
        records: Vec::new(),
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
