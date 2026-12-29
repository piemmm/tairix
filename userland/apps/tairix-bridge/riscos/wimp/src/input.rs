//! The pointer (`plans/RISCOS-EMULATOR.md` §9.4), as genuine RISC OS 5.30
//! was probed giving it: the window it is over told as it enters and
//! leaves, and each press, release, double click and drag reported as the
//! button type of what it is over — its icon, or else its work area — asks.
//! Menu is reported over everything. Double clicks and drags are measured by
//! the Wimp's CMOS settings, and a press held still past the drag delay is a
//! drag.
//!
//! What the user does waits while a task runs, in the order it came, for a
//! program that reads the mouse and keyboard itself, and is taken up once
//! every task waits in its poll, as RISC OS's Wimp takes its mouse and
//! keyboard buffers: a change of the buttons only once the click the one
//! before it made has been given, so the program given the click can read
//! what came after it.
//!
//! It is taken up in any context, so what it has the Wimp do to what a task
//! sees — the caret, a writable icon's text in the task's memory, a radio
//! group's selection — is an [`Act`] queued in its turn and done in a
//! task's poll.

use tairix_riscos_kernel::desktop::wimp::handle::BAR_LEFT;
use tairix_riscos_kernel::desktop::wimp::reason::{
    MOUSE_CLICK, POINTER_ENTERING, POINTER_LEAVING, USER_DRAG_BOX,
};
use tairix_riscos_kernel::desktop::{held, Given, Place, Under};
use tairix_riscos_kernel::input::buttons::{ADJUST, ALL, MENU, SELECT};
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::BYTE;
use tairix_riscos_kernel::swi::X;

use crate::caret::Caret;
use crate::configure::Measures;
use crate::drag::Removal;
use crate::icon::{flag, Choosing};
use crate::message::{Message, To};
use crate::queue::Queued;
use crate::rect::Rect;
use crate::window::Windows;
use tairix_riscos_kernel::desktop::menu::MenuPath;

/// What the button types that tell them apart make a single click and a
/// drag of a button: the button times these; a double click is the button.
const SINGLE: u32 = 256;
const DRAG: u32 = 16;
/// The icon number a click on a window's work area gives.
pub(crate) const WORK_AREA: u32 = u32::MAX;
/// `OS_Byte`'s reasons reading the keyboard's auto-repeat.
const REPEAT_DELAY: u32 = 196;
const REPEAT_RATE: u32 = 197;

/// The button types of icons and work areas.
pub(crate) mod kind {
    pub(crate) const NEVER: u32 = 0;
    pub(crate) const ALWAYS: u32 = 1;
    pub(crate) const REPEAT: u32 = 2;
    pub(crate) const RELEASE: u32 = 4;
    pub(crate) const DOUBLE: u32 = 5;
    pub(crate) const CLICK_DRAG: u32 = 6;
    pub(crate) const RELEASE_DRAG: u32 = 7;
    pub(crate) const DOUBLE_DRAG: u32 = 8;
    pub(crate) const MENU_ICON: u32 = 9;
    pub(crate) const DOUBLE_CLICK_DRAG: u32 = 10;
    pub(crate) const RADIO: u32 = 11;
    /// Reported as double/drag, as RISC OS 5 reports it.
    pub(crate) const RESERVED: u32 = 12;
    pub(crate) const WRITABLE_DRAG: u32 = 14;
    pub(crate) const WRITABLE: u32 = 15;
    /// A work area's 14, which no icon has: as [`CLICK_DRAG`], a press taking
    /// the input focus.
    pub(crate) const FOCUS_CLICK_DRAG: u32 = 16;

    /// What a work area of button type `kind` has: the two that write in an
    /// icon mean something else of one, as RISC OS 5.30 was probed.
    pub(crate) const fn of_work_area(kind: u32) -> u32 {
        match kind {
            WRITABLE_DRAG => FOCUS_CLICK_DRAG,
            WRITABLE => DOUBLE_CLICK_DRAG,
            kind => kind,
        }
    }
}

