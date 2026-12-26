//! Deterministic fuzz harness for the QPU instruction set's codec: words a
//! compile sandbox answered, which the driver trusts no further than it
//! decodes them.
//!
//! Held to: no word panics decoding or showing; a word that decodes encodes
//! back to itself; and a model, ALU or branch, mutated in any one field from a
//! decoded one either is refused or decodes back to itself, the operands of
//! the operations that reorder them in the order the encoding gives them.
//!
//! Half the words are random. The rest flip bits of a word that decoded
//! earlier, so the sweep walks the neighbourhood of the defined instructions,
//! which a random word rarely lands in; ALU instructions and branches are
//! kept apart so that the far rarer branches are walked as often.
//!
//! A plain `cargo test` runs the [`SMOKE_ITERATIONS`] sweep once from a fresh,
//! logged seed; `cargo xtask fuzz` extends it to a wall-clock budget.

// Each vocabulary below is as long as its type has variants, so one added to
// the instruction set cannot go unfuzzed.
#![feature(variant_count)]

use core::mem::variant_count;

use tairix_drv_display_v3d::qpu::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Flags, Input, Instruction, Magic,
    MsfIgnore, MulOp, Mux, Pack, Push, ReadB, Reg, Rotation, Signals, Slot, SmallImm, Target,
    UniformTarget, Unpack, Update, INSTRUCTION_BYTES,
};
use tairix_fuzzseed::Prng;

/// Fixed-iteration sweep run once by a plain `cargo test` (no budget set).
const SMOKE_ITERATIONS: u64 = 40_000;

/// The decoded words of each kind a likely word is drawn from.
const CORPUS: usize = 1024;

const PACKS: [Pack; variant_count::<Pack>()] = [Pack::None, Pack::L, Pack::H];
const CONDS: [Cond; variant_count::<Cond>()] =
    [Cond::Always, Cond::IfA, Cond::IfB, Cond::IfNa, Cond::IfNb];
const PUSHES: [Push; variant_count::<Push>()] = [Push::None, Push::Z, Push::N, Push::C];
const UPDATES: [Update; variant_count::<Update>()] = [
    Update::None,
    Update::AndZ,
    Update::AndNz,
    Update::NorNz,
    Update::NorZ,
    Update::AndN,
    Update::AndNn,
    Update::NorNn,
    Update::NorN,
    Update::AndC,
    Update::AndNc,
    Update::NorNc,
    Update::NorC,
];
const SIGNALS: [Signals; 12] = [
    Signals::THRSW,
    Signals::LDUNIF,
    Signals::LDUNIFRF,
    Signals::LDUNIFA,
    Signals::LDUNIFARF,
    Signals::LDTMU,
    Signals::LDVARY,
    Signals::LDTLB,
    Signals::LDTLBU,
    Signals::UCB,
    Signals::ROT,
    Signals::WRTMUC,
];
const BRANCH_CONDS: [BranchCond; variant_count::<BranchCond>()] = [
    BranchCond::Always,
    BranchCond::A0,
    BranchCond::Na0,
    BranchCond::AllA,
    BranchCond::AnyNa,
    BranchCond::AnyA,
    BranchCond::AllNa,
];
const IGNORES: [MsfIgnore; variant_count::<MsfIgnore>()] =
    [MsfIgnore::None, MsfIgnore::Lane, MsfIgnore::Quad];

/// Words that decoded, ALU instructions and branches apart.
struct Corpus([Vec<u64>; 2]);

impl Corpus {
    /// Both ALUs doing nothing, without a rotation and with one, and a branch.
    fn new() -> Self {
        let idle = Alu {
            add: Slot::<AddOp>::NOP,
            mul: Slot::<MulOp>::NOP,
            raddr_a: Reg::default(),
            raddr_b: ReadB::default(),
            signals: Signals::NONE,
            cond: CondField::default(),
        };
        let rotating = Alu {
            raddr_b: ReadB::Rotate(Rotation::BY_R5),
            signals: Signals::ROT,
            ..idle
        };
        let branch = Instruction::Branch(Branch {
            cond: BranchCond::Always,
            ignore: MsfIgnore::None,
            target: Target::Relative(0),
            uniforms: None,
        });
        let kinds = [
            vec![Instruction::Alu(idle), Instruction::Alu(rotating)],
            vec![branch],
        ];
        let word = |seed: Instruction| seed.encode().expect("a seed encodes");
        Self(kinds.map(|seeds| seeds.into_iter().map(word).collect()))
    }

