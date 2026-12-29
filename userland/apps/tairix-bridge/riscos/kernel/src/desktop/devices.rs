//! The desktop's mouse and keyboard (`plans/RISCOS-EMULATOR.md` §9.4): one of
//! each for the session, which every context showing the desktop reads as its
//! own. What they give waits in the order it came for the Window Manager,
//! which takes it as a task polls, as it takes RISC OS's mouse and keyboard
//! buffers; a program that reads them itself has it first, and the Window
//! Manager then never sees it.

use alloc::collections::VecDeque;

use crate::clock::low32;
use crate::input::{InputEvent, Ring, KEYBOARD_SIZE};
use crate::intkey::{BUTTONS, CTRL_KEYS, SHIFT_KEYS};
use crate::keyboard::{status, Down};
use crate::mouse::Packet;
use crate::os::{BootError, Os};

/// The most kept waiting: a bound on what a program that does not poll has
/// the session hold. What comes past it is lost, as from a full buffer of
/// RISC OS's.
const WAITING_MOST: usize = 512;

/// The first code a key that types no character is given a task by, the code
/// its key handler gives it below that.
const KEY_CODES: u32 = 0x100;

/// What of the session's the desktop's pointer is over.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Under {
    /// None of it.
    #[default]
    Nothing,
    /// This top-level window.
    Window(u32),
    /// The desktop's slot for this icon-bar icon.
    BarIcon(u32),
}

/// Where the desktop's pointer is.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Place {
    /// What it is over.
    pub under: Under,
    /// On the virtual screen, in OS units from its bottom left.
    pub at: (i32, i32),
    /// The buttons held: Adjust, Menu, Select from bit 0.
    pub buttons: u32,
}

/// What the desktop's mouse and keyboard give the Window Manager next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Given {
    /// The pointer at `place`, as it was at monotonic time `when`.
    Pointer {
        /// Where.
        place: Place,
        /// When, in centiseconds.
        when: u64,
    },
    /// A key typed, by the code a task is given it as.
    Typed {
        /// The code.
        code: u32,
    },
    /// What no program reads, in its turn.
    Other(InputEvent),
}

/// What waits to be taken.
enum Waiting {
    /// The pointer's buttons changed, leaving it at `place`.
    Pressed {
        place: Place,
        when: u64,
    },
    /// A key typed, the last byte of it the `end`th the keyboard's buffer
    /// was ever given.
    Typed {
        end: u64,
    },
    Other(InputEvent),
}

impl Waiting {
    const fn is_press(&self) -> bool {
        matches!(self, Self::Pressed { .. })
    }
}

/// The desktop's mouse and keyboard, and what of theirs waits.
pub(crate) struct Devices {
    place: Place,
    /// Where a program put the pointer, which it reads it at until it moves:
    /// the desktop's own stays where the user has it.
    set: Option<(i32, i32)>,
    /// The place the Window Manager last took.
    taken: Place,
    pub(crate) keys: Down,
    /// The keyboard's buffer: the keys typed as RISC OS's holds them.
    pub(crate) typed: Ring,
    waiting: VecDeque<Waiting>,
}

impl Devices {
    /// Nothing held or waiting.
    pub(crate) fn new() -> Result<Self, BootError> {
        Ok(Self {
            place: Place::default(),
            set: None,
            taken: Place::default(),
            keys: Down::NONE,
            typed: Ring::empty(KEYBOARD_SIZE).ok_or(BootError::NoMemory)?,
            waiting: VecDeque::new(),
        })
    }

    /// `waiting` kept behind the rest: whether there was room.
    fn keep(&mut self, waiting: Waiting) -> bool {
        let room = self.waiting.len() < WAITING_MOST && self.waiting.try_reserve(1).is_ok();
        if room {
            self.waiting.push_back(waiting);
        }
        room
    }

    /// The pointer now at `place`, a change of its buttons waiting to be
    /// read. One there is no room for shows as the buttons held do.
    fn move_to(&mut self, place: Place, when: u64) {
        let was = core::mem::replace(&mut self.place, place).buttons;
        self.set = None;
        if was != place.buttons {
            self.keep(Waiting::Pressed { place, when });
        }
        for (button, key) in BUTTONS {
            self.keys.note(key, place.buttons & button != 0);
        }
    }

    /// The next code the keyboard's buffer holds, taken as the Window
    /// Manager reads one: a character, or a key's code past [`KEY_CODES`].
    fn take_code(&mut self) -> Option<u32> {
        let byte = u32::from(self.typed.pop()?);
        Some(match byte {
            // A NUL keeps the byte after it a character.
            0 => u32::from(self.typed.pop().unwrap_or(0)),
            0x80.. => KEY_CODES | byte,
            _ => byte,
        })
    }
}

