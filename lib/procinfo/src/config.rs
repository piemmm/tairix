//! The machine configuration as its readers take it: `system.conf` as it
//! stands, read by the kernel itself
//! ([`SyscallNumber::SYSTEM_CONFIG_READ`](tairix_abi::SyscallNumber::SYSTEM_CONFIG_READ))
//! and parsed through the store's own engine, [`tairix_sysconfig`]; and the
//! shares document the same way, through [`tairix_shareconfig`].
//!
//! No service stands between the store and a reader, so a service acting on
//! a setting trusts nothing but the kernel for it, and needs no filesystem
//! access to have it.

use tairix_abi::driver_store::SystemConfigFile;
use tairix_abi::Errno;
use tairix_shareconfig::SharesConfig;
use tairix_sysconfig::SystemConfig;
use tairix_util::retry::RetryLadder;

use crate::kstats::unanswered_again;

/// The machine configuration as it stands, for a surface showing it.
///
/// `Ok(None)` is an installation with no store at all — a fresh one — which
/// means the documented defaults and is not an error.
///
/// # Errors
///
/// [`Errno::NotImplemented`] while the volume holding the store is not served
/// yet; [`Errno::OutOfRange`] for a document that is not text and
/// [`Errno::BadMagic`] for one outside the grammar — refused whole rather than
/// half-read, exactly as `configure` refuses it; and any error reading it.
#[cfg(all(freestanding, feature = "program"))]
pub fn system_config() -> Result<Option<SystemConfig>, Errno> {
    config_in(|out| tairix_rt::system_config_read(SystemConfigFile::System, out))
}

/// A settings document a reader takes through its own engine.
pub trait SettingsDocument: Sized {
    /// The document this is.
    const FILE: SystemConfigFile;

    /// The document `text` spells, or `None` where its engine refuses it.
    fn parse(text: &str) -> Option<Self>;

    /// What the document is where the store holds none.
    fn absent() -> Self;
}

impl SettingsDocument for SystemConfig {
    const FILE: SystemConfigFile = SystemConfigFile::System;

    fn parse(text: &str) -> Option<Self> {
        Self::parse(text).ok()
    }

    fn absent() -> Self {
        Self::default()
    }
}

impl SettingsDocument for SharesConfig {
    const FILE: SystemConfigFile = SystemConfigFile::Sharing;

    fn parse(text: &str) -> Option<Self> {
        Self::parse(text).ok()
    }

    fn absent() -> Self {
        Self::default()
    }
}

/// What reading a settings document came to, for a service acting on it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigReading<D = SystemConfig> {
    /// The document as it stands: what it is where the store holds none
    /// ([`SettingsDocument::absent`]).
    Read(D),
    /// The volume holding the store is not served, as before the root is
    /// unlocked; the settings service announces the configuration moving
    /// when it arrives.
    NotServed,
    /// The store holds a document this reader cannot read or understand as
    /// it stands, which stands until the configuration moves.
    Refused,
    /// The store could not be read.
    Unavailable,
}

/// Read the machine configuration as a service acting on it does
/// ([`config_reading_of`]).
#[cfg(all(freestanding, feature = "program"))]
#[must_use]
pub fn config_reading() -> ConfigReading {
    document_reading::<SystemConfig>()
}

/// Read the settings document `D` as a service acting on it does
/// ([`config_reading_of`]), from the kernel.
#[cfg(all(freestanding, feature = "program"))]
#[must_use]
pub fn document_reading<D: SettingsDocument>() -> ConfigReading<D> {
    reading_in(|out| tairix_rt::system_config_read(D::FILE, out))
}

/// What a reading of the configuration's document came to, wherever it was
/// read from: `None` where neither layer exists, which is the documented
/// defaults; a store not served yet; a document this reader can never read as
/// it stands — too long ([`Errno::LengthOutOfRange`]), not text
/// ([`Errno::OutOfRange`]), not a file it may open, or not understood — which
/// is refused whole; and any other failure, which leaves it unread.
#[must_use]
pub fn config_reading_of<D: SettingsDocument>(
    document: Result<Option<&str>, Errno>,
) -> ConfigReading<D> {
    match document {
        Ok(Some(text)) => D::parse(text).map_or(ConfigReading::Refused, ConfigReading::Read),
        Ok(None) => ConfigReading::Read(D::absent()),
        Err(Errno::NotImplemented) => ConfigReading::NotServed,
        Err(err) if unreadable_as_it_stands(err) => ConfigReading::Refused,
        Err(_) => ConfigReading::Unavailable,
    }
}

