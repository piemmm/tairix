//! Workers told to end, reaped once the kernel reports each exited: each is a
//! child member of its owner's wait-set until then, so an owner that answers
//! a person never waits for a worker's teardown.

use alloc::vec::Vec;

use tairix_abi::{Errno, Reap};

/// The children a [`Reaping`] watches and reaps.
pub trait Children {
    /// Watch child `pid`, reported as `token` once it has exited.
    ///
    /// # Errors
    ///
    /// The wait-set's typed refusal; nothing was added.
    fn watch(&mut self, pid: i64, token: u64) -> Result<(), Errno>;

    /// Stop watching child `pid`.
    fn unwatch(&mut self, pid: i64, token: u64);

    /// Reap child `pid` without blocking.
    fn try_reap(&mut self, pid: i64) -> Reap;
}

/// Workers taken to reap, each watched until it has exited.
pub struct Reaping<C: Children> {
    children: C,
    token: u64,
    exiting: Vec<i64>,
}

impl<C: Children> Reaping<C> {
    /// Workers reaped through `children`, each reported as `token` once it
    /// has exited.
    #[must_use]
    pub const fn new(children: C, token: u64) -> Self {
        Self {
            children,
            token,
            exiting: Vec::new(),
        }
    }

    /// Watch `pid`, already told to end, until it has exited.
    ///
    /// # Errors
    ///
    /// Why it cannot be watched; nothing is kept of it, so its owner waits
    /// for it instead. A child of a sandbox spawn is reported only to a wait
    /// naming its pid, so one dropped here would never be reaped.
    pub fn take(&mut self, pid: i64) -> Result<(), Errno> {
        self.exiting
            .try_reserve(1)
            .map_err(|_| Errno::OutOfMemory)?;
        self.children.watch(pid, self.token)?;
        self.exiting.push(pid);
        Ok(())
    }

    /// Reap every worker taken that has exited, and stop watching it.
    pub fn collect(&mut self) {
        let (children, token) = (&mut self.children, self.token);
        self.exiting.retain(|&pid| {
            if children.try_reap(pid) == Reap::Running {
                return true;
            }
            children.unwatch(pid, token);
            false
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernel's side: which children are watched, how each stands, and
    /// whether a watch is refused.
    #[derive(Default)]
    struct Kernel {
        watched: Vec<(i64, u64)>,
        exited: Vec<i64>,
        reaped: Vec<i64>,
        refuse: bool,
    }

    impl Children for Kernel {
        fn watch(&mut self, pid: i64, token: u64) -> Result<(), Errno> {
            if self.refuse {
                return Err(Errno::OutOfMemory);
            }
            self.watched.push((pid, token));
            Ok(())
        }

        fn unwatch(&mut self, pid: i64, token: u64) {
            self.watched.retain(|&member| member != (pid, token));
        }

        fn try_reap(&mut self, pid: i64) -> Reap {
            if self.reaped.contains(&pid) {
                Reap::Gone
            } else if self.exited.contains(&pid) {
                self.reaped.push(pid);
                Reap::Exited(0)
            } else {
                Reap::Running
            }
        }
    }

    #[test]
    fn a_worker_taken_is_watched_until_it_exits_then_reaped_and_unwatched() {
        let mut reaping = Reaping::new(Kernel::default(), 31);
        assert_eq!(reaping.take(7), Ok(()));
        assert_eq!(reaping.take(8), Ok(()));
        assert_eq!(reaping.children.watched, [(7, 31), (8, 31)]);
        reaping.collect();
        assert!(reaping.children.reaped.is_empty(), "neither has exited");
        reaping.children.exited.push(8);
        reaping.collect();
        assert_eq!(reaping.children.reaped, [8]);
        assert_eq!(reaping.children.watched, [(7, 31)], "the one running");
        reaping.children.exited.push(7);
        reaping.collect();
        assert_eq!(reaping.children.reaped, [8, 7]);
        assert!(reaping.children.watched.is_empty());
        assert!(reaping.exiting.is_empty(), "nothing left to reap");
    }

    #[test]
    fn a_worker_reaped_elsewhere_is_no_longer_watched() {
        let mut reaping = Reaping::new(Kernel::default(), 31);
        assert_eq!(reaping.take(7), Ok(()));
        reaping.children.reaped.push(7);
        reaping.collect();
        assert!(reaping.children.watched.is_empty());
        assert!(reaping.exiting.is_empty());
    }

    #[test]
    fn a_worker_that_cannot_be_watched_is_refused_and_kept_by_nothing() {
        let mut reaping = Reaping::new(
            Kernel {
                refuse: true,
                ..Kernel::default()
            },
            31,
        );
        assert_eq!(reaping.take(7), Err(Errno::OutOfMemory));
        assert!(reaping.exiting.is_empty(), "its owner waits for it");
        let mut kernel = Kernel::default();
        kernel.watched.reserve(1);
        let mut reaping = Reaping::new(kernel, 31);
        assert_eq!(
            tairix_fuzzseed::meter::refusing_after(0, || reaping.take(7)),
            Err(Errno::OutOfMemory)
        );
        assert!(
            reaping.children.watched.is_empty(),
            "nothing watched for a worker it has no room to reap"
        );
    }
}
