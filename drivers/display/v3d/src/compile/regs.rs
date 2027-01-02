//! Register allocation: linear scan over the program's own order.
//!
//! Blocks run in their order, but for a skip forward and a loop's branch
//! back, so a temporary's live points lie within its first and last
//! appearance, widened over each loop it is live into: an interval. An
//! interval a thread switch or a varying's load crosses lives in the register
//! file, the accumulators being lost across one; an SFU's result lives there
//! too, and `r5` holds only what `ldunif` loads and what `r5rep` spreads. What
//! crosses the lanes lives in accumulators alone, given them before the rest
//! are placed around it. Where the registers run out, what is loaded from the
//! uniform stream is read again nearer its uses; any other value is spilled,
//! at two threads, to the lane's scratch through the TMU.

use alloc::vec::Vec;

use tairix_inline::ArrayVec;

use super::mach::{Exit, Loc, MBlock, MInst, Op, Sig, Src, ROW};
use super::memory::{issue, regular};
use super::select::{Kept, Selected, TempInfo};
use super::{filled, flags, imm, push, Refusal};
use crate::program::{Record, Threads, Uniform, ENTRY_REGISTERS};
use crate::qpu::{AddOp, BranchCond, Magic, MulOp, Push, ACCUMULATORS};

/// An interval this short prefers an accumulator: it frees a register-file
/// register for the long ones.
const SHORT: u32 = 24;

/// The most rounds of spilling one allocation makes.
const MAX_ROUNDS: u32 = 4096;

/// Why registers were not allocated.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    /// Not enough registers: spilling is not allowed, or nothing in the way
    /// may be spilled.
    Exhausted,
    /// A refusal.
    Refused(Refusal),
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// A program allocated.
pub(super) struct Allocated {
    /// Its blocks, every temporary a register.
    pub blocks: Vec<MBlock>,
    /// Its scratch slots: its private variables', then its spills'.
    pub scratch_slots: u32,
    /// Whether any thread switch precedes the end.
    pub switches: bool,
    /// The state records its lookups read.
    pub records: Vec<Record>,
}

/// What the scan needs of a temporary.
#[derive(Copy, Clone, Debug)]
pub(super) struct Interval {
    pub(super) start: u32,
    pub(super) end: u32,
    /// Whether what the accumulators hold is lost strictly inside it.
    crosses: bool,
}

impl Interval {
    /// Whether an accumulator is best for it.
    const fn short(self) -> bool {
        self.end - self.start <= SHORT
    }
}

/// Where each of `temps` is first and last named in `blocks`.
pub(super) fn spans(
    blocks: &[MBlock],
    temps: &[TempInfo],
) -> Result<Vec<Option<Interval>>, Refusal> {
    intervals(blocks, &Shape::of(blocks)?, temps.len())
}

/// The positions in the program its temporaries' intervals are worked out of.
struct Shape {
    /// Every position losing what the accumulators hold: a thread switch's,
    /// or a varying's load's, which three of them interpolate.
    losses: Vec<u32>,
    /// Each loop's first and last positions.
    loops: Vec<(u32, u32)>,
    /// The first and last positions of each run `r5` holds a VPM row in.
    rows: Vec<(u32, u32)>,
}

/// Where a program's spill code may go.
struct Windows {
    /// The first and last positions of each run none enters: from the first
    /// TMU write after a collection to the last word it collects, from a VPM
    /// row's load to its store, from a write of flag A or rtop that spill code
    /// cannot make again to its last read, while a value lives in accumulators
    /// alone, and the program's last segment with the switch into it.
    runs: Vec<(u32, u32)>,
    /// What its thread switches would lose.
    lost: SwitchLost,
}

/// The TMU's window as the program is walked: where it opened, and the last
/// word it has collected.
#[derive(Default)]
struct Window {
    open: Option<u32>,
    end: Option<u32>,
}

impl Window {
    /// The window, over once anything it holds is collected.
    fn collected(&mut self) -> Option<(u32, u32)> {
        let end = self.end.take()?;
        Some((self.open.take()?, end))
    }
}

fn is_tmu_write(inst: &MInst) -> bool {
    matches!(inst.dst, Some(Loc::Magic(m)) if m.reaches_tmu()) || matches!(inst.sig, Sig::WrTmuc(_))
}

fn ends_window(inst: &MInst) -> bool {
    inst.sig == Sig::LdTmu || inst.op == Op::Add(AddOp::TmuWt)
}

/// `runs` in order, each taking in those that reach into it.
fn merged(mut runs: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    runs.sort_unstable();
    runs.dedup_by(|next, run| {
        let within = next.0 <= run.1;
        if within {
            run.1 = run.1.max(next.1);
        }
        within
    });
    runs
}

/// The first and last positions each of `temps` that lives in accumulators
/// alone is named at in `blocks`.
fn brief(blocks: &[MBlock], temps: &[TempInfo]) -> Result<Vec<(u32, u32)>, Refusal> {
    if !temps.iter().any(|temp| temp.kept.briefly()) {
        return Ok(Vec::new());
    }
    let mut spans: Vec<Option<(u32, u32)>> = filled(temps.len(), None)?;
    let insts = blocks.iter().flat_map(|block| &block.insts);
    for (pos, inst) in (0u32..).zip(insts) {
        for t in inst.reads().chain(inst.dst).filter_map(Loc::temp) {
            if temps
                .get(t as usize)
                .is_some_and(|temp| temp.kept.briefly())
            {
                let span = spans.get_mut(t as usize).ok_or(Refusal::Malformed)?;
                *span = Some(span.map_or((pos, pos), |(first, _)| (first, pos)));
            }
        }
    }
    let mut runs = Vec::new();
    for run in spans.into_iter().flatten() {
        push(&mut runs, run)?;
    }
    Ok(runs)
}

impl Shape {
    fn of(blocks: &[MBlock]) -> Result<Self, Refusal> {
        let mut starts = Vec::new();
        let mut losses = Vec::new();
        let mut rows = Vec::new();
        let mut pos = 0u32;
        for block in blocks {
            push(&mut starts, pos)?;
            let mut row = None;
            for inst in &block.insts {
                if inst.switches() || matches!(inst.sig, Sig::Vary(_)) {
                    push(&mut losses, pos)?;
                }
                if inst.dst == Some(ROW) {
                    row = Some(pos);
                }
                if inst.reads().any(|loc| loc == ROW) {
                    push(&mut rows, (row.take().ok_or(Refusal::Malformed)?, pos))?;
                }
                pos = pos.checked_add(1).ok_or(Refusal::Budget)?;
            }
            if row.is_some() {
                return Err(Refusal::Malformed);
            }
        }
        push(&mut starts, pos)?;
        let mut loops = Vec::new();
        for (at, block) in blocks.iter().enumerate() {
            if let Some(Exit::Branch {
                target, otherwise, ..
            }) = block.exit
            {
                for t in [Some(target), otherwise].into_iter().flatten() {
                    if t as usize <= at {
                        let first = *starts.get(t as usize).ok_or(Refusal::Malformed)?;
                        let end = *starts.get(at + 1).ok_or(Refusal::Malformed)?;
                        push(&mut loops, (first, end.saturating_sub(1).max(first)))?;
                    }
                }
            }
        }
        loops.sort_unstable_by_key(|&(_, last)| last);
        Ok(Self {
            losses,
            loops,
            rows,
        })
    }
}

