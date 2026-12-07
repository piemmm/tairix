//! Nested windows (`plans/RISCOS-EMULATOR.md` §9.3), as the Nested Window
//! Manager specifies them and genuine RISC OS 5.30 was probed giving them: a
//! window opened in another, at a place on the screen, whose edges and
//! scroll offsets follow its parent's as its linkage says, shown only within
//! its parent's visible area and above its parent's icons.
//!
//! Each window keeps a surface of its own. Within a tree, the windows'
//! regions — where each one's own content shows — never overlap, so a
//! window's redraw is clipped to its region and a child's pixels are copied
//! from its surface into the top-level window's, which the desktop shows.
//! A change to a tree leaves to be drawn again what each window now shows
//! that it did not show before at that place in its work area.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::wimp::handle;
use tairix_riscos_kernel::desktop::Furniture;
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::rect::{Rect, Region};
use crate::window::{self, flag, Window, Windows};

/// A tree's window as it shows: its handle, where its own content shows on
/// the screen and where its border and furniture do, the offset that takes
/// its work area there, and whether no part of its outline is hidden.
#[derive(Debug)]
pub(crate) struct Shown {
    pub(crate) handle: u32,
    pub(crate) region: Region,
    pub(crate) ring: Region,
    pub(crate) origin: (i32, i32),
    pub(crate) fully_visible: bool,
}

/// A linkage pair's meanings: the parent's work area, the low edge of its
/// visible area (left or bottom), or the high (right or top).
const LINKED_LOW: u32 = 1;
const LINKED_HIGH: u32 = 2;
/// Where each pair of the linkage lies: the left, bottom, right and top
/// edges, then the x and y scroll offsets.
const LEFT: u32 = 16;
const BOTTOM: u32 = 18;
const RIGHT: u32 = 20;
const TOP: u32 = 22;
const X_SCROLL: u32 = 24;
const Y_SCROLL: u32 = 26;

/// Window `top`'s tree as it shows, the frontmost first and each window
/// after the windows nested in it: none where there is no room to say, or
/// where `top` is not an open top-level window.
pub(crate) fn tree(windows: &Windows, top: u32, furniture: Furniture) -> Option<Vec<Shown>> {
    let window = windows.get(top)?;
    if !window.is_open() || window.parent.is_some() {
        return None;
    }
    let mut shown = Vec::new();
    let mut covered = Region::new();
    visit(windows, window, None, furniture, &mut covered, &mut shown)?;
    Some(shown)
}

/// `window`'s windows then `window` itself onto `shown`, each clipped to
/// `clip`, its parent's visible area for one nested; `covered` what the
/// windows already visited hide.
fn visit(
    windows: &Windows,
    window: &Window,
    clip: Option<Rect>,
    furniture: Furniture,
    covered: &mut Region,
    shown: &mut Vec<Shown>,
) -> Option<()> {
    let within = |rect: Rect| clip.map_or(Some(rect), |clip| rect.intersection(clip));
    let visible = within(window.visible);
    for &child in &window.children {
        let nested = windows.get(child)?;
        let bound = if nested.flags & flag::FURNITURE_WINDOW != 0 {
            within(window.outline(furniture))
        } else {
            visible
        };
        if let Some(bound) = bound {
            visit(windows, nested, Some(bound), furniture, covered, shown)?;
        }
    }
    let mut region = Region::new();
    if let Some(visible) = visible {
        let _ = region.add(visible, visible);
        if !region.subtract_region(covered) {
            return None;
        }
    }
    let outline = window.outline(furniture);
    let framed = within(outline);
    let fully_visible = framed == Some(outline)
        && !covered
            .rects()
            .iter()
            .any(|over| over.intersection(outline).is_some());
    let mut ring = Region::new();
    if let Some(framed) = framed {
        let _ = ring.add(framed, framed);
        let rimmed = visible.is_none_or(|visible| ring.subtract(visible));
        if !rimmed || !ring.subtract_region(covered) || !covered.add(framed, outline) {
            return None;
        }
    }
    shown.try_reserve(1).ok()?;
    shown.push(Shown {
        handle: window.handle,
        region,
        ring,
        origin: window.work_to_screen(),
        fully_visible,
    });
    Some(())
}

