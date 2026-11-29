//! What a session is started with beside its memory
//! (`plans/RISCOS-EMULATOR.md` §15.3): the real time in RISC OS's measure,
//! and the zone the desktop's clocks read, where its store holds it.

use alloc::format;
use alloc::string::String;
use core::fmt;

use tairix_abi::time::Time64;
use tairix_abi::Errno;
use tairix_riscos_kernel::os::{CENTISECOND_NS, UNIX_EPOCH};
use tairix_riscos_session::protocol::{Zoned, ZONE_STORE_MOST};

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
