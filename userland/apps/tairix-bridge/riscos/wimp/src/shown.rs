//! The windows as the desktop shows them (`plans/RISCOS-EMULATOR.md` §9.3):
//! what the session's worker reads of the Window Manager after each turn —
//! the open windows, the frontmost first; the rows of their surfaces drawn
//! on since it last asked; and those rows' pixels — and what the user asks
//! of a window, put to its task. A window's title is read in its task's
//! context, where its indirected text is, and kept for the desktop.

use alloc::vec::Vec;

use tairix_collections::BitVec;
use tairix_riscos_kernel::context::ContextId;
use tairix_riscos_kernel::desktop::wimp::handle;
use tairix_riscos_kernel::desktop::wimp::reason::{
    CLOSE_WINDOW_REQUEST, OPEN_WINDOW_REQUEST, SCROLL_REQUEST,
};
use tairix_riscos_kernel::desktop::{
    Asked, Caret, Furniture, NestedView, WimpDesktop, WindowView, NESTED_MOST, RING_MOST,
    TASK_NAME_MOST, TITLE_MOST,
};
use tairix_riscos_kernel::os::{Fail, Os};

use crate::icon::flag;
use crate::message::{Message, To};
use crate::window::flag as window_flag;

/// The Window Manager's windows, registered while it is live.
pub(crate) const DESKTOP: WimpDesktop = WimpDesktop {
    generation,
    windows,
    damage,
    line,
    ask,
    input: crate::input::input,
    task_generation,
    tasks,
    quit,
    command_window: crate::commandwindow::started,
    command_title: crate::commandwindow::title,
    bar_generation: crate::bar::generation,
    bar: crate::bar::each,
    menu_generation: crate::menu::generation,
    menu: crate::menu::each,
    drag_generation: crate::drag::generation,
    drag: crate::drag::each,
    answer_menu: crate::menu::answer,
};

fn task_generation(os: &mut Os<'_>) -> u64 {
    crate::with_tasks(os, |tasks| tasks.generation).unwrap_or(0)
}

/// Each task's context and name, the name read from where the Task Manager
/// gives it.
fn tasks(os: &mut Os<'_>, each: &mut dyn FnMut(ContextId, &[u8])) -> Result<(), Fail> {
    let tasks = crate::with_tasks(os, |tasks| {
        let mut listed = Vec::new();
        listed.try_reserve_exact(tasks.tasks().count()).ok()?;
        listed.extend(tasks.tasks().map(|task| (task.context, task.name_at)));
        Some(listed)
    })?
    .ok_or_else(|| os.no_memory())?;
    for (context, name_at) in tasks {
        let (name, _) = os.read_until(name_at, TASK_NAME_MOST, |b| b == 0)?;
        each(context, &name);
    }
    Ok(())
}

fn quit(os: &mut Os<'_>, context: ContextId) -> bool {
    crate::with_tasks(os, |tasks| {
        tasks
            .handle_of(context)
            .is_some_and(|handle| tasks.quit_task(handle))
    })
    .unwrap_or(false)
}

/// What tasks have drawn taken into their windows, what the current
/// context's has just drawn straight onto the screen among it, before the
/// desktop looks at them.
fn take_in(os: &mut Os<'_>) {
    crate::outside::settle(os);
    crate::backdrop::settle(os);
}

/// What changes as the windows the desktop shows do, a backdrop's with what
/// is drawn on it.
fn generation(os: &mut Os<'_>) -> u64 {
    take_in(os);
    crate::with(os, |wimp| wimp.windows.generation()).unwrap_or(0)
}

/// The windows nested in top-level window `top` as the desktop draws their
/// furniture, each one's ring of rectangles in `rings`: none where `top` has
/// none, or where there is no room to say.
fn nested(
    windows: &crate::window::Windows,
    top: u32,
    furniture: Furniture,
    rings: &mut Vec<[i32; 4]>,
) -> Vec<(u32, core::ops::Range<usize>)> {
    let mut each = Vec::new();
    if windows
        .get(top)
        .is_none_or(|window| window.children.is_empty())
    {
        return each;
    }
    let Some(tree) = crate::nest::tree(windows, top, furniture) else {
        return each;
    };
    for shown in tree.iter().filter(|shown| shown.handle != top) {
        if each.len() == NESTED_MOST || each.try_reserve(1).is_err() {
            break;
        }
        let from = rings.len();
        let ring = &shown.ring.rects()[..shown.ring.rects().len().min(RING_MOST)];
        if rings.try_reserve(ring.len()).is_err() {
            break;
        }
        rings.extend(ring.iter().map(|rect| rect.words().map(u32::cast_signed)));
        each.push((shown.handle, from..rings.len()));
    }
    each
}

