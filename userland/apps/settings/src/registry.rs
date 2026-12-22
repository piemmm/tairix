//! The pane registry: the closed [`Category`] and [`Pane`] sets, and the one
//! ordered [`CATEGORIES`] table that defines the whole surface.
//!
//! The table is the single definition of the sidebar strip, the search index,
//! the location trail, the keyboard cursor, and which renderer a pane gets. A
//! pane cannot exist without a row, or a row without a pane — the registry's
//! own tests hold both directions — so adding a category is adding a row and
//! a renderer, never editing the shell.
//!
//! Each pane also declares what backs it, because a settings surface that
//! cannot say why a category is empty is a surface that lies about the
//! machine. [`PaneBacking`] is that declaration, and its three answers are
//! three different facts to a reader: the pane composes real controls,
//! nothing in this system can serve it at all, or the readings and writes
//! exist and this surface does not yet compose them — in which case the row
//! says where the setting is reached. No row takes that third answer today;
//! every category this system can serve composes its own controls, and the
//! rest state what is missing.

use alloc::vec::Vec;

use tairix_browse::DriveClass;
use tairix_controls::DisclosureSet;
use tairix_icon::IconKind;

use crate::accounts::ACCOUNT_FACTS;
use crate::effects::EFFECTS_FACTS;
use crate::facts::{ABOUT_FACTS, CLOCK_FACTS};
use crate::files::FilesSetting;
use crate::form::{Action, Composition, Setting};
use crate::machine::MachineSetting;
use crate::network::{ADDRESSING_FACTS, RESOLVER_FACTS};
use crate::notices::SOURCE_FACTS;
use crate::pictures::Chooser;
use crate::saver::{SAVER_FACTS, SLIDES_LABEL, TASKS_LABEL};
use crate::sound::SOUND_FACTS;
use crate::volumes::VOLUME_FACTS;
use crate::wifi::WIFI_FACTS;

/// One top-level entry of the sidebar: a group of related settings.
///
/// Closed: every variant has exactly one [`CATEGORIES`] row, and the strip,
/// the trail and the search index are all derived from that row. `Ord` is
/// what lets the sidebar's [`DisclosureSet`] key its sections by category; the
/// order it gives means nothing on screen, where [`CATEGORIES`] decides.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Category {
    /// What this system is, and how it starts.
    General,
    /// The desktop's light and dark appearance.
    Appearance,
    /// The desktop backdrop and its icon arrangement.
    Wallpaper,
    /// A desktop theme: an appearance, a picture and an accent palette chosen
    /// together.
    Theme,
    /// The file manager: how its windows open and show what they list.
    Files,
    /// The attached screens.
    Displays,
    /// When the screen locks.
    LockScreen,
    /// What the screen shows once it is idle.
    Screensaver,
    /// The machine's power behaviour.
    Power,
    /// A Raspberry Pi's own hardware: its CPU fan on the 40-pin header.
    RaspberryPi,
    /// Interfaces, addressing and name resolution.
    Networking,
    /// Short-range radio devices.
    Bluetooth,
    /// Audio output and input.
    Sound,
    /// Which notifications reach the desktop.
    Notifications,
    /// Key layout and repeat.
    Keyboard,
    /// Pointer behaviour.
    Mouse,
    /// Touchpad behaviour.
    Trackpad,
    /// Touch input.
    Touchscreen,
    /// Printing and scanning.
    Printers,
    /// Contrast, density, motion, scale and cursor size.
    Accessibility,
    /// Language, region and civil time.
    Language,
    /// What this computer offers other computers, and the network shares it
    /// reaches.
    Sharing,
    /// Accounts and groups.
    Users,
    /// The mounted volumes and how full they are.
    Storage,
}

