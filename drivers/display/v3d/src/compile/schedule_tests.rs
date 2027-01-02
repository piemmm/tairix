use alloc::vec::Vec;

use tairix_spirv::Interpolation;

use super::{emit, encode, ends, interpolated, lay_out, schedule_run, switches, Word};
use crate::compile::fixtures::imm;
use crate::compile::graph::Places;
use crate::compile::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use crate::program::Uniform;
use crate::qpu::{
    AddOp, Alu, BranchCond, Cond, Dest, Instruction, Magic, MsfIgnore, MulOp, Push, Rotation,
    Signals,
};

fn rf(r: u8) -> Loc {
    Loc::Rf(r)
}

/// `run` in words.
fn scheduled(run: &[MInst]) -> Vec<Word> {
    let mut places = Places::new(&[]).expect("the places");
    schedule_run(run, &mut places).expect("scheduled")
}

/// The word each of `run`'s instructions was placed in.
fn placed(run: &[MInst], words: &[Word]) -> Vec<usize> {
    run.iter()
        .map(|inst| {
            words
                .iter()
                .position(|word| {
                    word.insts
                        .iter()
                        .any(|w| w.dst == inst.dst && w.a == inst.a && w.b == inst.b)
                })
                .expect("placed")
        })
        .collect()
}

#[test]
fn an_sfu_result_lands_before_anything_reads_or_overwrites_its_register() {
    // A result no one reads, its register reused at once: written one
    // instruction on, the SFU's late write would land over it.
    let sfu = MInst::alu(
        Op::Add(AddOp::Recip),
        Some(rf(3)),
        Some(Src::Loc(rf(1))),
        None,
    );
    let over = MInst::alu(
        Op::Add(AddOp::Add),
        Some(rf(3)),
        Some(Src::Loc(rf(2))),
        Some(imm(1)),
    );
    let read = MInst::alu(
        Op::Add(AddOp::Add),
        Some(rf(4)),
        Some(Src::Loc(rf(3))),
        Some(imm(2)),
    );
    for run in [[sfu, over], [sfu, read]] {
        let words = scheduled(&run);
        let at = placed(&run, &words);
        assert!(at[1] >= at[0] + 2, "{:?} placed at {at:?}", run[1].op);
    }
    // An ordinary write is read or overwritten one instruction on.
    let plain = MInst::alu(
        Op::Add(AddOp::Add),
        Some(rf(3)),
        Some(Src::Loc(rf(1))),
        Some(imm(3)),
    );
    for run in [[plain, over], [plain, read]] {
        let words = scheduled(&run);
        let at = placed(&run, &words);
        assert_eq!(at[1], at[0] + 1, "{:?} placed at {at:?}", run[1].op);
    }
}

/// What a flag of the lanes' coverage chooses is chosen before that is narrowed, however late
/// it comes to: some of the lanes the flag tells of are given nothing after.
#[test]
fn a_narrowing_waits_for_what_the_flag_before_it_chooses() {
    let nowhere = Some(Loc::Magic(Magic::Nop));
    let mut told = MInst::alu(Op::Add(AddOp::Msf), nowhere, None, None);
    told.push = Push::Z;
    let from = Some(Src::Loc(rf(3)));
    let mut chosen = MInst::alu(Op::Mul(MulOp::Mov), Some(rf(5)), from, None);
    chosen.cond = Cond::IfNa;
    let narrowed = MInst::alu(Op::Add(AddOp::SetMsf), nowhere, Some(imm(0)), None);
    let run = [told, sfu_of(3), chosen, narrowed];
    let at = placed(&run, &scheduled(&run));
    assert!(at[3] >= at[2], "{at:?}");
}

#[test]
fn a_read_shares_a_word_with_the_write_after_it_but_never_the_one_before() {
    // Operands are read before the instruction writes, so an overwrite may
    // join its reader; a read may never join the write it reads. Each pair
    // encodes as one word, so the dependence alone decides.
    let read = MInst::alu(
        Op::Add(AddOp::Add),
        Some(rf(4)),
        Some(Src::Loc(Loc::Acc(2))),
        Some(imm(2)),
    );
    let overwrite = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Acc(2)),
        Some(Src::Loc(Loc::Acc(1))),
        None,
    );
    let words = scheduled(&[read, overwrite]);
    assert_eq!(words.len(), 1, "the overwrite joins its reader");
    let write = MInst::alu(
        Op::Add(AddOp::Add),
        Some(Loc::Acc(2)),
        Some(Src::Loc(Loc::Acc(1))),
        Some(imm(1)),
    );
    let reader = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(rf(6)),
        Some(Src::Loc(Loc::Acc(2))),
        None,
    );
    let words = scheduled(&[write, reader]);
    assert_eq!(words.len(), 2, "a read waits for the write before it");
    // Unrelated, the same two share a word.
    let apart = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(rf(6)),
        Some(Src::Loc(Loc::Acc(3))),
        None,
    );
    let words = scheduled(&[write, apart]);
    assert_eq!(words.len(), 1, "independent instructions pair");
}

