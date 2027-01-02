//! Machine code as the compiler's tests write it, and what a straight run of it gives away.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use tairix_fuzzseed::Prng;
use tairix_util::mathf::to_half;

use super::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src};
use super::math::{MAGNITUDE, SIGN};
use super::narrow::{single_in, HIGH_HALF, LOW_HALF};
use super::select::{Kept, TempInfo, Value};
use crate::model::{add_op, mul_op};
use crate::program::Uniform;
use crate::qpu::{AddOp, Cond, Magic, MulOp, Pack, Push, SmallImm, Unpack, Update};

pub(super) fn temp(t: u32) -> Src {
    Src::Loc(Loc::Temp(t))
}

pub(super) fn imm(value: i32) -> Src {
    Src::Imm(SmallImm::of_value(value.cast_unsigned()).expect("a small immediate"))
}

/// The single `value`, one an instruction may name.
pub(super) fn named(value: f32) -> Src {
    Src::Imm(SmallImm::of_value(value.to_bits()).expect("a small immediate"))
}

pub(super) fn mov(dst: u32, src: Src) -> MInst {
    MInst::alu(Op::Mul(MulOp::Mov), Some(Loc::Temp(dst)), Some(src), None)
}

pub(super) fn add(op: AddOp, dst: u32, a: Src, b: Src) -> MInst {
    MInst::alu(Op::Add(op), Some(Loc::Temp(dst)), Some(a), Some(b))
}

pub(super) fn mul(dst: u32, a: Src, b: Src) -> MInst {
    let out = Some(Loc::Temp(dst));
    MInst::alu(Op::Mul(MulOp::FMul), out, Some(a), Some(b))
}

/// The word `word` loaded into `dst`.
pub(super) fn constant(dst: u32, word: u32) -> MInst {
    MInst::signal(Sig::LdUnif(Uniform::Constant(word)), Some(Loc::Temp(dst)))
}

/// What a temporary holding `word` is known to be.
pub(super) fn known(word: u32) -> TempInfo {
    TempInfo {
        remat: Some(Uniform::Constant(word)),
        ..TempInfo::default()
    }
}

/// The whole number in temporary `t` as a single, into `dst`.
pub(super) fn single(dst: u32, t: u32) -> MInst {
    MInst::alu(
        Op::Add(AddOp::IToF),
        Some(Loc::Temp(dst)),
        Some(temp(t)),
        None,
    )
}

/// The single half `which` of the word `t` is.
pub(super) fn single_of(dst: u32, t: u32, which: Unpack) -> MInst {
    let mut inst = MInst::alu(
        Op::Mul(MulOp::FMov),
        Some(Loc::Temp(dst)),
        Some(temp(t)),
        None,
    );
    inst.unpack = [which, Unpack::None];
    inst
}

/// Each lane's number into `dst`.
pub(super) fn lane(dst: u32) -> MInst {
    MInst::alu(Op::Add(AddOp::Eidx), Some(Loc::Temp(dst)), None, None)
}

pub(super) fn uniform(dst: u32, byte: u32) -> MInst {
    MInst::signal(Sig::LdUnif(Uniform::Push(byte)), Some(Loc::Temp(dst)))
}

/// Temporary `t` written to `to`.
pub(super) fn given(t: u32, to: Magic) -> MInst {
    MInst::alu(
        Op::Mul(MulOp::Mov),
        Some(Loc::Magic(to)),
        Some(temp(t)),
        None,
    )
}

/// The single in temporary `t` written out: the sign of a nought is no one's to ask for.
pub(super) fn given_single(t: u32) -> MInst {
    MInst {
        op: Op::Mul(MulOp::FMov),
        ..given(t, Magic::Tlb)
    }
}

/// Flag A pushed by `op` of `a` and `b`, and nothing else.
pub(super) fn pushing(op: AddOp, a: Src, b: Src, push: Push) -> MInst {
    MInst {
        dst: Some(Loc::Magic(Magic::Nop)),
        push,
        ..add(op, 0, a, b)
    }
}

/// Flag A pushed where temporary `t` is nought.
pub(super) fn nought(t: u32) -> MInst {
    MInst {
        push: Push::Z,
        ..given(t, Magic::Nop)
    }
}

