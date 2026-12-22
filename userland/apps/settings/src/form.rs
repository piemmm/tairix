//! The settings registry as form rows, laid down the one column of plates
//! every composed pane draws (`tairix_controls::FieldColumn`).
//!
//! One definition of each settable, and the panes that each select a subset
//! of it: Appearance offers light/dark and the interface axes, Accessibility
//! groups the same rows the way a reader looking for them would, and
//! Wallpaper the pinboard's own five. A reader looks for contrast in either
//! of the first two, so neither pane may carry its own copy of what contrast
//! *is* — the label, the sentence beneath it, the choices it offers, and the
//! key it writes all live here once.
//!
//! The settables span **three** stores, and a composition names which of
//! them its rows write: the desktop's own document, which the session owns
//! and adopts a change to at once; the machine's `system.conf`; and the
//! network store, both of which `configure` owns and a staged change is
//! applied to by re-running it as an account that may. One plate column
//! serves all three — a second would be more places to get focus,
//! scrolling and hit-testing right (`crate::machine` and `crate::network`
//! hold those two stores' settables themselves).
//!
//! A composition's groups are usually declared here, in a static table. A
//! networking one's are **discovered** instead, from a document only an
//! authenticated run can answer, so its rows name an interface by its
//! index in that document rather than by a name a static table could
//! carry.
//!
//! A composition also names the **group of keys** its rows write, because
//! the session merges an apply over what the desktop holds: a pane that
//! posted the whole document would reimpose whatever the *other* panes
//! happened to hold when it opened.
//!
//! Nothing here performs I/O or holds authority. A row reports the choice the
//! reader made; the pane renders the document that choice implies and the
//! session decides whether to adopt it.

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use tairix_abi::desktop::{Appearance, Contrast, Density, Motion};
use tairix_abi::font_ipc::FamilyEntry;
use tairix_abi::net_ipc::NetServerAddr;
use tairix_abi::time::Duration64;
use tairix_abi::users_admin::SmbSignInState;
use tairix_abi::window_ipc::PreviewSubject;
use tairix_abi::wlan::IfName;
use tairix_abi::zone::ZoneName;
use tairix_abi::{BundleId, Errno};
use tairix_appconf::Registry;
use tairix_audio::stream::DeviceControl;
use tairix_browse::{DriveClass, FilerKey, FilerPreferences};
use tairix_colour::Rgb;
use tairix_controls::{
    Button, ButtonContent, ColumnLayouts, ColumnPlace, ComboBox, ControlRole, ControlState,
    FieldAction, FieldColumn, FieldControl, FieldGroup, FieldGroupAction, FieldLayout, FieldRow,
    Keystroke, SecretField, Slider, StatusPill, TextAction, ValidationState,
};
use tairix_geometry::{Rect, Region, Scale};
use tairix_input::InputEvent;
use tairix_netconfig::{ConfigError, IfaceKey, NetworkConfig};
use tairix_raster::Surface;
use tairix_sysconfig::SystemConfig;
use tairix_theme::{points_of, CursorSetId, Fonts, SignalRole, Theme};
use tairix_users::Salt;
use tairix_util::conf::ValueShape;
use tairix_wallpaper::{
    Backdrop, CatalogItem, CursorSize, DesktopSettings, DisplayOffAfter, IconFlow, IconSort,
    IdleAfter, PointerSpeed, PointerTrail, PrimaryButton, RepeatRate, Resolution, SettingsKey,
    TextFamily, TextSize, WallpaperFit,
};
use tairix_wlanclient::trip::{asks_passphrase, JoinAsk, Unjoinable, Wanted, NAMED_SECURITY};
use tairix_wlanclient::Sighting;

use crate::accounts::{
    self, AccountApply, AccountFacts, AccountField, AccountSetting, Unappliable,
};
use crate::civil::{self, CivilChoices};
use crate::effects::{self, EffectsAsk, EffectsReading, EffectsRow};
use crate::files::FilesSetting;
use crate::fileshare::{self, ShareEdit, ShareRow, SharesDoc, VerifyJob};
use crate::machine::{MachineSetting, Offers};
use crate::network::{self, Addressing, Choice, IfaceSetting};
use crate::notices;
use crate::pi::Cooling;
use crate::pictures::{self, Chooser, PictureWanted, Pictured, Pictures};
use crate::saver::{self, SaverEntry, SaverRow};
use crate::services::{self, ServiceRow, ServicesKnown};
use crate::sharing::SharesKnown;
use crate::sound::{self, SoundReading, SoundRow};
use crate::wifi::{self, JoinTarget, Moved, WifiAsk, WifiReading, WifiRow, WifiView};

/// The UI scales the surface offers, as percentages of the reference
/// density.
///
/// A ladder rather than the whole range [`Scale`] admits: every step is one a
/// reader would choose deliberately, and a continuous control would post a
/// document per pointer sample. A desktop already set to a percentage off the
/// ladder keeps it — it is appended as its own choice rather than silently
/// rounded to a neighbour, which would change a setting the reader only came
/// to look at.
const SCALE_LADDER: [u32; 7] = [100, 125, 150, 175, 200, 250, 300];

/// The text sizes the Text size row offers beside the theme's own, in points.
/// A desktop set to one off the ladder keeps it, as a choice of its own.
const TEXT_POINTS_LADDER: [u16; 12] = [8, 9, 10, 11, 12, 13, 14, 16, 18, 20, 22, 24];

/// The double-click intervals the Mouse pane's slider stops at, in
/// milliseconds, from the slowest double-click to the fastest. A desktop set
/// to one off the ladder keeps it, as a stop of its own.
const DOUBLE_CLICK_LADDER_MS: [u32; 7] = [1_000, 800, 600, 500, 400, 300, 200];

/// The pointer speeds the Mouse pane's slider stops at, as percentages,
/// slowest first.
const SPEED_LADDER: [u16; 7] = [50, 75, 100, 125, 150, 200, 300];

/// The repeat delays the Keyboard pane's slider stops at, in milliseconds,
/// longest first.
const REPEAT_DELAY_LADDER_MS: [u32; 5] = [1_000, 750, 500, 375, 250];

/// The repeat rates the Keyboard pane's slider stops at past *Off*, per
/// second, slowest first.
const REPEAT_RATE_LADDER: [u8; 7] = [5, 10, 15, 20, 30, 45, 60];

/// The idle waits the Screensaver and Lock Screen panes offer beside
/// *Never*, in minutes.
const IDLE_LADDER_MINUTES: [u16; 9] = [1, 2, 5, 10, 15, 20, 30, 45, 60];

/// The waits after the screensaver starts that the display-off row offers
/// beside *Never*, in minutes: at once, then minutes into hours.
const DISPLAY_OFF_LADDER_MINUTES: [u16; 15] = [
    0, 1, 2, 5, 10, 15, 30, 60, 120, 180, 240, 360, 480, 720, 1_440,
];

/// The backdrop colours the backdrop row offers: the active theme's own
/// desktop colour first, then a small fixed palette of named flat colours.
///
/// A named palette rather than a free-form colour entry: the settings
/// document's backdrop is one opaque `rrggbb` value, and a closed set is a
/// complete choice with no text field to validate. A backdrop already in
/// effect that this palette does not carry is still offered, under its own
/// bare `rrggbb` spelling, so opening the pane never quietly changes the
/// colour that is already on screen.
const BACKDROP_PALETTE: [(&str, Backdrop); 6] = [
    ("Theme", Backdrop::Theme),
    ("Black", Backdrop::Colour(Rgb::new(0x00, 0x00, 0x00))),
    ("Slate", Backdrop::Colour(Rgb::new(0x2e, 0x34, 0x40))),
    ("Ocean", Backdrop::Colour(Rgb::new(0x1b, 0x3a, 0x5c))),
    ("Moss", Backdrop::Colour(Rgb::new(0x2c, 0x40, 0x2c))),
    ("Linen", Backdrop::Colour(Rgb::new(0xe8, 0xe0, 0xd8))),
];

/// A choice space the settings document cannot supply on its own.
///
/// Every other row derives its choices from the closed value set the
/// registry carries, so it needs nothing beyond the document. The pointer
/// set is the exception: which sets exist is what the desktop's store
/// holds, and this application may not read it — the session lists it and
/// answers, so the answer is threaded in here rather than guessed.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Offered<'a> {
    /// The cursor sets the desktop offers besides the always-present
    /// built-in one, in the order it listed them.
    pub cursor_sets: &'a [CursorSetId],
    /// The font store's families and the theme's own text, once listed.
    pub text: Option<&'a TextChoices>,
    /// The output the desktop is drawn on, once the desktop has said: the
    /// resolutions on offer are the ones it can show.
    pub output: Option<(u32, u32)>,
    /// The delegated zone store's regions and places, which the Language &
    /// Region rows offer.
    pub(crate) civil: Option<&'a CivilChoices>,
    /// The machine's own zone, which *Default* reads.
    pub(crate) machine_zone: Option<ZoneName>,
}

/// What the Text rows offer beyond the document: the families the font store
/// lists and the theme's own text, which their *Default* choices name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextChoices {
    /// The store's selectable families, in the order it listed them.
    pub families: Vec<FamilyEntry>,
    /// The theme's own fonts, as it was registered.
    pub theme: Fonts,
}

/// One settable of the desktop's settings registry.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Setting {
    /// Light or dark.
    Appearance,
    /// How much separation is drawn around a control.
    Contrast,
    /// How much room a control is given.
    Density,
    /// Whether a state change is animated.
    Motion,
    /// The UI scale every logical length is resolved through.
    Scale,
    /// The size the desktop is drawn at.
    Resolution,
    /// The family interface text is drawn in.
    Font,
    /// The body size every text role derives from, in points.
    TextSize,
    /// How the desktop picture is placed on the screen.
    Fit,
    /// The flat colour shown wherever the picture does not reach.
    Backdrop,
    /// The corner the desktop's icon grid grows from.
    Icons,
    /// The order the `Desktop` folder's icons are sorted in.
    Sort,
    /// Whether an icon put down on the desktop settles onto its grid.
    AlignToGrid,
    /// Which cursor set the pointer is drawn from.
    CursorSet,
    /// How large the pointer is drawn.
    CursorSize,
    /// Whether the pointer casts a shadow.
    CursorShadow,
    /// Whether shaking the pointer grows it for a moment.
    CursorShake,
    /// Whether a lone press of Ctrl shows where the pointer is.
    CursorLocate,
    /// How long a trail the pointer leaves behind it.
    CursorTrail,
    /// Whether the desktop shows notifications at all.
    NotifyEnabled,
    /// Which mouse button is primary.
    PrimaryButton,
    /// How far apart a double-click's presses may be.
    DoubleClick,
    /// How far the pointer moves for a movement of the mouse.
    PointerSpeed,
    /// Whether a tap on a touchpad clicks.
    TapToClick,
    /// Whether two fingers on a touchpad move the content rather than the
    /// view.
    NaturalScroll,
    /// How far a touchpad finger moves the pointer.
    TrackpadSpeed,
    /// How long a key is held before it repeats.
    RepeatDelay,
    /// How often a held key repeats.
    RepeatRate,
    /// How long the desktop sits idle before the screensaver starts.
    ScreensaverAfter,
    /// How long after the screensaver starts the display is switched off.
    DisplayOff,
    /// How long the desktop sits idle before the screen locks.
    LockAfter,
    /// The region whose conventions dates and times are written in.
    Region,
    /// The zone the desktop's clocks read.
    TimeZone,
}

impl Setting {
    /// The registry key this setting writes.
    #[must_use]
    pub const fn key(self) -> SettingsKey {
        match self {
            Self::Appearance => SettingsKey::Appearance,
            Self::Contrast => SettingsKey::Contrast,
            Self::Density => SettingsKey::Density,
            Self::Motion => SettingsKey::Motion,
            Self::Scale => SettingsKey::Scale,
            Self::Resolution => SettingsKey::Resolution,
            Self::Font => SettingsKey::FontFamily,
            Self::TextSize => SettingsKey::FontSize,
            Self::Fit => SettingsKey::Fit,
            Self::Backdrop => SettingsKey::Backdrop,
            Self::Icons => SettingsKey::Icons,
            Self::Sort => SettingsKey::Sort,
            Self::AlignToGrid => SettingsKey::Grid,
            Self::CursorSet => SettingsKey::CursorSet,
            Self::CursorSize => SettingsKey::CursorSize,
            Self::CursorShadow => SettingsKey::CursorShadow,
            Self::CursorShake => SettingsKey::CursorShake,
            Self::CursorLocate => SettingsKey::CursorLocate,
            Self::CursorTrail => SettingsKey::CursorTrail,
            Self::NotifyEnabled => SettingsKey::NotifyEnabled,
            Self::PrimaryButton => SettingsKey::PointerPrimary,
            Self::DoubleClick => SettingsKey::DoubleClick,
            Self::PointerSpeed => SettingsKey::PointerSpeed,
            Self::TapToClick => SettingsKey::TouchpadTap,
            Self::NaturalScroll => SettingsKey::TouchpadNatural,
            Self::TrackpadSpeed => SettingsKey::TouchpadSpeed,
            Self::RepeatDelay => SettingsKey::RepeatDelay,
            Self::RepeatRate => SettingsKey::RepeatRate,
            Self::ScreensaverAfter => SettingsKey::ScreensaverAfter,
            Self::DisplayOff => SettingsKey::DisplayOffAfter,
            Self::LockAfter => SettingsKey::LockAfter,
            Self::Region => SettingsKey::Region,
            Self::TimeZone => SettingsKey::TimeZone,
        }
    }

    /// The row's leading label, which is also its search term.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Contrast => "Contrast",
            Self::Density => "Density",
            Self::Motion => "Motion",
            Self::Scale => "Interface scale",
            Self::Resolution => "Resolution",
            Self::Font => "Font",
            Self::TextSize => "Text size",
            Self::Fit => "Fit",
            Self::Backdrop => "Backdrop",
            Self::Icons => "Icons",
            Self::Sort => "Sort",
            Self::AlignToGrid => "Align to grid",
            Self::CursorSet => "Pointer set",
            Self::CursorSize => "Pointer size",
            Self::CursorShadow => "Pointer shadow",
            Self::CursorShake => "Shake to find",
            Self::CursorLocate => "Find with Ctrl",
            Self::CursorTrail => "Pointer trails",
            Self::NotifyEnabled => "Show notifications",
            Self::PrimaryButton => "Primary button",
            Self::DoubleClick => "Double-click speed",
            Self::PointerSpeed => "Pointer speed",
            Self::TapToClick => "Tap to click",
            Self::NaturalScroll => "Natural scrolling",
            Self::TrackpadSpeed => "Tracking speed",
            Self::RepeatDelay => "Repeat delay",
            Self::RepeatRate => "Repeat rate",
            Self::ScreensaverAfter => "Start after",
            Self::DisplayOff => "Turn display off",
            Self::LockAfter => "Lock after",
            Self::Region => "Region",
            Self::TimeZone => "Time zone",
        }
    }

    /// The sentence beneath the label: what choosing this actually does.
    #[must_use]
    #[allow(clippy::too_many_lines)] // One sentence per setting: a table, not logic.
    pub const fn description(self) -> &'static str {
        match self {
            Self::Appearance => "Whether windows, menus and the icon bar are drawn light or dark.",
            Self::Contrast => {
                "How strongly a control is separated from what is behind it. Monochrome tells \
                 every state apart by shape rather than by colour."
            }
            Self::Density => {
                "How much room a control is given: its height, its padding and the gap to the \
                 next. Text and corners keep their size."
            }
            Self::Motion => {
                "Whether a state change is animated. Reduced motion still shows the change, at \
                 once rather than over time."
            }
            Self::Scale => "How large every length on the desktop is drawn.",
            Self::Resolution => {
                "How many pixels the desktop is drawn with. The screen keeps its own, and a \
                 smaller desktop is enlarged to fill it."
            }
            Self::Font => {
                "The typeface windows, menus and the icon bar set their text in. Terminal text \
                 keeps its own."
            }
            Self::TextSize => {
                "How large text is set, in points. Every heading and caption follows it, \
                 whichever font draws it."
            }
            Self::Fit => "How the picture is placed on the screen.",
            Self::Backdrop => {
                "The flat colour behind the picture, and instead of it wherever it does not reach."
            }
            Self::Icons => {
                "The corner icons are laid out from: where one with no place of its own goes, \
                 and where Tidy Up starts."
            }
            Self::Sort => "The order icons with no place of their own are laid out in.",
            Self::AlignToGrid => {
                "An icon put down on the desktop settles into the nearest free place on its \
                 grid. Off, it stays exactly where it is put."
            }
            Self::CursorSet => {
                "Which artwork the pointer is drawn from. Standard is the built-in set."
            }
            Self::CursorSize => {
                "How large the pointer is drawn, on top of the interface scale above."
            }
            Self::CursorShadow => {
                "A soft shadow beneath the pointer, lifting it off whatever it is over."
            }
            Self::CursorShake => {
                "Move the mouse quickly back and forth and the pointer grows for a moment, so \
                 it is easy to spot."
            }
            Self::CursorLocate => {
                "Press and release Ctrl on its own and rings close in on the pointer to show \
                 where it is."
            }
            Self::CursorTrail => {
                "Fading copies of the pointer follow it as it moves, so its path is easy to \
                 follow."
            }
            Self::NotifyEnabled => {
                "Whether any notification reaches the desktop. Off shows none, whatever each \
                 program below may show."
            }
            Self::PrimaryButton => "The button that selects and opens. The other one opens a menu.",
            Self::DoubleClick => {
                "How far apart two clicks may be and still open what they are on. Every \
                 program on the desktop uses the same interval."
            }
            Self::PointerSpeed => "How far the pointer moves for a movement of the mouse.",
            Self::TapToClick => {
                "Tap with one finger to click, two to open a menu, three for the middle button. \
                 Tap and touch again at once to drag."
            }
            Self::NaturalScroll => {
                "Two fingers move what is shown, as on a touchscreen. Off, they move the view, \
                 as a wheel does."
            }
            Self::TrackpadSpeed => {
                "How far the pointer moves for a movement of a finger. A faster movement always \
                 goes further."
            }
            Self::RepeatDelay => "How long a key is held before it starts to repeat.",
            Self::RepeatRate => {
                "How often a held key repeats. Off types it once, however long it is held."
            }
            Self::ScreensaverAfter => {
                "How long the desktop sits without a key press or a movement of the mouse before \
                 the screensaver covers it."
            }
            Self::DisplayOff => {
                "How long after the screensaver starts the display is switched off to save \
                 energy. A display that cannot be switched off goes black and still instead."
            }
            Self::LockAfter => {
                "How long the desktop sits without a key press or a movement of the mouse before \
                 the screen locks."
            }
            Self::Region => "How the desktop writes dates and times.",
            Self::TimeZone => "Where the desktop's clocks read the time.",
        }
    }

    /// What this setting offers the reader and which of it the desktop
    /// currently holds: a list of choices, or the stops of a slider running
    /// between two words.
    ///
    /// Both are derived from the closed set the registry carries, so a value
    /// this surface offers is always one the document accepts, and both are
    /// indexed the way [`adopt`](Self::adopt) takes them.
    fn offer(self, settings: &DesktopSettings, offered: Offered<'_>) -> Offer {
        let list = |(choices, at)| Offer::List(choices, at);
        match self {
            Self::Appearance => list(pick(
                &Appearance::ALL,
                settings.appearance,
                appearance_label,
            )),
            Self::Contrast => list(pick(&Contrast::ALL, settings.contrast, contrast_label)),
            Self::Density => list(pick(&Density::ALL, settings.density, density_label)),
            Self::Motion => list(pick(&Motion::ALL, settings.motion, motion_label)),
            Self::Scale => list(scale_choices(settings.scale)),
            Self::Resolution => list(resolution_choices(settings.resolution, offered.output)),
            Self::Font | Self::TextSize => list(text_choices(self, settings, offered.text)),
            Self::Fit => list(pick(&WallpaperFit::ALL, settings.fit, fit_label)),
            Self::Backdrop => list(backdrop_choices(settings.backdrop)),
            Self::Icons => list(pick(&IconFlow::ALL, settings.icons, icon_flow_label)),
            Self::Sort => list(pick(&IconSort::ALL, settings.sort, icon_sort_label)),
            Self::AlignToGrid => list(pick(&SWITCH, settings.align_to_grid, switch_label)),
            Self::CursorSet => list(cursor_set_choices(settings.cursor_set, offered.cursor_sets)),
            Self::CursorSize => list(pick(
                &CursorSize::ALL,
                settings.cursor_size,
                cursor_size_label,
            )),
            Self::CursorShadow => list(pick(&SWITCH, settings.cursor_shadow, switch_label)),
            Self::CursorShake => list(pick(&SWITCH, settings.cursor_shake, switch_label)),
            Self::CursorLocate => list(pick(&SWITCH, settings.cursor_locate, switch_label)),
            Self::CursorTrail => list(pick(&PointerTrail::ALL, settings.cursor_trail, trail_label)),
            Self::NotifyEnabled => list(pick(
                &SWITCH,
                settings.notifications.enabled(),
                switch_label,
            )),
            Self::PrimaryButton => list(pick(
                &PrimaryButton::ALL,
                settings.primary_button,
                primary_button_label,
            )),
            Self::DoubleClick => Offer::scale(
                &millis_ladder(&DOUBLE_CLICK_LADDER_MS, settings.double_click),
                &settings.double_click,
                ("Slow", "Fast"),
            ),
            Self::PointerSpeed => Offer::scale(
                &speed_ladder(settings.pointer_speed),
                &settings.pointer_speed,
                ("Slow", "Fast"),
            ),
            Self::TapToClick => list(pick(&SWITCH, settings.touchpad.tap, switch_label)),
            Self::NaturalScroll => list(pick(
                &SWITCH,
                settings.touchpad.natural_scroll,
                switch_label,
            )),
            Self::TrackpadSpeed => Offer::scale(
                &speed_ladder(settings.touchpad.speed),
                &settings.touchpad.speed,
                ("Slow", "Fast"),
            ),
            Self::RepeatDelay => Offer::scale(
                &millis_ladder(&REPEAT_DELAY_LADDER_MS, settings.repeat_delay),
                &settings.repeat_delay,
                ("Long", "Short"),
            ),
            Self::RepeatRate => Offer::scale(
                &rate_ladder(settings.repeat_rate),
                &settings.repeat_rate,
                ("Off", "Fast"),
            ),
            Self::ScreensaverAfter => list(labelled(
                &idle_ladder(settings.screensaver_after),
                settings.screensaver_after,
                idle_label,
            )),
            Self::DisplayOff => list(labelled(
                &display_off_ladder(settings.display_off_after),
                settings.display_off_after,
                display_off_label,
            )),
            Self::LockAfter => list(labelled(
                &idle_ladder(settings.lock_after),
                settings.lock_after,
                idle_label,
            )),
            Self::Region => list(civil::region_choices(settings, offered.civil)),
            Self::TimeZone => Offer::Chooser,
        }
    }

    /// Write the choice at `index` onto `settings`, answering whether it
    /// named one this setting offers.
    ///
    /// Fails closed: an index outside the list this very surface built
    /// changes nothing, so a routing defect cannot post a setting the reader
    /// did not choose.
    fn adopt(self, index: usize, settings: &mut DesktopSettings, offered: Offered<'_>) -> bool {
        match self {
            Self::Appearance => set(&Appearance::ALL, index, &mut settings.appearance),
            Self::Contrast => set(&Contrast::ALL, index, &mut settings.contrast),
            Self::Density => set(&Density::ALL, index, &mut settings.density),
            Self::Motion => set(&Motion::ALL, index, &mut settings.motion),
            Self::Scale => set(&scale_ladder(settings.scale), index, &mut settings.scale),
            Self::Font => take(
                family_ladder(settings.text_family, offered.text),
                index,
                &mut settings.text_family,
            ),
            Self::TextSize => take(
                size_ladder(settings.text_size, offered.text),
                index,
                &mut settings.text_size,
            ),
            Self::Resolution => set(
                &resolution_ladder(settings.resolution, offered.output),
                index,
                &mut settings.resolution,
            ),
            Self::Fit => set(&WallpaperFit::ALL, index, &mut settings.fit),
            Self::Backdrop => take(
                backdrop_ladder(settings.backdrop),
                index,
                &mut settings.backdrop,
            ),
            Self::Icons => set(&IconFlow::ALL, index, &mut settings.icons),
            Self::Sort => set(&IconSort::ALL, index, &mut settings.sort),
            Self::AlignToGrid => set(&SWITCH, index, &mut settings.align_to_grid),
            Self::CursorSet => set(
                &cursor_set_ladder(settings.cursor_set, offered.cursor_sets),
                index,
                &mut settings.cursor_set,
            ),
            Self::CursorSize => set(&CursorSize::ALL, index, &mut settings.cursor_size),
            Self::CursorShadow => set(&SWITCH, index, &mut settings.cursor_shadow),
            Self::CursorShake => set(&SWITCH, index, &mut settings.cursor_shake),
            Self::CursorLocate => set(&SWITCH, index, &mut settings.cursor_locate),
            Self::CursorTrail => set(&PointerTrail::ALL, index, &mut settings.cursor_trail),
            Self::NotifyEnabled => match SWITCH.get(index) {
                Some(enabled) => {
                    settings.notifications.set_enabled(*enabled);
                    true
                }
                None => false,
            },
            Self::PrimaryButton => set(&PrimaryButton::ALL, index, &mut settings.primary_button),
            Self::DoubleClick => set(
                &millis_ladder(&DOUBLE_CLICK_LADDER_MS, settings.double_click),
                index,
                &mut settings.double_click,
            ),
            Self::PointerSpeed => set(
                &speed_ladder(settings.pointer_speed),
                index,
                &mut settings.pointer_speed,
            ),
            Self::TapToClick => set(&SWITCH, index, &mut settings.touchpad.tap),
            Self::NaturalScroll => set(&SWITCH, index, &mut settings.touchpad.natural_scroll),
            Self::TrackpadSpeed => set(
                &speed_ladder(settings.touchpad.speed),
                index,
                &mut settings.touchpad.speed,
            ),
            Self::RepeatDelay => set(
                &millis_ladder(&REPEAT_DELAY_LADDER_MS, settings.repeat_delay),
                index,
                &mut settings.repeat_delay,
            ),
            Self::RepeatRate => set(
                &rate_ladder(settings.repeat_rate),
                index,
                &mut settings.repeat_rate,
            ),
            Self::ScreensaverAfter => set(
                &idle_ladder(settings.screensaver_after),
                index,
                &mut settings.screensaver_after,
            ),
            Self::DisplayOff => set(
                &display_off_ladder(settings.display_off_after),
                index,
                &mut settings.display_off_after,
            ),
            Self::LockAfter => set(
                &idle_ladder(settings.lock_after),
                index,
                &mut settings.lock_after,
            ),
            Self::Region => civil::choose_region(index, settings, offered.civil),
            // Chosen in a window of its own, never by index.
            Self::TimeZone => false,
        }
    }

    /// The row this setting draws, showing what the desktop currently holds.
    ///
    /// The region's row also shows how the region it holds writes a date and
    /// a time.
    fn row(self, settings: &DesktopSettings, offered: Offered<'_>) -> FieldRow {
        let control = match self.offer(settings, offered) {
            Offer::List(choices, current) => {
                let mut combo = ComboBox::new(choices);
                combo.set_selected(current);
                FieldControl::Combo(combo)
            }
            Offer::Scale { stops, at, ends } => {
                let mut slider = Slider::new(0).with_stops(stops).with_ends(ends.0, ends.1);
                slider.set_value(slider.stop_value(at).unwrap_or(0));
                FieldControl::Slider(slider)
            }
            Offer::Chooser => FieldControl::Button(Button::new(
                ButtonContent::Label(String::from("Change\u{2026}")),
                ControlRole::Neutral,
            )),
        };
        FieldRow::new(self.label(), control).with_description(self.described(
            settings,
            offered.civil,
            offered.machine_zone,
        ))
    }

    /// The sentence beneath the row's label for `settings`: the region's row
    /// also says how the region it holds writes a date and a time, and the
    /// zone's which zone its clocks read.
    fn described(
        self,
        settings: &DesktopSettings,
        civil: Option<&CivilChoices>,
        machine_zone: Option<ZoneName>,
    ) -> String {
        if self == Self::TimeZone {
            let held = civil::zone_held(settings, civil, machine_zone.as_ref());
            return alloc::format!("{held}. {}", self.description());
        }
        if self != Self::Region {
            return String::from(self.description());
        }
        let machine = machine_zone.as_ref().map(ZoneName::as_str);
        let (clock, _) =
            tairix_wallpaper::civil_clock(civil.map(|civil| civil.zones), settings, machine);
        alloc::format!("{} {}", self.description(), civil::written_example(&clock))
    }
}

