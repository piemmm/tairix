//! The Wimp's windows shown (`plans/RISCOS-EMULATOR.md` §9.3): each told as
//! it opens and as it changes, each told gone as it closes, before its
//! task's end is told; and the rows of each surface drawn on sent through
//! the damage ring while it has room, the rows still waiting once it fills
//! sent as it empties, each window in turn. The icon bar, the menu and a
//! drag are told after the windows.

use alloc::vec::Vec;

use tairix_collections::{BitVec, OrderedMap};
use tairix_riscos_kernel::context::ContextId;
use tairix_riscos_kernel::desktop::wimp::handle::NONE;
use tairix_riscos_kernel::desktop::wimp::window::{is_backdrop, is_carried, PANE};
use tairix_riscos_kernel::desktop::{Caret, WimpDesktop, WindowView};
use tairix_riscos_kernel::os::{len32, Os};
use tairix_sandbox::session::ShareWrite;
use tairix_sandbox::WorkerPort;

use super::{write_lines, Display, Record};
use tairix_riscos_kernel::desktop::TITLE_MOST;

use crate::protocol::{Context, Event, Nested, WindowShown, SCREEN_MOST};
use crate::ring::{RECORD_MOST, RING_BYTES};

/// What the front end was told of a window, and the rows of its surface
/// waiting to be sent.
pub(super) struct SeenWindow {
    context: Context,
    told: Told,
    pending: BitVec,
}

/// A window as it stood when told.
#[derive(PartialEq, Eq)]
struct Told {
    visible: [i32; 4],
    scroll: [i32; 2],
    extent: [i32; 4],
    least: [i32; 2],
    furniture: u32,
    bordered: bool,
    title: Vec<u8>,
    pixels: [u32; 2],
    in_front: u32,
    caret: Option<Caret>,
    answered: u32,
    /// Its nested windows, encoded as [`Nested`] carries them.
    nested: Vec<u8>,
}

impl Told {
    fn shown(&self) -> WindowShown<'_> {
        WindowShown {
            visible: self.visible,
            scroll: self.scroll,
            extent: self.extent,
            least: self.least,
            furniture: self.furniture,
            bordered: self.bordered,
            title: &self.title,
            pixels: self.pixels,
            in_front: self.in_front,
            caret: self.caret,
            answered: self.answered,
            nested: Nested::encoded(&self.nested),
        }
    }
}

/// An open window, as the front end is to be told it.
struct Open {
    window: u32,
    /// Its task's context.
    context: Context,
    told: Told,
    /// Whether it shows.
    shows: bool,
}

/// Whether window `view`, last told as `seen`, shows of itself: one its task
/// puts wholly off the screen does not, as on RISC OS, but one the user took
/// there does, the desktop keeping some of it in their reach.
fn shows(view: &WindowView<'_>, seen: Option<&SeenWindow>) -> bool {
    view.on_screen
        || seen.is_some_and(|SeenWindow { told, .. }| {
            let corner = |[x0, _, _, y1]: [i32; 4]| [x0, y1];
            told.answered != view.answered || corner(told.visible) == corner(view.visible)
        })
}

/// The windows `desktop` shows that the protocol carries, each with its
/// task's context and as the front end is to be told it, front to back, those
/// told before being `seen`: none where one was missed for want of memory.
fn shown(
    os: &mut Os<'_>,
    desktop: WimpDesktop,
    context_of: &dyn Fn(ContextId) -> Option<Context>,
    seen: &OrderedMap<u32, SeenWindow>,
) -> Option<Vec<(u32, Context, Told)>> {
    let mut open: Vec<Open> = Vec::new();
    let mut whole = true;
    (desktop.windows)(os, &mut |view| {
        let sized = view
            .pixels
            .iter()
            .all(|&side| (1..=SCREEN_MOST).contains(&side));
        let Some(context) = context_of(view.task).filter(|_| sized) else {
            return;
        };
        let title = &view.title[..view.title.len().min(TITLE_MOST)];
        let (Some(title), Some(nested)) = (
            tairix_util::fallible::copied(title),
            Nested::encode(view.nested),
        ) else {
            whole = false;
            return;
        };
        let told = Told {
            visible: view.visible,
            scroll: view.scroll,
            extent: view.extent,
            least: view.least,
            furniture: view.furniture,
            bordered: view.bordered,
            title,
            pixels: view.pixels,
            in_front: NONE,
            caret: view.caret,
            answered: view.answered,
            nested,
        };
        if !told.shown().is_carried() {
            return;
        }
        if open.try_reserve(1).is_ok() {
            open.push(Open {
                window: view.handle,
                context,
                told,
                shows: shows(view, seen.get(&view.handle)),
            });
        } else {
            whole = false;
        }
    });
    if whole {
        stacked(open)
    } else {
        None
    }
}

