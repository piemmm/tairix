//! A context's screen as its window shows it (`plans/RISCOS-EMULATOR.md`
//! §15.3): the guest's lines as the worker last sent them, the text cursor
//! and the pointer drawn over them and never into them, and what has
//! changed since the picture was last painted.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::display::{DamageList, MAX_DAMAGE_RECTS};
use tairix_display::fitted_damage;
use tairix_geometry::{saturate_i32, to_i32, Rect, Region};
use tairix_raster::resample::Region as Placement;
use tairix_raster::{Color, Pixel, Surface};
use tairix_riscos_kernel::os::len32;
use tairix_riscos_session::protocol::{Cursor, Flash, Screen, Shape};
use tairix_theme::Theme;
use tairix_window::frames::FRAME_COUNT;
use tairix_window::Desktop;

use crate::bar::Bar;

/// Opaque black: a blanked screen, and lines not yet sent.
const BLACK: Pixel = opaque(0);

/// The bytes a pixel takes in each copy of a screen the front end holds.
const PIXEL_BYTES: u32 = 4;

/// The pointer as last told.
struct Pointer {
    width: u32,
    height: u32,
    active: (u32, u32),
    colours: [Pixel; 3],
    /// Each pixel a colour 0 to 3, nought clear.
    pixels: Vec<u8>,
}

/// What a paint draws over the guest's lines: the cursor's rectangle, and
/// the pointer with the rectangle it covers and its top left.
struct Over<'a> {
    cursor: Option<Rect>,
    pointer: Option<(&'a Pointer, Rect, (i64, i64))>,
}

/// One context's screen.
pub struct Picture {
    screen: Screen,
    /// The guest's pixels row by row, each `&RRGGBB` as the four
    /// little-endian bytes its damage records hold; nought, black, until sent.
    lines: Vec<u8>,
    /// The size `lines` were made for, which a reshape leaves behind until
    /// the picture is next settled.
    held: (u32, u32),
    cursor: Option<Cursor>,
    /// A flashing cursor's phase.
    lit: bool,
    pointer: Option<Pointer>,
    /// Where the pointer's active point is, in screen pixels.
    at: Option<(i32, i32)>,
    /// What changed since the picture was last painted.
    changed: Region,
}

/// The client size of the window a screen of `pixels` opens in, a pixel of
/// each axis `1 << eig` OS units: a pixel of the finer axis to a desktop
/// pixel, and the bar above.
#[must_use]
pub fn window_size(
    pixels: (u32, u32),
    (x_eig, y_eig): (u32, u32),
    desktop: &Desktop,
    theme: &Theme,
) -> (u32, u32) {
    let finest = x_eig.min(y_eig);
    let (width, height) =
        desktop.window_size((pixels.0 << x_eig) >> finest, (pixels.1 << y_eig) >> finest);
    let bar = Bar::height(desktop.scale(), theme);
    (width, height.saturating_add(bar))
}

/// What the user is told of the screen titled `title` that is not shown,
/// `why` saying what stopped it.
#[must_use]
pub fn unshown(title: &str, why: &str) -> String {
    format!("{title}'s screen could not be shown: {why}.")
}

/// `&RRGGBB` as an opaque colour: a border's, or a guest pixel's.
#[must_use]
pub const fn colour(word: u32) -> Color {
    let [_, r, g, b] = word.to_be_bytes();
    Color::rgb(r, g, b)
}

/// `&RRGGBB` as an opaque pixel.
#[must_use]
pub const fn opaque(word: u32) -> Pixel {
    let Color { r, g, b, a } = colour(word);
    Pixel { r, g, b, a }
}

/// A backdrop's `&AARRGGBB` as a pixel: opaque, or nothing where nothing is
/// drawn.
#[must_use]
pub const fn drawn(word: u32) -> Pixel {
    if word >> 24 == 0 {
        Pixel::TRANSPARENT
    } else {
        opaque(word)
    }
}

/// Every line of a `width` by `height` screen, black: none where there is no
/// memory for them. Asked of the allocator zeroed, so a new size is not paid
/// for a pixel at a time.
fn black(width: u32, height: u32) -> Option<Vec<u8>> {
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))?
        .checked_mul(u64::from(PIXEL_BYTES))?;
    tairix_util::fallible::zeroed(usize::try_from(bytes).ok()?)
}

