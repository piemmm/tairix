//! `DragASprite` and `DragAnObject` (`plans/RISCOS-EMULATOR.md` §9.6): a box
//! dragged that shows as a sprite, or as what its task's own code draws, as
//! genuine RISC OS 5.30 was probed giving them. What shows is put in the box
//! as asked and is what stays within the drag's limits, half seen through
//! with a soft shadow or solid with a hard one; its task is told where the
//! box itself was let go. The box is marked out where nothing can be drawn
//! in it, or no more than the desktop shows of a drag.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::drag::DRAG_PICTURE_MOST;
use tairix_riscos_kernel::memory::layout::STACK_LIMIT_ABOVE;
use tairix_riscos_kernel::memory::Bits;
use tairix_riscos_kernel::module::{Builtin, Swis, SWI_OUT_OF_RANGE};
use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::swi::{chunk, drag_a_sprite, drag_an_object, X};

use crate::drag::{self, Keeps, Picture};
use crate::filter::Routine;
use crate::icon::{flag as icon_flag, Icon};
use crate::rect::Rect;

/// Both modules' SWIs, in their chunks' order.
const NAMES: &[&str] = &["Start", "Stop"];

/// R0's bits.
mod flag {
    /// Where the picture lies in its box, across it and up it.
    pub(super) const ACROSS_SHIFT: u32 = 0;
    pub(super) const UP_SHIFT: u32 = 2;
    /// What the drag stays within.
    pub(super) const LIMITS_SHIFT: u32 = 4;
    /// The pointer stays there rather than the picture.
    pub(super) const POINTER: u32 = 1 << 6;
    pub(super) const SHADOW: u32 = 1 << 7;
    /// It is not seen through.
    pub(super) const SOLID: u32 = 1 << 8;
    /// `DragAnObject`'s renderer is code rather than a SWI. The next bit asks
    /// for it in SVC mode, which RISC OS 5.30 enters it in whatever it asks.
    pub(super) const FUNCTION: u32 = 1 << 16;
    /// A field's bits.
    pub(super) const FIELD: u32 = 3;
}

/// How far right and down of a picture its shadow falls, in pixels, and how
/// far a soft one spreads about that.
const SHADOW_FALLS: u32 = 4;
const SHADOW_SPREADS: u32 = 1;
/// A soft shadow's darkest, in parts of eight, and the pixels of the picture
/// each of its pixels is the shade of.
const SHADOW_EIGHTHS: u32 = 3;
const SHADED_BY: u32 = (2 * SHADOW_SPREADS + 1) * (2 * SHADOW_SPREADS + 1);

/// The module that drags sprites.
pub(crate) static DRAG_A_SPRITE: Builtin = module("DragASprite", chunk::DRAG_A_SPRITE, sprite);
/// The module that drags what a task draws.
pub(crate) static DRAG_AN_OBJECT: Builtin = module("DragAnObject", chunk::DRAG_AN_OBJECT, object);

/// The module `title`, its SWIs under that name in `chunk`.
const fn module(
    title: &'static str,
    chunk: u32,
    handler: tairix_riscos_kernel::module::SwiCode,
) -> Builtin {
    Builtin {
        title,
        help_name: None,
        help_suffix: None,
        bridge: false,
        swis: Some(Swis {
            chunk,
            prefix: title,
            names: NAMES,
            handler,
        }),
        services: None,
        commands: &[],
        init: None,
        finalise: None,
        start: None,
        routines: &[],
        leaves_frames: false,
        vectors: &[],
        resources: &[],
        code: None,
    }
}

fn sprite(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match chunk::DRAG_A_SPRITE + offset {
        drag_a_sprite::START => start(os, regs, sprite_drawn),
        drag_a_sprite::STOP => drag::cancel(os),
        _ => Err(os.error_with(SWI_OUT_OF_RANGE, &[DRAG_A_SPRITE.title.as_bytes()])),
    }
}

fn object(os: &mut Os<'_>, offset: u32, regs: &mut Regs) -> Result<(), Fail> {
    match chunk::DRAG_AN_OBJECT + offset {
        drag_an_object::START => start(os, regs, object_drawn),
        drag_an_object::STOP => drag::cancel(os),
        _ => Err(os.error_with(SWI_OUT_OF_RANGE, &[DRAG_AN_OBJECT.title.as_bytes()])),
    }
}

/// What shows in a box: its size in OS units, and its picture where it could
/// be drawn.
struct Drawn {
    size: (i32, i32),
    picture: Option<Pixels>,
}

/// Pixels as [`crate::picture`] gives them, and how many there are across and
/// down.
struct Pixels {
    pixels: Vec<u32>,
    size: [u32; 2],
}

