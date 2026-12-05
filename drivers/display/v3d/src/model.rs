//! A model of the V3D 4.2's QPUs running a compute [`Program`]: the test
//! double compiled programs are held to the software device on
//! (`plans/GPU.md` GP9.3). Feature `test-support`.
//!
//! What it holds of the hardware — the payload, the flags each operation
//! sets, the latencies, the TMU's configuration words — is Mesa's reading of
//! the 4.2 (MIT), so a Pi, not the model, is the oracle. It is strict where
//! the hardware is undefined: a register read before it is written, a flag
//! no operation defined, a TMU queue overflowed or read empty, a uniform read
//! past the stream's end — each a [`Fault`], never a value; an SFU result
//! read before it lands is read once it does, as the QPU stalls for it. Floats are IEEE singles rounded to nearest; the SFU's
//! functions are correctly rounded, which the hardware's are not.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use tairix_util::mathf;

use crate::program::{invocations, Axis, Program, Uniform, LANES};
use crate::qpu::{
    AddOp, Alu, Branch, BranchCond, Cond, CondField, Dest, Input, Instruction, Magic, MsfIgnore,
    MulOp, Mux, Pack, Push, ReadB, Signals, Target, UniformTarget, Unpack, Update,
};

const N: usize = LANES as usize;

/// The most instructions one thread runs before it is held to have run
/// away, unless a dispatch says otherwise.
pub const MAX_STEPS: u64 = 1 << 26;

/// Why a program stopped other than at its end.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Fault {
    /// A word decodes to no instruction.
    Decode(usize),
    /// An instruction the model does not run.
    Unmodelled(usize),
    /// A register, accumulator or flag read before anything wrote it.
    Undefined(usize),
    /// A register past the thread's part of the register file.
    Partition(usize),
    /// A uniform read past the stream's end.
    Uniforms(usize),
    /// A uniform the dispatch does not supply.
    Unsupplied(usize),
    /// A TMU access outside the model's memory.
    Memory(usize),
    /// The TMU's output queue overflowed or was read empty.
    Queue(usize),
    /// Execution left the program.
    Bounds(usize),
    /// A thread ran past its step budget.
    Runaway,
    /// Every thread of a workgroup waits and none can go.
    Deadlock,
    /// A workgroup of no invocations, or of more than the payload indexes.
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
            | Self::Bounds(ip) => Some(ip),
            Self::Runaway | Self::Deadlock | Self::Workgroup => None,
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

/// What the driver supplies a dispatch.
#[derive(Clone, Debug, Default)]
pub struct Supply {
    /// The push constants.
    pub push: Vec<u32>,
    /// Where their copy sits in memory.
    pub push_address: u32,
    /// Each of the program's bindings' descriptors: an address and a range.
    pub descriptors: Vec<Vec<(u32, u32)>>,
    /// The workgroups along each axis.
    pub workgroups: [u32; 3],
    /// Where workgroup memory starts.
    pub workgroup_memory: u32,
    /// Where scratch starts.
    pub scratch: u32,
    /// Where the discard region starts.
    pub discard: u32,
    /// The most instructions a thread runs before it is held to have run
    /// away: [`MAX_STEPS`] where zero.
    pub steps: u64,
    /// The most ULPs the SFU's reciprocal and reciprocal square root miss
    /// their correctly rounded value by, each result moved a distance its
    /// operand picks: an estimate as coarse as the hardware's may be. Zero is
    /// exact.
    pub sfu_skew: u32,
}

impl Supply {
    fn uniform(&self, uniform: Uniform, program: &Program) -> Option<u32> {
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
            Uniform::Workgroups(axis) => match axis {
                Axis::X => self.workgroups[0],
                Axis::Y => self.workgroups[1],
                Axis::Z => self.workgroups[2],
            },
            Uniform::WorkgroupMemory => self.workgroup_memory,
            Uniform::Scratch => self.scratch,
            Uniform::ScratchStride => program.scratch_bytes,
            Uniform::Discard => self.discard,
        })
    }
}

type Lanes = [u32; N];

