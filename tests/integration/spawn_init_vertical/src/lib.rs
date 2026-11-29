//! The spawn-init vertical (`plans/SPAWN.md` SP3), on every port: the
//! production boot spawns PID 1 and PID 1 reaches user mode, the kernel
//! dispatching a syscall it makes.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

use core::sync::atomic::{AtomicU8, Ordering};

use tairix_itest_boot_chassis::{NoFailure, Stream, Verdict, Witness};
use tairix_itest_witness::SYSCALL_INVOKED;
use tairix_kernel_core::AuditEvent;
use tairix_log::Event;

/// Passes on the first syscall dispatched after PID 1's spawn: PID 1 is the
/// first process, so that syscall is its own, and none before the spawn can
/// be.
pub struct SpawnInit {
    seen: AtomicU8,
}

/// No spawn seen yet.
const UNSPAWNED: u8 = 0;
/// PID 1 spawned, no syscall since.
const SPAWNED: u8 = 1;
/// A syscall dispatched after the spawn.
const DISPATCHED: u8 = 2;

impl SpawnInit {
    /// Nothing seen yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            seen: AtomicU8::new(UNSPAWNED),
        }
    }

    /// Move from `from` to `to`, answering whether this record did.
    fn advance(&self, from: u8, to: u8) -> bool {
        self.seen
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

impl Default for SpawnInit {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for SpawnInit {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if stream != Stream::Audit {
            return Verdict::Pending;
        }
        if event.id == AuditEvent::ProcessSpawned.id() {
            self.advance(UNSPAWNED, SPAWNED);
        } else if event.id == SYSCALL_INVOKED && self.advance(SPAWNED, DISPATCHED) {
            return Verdict::Pass("PID 1 was spawned and a syscall it made dispatched");
        }
        Verdict::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_log::{EventId, Level};

    fn record(id: EventId) -> Event<'static> {
        Event {
            level: Level::Info,
            id,
            message: "",
            fields: &[],
        }
    }

    #[test]
    fn passes_on_the_first_syscall_after_the_spawn() {
        let witness = SpawnInit::new();
        for id in [EventId(1), SYSCALL_INVOKED, AuditEvent::ProcessSpawned.id()] {
            assert_eq!(
                witness.observe(&record(id), Stream::Audit),
                Verdict::Pending,
                "a syscall before the spawn is no syscall of PID 1's"
            );
        }
        assert!(matches!(
            witness.observe(&record(SYSCALL_INVOKED), Stream::Audit),
            Verdict::Pass(_)
        ));
    }

    #[test]
    fn records_off_the_diagnostic_stream_are_not_judged() {
        let witness = SpawnInit::new();
        for id in [AuditEvent::ProcessSpawned.id(), SYSCALL_INVOKED] {
            assert_eq!(witness.observe(&record(id), Stream::Log), Verdict::Pending);
        }
    }

    #[test]
    fn syscalls_alone_never_pass() {
        let witness = SpawnInit::new();
        for _ in 0..3 {
            assert_eq!(
                witness.observe(&record(SYSCALL_INVOKED), Stream::Audit),
                Verdict::Pending
            );
        }
    }
}
