//! The application strip: one slot per running application.
//!
//! An icon bar lists *applications*, not windows. Each slot is one running
//! application as the desktop session resolved it: its display name and icon
//! from the bundle the kernel attested owns the process, the windows it
//! currently owns, and — when it declared one over the window channel — the
//! menu a secondary press opens and whether it handles the primary click
//! itself.
//!
//! The windows themselves stay in the [`TaskList`](crate::TaskList): that is
//! the one window registry, and a slot names its windows by id rather than
//! holding a second copy of their state. A slot with more than one window
//! opens a [`WindowPicker`](crate::WindowPicker) on hover, which is where a
//! window is chosen.
//!
//! The strip holds no authority: it renders what the session resolved and
//! reports typed outcomes. The declaration's event route stays with the
//! session — the bar never learns where an application's mailbox is.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::window_ipc::{AppBarClick, AppMenu};
use tairix_abi::ProcId;
use tairix_controls::damage;
use tairix_controls::{ControlState, PointerState, TaskbarItem};
use tairix_geometry::{Rect, Region};
use tairix_icon::IconKind;
use tairix_raster::Surface;

use crate::tasks::TaskId;

/// A guest application's slot, which its host presents beside its own: the
/// host's number for it, and the revision of the declaration it shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hosted {
    /// The host's number for the slot.
    pub slot_id: u64,
    /// The host's revision of the declaration.
    pub revision: u32,
}

/// The identity an application's information panel states, read from the
/// bundle's **signed** manifest.
///
/// The panel is drawn by the session in system chrome, so its text comes from
/// what the bundle's signer said rather than from anything the running
/// process claims: an application cannot state an identity that is not its
/// own. A field the manifest omits is simply absent from the panel.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AppIdentity {
    /// The bundle's human-readable name.
    pub name: String,
    /// The bundle's version string.
    pub version: String,
    /// The bundle's one-line purpose, when it states one.
    pub purpose: Option<String>,
    /// The bundle's author attribution, when it names one.
    pub author: Option<String>,
}

/// One running application, as the session resolved it for the bar.
///
/// Compared by value, including its artwork's pixels: the session re-derives
/// the whole strip whenever anything about the running set *might* have
/// moved, which is far more often than anything does, so the bar decides
/// what to repaint by what actually changed rather than by having been
/// handed a strip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppSlot {
    label: String,
    icon: IconKind,
    artwork: Option<Surface>,
    windows: Vec<TaskId>,
    menu: AppMenu,
    click: AppBarClick,
    revision: u32,
    identity: AppIdentity,
    owner: ProcId,
    hosted: Option<Hosted>,
}

impl AppSlot {
    /// A slot for the application process `owner`, with the given display
    /// label and class glyph: no windows, no declaration, and the label as its
    /// whole identity. A row chosen from its menu is answered to `owner`.
    #[must_use]
    pub fn new(owner: ProcId, label: impl Into<String>, icon: IconKind) -> Self {
        let label = label.into();
        Self {
            identity: AppIdentity {
                name: label.clone(),
                ..AppIdentity::default()
            },
            label,
            icon,
            artwork: None,
            windows: Vec::new(),
            menu: AppMenu::EMPTY,
            // Nothing declared: the session raises the window this slot was
            // derived from, and an application with none is asked nothing.
            click: AppBarClick::Raise,
            revision: 0,
            owner,
            hosted: None,
        }
    }

    /// This slot as guest slot `slot_id` of its owner, which hosts it, shown
    /// from its declaration of `revision`: every press on it is its host's to
    /// answer.
    #[must_use]
    pub const fn with_hosted(mut self, slot_id: u64, revision: u32) -> Self {
        self.hosted = Some(Hosted { slot_id, revision });
        self
    }

    /// The guest slot of its owner this is, none for the owner's own.
    #[must_use]
    pub const fn hosted(&self) -> Option<Hosted> {
        self.hosted
    }

    /// The process this slot stands for.
    #[must_use]
    pub const fn owner(&self) -> ProcId {
        self.owner
    }

    /// This slot with the application's own rasterised icon artwork.
    #[must_use]
    pub fn with_artwork(mut self, artwork: Surface) -> Self {
        self.artwork = Some(artwork);
        self
    }

    /// This slot owning `windows`, in the order they opened.
    #[must_use]
    pub fn with_windows(mut self, windows: Vec<TaskId>) -> Self {
        self.windows = windows;
        self
    }

    /// This slot carrying the application's icon-bar declaration: the menu a
    /// secondary press opens, and what a primary click does.
    #[must_use]
    pub fn with_declaration(mut self, menu: AppMenu, click: AppBarClick) -> Self {
        self.menu = menu;
        self.click = click;
        self
    }

    /// This slot with the application's own `revision` of its declaration,
    /// which every answer its menu gives carries back.
    #[must_use]
    pub fn with_revision(mut self, revision: u32) -> Self {
        self.revision = revision;
        self
    }

    /// This slot with the identity its information panel states.
    #[must_use]
    pub fn with_identity(mut self, identity: AppIdentity) -> Self {
        self.identity = identity;
        self
    }

    /// The application's display label (read by context surfaces, never
    /// drawn on the slot itself).
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The application's class glyph, drawn when no artwork is available.
    #[must_use]
    pub fn icon(&self) -> IconKind {
        self.icon
    }

