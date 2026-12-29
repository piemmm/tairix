//! Redrawing (`plans/RISCOS-EMULATOR.md` §9.3): what of a window's work area
//! is to be drawn again is asked of its task as `Redraw_Window_Request`, or
//! drawn by the Wimp itself for a window that redraws itself; the loops
//! `Wimp_RedrawWindow` and `Wimp_UpdateWindow` begin and `Wimp_GetRectangle`
//! goes on with draw each rectangle on the virtual screen, as genuine RISC
//! OS 5.30 draws them on its own: what the window's surface shows there put
//! on the screen first, the graphics window set to it, and what was drawn
//! kept in the surface after. What of a window lies off the screen is not
//! drawn until it is placed anew. Each rectangle is drawn as RISC OS 5.30
//! draws it: the rectangle filter told of it, the graphics colours made the
//! work area's own, a redraw's cleared to its background, the post-rectangle
//! filter told; the task given it; then, at its next `Wimp_GetRectangle`, the
//! icons drawn over what it drew and the post-icon filter told. Each
//! rectangle's graphics window counts from the task's origin, as `VDU 24`
//! does, with text at the graphics cursor; a loop's end leaves both windows
//! the whole screen and the origin its corner, as RISC OS 5.30 was probed
//! leaving them.

use tairix_riscos_kernel::desktop::coord;
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::canvas::{self, Exchanged, Screen};
use crate::filter::Stage;
use crate::mode::{TEXT_AT_GRAPHICS, WHOLE_SCREEN};
use crate::rect::{Rect, Region};
use crate::surface::Surface;
use crate::window::{self, flag};

/// What `Wimp_RedrawWindow` and its kin leave in R0 while there is more.
const MORE: u32 = u32::MAX;
/// `Wimp_ForceRedraw`'s window naming the whole screen.
const SCREEN: u32 = u32::MAX;
/// `Wimp_ForceRedraw`'s part of a window's furniture naming its title bar.
const TITLE_BAR: u32 = 3;

/// A loop in progress.
#[derive(Debug)]
pub(crate) struct Loop {
    window: u32,
    /// The window's task, whose handle its filters are given.
    owner: u32,
    /// The rectangles still to draw, in screen units.
    rects: Region,
    /// The one the task was given, whose icons are drawn once it asks for
    /// the next.
    given: Option<Rect>,
    /// Whether each is cleared before the task is given it.
    clears: bool,
    /// The screen each is drawn on, none while output goes elsewhere; and
    /// the window's surface and the visible area it shows, which each is
    /// kept in.
    screen: Option<Screen>,
    surface: Surface,
    visible: Rect,
}

impl Loop {
    /// The window it draws.
    pub(crate) const fn window(&self) -> u32 {
        self.window
    }

    /// The rectangle its task is drawing, the graphics window.
    pub(crate) const fn given(&self) -> Option<Rect> {
        self.given
    }
}

/// `Wimp_RedrawWindow`: R1's block's window's invalid parts drawn, each in
/// turn, the first now: R0 non-zero while there is one, the block its
/// visible area, scroll offsets and the rectangle.
pub(crate) fn redraw_window(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let handle = os.read_word(regs.r[1])?;
    let rects = window::with_window(os, handle, |window| {
        let rects = core::mem::take(&mut window.invalid);
        on_screen(window, rects)
    })?;
    begin(os, regs, handle, rects, true)
}

/// What of `rects`, in work-area units, window `window` shows, in screen
/// units.
fn on_screen(window: &window::Window, mut rects: Region) -> Region {
    rects.clip(window.visible_work());
    let (dx, dy) = window.work_to_screen();
    rects.shift(dx, dy);
    rects
}

/// `Wimp_UpdateWindow`: R1's block's window and work-area box, what of the
/// box shows drawn over, each rectangle in turn, but for what already waits
/// to be drawn again.
pub(crate) fn update_window(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1];
    let mut block = [0; 5];
    os.read_words(at, &mut block)?;
    let [handle, x0, y0, x1, y1] = block;
    let asked = Rect::from_words([x0, y0, x1, y1]);
    let rects = window::with_window(os, handle, |window| {
        let mut rects = Region::new();
        let room =
            rects.add(asked, window.visible_work()) && rects.subtract_region(&window.invalid);
        room.then(|| on_screen(window, rects))
    })?;
    let rects = rects.ok_or_else(|| os.no_memory())?;
    begin(os, regs, handle, rects, false)
}

