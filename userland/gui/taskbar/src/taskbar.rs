//! The taskbar itself: its placement configuration and live state.
//!
//! [`Taskbar`] ties the permanent leading launcher button (Library), the
//! [`LibraryPopup`], the [`TaskList`], the [`NotificationArea`],
//! and the [`SwitchboardTray`] capsule to a [`TaskbarConfig`] (which screen
//! edge, how thick, and the per-region extents) and the active [`Theme`]. It
//! produces a [`BarLayout`] on demand from the current state and answers
//! pointer hits for input routing.
//!
//! The bar owns a copy of the active theme so its layout, hit-testing, and
//! painting all read one definition — the radius a hit-test assumes and the
//! radius the painter draws can never disagree. It also carries a per-surface
//! [`TaskbarRepaint`] latch: a state change that alters only what one of the
//! bar's five rendered surfaces draws sets that surface's flag (and every
//! surface it genuinely touches — never fewer), and the embedder drains it
//! with [`take_repaint`](Taskbar::take_repaint) to re-present exactly the
//! surfaces that changed.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::display::RefreshRate;
use tairix_abi::switchboard_ipc::{NetworkReport, TraySummary};
use tairix_abi::window_ipc::AppMenuItemId;
use tairix_abi::{Errno, ProcId};
use tairix_controls::damage::{self, Repaint};
use tairix_controls::{
    plate_content_inset, readout_hover, ChainModel, ControlRole, FactList, IconButton, Measured,
    PlatePlacement, PlateSeating, PointerState, TaskbarItem, TraySignalAction,
};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_icon::{IconKind, IconRequest, Landed};
use tairix_input::InputEvent;
use tairix_proglib::{Catalog, EntryId};
use tairix_raster::Surface;
use tairix_theme::Theme;

use crate::apps::{AppSlot, AppStrip};
use crate::clock::{clock_room, Clock, ClockFaces, ClockLines};
use crate::clock_menu::ClockPermits;
use crate::edge::{Edge, Orientation};
use crate::input::TaskbarResponse;
use crate::layout::{local_rect, BarLayout, Hit, NotificationsLayout, ReadoutLayout};
use crate::library::{
    LibraryIconRequest, LibraryLayout, LibraryPopup, LibraryRoute, Place, Routing,
};
use crate::menu::{self, MenuRequest, MenuSubject};
use crate::network::{NetworkStatus, NETWORK_SIGNAL};
use crate::notifications::{
    NotificationArea, Raised, StatusKind, StatusSignal, TransientNotification,
    SCREEN_RECORDING_SIGNAL,
};
use crate::picker::{PickerEntry, PickerLayout, WindowPicker};
use crate::repaint::TaskbarRepaint;
use crate::sound::{SoundPanel, SoundPanelLayout, SoundState, RECORDING_SIGNAL, VOLUME_SIGNAL};
use crate::system::{self, SystemPermits};
use crate::tasks::TaskList;
use crate::tray::{CapsuleChange, SwitchboardTray};
use crate::wifi::{Opened, WifiPanel, WifiPanelLayout, WifiState};

/// Main-axis length of an icon slot on the house-style bar, in *logical*
/// pixels at the reference density.
///
/// Every slot on the bar that holds one picture — the leading Library
/// launcher, each running application, and the trailing account capsule —
/// takes this one extent, so the bar reads as a row of equally sized icons
/// and the two ends match. Each control still sizes its own picture off the
/// plate it is handed, so nothing here fixes a glyph size.
const ICON_SLOT_EXTENT: u32 = 48;

/// Where the taskbar sits and how big each region is.
///
/// The screen dimensions are *physical* pixels (the real framebuffer). The
/// extents and `thickness` are *logical* pixels authored at the reference
/// density (`tairix_geometry::REFERENCE_DPI`); the desktop's [`Scale`]
/// converts them to physical pixels at layout time, so the bar stays a
/// comfortable physical size across panel densities.
///
/// Extents are measured along the bar's main axis (width for a horizontal
/// bar, height for a vertical one); `thickness` is the cross-axis size.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TaskbarConfig {
    /// The screen edge the bar is pinned to.
    pub edge: Edge,
    /// Screen width in pixels.
    pub screen_width: u32,
    /// Screen height in pixels.
    pub screen_height: u32,
    /// Bar thickness (height for a horizontal bar, width for a vertical one).
    pub thickness: u32,
    /// Main-axis length of the leading launcher button (Library).
    pub launcher_extent: u32,
    /// Main-axis length of each running-application slot. An icon-only
    /// slot, so a run of applications reads as one strip of equal icons
    /// rather than a row of captions.
    pub app_extent: u32,
    /// Main-axis length of each notification icon.
    pub icon_extent: u32,
    /// Main-axis length of the clock.
    pub clock_extent: u32,
    /// Main-axis length of the Switchboard tray capsule.
    pub switch_extent: u32,
}

impl TaskbarConfig {
    /// This configuration with every *logical* extent and the thickness
    /// converted to physical pixels at `scale`, leaving the physical screen
    /// dimensions and the edge untouched.
    ///
    /// [`BarLayout::compute`](crate::layout::BarLayout::compute) uses this so
    /// the logical→physical conversion is the one in
    /// [`Scale::scale_length`], never re-derived here.
    #[must_use]
    pub fn scaled(&self, scale: Scale) -> Self {
        Self {
            edge: self.edge,
            screen_width: self.screen_width,
            screen_height: self.screen_height,
            thickness: scale.scale_length(self.thickness),
            launcher_extent: scale.scale_length(self.launcher_extent),
            app_extent: scale.scale_length(self.app_extent),
            icon_extent: scale.scale_length(self.icon_extent),
            clock_extent: scale.scale_length(self.clock_extent),
            switch_extent: scale.scale_length(self.switch_extent),
        }
    }

    /// A conventional horizontal bottom bar for a `screen_width` ×
    /// `screen_height` screen, using the house-style extents.
    #[must_use]
    pub const fn bottom_bar(screen_width: u32, screen_height: u32) -> Self {
        Self {
            edge: Edge::Bottom,
            screen_width,
            screen_height,
            thickness: 48,
            launcher_extent: ICON_SLOT_EXTENT,
            app_extent: ICON_SLOT_EXTENT,
            icon_extent: 24,
            clock_extent: 80,
            switch_extent: ICON_SLOT_EXTENT,
        }
    }
}

/// The taskbar: placement configuration plus the leading launcher button,
/// the program-library popup, the task list, the notification area, and the
/// Switchboard tray capsule, themed by the active [`Theme`].
///
/// The bar does **not** own a UI scale: the desktop density belongs to the
/// output, so the scale is supplied by the compositor at layout, hit-test,
/// and render time — and at the few model changes that must name the
/// rectangle they moved rather than the surface holding it. A runtime DPI
/// change is therefore transparent to the taskbar model — the bar is simply
/// laid out and re-presented at the new density, with no state to update
/// here.
#[derive(Clone, Debug)]
pub struct Taskbar {
    config: TaskbarConfig,
    theme: Theme,
    library_button: IconButton,
    library: LibraryPopup,
    apps: AppStrip,
    picker: WindowPicker,
    tasks: TaskList,
    notifications: NotificationArea,
    clock: Clock,
    tray: SwitchboardTray,
    sound: SoundPanel,
    wifi: WifiPanel,
    network: NetworkStatus,
    /// Whether the pointer holds the network readout open: over the signal,
    /// or over the open readout.
    network_hover: PointerState,
    /// The clock's room, measured once per face and padding rather than on
    /// every layout a pointer motion asks for.
    clock_room: Measured<(ClockFaces, u64, Orientation, u32)>,
    elevation_available: bool,
    switch_user_available: bool,
    /// Whether the session attested the Settings component is installed.
    settings_installed: bool,
    repaint: TaskbarRepaint,
}

impl Taskbar {
    /// Build a taskbar for `config`, adopting `theme` as its active theme.
    ///
    /// The permanent leading button is seeded here: the Library button. It is
    /// fixed — nothing can move or remove it.
    ///
    /// It is an ordinary quiet peer seated *in* the bar
    /// ([`PlateSeating::Bar`]): on an icon strip no single icon is the primary
    /// action of the surface, so it wears no role fill and no perimeter of its
    /// own. It rests as a bare glyph on the bar, washes lighter under the
    /// pointer, and reads as held down while its popup is open.
    #[must_use]
    pub fn new(config: TaskbarConfig, theme: &Theme) -> Self {
        Self {
            config,
            theme: theme.clone(),
            library_button: IconButton::new(IconKind::Library, ControlRole::Neutral)
                .seated(PlateSeating::Bar),
            library: LibraryPopup::new(),
            apps: AppStrip::new(),
            picker: WindowPicker::new(),
            tasks: TaskList::new(),
            notifications: NotificationArea::new(),
            clock: Clock::new(),
            tray: SwitchboardTray::new(),
            sound: SoundPanel::new(),
            wifi: WifiPanel::new(),
            network: NetworkStatus::default(),
            network_hover: PointerState::None,
            clock_room: Measured::default(),
            elevation_available: false,
            switch_user_available: false,
            settings_installed: false,
            repaint: TaskbarRepaint::NONE,
        }
    }

