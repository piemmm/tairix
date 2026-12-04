//! Deterministic fuzz harness for the QPU instruction set's codec: words a
//! compile sandbox answered, which the driver trusts no further than it
//! decodes them.
//!
//! Held to: no word panics decoding or showing; a word that decodes encodes
//! back to itself; and a model mutated from a decoded one either is refused
//! or decodes back to itself, the operands of `fadd`, `faddnf`, `fmin` and
//! `fmax` in the order the encoding gives them.
//!
//! A plain `cargo test` runs the [`SMOKE_ITERATIONS`] sweep once from a fresh,
//! logged seed; `cargo xtask fuzz` extends it to a wall-clock budget.

use tairix_drv_display_v3d::qpu::{
    AddOp, CondField, Dest, Flags, Input, Instruction, Magic, MulOp, Mux, Pack, ReadB, Reg,
    Signals, SmallImm, Unpack,
};
use tairix_fuzzseed::Prng;

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_ITERATIONS: u64 = 40_000;

/// The opcodes, muxes and signals real code uses, drawn often so a random
/// word lands on a defined instruction rather than a refusal.
fn likely_word(rng: &mut Prng) -> u64 {
    let mut word = rng.next_u64();
    if rng.below(2) == 0 {
        // A small immediate or no signal at all, and a register read address.
        word &= !(0x1f << 53);
        word |= [0_u64, 15, 2, 4, 12][rng.below(5)] << 53;
        word &= !0x3f;
    }
    if rng.below(2) == 0 {
        // No conditions.
        word &= !(0x7f << 46);
    }
    if rng.below(4) == 0 {
        // A branch: no multiply operation, signals 0b10xxx.
        word &= !(0x3f << 58 | 0x3 << 56);
        word |= 0b10 << 56;
        word &= !((1 << 23) | (0b111 << 18) | 0x3f);
    }
    word
}

fn swapped_operands(instruction: &Instruction) -> Option<Instruction> {
    let Instruction::Alu(mut alu) = *instruction else {
        return None;
    };
    if !matches!(
        alu.add.op,
        AddOp::FAdd | AddOp::FAddNf | AddOp::FMin | AddOp::FMax
    ) {
        return None;
    }
    core::mem::swap(&mut alu.add.a, &mut alu.add.b);
    Some(Instruction::Alu(alu))
}

/// Decoding `word` encodes back to it, and shows without panicking.
fn check_word(word: u64) -> Option<Instruction> {
    let instruction = Instruction::decode(word).ok()?;
    assert_eq!(
        instruction.encode(),
        Ok(word),
        "{word:#018x}: {instruction}"
    );
    assert!(!instruction.to_string().is_empty());
    Some(instruction)
}

/// An encoded model decodes back to itself, its pair's operands in order.
/// Returns whether it encoded.
fn check_model(model: &Instruction) -> bool {
    let Ok(word) = model.encode() else {
        return false;
    };
    let decoded = Instruction::decode(word)
        .unwrap_or_else(|refusal| panic!("{model:?} encoded to {word:#018x}, refused {refusal:?}"));
    assert!(
        decoded == *model || swapped_operands(model).is_some_and(|swapped| swapped == decoded),
        "{model:?} came back {decoded:?}"
    );
    true
}

fn input(rng: &mut Prng) -> Input {
    let muxes = [
        Mux::R0,
        Mux::R1,
        Mux::R2,
        Mux::R3,
        Mux::R4,
        Mux::R5,
        Mux::A,
        Mux::B,
    ];
    let unpacks = [
        Unpack::None,
        Unpack::Abs,
        Unpack::L,
        Unpack::H,
        Unpack::Ff,
        Unpack::Ll,
        Unpack::Hh,
        Unpack::Swp,
    ];
    Input {
        mux: muxes[rng.below(muxes.len())],
        unpack: unpacks[rng.below(unpacks.len())],
    }
}

fn dest(rng: &mut Prng) -> Dest {
    if rng.below(2) == 0 {
        Dest::Reg(Reg::new(rng.next_u8() & 63).unwrap_or_default())
    } else {
        Dest::Magic(Magic::ALL[rng.below(Magic::ALL.len())])
    }
}

/// `instruction` with one field changed.
fn mutate(rng: &mut Prng, instruction: Instruction) -> Instruction {
    let Instruction::Alu(mut alu) = instruction else {
        return instruction;
    };
    let packs = [Pack::None, Pack::L, Pack::H];
    match rng.below(10) {
        0 => alu.add.op = AddOp::ALL[rng.below(AddOp::ALL.len())],
        1 => alu.mul.op = MulOp::ALL[rng.below(MulOp::ALL.len())],
        2 => alu.add.pack = packs[rng.below(3)],
        3 => alu.mul.pack = packs[rng.below(3)],
        4 => alu.add.a = alu.add.a.map(|_| input(rng)),
        5 => alu.mul.b = alu.mul.b.map(|_| input(rng)),
        6 => alu.add.dest = alu.add.dest.map(|_| dest(rng)),
        7 => {
            alu.raddr_b = match SmallImm::new(rng.next_u8() % 64) {
                Some(imm) if rng.below(2) == 0 => ReadB::Imm(imm),
                _ => ReadB::Reg(Reg::new(rng.next_u8() & 63).unwrap_or_default()),
            }
        }
        8 => {
            let all = [
                Signals::NONE,
                Signals::THRSW,
                Signals::LDUNIF,
                Signals::LDTMU,
                Signals::LDVARY | Signals::LDUNIF,
                Signals::UCB,
                Signals::WRTMUC | Signals::THRSW,
            ];
            alu.signals = all[rng.below(all.len())];
        }
        _ => {
            alu.cond = if rng.below(2) == 0 {
                CondField::SignalDest(dest(rng))
            } else {
                CondField::Flags(Flags::NONE)
            }
        }
    }
    Instruction::Alu(alu)
}

#[test]
fn every_word_and_model_is_held_to_the_codec() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "fuzz_qpu",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let (mut decoded, mut encoded) = (0_u64, 0_u64);
    loop {
        for _ in 0..SMOKE_ITERATIONS {
            let word = if rng.below(2) == 0 {
                rng.next_u64()
            } else {
                likely_word(&mut rng)
            };
            if let Some(instruction) = check_word(word) {
                decoded += 1;
                encoded += u64::from(check_model(&mutate(&mut rng, instruction)));
            }
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
    // About one word in twelve decodes and half their mutations encode: a
    // floor far below either catches a codec that refuses what it should not.
    assert!(
        decoded > SMOKE_ITERATIONS / 50,
        "only {decoded} words decoded"
    );
    assert!(
        encoded > SMOKE_ITERATIONS / 100,
        "only {encoded} models encoded"
    );
}
