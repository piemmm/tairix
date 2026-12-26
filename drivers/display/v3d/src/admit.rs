//! The driver's admission of a compiled program (`plans/GPU.md` GP9.3,
//! decision 4, and GP9.8, decision 17): what the compile sandbox answers is
//! believed only once it is checked whole, so the check, not the process, is
//! the trust boundary.
//!
//! Every word must be an instruction the V3D defines and one the compiler
//! emits for the program's stage; every branch lands within the program and
//! outside every delay slot; the 4.2's sequence rules hold; and a forward walk
//! over every path (`walk`) proves each register, accumulator and flag
//! written before it is read — the payload alone written at entry, a thread
//! switch losing the accumulators, the flags and rtop — so no context reads
//! another's leftovers in the register file, and that a draw's program leaves
//! none of another's in what it gives. The walk also holds the uniform stream
//! to one position on every path and never past its end, holds the TMU's
//! queues to their depth, and finds every path ending at the thread's end.

mod walk;

use alloc::vec::Vec;

use tairix_inline::ArrayVec;
use tairix_spirv::Stage;

use crate::cl::MAX_TARGETS;
use crate::program::{
    invocations, Binding, Form, Program, RecordKind, Setting, Threads, TileAccess, Uniform,
    CENTRE_W, CENTROID_W, MAX_INSTRUCTIONS, MAX_RECORDS, MAX_UNIFORMS, MAX_VARYINGS, PAYLOAD,
    RASTER_DEPTH, SAMPLES, SHADED_ROWS, SLOT_BYTES,
};
use crate::qpu::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Flags, Instruction, Magic, MsfIgnore,
    MulOp, Mux, Pack, ReadB, Signals, Target, UniformTarget, Unpack, Update,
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
    /// A uniform entry naming what the dispatch or draw does not supply.
    Entry(usize),
    /// The TMU's output queue overflowed, read empty, or left holding words.
    Queue(usize),
    /// A path leaving the program other than at its end, or paths meeting in
    /// different states of a thread switch.
    End(usize),
    /// A row of the VPM read that holds no number of the vertex's, or once one is
    /// written; one written past those the stage gives or nowhere the program
    /// proves; or a path ending with one unwritten or still landing.
    Rows(usize),
    /// A varying loaded past those the program names, or a path ending with
    /// one unloaded.
    Varyings(usize),
    /// The lanes told to cover a sample not proved theirs.
    Coverage(usize),
    /// The tile buffer reached before the program's last switch, which one
    /// started past it never makes, or other than as its pipeline has it in
    /// turn; a path ending with an access unmade; or, once it is read, anything
    /// but each lane's own arithmetic.
    Tile(usize),
    /// A binding, workgroup or scratch the layout does not allow, or a program
    /// of another stage's form than the pipeline's.
    Layout,
}

#[cfg(any(test, feature = "test-support"))]
impl Refusal {
    /// The instruction, or the stream's entry, found wrong, where it is one's.
    #[must_use]
    pub const fn at(self) -> Option<usize> {
        match self {
            Self::Decode(at)
            | Self::Operation(at)
            | Self::Partition(at)
            | Self::Undefined(at)
            | Self::Branch(at)
            | Self::Sequence(at)
            | Self::Uniforms(at)
            | Self::Entry(at)
            | Self::Queue(at)
            | Self::Rows(at)
            | Self::Varyings(at)
            | Self::Coverage(at)
            | Self::Tile(at)
            | Self::End(at) => Some(at),
            Self::Size | Self::Layout => None,
        }
    }
}

/// What a stage's programs may do, and what each must have done by its end.
struct Rules {
    stage: Stage,
    /// Whether its lanes read their quads' others: every lane of a quad then
    /// loads and votes as a covered one does, so that none of them holds what
    /// another context left.
    quads: bool,
    /// The registers of the file written as the thread starts, each a bit.
    entry: u64,
    /// The components of varyings it loads.
    varyings: usize,
    /// The rows of the VPM the hardware fills that it reads.
    numbers: u32,
    /// The rows it writes.
    rows: u32,
    /// Its accesses of the tile buffer.
    tile: ArrayVec<TilePart, MAX_TILE_PARTS>,
    /// Whether it reads the tile buffer.
    reads_tile: bool,
}

/// How an instruction reaches the tile buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum TileUse {
    /// It reads a word.
    Read,
    /// It writes one.
    Word,
    /// It writes one of the halves it makes.
    Halves,
}

/// An instruction's access of the tile buffer.
#[derive(Copy, Clone)]
struct TilePart {
    /// The byte it is configured by, where it opens a target's or the depth's
    /// accesses.
    config: Option<u8>,
    /// How it makes it.
    by: TileUse,
}

