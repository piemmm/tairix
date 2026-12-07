//! The desktop a window is displayed on, as its session reports it: the
//! screen extent, the UI scale, the four axes of how its theme is drawn —
//! light or dark, contrast, density, and motion — the one double-click
//! interval every surface pairs presses under, the text the user chose, and
//! the rate the desktop composes frames at.
//!
//! These are the facts an application needs before it can lay itself out
//! honestly — how large the screen it will be shown on is, how many
//! physical pixels a logical one is worth, and how the user has asked the
//! desktop to be drawn. All of them belong to the seat's desktop, all are
//! known to the session that composites it, and none describes another
//! principal's data or authorises an action: they are descriptive,
//! seat-scoped, and delivered over the window channel the application
//! already holds ([`crate::window_ipc`]), so learning them needs no
//! capability and opens no new endpoint.
//!
//! The accessibility axes travel with the appearance rather than beside
//! it because they are one decision to a reader and one repaint to an
//! application: a user who turns contrast up has not changed the screen,
//! and an application that learned only half of what changed would draw
//! the other half the way the user just stopped asking for.
//!
//! The record travels in two places, from one definition: an application
//! is answered it by `Connect` — before it opens a window, so its
//! very first frame is the right size, at the right density, in the right
//! colours — and the session *publishes* it on the
//! [`NoticeTopic::Desktop`](crate::notice::NoticeTopic::Desktop) system
//! notice whenever it changes any of it, so an application converges on the
//! change even with no window open.
//!
//! Every decode fails closed: a zero extent, a zero scale, an unknown
//! appearance code, or a dirty reserved byte is refused rather than
//! guessed at.

use crate::driver::display::RefreshRate;
use crate::font_ipc::{FamilyKey, FONT_FAMILY_KEY_LEN};
use crate::le::{put_u16, put_u32, read_u16, read_u32};
use crate::time::Duration64;
use crate::zone::{ZoneName, ZONE_NAME_MAX};
use crate::Errno;

/// Which way round a theme's colours run.
///
/// The vocabulary lives here, in the ABI, because it crosses the window
/// channel: `lib/theme` re-exports this very type rather than restating
/// it, so the byte on the wire and the value a theme carries can never
/// drift apart.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Appearance {
    /// Light foreground on dark surfaces.
    Dark,
    /// Dark foreground on light surfaces. TAIRiX's default.
    #[default]
    Light,
}

/// Wire code of [`Appearance::Dark`]. Zero is deliberately not a valid
/// appearance, so an all-zero frame can never decode as a desktop.
const APPEARANCE_DARK: u8 = 1;
/// Wire code of [`Appearance::Light`].
const APPEARANCE_LIGHT: u8 = 2;

impl Appearance {
    /// This appearance's wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Dark => APPEARANCE_DARK,
            Self::Light => APPEARANCE_LIGHT,
        }
    }

    /// The appearance `code` names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte, including the zero a
    /// blank frame carries.
    pub const fn from_code(code: u8) -> Result<Self, Errno> {
        match code {
            APPEARANCE_DARK => Ok(Self::Dark),
            APPEARANCE_LIGHT => Ok(Self::Light),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Every appearance, in the canonical listing order a chooser offers
    /// them in: the default first.
    pub const ALL: [Self; 2] = [Self::Light, Self::Dark];

    /// The canonical settings-document spelling.
    ///
    /// The desktop's settings document carries this same closed set as
    /// text, so the spelling lives with the value rather than beside each
    /// reader of it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Decode a settings-document spelling; `None` for anything outside
    /// the closed set (case-sensitive — one canonical spelling).
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// How much separation a theme draws between what a control *is* and what
/// is behind it.
///
/// Like [`Appearance`] this vocabulary lives in the ABI because it crosses
/// the window channel: `lib/theme` re-exports it rather than restating it,
/// so the byte on the wire and the value a theme carries cannot drift
/// apart.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Contrast {
    /// The theme's own contrast.
    #[default]
    Normal,
    /// Increased rim, rail and text contrast.
    High,
    /// Monochrome-safe: a semantic role must be told apart by shape, never
    /// by hue alone.
    Monochrome,
}

/// Wire code of [`Contrast::Normal`]. Zero is deliberately no contrast, so
/// an all-zero frame can never decode as a desktop.
const CONTRAST_NORMAL: u8 = 1;
/// Wire code of [`Contrast::High`].
const CONTRAST_HIGH: u8 = 2;
/// Wire code of [`Contrast::Monochrome`].
const CONTRAST_MONOCHROME: u8 = 3;

impl Contrast {
    /// This contrast's wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Normal => CONTRAST_NORMAL,
            Self::High => CONTRAST_HIGH,
            Self::Monochrome => CONTRAST_MONOCHROME,
        }
    }

    /// The contrast `code` names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte, including the zero a blank
    /// frame carries.
    pub const fn from_code(code: u8) -> Result<Self, Errno> {
        match code {
            CONTRAST_NORMAL => Ok(Self::Normal),
            CONTRAST_HIGH => Ok(Self::High),
            CONTRAST_MONOCHROME => Ok(Self::Monochrome),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Every contrast, in the canonical listing order a chooser offers
    /// them in.
    pub const ALL: [Self; 3] = [Self::Normal, Self::High, Self::Monochrome];

    /// The canonical settings-document spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::High => "high",
            Self::Monochrome => "monochrome",
        }
    }

    /// Decode a settings-document spelling; `None` for anything outside
    /// the closed set.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// How much room a theme gives a control: the spacing axis, never the
/// meaning of a state.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Density {
    /// Tables, task lists, sidebars and dense system panels.
    Compact,
    /// Ordinary desktop applications.
    #[default]
    Normal,
    /// Touch-adjacent or distance-viewed surfaces.
    Comfortable,
}

/// Wire code of [`Density::Compact`]. Zero is deliberately no density.
const DENSITY_COMPACT: u8 = 1;
/// Wire code of [`Density::Normal`].
const DENSITY_NORMAL: u8 = 2;
/// Wire code of [`Density::Comfortable`].
const DENSITY_COMFORTABLE: u8 = 3;

