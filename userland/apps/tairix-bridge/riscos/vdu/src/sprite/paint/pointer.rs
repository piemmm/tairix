//! `OS_SpriteOp` 36: a pointer shape made from a sprite of 256 colours or
//! fewer, its pixels turned into the pointer's four colours by a translation
//! table, or without one a four-colour sprite's taken as they are and any
//! other's clear, scaled by the factors given or by the eigen factors of the
//! sprite and the screen, and cut to the pointer's 32 by 32 from the top
//! left, its rows sampled from the bottom as a scaled plot's are. As in RISC
//! OS 5, no mask clears a pixel, a sprite with a one-bit or old-format mask
//! and no left wastage takes its first clear pixel, a row at a time from the
//! top left, as the active point in place of R4 and R5, and an active point
//! outside the cut image defines no shape, R3 selecting the shape all the
//! same, as `OS_Byte` 106 selects one, linked to the mouse. The sprite's
//! palette gives the pointer's three colours: its entries 1 to 3, or with a
//! table the entries the table turns into them.

use tairix_colour::Rgb;
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use super::super::format::Pixels;
use super::super::header::Sprite;
use super::super::NO_DEEP_PALETTE;
use super::source::{Source, Transparency};
use super::Scale;
use crate::display::POINTER_COLOURS;
use crate::mode::MOST_EIG;
use crate::palette::{self, kind};
use crate::pointer::{Shape, MOST_HEIGHT, MOST_WIDTH, PIXELS_PER_BYTE};
use crate::state::{self, with};

/// R3's bits: the shape, then what to leave alone.
const SHAPE_NUMBER: u32 = 0xF;
const KEEP_IMAGE: u32 = 0x10;
const KEEP_PALETTE: u32 = 0x20;
const KEEP_SELECTION: u32 = 0x40;

/// `OS_SpriteOp` 36: pointer shape R3 made from the sprite, its active point
/// R4 and R5 in the sprite's pixels from its top left, R6's scale factors and
/// R7's table.
pub(crate) fn set_pointer(os: &mut Os<'_>, sprite: &Sprite, regs: &Regs) -> Result<(), Fail> {
    let [_, _, _, flags, active_x, active_y, scale, table, ..] = regs.r;
    let number = flags & SHAPE_NUMBER;
    let source = Source::read(os, sprite)?;
    if !source.pixels.paletted() {
        return Err(os.error(NO_DEEP_PALETTE));
    }
    let entries = 1usize << source.pixels.bits();
    let table = if table == 0 {
        None
    } else {
        Some(os.read_vec(table, entries)?)
    };
    let pointer_depth = source.pixels.bits() == u8::BITS / PIXELS_PER_BYTE;
    let colour = |pixel: u32| match &table {
        Some(table) => table.get(pixel as usize).map_or(0, |&b| u32::from(b) & 3),
        None if pointer_depth => pixel,
        None => 0,
    };
    if flags & KEEP_IMAGE == 0 && (1..=4).contains(&number) {
        let scale = if scale == 0 {
            default_scale(os, &source.pixels)?
        } else {
            match Scale::read(os, scale)? {
                Some(scale) => scale,
                None => return Ok(()),
            }
        };
        let keyed = source.transparency == Transparency::Binary && source.first_bit == 0;
        let active = keyed
            .then(|| {
                first_clear(source.width, source.height, |column, row| {
                    source.alpha(column, row) == 0
                })
            })
            .flatten()
            .unwrap_or((active_x, active_y));
        let pixel = |column: u32, row: u32| colour(source.colour(column, row));
        let size = scale.size(source.width, source.height);
        if let Some(shape) = image(size, scale, source.height, pixel, active) {
            with(os, |vdu, _| {
                vdu.pointer.define(number.to_le_bytes()[0], shape);
                Ok(())
            })?;
        }
    }
    if flags & KEEP_PALETTE == 0 {
        for logical in 1..=POINTER_COLOURS {
            let index = match &table {
                Some(table) => table.iter().position(|&b| b == logical),
                None => Some(usize::from(logical)),
            };
            let Some(&word) = index.and_then(|i| source.palette.get(i)) else {
                continue;
            };
            let [r, g, b] = Rgb::from_riscos_word(word).to_array();
            palette::write_through(os, logical, kind::POINTER.to_le_bytes()[0], [r, g, b])?;
        }
    }
    if flags & KEEP_SELECTION == 0 && (1..=4).contains(&number) {
        state::with(os, |vdu, os| {
            vdu.pointer
                .select(number.to_le_bytes()[0], || os.mouse_position());
            Ok(())
        })?;
    }
    Ok(())
}

