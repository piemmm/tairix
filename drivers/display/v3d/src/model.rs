//! A model of the V3D 4.2's QPUs running a [`Program`]: the test double
//! compiled programs are held to the software device on (`plans/GPU.md`
//! GP9.3), and the QPUs the GPU model runs a dispatch's jobs and a draw's
//! stages on from memory ([`run_job`], [`run_vertex_job`],
//! [`run_fragment_job`]). Feature `test-support`.
//!
//! What it holds of the hardware — the payload, the flags each operation
//! sets, the latencies, the TMU's configuration words — is Mesa's reading of
//! the 4.2 (MIT), so a Pi, not the model, is the oracle. It is strict where
//! the hardware is undefined: a register read before it is written, a flag
//! no operation defined, a TMU queue overflowed or read empty, a lookup Mesa's
//! reading does not describe, a uniform read past the stream's end — each a
//! [`Fault`], never a value; and what no reference states of a value, a `NaN`
//! beside a number in a minimum or a float past the integer made of it, is a
//! word no program expects. An SFU result read before it lands is read once
//! it does, as the QPU stalls for it. Floats are IEEE singles rounded to
//! nearest; the SFU's functions are correctly rounded, which the hardware's
//! are not. The TMU's lookups are `tmu`'s. How values cross lanes is Idein's
//! reading of the 4.2 (`qpu`). Every lane of a thread runs each instruction,
//! started or not; what the hardware gives, it gives those started alone.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::ops::Range;

use tairix_util::mathf;

use crate::csd::{Packing, Slabs, MAX_JOB_BATCHES, MAX_WORKGROUP_COUNT, RESIDENT_SUPERGROUPS};
use crate::image::ViewWords;
use crate::lookup::{Coordinate, Issue};
use crate::program::{
    index_bits, Program, ProgramWord, Threads, Uniform, ViewportTerm, ENTRY_REGISTERS, LANES,
    MAX_INSTRUCTIONS, PAYLOAD, RECORD_BYTES, THREAD_SLOTS,
};
use crate::qpu::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Input, Instruction, Magic, MsfIgnore,
    MulOp, Mux, Pack, Push, ReadB, Reg, Signals, Target, UniformTarget, Unpack, Update,
    ACCUMULATORS,
};
use crate::texture::{
    sampler_word, texture_word, AccessType, ACCESS_BLOCK_BYTES, ACCESS_OP, ACCESS_PER_LANE,
    ACCESS_TYPE,
};
use draw::{quads, Given};
use tmu::{Pending, Written};

mod draw;
mod tmu;

pub(crate) use draw::UNGIVEN;
pub use draw::{
    run_fragment_job, run_fragments, run_vertex_job, run_vertices, FragmentBatch, Shaded, StageJob,
    VertexBatch, Written as WrittenColour,
};

/// The lanes of a thread.
pub(crate) const N: usize = LANES as usize;

/// The most instructions one thread runs before it is held to have run
/// away, unless a dispatch says otherwise.
pub const MAX_STEPS: u64 = 1 << 26;

/// The QPUs of the model's core: two slices of four, as a Pi 4's has.
pub const QPUS: u32 = 8;

/// The threads they run at once, each in a slot of its own.
pub const THREADS: u32 = QPUS * THREAD_SLOTS;

/// Why a program stopped other than at its end.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Fault {
    /// A word decodes to no instruction.
    Decode(usize),
    /// An instruction the model does not run.
    Unmodelled(usize),
    /// A register, accumulator or flag read before anything wrote it.
    Undefined(usize),
    /// A register past the thread's part of the register file; or as the thread ends,
    /// by when its successor may hold them, one written or one of those it is given read.
    Partition(usize),
    /// A uniform read past the stream's end or as the thread ends, a branch to past that
    /// end, or a uniform the QPU fetches ahead where nothing is reached.
    Uniforms(usize),
    /// A uniform the dispatch does not supply.
    Unsupplied(usize),
    /// A TMU access outside the model's memory.
    Memory(usize),
    /// A TMU queue overflowed: more writes toward an access than a thread's
    /// share of the input queue, or more words returned than its share of
    /// the output queue; or the output queue was read empty or left holding words.
    Queue(usize),
    /// A TMU lookup no reading of the 4.2 describes: a configuration none
    /// sets, a coordinate written twice or not by every lane issuing it,
    /// writes toward an access left unissued across a thread switch, or work
    /// given the TMU or a barrier as the thread ends.
    Lookup(usize),
    /// A lookup of what the texture or sampler it names does not hold: a texel,
    /// level or layer past it, a reference or offset past what either takes, or
    /// a state unlike what the lookup makes of it.
    Texel(usize),
    /// A row of the VPM read that nothing filled or a program wrote over, one
    /// written past its batch's or not by every lane, the VPM reached or waited
    /// for as the thread ends, or a thread ended while a row landed.
    Vpm(usize),
    /// A varying loaded past the last, in a thread switch's delay slots, or
    /// where another load lands its constant; or a thread ended with one
    /// unloaded.
    Varying(usize),
    /// A lane told to cover a sample it did not, the coverage narrowed as the thread
    /// ends, or a branch voting over it just as it was narrowed.
    Coverage(usize),
    /// An accumulator rotated by the instruction after one wrote it: a Pi 4
    /// takes some lanes of it as they were.
    Rotated(usize),
    /// The tile buffer reached before the last segment or under a
    /// configuration no program of the driver's gives it, written by some
    /// lanes alone, or read once written or of what it does not hold; the lanes'
    /// coverage gone by once it was reached, or as it is; or a thread ended in the
    /// middle of an access.
    Tile(usize),
    /// Execution left the program, or the instruction the QPU fetches ahead
    /// lies where nothing is reached.
    Bounds(usize),
    /// A thread ran past its step budget.
    Runaway,
    /// A job the dispatcher cannot run: a workgroup of no invocations or of
    /// more than the payload indexes, more workgroups along an axis than a
    /// job counts, or a job too small for one workgroup.
    Workgroup,
}

impl Fault {
    /// The instruction it arose at, where one did.
    #[must_use]
    pub const fn at(self) -> Option<usize> {
        match self {
            Self::Decode(ip)
            | Self::Unmodelled(ip)
            | Self::Undefined(ip)
            | Self::Partition(ip)
            | Self::Uniforms(ip)
            | Self::Unsupplied(ip)
            | Self::Memory(ip)
            | Self::Queue(ip)
            | Self::Lookup(ip)
            | Self::Texel(ip)
            | Self::Vpm(ip)
            | Self::Varying(ip)
            | Self::Coverage(ip)
            | Self::Rotated(ip)
            | Self::Tile(ip)
            | Self::Bounds(ip) => Some(ip),
            Self::Runaway | Self::Workgroup => None,
        }
    }
}

/// `program`'s instructions from `before` ahead of `at` to two past it, each
/// shown, `at` marked: what a test failing there prints.
#[must_use]
pub fn listing(program: &Program, at: usize, before: usize) -> String {
    let mut out = String::new();
    for ip in at.saturating_sub(before)..at.saturating_add(3).min(program.code.len()) {
        let mark = if ip == at { " >" } else { "  " };
        let _ = match Instruction::decode(program.code[ip]) {
            Ok(instruction) => writeln!(out, "{ip:5}{mark} {instruction}"),
            Err(refusal) => writeln!(out, "{ip:5}{mark} {refusal:?}"),
        };
    }
    out
}

/// What the QPUs reach, a word at a time: the TMU's accesses and, for a job
/// run from memory, its instructions and uniforms.
pub trait Reach {
    /// The word at `address`, or `None` where nothing is reached there.
    fn load(&mut self, address: u32) -> Option<u32>;

    /// Write `word` at `address`, or `None` where nothing is reached there.
    fn store(&mut self, address: u32, word: u32) -> Option<()>;

    /// The bytes at `address` filling `out` — a texel narrower than a word,
    /// which the TMU reaches alone — or `None` where not all are reached.
    fn load_bytes(&mut self, address: u32, out: &mut [u8]) -> Option<()>;

    /// Write `bytes` at `address`, as the TMU writes a texel narrower than a
    /// word, its byte mask leaving the rest of the word; or `None` where not
    /// all are reached.
    fn store_bytes(&mut self, address: u32, bytes: &[u8]) -> Option<()>;

    /// The four channels, singles' bits, the tile holds of pixel `pixel` of
    /// colour target `target`: of its sample `sample`, or where none is named
    /// of a pixel of one; `None` where it holds none.
    fn tile(&self, _target: u8, _pixel: (u32, u32), _sample: Option<u8>) -> Option<[u32; 4]> {
        None
    }
}

/// Memory the TMU reaches: bytes from address zero, a word at a time.
#[derive(Clone, Debug)]
pub struct Memory {
    /// Its words.
    pub words: Vec<u32>,
}