/// Whether a read of a document failing with `err` can never succeed while
/// the document stands as it is — too long, not text, not a file this reader
/// may open — rather than having failed for a passing reason worth asking
/// again.
#[must_use]
pub const fn unreadable_as_it_stands(err: Errno) -> bool {
    matches!(
        err,
        Errno::LengthOutOfRange
            | Errno::OutOfRange
            | Errno::PermissionDenied
            | Errno::IsADirectory
            | Errno::NotADirectory
    )
}

/// Whether `reading` begins a run of readings that could not be read or
/// understood, `refusing` carrying whether the last one was: a service states
/// a run once, not at every ask.
pub fn refusal_began<D>(refusing: &mut bool, reading: &ConfigReading<D>) -> bool {
    let refused = matches!(reading, ConfigReading::Refused | ConfigReading::Unavailable);
    let began = refused && !*refusing;
    *refusing = refused;
    began
}

/// The document `read` writes into `buf`: `None` where the store holds none.
///
/// # Errors
///
/// What `read` answers; [`Errno::LengthOutOfRange`] for a count past `buf`;
/// [`Errno::OutOfRange`] for a document that is not text.
#[cfg(any(test, all(freestanding, feature = "program")))]
fn document_in(
    buf: &mut [u8],
    read: impl FnOnce(&mut [u8]) -> Result<usize, Errno>,
) -> Result<Option<&str>, Errno> {
    let len = read(buf)?;
    let bytes = buf.get(..len).ok_or(Errno::LengthOutOfRange)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    core::str::from_utf8(bytes)
        .map(Some)
        .map_err(|_| Errno::OutOfRange)
}

/// [`system_config`] over `read`.
#[cfg(any(test, all(freestanding, feature = "program")))]
fn config_in(
    read: impl FnOnce(&mut [u8]) -> Result<usize, Errno>,
) -> Result<Option<SystemConfig>, Errno> {
    let mut buf = [0u8; SystemConfigFile::System.max_len()];
    document_in(&mut buf, read)?
        .map(|text| SystemConfig::parse(text).map_err(|_| Errno::BadMagic))
        .transpose()
}

/// [`document_reading`] over `read`.
#[cfg(any(test, all(freestanding, feature = "program")))]
fn reading_in<D: SettingsDocument>(
    read: impl FnOnce(&mut [u8]) -> Result<usize, Errno>,
) -> ConfigReading<D> {
    let mut buf = alloc::vec::Vec::new();
    if buf.try_reserve_exact(D::FILE.max_len()).is_err() {
        return ConfigReading::Unavailable;
    }
    buf.resize(D::FILE.max_len(), 0);
    config_reading_of(document_in(&mut buf, read))
}

/// The part of a settings document a service acts on, `project`ed out of
/// each reading as it arrives.
///
/// What was last read stays in force through a store that goes away and
/// through a reading that fails, so a service acts on the administrator's
/// last word rather than on a guess. Before any reading has, a store not yet
/// served stands for the documented defaults, and nothing is in force while
/// the store refuses a reading. A store that could not be read is read again
/// on a widening one-shot schedule ([`retry_at`](Self::retry_at)) until it
/// is, so a move announced meanwhile is never left unread.
///
/// A run of readings that could not be read or understood is stated once, not
/// at every ask ([`refusal_began`](Self::refusal_began)).
#[derive(Clone, Debug)]
pub struct ConfigFollower<T, D = SystemConfig> {
    project: fn(&D) -> T,
    in_force: Option<T>,
    /// Whether what is in force was read from a served store.
    served: bool,
    retry: Option<RetryLadder>,
    refusing: bool,
    refusal_began: bool,
}

impl<T: PartialEq, D: SettingsDocument> ConfigFollower<T, D> {
    /// A follower nothing has been read for, acting on what `project` takes
    /// of the document.
    #[must_use]
    pub const fn new(project: fn(&D) -> T) -> Self {
        Self {
            project,
            in_force: None,
            served: false,
            retry: None,
            refusing: false,
            refusal_began: false,
        }
    }