/// What the desktop's input has the Wimp do in a task's poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    /// A Select press `x` across the work area of writable icon `icon` of
    /// `window`: the caret put nearest it.
    Place { window: u32, icon: u32, x: i32 },
    /// A drag or an Adjust click to `x` there: the text selected from the
    /// caret to it.
    Extend { window: u32, icon: u32, x: i32 },
    /// A double click at `x` there: the word selected.
    Word { window: u32, icon: u32, x: i32 },
    /// Icon `icon` of `window` chosen by a click on a radio icon or the
    /// pointer over a menu icon.
    Choose {
        window: u32,
        icon: u32,
        choosing: Choosing,
    },
    /// The keyboard now with `window`.
    Focus { window: u32 },
    /// A press at `at` of the work area of `window`, which takes the input
    /// focus there.
    Take { window: u32, at: (i32, i32) },
    /// A key typed, done for the window the keys go to as its turn comes,
    /// since what is ahead of it may move the caret.
    Key { code: u32 },
    /// The pointer come over icon `over` of a window, or its work area:
    /// shaped as that asks, unless it has moved on since.
    Shape { over: Option<(u32, u32)> },
    /// Row `path` of task `owner`'s menu opening `serial` chosen, with
    /// Adjust where `adjust`.
    MenuChosen {
        owner: u32,
        serial: u32,
        path: MenuPath,
        adjust: bool,
    },
    /// Row `path` of task `owner`'s menu opening `serial` reached.
    MenuReached {
        owner: u32,
        serial: u32,
        path: MenuPath,
    },
    /// The child of row `path` of task `owner`'s menu opening `serial` left.
    MenuLeft {
        owner: u32,
        serial: u32,
        path: MenuPath,
    },
    /// Task `owner`'s menu opening `serial` closed by the user.
    MenuDismissed { owner: u32, serial: u32 },
    /// The box task `task` draws of its drag drawn where the pointer has it.
    DragDrawn { task: u32 },
    /// The box of a drag that has ended removed.
    DragRemoved(Removal),
}

/// The task `act` is done for: its window's, and for a key that of the
/// window the keys go to now.
pub(crate) fn task_for(windows: &Windows, caret: Option<Caret>, act: &Act) -> Option<u32> {
    let window = match *act {
        Act::MenuChosen { owner, .. }
        | Act::MenuReached { owner, .. }
        | Act::MenuLeft { owner, .. }
        | Act::MenuDismissed { owner, .. } => return Some(owner),
        Act::DragDrawn { task } | Act::DragRemoved(Removal { task, .. }) => return Some(task),
        Act::Place { window, .. }
        | Act::Extend { window, .. }
        | Act::Word { window, .. }
        | Act::Choose { window, .. }
        | Act::Focus { window }
        | Act::Take { window, .. } => window,
        Act::Key { .. } => crate::caret::keys_window(windows, caret)?,
        Act::Shape { over } => over?.0,
    };
    windows.get(window).map(|window| window.owner)
}

/// `act` done in task `handle`'s poll: given back where it is now another
/// task's to do.
pub(crate) fn act(os: &mut Os<'_>, handle: u32, act: Act) -> Result<Option<Act>, Fail> {
    let task = crate::with(os, |wimp| task_for(&wimp.windows, wimp.caret, &act))?;
    if task.is_some_and(|task| task != handle) {
        return Ok(Some(act));
    }
    match act {
        Act::Place { window, icon, x } => crate::caret::place_nearest(os, window, icon, x)?,
        Act::Extend { window, icon, x } => crate::caret::extend_to(os, window, icon, x)?,
        Act::Word { window, icon, x } => crate::caret::select_word(os, window, icon, x)?,
        Act::Choose {
            window,
            icon,
            choosing,
        } => crate::icon::choose(os, window, icon, choosing)?,
        Act::Focus { window } => crate::caret::focused(os, window)?,
        Act::Take { window, at } => crate::caret::taken(os, window, at)?,
        Act::Key { code } => crate::caret::typed(os, code)?,
        Act::Shape { over } => crate::pointer::follow(os, over)?,
        Act::MenuChosen {
            owner,
            serial,
            path,
            adjust,
        } => crate::menu::chosen(os, owner, (serial, path), adjust)?,
        Act::MenuReached {
            owner,
            serial,
            path,
        } => crate::menu::reached(os, owner, (serial, path))?,
        Act::MenuLeft { serial, path, .. } => crate::menu::left(os, serial, &path)?,
        Act::MenuDismissed { serial, .. } => crate::menu::dismissed(os, serial)?,
        Act::DragDrawn { task } => crate::drag::draw(os, task)?,
        Act::DragRemoved(removal) => crate::drag::remove(os, removal)?,
    }
    Ok(None)
}

/// `act` queued behind everything before it; lost where the queue has no
/// room, as RISC OS loses what its buffers cannot hold.
pub(crate) fn queue(os: &mut Os<'_>, act: Act) -> Result<(), Fail> {
    queued(os, act).map(drop)
}

/// [`queue`]: whether `act` was. What is done where the pointer then is — the
/// text selected to it, its shaping, a drag's box drawn — takes the place of
/// the same still waiting, only the last of which could act.
fn queued(os: &mut Os<'_>, act: Act) -> Result<bool, Fail> {
    crate::with_tasks(os, |tasks| {
        if let Some(Queued::Act(last)) = tasks.queue.back_mut() {
            let replaces = match (act, *last) {
                (
                    Act::Extend { window, icon, .. },
                    Act::Extend {
                        window: w, icon: i, ..
                    },
                ) => (w, i) == (window, icon),
                (Act::Shape { .. }, Act::Shape { .. }) => true,
                (Act::DragDrawn { task }, Act::DragDrawn { task: t }) => t == task,
                _ => false,
            };
            if replaces {
                *last = act;
                return true;
            }
        }
        let room = tasks.queue.has_room(1);
        if room {
            tasks.queue.push_back(Queued::Act(act));
        }
        room
    })
}