    /// The placement configuration.
    #[must_use]
    pub const fn config(&self) -> &TaskbarConfig {
        &self.config
    }

    /// The active theme the bar lays out and paints with.
    ///
    /// It is the theme its embedder handed it, ground and all: whoever puts a
    /// surface on screen is the only party that knows what is behind it, so the
    /// desktop hands the bar the *floating* form it derives once for all of its
    /// chrome, and the bar adopts it whole. Holding one theme for the bar and
    /// every popup it opens is what makes that true of everything it draws — no
    /// control is told separately, and none can be left an opaque patch.
    #[must_use]
    pub const fn theme(&self) -> &Theme {
        &self.theme
    }

    /// The Library launcher button, for painting.
    #[must_use]
    pub const fn library_button(&self) -> &IconButton {
        &self.library_button
    }

    /// The program-library popup.
    #[must_use]
    pub const fn library(&self) -> &LibraryPopup {
        &self.library
    }

    /// Hand the launcher the resolved `catalog`, latching it only when the
    /// catalog differs: the session re-reads the stores on every open, and
    /// the same catalog handed again changes no pixel.
    pub fn set_library_catalog(&mut self, catalog: Catalog) {
        if self.library.set_catalog(catalog) {
            self.repaint |= TaskbarRepaint::LIBRARY;
        }
    }

    /// Fire the launcher's one-shot "shown whole" witness
    /// ([`LibraryPopup::report_newly_shown`]).
    ///
    /// The embedder calls it after **every** published frame, and the witness
    /// changes no pixel, so it latches nothing: a latching route marked the
    /// whole bar and the whole popup dirty on each frame, so the next frame
    /// recomposed them, published, and dirtied them again — a desktop that
    /// never settled.
    pub fn report_library_shown(&mut self, report: impl FnOnce()) {
        self.library.report_newly_shown(report);
    }

    /// Fire `report` with how many networks the open Wi-Fi panel lists, once
    /// for each listing presented.
    pub fn report_wifi_listed(&mut self, report: impl FnOnce(usize)) {
        self.wifi.report_listed(report);
    }

    /// The program-library popup, mutably, for routing one input event into
    /// it, beside the theme it is drawn in.
    ///
    /// This latches nothing, because the router latches from the outcome the
    /// popup reports: every pointer sample over the open popup routes through
    /// here, and a sample that changes no pixel must repaint nothing. The
    /// theme is lent rather than copied.
    pub(crate) fn library_routing_mut(&mut self) -> (&mut LibraryPopup, &Theme) {
        (&mut self.library, &self.theme)
    }

    /// Hand the popup the owner-resolved icon of `entry`, rasterised at
    /// `side`, latching the programs it is shown on alone when the picture
    /// changed.
    ///
    /// This cannot latch the whole popup: the session re-resolves every shown
    /// program immediately *before* each paint, so a whole-popup latch here
    /// would re-dirty the popup on every frame and repaint it forever. The
    /// popup's comparison is what makes the narrow latch safe and sufficient.
    ///
    /// `layout` is the popup's current geometry, which the caller already
    /// holds to know which programs to resolve.
    pub fn set_library_artwork(
        &mut self,
        entry: &EntryId,
        side: u32,
        layout: &LibraryLayout,
        artwork: Option<Surface>,
    ) {
        let mut reported = damage::sink();
        self.library
            .set_artwork(entry, side, layout, artwork, &mut reported);
        owe(&mut self.repaint.library, &reported, layout.panel);
    }

    /// Latch the rectangles `reported` names, in screen space, to the surface
    /// standing at `surface` whose account `account` picks.
    pub(crate) fn owe(
        &mut self,
        account: impl FnOnce(&mut TaskbarRepaint) -> &mut Repaint,
        reported: &Region,
        surface: Rect,
    ) {
        owe(account(&mut self.repaint), reported, surface);
    }

    /// Hand the popup each entry's manifest facts, latching it when they
    /// differ.
    pub fn set_library_facts(
        &mut self,
        facts: alloc::collections::BTreeMap<EntryId, crate::apps::AppIdentity>,
    ) {
        if self.library.set_facts(facts) {
            self.repaint |= TaskbarRepaint::LIBRARY;
        }
    }

    /// Hand the popup the account's shelf, latching it when it differs.
    pub fn set_library_shelf(&mut self, fresh: tairix_proglib::Shelf) {
        if self.library.set_shelf(fresh) {
            self.repaint |= TaskbarRepaint::LIBRARY;
        }
    }

    /// Hand the popup which bundle directories are running at `scale`, owing
    /// only the programs whose mark moved and the details strip, and answering
    /// whether any mark moved.
    pub fn set_library_running(
        &mut self,
        bundles: alloc::collections::BTreeSet<String>,
        scale: Scale,
    ) -> bool {
        if self.library.runs_exactly(&bundles) {
            return false;
        }
        let layout = self.library_layout(scale);
        let mut reported = damage::sink();
        let changed = self.library.set_running(bundles, &layout, &mut reported);
        owe(&mut self.repaint.library, &reported, layout.panel);
        changed
    }

    /// Step the popup's motion to `now_ns` at `scale`, latching what the frame
    /// redraws — the content an entrance moves, the tiles a mark moves between
    /// — and answering whether the frame changed anything to present: the
    /// window moved, faded, or finished leaving, or its content moved.
    pub fn advance_library(&mut self, now_ns: u64, scale: Scale) -> bool {
        let was_departing = self.library.is_departing();
        if !self.library.is_open() && !was_departing {
            return false;
        }
        let layout = self.library_layout(scale);
        let mut reported = damage::sink();
        let stepped = self.library.advance(now_ns, &layout, &mut reported);
        owe(&mut self.repaint.library, &reported, layout.panel);
        let departed = was_departing && !self.library.is_departing();
        if departed {
            // Its removal is the presenter's to make, and is owed like a paint.
            self.repaint |= TaskbarRepaint::LIBRARY;
        }
        stepped.placement || stepped.content || stepped.marks || departed
    }

    /// End the closed popup's departure at once, owing its removal: a window
    /// the launch opened has taken the screen, and the launcher fading over it
    /// would only hide what the user asked for.
    pub fn finish_library_departure(&mut self) {
        if self.library.finish_departure() {
            self.repaint |= TaskbarRepaint::LIBRARY;
        }
    }

    /// Nanoseconds until the popup's next frame of motion is due on a display
    /// refreshing at `refresh`, or `None` while nothing moves.
    #[must_use]
    pub fn library_next_frame_in(&self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        self.library.next_frame_in(now_ns, refresh)
    }

    /// Open the popup if it is closed and close it if it is open, as the
    /// lone tap of the Meta key asks, at `now_ns` on a desktop at `scale`.
    pub fn toggle_library(&mut self, now_ns: u64, scale: Scale) -> TaskbarResponse {
        if self.library.is_open() {
            self.close_library(now_ns, scale);
            TaskbarResponse::LibraryDismissed
        } else {
            self.open_library(now_ns, scale);
            TaskbarResponse::OpenLibrary
        }
    }

    /// The two clicks that reach `entry` on a freshly opened launcher,
    /// whatever the account's history: its folder's tab, then its picture.
    #[must_use]
    pub fn library_route_to(&self, entry: &EntryId, scale: Scale) -> Option<LibraryRoute> {
        let bar = self.layout(scale);
        let place = Place {
            edge: self.config.edge,
            bar: &bar,
            screen: (self.config.screen_width, self.config.screen_height),
            scale,
            theme: &self.theme,
        };
        self.library.route_to(entry, &place)
    }

    /// The application strip.
    #[must_use]
    pub const fn apps(&self) -> &AppStrip {
        &self.apps
    }

    /// The window picker, open over one application's windows or closed.
    #[must_use]
    pub const fn picker(&self) -> &WindowPicker {
        &self.picker
    }

    /// The rasterised artwork of the slot standing for the process `owner`,
    /// when the bar holds one.
    #[must_use]
    pub fn app_artwork(&self, owner: ProcId) -> Option<&Surface> {
        self.apps.owned_by(owner)?.artwork()
    }