impl Density {
    /// This density's wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Compact => DENSITY_COMPACT,
            Self::Normal => DENSITY_NORMAL,
            Self::Comfortable => DENSITY_COMFORTABLE,
        }
    }

    /// The density `code` names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte, including the zero a blank
    /// frame carries.
    pub const fn from_code(code: u8) -> Result<Self, Errno> {
        match code {
            DENSITY_COMPACT => Ok(Self::Compact),
            DENSITY_NORMAL => Ok(Self::Normal),
            DENSITY_COMFORTABLE => Ok(Self::Comfortable),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Every density, in the canonical listing order a chooser offers them
    /// in.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Normal, Self::Comfortable];

    /// The canonical settings-document spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Normal => "normal",
            Self::Comfortable => "comfortable",
        }
    }

    /// Decode a settings-document spelling; `None` for anything outside
    /// the closed set.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// Whether the desktop animates a state change or steps straight to it.
///
/// [`Motion::Reduced`] is not "no feedback": the state still changes
/// visibly, through contrast, rail thickness, shape marks and labels. It is
/// the animation between the two states that goes.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum Motion {
    /// Animated transitions run at the theme's tuned durations.
    #[default]
    Full,
    /// Every animated transition collapses to an immediate state change.
    Reduced,
}

/// Wire code of [`Motion::Full`]. Zero is deliberately no motion policy.
const MOTION_FULL: u8 = 1;
/// Wire code of [`Motion::Reduced`].
const MOTION_REDUCED: u8 = 2;

impl Motion {
    /// This motion policy's wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Full => MOTION_FULL,
            Self::Reduced => MOTION_REDUCED,
        }
    }

    /// The motion policy `code` names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte, including the zero a blank
    /// frame carries.
    pub const fn from_code(code: u8) -> Result<Self, Errno> {
        match code {
            MOTION_FULL => Ok(Self::Full),
            MOTION_REDUCED => Ok(Self::Reduced),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Whether this policy suppresses animated transitions, which is the
    /// form a theme's motion table asks the question in.
    #[must_use]
    pub const fn is_reduced(self) -> bool {
        matches!(self, Self::Reduced)
    }

    /// The policy a reduced-motion flag names, so a theme and the wire have
    /// one conversion rather than each carrying its own.
    #[must_use]
    pub const fn from_reduced(reduced: bool) -> Self {
        if reduced {
            Self::Reduced
        } else {
            Self::Full
        }
    }

    /// Every motion policy, in the canonical listing order a chooser
    /// offers them in.
    pub const ALL: [Self; 2] = [Self::Full, Self::Reduced];

    /// The canonical settings-document spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Reduced => "reduced",
        }
    }

    /// Decode a settings-document spelling; `None` for anything outside
    /// the closed set.
    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// Longest cursor-set name the desktop offers or stores.
///
/// A fixed format bound, not a capacity: a set's name is the directory it
/// occupies in the shipped store *and* the label a chooser draws, so it is
/// held to a length a reply frame and a settings value can both carry
/// outright. A directory whose name exceeds it is refused by the image
/// build rather than shipped as artwork nothing could offer.
pub const CURSOR_SET_NAME_MAX: usize = 32;

/// Most cursor sets the desktop offers.
///
/// A containment bound on a store listing, like the wallpaper catalog's:
/// the sets fit one reply frame, so a chooser learns the whole choice space
/// in one call and no paging exists to get wrong. A store holding more sets
/// than this offers the first this many in name order.
pub const CURSOR_SETS_MAX: usize = 16;

/// The shortest double-click interval a desktop publishes: faster than a
/// hand can press twice deliberately, so a shorter one would make a
/// double-click impossible rather than quick.
pub const DOUBLE_CLICK_MIN: Duration64 = Duration64::from_millis(100);

/// The longest double-click interval a desktop publishes: past it, two
/// separate clicks on one thing would read as one gesture.
pub const DOUBLE_CLICK_MAX: Duration64 = Duration64::from_millis(2_000);

/// The smallest UI scale a desktop draws at, as a percentage of the
/// reference density: a smaller one leaves the desktop unusably tiny.
pub const UI_SCALE_MIN_PERCENT: u32 = 25;

/// The largest UI scale a desktop draws at, as a percentage of the reference
/// density: a larger one risks overflowing physical lengths.
pub const UI_SCALE_MAX_PERCENT: u32 = 800;

/// The double-click interval a desktop publishes until its user chooses
/// another.
pub const DOUBLE_CLICK_DEFAULT: Duration64 = Duration64::from_millis(500);

/// The text a user chose for the desktop, as the session resolved it: the
/// family every interface role is drawn in and the body size, in logical
/// pixels of line box, the whole type ladder derives from.
///
/// The session resolves a choice in points against the font store before it
/// publishes one, so an application applies this as it stands and never
/// converts a size or asks the store anything. The bounds of a usable size
/// belong to the theme's ladder, which holds a size to them, not to the wire.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct DesktopText {
    family: FamilyKey,
    size_px: u16,
}

impl DesktopText {
    /// Body text `size_px` logical pixels tall, drawn in `family`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a zero size, which the wire spells as no
    /// choice at all.
    pub const fn new(family: FamilyKey, size_px: u16) -> Result<Self, Errno> {
        if size_px == 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self { family, size_px })
    }

    /// The family every interface role is drawn in.
    #[must_use]
    pub const fn family(&self) -> FamilyKey {
        self.family
    }

    /// The body size in logical pixels of line box; never zero.
    #[must_use]
    pub const fn size_px(&self) -> u16 {
        self.size_px
    }
}

