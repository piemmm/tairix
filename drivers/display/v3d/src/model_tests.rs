//! What the model makes of 16-bit operands, results and accesses, and of what
//! crosses lanes, each asked of it by an instruction written out.

use alloc::vec;
use alloc::vec::Vec;

use super::{run, Fault, Lanes, Memory, Reach, Supply, N, UNGIVEN};
use crate::admit::tests::{branch, end, magic, mov, nop, op, program, rf, sig, together, Operand};
use crate::program::{ComputeForm, Form, Threads, Uniform};
use crate::qpu::{
    AddOp, Alu, BranchCond, Cond, CondField, Dest, Flags, Input, Instruction, Magic, MulOp, Mux,
    Pack, Push, ReadB, Rotation, Signals, Slot, Unpack,
};
use crate::texture::{AccessType, ACCESS_OP, ACCESS_PAST, ACCESS_PER_LANE, ACCESS_TYPE};

/// `rf(r)` given the next word of the stream.
fn given(r: u8) -> Instruction {
    sig(Signals::LDUNIFRF, Some(Dest::Reg(rf(r))))
}

/// `fadd rf(6), rf(5), rf(5)`, its result packed as `pack` says and each
/// operand unpacked as `unpack` does.
fn doubled(pack: Pack, unpack: [Unpack; 2], push: Push) -> Instruction {
    let [a, b] = unpack.map(|unpack| {
        Some(Input {
            mux: Mux::A,
            unpack,
        })
    });
    Instruction::Alu(Alu {
        add: Slot {
            op: AddOp::FAdd,
            dest: Some(Dest::Reg(rf(6))),
            pack,
            a,
            b,
        },
        mul: Slot::<MulOp>::NOP,
        raddr_a: rf(5),
        raddr_b: ReadB::Reg(rf(0)),
        signals: Signals::NONE,
        cond: CondField::Flags(Flags {
            add_push: push,
            ..Flags::NONE
        }),
    })
}

/// What `rf(6)`, holding `held`, does once `inst` ran over `rf(5)` holding
/// `word`.
fn after(inst: Instruction, word: u32, held: u32) -> Result<u32, Fault> {
    let mut code = vec![
        given(5),
        given(6),
        given(7),
        inst,
        mov(magic(Magic::Tmud), 6, Cond::Always),
        mov(magic(Magic::Tmua), 7, Cond::Always),
    ];
    code.extend(end());
    let mut memory = Memory { words: vec![0; 32] };
    ran(&code, &[word, held, 0x40], &mut memory)?;
    Ok(memory.words[0x10])
}

fn ran(code: &[Instruction], stream: &[u32], memory: &mut Memory) -> Result<(), Fault> {
    let stream: Vec<Uniform> = stream.iter().copied().map(Uniform::Constant).collect();
    let supply = Supply {
        workgroups: [1, 1, 1],
        ..Supply::default()
    };
    run(&program(code, stream), memory, &supply)
}

/// A half is the single it is as an operand, whichever half of its register it
/// lies in, and a result packed into one half leaves the other, rounded to the
/// nearest and a tie to even.
#[test]
fn a_half_is_read_and_written_in_its_own_half_of_a_register() {
    // Two in the high half, one in the low.
    const PAIR: u32 = 0x4000_3c00;
    const HELD: u32 = 0xaaaa_bbbb;
    let (low, high) = (Unpack::L, Unpack::H);
    let sum = |pack, unpack| after(doubled(pack, unpack, Push::None), PAIR, HELD);
    assert_eq!(sum(Pack::L, [low, high]), Ok(0xaaaa_4200));
    assert_eq!(sum(Pack::H, [high, low]), Ok(0x4200_bbbb));
    assert_eq!(sum(Pack::None, [low, low]), Ok(2.0f32.to_bits()));
    assert_eq!(sum(Pack::None, [high, high]), Ok(4.0f32.to_bits()));
    // Twice each is a tie between two halves, the even one below, then above.
    let whole = [Unpack::None; 2];
    for (single, half) in [
        (1.0 + 1.0 / 2048.0, 0x4000),
        (1.0 + 3.0 / 2048.0, 0x4002),
        (-1.0 - 3.0 / 2048.0, 0xc002),
    ] {
        let single: f32 = single;
        let packed = doubled(Pack::L, whole, Push::None);
        assert_eq!(
            after(packed, single.to_bits(), HELD),
            Ok(0xaaaa_0000 | half),
            "twice {single}"
        );
    }
    // What a flag is of a half no reference says.
    let flagged = doubled(Pack::L, whole, Push::N);
    assert_eq!(after(flagged, PAIR, HELD), Err(Fault::Unmodelled(3)));
}

