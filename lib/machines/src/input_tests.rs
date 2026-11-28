use super::*;

/// A test's event: a key edge, a release of every key, motion with buttons
/// held, or a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Key(u8, bool),
    ReleaseAll,
    Motion { dx: i32, buttons: u8 },
    Run,
}

impl Queued for Event {
    fn run_together(&mut self, next: &Self) -> bool {
        match (self, *next) {
            (
                Self::Motion { dx, buttons },
                Self::Motion {
                    dx: more,
                    buttons: now,
                },
            ) if *buttons == now => {
                *dx = dx.saturating_add(more);
                true
            }
            _ => false,
        }
    }

    fn is_key(&self) -> bool {
        matches!(self, Self::Key(..) | Self::ReleaseAll)
    }
}

#[test]
fn a_press_is_taken_below_the_places_kept_for_releases_and_a_release_until_full() {
    assert!(takes_key(QUEUE_MOST - RELEASES_KEPT - 1, true));
    assert!(!takes_key(QUEUE_MOST - RELEASES_KEPT, true));
    assert!(takes_key(QUEUE_MOST - 1, false));
    assert!(!takes_key(QUEUE_MOST, false));
}

#[test]
fn a_press_dropped_drops_its_release_once_and_no_other() {
    let mut queue = InputQueue::with_room().expect("room");
    while queue.push(Event::Run) {}
    assert_eq!(queue.len(), QUEUE_MOST, "held no further");
    assert!(!queue.admit_key(0x40u8, true), "no place for a press");
    let _ = queue.pop_front();
    assert!(!queue.admit_key(0x40u8, false), "its release goes with it");
    assert!(queue.admit_key(0x40u8, false), "and only once");
    assert!(
        queue.admit_key(0x41u8, false),
        "another key's release is taken"
    );
}

#[test]
fn motion_runs_together_while_the_buttons_stand_and_nothing_else_does() {
    let mut queue = InputQueue::with_room().expect("room");
    let motion = |dx, buttons| Event::Motion { dx, buttons };
    assert!(!queue.run_together(&motion(1, 0)), "nothing held");
    assert!(queue.push(motion(1, 0)));
    assert!(queue.run_together(&motion(2, 0)));
    assert!(!queue.run_together(&motion(2, 1)), "a button went down");
    assert!(!queue.run_together(&Event::Run));
    assert_eq!(queue.len(), 1);
    assert_eq!(queue.front(), Some(&motion(3, 0)));
}

#[test]
fn a_release_of_every_key_makes_room_in_a_full_queue_and_forgets_dropped_presses() {
    let mut queue = InputQueue::with_room().expect("room");
    assert!(queue.push(Event::Run));
    while queue.push(Event::Key(1, true)) {}
    assert!(!queue.admit_key(0x40u8, true), "dropped");
    queue.ready_release_all();
    assert_eq!(queue.len(), 1, "the key events waiting are moot");
    assert!(queue.push(Event::ReleaseAll));
    assert!(
        queue.admit_key(0x40u8, false),
        "the dropped press forgotten"
    );
}

#[test]
fn a_release_of_every_key_keeps_what_waits_while_there_is_room() {
    let mut queue = InputQueue::with_room().expect("room");
    assert!(queue.push(Event::Key(1, true)));
    queue.ready_release_all();
    assert_eq!(queue.front(), Some(&Event::Key(1, true)));
}
