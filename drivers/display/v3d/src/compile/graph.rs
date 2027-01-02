//! What each instruction of a straight run waits for, and which of them take turns: over
//! temporaries before registers are given, and over registers after.

use alloc::vec::Vec;

use super::mach::{Loc, MInst, Op, Sig};
use super::select::TempInfo;
use super::{filled, push, Refusal};
use crate::lookup::Coordinate;
use crate::program::Uniform;
use crate::qpu::{AddOp, Magic, MulOp, Reg, ACCUMULATORS};

/// The instructions a branch's delay slots take.
pub(super) const BRANCH_SLOTS: u32 = 3;

/// Where the places followed whatever the program lie, one after another: the accumulators,
/// the register file, then the magic addresses, as many as registers since an instruction
/// names either by one field. Its temporaries come after.
const FILE: usize = ACCUMULATORS;
const MAGIC: usize = FILE + Reg::COUNT as usize;
const FIXED: usize = MAGIC + Reg::COUNT as usize;

/// Whether `inst` hands the TMU or the barrier work.
pub(super) fn starts_work(inst: &MInst) -> bool {
    matches!(
        inst.dst,
        Some(Loc::Magic(m)) if m.reaches_tmu()
            || matches!(m, Magic::Syncb | Magic::Sync | Magic::Syncu)
    ) || matches!(inst.sig, Sig::WrTmuc(_))
}

/// Whether `inst` reaches a peripheral: the TMU, the SFU, the VPM, the tile
/// buffer or a sync.
pub(super) fn peripheral(inst: &MInst) -> bool {
    sfu(inst) || queued(inst)
}

/// Whether `inst` reaches one that takes what it is given in turn: any but the SFU.
fn queued(inst: &MInst) -> bool {
    let tile = matches!(inst.dst, Some(Loc::Magic(Magic::Tlb | Magic::Tlbu)));
    let op = matches!(
        inst.op,
        Op::Add(AddOp::TmuWt | AddOp::LdVpmVIn | AddOp::StVpmV | AddOp::VpmWt)
    );
    starts_work(inst) || tile || op || matches!(inst.sig, Sig::LdTmu | Sig::LdTile(_))
}

/// Whether `inst` gives the TMU a lookup's data, coordinate or parameter,
/// issuing nothing.
pub(super) fn feeds_lookup(inst: &MInst) -> bool {
    matches!(inst.dst, Some(Loc::Magic(m)) if m == Magic::Tmud || Coordinate::of(m).is_some())
}

pub(super) fn sfu(inst: &MInst) -> bool {
    matches!(inst.op, Op::Add(op) if op.is_sfu())
}

/// The uniform it reads, if any.
pub(super) fn reads_uniform(inst: &MInst) -> Option<Uniform> {
    match inst.sig {
        Sig::LdUnif(uniform) | Sig::WrTmuc(uniform) => Some(uniform),
        Sig::LdTile(opening) => opening,
        _ => inst.uniform,
    }
}

/// The place an instruction writes or reads, where it is one that is followed: nothing
/// writes `-`.
fn place(loc: Loc) -> Option<usize> {
    match loc {
        Loc::Magic(Magic::R5rep) => place(Loc::Acc(5)),
        Loc::Acc(k) => Some(usize::from(k)),
        Loc::Rf(r) => Some(FILE + usize::from(r)),
        Loc::Magic(Magic::Nop) => None,
        Loc::Magic(m) => Some(MAGIC + usize::from(m as u8)),
        Loc::Temp(t) => Some(FIXED + t as usize),
    }
}

/// Whether an instruction keeps its order with every other such: one that gives a
/// peripheral its work or takes it in turn; the switch of threads that waits for it; rtop's,
/// which a `multop` sets for its `umul24`; or the lanes' coverage's, which an access and the
/// tile buffer take as it stands.
pub(super) fn ordered(inst: &MInst) -> bool {
    queued(inst)
        || inst.switches()
        || matches!(
            inst.op,
            Op::Mul(MulOp::MultOp | MulOp::UMul24) | Op::Add(AddOp::Msf | AddOp::SetMsf)
        )
}

/// The words a rotation waits after what wrote its operand, however it did: an
/// instruction writes its lanes four a clock, so the next would take the last
/// of them as they were into the first.
const ROTATED: u32 = 2;

/// What of a run so far reached one place: what wrote it last, and whether that was the
/// SFU; and the newest of its readers since.
#[derive(Copy, Clone, Default)]
struct Reached {
    writer: Option<(u32, bool)>,
    newest: Option<u32>,
}

