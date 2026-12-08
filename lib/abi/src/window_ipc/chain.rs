//! What a menu chain belongs to, and the children its owner gives on demand
//! (`plans/RISCOS-EMULATOR.md` RO35, RO36): a chain hangs from one of the
//! caller's windows or one of the hosted slots it presents, a row may have
//! its child given only as the row is reached — rows, or one of the owner's
//! own windows — and an owner may end its own chain.
//!
//! A slot's chain is answered to the application rather than to a window,
//! so each request and event naming an owner has a window form and a slot
//! form, told apart by its operation or event kind; the owner's id sits
//! where a window's does.

use crate::le::{put_u16, put_u64, read_u16, read_u64};
use crate::Errno;

use super::{
    event_reserved_zero, exact_len, nonzero_id, read_menu_outcome, read_titled_menu,
    titled_menu_len, write_menu_outcome, write_titled_menu, AppMenu, AppMenuItemId, WindowEvent,
    WindowRegion, WindowRequest, MENU_ANSWER_REVISION_OFFSET, MENU_CHOSEN_ITEM_OFFSET,
    MENU_CHOSEN_WIRE_END, MENU_CLOSED_WIRE_END, MENU_OWNER_OPEN_WIRE_LEN, OPEN_MENU_ANCHOR_OFFSET,
    OPEN_MENU_ID_OFFSET, OPEN_MENU_MENU_OFFSET, REQUEST_HEADER_LEN, RESTATE_MENU_MENU_OFFSET,
    RESTATE_MENU_REVISION_OFFSET,
};
use crate::le::{put_u32, read_u32};

/// What a menu chain belongs to, and so where its answers go.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum MenuOwner {
    /// One of the caller's windows: its answers are that window's events.
    Window(u64),
    /// One of the hosted slots the caller presents
    /// ([`WindowRequest::SetHostedSlot`]): its answers are the application's,
    /// delivered where the slot's presses are.
    Slot(u64),
}

impl MenuOwner {
    /// The window whose events its answers are; none for a slot's.
    #[must_use]
    pub const fn window(self) -> Option<u64> {
        match self {
            Self::Window(window_id) => Some(window_id),
            Self::Slot(_) => None,
        }
    }

    /// The id it names: a window's, or a slot's.
    #[must_use]
    pub const fn id(self) -> u64 {
        match self {
            Self::Window(id) | Self::Slot(id) => id,
        }
    }

    const fn is_slot(self) -> bool {
        matches!(self, Self::Slot(_))
    }
}

/// Where a menu chain hangs.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MenuAnchor {
    /// A region of the caller's own window, in its client pixels.
    Window {
        /// The window.
        window_id: u64,
        /// The region, whose far edge is a representable window coordinate.
        region: WindowRegion,
    },
    /// The caller's own hosted slot on the icon bar, where the desktop
    /// places it.
    Slot {
        /// The slot.
        slot_id: u64,
    },
}

impl MenuAnchor {
    /// What a chain hanging here belongs to.
    #[must_use]
    pub const fn owner(self) -> MenuOwner {
        match self {
            Self::Window { window_id, .. } => MenuOwner::Window(window_id),
            Self::Slot { slot_id } => MenuOwner::Slot(slot_id),
        }
    }
}

/// The child an owner gives a row that asked for it
/// ([`WindowRequest::GiveMenuChild`]).
// The rows dwarf a window's id: the trade `WindowRequest` already makes for
// a menu it carries inline, so the request stays a `Copy`, allocation-free
// value in a crate that must work before there is a heap.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MenuChild {
    /// A plate of rows, shaped as a menu is; its title, where it states
    /// one, titles the plate in place of the row's label.
    Rows(AppMenu),
    /// One of the owner's own top-level windows, hung where a plate would
    /// hang and living within the chain until the chain lets it go.
    Window(u64),
}

/// Wire operations of the slot forms of [`WindowRequest::OpenMenu`],
/// [`WindowRequest::RestateMenu`] and [`WindowRequest::TakeMenuText`], and
/// of both forms of [`WindowRequest::GiveMenuChild`] and
/// [`WindowRequest::EndMenu`].
pub(super) const OP_OPEN_SLOT_MENU: u16 = 72;
pub(super) const OP_RESTATE_SLOT_MENU: u16 = 73;
pub(super) const OP_TAKE_SLOT_MENU_TEXT: u16 = 74;
pub(super) const OP_GIVE_MENU_CHILD: u16 = 75;
pub(super) const OP_GIVE_SLOT_MENU_CHILD: u16 = 76;
pub(super) const OP_END_MENU: u16 = 77;
pub(super) const OP_END_SLOT_MENU: u16 = 78;

