//! The order each straight run goes in before registers are given: what most waits on
//! first, each instruction beside one for the other ALU, and sooner where it is the last to
//! read what it does.
//!
//! Registers given over the order of the source tie what has nothing to do with each other
//! together, one value waiting for another's register; so the run is ordered while every
//! value has a place of its own. The more values are held at once the fewer threads there
//! are registers for, so past what the threads share the order is by what lets go of them.
//!
//! A run goes on past the switches of threads that wait for the TMU, or the words a lookup
//! is issued and collected in would hold nothing else. A switch loses flag A, so what pushes
//! it waits until all that read it can run before the next, and a switch until they have.
//!
//! Threads that share a pixel wait on one another from the first read of it, so that waits
//! in turn for all that does without it.

use alloc::vec::Vec;

use tairix_inline::ArrayVec;

use super::graph::{feeds_lookup, peripheral, reads_uniform, Graph, Places};
use super::mach::{Loc, MBlock, MInst, Op, Sig, Src};
use super::regs::{spans, Interval};
use super::select::{Kept, TempInfo};
use super::{filled, push, Refusal};
use crate::program::Threads;
use crate::qpu::{AddOp, MulOp, Pack, SmallImm, Unpack};

/// The most instructions ordered together: each is chosen among all that could go next, so
/// a run of any length takes time in proportion.
const TOGETHER: usize = 1024;

/// The instructions a word holds beside a uniform's load, near enough: a load nothing in
/// its run reads waits for the last words that have room for it.
const BESIDE: usize = 3;

/// The words of waiting a value let go of is worth: the fewer are held at once, the more of
/// them accumulators hold, which are read for nothing.
const LET_GO: u32 = 4;

/// Every run of `blocks` between their varyings' loads ordered, for `threads` whose
/// registers hold what is live at once.
pub(super) fn order(
    blocks: &mut [MBlock],
    temps: &[TempInfo],
    threads: Threads,
) -> Result<(), Refusal> {
    let spans = spans(blocks, temps)?;
    let mut ordering = Ordering {
        held: held(blocks, &spans)?,
        spans,
        temps,
        places: Places::new(temps)?,
        left: filled(temps.len(), 0u32)?,
        written: filled(temps.len(), None)?,
        needed: filled(temps.len(), 0u32)?,
        most: u32::from(threads.registers()),
    };
    let mut first = 0usize;
    for block in blocks {
        let varies = |inst: &MInst| matches!(inst.sig, Sig::Vary(_));
        for run in block.insts.split_mut(varies) {
            ordering.across(run, first)?;
            // What the run ended at.
            first += run.len() + 1;
        }
        // The last run ends the block and not at an instruction.
        first -= 1;
    }
    Ok(())
}

/// How many of `spans` are held before each instruction of `blocks`.
fn held(blocks: &[MBlock], spans: &[Option<Interval>]) -> Result<Vec<u32>, Refusal> {
    let insts: usize = blocks.iter().map(|block| block.insts.len()).sum();
    let mut starts = filled(insts + 1, 0u32)?;
    let mut ends = filled(insts + 1, 0u32)?;
    for span in spans.iter().flatten() {
        *starts
            .get_mut(span.start as usize)
            .ok_or(Refusal::Malformed)? += 1;
        *ends.get_mut(span.end as usize).ok_or(Refusal::Malformed)? += 1;
    }
    let mut now = 0u32;
    let mut held = starts;
    for (slot, over) in held.iter_mut().zip(ends) {
        let begun = core::mem::replace(slot, now);
        now = (now + begun).checked_sub(over).ok_or(Refusal::Malformed)?;
    }
    Ok(held)
}

/// The program's runs being ordered.
struct Ordering<'t> {
    /// Where each temporary is first and last named.
    spans: Vec<Option<Interval>>,
    /// How many are held before each instruction.
    held: Vec<u32>,
    temps: &'t [TempInfo],
    places: Places<'t>,
    /// How many of a run's reads of each temporary are to come, past how many of its
    /// switches it was first written, if it has been, and past how many the last of them
    /// can run; all at rest between runs.
    left: Vec<u32>,
    written: Vec<Option<u32>>,
    needed: Vec<u32>,
    /// The most held at once.
    most: u32,
}