pub(super) fn when(cond: Cond, inst: MInst) -> MInst {
    MInst { cond, ..inst }
}

pub(super) fn switch() -> MInst {
    MInst::signal(Sig::Thrsw, None)
}

pub(super) fn plain(count: usize) -> Vec<TempInfo> {
    vec![TempInfo::default(); count]
}

pub(super) fn one(insts: Vec<MInst>) -> Vec<MBlock> {
    vec![MBlock {
        insts,
        exit: Some(Exit::End),
    }]
}

/// The lanes a run is followed in.
const LANES: usize = 4;

type Lanes<T> = [Option<T>; LANES];

/// What a lane that gives nothing is seen to give.
const WITHHELD: u32 = 0xdead_beef;

/// The half nearest the single `word`.
fn half(word: u32) -> u32 {
    to_half(f32::from_bits(word)).into()
}

/// The state of a straight run being followed.
struct Running {
    temps: Vec<Lanes<u32>>,
    flag: Lanes<bool>,
    /// What the TMU was asked and has yet to return, and how many of them the threads have
    /// switched since.
    asked: Vec<Lanes<u32>>,
    answered: usize,
    given: Vec<(Magic, [u32; LANES])>,
    /// The execute register, where what a lane makes as it waits is no value: the compiler
    /// reads none.
    exec: Option<u32>,
}

/// Flag A as `inst`, of `a` and `b`, leaves what was `old` by its `value` and what that
/// carried.
fn flagged(
    inst: &MInst,
    old: Option<bool>,
    (a, b): (u32, u32),
    (value, carry): (u32, Option<bool>),
) -> Option<bool> {
    let (zero, negative) = if inst.op == Op::Add(AddOp::FCmp) {
        let (a, b) = (f32::from_bits(a), f32::from_bits(b));
        let order = a.partial_cmp(&b);
        (
            order == Some(Ordering::Equal),
            order == Some(Ordering::Less),
        )
    } else {
        (value == 0, value.cast_signed() < 0)
    };
    let both = |with: Option<bool>| old.zip(with).map(|(old, with)| old && with);
    let neither = |with: Option<bool>| old.zip(with).map(|(old, with)| !old && !with);
    match (inst.push, inst.update) {
        (Push::None, Update::None) => old,
        (Push::Z, Update::None) => Some(zero),
        (Push::N, Update::None) => Some(negative),
        (Push::C, Update::None) => carry,
        (Push::None, Update::AndZ) => both(Some(zero)),
        (Push::None, Update::NorN) => neither(Some(negative)),
        (Push::None, Update::AndNc) => both(carry.map(|carry| !carry)),
        (push, update) => panic!("{push:?} and {update:?}"),
    }
}

impl Running {
    fn read(&self, (src, unpack): (Option<Src>, Unpack)) -> Lanes<u32> {
        let held = match src {
            None => [Some(0); LANES],
            Some(Src::Imm(value)) => [Some(value.value()); LANES],
            Some(Src::Loc(Loc::Temp(t))) => self.temps[t as usize],
            Some(Src::Loc(loc)) => panic!("{loc:?} read"),
        };
        let of = |word: u32| match unpack {
            Unpack::None => word,
            Unpack::Abs => word & MAGNITUDE,
            Unpack::L => single_in(word).to_bits(),
            Unpack::H => single_in(word >> HIGH_HALF).to_bits(),
            part => panic!("{part:?} read"),
        };
        held.map(|lane| lane.map(of))
    }

    /// What `inst` makes, its flags' changes made.
    fn result(&mut self, inst: &MInst) -> Lanes<u32> {
        let (a, b) = (
            self.read((inst.a, inst.unpack[0])),
            self.read((inst.b, inst.unpack[1])),
        );
        let flag = self.flag;
        core::array::from_fn(|lane| {
            let number = u32::try_from(lane).expect("few");
            // Of what was never made, a flag says nothing but what it did whatever that is.
            let settled = match inst.update {
                Update::None => !inst.writes_flags(),
                Update::NorN => false,
                _ => flag[lane] == Some(false),
            };
            self.flag[lane] = flag[lane].filter(|_| settled);
            let (a, b) = a[lane].zip(b[lane])?;
            let (value, carry) = match inst.op {
                Op::Add(AddOp::FlaFirst) => {
                    let first = flag.iter().position(|set| set.is_none_or(|set| set));
                    (u32::from(first == Some(lane)), None)
                }
                Op::Add(AddOp::VfPack) => (half(a) | half(b) << HIGH_HALF, None),
                Op::Add(op) => add_op(op, a, b, number, 0)?,
                Op::Mul(op) => mul_op(op, a, b, &mut 0)?,
                Op::None => return None,
            };
            self.flag[lane] = flagged(inst, flag[lane], (a, b), (value, carry));
            Some(value)
        })
    }