/// `Wimp_BlockCopy`: the box R1 to R4 of window R0's work area copied so
/// its bottom left lies at R5, R6: what shows of it copied where it lands;
/// what of the box lands where it is not shown, and what of it was still to
/// be drawn, left to be drawn again there.
pub(crate) fn block_copy(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let handle = regs.r[0];
    let [x0, y0, x1, y1, to_x, to_y] = [1, 2, 3, 4, 5, 6].map(|n| coord(regs.r[n]));
    let source = Rect::new(x0, y0, x1, y1);
    let (dx, dy) = (to_x.wrapping_sub(x0), to_y.wrapping_sub(y0));
    let target = source.moved(dx, dy);
    let eig = os.desktop_screen().eig;
    let (surface, shown, origin, visible) = window::with_window(os, handle, |window| {
        (
            window.surface,
            window.visible_work(),
            window.work_to_screen(),
            window.visible,
        )
    })?;
    let landed = source
        .intersection(shown)
        .and_then(|from| from.moved(dx, dy).intersection(shown));
    if let (Some(surface), Some(landed)) = (surface, landed) {
        let to = landed.moved(origin.0, origin.1);
        crate::filter::copy(os, handle, to, to.moved(-dx, -dy), 1 << eig)?;
        let pixel = |x: i32, y: i32| {
            let (x, y) = (
                (x + origin.0 - visible.x0) >> eig,
                (visible.y1 - (y + origin.1)) >> eig,
            );
            (x.max(0).cast_unsigned(), y.max(0).cast_unsigned())
        };
        let from = landed.moved(-dx, -dy);
        let ((from_x, from_top), (to_left, to_top)) =
            (pixel(from.x0, from.y1), pixel(landed.x0, landed.y1));
        let (right, bottom) = pixel(landed.x1, landed.y0);
        let across = right
            .saturating_sub(to_left)
            .min(surface.width.saturating_sub(to_left.max(from_x)));
        let rows = bottom
            .saturating_sub(to_top)
            .min(surface.height.saturating_sub(to_top.max(from_top)));
        let row = |y: u32, x: u32| surface.pixels() + y * surface.stride() + x * 4;
        // Rows moving down are copied from the bottom up, so none is
        // overwritten before it is read.
        let downwards = to_top > from_top;
        for n in 0..rows {
            let n = if downwards { rows - 1 - n } else { n };
            os.copy_bytes(
                row(from_top + n, from_x),
                row(to_top + n, to_left),
                across * 4,
            )?;
        }
        damaged(os, handle, to)?;
        shown_in_tree(os, handle, to, dx, dy)?;
    }
    window::with_window(os, handle, |window| {
        let extent = window.extent;
        let mut redrawn = Region::new();
        let mut room = match landed {
            None => redrawn.add(target, extent),
            Some(landed) => {
                let mut uncovered = alloc::vec::Vec::new();
                target.minus(landed, &mut uncovered)
                    && uncovered.iter().all(|&piece| redrawn.add(piece, extent))
            }
        };
        for &pending in window.invalid.rects() {
            if let Some(moved) = pending.intersection(source).map(|part| part.moved(dx, dy)) {
                room &= redrawn.add(moved, extent);
            }
        }
        if !room {
            redrawn.clear();
            redrawn.add(target, extent);
        }
        for &rect in redrawn.rects() {
            window.invalid.add(rect, extent);
        }
    })
}

/// What window `handle`, nested, now holds at `to` on the screen, copied
/// there from `dx`, `dy` back in its work area, shown in its top-level
/// window where its own content shows; what of it came from where its
/// content did not show left to be drawn again.
fn shown_in_tree(os: &mut Os<'_>, handle: u32, to: Rect, dx: i32, dy: i32) -> Result<(), Fail> {
    let furniture = os.desktop_screen().furniture;
    let found = crate::with(os, |wimp| {
        let windows = &mut wimp.windows;
        let crate::nest::Shows::Within(region) =
            crate::nest::region_of(windows, handle, furniture)?
        else {
            return Some(None);
        };
        let window = windows.get_mut(handle)?;
        let origin = window.work_to_screen();
        let mut from = Region::new();
        let _ = from.add(to.moved(-dx, -dy), to.moved(-dx, -dy));
        if !from.subtract_region(&region) {
            return None;
        }
        from.shift(dx - origin.0, dy - origin.1);
        let extent = window.extent;
        for &unshown in from.rects() {
            window.invalid.add(unshown, extent);
        }
        let mut landed = Region::new();
        let _ = landed.add(to, to);
        landed.intersect_region(&region).then_some(Some(landed))
    })?;
    match found {
        None => Err(os.no_memory()),
        Some(None) => Ok(()),
        Some(Some(landed)) => {
            for &rect in landed.rects() {
                crate::nest::composite_rect(os, handle, rect)?;
            }
            Ok(())
        }
    }
}

