//! `*Pointer`: the pointer on in the pools' arrow, or off. The arrow is the
//! sprite `ptr_default`, found in the pools in the order the sprite
//! precedence sets, the ROM pool holding the module's own: a four-colour
//! sprite at the standard resolution, set into shape 1 as `OS_SpriteOp` 36
//! sets a sprite, scaled to the screen's pixels, its palette the pointer's
//! colours, and the shape selected, following the mouse. An icon's `P`
//! validation command sets its own sprite so while the pointer is over it.

use alloc::vec::Vec;

use tairix_image::{
    encode_sprite_area, IndexDepth, Picture, Rgba8, SpriteInput, SpriteMode, SpriteName,
    SpritePalette, STANDARD_SPRITE_EIG,
};
use tairix_riscos_kernel::byte::SELECT_POINTER;
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::os::{BYTE, SPRITE_OP};
use tairix_riscos_kernel::swi::sprite_op::BY_NAME;
use tairix_riscos_kernel::swi::X;

use crate::messages::BAD_POINTER;
use crate::validation::PointerShape;

/// The arrow, a row a line from the top, its tip the active point: `2` its
/// outline, `1` its fill, `.` clear.
const ARROW_ART: [&[u8; 11]; 17] = [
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

/// The arrow's name in the pools.
const ARROW: &str = "ptr_default";
/// The shape `*Pointer` sets and selects.
const SHAPE: u32 = 1;
/// `OS_SpriteOp`'s reason setting the pointer from a sprite.
const SET_POINTER: u32 = 36;

/// The sprite area holding the arrow, as memory holds one: its size word
/// first. None where the host has no room for it.
pub(crate) fn arrow_area() -> Option<Vec<u8>> {
    let mut indices = Vec::new();
    indices
        .try_reserve_exact(ARROW_ART.len() * ARROW_ART[0].len())
        .ok()?;
    indices.extend(
        ARROW_ART
            .iter()
            .flat_map(|row| row.iter().map(|&b| colour(b))),
    );
    let mut palette = Vec::new();
    palette.try_reserve_exact(COLOURS.len()).ok()?;
    palette.extend_from_slice(&COLOURS);
    let picture = Picture::indexed(
        u32::try_from(ARROW_ART[0].len()).ok()?,
        u32::try_from(ARROW_ART.len()).ok()?,
        IndexDepth::Two,
        palette,
        indices,
        None,
    )
    .ok()?;
    let file = encode_sprite_area(&[SpriteInput::Picture {
        name: SpriteName::new(ARROW)?,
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

/// The colour an [`ARROW_ART`] character stands for.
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
    shaped(os, ARROW.as_bytes(), (0, 0))
}

/// The pointer on, in the arrow and its colours, on a desktop just shown, as
/// RISC OS's has it: as it was where the pools hold no arrow.
pub(crate) fn on_desktop(os: &mut Os<'_>) -> Result<(), Fail> {
    match on(os) {
        Ok(()) | Err(Fail::Error(_)) => Ok(()),
        Err(unwind) => Err(unwind),
    }
}

/// The pools' sprite `name` set into shape 1 with its pixel `active` the
/// active point, as `*Pointer` sets the arrow, and selected.
fn shaped(os: &mut Os<'_>, name: &[u8], (x, y): (u32, u32)) -> Result<(), Fail> {
    os.with_text(name, 0, |os, name| {
        let area = crate::pool::holding(os, name)?;
        let mut set = Regs::default();
        set.r[..6].copy_from_slice(&[BY_NAME | SET_POINTER, area, name, SHAPE, x, y]);
        os.perform(X | SPRITE_OP, &mut set)
    })
}

/// The pointer now over `over` — a window and its icon, none for none of
/// the session's — shaped as the icon's `P` validation command asks, or the
/// arrow given back once a shape so set is asked for no longer, as genuine
/// RISC OS 5.30 shapes it. A sprite the pools do not hold leaves the pointer
/// as it was. The icon's validation is in its task's memory, so this is done
/// in that task's poll, by which time the pointer may be elsewhere.
pub(crate) fn follow(os: &mut Os<'_>, over: Option<(u32, u32)>) -> Result<(), Fail> {
    if crate::with(os, |wimp| wimp.input.under())? != over {
        return Ok(());
    }
    let asked = match over {
        Some((window, icon)) => asked(os, window, icon)?,
        None => None,
    };
    let was_shaped = crate::with(os, |wimp| wimp.input.set_shaped(asked.is_some()))?;
    match asked {
        Some(shape) => match shaped(os, &shape.sprite, shape.active) {
            Ok(()) | Err(Fail::Error(_)) => Ok(()),
            Err(unwind) => Err(unwind),
        },
        None if was_shaped => on_desktop(os),
        None => Ok(()),
    }
}

/// What icon `icon` of window `window` asks of the pointer with a `P`
/// command.
fn asked(os: &mut Os<'_>, window: u32, icon: u32) -> Result<Option<PointerShape>, Fail> {
    let held = crate::with(os, |wimp| wimp.windows.get(window)?.icon(icon))?;
    match held {
        Some(held) => Ok(crate::validation::of_icon(os, &held)?.pointer),
        None => Ok(None),
    }
}

fn off(os: &mut Os<'_>) -> Result<(), Fail> {
    let mut select = Regs::default();
    select.r[0] = SELECT_POINTER.into();
    os.perform(X | BYTE, &mut select)
}

#[cfg(test)]
mod tests;