/// The parts of a word, a bit each: its ALUs and its uniform; a signal that leaves no room for
/// an immediate; one that takes the place of what says when an operation writes; and an
/// operation that needs that.
const ADD: u8 = 1;
const MUL: u8 = 1 << 1;
const UNIFORM: u8 = 1 << 2;
const SIGNAL: u8 = 1 << 3;
const LOADS: u8 = 1 << 4;
const DECIDES: u8 = 1 << 5;

/// What of a word is taken.
#[derive(Default)]
struct Taken {
    parts: u8,
    /// Whether a peripheral is reached, and whether only by a configuration word.
    peripheral: Option<bool>,
    /// The immediate it names, and the values it reads of the register file.
    imm: Option<SmallImm>,
    read: ArrayVec<Loc, 2>,
}

impl Taken {
    /// `inst` taken where a word has room for it, `filed` telling which values the register
    /// file holds.
    fn take(&mut self, inst: &MInst, filed: impl Fn(Loc) -> bool) -> bool {
        let taken = |part: u8| self.parts & part != 0;
        let part = |part: u8, takes: bool| if takes { part } else { 0 };
        let uniform = part(UNIFORM, reads_uniform(inst).is_some());
        if taken(uniform) {
            return false;
        }
        let reaches = peripheral(inst);
        let joins = self.peripheral == Some(true) && feeds_lookup(inst);
        if reaches && self.peripheral.is_some() && !joins {
            return false;
        }
        let parts = self.parts
            | uniform
            | part(SIGNAL, matches!(inst.sig, Sig::LdUnif(_) | Sig::WrTmuc(_)))
            | part(LOADS, inst.sig == Sig::LdTmu)
            | part(DECIDES, inst.reads_flags() || inst.writes_flags());
        if parts & LOADS != 0 && parts & DECIDES != 0 {
            return false;
        }
        let mut imm = self.imm;
        let mut read = self.read.clone();
        for src in [inst.a, inst.b].into_iter().flatten() {
            match src {
                Src::Imm(value) => {
                    if *imm.get_or_insert(value) != value {
                        return false;
                    }
                }
                Src::Loc(loc) => {
                    if filed(loc) && !read.contains(&loc) && read.try_push(loc).is_err() {
                        return false;
                    }
                }
            }
        }
        if imm.is_some() && (read.len() > 1 || parts & SIGNAL != 0) {
            return false;
        }
        let whole = inst.unpack == [Unpack::None; 2] && inst.pack == Pack::None;
        let either = whole && !inst.rotates();
        let alu = match inst.op {
            Op::None => 0,
            Op::Mul(MulOp::Mov) if either && taken(MUL) => ADD,
            Op::Add(AddOp::Add | AddOp::Sub) if either && taken(ADD) => MUL,
            Op::Add(_) => ADD,
            Op::Mul(_) => MUL,
        };
        if taken(alu) {
            return false;
        }
        if reaches {
            self.peripheral = Some(matches!(inst.sig, Sig::WrTmuc(_)));
        }
        (self.parts, self.imm, self.read) = (parts | alu, imm, read);
        true
    }

    /// Whether nothing of it is.
    fn none(&self) -> bool {
        self.parts & (ADD | MUL | UNIFORM | SIGNAL) == 0 && self.peripheral.is_none()
    }
}