/// What of window `handle`'s visible area the windows it is nested in let
/// show, on the screen: none where none does.
pub(crate) fn clip_of(windows: &Windows, handle: u32) -> Option<Rect> {
    let mut clip = windows.get(handle)?.visible;
    let mut at = windows.get(handle)?.parent;
    while let Some(parent) = at {
        let window = windows.get(parent)?;
        clip = clip.intersection(window.visible)?;
        at = window.parent;
    }
    Some(clip)
}

/// Whether window `handle` is in a tree of more than one window.
pub(crate) fn nested(windows: &Windows, handle: u32) -> bool {
    windows
        .get(handle)
        .is_some_and(|window| window.parent.is_some() || !window.children.is_empty())
}

/// Where a window's own content shows on the screen.
pub(crate) enum Shows {
    /// All of its visible area: it is in no tree of others.
    Whole,
    /// The region, the part of its tree that is its own.
    Within(Region),
}

/// Where window `handle`'s own content shows on the screen: none where there
/// was no room to say.
pub(crate) fn region_of(windows: &Windows, handle: u32, furniture: Furniture) -> Option<Shows> {
    if !nested(windows, handle) {
        return Some(Shows::Whole);
    }
    let shown_at_top = windows
        .top_of(handle)
        .filter(|&top| windows.get(top).is_some_and(Window::is_open));
    let Some(top) = shown_at_top else {
        return Some(Shows::Within(Region::new()));
    };
    let found = tree(windows, top, furniture)?
        .into_iter()
        .find(|shown| shown.handle == handle);
    Some(Shows::Within(
        found.map_or_else(Region::new, |shown| shown.region),
    ))
}

/// What of each window of the trees `before` was taken of now shows where
/// it did not, in its work area, left to be drawn again: `after` the same
/// trees now. A window new to them is left to be drawn whole where it shows.
pub(crate) fn expose(windows: &mut Windows, before: &[Shown], after: &[Shown]) -> bool {
    let mut room = true;
    for now in after {
        let mut fresh = now.region.clone();
        if let Some(was) = before.iter().find(|was| was.handle == now.handle) {
            let mut kept = was.region.clone();
            kept.shift(now.origin.0 - was.origin.0, now.origin.1 - was.origin.1);
            room &= fresh.subtract_region(&kept);
        }
        fresh.shift(-now.origin.0, -now.origin.1);
        if let Some(window) = windows.get_mut(now.handle) {
            let extent = window.extent;
            for &rect in fresh.rects() {
                room &= window.invalid.add(rect, extent);
            }
        }
    }
    room
}

/// Each nested window of `top`'s tree shown in `top`'s surface: copied from
/// its own where its content shows and is drawn, and its border and
/// furniture's ground laid in its frame colour, the rows each lands on
/// marked for the desktop.
pub(crate) fn composite(os: &mut Os<'_>, top: u32) -> Result<(), Fail> {
    let furniture = os.desktop_screen().furniture;
    let at_top = crate::with(os, |wimp| {
        wimp.windows
            .get(top)
            .is_some_and(|window| window.is_open() && window.parent.is_none())
    })?;
    if !at_top {
        return Ok(());
    }
    let work = crate::with(os, |wimp| {
        let windows = &wimp.windows;
        let shown = tree(windows, top, furniture)?;
        let mut copies = Vec::new();
        let mut rims = Vec::new();
        for shown in shown.iter().filter(|shown| shown.handle != top) {
            let window = windows.get(shown.handle)?;
            let mut drawn = shown.region.clone();
            for &pending in window.invalid.rects() {
                if !drawn.subtract(pending.moved(shown.origin.0, shown.origin.1)) {
                    return None;
                }
            }
            copies.try_reserve(drawn.rects().len()).ok()?;
            copies.extend(drawn.rects().iter().map(|&rect| (shown.handle, rect)));
            rims.try_reserve(shown.ring.rects().len()).ok()?;
            let frame = wimp.colours.palette[usize::from(window.colours[0] & 15)] >> 8;
            rims.extend(shown.ring.rects().iter().map(|&rect| (frame, rect)));
        }
        Some((copies, rims))
    })?;
    let Some((copies, rims)) = work else {
        return Err(os.no_memory());
    };
    for (handle, rect) in copies {
        copy_into_top(os, handle, top, rect)?;
    }
    for (colour, rect) in rims {
        fill_in_top(os, top, rect, colour)?;
    }
    Ok(())
}

