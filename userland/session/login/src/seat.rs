//! Who the screen goes to.
//!
//! The kernel lets nobody take the seat but the party it is given to, and this
//! service is the one that gives it (`plans/DISPLAY.md` D14), as that party
//! starts or is brought back: to a login screen or a desktop alone, which takes
//! it once it is called to the screen, and to a text login with everything run
//! from it ([`text_session_attach`](crate::text_session_attach)). A desktop that
//! steps aside leaves it to nobody, and so does a round that logs in on the text
//! console. Nobody new is called to a screen its last holder has not left.

use tairix_abi::session_ipc::SESSION_LEAVE_GRACE;
use tairix_abi::Errno;
use tairix_log::{log, Event, Field, FieldValue, Level, Sink};

use crate::events::{SEAT_ADMIN_REFUSED, SEAT_TAKEN_BACK};

/// The seat, as this service administers it.
pub trait Seat {
    /// Give the seat to the child `pid` alone, or for `None` to nobody.
    ///
    /// # Errors
    ///
    /// The kernel's refusal; the seat is then still whose it was.
    fn give(&self, pid: Option<i64>) -> Result<(), Errno>;

    /// Whether any process holds the seat.
    ///
    /// # Errors
    ///
    /// The kernel's refusal to say.
    fn held(&self) -> Result<bool, Errno>;

    /// Wait until the hold on the seat may have moved, for `bound_ns` at the
    /// most.
    ///
    /// # Errors
    ///
    /// The refusal that left nothing to wait on.
    fn wait(&self, bound_ns: u64) -> Result<(), Errno>;

    /// Take the seat from the process holding it.
    ///
    /// # Errors
    ///
    /// [`Errno::SeatNotOwner`] where nobody holds it.
    fn take_back(&self) -> Result<(), Errno>;

    /// The monotonic clock, in nanoseconds.
    fn now_ns(&self) -> u64;
}

/// Give `seat` to the child `pid` alone, or to nobody. A refusal is recorded and
/// nothing more: whoever was to have the screen is then refused it in turn, and
/// says so.
pub fn give(seat: &dyn Seat, pid: Option<i64>, sink: &dyn Sink) {
    if let Err(errno) = seat.give(pid) {
        refused(sink, "login: the seat could not be given on", errno);
    }
}

/// Leave `seat` to nobody, and wait until nobody holds it: the text console then
/// has the screen, with whatever was written while that was kept for a login
/// screen or a desktop.
pub fn leave_to_text(seat: &dyn Seat, sink: &dyn Sink) {
    give(seat, None, sink);
    clear(seat, sink);
}

/// Wait until nobody holds `seat`: a desktop that stepped aside has its fade to
/// play first. One still there after [`SESSION_LEAVE_GRACE`] has the seat taken
/// from it, so a session that will not leave keeps nobody else from logging in.
pub fn clear(seat: &dyn Seat, sink: &dyn Sink) {
    let due = seat
        .now_ns()
        .saturating_add(SESSION_LEAVE_GRACE.saturating_total_nanos());
    while let Ok(held) = seat.held() {
        if !held {
            return;
        }
        let left = due.saturating_sub(seat.now_ns());
        if left == 0 || seat.wait(left).is_err() {
            break;
        }
    }
    match seat.take_back() {
        // It left in the meantime.
        Err(Errno::SeatNotOwner) => {}
        Err(errno) => refused(sink, "login: the seat could not be taken back", errno),
        Ok(()) => {
            log(
                sink,
                &Event {
                    level: Level::Warn,
                    id: SEAT_TAKEN_BACK,
                    message: "login: a session told it may leave the screen had not, so it was taken from it",
                    fields: &[],
                },
            );
        }
    }
}

fn refused(sink: &dyn Sink, message: &str, errno: Errno) {
    log(
        sink,
        &Event {
            level: Level::Warn,
            id: SEAT_ADMIN_REFUSED,
            message,
            fields: &[Field {
                key: "error",
                value: FieldValue::Error(errno),
            }],
        },
    );
}

#[cfg(test)]
#[path = "seat_tests.rs"]
mod tests;