impl Memory {
    fn word(&mut self, address: u32) -> Option<&mut u32> {
        if !address.is_multiple_of(4) {
            return None;
        }
        self.words.get_mut((address / 4) as usize)
    }
}

impl Reach for Memory {
    fn load(&mut self, address: u32) -> Option<u32> {
        self.word(address).copied()
    }

    fn store(&mut self, address: u32, word: u32) -> Option<()> {
        *self.word(address)? = word;
        Some(())
    }

    fn load_bytes(&mut self, address: u32, out: &mut [u8]) -> Option<()> {
        for (k, byte) in (0u32..).zip(out) {
            let at = address.checked_add(k)?;
            let word = self.word(at & !3)?;
            *byte = word.to_le_bytes()[(at & 3) as usize];
        }
        Some(())
    }

    fn store_bytes(&mut self, address: u32, bytes: &[u8]) -> Option<()> {
        for (k, &byte) in (0u32..).zip(bytes) {
            let at = address.checked_add(k)?;
            let word = self.word(at & !3)?;
            let mut held = word.to_le_bytes();
            held[(at & 3) as usize] = byte;
            *word = u32::from_le_bytes(held);
        }
        Some(())
    }
}

/// Memory, and a tile.
pub struct Tiled<'m, F> {
    /// The memory.
    pub memory: &'m mut Memory,
    /// What the tile holds of a target's pixel's sample, as [`Reach::tile`]
    /// names them.
    pub held: F,
}

impl<F: Fn(u8, (u32, u32), Option<u8>) -> Option<[f32; 4]>> Reach for Tiled<'_, F> {
    fn load(&mut self, address: u32) -> Option<u32> {
        self.memory.load(address)
    }

    fn store(&mut self, address: u32, word: u32) -> Option<()> {
        self.memory.store(address, word)
    }

    fn load_bytes(&mut self, address: u32, out: &mut [u8]) -> Option<()> {
        self.memory.load_bytes(address, out)
    }

    fn store_bytes(&mut self, address: u32, bytes: &[u8]) -> Option<()> {
        self.memory.store_bytes(address, bytes)
    }

    fn tile(&self, target: u8, pixel: (u32, u32), sample: Option<u8>) -> Option<[u32; 4]> {
        (self.held)(target, pixel, sample).map(|held| held.map(f32::to_bits))
    }
}

/// What the driver supplies a dispatch or a draw.
#[derive(Clone, Debug, Default)]
pub struct Supply {
    /// The push constants.
    pub push: Vec<u32>,
    /// Where their copy sits in memory.
    pub push_address: u32,
    /// Each of the program's bindings' descriptors: an address and a range.
    pub descriptors: Vec<Vec<(u32, u32)>>,
    /// Each of the program's bindings' views' or texel buffers' words, by
    /// descriptor.
    pub views: Vec<Vec<ViewWords>>,
    /// Whether each of the program's bindings' samplers counts texels, by
    /// descriptor.
    pub unnormalized: Vec<Vec<bool>>,
    /// Where the program's first state record lies, each further one
    /// [`RECORD_BYTES`] on.
    pub records: u32,
    /// The workgroups along each axis.
    pub workgroups: [u32; 3],
    /// The most batches one job runs, [`MAX_JOB_BATCHES`] where zero: a
    /// dispatch of more runs as several, a slab of its grid each, as the
    /// driver runs it.
    pub job_batches: u64,
    /// Where workgroup memory starts.
    pub workgroup_memory: u32,
    /// Where scratch starts.
    pub scratch: u32,
    /// Where the discard region starts.
    pub discard: u32,
    /// What a draw's vertices and instances are numbered from.
    pub vertex_base: u32,
    /// The instances'.
    pub instance_base: u32,
    /// Each of a draw's attributes' first element's address, and the number
    /// of the last its buffer holds whole.
    pub attributes: Vec<(u32, u32)>,
    /// Where sixteen bytes of zeros lie.
    pub zeros: u32,
    /// Whether each attribute's elements lie in their blocks as they would were
    /// its buffer bound at a block's start.
    pub on_blocks: bool,
    /// The viewport's terms, in [`ViewportTerm`]'s order.
    pub viewport: [f32; 4],
    /// The blend's constant.
    pub blend_constant: [f32; 4],
    /// The most instructions a thread runs before it is held to have run
    /// away: [`MAX_STEPS`] where zero.
    pub steps: u64,
    /// The most ULPs the SFU's reciprocal and reciprocal square root miss
    /// their correctly rounded value by, each result moved a distance its
    /// operand picks: an estimate as coarse as the hardware's may be. Zero is
    /// exact.
    pub sfu_skew: u32,
    /// What a lane holds wherever the hardware gives it nothing, one never
    /// started among them, as its slot's last thread may have left it: a number
    /// no program should make anything of, where zero.
    pub leftover: u32,
}

impl Supply {
    /// [`Self::leftover`], where one is named.
    const fn leftover(&self) -> u32 {
        if self.leftover == 0 {
            UNGIVEN
        } else {
            self.leftover
        }
    }

    /// `uniform`'s value in the job whose first workgroup's ids are `bases`.
    fn uniform(&self, uniform: Uniform, program: &Program, bases: [u32; 3]) -> Option<u32> {
        let descriptor = |binding: u32, element: u32| {
            self.descriptors
                .get(binding as usize)
                .and_then(|d| d.get(element as usize))
                .copied()
        };
        Some(match uniform {
            Uniform::Constant(value) => value,
            Uniform::Push(byte) => {
                if byte % 4 == 0 {
                    self.push.get((byte / 4) as usize).copied().unwrap_or(0)
                } else {
                    0
                }
            }
            Uniform::PushAddress => self.push_address,
            Uniform::PushRange => u32::try_from(self.push.len() * 4).ok()?,
            Uniform::Address { binding, element } => descriptor(binding, element)?.0,
            Uniform::Range { binding, element } => descriptor(binding, element)?.1,
            Uniform::Within {
                binding,
                element,
                byte,
                bytes,
            } => {
                let (address, range) = descriptor(binding, element)?;
                if u64::from(byte) + u64::from(bytes) <= u64::from(range) {
                    address.checked_add(byte)?
                } else {
                    self.zeros
                }
            }
            Uniform::Workgroups(axis) => self.workgroups[axis as usize],
            Uniform::WorkgroupBase(axis) => bases[axis as usize],
            Uniform::WorkgroupMemory => self.workgroup_memory,
            Uniform::Scratch => self.scratch,
            Uniform::ScratchStride => program.scratch_bytes,
            Uniform::Discard => self.discard,
            Uniform::VertexBase => self.vertex_base,
            Uniform::InstanceBase => self.instance_base,
            Uniform::Attribute(attribute) => self.attributes.get(attribute as usize)?.0,
            Uniform::AttributeLast(attribute) => self.attributes.get(attribute as usize)?.1,
            Uniform::Zeros => self.zeros,
            Uniform::BoundOnBlocks => self.on_blocks.into(),
            Uniform::Viewport(term) => {
                let at = match term {
                    ViewportTerm::XScale => 0,
                    ViewportTerm::YScale => 1,
                    ViewportTerm::ZScale => 2,
                    ViewportTerm::ZOffset => 3,
                };
                self.viewport[at].to_bits()
            }
            Uniform::BlendConstant {
                channel,
                normalised,
            } => {
                let value = *self.blend_constant.get(usize::from(channel))?;
                let held = if normalised {
                    value.clamp(0.0, 1.0)
                } else {
                    value
                };
                held.to_bits()
            }
            Uniform::Texture { record, words } => texture_word(self.record(record)?, words),
            Uniform::Sampler {
                record,
                halves,
                quads,
            } => {
                let named = program.records.get(record as usize)?;
                let unnormalized = *self
                    .unnormalized
                    .get(named.binding as usize)?
                    .get(named.element as usize)?;
                sampler_word(self.record(record)?, halves, unnormalized, quads)
            }
            Uniform::View {
                binding,
                element,
                field,
            } => self
                .views
                .get(binding as usize)?
                .get(element as usize)?
                .get(field),
        })
    }

    /// The address of state record `record`.
    fn record(&self, record: u32) -> Option<u32> {
        record
            .checked_mul(RECORD_BYTES)
            .and_then(|offset| self.records.checked_add(offset))
    }
}

/// A word of every lane.
pub type Lanes = [u32; N];

/// A pending write the SFU or a varying's load makes after its latency.
#[derive(Copy, Clone, Debug)]
struct Late {
    due: u64,
    dest: Dest,
    values: Lanes,
}

