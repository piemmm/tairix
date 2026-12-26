//! What a program takes from one lane to another (`plans/GPU.md` GP9.10): a
//! lane the hardware never started, or gave nothing, may hold another
//! context's, so each rule is broken by one instruction of a program otherwise
//! admitted.

use alloc::vec;
use alloc::vec::Vec;

use super::draw_tests::{fragments, placed, placing, shaded, vertices, NOWHERE};
use super::tests::{
    branch, end, last_switch, layout, magic, mov, multiply, nop, op, program, rf, sig, test,
    Operand,
};
use super::{admit, Refusal};
use crate::program::{ComputeForm, Form, Program, Setting, Uniform};
use crate::qpu::{
    AddOp, Alu, BranchCond, Cond, CondField, Dest, Flags, Input, Instruction, Magic, MulOp, Mux,
    Push, ReadB, Rotation, Signals, Slot, Update,
};

/// A workgroup's invocations, and whether it shares its batch with no other.
type Held = (u32, bool);

/// One starting five of its batch's lanes, and one starting every one.
const PART: Held = (5, true);
const FULL: Held = (16, false);

/// A branch's own step back over the entry of the stream it is.
const BACK_ONE: Uniform = Uniform::Constant((-4i32).cast_unsigned());

const R1: Dest = Dest::Magic(Magic::R1);
const R2: Dest = Dest::Magic(Magic::R2);
const SPREAD: Dest = Dest::Magic(Magic::R5rep);

/// Whether `code` and then the end, its thread in one segment or not, is
/// admitted for workgroups of `held` with `uniforms` for its stream.
fn verdict_of(
    (size, apart): Held,
    code: &[Instruction],
    single: bool,
    uniforms: Vec<Uniform>,
) -> Result<(), Refusal> {
    let program = Program {
        single_segment: single,
        form: Form::Compute(ComputeForm {
            workgroup_size: [size, 1, 1],
            workgroup_bytes: 0,
            apart,
        }),
        ..program(&[code, &end()].concat(), uniforms)
    };
    admit(&program, &Setting::Compute([size, 1, 1]), &layout(&[]))
}

/// The same of a thread in one segment, each uniform it loads a constant.
fn verdict(held: Held, code: &[Instruction]) -> Result<(), Refusal> {
    let loads =
        |inst: &&Instruction| matches!(inst, Instruction::Alu(alu) if alu.uniform_reads() > 0);
    let loaded = code.iter().filter(loads).count();
    verdict_of(held, code, true, vec![Uniform::Constant(0); loaded])
}

/// `dest` written `from` rotated by `by`.
fn rotating(dest: Dest, from: Mux, by: Rotation) -> Alu {
    Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot {
            op: MulOp::Mov,
            dest: Some(dest),
            pack: crate::qpu::Pack::None,
            a: Some(Input::from(from)),
            b: None,
        },
        raddr_a: rf(0),
        raddr_b: ReadB::Rotate(by),
        signals: Signals::ROT,
        cond: CondField::Flags(Flags::NONE),
    }
}

fn up(lanes: u8) -> Rotation {
    Rotation::up(lanes).expect("so many lanes")
}

/// `r2` written `r1`'s lanes, each three up.
pub(super) fn rotated() -> Instruction {
    Instruction::Alu(rotating(R2, Mux::R1, up(3)))
}

/// Register `r` in `r1`, by the add ALU.
fn held(r: u8) -> Instruction {
    let from = Some(Operand::Rf(r));
    op(AddOp::Or, Some(R1), from, from)
}

/// A uniform in register `r`.
fn uniform(r: u8) -> Instruction {
    sig(Signals::LDUNIFRF, Some(Dest::Reg(rf(r))))
}

/// Flag A pushed from whether each lane covers nothing.
pub(super) fn uncovered(push: Push, update: Update) -> Instruction {
    let mut inst = op(AddOp::Msf, NOWHERE, None, None);
    if let Instruction::Alu(alu) = &mut inst {
        alu.cond = CondField::Flags(Flags {
            add_push: push,
            add_update: update,
            ..Flags::NONE
        });
    }
    inst
}

