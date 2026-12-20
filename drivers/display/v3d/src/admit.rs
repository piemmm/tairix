//! The driver's admission of a compiled program (`plans/GPU.md` GP9.3,
//! decision 4): what the compile sandbox answers is believed only once it is
//! checked whole, so the check, not the process, is the trust boundary.
//!
//! Every word must be an instruction the V3D defines and one the compiler
//! emits; every branch lands within the program and outside every delay
//! slot; the 4.2's sequence rules hold; and a forward walk over every path
//! proves each register, accumulator and flag written before it is read —
//! the payload alone written at entry, a thread switch losing the
//! accumulators, the flags and rtop — so no context reads another's
//! leftovers in the register file. The walk also holds the uniform stream to one position on
//! every path and never past its end, holds the TMU's queues to their depth,
//! and finds every path ending at the thread's end.

use alloc::vec::Vec;

use crate::program::{
    invocations, Binding, Program, RecordKind, Threads, Uniform, MAX_INSTRUCTIONS, MAX_RECORDS,
    MAX_UNIFORMS, PAYLOAD, SLOT_BYTES,
};
use crate::qpu::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Flags, Input, Instruction, Magic,
    MsfIgnore, MulOp, Mux, Pack, ReadB, Signals, Target, UniformTarget, Unpack, Update,
};
use crate::texture::{
    LOOKUP_OP, P1_FLAGS, P2_AUTOLOD_OFF, P2_COMPONENT, P2_GATHER, P2_OFFSETS, P2_OP,
};

/// What the pipeline the program is admitted for allows it.
#[derive(Copy, Clone, Debug)]
pub struct Layout<'a> {
    /// The bindings the pipeline's layout holds.
    pub bindings: &'a [Binding],
    /// The most workgroup memory a workgroup may take, in bytes.
    pub max_workgroup_bytes: u32,
    /// The most scratch a thread may take, in bytes.
    pub max_scratch_bytes: u32,
    /// The bytes of push constants the layout gives a dispatch.
    pub push_bytes: u32,
}

/// Why a program was not admitted.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// No instructions, or more than a program holds.
    Size,
    /// A word that decodes to no instruction.
    Decode(usize),
    /// An operation, signal, destination, condition or branch form the
    /// compiler never emits.
    Operation(usize),
    /// A register past the thread's part of the register file.
    Partition(usize),
    /// A register, accumulator or flag read before it is written on some
    /// path.
    Undefined(usize),
    /// A branch landing outside the program or in a delay slot, or a branch
    /// or thread switch inside another's delay slots.
    Branch(usize),
    /// A sequence rule broken: two peripheral accesses or two uniform reads
    /// in one instruction, thread switches too close, an SFU result landing
    /// past a switch, or the end's instructions doing what they may not.
    Sequence(usize),
    /// The uniform stream read past its end, at two positions where paths
    /// meet, or a branch's entry not its offset.
    Uniforms(usize),
    /// A uniform entry naming what the dispatch does not supply.
    Entry(usize),
    /// The TMU's output queue overflowed, read empty, or left holding words.
    Queue(usize),
    /// A path leaving the program other than at its end, or paths meeting in
    /// different states of a thread switch.
    End(usize),
    /// A binding, workgroup or scratch the layout does not allow.
    Layout,
}

/// [`State::held`]'s bit for flag A, past the six accumulators'.
const FLAGS: u8 = 1 << 6;

/// [`State::held`]'s bit for rtop.
const RTOP: u8 = 1 << 7;

/// Where a lookup not yet issued stands toward a reference to compare: the
/// TMU compares only through a depth's comparing state, and only with one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reference {
    /// Its state does not compare, and none was given.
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

/// What a path has written when it reaches an instruction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct State {
    rf: u64,
    /// The accumulators, flag A and rtop written, each a bit: what a thread
    /// switch loses. rtop is set only by an unconditional `multop`, which a
    /// `umul24` adds.
    held: u8,
    uniform: u32,
    out: u8,
    data: u8,
    /// The configuration words of a lookup not yet issued.
    config: u8,
    /// The channels its first configuration word asks returned.
    channels: u8,
    /// Its coordinates and parameters written.
    params: u8,
    /// Where it stands toward a reference to compare.
    reference: Reference,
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
    /// The SFU operations issued one and two instructions back, each a bit:
    /// a result lands up to two instructions after its operation.
    sfu_recent: u8,
}

impl State {
    fn meet(&mut self, other: &Self, ip: usize) -> Result<bool, Refusal> {
        if (
            self.uniform,
            self.out,
            (self.data, self.config, self.channels, self.params),
            self.reference,
            self.last,
            self.after_switch,
            self.switch,
            self.ending,
            self.barrier,
        ) != (
            other.uniform,
            other.out,
            (other.data, other.config, other.channels, other.params),
            other.reference,
            other.last,
            other.after_switch,
            other.switch,
            other.ending,
            other.barrier,
        ) {
            return Err(if self.uniform == other.uniform {
                Refusal::End(ip)
            } else {
                Refusal::Uniforms(ip)
            });
        }
        let before = *self;
        self.rf &= other.rf;
        self.held &= other.held;
        self.sfu_recent |= other.sfu_recent;
        Ok(*self != before)
    }
}