    fn run(&mut self, inst: &MInst) {
        let value = match inst.sig {
            Sig::None => self.result(inst),
            Sig::LdUnif(Uniform::Push(byte)) => [Some(byte / 4); LANES],
            Sig::LdUnif(Uniform::Constant(word)) => [Some(word); LANES],
            Sig::LdTmu => {
                assert!(self.answered > 0, "read before the threads have switched");
                self.answered -= 1;
                self.asked.remove(0)
            }
            Sig::Thrsw => {
                self.flag = [None; LANES];
                self.answered = self.asked.len();
                return;
            }
            sig => panic!("{sig:?} raised"),
        };
        let flag = self.writes(inst.cond);
        match inst.dst {
            None | Some(Loc::Magic(Magic::Nop)) => {}
            Some(Loc::Magic(Magic::Tmua)) => {
                self.asked.push(value.map(|of| of.map(|of| of ^ 3)));
            }
            Some(Loc::Magic(to)) => {
                let given = |lane: usize| {
                    if !flag[lane].expect("a flag made before it decides") {
                        return WITHHELD;
                    }
                    let word = value[lane].expect("a value made before it is given");
                    if inst.op == Op::Mul(MulOp::FMov) && word == SIGN {
                        0
                    } else {
                        word
                    }
                };
                self.given.push((to, core::array::from_fn(given)));
            }
            Some(Loc::Temp(t)) => {
                let waits = self.waits(inst, t);
                let held = &mut self.temps[t as usize];
                for (((held, value), writes), waits) in
                    held.iter_mut().zip(value).zip(flag).zip(waits)
                {
                    let value = value.filter(|_| !waits);
                    *held = match writes {
                        Some(true) => match inst.pack {
                            Pack::None => value,
                            Pack::L => value
                                .zip(*held)
                                .map(|(value, held)| held & !LOW_HALF | half(value)),
                            Pack::H => panic!("a high half written"),
                        },
                        Some(false) => *held,
                        None => None,
                    };
                }
            }
            Some(loc) => panic!("{loc:?} written"),
        }
    }

    /// Whether each lane waits as `inst` writes them all its `t`, and so makes nothing.
    fn waits(&self, inst: &MInst, t: u32) -> [bool; LANES] {
        let of = self
            .exec
            .filter(|&exec| exec != t && inst.cond == Cond::Always);
        let held = of.and_then(|exec| self.temps.get(exec as usize));
        held.map_or([false; LANES], |held| {
            held.map(|at| at.is_some_and(|at| at != 0))
        })
    }

    /// Whether an instruction writing where `cond` holds writes each lane.
    fn writes(&self, cond: Cond) -> Lanes<bool> {
        match cond {
            Cond::Always => [Some(true); LANES],
            Cond::IfA => self.flag,
            Cond::IfNa => self.flag.map(|set| set.map(|set| !set)),
            Cond::IfB | Cond::IfNb => panic!("flag B read"),
        }
    }
}

/// What `insts`, over `temps` temporaries, give away, each place and its lanes' values in
/// turn. A value never made, a flag a switch has lost, and an answer not yet waited for are
/// faults, wherever one reaches what is given; and so is what a lane made as it waited,
/// where `exec`, the execute register, is told.
pub(super) fn gives(
    insts: &[MInst],
    temps: usize,
    exec: Option<u32>,
) -> Vec<(Magic, [u32; LANES])> {
    let mut running = Running {
        temps: vec![[None; LANES]; temps],
        flag: [None; LANES],
        asked: Vec::new(),
        answered: 0,
        given: Vec::new(),
        exec,
    };
    for inst in insts {
        running.run(inst);
    }
    running.given
}