/// Where the pointer is, what it holds, and the press in progress.
#[derive(Clone, Copy, Default)]
pub(crate) struct Pointer {
    /// The window it is over, or the icon-bar icon, and where, on the virtual
    /// screen.
    over: Option<u32>,
    bar: Option<u32>,
    at: (i32, i32),
    buttons: u32,
    press: Option<Press>,
    /// The last click, which a press may make a double click of.
    last: Option<Click>,
    /// The menu icon it is over, which is selected while it is: its window
    /// and its number.
    lit: Option<(u32, u32)>,
    /// What it is over, a window and its icon, as last told to the shaping:
    /// none for none of the session's.
    under: Option<(u32, u32)>,
    /// Its shape is one an icon's validation set.
    shaped: bool,
    /// The last `Menu` click reported: its task, window and icon.
    menu_click: Option<(u32, u32, u32)>,
    /// The button a menu row was chosen with, which `Wimp_GetPointerInfo`
    /// reads as held until the pointer next moves.
    chose: Option<u32>,
}

/// Where the pointer is for one event: the window it is over, its place on
/// the virtual screen, and what of the window is under it there.
#[derive(Clone, Copy)]
struct Spot {
    window: u32,
    at: (i32, i32),
    hit: Option<(u32, u32)>,
}

impl Spot {
    /// Whether it is over icon `icon` of window `window`.
    fn is(&self, window: u32, icon: u32) -> bool {
        self.window == window && self.hit.is_some_and(|(over, _)| over == icon)
    }
}

/// A button held since it went down.
#[derive(Clone, Copy)]
struct Press {
    window: u32,
    icon: u32,
    button: u32,
    kind: u32,
    at: (i32, i32),
    when: u64,
    /// The pointer has stayed over what it went down on.
    stayed: bool,
    dragged: bool,
    /// When an auto-repeat icon is next reported.
    repeat_due: Option<u64>,
}

#[derive(Clone, Copy)]
struct Click {
    window: u32,
    icon: u32,
    button: u32,
    at: (i32, i32),
    when: u64,
}

/// Whether a press on what has button type `kind` may become a drag.
const fn drags(kind: u32) -> bool {
    matches!(
        kind,
        kind::CLICK_DRAG
            | kind::RELEASE_DRAG
            | kind::DOUBLE_DRAG
            | kind::DOUBLE_CLICK_DRAG
            | kind::RADIO
            | kind::RESERVED
            | kind::WRITABLE_DRAG
            | kind::WRITABLE
            | kind::FOCUS_CLICK_DRAG
    )
}

const fn apart(a: (i32, i32), b: (i32, i32)) -> u32 {
    let (dx, dy) = (a.0.abs_diff(b.0), a.1.abs_diff(b.1));
    if dx > dy {
        dx
    } else {
        dy
    }
}

/// The desktop's input: kept for whoever takes it first, the program
/// running or the Wimp, which takes it up at once where no task runs.
pub(crate) fn input(os: &mut Os<'_>, event: InputEvent) -> Result<(), Fail> {
    match event {
        InputEvent::Over {
            window,
            x,
            y,
            buttons,
        } => {
            if let Some(at) = place_in(os, window, (x, y))? {
                move_to(os, Under::Window(window), at, buttons)?;
            }
        }
        InputEvent::Dragged {
            x,
            y,
            over,
            buttons,
        } => {
            if let Some(at) = crate::drag::measured(os, (x, y))? {
                move_to(os, over, at, buttons)?;
            }
        }
        InputEvent::Left { window } => os.desktop_pointer_left(window),
        InputEvent::Transition { key, down } => os.move_desktop_key(key, down),
        InputEvent::Typed { code } => os.type_at_desktop(code),
        InputEvent::Focus { .. } | InputEvent::BarClick { .. } => os.keep_for_desktop(event),
        InputEvent::Key(_) | InputEvent::Pointer { .. } | InputEvent::Motion { .. } => {}
    }
    crate::poll::reschedule(os);
    Ok(())
}

/// The desktop's pointer at `at` over `under`, `buttons` held, or where a drag
/// in progress has it stay.
fn move_to(os: &mut Os<'_>, under: Under, at: (i32, i32), buttons: u32) -> Result<(), Fail> {
    let place = crate::drag::confined(
        os,
        Place {
            under,
            at,
            buttons: buttons & ALL,
        },
    )?;
    os.move_desktop_pointer(place);
    Ok(())
}