/// `Wimp_GetRectangle`: the loop in progress on to its next rectangle, R0
/// nought once it has drawn its last.
pub(crate) fn get_rectangle(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    next(os, regs, regs.r[1])
}

/// A loop over `rects` of window `handle` begun, a previous one ended first;
/// a nested window's kept to where its own content shows.
fn begin(
    os: &mut Os<'_>,
    regs: &mut Regs,
    handle: u32,
    mut rects: Region,
    clears: bool,
) -> Result<(), Fail> {
    end(os)?;
    os.free_screen();
    let furniture = os.desktop_screen().furniture;
    let region = crate::with(os, |wimp| {
        crate::nest::region_of(&wimp.windows, handle, furniture)
    })?;
    match region {
        Some(crate::nest::Shows::Within(region)) if !rects.intersect_region(&region) => {
            return Err(os.no_memory())
        }
        Some(_) => {}
        None => return Err(os.no_memory()),
    }
    let at = regs.r[1];
    let (visible, scroll, surface, owner) = window::with_window(os, handle, |window| {
        (window.visible, window.scroll, window.surface, window.owner)
    })?;
    let [x0, y0, x1, y1] = visible.words();
    os.write_words(
        at + 4,
        &[
            x0,
            y0,
            x1,
            y1,
            scroll.0.cast_unsigned(),
            scroll.1.cast_unsigned(),
        ],
    )?;
    let Some(surface) = surface.filter(|_| !rects.is_empty()) else {
        regs.r[0] = 0;
        return Ok(());
    };
    let screen = Screen::current(os)?;
    let bounds = canvas::bounds(os);
    if rects
        .rects()
        .iter()
        .any(|&rect| rect.intersection(bounds) != Some(rect))
    {
        leave_off_screen(os, handle, &rects, bounds)?;
        rects.clip(bounds);
    }
    crate::with(os, |wimp| {
        wimp.redrawing = Some(Loop {
            window: handle,
            owner,
            rects,
            given: None,
            clears,
            screen,
            surface,
            visible,
        });
    })?;
    next(os, regs, at)
}

/// What of `rects` of window `handle` lies off the screen `bounds`, which is
/// not drawn, left to be drawn once it comes onto it.
fn leave_off_screen(
    os: &mut Os<'_>,
    handle: u32,
    rects: &Region,
    bounds: Rect,
) -> Result<(), Fail> {
    let mut beyond = alloc::vec::Vec::new();
    if !rects
        .rects()
        .iter()
        .all(|rect| rect.minus(bounds, &mut beyond))
    {
        return Err(os.no_memory());
    }
    window::with_window(os, handle, |window| {
        let ((dx, dy), extent) = (window.work_to_screen(), window.extent);
        for piece in beyond {
            window.invalid.add(piece.moved(-dx, -dy), extent);
        }
    })
}