/// One pane: the settings a single column of groups shows.
///
/// A category with one pane shares its name; a category with several names
/// each of them, and the sidebar discloses them beneath their category.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Pane {
    /// What this system is: identity, version, uptime, processors, memory.
    About,
    /// Whether this system starts at a text login or a graphical one.
    LoginStartup,
    /// How much memory this system may keep as caches.
    Caching,
    /// The wall clock and where it is set from.
    DateTime,
    /// The light and dark appearance and the desktop's visual density.
    Appearance,
    /// The desktop picture and the pinboard's arrangement.
    Wallpaper,
    /// The desktop theme in effect, and the themes to choose among.
    Theme,
    /// The file manager's settings.
    Files,
    /// The attached screens' modes, arrangement and scale.
    Displays,
    /// When the screen locks, and locking it now.
    LockScreen,
    /// What the screen shows once it is idle.
    Screensaver,
    /// Battery and sleep behaviour.
    Power,
    /// The Raspberry Pi's CPU fan and what the cooling service reads.
    RaspberryPi,
    /// Each wired interface's state and addressing.
    Ethernet,
    /// Wireless networks.
    WiFi,
    /// The name servers this system resolves through.
    Dns,
    /// The stack-wide protocol options.
    TcpIp,
    /// Paired short-range radio devices.
    Bluetooth,
    /// Output and input levels and devices.
    Sound,
    /// The desktop's own sounds: their theme, and each event's.
    SoundEffects,
    /// Which sources may notify, and how loudly.
    Notifications,
    /// Key layout, repeat and shortcuts.
    Keyboard,
    /// Button order, speed and the double-click interval.
    Mouse,
    /// Touchpad gestures and sensitivity.
    Trackpad,
    /// Touch calibration and gestures.
    Touchscreen,
    /// Printers, print queues and scanners.
    Printers,
    /// Contrast, density, motion, scale and cursor size.
    Accessibility,
    /// Language, region and time zone.
    Language,
    /// The services other computers reach, each turned on or off.
    Sharing,
    /// The folders this computer shares, who reaches each, and each account's
    /// SMB sign-in.
    FileSharing,
    /// The network shares connected and the oldest SMB version they are
    /// reached with.
    NetworkShares,
    /// Accounts, groups and their grants.
    Users,
    /// Each mounted volume and how full it is.
    Storage,
}

/// The run of the sidebar a category belongs to.
///
/// The sidebar sets each run apart with a blank break, so a reader finds a
/// setting's neighbourhood before its row. A run is contiguous in
/// [`CATEGORIES`] — the registry's own test holds it — so a break falls
/// exactly where one run ends.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Group {
    /// What this system is, and how it starts.
    System,
    /// How the desktop looks.
    Look,
    /// The screen, and what it does when it is left alone.
    Screen,
    /// What asks for the reader's attention.
    Attention,
    /// What this machine reaches, and what reaches it.
    Connections,
    /// What drives the machine, and what it prints to.
    Devices,
    /// Who uses the machine, and what they need of it.
    People,
    /// The machine's own power and storage.
    Machine,
}

/// What backs a pane, and therefore what it draws.
///
/// No variant is a control that would change nothing: a pane states the
/// truth about the machine and offers what it actually has.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PaneBacking {
    /// Nothing in this system can serve the pane at all: what is missing, and
    /// what would have to exist for the pane to have anything to show.
    None {
        /// What this system does not have, stated plainly.
        missing: &'static str,
        /// What would have to exist before the pane can show anything.
        needs: &'static str,
    },
    /// The pane composes real controls over a live reading and a real write
    /// path, so there is no absence to state: what it draws is what it says.
    Composed(PaneContent),
    /// The readings and writes exist, and this surface does not yet compose
    /// them into controls.
    Elsewhere {
        /// What the pane will show once it composes them.
        shows: &'static str,
        /// Where the setting is read or set today, so the reader is not left
        /// looking for a surface that does not exist.
        elsewhere: &'static str,
    },
}

/// What a composed pane draws in the content column.
///
/// The bodies the shell knows how to draw, declared here so a pane cannot
/// claim controls it composes nothing for: the backing *is* the declaration,
/// rather than a second field a row could contradict.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PaneContent {
    /// A form of settables over the desktop's own settings document.
    Form(Composition),
    /// The mounted volumes, discovered at runtime and read-only: one card
    /// per volume rather than a fixed table of settables.
    Volumes,
    /// What this machine is: identity, version, uptime, processors and
    /// memory, all read-only.
    About,
    /// The wall clock and where its reading came from, read-only, with the
    /// one command that changes it beneath.
    Clock,
}

/// One pane's registry row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PaneRow {
    /// Which pane this row is.
    pub pane: Pane,
    /// The stable name a launch target uses to reach this pane.
    ///
    /// Not the title: a title is what a reader reads and may be reworded,
    /// while this is what another program names, so the two are separate
    /// on purpose. Lower-case, no spaces, and unique across the registry,
    /// which the registry's own test holds.
    pub name: &'static str,
    /// The pane's own title: the trailing crumb of the location trail, and the
    /// sidebar label of a disclosed pane. Equal to its category's label for a
    /// category that holds one pane.
    pub title: &'static str,
    /// The badge a disclosed pane's own sidebar row leads with: `Some`
    /// exactly when its category discloses its panes, because a category's
    /// only pane is drawn by the category's own row. The registry's test
    /// holds both halves.
    pub icon: Option<IconKind>,
    /// What backs the pane.
    pub backing: PaneBacking,
    /// The setting labels this pane shows, which is the whole search index
    /// under it. A pane that composes no controls declares none, so a
    /// searchable setting cannot exist without a row that shows it.
    pub settings: &'static [&'static str],
}

