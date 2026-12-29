//! A session's icon-bar icons as the desktop's hosted slots
//! (`plans/RISCOS-EMULATOR.md` §9.8, RO36): each icon the guest's Wimp draws
//! is a slot of its own beside TAIRiX Bridge's, carrying the icon's picture
//! and text, standing where the icon stands along the guest's bar, and
//! named by its session and its icon, so a press on it reaches the one task
//! whose icon it is. A press made under a declaration since replaced is let
//! go, as the icon it was made on may be another's now.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::window_ipc::{
    HostedPicture, HostedSlot, SlotPress, WindowTitle, HOSTED_SLOTS_MAX, WINDOW_TITLE_MAX,
};
use tairix_abi::Errno;
use tairix_collections::OrderedMap;
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_session::protocol::Context;

use crate::input::ButtonOrder;
use crate::kept::SessionId;
use tairix_abi::input::PointerButtonCode;

/// An icon on the guest's bar, as last drawn.
#[derive(Debug)]
struct GuestIcon {
    context: Context,
    label: String,
    size: [u32; 2],
    /// `&AARRGGBB` words, little-endian: the desktop's BGRA bytes.
    pixels: Vec<u8>,
    place: u32,
    revision: u32,
    /// Its slot is owed presenting again.
    unsent: bool,
    /// The desktop refused its slot for want of room on its bar: it is
    /// presented again only once room may have come.
    refused: bool,
}

/// A session's guest icons, by icon.
#[derive(Debug)]
pub struct GuestBar {
    session: SessionId,
    icons: OrderedMap<u32, GuestIcon>,
    next_revision: u32,
}

/// The slot that guest icon `icon` of session `session` is: its session in
/// the high half, so no two sessions' slots share one.
#[must_use]
pub const fn slot_of(session: SessionId, icon: u32) -> u64 {
    (session << 32) | (icon as u64 + 1)
}

/// The session slot `slot_id` is one of.
#[must_use]
pub const fn session_of(slot_id: u64) -> SessionId {
    slot_id >> 32
}

/// The guest icon slot `slot_id` is, where it is one of session `session`'s.
#[must_use]
pub fn icon_in(session: SessionId, slot_id: u64) -> Option<u32> {
    icon_of_slot(slot_id).filter(|_| session_of(slot_id) == session)
}

/// The guest icon slot `slot_id` is, within its session.
fn icon_of_slot(slot_id: u64) -> Option<u32> {
    u32::try_from((slot_id & 0xFFFF_FFFF).checked_sub(1)?).ok()
}

/// `label`, shortened to what a slot's label carries, at a character's end.
fn bounded(label: &str) -> &str {
    let mut end = label.len().min(WINDOW_TITLE_MAX);
    while !label.is_char_boundary(end) {
        end -= 1;
    }
    &label[..end]
}

impl GuestBar {
    /// Session `session`'s, with no icon.
    #[must_use]
    pub const fn new(session: SessionId) -> Self {
        Self {
            session,
            icons: OrderedMap::new(),
            next_revision: 0,
        }
    }

    /// Icon `icon` of `context`'s task drawn as `label` and `pixels`, `size`
    /// pixels: its slot owed presenting again, where it has its place along
    /// the bar already; a new icon is presented once the order that places
    /// it comes, which the guest tells straight after.
    ///
    /// # Errors
    ///
    /// [`Errno::NoSpace`] for a new icon past the [`HOSTED_SLOTS_MAX`] the
    /// desktop shows of one application, whose picture it does not keep, and
    /// [`Errno::OutOfMemory`] where there is no room to note it.
    pub fn drawn(
        &mut self,
        (context, icon): (Context, u32),
        label: String,
        size: [u32; 2],
        pixels: Vec<u8>,
    ) -> Result<(), Errno> {
        let held = self.icons.get(&icon);
        if held.is_none() && self.icons.len() >= HOSTED_SLOTS_MAX {
            return Err(Errno::NoSpace);
        }
        let (place, refused) =
            held.map_or((None, false), |shown| (Some(shown.place), shown.refused));
        self.next_revision = self.next_revision.wrapping_add(1);
        let drawn = GuestIcon {
            context,
            label,
            size,
            pixels,
            place: place.unwrap_or(u32::MAX),
            revision: self.next_revision,
            unsent: place.is_some(),
            refused,
        };
        self.icons
            .try_insert(icon, drawn)
            .map_err(|_| Errno::OutOfMemory)?;
        Ok(())
    }

    /// Icon `icon` gone from the guest's bar: its slot to withdraw, none for
    /// one never shown.
    pub fn gone(&mut self, icon: u32) -> Option<u64> {
        self.icons
            .remove(&icon)
            .map(|_| slot_of(self.session, icon))
    }