impl Windows {
    /// Those of `blocks`, over `temps`, `r5` holding a VPM row in each of `rows`.
    fn of(blocks: &[MBlock], temps: &[TempInfo], rows: &[(u32, u32)]) -> Result<Self, Refusal> {
        let lost = SwitchLost::of(blocks, temps)?;
        let mut windows = Vec::new();
        let mut rows = rows.iter().peekable();
        let mut pos = 0u32;
        let mut tmu = Window::default();
        for block in blocks {
            let first = pos;
            let mut last_segment = None;
            for inst in &block.insts {
                if inst.sig == Sig::LastThrsw {
                    last_segment = Some(pos);
                }
                if is_tmu_write(inst) {
                    if let Some(window) = tmu.collected() {
                        push(&mut windows, window)?;
                    }
                    tmu.open.get_or_insert(pos);
                }
                if ends_window(inst) && tmu.open.is_some() {
                    tmu.end = Some(pos);
                }
                if let Some(&row) = rows.next_if(|&&(_, stored)| stored == pos) {
                    if let Some(window) = tmu.collected() {
                        push(&mut windows, window)?;
                    }
                    push(&mut windows, row)?;
                }
                pos += 1;
            }
            // Selection collects every block's accesses before it ends, so no
            // window is left open across a block's edge.
            if let Some(window) = tmu.collected() {
                push(&mut windows, window)?;
            }
            if tmu.open.is_some() {
                return Err(Refusal::Malformed);
            }
            if let Some(switch) = last_segment {
                push(&mut windows, (switch, pos - 1))?;
            }
            let held = lost.before.get(first as usize..pos as usize);
            let mut at = first;
            for run in held.unwrap_or(&[]).chunk_by(|a, b| a == b) {
                let next = at + u32::try_from(run.len()).map_err(|_| Refusal::Budget)?;
                if run.first() == Some(&Lost::Held) {
                    push(&mut windows, (at.saturating_sub(1).max(first), next - 1))?;
                }
                at = next;
            }
        }
        for run in brief(blocks, temps)? {
            push(&mut windows, run)?;
        }
        Ok(Self {
            runs: merged(windows),
            lost,
        })
    }

    /// The window holding `pos`, if any.
    fn window(&self, pos: u32) -> Option<(u32, u32)> {
        let at = self.runs.partition_point(|&(start, _)| start <= pos);
        let (start, end) = *self.runs.get(at.checked_sub(1)?)?;
        (pos <= end && pos >= start).then_some((start, end))
    }

    /// The instruction a spilled value's fill for a read at `pos` goes just
    /// before: the window holding `pos`, where one opened before it, else
    /// `pos` itself.
    fn fill_before(&self, pos: u32) -> u32 {
        match self.window(pos) {
            Some((start, _)) if start < pos => start,
            _ => pos,
        }
    }

    /// The instruction a spilled value's store for a definition at `pos`
    /// goes just after: the end of the window holding `pos`, else `pos`.
    fn store_after(&self, pos: u32) -> u32 {
        self.window(pos).map_or(pos, |(_, end)| end)
    }
}

/// Every temporary's interval.
fn intervals(
    blocks: &[MBlock],
    shape: &Shape,
    temps: usize,
) -> Result<Vec<Option<Interval>>, Refusal> {
    let mut spans: Vec<Option<(u32, u32)>> = filled(temps, None)?;
    let mut pos = 0u32;
    for block in blocks {
        for inst in &block.insts {
            let mut seen = |t: u32| {
                if let Some(slot) = spans.get_mut(t as usize) {
                    *slot = Some(match *slot {
                        None => (pos, pos),
                        Some((s, e)) => (s.min(pos), e.max(pos)),
                    });
                }
            };
            for loc in inst.reads() {
                if let Some(t) = loc.temp() {
                    seen(t);
                }
            }
            if let Some(t) = inst.dst.and_then(Loc::temp) {
                seen(t);
            }
            pos += 1;
        }
    }
    // Live into a loop, a value is alive round its branch back: its end
    // widened to the furthest last of the loops first within it, again over
    // any those reach.
    let mut by_first: Vec<(u32, u32)> = Vec::new();
    for &lp in &shape.loops {
        push(&mut by_first, lp)?;
    }
    by_first.sort_unstable();
    let mut lasts = Vec::new();
    for &(_, last) in &by_first {
        push(&mut lasts, last)?;
    }
    let furthest_last = RangeMax::of(lasts)?;
    let mut out = filled(temps, None)?;
    for (t, span) in spans.into_iter().enumerate() {
        let Some((start, mut end)) = span else {
            continue;
        };
        let lo = by_first.partition_point(|&(first, _)| first <= start);
        let mut round = false;
        loop {
            let hi = by_first.partition_point(|&(first, _)| first <= end);
            match furthest_last.max(lo, hi) {
                Some(last) if last > end || (last == end && !round) => (end, round) = (last, true),
                _ => break,
            }
        }
        // Held round a branch back it outlasts the loop's last instruction, whose result
        // may not take its register.
        end += u32::from(round);
        let crosses = {
            let at = shape.losses.partition_point(|&s| s <= start);
            shape.losses.get(at).is_some_and(|&s| s < end)
        };
        *out.get_mut(t).ok_or(Refusal::Malformed)? = Some(Interval {
            start,
            end,
            crosses,
        });
    }
    Ok(out)
}

/// The maximum over any run of a list, each answered in two looks: the
/// maxima of every power-of-two run, by where it starts.
struct RangeMax {
    levels: Vec<Vec<u32>>,
}

impl RangeMax {
    /// Level `k` holds the maximum of each run of `2^k` values, by where it
    /// starts: `values.len() - 2^k + 1` of them.
    fn of(values: Vec<u32>) -> Result<Self, Refusal> {
        let len = values.len();
        let mut levels: Vec<Vec<u32>> = Vec::new();
        push(&mut levels, values)?;
        let mut width = 1usize;
        while width * 2 <= len {
            let below = levels.last().ok_or(Refusal::Malformed)?;
            let mut level = Vec::new();
            level
                .try_reserve(len - width * 2 + 1)
                .map_err(|_| Refusal::OutOfMemory)?;
            for at in 0..=len - width * 2 {
                let a = below.get(at).copied().ok_or(Refusal::Malformed)?;
                let b = below.get(at + width).copied().ok_or(Refusal::Malformed)?;
                level.push(a.max(b));
            }
            push(&mut levels, level)?;
            width *= 2;
        }
        Ok(Self { levels })
    }

    /// The maximum of the values from `lo` to before `hi`, none for none.
    fn max(&self, lo: usize, hi: usize) -> Option<u32> {
        let span = hi.checked_sub(lo).filter(|&n| n > 0)?;
        let k = span.ilog2();
        let level = self.levels.get(k as usize)?;
        let a = *level.get(lo)?;
        let b = *level.get(hi - (1usize << k))?;
        Some(a.max(b))
    }
}

/// A run of positions an accumulator is spoken for in: one `r5` holds a row of
/// the VPM in, or one a temporary is live in.
struct Spoken {
    run: (u32, u32),
    held: Option<(u32, Kept)>,
}

/// The accumulators spoken for before the scan: `r5` where it holds a row of
/// the VPM, and each a temporary living in accumulators alone is given.
struct Reserved {
    /// Each accumulator's runs, in order and apart.
    runs: [Vec<(u32, u32)>; ACCUMULATORS],
    given: Vec<(u32, Loc)>,
}

impl Reserved {
    /// What `temps`, live as `intervals` say, and `rows` take. Selection holds
    /// no more at once than there are, none across what loses them.
    fn of(
        rows: &[(u32, u32)],
        intervals: &[Option<Interval>],
        temps: &[TempInfo],
    ) -> Result<Self, Refusal> {
        let mut order: Vec<Spoken> = Vec::new();
        for &run in rows {
            push(&mut order, Spoken { run, held: None })?;
        }
        for (t, (interval, temp)) in (0u32..).zip(intervals.iter().zip(temps)) {
            if let Some(interval) = interval.filter(|_| temp.kept.briefly()) {
                if interval.crosses {
                    return Err(Refusal::Malformed);
                }
                let run = (interval.start, interval.end);
                let held = Some((t, temp.kept));
                push(&mut order, Spoken { run, held })?;
            }
        }
        order.sort_unstable_by_key(|spoken| spoken.run.0);
        let mut runs: [Vec<(u32, u32)>; ACCUMULATORS] = [const { Vec::new() }; ACCUMULATORS];
        let mut given = Vec::new();
        for Spoken { run, held } in order {
            let across = held.is_some_and(|(_, kept)| kept == Kept::Rotated);
            let of = if across { 0..5 } else { 5..ACCUMULATORS };
            let free = |runs: &Vec<(u32, u32)>| runs.last().is_none_or(|&(_, last)| last <= run.0);
            let (k, taken) = runs
                .iter_mut()
                .enumerate()
                .skip(of.start)
                .take(of.len())
                .find(|(_, runs)| free(runs))
                .ok_or(Refusal::Malformed)?;
            push(taken, run)?;
            if let Some((t, _)) = held {
                let k = u8::try_from(k).map_err(|_| Refusal::Malformed)?;
                push(&mut given, (t, Loc::Acc(k)))?;
            }
        }
        Ok(Self { runs, given })
    }