/// Flag A updated from register `r`'s being nought.
fn updated(r: u8, update: Update) -> Instruction {
    let mut inst = test(r);
    if let Instruction::Alu(alu) = &mut inst {
        alu.cond = CondField::Flags(Flags {
            mul_update: update,
            ..Flags::NONE
        });
    }
    inst
}

/// `r1` written the rest of register `r`'s product, its part in rtop.
fn whole(r: u8) -> Instruction {
    let mut inst = multiply(MulOp::UMul24, r);
    if let Instruction::Alu(alu) = &mut inst {
        alu.mul.dest = Some(R1);
    }
    inst
}

/// `r1` written register `r` by the lanes `cond` holds in.
fn chosen(r: u8, cond: Cond) -> Instruction {
    mov(R1, r, cond)
}

/// The first lane flag A is set in.
fn first() -> Instruction {
    op(AddOp::FlaFirst, Some(R2), None, None)
}

/// An ALU's write of `r5` copies each quad's first lane to its others, so none
/// is admitted; `r5rep` gives every lane the first's, whole.
#[test]
fn r5_is_written_by_a_uniform_s_load_or_spread_whole_and_no_other_way() {
    let r5 = magic(Magic::R5);
    let from = Some(Operand::Rf(0));
    for (name, inst) in [
        ("the add ALU", op(AddOp::Or, Some(r5), from, from)),
        ("the multiply ALU", mov(r5, 0, Cond::Always)),
        ("some lanes", mov(r5, 0, Cond::IfA)),
        ("a uniform named", sig(Signals::LDUNIFRF, Some(r5))),
        ("the TMU's word", sig(Signals::LDTMU, Some(r5))),
        ("a uniform spread", sig(Signals::LDUNIFRF, Some(SPREAD))),
        ("a spread by some lanes", mov(SPREAD, 0, Cond::IfA)),
    ] {
        assert_eq!(
            verdict(FULL, &[test(0), inst]),
            Err(Refusal::Operation(1)),
            "{name}"
        );
    }
    for whole in [
        op(AddOp::Or, Some(SPREAD), from, from),
        mov(SPREAD, 0, Cond::Always),
        sig(Signals::LDUNIF, None),
    ] {
        assert_eq!(verdict(FULL, &[test(0), whole]), Ok(()));
    }
}

/// A rotation is an accumulator's but `r5`, by so many lanes, moved whole.
#[test]
fn a_rotation_moves_a_whole_accumulator_by_so_many_lanes() {
    let given = |alu| verdict(FULL, &[test(0), held(0), nop(), Instruction::Alu(alu)]);
    for lanes in 1..16 {
        for dest in [Dest::Reg(rf(5)), R1, SPREAD] {
            assert_eq!(given(rotating(dest, Mux::R1, up(lanes))), Ok(()));
        }
    }
    let plain = rotating(R2, Mux::R1, up(3));
    let with = |flags| Alu {
        cond: CondField::Flags(flags),
        ..plain
    };
    let mul = |op, a| Alu {
        mul: Slot { op, a, ..plain.mul },
        ..plain
    };
    for (name, alu) in [
        (
            "by some lanes",
            with(Flags {
                mul_cond: Cond::IfA,
                ..Flags::NONE
            }),
        ),
        (
            "pushing a flag",
            with(Flags {
                mul_push: Push::Z,
                ..Flags::NONE
            }),
        ),
        (
            "updating one",
            with(Flags {
                mul_update: Update::AndZ,
                ..Flags::NONE
            }),
        ),
        ("another operation's", mul(MulOp::FMov, plain.mul.a)),
        ("a register's", mul(MulOp::Mov, Some(Input::from(Mux::A)))),
        ("r5's", mul(MulOp::Mov, Some(Input::from(Mux::R5)))),
        ("by what r5 holds", rotating(R2, Mux::R1, Rotation::BY_R5)),
        (
            "of nothing",
            Alu {
                mul: Slot::<MulOp>::NOP,
                ..plain
            },
        ),
    ] {
        assert_eq!(given(alu), Err(Refusal::Operation(3)), "{name}");
    }
}

