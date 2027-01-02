use alloc::vec;
use alloc::vec::Vec;

use super::{Layout, Refusal};
use crate::program::{
    Binding, ComputeForm, Form, Program, Record, RecordKind, Setting, Threads, Uniform,
};
use crate::qpu::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Flags, Input, Instruction, Magic,
    MsfIgnore, MulOp, Mux, Pack, Push, ReadB, Reg, Signals, Slot, SmallImm, Target, UniformTarget,
    Unpack,
};
use crate::texture::{AccessType, ACCESS_OP, ACCESS_TYPE};

const NO_BINDINGS: &[Binding] = &[];

/// The workgroup the tests' compute programs run.
const WORKGROUP: [u32; 3] = [16, 1, 1];

/// `program`, a compute one, admitted for a pipeline of `layout`.
fn admit(program: &Program, layout: &Layout<'_>) -> Result<(), Refusal> {
    super::admit(program, &Setting::Compute(WORKGROUP), layout)
}

pub(crate) fn layout(bindings: &[Binding]) -> Layout<'_> {
    Layout {
        bindings,
        stores: &[1; 8],
        max_workgroup_bytes: 1024,
        max_scratch_bytes: 1024,
        push_bytes: 256,
    }
}

pub(crate) fn rf(index: u8) -> Reg {
    Reg::new(index).expect("a register")
}

/// An instruction doing nothing but raise `signals`, loading into `dest`
/// where one of them loads.
pub(crate) fn sig(signals: Signals, dest: Option<Dest>) -> Instruction {
    Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot::<MulOp>::NOP,
        raddr_a: rf(0),
        raddr_b: ReadB::Reg(rf(0)),
        signals,
        cond: dest.map_or(CondField::Flags(Flags::NONE), CondField::SignalDest),
    })
}

pub(crate) fn nop() -> Instruction {
    sig(Signals::NONE, None)
}

/// `mov dest, rf(a)` on the multiply ALU, under `cond`.
pub(crate) fn mov(dest: Dest, a: u8, cond: Cond) -> Instruction {
    Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot {
            op: MulOp::Mov,
            dest: Some(dest),
            pack: crate::qpu::Pack::None,
            a: Some(Input::from(Mux::A)),
            b: None,
        },
        raddr_a: rf(a),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags {
            mul_cond: cond,
            ..Flags::NONE
        }),
    })
}

/// `mov.pushz -, rf(a)`.
pub(crate) fn test(a: u8) -> Instruction {
    Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot {
            op: MulOp::Mov,
            dest: Some(Dest::Magic(Magic::Nop)),
            pack: crate::qpu::Pack::None,
            a: Some(Input::from(Mux::A)),
            b: None,
        },
        raddr_a: rf(a),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags {
            mul_push: Push::Z,
            ..Flags::NONE
        }),
    })
}

/// An operand: a register, an accumulator or a small immediate.
#[derive(Copy, Clone)]
pub(crate) enum Operand {
    Rf(u8),
    Acc(Mux),
    Imm(u32),
}

/// `op dest, a, b` on the add ALU, one register and one immediate at most
/// among its operands.
pub(crate) fn op(
    op: AddOp,
    dest: Option<Dest>,
    a: Option<Operand>,
    b: Option<Operand>,
) -> Instruction {
    let mut raddr_a = rf(0);
    let mut raddr_b = ReadB::Reg(rf(0));
    let mut input = |operand: Operand| {
        Input::from(match operand {
            Operand::Rf(r) => {
                raddr_a = rf(r);
                Mux::A
            }
            Operand::Acc(mux) => mux,
            Operand::Imm(value) => {
                raddr_b = ReadB::Imm(SmallImm::of_value(value).expect("a small immediate"));
                Mux::B
            }
        })
    };
    let (a, b) = (a.map(&mut input), b.map(&mut input));
    Instruction::Alu(Alu {
        add: Slot {
            op,
            dest,
            pack: crate::qpu::Pack::None,
            a,
            b,
        },
        mul: Slot::<MulOp>::NOP,
        raddr_a,
        raddr_b,
        signals: Signals::NONE,
        cond: CondField::Flags(Flags::NONE),
    })
}

/// `inst` made under `cond` on the add ALU.
pub(crate) fn under(mut inst: Instruction, cond: Cond) -> Instruction {
    if let Instruction::Alu(alu) = &mut inst {
        alu.cond = CondField::Flags(Flags {
            add_cond: cond,
            ..Flags::NONE
        });
    }
    inst
}

/// `first`'s add operation and `second`'s multiply operation issued together,
/// `second` naming the read addresses but where `first` reads an immediate.
pub(crate) fn together(first: Instruction, second: Instruction) -> Instruction {
    let (Instruction::Alu(first), Instruction::Alu(second)) = (first, second) else {
        panic!("two ALU instructions");
    };
    Instruction::Alu(Alu {
        add: first.add,
        raddr_b: match first.raddr_b {
            imm @ ReadB::Imm(_) => imm,
            _ => second.raddr_b,
        },
        ..second
    })
}

/// The end of a program with no switch before it.
pub(crate) fn end() -> [Instruction; 3] {
    [sig(Signals::THRSW, None), nop(), nop()]
}

/// A thread's last switch and its delay slots, past which a fragment stage may
/// reach the tile buffer.
pub(crate) fn last_switch() -> [Instruction; LAST] {
    [sig(Signals::THRSW, None), sig(Signals::THRSW, None), nop()]
}

/// The instructions of [`last_switch`].
pub(crate) const LAST: usize = 3;

pub(crate) fn branch(cond: BranchCond, by: i32) -> Instruction {
    Instruction::Branch(Branch {
        cond,
        ignore: if cond == BranchCond::Always {
            MsfIgnore::None
        } else {
            MsfIgnore::Lane
        },
        target: Target::Relative(by * 8),
        uniforms: Some(UniformTarget::Relative),
    })
}