    /// Replace the strip's resolved application slots — how the session
    /// hands the bar its running applications (their identities, artwork,
    /// windows, and declarations) whenever a process starts, exits, opens or
    /// closes a window, or re-declares its icon-bar presence.
    ///
    /// A picker open over an application the new set no longer has one for is
    /// closed with it, so the bar can never show a picker for windows that are
    /// gone — or for a window that has stopped being the minimised one the
    /// picker existed to recover.
    ///
    /// The strip draws on the bar itself, so the bar is the only surface this
    /// latches (plus the picker when one closes) — and it latches only the
    /// slots whose drawn state the new set actually moved. The session
    /// re-derives the strip on every wake that could have changed it, most of
    /// which changed nothing, so an unconditional whole-bar latch here made a
    /// settled desktop recompose a full-width strip for no reason; a changed
    /// *count* re-lays every slot and owes the strip's region instead.
    pub fn set_apps(&mut self, apps: Vec<AppSlot>, scale: Scale) {
        // Laid out before the swap, so a slot's rectangle is the one it is
        // drawn at either side of an equal-length push; an unequal one owes
        // the whole region, which the count cannot move.
        let layout = self.layout(scale);
        let mut reported = damage::sink();
        self.apps
            .set_apps(apps, &layout.apps, layout.app_strip, &mut reported);
        owe(&mut self.repaint.bar, &reported, layout.bar);
        if self
            .picker
            .app()
            .is_none_or(|index| !crate::picker::slot_has_picker(self, index))
        {
            self.close_picker();
        }
    }

    /// The running-task list.
    #[must_use]
    pub const fn tasks(&self) -> &TaskList {
        &self.tasks
    }

    /// The running-task list, mutably — how the session adds, removes,
    /// focuses, and minimises tasks.
    ///
    /// No surface draws from the list: the capsule's task cycling and which
    /// slots open a picker read it, and a slot's look comes from
    /// [`set_apps`](Self::set_apps). So a change to it latches nothing.
    pub fn tasks_mut(&mut self) -> &mut TaskList {
        &mut self.tasks
    }

    /// The notification area.
    #[must_use]
    pub const fn notifications(&self) -> &NotificationArea {
        &self.notifications
    }

    /// Adopt what the audio service reports: the default sink the volume
    /// signal stands for and whether anything is recording. The signals draw
    /// on the bar and the panel on its own surface, so each latches only
    /// when its own pixels moved. Answers whether either did.
    pub fn set_sound(&mut self, state: SoundState, scale: Scale) -> bool {
        let mut signals: Vec<StatusSignal> = self
            .notifications
            .signals()
            .iter()
            .filter(|signal| signal.id != VOLUME_SIGNAL && signal.id != RECORDING_SIGNAL)
            .cloned()
            .collect();
        signals.extend(state.signals());
        let mut moved = self.replace_signals(signals, scale);
        if self.sound.adopt(state.output) {
            self.repaint |= TaskbarRepaint::SOUND;
            moved = true;
        }
        moved
    }

    /// Adopt the network report the Switchboard published (`None` once it is
    /// gone), answering whether the bar's network signal or readout moved.
    ///
    /// The signal leads the other status signals and replaces only its own
    /// slot, as the sound feed replaces only its own.
    pub fn set_network(&mut self, report: Option<NetworkReport>, scale: Scale) -> bool {
        if !self.network.adopt(report) {
            return false;
        }
        self.show_network(scale);
        true
    }

    /// Adopt what the wireless service says of the radio the bar speaks for
    /// (`None` while there is none, or this session may not read it),
    /// answering whether the network signal, its readout or the Wi-Fi panel
    /// moved.
    pub fn set_wifi(&mut self, state: Option<WifiState>, scale: Scale) -> bool {
        let shown = self.network.adopt_wifi(state.as_ref());
        if shown {
            self.show_network(scale);
        }
        let panel = self.wifi.adopt(state);
        if panel {
            self.repaint |= TaskbarRepaint::WIFI;
        }
        shown || panel
    }

    /// Show the network signal as the network now stands, leading the other
    /// status signals and replacing only its own slot, and redraw its readout.
    fn show_network(&mut self, scale: Scale) {
        let mut signals: Vec<StatusSignal> = self.network.signal().into_iter().collect();
        signals.extend(
            self.notifications
                .signals()
                .iter()
                .filter(|signal| signal.id != NETWORK_SIGNAL)
                .cloned(),
        );
        let _ = self.replace_signals(signals, scale);
        if self.network.signal().is_none() {
            self.network_hover = PointerState::None;
        }
        self.repaint |= TaskbarRepaint::NETWORK;
    }

    /// Show the screen-recording indicator while the desktop records the
    /// screen, and take it down after, answering whether the bar moved.
    ///
    /// It follows the network signal and leads the sound signals, so neither
    /// feed's change moves its slot.
    pub fn set_screen_recording(&mut self, recording: bool, scale: Scale) -> bool {
        let mut signals: Vec<StatusSignal> = self
            .notifications
            .signals()
            .iter()
            .filter(|signal| signal.id != SCREEN_RECORDING_SIGNAL)
            .cloned()
            .collect();
        if recording {
            let at = signals
                .iter()
                .position(|signal| signal.id != NETWORK_SIGNAL)
                .unwrap_or(signals.len());
            signals.insert(
                at,
                StatusSignal::new(SCREEN_RECORDING_SIGNAL, StatusKind::ScreenRecording),
            );
        }
        self.replace_signals(signals, scale)
    }

    /// Show `signals` in the notification area, answering whether they
    /// changed.
    ///
    /// The bar lays a slot for each signal, so a change in their number
    /// re-lays every control on it and owes the whole bar; otherwise each
    /// signal that changed owes its own slot. A change that moves the network
    /// signal's slot closes its readout: the readout hangs from the slot it
    /// opened at, and only the pointer's next motion can say whether it still
    /// rests on the signal.
    fn replace_signals(&mut self, signals: Vec<StatusSignal>, scale: Scale) -> bool {
        if signals == self.notifications.signals() {
            return false;
        }
        let place = |signals: &[StatusSignal]| {
            let index = signals
                .iter()
                .position(|signal| signal.id == NETWORK_SIGNAL);
            (index, signals.len())
        };
        let previous = self.notifications.set_signals(signals);
        let shown = self.notifications.signals();
        let moved = place(&previous) != place(shown);
        if previous.len() == shown.len() {
            let layout = self.layout(scale);
            let mut reported = damage::sink();
            for ((slot, now), before) in layout.notifications.iter().zip(shown).zip(&previous) {
                if now != before {
                    reported.add(*slot);
                }
            }
            owe(&mut self.repaint.bar, &reported, layout.bar);
        } else {
            self.repaint |= TaskbarRepaint::BAR;
        }
        if moved && self.network_hover == PointerState::Hover {
            self.network_hover = PointerState::None;
            self.repaint |= TaskbarRepaint::NETWORK;
        }
        true
    }

    /// The network signal's slot on `layout`, when the signal is shown.
    fn network_slot(&self, layout: &BarLayout) -> Option<Rect> {
        let index = self
            .notifications
            .signals()
            .iter()
            .position(|signal| signal.id == NETWORK_SIGNAL)?;
        layout
            .notifications
            .get(index)
            .copied()
            .filter(|slot| !slot.is_empty())
    }

    /// The network readout's facts: each interface, its condition and its
    /// addresses.
    #[must_use]
    pub const fn network_facts(&self) -> &FactList {
        self.network.facts()
    }

    /// The network readout's geometry, or `None` while the pointer is not
    /// holding it open or the signal has no slot.
    #[must_use]
    pub fn network_readout_layout(&self, scale: Scale) -> Option<ReadoutLayout> {
        if self.network_hover != PointerState::Hover {
            return None;
        }
        self.network_readout_on(&self.layout(scale), scale)
    }

    /// [`network_readout_layout`](Self::network_readout_layout) over a bar
    /// layout the caller already holds.
    fn network_readout_on(&self, bar: &BarLayout, scale: Scale) -> Option<ReadoutLayout> {
        if self.network_hover != PointerState::Hover {
            return None;
        }
        let slot = self.network_slot(bar)?;
        let facts = self.network.facts();
        let edges = plate_content_inset(&self.theme, scale).saturating_mul(2);
        Some(ReadoutLayout::compute(
            self.config.edge,
            bar,
            slot,
            (
                facts
                    .measured_width(scale, &self.theme)
                    .saturating_add(edges),
                facts
                    .measured_height(scale, &self.theme)
                    .saturating_add(edges),
            ),
            (self.config.screen_width, self.config.screen_height),
            scale,
            &self.theme,
        ))
    }

    /// The chain the desktop should open for the network signal, anchored at
    /// it, its settings row actionable only while the catalog holds the
    /// settings bundle.
    pub(crate) fn network_menu(&self, anchor: Rect, scale: Scale) -> MenuRequest {
        MenuRequest {
            subject: MenuSubject::Network,
            model: menu::network_menu(self.settings_installed),
            placement: self.menu_placement(anchor, scale),
        }
    }

    /// Whether the notification slot at `index` is the network signal's.
    #[must_use]
    pub(crate) fn is_network_slot(&self, index: usize) -> bool {
        self.notifications
            .signals()
            .get(index)
            .is_some_and(|signal| signal.id == NETWORK_SIGNAL)
    }

    /// The volume panel.
    #[must_use]
    pub const fn sound(&self) -> &SoundPanel {
        &self.sound
    }

    /// The volume panel, mutably, for routing one input event into it, beside
    /// the theme it is drawn in — lent rather than copied, so an event
    /// allocates nothing.
    pub(crate) fn sound_routing_mut(&mut self) -> (&mut SoundPanel, &Theme) {
        (&mut self.sound, &self.theme)
    }