fn is_sfu(op: AddOp) -> bool {
    matches!(
        op,
        AddOp::Recip | AddOp::Rsqrt | AddOp::Exp | AddOp::Log | AddOp::Sin | AddOp::Rsqrt2
    )
}

/// Whether the compiler emits the add operation.
fn add_allowed(op: AddOp) -> bool {
    matches!(
        op,
        AddOp::Nop
            | AddOp::FAdd
            | AddOp::FSub
            | AddOp::Add
            | AddOp::Sub
            | AddOp::Min
            | AddOp::Max
            | AddOp::UMin
            | AddOp::UMax
            | AddOp::Shl
            | AddOp::Shr
            | AddOp::Asr
            | AddOp::Ror
            | AddOp::And
            | AddOp::Or
            | AddOp::Xor
            | AddOp::Not
            | AddOp::Neg
            | AddOp::FCmp
            | AddOp::FRound
            | AddOp::FToIn
            | AddOp::FTrunc
            | AddOp::FToIz
            | AddOp::FFloor
            | AddOp::FToUz
            | AddOp::FCeil
            | AddOp::IToF
            | AddOp::UToF
            | AddOp::Clz
            | AddOp::Tidx
            | AddOp::Eidx
            | AddOp::BarrierId
            | AddOp::TmuWt
    ) || is_sfu(op)
}

/// Whether the compiler emits the multiply operation.
fn mul_allowed(op: MulOp) -> bool {
    matches!(
        op,
        MulOp::Nop
            | MulOp::Add
            | MulOp::Sub
            | MulOp::UMul24
            | MulOp::SMul24
            | MulOp::MultOp
            | MulOp::FMov
            | MulOp::Mov
            | MulOp::FMul
    )
}

/// Whether the compiler writes the magic address.
fn magic_allowed(magic: Magic) -> bool {
    matches!(
        magic,
        Magic::R0
            | Magic::R1
            | Magic::R2
            | Magic::R3
            | Magic::R4
            | Magic::R5
            | Magic::Nop
            | Magic::Tmud
            | Magic::Tmua
            | Magic::Tmuau
            | Magic::Syncb
    ) || lookup_parameter(magic)
        || issues_lookup(magic)
}

/// Whether a write to `magic` gives a lookup a coordinate or parameter.
const fn lookup_parameter(magic: Magic) -> bool {
    matches!(
        magic,
        Magic::Tmut | Magic::Tmur | Magic::Tmui | Magic::Tmub | Magic::Tmudref | Magic::Tmuoff
    )
}

/// Whether a write to `magic` issues a lookup, its `s` coordinate.
const fn issues_lookup(magic: Magic) -> bool {
    matches!(
        magic,
        Magic::Tmus | Magic::Tmuscm | Magic::Tmusf | Magic::Tmuslod
    )
}

/// The fields of a lookup's third configuration word the compiler sets:
/// its level of detail off, a gather's component, a gather, and four-bit
/// offsets, beside the operation of a lookup.
const P2_FIELDS: u64 = P2_AUTOLOD_OFF.mask()
    | P2_COMPONENT.mask()
    | P2_GATHER.mask()
    | P2_OFFSETS[0].mask()
    | P2_OFFSETS[1].mask()
    | P2_OFFSETS[2].mask();

/// Whether `word` is a configuration word the compiler writes at place
/// `place` of a lookup's: its texture state's, its sampler state's or none,
/// and its third.
fn config_allowed(place: u8, word: Uniform) -> Option<u8> {
    match (place, word) {
        (0, Uniform::Texture { channels, .. }) => Some(channels),
        (1, Uniform::Sampler { .. }) => Some(0),
        (1, Uniform::Constant(flags)) if flags & !P1_FLAGS == 0 => Some(0),
        (2, Uniform::Constant(word)) => {
            let word = u64::from(word);
            let regular = P2_OP.get(word) == LOOKUP_OP;
            (regular && word & !(P2_FIELDS | P2_OP.mask()) == 0).then_some(0)
        }
        _ => None,
    }
}

fn acc_bit(mux: Mux) -> Option<u8> {
    match mux {
        Mux::R0 => Some(0),
        Mux::R1 => Some(1),
        Mux::R2 => Some(2),
        Mux::R3 => Some(3),
        Mux::R4 => Some(4),
        Mux::R5 => Some(5),
        Mux::A | Mux::B => None,
    }
}

fn magic_acc(magic: Magic) -> Option<u8> {
    match magic {
        Magic::R0 => Some(0),
        Magic::R1 => Some(1),
        Magic::R2 => Some(2),
        Magic::R3 => Some(3),
        Magic::R4 => Some(4),
        Magic::R5 => Some(5),
        _ => None,
    }
}

/// Which of an operation's flags a push or update reads.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum FlagKind {
    Zero,
    Negative,
    Carry,
}