    /// The accumulators, a bit each, spoken for at any point inside `interval`.
    fn during(&self, interval: Interval) -> u8 {
        let mut taken = 0;
        for (k, runs) in self.runs.iter().enumerate() {
            let at = runs.partition_point(|&(_, last)| last <= interval.start);
            if runs.get(at).is_some_and(|&(first, _)| first < interval.end) {
                taken |= 1 << k;
            }
        }
        taken
    }
}

/// A temporary's register each, or the values to spill where the registers
/// ran out.
enum Scan {
    Assigned(Vec<Option<Loc>>),
    Spill(Vec<u32>),
}

/// [`Needs::acc`]'s bit for `r5`, past those any value may be given.
const R5: u8 = 1 << 5;

/// What a temporary's register may be, and would best be.
#[derive(Copy, Clone)]
struct Needs {
    /// The accumulators it may be, a bit each.
    acc: u8,
    /// Whether it is live so briefly that an accumulator is best.
    short: bool,
    /// Whether one of the registers a thread's successor is started with is
    /// worst.
    late: bool,
    /// The register of what it is first a copy of, best of all where that is
    /// over: the copy is then nothing.
    copied: Option<Loc>,
}

/// The registers' occupants, each by its interval's end.
struct Busy {
    rf: Vec<Option<(u32, u32)>>,
    /// Where each register of the file was last let go of.
    since: Vec<u32>,
    acc: [Option<(u32, u32)>; ACCUMULATORS],
    /// Where the next search of the register file starts, and of the
    /// accumulators: round each, so a register is not reused at once and what
    /// is scheduled around it has room to move.
    next_rf: usize,
    next_acc: usize,
}

impl Busy {
    /// The register of what `t`, live until `end`, is first a copy of, where it may be
    /// that and nothing holds it any more.
    fn joined(&mut self, t: u32, end: u32, needs: Needs) -> Option<Loc> {
        let loc = needs.copied?;
        let slot = match loc {
            Loc::Acc(k) if needs.acc & 1 << k != 0 => self.acc.get_mut(usize::from(k)),
            Loc::Rf(at) if !needs.late || at >= ENTRY_REGISTERS => self.rf.get_mut(usize::from(at)),
            _ => None,
        };
        *slot.filter(|slot| slot.is_none())? = Some((end, t));
        Some(loc)
    }

    /// A register for `t`, live until `end`: a short one or a uniform's an
    /// accumulator where one is free, `r5` only a uniform's, else the
    /// register file, else an accumulator.
    fn place(&mut self, t: u32, end: u32, needs: Needs) -> Option<Loc> {
        let held = Some((end, t));
        if needs.short || needs.acc & R5 != 0 {
            if let Some(loc) = self.accumulator(held, needs.acc) {
                return Some(loc);
            }
        }
        let count = self.rf.len();
        let entry = usize::from(ENTRY_REGISTERS);
        let round = (0..count).map(|probe| (self.next_rf + probe) % count);
        let apart = round.clone().filter(|&at| needs.late && at >= entry);
        let free = |at: &usize| self.rf.get(*at).is_some_and(Option::is_none);
        if let Some(at) = apart.chain(round).find(free) {
            *self.rf.get_mut(at)? = held;
            self.next_rf = at + 1;
            return u8::try_from(at).ok().map(Loc::Rf);
        }
        self.accumulator(held, needs.acc)
    }

    /// An accumulator given to `t`, live until `end`, in place of what there reaches
    /// furthest, where that reaches past it and a register of the file has been free for as
    /// long as it has been held: what is moved there, and where. The more values live and
    /// die in the accumulators the more of an instruction's operands cost it no read of the
    /// file, which it may make two of.
    fn traded(
        &mut self,
        (t, end): (u32, u32),
        needs: Needs,
        held: impl Fn(u32) -> (u32, bool),
    ) -> Option<(Loc, (u32, Loc))> {
        let (k, (last, moved)) = self
            .acc
            .iter()
            .enumerate()
            .filter(|(k, _)| needs.acc & 1 << k != 0)
            .filter_map(|(k, slot)| Some((k, (*slot)?)))
            .max_by_key(|&(_, held)| held)?;
        if last <= end {
            return None;
        }
        let (start, late) = held(moved);
        let entry = usize::from(ENTRY_REGISTERS);
        let at = (0..self.rf.len()).find(|&at| {
            self.rf.get(at) == Some(&None)
                && self.since.get(at).is_some_and(|&since| since <= start)
                && (!late || at >= entry)
        })?;
        *self.rf.get_mut(at)? = Some((last, moved));
        *self.acc.get_mut(k)? = Some((end, t));
        let (k, at) = (u8::try_from(k).ok()?, u8::try_from(at).ok()?);
        Some((Loc::Acc(k), (moved, Loc::Rf(at))))
    }

    /// Whether an accumulator of those `may` holds a bit of is free.
    fn room(&self, may: u8) -> bool {
        let mut accs = self.acc.iter().enumerate();
        accs.any(|(k, slot)| may & 1 << k != 0 && slot.is_none())
    }

    /// Whatever is over by `now` let go of.
    fn expire(&mut self, now: u32) {
        let over = |slot: &Option<(u32, u32)>| slot.map(|(end, _)| end).filter(|&end| end <= now);
        for (slot, since) in self.rf.iter_mut().zip(&mut self.since) {
            if let Some(end) = over(slot) {
                (*slot, *since) = (None, end);
            }
        }
        for slot in &mut self.acc {
            if over(slot).is_some() {
                *slot = None;
            }
        }
    }

    /// An accumulator of those `may` holds a bit of given to `held`: `r5`
    /// before any other, which only a uniform's may be.
    fn accumulator(&mut self, held: Option<(u32, u32)>, may: u8) -> Option<Loc> {
        const ANY: usize = ACCUMULATORS - 1;
        let round = (0..ANY).map(|probe| (self.next_acc + probe) % ANY);
        let free = |k: &usize| may & 1 << k != 0 && self.acc[*k].is_none();
        let k = core::iter::once(ANY).chain(round).find(free)?;
        self.acc[k] = held;
        if k != ANY {
            self.next_acc = k + 1;
        }
        u8::try_from(k).ok().map(Loc::Acc)
    }

    /// The occupants a temporary of these needs could be given the place of.
    fn rivals(&self, needs: Needs) -> impl Iterator<Item = (u32, u32)> + '_ {
        let accs = self.acc.iter().enumerate();
        let accs = accs.filter(move |(k, _)| needs.acc & 1 << k != 0);
        self.rf
            .iter()
            .chain(accs.map(|(_, slot)| slot))
            .flatten()
            .copied()
    }

    fn release(&mut self, holder: u32) {
        for slot in self.rf.iter_mut().chain(self.acc.iter_mut()) {
            if slot.is_some_and(|(_, h)| h == holder) {
                *slot = None;
            }
        }
    }
}

/// Whether a temporary is spilled where the registers run out.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Spilled {
    /// Never.
    Never,
    /// Once nothing else may be: its spill code goes round a write of flag A or
    /// rtop and what reads that, so it is held over both all the same.
    Last,
    /// Before those, the one reaching furthest first.
    Stored,
    /// Before any value is stored: what it holds is read again from the stream.
    ReadAgain,
}

/// The accumulators `temp`, held over `interval`, may live in beside those `reserved`.
fn accumulators(temp: &TempInfo, interval: Interval, reserved: &Reserved) -> u8 {
    if interval.crosses || temp.kept == Kept::File {
        return 0;
    }
    let any = if temp.remat.is_some() {
        R5 | (R5 - 1)
    } else {
        R5 - 1
    };
    any & !reserved.during(interval)
}