/// The most instructions a program reaches the tile buffer by: one for its
/// depth, and of every target the two words of each sample it reads and as
/// many it writes of what it blends, which is more than a word a channel.
const MAX_TILE_PARTS: usize = 1 + 2 * 2 * SAMPLES as usize * MAX_TARGETS;

/// The most rows of the VPM a program gives: a shaded vertex's, a point's
/// size and every varying.
const MAX_ROWS: u32 = SHADED_ROWS + 1 + MAX_VARYINGS;

impl Rules {
    /// The rules of a program of `form` in a pipeline fixing `setting`;
    /// refused for one of another stage's form.
    fn of(setting: &Setting, form: &Form) -> Result<Self, Refusal> {
        let registers = |all: &[u8]| all.iter().fold(0u64, |all, &rf| all | 1 << rf);
        let rules = Self {
            stage: setting.stage(),
            quads: false,
            entry: 0,
            varyings: 0,
            numbers: 0,
            rows: 0,
            tile: ArrayVec::new(),
            reads_tile: false,
        };
        match (setting, form) {
            (Setting::Compute(size), Form::Compute(form)) if form.workgroup_size == *size => {
                Ok(Self {
                    entry: registers(&PAYLOAD),
                    ..rules
                })
            }
            (Setting::Vertex(setting), Form::Vertex(form)) if setting.rows() <= MAX_ROWS => {
                Ok(Self {
                    numbers: form.numbers(),
                    rows: setting.rows(),
                    ..rules
                })
            }
            (Setting::Fragment(setting), Form::Fragment(form)) => {
                if form.varyings.len() > MAX_VARYINGS as usize
                    || (form.point_place && !setting.points)
                {
                    return Err(Refusal::Layout);
                }
                let mut tile = ArrayVec::new();
                for access in setting.tile_accesses(form.tests) {
                    let by = match access {
                        TileAccess::Read { .. } => TileUse::Read,
                        _ if access.part_words() == 2 => TileUse::Halves,
                        _ => TileUse::Word,
                    };
                    for part in 0..access.parts() {
                        let config = (part == 0).then(|| access.config());
                        tile.try_push(TilePart { config, by })
                            .map_err(|_| Refusal::Layout)?;
                    }
                }
                let centre = if form.centre_w { &[CENTRE_W][..] } else { &[] };
                Ok(Self {
                    quads: form.quads,
                    entry: registers(&[CENTROID_W, RASTER_DEPTH]) | registers(centre),
                    varyings: form.loads(),
                    tile,
                    reads_tile: setting.reads_tile(),
                    ..rules
                })
            }
            _ => Err(Refusal::Layout),
        }
    }
}

fn is_sfu(op: AddOp) -> bool {
    matches!(
        op,
        AddOp::Recip | AddOp::Rsqrt | AddOp::Exp | AddOp::Log | AddOp::Sin | AddOp::Rsqrt2
    )
}

/// Whether the compiler emits the add operation for a program of `rules`.
fn add_allowed(op: AddOp, rules: &Rules) -> bool {
    let its_stage_s = match rules.stage {
        Stage::Compute => op == AddOp::BarrierId,
        Stage::Vertex => is_vpm(op),
        Stage::Fragment => match op {
            AddOp::FDx | AddOp::FDy => rules.quads,
            AddOp::FMin | AddOp::FMax => rules.reads_tile,
            _ => matches!(
                op,
                AddOp::Msf | AddOp::SetMsf | AddOp::Revf | AddOp::FxCd | AddOp::FyCd
            ),
        },
    };
    its_stage_s
        || matches!(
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
                | AddOp::VfPack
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
                | AddOp::TmuWt
        )
        || is_sfu(op)
}

/// Whether `op` reads or writes the VPM or waits for it.
const fn is_vpm(op: AddOp) -> bool {
    matches!(op, AddOp::LdVpmVIn | AddOp::StVpmV | AddOp::VpmWt)
}

/// Whether a write to `magic` writes the tile buffer.
const fn writes_tile(magic: Magic) -> bool {
    matches!(magic, Magic::Tlb | Magic::Tlbu)
}

