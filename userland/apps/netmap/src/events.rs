//! Stable [`tairix_log::EventId`] constants `netmap` emits when it probes.
//!
//! Probing a network is an administrative act, so the system log says when each
//! pass over its hosts began and ended, and when one was refused.

use tairix_log::EventId;

/// Range start (inclusive) reserved for `netmap` event identifiers.
pub const NETMAP_RANGE_START: u32 = tairix_log::registry::NETMAP.start();

/// Range end (exclusive) reserved for `netmap` event identifiers.
pub const NETMAP_RANGE_END: u32 = tairix_log::registry::NETMAP.end();

/// A pass over the hosts due a probe began; carries the posture and how many
/// they are.
pub const PROBE_STARTED: EventId = EventId(33_001);

/// A pass ended; carries how many hosts answered and how many did not.
pub const PROBE_FINISHED: EventId = EventId(33_002);

/// The message [`PROBE_FINISHED`] carries. Shared so the QEMU vertical can gate
/// on the live system's own log line rather than a copy of the text.
pub const PROBE_FINISHED_MESSAGE: &str = "netmap: reachability probe finished";

/// The stack would not send a probe; carries why. Recorded once for as long as
/// the reason stands.
pub const PROBE_REFUSED: EventId = EventId(33_003);

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