/// The QPU instructions `blocks` are laid as.
fn laid(blocks: &[MBlock]) -> Vec<Instruction> {
    let (laid, starts) = lay_out(blocks, true).expect("laid out");
    let mut stream = emit(&laid, &starts).expect("emitted");
    encode(&stream.code, &mut stream.uniforms, &stream.block_uniforms)
        .expect("encoded")
        .into_iter()
        .map(|word| Instruction::decode(word).expect("an instruction"))
        .collect()
}

fn block(insts: &[MInst], exit: Exit) -> MBlock {
    MBlock {
        insts: insts.to_vec(),
        exit: Some(exit),
    }
}

fn is_branch(instruction: &Instruction) -> bool {
    matches!(instruction, Instruction::Branch(_))
}

fn is_nothing(instruction: &Instruction) -> bool {
    let Instruction::Alu(alu) = instruction else {
        return false;
    };
    alu.add.op == AddOp::Nop && alu.mul.op == MulOp::Nop && alu.signals == Signals::NONE
}

/// Register `r` set from an accumulator and `value` by the add ALU alone, so
/// no other such shares its word.
fn past(r: u8, value: i32) -> MInst {
    MInst::alu(
        Op::Add(AddOp::Xor),
        Some(rf(r)),
        Some(Src::Loc(Loc::Acc(1))),
        Some(imm(value)),
    )
}

/// Flag A pushed from an accumulator.
fn tested() -> MInst {
    let mut test = MInst::alu(
        Op::Add(AddOp::Or),
        Some(Loc::Magic(Magic::Nop)),
        Some(Src::Loc(Loc::Acc(2))),
        Some(Src::Loc(Loc::Acc(2))),
    );
    test.push = Push::Z;
    test
}

fn sfu_of(r: u8) -> MInst {
    MInst::alu(
        Op::Add(AddOp::Recip),
        Some(rf(r)),
        Some(Src::Loc(rf(9))),
        None,
    )
}

fn deciding(ignore: MsfIgnore) -> Exit {
    Exit::Branch {
        cond: BranchCond::AnyA,
        ignore,
        target: 1,
        otherwise: None,
    }
}

/// Where the first branch of a block of `insts` deciding by `ignore`'s vote is
/// laid, and what follows it in its delay slots.
fn branched(insts: &[MInst], ignore: MsfIgnore) -> (usize, Vec<Instruction>) {
    let code = laid(&[
        block(insts, deciding(ignore)),
        block(&[past(7, 1)], Exit::End),
    ]);
    let at = code.iter().position(is_branch).expect("a branch");
    (at, code[at + 1..at + 4].to_vec())
}

#[test]
fn a_branch_s_delay_slots_hold_the_words_before_it() {
    let words = [tested(), past(4, 1), past(5, 2), past(6, 3), past(8, 4)];
    let (at, slots) = branched(&words, MsfIgnore::None);
    assert_eq!(at, 2, "three words ride it");
    assert!(!slots.iter().any(is_nothing));
    // The branch reads the stream itself, so what reads it before stays so.
    let mut load = MInst::signal(Sig::LdUnif(Uniform::Push(0)), Some(rf(5)));
    load.dst = Some(rf(4));
    let waits = |r: u8, value| {
        let mut waits = past(r, value);
        waits.a = Some(Src::Loc(rf(r - 1)));
        waits
    };
    let run = [tested(), past(4, 1), load, waits(5, 2), waits(6, 3)];
    let (at, slots) = branched(&run, MsfIgnore::None);
    let loads = |word: &Instruction| matches!(word, Instruction::Alu(alu) if alu.signals.contains(Signals::LDUNIFRF));
    assert!(!slots.iter().any(loads), "{slots:?}");
    assert_eq!(slots.iter().filter(|word| is_nothing(word)).count(), 1);
    assert_eq!(at, 3);
    // What decides it comes before it.
    let mut last = tested();
    last.a = Some(Src::Loc(rf(4)));
    last.b = last.a;
    let (at, slots) = branched(&[past(4, 1), last], MsfIgnore::None);
    assert_eq!(at, 2);
    assert!(slots.iter().all(is_nothing));
}

