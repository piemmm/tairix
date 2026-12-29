//! What tasks draw on a backdrop window as the desktop shows it
//! (`plans/RISCOS-EMULATOR.md` §9.3). Such a window stands at the back with
//! no furniture and covers the screen: RISC OS programs draw on one as though
//! on the desktop itself, over the grey RISC OS's was. The desktop shows what
//! is drawn there alone, behind every window, its own backdrop the window's
//! ground. Ground a drawing encloses is part of the drawing.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_collections::BitVec;
use tairix_riscos_kernel::os::{len32, Fail, Os};
use tairix_util::fallible::push;

use crate::rect::{Rect, Region};
use crate::window::with_window;

/// A run of a row's pixels.
type Run = Range<u32>;

/// The most runs a row is kept in: one broken up more is part of a picture,
/// kept as one run from the first pixel drawn on it to the last.
const RUNS_MOST: usize = 64;
/// What the picture's corner and sides are whole numbers of, in pixels, so a
/// drawing that moves or changes a little leaves the desktop's window for it
/// as it is.
const STEP: u32 = 32;
/// The channels of a surface's pixel, `&00BBGGRR`.
const CHANNELS: u32 = 0x00FF_FFFF;
/// An opaque pixel's alpha.
const OPAQUE: u32 = 0xFF00_0000;

/// A row of a backdrop.
#[derive(Debug, Default)]
struct Row {
    /// What is drawn on it: runs from left to right, none touching the next.
    drawn: Vec<Run>,
    /// What of it shows: that, and what ground between it the drawing
    /// encloses.
    shown: Vec<Run>,
}

impl Row {
    /// Its pixels from column `from` on as they now are, `pixels`, those of
    /// `ground` undrawn: false where there is no room to note them, the row
    /// then left as it was.
    fn redraw(&mut self, from: u32, pixels: &[u32], ground: u32) -> bool {
        let to = from.saturating_add(len32(pixels.len()));
        let before = self.drawn.iter().map(|run| run.start..run.end.min(from));
        let now = runs_of(pixels, ground).map(|run| from + run.start..from + run.end);
        let after = self.drawn.iter().map(|run| run.start.max(to)..run.end);
        let mut runs: Vec<Run> = Vec::new();
        for run in before.chain(now).chain(after).filter(|run| !run.is_empty()) {
            if let Some(last) = runs.last_mut().filter(|last| last.end == run.start) {
                last.end = run.end;
            } else if !push(&mut runs, run) {
                return false;
            }
        }
        if runs.len() > RUNS_MOST {
            let end = runs[runs.len() - 1].end;
            runs.truncate(1);
            runs[0].end = end;
        }
        self.drawn = runs;
        true
    }
}

/// The runs of `pixels` unlike `ground`.
fn runs_of(pixels: &[u32], ground: u32) -> impl Iterator<Item = Run> + '_ {
    let drawn = move |pixel: &u32| (pixel ^ ground) & CHANNELS != 0;
    let mut at = 0;
    core::iter::from_fn(move || {
        let start = at + pixels[at..].iter().position(drawn)?;
        let after = pixels[start..].iter().position(|pixel| !drawn(pixel));
        at = after.map_or(pixels.len(), |length| start + length);
        Some(len32(start)..len32(at))
    })
}