/// One thread: a batch of lanes running the program.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a piece of a thread's state the QPU holds apart"
)]
struct Thread {
    rf: Vec<Lanes>,
    rf_set: Vec<bool>,
    /// The step each register was last written at.
    rf_written: Vec<Option<u64>>,
    acc: [Lanes; ACCUMULATORS],
    acc_set: [bool; ACCUMULATORS],
    a: [bool; N],
    b: [bool; N],
    flags_set: bool,
    /// The samples each lane covers: none for one never started.
    coverage: [u8; N],
    pc: usize,
    uniform: usize,
    steps: u64,
    /// A taken branch's target, its uniform position and the delay slots
    /// left before it takes effect.
    branch: Option<(usize, usize, u32)>,
    /// Instructions left before a thread switch takes effect.
    switch: Option<u32>,
    final_segment: bool,
    /// Whether it came there by its last switch, not started there.
    last_switch: bool,
    last_thrsw_at: Option<usize>,
    ended: Option<u32>,
    /// Whether this step is one of the three the thread ends in.
    closing: bool,
    /// Whether the step before narrowed the coverage.
    narrowed: bool,
    late: Vec<Late>,
    /// The step each accumulator was last written at.
    written: [Option<u64>; ACCUMULATORS],
    tmu: Pending,
    out: VecDeque<Lanes>,
    rtop: Lanes,
    /// Whether a `multop` has set rtop since the thread began or last switched.
    rtop_set: bool,
    barrier_request: bool,
    waiting: bool,
    tidx: u32,
    done: bool,
    given: Given,
}

fn f(x: u32) -> f32 {
    let v = f32::from_bits(x);
    if v.is_subnormal() {
        0.0_f32.copysign(v)
    } else {
        v
    }
}

fn bits(v: f32) -> u32 {
    let v = if v.is_subnormal() {
        0.0_f32.copysign(v)
    } else {
        v
    };
    v.to_bits()
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a single's correctly rounded value of a double"
)]
fn single(v: f64) -> f32 {
    v as f32
}

/// The nearest half to the single `x`, a tie to even.
fn half(x: u32) -> u32 {
    mathf::to_half(f(x)).into()
}

fn unpack(x: u32, unpack: Unpack) -> Option<u32> {
    Some(match unpack {
        Unpack::None => x,
        Unpack::Abs => x & 0x7fff_ffff,
        Unpack::L => mathf::from_half(u16::try_from(x & 0xffff).ok()?).to_bits(),
        Unpack::H => mathf::from_half(u16::try_from(x >> 16).ok()?).to_bits(),
        _ => return None,
    })
}

/// An add operation of one lane: its result, and its carry where it
/// defines one.
#[expect(
    clippy::cast_precision_loss,
    reason = "each cast is the QPU operation's own conversion"
)]
pub(crate) fn add_op(
    op: AddOp,
    x: u32,
    y: u32,
    lane: u32,
    tidx: u32,
) -> Option<(u32, Option<bool>)> {
    let fx = f(x);
    let fy = f(y);
    Some(match op {
        AddOp::Add => {
            let (r, c) = x.overflowing_add(y);
            (r, Some(c))
        }
        AddOp::Sub => (x.wrapping_sub(y), Some(x < y)),
        AddOp::Min => (
            (x.cast_signed()).min(y.cast_signed()).cast_unsigned(),
            Some(y.cast_signed() < x.cast_signed()),
        ),
        AddOp::Max => ((x.cast_signed()).max(y.cast_signed()).cast_unsigned(), None),
        AddOp::UMin => (x.min(y), Some(y < x)),
        AddOp::UMax => (x.max(y), None),
        AddOp::Shl => (x.wrapping_shl(y & 31), None),
        AddOp::Shr => (x.wrapping_shr(y & 31), None),
        AddOp::Asr => ((x.cast_signed()).wrapping_shr(y & 31).cast_unsigned(), None),
        AddOp::Ror => (x.rotate_right(y & 31), None),
        AddOp::And => (x & y, None),
        AddOp::Or => (x | y, None),
        AddOp::Xor => (x ^ y, None),
        AddOp::Not => (!x, None),
        AddOp::Neg => (x.wrapping_neg(), None),
        AddOp::FAdd => (bits(fx + fy), None),
        AddOp::FSub => (bits(fx - fy), None),
        // Which a `NaN` beside a number answers is not known. Of two zeros it is not either, and
        // no shader may tell: the lesser is taken by its sign.
        AddOp::FMin | AddOp::FMax if fx.is_nan() || fy.is_nan() => (UNGIVEN, None),
        AddOp::FMin => (bits(if fx.total_cmp(&fy).is_le() { fx } else { fy }), None),
        AddOp::FMax => (bits(if fx.total_cmp(&fy).is_ge() { fx } else { fy }), None),
        AddOp::FCmp => {
            let r = bits(fx - fy);
            (r, Some(!fx.is_nan() && !fy.is_nan() && fx <= fy))
        }
        AddOp::FRound => (rounded(fx, x, mathf::round_even), None),
        AddOp::FTrunc => (rounded(fx, x, mathf::trunc), None),
        AddOp::FFloor => (rounded(fx, x, mathf::floor), None),
        AddOp::FCeil => (rounded(fx, x, mathf::ceil), None),
        AddOp::FToIn => (whole(fx, mathf::round_even, SIGNED), None),
        AddOp::FToIz => (whole(fx, mathf::trunc, SIGNED), None),
        AddOp::FToUz => (whole(fx, mathf::trunc, UNSIGNED), None),
        AddOp::IToF => (bits(x.cast_signed() as f32), None),
        AddOp::UToF => (bits(x as f32), None),
        AddOp::Clz => (x.leading_zeros(), None),
        AddOp::Tidx => (tidx, None),
        AddOp::Eidx => (lane, None),
        AddOp::BarrierId | AddOp::TmuWt | AddOp::Nop => (0, None),
        AddOp::Recip => (bits(single(1.0 / f64::from(fx))), None),
        AddOp::Rsqrt | AddOp::Rsqrt2 => (bits(single(1.0 / mathf::sqrt(f64::from(fx)))), None),
        AddOp::Exp => (bits(single(mathf::exp2(f64::from(fx)))), None),
        AddOp::Log => (bits(single(mathf::log2(f64::from(fx)))), None),
        AddOp::Sin => (
            bits(single(mathf::sin(core::f64::consts::PI * f64::from(fx)))),
            None,
        ),
        _ => return None,
    })
}

/// Whether two singles are equal as IEEE 754 compares them: the two zeros
/// alike, a `NaN` like nothing.
#[expect(clippy::float_cmp, reason = "FCMP's zero flag is IEEE equality itself")]
fn ieee_equal(left: f32, right: f32) -> bool {
    left == right
}

/// The finite, nonzero `result` moved by up to `skew` ULPs, the distance
/// and its direction drawn from `operand`, never past the normal range.
fn skewed(result: u32, operand: u32, skew: u32) -> u32 {
    let exponent = result & 0x7f80_0000;
    if skew == 0 || exponent == 0 || exponent == 0x7f80_0000 {
        return result;
    }
    let span = 2 * i64::from(skew) + 1;
    let distance = i64::from(tairix_mix::mix32(operand)) % span - i64::from(skew);
    let moved = (i64::from(result & 0x7fff_ffff) + distance).clamp(0x0080_0000, 0x7f7f_ffff);
    (result & 0x8000_0000) | u32::try_from(moved).unwrap_or(0x0080_0000)
}

/// The whole numbers a signed word holds, and an unsigned one.
const SIGNED: Range<f64> = -2_147_483_648.0..2_147_483_648.0;
const UNSIGNED: Range<f64> = 0.0..4_294_967_296.0;

/// `fx` rounded by `g` to a whole number, as a word holding those of `held`:
/// what one past them is made, or what is no number, is not known.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a word's bits, of a number it holds"
)]
fn whole(fx: f32, g: fn(f64) -> f64, held: Range<f64>) -> u32 {
    let value = g(f64::from(fx));
    if fx.is_nan() || !held.contains(&value) {
        return UNGIVEN;
    }
    value as i64 as u32
}

/// `fx` rounded to an integer by `g`, a `NaN` kept as it was.
fn rounded(fx: f32, x: u32, g: fn(f64) -> f64) -> u32 {
    if fx.is_nan() {
        x
    } else {
        bits(single(g(f64::from(fx))))
    }
}

pub(crate) fn mul_op(op: MulOp, x: u32, y: u32, rtop: &mut u32) -> Option<(u32, Option<bool>)> {
    Some(match op {
        MulOp::Add => {
            let (r, c) = x.overflowing_add(y);
            (r, Some(c))
        }
        MulOp::Sub => (x.wrapping_sub(y), Some(x < y)),
        MulOp::Mov | MulOp::FMov => (x, None),
        MulOp::FMul => (bits(f(x) * f(y)), None),
        MulOp::MultOp => {
            let cross = (x >> 24)
                .wrapping_mul(y & 0x00ff_ffff)
                .wrapping_add((x & 0x00ff_ffff).wrapping_mul(y >> 24));
            *rtop = cross << 24;
            (0, None)
        }
        MulOp::UMul24 => {
            let r = (x & 0x00ff_ffff)
                .wrapping_mul(y & 0x00ff_ffff)
                .wrapping_add(*rtop);
            *rtop = 0;
            (r, None)
        }
        MulOp::SMul24 => {
            let sx = ((x << 8).cast_signed()) >> 8;
            let sy = ((y << 8).cast_signed()) >> 8;
            (sx.wrapping_mul(sy).cast_unsigned(), None)
        }
        MulOp::Nop => (0, None),
        MulOp::VfMul => return None,
    })
}