/// An access of two bytes reads them into a word's low half, its high one
/// clear, and writes a word's low half alone, each on two bytes' boundary.
#[test]
fn an_access_of_two_bytes_moves_a_word_s_low_half() {
    const AT: u32 = 0x50;
    let config = ACCESS_PAST
        | ACCESS_OP.put(15)
        | ACCESS_PER_LANE.mask()
        | ACCESS_TYPE.put(AccessType::Half.code());
    let access = |store: bool, at: u32| {
        let mut code = vec![given(5), given(7)];
        if store {
            code.push(mov(magic(Magic::Tmud), 5, Cond::Always));
        }
        code.push(mov(magic(Magic::Tmuau), 7, Cond::Always));
        if !store {
            code.push(sig(Signals::LDTMU, Some(Dest::Reg(rf(6)))));
        }
        // What it loaded, or was given to store, goes to the word after next.
        let held = if store { 5 } else { 6 };
        code.extend([
            given(7),
            mov(magic(Magic::Tmud), held, Cond::Always),
            mov(magic(Magic::Tmua), 7, Cond::Always),
        ]);
        code.extend(end());
        let mut memory = Memory { words: vec![0; 32] };
        memory.words[(AT / 4) as usize] = 0x8001_7fff;
        let ran = ran(&code, &[0xdead_beef, at, config, AT + 8], &mut memory);
        ran.map(|()| {
            let word = (AT / 4) as usize;
            (memory.words[word], memory.words[word + 2])
        })
    };
    assert_eq!(access(false, AT), Ok((0x8001_7fff, 0x7fff)));
    assert_eq!(access(false, AT + 2), Ok((0x8001_7fff, 0x8001)));
    let left = |at| access(true, at).map(|(word, _)| word);
    assert_eq!(left(AT), Ok(0x8001_beef));
    assert_eq!(left(AT + 2), Ok(0xbeef_7fff));
    assert_eq!(left(AT + 1), Err(Fault::Memory(3)));
}

/// An access of several words stays in the block of sixteen bytes it starts in,
/// coming round to its start past its end, loading and storing alike.
#[test]
fn an_access_of_several_words_comes_round_in_its_block() {
    // `count` words from `from` stored at `to`.
    let moved = |ty: AccessType, count: u8, (from, to): (u32, u32)| {
        let config =
            ACCESS_PAST | ACCESS_OP.put(15) | ACCESS_PER_LANE.mask() | ACCESS_TYPE.put(ty.code());
        let held = 10..10 + count;
        let mut code = vec![given(7), mov(magic(Magic::Tmuau), 7, Cond::Always)];
        code.extend(
            held.clone()
                .map(|r| sig(Signals::LDTMU, Some(Dest::Reg(rf(r))))),
        );
        code.push(given(8));
        code.extend(held.map(|r| mov(magic(Magic::Tmud), r, Cond::Always)));
        code.push(mov(magic(Magic::Tmuau), 8, Cond::Always));
        code.extend(end());
        let mut program = program(
            &code,
            [from, config, to, config].map(Uniform::Constant).to_vec(),
        );
        program.threads = Threads::Two;
        let supply = Supply {
            workgroups: [1, 1, 1],
            ..Supply::default()
        };
        let mut memory = Memory {
            words: vec![0, 0, 0, 0, 10, 11, 12, 13, 0, 0, 0, 0],
        };
        run(&program, &mut memory, &supply).expect("ran");
        memory.words[8..].to_vec()
    };
    let (three, four) = (AccessType::Three, AccessType::Four);
    assert_eq!(moved(three, 3, (16, 32)), [10, 11, 12, 0]);
    assert_eq!(moved(three, 3, (24, 32)), [12, 13, 10, 0], "loaded");
    assert_eq!(moved(three, 3, (16, 40)), [12, 0, 10, 11], "stored");
    assert_eq!(moved(four, 4, (16, 32)), [10, 11, 12, 13]);
    assert_eq!(moved(four, 4, (28, 36)), [12, 13, 10, 11]);
}