/// The desktop a window is displayed on.
///
/// Opaque and validated on the way in: a desktop with a zero-sized screen
/// or a zero scale cannot be constructed, so no consumer has to defend
/// against one. The screen is the desktop's own extent, which may be smaller
/// than the output it is resampled onto; the output's extent is carried too,
/// so an application offering a desktop resolution offers what the output
/// can show. The scale is carried as a percentage of the reference
/// density — the number `tairix_geometry::Scale` is spelled in — and the
/// bounds of a *usable* scale belong to that type, not to the wire: the
/// window client resolves the percentage into a `Scale` and refuses a
/// value outside its range.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct DesktopInfo {
    screen_width_px: u32,
    screen_height_px: u32,
    output_width_px: u32,
    output_height_px: u32,
    scale_percent: u16,
    appearance: Appearance,
    contrast: Contrast,
    density: Density,
    motion: Motion,
    double_click: Duration64,
    text: Option<DesktopText>,
    machine_zone: Option<ZoneName>,
    zone: Option<ZoneName>,
    refresh: RefreshRate,
    settings_generation: u32,
    work_width_px: u32,
    work_height_px: u32,
}

/// Byte offset of the double-click interval in an encoded [`DesktopInfo`].
const DOUBLE_CLICK_OFFSET: usize = 16;

/// Byte offset of the text size in an encoded [`DesktopInfo`]; the family
/// follows it.
const TEXT_OFFSET: usize = DOUBLE_CLICK_OFFSET + Duration64::WIRE_LEN;

/// Byte offset of the output's width in an encoded [`DesktopInfo`]; its
/// height follows it.
const OUTPUT_OFFSET: usize = TEXT_OFFSET + TEXT_WIRE_LEN;

/// Byte offset of the machine zone name's length in an encoded
/// [`DesktopInfo`]; the name follows it.
const ZONE_OFFSET: usize = OUTPUT_OFFSET + 8;

/// Byte offset of the clocks' zone name's length in an encoded
/// [`DesktopInfo`]; the name follows it.
const CLOCK_ZONE_OFFSET: usize = ZONE_OFFSET + 1 + ZONE_NAME_MAX;

/// Byte offset of the frame rate in an encoded [`DesktopInfo`].
const REFRESH_OFFSET: usize = CLOCK_ZONE_OFFSET + 1 + ZONE_NAME_MAX;

/// Byte offset of the settings generation in an encoded [`DesktopInfo`].
const SETTINGS_OFFSET: usize = REFRESH_OFFSET + 4;

/// Byte offset of the work area's width in an encoded [`DesktopInfo`]; its
/// height follows it.
const WORK_OFFSET: usize = SETTINGS_OFFSET + 4;

impl DesktopInfo {
    /// Encoded size on the wire: screen width (4), screen height (4),
    /// scale percentage (2), appearance (1), one reserved byte that must be
    /// zero, contrast (1), density (1), motion (1), a second reserved byte
    /// that must be zero, the double-click interval (12), the text size (2)
    /// and the text family (16) — a zero size and an all-zero family where
    /// the user chose none — then the output's width (4) and height (4),
    /// the machine zone's name: its length (1) and [`ZONE_NAME_MAX`] bytes,
    /// zero past it, and all zero where the machine keeps none, the clocks'
    /// zone's name likewise, all zero where the desktop holds no zone store,
    /// the frame rate in millihertz (4), the settings generation (4), and the
    /// work area's width (4) and height (4).
    pub const WIRE_LEN: usize = WORK_OFFSET + 8;