/// Where on the virtual screen `(x, y)` lies, in pixels from the top left of
/// what the desktop shows of top-level window `top`.
fn place_in(os: &mut Os<'_>, top: u32, (x, y): (i32, i32)) -> Result<Option<(i32, i32)>, Fail> {
    let eig = os.desktop_screen().eig;
    crate::with(os, |wimp| {
        let corner = wimp.windows.get(top)?.shown_corner(eig);
        Some(pixel_at(corner, (x, y), eig))
    })
}

/// Where pixel `(x, y)` from `corner`, the top left of a visible area, lies on
/// the virtual screen, a pixel `1 << eig` OS units each way: its bottom left,
/// as RISC OS 5.30's Wimp has the pointer in whole pixels.
pub(crate) fn pixel_at(corner: (i32, i32), (x, y): (i32, i32), eig: u32) -> (i32, i32) {
    let unit = 1 << eig;
    let down = y.saturating_add(1).saturating_mul(unit);
    (
        held(corner.0.saturating_add(x.saturating_mul(unit))),
        held(corner.1.saturating_sub(down)),
    )
}

/// What waits of the desktop's input taken up, in the order it came, up to
/// a change of the pointer's buttons that must wait for a click before it to
/// be given, and none of it before a drag's end has been: its task reads the
/// pointer where the drag left it.
pub(crate) fn take_up(os: &mut Os<'_>) -> Result<(), Fail> {
    loop {
        let (clicks_given, drags_told) = crate::with_tasks(os, |tasks| {
            let given = |reason| !tasks.queue.holds(reason);
            (given(MOUSE_CLICK), given(USER_DRAG_BOX))
        })?;
        if !drags_told {
            return Ok(());
        }
        let Some(given) = os.take_desktop_input(clicks_given) else {
            return Ok(());
        };
        match given {
            Given::Pointer { place, when } => pointed(os, place, when)?,
            Given::Typed { code } => queue(os, Act::Key { code })?,
            Given::Other(InputEvent::Focus { window }) => queue(os, Act::Focus { window })?,
            Given::Other(InputEvent::BarClick { icon, button }) => {
                crate::bar::clicked(os, icon, button)?;
            }
            Given::Other(_) => {}
        }
    }
}

/// The pointer gone from the session's windows to the desktop: the task of
/// the one it was over told it left, and the press in progress given up with
/// nothing reported, as the desktop has it that whatever it began completes
/// nothing.
fn left(os: &mut Os<'_>) -> Result<(), Fail> {
    let gone = crate::with(os, |wimp| {
        let pointer = &mut wimp.input;
        pointer.buttons = 0;
        pointer.press = None;
        pointer.bar = None;
        pointer.over.take()
    })?;
    if let Some(window) = gone {
        light(os, None)?;
        shape_under(os, None)?;
        tell(os, window, POINTER_LEAVING, &[window])?;
    }
    Ok(())
}

/// What the pointer is over now `under`, a window and its icon: the
/// pointer's shape followed in the poll of the window's task, where the
/// icon's validation is, or at once for none of the session's.
fn shape_under(os: &mut Os<'_>, under: Option<(u32, u32)>) -> Result<(), Fail> {
    if crate::with(os, |wimp| wimp.input.under)? == under {
        return Ok(());
    }
    // Noted only once its shaping is queued, so a shaping lost is asked
    // again as the pointer next moves.
    if under.is_some() && !queued(os, Act::Shape { over: under })? {
        return Ok(());
    }
    crate::with(os, |wimp| wimp.input.under = under)?;
    match under {
        Some(_) => Ok(()),
        None => crate::pointer::follow(os, None),
    }
}

/// Window `handle` gone: what the pointer held of it let go, and the arrow
/// given back where an icon of it shaped the pointer.
pub(crate) fn window_gone(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    crate::drag::window_gone(os, handle)?;
    os.desktop_pointer_left(handle);
    if crate::with(os, |wimp| wimp.input.forget(handle))? {
        crate::pointer::follow(os, None)?;
    }
    Ok(())
}

/// The menu icon the pointer is over now `under`, none for none: the one it
/// left deselected and the one it came to selected, in the order the
/// pointer went.
fn light(os: &mut Os<'_>, under: Option<(u32, u32)>) -> Result<(), Fail> {
    let was = crate::with(os, |wimp| core::mem::replace(&mut wimp.input.lit, under))?;
    if was == under {
        return Ok(());
    }
    if let Some((window, icon)) = was {
        queue(
            os,
            Act::Choose {
                window,
                icon,
                choosing: Choosing::Lit(false),
            },
        )?;
    }
    if let Some((window, icon)) = under {
        queue(
            os,
            Act::Choose {
                window,
                icon,
                choosing: Choosing::Lit(true),
            },
        )?;
    }
    Ok(())
}

