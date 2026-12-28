//! How long a notification stays, and how it leaves.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::display::RefreshRate;
use tairix_abi::time::{NANOS_PER_MILLI as MS, NANOS_PER_SEC_U64 as SECOND};
use tairix_geometry::{Point, Scale};
use tairix_theme::{MotionInteraction, Theme};

use super::*;
use crate::taskbar::Taskbar;
use crate::tests::{bottom_bar, producer, still, NOW_NS};

fn note(key: u32, severity: NotifySeverity, body: &str) -> TransientNotification {
    TransientNotification::new(producer(1), key, severity, "Sync", body)
}

fn raise(bar: &mut Taskbar, key: u32, severity: NotifySeverity, body: &str) {
    bar.raise_notification(note(key, severity, body))
        .expect("within the area's bounds");
}

/// How long the note of `body` is read.
fn read_for(body: &str) -> u64 {
    reading_time(&note(0, NotifySeverity::Info, body)).expect("it leaves by itself")
}

/// How long a card takes to leave.
fn passing() -> u64 {
    u64::from(
        Theme::dark()
            .motion()
            .duration(MotionInteraction::NoticePass),
    ) * MS
}

/// The bar at `now`, stepped as its embedder steps it: whenever a step is
/// due, and never else.
struct Desk {
    bar: Taskbar,
    now: u64,
}

impl Desk {
    fn new() -> Self {
        Self {
            bar: bottom_bar(),
            now: NOW_NS,
        }
    }

    /// `span` passed, answering the steps it asked for.
    fn pass(&mut self, span: u64) -> u32 {
        let until = self.now + span;
        let mut steps = 0;
        while let Some(wait) = self
            .bar
            .notifications_next_step_in(self.now, RefreshRate::ASSUMED)
        {
            let due = self.now + wait.max(1);
            if due > until {
                break;
            }
            self.now = due;
            self.bar.advance_notifications(due, Scale::ONE);
            steps += 1;
        }
        self.now = until;
        steps
    }

    /// The keys showing, in display order.
    fn keys(&self) -> Vec<u32> {
        self.bar
            .notifications()
            .notifications()
            .map(|note| note.key)
            .collect()
    }

    fn layout(&self) -> NotificationsLayout {
        self.bar
            .notifications_layout(Scale::ONE)
            .expect("a popover")
    }

    fn point_at(&mut self, point: Option<Point>) {
        self.bar.track_hover(point, Scale::ONE);
    }
}

#[test]
fn a_notification_leaves_once_it_has_been_read() {
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Info, "Halfway there");
    desk.pass(SECOND);
    assert_eq!(desk.bar.notifications().placement(), (0, u8::MAX), "risen");
    let steps = desk.pass(read_for("Halfway there") - SECOND - MS);
    assert_eq!(
        (desk.keys(), steps),
        (Vec::from([1]), 0),
        "read undisturbed"
    );
    desk.pass(passing() + 20 * MS);
    assert!(!desk.bar.notifications().has_notifications());
    assert_eq!(desk.pass(60 * SECOND), 0, "and nothing is asked for after");
}

#[test]
fn the_more_a_notification_says_the_longer_it_stays() {
    let long = "It drives the Archimedes's own chips, so it was started again in machine mode.";
    let words = u64::try_from(long.len()).expect("fits") + 4;
    assert_eq!(read_for(long), NOTICED_NS + words * READ_NS);
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Warning, long);
    raise(&mut desk.bar, 2, NotifySeverity::Warning, "");
    desk.pass(read_for("") + passing() + 100 * MS);
    assert_eq!(desk.keys(), [1]);
    desk.pass(read_for(long) - read_for(""));
    assert_eq!(desk.keys(), []);
}