impl PaneRow {
    /// What this pane draws, or `None` for one that states an absence
    /// instead.
    #[must_use]
    pub const fn content(&self) -> Option<PaneContent> {
        match self.backing {
            PaneBacking::Composed(content) => Some(content),
            PaneBacking::None { .. } | PaneBacking::Elsewhere { .. } => None,
        }
    }

    /// The label of the one command this pane offers while it has nothing
    /// staged, or `None` for a pane that offers none.
    ///
    /// Two kinds of pane have one: a reading whose *subject* is changed by
    /// starting the application that owns it, and a pane whose rows cannot
    /// exist until an authenticated run has answered what they are about.
    /// A pane with a working copy offers Apply and Revert instead, which
    /// the band resolves for itself; an immediate pane offers nothing,
    /// because its effect is its feedback and a stale Apply is a trap.
    #[must_use]
    pub const fn action(&self) -> Option<&'static str> {
        match self.content() {
            Some(PaneContent::Clock) => Some("Set Date & Time…"),
            Some(PaneContent::Form(Composition::Ethernet | Composition::Dns)) => {
                Some("Show Addressing…")
            }
            Some(PaneContent::Form(Composition::Users)) => Some("Show Accounts…"),
            Some(PaneContent::Form(_) | PaneContent::About | PaneContent::Volumes) | None => None,
        }
    }
}

/// One category's registry row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CategoryRow {
    /// Which category this row is.
    pub category: Category,
    /// The sidebar label and the middle crumb of the location trail.
    pub label: &'static str,
    /// The glyph the sidebar row draws. Every kind carries a first-party
    /// built-in glyph, so a sidebar row can never blank.
    pub icon: IconKind,
    /// The run of the sidebar this category belongs to.
    pub group: Group,
    /// The category's panes, in sidebar order. Never empty.
    pub panes: &'static [PaneRow],
}

impl CategoryRow {
    /// Whether the sidebar discloses this category's panes as rows of their
    /// own, which it does exactly when there is more than one to tell apart.
    #[must_use]
    pub const fn discloses(&self) -> bool {
        self.panes.len() > 1
    }

    /// Whether a list drawing this category after `previous` sets it apart
    /// with a break: it starts a run the category above it is not part of.
    ///
    /// The one rule the strip and the shed strip's category list both draw
    /// by, so the two can never group the same categories differently.
    #[must_use]
    pub fn breaks_from(&self, previous: Option<&CategoryRow>) -> bool {
        previous.is_some_and(|above| above.group != self.group)
    }

    /// The pane the category opens on: its first.
    #[must_use]
    pub fn first_pane(&self) -> Option<&'static PaneRow> {
        self.panes.first()
    }
}

/// What the board decides about the strip: the categories only some boards
/// have hardware for.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Board {
    raspberry_pi: bool,
}

impl Board {
    /// The board `platform` names.
    #[must_use]
    pub fn of(platform: &tairix_abi::sysinfo::PlatformCompatible) -> Self {
        Self {
            raspberry_pi: crate::pi::names_raspberry_pi(platform),
        }
    }

    /// Whether this board shows `category` at all.
    #[must_use]
    pub const fn shows(self, category: Category) -> bool {
        match category {
            Category::RaspberryPi => self.raspberry_pi,
            _ => true,
        }
    }
}

impl Category {
    /// This category's registry row, or `None` for a category the table does
    /// not list — which the registry's totality test rules out.
    #[must_use]
    pub fn row(self) -> Option<&'static CategoryRow> {
        CATEGORIES.iter().find(|row| row.category == self)
    }
}

impl Pane {
    /// The pane a hand-over's name identifies, or `None` for a name the
    /// registry does not carry.
    ///
    /// The closed set is the whole vocabulary: a launch that names a place
    /// inside this application confers nothing and can reach nothing but a
    /// pane the registry already lists, so an unknown name is simply not a
    /// pane rather than an error.
    /// A pane of a category `board` does not show is no pane at all.
    #[must_use]
    pub fn named(name: &str, board: Board) -> Option<Self> {
        CATEGORIES
            .iter()
            .filter(|row| board.shows(row.category))
            .flat_map(|row| row.panes)
            .find(|row| row.name == name)
            .map(|row| row.pane)
    }

    /// The pane a launch's operands name, if they name one.
    ///
    /// A launch carries the pane as its single operand, and the runtime's
    /// argument reader has already dropped the program's own name — so the
    /// operand is the *first* of them. Reading the second instead silently
    /// loses every launch target, because there is never one there.
    ///
    /// Operands beyond the first name nothing: the launch vocabulary is one
    /// pane, and a command line carrying more is one this surface does not
    /// understand rather than one to take a guess at.
    #[must_use]
    pub fn launched(args: &[&str], board: Board) -> Option<Self> {
        match args {
            [name] => Self::named(name, board),
            _ => None,
        }
    }