    /// Whether a popup that takes every input while it is open is open.
    #[must_use]
    pub const fn modal_open(&self) -> bool {
        self.library.is_open() || self.sound.is_open() || self.wifi.is_open()
    }

    /// The Wi-Fi panel.
    #[must_use]
    pub const fn wifi(&self) -> &WifiPanel {
        &self.wifi
    }

    /// The Wi-Fi panel, mutably, for routing one input event into it.
    pub(crate) fn wifi_routing_mut(&mut self) -> &mut WifiPanel {
        &mut self.wifi
    }

    /// Open the Wi-Fi panel over the network signal, if there is a radio to
    /// open it for.
    pub(crate) fn open_wifi(&mut self, scale: Scale) -> Opened {
        let opened = self.wifi.open();
        if opened != Opened::No {
            self.repaint |= TaskbarRepaint::WIFI;
            self.close_hover_surfaces(scale);
        }
        opened
    }

    /// Close the Wi-Fi panel.
    pub(crate) fn close_wifi(&mut self) {
        if self.wifi.is_open() {
            self.wifi.close();
            self.repaint |= TaskbarRepaint::WIFI;
        }
    }

    /// Where the open Wi-Fi panel lies at `scale`, beside the network signal.
    #[must_use]
    pub fn wifi_layout(&self, scale: Scale) -> Option<WifiPanelLayout> {
        if !self.wifi.is_open() {
            return None;
        }
        self.wifi_layout_over(&self.layout(scale), scale)
    }

    /// [`Self::wifi_layout`] over the bar laid out as `bar`.
    fn wifi_layout_over(&self, bar: &BarLayout, scale: Scale) -> Option<WifiPanelLayout> {
        if !self.wifi.is_open() {
            return None;
        }
        let anchor = self.network_slot(bar)?;
        Some(WifiPanelLayout::compute(
            self.config.edge,
            bar,
            anchor,
            &self.wifi,
            scale,
            &self.theme,
        ))
    }

    /// Open the volume panel over the volume signal, answering whether there
    /// was an output to open it for.
    pub(crate) fn open_sound(&mut self, scale: Scale) -> bool {
        let opened = self.sound.open();
        if opened {
            self.repaint |= TaskbarRepaint::SOUND;
            self.close_hover_surfaces(scale);
        }
        opened
    }

    /// Close the volume panel.
    pub(crate) fn close_sound(&mut self) {
        if self.sound.is_open() {
            self.sound.close();
            self.repaint |= TaskbarRepaint::SOUND;
        }
    }

    /// Where the open volume panel lies at `scale`, beside the volume signal.
    #[must_use]
    pub fn sound_layout(&self, scale: Scale) -> Option<SoundPanelLayout> {
        if !self.sound.is_open() {
            return None;
        }
        let bar = self.layout(scale);
        let slot = self
            .notifications
            .signals()
            .iter()
            .position(|signal| signal.id == VOLUME_SIGNAL)?;
        let anchor = *bar.notifications.get(slot)?;
        Some(SoundPanelLayout::compute(
            self.config.edge,
            &bar,
            anchor,
            scale,
            &self.theme,
        ))
    }

    /// Raise (or update in place) a transient notification, latching the
    /// popover when it changed the shown set — how the session relays a
    /// producer's raise over the notification IPC. Answers what the raise did.
    ///
    /// # Errors
    ///
    /// The area's refusal of a notification past its bounds; nothing changes.
    pub fn raise_notification(&mut self, note: TransientNotification) -> Result<Raised, Errno> {
        let raised = self.notifications.raise(note)?;
        self.note_notifications_changed(raised.changed());
        Ok(raised)
    }

    /// Clear the transient notification identified by `(producer, key)`,
    /// latching a repaint when one was removed — how the session relays a
    /// producer's clear. Returns whether one was removed.
    pub fn clear_notification(&mut self, producer: ProcId, key: u32) -> bool {
        let changed = self.notifications.clear(producer, key);
        self.note_notifications_changed(changed);
        changed
    }

    /// Have the transient notification identified by `(producer, key)` leave,
    /// as a press on its card asks. Returns whether one was showing that was
    /// not leaving already.
    pub fn dismiss_notification(&mut self, producer: ProcId, key: u32) -> bool {
        self.notifications.dismiss(producer, key)
    }

    /// Whether the desktop is on screen, so its notifications can be read.
    pub fn set_notifications_seen(&mut self, seen: bool) {
        self.notifications.set_seen(seen);
    }

    /// Step the notifications to `now_ns` at `scale` — those read long enough
    /// leaving, the popover and its cards moving — latching what the frame
    /// redraws and answering whether it changed anything to present.
    pub fn advance_notifications(&mut self, now_ns: u64, scale: Scale) -> bool {
        if !self.notifications.step_due(now_ns) {
            return false;
        }
        let Some(layout) = self.notifications_layout(scale) else {
            return false;
        };
        let motion = self.theme.motion();
        let stepped = self.notifications.step(now_ns, &layout, motion, scale);
        self.note_notifications_changed(stepped.cards);
        stepped.placement || stepped.cards
    }

    /// Nanoseconds until the notifications' next step is due on a display
    /// refreshing at `refresh`, or `None` while nothing moves and nothing is
    /// being read.
    #[must_use]
    pub fn notifications_next_step_in(&self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        self.notifications.next_step_in(now_ns, refresh)
    }

    /// Clear every transient notification raised as `pid`, latching a repaint
    /// when any were removed — how the session drops a reaped child's
    /// notifications. Returns whether any were removed.
    pub fn clear_pid_notifications(&mut self, pid: u64) -> bool {
        let changed = self.notifications.clear_pid(pid);
        self.note_notifications_changed(changed);
        changed
    }

    /// Keep only the notifications `keep` admits, latching a repaint when any
    /// were withdrawn — how the session applies a changed notification
    /// policy to what is already showing. Returns whether any were withdrawn.
    pub fn retain_notifications(
        &mut self,
        keep: impl FnMut(&TransientNotification) -> bool,
    ) -> bool {
        let changed = self.notifications.retain(keep);
        self.note_notifications_changed(changed);
        changed
    }

    /// A change to the notification set moves what the popover shows; the bar
    /// draws no notification, only the status signals.
    fn note_notifications_changed(&mut self, changed: bool) {
        if changed {
            self.repaint |= TaskbarRepaint::NOTIFICATIONS;
        }
    }

    /// The clock.
    #[must_use]
    pub const fn clock(&self) -> &Clock {
        &self.clock
    }

    /// Show `lines` on the clock, stated in its menu as `heading`, owing the
    /// clock's own rectangle where what it draws changed.
    ///
    /// The clock keeps room for its widest lines, so a reading moves no other
    /// control; the heading is drawn only by the menu, which reads it as it
    /// opens.
    pub fn set_clock_reading(
        &mut self,
        lines: ClockLines,
        heading: impl Into<String>,
        scale: Scale,
    ) {
        let redraws = self.clock.lines() != &lines;
        self.clock.set_reading(lines, heading);
        if redraws {
            let layout = self.layout(scale);
            owe(
                &mut self.repaint.bar,
                &Region::from(layout.clock),
                layout.bar,
            );
        }
    }

    /// Keep room on the clock for each of `samples` (see
    /// [`Clock::set_widest`]). The room is a length along the bar, so a change
    /// to it re-lays every control and owes the whole bar.
    pub fn set_clock_widest(&mut self, samples: Vec<ClockLines>) {
        if self.clock.widest() == samples.as_slice() {
            return;
        }
        self.clock.set_widest(samples);
        self.repaint |= TaskbarRepaint::BAR;
    }

    /// The Switchboard tray capsule.
    #[must_use]
    pub const fn tray(&self) -> &SwitchboardTray {
        &self.tray
    }

    /// Adopt the latest Switchboard tray summary — or its absence, when the
    /// service is gone — latching whichever of the capsule's two surfaces the
    /// new reading actually redraws. This is how the session relays the
    /// summary the Switchboard service publishes.
    ///
    /// Returns whether anything latched, so an embedder re-presents only when
    /// there is something new to show: the service publishes on a cadence,
    /// and most readings move nothing the bar draws.
    pub fn set_tray_summary(&mut self, summary: Option<TraySummary>, scale: Scale) -> bool {
        let change = self.tray.set_summary(summary);
        self.owe_capsule(change, scale)
    }

    /// Adopt the session's count of unresponsive applications, latching a
    /// repaint on the surfaces it redraws. See
    /// [`set_tray_summary`](Self::set_tray_summary) for what is returned.
    pub fn set_tray_unresponsive(&mut self, count: u16, scale: Scale) -> bool {
        let change = self.tray.set_unresponsive(count);
        self.owe_capsule(change, scale)
    }

    /// Adopt the signed-in account's name, from which the trailing capsule's
    /// identity disc takes its mark. See
    /// [`set_tray_summary`](Self::set_tray_summary) for what is returned.
    pub fn set_account(&mut self, name: &str, scale: Scale) -> bool {
        let change = self.tray.set_account(name);
        self.owe_capsule(change, scale)
    }

