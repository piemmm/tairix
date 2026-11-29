//! The network verticals (`plans/NETWORK.md`), judged over the production
//! boot from the network stack's own records.
//!
//! Test scaffolding: nothing in TAIRiX itself links it.

#![no_std]
#![deny(missing_docs)]

use core::sync::atomic::{AtomicBool, Ordering};

use tairix_itest_boot_chassis::{NoFailure, Stream, Verdict, Witness};
use tairix_log::Event;
use tairix_netstack::events::{BOND_CONFIG_APPLIED, BOND_FAILOVER, INBOUND_ECHO_SERVED};

/// Passes once the bond's configuration is applied, the bond fails over, and
/// an inbound echo is served after the failover.
pub struct BondFailover {
    configured: AtomicBool,
    failed_over: AtomicBool,
    served_after: AtomicBool,
}

impl BondFailover {
    /// Nothing seen yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            configured: AtomicBool::new(false),
            failed_over: AtomicBool::new(false),
            served_after: AtomicBool::new(false),
        }
    }
}

impl Default for BondFailover {
    fn default() -> Self {
        Self::new()
    }
}

impl Witness for BondFailover {
    type Step = NoFailure;

    fn observe(&self, event: &Event<'_>, stream: Stream) -> Verdict<NoFailure> {
        if stream != Stream::Log {
            return Verdict::Pending;
        }
        if event.id == BOND_CONFIG_APPLIED {
            self.configured.store(true, Ordering::Release);
        } else if event.id == BOND_FAILOVER {
            self.failed_over.store(true, Ordering::Release);
        } else if event.id == INBOUND_ECHO_SERVED && self.failed_over.load(Ordering::Acquire) {
            self.served_after.store(true, Ordering::Release);
        } else {
            return Verdict::Pending;
        }
        if self.configured.load(Ordering::Acquire)
            && self.failed_over.load(Ordering::Acquire)
            && self.served_after.load(Ordering::Acquire)
        {
            Verdict::Pass("the bond failed over and served an echo afterwards")
        } else {
            Verdict::Pending
        }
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
    fn an_echo_before_the_failover_does_not_count() {
        let witness = BondFailover::new();
        for id in [BOND_CONFIG_APPLIED, INBOUND_ECHO_SERVED, BOND_FAILOVER] {
            assert_eq!(witness.observe(&record(id), Stream::Log), Verdict::Pending);
        }
        assert!(matches!(
            witness.observe(&record(INBOUND_ECHO_SERVED), Stream::Log),
            Verdict::Pass(_)
        ));
    }

    #[test]
    fn the_configuration_must_have_been_applied() {
        let witness = BondFailover::new();
        for id in [BOND_FAILOVER, INBOUND_ECHO_SERVED] {
            assert_eq!(witness.observe(&record(id), Stream::Log), Verdict::Pending);
        }
        assert!(matches!(
            witness.observe(&record(BOND_CONFIG_APPLIED), Stream::Log),
            Verdict::Pass(_)
        ));
    }
}
