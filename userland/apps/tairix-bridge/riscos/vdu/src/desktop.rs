//! What the Wimp reaches of a desktop screen of 256 colours or fewer
//! (`plans/RISCOS-EMULATOR.md` §9.3). Its pixels are exchanged with a copy of
//! them in direct colour, as the Wimp keeps a window's: each pixel of the
//! copy holds its colour, `&BBGGRR`, and in the byte above it its number on
//! the screen, so what was taken from the screen goes back to it as it was.
//! And one of sixteen colours has the Wimp's for its palette, whichever
//! context shows it.

use tairix_colour::Rgb;
use tairix_riscos_kernel::desktop::{Depth, DesktopScreen, WIMP_COLOURS};
use tairix_riscos_kernel::os::Os;

use crate::colourtrans::matching::{search, Loadings, Look};
use crate::command::{area_of, cells};
use crate::palette::EIGHT_BIT_COLOURS;
use crate::select::desktop_selector;
use crate::state::{read, Vdu};

/// The Wimp's colours made `colours`, each `&BBGGRR00`: the palette of every
/// desktop of sixteen colours, those shown already included, and what
/// ColourTrans matches against on one from here on.
pub fn set_colours(os: &mut Os<'_>, colours: &[u32; WIMP_COLOURS]) {
    os.set_desktop_colours(Some(*colours));
    let recolour = |vdu: &mut Vdu| {
        if matches!(vdu.screen.desktop, Some((_, Depth::Bits4))) {
            vdu.palette.set_colours(&vdu.screen.format, colours);
        }
    };
    let _ = read(os, |vdu, _| recolour(vdu));
    os.each_desktop_holder::<Vdu>(recolour);
    crate::colourtrans::make_stale(os);
}

/// The bytes from a line of `screen`, shown at `depth`, to the next.
#[must_use]
pub const fn line_bytes(screen: DesktopScreen, depth: Depth) -> u32 {
    crate::mode::line_bytes(screen.width, depth.log2_bpp())
}

/// The pixels across and down of the command window a program the desktop
/// starts is given over `screen`: none on a screen too small for one.
#[must_use]
pub fn command_window(screen: DesktopScreen) -> Option<(u32, u32)> {
    let format = desktop_selector(screen, Depth::default()).format()?;
    let area = area_of(&format, cells(&format)?);
    Some((area.width, area.height))
}

/// The bits of a copy its colour takes.
const COLOUR: u32 = 0x00FF_FFFF;
/// Where a copy's number lies.
const NUMBER_SHIFT: u32 = 24;
/// The colours last matched, remembered: a slot for each value of a colour's
/// bytes folded together.
const REMEMBERED: usize = 256;

/// The colours the screen's pixel numbers show.
pub struct Exchange {
    log2_bpp: u32,
    colours: [Rgb; EIGHT_BIT_COLOURS],
    /// Each number's copy.
    copies: [u32; EIGHT_BIT_COLOURS],
    matched: [Option<(u32, u8)>; REMEMBERED],
}

impl Exchange {
    /// The current context's screen's as it shows them now; none for one
    /// whose pixels are their own colours.
    pub fn with_screen(os: &mut Os<'_>) -> Option<Self> {
        read(os, |vdu, _| {
            let log2_bpp = vdu.screen.format.log2_bpp();
            (log2_bpp <= 3).then(|| Self::of(log2_bpp, |number| vdu.palette.shown(number)))
        })
        .flatten()
    }

    fn of(log2_bpp: u32, shown: impl Fn(u32) -> Rgb) -> Self {
        let mut colours = [Rgb::new(0, 0, 0); EIGHT_BIT_COLOURS];
        let mut copies = [0; EIGHT_BIT_COLOURS];
        for ((colour, copy), number) in colours.iter_mut().zip(&mut copies).zip(0..) {
            *colour = shown(number);
            *copy = number << NUMBER_SHIFT | word(*colour);
        }
        Self {
            log2_bpp,
            colours,
            copies,
            matched: [None; REMEMBERED],
        }
    }

    /// The numbers the screen's pixels take.
    const fn count(&self) -> usize {
        1 << (1 << self.log2_bpp)
    }

    /// Where pixel `n` of a run of bytes lies: its byte and its shift there,
    /// the first in the lowest bits.
    const fn place(&self, n: u32) -> (usize, u32) {
        let bit = n << self.log2_bpp;
        ((bit / 8) as usize, bit % 8)
    }

    /// The pixels of `bytes`, a run of the screen's, copied to `copies` from
    /// the `first`.
    pub fn take(&self, bytes: &[u8], first: u32, copies: &mut [u32]) {
        let number = u8::try_from(self.count() - 1).unwrap_or(u8::MAX);
        for (n, copy) in (first..).zip(copies) {
            let (at, shift) = self.place(n);
            let pixel = bytes.get(at).copied().unwrap_or(0) >> shift & number;
            *copy = self.copies[usize::from(pixel)];
        }
    }

    /// `copies` put back as the pixels of `bytes`, a run of the screen's,
    /// from the `first`, the others left as they are: each the number it was
    /// taken from while that still shows its colour, else the number whose
    /// colour is nearest.
    pub fn put(&mut self, copies: &[u32], bytes: &mut [u8], first: u32) {
        let count = self.count();
        let number = u8::try_from(count - 1).unwrap_or(u8::MAX);
        for (n, &copy) in (first..).zip(copies) {
            let [.., was] = copy.to_le_bytes();
            let held = usize::from(was) < count && self.copies[usize::from(was)] == copy;
            let pixel = if held {
                was
            } else {
                self.nearest(copy & COLOUR)
            };
            let (at, shift) = self.place(n);
            if let Some(byte) = bytes.get_mut(at) {
                *byte = *byte & !(number << shift) | pixel << shift;
            }
        }
    }