pub(crate) fn program(code: &[Instruction], uniforms: Vec<Uniform>) -> Program {
    Program {
        code: code.iter().map(|i| i.encode().expect("encodes")).collect(),
        uniforms,
        threads: Threads::Four,
        single_segment: true,
        bindings: Vec::new(),
        records: Vec::new(),
        scratch_bytes: 0,
        form: Form::Compute(ComputeForm {
            workgroup_size: WORKGROUP,
            workgroup_bytes: 0,
            apart: false,
        }),
    }
}

fn verdict(code: &[Instruction], uniforms: Vec<Uniform>) -> Result<(), Refusal> {
    admit(&program(code, uniforms), &layout(NO_BINDINGS))
}

#[test]
fn a_program_reading_only_what_it_wrote_and_ending_is_admitted() {
    let mut code = vec![
        mov(Dest::Reg(rf(5)), 0, Cond::Always),
        mov(Dest::Reg(rf(6)), 5, Cond::Always),
    ];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Ok(()));
}

#[test]
fn nothing_is_admitted_for_no_instructions_or_a_word_no_instruction_encodes() {
    assert_eq!(verdict(&[], Vec::new()), Err(Refusal::Size));
    let mut bad = program(&end(), Vec::new());
    bad.code[1] = u64::MAX;
    assert!(matches!(
        admit(&bad, &layout(NO_BINDINGS)),
        Err(Refusal::Decode(1))
    ));
}

#[test]
fn a_register_read_before_it_is_written_on_any_path_is_refused() {
    // The payload is all that is written at entry.
    let mut code = vec![mov(Dest::Reg(rf(6)), 7, Cond::Always)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Undefined(0)));
    // A write only some lanes make leaves the rest as they were.
    let mut code = vec![
        test(0),
        mov(Dest::Reg(rf(5)), 0, Cond::IfA),
        mov(Dest::Reg(rf(6)), 5, Cond::Always),
    ];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Undefined(2)));
    // A condition read before any flag is set.
    let mut code = vec![mov(Dest::Reg(rf(5)), 0, Cond::IfA)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Undefined(0)));
}

#[test]
fn an_accumulator_does_not_survive_a_thread_switch() {
    let mut code = vec![
        mov(Dest::Magic(Magic::R1), 0, Cond::Always),
        sig(Signals::THRSW, None),
        nop(),
        nop(),
        Instruction::Alu(Alu {
            add: Slot::<AddOp>::NOP,
            mul: Slot {
                op: MulOp::Mov,
                dest: Some(Dest::Reg(rf(5))),
                pack: crate::qpu::Pack::None,
                a: Some(Input::from(Mux::R1)),
                b: None,
            },
            raddr_a: rf(0),
            raddr_b: ReadB::Reg(rf(0)),
            signals: Signals::NONE,
            cond: CondField::Flags(Flags::NONE),
        }),
        sig(Signals::THRSW, None),
        sig(Signals::THRSW, None),
        nop(),
    ];
    code.extend(end());
    let mut p = program(&code, Vec::new());
    p.single_segment = false;
    assert_eq!(admit(&p, &layout(NO_BINDINGS)), Err(Refusal::Undefined(4)));
}

/// `fadd dest, rf(a), rf(a)`, its result packed as `pack` says and either
/// operand unpacked as `unpack` does.
fn fadd(dest: Dest, pack: Pack, a: u8, unpack: Unpack) -> Instruction {
    let input = Some(Input {
        mux: Mux::A,
        unpack,
    });
    Instruction::Alu(Alu {
        add: Slot {
            op: AddOp::FAdd,
            dest: Some(dest),
            pack,
            a: input,
            b: input,
        },
        mul: Slot::<MulOp>::NOP,
        raddr_a: rf(a),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags::NONE),
    })
}

/// A half written keeps the register's other half: what it held where the
/// program wrote it, and where it did not, what another context's left there.
#[test]
fn a_half_written_over_nothing_the_program_wrote_leaves_a_register_unwritten() {
    let five = Dest::Reg(rf(5));
    let one = Dest::Magic(Magic::R1);
    let from_r1 = op(
        AddOp::Or,
        Some(Dest::Reg(rf(6))),
        Some(Operand::Acc(Mux::R1)),
        Some(Operand::Acc(Mux::R1)),
    );
    let half = |dest| fadd(dest, Pack::L, 0, Unpack::L);
    let from_five = mov(Dest::Reg(rf(6)), 5, Cond::Always);
    let low = fadd(Dest::Reg(rf(6)), Pack::None, 5, Unpack::L);
    for (code, expected) in [
        (
            vec![mov(five, 0, Cond::Always), half(five), from_five],
            Ok(()),
        ),
        (vec![half(five), from_five], Err(Refusal::Undefined(1))),
        // Its low half alone, which was written: held to the same.
        (vec![half(five), low], Err(Refusal::Undefined(1))),
        (vec![mov(one, 0, Cond::Always), half(one), from_r1], Ok(())),
        (vec![half(one), from_r1], Err(Refusal::Undefined(1))),
    ] {
        let mut code = code;
        code.extend(end());
        assert_eq!(verdict(&code, Vec::new()), expected);
    }
}

/// A half goes into the low half of what has another to keep, and answers no
/// flag; a single is read whole, or as its magnitude, or of either half.
#[test]
fn a_half_is_packed_and_read_only_as_the_compiler_has_it() {
    let mut flagged = fadd(Dest::Reg(rf(5)), Pack::L, 0, Unpack::L);
    if let Instruction::Alu(alu) = &mut flagged {
        alu.add.op = AddOp::FCmp;
        alu.cond = CondField::Flags(Flags {
            add_push: Push::Z,
            ..Flags::NONE
        });
    }
    let five = Dest::Reg(rf(5));
    for (name, inst) in [
        ("the high half", fadd(five, Pack::H, 0, Unpack::L)),
        (
            "the TMU's data",
            fadd(magic(Magic::Tmud), Pack::L, 0, Unpack::L),
        ),
        ("nothing", fadd(magic(Magic::Nop), Pack::L, 0, Unpack::L)),
        ("a flag", flagged),
    ] {
        let mut code = vec![mov(five, 0, Cond::Always), inst];
        code.extend(end());
        assert_eq!(
            verdict(&code, Vec::new()),
            Err(Refusal::Operation(1)),
            "{name}"
        );
    }
    for unpack in [Unpack::None, Unpack::Abs, Unpack::L, Unpack::H] {
        let mut code = vec![fadd(five, Pack::None, 0, unpack)];
        code.extend(end());
        assert_eq!(verdict(&code, Vec::new()), Ok(()), "{unpack:?}");
    }
}