/// The loop in progress on to its next rectangle, the icons of the one the
/// task was given drawn first: R0 non-zero and the rectangle in the block at
/// `at`, or nought and output back where it was.
fn next(os: &mut Os<'_>, regs: &mut Regs, at: u32) -> Result<(), Fail> {
    let step = crate::with(os, |wimp| {
        let running = wimp.redrawing.as_mut()?;
        Some((
            running.window,
            running.owner,
            running.given.take(),
            running.rects.take_first(),
            running.clears,
            (running.screen, running.surface, running.visible),
        ))
    })?;
    let Some((handle, owner, given, rect, clears, (screen, surface, visible))) = step else {
        regs.r[0] = 0;
        return Ok(());
    };
    if let Some(given) = given {
        crate::render::icons(os, handle, given)?;
        crate::filter::rectangle(os, Stage::Icons, handle, owner, given)?;
        if let Some(screen) = screen {
            Exchanged::with(os, screen).keep(os, (surface, visible), given)?;
        }
        damaged(os, handle, given)?;
        crate::nest::composite_rect(os, handle, given)?;
    }
    let Some(rect) = rect else {
        end(os)?;
        regs.r[0] = 0;
        return Ok(());
    };
    if let Some(screen) = screen {
        Exchanged::with(os, screen).show(os, (surface, visible), rect)?;
    }
    crate::filter::rectangle(os, Stage::Begun, handle, owner, rect)?;
    crate::render::graphics_window(os, rect)?;
    os.write_text(TEXT_AT_GRAPHICS)?;
    draw_ground(os, handle, rect, clears)?;
    crate::filter::rectangle(os, Stage::Background, handle, owner, rect)?;
    crate::with(os, |wimp| {
        if let Some(running) = wimp
            .redrawing
            .as_mut()
            .filter(|running| running.window == handle)
        {
            running.given = Some(rect);
        }
    })?;
    os.write_words(at + 28, &rect.words())?;
    regs.r[0] = MORE;
    Ok(())
}

/// The rows of window `handle`'s surface that `rect`, in screen units,
/// covers marked drawn on for the desktop: once what was drawn is kept in
/// them, so a task that draws for longer than its turn shows none of it
/// half done, and all of it at the end.
pub(crate) fn damaged(os: &mut Os<'_>, handle: u32, rect: Rect) -> Result<(), Fail> {
    let eig = os.desktop_screen().eig;
    // Whole pixels, a part of one drawn on being all of it.
    let to = |units: i32| units.max(0) >> eig;
    let past = |units: i32| (units.max(0) + (1 << eig) - 1) >> eig;
    window::with_window(os, handle, |window| {
        let (left, top) = (window.visible.x0, window.visible.y1);
        let (first, end) = (to(top - rect.y1), past(top - rect.y0));
        if let Some(backdrop) = &mut window.backdrop {
            backdrop.touch(Rect::new(
                to(rect.x0 - left),
                first,
                past(rect.x1 - left),
                end,
            ));
        }
        let rows = window.damaged.len();
        let range =
            (first.cast_unsigned() as usize).min(rows)..(end.cast_unsigned() as usize).min(rows);
        window.damaged.set_range(range, true);
    })
}

/// The graphics colours made window `handle`'s work area's own for its task
/// to draw `rect`, the graphics window, with; and, where it is to be
/// `cleared`, its background drawn there: tiled where its colour is the ground
/// and the pools hold `tile_1`. One standing for the desktop has its ground
/// laid plain whether it draws a background or not, the desktop showing
/// wherever that is left.
fn draw_ground(os: &mut Os<'_>, handle: u32, rect: Rect, cleared: bool) -> Result<(), Fail> {
    let (ink, background, origin, plain) = window::with_window(os, handle, |window| {
        let plain = window.backdrop.is_some();
        let background = if plain && cleared {
            Some(window.ground())
        } else {
            window.work_area_colour()
        };
        (
            window.work_area_ink(),
            background,
            window.work_to_screen(),
            plain,
        )
    })?;
    let tiled = cleared
        && !plain
        && background == Some(crate::colour::GROUND)
        && crate::render::tile(os, rect, origin)?;
    crate::colour::set(os, u32::from(ink))?;
    let Some(background) = background else {
        return Ok(());
    };
    crate::colour::set(os, crate::colour::BACKGROUND | u32::from(background))?;
    if cleared && !tiled {
        os.write_text(&[16])?;
    }
    Ok(())
}

/// The loop in progress ended where it draws window `handle`, whose surface
/// is about to go or change, so no output is left drawing into it.
pub(crate) fn end_for(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let drawing = crate::with(os, |wimp| {
        wimp.redrawing
            .as_ref()
            .is_some_and(|running| running.window == handle)
    })?;
    if drawing {
        end(os)?;
    }
    Ok(())
}

/// The loop in progress, if any, ended: what was drawn in the rectangle the
/// task was given kept, and shown in a nested window's top-level window,
/// though its icons were never drawn there, as RISC OS shows it; and the
/// windows and origin as `VDU 26` leaves them, the graphics window the whole
/// screen and the origin its corner, as RISC OS 5.30 was probed leaving them.
pub(crate) fn end(os: &mut Os<'_>) -> Result<(), Fail> {
    let Some(running) = crate::with(os, |wimp| wimp.redrawing.take())? else {
        return Ok(());
    };
    if let Some(given) = running.given {
        if crate::with(os, |wimp| wimp.windows.get(running.window).is_some())? {
            if let Some(screen) = running.screen {
                let shown = (running.surface, running.visible);
                Exchanged::with(os, screen).keep(os, shown, given)?;
            }
            damaged(os, running.window, given)?;
            crate::nest::composite_rect(os, running.window, given)?;
        }
    }
    os.write_text(WHOLE_SCREEN)
}

