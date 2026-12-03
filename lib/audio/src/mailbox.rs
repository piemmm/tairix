//! A stream's notify mailbox as a program holds it: bound for the stream and
//! admitted to the audio service, and watched on the program's wait-set for
//! as long as its notices are to wake it. The live transport makes the
//! kernel's calls; what is decided is here, where it is tested.

use alloc::vec::Vec;

use tairix_abi::waitset::WaitSetOp;
use tairix_abi::Errno;

/// The kernel's calls a stream's mailbox is held through.
pub(crate) trait Mailboxes {
    /// Bind `port`.
    fn bind(&mut self, port: u64) -> Result<(), Errno>;
    /// Admit the audio service, its one sender, to `port`.
    fn admit(&mut self, port: u64) -> Result<(), Errno>;
    /// Let go of `port`, and what waits in it.
    fn unbind(&mut self, port: u64) -> Result<(), Errno>;
    /// Add `port` to wait-set `set` under `token`, or take it out.
    fn watch(&mut self, set: u64, op: WaitSetOp, port: u64, token: u64) -> Result<(), Errno>;
}

/// The mailboxes a transport has bound, each admitted to the audio service.
pub(crate) struct Bound {
    ports: Vec<u64>,
}

impl Bound {
    pub(crate) const fn new() -> Self {
        Self { ports: Vec::new() }
    }

    /// Whether `port` is one this transport bound.
    pub(crate) fn holds(&self, port: u64) -> bool {
        self.ports.contains(&port)
    }

    /// `port` bound and admitted, unless it is already.
    ///
    /// # Errors
    ///
    /// The kernel's refusal, [`Errno::OutOfMemory`] recording it. A port
    /// bound but refused admission is let go again: the service hands this
    /// program's next stream the same mailbox, which a port left bound would
    /// refuse.
    pub(crate) fn adopt(&mut self, port: u64, kernel: &mut impl Mailboxes) -> Result<(), Errno> {
        if self.holds(port) {
            return Ok(());
        }
        self.ports.try_reserve(1).map_err(|_| Errno::OutOfMemory)?;
        kernel.bind(port)?;
        if let Err(refused) = kernel.admit(port) {
            let _ = kernel.unbind(port);
            return Err(refused);
        }
        self.ports.push(port);
        Ok(())
    }

    /// `port` let go, where this transport bound it: whether it had.
    ///
    /// # Errors
    ///
    /// The kernel's refusal to unbind it; it is no longer held either way.
    pub(crate) fn release(
        &mut self,
        port: u64,
        kernel: &mut impl Mailboxes,
    ) -> Result<bool, Errno> {
        let Some(at) = self.ports.iter().position(|&held| held == port) else {
            return Ok(false);
        };
        self.ports.swap_remove(at);
        kernel.unbind(port).map(|()| true)
    }
}

/// The wait-set a stream's notices wake, and the token they wake it under.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Wakes {
    /// The program's wait-set.
    pub set: u64,
    /// The token its notices wake the set under.
    pub token: u64,
}

/// What paces a program writing a playback stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pace {
    /// Its notices, which wake it to write: unwatched, nothing would.
    Notices,
    /// A clock of its own: unwatched, the stream plays on as it is written.
    Clock,
}

/// Whether a stream's mailbox wakes its program: the port, what its notices
/// wake, what paces the program, whether they are watched now, the change
/// the kernel refused while it is still wanted, and whether a refusal has
/// been said since the kernel last made one.
pub(crate) struct Watched {
    port: u64,
    wakes: Wakes,
    pace: Pace,
    watching: bool,
    refused: Option<bool>,
    said: bool,
}

/// What became of a change to a mailbox's watch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Watch {
    /// As asked: whether its notices were resting and are watched now, so
    /// what came meanwhile is to be taken.
    Done(bool),
    /// The kernel refused, the stream playing on as it was: to be said, as
    /// the first refusal since it last made a change.
    Unchanged(Errno),
    /// Refused, said already: not asked again until another change is
    /// wanted in between.
    StillUnchanged,
    /// The kernel refused to watch the notices of a stream whose program
    /// writes it only as they wake it, so nothing would: it is to be let go.
    Deaf(Errno),
}

impl Watched {
    /// `port`'s notices, resting, to wake `wakes` once they are watched, for
    /// a program paced by `pace`.
    pub(crate) const fn new(port: u64, wakes: Wakes, pace: Pace) -> Self {
        Self {
            port,
            wakes,
            pace,
            watching: false,
            refused: None,
            said: false,
        }
    }

    /// Its notices watched, or set aside to wake nobody, asking the kernel
    /// nothing where they are as asked already, nor a change it refused while
    /// that change is still the one wanted.
    pub(crate) fn set_listening(&mut self, kernel: &mut impl Mailboxes, listening: bool) -> Watch {
        if self.watching == listening {
            self.refused = None;
            return Watch::Done(false);
        }
        if self.refused == Some(listening) {
            return Watch::StillUnchanged;
        }
        match self.change(kernel, listening) {
            Ok(()) => {
                self.refused = None;
                self.said = false;
                Watch::Done(listening)
            }
            Err(err) if listening && self.pace == Pace::Notices => Watch::Deaf(err),
            Err(err) => {
                self.refused = Some(listening);
                if core::mem::replace(&mut self.said, true) {
                    Watch::StillUnchanged
                } else {
                    Watch::Unchanged(err)
                }
            }
        }
    }

    /// Its notices set aside for good, as its stream is let go.
    ///
    /// # Errors
    ///
    /// The kernel's refusal, said whatever was said before: the program's
    /// wait-set keeps a mailbox the next stream may be given.
    pub(crate) fn stop(&mut self, kernel: &mut impl Mailboxes) -> Result<(), Errno> {
        if self.watching {
            self.change(kernel, false)?;
        }
        Ok(())
    }

    fn change(&mut self, kernel: &mut impl Mailboxes, listening: bool) -> Result<(), Errno> {
        let op = if listening {
            WaitSetOp::Add
        } else {
            WaitSetOp::Del
        };
        kernel.watch(self.wakes.set, op, self.port, self.wakes.token)?;
        self.watching = listening;
        Ok(())
    }

    /// Whether its notices are watched.
    #[cfg(test)]
    pub(crate) const fn listening(&self) -> bool {
        self.watching
    }
}

#[cfg(test)]
#[path = "mailbox_tests.rs"]
mod tests;