fn flag_kind(push: crate::qpu::Push, update: Update) -> Option<FlagKind> {
    use crate::qpu::Push;
    match (push, update) {
        (Push::Z, _) | (_, Update::AndZ | Update::AndNz | Update::NorNz | Update::NorZ) => {
            Some(FlagKind::Zero)
        }
        (Push::N, _) | (_, Update::AndN | Update::AndNn | Update::NorNn | Update::NorN) => {
            Some(FlagKind::Negative)
        }
        (Push::C, _) | (_, Update::AndC | Update::AndNc | Update::NorNc | Update::NorC) => {
            Some(FlagKind::Carry)
        }
        (Push::None, Update::None) => None,
    }
}

/// Whether the compiler takes flag `kind` from the add operation: a carry
/// only from those that define one, zero and sign from integer results and
/// the float comparison.
fn add_flags(op: AddOp, kind: FlagKind) -> bool {
    match kind {
        FlagKind::Carry => matches!(op, AddOp::Add | AddOp::Sub | AddOp::Min | AddOp::FCmp),
        FlagKind::Zero | FlagKind::Negative => matches!(
            op,
            AddOp::Add
                | AddOp::Sub
                | AddOp::Min
                | AddOp::Max
                | AddOp::UMin
                | AddOp::UMax
                | AddOp::Shl
                | AddOp::Shr
                | AddOp::Asr
                | AddOp::Ror
                | AddOp::And
                | AddOp::Or
                | AddOp::Xor
                | AddOp::Not
                | AddOp::Neg
                | AddOp::FCmp
        ),
    }
}

/// Whether the compiler takes flag `kind` from the multiply operation.
fn mul_flags(op: MulOp, kind: FlagKind) -> bool {
    match kind {
        FlagKind::Carry => matches!(op, MulOp::Add | MulOp::Sub),
        FlagKind::Zero | FlagKind::Negative => matches!(op, MulOp::Add | MulOp::Sub | MulOp::Mov),
    }
}

/// The words a TMU access configured by `config` returns, given whether data
/// was written before it, if it is one the compiler makes.
fn returned(config: u32, data: u8) -> Option<u8> {
    if config >> 8 != 0x00ff_ffff || config & 0x80 == 0 {
        return None;
    }
    let op = (config >> 3) & 0xf;
    let ty = config & 7;
    let words = match ty {
        7 => Some(1),
        2 => Some(2),
        3 => Some(3),
        4 => Some(4),
        _ => None,
    };
    match (op, data) {
        (15, 0) => words,
        // A store's data is as many words as its type, no more and no fewer.
        (15, _) if Some(data) == words => Some(0),
        (0 | 2 | 4..=10, 1) if ty == 7 => Some(1),
        (3, 2) if ty == 2 => Some(1),
        _ => None,
    }
}

/// One instruction's checks that need no path.
fn check_static(alu: &Alu, ip: usize, threads: Threads) -> Result<(), Refusal> {
    let partition = threads.registers();
    if !add_allowed(alu.add.op) || !mul_allowed(alu.mul.op) {
        return Err(Refusal::Operation(ip));
    }
    let known =
        Signals::LDUNIF | Signals::LDUNIFRF | Signals::LDTMU | Signals::THRSW | Signals::WRTMUC;
    if !known.contains(alu.signals) {
        return Err(Refusal::Operation(ip));
    }
    for pack in [alu.add.pack, alu.mul.pack] {
        if pack != Pack::None {
            return Err(Refusal::Operation(ip));
        }
    }
    let inputs = [alu.add.a, alu.add.b, alu.mul.a, alu.mul.b];
    for input in inputs.into_iter().flatten() {
        let unpack_ok = match input.unpack {
            Unpack::None => true,
            Unpack::L | Unpack::H | Unpack::Abs => {
                alu.mul.op == MulOp::FMov && (alu.mul.a == Some(input))
            }
            _ => false,
        };
        if !unpack_ok {
            return Err(Refusal::Operation(ip));
        }
        let reg = match (input.mux, alu.raddr_b) {
            (Mux::A, _) => Some(alu.raddr_a.index()),
            (Mux::B, ReadB::Reg(reg)) => Some(reg.index()),
            _ => None,
        };
        if reg.is_some_and(|r| r >= partition) {
            return Err(Refusal::Partition(ip));
        }
    }
    let dests = [
        alu.add.dest,
        alu.mul.dest,
        match alu.cond {
            CondField::SignalDest(dest) => Some(dest),
            CondField::Flags(_) => None,
        },
    ];
    for dest in dests.into_iter().flatten() {
        match dest {
            Dest::Reg(reg) if reg.index() >= partition => return Err(Refusal::Partition(ip)),
            Dest::Magic(magic) if !magic_allowed(magic) => return Err(Refusal::Operation(ip)),
            _ => {}
        }
    }
    if is_sfu(alu.add.op) && !matches!(alu.add.dest, Some(Dest::Reg(_))) {
        return Err(Refusal::Operation(ip));
    }
    check_destinations(alu, ip)?;
    if let CondField::Flags(flags) = alu.cond {
        check_flags(alu, flags, ip)?;
    }
    check_sequence(alu, ip)
}