/// The registers' assignment by linear scan around those `fixed` and those
/// `reserved`, `copied` naming what each temporary first written by a copy
/// copies.
fn scan(
    intervals: &[Option<Interval>],
    info: &[TempInfo],
    (fixed, reserved): (&[(u32, u8)], &Reserved),
    copied: &[Option<u32>],
    threads: Threads,
    spilled_when: &dyn Fn(u32) -> Spilled,
) -> Result<Scan, Failure> {
    let mut order: Vec<u32> = Vec::new();
    for (t, interval) in intervals.iter().enumerate() {
        if interval.is_some() {
            push(&mut order, u32::try_from(t).map_err(|_| Refusal::Budget)?)?;
        }
    }
    let start_of = |t: u32| {
        intervals
            .get(t as usize)
            .copied()
            .flatten()
            .map_or(0, |i| i.start)
    };
    order.sort_unstable_by_key(|&t| start_of(t));
    let mut assigned: Vec<Option<Loc>> = filled(intervals.len(), None)?;
    let mut busy = Busy {
        rf: filled(usize::from(threads.registers()), None)?,
        since: filled(usize::from(threads.registers()), 0)?,
        acc: [None; ACCUMULATORS],
        next_rf: 0,
        next_acc: 0,
    };
    for &(t, rf) in fixed {
        if let (Some(slot), Some(interval)) = (
            busy.rf.get_mut(usize::from(rf)),
            intervals.get(t as usize).copied().flatten(),
        ) {
            *slot = Some((interval.end, t));
        }
        if let Some(slot) = assigned.get_mut(t as usize) {
            *slot = Some(Loc::Rf(rf));
        }
    }
    for &(t, loc) in &reserved.given {
        *assigned.get_mut(t as usize).ok_or(Refusal::Malformed)? = Some(loc);
    }
    let mut spilled = Vec::new();
    for &t in &order {
        if assigned.get(t as usize).copied().flatten().is_some() {
            continue;
        }
        let Some(interval) = intervals.get(t as usize).copied().flatten() else {
            continue;
        };
        // An instruction reads its operands before it writes, so what it reads
        // last leaves its register to what it writes.
        busy.expire(interval.start);
        let temp = info.get(t as usize).copied().unwrap_or_default();
        let copied = copied.get(t as usize).copied().flatten();
        let needs = Needs {
            acc: accumulators(&temp, interval, reserved),
            short: interval.short(),
            late: temp.late,
            copied: copied.and_then(|s| assigned.get(s as usize).copied().flatten()),
        };
        if let Some(loc) = busy.joined(t, interval.end, needs) {
            *assigned.get_mut(t as usize).ok_or(Refusal::Malformed)? = Some(loc);
            continue;
        }
        if needs.short && needs.acc != 0 && !busy.room(needs.acc) {
            let held = |t: u32| {
                let late = info.get(t as usize).is_some_and(|temp| temp.late);
                (start_of(t), late)
            };
            if let Some((loc, (moved, to))) = busy.traded((t, interval.end), needs, held) {
                *assigned.get_mut(moved as usize).ok_or(Refusal::Malformed)? = Some(to);
                *assigned.get_mut(t as usize).ok_or(Refusal::Malformed)? = Some(loc);
                continue;
            }
        }
        let mut place = busy.place(t, interval.end, needs);
        // Where the registers run out, the furthest-reaching value whose
        // place this one could take is spilled, this one among them, and the
        // scan goes on: every value a round spills is found in one pass.
        while place.is_none() {
            let rivals = busy.rivals(needs);
            let victim = furthest(
                rivals.chain(core::iter::once((interval.end, t))),
                fixed,
                spilled_when,
            )
            .ok_or(Failure::Exhausted)?;
            push(&mut spilled, victim)?;
            if victim == t {
                break;
            }
            busy.release(victim);
            place = busy.place(t, interval.end, needs);
        }
        if let (Some(loc), Some(slot)) = (place, assigned.get_mut(t as usize)) {
            *slot = Some(loc);
        }
    }
    if spilled.is_empty() {
        Ok(Scan::Assigned(assigned))
    } else {
        Ok(Scan::Spill(spilled))
    }
}

/// What each of `temps` temporaries copies as it is first written, where a
/// copy of another first writes it.
fn copied(blocks: &[MBlock], temps: usize) -> Result<Vec<Option<u32>>, Refusal> {
    let mut written = filled(temps, false)?;
    let mut copied = filled(temps, None)?;
    for inst in blocks.iter().flat_map(|block| &block.insts) {
        let Some(t) = inst.dst.and_then(Loc::temp) else {
            continue;
        };
        let first = written.get_mut(t as usize).ok_or(Refusal::Malformed)?;
        if !core::mem::replace(first, true) && inst.copies() {
            let source = match inst.a {
                Some(Src::Loc(loc)) => loc.temp(),
                _ => None,
            };
            *copied.get_mut(t as usize).ok_or(Refusal::Malformed)? = source;
        }
    }
    Ok(copied)
}

/// Of `live` intervals, by their ends and temporaries, the one spilled: of
/// those spilled soonest, the one reaching furthest.
fn furthest(
    live: impl Iterator<Item = (u32, u32)>,
    fixed: &[(u32, u8)],
    spilled_when: &dyn Fn(u32) -> Spilled,
) -> Option<u32> {
    let mut victim = None;
    let mut most = (Spilled::Last, 0);
    for (end, holder) in live {
        let rank = (spilled_when(holder), end);
        if rank >= most && !fixed.iter().any(|&(f, _)| f == holder) {
            most = rank;
            victim = Some(holder);
        }
    }
    victim
}

/// Every temporary in `blocks`, of `temps`, replaced by its register, `r5`
/// written through `r5rep`, and each move of a register onto itself dropped.
fn rewrite(
    blocks: &mut [MBlock],
    temps: &[TempInfo],
    assigned: &[Option<Loc>],
) -> Result<(), Refusal> {
    let replicated = |loc: Loc| {
        let kept = loc.temp().and_then(|t| temps.get(t as usize));
        kept.is_some_and(|temp| temp.kept == Kept::Replicated)
    };
    let place = |loc: Loc| -> Result<Loc, Refusal> {
        match loc {
            Loc::Temp(t) => assigned
                .get(t as usize)
                .copied()
                .flatten()
                .ok_or(Refusal::Malformed),
            other => Ok(other),
        }
    };
    for block in blocks {
        let mut kept = Vec::new();
        for mut inst in core::mem::take(&mut block.insts) {
            for src in [&mut inst.a, &mut inst.b].into_iter().flatten() {
                if let Src::Loc(loc) = src {
                    *loc = place(*loc)?;
                }
            }
            if let Some(dst) = inst.dst {
                inst.dst = Some(if replicated(dst) {
                    Loc::Magic(Magic::R5rep)
                } else {
                    place(dst)?
                });
            }
            let trivial = inst.op == Op::Mul(MulOp::Mov)
                && !inst.rotates()
                && !inst.writes_flags()
                && inst.a.is_some_and(|a| Some(a) == inst.dst.map(Src::Loc));
            if !trivial {
                push(&mut kept, inst)?;
            }
        }
        block.insts = kept;
    }
    Ok(())
}

/// The payload's copies, which keep its registers: each the temporary of one,
/// and the register it copies.
fn payload(blocks: &[MBlock]) -> Result<Vec<(u32, u8)>, Refusal> {
    let mut fixed = Vec::new();
    for inst in blocks.first().into_iter().flat_map(|first| &first.insts) {
        if let (Op::Mul(MulOp::Mov), Some(Loc::Temp(t)), Some(Src::Loc(Loc::Rf(rf)))) =
            (inst.op, inst.dst, inst.a)
        {
            push(&mut fixed, (t, rf))?;
        }
    }
    Ok(fixed)
}