/// What a setting offers: a list of choices by label, the stops of a slider
/// whose two ends say what its direction means, or a choice among too many to
/// list in a row, made in a window of its own.
///
/// A setting measured in a unit a reader does not think in — how many
/// milliseconds apart a double-click's presses may be — is set on a slider
/// from *Slow* to *Fast* instead, and its unit stays the document's alone.
enum Offer {
    /// The labels, and the index of the one held.
    List(Vec<String>, usize),
    /// How many stops the slider has, which one is held, and the words at
    /// its start and end.
    Scale {
        stops: u16,
        at: u16,
        ends: (&'static str, &'static str),
    },
    /// Chosen in a window the row's command opens; the row states what is
    /// held.
    Chooser,
}

impl Offer {
    /// How many choices, or stops, the row itself offers.
    fn len(&self) -> usize {
        match self {
            Self::List(choices, _) => choices.len(),
            Self::Scale { stops, .. } => usize::from(*stops),
            Self::Chooser => 0,
        }
    }

    /// `ladder` as a slider's stops, in the order it runs from `ends.0` to
    /// `ends.1`, with `current` at its own stop.
    fn scale<T: PartialEq>(ladder: &[T], current: &T, ends: (&'static str, &'static str)) -> Self {
        let at = ladder.iter().position(|step| step == current).unwrap_or(0);
        Self::Scale {
            stops: u16::try_from(ladder.len()).unwrap_or(u16::MAX),
            at: u16::try_from(at).unwrap_or(0),
            ends,
        }
    }
}

/// `values`' labels, and the index of `current` among them.
pub(crate) fn pick<T: Copy + PartialEq>(
    values: &[T],
    current: T,
    label: fn(T) -> &'static str,
) -> (Vec<String>, usize) {
    let labels = values
        .iter()
        .map(|value| label(*value).to_string())
        .collect();
    (
        labels,
        values.iter().position(|v| *v == current).unwrap_or(0),
    )
}

/// Set `field` to `values[index]`, answering whether the index named one.
pub(crate) fn set<T: Copy>(values: &[T], index: usize, field: &mut T) -> bool {
    match values.get(index) {
        Some(value) => {
            *field = *value;
            true
        }
        None => false,
    }
}

/// Set `field` to the value of the labelled choice `ladder[index]`,
/// answering whether the index named one.
fn take<T>(ladder: Vec<(String, T)>, index: usize, field: &mut T) -> bool {
    match ladder.into_iter().nth(index) {
        Some((_, value)) => {
            *field = value;
            true
        }
        None => false,
    }
}

/// `steps` as a chooser offers them to a setting currently at `current`:
/// `current` put in its place when it is not one of them, so opening a pane
/// never changes a value the reader only came to look at.
pub(crate) fn with_current<T: Copy + PartialEq, K: Ord>(
    mut steps: Vec<T>,
    current: T,
    key: impl FnMut(&T) -> K,
) -> Vec<T> {
    if !steps.contains(&current) {
        steps.push(current);
        steps.sort_by_key(key);
    }
    steps
}

/// `ladder`'s labels, and the index of `current` among them.
pub(crate) fn labelled<T: Copy + PartialEq>(
    ladder: &[T],
    current: T,
    label: fn(T) -> String,
) -> (Vec<String>, usize) {
    (
        ladder.iter().map(|value| label(*value)).collect(),
        ladder.iter().position(|v| *v == current).unwrap_or(0),
    )
}

/// The scale ladder as it stands for a desktop currently at `current`.
fn scale_ladder(current: Scale) -> Vec<Scale> {
    with_current(
        SCALE_LADDER
            .iter()
            .filter_map(|percent| Scale::from_percent(*percent))
            .collect(),
        current,
        |scale| scale.percent(),
    )
}

/// The spans a millisecond ladder offers a setting currently at `current`,
/// longest first: the slow end of a slider that runs toward quicker.
fn millis_ladder(steps: &[u32], current: Duration64) -> Vec<Duration64> {
    with_current(
        steps
            .iter()
            .map(|ms| Duration64::from_millis(*ms))
            .collect(),
        current,
        |span| core::cmp::Reverse(*span),
    )
}

/// The speeds the pointer row offers a desktop currently at `current`.
fn speed_ladder(current: PointerSpeed) -> Vec<PointerSpeed> {
    with_current(
        SPEED_LADDER
            .iter()
            .filter_map(|percent| PointerSpeed::from_percent(*percent))
            .collect(),
        current,
        |speed| speed.percent(),
    )
}

/// The repeat rates the keyboard row offers a desktop currently at
/// `current`: off first, then slowest to fastest.
fn rate_ladder(current: RepeatRate) -> Vec<RepeatRate> {
    let steps = core::iter::once(RepeatRate::Off)
        .chain(
            REPEAT_RATE_LADDER
                .iter()
                .map(|rate| RepeatRate::PerSecond(*rate)),
        )
        .collect();
    with_current(steps, current, |rate| match rate {
        RepeatRate::Off => 0,
        RepeatRate::PerSecond(rate) => *rate,
    })
}

/// The idle waits a pane offers a desktop currently at `current`: never
/// first, then the waits in order.
fn idle_ladder(current: IdleAfter) -> Vec<IdleAfter> {
    let steps = core::iter::once(IdleAfter::Never)
        .chain(
            IDLE_LADDER_MINUTES
                .iter()
                .map(|minutes| IdleAfter::Minutes(*minutes)),
        )
        .collect();
    with_current(steps, current, |after| match after {
        IdleAfter::Never => 0,
        IdleAfter::Minutes(minutes) => *minutes,
    })
}

fn idle_label(after: IdleAfter) -> String {
    match after {
        IdleAfter::Never => String::from("Never"),
        IdleAfter::Minutes(minutes) => wait_label(minutes),
    }
}

/// The display-off waits a pane offers a desktop currently at `current`:
/// never first, then at once, then the waits in order.
fn display_off_ladder(current: DisplayOffAfter) -> Vec<DisplayOffAfter> {
    let steps = core::iter::once(DisplayOffAfter::Never)
        .chain(
            DISPLAY_OFF_LADDER_MINUTES
                .iter()
                .map(|minutes| DisplayOffAfter::Minutes(*minutes)),
        )
        .collect();
    with_current(steps, current, |after| match after {
        DisplayOffAfter::Never => None,
        DisplayOffAfter::Minutes(minutes) => Some(*minutes),
    })
}

fn display_off_label(after: DisplayOffAfter) -> String {
    match after {
        DisplayOffAfter::Never => String::from("Never"),
        DisplayOffAfter::Minutes(0) => String::from("With the screensaver"),
        DisplayOffAfter::Minutes(minutes) => wait_label(minutes),
    }
}

/// A wait of `minutes` as a reader says it: in minutes below an hour, in
/// hours, and in both when neither alone is exact.
pub(crate) fn wait_label(minutes: u16) -> String {
    let unit = |count: u16, one: &str, many: &str| {
        if count == 1 {
            alloc::format!("1 {one}")
        } else {
            alloc::format!("{count} {many}")
        }
    };
    let (hours, rest) = (minutes / 60, minutes % 60);
    match (hours, rest) {
        (0, _) => unit(rest, "minute", "minutes"),
        (_, 0) => unit(hours, "hour", "hours"),
        _ => alloc::format!(
            "{} {}",
            unit(hours, "hour", "hours"),
            unit(rest, "minute", "minutes")
        ),
    }
}

const fn primary_button_label(button: PrimaryButton) -> &'static str {
    match button {
        PrimaryButton::Left => "Left",
        PrimaryButton::Right => "Right",
    }
}

/// The resolutions an output of `output` pixels offers, its own first, with
/// `current` held at the end when the output does not offer it, so the row
/// states what the store says rather than a size it never chose.
fn resolution_ladder(current: Resolution, output: Option<(u32, u32)>) -> Vec<Resolution> {
    let current = as_offered(current, output);
    let mut ladder: Vec<Resolution> = match output {
        Some(output) => tairix_geometry::desktop_modes(output)
            .map(|size| Resolution::of(size, output))
            .collect(),
        None => alloc::vec![Resolution::Native],
    };
    if !ladder.contains(&current) {
        ladder.push(current);
    }
    ladder
}

/// `current` as `output`'s choices spell it: a stored size that is the
/// output's own is its native entry, not a second one.
fn as_offered(current: Resolution, output: Option<(u32, u32)>) -> Resolution {
    match (current, output) {
        (Resolution::Size { width, height }, Some(output)) => {
            Resolution::of((width, height), output)
        }
        _ => current,
    }
}

/// The resolution choices and which one is in effect.
fn resolution_choices(current: Resolution, output: Option<(u32, u32)>) -> (Vec<String>, usize) {
    let ladder = resolution_ladder(current, output);
    let current = as_offered(current, output);
    let at = ladder
        .iter()
        .position(|choice| *choice == current)
        .unwrap_or(0);
    let labels = ladder
        .iter()
        .map(|choice| match (choice, output) {
            (Resolution::Native, Some((width, height))) => {
                alloc::format!("{width} \u{d7} {height} (the screen's own)")
            }
            (Resolution::Native, None) => String::from("The screen's own"),
            (Resolution::Size { width, height }, _) => alloc::format!("{width} \u{d7} {height}"),
        })
        .collect();
    (labels, at)
}

/// The scale choices and which one is in effect.
fn scale_choices(current: Scale) -> (Vec<String>, usize) {
    let ladder = scale_ladder(current);
    let at = ladder
        .iter()
        .position(|scale| *scale == current)
        .unwrap_or(0);
    let labels = ladder
        .iter()
        .map(|scale| alloc::format!("{}%", scale.percent()))
        .collect();
    (labels, at)
}

/// The display label of an appearance. Distinct from the document spelling
/// on purpose: one is what a reader reads, the other what the store holds.
const fn appearance_label(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::Dark => "Dark",
        Appearance::Light => "Light",
    }
}

/// The display label of a contrast policy.
const fn contrast_label(contrast: Contrast) -> &'static str {
    match contrast {
        Contrast::Normal => "Normal",
        Contrast::High => "High",
        Contrast::Monochrome => "Monochrome",
    }
}

/// The display label of a density.
const fn density_label(density: Density) -> &'static str {
    match density {
        Density::Compact => "Compact",
        Density::Normal => "Normal",
        Density::Comfortable => "Comfortable",
    }
}

/// The display label of a motion policy.
const fn motion_label(motion: Motion) -> &'static str {
    match motion {
        Motion::Full => "Full",
        Motion::Reduced => "Reduced",
    }
}

/// The display label of a wallpaper fit.
///
/// The document spells a fit as its own bare keyword; a person reading a
/// row is owed a phrase that says what will happen to their picture, so the
/// two vocabularies are deliberately separate.
const fn fit_label(fit: WallpaperFit) -> &'static str {
    match fit {
        WallpaperFit::Fill => "Fill screen",
        WallpaperFit::Fit => "Fit to screen",
        WallpaperFit::Stretch => "Stretch",
        WallpaperFit::Centre => "Centre",
        WallpaperFit::Tile => "Tile",
    }
}

/// The display label of an icon flow: the corner the first icon takes.
const fn icon_flow_label(flow: IconFlow) -> &'static str {
    match flow {
        IconFlow::Leading => "Top left",
        IconFlow::Trailing => "Top right",
    }
}

/// The display label of an icon sort order.
const fn icon_sort_label(sort: IconSort) -> &'static str {
    match sort {
        IconSort::Name => "Name",
        IconSort::Kind => "Kind",
        IconSort::Size => "Size",
        IconSort::Date => "Date",
    }
}

/// The backdrops offered to a desktop currently showing `current`:
/// [`BACKDROP_PALETTE`], plus `current` under its bare `rrggbb` spelling
/// when the palette does not carry it.
fn backdrop_ladder(current: Backdrop) -> Vec<(String, Backdrop)> {
    let mut ladder: Vec<(String, Backdrop)> = BACKDROP_PALETTE
        .iter()
        .map(|(label, backdrop)| (String::from(*label), *backdrop))
        .collect();
    if let Backdrop::Colour(rgb) = current {
        if !ladder.iter().any(|(_, offered)| *offered == current) {
            ladder.push((rgb.hex().to_string(), current));
        }
    }
    ladder
}

/// The cursor sets the row offers by name, and which `current` is.
fn cursor_set_choices(current: CursorSetId, offered: &[CursorSetId]) -> (Vec<String>, usize) {
    let ladder = cursor_set_ladder(current, offered);
    let at = ladder.iter().position(|set| *set == current).unwrap_or(0);
    (
        ladder.iter().map(|set| set.name().to_string()).collect(),
        at,
    )
}

/// The cursor sets offered to a desktop currently drawing `current`: the
/// built-in set first, then whatever the desktop listed, plus `current`
/// itself when it is none of them.
///
/// The stale entry is what keeps opening the pane from quietly changing the
/// pointer: a stored set an update has since removed is still what the
/// document says, so it is offered under its own name rather than silently
/// re-read as the built-in one the desktop is drawing in its place.
fn cursor_set_ladder(current: CursorSetId, offered: &[CursorSetId]) -> Vec<CursorSetId> {
    let mut ladder: Vec<CursorSetId> = core::iter::once(CursorSetId::builtin())
        .chain(offered.iter().copied())
        .collect();
    if !ladder.contains(&current) {
        ladder.push(current);
    }
    ladder
}

/// The families the Font row offers: the theme's own first, as *Default*,
/// then every family the store lists, and a stored family the store no longer
/// lists as a choice of its own, so opening the pane changes nothing.
fn family_ladder(current: TextFamily, text: Option<&TextChoices>) -> Vec<(String, TextFamily)> {
    let families = text.map_or(&[][..], |text| text.families.as_slice());
    let default = match text.and_then(|text| {
        families
            .iter()
            .find(|entry| entry.key == text.theme.ui_family())
    }) {
        Some(entry) => alloc::format!("Default ({})", entry.label()),
        None => String::from("Default"),
    };
    let mut ladder: Vec<(String, TextFamily)> = core::iter::once((default, TextFamily::Theme))
        .chain(
            families
                .iter()
                .map(|entry| (entry.label().to_string(), TextFamily::Named(entry.key))),
        )
        .collect();
    if let TextFamily::Named(key) = current {
        if !ladder.iter().any(|(_, family)| *family == current) {
            ladder.push((key.as_str().to_string(), current));
        }
    }
    ladder
}

/// The sizes the Text size row offers: the theme's own first, as *Default*
/// with its size in points, then [`TEXT_POINTS_LADDER`], and a stored size
/// off the ladder as a choice of its own.
fn size_ladder(current: TextSize, text: Option<&TextChoices>) -> Vec<(String, TextSize)> {
    let own = text.and_then(|text| {
        text.families
            .iter()
            .find(|entry| entry.key == text.theme.ui_family())
            .map(|entry| points_of(text.theme.base_size_px(), entry.line_box()))
    });
    let default = match own {
        Some(points) => alloc::format!("Default ({points} pt)"),
        None => String::from("Default"),
    };
    let mut ladder: Vec<(String, TextSize)> = core::iter::once((default, TextSize::Theme))
        .chain(
            TEXT_POINTS_LADDER
                .iter()
                .map(|&points| (alloc::format!("{points} pt"), TextSize::Points(points))),
        )
        .collect();
    if let TextSize::Points(points) = current {
        if !ladder.iter().any(|(_, size)| *size == current) {
            ladder.push((alloc::format!("{points} pt"), current));
        }
    }
    ladder
}

/// The labels a Text row offers and the index of the value `settings` holds,
/// which its ladder always carries.
fn text_choices(
    setting: Setting,
    settings: &DesktopSettings,
    text: Option<&TextChoices>,
) -> (Vec<String>, usize) {
    fn held<T: PartialEq>(ladder: Vec<(String, T)>, current: &T) -> (Vec<String>, usize) {
        let at = ladder
            .iter()
            .position(|(_, value)| value == current)
            .unwrap_or(0);
        (ladder.into_iter().map(|(label, _)| label).collect(), at)
    }
    match setting {
        Setting::TextSize => held(size_ladder(settings.text_size, text), &settings.text_size),
        _ => held(
            family_ladder(settings.text_family, text),
            &settings.text_family,
        ),
    }
}

/// The display label of a pointer size.
const fn cursor_size_label(size: CursorSize) -> &'static str {
    match size {
        CursorSize::Normal => "Normal",
        CursorSize::Large => "Large",
        CursorSize::Larger => "Larger",
        CursorSize::Largest => "Largest",
    }
}

/// The display label of a trail length.
const fn trail_label(trail: PointerTrail) -> &'static str {
    match trail {
        PointerTrail::Off => "Off",
        PointerTrail::Short => "Short",
        PointerTrail::Medium => "Medium",
        PointerTrail::Long => "Long",
    }
}

/// A switch's two positions, in the order its row lists them.
pub(crate) const SWITCH: [bool; 2] = [true, false];

pub(crate) const fn switch_label(on: bool) -> &'static str {
    if on {
        "On"
    } else {
        "Off"
    }
}

/// The backdrop choices and which one is in effect.
fn backdrop_choices(current: Backdrop) -> (Vec<String>, usize) {
    let ladder = backdrop_ladder(current);
    let at = ladder
        .iter()
        .position(|(_, backdrop)| *backdrop == current)
        .unwrap_or(0);
    (ladder.into_iter().map(|(label, _)| label).collect(), at)
}