    /// The icons now stand along the guest's bar as `order` has them: each
    /// whose place changed owed presenting again.
    pub fn ordered(&mut self, order: impl Iterator<Item = u32>) {
        for (place, icon) in (0..).zip(order) {
            if let Some(shown) = self.icons.get_mut(&icon) {
                if shown.place != place {
                    shown.place = place;
                    self.next_revision = self.next_revision.wrapping_add(1);
                    shown.revision = self.next_revision;
                    shown.unsent = true;
                }
            }
        }
    }

    /// The slots owed presenting again, each once however often it was drawn
    /// or moved since, onto `out`; one there is no room for stays owed, and
    /// one the desktop refused waits for room.
    pub fn take_unsent(&mut self, out: &mut Vec<u64>) {
        let owed = self
            .icons
            .iter_mut()
            .filter(|(_, shown)| shown.unsent && !shown.refused);
        for (&icon, shown) in owed {
            if out.try_reserve(1).is_err() {
                return;
            }
            shown.unsent = false;
            out.push(slot_of(self.session, icon));
        }
    }

    /// The desktop refused slot `slot_id` for want of room on its bar: it is
    /// owed presenting once room may have come. Whether it is one of these,
    /// refused anew.
    pub fn refused(&mut self, slot_id: u64) -> bool {
        if session_of(slot_id) != self.session {
            return false;
        }
        let Some(shown) = icon_of_slot(slot_id).and_then(|icon| self.icons.get_mut(&icon)) else {
            return false;
        };
        let anew = !shown.refused;
        shown.refused = true;
        shown.unsent = true;
        anew
    }

    /// Room may have come on the desktop's bar: each slot it refused is owed
    /// presenting again.
    pub fn room_came(&mut self) {
        for (_, shown) in &mut self.icons {
            shown.refused = false;
        }
    }

    /// Slot `slot_id`'s declaration, its events reaching `event_endpoint`,
    /// and its picture's BGRA bytes: none for a slot it does not hold, or
    /// one with no picture to show.
    #[must_use]
    pub fn declaration(&self, slot_id: u64, event_endpoint: u64) -> Option<(HostedSlot, &[u8])> {
        let shown = self.icon_of(slot_id)?;
        let label = WindowTitle::new(bounded(&shown.label)).ok()?;
        let [width_px, height_px] = shown.size;
        let picture = HostedPicture::packed(width_px, height_px)?;
        (width_px != 0 && height_px != 0).then_some(())?;
        let slot = HostedSlot {
            slot_id,
            event_endpoint,
            label,
            picture,
            place: shown.place,
            revision: shown.revision,
        };
        Some((slot, &shown.pixels))
    }

    /// The guest click a press on slot `slot_id` is, made under its
    /// declaration of `revision`, its button read in the user's `order`:
    /// none for a slot it does not hold, or a press made under a declaration
    /// since replaced.
    #[must_use]
    pub fn pressed(
        &self,
        slot_id: u64,
        (press, order): (SlotPress, ButtonOrder),
        revision: u32,
    ) -> Option<InputEvent> {
        let shown = self.icon_of(slot_id)?;
        if shown.revision != revision {
            return None;
        }
        let button = order.button(match press {
            SlotPress::Primary => PointerButtonCode::Primary,
            SlotPress::Secondary => PointerButtonCode::Secondary,
            SlotPress::Middle => PointerButtonCode::Middle,
        });
        Some(InputEvent::BarClick {
            icon: icon_of_slot(slot_id)?,
            button,
        })
    }

    /// The slot guest icon `icon` is, where the bar holds it.
    #[must_use]
    pub fn slot(&self, icon: u32) -> Option<u64> {
        self.icons
            .contains_key(&icon)
            .then(|| slot_of(self.session, icon))
    }

    /// The slot `context`'s task's windows stand under: that of its icon
    /// furthest left along the guest's bar, none for a task with none.
    #[must_use]
    pub fn slot_for(&self, context: Context) -> Option<u64> {
        self.icons
            .iter()
            .filter(|(_, shown)| shown.context == context)
            .min_by_key(|&(&icon, shown)| (shown.place, icon))
            .map(|(&icon, _)| slot_of(self.session, icon))
    }

    /// Every slot it holds.
    pub fn slots(&self) -> impl Iterator<Item = u64> + '_ {
        self.icons.keys().map(|&icon| slot_of(self.session, icon))
    }

    /// Every icon forgotten, its slot withdrawn.
    pub fn clear(&mut self) {
        self.icons.clear();
    }

    fn icon_of(&self, slot_id: u64) -> Option<&GuestIcon> {
        if session_of(slot_id) != self.session {
            return None;
        }
        self.icons.get(&icon_of_slot(slot_id)?)
    }
}

#[cfg(test)]
#[path = "guestbar_tests.rs"]
mod tests;
