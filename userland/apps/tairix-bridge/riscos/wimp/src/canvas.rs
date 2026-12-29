//! The virtual screen a redraw draws on (`plans/RISCOS-EMULATOR.md` §9.3):
//! the desktop's screen memory, as RISC OS draws every window on its one
//! screen, at the depth its task sees the desktop at. Before a task is given
//! a rectangle, what its window's surface shows there is put on the screen,
//! so whatever the task reads back of the screen — through the VDU drivers or
//! straight from its memory — is its window's; once the rectangle is drawn,
//! it goes back into the surface, which is what the desktop shows.

use tairix_riscos_kernel::desktop::{Depth, DesktopScreen};
use tairix_riscos_kernel::memory::SCREEN;
use tairix_riscos_kernel::os::{len32, Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::READ_VDU_VARIABLES;
use tairix_riscos_kernel::swi::X;

use tairix_riscos_vdu::desktop::{line_bytes, Exchange};

use crate::rect::Rect;
use crate::surface::{Surface, PIXEL};

/// The VDU variables the screen is read through: `ScreenStart`,
/// `LineLength`, `Log2BPP`, `XWindLimit` and `YWindLimit`.
const VARIABLES: [u32; 6] = [148, 6, 9, 11, 12, u32::MAX];
/// The pixels of a row exchanged at once with a screen of another depth.
const EXCHANGED: usize = 256;

/// The screen a redraw draws on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Screen {
    start: u32,
    line: u32,
    width: u32,
    height: u32,
    depth: Depth,
}

impl Screen {
    /// The current context's: the desktop's, shown again first where its
    /// task took the context into a mode of its own; none while its task has
    /// output switched elsewhere, as to a sprite, where what is drawn goes
    /// as on RISC OS and the window keeps what it shows.
    pub(crate) fn current(os: &mut Os<'_>) -> Result<Option<Self>, Fail> {
        let output = Output::read(os)?;
        if !output.on_screen(os)? {
            return Ok(None);
        }
        if let Some(screen) = output.desktop(os) {
            return Ok(Some(screen));
        }
        crate::mode::show(os)?;
        Ok(Output::read(os)?.desktop(os))
    }

    /// The desktop's, where its memory lies: the current context's while it
    /// shows the desktop, whatever its task has output switched to.
    pub(crate) fn desktop(os: &mut Os<'_>) -> Result<Self, Fail> {
        let (desktop, depth) = (os.desktop_screen(), os.desktop_depth());
        let (start, _) = os.area_extent(SCREEN)?;
        Ok(Self {
            start,
            line: line_bytes(desktop.width, depth),
            width: desktop.width,
            height: desktop.height,
            depth,
        })
    }

    /// The bytes from a line of it to the next, and its lines.
    pub(crate) const fn lines(self) -> (u32, u32) {
        (self.line, self.height)
    }

    /// The whole of it, in OS units.
    fn bounds(self, eig: u32) -> Rect {
        spanning(self.width, self.height, eig)
    }

    /// Where the pixel at `column` and `row` lies: its byte, and how many
    /// pixels of that byte come before it.
    const fn at(self, column: u32, row: u32) -> (u32, u32) {
        let bit = column << self.depth.log2_bpp();
        let byte = self.start + row * self.line + bit / 8;
        (byte, (bit % 8) >> self.depth.log2_bpp())
    }
}

/// Where output goes, as the VDU variables say.
#[derive(Clone, Copy)]
struct Output {
    start: u32,
    line: u32,
    log2_bpp: u32,
    right: u32,
    top: u32,
}

impl Output {
    fn read(os: &mut Os<'_>) -> Result<Self, Fail> {
        let mut list = [0; 4 * VARIABLES.len()];
        for (bytes, number) in list.as_chunks_mut::<4>().0.iter_mut().zip(VARIABLES) {
            *bytes = number.to_le_bytes();
        }
        let at = os.scratch_text(&list)?;
        let out = at + 4 * len32(VARIABLES.len());
        let mut regs = Regs::default();
        regs.r[..2].copy_from_slice(&[at, out]);
        os.perform(X | READ_VDU_VARIABLES, &mut regs)?;
        let mut values = [0; VARIABLES.len() - 1];
        os.read_words(out, &mut values)?;
        let [start, line, log2_bpp, right, top] = values;
        Ok(Self {
            start,
            line,
            log2_bpp,
            right,
            top,
        })
    }

    /// Whether it goes to the current context's screen, rather than to a
    /// sprite.
    fn on_screen(self, os: &mut Os<'_>) -> Result<bool, Fail> {
        let (base, size) = os.area_extent(SCREEN)?;
        Ok(self.start.wrapping_sub(base) < size)
    }

