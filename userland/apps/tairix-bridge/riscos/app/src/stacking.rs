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

/// What following the places of a session's windows comes to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Follows {
    /// What is asked, in the order it is to be.
    pub asks: Vec<Follow>,
    /// The windows followed. Any other's place is left for a later call, the
    /// desktop having yet to place it or the window it goes behind.
    pub settled: Vec<u32>,
}

/// What following the places of a session's `windows` comes to, or `None`
/// while the desktop's reports are still arriving and two of them claim one
/// depth, or where there is no memory to work it out.
#[must_use]
pub fn follow(windows: &[Placed]) -> Option<Follows> {
    let mut order = placed_order(windows)?;
    let mut follows = Follows::default();
    follows.asks.try_reserve_exact(windows.len()).ok()?;
    follows.settled.try_reserve_exact(windows.len()).ok()?;
    for (at, &index) in order.iter().enumerate() {
        let window = windows[index];
        if window.restacked == Some(Restacker::Task) {
            continue;
        }
        follows.settled.push(window.handle);
        let behind = at
            .checked_sub(1)
            .map_or(NONE, |front| windows[order[front]].handle);
        if window.restacked == Some(Restacker::Desktop) && window.in_front != behind {
            follows.asks.push(Follow::Ask {
                handle: window.handle,
                behind,
            });
        }
    }
    // Front to back, so each goes behind one that is where it is to be.
    for index in told_order(windows)? {
        let window = windows[index];
        if window.restacked != Some(Restacker::Task) {
            continue;
        }
        let at = |handle| order.iter().position(|&at| windows[at].handle == handle);
        let anchor = at(window.in_front);
        let Some(from) = at(window.handle).filter(|_| anchor.is_some() || window.in_front == NONE)
        else {
            continue;
        };
        follows.settled.push(window.handle);
        if from.checked_sub(1) == anchor {
            continue;
        }
        let (against, place) = match anchor {
            Some(anchor) => (anchor, StackPlace::Behind),
            None => (0, StackPlace::InFront),
        };
        follows.asks.push(Follow::Restack {
            handle: window.handle,
            anchor: windows[order[against]].handle,
            place,
        });
        order.remove(from);
        let to = anchor.map_or(0, |anchor| anchor + usize::from(anchor < from));
        order.insert(to, index);
    }
    Some(follows)
}

/// Which of `windows` the desktop has where, the frontmost first.
fn placed_order(windows: &[Placed]) -> Option<Vec<usize>> {
    let mut depths: Vec<(u32, usize)> = Vec::new();
    depths.try_reserve_exact(windows.len()).ok()?;
    let placed = windows.iter().enumerate();
    depths.extend(placed.filter_map(|(index, window)| Some((window.depth?, index))));
    depths.sort_unstable();
    if depths.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    let mut order = Vec::new();
    order.try_reserve_exact(windows.len()).ok()?;
    order.extend(depths.iter().map(|&(_, index)| index));
    Some(order)
}