/// What the front end holds of `screen`: the guest's lines, its window's
/// view of them and the view in each of the window's frames.
#[must_use]
pub fn footprint(screen: &Screen) -> u64 {
    u64::from(screen.width)
        .saturating_mul(u64::from(screen.height))
        .saturating_mul(u64::from(PIXEL_BYTES))
        .saturating_mul(u64::from(FRAME_COUNT).saturating_add(2))
}

/// Whether a session whose screens may hold `most` bytes of the front end,
/// its other screens holding `held`, may show `screen`.
#[must_use]
pub fn admits(most: u64, held: u64, screen: &Screen) -> bool {
    held.checked_add(footprint(screen))
        .is_some_and(|total| total <= most)
}

/// The border round a picture `placed` in a `width` by `height` window, below
/// a bar `bar` high: four bands, some empty, or the whole window below the
/// bar where the picture is placed nowhere.
#[must_use]
pub fn border((width, height): (u32, u32), bar: u32, placed: Option<Placement>) -> [Rect; 4] {
    let below = Rect::new(0, to_i32(bar), width, height.saturating_sub(bar));
    let Some(p) = placed else {
        return [below, Rect::EMPTY, Rect::EMPTY, Rect::EMPTY];
    };
    let (bottom, right) = (p.y.saturating_add(p.height), p.x.saturating_add(p.width));
    [
        Rect::new(0, to_i32(bar), width, p.y.saturating_sub(bar)),
        Rect::new(0, to_i32(bottom), width, height.saturating_sub(bottom)),
        Rect::new(0, to_i32(p.y), p.x, p.height),
        Rect::new(
            to_i32(right),
            to_i32(p.y),
            width.saturating_sub(right),
            p.height,
        ),
    ]
}

impl Picture {
    /// A black screen of `screen`'s geometry: none where there is no memory
    /// for it.
    #[must_use]
    pub fn new(screen: Screen) -> Option<Self> {
        let mut changed = Region::with_budget(MAX_DAMAGE_RECTS);
        changed.add(Rect::new(0, 0, screen.width, screen.height));
        Some(Self {
            screen,
            lines: black(screen.width, screen.height)?,
            held: (screen.width, screen.height),
            cursor: None,
            lit: true,
            pointer: None,
            at: None,
            changed,
        })
    }

    /// The screen's geometry.
    #[must_use]
    pub const fn screen(&self) -> Screen {
        self.screen
    }

    /// The screen's geometry is now `screen`. Lines for a new size are made
    /// only when the picture is next settled, so a burst of mode changes
    /// makes them once; the picture is owed only where its size or blanking
    /// changed, a border being its window's.
    pub fn reshape(&mut self, screen: Screen) {
        let size = |screen: &Screen| (screen.width, screen.height);
        let owed = size(&screen) != size(&self.screen) || screen.blanked != self.screen.blanked;
        self.screen = screen;
        if owed {
            self.owe_whole();
        }
    }

    /// The lines made for the size last told, where it changed: false where
    /// there was no memory for them, the screen then shown black and its
    /// damage dropped until a later record finds the memory.
    pub fn settle(&mut self) -> bool {
        let size = (self.screen.width, self.screen.height);
        if self.held == size {
            return true;
        }
        self.held = size;
        self.remake(black(size.0, size.1))
    }

    /// `lines`, none where there was no memory for them, as the lines of the
    /// size last told: whether there were.
    fn remake(&mut self, lines: Option<Vec<u8>>) -> bool {
        self.lines = lines.unwrap_or_default();
        !self.lines.is_empty()
    }

    /// Everything to be painted again, as into a fresh picture.
    pub fn owe_whole(&mut self) {
        self.changed.clear();
        self.changed.add(self.bounds());
    }

    /// The lines from `first`, `pixels` holding each `&RRGGBB` as four
    /// little-endian bytes, as a damage record does.
    pub fn damage(&mut self, first: u32, pixels: &[u8]) {
        let ready = self.settle()
            && (!self.lines.is_empty() || self.remake(black(self.held.0, self.held.1)));
        if !ready {
            return;
        }
        let row = u64::from(self.screen.width).saturating_mul(u64::from(PIXEL_BYTES));
        let Some(start) = u64::from(first)
            .checked_mul(row)
            .and_then(|at| usize::try_from(at).ok())
        else {
            return;
        };
        let Some(target) = self.lines.get_mut(start..) else {
            return;
        };
        let copied = target.len().min(pixels.len());
        if let (Some(to), Some(from)) = (target.get_mut(..copied), pixels.get(..copied)) {
            to.copy_from_slice(from);
        }
        let lines = u64::try_from(pixels.len()).map_or(0, |bytes| bytes / row.max(1));
        let lines = u32::try_from(lines).unwrap_or(u32::MAX);
        self.change(Rect::new(0, to_i32(first), self.screen.width, lines));
    }