/// Every place a program's runs read and write, of `temps` temporaries.
pub(super) struct Places<'t> {
    reached: Vec<Reached>,
    temps: &'t [TempInfo],
}

impl<'t> Places<'t> {
    pub(super) fn new(temps: &'t [TempInfo]) -> Result<Self, Refusal> {
        Ok(Self {
            reached: filled(FIXED + temps.len(), Reached::default())?,
            temps,
        })
    }

    fn at(&mut self, place: usize) -> Result<&mut Reached, Refusal> {
        self.reached.get_mut(place).ok_or(Refusal::Malformed)
    }

    /// Whether `inst` names a temporary that lives in accumulators alone.
    pub(super) fn brief(&self, inst: &MInst) -> bool {
        inst.reads().chain(inst.dst).any(|loc| {
            matches!(loc, Loc::Temp(t) if self.temps.get(t as usize)
                .is_some_and(|temp| temp.kept.briefly()))
        })
    }

    /// Forget what `run` reached.
    fn forget(&mut self, run: &[MInst]) -> Result<(), Refusal> {
        for inst in run {
            for at in inst.reads().chain(inst.dst).filter_map(place) {
                *self.at(at)? = Reached::default();
            }
        }
        Ok(())
    }
}

/// A run's dependences: each instruction's successors with the words they wait
/// after it, how many it waits on itself, and the first word it may run in
/// after what ran before the run.
pub(super) struct Graph {
    /// Each instruction's successors, from `first[i]` to `first[i + 1]`.
    first: Vec<u32>,
    successors: Vec<(u32, u32)>,
    pub(super) waits: Vec<u32>,
    pub(super) earliest: Vec<u32>,
    /// The last to write flag A.
    decides: Option<u32>,
}

impl Graph {
    /// The dependences of `run`, each on the last instruction that orders
    /// it: the last writer of each place it reads or writes, the readers
    /// since of each place it writes, and the last before it of the flag
    /// writers, of those that keep their order, and of those naming what lives in
    /// accumulators alone, which selection holds no more of at once than there are; and
    /// the first read of the tile buffer on all before it. The rest follow by
    /// transitivity, so the edges are linear in the run.
    pub(super) fn of(run: &[MInst], places: &mut Places<'_>) -> Result<Self, Refusal> {
        let len = u32::try_from(run.len()).map_err(|_| Refusal::Budget)?;
        let mut edges: Vec<(u32, u32, u32)> = Vec::new();
        // Each place's readers since its last write, newest first: a chain of
        // links, each a reader and the link before it.
        let mut reads: Vec<(u32, Option<u32>)> = Vec::new();
        let mut flag_writer: Option<u32> = None;
        let mut flag_readers: Vec<u32> = Vec::new();
        // The last ordered instruction, whether it configures a lookup, and whether it
        // switches threads.
        let mut last_ordered: Option<(u32, bool, bool)> = None;
        let mut last_brief = None;
        let mut reads_tile = false;
        let mut earliest = filled(run.len(), 0u32)?;
        for ((i, inst), soonest) in (0..len).zip(run).zip(&mut earliest) {
            let kept = inst.dst.filter(|_| inst.writes_partly());
            let write = inst.dst.and_then(place);
            // An SFU's result lands two instructions on: what reads or
            // overwrites it waits that long.
            let after = |(at, sfu): (u32, bool)| (at, if sfu { 2 } else { 1 });
            for p in inst.reads().chain(kept).filter_map(place) {
                if let Some(w) = places.at(p)?.writer {
                    let (at, latency) = after(w);
                    let latency = if inst.rotates() { ROTATED } else { latency };
                    push(&mut edges, (at, i, latency))?;
                } else if inst.rotates() {
                    // The word before the run may have written it.
                    *soonest = ROTATED - 1;
                }
            }
            if let Some(p) = write {
                let reached = *places.at(p)?;
                if let Some(w) = reached.writer {
                    let (at, latency) = after(w);
                    push(&mut edges, (at, i, latency))?;
                }
                let mut link = reached.newest;
                while let Some(at) = link {
                    let &(r, before) = reads.get(at as usize).ok_or(Refusal::Malformed)?;
                    push(&mut edges, (r, i, 0))?;
                    link = before;
                }
            }
            if inst.reads_flags() || inst.writes_flags() {
                if let Some(w) = flag_writer {
                    push(&mut edges, (w, i, 1))?;
                }
            }
            // What flag A tells of the lanes' coverage is so until that is narrowed.
            if inst.writes_flags() || inst.op == Op::Add(AddOp::SetMsf) {
                for &r in &flag_readers {
                    push(&mut edges, (r, i, 0))?;
                }
            }
            if ordered(inst) {
                // A switch takes no word, and what follows it may take the next: it is
                // raised among the words before it.
                let (configures, switches) = (matches!(inst.sig, Sig::WrTmuc(_)), inst.switches());
                let last = last_ordered.replace((i, configures, switches));
                if let Some((o, configured, switched)) = last {
                    let joins = switched || configured && feeds_lookup(inst);
                    push(&mut edges, (o, i, u32::from(!joins)))?;
                }
            }
            // From the first read of a pixel on, other threads wait for it, and nothing may
            // cross the lanes: all before it goes by then, but a uniform loaded for later.
            if matches!(inst.sig, Sig::LdTile(_)) && !core::mem::replace(&mut reads_tile, true) {
                for (before, inst) in (0..i).zip(run) {
                    if !matches!(inst.sig, Sig::LdUnif(_)) {
                        push(&mut edges, (before, i, 0))?;
                    }
                }
            }
            if places.brief(inst) {
                if let Some(b) = last_brief.replace(i) {
                    push(&mut edges, (b, i, 0))?;
                }
            }
            for p in inst.reads().chain(kept).filter_map(place) {
                let link = u32::try_from(reads.len()).map_err(|_| Refusal::Budget)?;
                let last = places.at(p)?.newest.replace(link);
                push(&mut reads, (i, last))?;
            }
            if let Some(p) = write {
                *places.at(p)? = Reached {
                    writer: Some((i, sfu(inst))),
                    newest: None,
                };
            }
            if inst.reads_flags() {
                push(&mut flag_readers, i)?;
            }
            if inst.writes_flags() {
                flag_writer = Some(i);
                flag_readers.clear();
            }
        }
        places.forget(run)?;
        Ok(Self {
            decides: flag_writer,
            ..Self::laid(earliest, &edges)?
        })
    }