/// `op rf(5), rf(a), rf(a)` on the multiply ALU: `multop` or `umul24`.
pub(crate) fn multiply(op: MulOp, a: u8) -> Instruction {
    let dest = if op == MulOp::MultOp {
        Dest::Magic(Magic::Nop)
    } else {
        Dest::Reg(rf(5))
    };
    Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot {
            op,
            dest: Some(dest),
            pack: crate::qpu::Pack::None,
            a: Some(Input::from(Mux::A)),
            b: Some(Input::from(Mux::A)),
        },
        raddr_a: rf(a),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags::NONE),
    })
}

#[test]
fn rtop_read_before_a_multop_set_it_is_refused() {
    let mut code = vec![multiply(MulOp::MultOp, 0), multiply(MulOp::UMul24, 0)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Ok(()));
    // Left by whatever ran before: another context's partial product.
    let mut code = vec![multiply(MulOp::UMul24, 0)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Undefined(0)));
    // A switch loses it.
    let mut code = vec![
        multiply(MulOp::MultOp, 0),
        sig(Signals::THRSW, None),
        nop(),
        nop(),
        multiply(MulOp::UMul24, 0),
        sig(Signals::THRSW, None),
        sig(Signals::THRSW, None),
        nop(),
    ];
    code.extend(end());
    let mut p = program(&code, Vec::new());
    p.single_segment = false;
    assert_eq!(admit(&p, &layout(NO_BINDINGS)), Err(Refusal::Undefined(4)));
}

/// `op dest, rf(a)` on the add ALU, its other operand rf(a) where it takes
/// two.
fn add(op: AddOp, dest: Option<Dest>, a: Option<u8>) -> Instruction {
    let input = a.map(|_| Input::from(Mux::A));
    Instruction::Alu(Alu {
        add: Slot {
            op,
            dest,
            pack: crate::qpu::Pack::None,
            a: input,
            b: if matches!(op, AddOp::Recip | AddOp::TmuWt | AddOp::BarrierId) {
                None
            } else {
                input
            },
        },
        mul: Slot::<MulOp>::NOP,
        raddr_a: rf(a.unwrap_or(0)),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags::NONE),
    })
}

pub(crate) fn magic(magic: Magic) -> Dest {
    Dest::Magic(magic)
}

#[test]
fn a_signal_never_writes_a_peripheral() {
    for (signal, dest) in [
        (Signals::LDUNIFRF, Magic::Tmua),
        (Signals::LDUNIFRF, Magic::Tmuau),
        (Signals::LDUNIFRF, Magic::Tmud),
        (Signals::LDUNIFRF, Magic::Syncb),
        (Signals::LDTMU, Magic::Tmuau),
    ] {
        let mut code = vec![sig(signal, Some(magic(dest)))];
        code.extend(end());
        assert_eq!(
            verdict(&code, vec![Uniform::Constant(0)]),
            Err(Refusal::Operation(0)),
            "{signal:?} into {dest:?}"
        );
    }
}

#[test]
fn an_operation_writes_only_where_the_compiler_has_it_write() {
    let tmu_wait = add(AddOp::TmuWt, Some(Dest::Reg(rf(5))), None);
    let mut multop = multiply(MulOp::MultOp, 0);
    if let Instruction::Alu(alu) = &mut multop {
        alu.mul.dest = Some(Dest::Reg(rf(5)));
    }
    let moved_sync = mov(magic(Magic::Syncb), 0, Cond::Always);
    let barrier_elsewhere = add(AddOp::BarrierId, Some(Dest::Reg(rf(5))), None);
    for (name, inst) in [
        ("tmuwt into a register", tmu_wait),
        ("multop into a register", multop),
        ("a sync not from barrierid", moved_sync),
        ("barrierid into a register", barrier_elsewhere),
    ] {
        let mut code = vec![inst];
        code.extend(end());
        assert_eq!(
            verdict(&code, Vec::new()),
            Err(Refusal::Operation(0)),
            "{name}"
        );
    }
    // The TMU's data written by some lanes alone.
    let mut code = vec![test(0), mov(magic(Magic::Tmud), 0, Cond::IfA)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Operation(1)));
}

#[test]
fn every_lane_issues_each_tmu_access() {
    // A lane issuing none reads back whatever the TMU last held for another.
    let load = |address: Magic, cond: Cond| {
        let mut code = vec![
            test(0),
            mov(magic(address), 0, cond),
            sig(Signals::THRSW, None),
            nop(),
            nop(),
            sig(Signals::LDTMU, Some(Dest::Reg(rf(5)))),
            sig(Signals::THRSW, None),
            sig(Signals::THRSW, None),
            nop(),
        ];
        code.extend(end());
        let uniforms = if address == Magic::Tmuau {
            vec![Uniform::Constant(u32::MAX)]
        } else {
            Vec::new()
        };
        let mut p = program(&code, uniforms);
        p.single_segment = false;
        admit(&p, &layout(NO_BINDINGS))
    };
    for address in [Magic::Tmua, Magic::Tmuau] {
        assert_eq!(load(address, Cond::Always), Ok(()), "{address:?}");
        for cond in [Cond::IfA, Cond::IfNa, Cond::IfB, Cond::IfNb] {
            assert_eq!(
                load(address, cond),
                Err(Refusal::Operation(1)),
                "{address:?} {cond:?}"
            );
        }
    }
}

