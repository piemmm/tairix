//! TAIRiX Bridge's diagnostic records and their stable identifiers.

use tairix_log::EventId;

/// A session started: its kind and its guest's RAM.
pub const SESSION_STARTED: EventId = EventId(39_001);
/// A session ended, and why.
pub const SESSION_ENDED: EventId = EventId(39_002);
/// A session's worker was contained for what it sent.
pub const WORKER_CONTAINED: EventId = EventId(39_003);
/// A launch was placed in the shared session or an isolated one.
pub const LAUNCH_PLACED: EventId = EventId(39_004);
/// [`LAUNCH_PLACED`]'s message for a program the shared session runs.
pub const PLACED_SHARED: &str = "TAIRiX Bridge: a program runs in the shared session";
/// [`LAUNCH_PLACED`]'s message for a program an isolated session runs.
pub const PLACED_ISOLATED: &str = "TAIRiX Bridge: a program runs in an isolated session";
/// A program stopped at machine mode's boundary: the register it reached,
/// and why.
pub const MACHINE_BOUNDARY: EventId = EventId(39_005);
/// The desktop refused a context's screen its window, and why.
pub const SCREEN_REFUSED: EventId = EventId(39_006);
/// A machine's status window opened, and for what.
pub const STATUS_OPENED: EventId = EventId(39_007);
/// [`STATUS_OPENED`]'s message for a window the user asked for.
pub const STATUS_ASKED: &str = "TAIRiX Bridge: a machine's window opened for the user";
/// [`STATUS_OPENED`]'s message for a window that opened itself to say
/// something went wrong, or that a program ended with nothing to show.
pub const STATUS_TELLING: &str = "TAIRiX Bridge: a machine's window opened to tell of a problem";
/// The desktop took the notice of a program moved to machine mode unasked.
pub const MACHINE_MODE_TOLD: EventId = EventId(39_008);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_record_is_in_the_bridge_s_range() {
        for id in [
            SESSION_STARTED,
            SESSION_ENDED,
            WORKER_CONTAINED,
            LAUNCH_PLACED,
            MACHINE_BOUNDARY,
            SCREEN_REFUSED,
            STATUS_OPENED,
            MACHINE_MODE_TOLD,
        ] {
            assert!(tairix_log::registry::RISCOS.contains(id), "{id:?}");
        }
    }
}