    /// The desktop with a `screen_width_px` × `screen_height_px` screen at
    /// its output's own size, drawn at `scale_percent` of the reference
    /// density in `appearance`, on the theme's own contrast, density and
    /// motion, pairing presses under [`DOUBLE_CLICK_DEFAULT`] and composing
    /// at [`RefreshRate::ASSUMED`].
    ///
    /// [`with_axes`](Self::with_axes) derives the same desktop on other
    /// axes, so a caller that only knows the extent and the appearance —
    /// the great majority — says so rather than restating three defaults.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if either screen dimension or the scale is
    /// zero — a screen no pixel fits on, and a scale that collapses every
    /// length to nothing, are refused rather than propagated.
    pub const fn new(
        screen_width_px: u32,
        screen_height_px: u32,
        scale_percent: u16,
        appearance: Appearance,
    ) -> Result<Self, Errno> {
        if screen_width_px == 0 || screen_height_px == 0 || scale_percent == 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            screen_width_px,
            screen_height_px,
            output_width_px: screen_width_px,
            output_height_px: screen_height_px,
            scale_percent,
            appearance,
            contrast: Contrast::Normal,
            density: Density::Normal,
            motion: Motion::Full,
            double_click: DOUBLE_CLICK_DEFAULT,
            text: None,
            machine_zone: None,
            zone: None,
            refresh: RefreshRate::ASSUMED,
            settings_generation: 0,
            work_width_px: screen_width_px,
            work_height_px: screen_height_px,
        })
    }

    /// The same desktop whose work area — the screen less the taskbar,
    /// where windows are placed and maximised — is `work_width_px` ×
    /// `work_height_px`. Its place on the screen is the desktop's: an
    /// application is told how much room there is, never where it lies.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for a work area of no extent or larger than the
    /// screen on either axis.
    pub const fn with_work_area(
        self,
        work_width_px: u32,
        work_height_px: u32,
    ) -> Result<Self, Errno> {
        if work_width_px == 0
            || work_height_px == 0
            || work_width_px > self.screen_width_px
            || work_height_px > self.screen_height_px
        {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            work_width_px,
            work_height_px,
            ..self
        })
    }

    /// The same desktop resampled onto an `output_width_px` ×
    /// `output_height_px` output.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an output smaller than the screen on either
    /// axis: a desktop is never drawn larger than what shows it.
    pub const fn with_output(
        self,
        output_width_px: u32,
        output_height_px: u32,
    ) -> Result<Self, Errno> {
        if output_width_px < self.screen_width_px || output_height_px < self.screen_height_px {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            output_width_px,
            output_height_px,
            ..self
        })
    }

    /// The same desktop drawing its text as `text` says, or in each theme's
    /// own where it is `None`.
    #[must_use]
    pub const fn with_text(self, text: Option<DesktopText>) -> Self {
        Self { text, ..self }
    }

    /// The same desktop on a machine that keeps `zone` as its own, or none.
    #[must_use]
    pub const fn with_machine_zone(self, zone: Option<ZoneName>) -> Self {
        Self {
            machine_zone: zone,
            ..self
        }
    }

    /// The same desktop with its clocks reading `zone`, or none.
    #[must_use]
    pub const fn with_zone(self, zone: Option<ZoneName>) -> Self {
        Self { zone, ..self }
    }

    /// The same desktop composing a frame each period of `refresh`.
    #[must_use]
    pub const fn with_refresh(self, refresh: RefreshRate) -> Self {
        Self { refresh, ..self }
    }

    /// The same desktop whose settings document is at `generation`.
    #[must_use]
    pub const fn with_settings_generation(self, generation: u32) -> Self {
        Self {
            settings_generation: generation,
            ..self
        }
    }

    /// The same desktop pairing presses under `interval`.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an interval outside
    /// [`DOUBLE_CLICK_MIN`]`..=`[`DOUBLE_CLICK_MAX`].
    pub fn with_double_click(self, interval: Duration64) -> Result<Self, Errno> {
        if interval < DOUBLE_CLICK_MIN || interval > DOUBLE_CLICK_MAX {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            double_click: interval,
            ..self
        })
    }

    /// The same desktop drawn on `contrast`, `density` and `motion`.
    #[must_use]
    pub const fn with_axes(self, contrast: Contrast, density: Density, motion: Motion) -> Self {
        Self {
            contrast,
            density,
            motion,
            ..self
        }
    }

    /// The screen's width in physical pixels; never zero.
    #[must_use]
    pub const fn screen_width_px(&self) -> u32 {
        self.screen_width_px
    }

    /// The screen's height in physical pixels; never zero.
    #[must_use]
    pub const fn screen_height_px(&self) -> u32 {
        self.screen_height_px
    }

    /// The work area's width in physical pixels; never zero, never more than
    /// the screen's.
    #[must_use]
    pub const fn work_width_px(&self) -> u32 {
        self.work_width_px
    }

    /// The work area's height in physical pixels; never zero, never more
    /// than the screen's.
    #[must_use]
    pub const fn work_height_px(&self) -> u32 {
        self.work_height_px
    }

    /// The output's width in physical pixels; never less than the screen's.
    #[must_use]
    pub const fn output_width_px(&self) -> u32 {
        self.output_width_px
    }

    /// The output's height in physical pixels; never less than the screen's.
    #[must_use]
    pub const fn output_height_px(&self) -> u32 {
        self.output_height_px
    }

    /// The desktop UI scale, as a percentage of the reference density;
    /// never zero.
    #[must_use]
    pub const fn scale_percent(&self) -> u16 {
        self.scale_percent
    }

    /// Which way round the active theme's colours run.
    #[must_use]
    pub const fn appearance(&self) -> Appearance {
        self.appearance
    }

    /// How much separation the desktop draws around a control.
    #[must_use]
    pub const fn contrast(&self) -> Contrast {
        self.contrast
    }

    /// How much room the desktop gives a control.
    #[must_use]
    pub const fn density(&self) -> Density {
        self.density
    }

    /// Whether the desktop animates a state change.
    #[must_use]
    pub const fn motion(&self) -> Motion {
        self.motion
    }

    /// The longest two presses on one thing may be apart and still be one
    /// double-click; within [`DOUBLE_CLICK_MIN`]`..=`[`DOUBLE_CLICK_MAX`].
    #[must_use]
    pub const fn double_click(&self) -> Duration64 {
        self.double_click
    }

    /// The text the user chose, or `None` where each theme draws its own.
    #[must_use]
    pub const fn text(&self) -> Option<DesktopText> {
        self.text
    }

    /// The machine's own time zone, which a reader who chose none reads
    /// before the zone store's default; `None` where the machine keeps none.
    #[must_use]
    pub const fn machine_zone(&self) -> Option<ZoneName> {
        self.machine_zone
    }

    /// The time zone the desktop's clocks read — the user's choice, else
    /// the machine's, else the zone store's default — so an application
    /// shows the local time the desktop shows; `None` where the desktop holds
    /// no zone store.
    #[must_use]
    pub const fn zone(&self) -> Option<ZoneName> {
        self.zone
    }

    /// The rate the desktop composes frames at: its output's own, or
    /// [`RefreshRate::ASSUMED`] where the output states none. A frame
    /// presented faster than this is one the user never sees.
    #[must_use]
    pub const fn refresh(&self) -> RefreshRate {
        self.refresh
    }

    /// Which publication of the settings an application keeps in the
    /// desktop's document is in effect: it moves when the session publishes a
    /// change to them, so that application reads them again.
    #[must_use]
    pub const fn settings_generation(&self) -> u32 {
        self.settings_generation
    }

    /// Encode `self` little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        self.write_to(&mut out);
        out
    }

    /// Write `self` into the `WIRE_LEN` bytes of `out` starting at `at`,
    /// so a larger frame can carry the record inline without a second
    /// encoding of the same fields.
    ///
    /// Writes nothing if `out` is too short for the record at `at`; the
    /// callers in this crate are fixed-width frames sized to hold it.
    pub fn write_to_at(&self, out: &mut [u8], at: usize) {
        let Some(slot) = at
            .checked_add(Self::WIRE_LEN)
            .and_then(|end| out.get_mut(at..end))
        else {
            return;
        };
        let mut record = [0u8; Self::WIRE_LEN];
        self.write_to(&mut record);
        slot.copy_from_slice(&record);
    }

    /// Fill exactly one encoded record.
    fn write_to(&self, out: &mut [u8; Self::WIRE_LEN]) {
        put_u32(out, 0, self.screen_width_px);
        put_u32(out, 4, self.screen_height_px);
        put_u16(out, 8, self.scale_percent);
        out[10] = self.appearance.code();
        out[12] = self.contrast.code();
        out[13] = self.density.code();
        out[14] = self.motion.code();
        out[DOUBLE_CLICK_OFFSET..TEXT_OFFSET].copy_from_slice(&self.double_click.to_le_bytes());
        encode_text(self.text, &mut out[TEXT_OFFSET..OUTPUT_OFFSET]);
        put_u32(out, OUTPUT_OFFSET, self.output_width_px);
        put_u32(out, OUTPUT_OFFSET + 4, self.output_height_px);
        for (zone, at) in [
            (self.machine_zone, ZONE_OFFSET),
            (self.zone, CLOCK_ZONE_OFFSET),
        ] {
            if let Some(zone) = zone {
                let (len, name) = zone.wire();
                out[at] = len;
                out[at + 1..at + 1 + ZONE_NAME_MAX].copy_from_slice(name);
            }
        }
        put_u32(out, REFRESH_OFFSET, self.refresh.mhz());
        put_u32(out, SETTINGS_OFFSET, self.settings_generation);
        put_u32(out, WORK_OFFSET, self.work_width_px);
        put_u32(out, WORK_OFFSET + 4, self.work_height_px);
    }

    /// Decode the record occupying the `WIRE_LEN` bytes of `bytes` from
    /// `at`.
    ///
    /// # Errors
    ///
    /// * [`Errno::BufferTooSmall`] — `bytes` does not hold a whole record
    ///   at `at`.
    /// * [`Errno::OutOfRange`] — a zero extent, a zero scale, an
    ///   appearance code this version does not define, a double-click
    ///   interval outside its bounds, an output smaller than the screen, a
    ///   frame rate outside [`RefreshRate::MIN_MHZ`]`..=`[`RefreshRate::MAX_MHZ`],
    ///   or a work area of no extent or larger than the screen.
    /// * [`Errno::TimestampOutOfRange`] — a double-click interval whose
    ///   nanosecond field is not canonical.
    /// * [`Errno::BadMagic`] — either reserved byte is not zero, a family is
    ///   carried with no size, or a byte past the zone's name is not zero
    ///   (wire corruption or a smuggled field, never silently ignored).
    /// * [`Errno::OutOfRange`] also for a zone name without one's shape.
    pub fn from_bytes_at(bytes: &[u8], at: usize) -> Result<Self, Errno> {
        let Some(record) = at
            .checked_add(Self::WIRE_LEN)
            .and_then(|end| bytes.get(at..end))
        else {
            return Err(Errno::BufferTooSmall);
        };
        if record[11] != 0 || record[15] != 0 {
            return Err(Errno::BadMagic);
        }
        let desktop = Self::new(
            read_u32(record, 0),
            read_u32(record, 4),
            read_u16(record, 8),
            Appearance::from_code(record[10])?,
        )?
        .with_axes(
            Contrast::from_code(record[12])?,
            Density::from_code(record[13])?,
            Motion::from_code(record[14])?,
        )
        .with_double_click(Duration64::from_bytes(
            &record[DOUBLE_CLICK_OFFSET..TEXT_OFFSET],
        )?)?
        .with_output(
            read_u32(record, OUTPUT_OFFSET),
            read_u32(record, OUTPUT_OFFSET + 4),
        )?
        .with_work_area(
            read_u32(record, WORK_OFFSET),
            read_u32(record, WORK_OFFSET + 4),
        )?;
        let refresh =
            RefreshRate::from_mhz(read_u32(record, REFRESH_OFFSET)).ok_or(Errno::OutOfRange)?;
        let zone_at =
            |at: usize| ZoneName::from_wire(record[at], &record[at + 1..at + 1 + ZONE_NAME_MAX]);
        Ok(desktop
            .with_text(decode_text(&record[TEXT_OFFSET..OUTPUT_OFFSET])?)
            .with_machine_zone(zone_at(ZONE_OFFSET)?)
            .with_zone(zone_at(CLOCK_ZONE_OFFSET)?)
            .with_refresh(refresh)
            .with_settings_generation(read_u32(record, SETTINGS_OFFSET)))
    }

    /// Decode a record that occupies the whole of `bytes`.
    ///
    /// # Errors
    ///
    /// As [`from_bytes_at`](Self::from_bytes_at).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        Self::from_bytes_at(bytes, 0)
    }
}

