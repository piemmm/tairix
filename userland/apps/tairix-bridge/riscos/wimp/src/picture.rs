//! Pictures the desktop shows apart from any window
//! (`plans/RISCOS-EMULATOR.md` §9.6, §9.8): an icon on the bar, a sprite or
//! an object dragged. Each is drawn in its task's context into a sprite of
//! its own, over one ground and then over another, so that what of it covers
//! them, and how far, is known.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::Depth;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::SPRITE_OP;
use tairix_riscos_kernel::swi::sprite_op::{BY_POINTER, SWITCH_TO_SPRITE};
use tairix_riscos_kernel::swi::X;
use tairix_riscos_vdu::desktop::{line_bytes, Exchange};

use crate::icon::Icon;
use crate::rect::Rect;
use crate::render::{self, Place};
use crate::surface::{self, PIXELS_AT, SPRITE_AT};

/// White as a pixel of a sprite of every colour.
const WHITE: u32 = 0x00FF_FFFF;

/// A sprite a picture is drawn in.
#[derive(Clone, Copy)]
struct Canvas {
    /// Its dynamic area's number and base.
    area: u32,
    base: u32,
    width: u32,
    height: u32,
    depth: Depth,
}

/// `icon`, `frame` of its place `size` pixels across and down, each
/// `&AARRGGBB` with its colour premultiplied, the top row first. Its sprites
/// are those of sprite area `area` where its data names none.
pub(crate) fn of_icon(
    os: &mut Os<'_>,
    icon: &Icon,
    area: u32,
    frame: Rect,
    size: [u32; 2],
) -> Result<Vec<u32>, Fail> {
    let offset = (-frame.x0, -frame.y0);
    let clip = frame.moved(offset.0, offset.1);
    drawn(os, size, None, &mut |os, ground| {
        let place = Place {
            area,
            offset,
            work_area: Some(ground),
        };
        render::plot(os, icon, &place, None, clip)
    })
}

/// What `draw` draws from the bottom left of a sprite of `size` pixels, in
/// as many colours as its task sees the desktop in: as [`of_icon`] gives it.
pub(crate) fn of_drawing(
    os: &mut Os<'_>,
    size: [u32; 2],
    draw: &mut dyn FnMut(&mut Os<'_>) -> Result<(), Fail>,
) -> Result<Vec<u32>, Fail> {
    // Its colours, while they are still output's.
    let colours = Exchange::with_screen(os);
    drawn(os, size, colours.as_ref(), &mut |os, _| draw(os))
}

/// What `draw` draws in a sprite of `size` pixels, given the ground it is
/// drawn on, `&BBGGRR00`: numbers of `colours` where there are any.
fn drawn(
    os: &mut Os<'_>,
    [width, height]: [u32; 2],
    colours: Option<&Exchange>,
    draw: &mut dyn FnMut(&mut Os<'_>, u32) -> Result<(), Fail>,
) -> Result<Vec<u32>, Fail> {
    let depth = colours.map_or(Depth::Bits32, |_| os.desktop_depth());
    let bytes = height
        .checked_mul(line_bytes(width, depth))
        .and_then(|bytes| bytes.checked_add(PIXELS_AT))
        .ok_or_else(|| os.no_memory())?;
    let (area, base) = surface::claim(os, bytes)?;
    let canvas = Canvas {
        area,
        base,
        width,
        height,
        depth,
    };
    let pixels = canvas.over_both(os, colours, draw);
    let released = surface::give_back(os, canvas.area);
    let pixels = pixels?;
    released?;
    Ok(pixels)
}

impl Canvas {
    fn over_both(
        self,
        os: &mut Os<'_>,
        colours: Option<&Exchange>,
        draw: &mut dyn FnMut(&mut Os<'_>, u32) -> Result<(), Fail>,
    ) -> Result<Vec<u32>, Fail> {
        let count = (self.width * self.height) as usize;
        let (mut pixels, mut others) = (Vec::new(), Vec::new());
        if pixels.try_reserve_exact(count).is_err() || others.try_reserve_exact(count).is_err() {
            return Err(os.no_memory());
        }
        let eig = os.desktop_screen().eig;
        let size = [self.width, self.height];
        surface::write_sprite(os, self.base, size, self.depth, eig)?;
        let words = self.height * line_bytes(self.width, self.depth) / 4;
        // Black and white, or the first and the last of the numbers.
        let last = colours.map_or(WHITE, |_| u32::MAX);
        for (held, ground) in [(&mut pixels, 0), (&mut others, last)] {
            surface::lay(os, self.base + PIXELS_AT, words, ground)?;
            self.switched(os, |os| draw(os, ground << 8))?;
            held.resize(count, 0);
            self.read(os, colours, held)?;
        }
        for (pixel, other) in pixels.iter_mut().zip(&others) {
            *pixel = match colours {
                None => covered(*pixel, *other),
                Some(_) if *pixel == *other => covered(*pixel, *pixel),
                Some(_) => 0,
            };
        }
        Ok(pixels)
    }

    /// `draw` done with output switched to it, and output put back.
    fn switched(
        self,
        os: &mut Os<'_>,
        draw: impl FnOnce(&mut Os<'_>) -> Result<(), Fail>,
    ) -> Result<(), Fail> {
        let mut switch = Regs::default();
        switch.r[..4].copy_from_slice(&[
            BY_POINTER | SWITCH_TO_SPRITE,
            self.base,
            self.base + SPRITE_AT,
            0,
        ]);
        os.perform(X | SPRITE_OP, &mut switch)?;
        let mut back = Regs::default();
        back.r[..4].copy_from_slice(&switch.r[..4]);
        let drawn = draw(os);
        let restored = os.perform(X | SPRITE_OP, &mut back);
        drawn?;
        restored
    }

    /// Its pixels' colours, `&BBGGRR`, each with its number above it where
    /// they are numbers of `colours`.
    fn read(
        self,
        os: &mut Os<'_>,
        colours: Option<&Exchange>,
        pixels: &mut [u32],
    ) -> Result<(), Fail> {
        let at = self.base + PIXELS_AT;
        let Some(colours) = colours else {
            return os.read_words(at, pixels);
        };
        let line = line_bytes(self.width, self.depth);
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(line as usize).is_err() {
            return Err(os.no_memory());
        }
        bytes.resize(line as usize, 0);
        for (row, pixels) in (0..).zip(pixels.chunks_exact_mut(self.width as usize)) {
            os.read_bytes(at + row * line, &mut bytes)?;
            colours.take(&bytes, 0, pixels);
        }
        Ok(())
    }
}

/// What a pixel drawn over black and over white is: `&AARRGGBB`, its colour
/// premultiplied by the coverage the two grounds tell apart.
fn covered(black: u32, white: u32) -> u32 {
    let [br, bg, bb, _] = black.to_le_bytes();
    let [wr, wg, wb, _] = white.to_le_bytes();
    let through = wr
        .saturating_sub(br)
        .max(wg.saturating_sub(bg))
        .max(wb.saturating_sub(bb));
    let alpha = u8::MAX - through;
    u32::from_be_bytes([alpha, br.min(alpha), bg.min(alpha), bb.min(alpha)])
}
