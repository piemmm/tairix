//! What the model makes of 16-bit operands, results and accesses, each asked
//! of it by an instruction written out.

use alloc::vec;
use alloc::vec::Vec;

use super::{run, Fault, Memory, Supply};
use crate::admit::tests::{end, magic, mov, program, rf, sig};
use crate::program::Uniform;
use crate::qpu::{
    AddOp, Alu, Cond, CondField, Dest, Flags, Input, Instruction, Magic, MulOp, Mux, Pack, Push,
    ReadB, Signals, Slot, Unpack,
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