/// What is under `at` in window `window`: its icon or the work area, and
/// its button type; a shaded icon takes no click but Menu.
fn hit(os: &mut Os<'_>, window: u32, at: (i32, i32)) -> Result<Option<(u32, u32)>, Fail> {
    crate::with(os, |wimp| {
        let window = wimp.windows.get(window)?;
        let (dx, dy) = window.work_to_screen();
        let (x, y) = (at.0.saturating_sub(dx), at.1.saturating_sub(dy));
        let found = window.icons.iter().enumerate().rev().find_map(|(n, icon)| {
            let icon = Some(icon).filter(|icon| !icon.deleted())?;
            let Rect { x0, y0, x1, y1 } = icon.bbox;
            (x >= x0 && x < x1 && y >= y0 && y < y1).then_some((n, icon.flags))
        });
        Some(match found {
            Some((n, flags)) if flags & flag::SHADED != 0 => (crate::len32(n), kind::NEVER),
            Some((n, flags)) => (
                crate::len32(n),
                (flags & flag::BUTTON) >> flag::BUTTON_SHIFT,
            ),
            None => (
                WORK_AREA,
                kind::of_work_area((window.work_flags & flag::BUTTON) >> flag::BUTTON_SHIFT),
            ),
        })
    })
}

/// Where in window `window`'s work area `at` on the screen lies.
fn in_work_area(
    os: &mut Os<'_>,
    window: u32,
    (x, y): (i32, i32),
) -> Result<Option<(i32, i32)>, Fail> {
    crate::with(os, |wimp| {
        let (dx, dy) = wimp.windows.get(window)?.work_to_screen();
        Some((x.saturating_sub(dx), y.saturating_sub(dy)))
    })
}

/// The pointer at `place` when the clock read `when`: over the window of the
/// tree it is over that shows there.
fn pointed(os: &mut Os<'_>, place: Place, when: u64) -> Result<(), Fail> {
    let place = crate::drag::confined(os, place)?;
    let Place { at, buttons, .. } = place;
    let furniture = os.desktop_screen().furniture;
    let over = crate::with(os, |wimp| {
        let Under::Window(top) = place.under else {
            return None;
        };
        wimp.windows.get(top)?;
        Some(crate::nest::window_at(&wimp.windows, top, at, furniture))
    })?;
    if crate::with(os, |wimp| crate::drag::holds_pointer(wimp))? {
        return dragged(os, over, place);
    }
    let Some(window) = over else {
        return left(os);
    };
    let was = crate::with(os, |wimp| {
        let pointer = &mut wimp.input;
        let was = (pointer.over, pointer.buttons);
        pointer.over = Some(window);
        pointer.bar = None;
        pointer.at = at;
        pointer.buttons = buttons;
        pointer.chose = None;
        was
    })?;
    if was.0 != Some(window) {
        if let Some(left) = was.0 {
            tell(os, left, POINTER_LEAVING, &[left])?;
        }
        tell(os, window, POINTER_ENTERING, &[window])?;
    }
    let spot = Spot {
        window,
        at,
        hit: hit(os, window, at)?,
    };
    let lit = spot
        .hit
        .and_then(|(icon, kind)| (kind == kind::MENU_ICON).then_some((window, icon)));
    light(os, lit)?;
    crate::drag::follow(os)?;
    shape_under(os, spot.hit.map(|(icon, _)| (window, icon)))?;
    let settings = crate::configure::measures(os)?;
    moved(os, spot, &settings)?;
    for button in [SELECT, MENU, ADJUST] {
        if buttons & button != 0 && was.1 & button == 0 {
            pressed(os, spot, button, when, &settings)?;
        } else if buttons & button == 0 && was.1 & button != 0 {
            released(os, spot, button)?;
        }
    }
    Ok(())
}

/// The pointer at `place`, over window `over`, in a drag: no window is told of
/// it, and the last button let go ends the drag before what its press reports
/// of being let go.
fn dragged(os: &mut Os<'_>, over: Option<u32>, place: Place) -> Result<(), Fail> {
    let Place { at, buttons, under } = place;
    let was = crate::with(os, |wimp| {
        let pointer = &mut wimp.input;
        pointer.over = over;
        pointer.bar = match under {
            Under::BarIcon(icon) => Some(icon),
            Under::Nothing | Under::Window(_) => None,
        };
        pointer.at = at;
        pointer.chose = None;
        core::mem::replace(&mut pointer.buttons, buttons)
    })?;
    let spot = match over {
        Some(window) => Some(Spot {
            window,
            at,
            hit: hit(os, window, at)?,
        }),
        None => None,
    };
    if let Some(spot) = spot {
        let settings = crate::configure::measures(os)?;
        moved(os, spot, &settings)?;
    } else {
        crate::with(os, |wimp| {
            if let Some(press) = &mut wimp.input.press {
                press.stayed = false;
            }
        })?;
    }
    if buttons != 0 {
        crate::drag::seen(os)?;
    }
    crate::drag::follow(os)?;
    if buttons == 0 {
        crate::drag::let_go(os)?;
    }
    for button in [SELECT, ADJUST] {
        if was & !buttons & button != 0 {
            match spot {
                Some(spot) => released(os, spot, button)?,
                None => crate::with(os, |wimp| {
                    wimp.input.press.take_if(|press| press.button == button);
                })?,
            }
        }
    }
    Ok(())
}