/// Wire events of the slot forms of [`WindowEvent::MenuClosed`] and
/// [`WindowEvent::MenuChosen`], and of both forms of
/// [`WindowEvent::MenuChildWanted`] and [`WindowEvent::MenuChildLeft`].
pub(super) const EV_SLOT_MENU_CLOSED: u16 = 45;
pub(super) const EV_SLOT_MENU_CHOSEN: u16 = 46;
pub(super) const EV_MENU_CHILD_WANTED: u16 = 47;
pub(super) const EV_SLOT_MENU_CHILD_WANTED: u16 = 48;
pub(super) const EV_MENU_CHILD_LEFT: u16 = 49;
pub(super) const EV_SLOT_MENU_CHILD_LEFT: u16 = 50;

/// Byte offsets shared by every request naming a chain: its owner's id and
/// the open.
const OWNER_OFFSET: usize = REQUEST_HEADER_LEN;
const OPEN_OFFSET: usize = OPEN_MENU_ID_OFFSET;

/// Byte offset of a slot open's titled menu: no anchor region precedes it.
const OPEN_SLOT_MENU_OFFSET: usize = OPEN_OFFSET + 8;

/// Byte offsets of a gift's row, its child's kind, and the child.
const GIVE_ITEM_OFFSET: usize = OPEN_OFFSET + 8;
const GIVE_KIND_OFFSET: usize = GIVE_ITEM_OFFSET + 2;
const GIVE_CHILD_OFFSET: usize = GIVE_KIND_OFFSET + 2;
const GIVE_WINDOW_WIRE_LEN: usize = GIVE_CHILD_OFFSET + 8;

/// A gift's child kinds on the wire.
const CHILD_ROWS: u8 = 1;
const CHILD_WINDOW: u8 = 2;

/// Encoded size of an open of `menu`, hanging from `anchor`.
pub(super) const fn open_wire_len(anchor: MenuAnchor, menu: &AppMenu) -> usize {
    let at = match anchor {
        MenuAnchor::Window { .. } => OPEN_MENU_MENU_OFFSET,
        MenuAnchor::Slot { .. } => OPEN_SLOT_MENU_OFFSET,
    };
    at + menu_len(menu)
}

/// Encoded size of a gift of `child`.
pub(super) const fn give_wire_len(child: &MenuChild) -> usize {
    match child {
        MenuChild::Rows(menu) => GIVE_CHILD_OFFSET + menu_len(menu),
        MenuChild::Window(_) => GIVE_WINDOW_WIRE_LEN,
    }
}

const fn menu_len(menu: &AppMenu) -> usize {
    titled_menu_len(
        menu.len(),
        menu.text_len as usize,
        menu.title.len_byte() as usize,
    )
}

/// The operation a request naming a chain of `owner` is sent as: its window
/// form's or its slot form's.
pub(super) const fn sent_as(owner: MenuOwner, window: u16, slot: u16) -> u16 {
    if owner.is_slot() {
        slot
    } else {
        window
    }
}

/// Whether `op` is a request naming a chain.
pub(super) const fn is_op(op: u16) -> bool {
    slot_form(op).is_some()
}

/// Whether `op`, a request naming a chain, names a slot's; none for any
/// other operation.
const fn slot_form(op: u16) -> Option<bool> {
    match op {
        super::OP_OPEN_MENU
        | super::OP_RESTATE_MENU
        | super::OP_TAKE_MENU_TEXT
        | OP_GIVE_MENU_CHILD
        | OP_END_MENU => Some(false),
        OP_OPEN_SLOT_MENU
        | OP_RESTATE_SLOT_MENU
        | OP_TAKE_SLOT_MENU_TEXT
        | OP_GIVE_SLOT_MENU_CHILD
        | OP_END_SLOT_MENU => Some(true),
        _ => None,
    }
}

