//! A drag between the worker and the front end
//! (`plans/RISCOS-EMULATOR.md` §9.6): told as it begins, for the desktop to
//! show, and told gone as it ends.

use tairix_riscos_kernel::desktop::drag::{DragLook, DragView, DRAG_PICTURE_MOST};
use tairix_sandbox::wire::{Reader, Room, WireError, Writer};

use super::{coords, edges, flag, premultiplied, put_flag};

const UNSEEN: u8 = 0;
const BAND: u8 = 1;
const BAND_WITHIN: u8 = 2;
const PICTURE: u8 = 3;

/// The most bytes a drag's picture takes.
const PIXELS_MOST: usize = (DRAG_PICTURE_MOST * DRAG_PICTURE_MOST * 4) as usize;
/// The most bytes a drag takes: its window, its pointer's place, its box's
/// corners, whether it is pulled out, its bounds, its look and its picture's
/// size and pixels.
pub(super) const DRAG_BYTES_MOST: usize = 4 + 2 * 4 + 4 * 4 + 1 + 4 * 4 + 1 + 2 * 4 + PIXELS_MOST;

/// `drag` appended to `w`.
pub(super) fn put<R: Room>(w: &mut Writer<R>, drag: &DragView<'_>) {
    w.u32(drag.window);
    let [first, second] = drag.corners;
    for coord in [drag.from, first, second].into_iter().flatten() {
        w.i32(coord);
    }
    put_flag(w, drag.pulled);
    put_edges(w, drag.bounds);
    match drag.look {
        DragLook::Unseen => w.u8(UNSEEN),
        DragLook::Band { within: None } => w.u8(BAND),
        DragLook::Band {
            within: Some(within),
        } => {
            w.u8(BAND_WITHIN);
            put_edges(w, within);
        }
        DragLook::Picture { size, pixels } => {
            w.u8(PICTURE);
            w.u32(size[0]);
            w.u32(size[1]);
            w.raw(pixels);
        }
    }
}

/// A drag: every place within a desktop's coordinates, every edge in its
/// order, and its picture within its bound and each pixel's colour within its
/// alpha.
pub(super) fn drag<'a>(r: &mut Reader<'a>) -> Result<DragView<'a>, WireError> {
    Ok(DragView {
        window: r.u32()?,
        from: coords(r)?,
        corners: [coords(r)?, coords(r)?],
        pulled: flag(r)?,
        bounds: edges(r)?,
        look: look(r)?,
    })
}

fn look<'a>(r: &mut Reader<'a>) -> Result<DragLook<'a>, WireError> {
    Ok(match r.u8()? {
        UNSEEN => DragLook::Unseen,
        BAND => DragLook::Band { within: None },
        BAND_WITHIN => DragLook::Band {
            within: Some(edges(r)?),
        },
        PICTURE => {
            let size = [r.u32()?, r.u32()?];
            if size
                .iter()
                .any(|&side| !(1..=DRAG_PICTURE_MOST).contains(&side))
            {
                return Err(WireError::Malformed);
            }
            let pixels = premultiplied(r, size)?;
            DragLook::Picture { size, pixels }
        }
        _ => return Err(WireError::Malformed),
    })
}

fn put_edges<R: Room>(w: &mut Writer<R>, edges: [i32; 4]) {
    for edge in edges {
        w.i32(edge);
    }
}

#[cfg(test)]
#[path = "drag_tests.rs"]
mod tests;
