//! What the walk concludes of flag A held to every lane there could be: one the
//! hardware gave something, and one it did not, which holds whatever another
//! context left there.

use alloc::vec::Vec;

use super::{Flag, Known};
use crate::qpu::{Cond, Push, Update};

const PUSHES: [Push; 3] = [Push::Z, Push::N, Push::C];

const UPDATES: [Update; 12] = [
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

/// What a flag is taken from: whether a result is nought, negative, carried.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Answer {
    zero: bool,
    negative: bool,
    carried: bool,
}

impl Answer {
    fn all() -> impl Iterator<Item = Self> {
        (0..8u8)
            .map(|k| Self {
                zero: k & 1 != 0,
                negative: k & 2 != 0,
                carried: k & 4 != 0,
            })
            .filter(|answer| !(answer.zero && answer.negative))
    }

    /// Flag A pushed from it.
    fn pushed(self, push: Push) -> bool {
        match push {
            Push::Z => self.zero,
            Push::N => self.negative,
            Push::C => self.carried,
            Push::None => panic!("no push"),
        }
    }

    /// Flag A updated by it from `a`.
    fn updated(self, update: Update, a: bool) -> bool {
        let and = |told| a && told;
        let nor = |told| !(a || told);
        match update {
            Update::AndZ => and(self.zero),
            Update::AndNz => and(!self.zero),
            Update::NorNz => nor(!self.zero),
            Update::NorZ => nor(self.zero),
            Update::AndN => and(self.negative),
            Update::AndNn => and(!self.negative),
            Update::NorNn => nor(!self.negative),
            Update::NorN => nor(self.negative),
            Update::AndC => and(self.carried),
            Update::AndNc => and(!self.carried),
            Update::NorNc => nor(!self.carried),
            Update::NorC => nor(self.carried),
            Update::None => a,
        }
    }
}

/// A lane of a program run twice, different things left in it before: whether
/// it covers anything, and what it holds in each run of a flag, an answer or a
/// value.
#[derive(Copy, Clone, Debug)]
struct Lane<T> {
    covers: bool,
    held: [T; 2],
}

impl<T: Copy + PartialEq> Lane<T> {
    /// Every lane holding some of `all`: one covering anything holds the same
    /// in both runs, being given all it reads.
    fn every(all: &[T]) -> Vec<Self> {
        let mut lanes = Vec::new();
        for covers in [false, true] {
            for &a in all {
                for &b in all {
                    if !covers || a == b {
                        lanes.push(Self {
                            covers,
                            held: [a, b],
                        });
                    }
                }
            }
        }
        lanes
    }

    /// Whether it holds the program's own.
    fn own(self) -> bool {
        self.held[0] == self.held[1]
    }
}

/// Whether all that `flag` says of flag A is so in `lane`.
fn flag_holds(flag: Flag, lane: Lane<bool>) -> bool {
    let covered_where = |value| lane.covers || lane.held.iter().all(|&a| a != value);
    (!flag.own || lane.own())
        && (!flag.set || covered_where(true))
        && (!flag.clear || covered_where(false))
}

/// Whether all that `known` says of an answer is so in `lane`.
fn answer_holds(known: Known, lane: Lane<Answer>) -> bool {
    (!known.own || lane.own())
        && (!known.within || lane.covers || lane.held.iter().all(|answer| answer.zero))
}

fn flags() -> impl Iterator<Item = Flag> {
    (0..8u8).map(|k| Flag {
        own: k & 1 != 0,
        set: k & 2 != 0,
        clear: k & 4 != 0,
    })
}

fn knowns() -> impl Iterator<Item = Known> {
    (0..4u8).map(|k| Known {
        within: k & 1 != 0,
        own: k & 2 != 0,
    })
}

/// Whatever is known of flag A and of a result, what is concluded of the flag
/// pushed or updated by it is so of every lane they were so of.
#[test]
fn what_is_concluded_of_a_flag_is_so_in_every_lane() {
    let answers: Vec<Answer> = Answer::all().collect();
    let changes: Vec<(Push, Update)> = PUSHES
        .into_iter()
        .map(|push| (push, Update::None))
        .chain(UPDATES.into_iter().map(|update| (Push::None, update)))
        .chain([(Push::None, Update::None)])
        .collect();
    let mut checked = 0u32;
    for (before, known) in flags().flat_map(|flag| knowns().map(move |known| (flag, known))) {
        for a in Lane::every(&[false, true]) {
            if !flag_holds(before, a) {
                continue;
            }
            for answer in Lane::every(&answers) {
                if answer.covers != a.covers || !answer_holds(known, answer) {
                    continue;
                }
                for &(push, update) in &changes {
                    let run = |k: usize| match push {
                        Push::None => answer.held[k].updated(update, a.held[k]),
                        push => answer.held[k].pushed(push),
                    };
                    let after = Lane {
                        covers: a.covers,
                        held: [run(0), run(1)],
                    };
                    let concluded = before.after(push, update, known);
                    assert!(
                        flag_holds(concluded, after),
                        "{before:?} and {known:?}, by {push:?} {update:?}: {concluded:?} of {a:?} and {answer:?}"
                    );
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 10_000, "{checked}");
}

/// What a write under flag A leaves is the program's own wherever it is
/// concluded to be, over a register that was, or by a write of every lane.
#[test]
fn a_write_concluded_the_program_s_own_leaves_nothing_else_in_any_lane() {
    let values = [0u8, 1, 2];
    for (flag, own) in flags().flat_map(|flag| [false, true].map(|own| (flag, own))) {
        for cond in [Cond::Always, Cond::IfA, Cond::IfNa, Cond::IfB, Cond::IfNb] {
            if !flag.admits(cond, own) {
                continue;
            }
            assert!(
                !matches!(cond, Cond::IfB | Cond::IfNb),
                "nothing is known of B"
            );
            for a in Lane::every(&[false, true]) {
                for value in Lane::every(&values) {
                    let alike = a.covers == value.covers;
                    if !alike || !flag_holds(flag, a) || (own && !value.own()) {
                        continue;
                    }
                    for was in values {
                        let run = |k: usize| {
                            let writes = match cond {
                                Cond::IfA => a.held[k],
                                Cond::IfNa => !a.held[k],
                                _ => true,
                            };
                            if writes {
                                value.held[k]
                            } else {
                                was
                            }
                        };
                        assert_eq!(run(0), run(1), "{flag:?}, {cond:?} of {value:?} by {a:?}");
                    }
                }
            }
        }
    }
}

/// Nothing is refused for want of a conclusion the compiler's own programs
/// rest on: a coverage's push, one narrowed by it, and what either lets write.
#[test]
fn a_coverage_s_flags_let_the_covered_lanes_write_what_they_hold() {
    let coverage = Known {
        within: true,
        own: true,
    };
    let given = Known::default();
    let pushed = Flag::default().after(Push::Z, Update::None, coverage);
    assert!(pushed.own && pushed.admits(Cond::IfNa, false));
    assert!(!pushed.admits(Cond::IfA, false));
    // Any flag of the lanes' own, held to the covered ones, is one too.
    let lanes = Flag::default().after(Push::Z, Update::None, given);
    let narrowed = lanes.after(Push::None, Update::AndNz, coverage);
    assert!(narrowed.own && narrowed.admits(Cond::IfA, false));
    // What a lane holds decides among the lanes chosen already.
    let chosen = narrowed.after(Push::None, Update::AndZ, given);
    assert!(chosen.own && chosen.admits(Cond::IfA, false));
    let chosen = pushed.after(Push::None, Update::NorNz, given);
    assert!(chosen.own && chosen.admits(Cond::IfA, false));
}