/// The pixels a fill writes at once, from a run held on the stack.
const FILL_RUN: u32 = 64;

/// `rect`, on the screen, of top-level window `top`'s surface filled with
/// the pixel `colour`.
fn fill_in_top(os: &mut Os<'_>, top: u32, rect: Rect, colour: u32) -> Result<(), Fail> {
    let eig = os.desktop_screen().eig;
    let Some((surface, visible)) = crate::with(os, |wimp| {
        let window = wimp.windows.get(top)?;
        Some((window.surface?, window.visible))
    })?
    else {
        return Ok(());
    };
    // What of it the surface holds, so one reaching past its edge is cut
    // rather than lost.
    let Some(rect) = rect.intersection(visible) else {
        return Ok(());
    };
    let (Ok(x), Ok(y)) = (
        u32::try_from((rect.x0 - visible.x0) >> eig),
        u32::try_from((visible.y1 - rect.y1) >> eig),
    ) else {
        return Ok(());
    };
    let across = u32::try_from(rect.width() >> eig)
        .unwrap_or(0)
        .min(surface.width.saturating_sub(x));
    let rows = u32::try_from(rect.height() >> eig)
        .unwrap_or(0)
        .min(surface.height.saturating_sub(y));
    if across == 0 || rows == 0 {
        return Ok(());
    }
    let run = [colour; FILL_RUN as usize];
    for row in 0..rows {
        let start = surface.pixels() + (y + row) * surface.stride() + x * 4;
        let mut done = 0;
        while done < across {
            let length = (across - done).min(FILL_RUN);
            os.write_words(start + done * 4, &run[..length as usize])?;
            done += length;
        }
    }
    mark_rows(os, top, y, rows)
}

/// What window `handle`, nested, just drew in `rect`, on the screen and
/// within where it shows, copied into its top-level window's surface.
pub(crate) fn composite_rect(os: &mut Os<'_>, handle: u32, rect: Rect) -> Result<(), Fail> {
    let top = crate::with(os, |wimp| wimp.windows.top_of(handle))?;
    match top {
        Some(top) if top != handle => copy_into_top(os, handle, top, rect),
        _ => Ok(()),
    }
}

/// `rect` of window `from`'s surface copied into window `to`'s, both on the
/// screen, each surface's pixel at the top left of its visible area.
fn copy_into_top(os: &mut Os<'_>, from: u32, to: u32, rect: Rect) -> Result<(), Fail> {
    let eig = os.desktop_screen().eig;
    let ends = crate::with(os, |wimp| {
        let windows = &wimp.windows;
        let source = windows.get(from)?;
        let target = windows.get(to)?;
        Some((
            (source.surface?, source.visible),
            (target.surface?, target.visible),
        ))
    })?;
    let Some(((source, from_visible), (target, to_visible))) = ends else {
        return Ok(());
    };
    // What of it both surfaces hold, so one reaching past either's edge is
    // cut rather than lost.
    let Some(rect) = rect
        .intersection(from_visible)
        .and_then(|within| within.intersection(to_visible))
    else {
        return Ok(());
    };
    let corner = |visible: Rect| {
        (
            u32::try_from((rect.x0 - visible.x0) >> eig).ok(),
            u32::try_from((visible.y1 - rect.y1) >> eig).ok(),
        )
    };
    let (Some(fx), Some(fy)) = corner(from_visible) else {
        return Ok(());
    };
    let (Some(tx), Some(ty)) = corner(to_visible) else {
        return Ok(());
    };
    let across = u32::try_from(rect.width() >> eig).unwrap_or(0);
    let rows = u32::try_from(rect.height() >> eig).unwrap_or(0);
    let across = across
        .min(source.width.saturating_sub(fx))
        .min(target.width.saturating_sub(tx));
    let rows = rows
        .min(source.height.saturating_sub(fy))
        .min(target.height.saturating_sub(ty));
    if across == 0 || rows == 0 {
        return Ok(());
    }
    for row in 0..rows {
        os.copy_bytes(
            source.pixels() + (fy + row) * source.stride() + fx * 4,
            target.pixels() + (ty + row) * target.stride() + tx * 4,
            across * 4,
        )?;
    }
    mark_rows(os, to, ty, rows)
}