/// Whether a write to `dest` gives several lanes what one of them does.
const fn replicates(dest: Dest) -> bool {
    matches!(dest, Dest::Magic(Magic::R5 | Magic::R5rep))
}

impl Thread {
    fn new(registers: u8, coverage: [u8; N], tidx: u32, single: bool) -> Self {
        Self {
            rf: alloc::vec![[0; N]; usize::from(registers)],
            rf_set: alloc::vec![false; usize::from(registers)],
            rf_written: alloc::vec![None; usize::from(registers)],
            acc: [[0; N]; ACCUMULATORS],
            acc_set: [false; ACCUMULATORS],
            a: [false; N],
            b: [false; N],
            flags_set: false,
            coverage,
            pc: 0,
            uniform: 0,
            steps: 0,
            branch: None,
            switch: None,
            final_segment: single,
            last_switch: false,
            last_thrsw_at: None,
            ended: None,
            closing: false,
            narrowed: false,
            late: Vec::new(),
            written: [None; ACCUMULATORS],
            tmu: Pending::default(),
            out: VecDeque::new(),
            rtop: [0; N],
            rtop_set: false,
            barrier_request: false,
            waiting: false,
            tidx,
            done: false,
            given: Given::Nothing,
        }
    }

    /// What the register `reg` holds: none the thread's successor is given, as it ends.
    fn register(&self, reg: Reg, ip: usize) -> Result<Lanes, Fault> {
        let r = usize::from(reg.index());
        let held = self.rf.get(r).zip(self.rf_set.get(r));
        let (held, set) = held
            .filter(|_| !(self.closing && reg.index() < ENTRY_REGISTERS))
            .ok_or(Fault::Partition(ip))?;
        set.then_some(*held).ok_or(Fault::Undefined(ip))
    }

    fn read(&self, input: Input, alu: &Alu, ip: usize) -> Result<Lanes, Fault> {
        let mut values = match input.mux {
            Mux::A => self.register(alu.raddr_a, ip)?,
            Mux::B => match alu.raddr_b {
                ReadB::Imm(imm) => [imm.value(); N],
                ReadB::Reg(reg) => self.register(reg, ip)?,
                ReadB::Rotate(_) => return Err(Fault::Unmodelled(ip)),
            },
            mux => {
                let k = usize::from(mux.accumulator().ok_or(Fault::Unmodelled(ip))?);
                if !self.acc_set[k] {
                    return Err(Fault::Undefined(ip));
                }
                self.acc[k]
            }
        };
        for v in &mut values {
            *v = unpack(*v, input.unpack).ok_or(Fault::Unmodelled(ip))?;
        }
        Ok(values)
    }

    /// What `dest` holds as this step writes it, and whether every lane of it has
    /// been written: `None` for a magic address that is no accumulator. Nothing says
    /// which of two writes a step makes of one place lands last.
    fn writing(&mut self, dest: Dest, ip: usize) -> Result<Option<(&mut Lanes, &mut bool)>, Fault> {
        let (held, set, written) = match dest {
            Dest::Reg(_) if self.closing => return Err(Fault::Partition(ip)),
            Dest::Reg(reg) => {
                let r = usize::from(reg.index());
                let held = self.rf.get_mut(r).zip(self.rf_set.get_mut(r));
                let held = held.zip(self.rf_written.get_mut(r));
                let ((held, set), written) = held.ok_or(Fault::Partition(ip))?;
                (held, set, written)
            }
            Dest::Magic(magic) => match magic.accumulator().map(usize::from) {
                Some(k) => (&mut self.acc[k], &mut self.acc_set[k], &mut self.written[k]),
                None => return Ok(None),
            },
        };
        if written.replace(self.steps) == Some(self.steps) {
            return Err(Fault::Unmodelled(ip));
        }
        Ok(Some((held, set)))
    }

    /// A late write lands before the instruction this step runs: an SFU's, which that may
    /// not write over, and a varying's constant as the one before ended.
    fn land(&mut self, late: Late, ip: usize) -> Result<(), Fault> {
        if let Dest::Magic(Magic::R5) = late.dest {
            (self.acc[5], self.acc_set[5]) = (late.values, true);
            self.written[5] = Some(self.steps - 1);
            return Ok(());
        }
        self.write(late.dest, late.values, [true; N], ip)
    }

    fn write(
        &mut self,
        dest: Dest,
        values: Lanes,
        enable: [bool; N],
        ip: usize,
    ) -> Result<(), Fault> {
        if let Some((held, set)) = self.writing(dest, ip)? {
            // A write some lanes make leaves an unwritten register so.
            *set |= enable == [true; N];
            for lane in (0..N).filter(|&lane| enable[lane]) {
                held[lane] = values[lane];
            }
        }
        Ok(())
    }

    /// The multiply ALU's operand `input` rotated as `alu` says: an
    /// accumulator's lanes, each moved up so many, past the last to the first.
    fn rotated(&self, input: Input, alu: &Alu, ip: usize) -> Result<Lanes, Fault> {
        let ReadB::Rotate(rotation) = alu.raddr_b else {
            return Err(Fault::Unmodelled(ip));
        };
        let from = input.mux.accumulator().zip(rotation.lanes());
        let (k, up) = from.ok_or(Fault::Unmodelled(ip))?;
        if self.written[usize::from(k)].is_some_and(|at| at + 1 == self.steps) {
            return Err(Fault::Rotated(ip));
        }
        let values = self.read(input, alu, ip)?;
        Ok(core::array::from_fn(|lane| {
            values[(lane + N - usize::from(up)) % N]
        }))
    }

    /// `values` as the ALUs write them to `r5`: the first lane's of each
    /// quad, or by `r5rep` of all, in every other. Neither is shown made by
    /// some lanes alone.
    fn replicate(
        &mut self,
        values: &Lanes,
        lanes: usize,
        enable: [bool; N],
        ip: usize,
    ) -> Result<(), Fault> {
        if enable != [true; N] {
            return Err(Fault::Unmodelled(ip));
        }
        let first = core::array::from_fn(|lane| values[lane - lane % lanes]);
        self.write(Dest::Magic(Magic::R5), first, enable, ip)
    }

    /// The singles `values` written as halves into the half of `dest` that
    /// `pack` names: its other half is kept, and an unwritten register is left
    /// so.
    fn write_half(
        &mut self,
        dest: Dest,
        values: Lanes,
        enable: [bool; N],
        pack: Pack,
        ip: usize,
    ) -> Result<(), Fault> {
        if replicates(dest) {
            return Err(Fault::Unmodelled(ip));
        }
        let (held, _) = self.writing(dest, ip)?.ok_or(Fault::Unmodelled(ip))?;
        for lane in (0..N).filter(|&lane| enable[lane]) {
            let value = half(values[lane]);
            held[lane] = match pack {
                Pack::L => held[lane] & 0xffff_0000 | value,
                Pack::H => held[lane] & 0xffff | value << 16,
                Pack::None => return Err(Fault::Unmodelled(ip)),
            };
        }
        Ok(())
    }

    fn enable(&self, cond: Cond, ip: usize) -> Result<[bool; N], Fault> {
        Ok(match cond {
            Cond::Always => [true; N],
            Cond::IfA | Cond::IfNa => {
                if !self.flags_set {
                    return Err(Fault::Undefined(ip));
                }
                let want = cond == Cond::IfA;
                core::array::from_fn(|lane| self.a[lane] == want)
            }
            Cond::IfB | Cond::IfNb => return Err(Fault::Unmodelled(ip)),
        })
    }
}

/// Where a job's instructions and uniforms come from.
enum Feed<'a> {
    /// A program's instructions, decoded, and its uniform stream as a supply
    /// resolves it for the job whose first workgroup's ids are `bases`.
    Program {
        program: &'a Program,
        code: &'a [Instruction],
        supply: &'a Supply,
        bases: [u32; 3],
    },
    /// Words in memory: instructions from `code`, decoded as they are first
    /// fetched, and uniforms from `stream`.
    Words {
        code: u32,
        stream: u32,
        decoded: Vec<Option<Instruction>>,
    },
}

/// One job's state: where its instructions and uniforms come from, what it
/// reaches, and how it runs.
struct Machine<'a, M: Reach> {
    feed: Feed<'a>,
    memory: &'a mut M,
    threads: Threads,
    single_segment: bool,
    /// The slot a stage's threads run in, one after another.
    slot: u32,
    /// The most instructions a thread runs.
    steps: u64,
    sfu_skew: u32,
    /// What a lane holds wherever the hardware gives it nothing.
    leftover: u32,
}

