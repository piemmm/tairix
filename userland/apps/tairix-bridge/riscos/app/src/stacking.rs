//! A session's Wimp windows kept in one stacking order with the desktop
//! (`plans/RISCOS-EMULATOR.md` §9.3): where the user or the window manager
//! puts one, its task is asked to open it there, as RISC OS asks; where its
//! task puts one, the desktop is asked to restack it.

use alloc::vec::Vec;

use tairix_abi::window_ipc::StackPlace;
use tairix_riscos_kernel::desktop::wimp::handle::NONE;

/// Who put a window somewhere in the stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restacker {
    /// The user or the window manager, so its task is to be asked to open
    /// it there.
    Desktop,
    /// Its task, so the desktop is to be asked to restack it.
    Task,
}

/// A Wimp window's place in the stack as the front end follows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    /// Its handle.
    pub handle: u32,
    /// The window its task last opened it directly behind, [`NONE`] for none.
    pub in_front: u32,
    /// How many of the front end's windows the desktop last said stand in
    /// front of it.
    pub depth: Option<u32>,
    /// Who last put it somewhere the other is yet to follow.
    pub restacked: Option<Restacker>,
}

/// What following one window's place asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Its task asked to open it behind `behind`, [`NONE`] for frontmost.
    Ask {
        /// The window.
        handle: u32,
        /// The window it is to lie behind.
        behind: u32,
    },
    /// The desktop asked to put it against `anchor`.
    Restack {
        /// The window.
        handle: u32,
        /// The window it goes against.
        anchor: u32,
        /// Which side of `anchor`.
        place: StackPlace,
    },
}

/// What following the places of a session's `windows` asks, or `None` while
/// the desktop's reports are still arriving and two of them claim one depth,
/// or where there is no memory to work it out. A window the desktop has not
/// yet placed is left for a later call.
#[must_use]
pub fn follow(windows: &[Placed]) -> Option<Vec<Follow>> {
    let mut order: Vec<(u32, usize)> = Vec::new();
    order.try_reserve_exact(windows.len()).ok()?;
    order.extend(
        windows
            .iter()
            .enumerate()
            .filter_map(|(index, window)| Some((window.depth?, index))),
    );
    order.sort_unstable();
    if order.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    let mut follows = Vec::new();
    follows.try_reserve_exact(order.len()).ok()?;
    let handle_at = |at: usize| order.get(at).map(|&(_, index)| windows[index].handle);
    for (at, &(_, index)) in order.iter().enumerate() {
        let window = windows[index];
        let in_front = at.checked_sub(1).and_then(handle_at).unwrap_or(NONE);
        if window.in_front == in_front {
            continue;
        }
        match window.restacked {
            Some(Restacker::Desktop) => follows.push(Follow::Ask {
                handle: window.handle,
                behind: in_front,
            }),
            // Brought to the front, it goes in front of the window there.
            Some(Restacker::Task) => follows.push(match window.in_front {
                NONE => Follow::Restack {
                    handle: window.handle,
                    anchor: handle_at(0).unwrap_or(NONE),
                    place: StackPlace::InFront,
                },
                anchor => Follow::Restack {
                    handle: window.handle,
                    anchor,
                    place: StackPlace::Behind,
                },
            }),
            None => {}
        }
    }
    Some(follows)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Window `handle`, opened by its task behind `in_front`, the desktop
    /// having it at `depth`.
    const fn placed(
        handle: u32,
        in_front: u32,
        depth: u32,
        restacked: Option<Restacker>,
    ) -> Placed {
        Placed {
            handle,
            in_front,
            depth: Some(depth),
            restacked,
        }
    }

    #[test]
    fn a_window_the_user_brought_forward_is_asked_of_its_task_and_nothing_else() {
        // The Wimp has 1 in front of 2; the user brought 2 forward.
        let windows = [
            placed(1, NONE, 1, None),
            placed(2, 1, 0, Some(Restacker::Desktop)),
        ];
        assert_eq!(
            follow(&windows),
            Some(alloc::vec![Follow::Ask {
                handle: 2,
                behind: NONE,
            }]),
            "the window it went in front of moved nowhere, so is asked nothing"
        );
    }

    #[test]
    fn a_window_its_task_put_behind_another_is_restacked_against_it() {
        let windows = [
            placed(1, NONE, 1, None),
            placed(2, 1, 0, Some(Restacker::Task)),
        ];
        assert_eq!(
            follow(&windows),
            Some(alloc::vec![Follow::Restack {
                handle: 2,
                anchor: 1,
                place: StackPlace::Behind,
            }])
        );
    }

    #[test]
    fn a_window_its_task_brought_to_the_front_goes_in_front_of_the_frontmost() {
        let windows = [
            placed(1, 3, 1, None),
            placed(2, NONE, 2, Some(Restacker::Task)),
            placed(3, 2, 0, None),
        ];
        assert_eq!(
            follow(&windows),
            Some(alloc::vec![Follow::Restack {
                handle: 2,
                anchor: 3,
                place: StackPlace::InFront,
            }])
        );
    }

    #[test]
    fn a_window_where_both_sides_agree_asks_nothing() {
        let windows = [
            placed(1, NONE, 0, Some(Restacker::Task)),
            placed(2, 1, 1, Some(Restacker::Desktop)),
        ];
        assert_eq!(follow(&windows), Some(alloc::vec![]));
    }

    #[test]
    fn nothing_is_followed_while_two_windows_claim_one_place() {
        let windows = [
            placed(1, NONE, 0, Some(Restacker::Desktop)),
            placed(2, 1, 0, Some(Restacker::Desktop)),
        ];
        assert_eq!(follow(&windows), None);
    }

    #[test]
    fn a_window_the_desktop_has_not_placed_is_left_out() {
        let windows = [
            Placed {
                handle: 1,
                in_front: NONE,
                depth: None,
                restacked: Some(Restacker::Task),
            },
            placed(2, 1, 0, Some(Restacker::Desktop)),
        ];
        assert_eq!(
            follow(&windows),
            Some(alloc::vec![Follow::Ask {
                handle: 2,
                behind: NONE,
            }]),
            "the one placed is asked where it stands among those placed"
        );
    }
}