/// A straight run being made at random: of words, and of singles apart from them, which are
/// whole numbers no greater than is told beside each, so that none is lost to what an ALU
/// keeps of a number.
struct Making<'r> {
    rng: &'r mut Prng,
    insts: Vec<MInst>,
    temps: Vec<TempInfo>,
    words: Vec<u32>,
    singles: Vec<(u32, f64)>,
    /// The halves, each of a word, and which of its two it is.
    halves: Vec<(u32, Unpack, f64)>,
    truths: Vec<u32>,
    /// Whether flag A holds anything, how many lookups have yet to be waited for, and how
    /// many have yet to be read.
    flag: bool,
    asked: usize,
    unread: usize,
    /// The execute register, whether any lane waits, and whether flag A holds which run.
    exec: u32,
    apart: bool,
    told: bool,
    /// The variables, each given first in every lane.
    variables: Vec<u32>,
}

/// The greatest single made, and the greatest of whole numbers a half holds every one of.
const GREATEST: f64 = 1e30;
const GREATEST_HALF: f64 = 2048.0;

/// What a temporary holding a half alone is.
const HALF: TempInfo = TempInfo {
    kept: Kept::Anywhere,
    remat: None,
    again: false,
    no_spill: false,
    late: false,
    holds: Value::Half,
};