    /// The category that holds this pane, and its row.
    #[must_use]
    pub fn locate(self) -> Option<(Category, &'static PaneRow)> {
        CATEGORIES.iter().find_map(|row| {
            row.panes
                .iter()
                .find(|pane| pane.pane == self)
                .map(|pane| (row.category, pane))
        })
    }
}

/// Where the surface is: a category and one of its panes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Location {
    /// The category the pane on show belongs to.
    pub category: Category,
    /// The pane on show, which is one of that category's.
    pub pane: Pane,
}

impl Location {
    /// The location the surface opens on: the first pane of the first
    /// category, or `None` for an empty table — which the registry's own test
    /// rules out.
    #[must_use]
    pub fn opening() -> Option<Self> {
        let row = CATEGORIES.first()?;
        Some(Self {
            category: row.category,
            pane: row.first_pane()?.pane,
        })
    }

    /// The location a hand-over's pane name identifies, or `None` for a
    /// name the registry does not carry.
    #[must_use]
    pub fn named(name: &str, board: Board) -> Option<Self> {
        let (category, pane) = Pane::named(name, board)?.locate()?;
        Some(Self {
            category,
            pane: pane.pane,
        })
    }

    /// The category and pane rows this location names, or `None` when the
    /// pane does not belong to the category (fail closed — the caller draws
    /// nothing rather than guessing at a pane).
    #[must_use]
    pub fn rows(self) -> Option<(&'static CategoryRow, &'static PaneRow)> {
        let category = self.category.row()?;
        let pane = category.panes.iter().find(|row| row.pane == self.pane)?;
        Some((category, pane))
    }
}

/// One row of the sidebar strip: a category, or one of its disclosed panes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StripRow {
    /// A category's own row. Choosing it shows the category's one pane, or —
    /// for a category that discloses its panes — opens or closes their list.
    Category(Category),
    /// A disclosed pane of the category above it. Choosing it shows the pane.
    Pane(Category, Pane),
}

impl StripRow {
    /// The location this row stands for — a pane's own, or the pane a
    /// category opens on, its first — or `None` for a row the table no
    /// longer holds.
    #[must_use]
    pub fn location(self) -> Option<Location> {
        match self {
            Self::Category(category) => Some(Location {
                category,
                pane: category.row()?.first_pane()?.pane,
            }),
            Self::Pane(category, pane) => Some(Location { category, pane }),
        }
    }

    /// The pane choosing this row shows, or `None` for a row that shows none
    /// of its own: a category that discloses its panes opens and closes their
    /// list, and each of them is chosen by its own row.
    #[must_use]
    pub fn destination(self) -> Option<Location> {
        match self {
            Self::Category(category) if category.row()?.discloses() => None,
            Self::Category(_) | Self::Pane(..) => self.location(),
        }
    }
}

/// The strip's rows for the sections `open` shows and a search `query`.
///
/// With no query the strip is every category, and the panes of every
/// disclosing category `open` holds open beneath it — any number of them at
/// once, since opening one section never closes another. With a query it is
/// every category the query reaches — by its own label, by a pane's title, or
/// by a setting label a pane declares — with the panes that matched disclosed
/// beneath their category whatever `open` says, so a matched setting is always
/// reachable in one press. A query that reaches nothing yields no rows, which
/// is the honest answer.
#[must_use]
pub fn strip_rows(open: &DisclosureSet<Category>, query: &str, board: Board) -> Vec<StripRow> {
    let mut rows = Vec::with_capacity(CATEGORIES.len());
    for row in CATEGORIES.iter().filter(|row| board.shows(row.category)) {
        if query.is_empty() {
            rows.push(StripRow::Category(row.category));
            if row.discloses() && open.is_open(&row.category) {
                rows.extend(
                    row.panes
                        .iter()
                        .map(|pane| StripRow::Pane(row.category, pane.pane)),
                );
            }
            continue;
        }
        let label_hit = contains_fold(row.label, query);
        let matched: Vec<&PaneRow> = row
            .panes
            .iter()
            .filter(|pane| pane_matches(pane, query))
            .collect();
        if !label_hit && matched.is_empty() {
            continue;
        }
        rows.push(StripRow::Category(row.category));
        if !row.discloses() {
            continue;
        }
        // A category reached only by its own label offers every pane, because
        // the reader has not said which; one reached through its panes offers
        // exactly those.
        if matched.is_empty() {
            rows.extend(
                row.panes
                    .iter()
                    .map(|pane| StripRow::Pane(row.category, pane.pane)),
            );
        } else {
            rows.extend(
                matched
                    .iter()
                    .map(|pane| StripRow::Pane(row.category, pane.pane)),
            );
        }
    }
    rows
}