/// The encoded length of an optional [`DesktopText`]: its size, then its
/// family.
pub(crate) const TEXT_WIRE_LEN: usize = 2 + FONT_FAMILY_KEY_LEN;

/// Write `text` into `field`, [`TEXT_WIRE_LEN`] bytes the caller has zeroed;
/// no choice is all zeroes.
pub(crate) fn encode_text(text: Option<DesktopText>, field: &mut [u8]) {
    if let Some(text) = text {
        put_u16(field, 0, text.size_px);
        field[2..TEXT_WIRE_LEN].copy_from_slice(&text.family.to_wire());
    }
}

/// The text the [`TEXT_WIRE_LEN`] bytes of `field` carry.
pub(crate) fn decode_text(field: &[u8]) -> Result<Option<DesktopText>, Errno> {
    let size_px = read_u16(field, 0);
    let mut family = [0u8; FONT_FAMILY_KEY_LEN];
    family.copy_from_slice(&field[2..2 + FONT_FAMILY_KEY_LEN]);
    if size_px == 0 {
        return if family.iter().all(|&byte| byte == 0) {
            Ok(None)
        } else {
            Err(Errno::BadMagic)
        };
    }
    DesktopText::new(FamilyKey::from_wire(family)?, size_px).map(Some)
}

#[cfg(test)]
mod tests {
    use super::{
        Appearance, Contrast, Density, DesktopInfo, DesktopText, Motion, CLOCK_ZONE_OFFSET,
        DOUBLE_CLICK_DEFAULT, DOUBLE_CLICK_MAX, DOUBLE_CLICK_MIN, DOUBLE_CLICK_OFFSET,
        OUTPUT_OFFSET, REFRESH_OFFSET, SETTINGS_OFFSET, TEXT_OFFSET, WORK_OFFSET, ZONE_OFFSET,
    };
    use crate::driver::display::RefreshRate;
    use crate::font_ipc::FamilyKey;
    use crate::time::Duration64;
    use crate::zone::ZoneName;
    use crate::Errno;