    /// Latch what `change` redraws — the capsule's own slot, never the bar
    /// around it, and the readout whole — answering whether anything latched.
    fn owe_capsule(&mut self, change: CapsuleChange, scale: Scale) -> bool {
        if change.capsule {
            let layout = self.layout(scale);
            owe(
                &mut self.repaint.bar,
                &Region::from(layout.switchboard),
                layout.bar,
            );
        }
        if change.readout {
            self.repaint |= TaskbarRepaint::READOUT;
        }
        change.capsule || change.readout
    }

    /// Adopt the session's attestation that its console has a
    /// re-authentication broker, so every row that needs one is offered
    /// only where choosing it could really act.
    ///
    /// One fact, two rows: the system menu's *Lock Screen* row needs the
    /// broker to re-verify the signed-in user before the screen unlocks
    /// again, and the clock menu's set-time row needs it to authenticate an
    /// account holding `CAP_TIME_SET`. The bar cannot know it — whether the
    /// broker exists is a property of the session's console, which the
    /// session reads from the kernel — so it defaults to refusing: a bar
    /// that was never told offers neither a lock with no way back nor a
    /// clock command that could only fail. Only a menu renders it, and a
    /// menu is built at the moment it is asked for, so nothing on the bar
    /// changes with it.
    pub fn set_elevation_available(&mut self, available: bool) {
        self.elevation_available = available;
    }

    /// Whether the program-library entry `entry` can be run as an
    /// administrator: the console can authorise an account, and the entry's
    /// manifest has been read, which names what the account would be asked to
    /// run.
    pub(crate) fn elevates(&self, entry: &EntryId) -> bool {
        self.elevation_available && self.library.facts_of(entry).is_some()
    }

    /// Adopt the session's attestation that it can step aside for another
    /// user, so the *Switch User…* row exists only where switching really
    /// works.
    ///
    /// The bar cannot know this either: it depends on the session holding
    /// the mailbox an authority resumes it through, which only the session
    /// can establish. It defaults to refusing, so a bar that was never told
    /// offers no switch at all rather than one that would strand the user
    /// on a login screen with no way back. Only the system menu renders it,
    /// and it is built at the moment it is asked for, so nothing on the bar
    /// changes with it.
    pub fn set_switch_user_available(&mut self, available: bool) {
        self.switch_user_available = available;
    }

    /// Adopt the session's attestation that the Settings component is
    /// installed, so the rows that open it are actionable only where it is.
    ///
    /// Settings is a component, never a library entry, so its presence is
    /// what the session found in the component store; it defaults to absent,
    /// so a bar that was never told offers no row that could only fail.
    pub fn set_settings_installed(&mut self, installed: bool) {
        self.settings_installed = installed;
        if self.wifi.set_settings_installed(installed) {
            self.repaint |= TaskbarRepaint::WIFI;
        }
    }

    /// Feed a primary press or release `event` to the Switchboard readout's
    /// "Open Switchboard" safe action, latching a repaint when the
    /// capsule's visual state changed. Returns the action the readout's
    /// control reports, if the click completed on it.
    ///
    /// This only ever fires for an event that already landed inside the open
    /// readout, so both it and the bar's capsule — which shares the same
    /// underlying control state — latch together.
    pub(crate) fn tray_pointer(
        &mut self,
        event: &InputEvent,
        scale: Scale,
    ) -> Option<TraySignalAction> {
        let layout = self.layout(scale);
        let readout = self
            .tray_readout_on(&layout, scale)
            .map_or(Rect::EMPTY, |readout| readout.panel);
        let mut reported = damage::sink();
        let (_, action) = self.tray.on_pointer(
            event,
            layout.switchboard,
            readout,
            scale,
            &self.theme,
            &mut reported,
        );
        owe(&mut self.repaint.bar, &reported, layout.bar);
        owe(&mut self.repaint.readout, &reported, readout);
        action
    }

    /// Adopt a new theme, ground and all (see [`theme`](Self::theme)). The rest
    /// of the taskbar's state is unchanged, so a runtime dark/light switch needs
    /// no relayout of the model. Every surface draws from the theme, so every
    /// surface repaints — unless the two [draw alike](Theme::draws_like), as a
    /// change of motion alone does.
    pub fn apply_theme(&mut self, theme: &Theme) {
        if !self.theme.draws_like(theme) {
            self.repaint = TaskbarRepaint::ALL;
        }
        self.theme = theme.clone();
    }

    /// Draw everything again: text drawn provisionally has landed
    /// (`tairix_font::text_generation`), and every surface draws text.
    pub fn redraw_text(&mut self) {
        self.repaint = TaskbarRepaint::ALL;
    }

    /// Reposition or resize the bar. Every surface is laid out from the
    /// config (the popups and menu anchor off the bar's own computed
    /// geometry), so every surface repaints.
    pub fn set_config(&mut self, config: TaskbarConfig) {
        self.config = config;
        self.repaint = TaskbarRepaint::ALL;
    }

    /// Take the repaint latch: which of the bar's five rendered surfaces
    /// (the bar strip, the library popup, the hover window picker, the
    /// notification popover, and the Switchboard readout) changed since the
    /// last take, so the embedder re-presents exactly those and none of the
    /// rest. Reading it clears it.
    ///
    /// The contract every mutator on this type upholds: a change that alters
    /// what a surface draws latches the parts of that surface it moved — the
    /// whole surface only when it re-lays it — and a change touching more
    /// than one surface latches each. An embedder may therefore present
    /// strictly from the drained latch, and present nothing at all when it is
    /// empty. A missed part leaves stale pixels on screen; a part the change
    /// did not move costs a repaint of pixels nobody can tell apart.
    ///
    /// Every input a surface draws is handed over by value and compared, so no
    /// borrow has to assume a change. The one `&mut` accessor,
    /// [`tasks_mut`](Self::tasks_mut), latches nothing because no surface
    /// draws from the task list.
    ///
    /// One thing stays the caller's to present: the desktop [`Scale`], which
    /// the compositor supplies per layout and render call rather than
    /// storing here, so a scale change is the caller's own and it knows it
    /// dirtied everything.
    #[must_use]
    pub fn take_repaint(&mut self) -> TaskbarRepaint {
        core::mem::take(&mut self.repaint)
    }

    /// Latch the bar's items whose picture a batch of `landed` decodes moved,
    /// at the desktop `scale`.
    ///
    /// Only the controls that resolve a picture from the shared artwork cache
    /// *while painting* are the bar's to adopt here — the Library button, an
    /// application slot carrying no bundle icon of its own, and the account
    /// capsule, each falling back to its kind's shipped class master, and the
    /// open Wi-Fi panel's networks, their strength and their padlock.
    /// Everything else the bar draws a picture for **stores** it — an
    /// application slot's own icon arrives through
    /// [`set_apps`](Self::set_apps), a launcher program's through
    /// [`set_library_artwork`](Self::set_library_artwork) — and each
    /// of those latches the one item it changed as it is written, so a decode
    /// landing for them costs nothing here. The hover window picker, the
    /// notification popover, and the instrument readout draw no artwork from
    /// that cache at all.
    ///
    /// Which items those are is the bar's own knowledge, so it says so here
    /// rather than an embedder guessing at a flag set.
    pub fn adopt_icon_artwork(&mut self, landed: &Landed, scale: Scale) {
        if landed.is_empty() {
            return;
        }
        let layout = self.layout(scale);
        let mut reported = damage::sink();
        self.visit_class_artwork_draws(&layout, scale, |rect, kind, side| {
            if landed.resolves(IconRequest::kind(kind), side) {
                reported.add(rect);
            }
        });
        owe(&mut self.repaint.bar, &reported, layout.bar);
        if let Some(panel) = self.wifi_layout_over(&layout, scale) {
            let mut reported = damage::sink();
            self.wifi
                .visit_glyphs(&panel, (scale, &self.theme), |rect, kind, side| {
                    if landed.resolves(IconRequest::kind(kind), side) {
                        reported.add(rect);
                    }
                });
            owe(&mut self.repaint.wifi, &reported, panel.panel);
        }
    }

    /// Visit every rectangle of the bar whose picture the shared artwork
    /// cache answers *during the paint* — the class artwork a control with no
    /// picture of its own falls back to — with the kind and pixel side it
    /// resolves at.
    ///
    /// The paint is the other reader of this set, so the two are held
    /// together by a test that renders the bar with and without each class
    /// picture and fails if a pixel moves outside what this names.
    ///
    /// The capsule is visited whether or not its account disc will win,
    /// because answering that means rasterising the disc: a slot-sized
    /// repaint that changes nothing is the cheap direction, and a missed one
    /// leaves stale pixels.
    fn visit_class_artwork_draws(
        &self,
        layout: &BarLayout,
        scale: Scale,
        mut visit: impl FnMut(Rect, IconKind, u32),
    ) {
        if !layout.library.is_empty() {
            let button = &self.library_button;
            let side = button.icon_side(layout.library, scale, &self.theme);
            visit(layout.library, button.icon(), side);
        }
        for (index, &slot) in layout.apps.iter().enumerate() {
            if slot.is_empty() {
                continue;
            }
            let (Some(app), Some(item)) = (self.apps.get(index), self.apps.item(index)) else {
                continue;
            };
            if app.artwork().is_some() {
                continue;
            }
            visit(slot, app.icon(), item.icon_side(slot, scale, &self.theme));
        }
        if !layout.switchboard.is_empty() {
            let signal = self.tray.signal();
            let side = signal.icon_side(layout.switchboard, scale, &self.theme);
            visit(layout.switchboard, signal.icon(), side);
        }
    }