/// Those of `open`, front to back, that show, each told the window in front
/// of it: none where there was no memory. A backdrop is behind every window
/// and in front of none, wherever its task has it.
fn stacked(mut open: Vec<Open>) -> Option<Vec<(u32, Context, Told)>> {
    let mut shown = Vec::new();
    shown.try_reserve_exact(open.len()).ok()?;
    // A pane shows where the window behind it that carries it does.
    let mut carrier = None;
    for window in open.iter_mut().rev() {
        let flags = window.told.furniture;
        if is_carried(flags) {
            window.shows = carrier.unwrap_or(window.shows);
        } else if flags & PANE == 0 {
            carrier = Some(window.shows);
        }
    }
    let mut in_front = NONE;
    for Open {
        window,
        context,
        mut told,
        ..
    } in open.into_iter().filter(|open| open.shows)
    {
        if !is_backdrop(told.furniture) {
            told.in_front = core::mem::replace(&mut in_front, window);
        }
        shown.push((window, context, told));
    }
    Some(shown)
}

impl<P: WorkerPort, S: ShareWrite> Display<P, S> {
    /// The Wimp's windows shown where they changed, and the rows drawn on
    /// sent while the ring has room.
    pub(super) fn show_desktop(&mut self, os: &mut Os<'_>) {
        let contexts = core::mem::take(&mut self.contexts);
        // The context a task runs in, none for one the front end has not
        // been told of.
        self.show_tasks_desktop(os, &|task| {
            let (_, context) = contexts.iter().find(|&&(kernel, _)| kernel == task)?;
            Some(*context)
        });
        self.contexts = contexts;
    }

    fn show_tasks_desktop(
        &mut self,
        os: &mut Os<'_>,
        context_of: &dyn Fn(ContextId) -> Option<Context>,
    ) {
        self.take_released();
        let desktop = os.wimp_desktop();
        let generation = desktop.map(|desktop| (desktop.generation)(os));
        // Told once whole, else again on the next turn.
        if generation != self.desktop && self.tell_windows(os, desktop, context_of) {
            self.desktop = generation;
        }
        let bar = desktop.map(|desktop| (desktop.bar_generation)(os));
        if bar != self.bar_generation && self.tell_bar(os, desktop, context_of) {
            self.bar_generation = bar;
        }
        let windows_told = self.desktop == generation;
        self.tell_menu(os, desktop, windows_told, context_of);
        self.tell_drag(os, desktop);
        if let Some(desktop) = desktop {
            let windows = &mut self.windows;
            (desktop.damage)(os, &mut |window, first, last| {
                if let Some(seen) = windows.get_mut(&window) {
                    let rows = seen.pending.len();
                    seen.pending.set_range(
                        (first as usize).min(rows)..(last as usize + 1).min(rows),
                        true,
                    );
                }
            });
            self.send_window_lines(os, desktop);
        }
        self.port.borrow_mut().flush();
    }

    /// Each window told that opened or changed, and each told gone that
    /// closed, the windows as `desktop` has them: whether all of it was, none
    /// going untold for want of memory.
    fn tell_windows(
        &mut self,
        os: &mut Os<'_>,
        desktop: Option<WimpDesktop>,
        context_of: &dyn Fn(ContextId) -> Option<Context>,
    ) -> bool {
        let seen = &self.windows;
        let Some(open) = desktop.map_or(Some(Vec::new()), |desktop| {
            shown(os, desktop, context_of, seen)
        }) else {
            return false;
        };
        let mut whole = true;
        let mut handles: Vec<u32> = Vec::new();
        let mut gone: Vec<u32> = Vec::new();
        if handles.try_reserve_exact(open.len()).is_err()
            || gone.try_reserve_exact(self.windows.len()).is_err()
        {
            return false;
        }
        handles.extend(open.iter().map(|&(window, ..)| window));
        handles.sort_unstable();
        gone.extend(
            self.windows
                .keys()
                .copied()
                .filter(|window| handles.binary_search(window).is_err()),
        );
        for window in gone {
            self.window_gone(window);
        }
        for (window, context, told) in open {
            // One the desktop shows another way is another of its windows.
            if self
                .windows
                .get(&window)
                .is_some_and(|seen| is_backdrop(seen.told.furniture) != is_backdrop(told.furniture))
            {
                self.window_gone(window);
            }
            let fresh = match self.windows.get(&window) {
                Some(seen) if seen.context == context && seen.told == told => continue,
                Some(seen) => seen.context != context || seen.told.pixels != told.pixels,
                None => true,
            };
            if fresh {
                let Ok(pending) = BitVec::try_with_len(told.pixels[1] as usize, true) else {
                    whole = false;
                    continue;
                };
                self.windows.remove(&window);
                if self.windows.try_reserve(1).is_err() {
                    whole = false;
                    continue;
                }
                let seen = SeenWindow {
                    context,
                    told,
                    pending,
                };
                self.port.borrow_mut().send(&Event::Window {
                    context,
                    window,
                    shown: seen.told.shown(),
                });
                let _ = self.windows.try_insert(window, seen);
            } else if let Some(seen) = self.windows.get_mut(&window) {
                seen.told = told;
                self.port.borrow_mut().send(&Event::Window {
                    context,
                    window,
                    shown: seen.told.shown(),
                });
            }
        }
        whole
    }