    /// The text cursor is now `cursor`, lit afresh.
    pub fn set_cursor(&mut self, cursor: Option<Cursor>) {
        if let Some(old) = self.cursor_rect() {
            self.change(old);
        }
        self.cursor = cursor;
        self.lit = true;
        if let Some(new) = self.cursor_rect() {
            self.change(new);
        }
    }

    /// How the cursor flashes, where one is shown.
    #[must_use]
    pub fn cursor_flash(&self) -> Option<Flash> {
        self.cursor.map(|cursor| cursor.flash)
    }

    /// A flashing cursor's phase turned over.
    pub fn flash(&mut self) {
        if self
            .cursor_flash()
            .is_some_and(|flash| flash != Flash::Steady)
        {
            self.lit = !self.lit;
            if let Some(rect) = self.cursor_cell() {
                self.change(rect);
            }
        }
    }

    /// The pointer's shape is now `shape`: false where there was no memory
    /// for it, none then shown.
    pub fn set_pointer(&mut self, shape: Option<&Shape<'_>>) -> bool {
        if let Some(old) = self.pointer_rect() {
            self.change(old);
        }
        self.pointer = None;
        let Some(shape) = shape else {
            return true;
        };
        let Some(pixels) = tairix_util::fallible::copied(shape.pixels) else {
            return false;
        };
        self.pointer = Some(Pointer {
            width: shape.width,
            height: shape.height,
            active: (u32::from(shape.active.0), u32::from(shape.active.1)),
            colours: shape.colours.map(opaque),
            pixels,
        });
        if let Some(new) = self.pointer_rect() {
            self.change(new);
        }
        true
    }

    /// Whether the guest shows a pointer.
    #[must_use]
    pub const fn shows_pointer(&self) -> bool {
        self.pointer.is_some()
    }

    /// The pointer's active point is now at screen pixel `(x, y)`.
    pub fn set_pointer_at(&mut self, x: i32, y: i32) {
        if let Some(old) = self.pointer_rect() {
            self.change(old);
        }
        self.at = Some((x, y));
        if let Some(new) = self.pointer_rect() {
            self.change(new);
        }
    }

    /// The rectangle of a `width` by `height` window the picture is scaled
    /// into: the largest of the mode's pixel aspect, centred.
    #[must_use]
    pub fn placement(&self, (width, height): (u32, u32)) -> Option<Placement> {
        let s = &self.screen;
        tairix_crt::screen::fit_aspect(width, height, (s.width << s.x_eig, s.height << s.y_eig))
    }

    /// What changed since last painted, drawn into `picture`, which is the
    /// screen's size: the guest's lines, the cursor and the pointer over
    /// them, and the rectangles painted. None where nothing changed, or
    /// `picture` is not the screen's size.
    pub fn paint(&mut self, picture: &mut Surface) -> Option<DamageList> {
        self.settle();
        if self.changed.is_empty()
            || (picture.width(), picture.height()) != (self.screen.width, self.screen.height)
        {
            return None;
        }
        let over = Over {
            cursor: self.cursor_rect(),
            pointer: self.pointer_drawn(),
        };
        for rect in self.changed.rects() {
            let (x, y) = (on_screen(rect.origin.x), on_screen(rect.origin.y));
            for row in y..y + rect.height {
                self.paint_row(picture, row, x..x + rect.width, &over);
            }
        }
        let painted = fitted_damage(&self.changed);
        self.changed.clear();
        painted
    }