/// Memory ends where its words do, and its addresses do.
#[test]
fn a_byte_past_the_last_is_not_reached() {
    let mut memory = Memory {
        words: vec![0x0403_0201],
    };
    let mut held = [0; 2];
    assert_eq!(memory.load_bytes(2, &mut held), Some(()));
    assert_eq!(held, [3, 4]);
    for address in [3, u32::MAX - 1, u32::MAX] {
        assert_eq!(memory.load_bytes(address, &mut held), None);
        assert_eq!(memory.store_bytes(address, &held), None);
    }
}

/// `mov dest, from`, rotated up by `up` lanes, or as it lies where that is
/// none, written where `cond` holds.
fn moved(dest: Dest, from: Mux, up: u8, cond: Cond) -> Instruction {
    let rotation = Rotation::up(up);
    Instruction::Alu(Alu {
        add: Slot::<AddOp>::NOP,
        mul: Slot {
            op: MulOp::Mov,
            dest: Some(dest),
            pack: Pack::None,
            a: Some(Input::from(from)),
            b: None,
        },
        raddr_a: rf(0),
        raddr_b: rotation.map_or(ReadB::Reg(rf(0)), ReadB::Rotate),
        signals: if rotation.is_some() {
            Signals::ROT
        } else {
            Signals::NONE
        },
        cond: CondField::Flags(Flags {
            mul_cond: cond,
            ..Flags::NONE
        }),
    })
}

const NOT_ALWAYS: Cond = Cond::IfA;

/// What `code` leaves each lane of `r1` holding in a workgroup of `started`
/// invocations, zero in one never started, which stores nothing.
fn lanes(started: u32, code: &[Instruction]) -> Result<Lanes, Fault> {
    let acc = |mux| Some(Operand::Acc(mux));
    let mut whole = code.to_vec();
    whole.extend([
        mov_acc(Dest::Reg(rf(6)), Mux::R1),
        op(AddOp::Eidx, Some(magic(Magic::R2)), None, None),
        op(
            AddOp::Shl,
            Some(magic(Magic::R2)),
            acc(Mux::R2),
            Some(Operand::Imm(2)),
        ),
        mov(magic(Magic::Tmud), 6, Cond::Always),
        mov_acc(magic(Magic::Tmua), Mux::R2),
    ]);
    whole.extend(end());
    let mut program = program(&whole, Vec::new());
    program.form = Form::Compute(ComputeForm {
        workgroup_size: [started, 1, 1],
        workgroup_bytes: 0,
        apart: true,
    });
    let supply = Supply {
        workgroups: [1, 1, 1],
        ..Supply::default()
    };
    let mut memory = Memory { words: vec![0; N] };
    run(&program, &mut memory, &supply)?;
    Ok(core::array::from_fn(|lane| memory.words[lane]))
}

/// `mov dest, from`, as it lies, in every lane.
fn mov_acc(dest: Dest, from: Mux) -> Instruction {
    moved(dest, from, 0, Cond::Always)
}

