//! What is asked of a Wimp window's task (`plans/RISCOS-EMULATOR.md` §9.3),
//! one opening at a time: what the user does before the task has answered the
//! last is asked once it has, as it then stands, so a task slower than the
//! pointer is a step behind it, never a queue of steps. Only what the user
//! changed is asked for as they have it. The rest is as the task has it, so
//! what the task changes of itself meanwhile is never undone.

use crate::placing;

/// How a window is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening {
    /// Its visible area's top left corner on the virtual screen, in OS units.
    pub corner: [i32; 2],
    /// Its visible area's width and height, in OS units.
    pub size: [i32; 2],
    /// The offsets it is scrolled to, in OS units.
    pub scroll: [i32; 2],
    /// The window it lies behind, or -1 for frontmost.
    pub behind: u32,
}

impl Opening {
    /// Of visible area `visible`, scrolled to `scroll`, behind window
    /// `behind`.
    #[must_use]
    pub const fn of(visible: [i32; 4], scroll: [i32; 2], behind: u32) -> Self {
        let [x0, y0, x1, y1] = visible;
        Self {
            corner: placing::corner(visible),
            size: [x1.saturating_sub(x0), y1.saturating_sub(y0)],
            scroll,
            behind,
        }
    }

    /// Its visible area.
    #[must_use]
    pub const fn visible(&self) -> [i32; 4] {
        let ([x0, y1], [width, height]) = (self.corner, self.size);
        [x0, y1.saturating_sub(height), x0.saturating_add(width), y1]
    }
}

/// What the user changed of how a window is opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Where it stands.
    pub corner: Option<[i32; 2]>,
    /// Its size.
    pub size: Option<[i32; 2]>,
    /// What it is scrolled to.
    pub scroll: Option<[i32; 2]>,
    /// What it lies behind.
    pub behind: Option<u32>,
}

impl Change {
    /// It with `later` made after it.
    fn then(self, later: Self) -> Self {
        Self {
            corner: later.corner.or(self.corner),
            size: later.size.or(self.size),
            scroll: later.scroll.or(self.scroll),
            behind: later.behind.or(self.behind),
        }
    }

    /// `opening` with it made.
    fn made(self, opening: Opening) -> Opening {
        Opening {
            corner: self.corner.unwrap_or(opening.corner),
            size: self.size.unwrap_or(opening.size),
            scroll: self.scroll.unwrap_or(opening.scroll),
            behind: self.behind.unwrap_or(opening.behind),
        }
    }
}

/// The openings asked of a window's task, by number.
#[derive(Clone, Copy, Debug)]
pub struct Asks {
    /// As its task last had it.
    stands: Opening,
    /// The number of the latest asked.
    asked: u32,
    /// What that asks for, until it is answered.
    asking: Option<Change>,
    /// What is to be asked for once it is.
    wanted: Option<Change>,
}

impl Asks {
    /// Nothing asked past number `answered`, its task having the window as
    /// `stands`.
    #[must_use]
    pub const fn new(answered: u32, stands: Opening) -> Self {
        Self {
            stands,
            asked: answered,
            asking: None,
            wanted: None,
        }
    }

    /// What the user has changed that the task has yet to answer.
    fn unanswered(&self) -> Change {
        self.asking
            .unwrap_or_default()
            .then(self.wanted.unwrap_or_default())
    }

    /// Whether where the user put the window is yet to be answered, so where
    /// its task has it is not where it is to be.
    #[must_use]
    pub fn moves(&self) -> bool {
        self.unanswered().corner.is_some()
    }

    /// Whether the size the user gave the window is yet to be answered, so
    /// the size its task has it at is not the one it is to have.
    #[must_use]
    pub fn sizes(&self) -> bool {
        self.unanswered().size.is_some()
    }

    /// Whether the place in the stack the user gave the window is yet to be
    /// answered.
    #[must_use]
    pub fn restacks(&self) -> bool {
        self.unanswered().behind.is_some()
    }

    /// The window carried to `corner` by the one it is a pane of, which its
    /// task will find when it answers that one's opening.
    pub const fn carried(&mut self, corner: [i32; 2]) {
        self.stands.corner = corner;
    }

    /// How the window is to be opened, as far as is known.
    #[must_use]
    pub fn aim(&self) -> Opening {
        self.unanswered().made(self.stands)
    }

    /// `change` made by the user: the number and the opening to ask of the
    /// task now, none where it changes nothing or an earlier one is
    /// unanswered.
    pub fn want(&mut self, change: Change) -> Option<(u32, Opening)> {
        let aim = self.aim();
        if change.made(aim) == aim {
            return None;
        }
        self.wanted = Some(self.wanted.unwrap_or_default().then(change));
        self.next()
    }

    /// The task has answered up to `answered`, and has the window as
    /// `stands`: what to ask it now, as [`Self::want`] gives it, of what the
    /// user changed meanwhile.
    pub fn answered(&mut self, answered: u32, stands: Opening) -> Option<(u32, Opening)> {
        self.stands = stands;
        if answered == self.asked {
            self.asking = None;
        }
        self.next()
    }