/// The program's temporaries all given registers of a thread's: where those run
/// out, what was loaded from the uniform stream read again nearer its uses, and
/// any other value stored to scratch where it may `spill`.
pub(super) fn allocate(
    selected: Selected,
    threads: Threads,
    spill: bool,
) -> Result<Allocated, Failure> {
    let Selected {
        mut blocks,
        mut temps,
        mut scratch_slots,
        scratch: mut spill_base,
        mut switches,
        exec,
        records,
        quads,
        access_writes: _,
    } = selected;
    // Spill code reads it wherever flag A holds each lane's activity.
    if let Some(info) = exec.and_then(|exec| temps.get_mut(exec as usize)) {
        info.no_spill = true;
    }
    let fixed = payload(&blocks)?;
    for _ in 0..MAX_ROUNDS {
        let shape = Shape::of(&blocks)?;
        let intervals = intervals(&blocks, &shape, temps.len())?;
        let reserved = Reserved::of(&shape.rows, &intervals, &temps)?;
        // Where nothing may be stored, no temporary is one that is.
        let windows = spill.then(|| Windows::of(&blocks, &temps, &shape.rows));
        let windows = windows.transpose()?;
        let spillable = match &windows {
            Some(windows) => spillable(&blocks, windows, temps.len())?,
            None => Vec::new(),
        };
        // A uniform is read again by an ldunif alone, which neither waits
        // on the TMU nor switches threads.
        let spilled_when = |t: u32| {
            let info = temps.get(t as usize).copied().unwrap_or_default();
            if info.no_spill {
                Spilled::Never
            } else if info.remat.is_some() {
                Spilled::ReadAgain
            } else {
                spillable.get(t as usize).copied().unwrap_or(Spilled::Never)
            }
        };
        let copied = copied(&blocks, temps.len())?;
        let taken = (fixed.as_slice(), &reserved);
        match scan(&intervals, &temps, taken, &copied, threads, &spilled_when)? {
            Scan::Assigned(assigned) => {
                rewrite(&mut blocks, &temps, &assigned)?;
                return Ok(Allocated {
                    blocks,
                    scratch_slots,
                    switches,
                    records,
                });
            }
            Scan::Spill(victims) => {
                let remat = |v: &u32| temps.get(*v as usize).is_some_and(|i| i.remat.is_some());
                let (read_again, stored): (Vec<u32>, Vec<u32>) =
                    victims.iter().copied().partition(remat);
                let mut moved = false;
                if !read_again.is_empty() {
                    reload(&mut blocks, &mut temps, &read_again)?;
                    moved = true;
                }
                if !stored.is_empty() {
                    let base = if let Some(base) = spill_base {
                        base
                    } else {
                        let base = new_temp(&mut temps, TempInfo::default())?;
                        place_scratch_base(&mut blocks, &mut temps, base)?;
                        spill_base = Some(base);
                        moved = true;
                        base
                    };
                    // Code placed before an instruction moved it.
                    let windows = if moved {
                        Windows::of(&blocks, &temps, &Shape::of(&blocks)?.rows)?
                    } else {
                        windows.ok_or(Refusal::Malformed)?
                    };
                    let scratch = Scratch {
                        base,
                        config: regular(quads),
                    };
                    spill_to(
                        &mut blocks,
                        &mut temps,
                        &windows,
                        &stored,
                        (scratch, scratch_slots),
                    )?;
                    let slots = u32::try_from(stored.len()).map_err(|_| Refusal::Budget)?;
                    scratch_slots = scratch_slots.checked_add(slots).ok_or(Refusal::Budget)?;
                    switches = true;
                }
            }
        }
    }
    Err(Failure::Refused(Refusal::Budget))
}

/// A temporary spilling makes, kept as `needs` says and never itself spilled.
fn new_temp(temps: &mut Vec<TempInfo>, needs: TempInfo) -> Result<u32, Refusal> {
    let at = u32::try_from(temps.len()).map_err(|_| Refusal::Budget)?;
    push(
        temps,
        TempInfo {
            no_spill: true,
            ..needs
        },
    )?;
    Ok(at)
}

/// What `t` needs where one read of it is made of another temporary.
fn as_read(temps: &[TempInfo], t: u32) -> Result<TempInfo, Refusal> {
    let read = temps.get(t as usize).ok_or(Refusal::Malformed)?;
    Ok(TempInfo {
        late: read.late,
        ..TempInfo::default()
    })
}

/// `uniform` read from the stream at the end of `code`, into a temporary kept
/// as `needs` says.
fn load_uniform(
    temps: &mut Vec<TempInfo>,
    code: &mut Vec<MInst>,
    uniform: Uniform,
    needs: TempInfo,
) -> Result<u32, Refusal> {
    let remat = Some(uniform);
    let t = new_temp(temps, TempInfo { remat, ..needs })?;
    let load = MInst::signal(Sig::LdUnif(uniform), Some(Loc::Temp(t)));
    push(code, load)?;
    Ok(t)
}

/// What a thread switch would lose that is read later.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Lost {
    /// Nothing.
    Nothing,
    /// Flag A, which spill code makes again: what left it so, of [`SwitchLost::made`].
    Made(u32),
    /// A value of flag A or rtop that spill code cannot make again.
    Held,
}

/// What a thread switch would lose: before each instruction, by its place in
/// the program, and at each block's end.
struct SwitchLost {
    before: Vec<Lost>,
    at_end: Vec<Lost>,
    made: Vec<Made>,
}

impl SwitchLost {
    fn of(blocks: &[MBlock], temps: &[TempInfo]) -> Result<Self, Refusal> {
        let Flag {
            before: holds,
            at_end: ends_holding,
            made,
            ..
        } = Flag::of(blocks, temps)?;
        let entered = read_on_entry(blocks)?;
        let lost = |flag: bool, rtop: bool, holds: Option<u32>| match holds {
            _ if rtop => Lost::Held,
            _ if !flag => Lost::Nothing,
            Some(made) => Lost::Made(made),
            None => Lost::Held,
        };
        let mut before = filled(holds.len(), Lost::Nothing)?;
        let mut at_end = filled(blocks.len(), Lost::Nothing)?;
        let mut end = holds.len();
        for (k, block) in blocks.iter().enumerate().rev() {
            let (mut flag, mut rtop) = read_at_end(block, k, &entered);
            let held = ends_holding.get(k).copied().flatten();
            *at_end.get_mut(k).ok_or(Refusal::Malformed)? = lost(flag, rtop, held);
            let start = end
                .checked_sub(block.insts.len())
                .ok_or(Refusal::Malformed)?;
            for (at, inst) in (start..end).zip(&block.insts).rev() {
                // A push writes flag A whole; an update combines with it.
                flag = inst.reads_flags() || (flag && inst.push == Push::None);
                rtop = inst.reads_rtop() || (rtop && !inst.sets_rtop());
                let held = holds.get(at).copied().flatten();
                *before.get_mut(at).ok_or(Refusal::Malformed)? = lost(flag, rtop, held);
            }
            end = start;
        }
        Ok(Self {
            before,
            at_end,
            made,
        })
    }

    /// What a thread switch just before the instruction at `pos` would lose:
    /// at the end of block `k`, which ends at `end`, where `pos` reaches it.
    fn at(&self, pos: u32, end: u32, k: usize) -> Lost {
        let found = if pos < end {
            self.before.get(pos as usize)
        } else {
            self.at_end.get(k)
        };
        found.copied().unwrap_or(Lost::Held)
    }

    /// What makes flag A again after spill code just before `pos`, the last of it first.
    fn again(&self, pos: u32, end: u32, k: usize) -> impl Iterator<Item = MInst> + '_ {
        let made = match self.at(pos, end, k) {
            Lost::Made(made) => Some(made),
            Lost::Nothing | Lost::Held => None,
        };
        chain(&self.made, made).copied()
    }
}

/// An instruction that left flag A as it is by what nothing has written since, and the one
/// before it whose answer it changed, where it did.
#[derive(Copy, Clone)]
struct Made {
    by: MInst,
    over: Option<u32>,
}

/// What of `made` left the flag as `last` did, that first.
fn chain(made: &[Made], last: Option<u32>) -> impl Iterator<Item = &MInst> {
    let of = |at: Option<u32>| at.and_then(|at| made.get(at as usize));
    core::iter::successors(of(last), move |made| of(made.over)).map(|made| &made.by)
}

