//! What a task draws on the screen between its redraws
//! (`plans/RISCOS-EMULATOR.md` §9.3): a line pulled out under the pointer, a
//! sprite moved, straight onto the screen, as RISC OS lets it. The desktop's
//! screen is held back from a task between its calls of the Wimp until it
//! uses it; its windows are put there then, so what it reads and inverts is
//! theirs. What it writes is taken into them as it next calls the Wimp and at
//! the end of each of its turns, so what it pulls out is seen as it moves.
//! What it draws past its own windows shows nowhere.

use alloc::boxed::Box;

use tairix_collections::BitVec;
use tairix_riscos_arm::mmu::GRANULE_SIZE;
use tairix_riscos_kernel::os::{Fail, Os};

use crate::canvas::{Exchanged, Screen, Shown};
use crate::rect::{Rect, Region};

/// The screen held back from the caller, a task between its redraws, unless
/// it is already. Where there is no memory to, the task has the screen as it
/// stands and what it draws there is not seen.
pub(crate) fn hold_back(os: &mut Os<'_>) {
    if !os.screen_held_back() {
        let _ = held_back(os);
    }
}

fn held_back(os: &mut Os<'_>) -> Result<(), Fail> {
    let between = crate::with(os, |wimp| wimp.redrawing.is_none())?;
    let idle = between && os.holds_desktop_screen() && !os.screen_shown();
    if !idle || crate::caller_task(os)?.is_none() {
        return Ok(());
    }
    // Made here, as the screen's colours cannot be asked for part way through
    // whatever next uses it.
    let screen = Screen::desktop(os)?;
    let exchanged = Exchanged::with(os, screen);
    let Ok(exchanged) = tairix_collections::try_box(exchanged) else {
        return Err(os.no_memory());
    };
    crate::with(os, |wimp| wimp.outside = Some(exchanged))?;
    os.hold_back_screen(show);
    Ok(())
}

/// The task about to use the screen shown its windows on it.
fn show(os: &mut Os<'_>) {
    // A window that could not be put there is drawn over what the screen
    // holds instead.
    let _ = windows_on_screen(os);
}

/// The caller's windows put on the screen, the furthest back first, so the
/// frontmost shows wherever two overlap.
fn windows_on_screen(os: &mut Os<'_>) -> Result<(), Fail> {
    let (Some(task), Some(mut exchanged)) = (
        crate::caller_task(os)?,
        crate::with(os, |wimp| wimp.outside.take())?,
    ) else {
        return Ok(());
    };
    let open = crate::with(os, |wimp| wimp.windows.stack().len())?;
    for place in (0..open).rev() {
        if let Some((_, shown)) = owned(os, task, place)? {
            exchanged.show(os, shown, shown.1)?;
        }
    }
    crate::with(os, |wimp| wimp.outside = Some(exchanged))
}

/// The window `place` from the front, with its surface and the visible area
/// it shows: none where it is not `task`'s, or shows nothing.
fn owned(os: &mut Os<'_>, task: u32, place: usize) -> Result<Option<(u32, Shown)>, Fail> {
    crate::with(os, |wimp| {
        let handle = *wimp.windows.stack().get(place)?;
        let window = wimp.windows.get(handle)?;
        let shown = (window.surface?, window.visible);
        (window.owner == task).then_some((handle, shown))
    })
}

/// What the caller has drawn on the screen since this was last asked, taken
/// into its windows, as far as there is the memory to.
pub(crate) fn settle(os: &mut Os<'_>) {
    let _ = settled(os);
}

fn settled(os: &mut Os<'_>) -> Result<(), Fail> {
    if !os.screen_used() {
        return Ok(());
    }
    let (line, height) = Screen::desktop(os)?.lines();
    let mut rows = BitVec::try_with_len(height as usize, false).ok();
    let mut any = false;
    os.take_screen_writes(|offset| {
        let first = (offset / line).min(height) as usize;
        let end = ((offset + GRANULE_SIZE - 1) / line + 1).min(height) as usize;
        any |= first < end;
        if let Some(rows) = &mut rows {
            rows.set_range(first..end, true);
        }
    });
    if !any {
        return Ok(());
    }
    let rows = rows.ok_or_else(|| os.no_memory())?;
    take_rows(os, &rows)
}

/// The rows of the screen set in `rows` taken into the caller's windows,
/// each part of one into the window whose own content shows there.
fn take_rows(os: &mut Os<'_>, rows: &BitVec) -> Result<(), Fail> {
    let (Some(task), Some(mut exchanged)) = (
        crate::caller_task(os)?,
        crate::with(os, |wimp| wimp.outside.take())?,
    ) else {
        return Ok(());
    };
    let taken = take_into_windows(os, task, &mut exchanged, rows);
    crate::with(os, |wimp| wimp.outside = Some(exchanged))?;
    taken
}

fn take_into_windows(
    os: &mut Os<'_>,
    task: u32,
    exchanged: &mut Box<Exchanged>,
    rows: &BitVec,
) -> Result<(), Fail> {
    let furniture = os.desktop_screen().furniture;
    let mut covered = Region::new();
    let open = crate::with(os, |wimp| wimp.windows.stack().len())?;
    for place in 0..open {
        let Some((top, _)) = owned(os, task, place)? else {
            continue;
        };
        let tree = crate::with(os, |wimp| crate::nest::tree(&wimp.windows, top, furniture))?;
        let tree = tree.ok_or_else(|| os.no_memory())?;
        for part in tree {
            let mut region = part.region;
            if !region.subtract_region(&covered) {
                return Err(os.no_memory());
            }
            let shown = crate::with(os, |wimp| {
                let window = wimp.windows.get(part.handle)?;
                Some((window.surface?, window.visible))
            })?;
            let Some(shown) = shown else {
                continue;
            };
            for &rect in region.rects() {
                take_rect(os, exchanged, (part.handle, shown), rect, rows)?;
            }
        }
        let outline = crate::with(os, |wimp| {
            wimp.windows
                .get(top)
                .map(|window| window.outline(furniture))
        })?;
        if let Some(outline) = outline {
            if !covered.add(outline, outline) {
                return Err(os.no_memory());
            }
        }
    }
    Ok(())
}

/// What the screen holds of `rect`, in the rows set in `rows`, taken into
/// window `handle`.
fn take_rect(
    os: &mut Os<'_>,
    exchanged: &mut Box<Exchanged>,
    (handle, shown): (u32, Shown),
    rect: Rect,
    rows: &BitVec,
) -> Result<(), Fail> {
    let eig = os.desktop_screen().eig;
    let (_, height) = exchanged.screen().lines();
    let top_of = |row: usize| {
        let below = i64::from(height) - i64::try_from(row).unwrap_or(i64::MAX);
        i32::try_from(below.max(0) << eig).unwrap_or(i32::MAX)
    };
    let first_row = |y: i32| (i64::from(height) - (i64::from(y) >> eig)).max(0);
    let mut from = usize::try_from(first_row(rect.y1)).unwrap_or(0);
    while let Some(first) = rows.next_one(from) {
        let end = rows.next_zero(first).unwrap_or(rows.len());
        from = end;
        let band = Rect::new(rect.x0, top_of(end), rect.x1, top_of(first));
        if band.y1 <= rect.y0 {
            break;
        }
        let Some(part) = band.intersection(rect) else {
            continue;
        };
        exchanged.keep(os, shown, part)?;
        crate::redraw::damaged(os, handle, part)?;
        crate::nest::composite_rect(os, handle, part)?;
    }
    Ok(())
}