#[test]
fn a_store_s_data_is_its_type_s_words_and_never_waits_across_a_switch() {
    // Two words of data for a one-word store.
    let mut code = vec![
        mov(magic(Magic::Tmud), 0, Cond::Always),
        mov(magic(Magic::Tmud), 0, Cond::Always),
        mov(magic(Magic::Tmua), 0, Cond::Always),
        add(AddOp::TmuWt, Some(magic(Magic::Nop)), None),
    ];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Operation(2)));
    // Data left across a switch for an address written after it.
    let mut code = vec![
        mov(magic(Magic::Tmud), 0, Cond::Always),
        sig(Signals::THRSW, None),
        nop(),
        nop(),
        mov(magic(Magic::Tmua), 0, Cond::Always),
        add(AddOp::TmuWt, Some(magic(Magic::Nop)), None),
        sig(Signals::THRSW, None),
        sig(Signals::THRSW, None),
        nop(),
    ];
    code.extend(end());
    let mut p = program(&code, Vec::new());
    p.single_segment = false;
    assert_eq!(admit(&p, &layout(NO_BINDINGS)), Err(Refusal::Queue(3)));
}

/// The word configuring an access of a type and an operation of the codes given.
fn general(ty: u32, operation: u32) -> Uniform {
    let cleared = !(ACCESS_TYPE.mask() | ACCESS_OP.mask());
    Uniform::Constant(cleared | ACCESS_TYPE.put(ty) | ACCESS_OP.put(operation))
}

/// A store's data and its address are a thread's share of the input queue at most, as a
/// lookup's words are: more, and threads each waiting on the rest's room wait for good.
#[test]
fn a_store_fits_its_thread_s_share_of_the_tmu_s_input_queue() {
    for (threads, words, ty, ok) in [
        (Threads::Four, 3, AccessType::Three, true),
        (Threads::Four, 4, AccessType::Four, false),
        (Threads::Two, 4, AccessType::Four, true),
    ] {
        let mut code = vec![mov(magic(Magic::Tmud), 0, Cond::Always); words];
        code.push(mov(magic(Magic::Tmuau), 0, Cond::Always));
        code.push(add(AddOp::TmuWt, Some(magic(Magic::Nop)), None));
        code.extend(end());
        let store = Program {
            threads,
            ..program(&code, vec![general(ty.code(), 15)])
        };
        let expected = if ok {
            Ok(())
        } else {
            Err(Refusal::Queue(words))
        };
        assert_eq!(admit(&store, &layout(NO_BINDINGS)), expected, "{words}");
    }
}

/// An access of two bytes gives a word or takes one, and is no atomic; one of
/// a type the compiler asks for no access of is refused.
#[test]
fn an_access_of_two_bytes_is_a_load_or_a_store() {
    let access = |data: usize, operation: u32, ty: u32, back: usize| {
        let mut code = vec![mov(magic(Magic::Tmud), 0, Cond::Always); data];
        code.push(mov(magic(Magic::Tmuau), 0, Cond::Always));
        code.extend([sig(Signals::THRSW, None), nop(), nop()]);
        code.extend(vec![sig(Signals::LDTMU, Some(Dest::Reg(rf(5)))); back]);
        code.extend(last_switch());
        code.extend(end());
        let mut p = program(&code, vec![general(ty, operation)]);
        p.single_segment = false;
        admit(&p, &layout(NO_BINDINGS))
    };
    let half = AccessType::Half.code();
    assert_eq!(access(0, 15, half, 1), Ok(()));
    assert_eq!(access(1, 15, half, 0), Ok(()));
    assert_eq!(access(2, 15, half, 0), Err(Refusal::Operation(2)));
    assert_eq!(access(1, 0, half, 1), Err(Refusal::Operation(1)));
    assert_eq!(access(1, 0, AccessType::Word.code(), 1), Ok(()));
    for ty in [0, 1, 5] {
        assert_eq!(access(0, 15, ty, 1), Err(Refusal::Operation(0)), "{ty}");
    }
}

#[test]
fn nothing_is_left_in_the_tmu_or_landing_in_registers_as_the_thread_ends() {
    // A load issued in the end's delay slots, from no payload register.
    let code = [
        mov(Dest::Reg(rf(5)), 0, Cond::Always),
        sig(Signals::THRSW, None),
        mov(magic(Magic::Tmua), 5, Cond::Always),
        nop(),
    ];
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Sequence(2)));
    // An SFU's result lands in the instruction after it, which an end may follow and not be.
    let sfu = add(AddOp::Recip, Some(Dest::Reg(rf(5))), Some(0));
    let [ends, first, second] = end();
    for (code, verdicts) in [
        (vec![sfu, ends, first, second], Err(Refusal::Sequence(1))),
        (vec![sfu, nop(), ends, first, second], Ok(())),
        (vec![ends, sfu, second], Err(Refusal::Sequence(1))),
        (vec![ends, first, sfu], Err(Refusal::Sequence(2))),
    ] {
        assert_eq!(verdict(&code, Vec::new()), verdicts, "{code:?}");
    }
}

#[test]
fn a_barrier_blocks_at_a_switch_with_nothing_in_the_tmu() {
    let sync = || add(AddOp::BarrierId, Some(magic(Magic::Syncb)), None);
    let switched = |code: Vec<Instruction>| {
        let mut code = code;
        code.extend([
            sig(Signals::THRSW, None),
            nop(),
            nop(),
            sig(Signals::THRSW, None),
            sig(Signals::THRSW, None),
            nop(),
        ]);
        code.extend(end());
        let mut p = program(&code, Vec::new());
        p.single_segment = false;
        admit(&p, &layout(NO_BINDINGS))
    };
    assert_eq!(switched(vec![sync()]), Ok(()));
    // A load outstanding as the barrier is raised.
    assert_eq!(
        switched(vec![mov(magic(Magic::Tmua), 0, Cond::Always), sync()]),
        Err(Refusal::Sequence(1))
    );
    // An access between the barrier and the switch it blocks at.
    let mut code = vec![sync(), mov(magic(Magic::Tmua), 0, Cond::Always)];
    code.extend([sig(Signals::THRSW, None), nop(), nop()]);
    code.extend(end());
    let mut p = program(&code, Vec::new());
    p.single_segment = false;
    assert_eq!(admit(&p, &layout(NO_BINDINGS)), Err(Refusal::Sequence(1)));
    // A barrier the thread ends with.
    let mut code = vec![sync()];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Sequence(1)));
}

