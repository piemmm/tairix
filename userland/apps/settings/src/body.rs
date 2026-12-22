//! What the pane on show draws in the content column.
//!
//! Four shapes, and the registry decides which from the pane's own row: a
//! stated absence, a form of settables, the mounted volumes, or a read-only
//! column of machine readings.
//!
//! The shell asks this what to measure, what to draw, and how it scrolls.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::{BundleId, Errno};
use tairix_browse::FilerPreferences;
use tairix_controls::{FieldControl, ScrollModel, ScrollRange};
use tairix_geometry::{Rect, Scale};
use tairix_icon::IconArtwork;
use tairix_raster::Surface;
use tairix_sysconfig::SystemConfig;
use tairix_theme::{CursorSetId, Theme};
use tairix_wallpaper::{CatalogItem, DesktopSettings};

use crate::accounts::{AccountFacts, AccountSetting};
use crate::civil::CivilChoices;
use crate::effects::EffectsReading;
use crate::facts::{Facts, MachineFacts};
use crate::fileshare::{Held, ShareEdit};
use crate::form::{Documents, Form, Owner, TextChoices};
use crate::network::{IfaceSetting, NetworkFacts};
use crate::pi::Cooling;
use crate::registry::{PaneContent, PaneRow};
use crate::saver::SaverEntry;
use crate::services::ServicesKnown;
use crate::sharing::SharesKnown;
use crate::sound::SoundReading;
use crate::statement;
use crate::volumes::{Readings, VolumeReading};
use crate::wifi::{WifiReading, WifiView};
use tairix_abi::zone::ZoneName;
use tairix_controls::ColumnPlace;

/// What a pane built to replace another carries over from it: the edits the
/// reader staged but has not applied, what they were doing on the Wi-Fi pane,
/// and each masked entry they typed.
pub(crate) struct Carried {
    pub(crate) interfaces: Vec<(IfaceSetting, String)>,
    pub(crate) accounts: Vec<(AccountSetting, String)>,
    pub(crate) shares: Vec<ShareEdit>,
    pub(crate) sign_in: Option<(usize, bool)>,
    pub(crate) wifi_view: WifiView,
    pub(crate) secrets: Vec<(Owner, FieldControl)>,
}

impl Carried {
    /// Nothing carried: what a body with no form holds.
    pub(crate) fn none() -> Self {
        Self {
            interfaces: Vec::new(),
            accounts: Vec::new(),
            shares: Vec::new(),
            sign_in: None,
            wifi_view: WifiView::default(),
            secrets: Vec::new(),
        }
    }
}

/// Everything a body is built from: what the shell has been answered so
/// far, and the document every settable row reads.
///
/// A pane opens on whatever has arrived — nothing at all, at first — and is
/// rebuilt when the rest lands, so none of these is awaited.
pub(crate) struct Answered<'a> {
    /// The desktop's own settings document.
    pub(crate) settings: &'a DesktopSettings,
    /// The file manager's settings, from the same document, or `None` while
    /// they have not been read.
    pub(crate) files: Option<&'a FilerPreferences>,
    /// The cursor sets the desktop answered with.
    pub(crate) cursor_sets: &'a [CursorSetId],
    /// The shipped pictures the desktop answered with.
    pub(crate) catalog: &'a [CatalogItem],
    /// The screensavers the desktop answered with; empty until it has.
    pub(crate) savers: &'a [SaverEntry],
    /// The font store's families and the theme's own text, once listed.
    pub(crate) text: Option<&'a TextChoices>,
    /// The output the desktop is drawn on, once the desktop has said.
    pub(crate) output: Option<(u32, u32)>,
    /// The delegated zone store's regions and places, once it has arrived.
    pub(crate) civil: Option<&'static CivilChoices>,
    /// The machine's own time zone, as the desktop states it.
    pub(crate) machine_zone: Option<ZoneName>,
    /// The mounted volumes a walk last read to its end, `None` until one has.
    pub(crate) volumes: Option<&'a [VolumeReading]>,
    /// What is known of the network shares among them.
    pub(crate) shares: &'a SharesKnown,
    /// What is known of the services other computers reach.
    pub(crate) services: &'a ServicesKnown,
    /// The machine's boot-time configuration, or `None` while the read has
    /// not landed. Absent is not the same fact as a store of defaults, so
    /// a machine row with no reading says so rather than showing one.
    pub(crate) config: Option<&'a SystemConfig>,
    /// The machine readings the caller took for the panes that state them.
    pub(crate) machine: &'a MachineFacts,
    /// The network readings the caller took for the panes that state them.
    pub(crate) network: &'a NetworkFacts,
    /// The per-interface edits a returning networking pane carries, which
    /// is none for every other pane.
    pub(crate) staged: &'a [(IfaceSetting, String)],
    /// The account readings the caller took for the pane that states them.
    pub(crate) accounts: &'a AccountFacts,
    /// The per-account edits a returning Users pane carries, which is none
    /// for every other pane.
    pub(crate) staged_accounts: &'a [(AccountSetting, String)],
    /// The shares document, and the share and sign-in edits a returning File
    /// Sharing pane carries.
    pub(crate) sharing: Held<'a>,
    /// The sources the desktop said have notified, or `None` while it has
    /// not said.
    pub(crate) notify_sources: Option<&'a [BundleId]>,
    /// The sound devices and captures, or `None` while not read.
    pub(crate) sound: Option<&'a SoundReading>,
    /// What the wireless service answered, or `None` while nothing has.
    pub(crate) wifi: Option<&'a Rc<WifiReading>>,
    /// What the reader was doing on the Wi-Fi pane a body built again
    /// replaces.
    pub(crate) wifi_view: &'a WifiView,
    /// What the cooling service has answered.
    pub(crate) cooling: &'a Cooling,
    /// The user's sound choices, or `None` while not read.
    pub(crate) effects: Option<&'a EffectsReading>,
    /// Why the desktop last would not lock the screen, if it would not.
    pub(crate) lock_refusal: Option<Errno>,
    /// Why the desktop last would not show the screensaver, if it would not.
    pub(crate) preview_refusal: Option<Errno>,
}