impl Ordering<'_> {
    /// Whether the register file will hold what `loc` names, as near as can be told past
    /// `switched` of its run's switches: what lives past an accumulator's reach.
    fn filed(&self, loc: Loc, switched: u32) -> bool {
        match loc {
            Loc::Temp(t) => {
                let at = t as usize;
                let kept = self.temps.get(at).map(|temp| temp.kept);
                let written = self.written.get(at).copied().flatten();
                let needed = self.needed.get(at).copied().unwrap_or(0);
                kept == Some(Kept::File)
                    || written.is_none_or(|written| written < switched || needed > written)
            }
            Loc::Rf(_) => true,
            Loc::Acc(_) | Loc::Magic(_) => false,
        }
    }

    /// What `t` is held for past a run whose first instruction is `first` and which ends
    /// before `end`: before it, and after it.
    fn around(&self, t: u32, (first, end): (usize, usize)) -> (bool, bool) {
        self.spans
            .get(t as usize)
            .copied()
            .flatten()
            .map_or((false, false), |span| {
                ((span.start as usize) < first, span.end as usize >= end)
            })
    }

    /// How many values `inst`, of a run `bounds`, is the last to read.
    fn lets_go(&self, inst: &MInst, bounds: (usize, usize)) -> u32 {
        let mut lets = 0;
        let reads = [inst.a, inst.b].map(|src| src.and_then(Src::temp));
        for (k, t) in reads.into_iter().enumerate() {
            let Some(t) = t.filter(|_| k == 0 || reads[0] != reads[1]) else {
                continue;
            };
            let here = 1 + u32::from(k == 0 && reads[1] == Some(t));
            let last = self.left.get(t as usize) == Some(&here) && !self.around(t, bounds).1;
            lets += u32::from(last);
        }
        lets
    }

    /// How many more values are held once `inst` has run than before it, of a run `bounds`.
    fn more(&self, inst: &MInst, bounds: (usize, usize)) -> i32 {
        let makes = inst.dst.and_then(Loc::temp).is_some_and(|t| {
            self.written.get(t as usize) == Some(&None) && !self.around(t, bounds).0
        });
        i32::from(makes) - self.lets_go(inst, bounds).cast_signed()
    }

    /// `inst` run past `switched` switches: its reads over, and what it writes written.
    fn ran(&mut self, inst: &MInst, switched: u32) -> Result<(), Refusal> {
        for t in inst.reads().filter_map(Loc::temp) {
            let left = self.left.get_mut(t as usize).ok_or(Refusal::Malformed)?;
            *left = left.checked_sub(1).ok_or(Refusal::Malformed)?;
        }
        if let Some(t) = inst.dst.and_then(Loc::temp) {
            let written = self.written.get_mut(t as usize).ok_or(Refusal::Malformed)?;
            written.get_or_insert(switched);
        }
        Ok(())
    }

    /// The reads of `run` to come, and nothing of it written.
    fn rest(&mut self, run: &[MInst]) -> Result<(), Refusal> {
        self.forget(run)?;
        for t in run.iter().flat_map(MInst::reads).filter_map(Loc::temp) {
            *self.left.get_mut(t as usize).ok_or(Refusal::Malformed)? += 1;
        }
        Ok(())
    }

    /// The most held at once as `run`, whose first instruction is `first`, goes in `order`.
    fn peak(&mut self, run: &[MInst], first: usize, order: &[u32]) -> Result<i64, Refusal> {
        self.rest(run)?;
        let bounds = (first, first + run.len());
        let mut now = i64::from(self.held.get(first).copied().unwrap_or(0));
        let mut peak = now;
        for &i in order {
            let inst = run.get(i as usize).ok_or(Refusal::Malformed)?;
            now += i64::from(self.more(inst, bounds));
            peak = peak.max(now);
            self.ran(inst, 0)?;
        }
        Ok(peak)
    }

    /// `run`, whose first instruction is `first`, ordered as one, or where that would hold
    /// too much at once, or too long to choose among, each part of it between its switches.
    fn across(&mut self, run: &mut [MInst], first: usize) -> Result<(), Refusal> {
        let brief = run.iter().any(|inst| self.places.brief(inst));
        if run.len() <= TOGETHER
            && !brief
            && run.iter().any(MInst::switches)
            && self.order(run, first)?
        {
            return Ok(());
        }
        let mut first = first;
        for part in run.split_mut(MInst::switches) {
            for part in part.chunks_mut(TOGETHER) {
                self.order(part, first)?;
                first += part.len();
            }
            first += 1;
        }
        Ok(())
    }

    /// `run`, whose first instruction is `first`, ordered, but where that would hold more
    /// at once than there is room for and than it did: whether it is.
    fn order(&mut self, run: &mut [MInst], first: usize) -> Result<bool, Refusal> {
        if run.len() < 3 {
            return Ok(true);
        }
        let order = self.chosen(run, first)?;
        let mut as_was = filled(run.len(), 0u32)?;
        for (slot, i) in as_was.iter_mut().zip(0u32..) {
            *slot = i;
        }
        let peak = self.peak(run, first, &order)?;
        let fits = peak <= i64::from(self.most) || peak <= self.peak(run, first, &as_was)?;
        self.forget(run)?;
        if !fits {
            return Ok(false);
        }
        let mut ordered = Vec::new();
        for &i in &order {
            push(
                &mut ordered,
                *run.get(i as usize).ok_or(Refusal::Malformed)?,
            )?;
        }
        run.copy_from_slice(&ordered);
        Ok(true)
    }

    /// Nothing of `run` to come or written.
    fn forget(&mut self, run: &[MInst]) -> Result<(), Refusal> {
        for t in run
            .iter()
            .flat_map(|inst| inst.reads().chain(inst.dst))
            .filter_map(Loc::temp)
        {
            *self.left.get_mut(t as usize).ok_or(Refusal::Malformed)? = 0;
            *self.written.get_mut(t as usize).ok_or(Refusal::Malformed)? = None;
            *self.needed.get_mut(t as usize).ok_or(Refusal::Malformed)? = 0;
        }
        Ok(())
    }

    /// The order `run`, whose first instruction is `first`, is best to go in.
    fn chosen(&mut self, run: &[MInst], first: usize) -> Result<Vec<u32>, Refusal> {
        self.rest(run)?;
        let bounds = (first, first + run.len());
        let mut going = Going::new(run, Graph::of(run, &mut self.places)?)?;
        for (inst, &needs) in run.iter().zip(&going.needs) {
            for t in inst.reads().filter_map(Loc::temp) {
                let needed = self.needed.get_mut(t as usize).ok_or(Refusal::Malformed)?;
                *needed = (*needed).max(needs);
            }
        }
        let mut order = Vec::new();
        // The load of the word being filled, which goes after what else it holds: what it
        // loads may then take the register of what is last read beside it.
        let mut load = None;
        let mut now = i64::from(self.held.get(first).copied().unwrap_or(0));
        let mut taken = Taken::default();
        while !going.ready.is_empty() {
            let full = now >= i64::from(self.most);
            let Some((at, with)) = self.next(&going, &taken, (full, bounds))? else {
                if let Some(load) = load.take() {
                    push(&mut order, load)?;
                }
                if taken.none() && going.stuck() {
                    return Err(Refusal::Malformed);
                }
                going.cycle += 1;
                taken = Taken::default();
                continue;
            };
            taken = with;
            let i = going.go(at)?;
            let inst = run.get(i as usize).ok_or(Refusal::Malformed)?;
            now += i64::from(self.more(inst, bounds));
            self.ran(inst, going.switched)?;
            if going.loading(i) {
                load = Some(i);
            } else {
                push(&mut order, i)?;
            }
        }
        if let Some(load) = load {
            push(&mut order, load)?;
        }
        if order.len() == run.len() {
            Ok(order)
        } else {
            Err(Refusal::Malformed)
        }
    }

    /// Which of those that may go next goes in the word of which so much is `taken`, by its
    /// place among them, and what is taken of the word then: what most waits on, more so the
    /// more it lets go of, or where the registers are `full`, what of a run `bounds` holds
    /// least. None where none fits.
    fn next(
        &self,
        going: &Going<'_>,
        taken: &Taken,
        (full, bounds): (bool, (usize, usize)),
    ) -> Result<Option<(usize, Taken)>, Refusal> {
        let mut best: Option<((i32, u32), usize, Taken)> = None;
        for (at, &i) in going.ready.iter().enumerate() {
            let inst = going.run.get(i as usize).ok_or(Refusal::Malformed)?;
            if !going.may(i) {
                continue;
            }
            if inst.switches() {
                // It takes nothing of a word, and the lanes wait the sooner for it.
                if taken.none() {
                    return Ok(Some((at, Taken::default())));
                }
                continue;
            }
            // Least first: what holds least, or what most waits on.
            let key = if full {
                (self.more(inst, bounds), i)
            } else {
                let height = going.heights.get(i as usize).copied().unwrap_or(0);
                let worth = height.saturating_add(LET_GO * self.lets_go(inst, bounds));
                (-i32::try_from(worth).unwrap_or(i32::MAX), i)
            };
            if best.as_ref().is_some_and(|(least, ..)| *least <= key) {
                continue;
            }
            let mut with = Taken {
                read: taken.read.clone(),
                ..*taken
            };
            if with.take(inst, |loc| self.filed(loc, going.switched)) {
                best = Some((key, at, with));
            }
        }
        Ok(best.map(|(_, at, with)| (at, with)))
    }
}