/// The instruction after a write would rotate some lanes of what it wrote as
/// they were, however it was written and on any path to it.
#[test]
fn an_accumulator_is_never_rotated_straight_after_a_write_of_it() {
    let into = |dest| sig(Signals::LDUNIFRF, Some(dest));
    let again = Instruction::Alu(rotating(Dest::Reg(rf(5)), Mux::R2, up(1)));
    for (name, code, expected) in [
        (
            "the add ALU's",
            vec![held(0), rotated()],
            Err(Refusal::Sequence(1)),
        ),
        (
            "the add ALU's, one between",
            vec![held(0), nop(), rotated()],
            Ok(()),
        ),
        (
            "the multiply ALU's",
            vec![mov(R1, 0, Cond::Always), rotated()],
            Err(Refusal::Sequence(1)),
        ),
        (
            "the multiply ALU's, one between",
            vec![mov(R1, 0, Cond::Always), nop(), rotated()],
            Ok(()),
        ),
        (
            "a signal's",
            vec![into(R1), rotated()],
            Err(Refusal::Sequence(1)),
        ),
        (
            "a signal's, one between",
            vec![into(R1), nop(), rotated()],
            Ok(()),
        ),
        (
            "another accumulator's between",
            vec![held(0), mov(R2, 0, Cond::Always), rotated()],
            Ok(()),
        ),
        (
            "a rotation's",
            vec![held(0), nop(), rotated(), again],
            Err(Refusal::Sequence(3)),
        ),
    ] {
        assert_eq!(verdict(FULL, &code), expected, "{name}");
    }
    // Round a loop whose last instruction writes what its first rotates.
    let round = |late: [Instruction; 2]| {
        let mut code = vec![
            held(0),
            nop(),
            rotated(),
            test(0),
            branch(BranchCond::AnyA, -6),
            nop(),
        ];
        code.extend(late);
        verdict_of(FULL, &code, true, vec![BACK_ONE])
    };
    let write = mov(R1, 0, Cond::Always);
    assert_eq!(round([write, nop()]), Ok(()));
    assert_eq!(round([nop(), write]), Err(Refusal::Sequence(2)));
}

/// What a workgroup leaving lanes unstarted takes across them it made in every
/// one: a uniform's, a lane's number, whatever it computes of those. What the
/// hardware gave the rest, and whatever is computed of it, is its own where
/// its every lane was started alone.
#[test]
fn only_what_the_program_made_in_every_lane_crosses_them() {
    let sum = |a, b| {
        op(
            AddOp::Add,
            Some(R1),
            Some(Operand::Rf(a)),
            Some(Operand::Acc(b)),
        )
    };
    let numbered = |lane| op(lane, Some(R1), None, None);
    let small = op(
        AddOp::Or,
        Some(R1),
        Some(Operand::Imm(1)),
        Some(Operand::Imm(1)),
    );
    // Each leaves its value in `r1`, written by the add ALU.
    let made: [(&str, Vec<Instruction>); 6] = [
        ("a uniform's", vec![uniform(5), held(5)]),
        ("a lane's number", vec![numbered(AddOp::Eidx)]),
        ("a thread's", vec![numbered(AddOp::Tidx)]),
        ("a coverage", vec![numbered(AddOp::Msf)]),
        ("an immediate's", vec![small]),
        ("their sum", vec![uniform(5), held(5), sum(5, Mux::R1)]),
    ];
    let given: [(&str, Vec<Instruction>); 3] = [
        ("the payload", vec![held(0)]),
        ("a sum of it", vec![uniform(5), held(5), sum(0, Mux::R1)]),
        (
            "a copy of it",
            vec![mov(Dest::Reg(rf(5)), 0, Cond::Always), held(5)],
        ),
    ];
    let spread = [
        op(
            AddOp::Or,
            Some(SPREAD),
            Some(Operand::Acc(Mux::R1)),
            Some(Operand::Acc(Mux::R1)),
        ),
        rotated(),
        Instruction::Alu(rotating(SPREAD, Mux::R1, up(3))),
    ];
    for cross in spread {
        for (name, code) in &made {
            let code = [&code[..], &[nop(), cross]].concat();
            assert_eq!(verdict(PART, &code), Ok(()), "{name}");
        }
        for (name, code) in &given {
            let at = code.len() + 1;
            let code = [&code[..], &[nop(), cross]].concat();
            assert_eq!(verdict(PART, &code), Err(Refusal::Crossing(at)), "{name}");
            assert_eq!(verdict(FULL, &code), Ok(()), "{name}, every lane started");
        }
    }
    // By the multiply ALU, and the partial product it leaves.
    let by_mul = mov(SPREAD, 0, Cond::Always);
    assert_eq!(verdict(PART, &[by_mul]), Err(Refusal::Crossing(0)));
    let product = |low: u8, high: u8| {
        let code = [
            uniform(5),
            multiply(MulOp::MultOp, low),
            whole(high),
            nop(),
            rotated(),
        ];
        verdict(PART, &code)
    };
    assert_eq!(product(5, 5), Ok(()));
    assert_eq!(product(0, 5), Err(Refusal::Crossing(4)));
    assert_eq!(product(5, 0), Err(Refusal::Crossing(4)));
}