/// Which store a row writes, and which settable of it.
///
/// A row is exactly one of these and never two: the three documents have
/// different owners, different write paths, and different apply postures,
/// so a settable that could be either would be a settable with no owner.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Owner {
    /// The desktop's own settings document, which the session owns.
    Desktop(Setting),
    /// The machine's boot-time configuration store, which `configure`
    /// owns.
    Machine(MachineSetting),
    /// One interface's entry in the network store, which `configure` owns
    /// too but which this application may not read for itself.
    Interface(IfaceSetting),
    /// One field of one account, which the user-administration tools own
    /// and which this application may read no more of than its own record.
    Account(AccountSetting),
    /// The level one notification source may reach the desktop at, in the
    /// desktop's own document.
    Source(BundleId),
    /// A command the row offers, which writes no store at all.
    Action(Action),
    /// A settable of the desktop's own document chosen by its picture.
    Pictures(Chooser),
    /// One control of one sound device, which the audio service owns.
    Sound(SoundRow),
    /// One of the user's sound choices, which their desktop session owns.
    Effects(EffectsRow),
    /// One row of the chosen screensaver's own group, in the desktop's own
    /// document.
    Saver(SaverRow),
    /// One of the file manager's settings, which the desktop session keeps
    /// beside its own and adopts a change to through an apply of its own.
    Files(FilesSetting),
    /// One row of the sharing services, which the service manager owns.
    Service(ServiceRow),
    /// One row of the File Sharing pane: the shares document's, which
    /// `configure` writes, or an account's sign-in, which `usermod` changes.
    Share(ShareRow),
    /// One row of the Wi-Fi pane, whose radios and remembered networks the
    /// wireless service owns.
    Wifi(WifiRow),
}

/// A settable a composition **declares** in a static table, as opposed to
/// one discovered from a document at runtime.
///
/// Only these two can be named ahead of time: which interfaces and which
/// accounts exist is what an authenticated run answers, so those rows are
/// built by their own discovery path and reach the owner table already
/// placed. Keeping the declared kinds in their own type is what lets a
/// declared row be built from its settable alone, with no arm standing for
/// a row that is never built this way.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Declared {
    /// The desktop's own settings document.
    Desktop(Setting),
    /// The machine's boot-time configuration store.
    Machine(MachineSetting),
    /// The file manager's settings, in the desktop's document.
    Files(FilesSetting),
    /// A command about the pane's settings, rather than a setting.
    Action(Action),
}

/// A command a pane offers beside its settings.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    /// Lock the screen now, through the desktop's own lock.
    LockNow,
    /// Show the screensaver the pane is set to now, through the desktop's
    /// own.
    PreviewScreensaver,
    /// Read the network shares again after a walk of the mount table failed.
    ReadShares,
}

impl Action {
    /// The row's leading label, which is also its search term.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::LockNow => "Lock now",
            Self::PreviewScreensaver => "Preview",
            Self::ReadShares => crate::sharing::SHARES_LABEL,
        }
    }

    fn row(self, documents: &Documents<'_>) -> FieldRow {
        let (button, description, refusal) = match self {
            Self::ReadShares => {
                return crate::sharing::retry_row(documents.shares.shares.is_some())
            }
            Self::LockNow => (
                "Lock Now",
                "Covers the screen until this account's password is typed.",
                documents.lock_refusal.map(|refusal| {
                    alloc::format!("The desktop would not lock the screen: {refusal}.")
                }),
            ),
            Self::PreviewScreensaver => (
                "Preview",
                "Shows this screensaver now, set as it is here. A key, a click or moving the \
                 mouse ends it.",
                documents.preview_refusal.map(|refusal| {
                    alloc::format!("The desktop would not show the screensaver: {refusal}.")
                }),
            ),
        };
        let row = FieldRow::new(
            self.label(),
            FieldControl::Button(Button::new(
                ButtonContent::Label(String::from(button)),
                ControlRole::Neutral,
            )),
        );
        match refusal {
            None => row.with_description(description),
            Some(refusal) => {
                let row = row.with_description(refusal);
                let state = row.state();
                row.with_state(ControlState {
                    validation: ValidationState::of(false),
                    ..state
                })
            }
        }
    }
}

/// What a machine row adds where a move of the store discarded the change
/// the reader had staged on it.
pub(crate) const DISCARDED_NOTE: &str =
    "Changed elsewhere while you were changing it, so your change was discarded.";

/// `setting`'s row as `config` and `offers` build it, noting a staged change
/// a move of the store `discarded`.
fn machine_row(
    setting: MachineSetting,
    config: Option<&SystemConfig>,
    offers: Offers<'_>,
    discarded: &[MachineSetting],
) -> FieldRow {
    let row = setting.row(config, offers);
    if !discarded.contains(&setting) {
        return row;
    }
    let noted = match row.description() {
        Some(stated) => alloc::format!("{stated} {DISCARDED_NOTE}"),
        None => String::from(DISCARDED_NOTE),
    };
    row.with_description(noted)
}

impl Declared {
    /// The row's leading label, which is also its search term.
    const fn label(self) -> &'static str {
        match self {
            Self::Desktop(setting) => setting.label(),
            Self::Machine(setting) => setting.label(),
            Self::Files(setting) => setting.label(),
            Self::Action(action) => action.label(),
        }
    }

    /// The row this settable draws from what its own store currently
    /// holds.
    fn row(self, documents: &Documents<'_>) -> FieldRow {
        match self {
            Self::Desktop(setting) => setting.row(
                documents.settings,
                Offered {
                    cursor_sets: documents.cursor_sets,
                    text: documents.text,
                    output: documents.output,
                    civil: documents.civil,
                    machine_zone: documents.machine_zone.copied(),
                },
            ),
            Self::Machine(setting) => machine_row(
                setting,
                documents.config,
                Offers {
                    cooling: documents.cooling,
                    civil: documents.civil,
                },
                documents.discarded,
            ),
            Self::Files(setting) => setting.row(documents.files),
            Self::Action(action) => action.row(documents),
        }
    }

    /// Which store this settable writes.
    const fn owner(self) -> Owner {
        match self {
            Self::Desktop(setting) => Owner::Desktop(setting),
            Self::Machine(setting) => Owner::Machine(setting),
            Self::Files(setting) => Owner::Files(setting),
            Self::Action(action) => Owner::Action(action),
        }
    }
}

/// One captioned group of a composed pane: its caption, the settings it
/// holds in order, and the picture chooser beneath them where it has one.
struct GroupSpec {
    caption: &'static str,
    settings: &'static [Declared],
    pictures: Option<Chooser>,
    /// A sentence of consequence beneath the group, where one is owed.
    footnote: Option<&'static str>,
}

/// The Login & startup pane's one group.
const LOGIN_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "STARTUP",
    settings: &[Declared::Machine(MachineSetting::LoginType)],
    pictures: None,
    footnote: None,
}];

/// The Caching pane's groups: the master switch, then the classes it is a
/// ceiling over.
const CACHING_GROUPS: [GroupSpec; 2] = [
    GroupSpec {
        caption: "CACHING",
        settings: &[Declared::Machine(MachineSetting::CacheAll)],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "WHAT IS CACHED",
        settings: &[
            Declared::Machine(MachineSetting::CacheFilesystem),
            Declared::Machine(MachineSetting::CacheBlock),
            Declared::Machine(MachineSetting::CacheTransform),
            Declared::Machine(MachineSetting::CacheSemantic),
        ],
        pictures: None,
        footnote: None,
    },
];

/// The TCP/IP pane's groups: which address families the machine speaks,
/// then the behaviour every connection over them shares.
const TCP_IP_GROUPS: [GroupSpec; 2] = [
    GroupSpec {
        caption: "ADDRESS FAMILIES",
        settings: &[
            Declared::Machine(MachineSetting::NetIpv4Enabled),
            Declared::Machine(MachineSetting::NetIpv6Enabled),
            Declared::Machine(MachineSetting::NetIpv6Privacy),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "CONNECTIONS",
        settings: &[
            Declared::Machine(MachineSetting::NetTcpSynCookies),
            Declared::Machine(MachineSetting::NetTcpKeepalive),
            Declared::Machine(MachineSetting::NetTcpEcn),
        ],
        pictures: None,
        footnote: None,
    },
];

/// Where the Raspberry Pi pane's STATUS plate sits: above the fan's policy.
const COOLING_STATUS_GROUP: usize = 0;

/// The Raspberry Pi pane's declared group: the CPU fan's policy, staged
/// and applied through the settings writer as every machine setting is. Its
/// STATUS plate is discovered from the cooling service's reading.
const RASPBERRY_PI_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "CPU FAN",
    settings: &[
        Declared::Machine(MachineSetting::FanMode),
        Declared::Machine(MachineSetting::FanLine),
        Declared::Machine(MachineSetting::FanSignal),
        Declared::Machine(MachineSetting::FanStart),
        Declared::Machine(MachineSetting::FanHysteresis),
    ],
    pictures: None,
    footnote: Some(
        "Wire the fan through a transistor or a MOSFET: a header line cannot power a fan on its own.",
    ),
}];

/// Where the Network Shares pane's NETWORK SHARES plate sits: above the
/// security its connections are held to.
const SHARES_GROUP: usize = 0;

/// The Network Shares pane's declared group: the floor every connection to a
/// share is held to, staged and applied through the settings writer as every
/// machine setting is. Its NETWORK SHARES plate is discovered from the mount
/// table.
const SHARING_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "CONNECTING TO SERVERS",
    settings: &[Declared::Machine(MachineSetting::SmbFloor)],
    pictures: None,
    footnote: Some(
        "Every connection to a share is encrypted and signs in to an account: guest access is \
         never used, and a server that cannot do both is never reached, whatever version is \
         chosen.",
    ),
}];

/// The Wi-Fi pane's declared group: the machine's Wi-Fi policy, staged and
/// applied through the settings writer as every machine setting is. Its other
/// plates are discovered from the wireless service.
const WIFI_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "THIS COMPUTER",
    settings: &[
        Declared::Machine(MachineSetting::WirelessControl),
        Declared::Machine(MachineSetting::WirelessCountry),
        Declared::Machine(MachineSetting::WirelessPrivateAddress),
    ],
    pictures: None,
    footnote: None,
}];

/// The Appearance pane's groups.
const APPEARANCE_GROUPS: [GroupSpec; 3] = [
    GroupSpec {
        caption: "APPEARANCE",
        settings: &[Declared::Desktop(Setting::Appearance)],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "TEXT",
        settings: &[
            Declared::Desktop(Setting::Font),
            Declared::Desktop(Setting::TextSize),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "INTERFACE",
        settings: &[
            Declared::Desktop(Setting::Contrast),
            Declared::Desktop(Setting::Density),
            Declared::Desktop(Setting::Motion),
            Declared::Desktop(Setting::Scale),
        ],
        pictures: None,
        footnote: None,
    },
];

/// The Displays pane's one group.
const DISPLAY_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "RESOLUTION",
    settings: &[Declared::Desktop(Setting::Resolution)],
    pictures: None,
    footnote: Some(
        "A new resolution is shown at once and asks whether to keep it; it goes back on its own \
         unless you do.",
    ),
}];

/// The Accessibility pane's groups: the same settings, grouped the way a
/// reader looking for them would.
const ACCESSIBILITY_GROUPS: [GroupSpec; 4] = [
    GroupSpec {
        caption: "DISPLAY",
        settings: &[
            Declared::Desktop(Setting::Contrast),
            Declared::Desktop(Setting::Density),
            Declared::Desktop(Setting::Scale),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "MOTION",
        settings: &[Declared::Desktop(Setting::Motion)],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "POINTER",
        settings: &[
            Declared::Desktop(Setting::CursorSet),
            Declared::Desktop(Setting::CursorSize),
            Declared::Desktop(Setting::CursorShadow),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "FINDING THE POINTER",
        settings: &[
            Declared::Desktop(Setting::CursorShake),
            Declared::Desktop(Setting::CursorLocate),
            Declared::Desktop(Setting::CursorTrail),
        ],
        pictures: None,
        footnote: None,
    },
];

/// The Notifications pane's declared group: the desktop-wide switch. The
/// sources beneath it are discovered.
const NOTIFICATION_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "NOTIFICATIONS",
    settings: &[Declared::Desktop(Setting::NotifyEnabled)],
    pictures: None,
    footnote: None,
}];

/// The Mouse pane's one group.
const MOUSE_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "POINTER",
    settings: &[
        Declared::Desktop(Setting::PrimaryButton),
        Declared::Desktop(Setting::PointerSpeed),
        Declared::Desktop(Setting::DoubleClick),
    ],
    pictures: None,
    footnote: None,
}];

/// The Trackpad pane's one group.
const TRACKPAD_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "TOUCHPAD",
    settings: &[
        Declared::Desktop(Setting::TapToClick),
        Declared::Desktop(Setting::NaturalScroll),
        Declared::Desktop(Setting::TrackpadSpeed),
    ],
    pictures: None,
    footnote: Some(
        "Two fingers moving together scroll and two spreading or closing zoom, wherever \
         the program under the pointer zooms. A clickpad pressed with two fingers opens a menu.",
    ),
}];

/// The Keyboard pane's one group, and what the pane cannot offer.
const KEYBOARD_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "KEY REPEAT",
    settings: &[
        Declared::Desktop(Setting::RepeatDelay),
        Declared::Desktop(Setting::RepeatRate),
    ],
    pictures: None,
    footnote: Some(
        "This system has one built-in key layout and no list of the desktop's shortcuts, so \
         there is no layout, key remapping or shortcut to set.",
    ),
}];

/// The Screensaver pane's declared groups: when the screensaver starts and
/// which it is, then when the display behind it is switched off. The chosen
/// screensaver's own group goes between them.
const SCREENSAVER_GROUPS: [GroupSpec; 2] = [
    GroupSpec {
        caption: "SCREENSAVER",
        settings: &[Declared::Desktop(Setting::ScreensaverAfter)],
        pictures: Some(Chooser::Screensaver),
        footnote: None,
    },
    GroupSpec {
        caption: "ENERGY SAVING",
        settings: &[Declared::Desktop(Setting::DisplayOff)],
        pictures: None,
        footnote: None,
    },
];

/// The Lock Screen pane's one group.
const LOCK_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "LOCK SCREEN",
    settings: &[
        Declared::Desktop(Setting::LockAfter),
        Declared::Action(Action::LockNow),
    ],
    pictures: None,
    footnote: Some(
        "Unlocking always asks for this account's password. That is not a setting: a lock \
         that could be opened without one would protect nothing.",
    ),
}];

/// The Language & Region pane's one group.
const LANGUAGE_GROUPS: [GroupSpec; 1] = [GroupSpec {
    caption: "REGION AND TIME ZONE",
    settings: &[
        Declared::Desktop(Setting::Region),
        Declared::Desktop(Setting::TimeZone),
    ],
    pictures: None,
    footnote: Some(
        "Every clock and date on this desktop follows these. Default follows this system: the \
         login screen tells the time by it.",
    ),
}];