/// Whether `signals` read the tile buffer.
const fn reads_tile(signals: Signals) -> bool {
    signals.contains(Signals::LDTLB) || signals.contains(Signals::LDTLBU)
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

/// Whether the compiler writes the magic address in a program of `stage`.
fn magic_allowed(magic: Magic, stage: Stage) -> bool {
    let its_stage_s = match stage {
        Stage::Compute => magic == Magic::Syncb,
        Stage::Vertex => false,
        Stage::Fragment => writes_tile(magic),
    };
    its_stage_s
        || matches!(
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
        )
        || lookup_parameter(magic)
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

/// One instruction's checks that need no path.
fn check_static(alu: &Alu, ip: usize, threads: Threads, rules: &Rules) -> Result<(), Refusal> {
    let partition = threads.registers();
    if !add_allowed(alu.add.op, rules) || !mul_allowed(alu.mul.op) {
        return Err(Refusal::Operation(ip));
    }
    let mut known =
        Signals::LDUNIF | Signals::LDUNIFRF | Signals::LDTMU | Signals::THRSW | Signals::WRTMUC;
    if rules.stage == Stage::Fragment {
        known = known | Signals::LDVARY;
    }
    if rules.reads_tile {
        known = known | Signals::LDTLB | Signals::LDTLBU;
    }
    if !known.contains(alu.signals) {
        return Err(Refusal::Operation(ip));
    }
    // A half goes into the low half of a register or an accumulator, which
    // keeps its high half: neither a peripheral nor nothing has one.
    for (pack, dest) in [(alu.add.pack, alu.add.dest), (alu.mul.pack, alu.mul.dest)] {
        let kept = match dest {
            Some(Dest::Reg(_)) => true,
            Some(Dest::Magic(magic)) => magic_acc(magic).is_some(),
            None => false,
        };
        if pack != Pack::None && (pack != Pack::L || !kept) {
            return Err(Refusal::Operation(ip));
        }
    }
    let inputs = [alu.add.a, alu.add.b, alu.mul.a, alu.mul.b];
    for input in inputs.into_iter().flatten() {
        let unpack_ok = match input.unpack {
            Unpack::None | Unpack::L | Unpack::H => true,
            Unpack::Abs | Unpack::Ff | Unpack::Ll | Unpack::Hh | Unpack::Swp => false,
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
            Dest::Magic(magic) if !magic_allowed(magic, rules.stage) => {
                return Err(Refusal::Operation(ip))
            }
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
/// signal's into the register file or an accumulator, never a peripheral, and
/// a varying's never where its constant lands; a wait, `multop` and a
/// narrowed coverage into nothing; `syncb` by `barrierid` alone, which writes
/// nothing else; the TMU's data, its addresses, a sync, the VPM's rows and the
/// tile buffer whole, so every lane issues each access and reads back what it
/// asked for, and gives what it was asked for.
fn check_destinations(alu: &Alu, ip: usize) -> Result<(), Refusal> {
    let refused = Err(Refusal::Operation(ip));
    if let CondField::SignalDest(dest) = alu.cond {
        let held = match dest {
            Dest::Reg(_) => true,
            Dest::Magic(magic) => magic_acc(magic).is_some(),
        };
        let lands = alu.signals.contains(Signals::LDVARY) && dest == Dest::Magic(Magic::R5);
        if !held || lands {
            return refused;
        }
    }
    let nothing = Some(Dest::Magic(Magic::Nop));
    let sync = Some(Dest::Magic(Magic::Syncb));
    let into_nothing = matches!(alu.add.op, AddOp::TmuWt | AddOp::VpmWt | AddOp::SetMsf);
    if (into_nothing && alu.add.dest != nothing)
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
            if (starts_work(magic) && !issues_lookup(magic)) || writes_tile(magic));
        if whole_only && cond != Cond::Always {
            return refused;
        }
    }
    if alu.add.op == AddOp::StVpmV && add_cond != Cond::Always {
        return refused;
    }
    Ok(())
}

/// The conditions and flag writes of an instruction: none the compiler does
/// not use, and a flag taken only from an operation that defines it, its result
/// whole.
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
    if add_kind.is_some_and(|kind| !add_flags(alu.add.op, kind) || alu.add.pack != Pack::None)
        || mul_kind.is_some_and(|kind| !mul_flags(alu.mul.op, kind) || alu.mul.pack != Pack::None)
    {
        return Err(Refusal::Operation(ip));
    }
    Ok(())
}

/// One peripheral access and one uniform read an instruction, but for a
/// lookup's configuration word, which may come beside its data or a
/// coordinate.
fn check_sequence(alu: &Alu, ip: usize) -> Result<(), Refusal> {
    let magic =
        |dest: Option<Dest>, m: &[Magic]| matches!(dest, Some(Dest::Magic(x)) if m.contains(&x));
    let tmu = |dest: Option<Dest>| matches!(dest, Some(Dest::Magic(m)) if m.reaches_tmu());
    let tile = |dest: Option<Dest>| matches!(dest, Some(Dest::Magic(m)) if writes_tile(m));
    let peripherals = [
        tile(alu.add.dest),
        tile(alu.mul.dest),
        reads_tile(alu.signals),
        is_vpm(alu.add.op),
        tmu(alu.add.dest),
        tmu(alu.mul.dest),
        magic(alu.add.dest, &[Magic::Syncb]),
        magic(alu.mul.dest, &[Magic::Syncb]),
        is_sfu(alu.add.op),
        alu.add.op == AddOp::TmuWt,
        alu.signals.contains(Signals::LDTMU),
    ];
    let reached = peripherals.iter().filter(|&&p| p).count();
    let feeds = |dest: Option<Dest>| matches!(dest, Some(Dest::Magic(m)) if m == Magic::Tmud || lookup_parameter(m));
    let beside = !alu.signals.contains(Signals::WRTMUC)
        || reached == 0
        || feeds(alu.add.dest)
        || feeds(alu.mul.dest);
    // Both slots writing TMUAU are two peripheral accesses, so counting that
    // write once misses no read of the stream.
    if reached > 1 || !beside || alu.uniform_reads() > 1 {
        return Err(Refusal::Sequence(ip));
    }
    Ok(())
}

fn check_entries(program: &Program, setting: &Setting, layout: &Layout<'_>) -> Result<(), Refusal> {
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
            Uniform::Sampler { record: r, .. } => record(r) == Some(RecordKind::Sampler),
            Uniform::Push(byte) => {
                byte % 4 == 0
                    && byte
                        .checked_add(4)
                        .is_some_and(|end| end <= layout.push_bytes)
            }
            Uniform::Constant(_)
            | Uniform::PushAddress
            | Uniform::PushRange
            | Uniform::Scratch
            | Uniform::ScratchStride
            | Uniform::Discard => true,
            Uniform::Workgroups(_) | Uniform::WorkgroupBase(_) | Uniform::WorkgroupMemory => {
                matches!(setting, Setting::Compute(_))
            }
            Uniform::VertexBase | Uniform::InstanceBase | Uniform::Zeros | Uniform::Viewport(_) => {
                matches!(setting, Setting::Vertex(_))
            }
            Uniform::Attribute(attribute) | Uniform::AttributeLast(attribute) => {
                matches!(setting, Setting::Vertex(setting)
                    if (attribute as usize) < setting.attributes.len())
            }
            Uniform::BlendConstant { channel, .. } => {
                channel < 4 && matches!(setting, Setting::Fragment(_))
            }
        };
        if !ok {
            return Err(Refusal::Entry(at));
        }
    }
    Ok(())
}