/// `from` by its number: each lane's index and one more, so none is nought; and
/// an instruction more, that it may be rotated by the next.
fn numbered(dest: Magic) -> [Instruction; 3] {
    [
        op(AddOp::Eidx, Some(magic(dest)), None, None),
        op(
            AddOp::Add,
            Some(magic(dest)),
            Some(Operand::Acc(match dest {
                Magic::R0 => Mux::R0,
                _ => Mux::R3,
            })),
            Some(Operand::Imm(1)),
        ),
        nop(),
    ]
}

/// Lane `lane`'s number where every lane holds the one `down` below it, round
/// past the first to the last.
fn number(lane: usize, down: usize) -> u32 {
    u32::try_from((lane + N - down) % N + 1).expect("small")
}

/// A rotation moves each lane's value up so many lanes, past the last to the
/// first, down as many being up the rest; and the add operation issued beside
/// one reads its own lanes.
#[test]
fn a_rotation_moves_values_up_the_lanes_and_leaves_the_add_alu_its_own() {
    for up in 1..=15 {
        let mut code = numbered(Magic::R0).to_vec();
        code.push(moved(magic(Magic::R1), Mux::R0, up, Cond::Always));
        let expected = core::array::from_fn(|lane| number(lane, up.into()));
        assert_eq!(lanes(16, &code), Ok(expected), "up {up}");
        // `r1` its own number beside its neighbour's rotated into `r2`.
        let mut code = numbered(Magic::R0).to_vec();
        let own = op(
            AddOp::Or,
            Some(magic(Magic::R1)),
            Some(Operand::Acc(Mux::R0)),
            Some(Operand::Acc(Mux::R0)),
        );
        let neighbours = moved(magic(Magic::R2), Mux::R0, up, Cond::Always);
        code.push(together(own, neighbours));
        let expected = core::array::from_fn(|lane| number(lane, 0));
        assert_eq!(lanes(16, &code), Ok(expected), "beside one up {up}");
    }
    // Fifteen down is one up.
    let mut down = moved(magic(Magic::R1), Mux::R0, 1, Cond::Always);
    if let Instruction::Alu(alu) = &mut down {
        alu.raddr_b = ReadB::Rotate(Rotation::new(17).expect("down by fifteen"));
    }
    let mut code = numbered(Magic::R0).to_vec();
    code.push(down);
    let expected = core::array::from_fn(|lane| number(lane, 1));
    assert_eq!(lanes(16, &code), Ok(expected));
}

/// A rotation of what the instruction before wrote, however it did, is a fault,
/// and so is what no reference shows of one: by `r5`, of the register file, or
/// of any operation but a move.
#[test]
fn a_rotation_too_soon_or_that_no_reference_shows_is_a_fault() {
    let by_three = moved(magic(Magic::R1), Mux::R3, 3, Cond::Always);
    let copied = mov_acc(magic(Magic::R3), Mux::R0);
    let loaded = sig(Signals::LDUNIFRF, Some(magic(Magic::R3)));
    let [first, second, _] = numbered(Magic::R0);
    let summed = [
        first,
        second,
        moved(magic(Magic::R1), Mux::R0, 3, Cond::Always),
    ];
    assert_eq!(lanes(16, &summed), Err(Fault::Rotated(2)));
    let at_once = [first, second, copied, by_three];
    assert_eq!(lanes(16, &at_once), Err(Fault::Rotated(3)));
    let apart = [first, second, copied, nop(), by_three];
    let expected = core::array::from_fn(|lane| number(lane, 3));
    assert_eq!(lanes(16, &apart), Ok(expected));
    let constants = vec![Uniform::Constant(7)];
    for (code, fault) in [
        (vec![loaded, by_three], Some(Fault::Rotated(1))),
        (vec![loaded, nop(), by_three], None),
    ] {
        let code: Vec<Instruction> = code.into_iter().chain(end()).collect();
        let supply = Supply {
            workgroups: [1, 1, 1],
            ..Supply::default()
        };
        let mut memory = Memory { words: vec![0; N] };
        let ran = run(&program(&code, constants.clone()), &mut memory, &supply);
        assert_eq!(ran.err(), fault);
    }
    let changed = |change: fn(&mut Alu)| {
        let mut code = numbered(Magic::R3).to_vec();
        let Instruction::Alu(mut alu) = by_three else {
            panic!("an ALU instruction");
        };
        change(&mut alu);
        code.push(Instruction::Alu(alu));
        lanes(16, &code)
    };
    let unmodelled = Err(Fault::Unmodelled(3));
    assert_eq!(
        changed(|alu| alu.raddr_b = ReadB::Rotate(Rotation::BY_R5)),
        unmodelled
    );
    assert_eq!(
        changed(|alu| alu.mul.a = Some(Input::from(Mux::A))),
        unmodelled
    );
    assert_eq!(changed(|alu| alu.mul.op = MulOp::FMov), unmodelled);
}