impl<'m, M: Reach> Machine<'m, M> {
    /// One running `program` from `memory`, its uniforms from `stream`: the
    /// QPU fetches the first whether or not the program reads any.
    fn from_memory(memory: &'m mut M, program: ProgramWord, stream: u32) -> Result<Self, Fault> {
        memory.load(stream).ok_or(Fault::Uniforms(0))?;
        Ok(Self {
            feed: Feed::Words {
                code: program.code,
                stream,
                decoded: Vec::new(),
            },
            memory,
            threads: program.threads,
            single_segment: program.single_segment,
            slot: 0,
            steps: MAX_STEPS,
            sfu_skew: 0,
            leftover: UNGIVEN,
        })
    }
}

impl<M: Reach> Machine<'_, M> {
    fn next_uniform(&mut self, thread: &mut Thread, ip: usize) -> Result<u32, Fault> {
        if thread.ended.is_some() {
            return Err(Fault::Uniforms(ip));
        }
        let at = thread.uniform;
        thread.uniform += 1;
        match &self.feed {
            Feed::Program {
                program,
                supply,
                bases,
                ..
            } => {
                let uniform = *program.uniforms.get(at).ok_or(Fault::Uniforms(ip))?;
                supply
                    .uniform(uniform, program, *bases)
                    .ok_or(Fault::Unsupplied(ip))
            }
            Feed::Words { stream, .. } => {
                let address = u32::try_from(at)
                    .ok()
                    .and_then(|at| at.checked_mul(4))
                    .and_then(|offset| stream.checked_add(offset))
                    .ok_or(Fault::Uniforms(ip))?;
                let word = self.memory.load(address);
                let ahead = address
                    .checked_add(4)
                    .and_then(|next| self.memory.load(next));
                word.and_then(|word| ahead.map(|_| word))
                    .ok_or(Fault::Uniforms(ip))
            }
        }
    }

    /// A thread of the job, its lanes covering `coverage`, its thread index
    /// `tidx` and its payload loaded.
    fn thread(&self, coverage: [u8; N], tidx: u32, payload: &[(u8, Lanes)]) -> Thread {
        let registers = self.threads.registers();
        let mut thread = Thread::new(registers, coverage, tidx, self.single_segment);
        for &(r, values) in payload {
            let r = usize::from(r);
            if let (Some(slot), Some(set)) = (thread.rf.get_mut(r), thread.rf_set.get_mut(r)) {
                *slot = values;
                *set = true;
            }
        }
        thread
    }

    /// The instruction at `ip`.
    fn instruction(&mut self, ip: usize) -> Result<Instruction, Fault> {
        match &mut self.feed {
            Feed::Program { code, .. } => code.get(ip).copied().ok_or(Fault::Bounds(ip)),
            Feed::Words { code, decoded, .. } => {
                if ip >= MAX_INSTRUCTIONS {
                    return Err(Fault::Bounds(ip));
                }
                if let Some(Some(instruction)) = decoded.get(ip) {
                    return Ok(*instruction);
                }
                let address = u32::try_from(ip)
                    .ok()
                    .and_then(|ip| ip.checked_mul(8))
                    .and_then(|offset| code.checked_add(offset))
                    .ok_or(Fault::Bounds(ip))?;
                let low = self.memory.load(address).ok_or(Fault::Bounds(ip))?;
                let high = self
                    .memory
                    .load(address.wrapping_add(4))
                    .ok_or(Fault::Bounds(ip))?;
                address
                    .checked_add(8)
                    .and_then(|next| self.memory.load(next))
                    .ok_or(Fault::Bounds(ip))?;
                let word = u64::from(high) << 32 | u64::from(low);
                let instruction = Instruction::decode(word).map_err(|_| Fault::Decode(ip))?;
                if decoded.len() <= ip {
                    decoded.resize(ip + 1, None);
                }
                decoded[ip] = Some(instruction);
                Ok(instruction)
            }
        }
    }

    /// One TMU access of each enabled lane: a load, a store or an atomic by
    /// its configuration and the data written before it.
    fn tmu(
        &mut self,
        thread: &mut Thread,
        address: Lanes,
        enable: [bool; N],
        config: u32,
        ip: usize,
    ) -> Result<(), Fault> {
        let op = ACCESS_OP.get(config);
        let ty = AccessType::of(ACCESS_TYPE.get(config)).ok_or(Fault::Unmodelled(ip))?;
        let per_lane = ACCESS_PER_LANE.get(config) != 0;
        self.room(thread, ip)?;
        let written = core::mem::take(&mut thread.tmu)
            .general()
            .ok_or(Fault::Lookup(ip))?;
        let covered = thread.covered();
        let made_for = if per_lane { covered } else { quads(covered) };
        let lane_on = |lane: usize| enable[lane] && made_for[lane];
        if (0..N).any(|lane| lane_on(lane) && written.iter().any(|word| !word.lanes[lane])) {
            return Err(Fault::Undefined(ip));
        }
        let data: Vec<Lanes> = written.iter().map(|word| word.values).collect();
        let words_back = match (op, data.is_empty()) {
            (15, true) => usize::from(ty.words()),
            (15, false) => 0,
            (_, false) if ty != AccessType::Half => 1,
            _ => return Err(Fault::Unmodelled(ip)),
        };
        let mut results = alloc::vec![[self.leftover; N]; words_back];
        for lane in 0..N {
            if !lane_on(lane) {
                continue;
            }
            let at = address[lane];
            // A word past the end of the block the first lies in is one from its
            // start.
            let word = |k: usize| {
                let ahead = 4 * u32::try_from(k).unwrap_or(0);
                let block = ACCESS_BLOCK_BYTES - 1;
                at & !block | at.wrapping_add(ahead) & block
            };
            if op == 15 && ty == AccessType::Half {
                let reached = match (data.as_slice(), results.first_mut()) {
                    ([d], _) => {
                        let [low, high, _, _] = d[lane].to_le_bytes();
                        self.memory.store_bytes(at, &[low, high])
                    }
                    ([], Some(result)) => {
                        let mut bytes = [0; 4];
                        let read = self.memory.load_bytes(at, &mut bytes[..2]);
                        result[lane] = u32::from_le_bytes(bytes);
                        read
                    }
                    _ => return Err(Fault::Unmodelled(ip)),
                };
                reached
                    .filter(|()| at.is_multiple_of(2))
                    .ok_or(Fault::Memory(ip))?;
                continue;
            }
            if op == 15 && data.is_empty() {
                for (k, result) in results.iter_mut().enumerate() {
                    let read = self.memory.load(word(k));
                    result[lane] = read.ok_or(Fault::Memory(ip))?;
                }
                continue;
            }
            if op == 15 {
                for (k, d) in data.iter().enumerate() {
                    let written = self.memory.store(word(k), d[lane]);
                    written.ok_or(Fault::Memory(ip))?;
                }
                continue;
            }
            let old = self.memory.load(at).ok_or(Fault::Memory(ip))?;
            let value = data.first().map_or(0, |d| d[lane]);
            let new = match op {
                0 => old.wrapping_add(value),
                1 => old.wrapping_sub(value),
                2 => value,
                3 => {
                    let new = data.get(1).map_or(0, |d| d[lane]);
                    if old == value {
                        new
                    } else {
                        old
                    }
                }
                4 => old.min(value),
                5 => old.max(value),
                6 => old.cast_signed().min(value.cast_signed()).cast_unsigned(),
                7 => old.cast_signed().max(value.cast_signed()).cast_unsigned(),
                8 => old & value,
                9 => old | value,
                10 => old ^ value,
                _ => return Err(Fault::Unmodelled(ip)),
            };
            self.memory.store(at, new).ok_or(Fault::Memory(ip))?;
            if let Some(result) = results.first_mut() {
                result[lane] = old;
            }
        }
        returned(thread, self.threads, results, ip)
    }

    /// `Fault::Queue` where one more write, the one issuing the thread's
    /// access, would pass its share of the TMU's input queue.
    fn room(&self, thread: &Thread, ip: usize) -> Result<(), Fault> {
        if thread.tmu.queued() + 1 > self.threads.access_writes() as usize {
            return Err(Fault::Queue(ip));
        }
        Ok(())
    }

    /// The lookup the thread's TMU writes and the issuing write of `s`
    /// describe, its words queued for the thread to collect.
    fn lookup(
        &mut self,
        thread: &mut Thread,
        (issue, s): (Issue, Written),
        ip: usize,
    ) -> Result<(), Fault> {
        self.room(thread, ip)?;
        let pending = core::mem::take(&mut thread.tmu);
        let lanes = (&thread.covered(), self.leftover);
        let words = tmu::issue(self.memory, &pending, (issue, s), lanes, ip)?;
        returned(thread, self.threads, words, ip)
    }

    /// One instruction of `thread`.
    fn step(&mut self, thread: &mut Thread) -> Result<(), Fault> {
        let ip = thread.pc;
        let instruction = self.instruction(ip)?;
        thread.steps += 1;
        if thread.steps > self.steps {
            return Err(Fault::Runaway);
        }
        let ends = thread.final_segment
            && matches!(&instruction, Instruction::Alu(alu) if alu.signals.contains(Signals::THRSW));
        thread.closing = ends || thread.ended.is_some();
        // Writes the SFU makes now.
        let due: Vec<Late> = thread
            .late
            .iter()
            .copied()
            .filter(|l| l.due <= thread.steps)
            .collect();
        thread.late.retain(|l| l.due > thread.steps);
        for late in due {
            thread.land(late, ip)?;
        }
        let mut next = ip + 1;
        match instruction {
            Instruction::Branch(branch) => self.branch(thread, branch, ip)?,
            Instruction::Alu(alu) => self.alu(thread, &alu, ip)?,
        }
        // A taken branch lands after its delay slots.
        if let Some((target, uniform, left)) = thread.branch {
            if left == 0 {
                next = target;
                thread.uniform = uniform;
                thread.branch = None;
            } else {
                thread.branch = Some((target, uniform, left - 1));
            }
        }
        thread.pc = next;
        Ok(())
    }

    fn branch(&mut self, thread: &mut Thread, branch: Branch, ip: usize) -> Result<(), Fault> {
        if thread.branch.is_some() {
            return Err(Fault::Unmodelled(ip));
        }
        let decided = branch.cond != BranchCond::Always;
        if decided && thread.reached_tile() {
            return Err(Fault::Tile(ip));
        }
        if core::mem::take(&mut thread.narrowed) && decided && branch.ignore != MsfIgnore::None {
            return Err(Fault::Coverage(ip));
        }
        let lanes = |want: bool| -> Result<(bool, bool), Fault> {
            if !thread.flags_set {
                return Err(Fault::Undefined(ip));
            }
            let mut any = false;
            let mut all = true;
            let covered = thread.covered();
            let votes = match branch.ignore {
                MsfIgnore::None => [true; N],
                MsfIgnore::Lane => covered,
                MsfIgnore::Quad => quads(covered),
            };
            for (flag, _) in thread.a.iter().zip(votes).filter(|(_, votes)| *votes) {
                let hit = *flag == want;
                any |= hit;
                all &= hit;
            }
            Ok((any, all))
        };
        let taken = match branch.cond {
            BranchCond::Always => true,
            BranchCond::AnyA => lanes(true)?.0,
            BranchCond::AllA => lanes(true)?.1,
            BranchCond::AnyNa => lanes(false)?.0,
            BranchCond::AllNa => lanes(false)?.1,
            BranchCond::A0 | BranchCond::Na0 => return Err(Fault::Unmodelled(ip)),
        };
        let Some(UniformTarget::Relative) = branch.uniforms else {
            return Err(Fault::Unmodelled(ip));
        };
        let skip = self.next_uniform(thread, ip)?;
        let Target::Relative(offset) = branch.target else {
            return Err(Fault::Unmodelled(ip));
        };
        if taken {
            let target =
                i64::try_from(ip + 4).map_err(|_| Fault::Bounds(ip))? + i64::from(offset / 8);
            let uniform = i64::try_from(thread.uniform).map_err(|_| Fault::Bounds(ip))?
                + i64::from(skip.cast_signed() / 4);
            let target = usize::try_from(target).map_err(|_| Fault::Bounds(ip))?;
            let uniform = usize::try_from(uniform).map_err(|_| Fault::Uniforms(ip))?;
            if matches!(&self.feed, Feed::Program { program, .. } if uniform > program.uniforms.len())
            {
                return Err(Fault::Uniforms(ip));
            }
            thread.branch = Some((target, uniform, 3));
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one instruction's every field, in the order the QPU acts on them"
    )]
    fn alu(&mut self, thread: &mut Thread, alu: &Alu, ip: usize) -> Result<(), Fault> {
        let flags = match alu.cond {
            CondField::Flags(flags) => flags,
            CondField::SignalDest(_) => crate::qpu::Flags::NONE,
        };
        // An SFU's result goes whole into a register in every lane, a `multop`'s rtop is
        // every lane's and a wait or a row's read the thread's: what any does of some lanes
        // alone no reference shows.
        let sfu = alu.add.op.is_sfu();
        let replicated = alu.add.dest.is_some_and(replicates);
        let reads_row = alu.add.op == AddOp::LdVpmVIn;
        let waits = matches!(alu.add.op, AddOp::TmuWt | AddOp::VpmWt);
        if ((sfu || reads_row || waits) && flags.add_cond != Cond::Always)
            || (sfu && replicated)
            || (alu.mul.op == MulOp::MultOp && flags.mul_cond != Cond::Always)
        {
            return Err(Fault::Unmodelled(ip));
        }
        let written = |of: fn(Magic) -> bool| {
            let magic = |dest: Option<Dest>| matches!(dest, Some(Dest::Magic(m)) if of(m));
            magic(alu.add.dest) || magic(alu.mul.dest)
        };
        // The tile buffer's depth test takes samples from the lanes' coverage, which each of
        // these goes by.
        let narrows = alu.add.op == AddOp::SetMsf;
        let covered = narrows || alu.add.op == AddOp::Msf;
        let asked = alu.signals.contains(Signals::WRTMUC) || written(Magic::reaches_tmu);
        let tile = written(|magic| matches!(magic, Magic::Tlb | Magic::Tlbu))
            || alu.signals.contains(Signals::LDTLB)
            || alu.signals.contains(Signals::LDTLBU);
        if (covered || asked) && (tile || thread.reached_tile()) {
            return Err(Fault::Tile(ip));
        }
        thread.narrowed = narrows;
        if thread.closing {
            // Nothing is begun or waited for that would outlast the thread.
            if asked || written(|magic| magic == Magic::Syncb) {
                return Err(Fault::Lookup(ip));
            }
            if reads_row || matches!(alu.add.op, AddOp::StVpmV | AddOp::VpmWt) {
                return Err(Fault::Vpm(ip));
            }
            if narrows {
                return Err(Fault::Coverage(ip));
            }
            if alu.add.op == AddOp::TmuWt && thread.ended == Some(0) {
                return Err(Fault::Unmodelled(ip));
            }
        }
        let add_enable = thread.enable(flags.add_cond, ip)?;
        let mul_enable = thread.enable(flags.mul_cond, ip)?;
        let mut add_result = None;
        let mut mul_result = None;
        if alu.add.op != AddOp::Nop {
            let a = match alu.add.a {
                Some(input) => thread.read(input, alu, ip)?,
                None => [0; N],
            };
            let b = match alu.add.b {
                Some(input) => thread.read(input, alu, ip)?,
                None => [0; N],
            };
            let mut values = [0u32; N];
            let mut carry = [None; N];
            if let Some(answered) = thread.stage_op(alu.add.op, (&a, &b), add_enable, ip)? {
                values = answered;
            } else {
                for lane in 0..N {
                    let (r, c) = add_op(
                        alu.add.op,
                        a[lane],
                        b[lane],
                        u32::try_from(lane).unwrap_or(0),
                        thread.tidx,
                    )
                    .ok_or(Fault::Unmodelled(ip))?;
                    values[lane] = r;
                    carry[lane] = c;
                }
            }
            add_result = Some((values, carry, a, b));
        }
        let rotates = alu.signals.contains(Signals::ROT);
        if rotates && alu.mul.op != MulOp::Mov {
            return Err(Fault::Unmodelled(ip));
        }
        if alu.mul.op != MulOp::Nop {
            let a = match alu.mul.a {
                Some(input) if rotates => thread.rotated(input, alu, ip)?,
                Some(input) => thread.read(input, alu, ip)?,
                None => [0; N],
            };
            let b = match alu.mul.b {
                Some(input) => thread.read(input, alu, ip)?,
                None => [0; N],
            };
            if alu.mul.op == MulOp::UMul24 && !thread.rtop_set {
                return Err(Fault::Undefined(ip));
            }
            thread.rtop_set |= alu.mul.op == MulOp::MultOp;
            let mut values = [0u32; N];
            let mut carry = [None; N];
            for lane in 0..N {
                let (r, c) = mul_op(alu.mul.op, a[lane], b[lane], &mut thread.rtop[lane])
                    .ok_or(Fault::Unmodelled(ip))?;
                values[lane] = r;
                carry[lane] = c;
            }
            mul_result = Some((values, carry, a, b));
        }
        // The flags each ALU pushes or updates, from the flags before.
        let old_a = thread.a;
        let mut new_a = None;
        for (push, update, result, (pack, op_is_fcmp)) in [
            (
                flags.add_push,
                flags.add_update,
                &add_result,
                (alu.add.pack, alu.add.op == AddOp::FCmp),
            ),
            (
                flags.mul_push,
                flags.mul_update,
                &mul_result,
                (alu.mul.pack, false),
            ),
        ] {
            if push == Push::None && update == Update::None {
                continue;
            }
            if pack != Pack::None {
                return Err(Fault::Unmodelled(ip));
            }
            let Some((values, carry, lhs, rhs)) = result else {
                return Err(Fault::Unmodelled(ip));
            };
            let mut zero = [false; N];
            let mut negative = [false; N];
            let mut carried = [None; N];
            for lane in 0..N {
                if op_is_fcmp {
                    let (left, right) = (f(lhs[lane]), f(rhs[lane]));
                    let ordered = !left.is_nan() && !right.is_nan();
                    zero[lane] = ordered && ieee_equal(left, right);
                    negative[lane] = ordered && left < right;
                    carried[lane] = Some(ordered && left <= right);
                } else {
                    zero[lane] = values[lane] == 0;
                    negative[lane] = values[lane] >> 31 == 1;
                    carried[lane] = carry[lane];
                }
            }
            let pick = |kind: u8, lane: usize| -> Option<bool> {
                match kind {
                    0 => Some(zero[lane]),
                    1 => Some(!zero[lane]),
                    2 => Some(negative[lane]),
                    3 => Some(!negative[lane]),
                    4 => carried[lane],
                    _ => carried[lane].map(|v| !v),
                }
            };
            let mut a_now = [false; N];
            if push == Push::None {
                if !thread.flags_set {
                    return Err(Fault::Undefined(ip));
                }
                let (and, kind) = match update {
                    Update::AndZ => (true, 0),
                    Update::AndNz => (true, 1),
                    Update::NorNz => (false, 1),
                    Update::NorZ => (false, 0),
                    Update::AndN => (true, 2),
                    Update::AndNn => (true, 3),
                    Update::NorNn => (false, 3),
                    Update::NorN => (false, 2),
                    Update::AndC => (true, 4),
                    Update::AndNc => (true, 5),
                    Update::NorNc => (false, 5),
                    Update::NorC => (false, 4),
                    Update::None => return Err(Fault::Unmodelled(ip)),
                };
                for lane in 0..N {
                    let x = pick(kind, lane).ok_or(Fault::Undefined(ip))?;
                    a_now[lane] = if and {
                        old_a[lane] && x
                    } else {
                        !(old_a[lane] || x)
                    };
                }
            } else {
                let kind = match push {
                    Push::Z => 0,
                    Push::N => 2,
                    _ => 4,
                };
                for (lane, slot) in a_now.iter_mut().enumerate() {
                    *slot = pick(kind, lane).ok_or(Fault::Undefined(ip))?;
                }
                thread.b = old_a;
            }
            new_a = Some(a_now);
        }
        // Writes, the magic ones acting.
        if let Some((mut values, _, operands, _)) = add_result {
            if let Some(dest) = alu.add.dest {
                if sfu {
                    if matches!(alu.add.op, AddOp::Recip | AddOp::Rsqrt | AddOp::Rsqrt2) {
                        for (value, &operand) in values.iter_mut().zip(&operands) {
                            *value = skewed(*value, operand, self.sfu_skew);
                        }
                    }
                    thread.late.push(Late {
                        // Read sooner, the QPU stalls until it lands.
                        due: thread.steps + 1,
                        dest,
                        values,
                    });
                } else if alu.add.pack == Pack::None {
                    let halves = alu.add.op == AddOp::VfPack;
                    self.write_dest(thread, dest, (values, add_enable), halves, ip)?;
                } else {
                    thread.write_half(dest, values, add_enable, alu.add.pack, ip)?;
                }
            }
        }
        if let Some((values, _, _, _)) = mul_result {
            if let Some(dest) = alu.mul.dest {
                if alu.mul.pack == Pack::None {
                    self.write_dest(thread, dest, (values, mul_enable), false, ip)?;
                } else {
                    thread.write_half(dest, values, mul_enable, alu.mul.pack, ip)?;
                }
            }
        }
        if let Some(a) = new_a {
            thread.a = a;
            thread.flags_set = true;
        }
        // Signals: what one loads into `r5`, but a uniform by the signal that
        // names it, no reference shows.
        let signals = alu.signals;
        if let CondField::SignalDest(dest) = alu.cond {
            if replicates(dest) {
                return Err(Fault::Unmodelled(ip));
            }
        }
        if signals.contains(Signals::LDUNIF) || signals.contains(Signals::LDUNIFRF) {
            let value = self.next_uniform(thread, ip)?;
            let dest = match alu.cond {
                CondField::SignalDest(dest) if signals.contains(Signals::LDUNIFRF) => dest,
                _ => Dest::Magic(Magic::R5),
            };
            let landing = |late: &Late| late.dest == dest && late.due == thread.steps + 1;
            if thread.late.iter().any(landing) {
                return Err(Fault::Varying(ip));
            }
            thread.write(dest, [value; N], [true; N], ip)?;
        }
        if signals.contains(Signals::LDVARY) {
            let CondField::SignalDest(dest) = alu.cond else {
                return Err(Fault::Unmodelled(ip));
            };
            let slope = thread.load_varying(ip)?;
            thread.write(dest, slope, [true; N], ip)?;
        }
        if signals.contains(Signals::LDTMU) {
            let CondField::SignalDest(dest) = alu.cond else {
                return Err(Fault::Unmodelled(ip));
            };
            let word = thread.out.pop_front().ok_or(Fault::Queue(ip))?;
            thread.write(dest, word, [true; N], ip)?;
        }
        let configured = signals.contains(Signals::LDTLBU);
        if configured || signals.contains(Signals::LDTLB) {
            let CondField::SignalDest(dest) = alu.cond else {
                return Err(Fault::Unmodelled(ip));
            };
            let config = if configured {
                Some(self.next_uniform(thread, ip)?)
            } else {
                None
            };
            let word = thread.read_tile(self.memory, config, ip)?;
            thread.write(dest, word, [true; N], ip)?;
        }
        if signals.contains(Signals::WRTMUC) {
            // One uniform an instruction: beside `tmuau`'s, a configuration
            // word would be whichever the TMU reached first.
            let tmuau = Some(Dest::Magic(Magic::Tmuau));
            if alu.add.dest == tmuau || alu.mul.dest == tmuau {
                return Err(Fault::Unmodelled(ip));
            }
            let word = self.next_uniform(thread, ip)?;
            thread.tmu.configure(word).ok_or(Fault::Lookup(ip))?;
        }
        let known = Signals::LDUNIF
            | Signals::LDUNIFRF
            | Signals::LDTMU
            | Signals::THRSW
            | Signals::WRTMUC
            | Signals::LDVARY
            | Signals::LDTLB
            | Signals::LDTLBU
            | Signals::ROT;
        if !known.contains(signals) {
            return Err(Fault::Unmodelled(ip));
        }
        if signals.contains(Signals::THRSW) {
            if thread.last_thrsw_at == Some(ip.wrapping_sub(1)) && !thread.final_segment {
                // Two in a row: the switch before was the last.
                thread.final_segment = true;
                thread.last_switch = true;
            } else if thread.final_segment {
                thread.ended = Some(2);
                thread.last_thrsw_at = Some(ip);
            } else {
                thread.switch = Some(2);
                thread.last_thrsw_at = Some(ip);
            }
        }
        Ok(())
    }

    fn write_dest(
        &mut self,
        thread: &mut Thread,
        dest: Dest,
        (values, enable): (Lanes, [bool; N]),
        halves: bool,
        ip: usize,
    ) -> Result<(), Fault> {
        let written = Written {
            values,
            lanes: enable,
        };
        if let Dest::Magic(register) = dest {
            if let Some(register) = Coordinate::of(register) {
                return thread.tmu.write(register, written).ok_or(Fault::Lookup(ip));
            }
            if let Some(issue) = Issue::of(register) {
                return self.lookup(thread, (issue, written), ip);
            }
        }
        match dest {
            Dest::Magic(Magic::Tmud) => thread.tmu.datum(written).ok_or(Fault::Lookup(ip)),
            Dest::Magic(Magic::Tmua) => self.tmu(thread, values, enable, 0xffff_ffff, ip),
            Dest::Magic(Magic::Tmuau) => {
                let config = self.next_uniform(thread, ip)?;
                self.tmu(thread, values, enable, config, ip)
            }
            Dest::Magic(Magic::Syncb) => {
                thread.barrier_request = true;
                Ok(())
            }
            Dest::Magic(Magic::Tlb) => thread.write_tile(values, enable, (None, halves), ip),
            Dest::Magic(Magic::Tlbu) => {
                let config = self.next_uniform(thread, ip)?;
                thread.write_tile(values, enable, (Some(config), halves), ip)
            }
            Dest::Magic(Magic::Nop) => Ok(()),
            Dest::Magic(Magic::R5) => thread.replicate(&values, 4, enable, ip),
            Dest::Magic(Magic::R5rep) => thread.replicate(&values, N, enable, ip),
            Dest::Magic(Magic::R0 | Magic::R1 | Magic::R2 | Magic::R3 | Magic::R4)
            | Dest::Reg(_) => thread.write(dest, values, enable, ip),
            Dest::Magic(_) => Err(Fault::Unmodelled(ip)),
        }
    }
}