    /// Row `row`'s pixels `columns` painted: the guest's, the cursor
    /// inverting them, the pointer over both.
    fn paint_row(
        &self,
        picture: &mut Surface,
        row: u32,
        columns: core::ops::Range<u32>,
        over: &Over<'_>,
    ) {
        let width = columns.end - columns.start;
        let Some((first, span)) = picture.row_span_mut(row, columns.start, width) else {
            return;
        };
        let byte = |pixel: u64| usize::try_from(pixel.saturating_mul(u64::from(PIXEL_BYTES))).ok();
        let from = u64::from(row) * u64::from(self.screen.width) + u64::from(first);
        let guest = byte(from)
            .zip(byte(from + u64::from(len32(span.len()))))
            .and_then(|(start, end)| self.lines.get(start..end))
            .filter(|_| !self.screen.blanked);
        let Some(guest) = guest else {
            span.fill(BLACK);
            return;
        };
        for (pixel, word) in span.iter_mut().zip(guest.as_chunks::<4>().0) {
            *pixel = opaque(u32::from_le_bytes(*word));
        }
        let shown = first..first + len32(span.len());
        if let Some(cursor) = over.cursor.filter(|rect| covers_row(rect, row)) {
            for column in overlap(&cursor, &shown) {
                let pixel = &mut span[(column - first) as usize];
                *pixel = Pixel {
                    r: !pixel.r,
                    g: !pixel.g,
                    b: !pixel.b,
                    a: u8::MAX,
                };
            }
        }
        let Some((pointer, rect, (left, top))) = over.pointer else {
            return;
        };
        if !covers_row(&rect, row) {
            return;
        }
        let shape_row = usize::try_from(i64::from(row) - top).unwrap_or(0);
        for column in overlap(&rect, &shown) {
            let shape_column = usize::try_from(i64::from(column) - left).unwrap_or(0);
            let value = pointer
                .pixels
                .get(shape_row * pointer.width as usize + shape_column)
                .copied()
                .unwrap_or(0);
            let colour = value
                .checked_sub(1)
                .and_then(|index| pointer.colours.get(usize::from(index)));
            if let Some(&colour) = colour {
                span[(column - first) as usize] = colour;
            }
        }
    }

    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.screen.width, self.screen.height)
    }

    fn change(&mut self, rect: Rect) {
        let clipped = rect.intersection(&self.bounds());
        if clipped.width > 0 && clipped.height > 0 {
            self.changed.add(clipped);
        }
    }

    /// The rectangle a shown cursor covers.
    fn cursor_rect(&self) -> Option<Rect> {
        let shown = self.cursor?.flash == Flash::Steady || self.lit;
        self.cursor_cell().filter(|_| shown)
    }

    /// The rectangle the cursor covers when lit.
    fn cursor_cell(&self) -> Option<Rect> {
        let cursor = self.cursor?;
        let cell = Rect::new(
            to_i32(cursor.x),
            to_i32(cursor.y + cursor.top),
            cursor.width,
            cursor.bottom - cursor.top + 1,
        );
        Some(cell.intersection(&self.bounds()))
    }

    /// The rectangle of the screen a shown pointer covers.
    fn pointer_rect(&self) -> Option<Rect> {
        self.pointer_drawn().map(|(_, rect, _)| rect)
    }

    /// A shown pointer: its shape, the rectangle of the screen it covers, and
    /// where its top left is, which may lie off the screen.
    fn pointer_drawn(&self) -> Option<(&Pointer, Rect, (i64, i64))> {
        let pointer = self.pointer.as_ref()?;
        let (x, y) = self.at?;
        let left = i64::from(x) - i64::from(pointer.active.0);
        let top = i64::from(y) - i64::from(pointer.active.1);
        let whole = Rect::new(
            saturate_i32(left),
            saturate_i32(top),
            pointer.width,
            pointer.height,
        );
        let clipped = whole.intersection(&self.bounds());
        (clipped.width > 0 && clipped.height > 0).then_some((pointer, clipped, (left, top)))
    }
}

/// A coordinate of a rectangle held within the screen.
fn on_screen(at: i32) -> u32 {
    u32::try_from(at).unwrap_or(0)
}

fn covers_row(rect: &Rect, row: u32) -> bool {
    let top = on_screen(rect.origin.y);
    row >= top && row < top + rect.height
}

/// The columns of `shown` that `rect` covers.
fn overlap(rect: &Rect, shown: &core::ops::Range<u32>) -> core::ops::Range<u32> {
    let left = on_screen(rect.origin.x);
    left.max(shown.start)..(left + rect.width).min(shown.end)
}

#[cfg(test)]
mod tests;