/// The press in progress, the pointer now at `spot`: no longer over what it
/// went down on where it left it, and a drag where it moved far enough.
fn moved(os: &mut Os<'_>, spot: Spot, settings: &Measures) -> Result<(), Fail> {
    let Some(press) = crate::with(os, |wimp| wimp.input.press)? else {
        return Ok(());
    };
    let at = spot.at;
    let still = spot.is(press.window, press.icon);
    let drag = !press.dragged && drags(press.kind) && apart(press.at, at) > settings.drag_move;
    if press.button == SELECT
        && matches!(press.kind, kind::WRITABLE | kind::WRITABLE_DRAG)
        && at != press.at
    {
        if let Some((x, _)) = in_work_area(os, press.window, at)? {
            queue(
                os,
                Act::Extend {
                    window: press.window,
                    icon: press.icon,
                    x,
                },
            )?;
        }
    }
    crate::with(os, |wimp| {
        if let Some(held) = &mut wimp.input.press {
            held.stayed &= still;
            held.dragged |= drag;
        }
    })?;
    if drag {
        report(os, &press, press.at, press.button * DRAG)?;
    }
    Ok(())
}

/// `button` gone down at `spot`.
fn pressed(
    os: &mut Os<'_>,
    spot: Spot,
    button: u32,
    now: u64,
    settings: &Measures,
) -> Result<(), Fail> {
    let Spot { window, at, hit } = spot;
    let Some((icon, kind)) = hit else {
        return Ok(());
    };
    let mut press = Press {
        window,
        icon,
        button,
        kind,
        at,
        when: now,
        stayed: true,
        dragged: false,
        repeat_due: None,
    };
    if button == MENU {
        return report(os, &press, at, MENU);
    }
    let last = crate::with(os, |wimp| wimp.input.last)?;
    let double = last.is_some_and(|click| {
        (click.window, click.icon, click.button) == (window, icon, button)
            && now.saturating_sub(click.when) <= u64::from(settings.double_delay)
            && apart(click.at, at) <= settings.double_move
    });
    match kind {
        kind::RADIO => queue(
            os,
            Act::Choose {
                window,
                icon,
                choosing: choosing_by(button),
            },
        )?,
        kind::WRITABLE_DRAG | kind::WRITABLE => {
            if let Some((x, _)) = in_work_area(os, window, at)? {
                queue(
                    os,
                    match (button, double) {
                        (SELECT, true) => Act::Word { window, icon, x },
                        (SELECT, false) => Act::Place { window, icon, x },
                        _ => Act::Extend { window, icon, x },
                    },
                )?;
            }
        }
        kind::FOCUS_CLICK_DRAG => {
            if let Some(at) = in_work_area(os, window, at)? {
                queue(os, Act::Take { window, at })?;
            }
        }
        kind::REPEAT => {
            press.repeat_due = Some(now + u64::from(byte_var(os, REPEAT_DELAY)?.max(1)));
        }
        _ => {}
    }
    if let Some(buttons) = press_reports(kind, button, double) {
        report(os, &press, at, buttons)?;
    }
    crate::with(os, |wimp| {
        wimp.input.press = Some(press);
        wimp.input.last = (!double).then_some(Click {
            window,
            icon,
            button,
            at,
            when: now,
        });
    })
}

/// `button` gone up at `spot`: a release reported there where the press
/// stayed over what it went down on.
fn released(os: &mut Os<'_>, spot: Spot, button: u32) -> Result<(), Fail> {
    let press = crate::with(os, |wimp| {
        wimp.input.press.take_if(|press| press.button == button)
    })?;
    let Some(press) = press else {
        return Ok(());
    };
    let over_it = spot.is(press.window, press.icon);
    if reports_release(press.kind) && press.stayed && over_it {
        report(os, &press, spot.at, button)?;
    }
    Ok(())
}

/// How a press of `button` chooses a radio icon.
pub(crate) const fn choosing_by(button: u32) -> Choosing {
    if button == ADJUST {
        Choosing::Adjust
    } else {
        Choosing::Select
    }
}

/// What a press of `button`, Select or Adjust, on what has button type
/// `kind` reports as it goes down, a double click where `double`.
const fn press_reports(kind: u32, button: u32, double: bool) -> Option<u32> {
    match kind {
        kind::NEVER | kind::RELEASE | kind::RELEASE_DRAG | kind::WRITABLE => None,
        kind::DOUBLE | kind::DOUBLE_DRAG | kind::RESERVED => {
            if double {
                Some(button)
            } else {
                None
            }
        }
        kind::DOUBLE_CLICK_DRAG => Some(if double { button } else { button * SINGLE }),
        _ => Some(button),
    }
}

