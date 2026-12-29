//! Which Wimp windows are panes, and of what (`plans/RISCOS-EMULATOR.md`
//! §9.3): a window with the pane flag and no title bar is attached to the
//! nearest window behind it that is no pane — the window the Wimp highlights
//! while the pane has the input focus — and follows it; a border makes it
//! framed. What the desktop's windows are to become is planned here, as
//! steps the front end takes in order.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::wimp::window::{is_carried, PANE};

use crate::placing;

/// One Wimp window as the panes are worked out from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stood {
    /// Its handle.
    pub handle: u32,
    /// The window in front of it,
    /// [`NONE`](tairix_riscos_kernel::desktop::wimp::handle::NONE) for none.
    pub in_front: u32,
    /// Its furniture and flags as the desktop is told them.
    pub furniture: u32,
    /// Whether it has a border.
    pub bordered: bool,
}

impl Stood {
    /// Whether it is a pane its parent carries: one with no title bar of its
    /// own to be dragged by.
    #[must_use]
    pub const fn carried(&self) -> bool {
        is_carried(self.furniture)
    }

    const fn pane(&self) -> bool {
        self.furniture & PANE != 0
    }
}

/// What a Wimp window is on the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// A window of its own.
    Own,
    /// A pane attached to window `parent`, with the window manager's rim
    /// where it has a border.
    Pane {
        /// The window it is attached to.
        parent: u32,
        /// Whether it is framed.
        framed: bool,
    },
}

/// The windows a plan is made over, found by handle and by the window in
/// front of each.
pub struct Stack<'a> {
    windows: &'a [Stood],
    /// Each window's handle with its place in `windows`, in handle order.
    by_handle: Vec<(u32, usize)>,
    /// The window in front of each with its place, in that order.
    behind: Vec<(u32, usize)>,
}

impl<'a> Stack<'a> {
    /// `windows`, found by handle and by the window in front of each: none
    /// where there is no memory.
    #[must_use]
    pub fn of(windows: &'a [Stood]) -> Option<Self> {
        let mut by_handle = Vec::new();
        let mut behind = Vec::new();
        by_handle.try_reserve_exact(windows.len()).ok()?;
        behind.try_reserve_exact(windows.len()).ok()?;
        for (at, window) in windows.iter().enumerate() {
            by_handle.push((window.handle, at));
            behind.push((window.in_front, at));
        }
        by_handle.sort_unstable();
        behind.sort_unstable();
        Some(Self {
            windows,
            by_handle,
            behind,
        })
    }

    /// Where window `handle` is among them, the first of any sharing it.
    fn place(&self, handle: u32) -> Option<usize> {
        first_of(&self.by_handle, handle)
    }

    /// The window behind window `handle`: the first naming it in front.
    fn behind(&self, handle: u32) -> Option<&'a Stood> {
        first_of(&self.behind, handle).map(|at| &self.windows[at])
    }

    /// How window `handle` stands: a carried pane is attached to the nearest
    /// window behind it that is no pane, where there is one; every other
    /// window is one of its own.
    #[must_use]
    pub fn standing(&self, handle: u32) -> Standing {
        let Some(window) = self.place(handle).map(|at| &self.windows[at]) else {
            return Standing::Own;
        };
        if !window.carried() {
            return Standing::Own;
        }
        let mut at = handle;
        // Each step goes one window further back, so the walk ends within the
        // stack however its links are drawn.
        for _ in 0..self.windows.len() {
            let Some(behind) = self.behind(at) else {
                return Standing::Own;
            };
            if !behind.pane() {
                return Standing::Pane {
                    parent: behind.handle,
                    framed: window.bordered,
                };
            }
            at = behind.handle;
        }
        Standing::Own
    }
}

/// The place of the first entry of sorted `pairs` keyed `key`.
fn first_of(pairs: &[(u32, usize)], key: u32) -> Option<usize> {
    let at = pairs.partition_point(|&(of, _)| of < key);
    pairs
        .get(at)
        .filter(|&&(of, _)| of == key)
        .map(|&(_, place)| place)
}