    /// The screen it is, where it shows the desktop's mode.
    fn desktop(self, os: &Os<'_>) -> Option<Screen> {
        let (desktop, depth) = (os.desktop_screen(), os.desktop_depth());
        let shows = self.log2_bpp == depth.log2_bpp()
            && self.right.wrapping_add(1) == desktop.width
            && self.top.wrapping_add(1) == desktop.height
            && self.line == line_bytes(desktop.width, depth);
        shows.then_some(Screen {
            start: self.start,
            line: self.line,
            width: desktop.width,
            height: desktop.height,
            depth,
        })
    }
}

/// A rectangle's whole pixels, on the screen and in a window's surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    screen: (u32, u32),
    surface: (u32, u32),
    across: u32,
    down: u32,
}

/// Where `rect`, in OS units, lies on `screen` and in `surface`, the
/// surface showing `visible`: what of it both hold, in every pixel it
/// touches.
fn span(screen: Screen, surface: Surface, visible: Rect, rect: Rect, eig: u32) -> Option<Span> {
    let rect = rect
        .intersection(visible)?
        .intersection(screen.bounds(eig))?;
    let unit = (1_i64 << eig) - 1;
    let pixels = |units: i32, up: bool| (i64::from(units) + if up { unit } else { 0 }) >> eig;
    let height = i64::from(screen.height);
    let (left, right) = (pixels(rect.x0, false), pixels(rect.x1, true));
    let (top, bottom) = (
        height - pixels(rect.y1, true),
        height - pixels(rect.y0, false),
    );
    let surface_left = left - pixels(visible.x0, false);
    let surface_top = top - (height - pixels(visible.y1, false));
    let across = (right - left).min(i64::from(surface.width) - surface_left);
    let down = (bottom - top).min(i64::from(surface.height) - surface_top);
    let whole = |value: i64| u32::try_from(value).ok();
    Some(Span {
        screen: (whole(left)?, whole(top)?),
        surface: (whole(surface_left)?, whole(surface_top)?),
        across: whole(across).filter(|&across| across != 0)?,
        down: whole(down).filter(|&down| down != 0)?,
    })
}

/// A screen of `width` by `height` pixels, a pixel `1 << eig` OS units, in
/// OS units.
fn spanning(width: u32, height: u32, eig: u32) -> Rect {
    let units = |pixels: u32| i32::try_from(pixels << eig).unwrap_or(i32::MAX);
    Rect::new(0, 0, units(width), units(height))
}

/// The whole of `desktop`, in OS units.
pub(crate) fn whole(desktop: &DesktopScreen) -> Rect {
    spanning(desktop.width, desktop.height, desktop.eig)
}

/// What of `desktop` windows are kept on, in OS units: all of it above the
/// icon bar.
pub(crate) fn above_bar(desktop: &DesktopScreen) -> Rect {
    let bar = spanning(0, desktop.bar, desktop.eig).y1;
    let whole = whole(desktop);
    Rect::new(whole.x0, bar, whole.x1, whole.y1)
}

/// The virtual screen, in OS units.
pub(crate) fn bounds(os: &Os<'_>) -> Rect {
    whole(&os.desktop_screen())
}

/// A window's surface, and the visible area it shows.
pub(crate) type Shown = (Surface, Rect);

/// A screen's pixels exchanged with those of the windows shown on it.
pub(crate) struct Exchanged {
    screen: Screen,
    /// How, where the screen's are numbers of colours.
    colours: Option<Exchange>,
}

impl Exchanged {
    /// `screen`'s, the current context's, in the colours it shows now.
    pub(crate) fn with(os: &mut Os<'_>, screen: Screen) -> Self {
        Self {
            screen,
            colours: Exchange::with_screen(os),
        }
    }

    pub(crate) const fn screen(&self) -> Screen {
        self.screen
    }

    /// What `surface`, showing `visible`, shows of `rect` put on the screen.
    pub(crate) fn show(
        &mut self,
        os: &mut Os<'_>,
        (surface, visible): Shown,
        rect: Rect,
    ) -> Result<(), Fail> {
        self.copy(os, (surface, visible), rect, Way::OntoScreen)
    }

    /// What the screen holds of `rect` taken back into `surface`, showing
    /// `visible`.
    pub(crate) fn keep(
        &mut self,
        os: &mut Os<'_>,
        (surface, visible): Shown,
        rect: Rect,
    ) -> Result<(), Fail> {
        self.copy(os, (surface, visible), rect, Way::IntoSurface)
    }