    /// Window `window` told gone.
    fn window_gone(&mut self, window: u32) {
        self.drag_window_going(window);
        self.windows.remove(&window);
        self.port.borrow_mut().send(&Event::WindowGone { window });
    }

    /// The rows of the windows' surfaces waiting sent while the ring has room
    /// enough to send much, the turn of any other context's screen aside:
    /// whether any went.
    pub(super) fn show_window_rows(&mut self, os: &mut Os<'_>) -> bool {
        self.take_released();
        if self.ring.held() >= RING_BYTES / 2
            || !self
                .windows
                .values()
                .any(|seen| seen.pending.next_one(0).is_some())
        {
            return false;
        }
        let Some(desktop) = os.wimp_desktop() else {
            return false;
        };
        let had = self.ring.held();
        self.send_window_lines(os, desktop);
        self.port.borrow_mut().flush();
        self.ring.held() != had
    }

    /// The rows of each window's surface waiting sent, while the ring has
    /// room for them: from the window after the last one sent from, round
    /// to it, so no window's rows wait on another's.
    fn send_window_lines(&mut self, os: &mut Os<'_>, desktop: WimpDesktop) {
        let after = self.window_visited.wrapping_add(1);
        for before in [false, true] {
            let windows = if before {
                self.windows.range_mut(..after)
            } else {
                self.windows.range_mut(after..)
            };
            for (&window, seen) in windows {
                let [width, _] = seen.told.pixels;
                let line_bytes = width * 4;
                let per_record = (RECORD_MOST / line_bytes).max(1);
                let mut from = 0;
                while let Some(first) = seen.pending.next_one(from) {
                    let end = seen.pending.next_zero(first).unwrap_or(seen.pending.len());
                    let lines = len32(end - first).min(per_record);
                    let Some(placed) = self.ring.place(lines * line_bytes) else {
                        return;
                    };
                    let first = len32(first);
                    let record = Record {
                        lines: first..first + lines,
                        width,
                        offset: placed.offset,
                    };
                    let mut read = |os: &mut Os<'_>, row, out: &mut Vec<u32>| {
                        (desktop.line)(os, window, row, out)
                    };
                    if !write_lines(&mut self.share, &mut self.line, os, &mut read, &record) {
                        return;
                    }
                    self.ring.take(placed);
                    seen.pending
                        .set_range(first as usize..(first + lines) as usize, false);
                    self.port.borrow_mut().send(&Event::WindowDamage {
                        window,
                        first,
                        lines,
                        offset: placed.offset,
                    });
                    self.window_visited = window;
                    from = (first + lines) as usize;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tairix_riscos_kernel::desktop::wimp::window::{BACKDROP, TITLE};

    fn open(window: u32, furniture: u32, shows: bool) -> Open {
        let told = Told {
            visible: [0, 0, 64, 64],
            scroll: [0; 2],
            extent: [0, -64, 64, 0],
            least: [0; 2],
            furniture,
            bordered: false,
            title: Vec::new(),
            pixels: [32, 32],
            in_front: NONE,
            caret: None,
            answered: 0,
            nested: Vec::new(),
        };
        Open {
            window,
            context: 1,
            told,
            shows,
        }
    }

    #[test]
    fn a_backdrop_is_in_front_of_no_window_and_told_none_in_front_of_it() {
        let open = alloc::vec![
            open(5, TITLE, true),
            open(7, BACKDROP, true),
            open(9, PANE, true),
            open(11, TITLE, false),
            open(13, TITLE, true),
            open(15, BACKDROP, true),
        ];
        let shown = stacked(open).expect("memory");
        let told: Vec<(u32, u32)> = shown
            .iter()
            .map(|(window, _, told)| (*window, told.in_front))
            .collect();
        assert_eq!(
            told,
            [(5, NONE), (7, NONE), (13, 5), (15, NONE)],
            "a pane hidden with the window behind it that carries it"
        );
    }
}
