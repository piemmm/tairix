//! What a session is started with beside its memory
//! (`plans/RISCOS-EMULATOR.md` §15.3): the real time in RISC OS's measure,
//! the zone the desktop's clocks read, where its store holds it, and the
//! desktop its Wimp sees.

use alloc::format;
use alloc::string::String;
use core::fmt;

use tairix_abi::time::Time64;
use tairix_abi::Errno;
use tairix_controls::{WindowFrame, WindowFurnitureState};
use tairix_geometry::{Scale, REFERENCE_DPI};
use tairix_image::OS_UNITS_PER_INCH;
use tairix_riscos_kernel::clock::CENTISECOND_NS;
use tairix_riscos_kernel::desktop::wimp::BAR_HEIGHT;
use tairix_riscos_kernel::desktop::{DesktopScreen, Furniture};
use tairix_riscos_kernel::os::UNIX_EPOCH;
use tairix_riscos_session::protocol::{Zoned, SCREEN_MOST, ZONE_STORE_MOST};
use tairix_theme::Theme;

/// Why a zone store cannot start sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfit {
    /// It is larger than a session's start carries.
    TooLarge,
    /// It is not a zone store.
    NotAStore,
}

impl fmt::Display for Unfit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(
                f,
                "it is larger than the {ZONE_STORE_MOST} bytes a session's start carries"
            ),
            Self::NotAStore => f.write_str("it is not a zone store"),
        }
    }
}

/// Whether `read`, a zone store read to at most one byte past
/// [`ZONE_STORE_MOST`], can start sessions: whole, so a store cut short is
/// never parsed, and a zone store.
///
/// # Errors
///
/// Why it cannot.
pub fn fit(read: &[u8]) -> Result<(), Unfit> {
    if read.len() > ZONE_STORE_MOST {
        return Err(Unfit::TooLarge);
    }
    tairix_tz::ZoneInfo::parse(read).map_err(|_| Unfit::NotAStore)?;
    Ok(())
}

/// What the user is told when the zone store cannot be had for `why`.
#[must_use]
pub fn unread(why: impl fmt::Display) -> String {
    format!("the time zones could not be read ({why}): sessions keep UTC")
}

/// The zone store's grant, as the desktop answered the ask for it.
///
/// # Errors
///
/// What the user is told where the desktop refused it.
pub fn granted(answer: Result<u64, Errno>) -> Result<u64, String> {
    answer.map_err(|err| unread(format_args!("the desktop refused them ({err})")))
}

/// `time` as RISC OS reads the real time: centiseconds since 1900, UTC;
/// held to nought for a time before 1900.
#[must_use]
pub fn real_time(time: Time64) -> u64 {
    let centiseconds = i128::from(time.secs()) * 100
        + i128::from(u64::from(time.subsec_nanos()) / CENTISECOND_NS)
        + i128::from(UNIX_EPOCH);
    u64::try_from(centiseconds.max(0)).unwrap_or(u64::MAX)
}

/// The zone `name` of `store`, where both are known and the store holds the
/// zone: otherwise none, and the session reads UTC.
#[must_use]
pub fn zone<'a>(store: Option<&'a [u8]>, name: Option<&'a str>) -> Option<Zoned<'a>> {
    let (store, name) = (store?, name?);
    let info = tairix_tz::ZoneInfo::parse(store).ok()?;
    info.zone(name)?;
    Some(Zoned { store, name })
}

/// The desktop a session's Wimp sees on a work area `work` pixels across
/// and down, at `scale` under `theme`: the work area over the room of RISC
/// OS's icon bar, which its programs keep clear of as they do the bar they
/// know; the eigen factor whose OS unit is nearest its nominal size; and, as
/// each window's furniture, the window manager's frame with its root-viewport
/// scroll bars.
#[must_use]
pub fn desktop_screen((width, height): (u32, u32), scale: Scale, theme: &Theme) -> DesktopScreen {
    let eig = eig_at(scale);
    let os_units = |pixels: u32| pixels.saturating_mul(1 << eig).min(Furniture::MOST);
    let frame = WindowFrame::new(WindowFurnitureState {
        movable: true,
        resizable: true,
        ..WindowFurnitureState::default()
    })
    .insets(scale, theme);
    let bar = tairix_controls::ScrollBar::breadth(scale, theme);
    let shown = |pixels: u32| pixels.clamp(1, SCREEN_MOST);
    let foot = BAR_HEIGHT.unsigned_abs().div_ceil(1 << eig);
    let height = shown(shown(height).saturating_add(foot));
    DesktopScreen {
        width: shown(width),
        height,
        bar: foot.min(height - 1),
        eig,
        furniture: Furniture {
            title: os_units(frame.top),
            vertical_bar: os_units(frame.right.saturating_add(bar)),
            horizontal_bar: os_units(frame.bottom.saturating_add(bar)),
            border: os_units(frame.left),
        },
    }
}