/// An SFU's result lands an instruction on, before the first instruction past
/// a branch or a block's end, or of a thread's.
#[test]
fn an_sfu_s_result_lands_before_the_next_block_begins() {
    let words = [tested(), past(4, 1), past(5, 2), sfu_of(6)];
    let mut last = words;
    // Made to wait for the word before it.
    last[3].a = Some(Src::Loc(rf(5)));
    let (at, slots) = branched(&last, MsfIgnore::None);
    assert_eq!(at, 2);
    assert!(is_nothing(&slots[2]), "{slots:?}");
    let falling = laid(&[
        block(&[sfu_of(6)], Exit::Next),
        block(&[past(7, 1)], Exit::End),
    ]);
    assert!(is_nothing(&falling[1]));
    assert!(!is_nothing(&falling[2]));
    let code = laid(&[block(&[sfu_of(6)], Exit::End)]);
    let switches = |word: &Instruction| matches!(word, Instruction::Alu(alu) if alu.signals.contains(Signals::THRSW));
    assert_eq!(code.iter().position(switches), Some(2), "{code:?}");
    assert_eq!(code.len(), 5);
}

/// No branch voting over the lanes' coverage is made straight after it was
/// narrowed.
#[test]
fn a_voting_branch_keeps_a_word_from_a_narrowing() {
    let narrowed = MInst::alu(
        Op::Add(AddOp::SetMsf),
        Some(Loc::Magic(Magic::Nop)),
        Some(Src::Loc(rf(9))),
        None,
    );
    let words = [tested(), narrowed, past(4, 1), past(5, 2), past(6, 3)];
    let narrows = |instruction: &Instruction| matches!(instruction, Instruction::Alu(alu) if alu.add.op == AddOp::SetMsf);
    for (ignore, apart) in [
        (MsfIgnore::Lane, 2),
        (MsfIgnore::Quad, 2),
        (MsfIgnore::None, 1),
    ] {
        let code = laid(&[
            block(&words, deciding(ignore)),
            block(&[past(7, 1)], Exit::End),
        ]);
        let at = code.iter().position(is_branch).expect("a branch");
        let from = code.iter().position(narrows).expect("a narrowing");
        assert_eq!(at - from, apart, "{ignore:?}");
    }
}

/// Each component is loaded a word after the one before, scaled in the next
/// and added to its constant in the one after, as it lands there.
#[test]
fn varyings_are_interpolated_a_word_apiece() {
    let vary = |how, r, w: Option<u8>| MInst {
        a: w.map(|w| Src::Loc(rf(w))),
        ..MInst::signal(Sig::Vary(how), Some(rf(r)))
    };
    let run = [
        vary(Interpolation::Smooth, 10, Some(0)),
        vary(Interpolation::NoPerspective, 11, None),
        vary(Interpolation::Flat, 12, None),
        vary(Interpolation::Smooth, 13, Some(1)),
    ];
    let words = interpolated(&run).expect("interpolated");
    assert_eq!(words.len(), run.len() + 2);
    for (k, inst) in run.iter().enumerate() {
        let loads = words[k].insts.iter().any(|step| step.sig == Sig::LdVary);
        assert!(loads, "component {k} loaded");
        let sum = words[k + 2]
            .insts
            .iter()
            .find(|step| step.dst == inst.dst)
            .expect("summed two words on");
        assert_eq!(sum.b, Some(Src::Loc(Loc::Acc(5))), "with its constant");
    }
    let scales = |k: usize| {
        words[k]
            .insts
            .iter()
            .find(|step| matches!(step.op, Op::Mul(_)))
    };
    assert_eq!(scales(1).expect("scaled").a, Some(Src::Loc(Loc::Acc(0))));
    assert_eq!(scales(1).expect("scaled").b, Some(Src::Loc(rf(0))));
    assert_eq!(scales(4).expect("scaled").b, Some(Src::Loc(rf(1))));
}

fn word(insts: &[MInst]) -> Word {
    let mut word = Word::default();
    for &inst in insts {
        assert!(word.take(inst), "{inst:?} fits");
    }
    word
}

/// The tile buffer written from an accumulator.
fn tile(k: u8) -> MInst {
    MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Magic(Magic::Tlb)),
        Some(Src::Loc(Loc::Acc(k))),
        None,
    )
}