fn windows(os: &mut Os<'_>, each: &mut dyn FnMut(&WindowView<'_>)) {
    let screen = os.desktop_screen();
    let (bounds, furniture) = (crate::canvas::whole(&screen), screen.furniture);
    let _ = crate::with(os, |wimp| {
        let caret = wimp.caret;
        for &handle in wimp.windows.stack() {
            let Some(window) = wimp.windows.get(handle) else {
                continue;
            };
            let drawn = caret
                .filter(|caret| wimp.windows.top_of(caret.window) == Some(handle))
                .and_then(|caret| {
                    let [x, y, height] = caret.drawn()?;
                    let (dx, dy) = wimp.windows.get(caret.window)?.work_to_screen();
                    let at = [x + dx, y + dy, height];
                    let clip = crate::nest::clip_of(&wimp.windows, caret.window)?;
                    let inside = clip.x0 <= at[0]
                        && at[0] < clip.x1
                        && clip.y0 <= at[1]
                        && at[1] + at[2] <= clip.y1;
                    let [_, red, green, blue] = caret.ink(&wimp.colours).to_le_bytes();
                    let ink = u32::from_be_bytes([0, red, green, blue]);
                    inside.then_some(Caret { at, ink })
                });
            let (Some((shows, pixels)), Some(task)) =
                (window.shows_at(screen.eig), wimp.tasks.task(window.owner))
            else {
                continue;
            };
            let backdrop = window.backdrop.is_some();
            let mut rings = Vec::new();
            let children = nested(&wimp.windows, handle, furniture, &mut rings);
            let mut views = Vec::new();
            if views.try_reserve_exact(children.len()).is_err() {
                continue;
            }
            views.extend(children.into_iter().filter_map(|(child, ring)| {
                let nested = wimp.windows.get(child)?;
                let siblings = nested
                    .parent
                    .and_then(|parent| wimp.windows.get(parent))
                    .map_or(&[][..], |parent| parent.children.as_slice());
                let in_front = siblings
                    .iter()
                    .position(|&sibling| sibling == child)
                    .and_then(|at| at.checked_sub(1))
                    .map_or(handle::NONE, |at| siblings[at]);
                Some(NestedView {
                    handle: child,
                    in_front,
                    outline: nested.outline(furniture).words().map(u32::cast_signed),
                    visible: nested.visible.words().map(u32::cast_signed),
                    scroll: [nested.scroll.0, nested.scroll.1],
                    extent: nested.extent.words().map(u32::cast_signed),
                    furniture: nested.furniture()
                        | nested.flags
                            & (window_flag::SCROLL_REPEAT | window_flag::SCROLL_DEBOUNCED),
                    focused: wimp.caret.is_some_and(|caret| caret.window == child),
                    title: &nested.title_text,
                    ring: &rings[ring],
                })
            }));
            each(&WindowView {
                handle,
                task: task.context,
                visible: shows.words().map(u32::cast_signed),
                scroll: [window.scroll.0, window.scroll.1],
                extent: window.extent.words().map(u32::cast_signed),
                least: window.least(furniture).into(),
                furniture: if backdrop {
                    window_flag::BACKDROP
                } else {
                    window.furniture()
                        | window.flags
                            & (window_flag::PANE
                                | window_flag::SCROLL_REPEAT
                                | window_flag::SCROLL_DEBOUNCED)
                },
                bordered: window.bordered(),
                title: &window.title_text,
                pixels,
                caret: drawn.filter(|_| !backdrop),
                answered: window.answered,
                on_screen: window
                    .outlined(shows, furniture)
                    .intersection(bounds)
                    .is_some(),
                nested: &views,
            });
        }
    });
}

/// The rows of each top-level window's pixels drawn on; a nested window's
/// reach the desktop copied into its top-level window's.
fn damage(os: &mut Os<'_>, each: &mut dyn FnMut(u32, u32, u32)) {
    take_in(os);
    let _ = crate::with(os, |wimp| {
        for window in wimp.windows.all_mut() {
            let handle = window.handle;
            let mut told = |first, last| each(handle, first, last);
            match &mut window.backdrop {
                Some(backdrop) => take_rows(backdrop.changed(), &mut told),
                None if window.parent.is_none() => take_rows(&mut window.damaged, &mut told),
                None => {}
            }
            window.damaged.fill(false);
        }
    });
}