impl Making<'_> {
    fn one_of<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.rng.below(of.len())]
    }

    fn fresh_as(&mut self, info: TempInfo) -> u32 {
        self.temps.push(info);
        u32::try_from(self.temps.len() - 1).expect("few")
    }

    /// A temporary for a word.
    fn fresh(&mut self) -> u32 {
        let t = self.fresh_as(TempInfo::default());
        self.words.push(t);
        t
    }

    /// One for a single no greater than `size`.
    fn fresh_single(&mut self, size: f64) -> u32 {
        let t = self.fresh_as(TempInfo::default());
        self.singles.push((t, size));
        t
    }

    /// One of `of`, one of the last few as often as not.
    fn recent<T: Copy>(&mut self, of: &[T]) -> T {
        let back = if self.rng.below(3) > 0 {
            of.len().min(5)
        } else {
            of.len()
        };
        of[of.len() - 1 - self.rng.below(back)]
    }

    fn word(&mut self) -> u32 {
        let words = core::mem::take(&mut self.words);
        let word = self.recent(&words);
        self.words = words;
        word
    }

    fn some(&mut self) -> Src {
        temp(self.word())
    }

    fn anything(&mut self) -> Src {
        let small = i32::try_from(self.rng.below(4)).expect("few");
        if self.rng.below(4) == 0 {
            imm(small)
        } else {
            self.some()
        }
    }

    /// A single made already, or one loaded that changes little.
    fn some_single(&mut self) -> (Src, f64) {
        if self.rng.below(8) == 0 {
            let value: f32 = self.one_of(&[-1.0, -0.0, 1.0, -3.0]);
            let t = self.fresh_as(known(value.to_bits()));
            self.insts.push(constant(t, value.to_bits()));
            return (temp(t), f64::from(value.abs()));
        }
        let singles = self.singles.clone();
        let (t, size) = self.recent(&singles);
        (temp(t), size)
    }

    /// Two singles, one of them as often as not named by what reads them.
    fn pair(&mut self) -> [(Src, f64); 2] {
        let mut pair = [self.some_single(), self.some_single()];
        if let Some(one) = pair.get_mut(self.rng.below(8)) {
            let value: f32 = self.one_of(&[0.0, 1.0, 2.0]);
            *one = (named(value), f64::from(value));
        }
        pair
    }

    fn flagged(&mut self) -> Cond {
        self.one_of(&[Cond::IfA, Cond::IfNa])
    }

    /// Every lookup asked waited for, and what it answers read.
    fn collect(&mut self) {
        if self.asked > 0 {
            self.insts.push(switch());
            self.unread += core::mem::take(&mut self.asked);
            (self.flag, self.told) = (false, false);
        }
        for _ in 0..core::mem::take(&mut self.unread) {
            let t = self.fresh();
            self.insts
                .push(MInst::signal(Sig::LdTmu, Some(Loc::Temp(t))));
        }
    }

    /// Some lanes sent off to wait, what the rest do alone, and every lane together again:
    /// what is made meanwhile is the running lanes', and only they give it away.
    fn part(&mut self) {
        self.collect();
        let made = (self.words.len(), self.singles.len());
        let held = (self.halves.len(), self.truths.len());
        self.apart = true;
        for turn in 0..=self.rng.below(3) {
            let (a, b) = (self.some(), self.anything());
            let gone = if turn == 0 {
                self.insts.push(pushing(AddOp::Sub, a, b, Push::N));
                self.flagged()
            } else {
                // Of the lanes running alone.
                self.tell();
                let update = self.one_of(&[Update::AndZ, Update::AndNc]);
                self.insts.push(MInst {
                    update,
                    ..pushing(AddOp::Sub, a, b, Push::None)
                });
                Cond::IfA
            };
            let to = imm(1 + i32::try_from(self.rng.below(3)).expect("few"));
            self.insts.push(when(gone, mov(self.exec, to)));
            (self.flag, self.told) = (true, false);
            for _ in 0..3 + self.rng.below(12) {
                self.alone();
            }
        }
        self.collect();
        self.insts.push(mov(self.exec, imm(0)));
        // What the flag holds is the running lanes' alone, and no block's reads another's.
        (self.apart, self.told, self.flag) = (false, false, false);
        self.words.truncate(made.0);
        self.singles.truncate(made.1);
        self.halves.truncate(held.0);
        self.truths.truncate(held.1);
    }

    /// Something the running lanes do alone.
    fn alone(&mut self) {
        let variables = self.variables.clone();
        let variable = self.one_of(&variables);
        match self.rng.below(8) {
            0..=2 => {
                let to = self.anything();
                self.tell();
                self.insts.push(when(Cond::IfA, mov(variable, to)));
            }
            3 | 4 => {
                let with = self.anything();
                let t = self.fresh();
                self.insts.push(add(AddOp::Add, t, temp(variable), with));
            }
            5 => {
                let t = if self.rng.below(2) == 0 {
                    variable
                } else {
                    self.word()
                };
                self.tell();
                self.insts.push(when(Cond::IfA, given(t, Magic::Tlb)));
            }
            _ => self.step(),
        }
    }

    /// Flag A pushed from which lanes run, where it does not hold that.
    fn tell(&mut self) {
        if !self.told {
            self.insts.push(MInst::activity(self.exec));
            (self.flag, self.told) = (true, true);
        }
    }

    fn step(&mut self) {
        let before = self.insts.len();
        self.stepped();
        // What the step pushed is no longer which lanes run.
        self.told &= !self.insts[before..].iter().any(MInst::writes_flags);
    }

    fn stepped(&mut self) {
        let sums = [AddOp::Add, AddOp::Sub, AddOp::Xor, AddOp::Min];
        match self.rng.below(32) {
            0..=3 => {
                let (op, a, b) = (self.one_of(&sums), self.some(), self.anything());
                let t = self.fresh();
                self.insts.push(add(op, t, a, b));
            }
            4 => {
                let (t, byte) = (self.fresh(), self.rng.below(8));
                self.insts
                    .push(uniform(t, u32::try_from(4 * byte).expect("few")));
            }
            5 | 6 => {
                let (op, push) = self.one_of(&[
                    (AddOp::Xor, Push::Z),
                    (AddOp::Sub, Push::N),
                    (AddOp::Sub, Push::C),
                    (AddOp::Min, Push::C),
                ]);
                let (a, b) = (self.some(), self.anything());
                self.insts.push(pushing(op, a, b, push));
                self.flag = true;
            }
            7 | 8 if self.flag => {
                let (t, bit, cond) = (self.fresh(), self.one_of(&[0, 1]), self.flagged());
                self.insts
                    .extend([mov(t, imm(bit)), when(cond, mov(t, imm(1 - bit)))]);
                self.truths.push(t);
            }
            9 | 10 if !self.truths.is_empty() => {
                let truths = self.truths.clone();
                let truth = self.one_of(&truths);
                self.insts.push(nought(truth));
                self.flag = true;
            }
            11 | 12 if self.flag => {
                let (a, b, cond) = (self.anything(), self.anything(), self.flagged());
                let t = self.fresh();
                self.insts.extend([mov(t, a), when(cond, mov(t, b))]);
            }
            13 => {
                let t = self.word();
                let to = self.one_of(&[Magic::Tlb, Magic::Tmua]);
                self.asked += usize::from(to == Magic::Tmua);
                if self.apart && to == Magic::Tlb {
                    return;
                }
                self.insts.push(given(t, to));
            }
            14 if self.asked > 0 => {
                self.insts.push(switch());
                self.unread += core::mem::take(&mut self.asked);
                (self.flag, self.told) = (false, false);
            }
            15 if self.unread > 0 => {
                let t = self.fresh();
                self.insts
                    .push(MInst::signal(Sig::LdTmu, Some(Loc::Temp(t))));
                self.unread -= 1;
            }
            16 if self.flag => self.by_flag(),
            17..=25 => self.single(),
            26..=29 => self.half(),
            30 if !self.apart => self.part(),
            31 if !self.apart => {
                let variables = self.variables.clone();
                let (v, by) = (self.one_of(&variables), self.anything());
                self.insts.push(mov(v, by));
            }
            _ => {}
        }
    }

    /// The single `s`, no greater than `size`, rounded to a half where one holds it.
    fn round(&mut self, s: Src, size: f64) {
        if size <= GREATEST_HALF {
            let t = self.fresh_as(HALF);
            self.insts.push(add(AddOp::VfPack, t, s, imm(0)));
            self.halves.push((t, Unpack::L, size));
        }
    }

    /// What is made of halves, or to be one: a single rounded, two in a word and each parted
    /// from it, one read back, and what an operation makes of two.
    fn half(&mut self) {
        let halves = self.halves.clone();
        match self.rng.below(6) {
            0 | 1 => {
                let (s, size) = self.some_single();
                self.round(s, size);
            }
            2 => {
                let [(low, one), (high, other)] = [self.some_single(), self.some_single()];
                if one.max(other) > GREATEST_HALF {
                    return;
                }
                let word = self.fresh_as(TempInfo::default());
                self.insts.push(add(AddOp::VfPack, word, low, high));
                let both = [(word, Unpack::L, one), (word, Unpack::H, other)];
                self.halves.extend(both);
                let (op, by, size) =
                    self.one_of(&[(AddOp::And, LOW_HALF, one), (AddOp::Shr, HIGH_HALF, other)]);
                let (k, t) = (self.fresh_as(known(by)), self.fresh_as(HALF));
                self.insts
                    .extend([constant(k, by), add(op, t, temp(word), temp(k))]);
                self.halves.push((t, Unpack::L, size));
            }
            3 if !halves.is_empty() => {
                let (of, which, size) = self.recent(&halves);
                let t = self.fresh_single(size);
                self.insts.push(single_of(t, of, which));
            }
            _ if !halves.is_empty() => {
                let [one, other] = [self.recent(&halves), self.recent(&halves)];
                let t = self.fresh_as(TempInfo::default());
                let [x, y] = [one, other].map(|(of, _, _)| temp(of));
                let (sum, size) = self.one_of(&[
                    (add(AddOp::FAdd, t, x, y), one.2 + other.2),
                    (add(AddOp::FSub, t, x, y), one.2 + other.2),
                    (mul(t, x, y), one.2 * other.2),
                ]);
                let unpack = [one.1, other.1];
                self.insts.push(MInst { unpack, ..sum });
                self.singles.push((t, size));
                if self.rng.below(3) > 0 {
                    self.round(temp(t), size);
                }
            }
            _ => {}
        }
    }

    /// What is made, compared or given of singles.
    fn single(&mut self) {
        let [(a, one), (b, other)] = self.pair();
        match self.rng.below(12) {
            0 => {
                let of = self.word();
                let t = self.fresh_single(f64::from(u32::MAX));
                self.insts.push(single(t, of));
            }
            1..=3 if one + other < GREATEST => {
                let op = self.one_of(&[AddOp::FAdd, AddOp::FSub]);
                let t = self.fresh_single(one + other);
                self.insts.push(add(op, t, a, b));
            }
            4 | 5 if one * other < GREATEST => {
                let t = self.fresh_single(one * other);
                self.insts.push(mul(t, a, b));
            }
            6 => {
                let (of, size) = self.some_single();
                let t = self.fresh_single(size);
                self.insts.push(add(AddOp::FSub, t, imm(0), of));
            }
            7 => {
                let (op, mask) = self.one_of(&[(AddOp::Xor, SIGN), (AddOp::And, MAGNITUDE)]);
                let by = self.fresh_as(known(mask));
                let t = self.fresh_single(one);
                self.insts
                    .extend([constant(by, mask), add(op, t, a, temp(by))]);
            }
            8 => {
                let op = self.one_of(&[AddOp::FMin, AddOp::FMax]);
                let t = self.fresh_single(one.max(other));
                self.insts.push(add(op, t, a, b));
            }
            9 => {
                let push = self.one_of(&[Push::Z, Push::N, Push::C]);
                self.insts.push(pushing(AddOp::FCmp, a, b, push));
                self.flag = true;
            }
            10 if self.flag => {
                let cond = self.flagged();
                let t = self.fresh_single(one.max(other));
                self.insts.extend([mov(t, a), when(cond, mov(t, b))]);
            }
            11 if !self.apart => {
                let singles = self.singles.clone();
                let (t, _) = self.recent(&singles);
                self.insts.push(given_single(t));
            }
            _ => {}
        }
    }

    /// What reads flag A otherwise than to choose between two.
    fn by_flag(&mut self) {
        let update = self.one_of(&[Update::AndZ, Update::NorN, Update::AndNc]);
        let inst = match self.rng.below(3) {
            0 => MInst {
                update,
                ..pushing(AddOp::Sub, self.some(), self.anything(), Push::None)
            },
            // Which lane is first is every lane's to say, and none of one that waits.
            1 if !self.apart => MInst::alu(
                Op::Add(AddOp::FlaFirst),
                Some(Loc::Temp(self.fresh())),
                None,
                None,
            ),
            _ => {
                // What was made before the lanes parted is every lane's.
                if self.apart {
                    return;
                }
                let (t, by) = (self.word(), self.anything());
                when(self.flagged(), mov(t, by))
            }
        };
        self.insts.push(inst);
    }
}