impl Answered<'_> {
    /// The stores a form's rows are built from.
    fn documents(&self) -> Documents<'_> {
        Documents {
            settings: self.settings,
            files: self.files,
            cursor_sets: self.cursor_sets,
            catalog: self.catalog,
            savers: self.savers,
            text: self.text,
            output: self.output,
            civil: self.civil,
            machine_zone: self.machine_zone.as_ref(),
            config: self.config,
            addressing: &self.network.addressing,
            staged: self.staged,
            resolvers: self.network.resolvers_slice(),
            sound: self.sound,
            wifi: self.wifi,
            wifi_view: self.wifi_view,
            cooling: self.cooling,
            shares: self.shares,
            services: self.services,
            discarded: &[],
            effects: self.effects,
            accounts: self.accounts,
            staged_accounts: self.staged_accounts,
            sharing: &self.sharing,
            notify_sources: self.notify_sources,
            sources_full: false,
            lock_refusal: self.lock_refusal,
            preview_refusal: self.preview_refusal,
        }
    }
}

/// The content column's contents.
pub(crate) enum Body {
    /// The pane composes no controls and says why: what this system does
    /// not have, or where the setting is reached instead.
    Statement,
    /// A form of settables over the desktop's settings document, boxed as
    /// by far the largest body.
    Form(Box<Form>),
    /// The mounted volumes: one read-only card each, discovered rather than
    /// declared.
    Volumes(Readings),
    /// A read-only column of machine readings: what this machine is, or
    /// what its clock says.
    Facts(Facts),
}

impl Body {
    /// What `pane` draws, from what the shell has been answered.
    pub(crate) fn of(pane: &PaneRow, answered: &Answered<'_>) -> Self {
        match pane.content() {
            None => Self::Statement,
            Some(PaneContent::Form(composition)) => {
                Self::Form(Box::new(Form::new(composition, &answered.documents())))
            }
            Some(PaneContent::Volumes) => {
                Self::Volumes(Readings::new(answered.volumes, answered.shares.refused))
            }
            Some(PaneContent::About) => Self::Facts(Facts::about(answered.machine)),
            Some(PaneContent::Clock) => {
                let zones = answered.civil.map(|civil| civil.zones);
                let machine = answered.machine_zone.as_ref().map(ZoneName::as_str);
                let (clock, _) = tairix_wallpaper::civil_clock(zones, answered.settings, machine);
                Self::Facts(Facts::clock(answered.machine, &clock, zones))
            }
        }
    }

    /// The form this body composes, if it composes one.
    pub(crate) const fn form(&self) -> Option<&Form> {
        match self {
            Self::Form(form) => Some(form),
            Self::Statement | Self::Volumes(_) | Self::Facts(_) => None,
        }
    }

    /// The form this body composes, to route an event into.
    pub(crate) const fn form_mut(&mut self) -> Option<&mut Form> {
        match self {
            Self::Form(form) => Some(form),
            Self::Statement | Self::Volumes(_) | Self::Facts(_) => None,
        }
    }

