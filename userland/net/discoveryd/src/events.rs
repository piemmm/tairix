//! Stable [`tairix_log::EventId`] constants `discoveryd` emits.
//!
//! The service owns the `25000..26000` range. A decoder's crash and its
//! failed launches are the sandbox seam's own events (`6000`, `6001`); these
//! record what the front decides.

use tairix_log::EventId;

/// Range start (inclusive) reserved for `discoveryd` event identifiers.
pub const DISCOVERYD_RANGE_START: u32 = tairix_log::registry::DISCOVERYD.start();

/// Range end (exclusive) reserved for `discoveryd` event identifiers.
pub const DISCOVERYD_RANGE_END: u32 = tairix_log::registry::DISCOVERYD.end();

/// The front holds its multicast DNS sockets; carries each address family's
/// outcome — joined, or the step the stack refused and why.
pub const SERVICE_STARTED: EventId = EventId(25_001);

/// A decoder started and was keyed; carries its generation.
pub const DECODER_STARTED: EventId = EventId(25_002);

/// The service cannot serve and is exiting; carries the reason, and each
/// family's outcome when no socket could be opened.
pub const SERVICE_UNAVAILABLE: EventId = EventId(25_003);

/// A client's request was refused for want of authority; carries what the
/// caller lacked, its uid, and the service type it asked for, if any —
/// never whether another principal holds that type.
pub const REQUEST_DENIED: EventId = EventId(25_004);

/// The grant store could not be read or was refused whole, so no
/// application is granted any type; carries the reason.
pub const GRANTS_REFUSED: EventId = EventId(25_005);

/// Doorbells client ports refused for good were given up on, their answers
/// left for a collect; carries the running total, recorded each time it has
/// doubled.
pub const DOORBELLS_LOST: EventId = EventId(25_006);

/// A publication was admitted — attested, granted and owned; carries the
/// application's uid, its service type and its port.
pub const PUBLISHED: EventId = EventId(25_007);

/// A publication was withdrawn, its goodbyes sent; carries the uid, the type,
/// the port, and why: stopped, its session closed, its owner exited, the
/// socket serving its port closed, or the service stopping.
pub const PUBLICATION_WITHDRAWN: EventId = EventId(25_008);

/// A publication was given up on one interface: peers claimed every name it
/// moved to. Carries the interface and the type.
pub const PUBLICATION_CONFLICTED: EventId = EventId(25_009);

/// This computer's host record was given up on one interface, and every
/// publication there with it; carries the interface.
pub const HOST_CONFLICTED: EventId = EventId(25_010);

#[cfg(test)]
mod tests {
    use super::{
        DECODER_STARTED, DISCOVERYD_RANGE_END, DISCOVERYD_RANGE_START, DOORBELLS_LOST,
        GRANTS_REFUSED, HOST_CONFLICTED, PUBLICATION_CONFLICTED, PUBLICATION_WITHDRAWN, PUBLISHED,
        REQUEST_DENIED, SERVICE_STARTED, SERVICE_UNAVAILABLE,
    };
    use tairix_log::EventId;

    #[test]
    fn the_event_ids_are_frozen_and_in_range() {
        assert_eq!(SERVICE_STARTED, EventId(25_001));
        assert_eq!(DECODER_STARTED, EventId(25_002));
        assert_eq!(SERVICE_UNAVAILABLE, EventId(25_003));
        assert_eq!(REQUEST_DENIED, EventId(25_004));
        assert_eq!(GRANTS_REFUSED, EventId(25_005));
        assert_eq!(DOORBELLS_LOST, EventId(25_006));
        assert_eq!(PUBLISHED, EventId(25_007));
        assert_eq!(PUBLICATION_WITHDRAWN, EventId(25_008));
        assert_eq!(PUBLICATION_CONFLICTED, EventId(25_009));
        assert_eq!(HOST_CONFLICTED, EventId(25_010));
        for id in [
            SERVICE_STARTED,
            DECODER_STARTED,
            SERVICE_UNAVAILABLE,
            REQUEST_DENIED,
            GRANTS_REFUSED,
            DOORBELLS_LOST,
            PUBLISHED,
            PUBLICATION_WITHDRAWN,
            PUBLICATION_CONFLICTED,
            HOST_CONFLICTED,
        ] {
            assert!((DISCOVERYD_RANGE_START..DISCOVERYD_RANGE_END).contains(&id.0));
        }
    }
}