/// The execute register of a [`random`] run.
pub(super) const EXEC: u32 = 2;

/// A straight run of `steps` steps at random: sums, uniforms, comparisons, the Booleans made
/// of them, what those and the flags decide, lookups, the switches their answers wait for,
/// what is made of singles and of halves, lanes sent apart and what the rest do and give
/// alone, and values given away as they are made and at the end; and the temporaries it names.
pub(super) fn random(rng: &mut Prng, steps: usize) -> (Vec<MInst>, Vec<TempInfo>) {
    let first = [3, 4, 5].map(|t| mov(t, imm(i32::try_from(t).expect("few"))));
    let mut insts = vec![lane(0), single(1, 0), mov(EXEC, imm(0))];
    insts.extend(first);
    let mut making = Making {
        rng,
        insts,
        temps: plain(6),
        words: vec![0],
        singles: vec![(1, 4.0)],
        halves: Vec::new(),
        truths: Vec::new(),
        flag: false,
        asked: 0,
        unread: 0,
        exec: EXEC,
        apart: false,
        told: false,
        variables: vec![3, 4, 5],
    };
    for _ in 0..steps {
        making.step();
    }
    making.collect();
    for t in making.variables.clone() {
        making.insts.push(given(t, Magic::Tlb));
    }
    for _ in 0..4 {
        if let [.., _] = making.halves[..] {
            let halves = making.halves.clone();
            let (of, which, size) = making.recent(&halves);
            let t = making.fresh_single(size);
            making
                .insts
                .extend([single_of(t, of, which), given_single(t)]);
        }
    }
    for _ in 0..8 {
        let t = making.word();
        let singles = making.singles.clone();
        let (of, _) = making.recent(&singles);
        making
            .insts
            .extend([given(t, Magic::Tlb), given_single(of)]);
    }
    (making.insts, making.temps)
}