/// How an open Wimp window stands on the desktop now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Was {
    /// A window of its own.
    Own,
    /// A pane attached to window `parent` at `offset` pixels from its client,
    /// framed where `framed`; `alive` while the desktop window it was attached
    /// to still stands, since it went with it.
    Pane {
        /// The window it is attached to.
        parent: u32,
        /// Whether it is framed.
        framed: bool,
        /// Where its client stands from its parent's.
        offset: (i32, i32),
        /// Whether its desktop window still stands.
        alive: bool,
    },
}

/// One open Wimp window as the panes are planned from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    /// The window.
    pub stood: Stood,
    /// How it stands on the desktop now.
    pub was: Was,
    /// Where its task last opened it, in OS units.
    pub visible: [i32; 4],
    /// The OS units a pixel is across.
    pub unit: i32,
}

/// What a window is to become on the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    /// A window of its own.
    Own,
    /// A pane attached to window `parent`, its client `offset` pixels from
    /// the parent's, framed where `framed`.
    Pane {
        /// The window it is attached to.
        parent: u32,
        /// Whether it is framed.
        framed: bool,
        /// Where its client stands from its parent's.
        offset: (i32, i32),
    },
}

/// One step settling a session's panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Open window `handle` on the desktop again as `to`, closing the desktop
    /// window it had first where `closing`.
    Reopen {
        /// The window.
        handle: u32,
        /// What it becomes.
        to: To,
        /// Whether its desktop window still stands to be closed.
        closing: bool,
    },
    /// Open newly shown window `handle` on the desktop as `to`.
    Open {
        /// The window.
        handle: u32,
        /// What it becomes.
        to: To,
    },
    /// Put pane `handle`'s client `offset` pixels from its parent's.
    Place {
        /// The pane.
        handle: u32,
        /// Where it goes.
        offset: (i32, i32),
    },
}

