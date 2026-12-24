//! What a machine's video hardware reads of the drivers and writes back
//! into them (`plans/RISCOS-EMULATOR.md` §12): where the drivers place the
//! screen shown, how often they have told the hardware each thing it holds,
//! the screen's geometry, and the palette its colour registers set, which is
//! the one palette `VDU 19` sets too.

use tairix_riscos_kernel::os::Os;

pub use crate::palette::{Colour, COLOUR_REGISTERS};
use crate::state::read;

/// Where the drivers place the screen shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    /// The bytes of screen memory.
    pub size: u32,
    /// Where the screen shown starts, from screen memory's first byte.
    pub start: u32,
}

/// How often the drivers have told the video hardware each thing it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    /// Where the screen shown starts.
    pub placed: u32,
    /// Where the screen's memory lies.
    pub laid_out: u32,
    /// The pointer's shape.
    pub pointer: u32,
    /// Each colour register, by [`Colour::index`].
    pub colours: [u32; COLOUR_REGISTERS],
}

/// How the screen's lines lie in its memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Pixels a line holds in memory.
    pub width: u32,
    /// Lines.
    pub height: u32,
    /// Bytes a line takes.
    pub line_length: u32,
    /// A pixel's bits, as a power of two.
    pub log2_bpp: u32,
    /// Each pixel's copies across as the display shows it.
    pub doubling: u32,
}

/// Where the drivers place the screen shown.
pub fn placed(os: &mut Os<'_>) -> Option<Placed> {
    read(os, |vdu, _| Placed {
        size: vdu.screen.size,
        start: vdu.screen.display_start,
    })
}

/// How often the drivers have told the video hardware each thing it holds.
pub fn counts(os: &mut Os<'_>) -> Option<Counts> {
    read(os, |vdu, _| Counts {
        placed: vdu.screen.programmed,
        laid_out: vdu.screen.laid_out,
        pointer: vdu.pointer.programmed,
        colours: vdu.palette.times_set(),
    })
}

/// Whether a vertical sync the hardware has made waits for the guest to
/// take its interrupt.
pub fn sync_waiting(os: &mut Os<'_>) -> bool {
    read(os, |vdu, _| vdu.frames.waiting()).unwrap_or(false)
}

/// The screen's geometry.
pub fn geometry(os: &mut Os<'_>) -> Option<Geometry> {
    read(os, |vdu, _| {
        let f = &vdu.screen.format;
        Geometry {
            width: f.width(),
            height: f.height(),
            line_length: f.line_length(),
            log2_bpp: f.log2_bpp(),
            doubling: f.doubling(),
        }
    })
}

/// Each colour register's `&BBGGRRxx` word as the screen shows it now, by
/// [`Colour::index`]: none for a palette register no colour of the mode
/// reads.
pub fn colour_words(os: &mut Os<'_>) -> Option<[Option<u32>; COLOUR_REGISTERS]> {
    read(os, |vdu, _| {
        let format = vdu.screen.format;
        vdu.palette.register_words(&format)
    })
}

/// Sets what `colour`'s register shows, `word` an `&BBGGRRxx` colour in
/// both flash states, its low byte all ones for supremacy.
pub fn set_colour(os: &mut Os<'_>, colour: Colour, word: u32) {
    let _ = read(os, |vdu, _| {
        let format = vdu.screen.format;
        vdu.palette.set_register(&format, colour, word);
    });
}

/// `work` done with each pixel value's colour as `&RRGGBB`, in the flash
/// state showing, and the session to read the screen's memory through.
pub fn with_colours<R>(
    os: &mut Os<'_>,
    work: impl FnOnce(&dyn Fn(u32) -> u32, &mut Os<'_>) -> R,
) -> Option<R> {
    read(os, |vdu, os| {
        let palette = &vdu.palette;
        work(&|pixel| crate::display::rgb(palette.shown(pixel)), os)
    })
}