/// A run being ordered: what of it waits, and on what.
struct Going<'r> {
    run: &'r [MInst],
    graph: Graph,
    heights: Vec<u32>,
    /// How many each still waits on, and the word by which what has gone of them is done.
    waits: Vec<u32>,
    soonest: Vec<u32>,
    /// How many of what each waits on are uniforms' loads, which wait themselves until
    /// nothing else is waited on: each is read as it is wanted.
    loads: Vec<u32>,
    /// Those that wait on nothing.
    ready: Vec<u32>,
    /// The loads yet to go that only what comes after the run reads.
    idle: usize,
    /// Whether each waits on a read of the tile buffer or is one, and how many of the rest
    /// are yet to go but uniforms' loads, which wait to be wanted.
    tiled: Vec<bool>,
    apart: usize,
    /// How many have gone, and the word being filled.
    gone: usize,
    cycle: u32,
    /// Past how many of the run's switches each can run at the soonest, and what pushes flag
    /// A may: one that the last of its readers can run past too.
    needs: Vec<u32>,
    pushes: Vec<u32>,
    /// How many have gone, and how many readers of flag A as it stands are to come.
    switched: u32,
    reading: u32,
}

/// How many of `run` read flag A as it stands at its start, or as `inst` at `at` leaves it.
fn readers(run: &[MInst], at: Option<usize>) -> u32 {
    let mut readers = 0;
    for inst in run.iter().skip(at.map_or(0, |at| at + 1)) {
        readers += u32::from(inst.reads_flags());
        if inst.writes_flags() || inst.switches() {
            break;
        }
    }
    readers
}