/// The Wallpaper pane's groups: how the picture is placed and how the icons
/// standing on it are arranged, then the picture itself.
const WALLPAPER_GROUPS: [GroupSpec; 2] = [
    GroupSpec {
        caption: "DESKTOP",
        settings: &[
            Declared::Desktop(Setting::Fit),
            Declared::Desktop(Setting::Backdrop),
            Declared::Desktop(Setting::Icons),
            Declared::Desktop(Setting::Sort),
            Declared::Desktop(Setting::AlignToGrid),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "DESKTOP PICTURE",
        settings: &[],
        pictures: Some(Chooser::Wallpaper),
        footnote: None,
    },
];

/// The Files pane's groups: what a new window opens with, how every window
/// shows and orders its items, how names and pictures are drawn, which drives
/// the desktop shows, the Trash, and what becomes of an image once it is
/// closed.
const FILES_GROUPS: [GroupSpec; 7] = [
    GroupSpec {
        caption: "NEW WINDOWS",
        settings: &[
            Declared::Files(FilesSetting::Start),
            Declared::Files(FilesSetting::Places),
            Declared::Files(FilesSetting::Toolbar),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "ITEMS",
        settings: &[
            Declared::Files(FilesSetting::View),
            Declared::Files(FilesSetting::SortBy),
            Declared::Files(FilesSetting::Order),
            Declared::Files(FilesSetting::FoldersFirst),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "NAMES",
        settings: &[
            Declared::Files(FilesSetting::HideAppEndings),
            Declared::Files(FilesSetting::HideKnownEndings),
            Declared::Files(FilesSetting::HiddenItems),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "ICONS",
        settings: &[
            Declared::Files(FilesSetting::Thumbnails),
            Declared::Files(FilesSetting::FolderContents),
        ],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "SHOW ON THE DESKTOP",
        settings: &[
            Declared::Files(FilesSetting::Desktop(DriveClass::System)),
            Declared::Files(FilesSetting::Desktop(DriveClass::Fixed)),
            Declared::Files(FilesSetting::Desktop(DriveClass::Removable)),
            Declared::Files(FilesSetting::Desktop(DriveClass::Network)),
            Declared::Files(FilesSetting::Desktop(DriveClass::Images)),
        ],
        pictures: None,
        footnote: Some(
            "A drive is shown while it is attached, and one already on the desktop as a shortcut \
             is shown once.",
        ),
    },
    GroupSpec {
        caption: "TRASH",
        settings: &[Declared::Files(FilesSetting::ConfirmTrash)],
        pictures: None,
        footnote: None,
    },
    GroupSpec {
        caption: "DISK IMAGES AND ARCHIVES",
        settings: &[Declared::Files(FilesSetting::UnmountWhenClosed)],
        pictures: None,
        footnote: None,
    },
];

/// How a composition's changes become durable.
///
/// Declared per composition and never improvised, so a reader learns the
/// rule once rather than per pane.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Posture {
    /// The change is cheap, reversible, and its effect is the feedback: the
    /// row commits on interaction and the desktop adopts it. There is no
    /// Apply button, because there is nothing to batch and a stale Apply is
    /// a trap.
    Immediate,
    /// The change needs re-authentication, so it is edited as a working
    /// copy and applied as one command: the pane shows which rows differ
    /// from what is in effect and offers Apply and Revert.
    Staged,
}

/// The per-interface keys the DNS pane stages: the resolver list alone.
///
/// The rest of an interface's entry is its addressing, which is the
/// Ethernet pane's; a reader who came looking for name servers is offered
/// the one key that decides them.
const DNS_KEYS: [IfaceKey; 1] = [IfaceKey::DnsServers];

/// Which settings a pane composes, in the order its groups list them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Composition {
    /// The Appearance pane.
    Appearance,
    /// The Displays pane.
    Displays,
    /// The Accessibility pane.
    Accessibility,
    /// The Wallpaper pane's settings rows, beneath its picture gallery.
    Wallpaper,
    /// The Login & startup pane.
    LoginStartup,
    /// The Caching pane.
    Caching,
    /// The Networking → TCP/IP pane.
    TcpIp,
    /// The Networking → Ethernet pane: one plate per configured interface,
    /// discovered from the addressing capture.
    Ethernet,
    /// The Networking → DNS pane: the live resolver set the stack answered,
    /// then each interface's own resolver list.
    Dns,
    /// The Users & Groups pane: the caller's own record, one plate per
    /// account once an administrator has answered the listing, and the
    /// group directory.
    Users,
    /// The Notifications pane: the desktop-wide switch, then one row per
    /// source.
    Notifications,
    /// The Mouse pane.
    Mouse,
    /// The Trackpad pane.
    Trackpad,
    /// The Keyboard pane.
    Keyboard,
    /// The Screensaver pane.
    Screensaver,
    /// The Lock Screen pane.
    LockScreen,
    /// The Language & Region pane.
    Language,
    /// The Sound pane: one plate per sink and source, and what is recording,
    /// discovered from the audio service.
    Sound,
    /// The Sound Effects pane: the desktop's switch and theme, then one plate
    /// per event a user's choices reach, read from the desktop session.
    SoundEffects,
    /// The Raspberry Pi pane: what the cooling service reads, then the CPU
    /// fan's policy.
    RaspberryPi,
    /// The Files pane: the file manager's settings.
    Files,
    /// The Network Shares pane: the network shares the reader has connected
    /// and the floor their connections are held to.
    NetworkShares,
    /// The Sharing pane: every sharing service, each with its checkbox.
    SharingServices,
    /// The File Sharing pane: the folders this computer shares, their
    /// access, and each account's SMB sign-in.
    FileSharing,
    /// The Networking → Wi-Fi pane: the radio, its connection, the networks
    /// in range and those remembered, discovered from the wireless service,
    /// then the machine's Wi-Fi policy.
    WiFi,
}

impl Composition {
    /// The groups this composition declares, which is none for one whose
    /// plates are discovered from a document instead.
    const fn groups(self) -> &'static [GroupSpec] {
        match self {
            Self::Appearance => &APPEARANCE_GROUPS,
            Self::Displays => &DISPLAY_GROUPS,
            Self::Accessibility => &ACCESSIBILITY_GROUPS,
            Self::Wallpaper => &WALLPAPER_GROUPS,
            Self::LoginStartup => &LOGIN_GROUPS,
            Self::Caching => &CACHING_GROUPS,
            Self::TcpIp => &TCP_IP_GROUPS,
            Self::Notifications => &NOTIFICATION_GROUPS,
            Self::Mouse => &MOUSE_GROUPS,
            Self::Trackpad => &TRACKPAD_GROUPS,
            Self::Keyboard => &KEYBOARD_GROUPS,
            Self::Screensaver => &SCREENSAVER_GROUPS,
            Self::LockScreen => &LOCK_GROUPS,
            Self::Language => &LANGUAGE_GROUPS,
            Self::RaspberryPi => &RASPBERRY_PI_GROUPS,
            Self::Files => &FILES_GROUPS,
            Self::NetworkShares => &SHARING_GROUPS,
            Self::WiFi => &WIFI_GROUPS,
            Self::Ethernet
            | Self::Dns
            | Self::Users
            | Self::Sound
            | Self::SoundEffects
            | Self::SharingServices
            | Self::FileSharing => &[],
        }
    }

    /// How this composition's changes become durable.
    #[must_use]
    pub const fn posture(self) -> Posture {
        match self {
            Self::Appearance
            | Self::Displays
            | Self::Accessibility
            | Self::Wallpaper
            | Self::Notifications
            | Self::Mouse
            | Self::Trackpad
            | Self::Keyboard
            | Self::Screensaver
            | Self::LockScreen
            | Self::Language
            | Self::Sound
            | Self::SoundEffects
            | Self::Files
            | Self::SharingServices => Posture::Immediate,
            // Writing either of the machine's stores is a re-authenticated
            // run of the tool that owns them, which is not something to ask
            // for per pointer sample.
            Self::LoginStartup
            | Self::Caching
            | Self::TcpIp
            | Self::Ethernet
            | Self::Dns
            | Self::Users
            | Self::RaspberryPi
            | Self::NetworkShares
            | Self::FileSharing
            | Self::WiFi => Posture::Staged,
        }
    }

    /// Whether this composition's rows read the desktop's own settings
    /// document.
    ///
    /// What decides whether a desktop answer rebuilds them. A pane that
    /// reads none of it must not be re-derived when the session answers an
    /// apply: the rebuild would cost the whole surface for a change none
    /// of its rows names, and would discard what a reader has typed into
    /// one.
    #[must_use]
    pub(crate) const fn reads_desktop(self) -> bool {
        matches!(
            self,
            Self::Appearance
                | Self::Displays
                | Self::Accessibility
                | Self::Wallpaper
                | Self::Notifications
                | Self::Mouse
                | Self::Trackpad
                | Self::Keyboard
                | Self::Screensaver
                | Self::LockScreen
                | Self::Language
        )
    }

    /// Whether this composition's rows read the file manager's settings, and
    /// so are rebuilt when the session answers an apply of them.
    #[must_use]
    pub(crate) const fn reads_files(self) -> bool {
        matches!(self, Self::Files)
    }

    /// Whether this composition's rows read the shipped picture catalog: the
    /// wallpaper chooser offers it, and the slides feed's row narrows a
    /// screensaver's pictures to one of its categories.
    #[must_use]
    pub(crate) const fn reads_catalog(self) -> bool {
        matches!(self, Self::Wallpaper | Self::Screensaver)
    }

    /// Whether this composition lists the sources the desktop said have
    /// notified.
    #[must_use]
    pub(crate) const fn reads_notify_sources(self) -> bool {
        matches!(self, Self::Notifications)
    }

    /// Whether this composition's rows read the machine's boot-time store.
    #[must_use]
    pub(crate) const fn reads_machine(self) -> bool {
        matches!(
            self,
            Self::LoginStartup
                | Self::Caching
                | Self::TcpIp
                | Self::RaspberryPi
                | Self::NetworkShares
                | Self::WiFi
        )
    }

    /// Whether this composition's rows offer the zone store's regions: the
    /// Language & Region pane's, and the Wi-Fi country's.
    #[must_use]
    pub(crate) const fn reads_regions(self) -> bool {
        matches!(self, Self::Language | Self::WiFi)
    }

    /// Whether this composition lists the network shares the mount table
    /// shows the reader.
    #[must_use]
    pub(crate) const fn reads_shares(self) -> bool {
        matches!(self, Self::NetworkShares)
    }

    /// Whether this composition states what the cooling service reads.
    #[must_use]
    pub(crate) const fn reads_cooling(self) -> bool {
        matches!(self, Self::RaspberryPi)
    }

    /// Whether this composition's plates are discovered from the addressing
    /// capture, and so exist only once an account has answered one.
    #[must_use]
    pub(crate) const fn reads_addressing(self) -> bool {
        matches!(self, Self::Ethernet | Self::Dns)
    }

    /// Whether this composition states the live resolver set the stack
    /// answered.
    #[must_use]
    pub(crate) const fn reads_resolvers(self) -> bool {
        matches!(self, Self::Dns)
    }

    /// Whether this composition's account plates are discovered from the
    /// administrator-authenticated listing, and so exist only once an
    /// account has answered one.
    #[must_use]
    pub(crate) const fn reads_roster(self) -> bool {
        matches!(self, Self::Users | Self::FileSharing)
    }

    /// The registry keys an apply from this composition renders.
    ///
    /// Only its own, because the session merges an apply over what the
    /// desktop holds: a pane that rendered the whole document would
    /// reimpose whatever the other panes happened to hold when it opened.
    /// A staged composition renders no desktop document at all.
    const fn keys(self) -> &'static [SettingsKey] {
        match self {
            Self::Appearance | Self::Accessibility => &SettingsKey::APPEARANCE,
            Self::Displays => &SettingsKey::DISPLAY,
            Self::Wallpaper => &SettingsKey::PINBOARD,
            Self::Notifications => &SettingsKey::NOTIFICATIONS,
            Self::Mouse => &SettingsKey::POINTER,
            Self::Trackpad => &SettingsKey::TOUCHPAD,
            Self::Keyboard => &SettingsKey::KEYBOARD,
            Self::Screensaver => &SettingsKey::SCREENSAVER,
            Self::LockScreen => &SettingsKey::LOCK,
            Self::Language => &SettingsKey::CIVIL,
            Self::LoginStartup
            | Self::Caching
            | Self::TcpIp
            | Self::Ethernet
            | Self::Dns
            | Self::Users
            | Self::Sound
            | Self::SoundEffects
            | Self::RaspberryPi
            | Self::Files
            | Self::NetworkShares
            | Self::SharingServices
            | Self::FileSharing
            | Self::WiFi => &[],
        }
    }

    /// The file manager's keys an apply from this composition renders: only
    /// its own, as [`keys`](Self::keys) are for the desktop's.
    const fn files_keys(self) -> &'static [FilerKey] {
        match self {
            Self::Files => &FilerKey::ALL,
            _ => &[],
        }
    }

    /// Every setting label this composition shows, which is its whole
    /// contribution to the search index.
    ///
    /// A composition whose plates are discovered contributes the subject a
    /// reader searches for rather than one term per interface: which
    /// interfaces exist is what an authenticated run answers, and the index
    /// is built before anyone has asked.
    #[must_use]
    pub fn labels(self) -> Vec<&'static str> {
        match self {
            Self::Ethernet => network::ADDRESSING_FACTS.to_vec(),
            Self::Dns => network::RESOLVER_FACTS.to_vec(),
            Self::Users => accounts::ACCOUNT_FACTS.to_vec(),
            Self::Sound => sound::SOUND_FACTS.to_vec(),
            Self::SoundEffects => effects::EFFECTS_FACTS.to_vec(),
            Self::Notifications => self
                .declared_labels()
                .chain(notices::SOURCE_FACTS.iter().copied())
                .collect(),
            Self::NetworkShares => self
                .declared_labels()
                .chain(crate::sharing::SHARING_FACTS.iter().copied())
                .collect(),
            Self::SharingServices => services::SERVICES_FACTS.to_vec(),
            Self::FileSharing => fileshare::FILE_SHARING_FACTS.to_vec(),
            Self::WiFi => wifi::WIFI_FACTS
                .iter()
                .copied()
                .chain(self.declared_labels())
                .collect(),
            // A saver's own rows are discovered, so the subject they are
            // searched by stands for them, with the feeds' rows and the
            // preview the chosen saver's group carries.
            Self::Screensaver => {
                let mut labels: Vec<&'static str> = self.declared_labels().collect();
                let options = saver::SAVER_FACTS.into_iter().chain([
                    saver::SLIDES_LABEL,
                    saver::TASKS_LABEL,
                    Action::PreviewScreensaver.label(),
                ]);
                let before = labels.len().saturating_sub(1);
                labels.splice(before..before, options);
                labels
            }
            _ => self.declared_labels().collect(),
        }
    }

    /// The labels of every settable the declared groups show, pictures and
    /// all, in the order they are drawn.
    fn declared_labels(self) -> impl Iterator<Item = &'static str> {
        self.groups().iter().flat_map(|group| {
            group
                .settings
                .iter()
                .map(|declared| declared.label())
                .chain(group.pictures.map(Chooser::label))
        })
    }

    /// The groups, the settable each of their rows carries, and the picture
    /// choosers among them, built from what each store currently holds and
    /// the choice spaces the desktop answered.
    fn build(self, documents: &Documents<'_>) -> Built {
        match self {
            Self::Ethernet => Built::plain(interfaces(documents, IfaceKey::ALL)),
            Self::Dns => {
                let (mut groups, mut owners) = interfaces(documents, &DNS_KEYS);
                groups.insert(0, network::resolver_group(documents.resolvers));
                owners.insert(0, Vec::new());
                Built::plain((groups, owners))
            }
            Self::Users => Built::plain(users(documents)),
            Self::Sound => {
                let (groups, rows) = sound::groups(documents.sound);
                Built::plain((
                    groups,
                    rows.into_iter()
                        .map(|rows| rows.into_iter().map(Owner::Sound).collect())
                        .collect(),
                ))
            }
            Self::SoundEffects => {
                let (groups, rows) = effects::groups(documents.effects);
                Built::plain((
                    groups,
                    rows.into_iter()
                        .map(|rows| rows.into_iter().map(Owner::Effects).collect())
                        .collect(),
                ))
            }
            Self::Notifications => {
                let mut built = self.declared(documents);
                let (group, sources) = notices::source_group(
                    &documents.settings.notifications,
                    documents.notify_sources,
                    documents.sources_full,
                );
                built.groups.push(group);
                built
                    .owners
                    .push(sources.into_iter().map(Owner::Source).collect());
                built
            }
            Self::Screensaver => {
                let mut built = self.declared(documents);
                let settings = documents.settings;
                let chosen = crate::saver::chosen(documents.savers, &settings.screensaver);
                let mut rows = Vec::new();
                let mut owners = Vec::new();
                for row in chosen.map(SaverRow::of).unwrap_or_default() {
                    let Some(drawn) =
                        chosen.and_then(|saver| row.row(saver, settings, documents.catalog))
                    else {
                        continue;
                    };
                    rows.push(drawn);
                    owners.push(Owner::Saver(row));
                }
                let preview = Declared::Action(Action::PreviewScreensaver);
                rows.push(preview.row(documents));
                owners.push(preview.owner());
                let mut group = FieldGroup::new(saver::options_caption(chosen), rows);
                if let Some(missing) =
                    saver::missing_statement(&settings.screensaver, documents.savers)
                {
                    group = group.with_footnote(missing);
                }
                // The savers that cannot be chosen are said beneath the
                // chooser that leaves them out.
                if let (Some(unavailable), Some(chooser)) = (
                    saver::unavailable_statement(documents.savers),
                    built.groups.first_mut(),
                ) {
                    chooser.set_footnote(Some(unavailable));
                }
                let at = built.groups.len().saturating_sub(1);
                built.groups.insert(at, group);
                built.owners.insert(at, owners);
                // The groups after it moved down one.
                for chooser in &mut built.pictured {
                    if chooser.group >= at {
                        chooser.group += 1;
                    }
                }
                built
            }
            Self::RaspberryPi => self.with_plate(
                documents,
                COOLING_STATUS_GROUP,
                crate::pi::status_group(documents.cooling),
            ),
            Self::NetworkShares => self.network_shares(documents),
            Self::SharingServices => {
                let (group, rows) = services::group(documents.services);
                Built::plain((
                    alloc::vec![group],
                    alloc::vec![rows.into_iter().map(Owner::Service).collect()],
                ))
            }
            Self::FileSharing => file_sharing(documents),
            Self::WiFi => self.wifi(documents),
            _ => self.declared(documents),
        }
    }

    /// The Wi-Fi pane: the plates discovered from the wireless service, then
    /// the declared policy.
    fn wifi(self, documents: &Documents<'_>) -> Built {
        let (groups, rows) = wifi::groups(
            documents.wifi.map(|reading| &**reading),
            documents.wifi_view,
        );
        let mut built = self.declared(documents);
        for (at, (group, rows)) in groups.into_iter().zip(rows).enumerate() {
            built.groups.insert(at, group);
            built
                .owners
                .insert(at, rows.into_iter().map(Owner::Wifi).collect());
        }
        built
    }

    /// The Network Shares pane: its declared floor beneath the shares the
    /// mount table lists, a retry leading them where the walk failed.
    fn network_shares(self, documents: &Documents<'_>) -> Built {
        let refused = documents.shares.refused;
        let retry = refused.then(|| Action::ReadShares.row(documents));
        let shares = crate::sharing::shares_group(documents.shares, retry);
        let mut built = self.with_plate(documents, SHARES_GROUP, shares);
        // The retry row leads the plate, so it is the plate's one owner.
        if let Some(owners) = built.owners.get_mut(SHARES_GROUP).filter(|_| refused) {
            owners.push(Owner::Action(Action::ReadShares));
        }
        built
    }

    /// The declared groups with the discovered `plate`, which owns no row,
    /// inserted at `at`.
    fn with_plate(self, documents: &Documents<'_>, at: usize, plate: FieldGroup) -> Built {
        let mut built = self.declared(documents);
        built.groups.insert(at, plate);
        built.owners.insert(at, Vec::new());
        for chooser in &mut built.pictured {
            if chooser.group >= at {
                chooser.group += 1;
            }
        }
        built
    }

    /// The groups a composition that declares its own draws.
    fn declared(self, documents: &Documents<'_>) -> Built {
        let mut built = Built {
            groups: Vec::with_capacity(self.groups().len()),
            owners: Vec::with_capacity(self.groups().len()),
            pictured: Vec::new(),
        };
        for spec in self.groups() {
            let mut group = FieldGroup::new(
                spec.caption,
                spec.settings
                    .iter()
                    .map(|declared| declared.row(documents))
                    .collect(),
            );
            let mut owners: Vec<Owner> = spec
                .settings
                .iter()
                .map(|declared| declared.owner())
                .collect();
            if let Some(chooser) = spec.pictures {
                let (choice, pictures) =
                    chooser.offer(documents.settings, (documents.catalog, documents.savers));
                group = group.with_pictures(choice);
                // A group names its chooser as the row after its last.
                owners.push(Owner::Pictures(chooser));
                built.pictured.push(Pictured {
                    chooser,
                    group: built.groups.len(),
                    pictures,
                });
            }
            built.groups.push(match spec.footnote {
                Some(footnote) => group.with_footnote(footnote),
                None => group,
            });
            built.owners.push(owners);
        }
        built
    }
}

/// What a composition builds: its groups, the settable each of their rows
/// carries, and the picture choosers among them.
struct Built {
    groups: Vec<FieldGroup>,
    owners: Vec<Vec<Owner>>,
    pictured: Vec<Pictured>,
}

impl Built {
    /// Groups discovered from a document, which carry no chooser.
    fn plain((groups, owners): (Vec<FieldGroup>, Vec<Vec<Owner>>)) -> Self {
        Self {
            groups,
            owners,
            pictured: Vec::new(),
        }
    }
}

/// The Users pane's plates: the caller's own record, the accounts the
/// listing answered (or why there are none), and the group directory.
///
/// The own-account and group plates carry no owner, because neither is
/// settable here: a principal reads its own record without holding
/// anything, and a group is created and deleted by its own tools.
/// The File Sharing pane's plates and each row's owner.
fn file_sharing(documents: &Documents<'_>) -> Built {
    let (groups, rows) = fileshare::groups(fileshare::View {
        held: *documents.sharing,
        accounts: documents.accounts,
    });
    Built::plain((
        groups,
        rows.into_iter()
            .map(|rows| rows.into_iter().map(Owner::Share).collect())
            .collect(),
    ))
}

fn users(documents: &Documents<'_>) -> (Vec<FieldGroup>, Vec<Vec<Owner>>) {
    let facts = documents.accounts;
    let (plates, settings) = accounts::roster_groups(facts, documents.staged_accounts);
    let mut groups = Vec::with_capacity(plates.len().saturating_add(2));
    let mut owners = Vec::with_capacity(plates.len().saturating_add(2));
    groups.push(accounts::own_group(&facts.own, facts.groups_slice()));
    owners.push(Vec::new());
    groups.extend(plates);
    owners.extend(
        settings
            .into_iter()
            .map(|rows| rows.into_iter().map(Owner::Account).collect()),
    );
    groups.push(accounts::groups_group(facts.groups_slice()));
    owners.push(Vec::new());
    (groups, owners)
}

/// The per-interface plates `documents` implies, with each row's owner.
fn interfaces(documents: &Documents<'_>, keys: &[IfaceKey]) -> (Vec<FieldGroup>, Vec<Vec<Owner>>) {
    let (groups, settings) =
        network::interface_groups(documents.addressing, documents.staged, keys);
    (
        groups,
        settings
            .into_iter()
            .map(|rows| rows.into_iter().map(Owner::Interface).collect())
            .collect(),
    )
}

/// The stores a form's rows are built from.
///
/// The two the machine owns are [`Option`]s because they are *read*, and a
/// reading that has not landed is not the same fact as a store of defaults:
/// a row with no reading says so rather than showing a value the reader
/// could not have set.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Documents<'a> {
    /// The desktop's own settings document, which the caller always holds
    /// (an unpublished one means the documented defaults).
    pub(crate) settings: &'a DesktopSettings,
    /// The file manager's settings, read from the same document, or `None`
    /// while they have not been.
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
    /// The delegated zone store's regions and places, once it has arrived;
    /// kept for the life of the process.
    pub(crate) civil: Option<&'static CivilChoices>,
    /// The machine's own zone, as the desktop states it.
    pub(crate) machine_zone: Option<&'a ZoneName>,
    /// The machine's boot-time configuration, or `None` while it has not
    /// been read.
    pub(crate) config: Option<&'a SystemConfig>,
    /// What the addressing capture answered: the plates a networking
    /// composition is discovered from, or what it says instead.
    pub(crate) addressing: &'a Addressing,
    /// What the reader has changed on the network store's rows since the
    /// capture, which is what each of them now says.
    pub(crate) staged: &'a [(IfaceSetting, String)],
    /// The live resolver set the stack answered with, or `None` while the
    /// reading has not landed.
    pub(crate) resolvers: Option<&'a [NetServerAddr]>,
    /// The sound devices and captures the audio service answered with, or
    /// `None` while the reading has not landed.
    pub(crate) sound: Option<&'a SoundReading>,
    /// What the wireless service answered, or `None` while nothing has.
    pub(crate) wifi: Option<&'a Rc<WifiReading>>,
    /// What the reader is doing on the Wi-Fi pane.
    pub(crate) wifi_view: &'a WifiView,
    /// What the cooling service has answered.
    pub(crate) cooling: &'a Cooling,
    /// What is known of the network shares the mount table shows the reader.
    pub(crate) shares: &'a SharesKnown,
    /// What is known of the services other computers reach.
    pub(crate) services: &'a ServicesKnown,
    /// The shares document, the reader's changes to it and to one account's
    /// sign-in, and the machine's name.
    pub(crate) sharing: &'a fileshare::Held<'a>,
    /// The machine settings whose staged change a move of the store
    /// discarded, each noted on its row until it is staged again.
    pub(crate) discarded: &'a [MachineSetting],
    /// The user's sound choices the desktop session answered with, or `None`
    /// while the reading has not landed.
    pub(crate) effects: Option<&'a EffectsReading>,
    /// The account readings: the caller's own record, the two ungated
    /// directories, and whatever an authenticated listing answered.
    pub(crate) accounts: &'a AccountFacts,
    /// What the reader has changed on the account rows since the listing,
    /// which is what each of them now says.
    pub(crate) staged_accounts: &'a [(AccountSetting, String)],
    /// The sources the desktop said have notified, or `None` while it has
    /// not said.
    pub(crate) notify_sources: Option<&'a [BundleId]>,
    /// Whether the last source change was refused for want of room.
    pub(crate) sources_full: bool,
    /// Why the desktop last refused to lock the screen, if it did.
    pub(crate) lock_refusal: Option<Errno>,
    /// Why the desktop last refused to show the screensaver, if it did.
    pub(crate) preview_refusal: Option<Errno>,
}

/// Whether `owner`'s row holds a secret, and so is carried across a
/// rebuild rather than re-derived.
const fn secret_owner(owner: Owner) -> bool {
    match owner {
        Owner::Account(setting) => setting.field.is_secret(),
        Owner::Desktop(_)
        | Owner::Machine(_)
        | Owner::Interface(_)
        | Owner::Source(_)
        | Owner::Action(_)
        | Owner::Pictures(_)
        | Owner::Sound(_)
        | Owner::Effects(_)
        | Owner::Saver(_)
        | Owner::Files(_)
        | Owner::Service(_) => false,
        Owner::Share(row) => row.is_secret(),
        Owner::Wifi(row) => matches!(row, WifiRow::Passphrase(_)),
    }
}

/// What routing one event to a [`Form`] concluded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FormOutcome {
    /// Nothing on screen changed.
    Idle,
    /// The form changed and must be re-presented, but asks for nothing
    /// durable — a hover, a cursor move, a list opening.
    Changed,
    /// The reader chose a value: the document that choice implies, ready to
    /// post to the desktop session.
    ///
    /// Only the keys this surface edits are rendered, because the session
    /// merges an apply over what the desktop holds: a pane that posted the
    /// whole document would reimpose whatever the other panes happened to
    /// hold when it opened.
    Apply(String),
    /// The reader chose one of the file manager's values: the document of
    /// its keys that choice implies, for the session to adopt as the desktop
    /// apply's is.
    ApplyFiles(String),
    /// The reader changed a staged row. Nothing durable happened and
    /// nothing was asked for; the pane's own action band has to re-render,
    /// because what it offers depends on whether anything now differs.
    Staged,
    /// The reader asked for the screen to be locked now.
    LockScreen,
    /// The reader asked to choose the time zone from every place the zone
    /// store lists.
    ChooseZone,
    /// The reader asked for the network shares to be read again.
    ReadShares,
    /// The reader asked for a sharing service to be turned on or off for
    /// good.
    Service {
        /// The service.
        name: String,
        /// Whether it is to be on.
        on: bool,
    },
    /// The reader asked for the pane of this name.
    OpenPane(&'static str),
    /// The reader asked to choose a folder to share.
    PickFolder,
    /// The reader asked to read every account's sign-in.
    ShowAccounts,
    /// The reader asked to see the screensaver now: the screensaver keys'
    /// document as the pane shows them, which the desktop previews without
    /// keeping.
    PreviewScreensaver(String),
    /// The reader changed a sound device's control: live while a level is
    /// dragged, and `settled` where it rests.
    Sound {
        /// The device.
        device_id: u32,
        /// What to change.
        control: DeviceControl,
        /// Whether the interaction has ended.
        settled: bool,
    },
    /// The reader changed one of their sound choices or asked to choose a
    /// sound's file, or moves a sound's level and asks nothing until it
    /// `settled`.
    Effects {
        /// What to ask the desktop session, if anything yet.
        ask: Option<EffectsAsk>,
        /// Whether the interaction has ended.
        settled: bool,
    },
    /// The reader asked something of the wireless service.
    Wifi(WifiAsk),
}

/// A change a form has staged: the `<key> <value>` an apply writes, and what
/// the store held for the key when it was staged, which the apply expects it
/// still to hold.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Pending {
    /// The setting's name, as its registry spells it.
    pub key: String,
    /// The value it is set to.
    pub value: String,
    /// The value it was staged against.
    pub held: String,
}