/// Rows `first` to `first + count` of window `handle`'s surface marked drawn
/// on for the desktop.
fn mark_rows(os: &mut Os<'_>, handle: u32, first: u32, count: u32) -> Result<(), Fail> {
    window::with_window(os, handle, |window| {
        let rows = window.damaged.len();
        let start = (first as usize).min(rows);
        let end = (first.saturating_add(count) as usize).min(rows);
        window.damaged.set_range(start..end, true);
    })
}

/// The window of `top`'s tree whose outline, as it shows, holds `point` on
/// the screen, the frontmost: `top` itself where none nested does.
pub(crate) fn window_at(
    windows: &Windows,
    top: u32,
    point: (i32, i32),
    furniture: Furniture,
) -> u32 {
    let holds = |rect: Rect| {
        rect.x0 <= point.0 && point.0 < rect.x1 && rect.y0 <= point.1 && point.1 < rect.y1
    };
    let mut at = top;
    let mut clip: Option<Rect> = None;
    loop {
        let Some(window) = windows.get(at) else {
            return at;
        };
        let visible = clip.map_or(Some(window.visible), |clip| {
            window.visible.intersection(clip)
        });
        let inside = window.children.iter().copied().find(|&child| {
            windows.get(child).is_some_and(|nested| {
                let bound = if nested.flags & flag::FURNITURE_WINDOW != 0 {
                    clip.map_or(Some(window.outline(furniture)), |clip| {
                        window.outline(furniture).intersection(clip)
                    })
                } else {
                    visible
                };
                bound
                    .and_then(|bound| nested.outline(furniture).intersection(bound))
                    .is_some_and(holds)
            })
        });
        let Some(child) = inside else {
            return at;
        };
        clip = visible;
        at = child;
    }
}

/// How many windows deep a tree may stand, its top-level window the first:
/// each walk of a tree recurses through it, so a task may not make one as
/// deep as it has windows.
pub(crate) const NESTING_MOST: usize = 64;

