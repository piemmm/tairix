//! The front end's side of the session's debugger: what it asked of the
//! probe, mirrored so that it never sends what the probe would refuse, and
//! believes a report only where the worker could have sent it.

use alloc::vec::Vec;

use tairix_riscos_kernel::probe::session::{Breakpoint, Look, Request, MOST_BREAKPOINTS};

use super::Unbelievable;
use crate::protocol::{Said, DEBUG_MOST};

/// The debugger as the front end has asked for it.
#[derive(PartialEq, Eq, Debug, Default)]
pub(super) struct Debugger {
    attached: bool,
    /// The detaches sent and not yet told taken: what the worker says while
    /// any is outstanding is of a probe taken off, and dropped.
    detaching: u32,
    stopped: bool,
    /// A break was sent and no stop has been told since.
    breaking: bool,
    breakpoints: Vec<Breakpoint>,
    /// The look sent and not answered.
    look: Option<Look>,
    /// The requests sent, and those the worker has told taken, modulo 2³².
    sent: u32,
    taken: u32,
}

impl Debugger {
    /// Whether `request` may be sent, noted where it may: one the probe
    /// would refuse never is, nor one past the room the worker keeps for
    /// requests not yet taken, nor an attach the front end has no room to
    /// mirror the breakpoints of. The last of that room is kept for a
    /// detach, so a probe that is on can always be taken off.
    pub(super) fn ask(&mut self, request: Request) -> bool {
        let room = if matches!(request, Request::Detach) {
            DEBUG_MOST
        } else {
            DEBUG_MOST - 1
        };
        let sendable = self.outstanding() < room && self.allows(request);
        if sendable {
            self.sent = self.sent.wrapping_add(1);
        }
        sendable
    }

    /// The requests sent and not yet told taken.
    fn outstanding(&self) -> usize {
        usize::try_from(self.sent.wrapping_sub(self.taken)).unwrap_or(usize::MAX)
    }

    /// Whether the probe takes `request` as the front end mirrors it, noted
    /// where it does.
    fn allows(&mut self, request: Request) -> bool {
        match request {
            Request::Attach => {
                if self.attached || self.breakpoints.try_reserve(MOST_BREAKPOINTS).is_err() {
                    return false;
                }
                self.attached = true;
                self.stopped = false;
            }
            Request::Detach => {
                if !self.attached {
                    return false;
                }
                self.attached = false;
                self.detaching = self.detaching.saturating_add(1);
                self.stopped = false;
                self.breaking = false;
                self.look = None;
                self.breakpoints.clear();
            }
            _ if !self.attached => return false,
            Request::Add(set) => {
                if !set.valid()
                    || self.breakpoints.contains(&set)
                    || self.breakpoints.len() >= MOST_BREAKPOINTS
                {
                    return false;
                }
                self.breakpoints.push(set);
            }
            Request::Remove(set) => {
                let Some(place) = self.breakpoints.iter().position(|held| *held == set) else {
                    return false;
                };
                self.breakpoints.remove(place);
            }
            Request::Break => {
                if self.in_hand(request) {
                    return false;
                }
                self.breaking = true;
            }
            Request::Go(_) => {
                if !self.stopped {
                    return false;
                }
                self.stopped = false;
            }
            Request::Look(look) => {
                if self.look.is_some() || !look.valid() {
                    return false;
                }
                self.look = Some(look);
            }
        }
        true
    }

    /// Whether `request` is in hand already, so neither sent nor refused: a
    /// break while one is out or the session stands stopped.
    pub(super) const fn in_hand(&self, request: Request) -> bool {
        matches!(request, Request::Break) && (self.breaking || self.stopped)
    }

    /// Whether the session stands stopped, as the worker last said.
    pub(super) const fn stopped(&self) -> bool {
        self.stopped
    }

    /// Whether the probe is on, as asked, and no report of one taken off can
    /// still come.
    pub(super) const fn attached(&self) -> bool {
        self.attached && self.detaching == 0
    }

    /// The breakpoints held, as asked.
    pub(super) fn breakpoints(&self) -> &[Breakpoint] {
        &self.breakpoints
    }

    /// Whether `said` is a report the worker could have sent: one made of a
    /// probe since taken off passes, changing nothing.
    pub(super) fn believe(&mut self, said: &Said<'_>) -> Result<(), Unbelievable> {
        match said {
            Said::Taken(taken) => {
                let more = taken.wrapping_sub(self.taken);
                if !usize::try_from(more).is_ok_and(|more| more <= self.outstanding()) {
                    return Err(Unbelievable("more debugger requests taken than sent"));
                }
                self.taken = *taken;
                Ok(())
            }
            Said::Detached if self.detaching > 0 => {
                self.detaching -= 1;
                Ok(())
            }
            Said::Detached => Err(Unbelievable("a debugger detached that was not asked to")),
            _ if self.detaching > 0 => Ok(()),
            Said::Stopped { .. } if !self.attached => {
                Err(Unbelievable("a stop with no debugger attached"))
            }
            Said::Stopped { .. } if self.stopped => {
                Err(Unbelievable("a stop of a session already stopped"))
            }
            Said::Stopped { .. } => {
                self.stopped = true;
                self.breaking = false;
                Ok(())
            }
            Said::Seen(answer) => {
                let Some(look) = self.look.filter(|look| look.number == answer.number) else {
                    return Err(Unbelievable("an answer to no look"));
                };
                let after = answer.count - answer.before;
                if answer.before > look.lines.0
                    || after > look.lines.1
                    || answer.memory.len() > usize::from(look.bytes)
                    || answer.stack().count() > usize::from(look.stack)
                {
                    return Err(Unbelievable("an answer larger than its look"));
                }
                self.look = None;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
#[path = "debug_tests.rs"]
mod tests;