/// Each run of `rows` set told, by its first row and its last, and taken.
fn take_rows(rows: &mut BitVec, told: &mut dyn FnMut(u32, u32)) {
    let mut from = 0;
    while let Some(first) = rows.next_one(from) {
        let end = rows.next_zero(first).unwrap_or(rows.len());
        told(crate::len32(first), crate::len32(end - 1));
        from = end;
    }
    rows.fill(false);
}

fn line(os: &mut Os<'_>, handle: u32, row: u32, out: &mut Vec<u32>) -> Result<(), Fail> {
    out.clear();
    let shown = crate::window::with_window(os, handle, |window| {
        let picture = match &window.backdrop {
            Some(backdrop) => Some(backdrop.picture()?),
            None => None,
        };
        Some((window.surface?, picture))
    })?;
    let Some((surface, picture)) = shown else {
        return Ok(());
    };
    let (from, y, width) = picture.map_or((0, row, surface.width), |picture| {
        (picture.x, picture.y + row, picture.width)
    });
    let within = y < surface.height;
    if !within && picture.is_none() {
        return Ok(());
    }
    out.try_reserve_exact(width as usize)
        .map_err(|_| os.no_memory())?;
    out.resize(width as usize, 0);
    if within {
        let held = surface.width.saturating_sub(from).min(width);
        os.read_words(surface.pixel(from, y), &mut out[..held as usize])?;
    }
    if picture.is_none() {
        for pixel in out.iter_mut() {
            *pixel = crate::surface::rgb(*pixel);
        }
        return Ok(());
    }
    crate::window::with_window(os, handle, |window| {
        if let Some(backdrop) = &window.backdrop {
            backdrop.shade(y, from, out);
        }
    })
}

/// What the user asks of a window put to its task, behind what was sent
/// before; nothing for a window gone since. An opening there is no room to
/// put is answered as the window stands, since the desktop asks its next only
/// once it is.
fn ask(os: &mut Os<'_>, asked: Asked) -> Result<(), Fail> {
    let (window, reason, words, asks) = match asked {
        Asked::Open {
            window,
            visible,
            scroll,
            behind,
            serial,
        } => {
            let [x0, y0, x1, y1] = visible.map(i32::cast_unsigned);
            let [sx, sy] = scroll.map(i32::cast_unsigned);
            (
                window,
                OPEN_WINDOW_REQUEST,
                [window, x0, y0, x1, y1, sx, sy, behind, 0, 0],
                Some((window, serial)),
            )
        }
        Asked::Close { window } => (
            window,
            CLOSE_WINDOW_REQUEST,
            [window, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            None,
        ),
        // The window as it stands, behind itself to stay where it is, as RISC
        // OS 5.30 tells it.
        Asked::Scroll { window, x, y } => {
            let Ok((visible, (sx, sy))) =
                crate::window::with_window(os, window, |open| (open.visible, open.scroll))
            else {
                return Ok(());
            };
            let [x0, y0, x1, y1] =
                [visible.x0, visible.y0, visible.x1, visible.y1].map(i32::cast_unsigned);
            let [sx, sy, x, y] = [sx, sy, x, y].map(i32::cast_unsigned);
            (
                window,
                SCROLL_REQUEST,
                [window, x0, y0, x1, y1, sx, sy, window, x, y],
                None,
            )
        }
    };
    let Some(owner) = crate::with(os, |wimp| {
        let window = wimp.windows.get_mut(window)?;
        if let Some((_, serial)) = asks {
            window.asked = serial;
        }
        Some(window.owner)
    })?
    else {
        return Ok(());
    };
    let length = match reason {
        OPEN_WINDOW_REQUEST => 8,
        SCROLL_REQUEST => words.len(),
        _ => 1,
    };
    let put = put(os, owner, (reason, &words[..length]), asks);
    if !matches!(put, Ok(true)) {
        crate::poll::answered(os, asks)?;
    }
    crate::poll::reschedule(os);
    put.map(|_| ())
}

/// Event `reason` of `words` put to task `owner`, behind what was sent
/// before, answering `asks`: whether there was room.
fn put(
    os: &mut Os<'_>,
    owner: u32,
    (reason, words): (u32, &[u32]),
    asks: Option<(u32, u32)>,
) -> Result<bool, Fail> {
    let mut message = Message::of_words(reason, words).ok_or_else(|| os.no_memory())?;
    message.asks = asks;
    crate::with_tasks(os, |tasks| tasks.post(message, To::Task(owner)))
}

/// Each open window's task asked to open it where it stands, the backmost
/// first, to be put wholly on the screen when it does, as RISC OS 5.30 asks
/// after a change of mode. One the desktop has asked to have opened somewhere
/// is left to that.
pub(crate) fn ask_all_again(os: &mut Os<'_>) -> Result<(), Fail> {
    let mut asking = Vec::new();
    let room = crate::with(os, |wimp| {
        let stack = wimp.windows.stack().len();
        if asking.try_reserve_exact(stack).is_err() {
            return false;
        }
        for at in (0..stack).rev() {
            let handle = wimp.windows.stack()[at];
            let Some(window) = wimp.windows.get_mut(handle) else {
                continue;
            };
            if window.asked == window.answered {
                window.flags |= window_flag::FORCE_ONCE;
                let [x0, y0, x1, y1] = window.visible.words();
                let [sx, sy] = [window.scroll.0, window.scroll.1].map(i32::cast_unsigned);
                asking.push((window.owner, [handle, x0, y0, x1, y1, sx, sy, handle]));
            }
        }
        true
    })?;
    if !room {
        return Err(os.no_memory());
    }
    for (owner, words) in asking {
        // One there is no room to put goes on the screen when next opened.
        let _ = put(os, owner, (OPEN_WINDOW_REQUEST, &words), None)?;
    }
    Ok(())
}

/// How a read of a task's memory meets memory the task may not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reading {
    /// As a Wimp call does: it aborts.
    Aborting,
    /// As the desktop's own look of the guest does, which no call asked for:
    /// it reads nothing.
    Peeking,
}