/// A composed pane: the groups it draws, and the setting behind each row.
///
/// The form shows the reader's choice as soon as they make it and posts the
/// document that choice implies; it is [`adopt`](Self::adopt) that makes a
/// value durable, driven by what the desktop answers. A refused apply
/// therefore visibly reverts to what the desktop actually holds rather than
/// leaving a value on screen the next login would not restore.
pub struct Form {
    composition: Composition,
    /// The plates, and the keyboard cursor and the pointer across them.
    column: FieldColumn,
    /// The settable each row writes, indexed as `groups`.
    owners: Vec<Vec<Owner>>,
    /// The pill each plate was built with, which a count of its staged
    /// changes stands in front of while there are any.
    found_badges: Vec<Option<StatusPill>>,
    settings: DesktopSettings,
    /// The file manager's settings, `None` while none have been read.
    files: Option<FilerPreferences>,
    /// The working copy of the machine's store the staged rows edit, and
    /// `None` while it has not been read.
    config: Option<SystemConfig>,
    /// What the machine's store actually holds, so a changed row is the
    /// difference between the two rather than a flag a revert could leave
    /// set.
    config_in_effect: Option<SystemConfig>,
    /// What the addressing capture answered, which is both the document
    /// every plate was discovered from and what a staged change to the
    /// network store is measured against.
    addressing: Addressing,
    /// What the reader has changed on the network store's rows and what
    /// each now says, with the empty value meaning the document no longer
    /// declares that key.
    ///
    /// The edits rather than an edited document, because a document is only
    /// ever checked whole: an interface cannot be moved from a static
    /// address to DHCP by either half of that change alone, so a working
    /// copy the engine would accept could not hold the reader's change half
    /// made. The whole is checked once, when they apply it.
    staged: Vec<(IfaceSetting, String)>,
    /// The live resolver set the stack answered with, kept so a rebuild
    /// restates it rather than dropping back to unmeasured.
    resolvers: Option<Vec<NetServerAddr>>,
    sound: Option<SoundReading>,
    /// The shell's reading, shared: a change the reader makes on it before
    /// the service answers is the form's own copy.
    wifi: Option<Rc<WifiReading>>,
    /// What the reader is doing on the Wi-Fi pane.
    wifi_view: WifiView,
    /// The join the reader asked for, held for the caller to take once: it
    /// carries the passphrase, so it is never part of an outcome.
    wifi_join: Option<JoinAsk>,
    /// What the cooling service has answered.
    cooling: Cooling,
    /// What is known of the network shares the mount table showed the
    /// reader, kept so a rebuild restates it.
    shares: SharesKnown,
    /// What is known of the sharing services, kept so a rebuild restates it.
    services: ServicesKnown,
    /// What is known of the shares document.
    shares_doc: SharesDoc,
    /// The reader's changes to it, each checked whole with the rest.
    staged_shares: Vec<ShareEdit>,
    /// The reader's change to one account's sign-in.
    staged_sign_in: Option<(usize, bool)>,
    /// The machine's name, once read.
    machine_name: Option<String>,
    /// The machine settings whose staged change a move of the store
    /// discarded, said on their rows rather than dropped in silence.
    discarded: Vec<MachineSetting>,
    effects: Option<EffectsReading>,
    /// The account readings the plates are discovered from and a staged
    /// change is measured against.
    accounts: AccountFacts,
    /// What the reader has changed on the account rows and what each now
    /// says.
    ///
    /// Never a password: a secret's only home is the masked entry's own
    /// bounded, self-erasing buffer, and a copy here would be a plaintext
    /// in a string that grows as it is typed.
    staged_accounts: Vec<(AccountSetting, String)>,
    /// The cursor sets the desktop answered with, kept so a rebuild offers
    /// the same choice space rather than collapsing to the built-in one.
    cursor_sets: Vec<CursorSetId>,
    /// The shipped pictures the desktop answered with, kept for the same
    /// reason.
    catalog: Vec<CatalogItem>,
    /// The screensavers the desktop answered with, kept for the same reason.
    savers: Vec<SaverEntry>,
    /// The font store's families and the theme's own text, kept for the same
    /// reason.
    text: Option<TextChoices>,
    /// The output the desktop is drawn on, kept for the same reason.
    output: Option<(u32, u32)>,
    /// The delegated zone store's choices, kept for the same reason.
    civil: Option<&'static CivilChoices>,
    /// The machine's own zone, kept for the same reason.
    machine_zone: Option<ZoneName>,
    /// What renders each picture the choosers show, and which the desktop
    /// would not.
    pictures: Pictures,
    /// The sources the desktop said have notified, or `None` while it has
    /// not said.
    notify_sources: Option<Vec<BundleId>>,
    /// Whether the last source change was refused for want of room.
    sources_full: bool,
    /// Why the desktop last refused to lock the screen, if it did.
    lock_refusal: Option<Errno>,
    /// Why the desktop last refused to show the screensaver, if it did.
    preview_refusal: Option<Errno>,
    /// A chooser's picture a choice elsewhere repainted, as its group and
    /// position, for the damage of the round that made it.
    retiled: Option<(usize, usize)>,
    /// The row whose control changed something its pane shows at once,
    /// before the reading that confirms it lands, for the round that made it
    /// to restate.
    restating: Option<Owner>,
    /// Whether the groups have been rebuilt since the owner last measured
    /// them, so a choice that reshaped the pane is laid out again.
    reshaped: bool,
}

impl Form {
    /// The form `composition` draws for the stores in `documents`.
    #[must_use]
    pub(crate) fn new(composition: Composition, documents: &Documents<'_>) -> Self {
        let mut form = Self {
            composition,
            column: FieldColumn::default(),
            found_badges: Vec::new(),
            owners: Vec::new(),
            settings: documents.settings.clone(),
            files: documents.files.copied(),
            config: documents.config.cloned(),
            config_in_effect: documents.config.cloned(),
            addressing: documents.addressing.clone(),
            staged: documents.staged.to_vec(),
            resolvers: documents.resolvers.map(<[_]>::to_vec),
            sound: documents.sound.cloned(),
            wifi: documents.wifi.cloned(),
            wifi_view: documents.wifi_view.clone(),
            wifi_join: None,
            cooling: documents.cooling.clone(),
            shares: documents.shares.clone(),
            services: documents.services.clone(),
            shares_doc: documents.sharing.doc.clone(),
            staged_shares: documents.sharing.edits.to_vec(),
            staged_sign_in: documents.sharing.sign_in,
            machine_name: documents.sharing.machine.map(String::from),
            discarded: documents.discarded.to_vec(),
            effects: documents.effects.cloned(),
            accounts: documents.accounts.clone(),
            staged_accounts: documents.staged_accounts.to_vec(),
            cursor_sets: documents.cursor_sets.to_vec(),
            catalog: documents.catalog.to_vec(),
            savers: documents.savers.to_vec(),
            text: documents.text.cloned(),
            output: documents.output,
            civil: documents.civil,
            machine_zone: documents.machine_zone.copied(),
            pictures: Pictures::default(),
            notify_sources: documents.notify_sources.map(<[_]>::to_vec),
            sources_full: documents.sources_full,
            lock_refusal: documents.lock_refusal,
            preview_refusal: documents.preview_refusal,
            retiled: None,
            restating: None,
            reshaped: false,
        };
        form.rebuild();
        form
    }

    /// Adopt the desktop settings the session now holds.
    ///
    /// A pane that reads the document is rebuilt from it, so an apply the
    /// session refused reverts rather than standing. A pane that reads
    /// none of it is *not*: re-deriving every row for a change no row of
    /// it names would cost the whole surface and discard what a reader has
    /// typed into one — a change must never reach state it does not name.
    pub fn adopt(&mut self, settings: &DesktopSettings) {
        self.settings = settings.clone();
        if self.composition.reads_desktop() {
            self.rebuild();
        }
    }

    /// Adopt the file manager's settings the session now holds, or `None`
    /// where they could not be read, rebuilding only a pane that reads them.
    pub fn adopt_files(&mut self, files: Option<&FilerPreferences>) {
        self.files = files.copied();
        if self.composition.reads_files() {
            self.rebuild();
        }
    }

    /// The file manager's settings this form holds, `None` while none have
    /// been read.
    #[must_use]
    pub const fn files(&self) -> Option<&FilerPreferences> {
        self.files.as_ref()
    }

    /// Adopt what the machine's store now holds, answering whether the pane
    /// was built again.
    ///
    /// A change the reader staged is carried onto it where the store's own
    /// value for that setting did not move under it. Where it did, the
    /// reading is the truth and the change goes: it was made to a value that
    /// has since moved, by an apply of the reader's own among others. One
    /// moved to anything but what was staged is said on its row, so the
    /// change is not lost unseen. A move the pane shows nothing of — another
    /// pane's setting — builds and draws nothing again.
    pub fn adopt_config(&mut self, config: Option<&SystemConfig>) -> bool {
        if config == self.config_in_effect.as_ref() {
            return false;
        }
        let shown = self.machine_shown();
        let staged: Vec<(MachineSetting, String)> = self
            .owners
            .iter()
            .flatten()
            .filter_map(|owner| match owner {
                Owner::Machine(setting) => Some((*setting, self.machine_change(*setting)?.0)),
                _ => None,
            })
            .collect();
        let before = self.config_in_effect.take();
        self.config = config.cloned();
        self.config_in_effect = config.cloned();
        if let (Some(working), Some(before)) = (self.config.as_mut(), before) {
            for (setting, value) in staged {
                let theirs = setting.value(working);
                if theirs == setting.value(&before) {
                    // Rendered from this very key, so a value it takes.
                    let _ = working.set(setting.key(), &value);
                } else if theirs != value && !self.discarded.contains(&setting) {
                    self.discarded.push(setting);
                }
            }
        }
        if self.machine_shown() == shown {
            return false;
        }
        self.rebuild();
        true
    }

    /// What the pane shows of the machine's store: each machine row as the
    /// working copy builds it, how many of each plate's rows differ from what
    /// is in effect, and which staged changes a move discarded.
    fn machine_shown(&self) -> (Vec<FieldRow>, Vec<usize>, Vec<MachineSetting>) {
        let rows = self
            .owners
            .iter()
            .flatten()
            .filter_map(|owner| match owner {
                Owner::Machine(setting) => Some(machine_row(
                    *setting,
                    self.config.as_ref(),
                    self.machine_offers(),
                    &self.discarded,
                )),
                _ => None,
            })
            .collect();
        let changes = (0..self.owners.len())
            .map(|group| self.changed_in(group))
            .collect();
        (rows, changes, self.discarded.clone())
    }

    /// Adopt the addressing an authenticated run answered.
    ///
    /// The staged edits go with it for the same reason the machine store's
    /// working copy does: a change staged against a document that has
    /// since been re-read is a change to a value that has moved.
    pub(crate) fn adopt_addressing(&mut self, addressing: &Addressing) {
        self.addressing = addressing.clone();
        self.staged.clear();
        self.rebuild();
    }

    /// Adopt the live resolver set the stack answered with.
    pub(crate) fn adopt_resolvers(&mut self, resolvers: Option<&[NetServerAddr]>) {
        self.resolvers = resolvers.map(<[_]>::to_vec);
        self.rebuild();
    }

    /// Adopt what the audio service answered.
    pub(crate) fn adopt_sound(&mut self, reading: Option<&SoundReading>) {
        self.sound = reading.cloned();
        self.rebuild();
    }

    /// Adopt what the wireless service answered, reporting into `damage` the
    /// rows it moved: none for the reading already held, each row in place
    /// while every row still stands, and a rebuild where one came or went.
    ///
    /// In place matters: the service announces a signal's every move, and a
    /// rebuild would cost the whole pane and move a caret being typed with.
    pub(crate) fn adopt_wifi(
        &mut self,
        reading: Option<&Rc<WifiReading>>,
        place: ColumnPlace<'_>,
        damage: &mut Region,
    ) {
        let parts = match (self.wifi.as_deref(), reading.map(|fresh| &**fresh)) {
            (Some(held), Some(fresh)) => held.moved(fresh),
            (None, None) => Moved::default(),
            _ => Moved::EVERYTHING,
        };
        self.wifi = reading.cloned();
        if !parts.any() || self.composition != Composition::WiFi {
            return;
        }
        let plates = wifi::plates(self.wifi.as_deref(), &self.wifi_view);
        let standing = self.owners.len() == plates.len() + WIFI_GROUPS.len()
            && self.owners.iter().zip(&plates).all(|(held, (_, fresh))| {
                held.len() == fresh.len()
                    && held
                        .iter()
                        .zip(fresh)
                        .all(|(held, fresh)| *held == Owner::Wifi(*fresh))
            });
        if !standing {
            self.rebuild();
            return;
        }
        // Only the rows drawn from a part that moved are derived again.
        let before = self.layouts(place);
        let mut moved = Vec::new();
        for (at, (_, owners)) in plates.iter().enumerate() {
            let Some(group) = self.column.groups_mut().get_mut(at) else {
                continue;
            };
            for (index, (held, owner)) in group.rows_mut().iter_mut().zip(owners).enumerate() {
                if !parts.touches(*owner) {
                    continue;
                }
                let fresh = wifi::row(*owner, self.wifi.as_deref(), &self.wifi_view);
                match fresh.map(|fresh| adopt_row(held, &fresh)) {
                    Some(Adopted::Same) => {}
                    Some(Adopted::Moved) => moved.push((at, index)),
                    Some(Adopted::Reshaped) | None => {
                        self.rebuild();
                        return;
                    }
                }
            }
        }
        self.report_moved(&before, &moved, place, damage);
    }

    /// The radio the Wi-Fi pane reads the networks of, `None` before the
    /// reader chose one and the service named any.
    pub(crate) fn wifi_radio(&self) -> Option<IfName> {
        self.wifi
            .as_deref()
            .and_then(|reading| reading.shown(&self.wifi_view))
            .map(|status| status.iface)
    }

    /// The join the reader asked for, taken once.
    pub(crate) fn take_wifi_join(&mut self) -> Option<JoinAsk> {
        self.wifi_join.take()
    }

    /// Adopt what the cooling service answered, reporting into `damage` the
    /// rows it moved: none for the reading already held, the STATUS rows in
    /// place while the header's lines stand, and a rebuild otherwise.
    pub(crate) fn adopt_cooling(
        &mut self,
        reading: &Cooling,
        place: ColumnPlace<'_>,
        damage: &mut Region,
    ) {
        if self.cooling == *reading {
            return;
        }
        let in_place = self.cooling.moves_only_status(reading);
        self.cooling = reading.clone();
        if !in_place {
            self.rebuild();
            return;
        }
        let fresh = crate::pi::status_rows(&self.cooling);
        self.restate_plate(COOLING_STATUS_GROUP, &fresh, place, damage);
    }

    /// Adopt `fresh` as plate `group`'s rows in place, reporting into
    /// `damage` the rows that moved, or rebuild the pane where one changed
    /// shape.
    fn restate_plate(
        &mut self,
        group: usize,
        fresh: &[FieldRow],
        place: ColumnPlace<'_>,
        damage: &mut Region,
    ) {
        let before = self.layouts(place);
        let mut moved = Vec::new();
        let mut reshaped = false;
        if let Some(plate) = self.column.groups_mut().get_mut(group) {
            for (index, (held, fresh)) in plate.rows_mut().iter_mut().zip(fresh).enumerate() {
                match adopt_row(held, fresh) {
                    Adopted::Same => {}
                    Adopted::Moved => moved.push((group, index)),
                    Adopted::Reshaped => reshaped = true,
                }
            }
        }
        if reshaped {
            self.rebuild();
            return;
        }
        self.report_moved(&before, &moved, place, damage);
    }

    /// Adopt the network shares the mount table now shows, reporting into
    /// `damage` the rows it moved: none for the shares already held, the rows
    /// of those whose standing alone moved, and otherwise the pane rebuilt
    /// from them, a staged floor and every other row's state carried across.
    pub(crate) fn adopt_shares(
        &mut self,
        known: &SharesKnown,
        place: ColumnPlace<'_>,
        damage: &mut Region,
    ) {
        if self.shares == *known {
            return;
        }
        let restated = self.shares.refused == known.refused
            && match (self.shares.shares.as_deref(), known.shares.as_deref()) {
                (Some(held), Some(fresh)) => {
                    held.len() == fresh.len()
                        && held
                            .iter()
                            .zip(fresh)
                            .all(|(held, fresh)| held.same_share(fresh))
                        && crate::sharing::shares_badge(Some(held))
                            == crate::sharing::shares_badge(Some(fresh))
                }
                _ => false,
            };
        self.shares = known.clone();
        if !restated {
            self.rebuild();
            return;
        }
        let retry = self.shares.refused.then(|| crate::sharing::retry_row(true));
        let fresh = crate::sharing::share_rows(self.shares.shares.as_deref(), retry);
        self.restate_plate(SHARES_GROUP, &fresh, place, damage);
    }

    /// Adopt what is known of the sharing services, rebuilding a pane that
    /// lists them where it moved, or unchanged when `forced`: a box the
    /// reader ticked for a change that did not happen shows the service's
    /// standing again.
    pub(crate) fn adopt_services(&mut self, known: &ServicesKnown, forced: bool) {
        if self.services == *known && !forced {
            return;
        }
        self.services = known.clone();
        if self.composition == Composition::SharingServices {
            self.rebuild();
        }
    }

    /// Adopt what the desktop session answered of the user's sound choices.
    pub(crate) fn adopt_effects(&mut self, reading: Option<&EffectsReading>) {
        self.effects = reading.cloned();
        self.rebuild();
    }

    /// Adopt what the desktop answered when asked to lock the screen.
    pub(crate) fn adopt_lock_refusal(&mut self, refusal: Option<Errno>) {
        if self.lock_refusal != refusal {
            self.lock_refusal = refusal;
            self.rebuild();
        }
    }

    /// Whether one of its rows offers `action`.
    pub(crate) fn offers(&self, action: Action) -> bool {
        self.owners
            .iter()
            .flatten()
            .any(|owner| *owner == Owner::Action(action))
    }

    /// Adopt what the desktop answered when asked to show the screensaver.
    pub(crate) fn adopt_preview_refusal(&mut self, refusal: Option<Errno>) {
        if self.preview_refusal != refusal {
            self.preview_refusal = refusal;
            self.rebuild();
        }
    }

    /// Adopt the sources the desktop said have notified.
    pub(crate) fn adopt_notify_sources(&mut self, sources: Option<&[BundleId]>) {
        self.notify_sources = sources.map(<[_]>::to_vec);
        if self.composition.reads_notify_sources() {
            self.rebuild();
        }
    }

    /// Adopt the ungated account readings: the caller's own record and the
    /// two directories.
    ///
    /// The listing the plates were discovered from is left exactly as it
    /// is, and so are the staged edits over it: these are the *public*
    /// readings, and one landing must not throw away a change the reader
    /// has made to a privileged one they had to authenticate for.
    pub(crate) fn adopt_accounts(&mut self, facts: &AccountFacts) {
        self.accounts.adopt_public(facts.clone());
        self.rebuild();
    }

    /// Adopt the listing an administrator-authenticated run answered.
    ///
    /// The staged edits go with it for the same reason the network store's
    /// working copy does: a change staged against a listing that has since
    /// been re-read is a change to a value that has moved.
    pub(crate) fn adopt_roster(&mut self, roster: accounts::Roster) {
        self.accounts.roster = roster;
        self.staged_accounts.clear();
        self.drop_secrets();
        self.rebuild();
    }

    /// The listing a returning reader would be shown, which an apply moves
    /// on.
    pub(crate) const fn roster(&self) -> &accounts::Roster {
        &self.accounts.roster
    }

    /// Put the working copies back to what the stores hold.
    pub fn revert(&mut self) {
        self.config.clone_from(&self.config_in_effect);
        self.discarded.clear();
        self.staged.clear();
        self.staged_accounts.clear();
        self.staged_shares.clear();
        self.staged_sign_in = None;
        self.drop_secrets();
        self.rebuild();
    }

    /// Erase every masked entry, so reverting a pane leaves no password
    /// behind in the control that held it.
    ///
    /// The entry zeroes its own buffer when it is emptied, so clearing the
    /// text *is* the erasure; dropping the control on the following
    /// rebuild erases it again, which costs one pass and is never wrong.
    fn drop_secrets(&mut self) {
        for group in self.column.groups_mut().iter_mut() {
            for row in group.rows_mut() {
                if let FieldControl::Secret(entry) = row.control_mut() {
                    entry.clear();
                }
            }
        }
    }

    /// The document the staged edits make of the capture.
    ///
    /// `None` where there is no capture to stage against; otherwise the
    /// engine's own verdict on the whole document, which is the only level
    /// at which it can be given — a change that moves an interface off a
    /// static address is inconsistent until both of its halves are in.
    pub(crate) fn proposal(&self) -> Option<Result<NetworkConfig, ConfigError>> {
        let captured = self.addressing.document()?;
        let mut draft = captured.edit();
        for (setting, value) in &self.staged {
            let Some(alias) = setting.alias(captured) else {
                continue;
            };
            if value.is_empty() {
                draft.unset(alias, setting.key);
            } else if let Err(err) = draft.set(alias, setting.key, value) {
                return Some(Err(err));
            }
        }
        Some(draft.commit())
    }

    /// Take `written` as the document now in effect, after a run that
    /// wrote it.
    ///
    /// Not a reading, and no substitute for one: `configure` applies every
    /// named pair or none and both sides render through the same engine,
    /// so a run that exited cleanly wrote exactly what was staged. What
    /// the pane records is that acknowledgement, for the keys it named —
    /// the only ones it claims to know. Leaving the pane drops the
    /// capture, so a reader who wants the document as it now stands asks
    /// for it again.
    pub(crate) fn adopt_written(&mut self, written: NetworkConfig) {
        self.addressing = Addressing::Listed(written);
        self.staged.clear();
        self.rebuild();
    }

    /// The addressing a returning reader would be shown, which an apply
    /// moves on.
    #[must_use]
    pub(crate) const fn addressing(&self) -> &Addressing {
        &self.addressing
    }

    /// Which settings this form composes.
    #[must_use]
    pub(crate) const fn composition(&self) -> Composition {
        self.composition
    }

    /// Take what a pane rebuilt around this form carries over: the staged
    /// edits, the Wi-Fi view, and every masked entry typed into. The form is
    /// about to be dropped, so nothing is copied.
    pub(crate) fn take_carried(&mut self) -> crate::body::Carried {
        crate::body::Carried {
            interfaces: core::mem::take(&mut self.staged),
            accounts: core::mem::take(&mut self.staged_accounts),
            shares: core::mem::take(&mut self.staged_shares),
            sign_in: self.staged_sign_in,
            wifi_view: core::mem::take(&mut self.wifi_view),
            secrets: self.take_secrets(),
        }
    }

    /// The per-account edits the reader has staged. A password is not among
    /// them, and cannot be: it lives only in the masked entry that holds it.
    #[must_use]
    #[cfg(test)]
    pub(crate) fn staged_accounts(&self) -> &[(AccountSetting, String)] {
        &self.staged_accounts
    }

    /// The store settings this form's working copy differs from what is in
    /// effect on, each with the value it would be set to and the value it was
    /// staged against.
    ///
    /// The whole of what an apply asks for, as the `<key> <value>` pairs
    /// the one elevated run takes, so every change is written together and
    /// the document is rendered once. A key the reader cleared is spelled
    /// as the empty value, which is how that registry says *remove this*.
    #[must_use]
    pub fn pending(&self) -> Vec<Pending> {
        self.owners
            .iter()
            .flatten()
            .filter_map(|owner| self.pending_for(*owner))
            .collect()
    }

    /// What row `owner` would have written, or `None` where it matches
    /// what is in effect.
    ///
    /// Only the two stores `configure` writes as `<key> <value>` pairs
    /// answer one: the desktop's document is posted whole and an account
    /// is changed by a command line of its own, so neither is a pair.
    fn pending_for(&self, owner: Owner) -> Option<Pending> {
        match owner {
            Owner::Desktop(_)
            | Owner::Account(_)
            | Owner::Source(_)
            | Owner::Action(_)
            | Owner::Pictures(_)
            | Owner::Sound(_)
            | Owner::Effects(_)
            | Owner::Saver(_)
            | Owner::Files(_)
            | Owner::Service(_)
            | Owner::Share(_)
            | Owner::Wifi(_) => None,
            Owner::Machine(setting) => self.machine_change(setting).map(|(value, held)| Pending {
                key: String::from(setting.key().name()),
                value,
                held,
            }),
            Owner::Interface(setting) => {
                let captured = self.addressing.document()?;
                let value = self.edited(setting)?;
                let held = setting.held(captured).unwrap_or_default();
                if value == held {
                    return None;
                }
                Some(Pending {
                    key: setting.name(captured)?,
                    value,
                    held,
                })
            }
        }
    }