    /// Compute the bar's geometry for its current application and icon
    /// counts at the desktop `scale` (the compositor's output density).
    #[must_use]
    pub fn layout(&self, scale: Scale) -> BarLayout {
        let faces = ClockFaces::of(&self.theme, scale);
        let (samples, shape) = self.clock.shape();
        BarLayout::compute(
            &self.config,
            &self.theme,
            scale,
            |orientation, cross| {
                self.clock_room
                    .get_or((faces, shape, orientation, cross), || {
                        clock_room(faces, samples, orientation, cross)
                    })
            },
            (self.apps.len(), self.notifications.signal_count()),
        )
    }

    /// Compute the open window picker's geometry, or `None` while it is
    /// closed (nothing to present).
    #[must_use]
    pub fn picker_layout(&self, scale: Scale) -> Option<PickerLayout> {
        self.picker.layout(
            self.config.edge,
            self.config.screen_width,
            self.config.screen_height,
            scale,
            &self.theme,
        )
    }

    /// The taskbar element under `point` at the desktop `scale`, or `None` if
    /// the point misses every region.
    #[must_use]
    pub fn hit_test(&self, point: Point, scale: Scale) -> Option<Hit> {
        self.layout(scale).hit_test(point)
    }

    /// Compute the program-library popup's geometry for the current state.
    ///
    /// The popup opens outward from the Library button on the bar's edge;
    /// the window manager places and rounds it exactly as it does the bar.
    /// Meaningful only while [`LibraryPopup::is_open`]; the caller checks
    /// that.
    #[must_use]
    pub fn library_layout(&self, scale: Scale) -> LibraryLayout {
        let bar = self.layout(scale);
        self.library.layout(
            self.config.edge,
            &bar,
            (self.config.screen_width, self.config.screen_height),
            scale,
            &self.theme,
        )
    }

    /// Which catalogued applications the bar's surfaces will draw an icon for,
    /// and at what pixel side, so an embedder can have those decoded before the
    /// surface drawing them is shown.
    ///
    /// One want per (application, side) the bar would resolve if it were
    /// painted now: the launcher's first screenful of programs at the side
    /// each draws at — what a user sees the instant the launcher opens,
    /// which is the one bar surface whose first paint happens long after
    /// bring-up. The side comes from the same layout the paint uses, so the
    /// two cannot disagree and a warmed icon is never the wrong size.
    ///
    /// The bar's own furniture is deliberately absent: its buttons,
    /// application slots, and tray are painted with the bar itself at
    /// bring-up, so their icons are already being resolved before a user has
    /// anything to look at. What needs asking for early is what a *later*
    /// gesture reveals.
    ///
    /// Naming the set is the bar's own knowledge, so it says so here rather
    /// than an embedder guessing which of its surfaces draw what.
    #[must_use]
    pub fn catalog_icon_wants(&self, scale: Scale) -> Vec<LibraryIconRequest> {
        self.library
            .visible_icon_requests(&self.library_layout(scale), scale, &self.theme)
    }

    /// Compute the notification popover's geometry for the current
    /// notifications, or `None` when none are raised (nothing to present).
    ///
    /// The popover opens outward from the notification/clock region on the
    /// bar's edge; the window manager places and rounds it exactly as it does
    /// the bar and the library popup. Meaningful only while
    /// [`NotificationArea::has_notifications`] holds, which this checks.
    #[must_use]
    pub fn notifications_layout(&self, scale: Scale) -> Option<NotificationsLayout> {
        if !self.notifications.has_notifications() {
            return None;
        }
        let bar = self.layout(scale);
        Some(NotificationsLayout::compute(
            self.config.edge,
            &bar,
            (self.config.screen_width, self.config.screen_height),
            scale,
            &self.theme,
            self.notifications.notification_count(),
            |index, width| {
                let height = self.notifications.notification(index).map_or(0, |note| {
                    crate::render::notification_card(note).measured_height(
                        width,
                        scale,
                        &self.theme,
                    )
                });
                (height, self.notifications.presence(index))
            },
        ))
    }

    /// Compute the Switchboard readout's geometry, or `None` while the
    /// readout is collapsed (no hover, no keyboard focus) or the capsule's
    /// slot has no
    /// room on a degenerate bar.
    ///
    /// The readout opens outward from the Switchboard slot on the bar's
    /// edge; the window manager places it and rounds it with
    /// [`ReadoutLayout::corner_radius`], exactly as it does the bar's
    /// other popovers.
    #[must_use]
    pub fn tray_readout_layout(&self, scale: Scale) -> Option<ReadoutLayout> {
        if !self.tray.is_expanded() {
            return None;
        }
        self.tray_readout_on(&self.layout(scale), scale)
    }

    /// [`tray_readout_layout`](Self::tray_readout_layout) over a bar layout
    /// the caller already holds.
    fn tray_readout_on(&self, bar: &BarLayout, scale: Scale) -> Option<ReadoutLayout> {
        if !self.tray.is_expanded() || bar.switchboard.is_empty() {
            return None;
        }
        Some(ReadoutLayout::compute(
            self.config.edge,
            bar,
            bar.switchboard,
            self.tray.signal().readout_size(scale, &self.theme),
            (self.config.screen_width, self.config.screen_height),
            scale,
            &self.theme,
        ))
    }

    /// The pixel side an application slot's icon paints at in a slot of
    /// `logical_extent`, asked of the control that will paint it so the
    /// answer can never drift from the drawn geometry.
    #[must_use]
    fn slot_icon_side(&self, logical_extent: u32, scale: Scale) -> u32 {
        let scaled = self.config.scaled(scale);
        let bounds = Rect::new(
            0,
            0,
            scale.scale_length(logical_extent).max(1),
            scaled.thickness.max(1),
        );
        TaskbarItem::new(IconKind::AppBundle).icon_side(bounds, scale, &self.theme)
    }

    /// The pixel side a running application's icon paints at, at the
    /// desktop `scale` — the session rasterises per-application artwork at
    /// exactly this size, through the same control geometry the renderer
    /// paints with, so the artwork and the slot can never disagree.
    #[must_use]
    pub fn app_icon_side(&self, scale: Scale) -> u32 {
        self.slot_icon_side(self.config.app_extent, scale)
    }

    /// The pixel size the session rasterises a window's frame to for one
    /// hover-picker cell, at the desktop `scale`.
    ///
    /// Asked of the control that will paint the cell, so the thumbnail the
    /// session scales and the rectangle the cell blits it into can never
    /// disagree.
    #[must_use]
    pub fn picker_thumbnail_size(&self, scale: Scale) -> (u32, u32) {
        crate::picker::thumbnail_size(scale, &self.theme)
    }

    /// The chain the desktop should open for the menu the application at
    /// `index` declared, anchored at its slot.
    ///
    /// An application that declared no menu asks for nothing at all — a
    /// secondary press on its slot is simply claimed — so the bar never shows
    /// an empty plate on the application's behalf. The plate is titled from
    /// the bundle's **signed** manifest, so a menu cannot be titled as an
    /// application it is not.
    pub(crate) fn app_menu(&self, index: usize, anchor: Rect, scale: Scale) -> Option<MenuRequest> {
        let app = self.apps.get(index)?;
        if app.menu().is_empty() {
            return None;
        }
        let identity = app.identity();
        Some(MenuRequest {
            subject: MenuSubject::App {
                owner: app.owner(),
                revision: app.revision(),
            },
            model: menu::app_menu(&identity.name, app.menu(), identity),
            placement: self.menu_placement(anchor, scale),
        })
    }

    /// Where the menu of `owner`'s hosted slot `slot_id` hangs: from that slot,
    /// as an application's own menu hangs from its own. `None` while the
    /// strip shows no such slot.
    #[must_use]
    pub fn hosted_menu_placement(
        &self,
        (owner, slot_id): (ProcId, u64),
        scale: Scale,
    ) -> Option<PlatePlacement> {
        let index = self.apps.position_of_hosted(owner, slot_id)?;
        let anchor = *self.layout(scale).apps.get(index)?;
        Some(self.menu_placement(anchor, scale))
    }

