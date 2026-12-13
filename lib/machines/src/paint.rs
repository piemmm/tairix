//! Painting a window's damage into its surface and owing it to the screen:
//! the library's windows and the emulators' machine windows fold what a paint
//! drew into what a window presents here, so a turn that drew nothing presents
//! nothing.

use tairix_abi::driver::display::DisplayMode;
use tairix_geometry::{Rect, Region};
use tairix_raster::Surface;
use tairix_window::{Owed, Repaint};

/// Paint `damage` of a window shaped as `mode` through `render`, once under
/// each of its rects, and owe it: for a renderer whose parts withhold
/// themselves where they meet no rect, so what was damaged is painted and
/// nothing else.
pub fn repaint(
    mode: &DisplayMode,
    surface: &mut Surface,
    owed: &mut Owed,
    damage: &Region,
    mut render: impl FnMut(&mut Surface),
) {
    for rect in damage.rects() {
        if let Some((x, y, width, height)) = clip_of(surface, rect) {
            surface.with_clip(x, y, width, height, &mut render);
        }
    }
    owe_painted(owed, mode, damage);
}

/// Paint `damage` of a window shaped as `mode` through `render` once, under
/// its bounds, and owe it: for a renderer that lays its ground and composes
/// all it holds under any clip, which painted under each rect would be laid
/// out once a rect. What it paints beside the damage is what was there.
pub fn repaint_once(
    mode: &DisplayMode,
    surface: &mut Surface,
    owed: &mut Owed,
    damage: &Region,
    render: impl FnOnce(&mut Surface),
) {
    if let Some((x, y, width, height)) = clip_of(surface, &damage.bounds()) {
        surface.with_clip(x, y, width, height, render);
    }
    owe_painted(owed, mode, damage);
}

/// Owe `painted`, every pixel a paint moved in a window shaped as `mode`:
/// nothing when it moved none.
///
/// A paint knows each pixel it moved, so an empty region is a turn that
/// changed nothing, not one that could not place what it changed.
pub fn owe_painted(owed: &mut Owed, mode: &DisplayMode, painted: &Region) {
    owed.owe(mode, Repaint::reported_if(!painted.is_empty()), painted);
}

/// The part of `rect` on `surface`, as the clip it is painted under: none
/// where it has none.
fn clip_of(surface: &Surface, rect: &Rect) -> Option<(u32, u32, u32, u32)> {
    let on = rect.intersection(&Rect::new(0, 0, surface.width(), surface.height()));
    let (x, y) = on.surface_origin()?;
    Some((x, y, on.width, on.height))
}

#[cfg(test)]
#[path = "paint_tests.rs"]
mod tests;