/// Whether a write to `magic` hands the TMU or the barrier work.
const fn starts_work(magic: Magic) -> bool {
    magic.reaches_tmu() || matches!(magic, Magic::Syncb)
}

/// Each destination one its operation writes as the compiler writes it: a
/// signal's into the register file or an accumulator, never a peripheral;
/// `tmuwt` and `multop` into nothing; `syncb` by `barrierid` alone, which
/// writes nothing else; the TMU's data, its addresses and a sync whole, so
/// every lane issues each access and reads back what it asked for.
fn check_destinations(alu: &Alu, ip: usize) -> Result<(), Refusal> {
    let refused = Err(Refusal::Operation(ip));
    if let CondField::SignalDest(dest) = alu.cond {
        let held = match dest {
            Dest::Reg(_) => true,
            Dest::Magic(magic) => magic_acc(magic).is_some(),
        };
        if !held {
            return refused;
        }
    }
    let nothing = Some(Dest::Magic(Magic::Nop));
    let sync = Some(Dest::Magic(Magic::Syncb));
    if (alu.add.op == AddOp::TmuWt && alu.add.dest != nothing)
        || (alu.mul.op == MulOp::MultOp && alu.mul.dest != nothing)
        || ((alu.add.op == AddOp::BarrierId) != (alu.add.dest == sync))
        || alu.mul.dest == sync
    {
        return refused;
    }
    let (add_cond, mul_cond) = match alu.cond {
        CondField::Flags(flags) => (flags.add_cond, flags.mul_cond),
        CondField::SignalDest(_) => (Cond::Always, Cond::Always),
    };
    // A lookup's issue alone may be predicated: a write issued only by the
    // lanes it writes, which the walk holds to a write.
    for (dest, cond) in [(alu.add.dest, add_cond), (alu.mul.dest, mul_cond)] {
        let whole_only = matches!(dest, Some(Dest::Magic(magic))
            if starts_work(magic) && !issues_lookup(magic));
        if whole_only && cond != Cond::Always {
            return refused;
        }
    }
    Ok(())
}

/// The conditions and flag writes of an instruction: none the compiler does
/// not use, and a flag taken only from an operation that defines it.
fn check_flags(alu: &Alu, flags: Flags, ip: usize) -> Result<(), Refusal> {
    use crate::qpu::Push;
    for cond in [flags.add_cond, flags.mul_cond] {
        if matches!(cond, Cond::IfB | Cond::IfNb) {
            return Err(Refusal::Operation(ip));
        }
    }
    // A slot doing nothing neither writes under a condition nor sets flags:
    // the compiler gives a flag's value an operation.
    let idle = |nop: bool, cond: Cond, push: Push, update: Update| {
        nop && (cond != Cond::Always || push != Push::None || update != Update::None)
    };
    if idle(
        alu.add.op == AddOp::Nop,
        flags.add_cond,
        flags.add_push,
        flags.add_update,
    ) || idle(
        alu.mul.op == MulOp::Nop,
        flags.mul_cond,
        flags.mul_push,
        flags.mul_update,
    ) {
        return Err(Refusal::Operation(ip));
    }
    let add_kind = flag_kind(flags.add_push, flags.add_update);
    let mul_kind = flag_kind(flags.mul_push, flags.mul_update);
    if add_kind.is_some_and(|kind| !add_flags(alu.add.op, kind))
        || mul_kind.is_some_and(|kind| !mul_flags(alu.mul.op, kind))
    {
        return Err(Refusal::Operation(ip));
    }
    Ok(())
}

/// One peripheral access and one uniform read an instruction.
fn check_sequence(alu: &Alu, ip: usize) -> Result<(), Refusal> {
    let magic =
        |dest: Option<Dest>, m: &[Magic]| matches!(dest, Some(Dest::Magic(x)) if m.contains(&x));
    let tmu = |dest: Option<Dest>| matches!(dest, Some(Dest::Magic(m)) if m.reaches_tmu());
    let peripherals = [
        tmu(alu.add.dest),
        tmu(alu.mul.dest),
        alu.signals.contains(Signals::WRTMUC),
        magic(alu.add.dest, &[Magic::Syncb]),
        magic(alu.mul.dest, &[Magic::Syncb]),
        is_sfu(alu.add.op),
        alu.add.op == AddOp::TmuWt,
        alu.signals.contains(Signals::LDTMU),
    ];
    // Both slots writing TMUAU are two peripheral accesses, so counting that
    // write once misses no read of the stream.
    if peripherals.iter().filter(|&&p| p).count() > 1 || uniform_reads(alu) > 1 {
        return Err(Refusal::Sequence(ip));
    }
    Ok(())
}

/// The uniform stream's reads an instruction makes.
fn uniform_reads(alu: &Alu) -> u32 {
    let tmuau = |d: Option<Dest>| matches!(d, Some(Dest::Magic(Magic::Tmuau)));
    u32::from(alu.signals.contains(Signals::LDUNIF) || alu.signals.contains(Signals::LDUNIFRF))
        + u32::from(alu.signals.contains(Signals::WRTMUC))
        + u32::from(tmuau(alu.add.dest) || tmuau(alu.mul.dest))
}

