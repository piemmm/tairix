//! The mouse (`plans/RISCOS-EMULATOR.md` §4.5): its position on the screen
//! and its buttons as the host delivers them, kept inside the bounding box
//! `OS_Word` 21,1 sets, moved by the multipliers of 21,2 where the host
//! reports movement rather than a place, and read through `MouseV` relative
//! to the graphics origin of the moment, as the PRM's pointer chapter has it.

use crate::events::number::MOUSE as MOUSE_EVENT;
use crate::input::MOUSE as BUFFER;
use crate::os::{Fail, Os, Regs, Unwind};
use crate::word::pointer;

/// `OS_Word` 21's reasons the mouse answers: its bounds, its multipliers, and
/// its position set and read.
pub const MOUSE_REASONS: core::ops::RangeInclusive<u8> = pointer::BOUNDS..=pointer::MOUSE_AT;
/// A mouse buffer packet: the position, the buttons and the time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Packet {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) buttons: u32,
    pub(crate) time: u32,
}

impl Packet {
    /// The bytes a packet takes in the buffer.
    pub(crate) const BYTES: usize = 9;

    /// The packet as the buffer holds it: each coordinate's low 16 bits, the
    /// buttons' low byte, then the time.
    pub(crate) fn to_bytes(self) -> [u8; Self::BYTES] {
        let mut bytes = [0u8; Self::BYTES];
        bytes[..2].copy_from_slice(&self.x.to_le_bytes()[..2]);
        bytes[2..4].copy_from_slice(&self.y.to_le_bytes()[..2]);
        bytes[4] = self.buttons.to_le_bytes()[0];
        bytes[5..].copy_from_slice(&self.time.to_le_bytes());
        bytes
    }

    /// The packet `bytes` hold.
    pub(crate) fn from_bytes(bytes: [u8; Self::BYTES]) -> Self {
        Self {
            x: i32::from(i16::from_le_bytes([bytes[0], bytes[1]])),
            y: i32::from(i16::from_le_bytes([bytes[2], bytes[3]])),
            buttons: u32::from(bytes[4]),
            time: u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]),
        }
    }
}
/// A box no position can leave: the most a packet's 16-bit coordinates hold.
const UNBOUNDED: Bounds = Bounds {
    left: i16::MIN as i32,
    bottom: i16::MIN as i32,
    right: i16::MAX as i32,
    top: i16::MAX as i32,
};

/// A box on the screen, inclusive at every edge, from the screen's bottom
/// left: in OS units, or in pixels where its holder counts them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bounds {
    /// The leftmost position.
    pub left: i32,
    /// The lowest.
    pub bottom: i32,
    /// The rightmost.
    pub right: i32,
    /// The highest.
    pub top: i32,
}

impl Bounds {
    /// `(x, y)` moved to the nearest point within.
    const fn clamp(self, x: i32, y: i32) -> (i32, i32) {
        (
            clamp_between(x, self.left, self.right),
            clamp_between(y, self.bottom, self.top),
        )
    }

    /// The point at its middle.
    const fn middle(self) -> (i32, i32) {
        (
            i32::midpoint(self.left, self.right + 1),
            i32::midpoint(self.bottom, self.top + 1),
        )
    }

    /// Whether `(x, y)` lies within it.
    #[must_use]
    pub const fn holds(self, x: i32, y: i32) -> bool {
        x >= self.left && x <= self.right && y >= self.bottom && y <= self.top
    }
}

const fn clamp_between(value: i32, low: i32, high: i32) -> i32 {
    if value < low {
        low
    } else if value > high {
        high
    } else {
        value
    }
}

/// Where the mouse is and what bounds it.
pub(crate) struct Mouse {
    /// From the screen's bottom left, in OS units.
    pub(crate) x: i32,
    pub(crate) y: i32,
    /// The buttons held: Adjust, Menu, Select from bit 0.
    pub(crate) buttons: u32,
    bounds: Bounds,
    /// What a movement the host reports is multiplied by, across and up.
    multipliers: (i32, i32),
    /// How often the guest has set the mouse or the pointer itself, counted
    /// from the context's making, modulo 2³².
    sets: u32,
    /// The buttons the host last had held.
    driven: u32,
}

impl Mouse {
    pub(crate) const fn new() -> Self {
        Self {
            x: 0,
            y: 0,
            buttons: 0,
            bounds: UNBOUNDED,
            multipliers: (1, 1),
            sets: 0,
            driven: 0,
        }
    }

    /// No button held.
    pub(crate) const fn let_go(&mut self) {
        self.buttons = 0;
        self.driven = 0;
    }