/// The eigen factor whose OS unit is nearest its nominal size at `scale`,
/// as a ratio: the base-two logarithm of the nominal units a pixel spans,
/// rounded, compared squared so no root is taken.
fn eig_at(scale: Scale) -> u32 {
    let nominal = u64::from(OS_UNITS_PER_INCH) * 100;
    let pixel = u64::from(REFERENCE_DPI) * u64::from(scale.percent());
    let mut eig = 0;
    while eig < DesktopScreen::EIG_MOST && nominal * nominal >= (pixel * pixel) << (2 * eig + 1) {
        eig += 1;
    }
    eig
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use super::*;

    #[test]
    fn the_real_time_is_centiseconds_since_1900() {
        let unix = Time64::new(0, 0).unwrap();
        assert_eq!(real_time(unix), UNIX_EPOCH);
        let later = Time64::new(86_400, 990_000_000).unwrap();
        assert_eq!(real_time(later), UNIX_EPOCH + 8_640_099);
        let early = Time64::new(-(UNIX_EPOCH / 100).cast_signed() - 1, 0).unwrap();
        assert_eq!(real_time(early), 0, "held to 1900");
    }

    #[test]
    fn the_zone_goes_only_where_its_store_holds_it() {
        let store = tairix_tz::testkit::store();
        let name = String::from("Europe/London");
        let zoned = zone(Some(&store), Some(&name)).unwrap();
        assert_eq!(zoned.name, "Europe/London");
        assert!(zone(Some(&store), Some("Atlantis/Capital")).is_none());
        assert!(zone(None, Some(&name)).is_none(), "no store: UTC");
        assert!(zone(Some(&store), None).is_none(), "no zone named");
        assert!(zone(Some(b"not a store"), Some(&name)).is_none());
    }

    fn at(percent: u32) -> Scale {
        Scale::from_percent(percent).unwrap()
    }

    #[test]
    fn the_eigen_factor_brings_an_os_unit_nearest_its_nominal_size() {
        assert_eq!(eig_at(Scale::ONE), 1, "the reference scale");
        assert_eq!(eig_at(at(200)), 0, "double it");
        assert_eq!(eig_at(at(800)), 0);
        // A pixel spans 180 / 96 / scale nominal units: two units and one
        // are equally near, as ratios, at a span of root two, 132.6%.
        assert_eq!(eig_at(at(132)), 1);
        assert_eq!(eig_at(at(133)), 0);
        assert_eq!(eig_at(at(66)), 2, "four units nearer below 66.3%");
        assert_eq!(eig_at(at(67)), 1);
        assert_eq!(
            eig_at(at(Scale::MIN_PERCENT)),
            DesktopScreen::EIG_MOST,
            "eight units would be nearer at a quarter, but a pixel is four at most"
        );
    }

    #[test]
    fn the_screen_is_the_work_area_over_the_icon_bars_room_with_the_window_managers_furniture() {
        let themes = tairix_theme::ThemeRegistry::with_builtins();
        let theme = themes.active();
        for (scale, eig) in [(Scale::ONE, 1), (at(200), 0), (at(50), 2)] {
            let screen = desktop_screen((1600, 1000), scale, theme);
            let frame = WindowFrame::new(WindowFurnitureState {
                movable: true,
                resizable: true,
                ..WindowFurnitureState::default()
            })
            .insets(scale, theme);
            let bar = tairix_controls::ScrollBar::breadth(scale, theme);
            let foot = 134u32.div_ceil(1 << eig);
            assert_eq!(
                (screen.width, screen.height, screen.bar, screen.eig),
                (1600, 1000 + foot, foot, eig),
                "the work area over the icon bar's room"
            );
            assert_eq!(
                screen.furniture,
                Furniture {
                    title: frame.top << eig,
                    vertical_bar: (frame.right + bar) << eig,
                    horizontal_bar: (frame.bottom + bar) << eig,
                    border: frame.left << eig,
                },
                "at {}%",
                scale.percent()
            );
        }
    }

    #[test]
    fn the_desktop_screen_is_held_to_what_the_protocol_carries() {
        let themes = tairix_theme::ThemeRegistry::with_builtins();
        let screen = desktop_screen((SCREEN_MOST + 1, 0), Scale::ONE, themes.active());
        assert_eq!(
            (screen.width, screen.height, screen.bar),
            (SCREEN_MOST, 1 + 67, 67)
        );
        let tall = desktop_screen((1, SCREEN_MOST), Scale::ONE, themes.active());
        assert_eq!((tall.height, tall.bar), (SCREEN_MOST, 67));
        let huge = desktop_screen((640, 480), at(Scale::MAX_PERCENT), themes.active());
        for side in [
            huge.furniture.title,
            huge.furniture.vertical_bar,
            huge.furniture.horizontal_bar,
            huge.furniture.border,
        ] {
            assert!(side <= Furniture::MOST);
        }
    }

    #[test]
    fn a_store_past_what_a_start_carries_is_refused_for_its_size_before_it_is_parsed() {
        let store = tairix_tz::testkit::store();
        assert!(store.len() < ZONE_STORE_MOST);
        assert_eq!(fit(&store), Ok(()));
        let mut over = store.clone();
        over.resize(ZONE_STORE_MOST + 1, 0);
        assert_eq!(fit(&over), Err(Unfit::TooLarge));
        let mut filled = store;
        filled.resize(ZONE_STORE_MOST, 0);
        assert_ne!(fit(&filled), Err(Unfit::TooLarge), "exactly the room fits");
        assert_eq!(fit(b"not a store"), Err(Unfit::NotAStore));
    }

    #[test]
    fn a_refused_zone_store_is_said_with_its_refusal() {
        assert_eq!(granted(Ok(7)), Ok(7));
        let said = granted(Err(Errno::NotFound)).unwrap_err();
        assert!(
            said.contains(&alloc::format!("({})", Errno::NotFound)),
            "{said}"
        );
        assert!(said.ends_with("sessions keep UTC"), "{said}");
    }
}