/// The three instructions ending a thread run as its successor is started:
/// they write no register, nor does an SFU's result of the one before land among
/// them, and they read none it is given, start nothing and wait for nothing.
#[test]
fn a_thread_ends_among_words_its_successor_does_not_meet() {
    let nothing = Word::default();
    let ending = |words: [Word; 3]| ends(None, &words);
    assert!(ending([
        word(&[tile(1)]),
        word(&[tile(2)]),
        nothing.clone()
    ]));
    let high = {
        let mut high = tile(1);
        high.a = Some(Src::Loc(rf(3)));
        high
    };
    assert!(ending([word(&[high]), nothing.clone(), nothing.clone()]));
    let load = MInst::signal(Sig::LdUnif(Uniform::Push(0)), Some(Loc::Acc(0)));
    assert!(ending([word(&[load]), nothing.clone(), nothing.clone()]));
    let wait = |op| MInst::alu(Op::Add(op), Some(Loc::Magic(Magic::Nop)), None, None);
    let entered = {
        let mut entered = tile(1);
        entered.a = Some(Src::Loc(rf(2)));
        entered
    };
    let texel = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Magic(Magic::Tmua)),
        Some(Src::Loc(Loc::Acc(1))),
        None,
    );
    let slope = MInst::signal(Sig::LdVary, Some(Loc::Acc(0)));
    for (slot, barred) in [
        (0, past(9, 1)),
        (1, past(9, 1)),
        (2, entered),
        (1, load),
        (2, load),
        (0, wait(AddOp::VpmWt)),
        (2, wait(AddOp::TmuWt)),
        (0, slope),
        (1, texel),
        (1, sfu_of(9)),
    ] {
        let mut words = [nothing.clone(), nothing.clone(), nothing.clone()];
        words[slot] = word(&[barred]);
        assert!(!ending(words), "{barred:?} in slot {slot}");
    }
    // A wait for the TMU's writes is over before the last.
    assert!(ending([
        nothing.clone(),
        word(&[wait(AddOp::TmuWt)]),
        nothing.clone()
    ]));
    let empty = [nothing.clone(), nothing.clone(), nothing];
    assert!(ends(Some(&word(&[past(9, 1)])), &empty));
    assert!(!ends(Some(&word(&[sfu_of(9)])), &empty));
}

/// A thread switch is raised beside what encodes with it, and nothing lands
/// in the thread switched to.
#[test]
fn a_switch_is_raised_where_nothing_lands_past_it() {
    let nothing = Word::default();
    let slope = MInst::signal(Sig::LdVary, Some(Loc::Acc(0)));
    // A small immediate and a thread switch encode in no one instruction.
    assert!(!switches(&[
        word(&[past(9, 1)]),
        nothing.clone(),
        nothing.clone()
    ]));
    assert!(switches(&[
        word(&[tile(1)]),
        word(&[past(9, 1)]),
        nothing.clone()
    ]));
    for landing in [slope, sfu_of(9)] {
        assert!(!switches(&[
            nothing.clone(),
            word(&[landing]),
            nothing.clone()
        ]));
        assert!(!switches(&[
            nothing.clone(),
            nothing.clone(),
            word(&[landing])
        ]));
    }
}

/// A lookup's coordinates join its configuration words, and two moves of a
/// word share it across the ALUs.
#[test]
fn a_lookup_and_a_move_pair_where_they_may() {
    let configure = |k| MInst::signal(Sig::WrTmuc(Uniform::Push(k)), None);
    let give = |magic, k| {
        MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Magic(magic)),
            Some(Src::Loc(Loc::Acc(k))),
            None,
        )
    };
    let run = [
        configure(0),
        configure(1),
        configure(2),
        give(Magic::Tmut, 1),
        give(Magic::Tmub, 2),
        give(Magic::Tmus, 0),
    ];
    let words = scheduled(&run);
    let configures = |word: &Word| word.insts.iter().any(|w| matches!(w.sig, Sig::WrTmuc(_)));
    let which: Vec<bool> = words.iter().map(configures).collect();
    assert_eq!(which, [true, true, true, false, false]);
    // The last configuration word takes the first coordinate; the write that
    // issues the lookup follows every other.
    assert_eq!(placed(&run[3..], &words), [2, 3, 4]);
    let moves = [
        MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(rf(4)),
            Some(Src::Loc(Loc::Acc(1))),
            None,
        ),
        MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(rf(5)),
            Some(Src::Loc(Loc::Acc(2))),
            None,
        ),
    ];
    let words = scheduled(&moves);
    assert_eq!(words.len(), 1, "one on each ALU");
}

/// Accumulator `k` moved up `lanes` lanes into `to`.
fn rotated(to: Loc, k: u8, lanes: u8) -> MInst {
    let mut inst = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(to),
        Some(Src::Loc(Loc::Acc(k))),
        None,
    );
    inst.sig = Sig::Rot(Rotation::up(lanes).expect("so many lanes"));
    inst
}