    /// The dependences of instructions each `earliest` in its word, each of
    /// `edges` one's, another's that waits on it, and how long.
    fn laid(earliest: Vec<u32>, edges: &[(u32, u32, u32)]) -> Result<Self, Refusal> {
        let mut first = filled(earliest.len() + 1, 0u32)?;
        let mut waits = filled(earliest.len(), 0u32)?;
        for &(from, to, _) in edges {
            *first.get_mut(from as usize + 1).ok_or(Refusal::Malformed)? += 1;
            *waits.get_mut(to as usize).ok_or(Refusal::Malformed)? += 1;
        }
        for at in 1..first.len() {
            let before = first.get(at - 1).copied().unwrap_or(0);
            if let Some(slot) = first.get_mut(at) {
                *slot += before;
            }
        }
        let mut fill = first.clone();
        let mut successors = filled(edges.len(), (0u32, 0u32))?;
        for &(from, to, latency) in edges {
            let slot = fill.get_mut(from as usize).ok_or(Refusal::Malformed)?;
            *successors
                .get_mut(*slot as usize)
                .ok_or(Refusal::Malformed)? = (to, latency);
            *slot += 1;
        }
        Ok(Self {
            first,
            successors,
            waits,
            earliest,
            decides: None,
        })
    }

    /// How many words before the run's end each instruction runs at the latest: as many as
    /// what follows it waits, each on the last. A branch at its end is decided before the
    /// words that ride its delay slots.
    pub(super) fn heights(&self) -> Result<Vec<u32>, Refusal> {
        let len = self.first.len().saturating_sub(1);
        let mut heights = filled(len, 1u32)?;
        for i in (0..len).rev() {
            let at = u32::try_from(i).map_err(|_| Refusal::Budget)?;
            let after = self
                .successors(at)
                .iter()
                .map(|&(next, latency)| latency + heights.get(next as usize).copied().unwrap_or(0));
            let least = if self.decides == Some(at) {
                1 + BRANCH_SLOTS
            } else {
                1
            };
            let height = after.max().unwrap_or(1).max(least);
            *heights.get_mut(i).ok_or(Refusal::Malformed)? = height;
        }
        Ok(heights)
    }

    pub(super) fn successors(&self, i: u32) -> &[(u32, u32)] {
        let from = self.first.get(i as usize).copied().unwrap_or(0) as usize;
        let to = self.first.get(i as usize + 1).copied().unwrap_or(0) as usize;
        self.successors.get(from..to).unwrap_or(&[])
    }
}