/// `Wimp_ForceRedraw`: R1 to R4's box of window R0, in work-area units, or
/// of the whole screen, in screen units, for -1, to be drawn again; with R1
/// `TASK` and R2 3, the window's title bar, its title read again. An
/// indirected title is in its task's memory, so another task's call leaves
/// it to its task's next poll, which reads it.
pub(crate) fn force_redraw(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    if regs.r[1] == crate::task::TASK && regs.r[2] == TITLE_BAR {
        let owner = window::with_window(os, regs.r[0], |window| window.owner)?;
        if crate::caller_task(os)? != Some(owner) {
            return Ok(());
        }
        return crate::shown::refresh_titles(os, owner);
    }
    let asked = Rect::from_words([regs.r[1], regs.r[2], regs.r[3], regs.r[4]]);
    if window::names_bar(regs.r[0]) {
        return crate::bar::force(os, asked);
    }
    if regs.r[0] == SCREEN {
        crate::bar::force_screen(os, asked)?;
        return crate::with(os, |wimp| {
            for window in wimp.windows.all_mut().filter(|window| window.is_open()) {
                let (dx, dy) = window.work_to_screen();
                if let Some(over) = asked.intersection(window.visible) {
                    let extent = window.extent;
                    window.invalid.add(over.moved(-dx, -dy), extent);
                }
            }
        });
    }
    window::with_window(os, regs.r[0], |window| {
        let extent = window.extent;
        window.invalid.add(asked, extent);
    })
}

/// Every open window wholly to be drawn again: a change of the palette or
/// the mode.
pub(crate) fn all(os: &mut Os<'_>) -> Result<(), Fail> {
    crate::backdrop::lay_again(os)?;
    crate::with(os, |wimp| {
        wimp.icon_bar.redraw_all();
        for window in wimp.windows.all_mut().filter(|window| window.is_open()) {
            let (shown, extent) = (window.visible_work(), window.extent);
            window.invalid.add(shown, extent);
        }
    })
}

/// Window `handle`, one that redraws itself, drawn where it is invalid by
/// the Wimp alone, in its task's context so its icons' data is there.
pub(crate) fn draw_itself(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let rects = window::with_window(os, handle, |window| {
        let rects = core::mem::take(&mut window.invalid);
        on_screen(window, rects)
    })?;
    drawn_by_wimp(os, handle, rects)
}

/// What of `rect`, in work-area units, window `handle` shows drawn again by
/// the Wimp alone, as a redraw draws it, in its task's context; nothing
/// where its task is in a loop of its own, which this would end, the box then
/// left to its next.
pub(crate) fn draw_box(os: &mut Os<'_>, handle: u32, rect: Rect) -> Result<(), Fail> {
    if crate::with(os, |wimp| wimp.redrawing.is_some())? {
        return window::with_window(os, handle, |window| {
            let extent = window.extent;
            window.invalid.add(rect, extent);
        });
    }
    let rects = window::with_window(os, handle, |window| {
        let mut rects = Region::new();
        rects.add(rect, window.extent);
        on_screen(window, rects)
    })?;
    drawn_by_wimp(os, handle, rects)
}

/// Window `handle`'s `rects`, in screen units, drawn by the Wimp alone.
fn drawn_by_wimp(os: &mut Os<'_>, handle: u32, rects: Region) -> Result<(), Fail> {
    let block = crate::with(os, |wimp| wimp.scratch)?;
    let mut regs = Regs::default();
    regs.r[1] = block;
    os.write_word(block, handle)?;
    begin(os, &mut regs, handle, rects, true)?;
    while regs.r[0] != 0 {
        get_rectangle(os, &mut regs)?;
    }
    Ok(())
}

/// Whether a window of `flags` is one the Wimp draws itself.
pub(crate) const fn draws_itself(flags: u32) -> bool {
    flags & flag::AUTO_REDRAW != 0
}