#[test]
fn a_critical_notification_stays_until_it_is_dismissed() {
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Critical, "Disk failing");
    desk.pass(SECOND);
    assert_eq!(desk.pass(3_600 * SECOND), 0);
    assert_eq!(desk.keys(), [1]);
    assert!(desk.bar.dismiss_notification(producer(1).instance, 1));
    assert!(
        !desk.bar.dismiss_notification(producer(1).instance, 7),
        "no such notification"
    );
    desk.pass(50 * MS);
    assert!(desk.bar.notifications().is_departing());
    assert!(
        !desk.bar.dismiss_notification(producer(1).instance, 1),
        "leaving already"
    );
    desk.pass(passing());
    assert_eq!(desk.keys(), []);
}

#[test]
fn the_pointer_on_the_popover_holds_every_card() {
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Info, "");
    desk.pass(2 * SECOND);
    let over = desk.layout().panel.center();
    desk.point_at(Some(over));
    desk.pass(SECOND);
    assert_eq!(desk.pass(600 * SECOND), 0, "held, and nothing asked for");
    assert_eq!(desk.keys(), [1]);
    desk.point_at(None);
    desk.pass(read_for("") - 2 * SECOND - 100 * MS);
    assert_eq!(desk.keys(), [1], "what it had left is still to be read");
    desk.pass(passing() + 200 * MS);
    assert_eq!(desk.keys(), []);
}

#[test]
fn nothing_is_read_on_a_desktop_not_on_screen() {
    let mut desk = Desk::new();
    desk.bar.set_notifications_seen(false);
    raise(&mut desk.bar, 1, NotifySeverity::Info, "");
    desk.pass(SECOND);
    assert_eq!(desk.pass(600 * SECOND), 0);
    assert_eq!(desk.keys(), [1]);
    desk.bar.set_notifications_seen(true);
    desk.pass(read_for("") - 100 * MS);
    assert_eq!(desk.keys(), [1], "read from when it could be");
    desk.pass(passing() + 200 * MS);
    assert_eq!(desk.keys(), []);
}

#[test]
fn one_out_of_view_waits_to_be_read_until_it_is_in() {
    let mut desk = Desk::new();
    for key in 0..5 {
        raise(&mut desk.bar, key, NotifySeverity::Info, "");
    }
    desk.pass(SECOND);
    assert_eq!(desk.layout().cards.len(), 4, "the oldest waits");
    desk.pass(read_for("") + passing());
    assert_eq!(desk.keys(), [0]);
    desk.pass(read_for("") - SECOND - passing());
    assert_eq!(desk.keys(), [0], "given as long as those before it");
    desk.pass(SECOND + 2 * passing() + 100 * MS);
    assert_eq!(desk.keys(), []);
}

#[test]
fn an_update_is_read_from_the_start() {
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Info, "one");
    desk.pass(read_for("one") - SECOND);
    raise(&mut desk.bar, 1, NotifySeverity::Info, "two");
    desk.pass(read_for("two") - 100 * MS);
    assert_eq!(desk.keys(), [1]);
    // Raised again as it was, one still being read moves nothing.
    assert_eq!(
        desk.bar
            .raise_notification(note(1, NotifySeverity::Info, "two")),
        Ok(Raised::Unchanged)
    );
    desk.pass(100 * MS + passing() / 2);
    assert!(desk.bar.notifications().is_departing());
    assert_eq!(
        desk.bar
            .raise_notification(note(1, NotifySeverity::Info, "two")),
        Ok(Raised::Replaced),
        "one on its way out comes back"
    );
    desk.pass(read_for("two") - 100 * MS);
    assert_eq!(desk.keys(), [1]);
}