fn check_entries(program: &Program, layout: &Layout<'_>) -> Result<(), Refusal> {
    let descriptor = |binding: u32, element: u32| {
        program
            .bindings
            .get(binding as usize)
            .is_some_and(|b| element < b.count)
    };
    if program.records.len() > MAX_RECORDS
        || !program
            .records
            .iter()
            .all(|record| descriptor(record.binding, record.element))
    {
        return Err(Refusal::Layout);
    }
    let record = |record: u32| program.records.get(record as usize).map(|r| r.kind);
    for (at, uniform) in program.uniforms.iter().enumerate() {
        let ok = match *uniform {
            Uniform::Address { binding, element }
            | Uniform::Range { binding, element }
            | Uniform::View {
                binding, element, ..
            } => descriptor(binding, element),
            Uniform::Texture {
                record: r,
                channels,
            } => {
                channels >> 4 == 0
                    && matches!(
                        record(r),
                        Some(RecordKind::Sampled | RecordKind::Texels | RecordKind::Compared)
                    )
            }
            Uniform::Sampler { record: r } => record(r) == Some(RecordKind::Sampler),
            Uniform::Push(byte) => {
                byte % 4 == 0
                    && byte
                        .checked_add(4)
                        .is_some_and(|end| end <= layout.push_bytes)
            }
            Uniform::Constant(_)
            | Uniform::PushAddress
            | Uniform::PushRange
            | Uniform::Workgroups(_)
            | Uniform::WorkgroupBase(_)
            | Uniform::WorkgroupMemory
            | Uniform::Scratch
            | Uniform::ScratchStride
            | Uniform::Discard => true,
        };
        if !ok {
            return Err(Refusal::Entry(at));
        }
    }
    Ok(())
}

fn check_layout(program: &Program, layout: &Layout<'_>) -> Result<(), Refusal> {
    let fits = invocations(program.workgroup_size).is_some()
        && program.workgroup_bytes.is_multiple_of(4)
        && program.workgroup_bytes <= layout.max_workgroup_bytes
        && program.scratch_bytes.is_multiple_of(SLOT_BYTES)
        && program.scratch_bytes <= layout.max_scratch_bytes;
    let bound = program.bindings.iter().all(|b| {
        layout
            .bindings
            .iter()
            .any(|l| l.set == b.set && l.number == b.number && l.count >= b.count)
    });
    if fits && bound {
        Ok(())
    } else {
        Err(Refusal::Layout)
    }
}

