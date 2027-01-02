//! The walk over every path of a program that [`admit`](super::admit()) is
//! decided by: what each path has written, asked of the TMU, taken of the
//! hardware and given it as it reaches each instruction. A state is kept
//! where paths meet and at the entry alone, and the earliest instruction
//! waiting is walked first, so most of a program is walked once.

use alloc::collections::BinaryHeap;
use alloc::vec::Vec;
use core::cmp::Reverse;

use super::{
    is_first, is_vpm, reads_tile, starts_work, writes_tile, Refusal, Rules, Started, TileUse,
};
use crate::lookup::{Coordinate, Issue, Lookup, Registers, Third};
use crate::program::{
    tile_opening, Program, RecordKind, Uniform, DEFAULT_TILE_CONFIG, ENTRY_REGISTERS,
};
use crate::qpu::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Input, Instruction, Magic, MsfIgnore,
    MulOp, Mux, Pack, Push, ReadB, Signals, Update,
};
use crate::texture::{
    AccessType, ACCESS_OP, ACCESS_PAST, ACCESS_PER_LANE, ACCESS_TYPE, P1_PER_PIXEL, P1_WORDS32,
};

/// [`State::held`]'s bit for `r5`, where a uniform and a varying's constant
/// land.
const R5: u8 = 1 << super::R5;

/// [`State::held`]'s bit for flag A, past the six accumulators'.
const FLAGS: u8 = 1 << 6;

/// [`State::held`]'s bit for rtop.
const RTOP: u8 = 1 << 7;

/// The instructions a thread switch or a branch takes effect after, its own
/// included.
const SWITCH: u8 = 3;
const BRANCH: usize = 4;

/// The most times each instruction may be walked, over the whole program
/// together: more than paths meeting in loops nested as deep as the front end
/// takes them make, and a bound on what an answer can cost its reader.
const MAX_WALKS: usize = 64;

/// What a second configuration word naming no sampler may ask.
const UNSAMPLED: u32 = P1_PER_PIXEL.mask() | P1_WORDS32.mask();

/// Where a lookup not yet issued stands toward a reference to compare: the
/// TMU compares only through a depth's comparing state, and only with one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Reference {
    /// Its state does not compare, and none was given.
    #[default]
    Unowed,
    /// Its state compares, and none was given yet.
    Owed,
    /// Its state compares, and one was given.
    Given,
    /// Its state does not compare, and one was given.
    Stray,
}

impl Reference {
    /// Where it stands once given a reference.
    const fn given(self) -> Self {
        match self {
            Self::Owed | Self::Given => Self::Given,
            Self::Unowed | Self::Stray => Self::Stray,
        }
    }
}

/// What has been written toward a TMU access not yet issued.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Access {
    /// The words of data.
    data: u8,
    /// A lookup's configuration words.
    config: u8,
    /// The words its first asks returned, and those a texel written through what
    /// that names takes.
    words: u8,
    stores: u8,
    /// Its coordinates and parameters.
    given: Registers,
    /// Where it stands toward a reference to compare.
    reference: Reference,
    /// Whether its second names a sampler, asks it made for whole quads, and
    /// its words returned holding halves.
    sampler: bool,
    quads: bool,
    halves: bool,
    /// What its third asks.
    third: Third,
}

/// Registers and accumulators, each a bit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Places {
    rf: u64,
    acc: u8,
}

impl Places {
    /// `dest`'s bit in each, where it has one.
    fn bit(dest: Dest) -> Self {
        match dest {
            Dest::Reg(reg) => Self {
                rf: 1 << reg.index(),
                acc: 0,
            },
            Dest::Magic(magic) => Self {
                rf: 0,
                acc: magic.accumulator().map_or(0, |k| 1 << k),
            },
        }
    }

    /// Whether what `input` of `alu` reads is one of them, a small immediate as
    /// `immediate` says of it.
    fn hold(self, alu: &Alu, input: Input, immediate: impl Fn(u32) -> bool) -> bool {
        match (input.mux, alu.raddr_b) {
            (Mux::A, _) => self.rf & (1 << alu.raddr_a.index()) != 0,
            (Mux::B, ReadB::Reg(reg)) => self.rf & (1 << reg.index()) != 0,
            (Mux::B, ReadB::Imm(value)) => immediate(value.value()),
            (Mux::B, ReadB::Rotate(_)) => false,
            (mux, _) => mux.accumulator().is_some_and(|k| self.acc & (1 << k) != 0),
        }
    }

    /// `dest` written, `whole` or by some lanes alone, with a value that is
    /// one of them where `within`.
    fn write(&mut self, dest: Dest, whole: bool, within: bool) {
        let Self { rf, acc } = Self::bit(dest);
        if !within {
            self.rf &= !rf;
            self.acc &= !acc;
        } else if whole {
            self.rf |= rf;
            self.acc |= acc;
        }
    }
}

/// What is known of a value in every lane of a batch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Known {
    /// It covers no sample its lane does not: none in a lane covering nothing.
    within: bool,
    /// It is what the program made of its own, not what the hardware left in a
    /// lane it never started or gave nothing.
    own: bool,
}

impl Known {
    /// A uniform's.
    const UNIFORM: Self = Self {
        within: false,
        own: true,
    };
}

/// What is known of flag A.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Flag {
    /// In a lane covering nothing it is the program's own.
    own: bool,
    /// Every lane it is set in covers something, and so is given whatever the
    /// hardware is asked for.
    set: bool,
    /// Every lane it is clear in does.
    clear: bool,
}