    /// What the machine rows are offered beside the store.
    fn machine_offers(&self) -> Offers<'_> {
        Offers {
            cooling: &self.cooling,
            civil: self.civil,
        }
    }

    /// What the working copy makes machine `setting` say, and what the store
    /// holds, or `None` where the two agree.
    fn machine_change(&self, setting: MachineSetting) -> Option<(String, String)> {
        let (working, effect) = (self.config.as_ref()?, self.config_in_effect.as_ref()?);
        let (value, held) = (setting.value(working), setting.value(effect));
        (value != held).then_some((value, held))
    }

    /// What the reader has made `setting` say, or `None` where they have
    /// not touched it.
    fn edited(&self, setting: IfaceSetting) -> Option<String> {
        self.staged
            .iter()
            .find(|(held, _)| *held == setting)
            .map(|(_, value)| value.clone())
    }

    /// How many of group `group`'s rows differ from what is in effect.
    fn changed_in(&self, group: usize) -> usize {
        self.owners.get(group).map_or(0, |rows| {
            rows.iter()
                .enumerate()
                .filter(|(row, owner)| self.differs(group, *row, **owner))
                .count()
        })
    }

    /// How many rows across the whole pane differ from what is in effect.
    ///
    /// The one count the band states, so a pane whose changes are not
    /// `<key> <value>` pairs is counted by the same rule as one whose are.
    #[must_use]
    pub fn changes(&self) -> usize {
        (0..self.column.len())
            .map(|group| self.changed_in(group))
            .sum()
    }

    /// Whether the row at `group`/`row` differs from what its store holds.
    ///
    /// A secret is read off the row rather than from a staged copy,
    /// because the row is the only place it is: something typed into it is
    /// a change, and an empty one is the password left alone.
    fn differs(&self, group: usize, row: usize, owner: Owner) -> bool {
        if let Owner::Share(share_row) = owner {
            return self.share_differs(share_row);
        }
        let Owner::Account(setting) = owner else {
            return self.pending_for(owner).is_some();
        };
        let Some(account) = self.accounts.roster.account(setting.account) else {
            return false;
        };
        if setting.field.is_secret() {
            return self
                .secret_at(group, row)
                .is_some_and(|entry| !entry.is_empty());
        }
        let Some(value) = self.staged_value(setting) else {
            return false;
        };
        accounts::differs(setting, value, account, self.accounts.groups_slice())
    }

    /// The masked entry at `group`/`row`.
    ///
    /// Its text is borrowed from it, never copied: a plaintext password in a
    /// second buffer is one no erasure can reach, and this is read on every
    /// keystroke.
    fn secret_at(&self, group: usize, row: usize) -> Option<&SecretField> {
        let FieldControl::Secret(entry) = self
            .column
            .groups()
            .get(group)?
            .rows()
            .get(row)
            .map(FieldRow::control)?
        else {
            return None;
        };
        Some(entry)
    }

    /// What the reader has made `setting` say, or `None` where they have
    /// not touched it.
    fn staged_value(&self, setting: AccountSetting) -> Option<&str> {
        self.staged_accounts
            .iter()
            .find(|(held, _)| *held == setting)
            .map(|(_, value)| value.as_str())
    }

    /// What applying the staged account change takes, or `None` where
    /// nothing is staged.
    ///
    /// A change spanning more than one account, or one account's password
    /// together with its other fields, is **refused**: the seam carries
    /// one program and one argv, and a change split over two runs can
    /// leave half of it durable. `salt` is the randomness a password is
    /// hashed under, drawn by the caller and consumed here.
    pub(crate) fn account_run(
        &self,
        salt: Option<Salt>,
    ) -> Option<Result<AccountApply, Unappliable>> {
        let mut named: Option<usize> = None;
        let mut changes: Vec<(AccountField, String)> = Vec::new();
        // Borrowed from the entry that holds it, so the plaintext is never
        // copied into a buffer no erasure can reach.
        let mut secret: Option<&str> = None;
        for (group, rows) in self.owners.iter().enumerate() {
            for (row, owner) in rows.iter().enumerate() {
                let Owner::Account(setting) = *owner else {
                    continue;
                };
                if !self.differs(group, row, *owner) {
                    continue;
                }
                if named
                    .replace(setting.account)
                    .is_some_and(|held| held != setting.account)
                {
                    return Some(Err(Unappliable::ManyAccounts));
                }
                if setting.field.is_secret() {
                    // A row refusing its password never reaches an apply.
                    let Some(typed) = self.secret_at(group, row).and_then(SecretField::secret)
                    else {
                        return Some(Err(Unappliable::Unspellable));
                    };
                    secret = Some(typed);
                } else {
                    changes.push((setting.field, self.spelled(setting)?));
                }
            }
        }
        let account = self.accounts.roster.account(named?)?;
        Some(accounts::run_of(account, &changes, secret, salt))
    }

    /// The staged value for `setting` as the tool that applies it spells
    /// it.
    ///
    /// The group fields are shown by name and applied by id, so the one
    /// resolution happens here — on the way to the command line, against
    /// the same directory the row was rendered from.
    fn spelled(&self, setting: AccountSetting) -> Option<String> {
        let value = self.staged_value(setting)?;
        Some(
            accounts::spelled_for(setting.field, value, self.accounts.groups_slice())
                .unwrap_or_else(|| String::from(value)),
        )
    }

    /// Take the staged account change as the listing now holding it, after
    /// a run that exited cleanly.
    ///
    /// The listing stays rather than being dropped: re-reading it costs
    /// another password, and the tool applied every field it was given or
    /// refused the run. The masked entries are erased with the rest,
    /// because a password that is now in effect is one this window has no
    /// reason to hold.
    pub(crate) fn adopt_applied(&mut self) {
        self.accounts.adopt_applied(&self.staged_accounts);
        self.staged_accounts.clear();
        self.drop_secrets();
        self.rebuild();
    }

    /// How many rows hold a value their store would refuse.
    ///
    /// What stops an apply: the reader is shown which, and corrects or
    /// reverts it, rather than having part of their change silently
    /// dropped by the tool that writes it.
    #[must_use]
    pub(crate) fn refused(&self) -> usize {
        self.column
            .groups()
            .iter()
            .flat_map(FieldGroup::rows)
            .filter(|row| row.state().validation == ValidationState::Invalid)
            .count()
    }

    /// Take the choice at `index` of `setting` onto the working copy,
    /// answering `None` where it named none, else whether the row's ladder
    /// changed length: a value off its ladder is a choice of its own only
    /// while it is held, so leaving it reshapes the row.
    fn adopt_choice(&mut self, setting: Setting, index: usize) -> Option<bool> {
        let Self {
            settings,
            cursor_sets,
            text,
            output,
            civil,
            machine_zone,
            ..
        } = self;
        let offered = Offered {
            cursor_sets,
            text: text.as_ref(),
            output: *output,
            civil: *civil,
            machine_zone: *machine_zone,
        };
        let before = setting.offer(settings, offered).len();
        setting
            .adopt(index, settings, offered)
            .then(|| setting.offer(settings, offered).len() != before)
    }

    /// Rebuild every row from the stores the form currently holds.
    ///
    /// A masked entry is **moved** across rather than rebuilt: it owns the
    /// only copy of what the reader has typed, so re-deriving the row
    /// would discard a password half entered, and copying the text out to
    /// restore it afterwards would put a plaintext in a second buffer.
    /// Moving the control keeps one buffer and its own erasure intact.
    ///
    /// Rendered pictures are carried across the same way, so a rebuild costs
    /// the desktop no render, and so is the keyboard cursor, so a choice that
    /// reshapes the pane leaves it where the reader put it.
    fn rebuild(&mut self) {
        let cursor = self
            .column
            .cursor()
            .and_then(|(group, row)| self.owners.get(group)?.get(row).copied());
        let carried = self.take_secrets();
        let pictures = self.pictures.take(self.column.groups_mut());
        let sharing = self.sharing();
        let built = self.composition.build(&Documents {
            settings: &self.settings,
            files: self.files.as_ref(),
            cursor_sets: &self.cursor_sets,
            catalog: &self.catalog,
            savers: &self.savers,
            text: self.text.as_ref(),
            output: self.output,
            civil: self.civil,
            machine_zone: self.machine_zone.as_ref(),
            config: self.config.as_ref(),
            addressing: &self.addressing,
            staged: &self.staged,
            resolvers: self.resolvers.as_deref(),
            sound: self.sound.as_ref(),
            wifi: self.wifi.as_ref(),
            wifi_view: &self.wifi_view,
            cooling: &self.cooling,
            shares: &self.shares,
            services: &self.services,
            sharing: &sharing,
            discarded: &self.discarded,
            effects: self.effects.as_ref(),
            accounts: &self.accounts,
            staged_accounts: &self.staged_accounts,
            notify_sources: self.notify_sources.as_deref(),
            sources_full: self.sources_full,
            lock_refusal: self.lock_refusal,
            preview_refusal: self.preview_refusal,
        });
        let mut groups = built.groups;
        self.owners = built.owners;
        self.found_badges = groups.iter().map(|group| group.badge().cloned()).collect();
        self.pictures.adopt(built.pictured, &mut groups, pictures);
        self.column.replace(groups);
        // Kept on the row it was on rather than on its old place: a reading
        // that adds a row above it must not move typing to another field.
        if let Some((group, row)) = cursor.and_then(|owner| self.locate(owner)) {
            self.column.place_cursor(group, row);
        }
        self.restore_secrets(carried);
        self.restate_badges();
        self.reshaped = true;
    }

    /// Whether the groups have been rebuilt since this was last asked,
    /// clearing it: an owner that measured before a choice rebuilt them lays
    /// the pane out again.
    pub(crate) fn take_reshaped(&mut self) -> bool {
        core::mem::take(&mut self.reshaped)
    }

    /// Take every masked entry out of the rows it is in, leaving the row
    /// to be discarded by the rebuild that follows.
    ///
    /// Keyed by the settable rather than by position, because a rebuild
    /// may place the same field on a different row.
    pub(crate) fn take_secrets(&mut self) -> Vec<(Owner, FieldControl)> {
        let mut taken = Vec::new();
        for (group, rows) in self.owners.iter().enumerate() {
            for (row, owner) in rows.iter().enumerate() {
                // Only one the reader has typed into: an empty entry is
                // rebuilt identically, so carrying it would be a scan of
                // the whole pane for nothing.
                if !secret_owner(*owner)
                    || self.secret_at(group, row).is_none_or(SecretField::is_empty)
                {
                    continue;
                }
                let Some(held) = self
                    .column
                    .groups_mut()
                    .get_mut(group)
                    .and_then(|plate| plate.rows_mut().get_mut(row))
                else {
                    continue;
                };
                taken.push((
                    *owner,
                    core::mem::replace(held.control_mut(), FieldControl::Reading(String::new())),
                ));
            }
        }
        taken
    }

    /// Put each taken masked entry back on the row its settable now
    /// occupies.
    ///
    /// An entry whose settable the rebuild no longer draws is dropped
    /// here, which erases it: a secret for an account that has left the
    /// listing is one this window has no reason to hold.
    pub(crate) fn restore_secrets(&mut self, carried: Vec<(Owner, FieldControl)>) {
        for (owner, control) in carried {
            let Some((group, row)) = self.locate(owner) else {
                continue;
            };
            let verdict = self.secret_verdict(owner, &control);
            if let Some(held) = self
                .column
                .groups_mut()
                .get_mut(group)
                .and_then(|plate| plate.rows_mut().get_mut(row))
            {
                // The entry brings back its text and any verdict on it; the
                // row keeps the cursor and the authority its rebuild gave it.
                let rebuilt = held.state();
                *held.control_mut() = control;
                held.set_state(ControlState {
                    validation: verdict.map_or(rebuilt.validation, ValidationState::of),
                    ..rebuilt
                });
                held.set_focused(rebuilt.focus.focused || rebuilt.focus.in_focus_field);
            }
        }
    }

    /// Whether the secret `control` holds is one `owner`'s field admits,
    /// for a field with a rule of its own; a passphrase is judged only when
    /// it is used.
    fn secret_verdict(&self, owner: Owner, control: &FieldControl) -> Option<bool> {
        match (owner, control) {
            (Owner::Account(setting), FieldControl::Secret(entry)) => Some(
                entry
                    .secret()
                    .is_some_and(|typed| setting.field.admits(typed, self.accounts.groups_slice())),
            ),
            _ => None,
        }
    }

    /// Which group and row `owner` occupies.
    fn locate(&self, owner: Owner) -> Option<(usize, usize)> {
        self.owners.iter().enumerate().find_map(|(group, rows)| {
            rows.iter()
                .position(|held| *held == owner)
                .map(|row| (group, row))
        })
    }

    /// Say on each plate's own caption how many of its rows are staged, so
    /// the band's count names a part of the pane rather than the whole.
    ///
    /// Set rather than rebuilt: a row holding a caret must survive its own
    /// plate learning that it has changed.
    pub(crate) fn restate_badges(&mut self) {
        for index in 0..self.column.len() {
            let badge = match self.changed_in(index) {
                0 => self.found_badges.get(index).cloned().flatten(),
                1 => Some(StatusPill::new("1 change").with_tone(SignalRole::Warning)),
                count => Some(
                    StatusPill::new(alloc::format!("{count} changes"))
                        .with_tone(SignalRole::Warning),
                ),
            };
            if let Some(group) = self.column.groups_mut().get_mut(index) {
                group.set_badge(badge);
            }
        }
    }

    /// The physical height this form needs in a column `width` pixels wide.
    ///
    /// The width is part of the question: a row's description and a group's
    /// footnote are prose and wrap, so a narrower column costs a taller pane
    /// rather than a cut sentence.
    #[must_use]
    pub fn measured_height(&self, width: u32, scale: Scale, theme: &Theme) -> u32 {
        self.column.measured_height(width, scale, theme)
    }

    /// Draw the form's plates into `surface` stacked down `place`.
    ///
    /// An open choice list is not among them: it hangs over whatever the
    /// form shares the window with, so the owner paints it with
    /// [`render_popup`](Self::render_popup) once everything else is drawn.
    pub fn render(&self, surface: &mut Surface, place: ColumnPlace<'_>) {
        self.column.render(surface, place);
    }

    /// Draw the choice list a row has open, if one has.
    pub fn render_popup(&self, surface: &mut Surface, place: ColumnPlace<'_>) {
        self.column.render_popup(surface, place);
    }

    /// Route one pointer event.
    ///
    /// The keyboard cursor follows a primary press, never a hover, onto the
    /// row or picture choice pressed — off whichever group held it — so the
    /// keys typed next reach the entry pressed.
    pub fn on_pointer(
        &mut self,
        event: &InputEvent,
        place: ColumnPlace<'_>,
        damage: &mut Region,
    ) -> FormOutcome {
        let mut own = tairix_controls::damage::sink();
        let acted = self
            .column
            .on_pointer(event, place, &mut own)
            .map(|acted| (acted.group, acted.action));
        self.concluded(acted, &own, (place, damage))
    }

    /// Route one key press.
    pub fn on_key(
        &mut self,
        stroke: Keystroke,
        place: ColumnPlace<'_>,
        damage: &mut Region,
    ) -> FormOutcome {
        let mut own = tairix_controls::damage::sink();
        let acted = self
            .column
            .on_key(stroke, place, &mut own)
            .map(|acted| (acted.group, acted.action));
        self.concluded(acted, &own, (place, damage))
    }

    /// When a masked entry's marker next moves, the soonest across the form.
    pub(crate) fn secret_deadline_ns(&self) -> Option<u64> {
        self.column.deadline_ns()
    }

    /// Step every masked entry's marker to `now_ns`, reporting the entries it
    /// redrew.
    pub(crate) fn advance_secrets(
        &mut self,
        now_ns: u64,
        place: ColumnPlace<'_>,
        damage: &mut Region,
    ) {
        self.column.advance(now_ns, place, damage);
    }

    /// Which group and row the keyboard cursor is on.
    #[must_use]
    pub fn cursor(&self) -> Option<(usize, usize)> {
        self.column.cursor()
    }

    /// The part of `place` to scroll into view for the keyboard cursor, in a
    /// column that shows `seen` pixels of it.
    #[must_use]
    pub fn cursor_reveal(&self, place: ColumnPlace<'_>, seen: u32) -> Option<Rect> {
        self.column.cursor_reveal(place, seen)
    }

    /// Adopt what a group reported, folding the pixels it repainted into
    /// the caller's damage.
    ///
    /// A control that moved a highlight inside an open list asks for
    /// nothing durable and reports no action, but it has still redrawn
    /// itself — so the damage it reported, not the action, is what decides
    /// whether a frame is owed. Without that the highlight would move in
    /// memory and never reach the screen.
    ///
    /// A choice that moved a picture it does not own — the backdrop's colour,
    /// which *No picture* is drawn in — reports that picture's tile too.
    ///
    /// A control whose change its pane shows at once has the rows it touches
    /// restated here, where the layout they are reported against is known.
    fn concluded(
        &mut self,
        acted: Option<(usize, FieldGroupAction)>,
        own: &Region,
        (place, damage): (ColumnPlace<'_>, &mut Region),
    ) -> FormOutcome {
        let redrew = !own.is_empty();
        for rect in own.rects() {
            damage.add(*rect);
        }
        let outcome = self.acted(acted);
        if let Some(changed) = self.restating.take() {
            self.restate(changed, place, damage);
        }
        if let Some(tile) = self
            .retiled
            .take()
            .and_then(|(group, index)| self.picture_tile(group, index, place))
        {
            damage.add(tile);
        }
        match outcome {
            FormOutcome::Idle if redrew => FormOutcome::Changed,
            outcome => outcome,
        }
    }

    /// Bring every row a change to `changed`'s control touches in line with
    /// the pane's reading, reporting each row that moved into `damage`.
    ///
    /// A row that cannot be brought in line in place has the pane built
    /// again, and one that now measures differently has it laid out again,
    /// so nothing is drawn against a stale layout.
    fn restate(&mut self, changed: Owner, place: ColumnPlace<'_>, damage: &mut Region) {
        let before = self.layouts(place);
        let Some(moved) = self.restate_rows(changed) else {
            self.rebuild();
            return;
        };
        self.report_moved(&before, &moved, place, damage);
    }

    /// Report each of the `moved` rows into `damage` where the form still lays
    /// out as it did `before`, or have it laid out again where it does not, so
    /// nothing is drawn against a stale layout.
    fn report_moved(
        &mut self,
        before: &[(usize, FieldLayout)],
        moved: &[(usize, usize)],
        place: ColumnPlace<'_>,
        damage: &mut Region,
    ) {
        if moved.is_empty() {
            return;
        }
        let after = self.layouts(place);
        let unmoved = before.len() == after.len()
            && before.iter().zip(&after).all(|((was, held), (is, now))| {
                was == is && held.bounds == now.bounds && held.column == now.column
            });
        if !unmoved {
            self.reshaped = true;
            return;
        }
        for &(group, row) in moved {
            let rect = after
                .iter()
                .find_map(|(at, layout)| (*at == group).then_some(*layout))
                .and_then(|layout| {
                    self.column
                        .groups()
                        .get(group)?
                        .row_rect(row, layout, place.scale, place.theme)
                });
            if let Some(rect) = rect {
                damage.add(rect);
            }
        }
    }

    /// Bring the rows a change to `changed`'s control touches in line with
    /// the pane's reading in place, answering where each one that moved is,
    /// or `None` where one cannot be.
    fn restate_rows(&mut self, changed: Owner) -> Option<Vec<(usize, usize)>> {
        let Self {
            column,
            owners,
            sound,
            wifi,
            wifi_view,
            effects,
            settings,
            civil,
            machine_zone,
            savers,
            catalog,
            config,
            cooling,
            files,
            discarded,
            ..
        } = self;
        let mut moved = Vec::new();
        for (at, (group, rows)) in column
            .groups_mut()
            .iter_mut()
            .zip(owners.iter())
            .enumerate()
        {
            for (index, (held, owner)) in group.rows_mut().iter_mut().zip(rows).enumerate() {
                if let (Owner::Desktop(setting @ (Setting::Region | Setting::TimeZone)), true) =
                    (changed, *owner == changed)
                {
                    let described = setting.described(settings, *civil, *machine_zone);
                    if held.set_description(Some(described)) {
                        moved.push((at, index));
                    }
                    continue;
                }
                let built = match (changed, *owner) {
                    (Owner::Sound(changed), Owner::Sound(row)) if sound::touches(changed, row) => {
                        sound.as_ref().and_then(|reading| sound::row(row, reading))
                    }
                    (Owner::Effects(changed), Owner::Effects(row))
                        if effects::touches(changed, row) =>
                    {
                        effects.as_ref().map(|reading| effects::row(row, reading))
                    }
                    (Owner::Saver(changed), Owner::Saver(row)) if changed == row => {
                        crate::saver::chosen(savers, &settings.screensaver)
                            .and_then(|saver| row.row(saver, settings, catalog))
                    }
                    (Owner::Machine(changed), Owner::Machine(setting)) if changed == setting => {
                        let offers = Offers {
                            cooling,
                            civil: *civil,
                        };
                        Some(machine_row(setting, config.as_ref(), offers, discarded))
                    }
                    (Owner::Wifi(changed), Owner::Wifi(row)) if wifi::touches(changed, row) => {
                        wifi::row(row, wifi.as_deref(), wifi_view)
                    }
                    (Owner::Files(changed), Owner::Files(setting)) if changed == setting => {
                        Some(setting.row(files.as_ref()))
                    }
                    _ => continue,
                };
                match built.map(|built| adopt_row(held, &built)) {
                    Some(Adopted::Same) => {}
                    Some(Adopted::Moved) => moved.push((at, index)),
                    Some(Adopted::Reshaped) | None => return None,
                }
            }
        }
        Some(moved)
    }

    /// Adopt what a group reported.
    fn acted(&mut self, acted: Option<(usize, FieldGroupAction)>) -> FormOutcome {
        let Some((group, action)) = acted else {
            return FormOutcome::Idle;
        };
        let Some(owner) = self
            .owners
            .get(group)
            .and_then(|rows| rows.get(action.row))
            .copied()
        else {
            return FormOutcome::Changed;
        };
        if let Owner::Sound(row) = owner {
            return self.sound_acted(row, &action.action);
        }
        if let Owner::Effects(row) = owner {
            return self.effects_acted(row, &action.action);
        }
        if let Owner::Service(row) = owner {
            return self.service_acted(row, &action.action);
        }
        if let Owner::Share(row) = owner {
            return self.share_acted(row, &action.action);
        }
        if let Owner::Wifi(row) = owner {
            return self.wifi_acted(row, &action.action);
        }
        match action.action {
            FieldAction::Selected { index } => self.chose(owner, index),
            FieldAction::Set { on } => match owner {
                Owner::Files(setting) => self.ticked_files(setting, on),
                _ => FormOutcome::Changed,
            },
            // A slider settles once, where its drag or its key step ended,
            // and that stop is the choice; the values it passed on the way
            // only move it on screen.
            FieldAction::Settled { permille } => {
                let stop = self
                    .column
                    .groups()
                    .get(group)
                    .and_then(|held| held.rows().get(action.row))
                    .and_then(|row| match row.control() {
                        FieldControl::Slider(slider) => slider.stop_of(permille),
                        _ => None,
                    });
                match stop {
                    Some(stop) => self.chose(owner, usize::from(stop)),
                    None => FormOutcome::Changed,
                }
            }
            FieldAction::Activated => match owner {
                Owner::Action(Action::LockNow) => FormOutcome::LockScreen,
                Owner::Action(Action::ReadShares) => FormOutcome::ReadShares,
                Owner::Desktop(Setting::TimeZone) => FormOutcome::ChooseZone,
                Owner::Action(Action::PreviewScreensaver) => {
                    FormOutcome::PreviewScreensaver(self.applied())
                }
                _ => FormOutcome::Changed,
            },
            // An entry reports every keystroke, and what it now holds is
            // read straight back off the row: the working copy takes it
            // where the store would, and says so on the row where it would
            // not.
            FieldAction::Text(TextAction::Edited | TextAction::Submitted) => {
                self.typed(owner, group, action.row)
            }
            // Every other action a slot can report is a list opening or
            // closing, or an entry dismissed, which changes the pixels and
            // nothing else.
            _ => FormOutcome::Changed,
        }
    }

    /// What a Wi-Fi row's `action` asks of the wireless service, or opens,
    /// closes or chooses on the pane.
    ///
    /// Choosing what the pane shows is the reader's whatever they may do; a
    /// command is asked only by a reader the service would take it from, so a
    /// control drawn denied asks nothing even should an action reach it.
    fn wifi_acted(&mut self, row: WifiRow, action: &FieldAction) -> FormOutcome {
        let Some(reading) = self.wifi.as_deref() else {
            return FormOutcome::Changed;
        };
        let may_change = reading.may_change();
        let chosen = reading
            .chosen_known(&self.wifi_view)
            .map(|record| record.network);
        match (row, action) {
            (WifiRow::Device, FieldAction::Selected { index }) => {
                let Some(iface) = reading.radio_at(*index) else {
                    return FormOutcome::Changed;
                };
                self.wifi_view.radio = Some(iface);
                self.wifi_view.open = None;
                self.wifi_view.refused = None;
                self.rebuild();
                FormOutcome::Wifi(WifiAsk::Scan(iface))
            }
            (WifiRow::Known, FieldAction::Selected { index }) => {
                if let Some(network) = reading.known_at(*index) {
                    self.wifi_view.known = Some(network);
                    self.restating = Some(Owner::Wifi(row));
                }
                FormOutcome::Changed
            }
            (WifiRow::NamedSecurity, FieldAction::Selected { index }) => {
                if *index < NAMED_SECURITY.len() && *index != self.wifi_view.security {
                    self.wifi_view.security = *index;
                    self.wifi_view.refused = None;
                    self.rebuild();
                }
                FormOutcome::Changed
            }
            (WifiRow::Remember(_), FieldAction::Set { on }) => {
                self.wifi_view.remember = *on;
                self.restating = Some(Owner::Wifi(row));
                FormOutcome::Changed
            }
            (
                WifiRow::NamedName | WifiRow::Passphrase(_),
                FieldAction::Text(TextAction::Cancelled),
            ) => self.close_join(),
            (WifiRow::NamedName, FieldAction::Text(TextAction::Edited)) => {
                let typed = self.text_of(Owner::Wifi(row)).map(String::from);
                if let Some(typed) = typed {
                    self.wifi_view.name = typed;
                }
                self.clear_join_refusal();
                FormOutcome::Changed
            }
            (WifiRow::Passphrase(_), FieldAction::Text(TextAction::Edited)) => {
                self.clear_join_refusal();
                FormOutcome::Changed
            }
            _ if !may_change => FormOutcome::Changed,
            (WifiRow::Power(iface), FieldAction::Set { on }) => {
                let ask = WifiAsk::SetRadio { iface, on: *on };
                if self.foresee(ask) {
                    // Off, a radio shows no connection and nothing in range.
                    self.wifi_view.open = None;
                    self.rebuild();
                }
                FormOutcome::Wifi(ask)
            }
            (WifiRow::Disconnect(iface), FieldAction::Activated) => {
                FormOutcome::Wifi(WifiAsk::Disconnect(iface))
            }
            (WifiRow::Nearby(seen), FieldAction::Activated) => self.join_nearby(seen),
            (WifiRow::Named, FieldAction::Activated) => {
                if self.wifi_view.open == Some(JoinTarget::Named) {
                    self.submit_join(JoinTarget::Named)
                } else {
                    self.open_join(JoinTarget::Named)
                }
            }
            (WifiRow::Passphrase(target), FieldAction::Text(TextAction::Submitted)) => {
                self.submit_join(target)
            }
            (WifiRow::NamedName, FieldAction::Text(TextAction::Submitted)) => {
                self.submit_join(JoinTarget::Named)
            }
            (WifiRow::Autojoin, FieldAction::Set { on }) => match chosen {
                Some(network) => self.wifi_changed(row, WifiAsk::SetAutojoin { network, on: *on }),
                None => FormOutcome::Changed,
            },
            (WifiRow::Private, FieldAction::Set { on }) => match chosen {
                Some(network) => self.wifi_changed(row, WifiAsk::SetPrivate { network, on: *on }),
                None => FormOutcome::Changed,
            },
            (WifiRow::Forget, FieldAction::Activated) => match chosen {
                Some(network) => FormOutcome::Wifi(WifiAsk::Forget(network)),
                None => FormOutcome::Changed,
            },
            _ => FormOutcome::Changed,
        }
    }

    /// Ask `ask` of a remembered network, its `row` showing it at once.
    fn wifi_changed(&mut self, row: WifiRow, ask: WifiAsk) -> FormOutcome {
        if self.foresee(ask) {
            self.restating = Some(Owner::Wifi(row));
        }
        FormOutcome::Wifi(ask)
    }

    /// Show `ask` as the service will hold it, answering whether the pane
    /// moved.
    fn foresee(&mut self, ask: WifiAsk) -> bool {
        let Some(command) = ask.command() else {
            return false;
        };
        self.wifi
            .as_mut()
            .is_some_and(|reading| WifiReading::apply(reading, &command))
    }

    /// Join the network in range `seen`: at once where nothing need be typed,
    /// else with the passphrase its open join holds, opening one where none
    /// is.
    fn join_nearby(&mut self, seen: Sighting) -> FormOutcome {
        let Some((network, iface)) = self
            .wifi
            .as_ref()
            .and_then(|reading| Some((*reading.seen(seen)?, reading.networks_of()?)))
        else {
            return FormOutcome::Changed;
        };
        if !asks_passphrase(&network) {
            return match JoinAsk::needing_nothing(iface, &network) {
                Some(ask) => {
                    self.wifi_join = Some(ask);
                    FormOutcome::Wifi(WifiAsk::Join)
                }
                None => FormOutcome::Changed,
            };
        }
        let target = JoinTarget::Nearby(seen);
        if self.wifi_view.open == Some(target) {
            self.submit_join(target)
        } else {
            self.open_join(target)
        }
    }

    /// Open the rows a join of `target` is typed on, the keyboard on the
    /// first, closing any other: a passphrase typed for another network is
    /// erased with its row.
    fn open_join(&mut self, target: JoinTarget) -> FormOutcome {
        self.wifi_view.open = Some(target);
        self.wifi_view.remember = true;
        self.wifi_view.refused = None;
        self.rebuild();
        let first = match target {
            JoinTarget::Nearby(_) => WifiRow::Passphrase(target),
            JoinTarget::Named => WifiRow::NamedName,
        };
        if let Some((group, row)) = self.locate(Owner::Wifi(first)) {
            self.column.place_cursor(group, row);
        }
        FormOutcome::Changed
    }

    /// Close the open join, its passphrase erased with its row, the keyboard
    /// back on the row that opened it.
    fn close_join(&mut self) -> FormOutcome {
        let Some(target) = self.wifi_view.open.take() else {
            return FormOutcome::Changed;
        };
        self.wifi_view.refused = None;
        self.rebuild();
        let opener = match target {
            JoinTarget::Nearby(seen) => WifiRow::Nearby(seen),
            JoinTarget::Named => WifiRow::Named,
        };
        if let Some((group, row)) = self.locate(Owner::Wifi(opener)) {
            self.column.place_cursor(group, row);
        }
        FormOutcome::Changed
    }

    /// Ask the join typed for `target`, closing its rows; or say on the row
    /// at fault why it cannot be asked, leaving them open.
    fn submit_join(&mut self, target: JoinTarget) -> FormOutcome {
        let Some(asked) = self.typed_join(target) else {
            return FormOutcome::Changed;
        };
        match asked {
            Ok(ask) => {
                self.wifi_join = Some(ask);
                self.wifi_view.open = None;
                self.wifi_view.refused = None;
                if target == JoinTarget::Named {
                    self.wifi_view.name.clear();
                }
                self.rebuild();
                FormOutcome::Wifi(WifiAsk::Join)
            }
            Err(why) => {
                self.wifi_view.refused = Some((target, why));
                self.restating = Some(Owner::Wifi(wifi::at_fault(target, why)));
                FormOutcome::Changed
            }
        }
    }

    /// The join the rows open for `target` ask for, or why they ask for
    /// none; `None` where the network or the radio it names is gone.
    ///
    /// The passphrase is read by borrow from its masked entry and copied once,
    /// into the buffer the one exchange that carries it erases.
    fn typed_join(&self, target: JoinTarget) -> Option<Result<JoinAsk, Unjoinable>> {
        let reading = self.wifi.as_deref()?;
        let typed = self
            .locate(Owner::Wifi(WifiRow::Passphrase(target)))
            .and_then(|(group, row)| self.secret_at(group, row))
            .and_then(SecretField::secret)
            .unwrap_or("");
        let remember = self.wifi_view.remember;
        Some(match target {
            JoinTarget::Nearby(seen) => JoinAsk::typed(
                reading.networks_of()?,
                Wanted::Seen(reading.seen(seen)?),
                typed,
                remember,
            ),
            JoinTarget::Named => JoinAsk::typed(
                reading.shown(&self.wifi_view)?.iface,
                Wanted::Named {
                    name: &self.wifi_view.name,
                    family: self.wifi_view.named_family(),
                },
                typed,
                remember,
            ),
        })
    }

    /// Take back what a refused join said, on the row it said it on.
    fn clear_join_refusal(&mut self) {
        if let Some((target, why)) = self.wifi_view.refused.take() {
            self.restating = Some(Owner::Wifi(wifi::at_fault(target, why)));
        }
    }

    /// The text an entry row of `owner` holds.
    fn text_of(&self, owner: Owner) -> Option<&str> {
        let (group, row) = self.locate(owner)?;
        match self.column.groups().get(group)?.rows().get(row)?.control() {
            FieldControl::Text(entry) => Some(entry.text()),
            _ => None,
        }
    }

    /// What a services row's `action` asks: a service turned on or off, or
    /// its options opened.
    fn service_acted(&mut self, row: ServiceRow, action: &FieldAction) -> FormOutcome {
        match (row, action) {
            (ServiceRow::Toggle(index), FieldAction::Set { on }) => {
                match self.services.service(index) {
                    Some(service) if service.enabled() != *on => FormOutcome::Service {
                        name: service.name.clone(),
                        on: *on,
                    },
                    _ => FormOutcome::Changed,
                }
            }
            (ServiceRow::Options(index), FieldAction::Activated) => self
                .services
                .service(index)
                .and_then(crate::services::SharingService::pane)
                .map_or(FormOutcome::Changed, FormOutcome::OpenPane),
            _ => FormOutcome::Changed,
        }
    }

    /// What a File Sharing row's `action` stages or asks for.
    fn share_acted(&mut self, row: ShareRow, action: &FieldAction) -> FormOutcome {
        match (row, action) {
            (ShareRow::Access { share, key }, FieldAction::Selected { index }) => {
                match fileshare::access_at(*index) {
                    Some(access) => self.stage_share(share, key, access.name()),
                    None => FormOutcome::Changed,
                }
            }
            (ShareRow::AddEntry { share }, FieldAction::Selected { index }) => {
                self.add_entry(share, *index)
            }
            (ShareRow::Remove { share }, FieldAction::Activated) => self.remove_share(share),
            (ShareRow::Keep { share }, FieldAction::Activated) => {
                let id = self
                    .shares_doc
                    .config
                    .as_ref()
                    .and_then(|doc| doc.shares().get(share))
                    .map(|share| String::from(share.id()));
                if let Some(id) = id {
                    self.staged_shares.retain(|edit| edit.id != id);
                    self.rebuild();
                }
                FormOutcome::Staged
            }
            (ShareRow::AddFolder, FieldAction::Activated) => FormOutcome::PickFolder,
            (ShareRow::ShowAccounts, FieldAction::Activated) => FormOutcome::ShowAccounts,
            (ShareRow::SignIn { account }, FieldAction::Set { on }) => {
                self.stage_sign_in(account, *on)
            }
            (ShareRow::Password { .. }, FieldAction::Text(_)) => FormOutcome::Staged,
            _ => FormOutcome::Changed,
        }
    }

    /// Stage the account or group at `index` of the share shown at `share`'s
    /// list — past its prompt — given read-only access.
    fn add_entry(&mut self, share: usize, index: usize) -> FormOutcome {
        let chosen = index.checked_sub(1).and_then(|at| {
            let doc = self.shares_doc.config.as_ref()?;
            let shown = fileshare::shown_config(doc, &self.staged_shares);
            let share = shown.shares().get(share)?;
            fileshare::candidates(share, &self.accounts)
                .into_iter()
                .nth(at)
        });
        match chosen {
            Some((key, _)) => {
                self.stage_share(share, key, tairix_shareconfig::Access::ReadOnly.name())
            }
            None => FormOutcome::Changed,
        }
    }

    /// Stage account `account`'s sign-in turned `on` or off, or drop the
    /// change where that is how it stands.
    fn stage_sign_in(&mut self, account: usize, on: bool) -> FormOutcome {
        let held = self.accounts.roster.account(account).map(|account| {
            !matches!(
                account.smb_sign_in,
                SmbSignInState::Off | SmbSignInState::Unavailable
            )
        });
        self.staged_sign_in = (held != Some(on)).then_some((account, on));
        self.rebuild();
        FormOutcome::Staged
    }

    /// Stage `value` for `key` of the share shown at `share`.
    fn stage_share(
        &mut self,
        share: usize,
        key: tairix_shareconfig::ShareKey,
        value: &str,
    ) -> FormOutcome {
        let Some(doc) = self.shares_doc.config.as_ref() else {
            return FormOutcome::Changed;
        };
        let shown = fileshare::shown_config(doc, &self.staged_shares);
        let Some(id) = shown
            .shares()
            .get(share)
            .map(|share| String::from(share.id()))
        else {
            return FormOutcome::Changed;
        };
        fileshare::stage(&mut self.staged_shares, doc, &id, key, value);
        self.rebuild();
        FormOutcome::Staged
    }

    /// Stage clearing every key of the share shown at `share`, which removes
    /// it.
    fn remove_share(&mut self, share: usize) -> FormOutcome {
        let Some(doc) = self.shares_doc.config.as_ref() else {
            return FormOutcome::Changed;
        };
        let shown = fileshare::shown_config(doc, &self.staged_shares);
        let Some(share) = shown.shares().get(share) else {
            return FormOutcome::Changed;
        };
        let id = String::from(share.id());
        let keys: Vec<_> = share.settings().map(|(key, _)| key).collect();
        for key in keys {
            fileshare::stage(&mut self.staged_shares, doc, &id, key, "");
        }
        self.rebuild();
        FormOutcome::Staged
    }

    /// Whether a File Sharing row differs from what is in effect.
    fn share_differs(&self, row: ShareRow) -> bool {
        let shown_id = |share: usize| {
            let doc = self.shares_doc.config.as_ref()?;
            let shown = fileshare::shown_config(doc, &self.staged_shares);
            shown
                .shares()
                .get(share)
                .map(|share| String::from(share.id()))
        };
        match row {
            ShareRow::Access { share, key } => shown_id(share).is_some_and(|id| {
                self.staged_shares
                    .iter()
                    .any(|edit| edit.id == id && edit.key == key)
            }),
            ShareRow::Folder { share } => shown_id(share).is_some_and(|id| {
                self.staged_shares.iter().any(|edit| {
                    edit.id == id
                        && matches!(
                            edit.key,
                            tairix_shareconfig::ShareKey::Name | tairix_shareconfig::ShareKey::Path
                        )
                })
            }),
            ShareRow::Keep { .. } => true,
            ShareRow::SignIn { account } => self
                .staged_sign_in
                .is_some_and(|(staged, _)| staged == account),
            ShareRow::AddEntry { .. }
            | ShareRow::Remove { .. }
            | ShareRow::AddFolder
            | ShareRow::ShowAccounts
            | ShareRow::Password { .. }
            | ShareRow::Statement => false,
        }
    }

    /// Adopt a reading of the shares document, rebuilding a pane that shows
    /// it.
    pub(crate) fn adopt_shares_doc(&mut self, doc: &SharesDoc) {
        if self.shares_doc == *doc {
            return;
        }
        self.shares_doc = doc.clone();
        self.restage_shares(&[]);
        if self.composition == Composition::FileSharing {
            self.rebuild();
        }
    }

    /// Adopt the machine's name, rebuilding a pane that states it.
    pub(crate) fn adopt_machine_name(&mut self, name: Option<&str>) {
        if self.machine_name.as_deref() == name {
            return;
        }
        self.machine_name = name.map(String::from);
        if self.composition == Composition::FileSharing {
            self.rebuild();
        }
    }

    /// Stage sharing the folder at `path`.
    ///
    /// # Errors
    ///
    /// Why the folder cannot be shared.
    pub(crate) fn stage_folder(&mut self, path: &str) -> Result<(), &'static str> {
        let doc = self
            .shares_doc
            .config
            .as_ref()
            .ok_or("The shares document has not been read.")?;
        let shown = fileshare::shown_config(doc, &self.staged_shares);
        let (id, name) = fileshare::new_share(&shown, path)?;
        fileshare::stage(
            &mut self.staged_shares,
            doc,
            &id,
            tairix_shareconfig::ShareKey::Name,
            &name,
        );
        fileshare::stage(
            &mut self.staged_shares,
            doc,
            &id,
            tairix_shareconfig::ShareKey::Path,
            path,
        );
        self.rebuild();
        Ok(())
    }

    /// What applying the File Sharing pane runs, `None` for nothing staged.
    ///
    /// # Errors
    ///
    /// Why the staged changes cannot be applied as they stand.
    pub(crate) fn file_sharing_applying(
        &self,
    ) -> Result<Option<fileshare::Applying>, &'static str> {
        fileshare::applying(fileshare::View {
            held: self.sharing(),
            accounts: &self.accounts,
        })
    }

    /// The job verifying the password typed to turn the staged account's
    /// sign-in on now, `None` where none was typed.
    ///
    /// Read out of its masked entry once, here, into a buffer that erases
    /// itself: the entry is gone with the rebuild that follows the apply.
    pub(crate) fn sign_in_verify_job(&self) -> Option<Result<VerifyJob, &'static str>> {
        let (account, true) = self.staged_sign_in? else {
            return None;
        };
        let (group, row) = self.owners.iter().enumerate().find_map(|(group, rows)| {
            rows.iter()
                .position(|owner| *owner == Owner::Share(ShareRow::Password { account }))
                .map(|row| (group, row))
        })?;
        let password = self.secret_at(group, row)?.secret()?;
        let username = &self.accounts.roster.account(account)?.username;
        Some(fileshare::verify_job(account, username, password))
    }

    /// The shares document, the edits staged to it, the sign-in change staged
    /// and the machine's name, as the File Sharing pane is built from them.
    fn sharing(&self) -> fileshare::Held<'_> {
        fileshare::Held {
            doc: &self.shares_doc,
            edits: &self.staged_shares,
            sign_in: self.staged_sign_in,
            machine: self.machine_name.as_deref(),
        }
    }

    /// Whether the shares document has been read, which is what the pane
    /// stages against.
    pub(crate) const fn shares_doc_read(&self) -> bool {
        self.shares_doc.config.is_some()
    }

    /// The share edits the reader has staged, so a pane rebuilt from a fresh
    /// reading keeps them.
    pub(crate) fn staged_shares(&self) -> &[ShareEdit] {
        &self.staged_shares
    }

    /// The sign-in change the reader has staged, kept across a rebuild on
    /// the same terms.
    pub(crate) const fn staged_sign_in(&self) -> Option<(usize, bool)> {
        self.staged_sign_in
    }

    /// A shares run carrying `applied` went in: the pane takes `doc`, the
    /// document now in effect, and keeps only what was staged since the run
    /// was asked for and the document does not already hold.
    pub(crate) fn adopt_shares_applied(&mut self, applied: &[ShareEdit], doc: &SharesDoc) {
        self.shares_doc = doc.clone();
        self.restage_shares(applied);
        self.rebuild();
    }

    /// Stage again every staged edit but those in `drop`, against the
    /// document now held, so none it already holds is left staged.
    fn restage_shares(&mut self, drop: &[ShareEdit]) {
        let kept = core::mem::take(&mut self.staged_shares);
        let Some(doc) = self.shares_doc.config.as_ref() else {
            return;
        };
        for edit in kept.iter().filter(|edit| !drop.contains(edit)) {
            fileshare::stage(
                &mut self.staged_shares,
                doc,
                &edit.id,
                edit.key,
                &edit.value,
            );
        }
    }

    /// Account `account`'s sign-in went in turned on or off: the listing moves
    /// on to hold it, waiting for the account's next sign-in where it is on.
    pub(crate) fn adopt_sign_in_applied(&mut self, account: usize, on: bool) {
        if self.staged_sign_in == Some((account, on)) {
            self.staged_sign_in = None;
        }
        self.accounts
            .adopt_sign_in(account, fileshare::sign_in_applied(on));
        self.rebuild();
    }

    /// Account `account`'s password was verified, so its hash is kept: the
    /// listing moves on to say its sign-in is ready.
    pub(crate) fn adopt_sign_in_ready(&mut self, account: usize) {
        self.accounts.adopt_sign_in(account, SmbSignInState::Ready);
        self.rebuild();
    }

    /// What a sound row's `action` asks of the audio service, shown at once:
    /// another device chosen brings that device's controls, so the pane is
    /// built again, and a level or a mute moves the rows it touches.
    fn sound_acted(&mut self, row: SoundRow, action: &FieldAction) -> FormOutcome {
        let Some(reading) = self.sound.as_mut() else {
            return FormOutcome::Changed;
        };
        let Some(outcome) = sound::ask(row, action, reading) else {
            return FormOutcome::Changed;
        };
        if let FormOutcome::Sound {
            device_id, control, ..
        } = outcome
        {
            if sound::apply(reading, device_id, control) {
                match control {
                    DeviceControl::Default => self.rebuild(),
                    DeviceControl::Level(_) | DeviceControl::Mute(_) => {
                        self.restating = Some(Owner::Sound(row));
                    }
                }
            }
        }
        outcome
    }

    /// What an effects row's `action` asks of the desktop session, shown at
    /// once: a level as it is dragged, a choice as it is made, and a chooser
    /// that asked for a pick put back on what its event plays until the
    /// session has the file.
    fn effects_acted(&mut self, row: EffectsRow, action: &FieldAction) -> FormOutcome {
        let Some(reading) = self.effects.as_mut() else {
            return FormOutcome::Changed;
        };
        let settled = !matches!(action, FieldAction::SetValue { .. });
        let ask = effects::effects_ask(row, action, reading);
        let shown = match (&ask, action) {
            (Some(ask), _) => effects::apply(reading, ask) || matches!(ask, EffectsAsk::Pick(_)),
            (None, FieldAction::SetValue { permille }) if row == EffectsRow::Gain => {
                effects::show_level(reading, *permille)
            }
            (None, _) => false,
        };
        if shown {
            self.restating = Some(Owner::Effects(row));
        }
        if ask.is_none() && settled {
            return FormOutcome::Changed;
        }
        FormOutcome::Effects { ask, settled }
    }

    /// Adopt the choice at `index` on the chosen screensaver's `row`.
    fn chose_for_saver(&mut self, row: SaverRow, index: usize) -> FormOutcome {
        let Self {
            savers,
            settings,
            catalog,
            ..
        } = self;
        let Some(saver) = crate::saver::chosen(savers, &settings.screensaver) else {
            return FormOutcome::Changed;
        };
        if !row.adopt((saver, savers), index, settings, catalog) {
            // A value the document has no room for keeps the one it holds,
            // and the row goes back to saying so.
            self.rebuild();
            return FormOutcome::Changed;
        }
        // A range's row states the value it now holds.
        self.restating = Some(Owner::Saver(row));
        FormOutcome::Apply(self.applied())
    }

    /// Adopt the choice at `index` for the file manager's `setting`.
    fn chose_files(&mut self, setting: FilesSetting, index: usize) -> FormOutcome {
        self.change_files(|files| setting.adopt(index, files))
    }

    /// Tick or clear the box of the file manager's `setting`, restating it to
    /// what is then held, since a box never ticks itself.
    fn ticked_files(&mut self, setting: FilesSetting, on: bool) -> FormOutcome {
        self.restating = Some(Owner::Files(setting));
        self.change_files(|files| setting.tick(on, files))
    }

    /// Make `change` to the file manager's settings and post them: nothing to
    /// post while none have been read, where `change` named nothing, or where
    /// it left the value held.
    fn change_files(&mut self, change: impl FnOnce(&mut FilerPreferences) -> bool) -> FormOutcome {
        let Some(files) = self.files.as_mut() else {
            return FormOutcome::Changed;
        };
        let held = *files;
        if !change(files) || *files == held {
            return FormOutcome::Changed;
        }
        FormOutcome::ApplyFiles(files.document_of(self.composition.files_keys()).render())
    }

    /// The machine setting `setting` chosen at `index` of its list, staged in
    /// the working copy.
    fn chose_machine(&mut self, setting: MachineSetting, index: usize) -> FormOutcome {
        // A working copy, never a write: one per pointer sample is what a
        // staged pane exists to avoid.
        let Some(config) = self.config.as_mut() else {
            return FormOutcome::Changed;
        };
        let offers = Offers {
            cooling: &self.cooling,
            civil: self.civil,
        };
        if !setting.adopt(index, config, offers) {
            return FormOutcome::Changed;
        }
        // Staged again, the change is the reader's once more.
        if let Some(at) = self.discarded.iter().position(|held| *held == setting) {
            self.discarded.swap_remove(at);
            self.restating = Some(Owner::Machine(setting));
        }
        // Rows that state their effect against this setting are restated.
        if matches!(
            setting,
            MachineSetting::CacheAll
                | MachineSetting::FanMode
                | MachineSetting::FanStart
                | MachineSetting::FanHysteresis
        ) {
            self.rebuild();
        } else if setting == MachineSetting::FanLine {
            // Its choices are drawn around the line it stages.
            self.restating = Some(Owner::Machine(setting));
        }
        FormOutcome::Staged
    }

    /// Adopt the choice at `index` for `owner`.
    fn chose(&mut self, owner: Owner, index: usize) -> FormOutcome {
        match owner {
            Owner::Files(setting) => self.chose_files(setting, index),
            Owner::Desktop(setting) => {
                let Some(reshaped) = self.adopt_choice(setting, index) else {
                    return FormOutcome::Changed;
                };
                if reshaped {
                    self.rebuild();
                }
                // The region's row states how the region it holds writes a
                // date, which a new region changes.
                if setting == Setting::Region {
                    self.restating = Some(owner);
                }
                if setting == Setting::Backdrop {
                    self.retiled = self.pictures.restate_swatch(
                        self.column.groups_mut(),
                        pictures::backdrop_swatch(self.settings.backdrop),
                    );
                }
                FormOutcome::Apply(self.applied())
            }
            Owner::Pictures(chooser) => {
                let Some(offer) = self.pictures.offer(chooser, index).cloned() else {
                    return FormOutcome::Changed;
                };
                offer.apply(&mut self.settings);
                // Another screensaver has other options: its own group
                // replaces the last one's.
                if chooser == Chooser::Screensaver {
                    self.rebuild();
                }
                FormOutcome::Apply(self.applied())
            }
            Owner::Saver(row) => self.chose_for_saver(row, index),
            Owner::Source(source) => {
                let Some(level) = notices::level_at(index) else {
                    return FormOutcome::Changed;
                };
                // A source the policy has no room for keeps its level, and
                // its row goes back to saying so.
                let full = self
                    .settings
                    .notifications
                    .set_level(source, level)
                    .is_err();
                if full || self.sources_full {
                    self.sources_full = full;
                    self.rebuild();
                }
                if full {
                    return FormOutcome::Changed;
                }
                FormOutcome::Apply(self.applied())
            }
            Owner::Machine(setting) => self.chose_machine(setting, index),
            Owner::Interface(setting) => {
                let ValueShape::Closed(values) = setting.key.shape() else {
                    return FormOutcome::Changed;
                };
                // Fails closed on an index outside the list this very
                // surface built, so a routing defect stages nothing.
                let Some(chosen) = network::choice(values, index) else {
                    return FormOutcome::Changed;
                };
                self.record(
                    setting,
                    match chosen {
                        Choice::Undeclared => String::new(),
                        Choice::Spelled(value) => String::from(value),
                    },
                );
                FormOutcome::Staged
            }
            // A command row offers no choice list to choose from, and the
            // sound rows answer their own actions before any choice is read.
            Owner::Action(_)
            | Owner::Sound(_)
            | Owner::Effects(_)
            | Owner::Service(_)
            | Owner::Share(_)
            | Owner::Wifi(_) => FormOutcome::Changed,
            Owner::Account(setting) => {
                // The lock state is the pane's one closed account field;
                // an index outside the list this surface built stages
                // nothing.
                let Some(word) = accounts::lock_choice(index) else {
                    return FormOutcome::Changed;
                };
                self.record_account(setting, word);
                FormOutcome::Staged
            }
        }
    }

    /// Adopt what the entry in row `row` of group `group` now holds.
    ///
    /// The row is left exactly as the reader typed it — the caret included
    /// — and only its verdict moves: a value the key does not admit is
    /// staged and marked refused rather than dropped, so the band can say
    /// there is something to correct instead of quietly applying the rest.
    fn typed(&mut self, owner: Owner, group: usize, row: usize) -> FormOutcome {
        let Some(control) = self
            .column
            .groups()
            .get(group)
            .and_then(|held| held.rows().get(row))
            .map(FieldRow::control)
        else {
            return FormOutcome::Changed;
        };
        let admits = match (owner, control) {
            (Owner::Interface(setting), FieldControl::Text(entry)) => {
                let typed = String::from(entry.text());
                let admits = network::admits(setting.key, &typed);
                self.record(setting, typed);
                admits
            }
            // A secret is left where it was typed and staged nowhere: the
            // entry is its only home, and a copy in the staged set would be a
            // plaintext password in a string that grows as it is typed.
            (Owner::Account(_), FieldControl::Secret(_)) => {
                self.secret_verdict(owner, control).unwrap_or(false)
            }
            (Owner::Account(setting), FieldControl::Text(entry)) => {
                let typed = String::from(entry.text());
                let admits = setting.field.admits(&typed, self.accounts.groups_slice());
                self.record_account(setting, typed);
                admits
            }
            _ => return FormOutcome::Changed,
        };
        if let Some(held) = self
            .column
            .groups_mut()
            .get_mut(group)
            .and_then(|plate| plate.rows_mut().get_mut(row))
        {
            held.set_state(ControlState {
                validation: ValidationState::of(admits),
                ..held.state()
            });
        }
        FormOutcome::Staged
    }

    /// Record what the reader has made `setting` say, replacing whatever
    /// they last made it say.
    fn record(&mut self, setting: IfaceSetting, value: String) {
        match self.staged.iter_mut().find(|(held, _)| *held == setting) {
            Some((_, held)) => *held = value,
            None => self.staged.push((setting, value)),
        }
    }

    /// The account form of [`record`](Self::record).
    ///
    /// A secret never reaches here: [`typed`](Self::typed) leaves it in
    /// the entry that holds it.
    fn record_account(&mut self, setting: AccountSetting, value: String) {
        match self
            .staged_accounts
            .iter_mut()
            .find(|(held, _)| *held == setting)
        {
            Some((_, held)) => *held = value,
            None => self.staged_accounts.push((setting, value)),
        }
    }

    /// The document this form's current values mean, over its own keys
    /// alone.
    pub(crate) fn applied(&self) -> String {
        self.settings.document_of(self.composition.keys()).render()
    }

    /// Take `zone` as the account's own, or follow the machine's for `None`:
    /// the document that implies, for the desktop to adopt, or nothing where
    /// it is already held or this form shows no Time zone row.
    pub(crate) fn choose_zone(&mut self, zone: Option<ZoneName>) -> FormOutcome {
        let shown = self
            .owners
            .iter()
            .flatten()
            .any(|owner| *owner == Owner::Desktop(Setting::TimeZone));
        if !shown || self.settings.time_zone == zone {
            return FormOutcome::Idle;
        }
        self.settings.time_zone = zone;
        // Chosen in another window, so nothing here was laid out against it:
        // the owner repaints the pane whole.
        if self
            .restate_rows(Owner::Desktop(Setting::TimeZone))
            .is_none()
        {
            self.rebuild();
        }
        FormOutcome::Apply(self.applied())
    }

    /// The next picture this form's choosers want the desktop to render, the
    /// form laid out in `place` and seen through `seen` in that layout: the
    /// nearest to what is seen that lacks its picture and is not `asked`
    /// already, reaching past it only while memory is `roomy`. Once it is
    /// short, the pictures off screen are let go.
    pub(crate) fn picture_round(
        &mut self,
        place: ColumnPlace<'_>,
        (seen, roomy): (Rect, bool),
        asked: &mut dyn FnMut(PreviewSubject) -> bool,
    ) -> Option<PictureWanted> {
        if self.pictures.is_empty() {
            return None;
        }
        let layouts = self.layouts(place);
        self.pictures.round(
            self.column.groups_mut(),
            &layouts,
            (seen, roomy),
            (place.scale, place.theme),
            asked,
        )
    }

    /// Adopt the pixels the desktop rendered for `wanted`, the form laid out
    /// in `place`, answering where the picture they fill is drawn.
    pub(crate) fn land_picture(
        &mut self,
        wanted: PictureWanted,
        pixels: &[u8],
        place: ColumnPlace<'_>,
    ) -> Option<Rect> {
        let (group, index) = self
            .pictures
            .land(self.column.groups_mut(), wanted, pixels)?;
        self.picture_tile(group, index, place)
    }

    /// Where group `group`'s chooser draws picture `index` in `place`.
    fn picture_tile(&self, group: usize, index: usize, place: ColumnPlace<'_>) -> Option<Rect> {
        let layout = self
            .layouts(place)
            .into_iter()
            .find_map(|(at, layout)| (at == group).then_some(layout))?;
        let field_group = self.column.groups().get(group)?;
        let bounds =
            field_group.row_rect(field_group.rows().len(), layout, place.scale, place.theme)?;
        field_group
            .pictures()?
            .item_rect(index, bounds, place.scale, place.theme)
    }

    /// Record that the desktop would not render `subject`, so it keeps its
    /// glyph and is not asked for again.
    pub(crate) fn refuse_picture(&mut self, subject: PreviewSubject) {
        self.pictures.refuse(subject);
    }

    /// Record that the desktop had no memory to render `subject`.
    pub(crate) fn picture_unavailable(&mut self, subject: PreviewSubject) {
        self.pictures.unavailable(subject);
    }

    /// Offer the pictures memory was short for again, answering whether any
    /// was.
    pub(crate) fn retry_unavailable_pictures(&mut self) -> bool {
        self.pictures.retry_unavailable()
    }

    /// The place among `chooser`'s pictures of the one that sets `offer`, or
    /// `None` when the chooser offers no such picture.
    #[must_use]
    pub(crate) fn picture_of(&self, chooser: Chooser, offer: &pictures::Offer) -> Option<usize> {
        self.pictures.position(chooser, offer)
    }

    /// Where `chooser`'s picture `index` is drawn in `place`, or `None` when
    /// the form draws no such picture.
    #[must_use]
    pub fn picture_rect(
        &self,
        chooser: Chooser,
        index: usize,
        place: ColumnPlace<'_>,
    ) -> Option<Rect> {
        let group = self
            .owners
            .iter()
            .position(|rows| rows.contains(&Owner::Pictures(chooser)))?;
        self.picture_tile(group, index, place)
    }

    /// Where each group is drawn in `place`: the one plate column's layout.
    fn layouts(&self, place: ColumnPlace<'_>) -> ColumnLayouts {
        self.column.layouts(place)
    }

    /// How many groups this form has.
    #[must_use]
    pub fn groups_len(&self) -> usize {
        self.column.len()
    }

    /// Where `setting`'s control is drawn in `place`, or `None` when no row
    /// here writes it or the column does not seat that row.
    #[must_use]
    pub fn control_rect(&self, setting: Setting, place: ColumnPlace<'_>) -> Option<Rect> {
        self.owner_control_rect(Owner::Desktop(setting), place)
    }

    /// Where the row offering `action` draws its button in `place`, or `None`
    /// when the form offers no such command.
    #[must_use]
    pub(crate) fn action_rect(&self, action: Action, place: ColumnPlace<'_>) -> Option<Rect> {
        self.owner_control_rect(Owner::Action(action), place)
    }

    /// Where the row `owner` stands for draws its control in `place`.
    fn owner_control_rect(&self, owner: Owner, place: ColumnPlace<'_>) -> Option<Rect> {
        let (group, row) = self.owners.iter().enumerate().find_map(|(group, rows)| {
            rows.iter()
                .position(|held| *held == owner)
                .map(|row| (group, row))
        })?;
        let layout = self
            .layouts(place)
            .into_iter()
            .find_map(|(index, layout)| (index == group).then_some(layout))?;
        let field_group = self.column.groups().get(group)?;
        let bounds = field_group.row_rect(row, layout, place.scale, place.theme)?;
        field_group.rows().get(row)?.control_rect(
            FieldLayout { bounds, ..layout },
            place.scale,
            place.theme,
        )
    }

    /// Where the open choice list draws choice `index` in `place`, or `None`
    /// while no list is open.
    #[must_use]
    pub fn choice_rect(&self, index: usize, place: ColumnPlace<'_>) -> Option<Rect> {
        self.layouts(place).into_iter().find_map(|(group, layout)| {
            let row = self
                .column
                .groups()
                .get(group)?
                .rows()
                .iter()
                .find(|row| row.popup_open())?;
            let FieldControl::Combo(combo) = row.control() else {
                return None;
            };
            combo
                .menu()
                .row_rect(index, layout.popup, place.scale, place.theme)
        })
    }

    /// Put the keyboard cursor on the form — where a press already placed it,
    /// else on the first row — or take it off.
    pub fn set_focused(&mut self, focused: bool) {
        self.column.set_focused(focused);
    }

    /// How this form's changes become durable.
    #[must_use]
    pub const fn posture(&self) -> Posture {
        self.composition.posture()
    }

    /// The settings the form currently shows.
    #[must_use]
    pub const fn settings(&self) -> &DesktopSettings {
        &self.settings
    }

    /// The groups, for a test that asks what a pane composed.
    #[cfg(test)]
    pub(crate) fn groups(&self) -> &[FieldGroup] {
        self.column.groups()
    }

    /// The groups, for a test that moves a control as the reader would.
    #[cfg(test)]
    pub(crate) fn groups_mut_for_test(&mut self) -> &mut [FieldGroup] {
        self.column.groups_mut()
    }

    /// Where each group is laid out in `place`, for a test that holds the
    /// paint to the heights the groups were measured for.
    #[cfg(test)]
    pub(crate) fn layouts_for_test(&self, place: ColumnPlace<'_>) -> Vec<(usize, FieldLayout)> {
        self.layouts(place).to_vec()
    }

    /// Where group `group`'s row `row` is laid out in `place`.
    #[cfg(test)]
    pub(crate) fn row_rect_for_test(
        &self,
        group: usize,
        row: usize,
        place: ColumnPlace<'_>,
    ) -> Option<Rect> {
        let layout = self
            .layouts(place)
            .into_iter()
            .find_map(|(index, layout)| (index == group).then_some(layout))?;
        self.column
            .groups()
            .get(group)?
            .row_rect(row, layout, place.scale, place.theme)
    }

    /// Where group `group`'s row `row` draws its control in `place`.
    #[cfg(test)]
    pub(crate) fn control_rect_for_test(
        &self,
        group: usize,
        row: usize,
        place: ColumnPlace<'_>,
    ) -> Option<Rect> {
        let layout = self
            .layouts(place)
            .into_iter()
            .find_map(|(index, layout)| (index == group).then_some(layout))?;
        let bounds = self.row_rect_for_test(group, row, place)?;
        self.column
            .groups()
            .get(group)?
            .rows()
            .get(row)?
            .control_rect(FieldLayout { bounds, ..layout }, place.scale, place.theme)
    }

    /// Put `text` in group `group`'s row `row` and route the edit it
    /// reports, through the same path a keystroke takes.
    #[cfg(test)]
    pub(crate) fn type_for_test(&mut self, group: usize, row: usize, text: &str) -> FormOutcome {
        match self
            .column
            .groups_mut()
            .get_mut(group)
            .and_then(|plate| plate.rows_mut().get_mut(row))
            .map(FieldRow::control_mut)
        {
            Some(FieldControl::Text(entry)) => entry.set_text(text),
            // A masked entry has no way to be handed text, so it is typed.
            Some(FieldControl::Secret(entry)) => {
                let focused = entry.state().focus.focused;
                let theme = Theme::dark();
                entry.clear();
                entry.set_focused(true);
                for ch in text.chars() {
                    let _ = entry.on_key(
                        tairix_controls::testkit::keystroke(tairix_input::Key::Char(ch)),
                        Rect::new(0, 0, 1, 1),
                        &theme,
                        &mut tairix_controls::damage::sink(),
                    );
                }
                entry.set_focused(focused);
            }
            _ => {}
        }
        self.acted(Some((
            group,
            tairix_controls::FieldGroupAction {
                row,
                action: FieldAction::Text(TextAction::Edited),
            },
        )))
    }

    /// Activate the button in row `row` of group `group`, as a press on it
    /// would.
    #[cfg(test)]
    pub(crate) fn activate_for_test(&mut self, group: usize, row: usize) -> FormOutcome {
        self.acted(Some((
            group,
            tairix_controls::FieldGroupAction {
                row,
                action: tairix_controls::FieldAction::Activated,
            },
        )))
    }

    /// Choose the value at `index` for group `group`'s row `row`, through
    /// the same adoption path a committed choice list takes.
    ///
    /// A test seam over the *routing* only: what it exercises is the
    /// working copy, the dirty set and the ceiling restatement, none of
    /// which a choice list's own keyboard mechanics (which `lib/controls`
    /// tests) has any part in.
    #[cfg(test)]
    pub(crate) fn choose_for_test(
        &mut self,
        group: usize,
        row: usize,
        index: usize,
    ) -> FormOutcome {
        self.act_for_test(group, row, tairix_controls::FieldAction::Selected { index })
    }

    /// Settle the slider in row `row` of group `group` at `permille`, as a
    /// released drag or a key step does.
    #[cfg(test)]
    pub(crate) fn settle_for_test(
        &mut self,
        group: usize,
        row: usize,
        permille: u16,
    ) -> FormOutcome {
        self.act_for_test(
            group,
            row,
            tairix_controls::FieldAction::Settled { permille },
        )
    }

    /// Hand row `row` of group `group` the report `action`, as its control
    /// would.
    #[cfg(test)]
    pub(crate) fn act_for_test(
        &mut self,
        group: usize,
        row: usize,
        action: tairix_controls::FieldAction,
    ) -> FormOutcome {
        let outcome = self.acted(Some((
            group,
            tairix_controls::FieldGroupAction { row, action },
        )));
        if let Some(changed) = self.restating.take() {
            if self.restate_rows(changed).is_none() {
                self.rebuild();
            }
        }
        outcome
    }

    /// Hand row `row` of group `group` the report `action` as its control
    /// would, drawn in `place`, answering what the round concluded and the
    /// pixels it reported.
    #[cfg(test)]
    pub(crate) fn act_in_place_for_test(
        &mut self,
        (group, row): (usize, usize),
        action: tairix_controls::FieldAction,
        place: ColumnPlace<'_>,
    ) -> (FormOutcome, Region) {
        let mut damage = tairix_controls::damage::sink();
        let outcome = self.concluded(
            Some((group, tairix_controls::FieldGroupAction { row, action })),
            &tairix_controls::damage::sink(),
            (place, &mut damage),
        );
        (outcome, damage)
    }
}