    fn next(&mut self) -> Option<(u32, Opening)> {
        if self.asking.is_some() {
            return None;
        }
        self.asking = Some(self.wanted.take()?);
        self.asked = self.asked.wrapping_add(1);
        Some((self.asked, self.aim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRONT: u32 = u32::MAX;
    const STANDS: Opening = Opening::of([100, 200, 700, 600], [0, 0], FRONT);

    fn at(corner: [i32; 2]) -> Change {
        Change {
            corner: Some(corner),
            ..Change::default()
        }
    }

    fn sized(size: [i32; 2]) -> Change {
        Change {
            size: Some(size),
            ..Change::default()
        }
    }

    fn scrolled(down: i32) -> Change {
        Change {
            scroll: Some([0, down]),
            ..Change::default()
        }
    }

    #[test]
    fn an_opening_is_its_visible_area_taken_apart_and_put_together() {
        assert_eq!((STANDS.corner, STANDS.size), ([100, 600], [600, 400]));
        assert_eq!(STANDS.visible(), [100, 200, 700, 600]);
    }

    #[test]
    fn what_is_wanted_while_a_task_has_yet_to_answer_is_asked_once_it_has_and_only_the_last_of_it()
    {
        let mut asks = Asks::new(7, STANDS);
        assert!(!asks.moves());
        let (serial, asked) = asks.want(at([110, 600])).expect("asked at once");
        assert_eq!((serial, asked.corner), (8, [110, 600]));
        for x in [120, 130, 140] {
            assert_eq!(
                asks.want(at([x, 600])),
                None,
                "held: the last is unanswered"
            );
        }
        assert_eq!(
            asks.answered(7, STANDS),
            None,
            "told of, but not yet answered"
        );
        let there = |x| Opening {
            corner: [x, 600],
            ..STANDS
        };
        assert_eq!(
            asks.answered(8, there(110)),
            Some((9, there(140))),
            "the last wanted, the rest passed over"
        );
        assert!(asks.moves(), "where its task has it is behind the user");
        assert_eq!(asks.answered(9, there(136)), None, "nothing more is wanted");
        assert!(!asks.moves());
        assert_eq!(asks.aim(), there(136), "as its task would have it");
    }

    #[test]
    fn what_a_task_changes_of_itself_is_never_asked_undone() {
        let mut asks = Asks::new(0, STANDS);
        let (_, asked) = asks.want(sized([500, 400])).expect("asked");
        assert_eq!(asked.scroll, [0, 0]);
        assert_eq!(asks.want(sized([480, 400])), None);
        // It scrolled itself, moved and went behind another window as it
        // answered, as a player following its music does.
        let its_own = Opening {
            corner: [90, 610],
            size: [500, 400],
            scroll: [0, -640],
            behind: 5,
        };
        assert_eq!(
            asks.answered(1, its_own),
            Some((
                2,
                Opening {
                    size: [480, 400],
                    ..its_own
                }
            )),
            "the size alone is the user's"
        );
        assert!(asks.sizes() && !asks.moves());
    }

    #[test]
    fn each_part_the_user_changes_is_followed_apart_and_all_are_asked_together() {
        let mut asks = Asks::new(0, STANDS);
        assert!(asks.want(scrolled(-32)).is_some());
        assert_eq!(asks.want(at([40, 640])), None);
        assert_eq!(asks.want(sized([640, 440])), None);
        let behind = Change {
            behind: Some(9),
            ..Change::default()
        };
        assert_eq!(asks.want(behind), None);
        let whole = Opening {
            corner: [40, 640],
            size: [640, 440],
            scroll: [0, -32],
            behind: 9,
        };
        assert_eq!(asks.aim(), whole);
        let scrolled = Opening {
            scroll: [0, -32],
            ..STANDS
        };
        assert_eq!(asks.answered(1, scrolled), Some((2, whole)));
        assert!(asks.moves() && asks.sizes() && asks.restacks());
        assert_eq!(asks.answered(2, whole), None);
        assert!(!asks.moves() && !asks.sizes() && !asks.restacks());
    }

    #[test]
    fn a_pane_carried_with_its_parent_is_asked_about_where_it_was_carried_to() {
        let mut asks = Asks::new(0, STANDS);
        asks.carried([160, 580]);
        let (_, asked) = asks.want(scrolled(-32)).expect("asked");
        assert_eq!((asked.corner, asked.scroll), ([160, 580], [0, -32]));
        assert!(!asks.moves(), "it was not the user's to move");
    }

    #[test]
    fn a_step_is_taken_from_the_one_before_it_whether_or_not_that_was_answered() {
        let mut asks = Asks::new(0, STANDS);
        assert!(asks.want(scrolled(-32)).is_some());
        assert_eq!(asks.aim().scroll, [0, -32]);
        assert_eq!(asks.want(scrolled(asks.aim().scroll[1] - 32)), None);
        assert_eq!(asks.aim().scroll, [0, -64]);
    }

    #[test]
    fn what_changes_nothing_is_not_asked() {
        let mut asks = Asks::new(0, STANDS);
        assert_eq!(asks.want(at(STANDS.corner)), None);
        assert!(!asks.moves(), "and is not waited for");
        let (_, asked) = asks.want(at([0, 0])).expect("asked");
        assert_eq!(asks.want(at([0, 0])), None);
        assert_eq!(asks.answered(1, asked), None, "it was asked already");
        // Asked back to where it was: that is a change from what was asked.
        let mut asks = Asks::new(0, STANDS);
        assert!(asks.want(at([0, 0])).is_some());
        assert_eq!(asks.want(at(STANDS.corner)), None);
        let there = Opening {
            corner: [0, 0],
            ..STANDS
        };
        assert_eq!(asks.answered(1, there), Some((2, STANDS)));
    }

    #[test]
    fn a_task_that_opens_its_window_unasked_moves_what_is_asked_from() {
        let mut asks = Asks::new(0, STANDS);
        let its_own = Opening {
            scroll: [0, -64],
            ..STANDS
        };
        assert_eq!(asks.answered(0, its_own), None);
        assert_eq!(asks.aim(), its_own);
    }

    #[test]
    fn the_numbers_wrap() {
        let mut asks = Asks::new(u32::MAX, STANDS);
        let (serial, _) = asks.want(scrolled(1)).expect("asked");
        assert_eq!(serial, 0);
        assert_eq!(asks.answered(0, asks.aim()), None);
        assert!(!asks.sizes());
    }
}