/// Which of `windows` their tasks have where, the frontmost first, as far as
/// each is told to lie behind another of them.
fn told_order(windows: &[Placed]) -> Option<Vec<usize>> {
    let mut behind: Vec<(u32, usize)> = Vec::new();
    behind.try_reserve_exact(windows.len()).ok()?;
    let told = windows.iter().enumerate();
    behind.extend(told.map(|(index, window)| (window.in_front, index)));
    behind.sort_unstable();
    let mut order = Vec::new();
    order.try_reserve_exact(windows.len()).ok()?;
    let mut front = NONE;
    while order.len() < windows.len() {
        let Ok(at) = behind.binary_search_by_key(&front, |&(front, _)| front) else {
            break;
        };
        let index = behind[at].1;
        order.push(index);
        front = windows[index].handle;
    }
    Some(order)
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

    /// What following `windows` asks.
    fn asks(windows: &[Placed]) -> Vec<Follow> {
        follow(windows).expect("the reports agree").asks
    }

    /// The desktop's `order` of handles once it has done what `asked` asks.
    fn restacked(order: &[u32], asked: &[Follow]) -> Vec<u32> {
        let mut order = order.to_vec();
        for ask in asked {
            let Follow::Restack {
                handle,
                anchor,
                place,
            } = *ask
            else {
                panic!("{ask:?} asks the task");
            };
            order.retain(|&other| other != handle);
            let at = order.iter().position(|&other| other == anchor);
            let at = at.expect("the window it goes against");
            order.insert(at + usize::from(place == StackPlace::Behind), handle);
        }
        order
    }

    #[test]
    fn a_window_the_user_brought_forward_is_asked_of_its_task_and_nothing_else() {
        // The Wimp has 1 in front of 2; the user brought 2 forward.
        let windows = [
            placed(1, NONE, 1, None),
            placed(2, 1, 0, Some(Restacker::Desktop)),
        ];
        assert_eq!(
            asks(&windows),
            [Follow::Ask {
                handle: 2,
                behind: NONE,
            }],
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
            asks(&windows),
            [Follow::Restack {
                handle: 2,
                anchor: 1,
                place: StackPlace::Behind,
            }]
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
            asks(&windows),
            [Follow::Restack {
                handle: 2,
                anchor: 3,
                place: StackPlace::InFront,
            }]
        );
    }

    #[test]
    fn a_window_where_both_sides_agree_asks_nothing() {
        let windows = [
            placed(1, NONE, 0, Some(Restacker::Task)),
            placed(2, 1, 1, Some(Restacker::Desktop)),
        ];
        assert_eq!(asks(&windows), []);
    }

    #[test]
    fn nothing_is_followed_while_two_windows_claim_one_place() {
        let windows = [
            placed(1, NONE, 0, Some(Restacker::Desktop)),
            placed(2, 1, 0, Some(Restacker::Desktop)),
        ];
        assert_eq!(follow(&windows), None);
    }

    /// Three windows opened together, each put in front of the last by the
    /// desktop.
    #[test]
    fn windows_opened_together_are_put_in_their_task_s_order() {
        const TASK: Option<Restacker> = Some(Restacker::Task);
        let windows = [
            placed(1, NONE, 2, TASK),
            placed(2, 1, 1, TASK),
            placed(3, 2, 0, TASK),
        ];
        let asked = asks(&windows);
        assert_eq!(
            asked,
            [
                Follow::Restack {
                    handle: 1,
                    anchor: 3,
                    place: StackPlace::InFront,
                },
                Follow::Restack {
                    handle: 2,
                    anchor: 1,
                    place: StackPlace::Behind,
                }
            ],
            "the last is where it is to be by then"
        );
        assert_eq!(restacked(&[3, 2, 1], &asked), [1, 2, 3]);
    }

    /// Whatever order the desktop has windows in, their tasks' is what the
    /// restacks asked leave, however many of them each task moved.
    #[test]
    fn whatever_the_desktop_s_order_the_tasks_is_what_it_is_brought_to() {
        const HANDLES: [u32; 4] = [11, 5, 8, 2];
        for turn in 0..24_usize {
            let (mut rest, mut n) = (HANDLES.to_vec(), turn);
            let mut taken = |left: usize| {
                let at = n % left;
                n /= left;
                rest.remove(at)
            };
            let order = [4, 3, 2, 1].map(&mut taken);
            let mut in_front = NONE;
            let mut windows = HANDLES.map(|handle| {
                let depth = (0..).zip(order).find(|&(_, at)| at == handle);
                let (depth, _) = depth.expect("one of them");
                let behind = core::mem::replace(&mut in_front, handle);
                placed(handle, behind, depth, Some(Restacker::Task))
            });
            windows.sort_unstable_by_key(|window| window.handle);
            assert_eq!(
                restacked(&order, &asks(&windows)),
                HANDLES,
                "from {order:?}"
            );
        }
    }

    #[test]
    fn a_window_the_desktop_has_not_placed_is_left_for_later_and_so_is_one_behind_it() {
        let unplaced = Placed {
            handle: 1,
            in_front: NONE,
            depth: None,
            restacked: Some(Restacker::Task),
        };
        let user_s = placed(2, 1, 0, Some(Restacker::Desktop));
        assert_eq!(
            follow(&[unplaced, user_s]),
            Some(Follows {
                asks: alloc::vec![Follow::Ask {
                    handle: 2,
                    behind: NONE,
                }],
                settled: alloc::vec![2],
            }),
            "the one placed is asked where it stands among those placed"
        );
        let task_s = placed(2, 1, 0, Some(Restacker::Task));
        assert_eq!(follow(&[unplaced, task_s]), Some(Follows::default()));
        let both = [placed(1, NONE, 1, Some(Restacker::Task)), task_s];
        assert_eq!(follow(&both).expect("followed").settled, [1, 2]);
    }
}