    /// Open the window picker over the application at `index`, anchored at
    /// its slot, offering `entries` (one per window, in open order).
    ///
    /// Refused for an application with fewer than
    /// [`PICKER_MIN_WINDOWS`](crate::picker::PICKER_MIN_WINDOWS) windows:
    /// with one window there is nothing to choose. Returns whether the
    /// picker is now open.
    pub(crate) fn open_picker(
        &mut self,
        index: usize,
        anchor: Rect,
        entries: Vec<PickerEntry>,
    ) -> bool {
        let Some(app) = self.apps.get(index) else {
            return false;
        };
        let icon = app.icon();
        if self.picker.open(index, anchor, icon, entries) {
            self.repaint |= TaskbarRepaint::PICKER;
            return true;
        }
        false
    }

    /// Show `thumbnail` in the open picker's cell at `index`, latching the
    /// picker's own repaint when it landed.
    ///
    /// The embedder scales a window's frame one per turn of its serve loop,
    /// so a picker that opened before every thumbnail was ready fills in as
    /// they arrive rather than blocking on all of them.
    pub fn set_picker_thumbnail(&mut self, index: usize, thumbnail: Surface) -> bool {
        if self.picker.set_thumbnail(index, thumbnail) {
            self.repaint |= TaskbarRepaint::PICKER;
            return true;
        }
        false
    }

    /// When a press held on an open popup's scrollbar — the program
    /// library's or the window picker's — steps next, or `None` when nothing
    /// held would move.
    pub fn scroll_repeat_deadline(&mut self, now_ns: u64) -> Option<u64> {
        let library = if self.library.is_open() {
            self.library.repeat_deadline(now_ns)
        } else {
            None
        };
        let picker = if self.picker.is_open() {
            self.picker.repeat_deadline(now_ns)
        } else {
            None
        };
        library.into_iter().chain(picker).min()
    }

    /// Step a press held on an open popup's scrollbar whose repeat is due at
    /// `now_ns`, latching the repaint of the popup it moved. The picker's lit
    /// cell follows the grid to the one `pointer` now rests on.
    pub fn scroll_repeat(&mut self, now_ns: u64, pointer: Point, scale: Scale) {
        // Laying a popup out is no cost a wake with nothing due pays.
        if self
            .scroll_repeat_deadline(now_ns)
            .is_none_or(|due| due > now_ns)
        {
            return;
        }
        if self.library.is_open() {
            let layout = self.library_layout(scale);
            let mut moved = damage::sink();
            let routing = Routing {
                layout: &layout,
                theme: &self.theme,
                scale,
                now_ns,
            };
            if self.library.repeat(routing, &mut moved) {
                owe(&mut self.repaint.library, &moved, layout.panel);
            }
        }
        // What the picker's bar reports is the thumb, never the cells a step
        // moved, so the picker is owed whole and its sink ends here.
        let mut reported = damage::sink();
        let Some(layout) = self.picker_layout(scale) else {
            return;
        };
        if self
            .picker
            .repeat(now_ns, &layout, (scale, &self.theme), &mut reported)
        {
            self.repaint |= TaskbarRepaint::PICKER;
            if let Some(moved) = self.picker_layout(scale) {
                let cell = self.picker.cell_at(&moved, pointer);
                self.picker.set_hover(cell, &moved, &mut reported);
            }
        }
    }

    /// Feed one pointer event to the open picker's grid scrollbar, latching
    /// the picker's repaint when it moved. `false` while the picker is
    /// closed or its grid needs no scrolling.
    pub(crate) fn scroll_picker(
        &mut self,
        event: &InputEvent,
        pointer: Point,
        scale: Scale,
    ) -> bool {
        let Some(layout) = self.picker_layout(scale) else {
            return false;
        };
        // The grid's scrollbar takes a damage sink and what it reports is not
        // what the picker owes: a moved thumb reports where the bar is, while
        // the scroll it drove moves every cell. So the panel is owed whole and
        // the sink ends here.
        let mut reported = damage::sink();
        if self
            .picker
            .on_pointer(event, &layout, pointer, (scale, &self.theme), &mut reported)
        {
            self.repaint |= TaskbarRepaint::PICKER;
            // The grid moved under a pointer that did not, so the lit cell is
            // the one it now rests on.
            if let Some(moved) = self.picker_layout(scale) {
                let cell = self.picker.cell_at(&moved, pointer);
                self.picker.set_hover(cell, &moved, &mut reported);
            }
            return true;
        }
        false
    }

    /// Show the window picker over the application at `app`, with one cell
    /// per window as the embedder resolved them.
    ///
    /// The answer to [`TaskbarResponse::ShowWindowPicker`]: the embedder owns
    /// the windows' pixels, so it builds the cells and the bar places and
    /// draws them. Refused, changing nothing, for an unknown application or
    /// for fewer cells than there is a choice between.
    ///
    /// [`TaskbarResponse::ShowWindowPicker`]: crate::TaskbarResponse::ShowWindowPicker
    pub fn show_window_picker(&mut self, app: usize, entries: Vec<PickerEntry>, scale: Scale) {
        let anchor = self
            .layout(scale)
            .apps
            .get(app)
            .copied()
            .unwrap_or(Rect::EMPTY);
        self.open_picker(app, anchor, entries);
    }

    /// Close the window picker, latching a repaint if it had been open.
    pub(crate) fn close_picker(&mut self) -> bool {
        if self.picker.close() {
            self.repaint |= TaskbarRepaint::PICKER;
            return true;
        }
        false
    }

    /// The chain the desktop should open for a program-library entry, anchored
    /// at where it is shown, or `None` for an entry the catalog does not list.
    pub(crate) fn entry_menu(
        &self,
        entry: EntryId,
        anchor: Rect,
        scale: Scale,
    ) -> Option<MenuRequest> {
        Some(MenuRequest {
            model: self.entry_model(&entry)?,
            subject: MenuSubject::Entry { entry },
            placement: self.menu_placement(anchor, scale),
        })
    }

    /// The rows a program-library entry's menu offers now, or `None` for an
    /// entry the catalog does not list: what a menu kept up after one of its
    /// rows changed the shelf is restated with.
    ///
    /// They are read from what the bar was told: the account's shelf, the
    /// entry's manifest facts, and whether it can be run as an administrator.
    /// Every unknown reads as not offered.
    #[must_use]
    pub fn entry_model(&self, entry: &EntryId) -> Option<ChainModel> {
        let listed = self.library.catalog().entry(entry)?;
        let favourites = &self.library.shelf().favourites;
        let place = favourites.iter().position(|kept| kept == entry);
        let state = menu::EntryState {
            favourite: place.map(|at| menu::Neighbours {
                earlier: at > 0,
                later: at + 1 < favourites.len(),
            }),
            used: self.library.has_use(entry),
            elevation: self.elevates(entry),
        };
        Some(menu::entry_menu(
            listed.name().as_str(),
            state,
            self.library.facts_of(entry),
            listed.bundle().as_str(),
        ))
    }

    /// The chain the desktop should open for the system quick actions,
    /// anchored at the Switchboard capsule's slot.
    ///
    /// The rows' postures are read from what the bar already knows: whether
    /// the publishing service attested that it can power the machine, whether
    /// the terminal bundle is in the catalog the session handed it, and
    /// whether the session attested that it can prompt for this user's
    /// password. None of that is authority the bar holds — it renders what it
    /// was told, and every unknown reads as refused.
    pub(crate) fn system_menu(&self, anchor: Rect, scale: Scale) -> MenuRequest {
        let permits = SystemPermits {
            power: self.tray.power_capable(),
            task_shell_installed: self.installed(system::TASK_SHELL_BUNDLE),
            settings_installed: self.settings_installed,
            lock_available: self.elevation_available,
            switch_user_available: self.switch_user_available,
        };
        MenuRequest {
            subject: MenuSubject::System,
            model: menu::system_menu(permits),
            placement: self.menu_placement(anchor, scale),
        }
    }

    /// Whether the bundle `id` names is in the catalog the session handed the
    /// bar, which is what makes a launch row actionable.
    ///
    /// One definition, so two rows cannot come to disagree about what
    /// "installed" means.
    fn installed(&self, id: &str) -> bool {
        EntryId::new(id).is_ok_and(|id| self.library.catalog().entry(&id).is_some())
    }

    /// The chain the desktop should open for the clock, anchored at it.
    ///
    /// The reading it states is the label the bar is already drawing, so the
    /// menu and the bar can never disagree about the time, and an unset
    /// clock says so rather than showing a fabricated one. Setting a clock
    /// needs a capability the bar does not hold, so the command is offered
    /// only where the session attested a broker to authenticate against.
    pub(crate) fn clock_menu(&self, anchor: Rect, scale: Scale) -> MenuRequest {
        let permits = ClockPermits {
            reading: String::from(self.clock.heading()),
            set_available: self.elevation_available,
        };
        MenuRequest {
            subject: MenuSubject::Clock,
            model: menu::clock_menu(&permits),
            placement: self.menu_placement(anchor, scale),
        }
    }

    /// Where a menu anchored at `anchor` opens: away from the bar's own edge,
    /// clear of it by the shared control gap.
    fn menu_placement(&self, anchor: Rect, scale: Scale) -> PlatePlacement {
        menu::placement(
            anchor,
            self.config.edge,
            scale.scale_length(self.theme.metrics().control_gap),
        )
    }