/// `program` run over the dispatch `supply` describes, against `memory`: as
/// one job, or as several where it holds more batches than one job runs.
///
/// # Errors
///
/// A [`Fault`] where the program does what the model holds undefined.
pub fn run(program: &Program, memory: &mut Memory, supply: &Supply) -> Result<(), Fault> {
    let mut code = Vec::with_capacity(program.code.len());
    for (ip, &word) in program.code.iter().enumerate() {
        code.push(Instruction::decode(word).map_err(|_| Fault::Decode(ip))?);
    }
    let form = program.compute().ok_or(Fault::Workgroup)?;
    let packing = form.packing().ok_or(Fault::Workgroup)?;
    if supply.workgroups.contains(&0) {
        return Ok(());
    }
    let limit = match supply.job_batches {
        0 => MAX_JOB_BATCHES,
        limit => limit,
    };
    let most = packing.most(limit, packing.slots(form.workgroup_bytes));
    let slabs = Slabs::new(supply.workgroups, most).ok_or(Fault::Workgroup)?;
    for slab in slabs {
        let mut machine = Machine {
            feed: Feed::Program {
                program,
                code: &code,
                supply,
                bases: slab.first,
            },
            memory: &mut *memory,
            threads: program.threads,
            single_segment: program.single_segment,
            slot: 0,
            steps: match supply.steps {
                0 => MAX_STEPS,
                steps => steps,
            },
            sfu_skew: supply.sfu_skew,
            leftover: supply.leftover(),
        };
        run_batches(&mut machine, packing, slab.counts)?;
    }
    Ok(())
}