    fn copy(
        &mut self,
        os: &mut Os<'_>,
        (surface, visible): Shown,
        rect: Rect,
        way: Way,
    ) -> Result<(), Fail> {
        let screen = self.screen;
        let eig = os.desktop_screen().eig;
        let Some(span) = span(screen, surface, visible, rect, eig) else {
            return Ok(());
        };
        for row in 0..span.down {
            let (on_screen, before) = screen.at(span.screen.0, span.screen.1 + row);
            let in_surface = surface.pixels()
                + (span.surface.1 + row) * surface.stride()
                + span.surface.0 * PIXEL;
            match (&mut self.colours, way) {
                (Some(colours), way) => {
                    let on_screen = (on_screen, before, screen.depth);
                    exchange_row(os, colours, on_screen, in_surface, span.across, way)?;
                }
                (None, Way::OntoScreen) => {
                    os.copy_bytes(in_surface, on_screen, span.across * PIXEL)?;
                }
                (None, Way::IntoSurface) => {
                    os.copy_bytes(on_screen, in_surface, span.across * PIXEL)?;
                }
            }
        }
        Ok(())
    }
}

/// Which way a rectangle is copied.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    OntoScreen,
    IntoSurface,
}

/// `across` pixels of a row, from the one `before` others in the byte at
/// `on_screen` on a paletted screen, and from `in_surface` in a surface,
/// copied `way`.
fn exchange_row(
    os: &mut Os<'_>,
    exchange: &mut Exchange,
    (on_screen, before, depth): (u32, u32, Depth),
    in_surface: u32,
    across: u32,
    way: Way,
) -> Result<(), Fail> {
    let mut bytes = [0; EXCHANGED + 1];
    let mut copies = [0; EXCHANGED];
    for done in (0..across).step_by(EXCHANGED) {
        let count = (across - done).min(len32(EXCHANGED));
        // A run is whole bytes, so each begins at the same place in its own.
        let on_screen = on_screen + (done << depth.log2_bpp()) / 8;
        let in_surface = in_surface + done * PIXEL;
        let held = ((before + count) << depth.log2_bpp()).div_ceil(8);
        let (bytes, copies) = (&mut bytes[..held as usize], &mut copies[..count as usize]);
        os.read_bytes(on_screen, bytes)?;
        match way {
            Way::OntoScreen => {
                os.read_words(in_surface, copies)?;
                exchange.put(copies, bytes, before);
                os.write_bytes(on_screen, bytes)?;
            }
            Way::IntoSurface => {
                exchange.take(bytes, before, copies);
                os.write_words(in_surface, copies)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{span, Depth, Screen, Span};
    use crate::rect::Rect;
    use crate::surface::Surface;

    const SCREEN: Screen = Screen {
        start: 0x0800_0000,
        line: 640 * 4,
        width: 640,
        height: 480,
        depth: Depth::Bits32,
    };

    fn surface(width: u32, height: u32) -> Surface {
        Surface {
            area: 0x100,
            base: 0x0900_0000,
            width,
            height,
        }
    }

    #[test]
    fn a_rectangle_lies_on_the_screen_and_in_its_window_s_surface_in_whole_pixels() {
        // A window showing 200 by 100 pixels, its top left 100 pixels in and
        // 80 down, at two OS units a pixel.
        let visible = Rect::new(200, 600, 600, 800);
        let rect = Rect::new(300, 650, 401, 701);
        assert_eq!(
            span(SCREEN, surface(200, 100), visible, rect, 1),
            Some(Span {
                screen: (150, 129),
                surface: (50, 49),
                across: 51,
                down: 26,
            }),
            "a part pixel's edge takes in its pixel"
        );
    }

    #[test]
    fn what_lies_off_the_screen_or_its_surface_is_cut() {
        let visible = Rect::new(-100, 900, 300, 1000);
        let window = surface(200, 50);
        assert_eq!(
            span(SCREEN, window, visible, visible, 1),
            Some(Span {
                screen: (0, 0),
                surface: (50, 20),
                across: 150,
                down: 30,
            }),
            "past the screen's left and top"
        );
        assert_eq!(
            span(SCREEN, window, visible, Rect::new(-100, 900, 0, 1000), 1),
            None,
            "wholly off it"
        );
        assert_eq!(
            span(
                SCREEN,
                surface(10, 10),
                Rect::new(0, 0, 400, 400),
                Rect::new(0, 0, 400, 400),
                1
            ),
            Some(Span {
                screen: (0, 280),
                surface: (0, 0),
                across: 10,
                down: 10,
            }),
            "a surface smaller than what it shows"
        );
    }
}