/// The steps settling the panes of `held`, the windows open on the desktop,
/// and of `unplaced`, windows newly shown at the visible areas given: every
/// window to become one of its own reopened first, then every pane attached
/// anew, then the new windows opened, then the panes that stay attached
/// placed. `None` where there is no memory to plan.
#[must_use]
pub fn plan(held: &[Held], unplaced: &[(Stood, [i32; 4])]) -> Option<Vec<Step>> {
    let mut stood = Vec::new();
    stood
        .try_reserve_exact(held.len().saturating_add(unplaced.len()))
        .ok()?;
    stood.extend(held.iter().map(|window| window.stood));
    stood.extend(unplaced.iter().map(|&(window, _)| window));
    let stack = Stack::of(&stood)?;
    // The held windows come first in the stack, so a place before their
    // count is theirs.
    let held_at = |handle: u32| stack.place(handle).and_then(|at| held.get(at));
    let to = |handle: u32, visible: [i32; 4]| match stack.standing(handle) {
        Standing::Pane { parent, framed } => held_at(parent).map_or(To::Own, |by| To::Pane {
            parent,
            framed,
            offset: placing::distance(
                placing::corner(by.visible),
                placing::corner(visible),
                by.unit,
            ),
        }),
        Standing::Own => To::Own,
    };
    let mut owned = Vec::new();
    let mut panes = Vec::new();
    let mut places = Vec::new();
    for steps in [&mut owned, &mut panes, &mut places] {
        steps.try_reserve_exact(held.len()).ok()?;
    }
    let mut reopened: Vec<u32> = Vec::new();
    reopened.try_reserve_exact(held.len()).ok()?;
    for window in held {
        let handle = window.stood.handle;
        if to(handle, window.visible) == To::Own && window.was != Was::Own {
            reopened.push(handle);
            owned.push(Step::Reopen {
                handle,
                to: To::Own,
                closing: false,
            });
        }
    }
    reopened.sort_unstable();
    let stands = |was: Was| match was {
        Was::Own => true,
        Was::Pane { parent, alive, .. } => alive && reopened.binary_search(&parent).is_err(),
    };
    for step in &mut owned {
        if let Step::Reopen {
            handle, closing, ..
        } = step
        {
            *closing = held_at(*handle).is_some_and(|window| stands(window.was));
        }
    }
    for window in held {
        let handle = window.stood.handle;
        let wanted = to(handle, window.visible);
        match (window.was, wanted) {
            (_, To::Own) => {}
            (
                Was::Pane {
                    parent,
                    framed,
                    offset,
                    ..
                },
                To::Pane {
                    parent: to,
                    framed: framing,
                    offset: at,
                },
            ) if (parent, framed) == (to, framing) && stands(window.was) => {
                if offset != at {
                    places.push(Step::Place { handle, offset: at });
                }
            }
            (was, to) => panes.push(Step::Reopen {
                handle,
                to,
                closing: stands(was),
            }),
        }
    }
    let mut steps = Vec::new();
    steps
        .try_reserve_exact(
            owned
                .len()
                .saturating_add(panes.len())
                .saturating_add(unplaced.len())
                .saturating_add(places.len()),
        )
        .ok()?;
    steps.extend(owned);
    steps.extend(panes);
    steps.extend(unplaced.iter().map(|&(window, visible)| Step::Open {
        handle: window.handle,
        to: to(window.handle, visible),
    }));
    steps.extend(places);
    Some(steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_riscos_kernel::desktop::wimp::handle::NONE;
    use tairix_riscos_kernel::desktop::wimp::window::TITLE;

    /// Window `handle` behind `in_front`, its flags `furniture`.
    const fn stood(handle: u32, in_front: u32, furniture: u32) -> Stood {
        Stood {
            handle,
            in_front,
            furniture,
            bordered: true,
        }
    }

    #[test]
    fn a_pane_is_attached_to_the_nearest_window_behind_it_that_is_no_pane() {
        // Front to back: a toolbar pane, a status pane, their window, another.
        let windows = [
            stood(1, NONE, PANE),
            stood(2, 1, PANE),
            stood(3, 2, TITLE),
            stood(4, 3, TITLE),
        ];
        for pane in [1, 2] {
            assert_eq!(
                Stack::of(&windows).expect("memory").standing(pane),
                Standing::Pane {
                    parent: 3,
                    framed: true
                },
                "pane {pane}"
            );
        }
        assert_eq!(
            Stack::of(&windows).expect("memory").standing(3),
            Standing::Own
        );
        assert_eq!(
            Stack::of(&windows).expect("memory").standing(4),
            Standing::Own
        );
    }

    #[test]
    fn a_pane_with_a_title_bar_or_nothing_behind_it_stands_on_its_own() {
        let windows = [
            stood(1, NONE, PANE | TITLE),
            stood(2, 1, TITLE),
            stood(5, 2, PANE),
        ];
        assert_eq!(
            Stack::of(&windows).expect("memory").standing(1),
            Standing::Own,
            "dragged on its own"
        );
        assert_eq!(
            Stack::of(&windows).expect("memory").standing(5),
            Standing::Own,
            "nothing behind it"
        );
        assert_eq!(
            Stack::of(&windows).expect("memory").standing(9),
            Standing::Own,
            "not open"
        );
    }

    #[test]
    fn a_pane_without_a_border_is_borderless_and_a_broken_stack_ends() {
        let windows = [
            Stood {
                bordered: false,
                ..stood(1, NONE, PANE)
            },
            stood(2, 1, 0),
        ];
        assert_eq!(
            Stack::of(&windows).expect("memory").standing(1),
            Standing::Pane {
                parent: 2,
                framed: false
            }
        );
        // Two panes each claiming to stand behind the other.
        let looped = [stood(1, 2, PANE), stood(2, 1, PANE)];
        assert_eq!(
            Stack::of(&looped).expect("memory").standing(1),
            Standing::Own
        );
    }

    /// Window `stood` held as `was`, shown at `visible` two OS units a pixel.
    const fn held(stood: Stood, was: Was, visible: [i32; 4]) -> Held {
        Held {
            stood,
            was,
            visible,
            unit: 2,
        }
    }

    const WINDOW: [i32; 4] = [100, 200, 700, 600];
    const TOOLBAR: [i32; 4] = [100, 600, 700, 680];

    #[test]
    fn a_new_pane_opens_on_its_window_at_its_offset_or_on_its_own_without_one() {
        let window = held(stood(3, NONE, TITLE), Was::Own, WINDOW);
        let pane = (stood(1, NONE, PANE), TOOLBAR);
        let parented = [Held {
            stood: stood(3, 1, TITLE),
            ..window
        }];
        assert_eq!(
            plan(&parented, &[pane]),
            Some(alloc::vec![Step::Open {
                handle: 1,
                to: To::Pane {
                    parent: 3,
                    framed: true,
                    offset: (0, -40),
                },
            }]),
            "its client 80 OS units above its window's"
        );
        assert_eq!(
            plan(&[window], &[pane]),
            Some(alloc::vec![Step::Open {
                handle: 1,
                to: To::Own
            }]),
            "nothing behind it"
        );
    }

    #[test]
    fn a_pane_staying_on_its_window_is_only_placed_where_its_offset_changed() {
        let attached = Was::Pane {
            parent: 3,
            framed: true,
            offset: (0, -40),
            alive: true,
        };
        let windows = |pane_at: [i32; 4]| {
            [
                held(stood(1, NONE, PANE), attached, pane_at),
                held(stood(3, 1, TITLE), Was::Own, WINDOW),
            ]
        };
        assert_eq!(plan(&windows(TOOLBAR), &[]), Some(alloc::vec![]));
        assert_eq!(
            plan(&windows([120, 600, 720, 680]), &[]),
            Some(alloc::vec![Step::Place {
                handle: 1,
                offset: (10, -40)
            }])
        );
    }

    #[test]
    fn a_pane_whose_window_closed_or_that_stopped_being_one_is_opened_again() {
        let attached = Was::Pane {
            parent: 3,
            framed: true,
            offset: (0, -40),
            alive: false,
        };
        let live = Was::Pane {
            parent: 3,
            framed: true,
            offset: (0, -40),
            alive: true,
        };
        let windows = [
            held(stood(1, NONE, PANE), attached, TOOLBAR),
            held(stood(4, 1, TITLE), Was::Own, WINDOW),
        ];
        assert_eq!(
            plan(&windows, &[]),
            Some(alloc::vec![Step::Reopen {
                handle: 1,
                to: To::Pane {
                    parent: 4,
                    framed: true,
                    offset: (0, -40)
                },
                closing: false,
            }]),
            "its window gone, it went with it: nothing to close"
        );
        let unpaned = [
            held(stood(1, NONE, TITLE), live, TOOLBAR),
            held(stood(3, 1, TITLE), Was::Own, WINDOW),
        ];
        assert_eq!(
            plan(&unpaned, &[]),
            Some(alloc::vec![Step::Reopen {
                handle: 1,
                to: To::Own,
                closing: true,
            }])
        );
        let reframed = [
            held(
                Stood {
                    bordered: false,
                    ..stood(1, NONE, PANE)
                },
                live,
                TOOLBAR,
            ),
            held(stood(3, 1, TITLE), Was::Own, WINDOW),
        ];
        assert_eq!(
            plan(&reframed, &[]),
            Some(alloc::vec![Step::Reopen {
                handle: 1,
                to: To::Pane {
                    parent: 3,
                    framed: false,
                    offset: (0, -40)
                },
                closing: true,
            }])
        );
    }

    #[test]
    fn a_window_that_stopped_being_a_pane_is_its_own_before_a_pane_attaches_to_it() {
        // Window 3 was a pane of 5; it no longer is, and pane 1 now stands in
        // front of it.
        let windows = [
            held(
                stood(1, NONE, PANE),
                Was::Pane {
                    parent: 3,
                    framed: true,
                    offset: (0, -40),
                    alive: true,
                },
                TOOLBAR,
            ),
            held(
                stood(3, 1, TITLE),
                Was::Pane {
                    parent: 5,
                    framed: true,
                    offset: (0, 0),
                    alive: true,
                },
                WINDOW,
            ),
            held(stood(5, 3, TITLE), Was::Own, WINDOW),
        ];
        assert_eq!(
            plan(&windows, &[]),
            Some(alloc::vec![
                Step::Reopen {
                    handle: 3,
                    to: To::Own,
                    closing: true,
                },
                Step::Reopen {
                    handle: 1,
                    to: To::Pane {
                        parent: 3,
                        framed: true,
                        offset: (0, -40)
                    },
                    closing: false,
                },
            ]),
            "the pane goes with the window it was attached to, then attaches again"
        );
    }
}