    /// Take `reading`, taken at `now`, answering what to act on when it
    /// moved what is in force.
    pub fn take(&mut self, now: u64, reading: ConfigReading<D>) -> Option<&T> {
        self.refusal_began = refusal_began(&mut self.refusing, &reading);
        let next = match reading {
            ConfigReading::Read(config) => {
                self.served = true;
                (self.project)(&config)
            }
            ConfigReading::NotServed if self.in_force.is_none() => (self.project)(&D::absent()),
            ConfigReading::Unavailable => {
                self.retry = unanswered_again(self.retry, now);
                return None;
            }
            ConfigReading::NotServed | ConfigReading::Refused => {
                self.retry = None;
                return None;
            }
        };
        self.retry = None;
        if self.in_force.as_ref() == Some(&next) {
            return None;
        }
        self.in_force = Some(next);
        self.in_force.as_ref()
    }

    /// What is in force, once any reading has landed.
    #[must_use]
    pub const fn in_force(&self) -> Option<&T> {
        self.in_force.as_ref()
    }

    /// What a served store last stated, as against the defaults applied
    /// before one did.
    #[must_use]
    pub fn stated(&self) -> Option<&T> {
        self.in_force.as_ref().filter(|_| self.served)
    }

    /// Whether the reading last taken began a run that could not be read or
    /// understood, which a service states once.
    #[must_use]
    pub const fn refusal_began(&self) -> bool {
        self.refusal_began
    }

    /// When the configuration is to be read again, the store having failed
    /// to answer it.
    #[must_use]
    pub fn retry_at(&self) -> Option<u64> {
        self.retry.map(|ladder| ladder.at)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        config_in, config_reading_of, document_in, reading_in, refusal_began, ConfigFollower,
        ConfigReading,
    };
    use crate::kstats::{UNANSWERED_RETRY_ATTEMPTS, UNANSWERED_RETRY_BASE_NS};
    use tairix_abi::Errno;
    use tairix_sysconfig::SystemConfig;