/// Draws what the registers of a start have show in its box: none for what is
/// not there.
type Draw = fn(&mut Os<'_>, &Regs, [i32; 4]) -> Result<Option<Drawn>, Fail>;

/// A drag begun with R0's flags of the box at R3, `draw` drawing what shows
/// in it.
fn start(os: &mut Os<'_>, regs: &Regs, draw: Draw) -> Result<(), Fail> {
    let Some(task) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let flags = regs.r[0];
    let rect = drag::coords(drag::words(os, regs.r[3])?);
    let pixel = 1_i32 << os.desktop_screen().eig;
    let (kept, picture) = match draw(os, regs, rect)? {
        None => (rect, None),
        Some(Drawn { size, picture }) => {
            let x = placed(flags >> flag::ACROSS_SHIFT, (rect[0], rect[2]), size.0);
            let y = placed(flags >> flag::UP_SHIFT, (rect[1], rect[3]), size.1);
            let solid = flags & flag::SOLID != 0;
            let shadow = flags & flag::SHADOW != 0;
            let picture = picture.and_then(|picture| finished(&picture, solid, shadow));
            ([x, y, x + size.0, y + size.1], picture)
        }
    };
    let within = limits(os, regs, kept)?;
    let keeps = if flags & flag::POINTER == 0 {
        Keeps::Box { rect: kept, within }
    } else {
        let [x0, y0, x1, y1] = within;
        Keeps::Pointer([x0, y0, x1 - pixel, y1 - pixel])
    };
    // Half a pixel in, it shows from the pixel its bottom left is in.
    let shown = if picture.is_some() {
        let [x0, y0, x1, y1] = kept;
        let (across, up) = (x0 & (pixel - 1), y0 & (pixel - 1));
        [x0 - across, y0 - up, x1 - across, y1 - up]
    } else {
        kept
    };
    drag::begin_pictured(os, task, (rect, shown), keeps, picture)
}

/// Where a picture `size` long begins in what of its box runs from `from` to
/// `to`, by a field of R0's: at its start, its middle or its end.
const fn placed(field: u32, (from, to): (i32, i32), size: i32) -> i32 {
    match field & flag::FIELD {
        0 => from,
        1 => from + (to - from - size) / 2,
        _ => to - size,
    }
}

/// What the drag of what shows at `shown` stays within: the screen, what
/// shows of the window the pointer is over, R4's box, or where it is.
fn limits(os: &mut Os<'_>, regs: &Regs, shown: [i32; 4]) -> Result<[i32; 4], Fail> {
    let screen = crate::canvas::bounds(os);
    let within = match regs.r[0] >> flag::LIMITS_SHIFT & flag::FIELD {
        0 => screen,
        1 => crate::with(os, |wimp| {
            let window = wimp.windows.get(wimp.input.over()?)?;
            Some(window.visible)
        })?
        .unwrap_or(screen),
        2 => return Ok(drag::coords(drag::words(os, regs.r[4])?)),
        _ => return Ok(shown),
    };
    Ok([within.x0, within.y0, within.x1, within.y1])
}

/// The pixels `units` OS units take, `1 << eig` a pixel.
fn pixels(units: i32, eig: u32) -> u32 {
    let unit = 1_u32 << eig;
    units.max(0).cast_unsigned().div_ceil(unit)
}

/// Whether the desktop shows a picture of `size` pixels.
fn showable(size: [u32; 2]) -> bool {
    size.iter()
        .all(|side| (1..=DRAG_PICTURE_MOST).contains(side))
}

/// `drawn`, none where it could not be: an abort its drawing met is its
/// task's own.
fn if_drawn(drawn: Result<Vec<u32>, Fail>, size: [u32; 2]) -> Result<Option<Pixels>, Fail> {
    match drawn {
        Ok(pixels) => Ok(Some(Pixels { pixels, size })),
        Err(Fail::Error(_)) => Ok(None),
        Err(unwind) => Err(unwind),
    }
}

/// `DragASprite`'s: the sprite R2 names in area R1, nought the system's and
/// one the Wimp's.
fn sprite_drawn(os: &mut Os<'_>, regs: &Regs, _rect: [i32; 4]) -> Result<Option<Drawn>, Fail> {
    let named = Icon {
        bbox: Rect::new(0, 0, 0, 0),
        flags: icon_flag::SPRITE | icon_flag::INDIRECTED,
        // A length above nought has the first word its name.
        data: [regs.r[2], regs.r[1], 1],
    };
    let Some((width, height)) = crate::render::sprite_size(os, &named)? else {
        return Ok(None);
    };
    let eig = os.desktop_screen().eig;
    let size = [pixels(width, eig), pixels(height, eig)];
    if !showable(size) {
        return Ok(None);
    }
    let frame = Rect::new(0, 0, width, height);
    let icon = Icon {
        bbox: frame,
        ..named
    };
    let drawn = crate::picture::of_icon(os, &icon, 0, frame, size);
    Ok(if_drawn(drawn, size)?.map(|picture| Drawn {
        size: (width, height),
        picture: Some(picture),
    }))
}

/// `DragAnObject`'s: what R1's SWI or code draws from the bottom left of the
/// box, both of whose far edges are in it, given the words at R2.
fn object_drawn(os: &mut Os<'_>, regs: &Regs, rect: [i32; 4]) -> Result<Option<Drawn>, Fail> {
    let [x0, y0, x1, y1] = rect;
    if x1 < x0 || y1 < y0 {
        return Ok(None);
    }
    let eig = os.desktop_screen().eig;
    let size = [x1 - x0, y1 - y0].map(|units| (units >> eig).cast_unsigned() + 1);
    let [width, height] = size.map(|pixels| (pixels << eig).cast_signed());
    let renderer = Renderer {
        at: regs.r[1],
        given: regs.r[2],
        function: regs.r[0] & flag::FUNCTION != 0,
        bits: os.caller_bits(),
    };
    let picture = if showable(size) {
        let drawn = crate::picture::of_drawing(os, size, &mut |os| renderer.draw(os));
        // A box is marked out rather than nothing shown.
        if_drawn(drawn, size)?.filter(|drawn| drawn.pixels.iter().any(|&pixel| pixel != 0))
    } else {
        None
    };
    Ok(Some(Drawn {
        size: (width, height),
        picture,
    }))
}

/// What draws an object: a SWI's number or code's address, and where the
/// words it is given are.
#[derive(Clone, Copy)]
struct Renderer {
    at: u32,
    given: u32,
    function: bool,
    bits: Bits,
}

impl Renderer {
    /// The object drawn: a SWI's refusal draws nothing, as RISC OS 5.30 has
    /// it.
    fn draw(self, os: &mut Os<'_>) -> Result<(), Fail> {
        let mut entry = Regs::default();
        if self.function {
            entry.r[..4].copy_from_slice(&drag::words::<4>(os, self.given)?);
            entry.r[10] = os.layout().stacks.supervisor.start + STACK_LIMIT_ABOVE;
            let routine = Routine {
                address: self.at,
                workspace: 0,
                bits: self.bits,
            };
            return routine.enter(os, &mut entry);
        }
        entry.r[..10].copy_from_slice(&drag::words::<10>(os, self.given)?);
        match os.perform(X | self.at, &mut entry) {
            Err(Fail::Error(_)) => Ok(()),
            drawn => drawn,
        }
    }
}

/// `picture` as the desktop is to show it: as it is where `solid`, else half
/// seen through, with its shadow where `shadow`. None where that is more than
/// the desktop shows or there is no memory for it.
fn finished(picture: &Pixels, solid: bool, shadow: bool) -> Option<Picture> {
    let Pixels {
        ref pixels,
        size: [width, height],
    } = *picture;
    let spread = if solid { 0 } else { SHADOW_SPREADS };
    let margin = if shadow { SHADOW_FALLS + spread } else { 0 };
    let size = [width + margin, height + margin];
    if !showable(size) {
        return None;
    }
    let at = |x: u32, y: u32| {
        if x < width && y < height {
            pixels[(y * width + x) as usize]
        } else {
            0
        }
    };
    let shade = |x: u32, y: u32| {
        let reach = SHADOW_FALLS - spread..=SHADOW_FALLS + spread;
        let cast: u32 = reach
            .clone()
            .filter_map(|down| y.checked_sub(down))
            .map(|y| {
                let across = reach.clone().filter_map(|across| x.checked_sub(across));
                across.map(|x| at(x, y) >> 24).sum::<u32>()
            })
            .sum();
        if solid {
            cast
        } else {
            cast * SHADOW_EIGHTHS / (8 * SHADED_BY)
        }
    };
    let mut shown = Vec::new();
    let bytes = (size[0] * size[1] * 4) as usize;
    shown.try_reserve_exact(bytes).ok()?;
    for y in 0..size[1] {
        for x in 0..size[0] {
            let pixel = at(x, y);
            let through = u32::from(u8::MAX) - (pixel >> 24);
            let dark = if shadow && through != 0 {
                shade(x, y) * through / u32::from(u8::MAX)
            } else {
                0
            };
            let over = if solid {
                pixel
            } else {
                pixel >> 1 & 0x7F7F_7F7F
            };
            shown.extend_from_slice(&(over + (dark << 24)).to_le_bytes());
        }
    }
    Some(Picture {
        size,
        pixels: shown,
    })
}

#[cfg(test)]
mod tests;