    /// Whether this body composes controls a reader can act on.
    ///
    /// What decides whether the pane column is on the focus ring in its own
    /// right: a body with controls is reachable whether or not it is long
    /// enough to scroll, while one that only scrolls is reachable exactly
    /// when there is something to scroll.
    pub(crate) const fn composes_controls(&self) -> bool {
        self.form().is_some()
    }

    /// Whether this body stages a change to the machine's boot-time store,
    /// and so needs that store read before its rows can show anything.
    pub(crate) fn stages_machine_settings(&self) -> bool {
        self.composition()
            .is_some_and(crate::form::Composition::reads_machine)
    }

    /// Which settings this body composes, for a caller asking what it
    /// reads rather than what it draws.
    pub(crate) fn composition(&self) -> Option<crate::form::Composition> {
        self.form().map(Form::composition)
    }

    /// Take what a body built to replace this one carries over; this one is
    /// about to be dropped, so nothing is copied.
    pub(crate) fn take_carried(&mut self) -> Carried {
        self.form_mut()
            .map_or_else(Carried::none, Form::take_carried)
    }

    /// Put each taken masked entry back where its settable now stands.
    pub(crate) fn restore_secrets(&mut self, carried: Vec<(Owner, FieldControl)>) {
        if let Some(form) = self.form_mut() {
            form.restore_secrets(carried);
        }
    }

    /// Whether a row holds the pointer until it resolves, wherever the pointer
    /// has gone: a choice list open, which hangs outside the pane's own
    /// column, or a slider being dragged.
    pub(crate) fn mid_gesture(&self) -> bool {
        self.form().is_some_and(Form::mid_gesture)
    }

    /// The height the body itself needs in a column `width` pixels wide.
    pub(crate) fn measured_height(
        &self,
        pane: &PaneRow,
        width: u32,
        scale: Scale,
        theme: &Theme,
    ) -> u32 {
        match self {
            Self::Statement => statement::measured_height(pane, width, scale, theme),
            Self::Form(form) => form.measured_height(width, scale, theme),
            Self::Volumes(readings) => readings.measured_height(width, scale, theme),
            Self::Facts(facts) => facts.measured_height(width, scale, theme),
        }
    }

    /// The scroll model the pane's `column` moves through, in physical
    /// pixels, a [`line_step`] a line.
    pub(crate) fn scroll_model(
        &self,
        pane: &PaneRow,
        column: Rect,
        (scale, theme, offset): (Scale, &Theme, u64),
    ) -> ScrollModel {
        let range = ScrollRange::new(
            u64::from(self.measured_height(pane, column.width, scale, theme)),
            u64::from(column.height),
            offset,
        );
        ScrollModel::in_pixels(range, line_step(scale, theme))
    }

    /// Adopt the desktop settings the session now holds.
    pub(crate) fn adopt(&mut self, settings: &DesktopSettings) {
        match self {
            Self::Form(form) => form.adopt(settings),
            // None reads the desktop's document: one states the registry's
            // own words, the others the machine's volumes and readings.
            Self::Statement | Self::Volumes(_) | Self::Facts(_) => {}
        }
    }

    /// Adopt the file manager's settings the session now holds, or `None`
    /// where they could not be read.
    pub(crate) fn adopt_files(&mut self, files: Option<&FilerPreferences>) {
        match self {
            Self::Form(form) => form.adopt_files(files),
            Self::Statement | Self::Volumes(_) | Self::Facts(_) => {}
        }
    }

    /// Draw the body into `surface`, laid out unscrolled: a scrolling column
    /// is shown through the shell's view.
    pub(crate) fn render(
        &self,
        surface: &mut Surface,
        pane: &PaneRow,
        place: ColumnPlace<'_>,
        artwork: &mut dyn IconArtwork,
    ) {
        match self {
            Self::Statement => {
                statement::render(surface, pane, place.bounds, place.scale, place.theme);
            }
            Self::Form(form) => form.render(surface, place),
            Self::Volumes(readings) => {
                readings.render(surface, place.bounds, place.scale, place.theme, artwork);
            }
            Self::Facts(facts) => facts.render(surface, place.bounds, place.scale, place.theme),
        }
    }

    /// Draw the choice list a composed pane has open, which the shell paints
    /// above everything the pane shares the window with.
    pub(crate) fn render_popup(&self, surface: &mut Surface, place: ColumnPlace<'_>) {
        if let Some(form) = self.form() {
            form.render_popup(surface, place);
        }
    }
}

/// How far a line step moves a column of rows or plates: a control's height at
/// the desktop's density, so an arrow or an end button moves one row.
pub(crate) fn line_step(scale: Scale, theme: &Theme) -> u64 {
    u64::from(scale.scale_length(theme.metrics().control_height).max(1))
}