impl Flag {
    /// Whether a value the lanes `cond` holds in write, `own` or not, is own in
    /// each of them and those lanes chosen by nothing left there.
    const fn admits(self, cond: Cond, own: bool) -> bool {
        match cond {
            Cond::Always => own,
            Cond::IfA => self.set || (self.own && own),
            Cond::IfNa => self.clear || (self.own && own),
            Cond::IfB | Cond::IfNb => false,
        }
    }

    /// Flag A once pushed, or updated, from a result `known` of.
    fn after(self, push: Push, update: Update, known: Known) -> Self {
        let own = self.own && known.own;
        match (push, update) {
            (Push::Z, _) if known.within => Self {
                own: true,
                set: false,
                clear: true,
            },
            (Push::None, Update::AndNz) if known.within => Self {
                own: true,
                set: true,
                clear: false,
            },
            (
                Push::None,
                Update::AndZ
                | Update::AndNz
                | Update::AndN
                | Update::AndNn
                | Update::AndC
                | Update::AndNc,
            ) => Self {
                own: self.set || own,
                set: self.set,
                clear: false,
            },
            // Set only where it was clear.
            (
                Push::None,
                Update::NorZ
                | Update::NorNz
                | Update::NorN
                | Update::NorNn
                | Update::NorC
                | Update::NorNc,
            ) => Self {
                own: self.clear || own,
                set: self.clear,
                clear: false,
            },
            (Push::None, Update::None) => self,
            (Push::Z | Push::N | Push::C, _) => Self {
                own: known.own,
                set: false,
                clear: false,
            },
        }
    }
}

/// What a path has written when it reaches an instruction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a rule of the sequence a path stands toward apart"
)]
struct State {
    rf: u64,
    /// The accumulators, flag A and rtop, which a `multop` sets and a `umul24`
    /// adds, written, each a bit: what a thread switch loses.
    held: u8,
    /// Of those registers and accumulators, the ones each lane of which holds
    /// no sample the lane does not cover.
    covers: Places,
    /// The ones each lane of which holds the program's own.
    own: Places,
    /// What is known of flag A, and whether rtop is the program's own in every
    /// lane.
    flag: Flag,
    rtop_own: bool,
    /// The accumulators the instruction before wrote: rotated now, some lanes
    /// would be taken as they were.
    just_written: u8,
    uniform: u32,
    /// The words the TMU has yet to be read of.
    out: u8,
    access: Access,
    /// Whether the thread is in its last segment, where a switch ends it.
    last: bool,
    /// Whether the instruction before ran a thread switch.
    after_switch: bool,
    /// Instructions until a switch takes effect, or none.
    switch: u8,
    /// Instructions until the thread ends, or none.
    ending: u8,
    /// Whether a barrier waits for the next switch to take effect.
    barrier: bool,
    /// The register the last instruction's SFU operation is yet to reach, a bit: a
    /// read of it waits for the result, and nothing says which of it and a write is left.
    arriving: u64,
    /// The varyings loaded, and whether the instruction before loaded one,
    /// whose constant lands in `r5` as this one ends.
    varyings: u8,
    landing: bool,
    /// The row of the VPM `r5` names, where the stream's own constant did.
    row: Option<u8>,
    /// The rows written on every path here, each a bit; whether any path
    /// wrote one; and whether any may still be landing.
    rows: u128,
    gave: bool,
    unsettled: bool,
    /// The instructions the tile buffer has been reached by.
    tile: u8,
    /// Whether the instruction before may have narrowed the lanes' coverage.
    narrowed: bool,
}

impl State {
    fn meet(&mut self, other: &Self, ip: usize) -> Result<bool, Refusal> {
        let agreed = |s: &Self| {
            (
                (s.out, s.access, s.barrier),
                (s.last, s.after_switch, s.switch, s.ending),
                (s.varyings, s.landing, s.tile),
            )
        };
        if self.uniform != other.uniform {
            return Err(Refusal::Uniforms(ip));
        }
        if agreed(self) != agreed(other) {
            return Err(Refusal::End(ip));
        }
        let before = *self;
        self.rf &= other.rf;
        self.held &= other.held;
        for (mine, theirs) in [(&mut self.covers, other.covers), (&mut self.own, other.own)] {
            mine.rf &= theirs.rf;
            mine.acc &= theirs.acc;
        }
        self.flag.own &= other.flag.own;
        self.flag.set &= other.flag.set;
        self.flag.clear &= other.flag.clear;
        self.rtop_own &= other.rtop_own;
        self.just_written |= other.just_written;
        self.arriving |= other.arriving;
        if self.row != other.row {
            self.row = None;
        }
        self.rows &= other.rows;
        self.gave |= other.gave;
        self.unsettled |= other.unsettled;
        self.narrowed |= other.narrowed;
        Ok(*self != before)
    }

    /// The constant of a varying loaded an instruction back landed, `loads`
    /// whether this one loads another.
    fn lands(&mut self, loads: bool) {
        if self.landing {
            self.write(Dest::Magic(Magic::R5), true, Known::default());
        }
        self.landing = loads;
    }