#[test]
fn a_conditional_branch_ignores_the_lanes_never_dispatched() {
    let mut voting = branch(BranchCond::AnyA, 0);
    if let Instruction::Branch(b) = &mut voting {
        b.ignore = MsfIgnore::None;
    }
    let mut code = vec![test(0), voting, nop(), nop(), nop()];
    code.extend(end());
    assert_eq!(
        verdict(&code, vec![Uniform::Constant(0)]),
        Err(Refusal::Operation(1))
    );
}

/// Bytes asked of a descriptor lie in one block, of one the layout binds.
#[test]
fn bytes_asked_of_a_descriptor_lie_in_one_block() {
    let asked = |binding, element, byte, bytes| {
        let mut code = vec![sig(Signals::LDUNIF, None)];
        code.extend(end());
        let within = Uniform::Within {
            binding,
            element,
            byte,
            bytes,
        };
        let mut asking = program(&code, vec![within]);
        asking.bindings = ONE_BINDING.to_vec();
        admit(&asking, &layout(ONE_BINDING))
    };
    for (byte, bytes) in [(0, 16), (20, 12), (14, 2), (u32::MAX - 15, 16)] {
        assert_eq!(asked(0, 0, byte, bytes), Ok(()), "{bytes} from {byte}");
    }
    for (byte, bytes) in [(4, 16), (12, 8), (15, 2), (0, 20), (4, u32::MAX - 3)] {
        let refused = Err(Refusal::Entry(0));
        assert_eq!(asked(0, 0, byte, bytes), refused, "{bytes} from {byte}");
    }
    assert_eq!(asked(1, 0, 0, 4), Err(Refusal::Entry(0)), "no such binding");
    assert_eq!(asked(0, 1, 0, 4), Err(Refusal::Entry(0)), "one descriptor");
}

#[test]
fn a_push_constant_past_the_layout_s_range_is_refused() {
    let mut code = vec![sig(Signals::LDUNIF, None)];
    code.extend(end());
    assert_eq!(verdict(&code, vec![Uniform::Push(252)]), Ok(()));
    assert_eq!(
        verdict(&code, vec![Uniform::Push(256)]),
        Err(Refusal::Entry(0))
    );
}

#[test]
fn a_register_past_the_thread_s_part_of_the_file_is_refused() {
    let mut code = vec![mov(Dest::Reg(rf(40)), 0, Cond::Always)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Partition(0)));
    let mut p = program(&code, Vec::new());
    p.threads = Threads::Two;
    assert_eq!(admit(&p, &layout(NO_BINDINGS)), Ok(()));
}

#[test]
fn an_operation_the_compiler_never_emits_is_refused() {
    let mut code = vec![sig(Signals::LDVARY, Some(Dest::Reg(rf(5))))];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Operation(0)));
    let mut code = vec![mov(Dest::Magic(Magic::Tlb), 0, Cond::Always)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Operation(0)));
}

#[test]
fn a_branch_out_of_the_program_or_into_a_delay_slot_is_refused() {
    let uniforms = vec![Uniform::Constant(0)];
    let mut code = vec![branch(BranchCond::Always, 100), nop(), nop(), nop()];
    code.extend(end());
    assert_eq!(verdict(&code, uniforms.clone()), Err(Refusal::Branch(0)));
    // Into the delay slots of a branch before it.
    let mut code = vec![
        branch(BranchCond::Always, 0),
        nop(),
        nop(),
        nop(),
        branch(BranchCond::Always, -6),
        nop(),
        nop(),
        nop(),
    ];
    code.extend(end());
    assert_eq!(
        verdict(&code, vec![Uniform::Constant(0); 2]),
        Err(Refusal::Branch(4))
    );
    // A branch in another's delay slots.
    let mut code = vec![
        branch(BranchCond::Always, 1),
        branch(BranchCond::Always, 1),
        nop(),
        nop(),
        nop(),
    ];
    code.extend(end());
    assert_eq!(
        verdict(&code, vec![Uniform::Constant(0); 2]),
        Err(Refusal::Branch(1))
    );
}

#[test]
fn the_uniform_stream_read_past_its_end_or_at_two_places_is_refused() {
    let mut code = vec![sig(Signals::LDUNIF, None)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Uniforms(0)));
    // A branch's own entry must be its offset.
    let mut code = vec![test(0), branch(BranchCond::AnyA, 0), nop(), nop(), nop()];
    code.extend(end());
    assert_eq!(
        verdict(&code, vec![Uniform::PushAddress]),
        Err(Refusal::Uniforms(1))
    );
    // Taken, the stream moves one entry on; untaken, it does not.
    let mut code = vec![test(0), branch(BranchCond::AnyA, 0), nop(), nop(), nop()];
    code.extend(end());
    assert_eq!(
        verdict(&code, vec![Uniform::Constant(4), Uniform::Constant(9)]),
        Err(Refusal::Uniforms(5))
    );
    // Moved past its end, or before its start, it is fetched from there ahead, read or not.
    for (words, ok) in [(0i32, true), (1, false), (-1, true), (-2, false)] {
        let mut code = vec![branch(BranchCond::Always, 0), nop(), nop(), nop()];
        code.extend(end());
        let moved = Uniform::Constant((4 * words).cast_unsigned());
        let expected = if ok {
            Ok(())
        } else {
            Err(Refusal::Uniforms(0))
        };
        assert_eq!(verdict(&code, vec![moved]), expected, "{words}");
    }
}