    /// What choosing the row `item` of the bar's open `subject` asks the
    /// embedder for, closing the program-library popup where the chosen row
    /// acts somewhere the popup would stand in front of.
    ///
    /// The bar's half of the desktop's one menu answer: the chain places,
    /// draws and dismisses, and this reads the chosen row back through the
    /// same table the plate was built from.
    pub fn menu_chosen(
        &mut self,
        subject: &MenuSubject,
        item: AppMenuItemId,
        now_ns: u64,
        scale: Scale,
    ) -> Option<TaskbarResponse> {
        let response = subject.chosen(item)?;
        if subject.closes_library(item) {
            self.close_library(now_ns, scale);
        }
        Some(response)
    }

    /// Open the program-library popup afresh at `now_ns` and press the
    /// Library button in, so it reads as held open: the popup latches whole,
    /// and the bar owes the button alone.
    pub(crate) fn open_library(&mut self, now_ns: u64, scale: Scale) {
        self.library.open(now_ns, scale, &self.theme);
        self.press_library_button(PointerState::Pressed, scale);
        self.repaint |= TaskbarRepaint::LIBRARY;
        self.close_hover_surfaces(scale);
    }

    /// Close the program-library popup at `now_ns` and release the Library
    /// button. The window begins to leave with the pixels it has; the popup
    /// owes the presenter its removal, which it takes once the window has
    /// gone.
    pub(crate) fn close_library(&mut self, now_ns: u64, scale: Scale) {
        self.library.close(now_ns, scale, &self.theme);
        self.press_library_button(PointerState::None, scale);
        self.repaint |= TaskbarRepaint::LIBRARY;
    }

    /// Draw the Library button as `pointer`, owing the bar its rectangle when
    /// that changes how the button looks.
    fn press_library_button(&mut self, pointer: PointerState, scale: Scale) {
        let layout = self.layout(scale);
        let mut reported = damage::sink();
        set_pointer(
            &mut self.library_button,
            pointer,
            layout.library,
            &mut reported,
        );
        owe(&mut self.repaint.bar, &reported, layout.bar);
    }

    /// The application slot under `point` at the desktop `scale`, if any.
    #[must_use]
    pub fn app_slot_at(&self, point: Point, scale: Scale) -> Option<usize> {
        match self.hit_test(point, scale) {
            Some(Hit::App(slot)) => Some(slot),
            _ => None,
        }
    }

    /// Light the application slot a carried drag would drop on, or none,
    /// with the look a pointer resting on the slot gives it.
    ///
    /// A drag holds the pointer, so the bar's own hover tracking sees none of
    /// its motion; the carrier says instead which slot takes what it carries.
    pub fn set_drop_slot(&mut self, slot: Option<usize>, scale: Scale) {
        let layout = self.layout(scale);
        let mut reported = damage::sink();
        self.apps.set_hover(slot, &layout.apps, &mut reported);
        owe(&mut self.repaint.bar, &reported, layout.bar);
    }

    /// Track the pointer for the bar's hover feedback — the leading
    /// launcher, the application slots, the two controls that open a readout
    /// and the open picker's cells — latching a repaint when any visual state
    /// changes.
    ///
    /// `point` is `None` when the pointer does not rest on the bar **at all**,
    /// which is a different fact from a position that misses every region: a
    /// window drawn over the bar takes the pointer with it while leaving it at
    /// the bar's own coordinates, so there is a position and it is not the
    /// bar's. Only the desktop's seat can tell the two apart (it owns the
    /// window stack), so it says which this is and the bar does not guess.
    /// Either way every hover here ends the same way — nothing on the bar is
    /// under the pointer — so one routine answers both and they cannot drift
    /// apart.
    ///
    /// While the popup is open the Library button stays visually pressed (it
    /// is "held open"). A change owes the bar the moved control's own
    /// rectangles and nothing more — a hover crossing the strip costs the
    /// slot it left and the slot it arrived on, not the full-width bar.
    pub(crate) fn track_hover(&mut self, point: Option<Point>, scale: Scale) {
        let layout = self.layout(scale);
        let mut reported = damage::sink();

        let over = |rect: Rect| point.is_some_and(|at| rect.contains(at));
        let library_pointer = if self.library.is_open() {
            PointerState::Pressed
        } else if over(layout.library) {
            PointerState::Hover
        } else {
            PointerState::None
        };
        set_pointer(
            &mut self.library_button,
            library_pointer,
            layout.library,
            &mut reported,
        );
        let app_hover = point.and_then(|at| layout.apps.iter().position(|slot| slot.contains(at)));
        self.apps.set_hover(app_hover, &layout.apps, &mut reported);
        owe(&mut self.repaint.bar, &reported, layout.bar);
        self.notifications.set_pointer(point);

        self.track_readouts(point, &layout, scale);

        // The popup's programs follow its own routing while the pointer is on
        // the bar's surfaces; one that has left them lights nothing there.
        if point.is_none() && self.library.is_open() {
            let layout = self.library_layout(scale);
            let mut left = damage::sink();
            self.library.pointer_left(&layout, &mut left);
            owe(&mut self.repaint.library, &left, layout.panel);
        }
        // The open picker lights a cell for the pointer too, and owes only the
        // cell the highlight left and the one it arrived on.
        if let Some(picker) = self.picker_layout(scale) {
            let cell = point
                .filter(|at| picker.panel.contains(*at))
                .and_then(|at| self.picker.cell_at(&picker, at));
            let mut lit = damage::sink();
            self.picker.set_hover(cell, &picker, &mut lit);
            owe(&mut self.repaint.picker, &lit, picker.panel);
        }
    }

    /// Track the pointer for the capsule's readout and the network signal's,
    /// each up while the pointer rests on its control or on it, and neither
    /// while a popup is open: they hang from the same bar, over the popup.
    ///
    /// A readout is a surface of its own, so its opening or closing owes a
    /// window to place or take down rather than a rectangle of the bar.
    fn track_readouts(&mut self, point: Option<Point>, layout: &BarLayout, scale: Scale) {
        let point = point.filter(|_| !self.modal_open());
        let readout = self
            .tray_readout_on(layout, scale)
            .map_or(Rect::EMPTY, |readout| readout.panel);
        let mut reported = damage::sink();
        let was_expanded = self.tray.is_expanded();
        // The capsule's expansion rule is the shared control's, so both
        // directions are asked of it rather than re-derived here.
        match point {
            Some(at) => self.tray.track(
                at,
                layout.switchboard,
                readout,
                scale,
                &self.theme,
                &mut reported,
            ),
            None => self
                .tray
                .pointer_left(layout.switchboard, readout, &mut reported),
        };
        if self.tray.is_expanded() != was_expanded {
            self.repaint |= TaskbarRepaint::READOUT;
        }
        owe(&mut self.repaint.bar, &reported, layout.bar);
        owe(&mut self.repaint.readout, &reported, readout);

        let network_hover = match (point, self.network_slot(layout)) {
            (Some(at), Some(slot)) => {
                let open = self
                    .network_readout_on(layout, scale)
                    .map_or(Rect::EMPTY, |readout| readout.panel);
                readout_hover(at, slot, open, self.network_hover == PointerState::Hover)
            }
            _ => PointerState::None,
        };
        if network_hover != self.network_hover {
            self.network_hover = network_hover;
            self.repaint |= TaskbarRepaint::NETWORK;
        }
    }

    /// Take down everything the pointer's rest opened — both readouts and the
    /// window picker — as a popup the user asked for opens in their place.
    fn close_hover_surfaces(&mut self, scale: Scale) {
        let layout = self.layout(scale);
        self.track_readouts(None, &layout, scale);
        self.close_picker();
    }
}

/// Set `button`'s pointer state, reporting the bounds it is drawn at when that
/// changed it, and answering whether it did.
///
/// The comparison is the shared guarded write's, applied to a copy of the
/// state because the field lives inside the control.
fn set_pointer(
    button: &mut IconButton,
    pointer: PointerState,
    bounds: Rect,
    damage: &mut Region,
) -> bool {
    let mut state = button.state();
    if !damage::set(&mut state.pointer, pointer, bounds, damage) {
        return false;
    }
    button.set_state(state);
    true
}

/// Fold the screen-space rectangles `reported` into what the surface occupying
/// `surface` owes, restated in that surface's own pixels.
///
/// A control is laid out in screen space and reports the rectangle it was laid
/// out at; a repaint is asked for in the surface's own pixels. Which surface a
/// report belongs to is answered by the code that laid the control out, not by
/// geometry, so this is told the surface rather than searching for it: a
/// reported rectangle outside `surface` names none of its pixels, and a
/// collapsed surface is [`Rect::EMPTY`] and owes nothing.
fn owe(owed: &mut Repaint, reported: &Region, surface: Rect) {
    for rect in reported.rects() {
        let part = rect.intersection(&surface);
        if !part.is_empty() {
            owed.add(local_rect(part, surface.origin));
        }
    }
}