#[test]
fn a_card_slides_away_and_the_others_close_up() {
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Critical, "stays");
    raise(&mut desk.bar, 2, NotifySeverity::Info, "");
    desk.pass(SECOND);
    let both = desk.layout();
    assert!(both
        .cards
        .iter()
        .all(|card| card.strength == u8::MAX && card.slide == 0));
    desk.pass(read_for("") - SECOND + passing() / 4);
    let going = desk.layout();
    let [stays, leaves] = going.cards[..] else {
        panic!("{going:?}");
    };
    assert_eq!((stays.strength, stays.slide), (u8::MAX, 0));
    assert!(0 < leaves.strength && leaves.strength < u8::MAX);
    assert!(leaves.slide > 0, "toward the nearer side of the screen");
    assert_eq!(
        going.panel, both.panel,
        "its room is given up only once it is gone"
    );
    desk.pass(passing() / 2);
    let closing = desk.layout();
    assert_eq!(closing.cards[1].strength, 0);
    assert!(closing.panel.height < both.panel.height);
    assert_eq!(closing.panel.bottom(), both.panel.bottom());
    desk.pass(passing());
    let one = desk.layout();
    assert_eq!(desk.keys(), [1]);
    assert_eq!(one.cards.len(), 1);
    assert!(one.panel.height < closing.panel.height);
    assert_eq!(
        desk.bar.notifications().placement(),
        (0, u8::MAX),
        "the popover itself never moved"
    );
}

#[test]
fn a_card_raised_beside_others_grows_into_its_place() {
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Critical, "stays");
    desk.pass(SECOND);
    let one = desk.layout().panel.height;
    raise(&mut desk.bar, 2, NotifySeverity::Critical, "stays");
    assert_eq!(desk.layout().panel.height, one, "it takes no room yet");
    desk.pass(passing() / 4);
    let growing = desk.layout();
    assert!(one < growing.panel.height);
    assert_eq!(growing.cards[0].strength, 0, "room first, then the card");
    desk.pass(passing());
    let both = desk.layout();
    assert!(growing.panel.height < both.panel.height);
    assert_eq!(both.cards[0].strength, u8::MAX);
}

#[test]
fn the_last_to_leave_takes_the_popover_with_it() {
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Info, "");
    assert_eq!(
        desk.bar.notifications().placement(),
        (0, 0),
        "not yet risen"
    );
    desk.pass(50 * MS);
    let (rise, strength) = desk.bar.notifications().placement();
    assert!(rise > 0 && 0 < strength && strength < u8::MAX, "rising");
    desk.pass(read_for("") + passing() / 2 - 50 * MS);
    let (sunk, strength) = desk.bar.notifications().placement();
    assert!(sunk > 0 && 0 < strength && strength < u8::MAX, "sinking");
    assert_eq!(desk.layout().cards[0].strength, u8::MAX, "its card whole");
    raise(&mut desk.bar, 2, NotifySeverity::Info, "");
    desk.pass(SECOND);
    assert_eq!(
        (desk.keys(), desk.bar.notifications().placement()),
        (Vec::from([2]), (0, u8::MAX)),
        "one raised meanwhile has it back"
    );
}

#[test]
fn reduced_motion_has_it_come_and_go_at_once() {
    let mut desk = Desk::new();
    desk.bar.apply_theme(&still());
    raise(&mut desk.bar, 1, NotifySeverity::Info, "");
    assert_eq!(desk.pass(MS), 1);
    assert_eq!(desk.bar.notifications().placement(), (0, u8::MAX));
    assert_eq!(desk.pass(read_for("")), 1, "one step, at which it goes");
    assert_eq!(desk.keys(), []);
}

#[test]
fn a_notification_withdrawn_is_gone_at_once() {
    let mut desk = Desk::new();
    raise(&mut desk.bar, 1, NotifySeverity::Info, "");
    desk.pass(SECOND);
    let _ = desk.bar.take_repaint();
    assert!(desk.bar.clear_notification(producer(1).instance, 1));
    assert!(!desk.bar.take_repaint().notifications.is_clean());
    assert!(desk.bar.notifications_layout(Scale::ONE).is_none());
    assert_eq!(desk.pass(60 * SECOND), 0);
    raise(
        &mut desk.bar,
        1,
        NotifySeverity::Info,
        &String::from("again"),
    );
    desk.pass(SECOND);
    assert_eq!(
        desk.bar.notifications().placement(),
        (0, u8::MAX),
        "it rises anew"
    );
}
