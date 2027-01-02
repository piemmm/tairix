//! What an operation comes to where what its operands hold is known: a product by one is what
//! it is of, a sum of constants or the reciprocal of one a constant, and a sum reading a
//! negation the difference. A shader may not ask that the sign of a nought be kept, nor what
//! an operation makes of a word that is no number.

use super::mach::{MInst, Op, Sig, Src};
use super::math::SIGN;
use crate::qpu::{AddOp, MulOp, Pack, Unpack};

/// An operand: where it is, and how it is read.
pub(super) type Operand = (Src, Unpack);

/// What is known of an operand of an instruction, read as it reads it.
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct Known {
    /// The word it is.
    pub(super) word: Option<u32>,
    /// The single it is the negation of.
    pub(super) negates: Option<Operand>,
}

/// What an instruction comes to.
#[derive(Copy, Clone, Debug, PartialEq)]
pub(super) enum Comes {
    /// What it is.
    Same,
    /// What another is.
    To(MInst),
    /// A constant.
    Word(u32),
    /// What another is, negated.
    Negated(MInst),
}

/// The single `word` is, where it is a number an ALU keeps whole.
fn whole(word: u32) -> Option<f32> {
    let single = f32::from_bits(word);
    (single.is_normal() || single == 0.0).then_some(single)
}

/// What `of` makes of two singles, where an ALU makes the same: of numbers it keeps whole.
fn of_both(words: [Option<u32>; 2], of: impl Fn(f32, f32) -> f32) -> Option<u32> {
    let made = of(whole(words[0]?)?, whole(words[1]?)?).to_bits();
    whole(made).map(|_| made)
}

/// The reciprocal of the single `word`, which the SFU only comes near.
fn reciprocal(word: u32) -> Option<u32> {
    let made = (1.0 / whole(word)?).to_bits();
    whole(made).map(|_| made)
}

/// What `inst` comes to, each of its operands known to be what `known` says. Where it is
/// `turned`, all that reads what it makes takes that negated as readily.
pub(super) fn fold(inst: &MInst, known: [Known; 2], turned: bool) -> Comes {
    if inst.pack != Pack::None || inst.sig != Sig::None || inst.writes_flags() {
        return Comes::Same;
    }
    if inst.op == Op::Add(AddOp::Recip) {
        let made = known[0].word.and_then(reciprocal);
        return made.map_or(Comes::Same, Comes::Word);
    }
    let (Some(a), Some(b)) = (inst.a, inst.b) else {
        return Comes::Same;
    };
    let operands = [(a, inst.unpack[0]), (b, inst.unpack[1])];
    let words = known.map(|known| known.word);
    let single = |k: usize| words[k].map(f32::from_bits);
    let nought = |k: usize| single(k) == Some(0.0);
    let one = |k: usize| single(k) == Some(1.0);
    let less = |k: usize| turned && single(k) == Some(-1.0);
    let of = |op: Op, [a, b]: [Operand; 2]| MInst {
        op,
        a: Some(a.0),
        b: Some(b.0),
        unpack: [a.1, b.1],
        ..*inst
    };
    let copied = |(src, unpack): Operand| {
        let op = match unpack {
            Unpack::None => MulOp::Mov,
            _ => MulOp::FMov,
        };
        MInst {
            op: Op::Mul(op),
            a: Some(src),
            b: None,
            unpack: [unpack, Unpack::None],
            ..*inst
        }
    };
    let copy = |k: usize| Comes::To(copied(operands[k]));
    let [x, y] = operands;
    let made = |word: Option<u32>| word.map(Comes::Word);
    let (sum, difference) = (Op::Add(AddOp::FAdd), Op::Add(AddOp::FSub));
    let negates = known.map(|known| known.negates);
    match inst.op {
        Op::Mul(MulOp::FMul) => {
            if let Some(word) = made(of_both(words, |x, y| x * y)) {
                return word;
            }
            match negates {
                _ if nought(0) || nought(1) => Comes::Word(0),
                _ if one(1) => copy(0),
                _ if one(0) => copy(1),
                _ if less(1) => Comes::Negated(copied(x)),
                _ if less(0) => Comes::Negated(copied(y)),
                [Some(x), Some(y)] => Comes::To(of(inst.op, [x, y])),
                [Some(x), None] if turned => Comes::Negated(of(inst.op, [x, y])),
                [None, Some(y)] if turned => Comes::Negated(of(inst.op, [x, y])),
                _ => Comes::Same,
            }
        }
        Op::Add(AddOp::FAdd) => {
            if let Some(word) = made(of_both(words, |x, y| x + y)) {
                return word;
            }
            match negates {
                _ if nought(1) => copy(0),
                _ if nought(0) => copy(1),
                [Some(x), Some(y)] if turned => Comes::Negated(of(sum, [x, y])),
                [_, Some(y)] => Comes::To(of(difference, [x, y])),
                [Some(x), None] => Comes::To(of(difference, [y, x])),
                _ => Comes::Same,
            }
        }
        Op::Add(AddOp::FSub) => {
            if let Some(word) = made(of_both(words, |x, y| x - y)) {
                return word;
            }
            match negates {
                _ if nought(1) => copy(0),
                [_, Some(y)] => Comes::To(of(sum, [x, y])),
                [Some(x), None] if turned => Comes::Negated(of(sum, [x, y])),
                _ => Comes::Same,
            }
        }
        Op::Add(AddOp::FMin) => made(of_both(words, f32::min)).unwrap_or(Comes::Same),
        Op::Add(AddOp::FMax) => made(of_both(words, f32::max)).unwrap_or(Comes::Same),
        Op::Add(AddOp::Xor) if words[1] == Some(SIGN) => match (words[0], negates[0]) {
            (Some(word), _) => Comes::Word(word ^ SIGN),
            (None, Some(of)) => Comes::To(copied(of)),
            _ => Comes::Same,
        },
        Op::Add(AddOp::Add | AddOp::Sub) if words[1] == Some(0) => copy(0),
        Op::Add(AddOp::Add) if words[0] == Some(0) => copy(1),
        _ => Comes::Same,
    }
}

/// Whether `inst` may read operand `k`, a single, as its magnitude.
pub(super) fn reads_magnitudes(inst: &MInst, k: usize) -> bool {
    match inst.op {
        Op::Add(AddOp::FAdd | AddOp::FSub | AddOp::FMin | AddOp::FMax | AddOp::FCmp)
        | Op::Mul(MulOp::FMul) => true,
        Op::Mul(MulOp::FMov) => k == 0,
        _ => false,
    }
}

#[cfg(test)]
#[path = "folds_tests.rs"]
mod tests;
