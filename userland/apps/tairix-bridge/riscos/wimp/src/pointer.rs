//! `*Pointer`: the pointer on in the Window Manager's arrow, or off. The
//! arrow is a four-colour sprite at the standard resolution, kept in the
//! module's workspace and set into shape 1 as `OS_SpriteOp` 36 sets a
//! sprite: scaled to the screen's pixels, its palette the pointer's colours,
//! and the shape selected, following the mouse.

use alloc::vec::Vec;

use tairix_image::{
    encode_sprite_area, sprite_area, IndexDepth, Picture, Rgba8, SpriteInput, SpriteMode,
    SpriteName, SpritePalette, STANDARD_SPRITE_EIG,
};
use tairix_riscos_kernel::byte::SELECT_POINTER;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{BYTE, SPRITE_OP};
use tairix_riscos_kernel::swi::X;

use crate::messages::BAD_POINTER;

/// The arrow, a row a line from the top, its tip the active point: `2` its
/// outline, `1` its fill, `.` clear.
const ARROW: [&[u8; 11]; 17] = [
    b"2..........",
    b"22.........",
    b"212........",
    b"2112.......",
    b"21112......",
    b"211112.....",
    b"2111112....",
    b"21111112...",
    b"211111112..",
    b"2111111112.",
    b"21111122222",
    b"2112112....",
    b"212.2112...",
    b"22..2112...",
    b"2....2112..",
    b".....2112..",
    b"......22...",
];

/// The arrow's palette: the pointer's colours 1 to 3 as RISC OS 5's
/// `*Pointer` sets them, cyan, dark blue and red. Colour 0 is clear in a
/// pointer, so its entry shows nowhere.
const COLOURS: [Rgba8; 4] = [
    [0, 0, 0, u8::MAX],
    [0, u8::MAX, u8::MAX, u8::MAX],
    [0, 0, 0x99, u8::MAX],
    [u8::MAX, 0, 0, u8::MAX],
];

/// The shape `*Pointer` sets and selects.
const SHAPE: u32 = 1;
/// `OS_SpriteOp` 36 on a sprite given by its address.
const SET_POINTER_BY_ADDRESS: u32 = 0x200 + 36;

/// The sprite area holding the arrow, as memory holds one: its size word
/// first. None where the host has no room for it.
pub(crate) fn arrow_area() -> Option<Vec<u8>> {
    let mut indices = Vec::new();
    indices
        .try_reserve_exact(ARROW.len() * ARROW[0].len())
        .ok()?;
    indices.extend(ARROW.iter().flat_map(|row| row.iter().map(|&b| colour(b))));
    let mut palette = Vec::new();
    palette.try_reserve_exact(COLOURS.len()).ok()?;
    palette.extend_from_slice(&COLOURS);
    let picture = Picture::indexed(
        u32::try_from(ARROW[0].len()).ok()?,
        u32::try_from(ARROW.len()).ok()?,
        IndexDepth::Two,
        palette,
        indices,
        None,
    )
    .ok()?;
    let file = encode_sprite_area(&[SpriteInput::Picture {
        name: SpriteName::new("ptr_default")?,
        mode: SpriteMode::indexed(
            IndexDepth::Two,
            (STANDARD_SPRITE_EIG, STANDARD_SPRITE_EIG),
            false,
        ),
        palette: &SpritePalette::Full,
        masked: false,
        source: &picture,
    }])
    .ok()?;
    let size = u32::try_from(file.len()).ok()?.checked_add(4)?;
    let mut area = Vec::new();
    area.try_reserve_exact(file.len() + 4).ok()?;
    area.extend_from_slice(&size.to_le_bytes());
    area.extend_from_slice(&file);
    Some(area)
}

/// The colour an [`ARROW`] character stands for.
const fn colour(art: u8) -> u8 {
    match art {
        b'1' => 1,
        b'2' => 2,
        _ => 0,
    }
}

/// `*Pointer`: on with no parameter. RISC OS 5 reads only the parameter's
/// first character: 0 turns the pointer off and 1 on, it takes a 2 and does
/// nothing with it, and refuses any other.
pub(crate) fn pointer(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let first = if regs.r[1] == 0 {
        b'1'
    } else {
        os.read_byte(regs.r[0])?
    };
    match first {
        b'0' => off(os),
        b'1' => on(os),
        b'2' => Ok(()),
        _ => Err(os.own_error(crate::own, BAD_POINTER, &[])),
    }
}

fn on(os: &mut Os<'_>) -> Result<(), Fail> {
    let area = crate::with(os, |wimp| wimp.arrow)?;
    let mut set = Regs::default();
    set.r[..4].copy_from_slice(&[SET_POINTER_BY_ADDRESS, area, area + sprite_area::LEN, SHAPE]);
    os.perform(X | SPRITE_OP, &mut set)
}

fn off(os: &mut Os<'_>) -> Result<(), Fail> {
    let mut select = Regs::default();
    select.r[0] = SELECT_POINTER.into();
    os.perform(X | BYTE, &mut select)
}

#[cfg(test)]
mod tests;