/// A job as the dispatcher is handed it, its program and uniform stream in
/// memory.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Job {
    /// The program, and how it runs.
    pub program: ProgramWord,
    /// The address of its uniform stream.
    pub uniforms: u32,
    /// How its workgroups are packed.
    pub packing: Packing,
    /// Its workgroups along each axis.
    pub counts: [u32; 3],
}

/// `job` run against `memory`, which its instructions and uniforms are read
/// from as each thread reaches them.
///
/// # Errors
///
/// A [`Fault`] where the program does what the model holds undefined.
pub fn run_job<M: Reach>(memory: &mut M, job: &Job) -> Result<(), Fault> {
    let mut machine = Machine::from_memory(memory, job.program, job.uniforms)?;
    run_batches(&mut machine, job.packing, job.counts)
}

/// One job's workgroups, `counts` along each axis, laid by `packing` over
/// batches, a lane of each per invocation, workgroup after workgroup, and run
/// as many supergroups at once as the core holds, each batch on a thread of
/// its own. The payload numbers each workgroup by its place in its
/// supergroup, as the hardware does, so supergroups held at once number
/// theirs alike.
fn run_batches<M: Reach>(
    machine: &mut Machine<'_, M>,
    packing: Packing,
    counts: [u32; 3],
) -> Result<(), Fault> {
    if counts.iter().any(|&n| n > MAX_WORKGROUP_COUNT) {
        return Err(Fault::Workgroup);
    }
    let (size, groups) = (packing.size(), packing.groups());
    let shift = 32 - index_bits(size);
    let per_qpu = machine.threads.count();
    let threads_held = QPUS * per_qpu;
    let supergroup_batches = (groups * size).div_ceil(LANES);
    let resident = (threads_held / supergroup_batches).clamp(1, RESIDENT_SUPERGROUPS);
    let mut left: u64 = counts.iter().map(|&n| u64::from(n)).product();
    let mut id = [0u32; 3];
    let mut first_qpu = 0u32;
    while left > 0 {
        let mut threads = Vec::with_capacity(threads_held as usize);
        let mut held_batches = 0u32;
        for _ in 0..resident {
            if left == 0 {
                break;
            }
            let held = groups.min(u32::try_from(left).unwrap_or(u32::MAX));
            let mut ids = [[0u32; 3]; N];
            for group in ids.iter_mut().take(held as usize) {
                *group = id;
                for (axis, &count) in id.iter_mut().zip(&counts) {
                    *axis += 1;
                    if *axis < count {
                        break;
                    }
                    *axis = 0;
                }
            }
            left -= u64::from(held);
            for batch in 0..(held * size).div_ceil(LANES) {
                let mut started = [0; N];
                let mut payload = PAYLOAD.map(|rf| (rf, [machine.leftover; N]));
                for lane in 0..LANES {
                    let at = batch * LANES + lane;
                    let place = at / size;
                    if place >= held {
                        break;
                    }
                    let [x, y, z] = ids[place as usize];
                    let lane = lane as usize;
                    started[lane] = 1;
                    payload[0].1[lane] = x | y << 16;
                    payload[1].1[lane] = z | place << 16 | (at % size) << shift;
                }
                // Consecutive batches on consecutive QPUs: a workgroup's
                // batches run apart, as they may.
                let qpu = (first_qpu + held_batches) % QPUS;
                let tidx = qpu * THREAD_SLOTS + held_batches / QPUS;
                threads.push(machine.thread(started, tidx, &payload));
                held_batches += 1;
            }
        }
        threads.sort_by_key(|thread| thread.tidx);
        run_together(machine, &mut threads)?;
        first_qpu = (first_qpu + 1) % QPUS;
    }
    Ok(())
}

