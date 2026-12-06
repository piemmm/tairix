//! The pointer: its four shapes, defined by `OS_Word` 21,0 at two bits a
//! pixel, colour nought clear; the one `OS_Byte` 106 selects, and whether
//! it follows the mouse; and its position, `OS_Word` 21,5 and 21,6. The
//! front end draws it in the colours the palette gives the pointer.

use alloc::vec::Vec;

use tairix_riscos_kernel::os::{Fail, Os, Regs};
use tairix_riscos_kernel::word::pointer;

use crate::state::with;

/// The most bytes across and lines down a shape takes.
pub(crate) const MOST_WIDTH: u8 = 8;
pub(crate) const MOST_HEIGHT: u8 = 32;
/// A shape's pixels to a byte, two bits each.
pub(crate) const PIXELS_PER_BYTE: u32 = 4;
pub(crate) use tairix_riscos_kernel::byte::POINTER_UNLINKED as UNLINKED;

/// A pointer shape.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct Shape {
    /// Bytes across, four pixels each, the leftmost in the low bits.
    pub(crate) width: u8,
    pub(crate) height: u8,
    /// The pixel the pointer's position names.
    pub(crate) active: (u8, u8),
    /// Its lines, the top first.
    pub(crate) data: Vec<u8>,
}

/// The pointer the drivers keep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pointer {
    pub(crate) shapes: [Shape; 4],
    /// The shape shown, 1 to 4, or none.
    pub(crate) selected: u8,
    /// It stays where set rather than following the mouse.
    pub(crate) unlinked: bool,
    /// Where it was set, in OS units from the screen's bottom left.
    pub(crate) position: (i32, i32),
    /// How many times the drivers have told the video hardware which shape
    /// shows, as defining or selecting one, or a mode change, does.
    pub(crate) programmed: u32,
}

impl Pointer {
    pub(crate) fn new() -> Self {
        Self {
            shapes: Default::default(),
            selected: 0,
            unlinked: false,
            position: (0, 0),
            programmed: 0,
        }
    }

    /// Turned off and following the mouse, as every mode change leaves it.
    pub(crate) const fn reset(&mut self) {
        self.selected = 0;
        self.unlinked = false;
        self.reprogrammed();
    }

    /// The video hardware told again which shape shows.
    const fn reprogrammed(&mut self) {
        self.programmed = self.programmed.wrapping_add(1);
    }

    /// Shape `number`, one to four, defined as `shape`.
    pub(crate) fn define(&mut self, number: u8, shape: Shape) {
        if let Some(place) = usize::from(number)
            .checked_sub(1)
            .and_then(|index| self.shapes.get_mut(index))
        {
            *place = shape;
            self.reprogrammed();
        }
    }

    /// `setting` taken as `OS_Byte` 106 takes it: its low seven bits the
    /// shape, its top bit the pointer left where `mouse` puts it now. A shape
    /// past the fourth changes nothing, as RISC OS 5 ignores it, so it reads
    /// the setting. The setting as it was.
    pub(crate) fn select(&mut self, setting: u8, mouse: impl FnOnce() -> (i32, i32)) -> u8 {
        let old = self.selected | if self.unlinked { UNLINKED } else { 0 };
        let shape = setting & !UNLINKED;
        if usize::from(shape) > self.shapes.len() {
            return old;
        }
        let was_linked = !self.unlinked;
        self.selected = shape;
        self.unlinked = setting & UNLINKED != 0;
        if self.unlinked && was_linked {
            self.position = mouse();
        }
        self.reprogrammed();
        old
    }

    /// Where it is, in OS units from the screen's bottom left.
    pub(crate) fn at(&self, os: &Os<'_>) -> (i32, i32) {
        if self.unlinked {
            self.position
        } else {
            os.mouse_position()
        }
    }
}

/// `OS_Byte` 106: R1's low seven bits the shape, its top bit the pointer
/// unlinked from the mouse; R1 the setting as it was.
pub(crate) fn select(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    with(os, |vdu, os| {
        regs.r[1] = u32::from(vdu.pointer.select(regs.byte(1), || os.mouse_position()));
        Ok(())
    })
}

/// `OS_Word` 21's pointer reasons: 0 defines a shape, 5 sets the position
/// and 6 reads it, in OS units from the origin.
pub(crate) fn word_21(os: &mut Os<'_>, reason: u8, block: u32) -> Result<(), Fail> {
    match reason {
        pointer::DEFINE => {
            let mut head = [0; 9];
            os.read_bytes(block.wrapping_add(1), &mut head)?;
            let [number, width, height, ax, ay, d0, d1, d2, d3] = head;
            if !(1..=4).contains(&number) || width > MOST_WIDTH || height > MOST_HEIGHT {
                return Ok(());
            }
            let data = os.read_vec(
                u32::from_le_bytes([d0, d1, d2, d3]),
                usize::from(width) * usize::from(height),
            )?;
            with(os, |vdu, _| {
                vdu.pointer.define(
                    number,
                    Shape {
                        width,
                        height,
                        active: (ax, ay),
                        data,
                    },
                );
                Ok(())
            })
        }
        pointer::POINTER_TO => {
            let (x, y) = os.read_coordinates(block.wrapping_add(1))?;
            with(os, |vdu, _| {
                let origin = vdu.graphics.origin;
                vdu.pointer.position = (x.wrapping_add(origin.0), y.wrapping_add(origin.1));
                Ok(())
            })?;
            os.pointer_set();
            Ok(())
        }
        pointer::POINTER_AT => {
            let (x, y) = with(os, |vdu, os| {
                let (x, y) = vdu.pointer.at(os);
                let origin = vdu.graphics.origin;
                Ok((x.wrapping_sub(origin.0), y.wrapping_sub(origin.1)))
            })?;
            os.write_coordinates(block.wrapping_add(1), (x, y))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