    /// `dest` written: defined by a whole write, and by a conditional one or a
    /// half's only where it already was; `known` what is of what is written, in
    /// the lanes writing it.
    fn write(&mut self, dest: Dest, whole: bool, known: Known) {
        self.covers.write(dest, whole, known.within);
        self.own.write(dest, whole, known.own);
        match dest {
            Dest::Reg(reg) => {
                if whole {
                    self.rf |= 1 << reg.index();
                }
            }
            Dest::Magic(magic) => {
                if let Some(k) = magic.accumulator() {
                    if whole {
                        self.held |= 1 << k;
                    }
                    if 1 << k == R5 {
                        self.row = None;
                    }
                }
            }
        }
    }
}

/// The words a TMU access configured by `config` returns to a program whose
/// lanes read their quads' others where `quads`, given whether data was
/// written before it, if it is one the compiler makes: every lane that
/// computes is asked for whatever returns, so that none holds what the TMU
/// last held for another.
fn returned(config: u32, data: u8, quads: bool) -> Option<u8> {
    if config & ACCESS_PAST != ACCESS_PAST {
        return None;
    }
    let ty = AccessType::of(ACCESS_TYPE.get(config))?;
    let back = match (ACCESS_OP.get(config), data) {
        (15, 0) => ty.words(),
        // A store's data is as many words as its type, no more and no fewer.
        (15, _) if data == ty.words() => 0,
        (0 | 2 | 4..=10, 1) if ty == AccessType::Word => 1,
        (3, 2) if ty == AccessType::Pair => 1,
        _ => return None,
    };
    let per_lane = ACCESS_PER_LANE.get(config) != 0;
    let asked = if quads {
        !per_lane || back == 0
    } else {
        per_lane
    };
    asked.then_some(back)
}

/// Where a branch lands, and where in the stream, once its delay slots have
/// run; and whether it may fall through instead.
struct Taken {
    after: usize,
    to: usize,
    uniform: u32,
    falls: bool,
}

/// Every path of `program`, whose instructions are `code` and whose branches
/// land at `targets`, walked and held to `rules`.
pub(super) fn walk(
    program: &Program,
    rules: &Rules,
    code: &[Instruction],
    targets: &[Option<usize>],
) -> Result<(), Refusal> {
    let mut places: Vec<Place> = Vec::new();
    let mut met: Vec<Option<u32>> = Vec::new();
    met.try_reserve_exact(code.len())
        .map_err(|_| Refusal::Size)?;
    met.resize(code.len(), None);
    for at in core::iter::once(0).chain(targets.iter().copied().flatten()) {
        let slot = met.get_mut(at).ok_or(Refusal::Size)?;
        if slot.is_none() {
            *slot = Some(u32::try_from(places.len()).map_err(|_| Refusal::Size)?);
            places.try_reserve(1).map_err(|_| Refusal::Size)?;
            places.push(Place::default());
        }
    }
    let queue = u8::try_from(program.threads.queue_words()).map_err(|_| Refusal::Size)?;
    let mut walk = Walk {
        program,
        rules,
        code,
        targets,
        queue,
        met,
        places,
        waiting: BinaryHeap::new(),
    };
    let entry = State {
        rf: rules.entry,
        held: 0,
        covers: Places::default(),
        own: Places {
            rf: if rules.started == Started::Every {
                rules.entry
            } else {
                0
            },
            acc: 0,
        },
        flag: Flag::default(),
        rtop_own: false,
        just_written: 0,
        uniform: 0,
        out: 0,
        access: Access::default(),
        last: program.single_segment,
        after_switch: false,
        switch: 0,
        ending: 0,
        barrier: false,
        arriving: 0,
        varyings: 0,
        landing: false,
        row: None,
        rows: 0,
        gave: false,
        unsettled: false,
        tile: 0,
        narrowed: false,
    };
    walk.reach(0, entry)?;
    walk.run()
}

/// An instruction paths may meet at: the entry, or where a branch lands.
#[derive(Clone, Copy, Default)]
struct Place {
    /// The state they reach it in; `None` before any has.
    state: Option<State>,
    /// Whether that changed since it was last walked from.
    waits: bool,
}

struct Walk<'p> {
    program: &'p Program,
    rules: &'p Rules,
    code: &'p [Instruction],
    targets: &'p [Option<usize>],
    /// The words the thread's share of the TMU's output queue holds.
    queue: u8,
    /// Each instruction's place in `places`, where paths may meet at it.
    met: Vec<Option<u32>>,
    places: Vec<Place>,
    /// The places waiting to be walked from, by where they lie.
    waiting: BinaryHeap<Reverse<usize>>,
}