/// Flag A followed through a program: what left it as it is before each instruction and at
/// each block's end, wherever that may be made again there. A block is entered holding it
/// only where every way in does; and a loop is come to before it goes round, so what it is
/// entered holding was made of what went before it.
struct Flag<'a> {
    temps: &'a [TempInfo],
    made: Vec<Made>,
    /// Which of those each instruction is.
    which: Vec<Option<u32>>,
    before: Vec<Option<u32>>,
    at_end: Vec<Option<u32>>,
}

impl<'a> Flag<'a> {
    fn of(blocks: &[MBlock], temps: &'a [TempInfo]) -> Result<Self, Refusal> {
        let total = blocks.iter().map(|block| block.insts.len()).sum();
        let mut flag = Self {
            temps,
            made: Vec::new(),
            which: filled(total, None)?,
            before: filled(total, None)?,
            at_end: filled(blocks.len(), None)?,
        };
        // A block no way in has been seen to reach is left out of the meet.
        let mut entry: Vec<Option<Option<u32>>> = filled(blocks.len(), None)?;
        if let Some(entry) = entry.first_mut() {
            *entry = Some(None);
        }
        let mut changed = true;
        while changed {
            changed = false;
            let mut end = 0usize;
            for (k, block) in blocks.iter().enumerate() {
                let start = end;
                end += block.insts.len();
                let Some(mut held) = entry.get(k).copied().flatten() else {
                    continue;
                };
                for (at, inst) in (start..).zip(&block.insts) {
                    *flag.before.get_mut(at).ok_or(Refusal::Malformed)? = held;
                    held = flag.past(at, inst, held)?;
                }
                *flag.at_end.get_mut(k).ok_or(Refusal::Malformed)? = held;
                for next in block.successors(k) {
                    let Some(slot) = entry.get_mut(next) else {
                        continue;
                    };
                    let met = slot.map_or(held, |was| {
                        was.filter(|&was| held.is_some_and(|held| flag.same(was, held)))
                    });
                    if *slot != Some(met) {
                        *slot = Some(met);
                        changed = true;
                    }
                }
            }
        }
        Ok(flag)
    }

    /// What the flag is left by past `inst`, at `at`, which finds it left by `held`.
    fn past(&mut self, at: usize, inst: &MInst, held: Option<u32>) -> Result<Option<u32>, Refusal> {
        if inst.switches() {
            return Ok(None);
        }
        if !inst.writes_flags() {
            let written = inst.dst.and_then(Loc::temp);
            return Ok(held.filter(|&made| self.reads(made).all(|t| Some(t) != written)));
        }
        // What lives in accumulators alone is read where selection reads it and no later.
        let steady = [inst.a, inst.b].into_iter().flatten().all(|src| match src {
            Src::Imm(_) => true,
            Src::Loc(Loc::Temp(t)) => {
                let temp = self.temps.get(t as usize);
                temp.is_some_and(|temp| !temp.kept.briefly())
            }
            Src::Loc(_) => false,
        });
        let over = if flags::compares(inst) {
            None
        } else if let Some(held) = held.filter(|_| flags::updates(inst)) {
            Some(held)
        } else {
            return Ok(None);
        };
        if !steady {
            return Ok(None);
        }
        let which = self.which.get_mut(at).ok_or(Refusal::Malformed)?;
        let made = Made { by: *inst, over };
        if let Some(slot) = which.and_then(|at| self.made.get_mut(at as usize)) {
            *slot = made;
        } else {
            *which = Some(u32::try_from(self.made.len()).map_err(|_| Refusal::Budget)?);
            push(&mut self.made, made)?;
        }
        Ok(*which)
    }

    /// The temporaries what left the flag as `made` did reads.
    fn reads(&self, made: u32) -> impl Iterator<Item = u32> + '_ {
        chain(&self.made, Some(made))
            .flat_map(MInst::reads)
            .filter_map(Loc::temp)
    }

    /// Whether one left the flag by the same as the other.
    fn same(&self, one: u32, other: u32) -> bool {
        one == other || chain(&self.made, Some(one)).eq(chain(&self.made, Some(other)))
    }
}

/// Whether a block's branch reads flag A.
fn exit_reads(block: &MBlock) -> bool {
    matches!(block.exit, Some(Exit::Branch { cond, .. }) if cond != BranchCond::Always)
}

/// Whether flag A and rtop are read at the end of block `k`: by its branch,
/// or on entry to a block it passes to.
fn read_at_end(block: &MBlock, k: usize, entered: &[(bool, bool)]) -> (bool, bool) {
    block
        .successors(k)
        .fold((exit_reads(block), false), |(flag, rtop), next| {
            let (f, r) = entered.get(next).copied().unwrap_or((false, false));
            (flag || f, rtop || r)
        })
}

/// Whether each block reads flag A and rtop as it is entered, in it or in a
/// block it passes to, before setting them.
fn read_on_entry(blocks: &[MBlock]) -> Result<Vec<(bool, bool)>, Refusal> {
    // A block's own answer, where it reads or sets them before passing on.
    let mut own = Vec::new();
    for block in blocks {
        let flag = block
            .insts
            .iter()
            .find(|inst| inst.reads_flags() || inst.writes_flags())
            .map(MInst::reads_flags);
        let rtop = block
            .insts
            .iter()
            .find(|inst| inst.reads_rtop() || inst.sets_rtop())
            .map(MInst::reads_rtop);
        push(&mut own, (flag, rtop))?;
    }
    let mut entered = filled(blocks.len(), (false, false))?;
    let mut changed = true;
    while changed {
        changed = false;
        for (k, block) in blocks.iter().enumerate().rev() {
            let (flag, rtop) = own.get(k).copied().unwrap_or((None, None));
            let (flag_out, rtop_out) = read_at_end(block, k, &entered);
            let read = (flag.unwrap_or(flag_out), rtop.unwrap_or(rtop_out));
            let slot = entered.get_mut(k).ok_or(Refusal::Malformed)?;
            if *slot != read {
                *slot = read;
                changed = true;
            }
        }
    }
    Ok(entered)
}

/// Whether the instruction at `at` writes part of the word the one before it
/// wrote: the two make one value, which spill code never parts.
fn completes(insts: &[MInst], at: usize) -> bool {
    let started = at.checked_sub(1).and_then(|before| insts.get(before)?.dst);
    insts.get(at).is_some_and(|inst| {
        inst.writes_partly() && inst.dst == started && started.and_then(Loc::temp).is_some()
    })
}

/// Whether each temporary can be spilled: no use inside a window reached by
/// a definition inside it, and none of its spill code — a fill before each
/// use or the window holding it, a store after each definition or its window
/// — where flag A or rtop holds, from one block to another, a value that spill
/// code cannot make again, its thread switch losing them. One read or written
/// while either holds such a value is spilled last.
fn spillable(blocks: &[MBlock], windows: &Windows, temps: usize) -> Result<Vec<Spilled>, Refusal> {
    let lost = &windows.lost;
    let mut when = filled(temps, Spilled::Stored)?;
    let mut held_to = |t: u32, most: Spilled| {
        let slot = when.get_mut(t as usize).ok_or(Refusal::Malformed)?;
        *slot = most.min(*slot);
        Ok::<_, Refusal>(())
    };
    let mut last_def: Vec<Option<u32>> = filled(temps, None)?;
    let mut pos = 0u32;
    for (k, block) in blocks.iter().enumerate() {
        let end = pos + u32::try_from(block.insts.len()).map_err(|_| Refusal::Budget)?;
        for (at, inst) in block.insts.iter().enumerate() {
            let window = windows.window(pos);
            let fill_lost = lost.at(windows.fill_before(pos), end, k) == Lost::Held;
            let partial = inst.dst.filter(|_| inst.writes_partly());
            let held = partial.filter(|_| completes(&block.insts, at));
            let filled = inst.reads().chain(partial).filter(|&loc| Some(loc) != held);
            for t in filled.filter_map(Loc::temp) {
                let def_inside = window.is_some_and(|(start, _)| {
                    last_def
                        .get(t as usize)
                        .copied()
                        .flatten()
                        .is_some_and(|d| d >= start)
                });
                if def_inside || fill_lost {
                    held_to(t, Spilled::Never)?;
                } else if lost.at(pos, end, k) == Lost::Held {
                    held_to(t, Spilled::Last)?;
                }
            }
            if let Some(t) = inst.dst.and_then(Loc::temp) {
                *last_def.get_mut(t as usize).ok_or(Refusal::Malformed)? = Some(pos);
                if !completes(&block.insts, at + 1) {
                    if lost.at(windows.store_after(pos) + 1, end, k) == Lost::Held {
                        held_to(t, Spilled::Never)?;
                    } else if lost.at(pos + 1, end, k) == Lost::Held {
                        held_to(t, Spilled::Last)?;
                    }
                }
            }
            pos += 1;
        }
    }
    Ok(when)
}

