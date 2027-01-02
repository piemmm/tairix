//! The requests waiting for a worker, and whose a worker begins next: clients have their
//! turns, and none of them every worker.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use tairix_abi::ProcId;

/// How many of the workers may be on the requests of one client, or on those that may take
/// long, at once.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct Shares {
    /// On one client's, and on every client's that may take long.
    most: usize,
    /// On those of one client's that may take long.
    long: usize,
}

impl Shares {
    /// Of `workers`, a quarter, and at least one where there are two, is kept from any one
    /// client and from what takes long; and half of what takes long may be one client's.
    fn of(workers: usize) -> Self {
        let most = (workers - workers.div_ceil(4)).max(1);
        Self {
            most,
            long: most.div_ceil(2),
        }
    }
}

/// A request a worker began, until it is [`Requests::done`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Begun {
    client: ProcId,
    long: bool,
}

/// Requests of one kind: those waiting, oldest first, each with when it came; and how many
/// workers are on one.
struct Kind<T> {
    waiting: VecDeque<(u64, T)>,
    begun: usize,
}

impl<T> Kind<T> {
    const fn new() -> Self {
        Self {
            waiting: VecDeque::new(),
            begun: 0,
        }
    }

    /// When the oldest waiting came.
    fn oldest(&self) -> Option<u64> {
        self.waiting.front().map(|&(came, _)| came)
    }
}

/// One client's requests.
struct Line<T> {
    client: ProcId,
    brief: Kind<T>,
    long: Kind<T>,
    /// When a worker last began one, or else when it first asked: no newcomer goes before
    /// one that has waited longer for its turn.
    turn: u64,
    /// Whether the client is gone: its line goes once no worker is on a request of its.
    gone: bool,
}

impl<T> Line<T> {
    fn kind(&mut self, long: bool) -> &mut Kind<T> {
        if long {
            &mut self.long
        } else {
            &mut self.brief
        }
    }

    const fn begun(&self) -> usize {
        self.brief.begun + self.long.begun
    }
}

/// What every client asks of the workers.
pub(crate) struct Requests<T> {
    /// By client, ascending: one each since it first asked, so a turn is remembered.
    lines: Vec<Line<T>>,
    shares: Shares,
    /// How many workers are on requests that may take long.
    long: usize,
    /// Counts the requests as they come and the turns as they are had.
    clock: u64,
}

impl<T> Default for Requests<T> {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            shares: Shares::default(),
            long: 0,
            clock: 0,
        }
    }
}

impl<T> Requests<T> {
    /// Share `workers` among the clients from now on.
    pub(crate) fn share(&mut self, workers: usize) {
        self.shares = Shares::of(workers);
    }

    /// `request` of `client`'s left to wait, `long` where it may take long: handed back
    /// where there is no memory to hold it.
    pub(crate) fn push(&mut self, client: ProcId, long: bool, request: T) -> Result<(), T> {
        let found = self.find(client);
        if let Err(at) = found {
            if self.lines.try_reserve(1).is_err() {
                return Err(request);
            }
            let line = Line {
                client,
                brief: Kind::new(),
                long: Kind::new(),
                turn: self.clock,
                gone: false,
            };
            self.lines.insert(at, line);
        }
        let (Ok(at) | Err(at)) = found;
        let Some(line) = self.lines.get_mut(at) else {
            return Err(request);
        };
        let waiting = &mut line.kind(long).waiting;
        if waiting.try_reserve(1).is_err() {
            return Err(request);
        }
        waiting.push_back((self.clock, request));
        line.gone = false;
        self.clock += 1;
        Ok(())
    }

    /// The request a worker begins next, where there is one it may: the oldest it may begin
    /// of the client whose last turn was longest ago. So however many one client has
    /// waiting, and however long those begun for another take, its next waits for no more
    /// than a turn of each.
    pub(crate) fn begin(&mut self) -> Option<(Begun, T)> {
        let (at, long) = self.next()?;
        let turn = self.clock;
        let line = self.lines.get_mut(at)?;
        let kind = line.kind(long);
        let (_, request) = kind.waiting.pop_front()?;
        kind.begun += 1;
        line.turn = turn;
        let client = line.client;
        self.clock += 1;
        self.long += usize::from(long);
        Some((Begun { client, long }, request))
    }

    /// Whether a request waits that a worker may begin.
    pub(crate) fn ready(&self) -> bool {
        self.next().is_some()
    }

    /// Whose line the next to begin is at the front of, and whether it may take long.
    fn next(&self) -> Option<(usize, bool)> {
        let full = self.long >= self.shares.most;
        let mut next: Option<(u64, usize, bool)> = None;
        for (at, line) in self.lines.iter().enumerate() {
            if line.begun() >= self.shares.most
                || next.is_some_and(|(longest, ..)| longest <= line.turn)
            {
                continue;
            }
            let shared = full || line.long.begun >= self.shares.long;
            let long = line.long.oldest().filter(|_| !shared);
            let brief = line.brief.oldest();
            if let Some(oldest) = long.into_iter().chain(brief).min() {
                next = Some((line.turn, at, long == Some(oldest)));
            }
        }
        next.map(|(_, at, long)| (at, long))
    }

    /// The worker that began `begun` is done with it.
    pub(crate) fn done(&mut self, begun: Begun) {
        let Ok(at) = self.find(begun.client) else {
            return;
        };
        let Some(line) = self.lines.get_mut(at) else {
            return;
        };
        line.kind(begun.long).begun -= 1;
        self.long -= usize::from(begun.long);
        if line.gone && line.begun() == 0 {
            self.lines.remove(at);
        }
    }

    /// `client` is gone: its requests no worker has begun, taken from it.
    pub(crate) fn leave(&mut self, client: ProcId) -> impl Iterator<Item = T> + use<T> {
        let mut left = [VecDeque::new(), VecDeque::new()];
        if let Ok(at) = self.find(client) {
            if let Some(line) = self.lines.get_mut(at) {
                left = [&mut line.brief, &mut line.long]
                    .map(|kind| core::mem::take(&mut kind.waiting));
                line.gone = true;
                if line.begun() == 0 {
                    self.lines.remove(at);
                }
            }
        }
        left.into_iter().flatten().map(|(_, request)| request)
    }

    /// Where `client`'s line is, or would be.
    fn find(&self, client: ProcId) -> Result<usize, usize> {
        self.lines.binary_search_by_key(&client, |line| line.client)
    }
}

#[cfg(test)]
#[path = "requests_tests.rs"]
mod tests;