/// The TMU gives a lane it was not asked by whatever it last held.
#[test]
fn what_the_tmu_loads_crosses_only_where_every_lane_asked() {
    let mut code = vec![
        mov(magic(Magic::Tmua), 0, Cond::Always),
        sig(Signals::THRSW, None),
        nop(),
        nop(),
        sig(Signals::LDTMU, Some(Dest::Reg(rf(5)))),
        held(5),
        nop(),
        rotated(),
    ];
    code.extend(last_switch());
    let verdict = |held| verdict_of(held, &code, false, Vec::new());
    assert_eq!(verdict(FULL), Ok(()));
    assert_eq!(verdict(PART), Err(Refusal::Crossing(7)));
}

/// Lanes never started are written over by a flag telling them from the rest,
/// and by none that what is left in them decides.
#[test]
fn a_lane_never_started_is_told_from_the_rest_by_its_coverage() {
    let told = uncovered(Push::Z, Update::None);
    // An identity in every lane, then what those `cond` holds in have.
    let run = |flags: &[Instruction], r, cond| {
        let mut code = vec![uniform(5), uniform(6), held(5)];
        code.extend(flags);
        code.extend([chosen(r, cond), nop(), rotated()]);
        let at = code.len() - 1;
        let verdict = verdict(PART, &code);
        assert!(
            matches!(verdict, Ok(()) | Err(Refusal::Crossing(_))),
            "{verdict:?}"
        );
        assert!(verdict.is_ok() || verdict == Err(Refusal::Crossing(at)));
        verdict.is_ok()
    };
    assert!(run(&[told], 0, Cond::IfNa), "those started");
    assert!(!run(&[told], 0, Cond::IfA), "those not");
    assert!(run(&[told], 6, Cond::IfA), "the program's own in those not");
    // Chosen by what a lane holds, whoever's it is: the choice tells it.
    assert!(!run(&[test(0)], 6, Cond::IfA));
    assert!(run(&[test(5)], 6, Cond::IfA));
    assert!(!run(&[test(5)], 0, Cond::IfA));
    // Held to the lanes started, either way round.
    let held_to = uncovered(Push::None, Update::AndNz);
    assert!(run(&[test(0), held_to], 0, Cond::IfA));
    assert!(!run(&[test(0), held_to], 0, Cond::IfNa));
    assert!(run(&[told, updated(0, Update::NorNz)], 0, Cond::IfA));
    assert!(!run(&[told, updated(0, Update::AndNz)], 0, Cond::IfNa));
    // Over what was never the program's own, a write of some lanes leaves it so.
    let over = [held(0), told, chosen(5, Cond::IfNa), nop(), rotated()];
    let code = [&[uniform(5)], &over[..]].concat();
    assert_eq!(verdict(PART, &code), Err(Refusal::Crossing(5)));
}