    /// A desktop for the tests to round-trip.
    fn desktop() -> DesktopInfo {
        match DesktopInfo::new(1920, 1080, 150, Appearance::Light) {
            Ok(info) => info,
            Err(_) => unreachable!("a 1920x1080 screen at 150% is in range"),
        }
    }

    #[test]
    fn a_desktop_round_trips_through_the_wire() {
        let info = desktop();
        assert_eq!(DesktopInfo::from_bytes(&info.to_le_bytes()), Ok(info));
        assert_eq!(info.screen_width_px(), 1920);
        assert_eq!(info.screen_height_px(), 1080);
        assert_eq!(info.scale_percent(), 150);
        assert_eq!(info.appearance(), Appearance::Light);
        assert_eq!(info.contrast(), Contrast::Normal);
        assert_eq!(info.density(), Density::Normal);
        assert_eq!(info.motion(), Motion::Full);
        assert_eq!(info.double_click(), DOUBLE_CLICK_DEFAULT);
    }

    #[test]
    fn the_double_click_interval_round_trips_within_its_bounds() {
        for interval in [
            DOUBLE_CLICK_MIN,
            Duration64::from_millis(750),
            DOUBLE_CLICK_MAX,
        ] {
            let info = desktop().with_double_click(interval).expect("in bounds");
            assert_eq!(info.double_click(), interval);
            assert_eq!(DesktopInfo::from_bytes(&info.to_le_bytes()), Ok(info));
        }
        for outside in [
            Duration64::ZERO,
            Duration64::from_millis(99),
            Duration64::from_millis(2_001),
        ] {
            assert_eq!(desktop().with_double_click(outside), Err(Errno::OutOfRange));
        }
    }