#[test]
fn a_uniform_naming_what_the_dispatch_does_not_have_is_refused() {
    let mut p = program(
        &end(),
        vec![Uniform::Address {
            binding: 0,
            element: 0,
        }],
    );
    assert_eq!(admit(&p, &layout(NO_BINDINGS)), Err(Refusal::Entry(0)));
    p.bindings = vec![Binding {
        set: 0,
        number: 3,
        count: 1,
    }];
    assert_eq!(admit(&p, &layout(NO_BINDINGS)), Err(Refusal::Layout));
    let held = [Binding {
        set: 0,
        number: 3,
        count: 1,
    }];
    assert_eq!(admit(&p, &layout(&held)), Ok(()));
}

#[test]
fn the_tmu_s_queue_read_empty_or_left_holding_words_is_refused() {
    let mut code = vec![sig(Signals::LDTMU, Some(Dest::Reg(rf(5))))];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Queue(0)));
    let mut code = vec![mov(Dest::Magic(Magic::Tmua), 0, Cond::Always)];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Queue(1)));
    // Four threads hold four words a thread.
    let mut code: Vec<Instruction> = (0..5)
        .map(|_| mov(Dest::Magic(Magic::Tmua), 0, Cond::Always))
        .collect();
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Queue(4)));
}

#[test]
fn a_path_leaving_the_program_or_writing_a_register_at_its_end_is_refused() {
    assert_eq!(verdict(&[nop(), nop()], Vec::new()), Err(Refusal::End(1)));
    let code = [
        sig(Signals::THRSW, None),
        mov(Dest::Reg(rf(5)), 0, Cond::Always),
        nop(),
    ];
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Sequence(1)));
}

#[test]
fn two_peripheral_accesses_in_one_instruction_are_refused() {
    let both = Instruction::Alu(Alu {
        add: Slot {
            op: AddOp::Add,
            dest: Some(Dest::Magic(Magic::Tmua)),
            pack: crate::qpu::Pack::None,
            a: Some(Input::from(Mux::A)),
            b: Some(Input::from(Mux::A)),
        },
        mul: Slot {
            op: MulOp::Mov,
            dest: Some(Dest::Magic(Magic::Tmud)),
            pack: crate::qpu::Pack::None,
            a: Some(Input::from(Mux::A)),
            b: None,
        },
        raddr_a: rf(0),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags::NONE),
    });
    let mut code = vec![both];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Sequence(0)));
}

#[test]
fn a_flag_no_operation_defines_or_one_set_by_an_idle_slot_is_refused() {
    // A carry pushed from a move, which defines none.
    let carry_of_move = Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot {
            op: MulOp::Mov,
            dest: Some(Dest::Magic(Magic::Nop)),
            pack: crate::qpu::Pack::None,
            a: Some(Input::from(Mux::A)),
            b: None,
        },
        raddr_a: rf(0),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags {
            mul_push: Push::C,
            ..Flags::NONE
        }),
    });
    let mut code = vec![carry_of_move];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Operation(0)));
    // A condition on a slot doing nothing, the flags set before it.
    let idle = Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot::<MulOp>::NOP,
        raddr_a: rf(0),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags {
            add_cond: Cond::IfA,
            ..Flags::NONE
        }),
    });
    let mut code = vec![test(0), idle];
    code.extend(end());
    assert_eq!(verdict(&code, Vec::new()), Err(Refusal::Operation(1)));
}

/// The bindings a lookup's records name: one descriptor.
const ONE_BINDING: &[Binding] = &[Binding {
    set: 0,
    number: 0,
    count: 1,
}];

/// A program running `run` then collecting `words` of the TMU's output
/// after a switch, reading `uniforms`, its records a texel state and a
/// sampler state of its one binding's descriptor, on `threads`.
fn lookup(run: &[Instruction], uniforms: Vec<Uniform>, words: usize, threads: Threads) -> Program {
    let mut code = run.to_vec();
    code.extend([sig(Signals::THRSW, None), nop(), nop()]);
    code.extend((0..words).map(|_| sig(Signals::LDTMU, Some(Dest::Reg(rf(5))))));
    code.extend([sig(Signals::THRSW, None), sig(Signals::THRSW, None), nop()]);
    code.extend(end());
    let mut p = program(&code, uniforms);
    p.single_segment = false;
    p.threads = threads;
    p.bindings = ONE_BINDING.to_vec();
    p.records = vec![
        Record {
            binding: 0,
            element: 0,
            kind: RecordKind::Texels,
        },
        Record {
            binding: 0,
            element: 0,
            kind: RecordKind::Sampler,
        },
    ];
    p
}

fn lookup_verdict(
    run: &[Instruction],
    uniforms: Vec<Uniform>,
    words: usize,
) -> Result<(), Refusal> {
    admit(
        &lookup(run, uniforms, words, Threads::Four),
        &layout(ONE_BINDING),
    )
}

/// A fetch's first two configuration words.
fn fetch_config(words: u8) -> Vec<Uniform> {
    vec![
        Uniform::Texture { record: 0, words },
        Uniform::Constant(0b101),
    ]
}

/// A sample's.
fn sample_config(words: u8, halves: bool) -> Vec<Uniform> {
    vec![
        Uniform::Texture { record: 0, words },
        Uniform::Sampler {
            record: 1,
            halves,
            quads: false,
        },
    ]
}

/// A sample of a plane at the level it is given, which waits for two configuration words.
fn sample() -> [Instruction; 5] {
    [
        sig(Signals::WRTMUC, None),
        sig(Signals::WRTMUC, None),
        mov(magic(Magic::Tmut), 0, Cond::Always),
        mov(magic(Magic::Tmub), 0, Cond::Always),
        mov(magic(Magic::Tmuslod), 0, Cond::Always),
    ]
}