/// Whether `query` reaches `pane`: its title, or any setting label it shows.
fn pane_matches(pane: &PaneRow, query: &str) -> bool {
    contains_fold(pane.title, query)
        || pane
            .settings
            .iter()
            .any(|setting| contains_fold(setting, query))
}

/// Whether `haystack` contains `needle`, comparing ASCII letters without
/// regard to case.
///
/// Case folding beyond ASCII would need a table this surface has no business
/// carrying, so the comparison is byte-wise over ASCII and exact elsewhere;
/// every label in the table is ASCII.
fn contains_fold(haystack: &str, needle: &str) -> bool {
    let needle = needle.as_bytes();
    if needle.is_empty() {
        return true;
    }
    let hay = haystack.as_bytes();
    hay.len() >= needle.len()
        && (0..=hay.len() - needle.len()).any(|start| {
            hay[start..start + needle.len()]
                .iter()
                .zip(needle)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
        })
}

/// The Login & startup pane's setting labels.
const LOGIN_SETTINGS: &[&str] = &[MachineSetting::LoginType.label()];

/// The TCP/IP pane's setting labels.
const TCP_IP_SETTINGS: &[&str] = &[
    MachineSetting::NetIpv4Enabled.label(),
    MachineSetting::NetIpv6Enabled.label(),
    MachineSetting::NetIpv6Privacy.label(),
    MachineSetting::NetTcpSynCookies.label(),
    MachineSetting::NetTcpKeepalive.label(),
    MachineSetting::NetTcpEcn.label(),
];

/// The Wi-Fi pane's setting labels: the subjects its discovered rows are
/// searched by, then the machine's policy rows.
const WIFI_SETTINGS: &[&str] = &[
    WIFI_FACTS[0],
    WIFI_FACTS[1],
    WIFI_FACTS[2],
    WIFI_FACTS[3],
    WIFI_FACTS[4],
    WIFI_FACTS[5],
    WIFI_FACTS[6],
    WIFI_FACTS[7],
    MachineSetting::WirelessControl.label(),
    MachineSetting::WirelessCountry.label(),
    MachineSetting::WirelessPrivateAddress.label(),
];

/// The Raspberry Pi pane's settable labels, which the search index reads.
const RASPBERRY_PI_SETTINGS: &[&str] = &[
    MachineSetting::FanMode.label(),
    MachineSetting::FanLine.label(),
    MachineSetting::FanSignal.label(),
    MachineSetting::FanStart.label(),
    MachineSetting::FanHysteresis.label(),
];

/// The Caching pane's setting labels.
const CACHING_SETTINGS: &[&str] = &[
    MachineSetting::CacheAll.label(),
    MachineSetting::CacheFilesystem.label(),
    MachineSetting::CacheBlock.label(),
    MachineSetting::CacheTransform.label(),
    MachineSetting::CacheSemantic.label(),
];

/// The Appearance pane's setting labels.
const APPEARANCE_SETTINGS: &[&str] = &[
    Setting::Appearance.label(),
    Setting::Font.label(),
    Setting::TextSize.label(),
    Setting::Contrast.label(),
    Setting::Density.label(),
    Setting::Motion.label(),
    Setting::Scale.label(),
];

/// The Displays pane's setting labels.
const DISPLAY_SETTINGS: &[&str] = &[Setting::Resolution.label()];

/// The Accessibility pane's setting labels: the shared rows, the pointer's
/// own, and the aids that help find it.
const ACCESSIBILITY_SETTINGS: &[&str] = &[
    Setting::Contrast.label(),
    Setting::Density.label(),
    Setting::Scale.label(),
    Setting::Motion.label(),
    Setting::CursorSet.label(),
    Setting::CursorSize.label(),
    Setting::CursorShadow.label(),
    Setting::CursorShake.label(),
    Setting::CursorLocate.label(),
    Setting::CursorTrail.label(),
];

/// The Notifications pane's setting labels: the desktop-wide switch, plus
/// the subject its discovered source rows are searched by.
const NOTIFICATION_SETTINGS: &[&str] = &[Setting::NotifyEnabled.label(), SOURCE_FACTS[0]];

/// The Lock Screen pane's setting labels: its setting, and its command.
const LOCK_SETTINGS: &[&str] = &[Setting::LockAfter.label(), Action::LockNow.label()];

/// The Language & Region pane's setting labels.
const LANGUAGE_SETTINGS: &[&str] = &[Setting::Region.label(), Setting::TimeZone.label()];

/// The Screensaver pane's setting labels: the subject a saver's own rows,
/// which each saver declares, are searched by, beside the feeds' rows and the
/// preview its group carries.
const SCREENSAVER_SETTINGS: &[&str] = &[
    Setting::ScreensaverAfter.label(),
    Chooser::Screensaver.label(),
    SAVER_FACTS[0],
    SLIDES_LABEL,
    TASKS_LABEL,
    Action::PreviewScreensaver.label(),
    Setting::DisplayOff.label(),
];