/// `victims`, uniforms each, read again from the stream just before they are
/// used, uses as close together as an accumulator is best for sharing one read,
/// and their loads dropped. One read again already is read for each use alone.
fn reload(
    blocks: &mut [MBlock],
    temps: &mut Vec<TempInfo>,
    victims: &[u32],
) -> Result<(), Refusal> {
    let mut uniform_of: Vec<Option<Uniform>> = filled(temps.len(), None)?;
    for &v in victims {
        let info = temps.get(v as usize).copied().unwrap_or_default();
        *uniform_of.get_mut(v as usize).ok_or(Refusal::Malformed)? = info.remat;
    }
    let of = |t: u32| uniform_of.get(t as usize).copied().flatten();
    // Where each was last read again, by block and place, and into what.
    let mut read: Vec<Option<(usize, usize, u32)>> = filled(temps.len(), None)?;
    for (k, block) in blocks.iter_mut().enumerate() {
        let insts = core::mem::take(&mut block.insts);
        let mut out = Vec::new();
        out.try_reserve(insts.len())
            .map_err(|_| Refusal::OutOfMemory)?;
        for (at, mut inst) in insts.into_iter().enumerate() {
            if let Some(uniform) = inst.dst.and_then(Loc::temp).and_then(of) {
                // A uniform's temporary holds its load alone.
                if inst.sig != Sig::LdUnif(uniform) || inst.writes_partly() {
                    return Err(Refusal::Malformed);
                }
                continue;
            }
            for src in [&mut inst.a, &mut inst.b].into_iter().flatten() {
                let Src::Loc(Loc::Temp(t)) = *src else {
                    continue;
                };
                let Some(uniform) = of(t) else {
                    continue;
                };
                let again = temps.get(t as usize).is_some_and(|temp| temp.again);
                let shared = if again { 0 } else { SHORT as usize };
                let last = read.get_mut(t as usize).ok_or(Refusal::Malformed)?;
                let near = last.filter(|&(block, from, _)| block == k && at - from <= shared);
                let (_, from, fresh) = if let Some(near) = near {
                    near
                } else {
                    let needs = as_read(temps, t)?;
                    let fresh = load_uniform(temps, &mut out, uniform, needs)?;
                    let info = temps.get_mut(fresh as usize).ok_or(Refusal::Malformed)?;
                    (info.again, info.no_spill) = (true, again);
                    (k, at, fresh)
                };
                *last = Some((k, from, fresh));
                *src = Src::Loc(Loc::Temp(fresh));
            }
            push(&mut out, inst)?;
        }
        block.insts = out;
    }
    Ok(())
}

/// Each lane's scratch — its thread's, then its lane's word in a slot — worked
/// out into `base` at the program's start, before anything that may be spilled
/// there.
pub(super) fn place_scratch_base(
    blocks: &mut [MBlock],
    temps: &mut Vec<TempInfo>,
    base: u32,
) -> Result<(), Refusal> {
    let first = blocks.first_mut().ok_or(Refusal::Malformed)?;
    let mut code = Vec::new();
    let mut load = |uniform| load_uniform(temps, &mut code, uniform, TempInfo::default());
    let (scratch, stride) = (load(Uniform::Scratch)?, load(Uniform::ScratchStride)?);
    let [tidx, thread, eidx, lane, sum] = [(); 5].map(|()| new_temp(temps, TempInfo::default()));
    let (tidx, thread, eidx, lane, sum) = (tidx?, thread?, eidx?, lane?, sum?);
    let tl = |t: u32| Some(Src::Loc(Loc::Temp(t)));
    push(
        &mut code,
        MInst::alu(Op::Add(AddOp::Tidx), Some(Loc::Temp(tidx)), None, None),
    )?;
    push(
        &mut code,
        MInst::alu(
            Op::Mul(MulOp::MultOp),
            Some(Loc::Magic(Magic::Nop)),
            tl(tidx),
            tl(stride),
        ),
    )?;
    push(
        &mut code,
        MInst::alu(
            Op::Mul(MulOp::UMul24),
            Some(Loc::Temp(thread)),
            tl(tidx),
            tl(stride),
        ),
    )?;
    push(
        &mut code,
        MInst::alu(Op::Add(AddOp::Eidx), Some(Loc::Temp(eidx)), None, None),
    )?;
    push(
        &mut code,
        MInst::alu(
            Op::Add(AddOp::Shl),
            Some(Loc::Temp(lane)),
            tl(eidx),
            Some(Src::Imm(imm(2)?)),
        ),
    )?;
    push(
        &mut code,
        MInst::alu(
            Op::Add(AddOp::Add),
            Some(Loc::Temp(sum)),
            tl(scratch),
            tl(thread),
        ),
    )?;
    push(
        &mut code,
        MInst::alu(
            Op::Add(AddOp::Add),
            Some(Loc::Temp(base)),
            tl(sum),
            tl(lane),
        ),
    )?;
    // After the payload's copies, which keep its registers.
    let keep = first
        .insts
        .iter()
        .take_while(|inst| matches!(inst.a, Some(Src::Loc(Loc::Rf(_)))))
        .count();
    let rest = first.insts.split_off(keep);
    first.insts.extend(code);
    first.insts.extend(rest);
    Ok(())
}

/// Where spill code reaches scratch: the temporary holding each lane's base
/// there, and how its accesses are configured.
#[derive(Copy, Clone)]
struct Scratch {
    base: u32,
    config: u32,
}

