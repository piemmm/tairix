//! What runs beside what: the lines each piece of work the GPU was given
//! reaches, and those the CPU does while the driver has not yet taken its
//! answer. A line one writes and another reaches while both are in hand is a
//! breach whichever the model ran first, since the hardware may run them the
//! other way about.

use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::{Queue, QUEUES};

/// A line, by its domain and number.
pub(super) type Line = (u64, u64);

/// The lines a piece of work reaches: those it writes apart from those it only
/// reads.
#[derive(Default)]
pub(super) struct Lines {
    read: BTreeSet<Line>,
    written: BTreeSet<Line>,
    /// The last run of lines noted, and whether as written: most accesses are
    /// to it again.
    last: Option<(Line, Line, bool)>,
}

impl Lines {
    /// Note the lines from `first` to `last` of one domain, `written` or read.
    pub(super) fn note(&mut self, (first, last): (Line, Line), written: bool) {
        let held = |&(from, to, wrote): &(Line, Line, bool)| {
            from <= first && last <= to && (wrote || !written)
        };
        if self.last.as_ref().is_some_and(held) {
            return;
        }
        self.last = Some((first, last, written));
        let set = if written {
            &mut self.written
        } else {
            &mut self.read
        };
        set.extend((first.1..=last.1).map(|line| (first.0, line)));
    }

    /// Whether one of it and `other` writes a line both reach.
    fn meets(&self, other: &Self) -> bool {
        let share = |a: &BTreeSet<Line>, b: &BTreeSet<Line>| {
            let (few, many) = if a.len() <= b.len() { (a, b) } else { (b, a) };
            few.iter().any(|line| many.contains(line))
        };
        share(&self.written, &other.written)
            || share(&self.written, &other.read)
            || share(&self.read, &other.written)
    }
}

/// A piece of work in hand: given to the GPU, its answer not yet taken.
struct Alive {
    /// The queue it was given on.
    queue: Queue,
    /// The lines it reached, once it has run.
    ran: Option<Arc<Lines>>,
    /// Those the CPU has while it is in hand and has not run.
    cpu: Lines,
    /// Those of the work that was in hand beside it and is no longer.
    ended: Vec<Arc<Lines>>,
    /// Those the CPU had written since the caches it started on were invalidated.
    unseen: Vec<(Line, Line)>,
}

/// What a piece of work that has run to its end met.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Met {
    /// A line it reached was reached by something beside it, the CPU among it,
    /// either writing it.
    pub(super) beside: bool,
    /// A line it read was written by the CPU after the caches it started on were
    /// last invalidated.
    pub(super) stale: bool,
}

/// The work in hand.
#[derive(Default)]
pub(super) struct Beside {
    alive: Vec<Alive>,
    /// What the piece each queue has run part of has reached: one waiting for
    /// memory runs on once others have run.
    running: [Lines; QUEUES.len()],
}

impl Beside {
    /// Work is given on `queue`, the CPU having written the lines `unseen` since the
    /// caches were invalidated.
    pub(super) fn give(&mut self, queue: Queue, unseen: Vec<(Line, Line)>) {
        self.alive.push(Alive {
            queue,
            ran: None,
            cpu: Lines::default(),
            ended: Vec::new(),
            unseen,
        });
    }

    /// Whether work given on `queue` is in hand.
    pub(super) fn holds(&self, queue: Queue) -> bool {
        self.alive.iter().any(|work| work.queue == queue)
    }

    /// Note lines the piece `queue` runs reaches.
    pub(super) fn note(&mut self, queue: Queue, lines: (Line, Line), written: bool) {
        self.running[queue as usize].note(lines, written);
    }

    /// Note lines the CPU reaches, answering whether work that has run and is
    /// still in hand reached one of them, either writing it.
    pub(super) fn cpu(&mut self, lines: (Line, Line), written: bool) -> bool {
        let mut touched = Lines::default();
        touched.note(lines, written);
        let mut met = false;
        for work in &mut self.alive {
            match &work.ran {
                Some(ran) => met |= ran.meets(&touched),
                None => work.cpu.note(lines, written),
            }
        }
        met
    }

    /// The oldest work not yet run of `queue` has run as far as it goes for now,
    /// wholly where it `ends`: what it met.
    pub(super) fn run(&mut self, queue: Queue, ends: bool) -> Met {
        if !ends {
            return Met::default();
        }
        let lines = Arc::new(core::mem::take(&mut self.running[queue as usize]));
        let Some(at) = self
            .alive
            .iter()
            .position(|work| work.queue == queue && work.ran.is_none())
        else {
            return Met::default();
        };
        let met = self.alive.iter().enumerate().any(|(other, work)| {
            other != at && work.ran.as_ref().is_some_and(|ran| ran.meets(&lines))
        });
        let work = &mut self.alive[at];
        let beside =
            met || work.cpu.meets(&lines) || work.ended.iter().any(|held| held.meets(&lines));
        let read = |&(first, last): &(Line, Line)| lines.read.range(first..=last).next().is_some();
        let stale = work.unseen.iter().any(read);
        work.ran = Some(lines);
        Met { beside, stale }
    }

    /// The driver gives the work of `queue` waiting for it more memory: what
    /// ended by now, and what the CPU has done, came before what it runs on with.
    /// Answers whether any of that reached a line it has reached so far, either
    /// writing it.
    pub(super) fn resume(&mut self, queue: Queue) -> bool {
        let waits = |work: &&mut Alive| work.queue == queue && work.ran.is_none();
        let Some(work) = self.alive.iter_mut().find(waits) else {
            return false;
        };
        let so_far = &self.running[queue as usize];
        let (cpu, ended) = (
            core::mem::take(&mut work.cpu),
            core::mem::take(&mut work.ended),
        );
        cpu.meets(so_far) || ended.iter().any(|held| held.meets(so_far))
    }