/// What an ALU writes to `r5` is its quad's first lane's in every lane, and to
/// `r5rep` the first of all, rotated or not; neither made by some lanes alone.
#[test]
fn a_write_of_r5_is_its_first_lanes_in_every_other() {
    let of = |dest: Magic, up: u8, cond: Cond| {
        let mut code = numbered(Magic::R0).to_vec();
        code.push(test_even());
        code.push(moved(magic(dest), Mux::R0, up, cond));
        code.push(mov_acc(magic(Magic::R1), Mux::R5));
        lanes(16, &code)
    };
    for up in 0..=15 {
        let below = usize::from(up);
        let quads = core::array::from_fn(|lane| number(lane & !3, below));
        assert_eq!(of(Magic::R5, up, Cond::Always), Ok(quads), "up {up}");
        assert_eq!(
            of(Magic::R5rep, up, Cond::Always),
            Ok([number(0, below); N]),
            "up {up}"
        );
    }
    for dest in [Magic::R5, Magic::R5rep] {
        let some = of(dest, 0, NOT_ALWAYS);
        assert_eq!(some, Err(Fault::Unmodelled(4)), "{dest:?}");
    }
}

/// Flag A pushed: set in the lanes whose number, held in `r0`, is even.
fn test_even() -> Instruction {
    let mut test = op(
        AddOp::And,
        Some(magic(Magic::Nop)),
        Some(Operand::Acc(Mux::R0)),
        Some(Operand::Imm(1)),
    );
    if let Instruction::Alu(alu) = &mut test {
        alu.cond = CondField::Flags(Flags {
            add_push: Push::Z,
            ..Flags::NONE
        });
    }
    test
}

/// The first lane whose flag A is set, or clear, is answered one, and what the
/// others are is no number a program should make anything of: nor is there an
/// answer before a flag is set.
#[test]
fn the_first_lane_of_a_flag_is_answered_one() {
    for (which, first) in [(AddOp::FlaFirst, 1), (AddOp::FlnaFirst, 0)] {
        let asked = op(which, Some(magic(Magic::R1)), None, None);
        let mut code = numbered(Magic::R0).to_vec();
        code.extend([test_even(), asked]);
        let expected = core::array::from_fn(|lane| if lane == first { 1 } else { UNGIVEN });
        assert_eq!(lanes(16, &code), Ok(expected), "{which:?}");
        assert_eq!(lanes(16, &[asked]), Err(Fault::Undefined(0)));
    }
}