/// The supergroups held at once run as their QPUs run them: a QPU's threads
/// in turn, each until its thread switch takes effect, until every one has
/// ended or waits at a barrier, before the next QPU's begin. QPUs run
/// independently of one another, so a batch reading what a later QPU's batch
/// writes reads it unwritten unless a barrier holds it, and one supergroup
/// may write what another reads across its barrier. A supergroup's barrier
/// releases once every live thread of it waits there, which each does by the
/// time every QPU's threads have run.
fn run_together<M: Reach>(
    machine: &mut Machine<'_, M>,
    threads: &mut [Thread],
) -> Result<(), Fault> {
    loop {
        for qpu in threads.chunk_by_mut(|a, b| a.tidx / THREAD_SLOTS == b.tidx / THREAD_SLOTS) {
            while qpu.iter().any(|thread| !thread.done && !thread.waiting) {
                for thread in qpu
                    .iter_mut()
                    .filter(|thread| !thread.done && !thread.waiting)
                {
                    run_to_switch(machine, thread)?;
                }
            }
        }
        if threads.iter().all(|thread| thread.done) {
            return Ok(());
        }
        for thread in threads.iter_mut() {
            thread.waiting = false;
        }
    }
}

/// `words` queued for `thread` to collect: `Fault::Queue` past its share of
/// the TMU's output queue.
fn returned(
    thread: &mut Thread,
    threads: Threads,
    words: impl IntoIterator<Item = Lanes>,
    ip: usize,
) -> Result<(), Fault> {
    for word in words {
        if thread.out.len() >= threads.queue_words() as usize {
            return Err(Fault::Queue(ip));
        }
        thread.out.push_back(word);
    }
    Ok(())
}

/// `thread` run until it ends or its thread switch takes effect, waiting at
/// the barrier where it asked for one before the switch. Writes toward a TMU
/// access are issued before either: another thread's would queue among them.
fn run_to_switch<M: Reach>(machine: &mut Machine<'_, M>, thread: &mut Thread) -> Result<(), Fault> {
    loop {
        machine.step(thread)?;
        if let Some(left) = thread.ended {
            if left == 0 {
                if !thread.tmu.is_empty() {
                    return Err(Fault::Lookup(thread.pc));
                }
                if !thread.out.is_empty() {
                    return Err(Fault::Queue(thread.pc));
                }
                let file = |late: &Late| matches!(late.dest, Dest::Reg(_));
                if thread.late.iter().any(file) {
                    return Err(Fault::Partition(thread.pc));
                }
                thread.done = true;
                return Ok(());
            }
            thread.ended = Some(left - 1);
        }
        if let Some(left) = thread.switch {
            if left == 0 {
                if !thread.tmu.is_empty() {
                    return Err(Fault::Lookup(thread.pc));
                }
                thread.switch = None;
                let r5 = Dest::Magic(Magic::R5);
                if thread.late.iter().any(|late| late.dest == r5) {
                    return Err(Fault::Varying(thread.pc));
                }
                // A switch loses the accumulators, the flags and rtop.
                thread.acc_set = [false; ACCUMULATORS];
                thread.flags_set = false;
                thread.rtop = [0; N];
                thread.rtop_set = false;
                thread.waiting = core::mem::take(&mut thread.barrier_request);
                return Ok(());
            }
            thread.switch = Some(left - 1);
        }
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