/// Window `handle`'s nested windows placed again after its visible area and
/// scroll offsets were `before`, each as its linkage says, and theirs in
/// turn.
pub(crate) fn follow(
    windows: &mut Windows,
    handle: u32,
    before: (Rect, (i32, i32)),
    screen: tairix_riscos_kernel::desktop::DesktopScreen,
) {
    let Some(parent) = windows.get(handle) else {
        return;
    };
    let (was, was_scroll) = before;
    let now = parent.visible;
    let (ox, oy) = parent.work_to_screen();
    let (wx, wy) = window::work_origin(was, was_scroll);
    let along = [
        ox.saturating_sub(wx),
        now.x0.saturating_sub(was.x0),
        now.x1.saturating_sub(was.x1),
    ];
    let up = [
        oy.saturating_sub(wy),
        now.y0.saturating_sub(was.y0),
        now.y1.saturating_sub(was.y1),
    ];
    if along == [0; 3] && up == [0; 3] {
        return;
    }
    let bounds = parent.work_on_screen();
    // Placing a window never changes which windows its parent holds.
    for at in 0..parent.children.len() {
        let Some(child) = windows
            .get(handle)
            .and_then(|parent| parent.children.get(at).copied())
        else {
            break;
        };
        let Some(nested) = windows.get_mut(child) else {
            continue;
        };
        let pair = |shift: u32| (nested.linkage >> shift) & 3;
        let by = |deltas: [i32; 3], shift: u32| match pair(shift) {
            LINKED_LOW => deltas[1],
            LINKED_HIGH => deltas[2],
            _ => deltas[0],
        };
        let previous = (nested.visible, nested.scroll);
        let edges = nested.visible;
        let asked = Rect::new(
            edges.x0.saturating_add(by(along, LEFT)),
            edges.y0.saturating_add(by(up, BOTTOM)),
            edges.x1.saturating_add(by(along, RIGHT)),
            edges.y1.saturating_add(by(up, TOP)),
        );
        let (cx, cy) = nested.work_to_screen();
        let (cx, cy) = (
            cx.saturating_add(by(along, X_SCROLL)),
            cy.saturating_add(by(up, Y_SCROLL)),
        );
        let scroll = (asked.x0.saturating_sub(cx), asked.y1.saturating_sub(cy));
        window::place(nested, asked, scroll, window::Keep::Within(bounds), screen);
        if (nested.visible, nested.scroll) != previous {
            follow(windows, child, previous, screen);
        }
    }
}

/// `Wimp_Extend`: R0's reason. 6 to 10 walk the window tree from window
/// R1 — its parent, its frontmost and backmost nested windows, the window
/// behind it and the one in front of it in its parent's stack — R1 then -1
/// for none, and 7 and 8 the top-level stack's for R1 -1; 11 the furniture
/// window R1's block names has, 13 a sprite file's name for the desktop's
/// mode and 15 the slots in pages. Any other reason leaves every register as
/// it was, as RISC OS 5.30 leaves one it does not take.
pub(crate) fn extend(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    match regs.r[0] {
        PARENT..=IN_FRONT => walk(os, regs),
        FURNITURE_SIZES => window::furniture_sizes(os, regs),
        SPRITE_SUFFIX => crate::pool::suffixed_name(os, regs),
        SLOT_PAGES => crate::slot::in_pages(os, regs),
        _ => Ok(()),
    }
}

const PARENT: u32 = 6;
const FRONTMOST: u32 = 7;
const BACKMOST: u32 = 8;
const BEHIND: u32 = 9;
const IN_FRONT: u32 = 10;
const FURNITURE_SIZES: u32 = 11;
const SPRITE_SUFFIX: u32 = 13;
const SLOT_PAGES: u32 = 15;

fn walk(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let (reason, from) = (regs.r[0], regs.r[1]);
    let found = crate::with(os, |wimp| {
        let windows = &wimp.windows;
        if from == handle::NONE {
            let stack = windows.stack();
            return Some(match reason {
                FRONTMOST => stack.first().copied().unwrap_or(handle::NONE),
                BACKMOST => stack.last().copied().unwrap_or(handle::NONE),
                _ => handle::NONE,
            });
        }
        let window = windows.get(from)?;
        let siblings = windows.siblings_of(from);
        let at = siblings.iter().position(|&sibling| sibling == from);
        Some(match reason {
            PARENT => window.parent.unwrap_or(handle::NONE),
            FRONTMOST => window.children.first().copied().unwrap_or(handle::NONE),
            BACKMOST => window.children.last().copied().unwrap_or(handle::NONE),
            BEHIND => at
                .and_then(|at| siblings.get(at + 1))
                .copied()
                .unwrap_or(handle::NONE),
            _ => at
                .and_then(|at| at.checked_sub(1))
                .and_then(|at| siblings.get(at))
                .copied()
                .unwrap_or(handle::NONE),
        })
    })?;
    regs.r[1] = found.ok_or_else(|| window::bad_window(os))?;
    Ok(())
}