    #[test]
    fn a_double_click_interval_outside_its_bounds_is_refused_on_decode() {
        let mut bytes = desktop().to_le_bytes();
        bytes[DOUBLE_CLICK_OFFSET..TEXT_OFFSET].copy_from_slice(&Duration64::ZERO.to_le_bytes());
        assert_eq!(DesktopInfo::from_bytes(&bytes), Err(Errno::OutOfRange));
        let mut uncanonical = desktop().to_le_bytes();
        uncanonical[DOUBLE_CLICK_OFFSET + 8..TEXT_OFFSET].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            DesktopInfo::from_bytes(&uncanonical),
            Err(Errno::TimestampOutOfRange)
        );
    }

    #[test]
    fn the_accessibility_axes_round_trip_through_the_wire() {
        let info = desktop().with_axes(Contrast::Monochrome, Density::Compact, Motion::Reduced);
        let back = DesktopInfo::from_bytes(&info.to_le_bytes());
        assert_eq!(back, Ok(info));
        assert_eq!(info.contrast(), Contrast::Monochrome);
        assert_eq!(info.density(), Density::Compact);
        assert_eq!(info.motion(), Motion::Reduced);
        // The axes are the only thing that moved: a desktop that differs
        // only in how it is drawn still describes the same screen.
        assert_eq!(info.screen_width_px(), desktop().screen_width_px());
        assert_eq!(info.appearance(), desktop().appearance());
    }

    #[test]
    fn the_text_choice_round_trips_and_its_absence_is_all_zero() {
        assert_eq!(desktop().text(), None);
        let bytes = desktop().to_le_bytes();
        assert!(bytes[TEXT_OFFSET..OUTPUT_OFFSET]
            .iter()
            .all(|&byte| byte == 0));
        let family = FamilyKey::new("noto-serif").expect("a well-formed key");
        let text = DesktopText::new(family, 18).expect("a non-zero size");
        let info = desktop().with_text(Some(text));
        assert_eq!(DesktopInfo::from_bytes(&info.to_le_bytes()), Ok(info));
        assert_eq!(
            info.text().map(|t| (t.family(), t.size_px())),
            Some((family, 18))
        );
        assert_eq!(DesktopText::new(family, 0), Err(Errno::OutOfRange));
    }

    #[test]
    fn a_malformed_text_choice_is_refused_on_decode() {
        let family = FamilyKey::new("inter").expect("a well-formed key");
        let info = desktop().with_text(Some(DesktopText::new(family, 16).expect("non-zero")));
        // A family with no size is a smuggled field, not an absent choice.
        let mut sizeless = info.to_le_bytes();
        sizeless[TEXT_OFFSET..TEXT_OFFSET + 2].fill(0);
        assert_eq!(DesktopInfo::from_bytes(&sizeless), Err(Errno::BadMagic));
        let mut bad_family = info.to_le_bytes();
        bad_family[TEXT_OFFSET + 2] = b'/';
        assert_eq!(DesktopInfo::from_bytes(&bad_family), Err(Errno::OutOfRange));
        let mut nameless = info.to_le_bytes();
        nameless[TEXT_OFFSET + 2..OUTPUT_OFFSET].fill(0);
        assert_eq!(DesktopInfo::from_bytes(&nameless), Err(Errno::OutOfRange));
    }

    #[test]
    fn the_machine_zone_round_trips_and_its_absence_is_all_zero() {
        assert_eq!(desktop().machine_zone(), None);
        assert!(desktop().to_le_bytes()[ZONE_OFFSET..CLOCK_ZONE_OFFSET]
            .iter()
            .all(|&byte| byte == 0));
        let paris = ZoneName::new("Europe/Paris").expect("a zone name");
        let info = desktop().with_machine_zone(Some(paris));
        assert_eq!(DesktopInfo::from_bytes(&info.to_le_bytes()), Ok(info));
        assert_eq!(info.machine_zone(), Some(paris));
        assert_eq!(info.zone(), None, "the clocks' own is apart");
        assert_eq!(paris.as_str(), "Europe/Paris");
    }

    #[test]
    fn the_clocks_zone_round_trips_beside_the_machine_s() {
        assert!(desktop().to_le_bytes()[CLOCK_ZONE_OFFSET..REFRESH_OFFSET]
            .iter()
            .all(|&byte| byte == 0));
        let paris = ZoneName::new("Europe/Paris").expect("a zone name");
        let tokyo = ZoneName::new("Asia/Tokyo").expect("a zone name");
        let info = desktop()
            .with_machine_zone(Some(paris))
            .with_zone(Some(tokyo));
        assert_eq!(DesktopInfo::from_bytes(&info.to_le_bytes()), Ok(info));
        assert_eq!(
            (info.machine_zone(), info.zone()),
            (Some(paris), Some(tokyo))
        );
        let mut misshapen = info.to_le_bytes();
        misshapen[CLOCK_ZONE_OFFSET + 1] = b' ';
        assert_eq!(DesktopInfo::from_bytes(&misshapen), Err(Errno::OutOfRange));
        let mut trailing = desktop().with_zone(Some(tokyo)).to_le_bytes();
        trailing[REFRESH_OFFSET - 1] = b'x';
        assert_eq!(DesktopInfo::from_bytes(&trailing), Err(Errno::BadMagic));
    }

    #[test]
    fn a_malformed_machine_zone_is_refused_on_decode() {
        let paris = ZoneName::new("Europe/Paris").expect("a zone name");
        let bytes = desktop().with_machine_zone(Some(paris)).to_le_bytes();
        let mut trailing = bytes;
        trailing[CLOCK_ZONE_OFFSET - 1] = b'x';
        assert_eq!(DesktopInfo::from_bytes(&trailing), Err(Errno::BadMagic));
        let mut misshapen = bytes;
        misshapen[ZONE_OFFSET + 1] = b' ';
        assert_eq!(DesktopInfo::from_bytes(&misshapen), Err(Errno::OutOfRange));
        let mut overlong = bytes;
        overlong[ZONE_OFFSET] = u8::MAX;
        assert_eq!(DesktopInfo::from_bytes(&overlong), Err(Errno::OutOfRange));
        let mut nameless = bytes;
        nameless[ZONE_OFFSET] = 0;
        assert_eq!(
            DesktopInfo::from_bytes(&nameless),
            Err(Errno::BadMagic),
            "a name with no length is a smuggled field"
        );
    }

    #[test]
    fn the_output_round_trips_and_is_never_smaller_than_the_screen() {
        assert_eq!(
            (desktop().output_width_px(), desktop().output_height_px()),
            (1920, 1080),
            "a desktop is at its output's own size unless it says otherwise"
        );
        let resampled = DesktopInfo::new(1280, 720, 100, Appearance::Dark)
            .and_then(|info| info.with_output(1920, 1080))
            .expect("an output larger than the desktop");
        assert_eq!(
            DesktopInfo::from_bytes(&resampled.to_le_bytes()),
            Ok(resampled)
        );
        assert_eq!(desktop().with_output(1919, 1080), Err(Errno::OutOfRange));
        assert_eq!(desktop().with_output(1920, 0), Err(Errno::OutOfRange));
        let mut shrunk = resampled.to_le_bytes();
        shrunk[OUTPUT_OFFSET..OUTPUT_OFFSET + 4].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(DesktopInfo::from_bytes(&shrunk), Err(Errno::OutOfRange));
    }

    #[test]
    fn the_work_area_round_trips_and_is_never_empty_or_larger_than_the_screen() {
        assert_eq!(
            (desktop().work_width_px(), desktop().work_height_px()),
            (1920, 1080),
            "the whole screen until the desktop says otherwise"
        );
        let barred = desktop().with_work_area(1920, 1032).expect("a work area");
        assert_eq!(barred.work_height_px(), 1032);
        assert_eq!(DesktopInfo::from_bytes(&barred.to_le_bytes()), Ok(barred));
        for (width, height) in [(0, 1080), (1920, 0), (1921, 1080), (1920, 1081)] {
            assert_eq!(
                desktop().with_work_area(width, height),
                Err(Errno::OutOfRange),
                "{width} by {height}"
            );
            let mut bytes = desktop().to_le_bytes();
            bytes[WORK_OFFSET..WORK_OFFSET + 4].copy_from_slice(&width.to_le_bytes());
            bytes[WORK_OFFSET + 4..WORK_OFFSET + 8].copy_from_slice(&height.to_le_bytes());
            assert_eq!(DesktopInfo::from_bytes(&bytes), Err(Errno::OutOfRange));
        }
    }

    #[test]
    fn the_frame_rate_round_trips_and_is_assumed_until_stated() {
        assert_eq!(desktop().refresh(), RefreshRate::ASSUMED);
        for mhz in [RefreshRate::MIN_MHZ, 59_940, 144_000, RefreshRate::MAX_MHZ] {
            let rate = RefreshRate::from_mhz(mhz).expect("in bounds");
            let info = desktop().with_refresh(rate);
            assert_eq!(info.refresh(), rate);
            assert_eq!(DesktopInfo::from_bytes(&info.to_le_bytes()), Ok(info));
        }
    }

    #[test]
    fn a_frame_rate_outside_its_bounds_is_refused_on_decode() {
        for mhz in [
            0,
            RefreshRate::MIN_MHZ - 1,
            RefreshRate::MAX_MHZ + 1,
            u32::MAX,
        ] {
            let mut bytes = desktop().to_le_bytes();
            bytes[REFRESH_OFFSET..SETTINGS_OFFSET].copy_from_slice(&mhz.to_le_bytes());
            assert_eq!(
                DesktopInfo::from_bytes(&bytes),
                Err(Errno::OutOfRange),
                "{mhz}"
            );
        }
    }

    #[test]
    fn the_settings_generation_round_trips_and_starts_at_zero() {
        assert_eq!(desktop().settings_generation(), 0);
        for generation in [1, 7, u32::MAX] {
            let info = desktop().with_settings_generation(generation);
            assert_eq!(info.settings_generation(), generation);
            assert_eq!(DesktopInfo::from_bytes(&info.to_le_bytes()), Ok(info));
        }
    }

    #[test]
    fn a_record_round_trips_inside_a_larger_frame() {
        let info = desktop();
        let mut frame = [0xAAu8; DesktopInfo::WIRE_LEN + 8];
        info.write_to_at(&mut frame, 4);
        assert_eq!(DesktopInfo::from_bytes_at(&frame, 4), Ok(info));
        // The record wrote only its own bytes: the surrounding frame is
        // untouched, so a caller's other fields cannot be clobbered.
        assert_eq!(&frame[..4], &[0xAA; 4]);
        assert_eq!(&frame[4 + DesktopInfo::WIRE_LEN..], &[0xAA; 4]);
    }

    #[test]
    fn write_to_at_writes_nothing_when_the_frame_is_too_short() {
        let mut frame = [0xAAu8; DesktopInfo::WIRE_LEN];
        desktop().write_to_at(&mut frame, 1);
        assert_eq!(frame, [0xAA; DesktopInfo::WIRE_LEN]);
    }

    /// An offset at the end of the address space is short of a record rather
    /// than an overflow.
    #[test]
    fn an_offset_past_every_frame_reads_and_writes_nothing() {
        let mut frame = [0xAAu8; DesktopInfo::WIRE_LEN];
        desktop().write_to_at(&mut frame, usize::MAX);
        assert_eq!(frame, [0xAA; DesktopInfo::WIRE_LEN]);
        assert_eq!(
            DesktopInfo::from_bytes_at(&frame, usize::MAX),
            Err(Errno::BufferTooSmall)
        );
    }

    #[test]
    fn an_impossible_desktop_cannot_be_constructed() {
        assert_eq!(
            DesktopInfo::new(0, 1080, 100, Appearance::Dark),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            DesktopInfo::new(1920, 0, 100, Appearance::Dark),
            Err(Errno::OutOfRange)
        );
        assert_eq!(
            DesktopInfo::new(1920, 1080, 0, Appearance::Dark),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn decoding_fails_closed() {
        let good = desktop().to_le_bytes();
        assert_eq!(
            DesktopInfo::from_bytes(&good[..DesktopInfo::WIRE_LEN - 1]),
            Err(Errno::BufferTooSmall)
        );

        // A blank frame is not a desktop: zero is no appearance.
        assert_eq!(
            DesktopInfo::from_bytes(&[0u8; DesktopInfo::WIRE_LEN]),
            Err(Errno::OutOfRange)
        );

        let mut reserved = good;
        reserved[11] = 1;
        assert_eq!(DesktopInfo::from_bytes(&reserved), Err(Errno::BadMagic));

        let mut reserved_tail = good;
        reserved_tail[15] = 1;
        assert_eq!(
            DesktopInfo::from_bytes(&reserved_tail),
            Err(Errno::BadMagic)
        );

        let mut appearance = good;
        appearance[10] = 3;
        assert_eq!(DesktopInfo::from_bytes(&appearance), Err(Errno::OutOfRange));

        // Each axis is decoded, so an unknown one is refused rather than
        // drawn as the default the user did not ask for.
        for slot in [12usize, 13, 14] {
            let mut axis = good;
            axis[slot] = 9;
            assert_eq!(DesktopInfo::from_bytes(&axis), Err(Errno::OutOfRange));
        }

        let mut width = good;
        width[..4].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(DesktopInfo::from_bytes(&width), Err(Errno::OutOfRange));

        let mut scale = good;
        scale[8..10].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(DesktopInfo::from_bytes(&scale), Err(Errno::OutOfRange));
    }

    #[test]
    fn every_appearance_code_round_trips_and_zero_is_none() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            assert_eq!(Appearance::from_code(appearance.code()), Ok(appearance));
        }
        assert_eq!(Appearance::from_code(0), Err(Errno::OutOfRange));
        assert_ne!(Appearance::Dark.code(), Appearance::Light.code());
    }

    #[test]
    fn every_axis_code_round_trips_and_zero_is_none() {
        for contrast in [Contrast::Normal, Contrast::High, Contrast::Monochrome] {
            assert_eq!(Contrast::from_code(contrast.code()), Ok(contrast));
        }
        for density in [Density::Compact, Density::Normal, Density::Comfortable] {
            assert_eq!(Density::from_code(density.code()), Ok(density));
        }
        for motion in [Motion::Full, Motion::Reduced] {
            assert_eq!(Motion::from_code(motion.code()), Ok(motion));
            assert_eq!(Motion::from_reduced(motion.is_reduced()), motion);
        }
        assert_eq!(Contrast::from_code(0), Err(Errno::OutOfRange));
        assert_eq!(Density::from_code(0), Err(Errno::OutOfRange));
        assert_eq!(Motion::from_code(0), Err(Errno::OutOfRange));
    }

    #[test]
    fn every_axis_spelling_round_trips_and_is_distinct() {
        // One spelling per value, and no two values sharing one, or a
        // settings document could name a desktop that is two things at
        // once.
        for appearance in Appearance::ALL {
            assert_eq!(
                Appearance::from_value(appearance.as_str()),
                Some(appearance)
            );
        }
        for contrast in Contrast::ALL {
            assert_eq!(Contrast::from_value(contrast.as_str()), Some(contrast));
        }
        for density in Density::ALL {
            assert_eq!(Density::from_value(density.as_str()), Some(density));
        }
        for motion in Motion::ALL {
            assert_eq!(Motion::from_value(motion.as_str()), Some(motion));
        }
        assert_eq!(Appearance::from_value("Dark"), None);
        assert_eq!(Contrast::from_value(""), None);
        assert_eq!(Density::from_value("dense"), None);
        assert_eq!(Motion::from_value("none"), None);
        // `normal` is a value of two different axes and must stay each
        // axis's own: a document key decides which set is read.
        assert_eq!(Contrast::from_value("normal"), Some(Contrast::Normal));
        assert_eq!(Density::from_value("normal"), Some(Density::Normal));
    }
}