    /// The application's rasterised icon artwork, if the session loaded one.
    #[must_use]
    pub fn artwork(&self) -> Option<&Surface> {
        self.artwork.as_ref()
    }

    /// The windows this application owns, in the order they opened.
    #[must_use]
    pub fn windows(&self) -> &[TaskId] {
        &self.windows
    }

    /// The menu a secondary press on the slot opens. Empty when the
    /// application declared none, which the bar honours by opening nothing.
    #[must_use]
    pub fn menu(&self) -> &AppMenu {
        &self.menu
    }

    /// What a primary click on the slot does.
    #[must_use]
    pub fn click(&self) -> AppBarClick {
        self.click
    }

    /// The application's own revision of the declaration this slot carries.
    #[must_use]
    pub fn revision(&self) -> u32 {
        self.revision
    }

    /// The identity the application's information panel states.
    #[must_use]
    pub fn identity(&self) -> &AppIdentity {
        &self.identity
    }
}

/// The application strip: the resolved slots in display order plus hover
/// state.
#[derive(Clone, Debug, Default)]
pub struct AppStrip {
    apps: Vec<AppSlot>,
    hover: Option<usize>,
}

impl AppStrip {
    /// An empty strip.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the strip's slots with the session's freshly resolved ones,
    /// reporting the pixels that changed — `slots` being the strip's screen
    /// rectangles in slot order and `strip` the whole region they are laid
    /// out in.
    ///
    /// The session re-derives the strip on every wake that could have moved
    /// it, so most pushes land the set already there: comparing is what keeps
    /// an unchanged push from repainting a full-width bar, and it costs a
    /// memcmp of a handful of icon-sized pictures against the blend it saves.
    /// A changed slot owes its own rectangle; a changed *count* re-lays every
    /// rectangle inside the strip, which is not one slot's damage but the
    /// region's.
    ///
    /// A hover that no longer names a slot is dropped, so the strip can
    /// never highlight a slot that is gone. That can only happen as the count
    /// shrinks, which already owes the region — as does a slot `slots` names
    /// no rectangle for, because a report that named nothing would leave its
    /// pixels stale.
    pub(crate) fn set_apps(
        &mut self,
        apps: Vec<AppSlot>,
        slots: &[Rect],
        strip: Rect,
        damage: &mut Region,
    ) {
        if apps.len() == self.apps.len() {
            for (index, (was, now)) in self.apps.iter().zip(&apps).enumerate() {
                if was != now {
                    damage.add(slots.get(index).copied().unwrap_or(strip));
                }
            }
        } else {
            damage.add(strip);
        }
        self.hover = self.hover.filter(|&index| index < apps.len());
        self.apps = apps;
    }

    /// The resolved slots, in display order.
    #[must_use]
    pub fn apps(&self) -> &[AppSlot] {
        &self.apps
    }

    /// The slot standing for the process `owner`, if the strip holds one.
    #[must_use]
    pub fn owned_by(&self, owner: ProcId) -> Option<&AppSlot> {
        self.apps.iter().find(|app| app.owner == owner)
    }

    /// The slot at `index`, if any.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&AppSlot> {
        self.apps.get(index)
    }

    /// Where `owner`'s guest slot `slot_id` stands on the strip.
    #[must_use]
    pub fn position_of_hosted(&self, owner: ProcId, slot_id: u64) -> Option<usize> {
        self.apps.iter().position(|app| {
            app.owner == owner && app.hosted.is_some_and(|hosted| hosted.slot_id == slot_id)
        })
    }

    /// The number of running applications on the strip.
    #[must_use]
    pub fn len(&self) -> usize {
        self.apps.len()
    }

    /// Whether no application is on the strip.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }

    /// The hovered slot index, if the pointer rests on one.
    #[must_use]
    pub fn hover(&self) -> Option<usize> {
        self.hover
    }

    /// Track the hovered slot, reporting the slot the hover left and the slot
    /// it arrived on — `slots` being the strip's screen rectangles in slot
    /// order — and answering whether it moved.
    ///
    /// A hover is drawn on one slot at a time, so those two rectangles are the
    /// whole of what a crossing changes; the shared mark-move rule reports
    /// them, so the strip cannot grow its own idea of what a hover costs.
    pub(crate) fn set_hover(
        &mut self,
        hover: Option<usize>,
        slots: &[Rect],
        damage: &mut Region,
    ) -> bool {
        let hover = hover.filter(|&index| index < self.apps.len());
        if !damage::move_mark(self.hover, hover, |index| slots.get(index).copied(), damage) {
            return false;
        }
        self.hover = hover;
        true
    }

    /// The shared control for the slot at `index`, ready to paint: an
    /// icon-only [`TaskbarItem`] carrying the application's identity and the
    /// strip's hover state.
    #[must_use]
    pub(crate) fn item(&self, index: usize) -> Option<TaskbarItem> {
        self.apps.get(index)?;
        let pointer = if self.hover == Some(index) {
            PointerState::Hover
        } else {
            PointerState::None
        };
        Some(
            TaskbarItem::new(self.apps[index].icon)
                .with_state(ControlState::idle().with_pointer(pointer)),
        )
    }
}
