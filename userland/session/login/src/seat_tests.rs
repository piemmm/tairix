use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use tairix_abi::session_ipc::SESSION_LEAVE_GRACE;
use tairix_abi::Errno;
use tairix_log::{Event, EventId, Sink};

use super::{clear, give, leave_to_text, Seat};
use crate::events::{SEAT_ADMIN_REFUSED, SEAT_TAKEN_BACK};

const START_NS: u64 = 5_000_000_000;

/// A seat whose holder leaves at a set time, on a clock only a wait moves.
struct Screen {
    now: Cell<u64>,
    /// When the holder lets go; `None` for a holder that never does.
    leaves_at: Option<u64>,
    /// Edges that wake a waiter before the holder leaves, at these times.
    stirs_at: Vec<u64>,
    held: Result<(), Errno>,
    waiting: Result<(), Errno>,
    taking: Result<(), Errno>,
    giving: Result<(), Errno>,
    given: RefCell<Vec<Option<i64>>>,
    waits: Cell<u32>,
    taken: Cell<u32>,
}

impl Screen {
    fn held_until(leaves_at: Option<u64>) -> Self {
        Self {
            now: Cell::new(START_NS),
            leaves_at,
            stirs_at: Vec::new(),
            held: Ok(()),
            waiting: Ok(()),
            taking: Ok(()),
            giving: Ok(()),
            given: RefCell::new(Vec::new()),
            waits: Cell::new(0),
            taken: Cell::new(0),
        }
    }

    fn left(&self) -> bool {
        self.leaves_at.is_some_and(|at| at <= self.now.get())
    }
}

impl Seat for Screen {
    fn give(&self, pid: Option<i64>) -> Result<(), Errno> {
        self.given.borrow_mut().push(pid);
        self.giving
    }

    fn held(&self) -> Result<bool, Errno> {
        self.held.map(|()| !self.left() && self.taken.get() == 0)
    }

    fn wait(&self, bound_ns: u64) -> Result<(), Errno> {
        assert!(bound_ns > 0, "a wait for no time is a spin");
        self.waiting?;
        self.waits.set(self.waits.get() + 1);
        let now = self.now.get();
        let bound = now + bound_ns;
        let next = self
            .stirs_at
            .iter()
            .copied()
            .chain(self.leaves_at)
            .filter(|&at| at > now)
            .min()
            .unwrap_or(bound);
        self.now.set(next.min(bound));
        Ok(())
    }

    fn take_back(&self) -> Result<(), Errno> {
        if self.left() {
            return Err(Errno::SeatNotOwner);
        }
        self.taking?;
        self.taken.set(self.taken.get() + 1);
        Ok(())
    }

    fn now_ns(&self) -> u64 {
        self.now.get()
    }
}

#[derive(Default)]
struct Records(RefCell<Vec<EventId>>);

impl Sink for Records {
    fn write_event(&self, event: &Event<'_>) {
        self.0.borrow_mut().push(event.id);
    }
}

impl Records {
    fn ids(&self) -> Vec<EventId> {
        self.0.borrow().clone()
    }
}

fn grace_ns() -> u64 {
    SESSION_LEAVE_GRACE.saturating_total_nanos()
}

#[test]
fn a_screen_nobody_holds_is_clear_at_once() {
    let screen = Screen::held_until(Some(START_NS));
    let records = Records::default();
    clear(&screen, &records);
    assert_eq!(screen.waits.get(), 0);
    assert_eq!(screen.taken.get(), 0);
    assert_eq!(records.ids(), []);
}

#[test]
fn a_session_fading_from_the_screen_is_waited_for_and_left_to_finish() {
    let mut screen = Screen::held_until(Some(START_NS + grace_ns() - 1));
    // The lease moving for another reason is no sign the screen is free.
    screen.stirs_at = [1, 2, 700].map(|ms| START_NS + ms * 1_000_000).to_vec();
    let records = Records::default();
    clear(&screen, &records);
    assert_eq!(
        screen.now.get(),
        START_NS + grace_ns() - 1,
        "until it let go"
    );
    assert_eq!(screen.waits.get(), 4);
    assert_eq!(screen.taken.get(), 0, "and it was never put off");
    assert_eq!(records.ids(), []);
}

#[test]
fn a_session_that_will_not_leave_has_the_screen_taken_from_it() {
    let mut screen = Screen::held_until(None);
    screen.stirs_at = [100, 900].map(|ms| START_NS + ms * 1_000_000).to_vec();
    let records = Records::default();
    clear(&screen, &records);
    assert_eq!(
        screen.now.get(),
        START_NS + grace_ns(),
        "however often the lease stirs meanwhile"
    );
    assert_eq!(screen.taken.get(), 1);
    assert_eq!(records.ids(), [SEAT_TAKEN_BACK]);
}

#[test]
fn a_seat_that_cannot_be_watched_is_taken_back_without_waiting() {
    for blind in [
        Screen {
            held: Err(Errno::PermissionDenied),
            ..Screen::held_until(None)
        },
        Screen {
            waiting: Err(Errno::NotFound),
            ..Screen::held_until(None)
        },
    ] {
        let records = Records::default();
        clear(&blind, &records);
        assert_eq!(blind.now.get(), START_NS);
        assert_eq!(blind.taken.get(), 1);
        assert_eq!(records.ids(), [SEAT_TAKEN_BACK]);
    }
}

#[test]
fn a_seat_let_go_unseen_is_not_reported_as_taken() {
    let unseen = Screen {
        held: Err(Errno::PermissionDenied),
        ..Screen::held_until(Some(START_NS))
    };
    let records = Records::default();
    clear(&unseen, &records);
    assert_eq!(unseen.taken.get(), 0);
    assert_eq!(records.ids(), []);
}

#[test]
fn a_refusal_to_administer_the_seat_is_recorded() {
    let screen = Screen {
        taking: Err(Errno::PermissionDenied),
        giving: Err(Errno::PermissionDenied),
        ..Screen::held_until(None)
    };
    let records = Records::default();
    clear(&screen, &records);
    assert_eq!(records.ids(), [SEAT_ADMIN_REFUSED]);
    give(&screen, Some(7), &records);
    assert_eq!(records.ids(), [SEAT_ADMIN_REFUSED, SEAT_ADMIN_REFUSED]);
}

/// The text console never waits on a login screen or a desktop that was given the
/// screen and has since ended, or that is still leaving it.
#[test]
fn a_text_login_leaves_the_seat_to_nobody_and_waits_for_the_screen() {
    let screen = Screen::held_until(Some(START_NS + 1));
    let records = Records::default();
    leave_to_text(&screen, &records);
    assert_eq!(*screen.given.borrow(), [None]);
    assert_eq!(screen.now.get(), START_NS + 1, "until its holder let go");
    assert_eq!(records.ids(), []);
}

#[test]
fn the_seat_is_given_to_the_child_named_or_to_nobody() {
    let screen = Screen::held_until(Some(START_NS));
    let records = Records::default();
    give(&screen, Some(7), &records);
    give(&screen, None, &records);
    assert_eq!(*screen.given.borrow(), [Some(7), None]);
    assert_eq!(records.ids(), []);
}