impl Walk<'_> {
    /// The place at `at`, if paths may meet there.
    fn place(&mut self, at: usize) -> Option<&mut Place> {
        let slot = self.met.get(at).copied().flatten()?;
        self.places.get_mut(slot as usize)
    }

    /// The place at `at` reached in `state`.
    fn reach(&mut self, at: usize, state: State) -> Result<(), Refusal> {
        let place = self.place(at).ok_or(Refusal::End(at))?;
        let changed = match &mut place.state {
            None => {
                place.state = Some(state);
                true
            }
            Some(held) => held.meet(&state, at)?,
        };
        if changed && !core::mem::replace(&mut place.waits, true) {
            self.waiting.try_reserve(1).map_err(|_| Refusal::Size)?;
            self.waiting.push(Reverse(at));
        }
        Ok(())
    }

    fn run(&mut self) -> Result<(), Refusal> {
        let mut walks = self.code.len().saturating_mul(MAX_WALKS);
        while let Some(Reverse(from)) = self.waiting.pop() {
            let place = self.place(from).ok_or(Refusal::End(from))?;
            place.waits = false;
            let mut s = place.state.ok_or(Refusal::End(from))?;
            let mut taken: Option<Taken> = None;
            let mut ip = from;
            loop {
                walks = walks.checked_sub(1).ok_or(Refusal::Size)?;
                match *self.code.get(ip).ok_or(Refusal::End(ip))? {
                    Instruction::Branch(branch) => {
                        taken = Some(self.branch(&mut s, &branch, ip)?);
                    }
                    Instruction::Alu(alu) => self.alu(&mut s, &alu, ip)?,
                }
                self.settle(&mut s, ip)?;
                if s.ending == 1 {
                    break;
                }
                s.ending = s.ending.saturating_sub(1);
                if let Some(branch) = taken.take_if(|branch| branch.after == ip) {
                    let jumped = State {
                        uniform: branch.uniform,
                        ..s
                    };
                    self.reach(branch.to, jumped)?;
                    if !branch.falls {
                        break;
                    }
                }
                if ip + 1 >= self.code.len() {
                    return Err(Refusal::End(ip));
                }
                ip += 1;
                if self.met.get(ip).copied().flatten().is_some() {
                    self.reach(ip, s)?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// The branch at `ip`, whose own offset into the stream is the uniform it
    /// reads.
    fn branch(&self, s: &mut State, branch: &Branch, ip: usize) -> Result<Taken, Refusal> {
        let decided = branch.cond != BranchCond::Always;
        if decided && s.held & FLAGS == 0 {
            return Err(Refusal::Undefined(ip));
        }
        if s.switch != 0 || s.ending != 0 {
            return Err(Refusal::Branch(ip));
        }
        if self.holds_tile(s) || (decided && s.tile != 0) {
            return Err(Refusal::Tile(ip));
        }
        // The hardware votes over the coverage as it stood.
        if decided && s.narrowed && branch.ignore != MsfIgnore::None {
            return Err(Refusal::Sequence(ip));
        }
        let Uniform::Constant(skip) = self.uniform(s, ip)? else {
            return Err(Refusal::Uniforms(ip));
        };
        let skip = skip.cast_signed();
        if skip % 4 != 0 {
            return Err(Refusal::Uniforms(ip));
        }
        let uniform = i64::from(s.uniform) + i64::from(skip / 4);
        // The QPU fetches ahead from there, whether or not anything reads it.
        let uniform = u32::try_from(uniform)
            .ok()
            .filter(|&at| at as usize <= self.program.uniforms.len());
        let to = self.targets.get(ip).copied().flatten();
        s.after_switch = false;
        s.narrowed = false;
        s.just_written = 0;
        s.lands(false);
        Ok(Taken {
            after: ip + BRANCH - 1,
            to: to.ok_or(Refusal::Branch(ip))?,
            uniform: uniform.ok_or(Refusal::Uniforms(ip))?,
            falls: decided,
        })
    }

    /// The stream's next entry.
    fn uniform(&self, s: &mut State, ip: usize) -> Result<Uniform, Refusal> {
        let entry = self.program.uniforms.get(s.uniform as usize).copied();
        s.uniform += 1;
        entry.ok_or(Refusal::Uniforms(ip))
    }

    /// One instruction: what it reads, then what it writes, issues and
    /// signals.
    fn alu(&self, s: &mut State, alu: &Alu, ip: usize) -> Result<(), Refusal> {
        for input in [alu.add.a, alu.add.b, alu.mul.a, alu.mul.b]
            .into_iter()
            .flatten()
        {
            read(s, alu, input, ip)?;
        }
        let flags = match alu.cond {
            CondField::Flags(flags) => Some(flags),
            CondField::SignalDest(_) => None,
        };
        let reads_flags = is_first(alu.add.op)
            || flags.is_some_and(|flags| {
                flags.add_cond != Cond::Always
                    || flags.mul_cond != Cond::Always
                    || flags.add_update != Update::None
                    || flags.mul_update != Update::None
            });
        if (reads_flags && s.held & FLAGS == 0)
            || (alu.mul.op == MulOp::UMul24 && s.held & RTOP == 0)
        {
            return Err(Refusal::Undefined(ip));
        }
        end_slot(s, alu, ip)?;
        if s.switch != 0 && alu.add.op.is_sfu() {
            return Err(Refusal::Sequence(ip));
        }
        if destinations(alu).any(|dest| s.arriving & Places::bit(dest).rf != 0) {
            return Err(Refusal::Sequence(ip));
        }
        if (self.holds_tile(s) && reaches_past_lane(alu))
            || ((s.tile != 0 || reaches_tile(alu)) && follows_coverage(alu))
        {
            return Err(Refusal::Tile(ip));
        }
        self.vpm(s, alu, ip)?;
        if alu.signals.contains(Signals::WRTMUC) {
            self.configure(s, ip)?;
        }
        let conds = flags.map_or((Cond::Always, Cond::Always), |f| (f.add_cond, f.mul_cond));
        let (add, mul) = answers(s, alu, ip)?;
        crosses(s, alu, (add, mul), ip)?;
        let written = [
            (alu.add.dest, conds.0, alu.add.pack, add),
            (alu.mul.dest, conds.1, alu.mul.pack, mul),
        ];
        let flag = s.flag;
        for (dest, cond, pack, known) in written {
            let Some(dest) = dest else {
                continue;
            };
            let spread = dest == Dest::Magic(Magic::R5rep);
            if s.landing && spread {
                return Err(Refusal::Sequence(ip));
            }
            let known = Known {
                within: known.within && !spread,
                own: flag.admits(cond, known.own),
            };
            s.write(dest, cond == Cond::Always && pack == Pack::None, known);
            if let Dest::Magic(magic) = dest {
                if writes_tile(magic) {
                    let by = if alu.add.op == AddOp::VfPack && alu.add.dest == Some(dest) {
                        TileUse::Halves
                    } else {
                        TileUse::Word
                    };
                    self.tile(s, (by, magic == Magic::Tlbu), ip)?;
                } else {
                    self.issue(s, magic, cond, ip)?;
                }
            }
        }
        if flags.is_some_and(|flags| {
            flags.add_push != Push::None
                || flags.mul_push != Push::None
                || flags.add_update != Update::None
                || flags.mul_update != Update::None
        }) {
            s.held |= FLAGS;
        }
        if let Some(flags) = flags {
            s.flag = flag.after(flags.add_push, flags.add_update, add).after(
                flags.mul_push,
                flags.mul_update,
                mul,
            );
        }
        if alu.mul.op == MulOp::MultOp {
            s.held |= RTOP;
            s.rtop_own = mul.own;
        }
        s.just_written = accumulators(alu);
        s.narrowed = alu.add.op == AddOp::SetMsf;
        if s.narrowed {
            // A lane it told of may cover nothing now, and the TMU then leaves it what it
            // last held for another.
            (s.flag.set, s.flag.clear) = (false, false);
        }
        self.signals(s, alu, ip)
    }

    /// What is known of what the hardware gives a lane: nothing of one it never
    /// started, or gave nothing.
    const fn loaded(&self) -> Known {
        Known {
            within: false,
            own: matches!(self.rules.started, Started::Every),
        }
    }

    /// A read of a row the hardware filled, a write of one the program gives,
    /// or a wait for the writes.
    fn vpm(&self, s: &mut State, alu: &Alu, ip: usize) -> Result<(), Refusal> {
        if !is_vpm(alu.add.op) {
            return Ok(());
        }
        if alu.add.op == AddOp::VpmWt {
            s.unsettled = false;
            return Ok(());
        }
        let row = match (alu.add.a.map(|input| input.mux), alu.raddr_b) {
            (Some(Mux::B), ReadB::Imm(row)) => Some(row.value()),
            (Some(Mux::R5), _) => s.row.map(u32::from),
            _ => None,
        };
        let refused = Refusal::Rows(ip);
        let row = row.ok_or(refused)?;
        if alu.add.op == AddOp::LdVpmVIn {
            // What a program gives lies over what it was given.
            return if row < self.rules.numbers && !s.gave {
                Ok(())
            } else {
                Err(refused)
            };
        }
        if row >= self.rules.rows {
            return Err(refused);
        }
        s.rows |= 1u128.checked_shl(row).ok_or(refused)?;
        s.gave = true;
        s.unsettled = true;
        Ok(())
    }

    /// Whether the lanes may hold what the tile held before their program ran:
    /// of a pixel no fragment of its covers, what another context left there.
    fn holds_tile(&self, s: &State) -> bool {
        self.rules.reads_tile && s.tile != 0
    }

    /// The next of the tile buffer's accesses, made as `by`, the stream's next
    /// entry configuring it where `configured`: past the thread's last switch,
    /// which alone waits for the fragments before it to be done with its pixels.
    fn tile(
        &self,
        s: &mut State,
        (by, configured): (TileUse, bool),
        ip: usize,
    ) -> Result<(), Refusal> {
        let config = configured.then(|| self.uniform(s, ip)).transpose()?;
        let refused = Refusal::Tile(ip);
        let part = self.rules.tile.get(usize::from(s.tile)).ok_or(refused)?;
        let configured = match (config, part.config) {
            (Some(Uniform::Constant(word)), Some(config)) => word == tile_opening(config),
            (None, config) => config.is_none_or(|config| config == DEFAULT_TILE_CONFIG),
            _ => false,
        };
        let waited = s.last && s.switch == 0 && !self.program.single_segment;
        if !configured || by != part.by || !waited {
            return Err(refused);
        }
        s.tile += 1;
        Ok(())
    }

    /// A write of `magic`, under `cond`, toward a TMU access or a barrier.
    fn issue(&self, s: &mut State, magic: Magic, cond: Cond, ip: usize) -> Result<(), Refusal> {
        if magic.reaches_tmu() && s.barrier {
            // A barrier blocks at the switch with nothing in the TMU.
            return Err(Refusal::Sequence(ip));
        }
        let access = &mut s.access;
        if let Some(register) = Coordinate::of(magic) {
            if access.config == 0 {
                return Err(Refusal::Sequence(ip));
            }
            let given = access.given.with(register);
            access.given = given.ok_or(Refusal::Operation(ip))?;
            if register == Coordinate::Dref {
                access.reference = access.reference.given();
            }
            return Ok(());
        }
        if let Some(issue) = Issue::of(magic) {
            let back = self.lookup(*access, issue, cond, ip)?;
            s.access = Access::default();
            return self.owes(s, back, ip);
        }
        match magic {
            Magic::Syncb => {
                if s.out != 0 || access.data != 0 || s.barrier {
                    return Err(Refusal::Sequence(ip));
                }
                s.barrier = true;
            }
            Magic::Tmud => {
                access.data += 1;
                if access.data > 4 {
                    return Err(Refusal::Queue(ip));
                }
            }
            Magic::Tmua | Magic::Tmuau => {
                if access.config != 0 || access.given.count() != 0 {
                    return Err(Refusal::Sequence(ip));
                }
                let data = core::mem::take(&mut access.data);
                if u32::from(data) + 1 > self.program.threads.access_writes() {
                    return Err(Refusal::Queue(ip));
                }
                let config = if magic == Magic::Tmuau {
                    let Uniform::Constant(config) = self.uniform(s, ip)? else {
                        return Err(Refusal::Uniforms(ip));
                    };
                    config
                } else {
                    u32::MAX
                };
                let back =
                    returned(config, data, self.rules.quads).ok_or(Refusal::Operation(ip))?;
                self.owes(s, back, ip)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// `back` more words in the TMU's output queue.
    fn owes(&self, s: &mut State, back: u8, ip: usize) -> Result<(), Refusal> {
        s.out += back;
        if s.out > self.queue {
            return Err(Refusal::Queue(ip));
        }
        Ok(())
    }

    /// The words the lookup `access` describes returns, issued as `issue` under
    /// `cond`.
    fn lookup(&self, access: Access, issue: Issue, cond: Cond, ip: usize) -> Result<u8, Refusal> {
        // Unasked by its second word, the hardware answers none of a quad's lanes that no
        // fragment covers, which then hold what another context left.
        if access.config < 2 {
            return Err(Refusal::Sequence(ip));
        }
        let refused = Refusal::Operation(ip);
        let writes = u32::from(access.data) + access.given.count() + 1;
        if writes > self.program.threads.access_writes() {
            return Err(Refusal::Queue(ip));
        }
        let asked = Lookup {
            issue,
            given: access.given,
            writes: access.data != 0,
            returned: access.words,
            halves: access.halves,
            quads: access.quads,
            sampler: access.sampler,
            third: access.third,
        };
        let compared = !matches!(access.reference, Reference::Owed | Reference::Stray);
        if !compared || asked.shape().is_none() {
            return Err(refused);
        }
        // A write returns nothing, and the lanes it writes issue it; anything else every
        // lane that computes does, reading back what it asked for.
        let whole = if asked.writes {
            access.data == access.stores && (!access.quads || self.rules.quads)
        } else {
            cond == Cond::Always && access.quads == self.rules.quads
        };
        let back = u8::try_from(access.words.count_ones()).ok();
        back.filter(|_| whole).ok_or(refused)
    }

    /// The next configuration word of a lookup.
    fn configure(&self, s: &mut State, ip: usize) -> Result<(), Refusal> {
        if s.access.data != 0 || s.access.given.count() != 0 {
            return Err(Refusal::Sequence(ip));
        }
        let entry = self.uniform(s, ip)?;
        let refused = Refusal::Uniforms(ip);
        let access = &mut s.access;
        match (access.config, entry) {
            (0, Uniform::Texture { record, words }) => {
                let kind = self.program.records.get(record as usize).map(|r| r.kind);
                access.words = words;
                let stores = self.rules.stores.get(record as usize);
                access.stores = stores.copied().unwrap_or(0);
                access.reference = if kind == Some(RecordKind::Compared) {
                    Reference::Owed
                } else {
                    Reference::Unowed
                };
            }
            (1, Uniform::Sampler { quads, halves, .. }) => {
                (access.sampler, access.quads, access.halves) = (true, quads, halves);
            }
            (1, Uniform::Constant(flags)) if flags & !UNSAMPLED == 0 => {
                access.quads = P1_PER_PIXEL.get(flags) == 0;
                access.halves = P1_WORDS32.get(flags) == 0;
            }
            (2, Uniform::Constant(word)) => access.third = Third::of(word).ok_or(refused)?,
            _ => return Err(refused),
        }
        access.config += 1;
        Ok(())
    }

    /// What an instruction's signals do past configuring a lookup, a thread
    /// switch last.
    fn signals(&self, s: &mut State, alu: &Alu, ip: usize) -> Result<(), Refusal> {
        if alu.signals.contains(Signals::LDUNIF) || alu.signals.contains(Signals::LDUNIFRF) {
            let entry = self.uniform(s, ip)?;
            match alu.cond {
                CondField::SignalDest(dest) if alu.signals.contains(Signals::LDUNIFRF) => {
                    s.write(dest, true, Known::UNIFORM);
                }
                _ => {
                    // A varying's constant lands in the same register.
                    if s.landing {
                        return Err(Refusal::Sequence(ip));
                    }
                    s.write(Dest::Magic(Magic::R5), true, Known::UNIFORM);
                    s.row = match entry {
                        Uniform::Constant(row) => u8::try_from(row).ok(),
                        _ => None,
                    };
                }
            }
        }
        if alu.signals.contains(Signals::LDTMU) {
            s.out = s.out.checked_sub(1).ok_or(Refusal::Queue(ip))?;
            if let CondField::SignalDest(dest) = alu.cond {
                s.write(dest, true, self.loaded());
            }
        }
        if reads_tile(alu.signals) {
            let configured = alu.signals.contains(Signals::LDTLBU);
            self.tile(s, (TileUse::Read, configured), ip)?;
            if let CondField::SignalDest(dest) = alu.cond {
                s.write(dest, true, self.loaded());
            }
        }
        let loads = alu.signals.contains(Signals::LDVARY);
        if loads {
            // Its constant would land in the thread switched to.
            if s.switch != 0 {
                return Err(Refusal::Sequence(ip));
            }
            s.varyings += 1;
            if usize::from(s.varyings) > self.rules.varyings {
                return Err(Refusal::Varyings(ip));
            }
            if let CondField::SignalDest(dest) = alu.cond {
                s.write(dest, true, self.loaded());
            }
        }
        s.lands(loads);
        let switched = alu.signals.contains(Signals::THRSW);
        if switched {
            if s.ending != 0 {
                return Err(Refusal::Sequence(ip));
            }
            if s.after_switch && !s.last {
                s.last = true;
            } else if s.switch != 0 {
                return Err(Refusal::Sequence(ip));
            } else if s.last {
                if s.out != 0 || s.access != Access::default() {
                    return Err(Refusal::Queue(ip));
                }
                s.ending = SWITCH;
            } else {
                s.switch = SWITCH;
            }
        }
        s.after_switch = switched;
        Ok(())
    }

    /// An instruction's clocks run: an SFU's result a step nearer landing, a
    /// switch a step nearer taking effect, and the thread, at its last, found
    /// to have done what it must.
    fn settle(&self, s: &mut State, ip: usize) -> Result<(), Refusal> {
        let sfu = match self.code.get(ip) {
            Some(Instruction::Alu(alu)) if alu.add.op.is_sfu() => alu.add.dest,
            _ => None,
        };
        s.arriving = sfu.map_or(0, |dest| Places::bit(dest).rf);
        if s.switch != 0 {
            s.switch -= 1;
            if s.switch == 0 {
                // A store's data never waits across a switch for its address,
                // nor a lookup's words for its issue.
                if s.access != Access::default() {
                    return Err(Refusal::Queue(ip));
                }
                s.held = 0;
                s.covers.acc = 0;
                s.own.acc = 0;
                s.flag = Flag::default();
                s.rtop_own = false;
                s.row = None;
                s.barrier = false;
            }
        }
        if s.ending == 1 {
            if usize::from(s.varyings) != self.rules.varyings {
                return Err(Refusal::Varyings(ip));
            }
            let all = (1u128 << self.rules.rows) - 1;
            if s.rows != all || s.unsettled {
                return Err(Refusal::Rows(ip));
            }
            if usize::from(s.tile) != self.rules.tile.len() {
                return Err(Refusal::Tile(ip));
            }
        }
        Ok(())
    }
}

/// What is known of what the add and the multiply operation each answer;
/// refused where the coverage is set to anything but some of what each lane
/// covers: a lane covering what the hardware did not give it would show what
/// another context's fragments left there.
fn answers(s: &mut State, alu: &Alu, ip: usize) -> Result<(Known, Known), Refusal> {
    let within = |input: Option<Input>| {
        input.is_some_and(|input| s.covers.hold(alu, input, |value| value == 0))
    };
    let own = |input: Option<Input>| input.is_none_or(|input| s.own.hold(alu, input, |_| true));
    let [a, b] = [within(alu.add.a), within(alu.add.b)];
    let add = Known {
        within: match alu.add.op {
            AddOp::Msf => true,
            AddOp::And => a || b,
            AddOp::Or => a && b,
            _ => false,
        },
        own: own(alu.add.a)
            && own(alu.add.b)
            && match alu.add.op {
                AddOp::FlaFirst | AddOp::FlnaFirst => s.flag.own,
                AddOp::LdVpmVIn
                | AddOp::Revf
                | AddOp::FxCd
                | AddOp::FyCd
                | AddOp::XCd
                | AddOp::YCd => false,
                _ => true,
            },
    };
    let rotates = alu.signals.contains(Signals::ROT);
    let mul = Known {
        within: alu.mul.op == MulOp::Mov && within(alu.mul.a) && !rotates,
        own: own(alu.mul.a) && own(alu.mul.b) && (alu.mul.op != MulOp::UMul24 || s.rtop_own),
    };
    if alu.add.op == AddOp::SetMsf {
        if !a {
            return Err(Refusal::Coverage(ip));
        }
        // What was within the coverage before may not be within this.
        s.covers = Places::default();
        return Ok((
            add,
            Known {
                within: false,
                ..mul
            },
        ));
    }
    Ok((add, mul))
}

/// What `alu` takes from one lane to another, `add` and `mul` its answers: only
/// what the program made in every lane, rotated only once every lane has it.
fn crosses(s: &State, alu: &Alu, (add, mul): (Known, Known), ip: usize) -> Result<(), Refusal> {
    let spread = Some(Dest::Magic(Magic::R5rep));
    let rotates = alu.signals.contains(Signals::ROT);
    let own = (alu.add.dest != spread || add.own)
        && ((alu.mul.dest != spread && !rotates) || mul.own)
        && (!is_first(alu.add.op) || s.flag.own);
    if !own {
        return Err(Refusal::Crossing(ip));
    }
    let source = alu.mul.a.and_then(|input| input.mux.accumulator());
    if rotates && source.is_none_or(|k| s.just_written & (1 << k) != 0) {
        return Err(Refusal::Sequence(ip));
    }
    Ok(())
}

/// Where `alu` writes, by its operations and its signals, but for the constant of
/// a varying, which lands an instruction on.
fn destinations(alu: &Alu) -> impl Iterator<Item = Dest> {
    let signalled = match alu.cond {
        CondField::SignalDest(dest) => Some(dest),
        CondField::Flags(_) => None,
    };
    let loaded = alu.signals.contains(Signals::LDUNIF);
    let loaded = loaded.then_some(Dest::Magic(Magic::R5));
    [alu.add.dest, alu.mul.dest, signalled, loaded]
        .into_iter()
        .flatten()
}

/// Whether `alu` writes each register and accumulator once at most: nothing says
/// which of two writes lands last.
pub(super) fn writes_once(alu: &Alu) -> bool {
    let mut written = Places::default();
    destinations(alu).map(Places::bit).all(|at| {
        let once = written.rf & at.rf == 0 && written.acc & at.acc == 0;
        written.rf |= at.rf;
        written.acc |= at.acc;
        once
    })
}

/// The accumulators `alu` writes, each a bit.
fn accumulators(alu: &Alu) -> u8 {
    destinations(alu).fold(0, |written, dest| written | Places::bit(dest).acc)
}

/// Whether `alu` reads or sets the lanes' coverage, or hands the TMU work it does
/// by that: once the tile buffer is reached, its depth test takes samples from it.
fn follows_coverage(alu: &Alu) -> bool {
    matches!(alu.add.op, AddOp::Msf | AddOp::SetMsf)
        || alu.signals.contains(Signals::WRTMUC)
        || [alu.add.dest, alu.mul.dest]
            .into_iter()
            .flatten()
            .any(|dest| matches!(dest, Dest::Magic(magic) if starts_work(magic)))
}

/// Whether `alu` reads or writes the tile buffer.
fn reaches_tile(alu: &Alu) -> bool {
    reads_tile(alu.signals)
        || [alu.add.dest, alu.mul.dest]
            .into_iter()
            .flatten()
            .any(|dest| matches!(dest, Dest::Magic(magic) if writes_tile(magic)))
}

/// Whether `alu` takes a value from one lane to another, or out of its thread
/// but through the tile buffer.
fn reaches_past_lane(alu: &Alu) -> bool {
    matches!(alu.add.op, AddOp::FDx | AddOp::FDy)
        || is_first(alu.add.op)
        || alu.signals.contains(Signals::ROT)
        || alu.signals.contains(Signals::WRTMUC)
        || [alu.add.dest, alu.mul.dest]
            .into_iter()
            .flatten()
            .any(|dest| {
                matches!(dest, Dest::Magic(magic) if starts_work(magic) || magic == Magic::R5rep)
            })
}

/// The end's switch and its delay slots: no register written, no register
/// the thread's successor is given its payload in read, no uniform read
/// after the switch, nothing left landing or in the TMU, and no wait where
/// none may be.
fn end_slot(s: &State, alu: &Alu, ip: usize) -> Result<(), Refusal> {
    // In the last segment a switch ends the thread.
    let ends_here = alu.signals.contains(Signals::THRSW) && s.last;
    if s.ending == 0 && !ends_here {
        return Ok(());
    }
    let dests = [alu.add.dest, alu.mul.dest];
    let writes_file = dests
        .into_iter()
        .flatten()
        .any(|dest| matches!(dest, Dest::Reg(_)))
        || matches!(alu.cond, CondField::SignalDest(Dest::Reg(_)));
    let reads_entry = [alu.add.a, alu.add.b, alu.mul.a, alu.mul.b]
        .into_iter()
        .flatten()
        .any(|input| {
            let reg = match (input.mux, alu.raddr_b) {
                (Mux::A, _) => Some(alu.raddr_a.index()),
                (Mux::B, ReadB::Reg(reg)) => Some(reg.index()),
                _ => None,
            };
            reg.is_some_and(|reg| reg < ENTRY_REGISTERS)
        });
    let late_read = s.ending != 0 && alu.uniform_reads() > 0;
    // None may land in the end's window, where no register is written.
    let sfu_lands = alu.add.op.is_sfu() || (ends_here && s.arriving != 0);
    // Nothing may be left in the TMU for the thread after it.
    let works = dests
        .into_iter()
        .flatten()
        .any(|dest| matches!(dest, Dest::Magic(magic) if starts_work(magic)));
    let waits = is_vpm(alu.add.op) || (s.ending == 1 && alu.add.op == AddOp::TmuWt);
    if writes_file
        || reads_entry
        || late_read
        || sfu_lands
        || works
        || waits
        || alu.add.op == AddOp::SetMsf
        || alu.signals.contains(Signals::LDVARY)
        || s.barrier
    {
        return Err(Refusal::Sequence(ip));
    }
    Ok(())
}

fn read(s: &State, alu: &Alu, input: Input, ip: usize) -> Result<(), Refusal> {
    let defined = match input.mux {
        Mux::A => s.rf & (1 << alu.raddr_a.index()) != 0,
        Mux::B => match alu.raddr_b {
            ReadB::Imm(_) => true,
            ReadB::Reg(reg) => s.rf & (1 << reg.index()) != 0,
            ReadB::Rotate(_) => false,
        },
        mux => mux.accumulator().is_some_and(|k| s.held & (1 << k) != 0),
    };
    if defined {
        Ok(())
    } else {
        Err(Refusal::Undefined(ip))
    }
}

#[cfg(test)]
#[path = "walk_tests.rs"]
mod tests;