/// Past how many of its switches each of `run` can run at the soonest, as `graph` has them
/// wait on each other; and for each that writes flag A, past how many all that read it
/// there can.
fn staged(run: &[MInst], graph: &Graph) -> Result<(Vec<u32>, Vec<u32>), Refusal> {
    let mut needs = filled(run.len(), 0u32)?;
    let mut switches = 0;
    for (i, inst) in (0u32..).zip(run) {
        let past = needs.get(i as usize).copied().unwrap_or(0) + u32::from(inst.switches());
        switches += u32::from(inst.switches());
        for &(next, _) in graph.successors(i) {
            let needs = slot(&mut needs, next)?;
            *needs = (*needs).max(past);
        }
    }
    let mut pushes = filled(run.len(), 0u32)?;
    // What the run leaves in the flag may be read after it, unless a switch has lost it.
    let mut read = switches;
    for ((inst, &needs), pushes) in run.iter().zip(&needs).zip(&mut pushes).rev() {
        if inst.switches() {
            read = 0;
        }
        if inst.writes_flags() {
            *pushes = needs.max(read);
            read = if inst.reads_flags() { *pushes } else { 0 };
        } else if inst.reads_flags() {
            read = read.max(needs);
        }
    }
    Ok((needs, pushes))
}

/// Whether each of `run` waits on a read of the tile buffer, as `graph` has them wait on
/// each other, or is one.
fn tiled(run: &[MInst], graph: &Graph) -> Result<Vec<bool>, Refusal> {
    let mut tiled = filled(run.len(), false)?;
    for (i, inst) in (0u32..).zip(run) {
        let here = slot(&mut tiled, i)?;
        *here |= matches!(inst.sig, Sig::LdTile(_));
        if *here {
            for &(next, _) in graph.successors(i) {
                *slot(&mut tiled, next)? = true;
            }
        }
    }
    Ok(tiled)
}