/// The first lane of a flag is one the program chose: a flag holding what was
/// left in a lane never started could name it.
#[test]
fn the_first_lane_of_a_flag_is_one_the_program_chose() {
    let told = uncovered(Push::Z, Update::None);
    let narrowed = uncovered(Push::None, Update::AndNz);
    for (name, flags, own) in [
        ("the payload's", vec![test(0)], false),
        ("a uniform's", vec![uniform(5), test(5)], true),
        ("the coverage's", vec![told], true),
        ("the payload's, narrowed", vec![test(0), narrowed], true),
        (
            "the coverage's, by the payload",
            vec![told, updated(0, Update::NorNz)],
            true,
        ),
        (
            "one widened by the payload",
            vec![uniform(5), test(5), updated(0, Update::NorNz)],
            false,
        ),
    ] {
        let at = flags.len();
        let code = [&flags[..], &[first()]].concat();
        let refused = Err(Refusal::Crossing(at));
        assert_eq!(
            verdict(PART, &code),
            if own { Ok(()) } else { refused },
            "{name}"
        );
        assert_eq!(verdict(FULL, &code), Ok(()), "{name}, every lane started");
    }
    assert_eq!(verdict(FULL, &[first()]), Err(Refusal::Undefined(0)));
}

/// Where paths meet, what crosses is the program's own on every one of them,
/// whichever is walked first.
#[test]
fn what_crosses_is_the_program_s_own_on_every_path() {
    let told = uncovered(Push::Z, Update::None);
    let held_to = uncovered(Push::None, Update::AndNz);
    let into = |r| mov(Dest::Reg(rf(5)), r, Cond::Always);
    let part = |r| multiply(MulOp::MultOp, r);
    let over = |cond| vec![held(5), chosen(0, cond), nop(), rotated()];
    // What one path does and another, and what both then do.
    for (name, own, given, then) in [
        (
            "a register",
            [into(5); 2],
            [nop(), into(0)],
            vec![held(5), nop(), rotated()],
        ),
        ("a flag", [nop(), test(5)], [nop(), test(0)], vec![first()]),
        (
            "one set in lanes covering something",
            [test(5), held_to],
            [nop(), test(5)],
            over(Cond::IfA),
        ),
        (
            "one clear in them",
            [nop(), told],
            [nop(), test(5)],
            over(Cond::IfNa),
        ),
        (
            "a partial product",
            [nop(), part(5)],
            [nop(), part(0)],
            vec![whole(5), nop(), rotated()],
        ),
    ] {
        let met = |one: [Instruction; 2], other: [Instruction; 2]| {
            let apart = [nop(); 3];
            let code = [
                &[uniform(5), test(5), branch(BranchCond::AnyA, 6)],
                &apart[..],
                &one,
                &[branch(BranchCond::Always, 2)],
                &apart,
                &other,
                &then,
            ]
            .concat();
            let uniforms = vec![Uniform::Constant(0), Uniform::Constant(0), BACK_ONE];
            let refused = Err(Refusal::Crossing(code.len() - 1));
            (verdict_of(PART, &code, true, uniforms), refused)
        };
        assert_eq!(met(own, own).0, Ok(()), "{name}");
        for (verdict, refused) in [met(own, given), met(given, own)] {
            assert_eq!(verdict, refused, "{name}");
        }
    }
}

/// A batch holding several workgroups' lanes has none of them read another's.
#[test]
fn no_lane_reads_another_where_workgroups_share_a_batch() {
    let codes = [
        [uniform(5), held(5), nop(), rotated()],
        [uniform(5), test(5), nop(), first()],
        [uniform(5), nop(), nop(), mov(SPREAD, 5, Cond::Always)],
    ];
    for (size, apart, together) in [
        (5, false, false),
        (8, false, false),
        (5, true, true),
        (8, true, true),
        // No two of more than half a batch share one.
        (9, false, true),
        (24, false, true),
    ] {
        for code in codes {
            let expected = if together {
                Ok(())
            } else {
                Err(Refusal::Operation(3))
            };
            assert_eq!(verdict((size, apart), &code), expected, "{size}, {apart}");
        }
    }
}