/// The factors the eigen factors of the sprite and the screen give: a pixel
/// of the sprite as many of the screen's as its OS units cover.
fn default_scale(os: &mut Os<'_>, pixels: &Pixels) -> Result<Scale, Fail> {
    let (screen_x, screen_y) = state::with(os, |vdu, _| {
        Ok((vdu.format().x_eig(), vdu.format().y_eig()))
    })?;
    let (eig_x, eig_y) = pixels.shown.eig;
    let factor = |sprite_eig: u32, screen_eig: u32| {
        (
            1u32 << sprite_eig.min(MOST_EIG),
            1u32 << screen_eig.min(MOST_EIG),
        )
    };
    let (mul_x, div_x) = factor(eig_x, screen_x);
    let (mul_y, div_y) = factor(eig_y, screen_y);
    // Each factor a power of two, none is nought.
    Ok(Scale::of((mul_x, mul_y), (div_x, div_y)).unwrap_or(Scale::UNIT))
}

/// The first pixel `clear` holds for in a sprite of `width` by `height`, a
/// row at a time from the top left.
fn first_clear(width: u32, height: u32, clear: impl Fn(u32, u32) -> bool) -> Option<(u32, u32)> {
    (0..height).find_map(|row| {
        (0..width)
            .find(|&column| clear(column, row))
            .map(|column| (column, row))
    })
}

/// The pointer image of `size` pixels scaled by `scale` from a sprite of
/// `rows` rows, cut to 32 by 32, each pixel the pointer colour `pixel` gives
/// its source pixel (a column and a row from the top); its active point
/// `active` in the sprite's pixels. None where that point falls outside the
/// image, for which RISC OS 5 defines no shape.
fn image(
    size: (u32, u32),
    scale: Scale,
    rows: u32,
    pixel: impl Fn(u32, u32) -> u32,
    active: (u32, u32),
) -> Option<Shape> {
    let (width, height) = (
        size.0.min(u32::from(MOST_WIDTH) * PIXELS_PER_BYTE),
        size.1.min(u32::from(MOST_HEIGHT)),
    );
    // An offset from the top left scales as an extent does.
    let (ax, ay) = scale.size(active.0, active.1);
    if ax >= width || ay >= height {
        return None;
    }
    let bytes = width.div_ceil(PIXELS_PER_BYTE);
    let mut data = alloc::vec![0u8; (bytes * height) as usize];
    for j in 0..height {
        // Rows are sampled from the bottom, as a scaled plot samples them.
        let up = size.1 - 1 - j;
        let row = scale.rows_taken(rows, up, up).start;
        for i in 0..width {
            let at = (j * bytes + i / PIXELS_PER_BYTE) as usize;
            if let Some(byte) = data.get_mut(at) {
                let colour = pixel(scale.column(i), row) & 3;
                *byte |= (colour << (2 * (i % PIXELS_PER_BYTE))).to_le_bytes()[0];
            }
        }
    }
    Some(Shape {
        width: u8::try_from(bytes).ok()?,
        height: u8::try_from(height).ok()?,
        active: (u8::try_from(ax).ok()?, u8::try_from(ay).ok()?),
        data,
    })
}

#[cfg(test)]
mod tests;