/// What of a backdrop's surface the desktop shows, in pixels from its top
/// left: past its edges too, where nothing shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Picture {
    /// The one showing all of `drawn`, the columns and rows drawn on, where
    /// the desktop was last shown `was`: no smaller than that unless half of
    /// it will do.
    fn over((columns, rows): (Run, Run), was: Option<Self>) -> Self {
        let span = |drawn: Run, was: u32| {
            let from = drawn.start / STEP * STEP;
            let needed = (drawn.end - from).next_multiple_of(STEP);
            if needed > was || needed <= was / 2 {
                (from, needed)
            } else {
                (from, was)
            }
        };
        let (x, width) = span(columns, was.map_or(0, |was| was.width));
        let (y, height) = span(rows, was.map_or(0, |was| was.height));
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// The way over a backdrop's ground from its edges, a gap between two runs of
/// a row at a time.
struct Way {
    /// The first row with a gap here, and each row's first gap's number.
    top: usize,
    first: Vec<usize>,
    open: BitVec,
    /// The gaps come to and not yet gone on from, as rows and their gaps.
    ahead: Vec<(usize, usize)>,
}

impl Way {
    /// None yet come to of the gaps of `rows`, the first of them row `top`:
    /// none where there is no room.
    fn over(top: usize, rows: &[Row]) -> Option<Self> {
        let mut first = Vec::new();
        first.try_reserve_exact(rows.len()).ok()?;
        let mut gaps = 0;
        for row in rows {
            first.push(gaps);
            gaps += row.drawn.len() + 1;
        }
        let mut ahead = Vec::new();
        ahead.try_reserve_exact(gaps).ok()?;
        Some(Self {
            top,
            first,
            open: BitVec::try_with_len(gaps, false).ok()?,
            ahead,
        })
    }

    fn number(&self, row: usize, gap: usize) -> usize {
        self.first[row - self.top] + gap
    }

    /// Row `row`'s gap `gap` come to, where it has not been.
    fn come_to(&mut self, row: usize, gap: usize) {
        let number = self.number(row, gap);
        if self.open.set(number, true) == Some(false) {
            self.ahead.push((row, gap));
        }
    }

    fn reaches(&self, row: usize, gap: usize) -> bool {
        self.open.get(self.number(row, gap)) == Some(true)
    }
}

/// What tasks have drawn on a backdrop window.
#[derive(Debug)]
pub(crate) struct Backdrop {
    /// Its ground, as a pixel of its surface.
    ground: u32,
    width: u32,
    rows: Vec<Row>,
    /// What of its surface may have been drawn on since it was last looked
    /// at, in pixels from its top left.
    touched: Region,
    /// None before anything is drawn.
    picture: Option<Picture>,
    /// The rows of the picture to be shown again.
    changed: BitVec,
}

impl Backdrop {
    /// One over a surface of `size` pixels, `ground` where nothing is drawn,
    /// none of it looked at: none where there is no room to keep it.
    pub(crate) fn new(ground: u32, (width, height): (u32, u32)) -> Option<Self> {
        let mut rows = Vec::new();
        rows.try_reserve_exact(height as usize).ok()?;
        rows.resize_with(height as usize, Row::default);
        let mut backdrop = Self {
            ground,
            width,
            rows,
            touched: Region::new(),
            picture: None,
            changed: BitVec::new(),
        };
        backdrop.touch_all();
        Some(backdrop)
    }

    fn whole(&self) -> Rect {
        let [width, height] = [self.width, len32(self.rows.len())].map(u32::cast_signed);
        Rect::new(0, 0, width, height)
    }

    /// `area`, in pixels from its surface's top left, drawn on.
    pub(crate) fn touch(&mut self, area: Rect) {
        // Past what a region holds, it holds all there is.
        let _ = self.touched.add(area, self.whole());
    }

    fn touch_all(&mut self) {
        self.touch(self.whole());
    }

    fn is_touched(&self) -> bool {
        !self.touched.is_empty()
    }

    pub(crate) const fn picture(&self) -> Option<Picture> {
        self.picture
    }

    /// The rows of the picture to be shown again.
    pub(crate) const fn changed(&mut self) -> &mut BitVec {
        &mut self.changed
    }

    /// Its surface laid all in `ground` afresh.
    fn laid_again(&mut self, ground: u32) {
        self.ground = ground;
        self.touch_all();
    }

    /// What was drawn since it was last settled taken in, `read` filling what
    /// it is given with a row's pixels from a column and row on: whether the
    /// desktop is to show another part of it. None where it could not be, to
    /// be tried again.
    fn settle(&mut self, read: impl FnMut((u32, u32), &mut [u32]) -> bool) -> Option<bool> {
        if self.touched.is_empty() {
            return Some(false);
        }
        let settled = self.take_in(read);
        self.touched.clear();
        if settled.is_none() {
            // What was noted before it stopped is not known to be shown.
            self.touch_all();
        }
        settled
    }

    fn take_in(&mut self, mut read: impl FnMut((u32, u32), &mut [u32]) -> bool) -> Option<bool> {
        let mut fresh = BitVec::try_with_len(self.rows.len(), false).ok()?;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(self.width as usize).ok()?;
        for area in self.touched.rects() {
            let [left, top, right, bottom] = area.words();
            pixels.resize((right - left) as usize, 0);
            for y in top..bottom {
                let row = self.rows.get_mut(y as usize)?;
                if !read((left, y), &mut pixels) || !row.redraw(left, &pixels, self.ground) {
                    return None;
                }
                fresh.set(y as usize, true);
            }
        }
        self.enclose(&mut fresh)?;
        let Some(drawn) = self.drawn_on() else {
            self.note(&fresh);
            return Some(false);
        };
        let picture = Picture::over(drawn, self.picture);
        if self.picture == Some(picture) {
            self.note(&fresh);
            return Some(false);
        }
        self.changed = BitVec::try_with_len(picture.height as usize, true).ok()?;
        self.picture = Some(picture);
        Some(true)
    }

    /// The rows of its surface set in `fresh` noted to be shown again, where
    /// the picture has them.
    fn note(&mut self, fresh: &BitVec) {
        let Some(picture) = self.picture else {
            return;
        };
        for row in fresh.iter_ones() {
            if let Some(row) = row.checked_sub(picture.y as usize) {
                let _ = self.changed.set(row, true);
            }
        }
    }

    /// The columns and rows drawn on.
    fn drawn_on(&self) -> Option<(Run, Run)> {
        let rows = self.drawn_rows();
        let runs = || self.rows[rows.clone()].iter().map(|row| &row.drawn);
        let left = runs().filter_map(|row| row.first()).map(|run| run.start);
        let right = runs().filter_map(|row| row.last()).map(|run| run.end);
        Some((
            left.min()?..right.max()?,
            len32(rows.start)..len32(rows.end),
        ))
    }

    /// Its rows from the first drawn on to the last.
    fn drawn_rows(&self) -> Range<usize> {
        let drawn = |row: &Row| !row.drawn.is_empty();
        let Some(first) = self.rows.iter().position(drawn) else {
            return 0..0;
        };
        first
            ..self
                .rows
                .iter()
                .rposition(drawn)
                .map_or(first, |last| last + 1)
    }

    /// Row `row`'s gap `gap`: the ground before its run of that number, or
    /// after its last.
    fn gap(&self, row: usize, gap: usize) -> Run {
        let drawn = &self.rows[row].drawn;
        let from = gap.checked_sub(1).map_or(0, |before| drawn[before].end);
        from..drawn.get(gap).map_or(self.width, |run| run.start)
    }

    /// What shows of each row found anew, a row set in `fresh` where it is
    /// not what did: what is drawn on it, and each gap no way over the ground
    /// leads to from the edges.
    fn enclose(&mut self, fresh: &mut BitVec) -> Option<()> {
        let rows = self.drawn_rows();
        let mut way = Way::over(rows.start, &self.rows[rows.clone()])?;
        for row in rows.clone() {
            let last = self.rows[row].drawn.len();
            let edge = row == rows.start || row + 1 == rows.end;
            for gap in 0..=last {
                if edge || gap == 0 || gap == last {
                    way.come_to(row, gap);
                }
            }
        }
        while let Some((row, gap)) = way.ahead.pop() {
            let ground = self.gap(row, gap);
            if ground.is_empty() {
                continue;
            }
            for beside in [row.wrapping_sub(1), row + 1] {
                if !rows.contains(&beside) {
                    continue;
                }
                let drawn = &self.rows[beside].drawn;
                let first = drawn.partition_point(|run| run.start <= ground.start);
                for gap in first..=drawn.len() {
                    let there = self.gap(beside, gap);
                    if there.start >= ground.end {
                        break;
                    }
                    if !there.is_empty() {
                        way.come_to(beside, gap);
                    }
                }
            }
        }
        for (row, kept) in self.rows.iter_mut().enumerate() {
            let mut shown: Vec<Run> = Vec::new();
            shown.try_reserve_exact(kept.drawn.len()).ok()?;
            for (gap, run) in kept.drawn.iter().enumerate() {
                match shown.last_mut() {
                    Some(last) if !way.reaches(row, gap) => last.end = run.end,
                    _ => shown.push(run.clone()),
                }
            }
            if shown != kept.shown {
                fresh.set(row, true);
                kept.shown = shown;
            }
        }
        Some(())
    }

    /// `pixels`, its surface's row `row` from column `from` on, as the
    /// desktop takes them: `&AARRGGBB`, nothing where nothing shows.
    pub(crate) fn shade(&self, row: u32, from: u32, pixels: &mut [u32]) {
        let shown = self
            .rows
            .get(row as usize)
            .map_or(&[][..], |row| &row.shown);
        let last = pixels.len();
        let within = |column: u32| (column.saturating_sub(from) as usize).min(last);
        let mut done = 0;
        for run in shown {
            let (start, end) = (within(run.start), within(run.end));
            pixels[done..start].fill(0);
            for pixel in &mut pixels[start..end] {
                *pixel = OPAQUE | crate::surface::rgb(*pixel);
            }
            done = end;
        }
        pixels[done..].fill(0);
    }
}

/// The windows whose backdrop is one `such`, as far as there is the memory to
/// list them.
fn listed(os: &mut Os<'_>, such: impl Fn(&Backdrop) -> bool) -> Vec<u32> {
    let mut handles = Vec::new();
    let _ = crate::with(os, |wimp| {
        wimp.windows
            .all()
            .filter(|window| window.backdrop.as_ref().is_some_and(&such))
            .all(|window| push(&mut handles, window.handle))
    });
    handles
}

/// What tasks have drawn on the backdrop windows open taken in, as far as
/// there is the memory to.
pub(crate) fn settle(os: &mut Os<'_>) {
    for handle in listed(os, Backdrop::is_touched) {
        let _ = settle_one(os, handle);
    }
}

fn settle_one(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let found = with_window(os, handle, |window| {
        let surface = window.surface?;
        Some((window.backdrop.take()?, surface))
    })?;
    let Some((mut backdrop, surface)) = found else {
        return Ok(());
    };
    let moved = backdrop
        .settle(|(column, row), pixels| os.read_words(surface.pixel(column, row), pixels).is_ok());
    with_window(os, handle, |window| window.backdrop = Some(backdrop))?;
    if moved == Some(true) {
        crate::with(os, |wimp| wimp.windows.changed())?;
    }
    Ok(())
}

/// Each backdrop window's surface laid in its ground afresh, its colour
/// perhaps another, before its task is asked to draw it again: what was drawn
/// on the last is never taken for drawing.
pub(crate) fn lay_again(os: &mut Os<'_>) -> Result<(), Fail> {
    for handle in listed(os, |_| true) {
        let (surface, ground) =
            with_window(os, handle, |window| (window.surface, window.ground()))?;
        let Some(surface) = surface else {
            continue;
        };
        let ground = crate::colour::shown(os, ground.into())? >> 8;
        let pixels = surface.width * surface.height;
        crate::surface::lay(os, surface.pixels(), pixels, ground)?;
        with_window(os, handle, |window| {
            if let Some(backdrop) = &mut window.backdrop {
                backdrop.laid_again(ground);
            }
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