/// A row of the VPM holds a vertex's in the lanes given one, and another
/// batch's in the rest.
#[test]
fn a_vertex_s_row_crosses_nothing_until_the_lanes_given_none_are_written_over() {
    let crossing = |run: &[Instruction]| {
        let mut code = placed();
        code.splice(1..1, run.iter().copied());
        vertices(&code, Vec::new(), placing())
    };
    let small = |dest| {
        let one = Some(Operand::Imm(1));
        op(AddOp::Or, Some(dest), one, one)
    };
    assert_eq!(
        crossing(&[held(5), nop(), rotated()]),
        Err(Refusal::Crossing(3)),
        "its number"
    );
    let told = uncovered(Push::Z, Update::None);
    let over = [small(R1), told, chosen(5, Cond::IfNa), nop(), rotated()];
    assert_eq!(crossing(&over), Ok(()));
}

/// Where a pixel lies, and which way its primitive faces, are what the hardware
/// gave its lane.
#[test]
fn a_pixel_s_place_crosses_nothing_until_the_lanes_given_none_are_written_over() {
    let told = uncovered(Push::Z, Update::None);
    for place in [AddOp::FxCd, AddOp::FyCd, AddOp::Revf] {
        let given = |dest| op(place, Some(dest), None, None);
        let verdict = |run: &[Instruction]| fragments(&shaded(run), Vec::new());
        assert_eq!(
            verdict(&[given(R1), nop(), rotated()]),
            Err(Refusal::Crossing(2)),
            "{place:?}"
        );
        let over = [
            given(Dest::Reg(rf(5))),
            op(AddOp::Eidx, Some(R1), None, None),
            told,
            chosen(5, Cond::IfNa),
            nop(),
            rotated(),
        ];
        assert_eq!(verdict(&over), Ok(()), "{place:?}");
    }
}

/// A mask of samples taken from another lane covers what this one was never
/// given, and a flag of the coverage says nothing of it once that is narrowed.
#[test]
fn a_coverage_is_its_own_lane_s_and_its_flags_the_coverage_s_as_it_stands() {
    let covered = op(AddOp::Msf, Some(R1), None, None);
    let narrow = |to| op(AddOp::SetMsf, NOWHERE, Some(Operand::Acc(to)), None);
    let verdict = |run: &[Instruction], read: usize| {
        fragments(&shaded(run), vec![Uniform::Constant(0); read])
    };
    let copy = op(
        AddOp::And,
        Some(R2),
        Some(Operand::Acc(Mux::R1)),
        Some(Operand::Acc(Mux::R1)),
    );
    assert_eq!(verdict(&[covered, copy, narrow(Mux::R2)], 0), Ok(()));
    assert_eq!(
        verdict(&[covered, nop(), rotated(), narrow(Mux::R2)], 0),
        Err(Refusal::Coverage(3))
    );
    let spread = op(
        AddOp::And,
        Some(SPREAD),
        Some(Operand::Acc(Mux::R1)),
        Some(Operand::Acc(Mux::R1)),
    );
    assert_eq!(
        verdict(&[covered, spread, narrow(Mux::R5)], 0),
        Err(Refusal::Coverage(2))
    );
    // The lanes covering something before a narrowing are not those after.
    let told = uncovered(Push::Z, Update::None);
    let none = op(AddOp::SetMsf, NOWHERE, Some(Operand::Imm(0)), None);
    let deep = |between| {
        verdict(
            &[
                uniform(5),
                held(5),
                told,
                between,
                chosen(2, Cond::IfNa),
                nop(),
                rotated(),
            ],
            1,
        )
    };
    assert_eq!(deep(nop()), Ok(()), "a fragment's depth");
    assert_eq!(deep(none), Err(Refusal::Crossing(6)));
}