/// The text a title of `flags` and `data` shows, read where its task's
/// memory is as `reading` says: empty for a title that is not text, none
/// where peeking meets memory its task may not read.
pub(crate) fn title_text(
    os: &mut Os<'_>,
    flags: u32,
    data: [u32; 3],
    reading: Reading,
) -> Result<Option<Vec<u8>>, Fail> {
    if flags & flag::TEXT == 0 {
        return Ok(Some(Vec::new()));
    }
    if flags & flag::INDIRECTED != 0 {
        let [buffer, _, size] = data;
        let most = (size as usize).min(TITLE_MOST);
        let ends = |b: u8| b < b' ';
        return Ok(match reading {
            Reading::Aborting => Some(os.read_until(buffer, most, ends)?.0),
            Reading::Peeking => os.peek_until(buffer, most, ends)?.map(|(text, _)| text),
        });
    }
    let bytes: [u8; 12] = core::array::from_fn(|n| data[n / 4].to_le_bytes()[n % 4]);
    let end = bytes.iter().position(|&b| b < b' ').unwrap_or(bytes.len());
    tairix_util::fallible::copied(&bytes[..end])
        .map(Some)
        .ok_or_else(|| os.no_memory())
}

/// The titles of task `owner`'s windows read again where its memory is, the
/// desktop told of any that changed: after each of its polls, so an
/// indirected title's change shows.
pub(crate) fn refresh_titles(os: &mut Os<'_>, owner: u32) -> Result<(), Fail> {
    // With no room to list them they are read again at a later poll.
    let mut handles = Vec::new();
    if !crate::with(os, |wimp| wimp.windows.owned_by(owner, &mut handles))? {
        return Ok(());
    }
    for handle in handles {
        let title = crate::with(os, |wimp| {
            wimp.windows
                .get(handle)
                .map(|window| (window.title_flags, window.title))
        })?;
        let Some((flags, data)) = title else {
            continue;
        };
        // A title its task's memory cannot give stays as last read rather
        // than failing each of its task's polls.
        let read = match title_text(os, flags, data, Reading::Peeking) {
            Ok(Some(read)) => read,
            Ok(None) | Err(Fail::Error(_)) => continue,
            Err(fail) => return Err(fail),
        };
        crate::with(os, |wimp| {
            let changed = wimp.windows.get_mut(handle).is_some_and(|window| {
                let changed = window.title_text != read;
                if changed {
                    window.title_text = read;
                }
                changed
            });
            if changed {
                wimp.windows.changed();
            }
        })?;
    }
    Ok(())
}