/// The Mouse pane's setting labels.
const MOUSE_SETTINGS: &[&str] = &[
    Setting::PrimaryButton.label(),
    Setting::PointerSpeed.label(),
    Setting::DoubleClick.label(),
];

/// The Trackpad pane's setting labels.
const TRACKPAD_SETTINGS: &[&str] = &[
    Setting::TapToClick.label(),
    Setting::NaturalScroll.label(),
    Setting::TrackpadSpeed.label(),
];

/// The Keyboard pane's setting labels.
const KEYBOARD_SETTINGS: &[&str] = &[Setting::RepeatDelay.label(), Setting::RepeatRate.label()];

/// The Wallpaper pane's setting labels: its five rows, then the picture.
const WALLPAPER_SETTINGS: &[&str] = &[
    Setting::Fit.label(),
    Setting::Backdrop.label(),
    Setting::Icons.label(),
    Setting::Sort.label(),
    Setting::AlignToGrid.label(),
    Chooser::Wallpaper.label(),
];

/// The Network Shares pane's searchable settings: the floor it stages, then
/// what its discovered plate draws.
const NETWORK_SHARES_SETTINGS: &[&str] = &[
    MachineSetting::SmbFloor.label(),
    crate::sharing::SHARING_FACTS[0],
    crate::sharing::SHARING_FACTS[1],
];

/// The Files pane's settings, as its rows label them.
const FILES_SETTINGS: &[&str] = &[
    FilesSetting::Start.label(),
    FilesSetting::Places.label(),
    FilesSetting::Toolbar.label(),
    FilesSetting::View.label(),
    FilesSetting::SortBy.label(),
    FilesSetting::Order.label(),
    FilesSetting::FoldersFirst.label(),
    FilesSetting::HideAppEndings.label(),
    FilesSetting::HideKnownEndings.label(),
    FilesSetting::HiddenItems.label(),
    FilesSetting::Thumbnails.label(),
    FilesSetting::FolderContents.label(),
    FilesSetting::Desktop(DriveClass::System).label(),
    FilesSetting::Desktop(DriveClass::Fixed).label(),
    FilesSetting::Desktop(DriveClass::Removable).label(),
    FilesSetting::Desktop(DriveClass::Network).label(),
    FilesSetting::Desktop(DriveClass::Images).label(),
    FilesSetting::ConfirmTrash.label(),
    FilesSetting::UnmountWhenClosed.label(),
];