/// Each of `victims` spilled to its own slot from `first_slot` on: stored
/// after each definition, or after the window holding it, and loaded into a
/// fresh temporary before each use, or before the window holding it; one its
/// definition's next instruction completes is kept between them. A block's
/// spill code is placed by position, then laid with it in one pass, flag A
/// made again after it where it is read past it.
#[expect(
    clippy::too_many_lines,
    reason = "one pass placing a block's spill code and one laying it"
)]
fn spill_to(
    blocks: &mut [MBlock],
    temps: &mut Vec<TempInfo>,
    windows: &Windows,
    victims: &[u32],
    (scratch, first_slot): (Scratch, u32),
) -> Result<(), Refusal> {
    let lost = &windows.lost;
    let mut offset_of: Vec<Option<u32>> = filled(temps.len(), None)?;
    for (slot, &v) in (first_slot..).zip(victims) {
        let offset = slot
            .checked_mul(crate::program::SLOT_BYTES)
            .ok_or(Refusal::Budget)?;
        *offset_of.get_mut(v as usize).ok_or(Refusal::Malformed)? = Some(offset);
    }
    let offset = |t: u32| offset_of.get(t as usize).copied().flatten();
    let mut pos = 0u32;
    for (k, block) in blocks.iter_mut().enumerate() {
        let block_start = pos;
        let insts = core::mem::take(&mut block.insts);
        let end = u32::try_from(insts.len())
            .ok()
            .and_then(|len| block_start.checked_add(len))
            .ok_or(Refusal::Budget)?;
        // Each piece of spill code: the instruction it goes by, whether after
        // it, and where it lies in `code`.
        let mut placed: Vec<(u32, bool, usize, usize)> = Vec::new();
        let mut code: Vec<MInst> = Vec::new();
        let mut kept: Vec<MInst> = Vec::new();
        kept.try_reserve(insts.len())
            .map_err(|_| Refusal::OutOfMemory)?;
        // The spilled value the last instruction started and this one
        // completes, and what stands in for it.
        let mut started: Option<(u32, u32)> = None;
        for (index, mut inst) in insts.iter().copied().enumerate() {
            let here = pos;
            pos = pos.checked_add(1).ok_or(Refusal::Budget)?;
            let local = |at: u32| at.checked_sub(block_start).ok_or(Refusal::Malformed);
            let kept_dst = inst.dst.filter(|_| inst.writes_partly());
            // Each spilled value it reads, filled once into a fresh temporary.
            let mut fills: ArrayVec<(u32, u32), 3> = ArrayVec::new();
            if let Some(kept) = started.take() {
                fills.try_push(kept).map_err(|_| Refusal::Malformed)?;
            }
            for loc in inst.reads().chain(kept_dst) {
                let Some((t, at)) = loc.temp().and_then(|t| offset(t).map(|at| (t, at))) else {
                    continue;
                };
                if fills.iter().any(|&(v, _)| v == t) {
                    continue;
                }
                let needs = as_read(temps, t)?;
                let fresh = new_temp(temps, needs)?;
                let from = code.len();
                for piece in fill_code(temps, scratch, at, fresh)? {
                    push(&mut code, piece)?;
                }
                push(
                    &mut placed,
                    (local(windows.fill_before(here))?, false, from, code.len()),
                )?;
                fills.try_push((t, fresh)).map_err(|_| Refusal::Malformed)?;
            }
            for src in [&mut inst.a, &mut inst.b].into_iter().flatten() {
                if let Src::Loc(Loc::Temp(t)) = *src {
                    if let Some(&(_, fresh)) = fills.iter().find(|&&(v, _)| v == t) {
                        *src = Src::Loc(Loc::Temp(fresh));
                    }
                }
            }
            if let Some(t) = inst.dst.and_then(Loc::temp) {
                if let Some(at) = offset(t) {
                    let fresh = match fills.iter().find(|&&(v, _)| v == t) {
                        Some(&(_, fresh)) => fresh,
                        None => new_temp(temps, TempInfo::default())?,
                    };
                    // What writes it may write nowhere else.
                    if temps.get(t as usize).ok_or(Refusal::Malformed)?.kept == Kept::File {
                        temps
                            .get_mut(fresh as usize)
                            .ok_or(Refusal::Malformed)?
                            .kept = Kept::File;
                    }
                    inst.dst = Some(Loc::Temp(fresh));
                    if completes(&insts, index + 1) {
                        started = Some((t, fresh));
                    } else {
                        let from = code.len();
                        for piece in store_code(temps, scratch, at, fresh)? {
                            push(&mut code, piece)?;
                        }
                        push(
                            &mut placed,
                            (local(windows.store_after(here))?, true, from, code.len()),
                        )?;
                    }
                }
            }
            push(&mut kept, inst)?;
        }
        // Stable, so pieces by one instruction keep the order they were made.
        placed.sort_by_key(|&(at, after, _, _)| (at, after));
        let mut out: Vec<MInst> = Vec::new();
        out.try_reserve(kept.len() + code.len())
            .map_err(|_| Refusal::OutOfMemory)?;
        let mut pieces = placed.iter().peekable();
        // Whether spill code lies since the last instruction kept: the last
        // piece's thread switch is what flag A must be pushed again after.
        let mut gap = false;
        for (at, inst) in (0u32..).zip(kept) {
            for after in [false, true] {
                if after {
                    push(&mut out, inst)?;
                    gap = false;
                }
                while let Some(&(_, _, from, to)) =
                    pieces.next_if(|&&(by, side, _, _)| by == at && side == after)
                {
                    for &piece in code.get(from..to).ok_or(Refusal::Malformed)? {
                        push(&mut out, piece)?;
                    }
                    gap = true;
                }
                if gap && !after {
                    let again = lost.again(block_start + at, end, k);
                    make_again(temps, &mut out, scratch, (again, &offset))?;
                }
            }
        }
        if gap {
            let again = lost.again(end, end, k);
            make_again(temps, &mut out, scratch, (again, &offset))?;
        }
        // A window opens and closes within its block, so every piece lies by
        // one of its instructions.
        if pieces.next().is_some() {
            return Err(Refusal::Malformed);
        }
        block.insts = out;
    }
    Ok(())
}

/// Flag A made again at the end of `code` by `again`, the last of it first, each value that
/// reads filled first where it is spilled: a fill's thread switch would lose what those
/// before it made.
fn make_again(
    temps: &mut Vec<TempInfo>,
    code: &mut Vec<MInst>,
    scratch: Scratch,
    (again, offset): (impl Iterator<Item = MInst>, &dyn Fn(u32) -> Option<u32>),
) -> Result<(), Refusal> {
    let mut made: Vec<MInst> = Vec::new();
    for mut inst in again {
        for src in [&mut inst.a, &mut inst.b].into_iter().flatten() {
            let Src::Loc(Loc::Temp(t)) = *src else {
                continue;
            };
            if let Some(at) = offset(t) {
                let needs = as_read(temps, t)?;
                let fresh = new_temp(temps, needs)?;
                for piece in fill_code(temps, scratch, at, fresh)? {
                    push(code, piece)?;
                }
                *src = Src::Loc(Loc::Temp(fresh));
            }
        }
        push(&mut made, inst)?;
    }
    for inst in made.into_iter().rev() {
        push(code, inst)?;
    }
    Ok(())
}

impl Scratch {
    /// The write issuing an access of the slot whose offset `at` holds.
    fn access(self, at: Src) -> MInst {
        let (magic, uniform) = issue(self.config);
        MInst {
            uniform,
            ..MInst::alu(
                Op::Add(AddOp::Add),
                Some(Loc::Magic(magic)),
                Some(Src::Loc(Loc::Temp(self.base))),
                Some(at),
            )
        }
    }
}

/// A word of every lane loaded from the scratch slot at `offset` past the
/// lane's base into `fresh`.
fn fill_code(
    temps: &mut Vec<TempInfo>,
    scratch: Scratch,
    offset: u32,
    fresh: u32,
) -> Result<Vec<MInst>, Refusal> {
    let mut code = Vec::new();
    let at = slot_offset(temps, &mut code, offset)?;
    push(&mut code, scratch.access(at))?;
    push(&mut code, MInst::signal(Sig::Thrsw, None))?;
    push(&mut code, MInst::signal(Sig::LdTmu, Some(Loc::Temp(fresh))))?;
    Ok(code)
}

/// `value` stored to every lane's word of the scratch slot at `offset`.
fn store_code(
    temps: &mut Vec<TempInfo>,
    scratch: Scratch,
    offset: u32,
    value: u32,
) -> Result<Vec<MInst>, Refusal> {
    let mut code = Vec::new();
    push(
        &mut code,
        MInst::alu(
            Op::Mul(MulOp::Mov),
            Some(Loc::Magic(Magic::Tmud)),
            Some(Src::Loc(Loc::Temp(value))),
            None,
        ),
    )?;
    let at = slot_offset(temps, &mut code, offset)?;
    push(&mut code, scratch.access(at))?;
    push(&mut code, MInst::signal(Sig::Thrsw, None))?;
    push(
        &mut code,
        MInst::alu(
            Op::Add(AddOp::TmuWt),
            Some(Loc::Magic(Magic::Nop)),
            None,
            None,
        ),
    )?;
    Ok(code)
}

/// A slot's byte offset as an operand: a small immediate, or a uniform
/// loaded into a fresh temporary.
fn slot_offset(
    temps: &mut Vec<TempInfo>,
    code: &mut Vec<MInst>,
    offset: u32,
) -> Result<Src, Refusal> {
    if let Some(imm) = crate::qpu::SmallImm::of_value(offset) {
        return Ok(Src::Imm(imm));
    }
    let uniform = Uniform::Constant(offset);
    let t = load_uniform(temps, code, uniform, TempInfo::default())?;
    Ok(Src::Loc(Loc::Temp(t)))
}

#[cfg(test)]
#[path = "regs_tests.rs"]
mod tests;