    fn nearest(&mut self, colour: u32) -> u8 {
        let [red, green, blue, _] = colour.to_le_bytes();
        let count = self.count();
        let slot = &mut self.matched[usize::from(red ^ green ^ blue)];
        if let Some((_, number)) = slot.filter(|&(matched, _)| matched == colour) {
            return number;
        }
        let wanted = Rgb::new(red, green, blue);
        let colours = &self.colours[..count];
        let found = search(colours, wanted, Loadings::DEFAULT, Look::Nearest);
        let [number, ..] = found.to_le_bytes();
        *slot = Some((colour, number));
        number
    }
}

/// `colour` as a copy holds it.
const fn word(colour: Rgb) -> u32 {
    u32::from_le_bytes([colour.r, colour.g, colour.b, 0])
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use tairix_vdu::palette::default_256;

    use super::*;

    fn default_palette() -> Exchange {
        Exchange::of(3, |number| {
            let [r, g, b] = default_256(u8::try_from(number).expect("a pixel"));
            Rgb::new(r, g, b)
        })
    }

    /// Sixteen greys, which numbers past them are not among.
    fn greys() -> Exchange {
        Exchange::of(2, |number| {
            let level = u8::try_from(number % 16 * 17).expect("a level");
            Rgb::new(level, level, level)
        })
    }

    fn taken(exchange: &Exchange, bytes: &[u8]) -> Vec<u32> {
        let mut copies = alloc::vec![0; (bytes.len() * 8) >> exchange.log2_bpp];
        exchange.take(bytes, 0, &mut copies);
        copies
    }

    fn put(exchange: &mut Exchange, copies: &[u32]) -> Vec<u8> {
        let mut bytes = alloc::vec![0; (copies.len() << exchange.log2_bpp).div_ceil(8)];
        exchange.put(copies, &mut bytes, 0);
        bytes
    }

    #[test]
    fn a_copy_shows_each_pixel_s_colour_and_goes_back_as_the_pixel_it_was() {
        let mut exchange = default_palette();
        let pixels: Vec<u8> = (0..=u8::MAX).collect();
        let copies = taken(&exchange, &pixels);
        for (&pixel, &copy) in pixels.iter().zip(&copies) {
            let [red, green, blue, _] = copy.to_le_bytes();
            assert_eq!([red, green, blue], default_256(pixel), "{pixel}");
        }
        assert_eq!(put(&mut exchange, &copies), pixels);
    }

    #[test]
    fn two_pixels_a_byte_the_left_one_lowest_are_exchanged_from_any_of_them() {
        let mut exchange = greys();
        let bytes = [0x10, 0x32, 0xFE];
        let levels: Vec<u32> = taken(&exchange, &bytes)
            .iter()
            .map(|copy| copy & 0xFF)
            .collect();
        assert_eq!(levels, [0, 17, 34, 51, 14 * 17, 255]);
        let mut copies = [0; 3];
        exchange.take(&bytes, 1, &mut copies);
        assert_eq!(copies.map(|copy| copy >> 24), [1, 2, 3], "from the second");
        let mut onto = [0xAA; 3];
        exchange.put(&copies, &mut onto, 1);
        assert_eq!(onto, [0x1A, 0x32, 0xAA], "its neighbours as they were");
    }

    #[test]
    fn numbers_of_one_colour_go_back_each_as_its_own() {
        let mut exchange = Exchange::of(3, |number| Rgb::new(0, 0, u8::from(number > 9)));
        let pixels = [3, 200, 9, 10, 0, 255];
        let copies = taken(&exchange, &pixels);
        assert_eq!(put(&mut exchange, &copies), pixels);
    }

    #[test]
    fn what_the_screen_did_not_draw_goes_to_it_as_the_nearest_colour() {
        let mut exchange = default_palette();
        // Direct colours, no number with them: two that share a slot of what
        // is remembered, each asked for twice over.
        let colours = [0x00_12_34_56, 0x00_56_34_12, 0x00_FF_FF_FF, 0];
        let copies: Vec<u32> = colours.iter().chain(&colours).copied().collect();
        let found = put(&mut exchange, &copies);
        for (&copy, &pixel) in copies.iter().zip(&found) {
            let [red, green, blue, _] = copy.to_le_bytes();
            let error = |number: u8| {
                let [r, g, b] = default_256(number);
                Loadings::DEFAULT.error(Rgb::new(r, g, b), Rgb::new(red, green, blue))
            };
            let least = (0..=u8::MAX).map(error).min();
            assert_eq!(Some(error(pixel)), least, "{copy:#010X} as {pixel}");
        }
        assert_eq!(found[..4], found[4..]);
    }

    /// A window drawn at one depth and shown again at a lesser: its numbers
    /// name none of the screen's.
    #[test]
    fn a_number_the_screen_has_not_got_goes_back_as_its_colour() {
        let deeper = default_palette();
        let white = taken(&deeper, &[0xFF]);
        assert_eq!(put(&mut greys(), &white), [15]);
    }

    #[test]
    fn a_pixel_whose_colour_changed_since_goes_back_as_its_colour() {
        let before = Exchange::of(3, |number| Rgb::new(u8::from(number == 7) * 255, 0, 0));
        let mut after = Exchange::of(3, |number| Rgb::new(u8::from(number == 90) * 255, 0, 0));
        let copies = taken(&before, &[7]);
        assert_eq!(put(&mut after, &copies), [90]);
    }
}