/// Whether a press on what has button type `kind` reports as it is let go.
const fn reports_release(kind: u32) -> bool {
    matches!(kind, kind::RELEASE | kind::RELEASE_DRAG)
}

/// What a click of `button`, Select or Adjust, pressed and let go with the
/// pointer still on what has button type `kind`, reports.
pub(crate) const fn click_reports(kind: u32, button: u32) -> Option<u32> {
    match press_reports(kind, button, false) {
        Some(buttons) => Some(buttons),
        None if reports_release(kind) => Some(button),
        None => None,
    }
}

/// `OS_Byte` variable `reason`'s value.
fn byte_var(os: &mut Os<'_>, reason: u32) -> Result<u32, Fail> {
    let mut regs = Regs::default();
    regs.r[..3].copy_from_slice(&[reason, 0, 0xFF]);
    os.perform(X | BYTE, &mut regs)?;
    Ok(regs.r[1] & 0xFF)
}

/// What is due of the press in progress: a press held still past the drag
/// delay made a drag, and an auto-repeat icon reported again, where the
/// pointer now is, while it is over it. When it next falls due, if it does.
pub(crate) fn tick(os: &mut Os<'_>) -> Result<Option<u64>, Fail> {
    let (press, pointer_at) = crate::with(os, |wimp| (wimp.input.press, wimp.input.at))?;
    let Some(press) = press else {
        return Ok(None);
    };
    // It is held no longer than to a change of the buttons that waits.
    let now = os.now();
    let now = os.desktop_press_due().map_or(now, |change| change.min(now));
    let mut due = None;
    if drags(press.kind) && !press.dragged {
        let settings = crate::configure::measures(os)?;
        let at = press.when + u64::from(settings.drag_delay);
        if now >= at {
            crate::with(os, |wimp| {
                if let Some(held) = &mut wimp.input.press {
                    held.dragged = true;
                }
            })?;
            report(os, &press, press.at, press.button * DRAG)?;
        } else {
            due = Some(at);
        }
    }
    if let Some(at) = press.repeat_due {
        if now >= at {
            let next = now + u64::from(byte_var(os, REPEAT_RATE)?.max(1));
            crate::with(os, |wimp| {
                if let Some(held) = &mut wimp.input.press {
                    held.repeat_due = Some(next);
                }
            })?;
            if press.stayed {
                report(os, &press, pointer_at, press.button)?;
            }
            due = Some(due.map_or(next, |due: u64| due.min(next)));
        } else {
            due = Some(due.map_or(at, |due: u64| due.min(at)));
        }
    }
    Ok(due)
}

/// The window and icon the pointer rests over, when that icon is one that
/// is always reported: what its task is given in place of a null event.
pub(crate) fn always(os: &mut Os<'_>) -> Result<Option<(u32, [u32; 5])>, Fail> {
    let pointer = crate::with(os, |wimp| wimp.input)?;
    let Some(window) = pointer.over else {
        return Ok(None);
    };
    let Some((icon, kind)) = hit(os, window, pointer.at)? else {
        return Ok(None);
    };
    if kind != kind::ALWAYS {
        return Ok(None);
    }
    let [x, y] = [pointer.at.0, pointer.at.1].map(i32::cast_unsigned);
    Ok(Some((window, [x, y, 0, window, icon])))
}

/// `Mouse_Click` of `buttons` at `at` for `press` given its window's task.
fn report(os: &mut Os<'_>, press: &Press, at: (i32, i32), buttons: u32) -> Result<(), Fail> {
    crate::with(os, |wimp| {
        let owner = wimp.windows.get(press.window).map(|window| window.owner);
        wimp.input.menu_click = owner
            .filter(|_| buttons == MENU)
            .map(|owner| (owner, press.window, press.icon));
    })?;
    let [x, y] = [at.0, at.1].map(i32::cast_unsigned);
    tell(
        os,
        press.window,
        MOUSE_CLICK,
        &[x, y, buttons, press.window, press.icon],
    )
}

/// Event `reason` with `words` given the task of window `window`, behind
/// what was sent before; lost where the queue has no room, as RISC OS loses
/// what its buffers cannot hold.
pub(crate) fn tell(os: &mut Os<'_>, window: u32, reason: u32, words: &[u32]) -> Result<(), Fail> {
    let Some(owner) = crate::with(os, |wimp| {
        wimp.windows.get(window).map(|window| window.owner)
    })?
    else {
        return Ok(());
    };
    tell_task(os, owner, reason, words)
}

/// Event `reason` with `words` given task `owner`, behind what was sent
/// before; lost where the queue has no room.
pub(crate) fn tell_task(
    os: &mut Os<'_>,
    owner: u32,
    reason: u32,
    words: &[u32],
) -> Result<(), Fail> {
    let message = Message::of_words(reason, words).ok_or_else(|| os.no_memory())?;
    crate::with_tasks(os, |tasks| tasks.post(message, To::Task(owner)))?;
    Ok(())
}