    /// The driver took the answer of the oldest work run on `queue`.
    pub(super) fn take(&mut self, queue: Queue) {
        let ran = |work: &Alive| work.queue == queue && work.ran.is_some();
        let Some(at) = self.alive.iter().position(ran) else {
            return;
        };
        let ended = self.alive.remove(at);
        for work in self.alive.iter_mut().filter(|work| work.ran.is_none()) {
            work.ended.extend(ended.ran.clone());
        }
    }

    /// The GPU was reset: nothing is in hand.
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Queue::{Binner, Dispatcher, Renderer};

    const fn line(at: u64) -> (Line, Line) {
        ((1, at), (1, at))
    }

    /// What a piece of work with nothing beside it meets.
    const ALONE: Met = Met {
        beside: false,
        stale: false,
    };

    /// Work reads what the CPU wrote only through caches invalidated since: a line it
    /// reads of those written after is stale, one it writes or never reaches is not.
    #[test]
    fn work_is_stale_where_it_reads_a_line_written_since_its_caches_were_fresh() {
        for (reads, writes, stale) in [
            (&[7][..], &[][..], true),
            (&[3, 5, 9], &[], true),
            (&[3, 4, 10], &[7], false),
            (&[], &[5, 6, 7], false),
        ] {
            let mut beside = Beside::default();
            beside.give(Renderer, alloc::vec![((1, 5), (1, 9)), line(20)]);
            for (lines, written) in [(reads, false), (writes, true)] {
                for &at in lines {
                    beside.note(Renderer, line(at), written);
                }
            }
            let met = Met {
                beside: false,
                stale,
            };
            assert_eq!(beside.run(Renderer, true), met, "{reads:?} {writes:?}");
        }
    }

    /// Two pieces of work meet at a line either writes, however many others they
    /// reach, and not at one both only read or in another domain.
    #[test]
    fn work_meets_where_either_writes_a_line_both_reach() {
        for (one, other, meets) in [
            (true, true, true),
            (true, false, true),
            (false, true, true),
            (false, false, false),
        ] {
            let mut beside = Beside::default();
            beside.give(Renderer, Vec::new());
            beside.give(Binner, Vec::new());
            beside.note(Renderer, ((1, 3), (1, 40)), false);
            beside.note(Renderer, line(7), one);
            assert_eq!(beside.run(Renderer, true), ALONE, "alone yet");
            beside.note(Binner, line(7), other);
            beside.note(Binner, ((2, 0), (2, 40)), true);
            assert_eq!(beside.run(Binner, true).beside, meets, "{one} {other}");
        }
    }

    /// Work whose answer was taken is beside what was in hand with it, and not
    /// what was given after.
    #[test]
    fn work_taken_is_beside_what_was_in_hand_with_it_alone() {
        for before in [true, false] {
            let mut beside = Beside::default();
            beside.give(Renderer, Vec::new());
            if before {
                beside.give(Binner, Vec::new());
            }
            beside.note(Renderer, line(7), true);
            assert_eq!(beside.run(Renderer, true), ALONE);
            beside.take(Renderer);
            assert!(!beside.holds(Renderer));
            if !before {
                beside.give(Binner, Vec::new());
            }
            beside.note(Binner, line(7), false);
            assert_eq!(beside.run(Binner, true).beside, before);
        }
    }

    /// Work given memory it waited for runs on with it after what had ended by
    /// then, and after what the CPU had done; what it reached before was beside
    /// them, and what is in hand still is beside all of it.
    #[test]
    fn work_given_memory_runs_on_after_what_ended_before() {
        for (early, late, cpu_early, taken_first) in [
            (false, false, false, true),
            (false, true, false, true),
            (true, false, false, true),
            (false, false, true, true),
            (false, true, false, false),
        ] {
            let mut beside = Beside::default();
            beside.give(Renderer, Vec::new());
            beside.give(Binner, Vec::new());
            beside.note(Binner, line(if early { 7 } else { 1 }), true);
            assert_eq!(beside.run(Binner, false), ALONE, "it waits");
            beside.note(Renderer, line(7), false);
            assert_eq!(
                beside.run(Renderer, true),
                ALONE,
                "beside what has not ended"
            );
            if taken_first {
                beside.take(Renderer);
            }
            assert!(!beside.cpu(line(if cpu_early { 1 } else { 9 }), true));
            let met = beside.resume(Binner);
            assert_eq!(met, (early && taken_first) || cpu_early);
            if !taken_first {
                beside.take(Renderer);
            }
            beside.note(Binner, line(if late { 7 } else { 2 }), true);
            beside.note(Binner, line(9), true);
            assert_eq!(beside.run(Binner, true).beside, late && !taken_first);
        }
    }

    /// What a piece of work waiting for memory reached stays its own while
    /// another queue's runs to its end.
    #[test]
    fn a_waiting_queue_s_lines_are_its_own() {
        let mut beside = Beside::default();
        beside.give(Binner, Vec::new());
        beside.give(Dispatcher, Vec::new());
        beside.note(Binner, line(7), true);
        assert_eq!(beside.run(Binner, false), ALONE, "not to its end");
        beside.note(Dispatcher, line(8), true);
        assert_eq!(beside.run(Dispatcher, true), ALONE);
        assert!(!beside.cpu(line(7), false), "it has not run to its end");
        assert!(beside.cpu(line(8), false), "the other's own");
        beside.note(Binner, line(9), true);
        assert!(
            beside.run(Binner, true).beside,
            "the CPU read a line it wrote"
        );
    }
}