/// `program` admitted for a pipeline of `layout`.
///
/// # Errors
///
/// A [`Refusal`] naming the first thing found that is not admitted.
#[expect(
    clippy::too_many_lines,
    reason = "one walk over every path, each instruction's transfer in place"
)]
pub fn admit(program: &Program, layout: &Layout<'_>) -> Result<(), Refusal> {
    let len = program.code.len();
    if len == 0 || len > MAX_INSTRUCTIONS || program.uniforms.len() > MAX_UNIFORMS {
        return Err(Refusal::Size);
    }
    check_layout(program, layout)?;
    check_entries(program, layout)?;
    let mut code = Vec::new();
    code.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    for (ip, &word) in program.code.iter().enumerate() {
        let instruction = Instruction::decode(word).map_err(|_| Refusal::Decode(ip))?;
        if let Instruction::Alu(alu) = &instruction {
            check_static(alu, ip, program.threads)?;
        }
        code.push(instruction);
    }
    // Branches: their forms, their targets, and every delay slot.
    let mut in_slot = Vec::new();
    in_slot.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    in_slot.resize(len, false);
    let mut targets = Vec::new();
    targets.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    targets.resize(len, None);
    for (ip, instruction) in code.iter().enumerate() {
        let Instruction::Branch(branch) = instruction else {
            continue;
        };
        let Branch {
            cond,
            ignore,
            target,
            uniforms,
        } = *branch;
        let Target::Relative(offset) = target else {
            return Err(Refusal::Operation(ip));
        };
        // A lane never dispatched votes on nothing: its registers hold what
        // its slot's last thread left.
        let votes_right = if cond == BranchCond::Always {
            ignore == MsfIgnore::None
        } else {
            ignore == MsfIgnore::Lane
        };
        if uniforms != Some(UniformTarget::Relative)
            || matches!(cond, BranchCond::A0 | BranchCond::Na0)
            || !votes_right
        {
            return Err(Refusal::Operation(ip));
        }
        let to = i64::try_from(ip + 4).map_err(|_| Refusal::Size)? + i64::from(offset / 8);
        let to = usize::try_from(to).map_err(|_| Refusal::Branch(ip))?;
        if to >= len {
            return Err(Refusal::Branch(ip));
        }
        if let Some(slot) = targets.get_mut(ip) {
            *slot = Some(to);
        }
        for k in 1..=3 {
            match in_slot.get_mut(ip + k) {
                Some(slot) => *slot = true,
                None => return Err(Refusal::Branch(ip)),
            }
        }
    }
    for (ip, instruction) in code.iter().enumerate() {
        let slot = in_slot.get(ip).copied().unwrap_or(false);
        if slot {
            let reads = match instruction {
                Instruction::Branch(_) => true,
                Instruction::Alu(alu) => {
                    alu.signals.contains(Signals::THRSW) || uniform_reads(alu) > 0
                }
            };
            if reads {
                return Err(Refusal::Branch(ip));
            }
        }
        if let Some(to) = targets.get(ip).copied().flatten() {
            if in_slot.get(to).copied().unwrap_or(true) {
                return Err(Refusal::Branch(ip));
            }
        }
    }
    // Every path, from the payload.
    let mut rf0 = 0u64;
    for r in PAYLOAD {
        rf0 |= 1 << r;
    }
    let entry = State {
        rf: rf0,
        held: 0,
        uniform: 0,
        out: 0,
        data: 0,
        config: 0,
        channels: 0,
        params: 0,
        reference: Reference::Unowed,
        last: program.single_segment,
        after_switch: false,
        switch: 0,
        ending: 0,
        barrier: false,
        sfu_recent: 0,
    };
    let mut states: Vec<Option<State>> = Vec::new();
    states.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    states.resize(len, None);
    if let Some(slot) = states.get_mut(0) {
        *slot = Some(entry);
    }
    // Each instruction is queued at most once at a time, so the worklist
    // never holds more than the program.
    let mut work: Vec<usize> = Vec::new();
    work.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    work.push(0);
    let mut queued: Vec<bool> = Vec::new();
    queued.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    queued.resize(len, false);
    if let Some(first) = queued.first_mut() {
        *first = true;
    }
    let queue = u8::try_from(program.threads.queue_words()).map_err(|_| Refusal::Size)?;
    let uniforms = u32::try_from(program.uniforms.len()).map_err(|_| Refusal::Size)?;
    // A branch decided at its instruction, taken after its delay slots: its
    // target and its uniform position, for the slot that jumps.
    let mut jumps: Vec<Option<(usize, u32)>> = Vec::new();
    jumps.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    jumps.resize(len, None);
    while let Some(ip) = work.pop() {
        if let Some(slot) = queued.get_mut(ip) {
            *slot = false;
        }
        let Some(mut s) = states.get(ip).copied().flatten() else {
            continue;
        };
        let instruction = *code.get(ip).ok_or(Refusal::End(ip))?;
        let mut thread_switch = false;
        match instruction {
            Instruction::Branch(branch) => {
                if branch.cond != BranchCond::Always && s.held & FLAGS == 0 {
                    return Err(Refusal::Undefined(ip));
                }
                if s.switch != 0 || s.ending != 0 {
                    return Err(Refusal::Branch(ip));
                }
                if s.uniform >= uniforms {
                    return Err(Refusal::Uniforms(ip));
                }
                let Some(Uniform::Constant(skip)) =
                    program.uniforms.get(s.uniform as usize).copied()
                else {
                    return Err(Refusal::Uniforms(ip));
                };
                s.uniform += 1;
                let skip = skip.cast_signed();
                if skip % 4 != 0 {
                    return Err(Refusal::Uniforms(ip));
                }
                let to_uniform = i64::from(s.uniform) + i64::from(skip / 4);
                let to_uniform = u32::try_from(to_uniform).map_err(|_| Refusal::Uniforms(ip))?;
                let to = targets
                    .get(ip)
                    .copied()
                    .flatten()
                    .ok_or(Refusal::Branch(ip))?;
                if let Some(slot) = jumps.get_mut(ip + 3) {
                    *slot = Some((to, to_uniform));
                }
                s.after_switch = false;
            }
            Instruction::Alu(alu) => {
                // Reads.
                for input in [alu.add.a, alu.add.b, alu.mul.a, alu.mul.b]
                    .into_iter()
                    .flatten()
                {
                    read(&s, &alu, input, ip)?;
                }
                let flags = match alu.cond {
                    CondField::Flags(flags) => Some(flags),
                    CondField::SignalDest(_) => None,
                };
                if let Some(flags) = flags {
                    let reads_flags = flags.add_cond != Cond::Always
                        || flags.mul_cond != Cond::Always
                        || flags.add_update != Update::None
                        || flags.mul_update != Update::None;
                    if reads_flags && s.held & FLAGS == 0 {
                        return Err(Refusal::Undefined(ip));
                    }
                }
                if alu.mul.op == MulOp::UMul24 && s.held & RTOP == 0 {
                    return Err(Refusal::Undefined(ip));
                }
                // In the last segment a switch ends the thread.
                let ends_here = alu.signals.contains(Signals::THRSW) && s.last;
                if s.ending != 0 || ends_here {
                    // The end's switch and its delay slots: no register
                    // written, no payload register read, no uniform read
                    // after the switch, no wait in the last.
                    let writes_rf = [alu.add.dest, alu.mul.dest]
                        .into_iter()
                        .flatten()
                        .any(|d| matches!(d, Dest::Reg(_)))
                        || matches!(alu.cond, CondField::SignalDest(Dest::Reg(_)));
                    let reads_payload = [alu.add.a, alu.add.b, alu.mul.a, alu.mul.b]
                        .into_iter()
                        .flatten()
                        .any(|i| {
                            let reg = match (i.mux, alu.raddr_b) {
                                (Mux::A, _) => Some(alu.raddr_a.index()),
                                (Mux::B, ReadB::Reg(r)) => Some(r.index()),
                                _ => None,
                            };
                            reg.is_some_and(|r| r < 3)
                        });
                    let late_read = s.ending != 0 && uniform_reads(&alu) > 0;
                    // An SFU result lands up to two instructions on: none may
                    // land in the end's window, where no register is written.
                    let sfu_lands = is_sfu(alu.add.op) || (ends_here && s.sfu_recent != 0);
                    // Nothing may be left in the TMU for the thread after it.
                    let peripheral = [alu.add.dest, alu.mul.dest]
                        .into_iter()
                        .flatten()
                        .any(|d| matches!(d, Dest::Magic(magic) if starts_work(magic)));
                    if writes_rf
                        || reads_payload
                        || late_read
                        || sfu_lands
                        || peripheral
                        || s.barrier
                        || (s.ending == 1 && alu.add.op == AddOp::TmuWt)
                    {
                        return Err(Refusal::Sequence(ip));
                    }
                }
                if s.switch != 0 && is_sfu(alu.add.op) {
                    return Err(Refusal::Sequence(ip));
                }
                // Writes.
                let conds =
                    flags.map_or((Cond::Always, Cond::Always), |f| (f.add_cond, f.mul_cond));
                for (dest, cond) in [(alu.add.dest, conds.0), (alu.mul.dest, conds.1)] {
                    if let Some(dest) = dest {
                        write(&mut s, dest, cond == Cond::Always);
                        let tmu = matches!(dest, Dest::Magic(m) if m.reaches_tmu());
                        if tmu && s.barrier {
                            // A barrier blocks at the switch with nothing in the TMU.
                            return Err(Refusal::Sequence(ip));
                        }
                        match dest {
                            Dest::Magic(Magic::Syncb) => {
                                if s.out != 0 || s.data != 0 || s.barrier {
                                    return Err(Refusal::Sequence(ip));
                                }
                                s.barrier = true;
                            }
                            Dest::Magic(Magic::Tmud) => {
                                s.data += 1;
                                if s.data > 4 {
                                    return Err(Refusal::Queue(ip));
                                }
                            }
                            Dest::Magic(magic) if lookup_parameter(magic) => {
                                if s.config == 0 {
                                    return Err(Refusal::Sequence(ip));
                                }
                                s.params += 1;
                                if magic == Magic::Tmudref {
                                    s.reference = s.reference.given();
                                }
                            }
                            Dest::Magic(magic) if issues_lookup(magic) => {
                                if s.config == 0 {
                                    return Err(Refusal::Sequence(ip));
                                }
                                let writes = u32::from(s.data) + u32::from(s.params) + 1;
                                if writes > program.threads.access_writes() {
                                    return Err(Refusal::Queue(ip));
                                }
                                if matches!(s.reference, Reference::Owed | Reference::Stray) {
                                    return Err(Refusal::Operation(ip));
                                }
                                // A write returns nothing; anything else every
                                // lane issues, reading back what it asked for.
                                let back = if s.data == 0 {
                                    if cond != Cond::Always || s.channels == 0 {
                                        return Err(Refusal::Operation(ip));
                                    }
                                    u8::try_from(s.channels.count_ones())
                                        .map_err(|_| Refusal::Operation(ip))?
                                } else if s.channels == 0 {
                                    0
                                } else {
                                    return Err(Refusal::Operation(ip));
                                };
                                s.out += back;
                                if s.out > queue {
                                    return Err(Refusal::Queue(ip));
                                }
                                (s.config, s.channels, s.params, s.data) = (0, 0, 0, 0);
                                s.reference = Reference::Unowed;
                            }
                            Dest::Magic(Magic::Tmua | Magic::Tmuau) => {
                                if s.config != 0 || s.params != 0 {
                                    return Err(Refusal::Sequence(ip));
                                }
                                let config = if dest == Dest::Magic(Magic::Tmuau) {
                                    if s.uniform >= uniforms {
                                        return Err(Refusal::Uniforms(ip));
                                    }
                                    let Some(Uniform::Constant(c)) =
                                        program.uniforms.get(s.uniform as usize).copied()
                                    else {
                                        return Err(Refusal::Uniforms(ip));
                                    };
                                    s.uniform += 1;
                                    c
                                } else {
                                    u32::MAX
                                };
                                let back =
                                    returned(config, s.data).ok_or(Refusal::Operation(ip))?;
                                s.data = 0;
                                s.out += back;
                                if s.out > queue {
                                    return Err(Refusal::Queue(ip));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(flags) = flags {
                    if flags.add_push != crate::qpu::Push::None
                        || flags.mul_push != crate::qpu::Push::None
                        || flags.add_update != Update::None
                        || flags.mul_update != Update::None
                    {
                        s.held |= FLAGS;
                    }
                }
                if alu.mul.op == MulOp::MultOp && conds.1 == Cond::Always {
                    s.held |= RTOP;
                }
                if alu.signals.contains(Signals::WRTMUC) {
                    if s.uniform >= uniforms || s.data != 0 || s.params != 0 {
                        return Err(Refusal::Sequence(ip));
                    }
                    let entry = program
                        .uniforms
                        .get(s.uniform as usize)
                        .copied()
                        .ok_or(Refusal::Uniforms(ip))?;
                    let channels = config_allowed(s.config, entry).ok_or(Refusal::Uniforms(ip))?;
                    if s.config == 0 {
                        s.channels = channels;
                        let compares = matches!(entry, Uniform::Texture { record, .. }
                            if program.records.get(record as usize).map(|r| r.kind)
                                == Some(RecordKind::Compared));
                        s.reference = if compares {
                            Reference::Owed
                        } else {
                            Reference::Unowed
                        };
                    }
                    s.config += 1;
                    s.uniform += 1;
                }
                if alu.signals.contains(Signals::LDUNIF) || alu.signals.contains(Signals::LDUNIFRF)
                {
                    if s.uniform >= uniforms {
                        return Err(Refusal::Uniforms(ip));
                    }
                    s.uniform += 1;
                    match alu.cond {
                        CondField::SignalDest(dest) if alu.signals.contains(Signals::LDUNIFRF) => {
                            write(&mut s, dest, true);
                        }
                        _ => s.held |= 1 << 5,
                    }
                }
                if alu.signals.contains(Signals::LDTMU) {
                    if s.out == 0 {
                        return Err(Refusal::Queue(ip));
                    }
                    s.out -= 1;
                    if let CondField::SignalDest(dest) = alu.cond {
                        write(&mut s, dest, true);
                    }
                }
                if alu.signals.contains(Signals::THRSW) {
                    thread_switch = true;
                    if s.ending != 0 {
                        return Err(Refusal::Sequence(ip));
                    }
                    if s.after_switch && !s.last {
                        s.last = true;
                    } else if s.switch != 0 {
                        return Err(Refusal::Sequence(ip));
                    } else if s.last {
                        if s.out != 0 || s.data != 0 || s.config != 0 || s.params != 0 {
                            return Err(Refusal::Queue(ip));
                        }
                        s.ending = 3;
                    } else {
                        s.switch = 3;
                    }
                }
            }
        }
        s.after_switch = thread_switch;
        let issued_sfu = matches!(instruction, Instruction::Alu(alu) if is_sfu(alu.add.op));
        s.sfu_recent = ((s.sfu_recent << 1) | u8::from(issued_sfu)) & 0b11;
        // The clocks of a switch and an end.
        if s.switch != 0 {
            s.switch -= 1;
            if s.switch == 0 {
                // A store's data never waits across a switch for its address,
                // nor a lookup's words for its issue.
                if s.data != 0 || s.config != 0 || s.params != 0 {
                    return Err(Refusal::Queue(ip));
                }
                s.held = 0;
                s.barrier = false;
            }
        }
        if s.ending != 0 {
            s.ending -= 1;
            if s.ending == 0 {
                continue;
            }
        }
        let next = match jumps.get(ip).copied().flatten() {
            Some((to, uniform)) => {
                let mut taken = s;
                taken.uniform = uniform;
                let falls = !matches!(
                    code.get(ip - 3),
                    Some(Instruction::Branch(Branch {
                        cond: BranchCond::Always,
                        ..
                    }))
                );
                [Some((to, taken)), falls.then_some((ip + 1, s))]
            }
            None => [Some((ip + 1, s)), None],
        };
        for (to, state) in next.into_iter().flatten() {
            if to >= len {
                return Err(Refusal::End(ip));
            }
            let slot = states.get_mut(to).ok_or(Refusal::End(ip))?;
            let changed = match slot {
                None => {
                    *slot = Some(state);
                    true
                }
                Some(existing) => existing.meet(&state, to)?,
            };
            let waiting = queued.get_mut(to).ok_or(Refusal::End(ip))?;
            if changed && !*waiting {
                *waiting = true;
                work.push(to);
            }
        }
    }
    Ok(())
}

fn read(s: &State, alu: &Alu, input: Input, ip: usize) -> Result<(), Refusal> {
    let defined = match input.mux {
        Mux::A => s.rf & (1 << alu.raddr_a.index()) != 0,
        Mux::B => match alu.raddr_b {
            ReadB::Imm(_) => true,
            ReadB::Reg(reg) => s.rf & (1 << reg.index()) != 0,
        },
        mux => acc_bit(mux).is_some_and(|k| s.held & (1 << k) != 0),
    };
    if defined {
        Ok(())
    } else {
        Err(Refusal::Undefined(ip))
    }
}

/// `dest` written: defined by a whole write, and by a conditional one only
/// where it already was.
fn write(s: &mut State, dest: Dest, whole: bool) {
    match dest {
        Dest::Reg(reg) => {
            if whole {
                s.rf |= 1 << reg.index();
            }
        }
        Dest::Magic(magic) => {
            if let (Some(k), true) = (magic_acc(magic), whole) {
                s.held |= 1 << k;
            }
        }
    }
}

#[cfg(test)]
#[path = "admit_tests.rs"]
pub(crate) mod tests;