fn check_layout(program: &Program, layout: &Layout<'_>) -> Result<(), Refusal> {
    let dispatched = program.compute().is_none_or(|form| {
        invocations(form.workgroup_size).is_some()
            && form.workgroup_bytes.is_multiple_of(4)
            && form.workgroup_bytes <= layout.max_workgroup_bytes
    });
    let fits = dispatched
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

/// Where each branch of `code` lands, by where it lies: every one of a form
/// the compiler emits for a program of `rules`, landing in it, and none in or
/// into another's delay slots, which switch no thread and read no uniform.
fn landings(code: &[Instruction], rules: &Rules) -> Result<Vec<Option<usize>>, Refusal> {
    let len = code.len();
    let mut in_slot = Vec::new();
    in_slot.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    in_slot.resize(len, false);
    let mut targets = Vec::new();
    targets.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    targets.resize(len, None);
    // A lane never started votes on nothing: its registers hold what its
    // slot's last thread left. One beside a covered lane of its quad votes
    // where lanes read it.
    let silent = if rules.quads {
        MsfIgnore::Quad
    } else {
        MsfIgnore::Lane
    };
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
        let votes_right = if cond == BranchCond::Always {
            ignore == MsfIgnore::None
        } else {
            ignore == silent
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
                    alu.signals.contains(Signals::THRSW) || alu.uniform_reads() > 0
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
    Ok(targets)
}

/// `program` admitted for a stage of `setting` in a pipeline of `layout`.
///
/// # Errors
///
/// A [`Refusal`] naming the first thing found that is not admitted.
pub fn admit(program: &Program, setting: &Setting, layout: &Layout<'_>) -> Result<(), Refusal> {
    let len = program.code.len();
    if len == 0 || len > MAX_INSTRUCTIONS || program.uniforms.len() > MAX_UNIFORMS {
        return Err(Refusal::Size);
    }
    let rules = Rules::of(setting, &program.form)?;
    check_layout(program, layout)?;
    check_entries(program, setting, layout)?;
    let mut code = Vec::new();
    code.try_reserve_exact(len).map_err(|_| Refusal::Size)?;
    for (ip, &word) in program.code.iter().enumerate() {
        let instruction = Instruction::decode(word).map_err(|_| Refusal::Decode(ip))?;
        if let Instruction::Alu(alu) = &instruction {
            check_static(alu, ip, program.threads, &rules)?;
        }
        code.push(instruction);
    }
    let targets = landings(&code, &rules)?;
    walk::walk(program, &rules, &code, &targets)
}

#[cfg(test)]
#[path = "admit_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
mod draw_tests;