impl Os<'_> {
    /// Whether the current context reads the desktop's mouse and keyboard:
    /// it shows the desktop.
    pub(crate) const fn on_desktop(&self) -> bool {
        self.world.desktop.screen_held
    }

    /// Where the desktop's pointer is.
    #[must_use]
    pub const fn desktop_place(&self) -> Place {
        self.world.desktop.devices.place
    }

    /// The desktop's pointer now at `place`.
    pub fn move_desktop_pointer(&mut self, place: Place) {
        let now = self.now();
        self.world.desktop.devices.move_to(place, now);
    }

    /// The desktop's pointer gone from top-level window `window` with every
    /// button let go, where it was over it.
    pub fn desktop_pointer_left(&mut self, window: u32) {
        let place = self.world.desktop.devices.place;
        if place.under == Under::Window(window) {
            self.move_desktop_pointer(Place {
                under: Under::Nothing,
                buttons: 0,
                ..place
            });
        }
    }

    /// Key `key` of the desktop's keyboard, by low-level key number, down or
    /// up: what `INKEY` reads of it, which types nothing.
    pub fn move_desktop_key(&mut self, key: u32, down: bool) {
        self.world.desktop.devices.keys.note(key, down);
    }

    /// A key typed at the desktop, by the code a task is given it as.
    pub fn type_at_desktop(&mut self, code: u32) {
        let devices = &mut self.world.desktop.devices;
        let [byte, page, ..] = code.to_le_bytes();
        let literal = page == 0 && (byte == 0 || byte >= 0x80);
        let bytes = if literal { [0, byte] } else { [byte, 0] };
        let bytes = &bytes[..if literal { 2 } else { 1 }];
        if devices.typed.free() >= bytes.len() {
            for &byte in bytes {
                devices.typed.push(byte);
            }
            let end = devices.typed.given();
            devices.keep(Waiting::Typed { end });
        }
    }

    /// `event`, which no program reads, kept for the Window Manager in its
    /// turn.
    pub fn keep_for_desktop(&mut self, event: InputEvent) {
        self.world.desktop.devices.keep(Waiting::Other(event));
    }

    /// What the desktop's mouse and keyboard next give the Window Manager:
    /// what waits in the order it came, then keys a program put in the
    /// buffer itself, then where the pointer is now where that is news. A
    /// change of the pointer's buttons, and all behind it, is left where
    /// `presses` is false.
    pub fn take_desktop_input(&mut self, presses: bool) -> Option<Given> {
        let now = self.now();
        let devices = &mut self.world.desktop.devices;
        loop {
            if !presses && devices.waiting.front().is_some_and(Waiting::is_press) {
                return None;
            }
            match devices.waiting.pop_front() {
                Some(Waiting::Pressed { place, when }) => {
                    devices.taken = place;
                    return Some(Given::Pointer { place, when });
                }
                // One a program read is there no longer.
                Some(Waiting::Typed { end }) if devices.typed.removed() < end => {
                    if let Some(code) = devices.take_code() {
                        return Some(Given::Typed { code });
                    }
                }
                Some(Waiting::Typed { .. }) => {}
                Some(Waiting::Other(event)) => return Some(Given::Other(event)),
                None => break,
            }
        }
        if let Some(code) = devices.take_code() {
            return Some(Given::Typed { code });
        }
        let place = devices.place;
        let news = devices.taken != place;
        if !news || (!presses && devices.taken.buttons != place.buttons) {
            return None;
        }
        devices.taken = place;
        Some(Given::Pointer { place, when: now })
    }

    /// Whether any of the desktop's input waits to be taken.
    #[must_use]
    pub fn desktop_input_waits(&self) -> bool {
        let devices = &self.world.desktop.devices;
        !devices.waiting.is_empty() || !devices.typed.is_empty() || devices.taken != devices.place
    }

    /// When the first change of the pointer's buttons still waiting was made,
    /// if one waits.
    #[must_use]
    pub fn desktop_press_due(&self) -> Option<u64> {
        let waiting = &self.world.desktop.devices.waiting;
        waiting.iter().find_map(|waiting| match *waiting {
            Waiting::Pressed { when, .. } => Some(when),
            _ => None,
        })
    }

    /// The first change of the pointer's buttons waiting, read by the
    /// program running.
    pub(crate) fn take_desktop_press(&mut self) -> Option<Packet> {
        let waiting = &mut self.world.desktop.devices.waiting;
        let first = waiting.iter().position(Waiting::is_press)?;
        let Some(Waiting::Pressed { place, when }) = waiting.remove(first) else {
            return None;
        };
        let (x, y) = place.at;
        Some(Packet {
            x,
            y,
            buttons: place.buttons,
            time: low32(when),
        })
    }

    /// How many changes of the pointer's buttons wait.
    pub(crate) fn desktop_presses(&self) -> usize {
        let waiting = &self.world.desktop.devices.waiting;
        waiting.iter().filter(|waiting| waiting.is_press()).count()
    }

    /// The changes of the pointer's buttons that wait let go unread.
    pub(crate) fn drop_desktop_presses(&mut self) {
        let waiting = &mut self.world.desktop.devices.waiting;
        waiting.retain(|waiting| !waiting.is_press());
    }

    /// Where a program on the desktop reads its pointer.
    pub(crate) fn desktop_pointer(&self) -> (i32, i32) {
        let devices = &self.world.desktop.devices;
        devices.set.unwrap_or(devices.place.at)
    }

    /// The desktop's pointer read at `at` until it moves.
    pub(crate) fn set_desktop_pointer(&mut self, at: (i32, i32)) {
        self.world.desktop.devices.set = Some(at);
    }

    /// The buttons of the desktop's pointer held.
    pub(crate) fn desktop_buttons(&self) -> u32 {
        self.world.desktop.devices.place.buttons
    }

    /// The desktop's pointer's buttons now `buttons`, as a program on it had
    /// `KeyV` say: whether they changed.
    pub(crate) fn desktop_pressed(&mut self, buttons: u32) -> bool {
        let place = self.world.desktop.devices.place;
        if place.buttons == buttons {
            return false;
        }
        self.move_desktop_pointer(Place { buttons, ..place });
        true
    }

    /// The Shift and Ctrl bits of keyboard status `state` as the desktop's
    /// keys have them.
    pub(crate) fn desktop_shifts(&self, state: u8) -> u8 {
        let keys = &self.world.desktop.devices.keys;
        [(status::SHIFT, SHIFT_KEYS), (status::CTRL, CTRL_KEYS)]
            .into_iter()
            .fold(state, |state, (bit, either)| {
                if either.into_iter().any(|key| keys.holds(key)) {
                    state | bit
                } else {
                    state & !bit
                }
            })
    }
}

#[cfg(test)]
mod tests;