impl Form {
    /// Whether a choice list is open, which is modal: the list keeps the
    /// pointer even where it hangs outside the pane's own column.
    #[must_use]
    pub fn is_listing(&self) -> bool {
        self.column.is_listing()
    }

    /// Whether a row is in the middle of a gesture — a choice list open, or a
    /// slider being dragged — which rebuilding the rows would drop.
    #[must_use]
    pub(crate) fn mid_gesture(&self) -> bool {
        self.column.mid_gesture()
    }
}

/// What bringing a row in line with a freshly built one came to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Adopted {
    /// It already showed what the built one does.
    Same,
    /// Its value, description or disposition moved.
    Moved,
    /// Its label, control or choices differ, so it cannot be.
    Reshaped,
}

/// Bring `held` in line with `built` without replacing it, so the reader's
/// focus, pointer look and any press or drag in progress survive.
fn adopt_row(held: &mut FieldRow, built: &FieldRow) -> Adopted {
    if held.label() != built.label() {
        return Adopted::Reshaped;
    }
    let mut moved = match (held.control_mut(), built.control()) {
        (FieldControl::Toggle(held), FieldControl::Toggle(built)) => {
            let differs = held.is_on() != built.is_on();
            held.set_on(built.is_on());
            differs
        }
        (FieldControl::Checkbox(held), FieldControl::Checkbox(built)) => {
            let differs = held.selection() != built.selection();
            held.set_selection(built.selection());
            differs
        }
        (FieldControl::Combo(held), FieldControl::Combo(built)) => {
            if held.choices() != built.choices() {
                return Adopted::Reshaped;
            }
            match built.selected() {
                Some(index) => {
                    let differs = held.selected() != Some(index);
                    held.set_selected(index);
                    differs
                }
                None if held.selected().is_none() => false,
                None => return Adopted::Reshaped,
            }
        }
        (FieldControl::Slider(held), FieldControl::Slider(built)) => {
            let differs = held.value() != built.value();
            held.set_value(built.value());
            differs
        }
        (FieldControl::Button(held), FieldControl::Button(built)) => {
            if held.content() != built.content() || held.role() != built.role() {
                return Adopted::Reshaped;
            }
            false
        }
        // What the reader typed is theirs: an entry built to hold other text
        // is built again rather than overwritten under the caret.
        (FieldControl::Text(held), FieldControl::Text(built)) => {
            if held.text() != built.text() {
                return Adopted::Reshaped;
            }
            false
        }
        // A secret is never re-derived: the entry is its only home.
        (FieldControl::Secret(_), FieldControl::Secret(_)) => false,
        // A reading holds no interaction state, so it is restated whole.
        (
            held @ (FieldControl::Reading(_)
            | FieldControl::Status(_)
            | FieldControl::Unmeasured(_)),
            built @ (FieldControl::Reading(_)
            | FieldControl::Status(_)
            | FieldControl::Unmeasured(_)),
        ) => {
            let differs = *held != *built;
            if differs {
                held.clone_from(built);
            }
            differs
        }
        _ => return Adopted::Reshaped,
    };
    moved |= held.set_description(built.description().map(String::from));
    let (mut state, wanted) = (held.state(), built.state());
    if (state.enabled, state.authority, state.validation)
        != (wanted.enabled, wanted.authority, wanted.validation)
    {
        state.enabled = wanted.enabled;
        state.authority = wanted.authority;
        state.validation = wanted.validation;
        held.set_state(state);
        moved = true;
    }
    if moved {
        Adopted::Moved
    } else {
        Adopted::Same
    }
}