/// A pending write the SFU makes after its latency.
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
    acc: [Lanes; 6],
    acc_set: [bool; 6],
    a: [bool; N],
    b: [bool; N],
    flags_set: bool,
    msf: [bool; N],
    pc: usize,
    uniform: usize,
    steps: u64,
    /// A taken branch's target, its uniform position and the delay slots
    /// left before it takes effect.
    branch: Option<(usize, usize, u32)>,
    /// Instructions left before a thread switch takes effect.
    switch: Option<u32>,
    final_segment: bool,
    last_thrsw_at: Option<usize>,
    ended: Option<u32>,
    late: Vec<Late>,
    data: Vec<Lanes>,
    out: VecDeque<Lanes>,
    rtop: Lanes,
    /// Whether an unconditional `multop` has set rtop since the thread began
    /// or last switched.
    rtop_set: bool,
    barrier_request: bool,
    waiting: bool,
    tidx: u32,
    done: bool,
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
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "each cast is the QPU operation's own conversion"
)]
fn add_op(op: AddOp, x: u32, y: u32, lane: u32, tidx: u32) -> Option<(u32, Option<bool>)> {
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
        AddOp::FCmp => {
            let r = bits(fx - fy);
            (r, Some(!fx.is_nan() && !fy.is_nan() && fx <= fy))
        }
        AddOp::FRound => (rounded(fx, x, mathf::round_even), None),
        AddOp::FTrunc => (rounded(fx, x, mathf::trunc), None),
        AddOp::FFloor => (rounded(fx, x, mathf::floor), None),
        AddOp::FCeil => (rounded(fx, x, mathf::ceil), None),
        AddOp::FToIn => (mathf::round_even(f64::from(fx)) as i32 as u32, None),
        AddOp::FToIz => (fx as i32 as u32, None),
        AddOp::FToUz => (fx as u32, None),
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

/// `fx` rounded to an integer by `g`, a `NaN` kept as it was.
fn rounded(fx: f32, x: u32, g: fn(f64) -> f64) -> u32 {
    if fx.is_nan() {
        x
    } else {
        bits(single(g(f64::from(fx))))
    }
}

fn mul_op(op: MulOp, x: u32, y: u32, rtop: &mut u32) -> Option<(u32, Option<bool>)> {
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

fn is_sfu(op: AddOp) -> bool {
    matches!(
        op,
        AddOp::Recip | AddOp::Rsqrt | AddOp::Exp | AddOp::Log | AddOp::Sin | AddOp::Rsqrt2
    )
}

impl Thread {
    fn new(registers: u8, msf: [bool; N], tidx: u32, single: bool) -> Self {
        Self {
            rf: alloc::vec![[0; N]; usize::from(registers)],
            rf_set: alloc::vec![false; usize::from(registers)],
            acc: [[0; N]; 6],
            acc_set: [false; 6],
            a: [false; N],
            b: [false; N],
            flags_set: false,
            msf,
            pc: 0,
            uniform: 0,
            steps: 0,
            branch: None,
            switch: None,
            final_segment: single,
            last_thrsw_at: None,
            ended: None,
            late: Vec::new(),
            data: Vec::new(),
            out: VecDeque::new(),
            rtop: [0; N],
            rtop_set: false,
            barrier_request: false,
            waiting: false,
            tidx,
            done: false,
        }
    }

    fn read(&self, input: Input, alu: &Alu, ip: usize) -> Result<Lanes, Fault> {
        let mut values = match input.mux {
            Mux::A => {
                let r = usize::from(alu.raddr_a.index());
                if !self.rf_set.get(r).copied().ok_or(Fault::Partition(ip))? {
                    return Err(Fault::Undefined(ip));
                }
                *self.rf.get(r).ok_or(Fault::Partition(ip))?
            }
            Mux::B => match alu.raddr_b {
                ReadB::Imm(imm) => [imm.value(); N],
                ReadB::Reg(reg) => {
                    let r = usize::from(reg.index());
                    if !self.rf_set.get(r).copied().ok_or(Fault::Partition(ip))? {
                        return Err(Fault::Undefined(ip));
                    }
                    *self.rf.get(r).ok_or(Fault::Partition(ip))?
                }
            },
            mux => {
                let k = match mux {
                    Mux::R0 => 0,
                    Mux::R1 => 1,
                    Mux::R2 => 2,
                    Mux::R3 => 3,
                    Mux::R4 => 4,
                    _ => 5,
                };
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

    fn write(
        &mut self,
        dest: Dest,
        values: Lanes,
        enable: [bool; N],
        ip: usize,
    ) -> Result<(), Fault> {
        let partial = enable.iter().any(|e| !e);
        match dest {
            Dest::Reg(reg) => {
                let r = usize::from(reg.index());
                let set = self.rf_set.get_mut(r).ok_or(Fault::Partition(ip))?;
                // A write some lanes make leaves an unwritten register so.
                *set |= !partial;
                let slot = self.rf.get_mut(r).ok_or(Fault::Partition(ip))?;
                for lane in 0..N {
                    if enable[lane] {
                        slot[lane] = values[lane];
                    }
                }
            }
            Dest::Magic(magic) => {
                let k = match magic {
                    Magic::R0 => 0,
                    Magic::R1 => 1,
                    Magic::R2 => 2,
                    Magic::R3 => 3,
                    Magic::R4 => 4,
                    Magic::R5 => 5,
                    _ => return Ok(()),
                };
                self.acc_set[k] |= !partial;
                for lane in 0..N {
                    if enable[lane] {
                        self.acc[k][lane] = values[lane];
                    }
                }
            }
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

/// One dispatch's state: the program decoded, its memory and its supply.
struct Machine<'a> {
    program: &'a Program,
    code: Vec<Instruction>,
    memory: &'a mut Memory,
    supply: &'a Supply,
}

impl Machine<'_> {
    fn next_uniform(&self, thread: &mut Thread, ip: usize) -> Result<(Uniform, u32), Fault> {
        let uniform = *self
            .program
            .uniforms
            .get(thread.uniform)
            .ok_or(Fault::Uniforms(ip))?;
        thread.uniform += 1;
        let value = self
            .supply
            .uniform(uniform, self.program)
            .ok_or(Fault::Unsupplied(ip))?;
        Ok((uniform, value))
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
        let op = (config >> 3) & 0xf;
        let ty = config & 7;
        let per_pixel = config & 0x80 != 0;
        let data = core::mem::take(&mut thread.data);
        let lane_on = |lane: usize| enable[lane] && (!per_pixel || thread.msf[lane]);
        let words_back = match (op, data.is_empty()) {
            (15, true) => match ty {
                2 => 2,
                3 => 3,
                4 => 4,
                7 => 1,
                _ => return Err(Fault::Unmodelled(ip)),
            },
            (15, false) => 0,
            (_, false) => 1,
            _ => return Err(Fault::Unmodelled(ip)),
        };
        let mut results = alloc::vec![[0u32; N]; words_back];
        for lane in 0..N {
            if !lane_on(lane) {
                continue;
            }
            let at = address[lane];
            if op == 15 && data.is_empty() {
                for (k, result) in results.iter_mut().enumerate() {
                    let word = self
                        .memory
                        .word(at.wrapping_add(4 * u32::try_from(k).unwrap_or(0)))
                        .ok_or(Fault::Memory(ip))?;
                    result[lane] = *word;
                }
                continue;
            }
            if op == 15 {
                for (k, d) in data.iter().enumerate() {
                    let word = self
                        .memory
                        .word(at.wrapping_add(4 * u32::try_from(k).unwrap_or(0)))
                        .ok_or(Fault::Memory(ip))?;
                    *word = d[lane];
                }
                continue;
            }
            let word = self.memory.word(at).ok_or(Fault::Memory(ip))?;
            let old = *word;
            let value = data.first().map_or(0, |d| d[lane]);
            *word = match op {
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
            if let Some(result) = results.first_mut() {
                result[lane] = old;
            }
        }
        for result in results {
            if thread.out.len() >= self.program.threads.queue_words() as usize {
                return Err(Fault::Queue(ip));
            }
            thread.out.push_back(result);
        }
        Ok(())
    }

    /// One instruction of `thread`.
    fn step(&mut self, thread: &mut Thread) -> Result<(), Fault> {
        let ip = thread.pc;
        let instruction = *self.code.get(ip).ok_or(Fault::Bounds(ip))?;
        thread.steps += 1;
        let most = if self.supply.steps == 0 {
            MAX_STEPS
        } else {
            self.supply.steps
        };
        if thread.steps > most {
            return Err(Fault::Runaway);
        }
        // Writes the SFU makes now.
        let due: Vec<Late> = thread
            .late
            .iter()
            .copied()
            .filter(|l| l.due <= thread.steps)
            .collect();
        thread.late.retain(|l| l.due > thread.steps);
        for late in due {
            thread.write(late.dest, late.values, [true; N], ip)?;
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
        let lanes = |want: bool| -> Result<(bool, bool), Fault> {
            if !thread.flags_set {
                return Err(Fault::Undefined(ip));
            }
            let mut any = false;
            let mut all = true;
            for lane in 0..N {
                if branch.ignore == MsfIgnore::Lane && !thread.msf[lane] {
                    continue;
                }
                let hit = thread.a[lane] == want;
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
        let (_, skip) = self.next_uniform(thread, ip)?;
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
            if alu.add.pack != Pack::None {
                return Err(Fault::Unmodelled(ip));
            }
            add_result = Some((values, carry, a, b));
        }
        if alu.mul.op != MulOp::Nop {
            let a = match alu.mul.a {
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
            if alu.mul.op == MulOp::MultOp && flags.mul_cond == Cond::Always {
                thread.rtop_set = true;
            }
            let mut values = [0u32; N];
            let mut carry = [None; N];
            for lane in 0..N {
                let (r, c) = mul_op(alu.mul.op, a[lane], b[lane], &mut thread.rtop[lane])
                    .ok_or(Fault::Unmodelled(ip))?;
                values[lane] = r;
                carry[lane] = c;
            }
            if alu.mul.pack != Pack::None {
                return Err(Fault::Unmodelled(ip));
            }
            mul_result = Some((values, carry, a, b));
        }
        // The flags each ALU pushes or updates, from the flags before.
        let old_a = thread.a;
        let mut new_a = None;
        for (push, update, result, op_is_fcmp) in [
            (
                flags.add_push,
                flags.add_update,
                &add_result,
                alu.add.op == AddOp::FCmp,
            ),
            (flags.mul_push, flags.mul_update, &mul_result, false),
        ] {
            if push == Push::None && update == Update::None {
                continue;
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
                if is_sfu(alu.add.op) {
                    if matches!(alu.add.op, AddOp::Recip | AddOp::Rsqrt | AddOp::Rsqrt2) {
                        for (value, &operand) in values.iter_mut().zip(&operands) {
                            *value = skewed(*value, operand, self.supply.sfu_skew);
                        }
                    }
                    thread.late.push(Late {
                        // Read sooner, the QPU stalls until it lands.
                        due: thread.steps + 1,
                        dest,
                        values,
                    });
                } else {
                    self.write_dest(thread, dest, values, add_enable, ip)?;
                }
            }
        }
        if let Some((values, _, _, _)) = mul_result {
            if let Some(dest) = alu.mul.dest {
                self.write_dest(thread, dest, values, mul_enable, ip)?;
            }
        }
        if let Some(a) = new_a {
            thread.a = a;
            thread.flags_set = true;
        }
        // Signals.
        let signals = alu.signals;
        if signals.contains(Signals::LDUNIF) || signals.contains(Signals::LDUNIFRF) {
            let (_, value) = self.next_uniform(thread, ip)?;
            let dest = match alu.cond {
                CondField::SignalDest(dest) if signals.contains(Signals::LDUNIFRF) => dest,
                _ => Dest::Magic(Magic::R5),
            };
            thread.write(dest, [value; N], [true; N], ip)?;
        }
        if signals.contains(Signals::LDTMU) {
            let CondField::SignalDest(dest) = alu.cond else {
                return Err(Fault::Unmodelled(ip));
            };
            let word = thread.out.pop_front().ok_or(Fault::Queue(ip))?;
            thread.write(dest, word, [true; N], ip)?;
        }
        let known = Signals::LDUNIF | Signals::LDUNIFRF | Signals::LDTMU | Signals::THRSW;
        if !known.contains(signals) {
            return Err(Fault::Unmodelled(ip));
        }
        if signals.contains(Signals::THRSW) {
            if thread.last_thrsw_at == Some(ip.wrapping_sub(1)) && !thread.final_segment {
                // Two in a row: the switch before was the last.
                thread.final_segment = true;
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
        values: Lanes,
        enable: [bool; N],
        ip: usize,
    ) -> Result<(), Fault> {
        match dest {
            Dest::Magic(Magic::Tmud) => {
                thread.data.push(values);
                Ok(())
            }
            Dest::Magic(Magic::Tmua) => self.tmu(thread, values, enable, 0xffff_ffff, ip),
            Dest::Magic(Magic::Tmuau) => {
                let (_, config) = self.next_uniform(thread, ip)?;
                self.tmu(thread, values, enable, config, ip)
            }
            Dest::Magic(Magic::Syncb) => {
                thread.barrier_request = true;
                Ok(())
            }
            Dest::Magic(Magic::Nop) => Ok(()),
            Dest::Magic(Magic::R0 | Magic::R1 | Magic::R2 | Magic::R3 | Magic::R4 | Magic::R5)
            | Dest::Reg(_) => thread.write(dest, values, enable, ip),
            Dest::Magic(_) => Err(Fault::Unmodelled(ip)),
        }
    }
}

/// `program` run over the dispatch `supply` describes, against `memory`.
///
/// # Errors
///
/// A [`Fault`] where the program does what the model holds undefined.
pub fn run(program: &Program, memory: &mut Memory, supply: &Supply) -> Result<(), Fault> {
    let mut code = Vec::new();
    for (ip, &word) in program.code.iter().enumerate() {
        code.push(Instruction::decode(word).map_err(|_| Fault::Decode(ip))?);
    }
    let mut machine = Machine {
        program,
        code,
        memory,
        supply,
    };
    let size = invocations(program.workgroup_size).ok_or(Fault::Workgroup)?;
    let index_bits = size.max(64).next_power_of_two().trailing_zeros();
    // A batch holds one workgroup where the size fills batches, else as many
    // small ones as fit, else part of one.
    let per_batch = if size % LANES == 0 || size > LANES {
        1
    } else {
        LANES / size
    };
    let [gx, gy, gz] = supply.workgroups;
    let mut groups: Vec<[u32; 3]> = Vec::new();
    for z in 0..gz {
        for y in 0..gy {
            for x in 0..gx {
                groups.push([x, y, z]);
            }
        }
    }
    for chunk in groups.chunks(per_batch as usize) {
        // The batches of this chunk of workgroups, run together.
        let mut threads = Vec::new();
        let batches = if per_batch == 1 {
            size.div_ceil(LANES)
        } else {
            1
        };
        for batch in 0..batches {
            let mut msf = [false; N];
            let mut rf0 = [0u32; N];
            let mut rf2 = [0u32; N];
            for lane in 0..N {
                let (group, index) = if per_batch == 1 {
                    (0usize, batch * LANES + u32::try_from(lane).unwrap_or(0))
                } else {
                    let lane = u32::try_from(lane).unwrap_or(0);
                    ((lane / size) as usize, lane % size)
                };
                let Some(&[x, y, z]) = chunk.get(group) else {
                    continue;
                };
                if index >= size {
                    continue;
                }
                msf[lane] = true;
                rf0[lane] = x | (y << 16);
                let in_batch = u32::try_from(group).unwrap_or(0);
                rf2[lane] = z | (in_batch << 16) | (index << (32 - index_bits));
            }
            let mut thread = Thread::new(
                program.threads.registers(),
                msf,
                batch,
                program.single_segment,
            );
            for (r, values) in [(0usize, rf0), (2, rf2)] {
                if let (Some(slot), Some(set)) = (thread.rf.get_mut(r), thread.rf_set.get_mut(r)) {
                    *slot = values;
                    *set = true;
                }
            }
            threads.push(thread);
        }
        run_together(&mut machine, &mut threads)?;
    }
    Ok(())
}

/// Threads run in turn, each until its thread switch takes effect, a barrier
/// releasing once every live thread has reached it.
fn run_together(machine: &mut Machine<'_>, threads: &mut [Thread]) -> Result<(), Fault> {
    loop {
        let mut progressed = false;
        let mut all_done = true;
        for t in 0..threads.len() {
            let Some(thread) = threads.get_mut(t) else {
                continue;
            };
            if thread.done || thread.waiting {
                all_done &= thread.done;
                continue;
            }
            all_done = false;
            progressed = true;
            loop {
                machine.step(thread)?;
                if let Some(left) = thread.ended {
                    if left == 0 {
                        thread.done = true;
                        break;
                    }
                    thread.ended = Some(left - 1);
                }
                if let Some(left) = thread.switch {
                    if left == 0 {
                        thread.switch = None;
                        // A switch loses the accumulators, the flags and rtop.
                        thread.acc_set = [false; 6];
                        thread.flags_set = false;
                        thread.rtop = [0; N];
                        thread.rtop_set = false;
                        if core::mem::take(&mut thread.barrier_request) {
                            thread.waiting = true;
                        }
                        break;
                    }
                    thread.switch = Some(left - 1);
                }
            }
        }
        if all_done {
            return Ok(());
        }
        // A barrier releases once every thread not done waits at it.
        let live: Vec<usize> = (0..threads.len())
            .filter(|&t| threads.get(t).is_some_and(|th| !th.done))
            .collect();
        if !live.is_empty()
            && live
                .iter()
                .all(|&t| threads.get(t).is_some_and(|th| th.waiting))
        {
            for &t in &live {
                if let Some(th) = threads.get_mut(t) {
                    th.waiting = false;
                }
            }
            continue;
        }
        if !progressed {
            return Err(Fault::Deadlock);
        }
    }
}