    /// At `x`, `y`, kept within its box.
    const fn place(&mut self, x: i32, y: i32) {
        (self.x, self.y) = self.bounds.clamp(x, y);
    }
}

impl Os<'_> {
    /// The multipliers at reset: the configured mouse step, both ways.
    pub(crate) fn reset_mouse(&mut self) {
        let step = i32::from(self.world.cmos.read(crate::cmos::MOUSE_STEP).cast_signed());
        self.world.input.typing.mouse.multipliers = (step, step);
    }

    /// The graphics origin the VDU drivers keep, which the mouse is read
    /// relative to: the screen's corner where there are none.
    fn mouse_origin(&mut self) -> (i32, i32) {
        self.world.vdu.map_or((0, 0), |vdu| (vdu.origin)(self))
    }

    /// The host's mouse at `x`, `y` on what the screen shows, `buttons` held.
    pub(crate) fn mouse_pointed(&mut self, x: i32, y: i32, buttons: u32) -> Result<(), Unwind> {
        let (across, up) = self.world.vdu.map_or((0, 0), |vdu| (vdu.view_origin)(self));
        self.world
            .input
            .typing
            .mouse
            .place(x.saturating_add(across), y.saturating_add(up));
        self.mouse_driven(buttons)
    }

    /// The mouse moved by `dx`, `dy` as the host measured it, which the
    /// multipliers scale, `buttons` held.
    pub(crate) fn mouse_moved(&mut self, dx: i32, dy: i32, buttons: u32) -> Result<(), Unwind> {
        let mouse = &mut self.world.input.typing.mouse;
        let (across, up) = mouse.multipliers;
        mouse.place(
            mouse.x.saturating_add(dx.saturating_mul(across)),
            mouse.y.saturating_add(dy.saturating_mul(up)),
        );
        self.mouse_driven(buttons)
    }

    /// Each button pressed or let go as the host now has `buttons` held,
    /// given `KeyV` as the key RISC OS 5's mouse drivers give it.
    fn mouse_driven(&mut self, buttons: u32) -> Result<(), Unwind> {
        let mouse = &mut self.world.input.typing.mouse;
        let changed = core::mem::replace(&mut mouse.driven, buttons) ^ buttons;
        for (button, key) in crate::intkey::BUTTONS {
            if changed & button != 0 {
                self.key_driven(key, buttons & button != 0)?;
            }
        }
        Ok(())
    }

    /// `buttons` held now, as the key handler has their keys: a change of
    /// them buffered with where the mouse is, and the mouse event raised.
    pub(crate) fn hold_mouse_buttons(&mut self, buttons: u32) -> Result<(), Unwind> {
        let (x, y) = self.mouse_position();
        let time = self.now32();
        if self.on_desktop() {
            if !self.desktop_pressed(buttons) {
                return Ok(());
            }
        } else {
            let mouse = &mut self.world.input.typing.mouse;
            if core::mem::replace(&mut mouse.buttons, buttons) == buttons {
                return Ok(());
            }
            let packet = Packet {
                x,
                y,
                buttons,
                time,
            };
            // A packet a claimant of InsV refuses is lost, as a full buffer
            // loses one.
            if let Err(Fail::Unwind(unwind)) = self.buffer_mouse_packet(packet.to_bytes()) {
                return Err(unwind);
            }
        }
        let (ox, oy) = self.mouse_origin();
        let mut event = Regs::default();
        event.r[..5].copy_from_slice(&[
            MOUSE_EVENT,
            x.wrapping_sub(ox).cast_unsigned(),
            y.wrapping_sub(oy).cast_unsigned(),
            buttons,
            time,
        ]);
        self.raise_event(&mut event)?;
        Ok(())
    }

    /// The next change of the mouse's buttons not yet read: the desktop's for
    /// a context that shows it, before any a program buffered itself.
    pub(crate) fn take_press(&mut self) -> Result<Option<Packet>, Fail> {
        if self.on_desktop() {
            if let Some(packet) = self.take_desktop_press() {
                return Ok(Some(packet));
            }
        }
        self.take_mouse_packet()
    }

    /// `MouseV`'s default: the next change of the buttons not yet read, or
    /// where the mouse is now, either kept within the box as it is now: R0
    /// and R1 its position from the graphics origin, R2 the buttons, R3 the
    /// time.
    pub(crate) fn default_mouse(&mut self, regs: &mut Regs) -> Result<(), Fail> {
        let Packet {
            x,
            y,
            buttons,
            time,
        } = self.take_press()?.unwrap_or_else(|| {
            let (x, y) = self.mouse_position();
            Packet {
                x,
                y,
                buttons: self.buttons_held(),
                time: self.now32(),
            }
        });
        let (x, y) = self.world.input.typing.mouse.bounds.clamp(x, y);
        let (ox, oy) = self.mouse_origin();
        regs.r[..4].copy_from_slice(&[
            x.wrapping_sub(ox).cast_unsigned(),
            y.wrapping_sub(oy).cast_unsigned(),
            buttons,
            time,
        ]);
        Ok(())
    }

    /// Where the mouse the current context reads is on the screen, in OS
    /// units from its bottom left: what a pointer linked to it follows.
    #[must_use]
    pub fn mouse_position(&self) -> (i32, i32) {
        if self.on_desktop() {
            return self.desktop_pointer();
        }
        let mouse = &self.world.input.typing.mouse;
        (mouse.x, mouse.y)
    }

    /// The buttons held of the mouse the current context reads.
    pub(crate) fn buttons_held(&self) -> u32 {
        if self.on_desktop() {
            self.desktop_buttons()
        } else {
            self.world.input.typing.mouse.buttons
        }
    }

    /// The guest set the mouse or the pointer itself, so a host's pointer no
    /// longer stands where the guest's does.
    pub fn pointer_set(&mut self) {
        let mouse = &mut self.world.input.typing.mouse;
        mouse.sets = mouse.sets.wrapping_add(1);
    }

    /// How often the current context's guest has set the mouse or the
    /// pointer itself, modulo 2³²: a front end that sees it move stops
    /// placing the guest's pointer where its own stands.
    #[must_use]
    pub fn pointer_sets(&self) -> u32 {
        self.world.input.typing.mouse.sets
    }

    /// Bounds the mouse to `bounds`, homing it to the nearest point within.
    pub fn set_mouse_bounds(&mut self, bounds: Bounds) {
        let mouse = &mut self.world.input.typing.mouse;
        mouse.bounds = bounds;
        mouse.place(mouse.x, mouse.y);
    }

    /// The mouse on a new screen `bounds` across: free of all of it, at its
    /// middle, no change of the buttons left to read.
    ///
    /// # Errors
    ///
    /// The unwind emptying its buffer gives.
    pub fn mouse_on_new_screen(&mut self, bounds: Bounds) -> Result<(), Fail> {
        let mouse = &mut self.world.input.typing.mouse;
        mouse.bounds = bounds;
        (mouse.x, mouse.y) = bounds.middle();
        self.purge(BUFFER)?;
        Ok(())
    }

    /// The mouse the current context reads put at `x`, `y`.
    fn set_mouse_position(&mut self, x: i32, y: i32) {
        if self.on_desktop() {
            self.set_desktop_pointer((x, y));
        } else {
            let mouse = &mut self.world.input.typing.mouse;
            (mouse.x, mouse.y) = (x, y);
        }
    }

    /// `OS_Word` 21's mouse reasons, 1 to 4, at `block`: whether `reason`
    /// is one.
    pub(crate) fn mouse_word(&mut self, reason: u8, block: u32) -> Result<bool, Fail> {
        match reason {
            pointer::BOUNDS => {
                let (ox, oy) = self.mouse_origin();
                let (left, bottom) = self.read_coordinates(block.wrapping_add(1))?;
                let (right, top) = self.read_coordinates(block.wrapping_add(5))?;
                let bounds = Bounds {
                    left: left + ox,
                    bottom: bottom + oy,
                    right: right + ox,
                    top: top + oy,
                };
                if bounds.left <= bounds.right && bounds.bottom <= bounds.top {
                    self.set_mouse_bounds(bounds);
                }
            }
            pointer::STEP => {
                let across = i32::from(self.read_byte(block.wrapping_add(1))?.cast_signed());
                let up = i32::from(self.read_byte(block.wrapping_add(2))?.cast_signed());
                self.world.input.typing.mouse.multipliers = (across, up);
            }
            pointer::MOUSE_TO => {
                let (ox, oy) = self.mouse_origin();
                let (x, y) = self.read_coordinates(block.wrapping_add(1))?;
                let (x, y) = (x + ox, y + oy);
                if self.world.input.typing.mouse.bounds.holds(x, y) {
                    self.set_mouse_position(x, y);
                    self.purge(BUFFER)?;
                }
                self.pointer_set();
            }
            pointer::MOUSE_AT => {
                let (ox, oy) = self.mouse_origin();
                let (x, y) = self.mouse_position();
                self.write_coordinates(
                    block.wrapping_add(1),
                    (x.wrapping_sub(ox), y.wrapping_sub(oy)),
                )?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