/// A lookup gives a reference exactly when its texture state is a depth's a
/// comparison reads: the TMU compares through no other, and a depth's other
/// states are colour types.
#[test]
fn a_lookup_gives_a_reference_exactly_when_its_state_compares() {
    let verdict = |kind: RecordKind, referenced: bool| {
        let mut run = sample().to_vec();
        if referenced {
            run.insert(4, mov(magic(Magic::Tmudref), 0, Cond::Always));
        }
        let mut p = lookup(&run, sample_config(0b1, false), 1, Threads::Four);
        p.records[0].kind = kind;
        admit(&p, &layout(ONE_BINDING))
    };
    assert_eq!(verdict(RecordKind::Compared, true), Ok(()));
    assert_eq!(verdict(RecordKind::Sampled, false), Ok(()));
    assert_eq!(
        verdict(RecordKind::Sampled, true),
        Err(Refusal::Operation(5))
    );
    assert_eq!(
        verdict(RecordKind::Compared, false),
        Err(Refusal::Operation(4))
    );
}

/// A lookup's configuration words come from the stream as the compiler
/// writes them — its texture state's, its sampler state's or flags alone,
/// and a third of a lookup's fields — before its coordinates and issue.
#[test]
fn a_lookup_s_configuration_words_are_its_states_and_fields() {
    let wrtmuc = || sig(Signals::WRTMUC, None);
    let fetch = [
        wrtmuc(),
        wrtmuc(),
        mov(magic(Magic::Tmut), 0, Cond::Always),
        mov(magic(Magic::Tmusf), 0, Cond::Always),
    ];
    let sampled = sample_config(0b1, false);
    assert_eq!(lookup_verdict(&fetch, fetch_config(0b1), 1), Ok(()));
    assert_eq!(lookup_verdict(&sample(), sampled.clone(), 1), Ok(()));
    assert_eq!(
        lookup_verdict(&fetch, sampled, 1),
        Err(Refusal::Operation(3)),
        "a fetch naming a sampler"
    );
    assert_eq!(
        lookup_verdict(&sample(), fetch_config(0b1), 1),
        Err(Refusal::Operation(4)),
        "a sample naming none"
    );
    let mut swapped = fetch_config(0b1);
    swapped.swap(0, 1);
    assert_eq!(
        lookup_verdict(&fetch, swapped, 1),
        Err(Refusal::Uniforms(0))
    );
    let mut addressed = fetch_config(0b1);
    addressed[1] = Uniform::Constant(0x1000 | 0b101);
    assert_eq!(
        lookup_verdict(&fetch, addressed, 1),
        Err(Refusal::Uniforms(1)),
        "a sampler address no state record holds"
    );
    let mut counted = fetch_config(0b1);
    counted[1] = Uniform::Constant(0b111);
    assert_eq!(
        lookup_verdict(&fetch, counted, 1),
        Err(Refusal::Uniforms(1)),
        "no sampler's coordinates counting texels"
    );
    let third = |word: u32| {
        let mut config = sample_config(0b1, false);
        config.push(Uniform::Constant(word));
        let run = [
            wrtmuc(),
            wrtmuc(),
            wrtmuc(),
            mov(magic(Magic::Tmut), 0, Cond::Always),
            mov(magic(Magic::Tmus), 0, Cond::Always),
        ];
        lookup_verdict(&run, config, 1)
    };
    assert_eq!(third(15 << 20 | 1 << 7 | 1 << 1), Ok(()), "a gather");
    assert_eq!(third(1 << 20), Err(Refusal::Uniforms(2)), "an atomic");
    assert_eq!(
        third(15 << 20 | 1),
        Err(Refusal::Uniforms(2)),
        "eight-bit offsets"
    );
    let mut four = fetch_config(0b1);
    four.extend([Uniform::Constant(15 << 20), Uniform::Constant(15 << 20)]);
    let run = [
        wrtmuc(),
        wrtmuc(),
        wrtmuc(),
        wrtmuc(),
        mov(magic(Magic::Tmusf), 0, Cond::Always),
    ];
    assert_eq!(lookup_verdict(&run, four, 1), Err(Refusal::Uniforms(3)));
}

/// A lookup's coordinates follow its configuration, every lane issues a
/// lookup it reads back but a write is issued by the lanes it writes, and
/// nothing of it waits across a switch or beside a general access.
#[test]
fn a_lookup_is_configured_issued_whole_and_never_left_waiting() {
    let wrtmuc = || sig(Signals::WRTMUC, None);
    let bare = [
        mov(magic(Magic::Tmut), 0, Cond::Always),
        mov(magic(Magic::Tmusf), 0, Cond::Always),
    ];
    assert_eq!(
        lookup_verdict(&bare, Vec::new(), 1),
        Err(Refusal::Sequence(0))
    );
    let read = |cond| {
        [
            wrtmuc(),
            wrtmuc(),
            test(0),
            mov(magic(Magic::Tmusf), 0, cond),
        ]
    };
    assert_eq!(
        lookup_verdict(&read(Cond::IfA), fetch_config(0b1), 1),
        Err(Refusal::Operation(3))
    );
    let write = [
        wrtmuc(),
        wrtmuc(),
        mov(magic(Magic::Tmud), 0, Cond::Always),
        test(0),
        mov(magic(Magic::Tmusf), 0, Cond::IfA),
    ];
    assert_eq!(lookup_verdict(&write, fetch_config(0), 0), Ok(()));
    assert_eq!(
        lookup_verdict(&write, fetch_config(0b1), 0),
        Err(Refusal::Operation(4)),
        "a write asking words back"
    );
    let mut switched = vec![wrtmuc(), wrtmuc(), sig(Signals::THRSW, None), nop(), nop()];
    switched.extend(end());
    let mut midway = lookup(&[], fetch_config(0b1), 0, Threads::Four);
    midway.code = switched
        .iter()
        .map(|i| i.encode().expect("encodes"))
        .collect();
    assert_eq!(
        admit(&midway, &layout(ONE_BINDING)),
        Err(Refusal::Queue(4)),
        "configuration left across a switch"
    );
    let mut left = vec![wrtmuc(), wrtmuc()];
    left.extend(end());
    let mut ended = lookup(&[], fetch_config(0b1), 0, Threads::Four);
    ended.code = left.iter().map(|i| i.encode().expect("encodes")).collect();
    ended.single_segment = true;
    assert_eq!(admit(&ended, &layout(ONE_BINDING)), Err(Refusal::Queue(2)));
    let given = || mov(magic(Magic::Tmut), 0, Cond::Always);
    let twice = [wrtmuc(), wrtmuc(), given(), given()];
    assert_eq!(
        lookup_verdict(&twice, fetch_config(0b1), 0),
        Err(Refusal::Operation(3)),
        "a coordinate given twice"
    );
    let beside = [wrtmuc(), mov(magic(Magic::Tmua), 0, Cond::Always)];
    assert_eq!(
        lookup_verdict(&beside, fetch_config(0b1), 1),
        Err(Refusal::Sequence(1))
    );
}