/// Write `request`'s operands, where it names a chain.
pub(super) fn write_operands(request: &WindowRequest, out: &mut [u8]) {
    match *request {
        WindowRequest::OpenMenu {
            anchor,
            open_id,
            ref menu,
        } => {
            put_u64(out, OWNER_OFFSET, anchor.owner().id());
            put_u64(out, OPEN_OFFSET, open_id);
            let at = match anchor {
                MenuAnchor::Window { region, .. } => {
                    region.write_to(out, OPEN_MENU_ANCHOR_OFFSET);
                    OPEN_MENU_MENU_OFFSET
                }
                MenuAnchor::Slot { .. } => OPEN_SLOT_MENU_OFFSET,
            };
            write_titled_menu(out, at, menu);
        }
        WindowRequest::RestateMenu {
            owner,
            open_id,
            revision,
            ref menu,
        } => {
            put_u64(out, OWNER_OFFSET, owner.id());
            put_u64(out, OPEN_OFFSET, open_id);
            put_u32(out, RESTATE_MENU_REVISION_OFFSET, revision);
            write_titled_menu(out, RESTATE_MENU_MENU_OFFSET, menu);
        }
        WindowRequest::TakeMenuText { owner, open_id }
        | WindowRequest::EndMenu { owner, open_id } => {
            put_u64(out, OWNER_OFFSET, owner.id());
            put_u64(out, OPEN_OFFSET, open_id);
        }
        WindowRequest::GiveMenuChild {
            owner,
            open_id,
            item,
            ref child,
        } => {
            put_u64(out, OWNER_OFFSET, owner.id());
            put_u64(out, OPEN_OFFSET, open_id);
            put_u16(out, GIVE_ITEM_OFFSET, item.get());
            match child {
                MenuChild::Rows(menu) => {
                    out[GIVE_KIND_OFFSET] = CHILD_ROWS;
                    write_titled_menu(out, GIVE_CHILD_OFFSET, menu);
                }
                MenuChild::Window(window_id) => {
                    out[GIVE_KIND_OFFSET] = CHILD_WINDOW;
                    put_u64(out, GIVE_CHILD_OFFSET, *window_id);
                }
            }
        }
        _ => {}
    }
}

/// Decode a request naming a chain, of operation `op`: no id is zero, an
/// open's menu has rows, and a gift's child is rows or a window and nothing
/// else.
pub(super) fn read(op: u16, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    let Some(slot) = slot_form(op) else {
        return Err(Errno::NotSupported);
    };
    if bytes.len() < MENU_OWNER_OPEN_WIRE_LEN {
        return Err(Errno::BufferTooSmall);
    }
    let id = nonzero_id(read_u64(bytes, OWNER_OFFSET))?;
    let owner = if slot {
        MenuOwner::Slot(id)
    } else {
        MenuOwner::Window(id)
    };
    let open_id = nonzero_id(read_u64(bytes, OPEN_OFFSET))?;
    // Each menu is read first: its block, which lies past every fixed field,
    // is what proves the frame long enough to read them.
    match op {
        super::OP_OPEN_MENU => {
            let menu = read_titled_menu(bytes, OPEN_MENU_MENU_OFFSET)?;
            Ok(WindowRequest::OpenMenu {
                anchor: MenuAnchor::Window {
                    window_id: id,
                    region: WindowRegion::read_at(bytes, OPEN_MENU_ANCHOR_OFFSET)?,
                },
                open_id,
                menu,
            })
        }
        OP_OPEN_SLOT_MENU => Ok(WindowRequest::OpenMenu {
            anchor: MenuAnchor::Slot { slot_id: id },
            open_id,
            menu: read_titled_menu(bytes, OPEN_SLOT_MENU_OFFSET)?,
        }),
        super::OP_RESTATE_MENU | OP_RESTATE_SLOT_MENU => {
            let menu = read_titled_menu(bytes, RESTATE_MENU_MENU_OFFSET)?;
            Ok(WindowRequest::RestateMenu {
                owner,
                open_id,
                revision: read_u32(bytes, RESTATE_MENU_REVISION_OFFSET),
                menu,
            })
        }
        super::OP_TAKE_MENU_TEXT | OP_TAKE_SLOT_MENU_TEXT => {
            exact_len(bytes, MENU_OWNER_OPEN_WIRE_LEN)?;
            Ok(WindowRequest::TakeMenuText { owner, open_id })
        }
        OP_END_MENU | OP_END_SLOT_MENU => {
            exact_len(bytes, MENU_OWNER_OPEN_WIRE_LEN)?;
            Ok(WindowRequest::EndMenu { owner, open_id })
        }
        OP_GIVE_MENU_CHILD | OP_GIVE_SLOT_MENU_CHILD => read_give(owner, open_id, bytes),
        _ => Err(Errno::NotSupported),
    }
}

/// Decode a [`WindowRequest::GiveMenuChild`]'s row and child.
fn read_give(owner: MenuOwner, open_id: u64, bytes: &[u8]) -> Result<WindowRequest, Errno> {
    if bytes.len() < GIVE_CHILD_OFFSET {
        return Err(Errno::BufferTooSmall);
    }
    let item = AppMenuItemId::new(read_u16(bytes, GIVE_ITEM_OFFSET))?;
    if bytes[GIVE_KIND_OFFSET + 1] != 0 {
        return Err(Errno::BadMagic);
    }
    let child = match bytes[GIVE_KIND_OFFSET] {
        CHILD_ROWS => MenuChild::Rows(read_titled_menu(bytes, GIVE_CHILD_OFFSET)?),
        CHILD_WINDOW => {
            exact_len(bytes, GIVE_WINDOW_WIRE_LEN)?;
            MenuChild::Window(nonzero_id(read_u64(bytes, GIVE_CHILD_OFFSET))?)
        }
        _ => return Err(Errno::OutOfRange),
    };
    Ok(WindowRequest::GiveMenuChild {
        owner,
        open_id,
        item,
        child,
    })
}