/// `Wimp_DragBox` 13: the press in progress selects text of the writable icon
/// the caret is in, as one that went down on it does. Nothing where the caret
/// is in none or no press is held.
pub(crate) fn select_text(os: &mut Os<'_>) -> Result<(), Fail> {
    let selecting = crate::with(os, |wimp| {
        let caret = wimp.caret.filter(|caret| caret.icon != u32::MAX)?;
        let at = wimp.input.at;
        let press = wimp.input.press.as_mut()?;
        (press.window, press.icon) = (caret.window, caret.icon);
        (press.kind, press.dragged) = (kind::WRITABLE, true);
        Some((caret.window, caret.icon, at, press.button))
    })?;
    let Some((window, icon, at, button)) = selecting else {
        return Ok(());
    };
    let Some((x, _)) = in_work_area(os, window, at)? else {
        return Ok(());
    };
    queue(
        os,
        if button == SELECT {
            Act::Place { window, icon, x }
        } else {
            Act::Extend { window, icon, x }
        },
    )
}

/// `Wimp_GetPointerInfo`: R1's block the pointer's place, its buttons, and
/// the window and icon it is over: -1 for the window over none of the
/// session's, and for the icon over a work area.
pub(crate) fn get_pointer_info(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let pointer = crate::with(os, |wimp| wimp.input)?;
    let (window, icon) = match (pointer.over, pointer.bar) {
        (Some(window), _) => (
            window,
            hit(os, window, pointer.at)?.map_or(WORK_AREA, |(icon, _)| icon),
        ),
        (None, Some(icon)) => (BAR_LEFT, icon),
        (None, None) => (u32::MAX, u32::MAX),
    };
    let [x, y] = [pointer.at.0, pointer.at.1].map(i32::cast_unsigned);
    let buttons = pointer.chose.unwrap_or(pointer.buttons);
    os.write_words(regs.r[1], &[x, y, buttons, window, icon])
}

impl Pointer {
    /// A `Menu` click on icon `icon` of window `window` reported to task
    /// `owner`.
    pub(crate) const fn menu_clicked(&mut self, owner: u32, window: u32, icon: u32) {
        self.menu_click = Some((owner, window, icon));
    }

    /// The window and icon of the `Menu` click task `owner` answers with a
    /// menu it makes: the last click reported, where it was a `Menu` click of
    /// its, taken by the menu.
    pub(crate) fn take_menu_click(&mut self, owner: u32) -> Option<(u32, u32)> {
        self.menu_click
            .take_if(|&mut (task, _, _)| task == owner)
            .map(|(_, window, icon)| (window, icon))
    }

    /// A click other than a `Menu` one, or a key, reported: what a menu made
    /// after it answers is not a `Menu` click.
    pub(crate) const fn not_menu_click(&mut self) {
        self.menu_click = None;
    }

    /// A menu row chosen with `button`, which its task reads as held as it
    /// is told, until the pointer next moves.
    pub(crate) const fn chosen_with(&mut self, button: u32) {
        self.chose = Some(button);
    }

    /// Where it is on the virtual screen.
    pub(crate) const fn at(&self) -> (i32, i32) {
        self.at
    }

    /// The window it is over.
    pub(crate) const fn over(&self) -> Option<u32> {
        self.over
    }

    /// The buttons held.
    pub(crate) const fn buttons(&self) -> u32 {
        self.buttons
    }

    /// The press in progress a drag's from now on, which nothing else makes
    /// one: the window it is held in, none where no button is.
    pub(crate) fn hold_for_drag(&mut self) -> Option<u32> {
        if let Some(press) = &mut self.press {
            (press.dragged, press.repeat_due) = (true, None);
            return Some(press.window);
        }
        self.over.filter(|_| self.buttons != 0)
    }

    /// The window the press in progress went down on.
    pub(crate) fn pressed_in(&self) -> Option<u32> {
        self.press.map(|press| press.window)
    }

    /// Whether its shape is now one an icon's validation set, answering
    /// whether it was.
    pub(crate) const fn set_shaped(&mut self, shaped: bool) -> bool {
        core::mem::replace(&mut self.shaped, shaped)
    }

    /// What it is over, a window and its icon, as last told to the shaping.
    pub(crate) const fn under(&self) -> Option<(u32, u32)> {
        self.under
    }

    /// The window the pointer is over gone: whether it was under it.
    fn forget(&mut self, window: u32) -> bool {
        if self.over == Some(window) {
            self.over = None;
        }
        let under = self.under.take_if(|&mut (under, _)| under == window);
        self.lit.take_if(|&mut (lit, _)| lit == window);
        self.press.take_if(|press| press.window == window);
        self.last.take_if(|click| click.window == window);
        under.is_some()
    }
}