impl<'r> Going<'r> {
    fn new(run: &'r [MInst], mut graph: Graph) -> Result<Self, Refusal> {
        let (needs, pushes) = staged(run, &graph)?;
        let mut going = Self {
            tiled: tiled(run, &graph)?,
            apart: 0,
            needs,
            pushes,
            switched: 0,
            reading: readers(run, None),
            run,
            heights: graph.heights()?,
            waits: core::mem::take(&mut graph.waits),
            soonest: core::mem::take(&mut graph.earliest),
            loads: filled(run.len(), 0u32)?,
            ready: Vec::new(),
            idle: 0,
            gone: 0,
            cycle: 0,
            graph,
        };
        for i in (0u32..).take(run.len()) {
            going.apart += usize::from(going.apart(i));
            if going.loading(i) {
                let after = going.graph.successors(i);
                going.idle += usize::from(after.is_empty());
                for &(next, _) in after {
                    *slot(&mut going.loads, next)? += 1;
                }
            }
            if going.waits.get(i as usize) == Some(&0) {
                push(&mut going.ready, i)?;
            }
        }
        Ok(going)
    }

    /// Whether `i` loads a uniform.
    fn loading(&self, i: u32) -> bool {
        let inst = self.run.get(i as usize);
        inst.is_some_and(|inst| matches!(inst.sig, Sig::LdUnif(_)))
    }

    /// Whether a read of the tile buffer waits for `i`.
    fn apart(&self, i: u32) -> bool {
        self.tiled.get(i as usize) == Some(&false) && !self.loading(i)
    }

    /// Whether nothing that waits on nothing will ever go, a word being empty.
    fn stuck(&self) -> bool {
        let done = |&i: &u32| {
            self.soonest
                .get(i as usize)
                .is_none_or(|&at| at <= self.cycle)
        };
        self.ready.iter().all(done)
    }

    /// Whether `i`, which waits on nothing, may go in the word being filled: what it reads
    /// is done by then, and what it loads is wanted.
    fn may(&self, i: u32) -> bool {
        let at = i as usize;
        if self.soonest.get(at).is_none_or(|&at| at > self.cycle) {
            return false;
        }
        let Some(inst) = self.run.get(at) else {
            return false;
        };
        if inst.switches() && self.reading > 0
            || inst.writes_flags() && self.pushes.get(at).is_none_or(|&at| at > self.switched)
            || matches!(inst.sig, Sig::LdTile(_)) && self.apart > 0
        {
            return false;
        }
        if !self.loading(i) {
            return true;
        }
        let after = self.graph.successors(i);
        if after.is_empty() {
            return self.run.len() - self.gone <= BESIDE * self.idle;
        }
        let waits = |of: &[u32], next: u32| of.get(next as usize).copied();
        after
            .iter()
            .any(|&(next, _)| waits(&self.waits, next) == waits(&self.loads, next))
    }

    /// Have the one at `at` of those that wait on nothing go, answering which it is: what
    /// waited on it waits on it no more.
    fn go(&mut self, at: usize) -> Result<u32, Refusal> {
        let i = self.ready.swap_remove(at);
        let inst = self.run.get(i as usize).ok_or(Refusal::Malformed)?;
        self.switched += u32::from(inst.switches());
        if inst.reads_flags() {
            self.reading = self.reading.checked_sub(1).ok_or(Refusal::Malformed)?;
        }
        if inst.writes_flags() {
            self.reading = readers(self.run, Some(i as usize));
        }
        let loaded = self.loading(i);
        self.apart -= usize::from(self.apart(i));
        let after = self.graph.successors(i);
        self.gone += 1;
        self.idle -= usize::from(loaded && after.is_empty());
        for &(next, latency) in after {
            let soonest = slot(&mut self.soonest, next)?;
            *soonest = (*soonest).max(self.cycle + latency);
            if loaded {
                let loads = slot(&mut self.loads, next)?;
                *loads = loads.checked_sub(1).ok_or(Refusal::Malformed)?;
            }
            let waits = slot(&mut self.waits, next)?;
            *waits = waits.checked_sub(1).ok_or(Refusal::Malformed)?;
            if *waits == 0 {
                push(&mut self.ready, next)?;
            }
        }
        Ok(i)
    }
}

/// What `of` holds of instruction `i`.
fn slot<T>(of: &mut [T], i: u32) -> Result<&mut T, Refusal> {
    of.get_mut(i as usize).ok_or(Refusal::Malformed)
}

#[cfg(test)]
#[path = "order_tests.rs"]
mod tests;