/// Write `event`, a chain's answer or asking, into its already headed frame:
/// its kind, its owner's id where a window's goes, the open and the revision
/// of its rows, then the outcome or the row. A no-op for any other event.
pub(super) fn write_event(event: &WindowEvent, out: &mut [u8; WindowEvent::WIRE_LEN]) {
    let (owner, open_id, revision, kinds) = match *event {
        WindowEvent::MenuClosed {
            owner,
            open_id,
            revision,
            outcome,
        } => {
            write_menu_outcome(out, outcome);
            (
                owner,
                open_id,
                revision,
                (super::EV_MENU_CLOSED, EV_SLOT_MENU_CLOSED),
            )
        }
        WindowEvent::MenuChosen {
            owner,
            open_id,
            revision,
            item,
        } => {
            put_u16(out, MENU_CHOSEN_ITEM_OFFSET, item.get());
            (
                owner,
                open_id,
                revision,
                (super::EV_MENU_CHOSEN, EV_SLOT_MENU_CHOSEN),
            )
        }
        WindowEvent::MenuChildWanted {
            owner,
            open_id,
            revision,
            item,
        } => {
            put_u16(out, MENU_CHOSEN_ITEM_OFFSET, item.get());
            (
                owner,
                open_id,
                revision,
                (EV_MENU_CHILD_WANTED, EV_SLOT_MENU_CHILD_WANTED),
            )
        }
        WindowEvent::MenuChildLeft {
            owner,
            open_id,
            revision,
            item,
        } => {
            put_u16(out, MENU_CHOSEN_ITEM_OFFSET, item.get());
            (
                owner,
                open_id,
                revision,
                (EV_MENU_CHILD_LEFT, EV_SLOT_MENU_CHILD_LEFT),
            )
        }
        _ => return,
    };
    let (window_kind, slot_kind) = kinds;
    put_u16(
        out,
        6,
        if owner.is_slot() {
            slot_kind
        } else {
            window_kind
        },
    );
    put_u64(out, 8, owner.id());
    put_u64(out, 16, open_id);
    put_u32(out, MENU_ANSWER_REVISION_OFFSET, revision);
}

/// Decode a chain's answer or asking of event kind `kind`, if it is one:
/// its owner's id never zero, as its open's is not, and nothing past what
/// it carries.
pub(super) fn read_event(kind: u16, bytes: &[u8]) -> Option<Result<WindowEvent, Errno>> {
    let slot = match kind {
        super::EV_MENU_CLOSED
        | super::EV_MENU_CHOSEN
        | EV_MENU_CHILD_WANTED
        | EV_MENU_CHILD_LEFT => false,
        EV_SLOT_MENU_CLOSED
        | EV_SLOT_MENU_CHOSEN
        | EV_SLOT_MENU_CHILD_WANTED
        | EV_SLOT_MENU_CHILD_LEFT => true,
        _ => return None,
    };
    Some(read_answer(kind, slot, bytes))
}

fn read_answer(kind: u16, slot: bool, bytes: &[u8]) -> Result<WindowEvent, Errno> {
    let id = nonzero_id(read_u64(bytes, 8))?;
    let owner = if slot {
        MenuOwner::Slot(id)
    } else {
        MenuOwner::Window(id)
    };
    let open_id = nonzero_id(read_u64(bytes, 16))?;
    let revision = read_u32(bytes, MENU_ANSWER_REVISION_OFFSET);
    if matches!(kind, super::EV_MENU_CLOSED | EV_SLOT_MENU_CLOSED) {
        event_reserved_zero(bytes, MENU_CLOSED_WIRE_END)?;
        return Ok(WindowEvent::MenuClosed {
            owner,
            open_id,
            revision,
            outcome: read_menu_outcome(bytes)?,
        });
    }
    event_reserved_zero(bytes, MENU_CHOSEN_WIRE_END)?;
    let item = AppMenuItemId::new(read_u16(bytes, MENU_CHOSEN_ITEM_OFFSET))?;
    Ok(match kind {
        super::EV_MENU_CHOSEN | EV_SLOT_MENU_CHOSEN => WindowEvent::MenuChosen {
            owner,
            open_id,
            revision,
            item,
        },
        EV_MENU_CHILD_WANTED | EV_SLOT_MENU_CHILD_WANTED => WindowEvent::MenuChildWanted {
            owner,
            open_id,
            revision,
            item,
        },
        _ => WindowEvent::MenuChildLeft {
            owner,
            open_id,
            revision,
            item,
        },
    })
}

#[cfg(test)]
#[path = "chain_tests.rs"]
mod tests;