    /// A kept word of either kind, a few of its bits flipped.
    fn likely_word(&self, rng: &mut Prng) -> u64 {
        let words = rng.pick(&self.0);
        let mut word = *rng.pick(words);
        for _ in 0..=rng.below(4) {
            word ^= 1 << rng.below(64);
        }
        word
    }

    fn keep(&mut self, rng: &mut Prng, word: u64, instruction: &Instruction) {
        let words = &mut self.0[usize::from(matches!(instruction, Instruction::Branch(_)))];
        if words.len() < CORPUS {
            words.push(word);
        } else {
            words[rng.below(CORPUS)] = word;
        }
    }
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

/// What the word `model` encodes to may decode to instead: `model` with its
/// operands swapped, if its add operation reorders them.
fn reordered(model: &Instruction) -> Option<Instruction> {
    let Instruction::Alu(mut alu) = *model else {
        return None;
    };
    if !alu.add.op.reorders_operands() {
        return None;
    }
    core::mem::swap(&mut alu.add.a, &mut alu.add.b);
    Some(Instruction::Alu(alu))
}

/// An encoded model decodes back to itself, its operands in the encoding's
/// order. Returns whether it encoded.
fn check_model(model: &Instruction) -> bool {
    let Ok(word) = model.encode() else {
        return false;
    };
    let decoded = Instruction::decode(word)
        .unwrap_or_else(|refusal| panic!("{model:?} encoded to {word:#018x}, refused {refusal:?}"));
    assert!(
        decoded == *model || reordered(model) == Some(decoded),
        "{model:?} came back {decoded:?}"
    );
    true
}

fn reg(rng: &mut Prng) -> Reg {
    Reg::new(rng.next_u8() % Reg::COUNT).expect("below the count")
}

/// An operand, or now and then none.
fn input(rng: &mut Prng) -> Option<Input> {
    (rng.below(8) != 0).then(|| Input {
        mux: *rng.pick(&Mux::ALL),
        unpack: *rng.pick(&Unpack::ALL),
    })
}

/// A destination, or now and then none.
fn dest(rng: &mut Prng) -> Option<Dest> {
    match rng.below(8) {
        0 => None,
        1..=3 => Some(Dest::Reg(reg(rng))),
        _ => Some(Dest::Magic(*rng.pick(&Magic::ALL))),
    }
}

/// A few signals, defined together or not.
fn signals(rng: &mut Prng) -> Signals {
    (0..rng.below(3)).fold(Signals::NONE, |raised, _| raised | *rng.pick(&SIGNALS))
}

fn flags(rng: &mut Prng) -> Flags {
    Flags {
        add_cond: *rng.pick(&CONDS),
        mul_cond: *rng.pick(&CONDS),
        add_push: *rng.pick(&PUSHES),
        mul_push: *rng.pick(&PUSHES),
        add_update: *rng.pick(&UPDATES),
        mul_update: *rng.pick(&UPDATES),
    }
}

/// An offset, a multiple of an instruction's size or not.
fn offset(rng: &mut Prng) -> u32 {
    let offset = rng.next_u32();
    if rng.below(4) == 0 {
        offset
    } else {
        offset & !(INSTRUCTION_BYTES - 1)
    }
}

/// `alu` with one field changed.
fn mutate_alu(rng: &mut Prng, mut alu: Alu) -> Alu {
    match rng.below(14) {
        0 => alu.add.op = *rng.pick(&AddOp::ALL),
        1 => alu.mul.op = *rng.pick(&MulOp::ALL),
        2 => alu.add.pack = *rng.pick(&PACKS),
        3 => alu.mul.pack = *rng.pick(&PACKS),
        4 => alu.add.a = input(rng),
        5 => alu.add.b = input(rng),
        6 => alu.mul.a = input(rng),
        7 => alu.mul.b = input(rng),
        8 => alu.add.dest = dest(rng),
        9 => alu.mul.dest = dest(rng),
        10 => alu.raddr_a = reg(rng),
        11 => {
            let code = rng.next_u8() % Reg::COUNT;
            alu.raddr_b = match (rng.below(3), SmallImm::new(code), Rotation::new(code)) {
                (0, Some(imm), _) => ReadB::Imm(imm),
                (1, _, Some(rotation)) => ReadB::Rotate(rotation),
                _ => ReadB::Reg(reg(rng)),
            }
        }
        12 => alu.signals = signals(rng),
        _ => {
            alu.cond = match dest(rng) {
                Some(dest) if rng.below(2) == 0 => CondField::SignalDest(dest),
                _ => CondField::Flags(flags(rng)),
            }
        }
    }
    alu
}

/// `branch` with one field changed.
fn mutate_branch(rng: &mut Prng, mut branch: Branch) -> Branch {
    match rng.below(4) {
        0 => branch.cond = *rng.pick(&BRANCH_CONDS),
        1 => branch.ignore = *rng.pick(&IGNORES),
        2 => {
            branch.target = match rng.below(4) {
                0 => Target::Absolute(offset(rng)),
                1 => Target::Relative(offset(rng).cast_signed()),
                2 => Target::LinkReg,
                _ => Target::Reg(reg(rng)),
            }
        }
        _ => {
            branch.uniforms = match rng.below(5) {
                0 => None,
                1 => Some(UniformTarget::Absolute),
                2 => Some(UniformTarget::Relative),
                3 => Some(UniformTarget::LinkReg),
                _ => Some(UniformTarget::Reg(reg(rng))),
            }
        }
    }
    branch
}

fn mutate(rng: &mut Prng, instruction: Instruction) -> Instruction {
    match instruction {
        Instruction::Alu(alu) => Instruction::Alu(mutate_alu(rng, alu)),
        Instruction::Branch(branch) => Instruction::Branch(mutate_branch(rng, branch)),
    }
}

#[test]
fn every_word_and_model_is_held_to_the_codec() {
    let mut rng = Prng::new(tairix_fuzzseed::start(
        "every_word_and_model_is_held_to_the_codec",
        tairix_fuzzseed::FUZZ_SEED_ENV,
    ));
    let deadline = tairix_fuzzseed::budget_deadline(tairix_fuzzseed::FUZZ_BUDGET_ENV);
    let mut corpus = Corpus::new();
    let (mut decoded, mut branches, mut encoded) = (0_u64, 0_u64, 0_u64);
    loop {
        for _ in 0..SMOKE_ITERATIONS {
            let word = if rng.below(2) == 0 {
                rng.next_u64()
            } else {
                corpus.likely_word(&mut rng)
            };
            let Some(instruction) = check_word(word) else {
                continue;
            };
            decoded += 1;
            branches += u64::from(matches!(instruction, Instruction::Branch(_)));
            corpus.keep(&mut rng, word, &instruction);
            encoded += u64::from(check_model(&mutate(&mut rng, instruction)));
        }
        if !tairix_fuzzseed::within_budget(deadline) {
            break;
        }
    }
    // About three words in ten decode, a quarter of them branches, and three
    // in five of their mutations encode: floors well below those catch a
    // codec that refuses what it should not.
    assert!(
        decoded > SMOKE_ITERATIONS / 5,
        "only {decoded} words decoded"
    );
    assert!(
        branches > SMOKE_ITERATIONS / 40,
        "only {branches} branches decoded"
    );
    assert!(
        encoded > SMOKE_ITERATIONS / 10,
        "only {encoded} models encoded"
    );
}