    /// A kernel read answering `document`, as the syscall would into the
    /// caller's buffer.
    fn answering(document: &[u8]) -> impl FnOnce(&mut [u8]) -> Result<usize, Errno> + '_ {
        move |buf: &mut [u8]| {
            let into = buf.get_mut(..document.len()).ok_or(Errno::BufferTooSmall)?;
            into.copy_from_slice(document);
            Ok(document.len())
        }
    }

    /// The store document is parsed through its own engine, so a surface reads
    /// exactly what the `configure` tool would write.
    #[test]
    fn the_system_configuration_parses_through_the_stores_own_engine() {
        let config = config_in(answering(b"os.loginType text\ncache.block off\n"))
            .expect("read")
            .expect("a store");
        assert_eq!(config.login_type, tairix_sysconfig::LoginType::Text);
        assert_eq!(config.cache_block, tairix_sysconfig::CacheMode::Off);
        // Every key the document did not name is at its documented default.
        assert_eq!(config.cache_filesystem, tairix_sysconfig::CacheMode::Auto);
    }

    /// An installation that has never had a store is not an error: it means the
    /// documented defaults, and saying so is what lets a surface show them rather
    /// than an absence.
    #[test]
    fn an_absent_store_reads_as_no_document_rather_than_a_failure() {
        assert_eq!(config_in(answering(b"")), Ok(None));
    }

    /// A document a hand edit has taken outside the grammar is refused whole,
    /// exactly as `configure` refuses it: a surface must never show part of a
    /// store it does not understand.
    #[test]
    fn a_malformed_store_is_refused_rather_than_half_read() {
        assert_eq!(
            config_in(answering(b"os.loginType text\nos.notAKey wat\n")),
            Err(Errno::BadMagic)
        );
        assert_eq!(config_in(answering(&[0xFF, 0xFE])), Err(Errno::OutOfRange));
        assert_eq!(
            config_in(|_| Err(Errno::NotImplemented)),
            Err(Errno::NotImplemented)
        );
    }

    /// A count the read claims past the buffer it was given is refused, never
    /// sliced into.
    #[test]
    fn a_count_past_the_buffer_is_refused() {
        let mut buf = [0u8; 8];
        assert_eq!(
            document_in(&mut buf, |_| Ok(9)),
            Err(Errno::LengthOutOfRange)
        );
    }

    /// A service tells a store not served yet, whose defaults it acts on, from one
    /// it cannot read, where what it acts on stands.
    #[test]
    fn a_service_tells_an_unserved_store_from_an_unreadable_one() {
        let ConfigReading::Read(config) =
            reading_in::<SystemConfig>(answering(b"os.loginType text\n"))
        else {
            panic!("a store read");
        };
        assert_eq!(config.login_type, tairix_sysconfig::LoginType::Text);
        assert_eq!(
            reading_in::<SystemConfig>(answering(b"")),
            ConfigReading::Read(SystemConfig::default())
        );
        for (errno, reading) in [
            (Errno::NotImplemented, ConfigReading::NotServed),
            (Errno::OutOfMemory, ConfigReading::Unavailable),
            (Errno::DeviceFault, ConfigReading::Unavailable),
            (Errno::BufferTooSmall, ConfigReading::Unavailable),
            (Errno::LengthOutOfRange, ConfigReading::Refused),
            (Errno::PermissionDenied, ConfigReading::Refused),
        ] {
            assert_eq!(
                reading_in::<SystemConfig>(|_| Err(errno)),
                reading,
                "{errno:?}"
            );
        }
        assert_eq!(
            reading_in::<SystemConfig>(answering(b"os.notAKey wat\n")),
            ConfigReading::Refused
        );
        assert_eq!(
            reading_in::<SystemConfig>(answering(b"time.network \xFF\n")),
            ConfigReading::Refused
        );
    }

    /// The defaults apply only until a first reading lands; after one, a store
    /// that goes away or a document refused leaves the last word in force, and
    /// only a reading that moved it is news.
    #[test]
    fn a_follower_keeps_the_last_word_through_a_store_that_goes() {
        use tairix_sysconfig::LoginType;
        let mut follower = ConfigFollower::new(|config: &SystemConfig| config.login_type);
        let default = SystemConfig::default().login_type;
        assert_eq!(
            follower.take(0, ConfigReading::NotServed),
            Some(&default),
            "the defaults until the store is served"
        );
        assert_eq!(follower.stated(), None, "and no store has said them");
        let configured = SystemConfig {
            login_type: LoginType::Text,
            ..SystemConfig::default()
        };
        assert_eq!(
            follower.take(1, ConfigReading::Read(configured.clone())),
            Some(&LoginType::Text)
        );
        assert_eq!(
            follower.take(2, ConfigReading::Read(configured)),
            None,
            "no news"
        );
        for reading in [
            ConfigReading::NotServed,
            ConfigReading::Refused,
            ConfigReading::Unavailable,
        ] {
            assert_eq!(follower.take(3, reading), None);
            assert_eq!(
                follower.stated(),
                Some(&LoginType::Text),
                "the last word stands"
            );
        }
    }

    /// A document comes to its readings wherever it was read from: none at all is
    /// the defaults, one this reader can never read as it stands is refused
    /// whole, an unserved volume is not served yet, and a passing fault leaves it
    /// unread.
    #[test]
    fn a_document_comes_to_the_same_readings_wherever_it_was_read() {
        assert_eq!(
            config_reading_of::<SystemConfig>(Ok(None)),
            ConfigReading::Read(SystemConfig::default())
        );
        assert!(matches!(
            config_reading_of::<SystemConfig>(Ok(Some("time.network off\n"))),
            ConfigReading::Read(_)
        ));
        assert_eq!(
            config_reading_of::<SystemConfig>(Ok(Some("os.notAKey wat\n"))),
            ConfigReading::Refused
        );
        for (errno, reading) in [
            (Errno::NotImplemented, ConfigReading::NotServed),
            (Errno::LengthOutOfRange, ConfigReading::Refused),
            (Errno::OutOfRange, ConfigReading::Refused),
            (Errno::PermissionDenied, ConfigReading::Refused),
            (Errno::IsADirectory, ConfigReading::Refused),
            (Errno::NotADirectory, ConfigReading::Refused),
            (Errno::DeviceFault, ConfigReading::Unavailable),
            (Errno::BadMagic, ConfigReading::Unavailable),
        ] {
            assert_eq!(
                config_reading_of::<SystemConfig>(Err(errno)),
                reading,
                "{errno:?}"
            );
        }
    }

    /// A run of readings that could not be read or understood is stated once, and
    /// any reading that lands ends the run, so the next one is stated.
    #[test]
    fn a_run_of_refused_readings_is_stated_once() {
        let mut refusing = false;
        assert!(refusal_began(
            &mut refusing,
            &ConfigReading::<SystemConfig>::Unavailable
        ));
        assert!(!refusal_began(
            &mut refusing,
            &ConfigReading::<SystemConfig>::Unavailable
        ));
        assert!(!refusal_began(
            &mut refusing,
            &ConfigReading::<SystemConfig>::Refused
        ));
        assert!(!refusal_began(
            &mut refusing,
            &ConfigReading::<SystemConfig>::NotServed
        ));
        assert!(refusal_began(
            &mut refusing,
            &ConfigReading::<SystemConfig>::Refused
        ));
        assert!(!refusal_began(
            &mut refusing,
            &ConfigReading::Read(SystemConfig::default())
        ));
        assert!(refusal_began(
            &mut refusing,
            &ConfigReading::<SystemConfig>::Unavailable
        ));
    }

    /// A reading taken early, for a notice, while a failed one waits to be taken
    /// again leaves that schedule as it was: notices during an outage never
    /// hasten it. The follower states the run once.
    #[test]
    fn a_notice_during_an_outage_leaves_the_schedule_alone() {
        let mut follower = ConfigFollower::new(|config: &SystemConfig| config.login_type);
        let _ = follower.take(0, ConfigReading::Unavailable);
        assert!(follower.refusal_began());
        let at = follower.retry_at().expect("asked again");
        let _ = follower.take(at / 2, ConfigReading::Unavailable);
        assert_eq!(
            follower.retry_at(),
            Some(at),
            "the notice's reading hastened nothing"
        );
        assert!(!follower.refusal_began(), "stated once");
        let _ = follower.take(at, ConfigReading::Unavailable);
        assert!(follower.retry_at().expect("asked again") > at);
    }

    /// A store that could not be read is read again, the wait widening to about a
    /// minute and holding there, until it answers: a move announced meanwhile is
    /// never left unread, however long the fault lasts.
    #[test]
    fn a_follower_reads_again_until_the_store_answers() {
        let mut follower = ConfigFollower::new(|config: &SystemConfig| config.login_type);
        assert_eq!(follower.retry_at(), None);
        let _ = follower.take(0, ConfigReading::Unavailable);
        let mut at = follower.retry_at().expect("asked again");
        assert_eq!(at, UNANSWERED_RETRY_BASE_NS);
        let mut wait = UNANSWERED_RETRY_BASE_NS;
        for _ in 0..4 * UNANSWERED_RETRY_ATTEMPTS {
            let _ = follower.take(at, ConfigReading::Unavailable);
            let next = follower.retry_at().expect("never given up");
            assert!(next - at >= wait, "never sooner than the last wait");
            wait = next - at;
            at = next;
        }
        assert!(
            (60_000_000_000..=70_000_000_000).contains(&wait),
            "it slows to about once a minute, got {wait} ns"
        );
        let _ = follower.take(at, ConfigReading::Refused);
        assert_eq!(follower.retry_at(), None, "an answer ends it");
        assert_eq!(follower.in_force(), None, "and nothing was guessed");
    }
    #[test]
    fn the_shares_document_is_read_and_followed_through_the_same_model() {
        use tairix_shareconfig::SharesConfig;
        let held = "share.a.name A\nshare.a.path /Users/ada/A\n";
        let ConfigReading::Read(shares) = config_reading_of::<SharesConfig>(Ok(Some(held))) else {
            panic!("a document its engine reads");
        };
        assert_eq!(
            shares.share_named("a").map(tairix_shareconfig::Share::path),
            Some("/Users/ada/A")
        );
        assert_eq!(
            config_reading_of::<SharesConfig>(Ok(None)),
            ConfigReading::Read(SharesConfig::default()),
            "no document is no shares"
        );
        assert_eq!(
            config_reading_of::<SharesConfig>(Ok(Some("share.a.name A\n"))),
            ConfigReading::Refused,
            "half a share is refused whole"
        );
        let mut follower = ConfigFollower::new(|shares: &SharesConfig| shares.shares().len());
        assert_eq!(follower.take(0, ConfigReading::NotServed), Some(&0));
        assert_eq!(
            follower.take(1, config_reading_of(Ok(Some(held)))),
            Some(&1)
        );
        assert_eq!(
            follower.take(2, ConfigReading::Refused),
            None,
            "the last word stands"
        );
        assert_eq!(follower.in_force(), Some(&1));
    }
}