/// What a word wrote, however it did, is rotated by the one after next: some
/// lanes of it are still as they were to the next.
#[test]
fn a_rotation_waits_until_every_lane_of_what_it_reads_is_written() {
    let summed = MInst::alu(
        Op::Add(AddOp::Add),
        Some(Loc::Acc(0)),
        Some(Src::Loc(rf(7))),
        Some(imm(1)),
    );
    let product = MInst::alu(
        Op::Mul(MulOp::FMul),
        Some(Loc::Acc(0)),
        Some(Src::Loc(rf(7))),
        Some(Src::Loc(rf(8))),
    );
    let moved = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Acc(0)),
        Some(Src::Loc(rf(7))),
        None,
    );
    let loaded = MInst::signal(Sig::LdUnif(Uniform::Push(0)), Some(Loc::Acc(0)));
    let lone = MInst {
        dst: Some(rf(9)),
        ..summed
    };
    for wrote in [summed, product, moved, loaded] {
        let run = [wrote, rotated(Loc::Acc(1), 0, 3)];
        let words = scheduled(&run);
        assert_eq!(placed(&run, &words), [0, 2], "{wrote:?}");
        // What reads it as it is waits for nothing more.
        let mut plain = run;
        plain[1].sig = Sig::None;
        let words = scheduled(&plain);
        assert_eq!(placed(&plain, &words), [0, 1], "{wrote:?}");
    }
    // What wrote it may have run just before.
    let run = [rotated(Loc::Acc(1), 0, 3), lone];
    let words = scheduled(&run);
    assert_eq!(placed(&run, &words), [1, 0]);
}

/// A block rotating what the block before it wrote last does so no sooner than
/// one rotating its own.
#[test]
fn a_rotation_waits_for_what_a_block_before_it_wrote() {
    let moved = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Acc(0)),
        Some(Src::Loc(rf(7))),
        None,
    );
    let turned = block(&[rotated(rf(9), 0, 3)], Exit::End);
    let jumps = Exit::Branch {
        cond: BranchCond::Always,
        ignore: MsfIgnore::None,
        target: 1,
        otherwise: None,
    };
    for exit in [Exit::Next, jumps] {
        let code = laid(&[block(&[moved], exit), turned.clone()]);
        let alu = |of: &dyn Fn(&Alu) -> bool| {
            code.iter()
                .position(|inst| matches!(inst, Instruction::Alu(alu) if of(alu)))
                .expect("laid")
        };
        let wrote = alu(&|alu| alu.mul.dest == Some(Dest::Magic(Magic::R0)));
        let rotated = alu(&|alu| alu.signals.contains(Signals::ROT));
        assert!(rotated >= wrote + 2, "{exit:?}: {code:?}");
    }
}

/// A rotation takes the second read address, so what is issued beside it on
/// the add ALU reads accumulators and one register; and the multiply ALU alone
/// makes one.
#[test]
fn a_rotation_leaves_one_register_to_the_sum_beside_it() {
    let turned = rotated(Loc::Acc(1), 0, 3);
    let sum = |a, b| MInst::alu(Op::Add(AddOp::Add), Some(rf(5)), Some(a), Some(b));
    let (reg, other, acc) = (Src::Loc(rf(7)), Src::Loc(rf(8)), Src::Loc(Loc::Acc(2)));
    for (beside, together) in [
        (sum(reg, acc), true),
        (sum(acc, reg), true),
        (sum(reg, reg), true),
        (sum(reg, other), false),
        (sum(acc, imm(1)), false),
        (rotated(Loc::Acc(3), 2, 1), false),
    ] {
        for [first, second] in [[turned, beside], [beside, turned]] {
            let mut word = word(&[first]);
            assert_eq!(word.take(second), together, "{beside:?}");
        }
    }
    let mut held = word(&[MInst::alu(
        Op::Mul(MulOp::FMul),
        Some(rf(5)),
        Some(reg),
        Some(acc),
    )]);
    assert!(!held.take(turned), "never moved to the add ALU");
}

/// What is spread through `r5rep` is read from `r5` by the word after.
#[test]
fn what_is_spread_is_read_from_r5_by_the_next_word() {
    let mut spread = rotated(Loc::Magic(Magic::R5rep), 0, 3);
    let copied = MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(rf(6)),
        Some(Src::Loc(Loc::Acc(5))),
        None,
    );
    for sig in [spread.sig, Sig::None] {
        spread.sig = sig;
        let run = [spread, copied];
        let words = scheduled(&run);
        let [wrote, read] = placed(&run, &words)[..] else {
            panic!("two placed");
        };
        assert_eq!(read, wrote + 1);
    }
}