/// Every category, in sidebar order, with its panes.
///
/// The single definition of the whole surface. The order is the reading order
/// the desktop presents, one [`Group`] after another: what the system is, how
/// it looks, the screen, what asks for attention, its connections, what drives
/// it, who uses it, and last the machine's own power and storage.
pub const CATEGORIES: &[CategoryRow] = &[
    CategoryRow {
        category: Category::General,
        label: "General",
        icon: IconKind::Settings,
        group: Group::System,
        panes: &[
            PaneRow {
                pane: Pane::About,
                name: "about",
                title: "About",
                icon: Some(IconKind::About),
                backing: PaneBacking::Composed(PaneContent::About),
                settings: ABOUT_FACTS,
            },
            PaneRow {
                pane: Pane::LoginStartup,
                name: "login-startup",
                title: "Login & startup",
                icon: Some(IconKind::Startup),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::LoginStartup)),
                settings: LOGIN_SETTINGS,
            },
            PaneRow {
                pane: Pane::Caching,
                name: "caching",
                title: "Caching",
                icon: Some(IconKind::Caching),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::Caching)),
                settings: CACHING_SETTINGS,
            },
            PaneRow {
                pane: Pane::DateTime,
                name: "date-time",
                title: "Date & Time",
                icon: Some(IconKind::DateTime),
                backing: PaneBacking::Composed(PaneContent::Clock),
                settings: CLOCK_FACTS,
            },
        ],
    },
    CategoryRow {
        category: Category::Appearance,
        label: "Appearance",
        icon: IconKind::Appearance,
        group: Group::Look,
        panes: &[PaneRow {
            pane: Pane::Appearance,
            name: "appearance",
            title: "Appearance",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Appearance)),
            settings: APPEARANCE_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Wallpaper,
        label: "Wallpaper",
        icon: IconKind::Wallpaper,
        group: Group::Look,
        panes: &[PaneRow {
            pane: Pane::Wallpaper,
            name: tairix_wallpaper::WALLPAPER_PANE,
            title: "Wallpaper",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Wallpaper)),
            settings: WALLPAPER_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Theme,
        label: "Theme",
        icon: IconKind::Theme,
        group: Group::Look,
        panes: &[PaneRow {
            pane: Pane::Theme,
            name: "theme",
            title: "Theme",
            icon: None,
            backing: PaneBacking::None {
                missing: "This system has no desktop themes: nothing gathers an appearance, a \
                          desktop picture and an accent palette under one name, and the accent \
                          colours are fixed by the light and dark appearances. The appearance is \
                          set in Appearance and the picture in Wallpaper.",
                needs: "A desktop theme naming an appearance, a wallpaper and an accent palette, \
                        and accent palettes for a theme to choose among.",
            },
            settings: &[],
        }],
    },
    CategoryRow {
        category: Category::Files,
        label: "Files",
        icon: IconKind::FileManager,
        group: Group::Look,
        panes: &[PaneRow {
            pane: Pane::Files,
            name: tairix_browse::SETTINGS_PANE,
            title: "Files",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Files)),
            settings: FILES_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Displays,
        label: "Displays",
        icon: IconKind::Display,
        group: Group::Screen,
        panes: &[PaneRow {
            pane: Pane::Displays,
            name: "displays",
            title: "Displays",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Displays)),
            settings: DISPLAY_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::LockScreen,
        label: "Lock Screen",
        icon: IconKind::LockScreen,
        group: Group::Screen,
        panes: &[PaneRow {
            pane: Pane::LockScreen,
            name: "lock-screen",
            title: "Lock Screen",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::LockScreen)),
            settings: LOCK_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Screensaver,
        label: "Screensaver",
        icon: IconKind::Screensaver,
        group: Group::Screen,
        panes: &[PaneRow {
            pane: Pane::Screensaver,
            name: "screensaver",
            title: "Screensaver",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Screensaver)),
            settings: SCREENSAVER_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Notifications,
        label: "Notifications",
        icon: IconKind::Notifications,
        group: Group::Attention,
        panes: &[PaneRow {
            pane: Pane::Notifications,
            name: "notifications",
            title: "Notifications",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Notifications)),
            settings: NOTIFICATION_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Sound,
        label: "Sound",
        icon: IconKind::Sound,
        group: Group::Attention,
        panes: &[
            PaneRow {
                pane: Pane::Sound,
                name: "sound",
                title: "Output & Input",
                icon: Some(IconKind::SoundDevices),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::Sound)),
                settings: &SOUND_FACTS,
            },
            PaneRow {
                pane: Pane::SoundEffects,
                name: "sound-effects",
                title: "Sound Effects",
                icon: Some(IconKind::SoundEffects),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::SoundEffects)),
                settings: &EFFECTS_FACTS,
            },
        ],
    },
    CategoryRow {
        category: Category::Networking,
        label: "Networking",
        icon: IconKind::Networking,
        group: Group::Connections,
        panes: &[
            PaneRow {
                pane: Pane::Ethernet,
                name: tairix_netconfig::SETTINGS_PANE,
                title: "Ethernet",
                icon: Some(IconKind::Ethernet),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::Ethernet)),
                settings: ADDRESSING_FACTS,
            },
            PaneRow {
                pane: Pane::WiFi,
                name: tairix_abi::wlan::WIFI_SETTINGS_PANE,
                title: "Wi-Fi",
                icon: Some(IconKind::WiFi),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::WiFi)),
                settings: WIFI_SETTINGS,
            },
            PaneRow {
                pane: Pane::Dns,
                name: "dns",
                title: "DNS",
                icon: Some(IconKind::Dns),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::Dns)),
                settings: RESOLVER_FACTS,
            },
            PaneRow {
                pane: Pane::TcpIp,
                name: "tcp-ip",
                title: "TCP/IP",
                icon: Some(IconKind::TcpIp),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::TcpIp)),
                settings: TCP_IP_SETTINGS,
            },
        ],
    },
    CategoryRow {
        category: Category::Bluetooth,
        label: "Bluetooth",
        icon: IconKind::Bluetooth,
        group: Group::Connections,
        panes: &[PaneRow {
            pane: Pane::Bluetooth,
            name: "bluetooth",
            title: "Bluetooth",
            icon: None,
            backing: PaneBacking::None {
                missing: "This system has no Bluetooth support at all: nothing to reach a radio \
                          through, nothing to speak the protocol, and nowhere to remember a \
                          paired device.",
                needs: "A host-controller transport, a host stack, and a pairing store.",
            },
            settings: &[],
        }],
    },
    CategoryRow {
        category: Category::Sharing,
        label: "Sharing",
        icon: IconKind::Sharing,
        group: Group::Connections,
        panes: &[
            PaneRow {
                pane: Pane::Sharing,
                name: "sharing",
                title: "Sharing",
                icon: Some(IconKind::SharingServices),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::SharingServices)),
                settings: crate::services::SERVICES_FACTS,
            },
            PaneRow {
                pane: Pane::FileSharing,
                name: "file-sharing",
                title: "File Sharing",
                icon: Some(IconKind::FileSharing),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::FileSharing)),
                settings: crate::fileshare::FILE_SHARING_FACTS,
            },
            PaneRow {
                pane: Pane::NetworkShares,
                name: "network-shares",
                title: "Network Shares",
                icon: Some(IconKind::NetworkShares),
                backing: PaneBacking::Composed(PaneContent::Form(Composition::NetworkShares)),
                settings: NETWORK_SHARES_SETTINGS,
            },
        ],
    },
    CategoryRow {
        category: Category::Keyboard,
        label: "Keyboard",
        icon: IconKind::Keyboard,
        group: Group::Devices,
        panes: &[PaneRow {
            pane: Pane::Keyboard,
            name: "keyboard",
            title: "Keyboard",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Keyboard)),
            settings: KEYBOARD_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Mouse,
        label: "Mouse",
        icon: IconKind::Mouse,
        group: Group::Devices,
        panes: &[PaneRow {
            pane: Pane::Mouse,
            name: "mouse",
            title: "Mouse",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Mouse)),
            settings: MOUSE_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Trackpad,
        label: "Trackpad",
        icon: IconKind::Trackpad,
        group: Group::Devices,
        panes: &[PaneRow {
            pane: Pane::Trackpad,
            name: "trackpad",
            title: "Trackpad",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Trackpad)),
            settings: TRACKPAD_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Touchscreen,
        label: "Touchscreen",
        icon: IconKind::Touchscreen,
        group: Group::Devices,
        panes: &[PaneRow {
            pane: Pane::Touchscreen,
            name: "touchscreen",
            title: "Touchscreen",
            icon: None,
            backing: PaneBacking::None {
                missing: "A touchscreen covers the one screen edge to edge and has nothing to \
                          set: a finger is the pointer, two scroll and pinch.",
                needs: "A second screen, to choose which one a touchscreen covers.",
            },
            settings: &[],
        }],
    },
    CategoryRow {
        category: Category::Printers,
        label: "Printers & Scanners",
        icon: IconKind::Printer,
        group: Group::Devices,
        panes: &[PaneRow {
            pane: Pane::Printers,
            name: "printers",
            title: "Printers & Scanners",
            icon: None,
            backing: PaneBacking::None {
                missing: "This system cannot print or scan: there is nothing to hold a print \
                          queue, no way for a program to ask to scan, and no driver class for \
                          either.",
                needs: "A print spooler, a scanning interface, and a driver class for both.",
            },
            settings: &[],
        }],
    },
    CategoryRow {
        category: Category::Accessibility,
        label: "Accessibility",
        icon: IconKind::Accessibility,
        group: Group::People,
        panes: &[PaneRow {
            pane: Pane::Accessibility,
            name: "accessibility",
            title: "Accessibility",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Accessibility)),
            settings: ACCESSIBILITY_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Language,
        label: "Language & Region",
        icon: IconKind::Language,
        group: Group::People,
        panes: &[PaneRow {
            pane: Pane::Language,
            name: "language",
            title: "Language & Region",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Language)),
            settings: LANGUAGE_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Users,
        label: "Users & Groups",
        icon: IconKind::Users,
        group: Group::People,
        panes: &[PaneRow {
            pane: Pane::Users,
            name: "users",
            title: "Users & Groups",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::Users)),
            settings: ACCOUNT_FACTS,
        }],
    },
    CategoryRow {
        category: Category::RaspberryPi,
        label: "Raspberry Pi",
        icon: IconKind::BoardFan,
        group: Group::Machine,
        panes: &[PaneRow {
            pane: Pane::RaspberryPi,
            name: "raspberry-pi",
            title: "Raspberry Pi",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Form(Composition::RaspberryPi)),
            settings: RASPBERRY_PI_SETTINGS,
        }],
    },
    CategoryRow {
        category: Category::Power,
        label: "Power",
        icon: IconKind::Power,
        group: Group::Machine,
        panes: &[PaneRow {
            pane: Pane::Power,
            name: "power",
            title: "Power",
            icon: None,
            backing: PaneBacking::None {
                missing: "This system reads no power supply or battery, has no driver that could \
                          report one, and has no sleep path. Restarting and shutting down are on \
                          the icon bar's system menu.",
                needs: "A power-supply interface, a driver to serve it, and a firmware sleep path.",
            },
            settings: &[],
        }],
    },
    CategoryRow {
        category: Category::Storage,
        label: "Storage",
        icon: IconKind::Storage,
        group: Group::Machine,
        panes: &[PaneRow {
            pane: Pane::Storage,
            name: "storage",
            title: "Storage",
            icon: None,
            backing: PaneBacking::Composed(PaneContent::Volumes),
            settings: VOLUME_FACTS,
        }],
    },
];