/// A lane never started covers nothing, and one started covers something no
/// reference says more of, in a workgroup as in a draw.
#[test]
fn a_lane_never_started_has_no_multisample_flags() {
    let flags = op(AddOp::Msf, Some(magic(Magic::R0)), None, None);
    for up in 1..=15u8 {
        // Lane nought is shown the lane so many below it.
        let shown = moved(magic(Magic::R1), Mux::R0, up, Cond::Always);
        let seen = lanes(5, &[flags, nop(), shown]).expect("it runs")[0];
        let started = N - usize::from(up) < 5;
        assert_eq!(seen != 0, started, "lane {}", N - usize::from(up));
    }
}

/// A thread's last three instructions run as its successor is started: they write no
/// register, nor does an SFU's result land in one; they read none it is given and, past the
/// first, no uniform; they hand the TMU nothing and wait for none in the last; and what the
/// TMU answered is collected by then.
#[test]
fn a_thread_leaves_its_successor_nothing_as_it_ends() {
    let acc = |from| mov(magic(Magic::R0), from, Cond::Always);
    let load = mov(magic(Magic::Tmua), 5, Cond::Always);
    let nowhere = Some(magic(Magic::Nop));
    let wait = op(AddOp::TmuWt, nowhere, None, None);
    let into = Some(Dest::Reg(rf(6)));
    let sfu = op(AddOp::Recip, into, Some(Operand::Rf(5)), None);
    let uniform = sig(Signals::LDUNIF, None);
    // What comes of `inst` so many instructions past the end's first, and `before` it, from
    // the end's first on.
    let ended = |before: &[Instruction], at: usize, mut inst: Instruction| {
        let mut code = vec![given(5)];
        code.extend_from_slice(before);
        let first = code.len();
        code.extend(end());
        if let (0, Instruction::Alu(alu)) = (at, &mut inst) {
            alu.signals = alu.signals | Signals::THRSW;
        }
        code[first + at] = inst;
        let mut memory = Memory { words: vec![0; 32] };
        let fault = ran(&code, &[0x40, 0], &mut memory).err();
        fault.map(|fault| match fault {
            Fault::Partition(ip) => Fault::Partition(ip - first),
            Fault::Uniforms(ip) => Fault::Uniforms(ip - first),
            Fault::Queue(ip) => Fault::Queue(ip - first),
            Fault::Lookup(ip) => Fault::Lookup(ip - first),
            Fault::Unmodelled(ip) => Fault::Unmodelled(ip - first),
            fault => fault,
        })
    };
    for at in 0..3 {
        let own = mov(Dest::Reg(rf(6)), 5, Cond::Always);
        assert_eq!(ended(&[], at, own), Some(Fault::Partition(at)));
        assert_eq!(ended(&[], at, acc(0)), Some(Fault::Partition(at)));
        assert_eq!(ended(&[], at, acc(5)), None);
        assert_eq!(ended(&[], at, load), Some(Fault::Lookup(at)));
        let taken = (at > 0).then_some(Fault::Uniforms(at));
        assert_eq!(ended(&[], at, uniform), taken);
        assert_eq!(ended(&[], at, sfu), Some(Fault::Partition(at + 1)));
        let waited = (at == 2).then_some(Fault::Unmodelled(at));
        assert_eq!(ended(&[], at, wait), waited);
    }
    assert_eq!(ended(&[sfu], 1, nop()), Some(Fault::Partition(0)));
    assert_eq!(ended(&[sfu, nop()], 1, nop()), None);
    assert_eq!(ended(&[load], 1, nop()), Some(Fault::Queue(3)));
}

/// A branch moves the stream no further than its end, whether or not anything is read
/// there: the QPU fetches ahead from where it lands.
#[test]
fn a_branch_past_the_stream_s_end_is_a_fault() {
    let taken = |skip: u32| {
        let mut code = vec![branch(BranchCond::Always, 0), nop(), nop(), nop()];
        code.extend(end());
        ran(&code, &[skip, 0], &mut Memory { words: Vec::new() })
    };
    assert_eq!(taken(4), Ok(()));
    assert_eq!(taken(8), Err(Fault::Uniforms(0)));
}