/// A texel is written as the words its format takes, as the pipeline's layout has the image
/// written through: of fewer the TMU would take what it was given last, whoever gave it.
#[test]
fn a_texel_is_written_as_the_words_its_format_takes() {
    let wrtmuc = || sig(Signals::WRTMUC, None);
    let verdict = |given: usize, stores: &[u8], kind: RecordKind| {
        let mut run = vec![wrtmuc(), wrtmuc()];
        run.extend((0..given).map(|_| mov(magic(Magic::Tmud), 0, Cond::Always)));
        run.push(mov(magic(Magic::Tmusf), 0, Cond::Always));
        let mut p = lookup(&run, fetch_config(0), 0, Threads::Two);
        p.records[0].kind = kind;
        let layout = Layout {
            stores,
            ..layout(ONE_BINDING)
        };
        admit(&p, &layout)
    };
    for words in [1u8, 2, 4] {
        for given in 1..=4 {
            let as_many = given == usize::from(words);
            let expected = if as_many {
                Ok(())
            } else {
                Err(Refusal::Operation(2 + given))
            };
            let asked = verdict(given, &[words], RecordKind::Texels);
            assert_eq!(asked, expected, "{given} of {words}");
        }
    }
    let refused = Err(Refusal::Operation(3));
    assert_eq!(verdict(1, &[0], RecordKind::Texels), refused, "only read");
    assert_eq!(
        verdict(1, &[], RecordKind::Texels),
        refused,
        "said nothing of"
    );
    assert_eq!(
        verdict(1, &[1], RecordKind::Sampled),
        refused,
        "as a sample's texture"
    );
}

/// Two words hold every channel there is as a half, so a lookup returning halves
/// asks for no third, whether a sampler's word says so or a word of flags.
#[test]
fn a_lookup_returning_halves_asks_for_two_words_at_most() {
    let wrtmuc = || sig(Signals::WRTMUC, None);
    let fetch = [
        wrtmuc(),
        wrtmuc(),
        mov(magic(Magic::Tmut), 0, Cond::Always),
        mov(magic(Magic::Tmusf), 0, Cond::Always),
    ];
    let sampler = Uniform::Sampler {
        record: 1,
        halves: true,
        quads: false,
    };
    let flags = Uniform::Constant(0b100);
    for (run, second) in [(&sample()[..], sampler), (&fetch[..], flags)] {
        let refused = Err(Refusal::Operation(run.len() - 1));
        for (words, back, verdict) in [
            (0b01, 1, Ok(())),
            (0b10, 1, Ok(())),
            (0b11, 2, Ok(())),
            (0b100, 1, refused),
            (0b111, 3, refused),
        ] {
            let config = vec![Uniform::Texture { record: 0, words }, second];
            assert_eq!(lookup_verdict(run, config, back), verdict, "{words:b}");
        }
    }
}

/// A lookup's writes, its issue included, fit a thread's share of the
/// TMU's input queue, and what it returns its share of the output queue.
#[test]
fn a_lookup_fits_its_thread_s_share_of_the_tmu_s_queues() {
    let wrtmuc = || sig(Signals::WRTMUC, None);
    let five = [
        wrtmuc(),
        wrtmuc(),
        mov(magic(Magic::Tmut), 0, Cond::Always),
        mov(magic(Magic::Tmui), 0, Cond::Always),
        mov(magic(Magic::Tmub), 0, Cond::Always),
        mov(magic(Magic::Tmuoff), 0, Cond::Always),
        mov(magic(Magic::Tmuslod), 0, Cond::Always),
    ];
    let on = |threads| {
        admit(
            &lookup(&five, sample_config(0b1, false), 1, threads),
            &layout(ONE_BINDING),
        )
    };
    assert_eq!(on(Threads::Four), Err(Refusal::Queue(6)));
    assert_eq!(on(Threads::Two), Ok(()));
    let twice = [
        wrtmuc(),
        wrtmuc(),
        mov(magic(Magic::Tmusf), 0, Cond::Always),
        wrtmuc(),
        wrtmuc(),
        mov(magic(Magic::Tmusf), 0, Cond::Always),
    ];
    let mut config = fetch_config(0b1111);
    config.extend(fetch_config(0b1));
    assert_eq!(lookup_verdict(&twice, config, 5), Err(Refusal::Queue(5)));
}

/// A configuration word names a record of its kind, and each record a
/// descriptor the program's bindings hold.
#[test]
fn a_configuration_word_names_a_record_of_its_kind() {
    let check = |uniforms: Vec<Uniform>| {
        let p = lookup(&[], uniforms, 0, Threads::Four);
        admit(&p, &layout(ONE_BINDING))
    };
    assert_eq!(
        check(vec![Uniform::Texture {
            record: 1,
            words: 1
        }]),
        Err(Refusal::Entry(0)),
        "a texture word naming a sampler's record"
    );
    assert_eq!(
        check(vec![Uniform::Sampler {
            record: 0,
            halves: false,
            quads: false,
        }]),
        Err(Refusal::Entry(0))
    );
    assert_eq!(
        check(vec![Uniform::Texture {
            record: 0,
            words: 0x10
        }]),
        Err(Refusal::Entry(0)),
        "a fifth word"
    );
    let mut past = lookup(&[], Vec::new(), 0, Threads::Four);
    past.records[0].element = 1;
    assert_eq!(admit(&past, &layout(ONE_BINDING)), Err(Refusal::Layout));
}
