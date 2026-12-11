//! Announcing this file server on the link (`plans/SHARING.md` SH11): one
//! publication of `_smb._tcp` on the SMB port, under this computer's host
//! label.
//!
//! The discovery service admits it because this process serves the port and
//! the image grants the type, announces it only on networks set to publish,
//! and withdraws it when the listener closes. It is made again when that
//! service comes back, when the session's news was lost, or when the host
//! name moves; a publication that failed for want of something is asked for
//! again after a wait that doubles, and given up only when the service
//! refuses it outright. Each interface it is live on names the host label
//! peers reach it at there, which the server answers to.

use alloc::vec::Vec;

use tairix_abi::discovery_ipc::{
    Entry, ServiceTypeField, Standing, Transport, LABEL_MAX, PUBLISH_ACCOUNT_RATE,
};
use tairix_abi::net_ipc::{if_name_str, IF_NAME_LEN};
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::Errno;
use tairix_discovery::DiscoveryError;
use tairix_inline::ArrayVec;
use tairix_log::{Event, EventId, Field, FieldValue, Level, Sink};

use crate::events;

/// The type announced.
pub const SERVICE: ServiceTypeField<'static> = ServiceTypeField {
    name: b"smb",
    transport: Transport::Tcp,
};

/// How long after a publication the account's rate refused it is asked for
/// again: the time the rate takes to allow one more.
const RATE_RETRY_NS: u64 = NANOS_PER_SEC_U64 / PUBLISH_ACCOUNT_RATE as u64;

/// How long after a publication failed for want of something it is asked
/// for again, doubling with each failure to [`FAILED_RETRY_MAX_NS`].
const FAILED_RETRY_NS: u64 = NANOS_PER_SEC_U64;
const FAILED_RETRY_MAX_NS: u64 = 64 * NANOS_PER_SEC_U64;

/// A label: an instance's, or a host's.
pub type Label = ArrayVec<u8, LABEL_MAX>;

/// The discovery service, as the announcer reaches it.
pub trait Discovery {
    /// Open a session and publish [`SERVICE`] on
    /// [`SMB_PORT`](tairix_abi::netshare_ipc::SMB_PORT) under `label`,
    /// returning the publication's request; a refused publication leaves no
    /// session open.
    ///
    /// # Errors
    ///
    /// As [`tairix_discovery::Session::publish`].
    fn publish(&mut self, label: &[u8]) -> Result<u32, DiscoveryError>;

    /// Take what the session holds, as
    /// [`tairix_discovery::Session::collect`].
    ///
    /// # Errors
    ///
    /// As [`tairix_discovery::Session::collect`]; with no session open,
    /// [`DiscoveryError::Unavailable`].
    fn collect(&mut self, each: &mut dyn FnMut(&Entry<'_>)) -> Result<bool, DiscoveryError>;

    /// End the session, and the publication with it.
    fn end(&mut self);
}

/// What the file server announces, and when it next asks again.
#[derive(Debug, Default)]
pub struct Announcer {
    /// The label this computer is announced under: its host label.
    wanted: Option<Label>,
    /// The publication standing: its label and request.
    standing: Option<(Label, u32)>,
    /// When a refused or failed publication is asked for again.
    retry_at: Option<u64>,
    /// The wait the last failed publication was given, while they fail.
    failed_wait: Option<u64>,
    /// The host label peers reach the server at on each interface it is
    /// live on.
    claimed: Vec<([u8; IF_NAME_LEN], Label)>,
    /// Refused outright, or released with the listener: nothing more.
    done: bool,
}

impl Announcer {
    /// The host name is `hostname`: announce under its host label, moving
    /// the publication if it stood under another.
    pub fn host_named(
        &mut self,
        discovery: &mut dyn Discovery,
        sink: &dyn Sink,
        now: u64,
        hostname: &str,
    ) {
        self.wanted = tairix_abi::sysinfo::host_label(hostname.as_bytes())
            .and_then(|label| Label::try_from(label).ok());
        self.settle(discovery, sink, now);
    }

    /// A system service started or stopped, perhaps the discovery service: a
    /// session it no longer holds is opened again.
    pub fn on_services(&mut self, discovery: &mut dyn Discovery, sink: &dyn Sink, now: u64) {
        if self.standing.is_some() {
            let mut entries = Vec::new();
            let collected = collect_all(discovery, &mut entries);
            self.on_rung(discovery, sink, now, &entries);
            if let Err(error) = collected {
                self.session_failed(discovery, sink, now, error);
                return;
            }
        }
        self.settle(discovery, sink, now);
    }

    /// The session rang with `entries`. One whose news was lost is ended and
    /// the publication made again, since nothing more would reach it.
    pub fn on_rung(
        &mut self,
        discovery: &mut dyn Discovery,
        sink: &dyn Sink,
        now: u64,
        entries: &[OwnedEntry],
    ) {
        let mut lost = false;
        for entry in entries {
            lost |= self.on_entry(sink, entry);
        }
        if lost || (self.done && self.standing.is_some()) {
            self.end_session(discovery);
        }
        if lost {
            self.settle(discovery, sink, now);
        }
    }

    /// The session's wait or collect failed with `error`: a session the
    /// service no longer holds is opened again.
    pub fn session_failed(
        &mut self,
        discovery: &mut dyn Discovery,
        sink: &dyn Sink,
        now: u64,
        error: DiscoveryError,
    ) {
        if self.standing.is_some() {
            self.end_session(discovery);
        }
        if !matches!(
            error,
            DiscoveryError::Unavailable | DiscoveryError::Refused(Errno::NotFound)
        ) {
            log(
                sink,
                Level::Warn,
                events::ANNOUNCE_FAILED,
                "the announcement's session failed",
                error,
            );
        }
        self.settle(discovery, sink, now);
    }

    /// `now` has reached [`Self::wake_at`].
    pub fn on_wake(&mut self, discovery: &mut dyn Discovery, sink: &dyn Sink, now: u64) {
        self.settle(discovery, sink, now);
    }

    /// The host labels peers reach the server at on the interfaces it is
    /// live on, each once.
    pub fn claimed_hosts(&self) -> impl Iterator<Item = &[u8]> {
        self.claimed
            .iter()
            .enumerate()
            .filter(|&(at, (_, host))| self.claimed[..at].iter().all(|(_, seen)| seen != host))
            .map(|(_, (_, host))| host.as_slice())
    }

    /// One entry the session held; whether it says the session's news was
    /// lost.
    fn on_entry(&mut self, sink: &dyn Sink, entry: &OwnedEntry) -> bool {
        let Some((_, request)) = &self.standing else {
            return false;
        };
        if entry.request != *request {
            return false;
        }
        let interface = entry.interface;
        self.claimed.retain(|(name, _)| *name != interface);
        match &entry.kind {
            EntryKind::Live { label, host } => {
                if self.claimed.try_reserve(1).is_ok() {
                    self.claimed.push((interface, host.clone()));
                }
                announced(sink, &interface, label, host);
            }
            EntryKind::Conflicted => {
                tairix_log::log(
                    sink,
                    &Event {
                        level: Level::Warn,
                        id: events::ANNOUNCE_CONFLICTED,
                        message: "other computers claim every name file sharing was offered",
                        fields: &[Field {
                            key: "interface",
                            value: FieldValue::Str(if_name_str(&interface)),
                        }],
                    },
                );
            }
            EntryKind::Released => {
                // The listener closed: the server is going.
                self.done = true;
            }
            EntryKind::Lost => return true,
            EntryKind::Lapsed | EntryKind::Other => {}
        }
        false
    }

    /// When the announcer must be woken, with no other news, to ask again.
    #[must_use]
    pub const fn wake_at(&self) -> Option<u64> {
        if self.done {
            None
        } else {
            self.retry_at
        }
    }

    /// Whether nothing more will be announced: the service refused it, or
    /// the listener it named closed.
    #[must_use]
    pub const fn is_done(&self) -> bool {
        self.done
    }

    /// End the session, and with it every interface the server was live on.
    fn end_session(&mut self, discovery: &mut dyn Discovery) {
        self.standing = None;
        self.claimed.clear();
        discovery.end();
    }

    /// Bring the publication in line with the label wanted.
    fn settle(&mut self, discovery: &mut dyn Discovery, sink: &dyn Sink, now: u64) {
        if self.done {
            return;
        }
        let moved = matches!(
            (&self.standing, &self.wanted),
            (Some((label, _)), wanted) if wanted.as_ref() != Some(label)
        );
        if moved {
            self.end_session(discovery);
        }
        let Some(label) = self.wanted.clone() else {
            return;
        };
        if self.standing.is_some() || self.retry_at.is_some_and(|at| now < at) {
            return;
        }
        self.retry_at = None;
        match discovery.publish(&label) {
            Ok(request) => {
                self.standing = Some((label, request));
                self.failed_wait = None;
            }
            // Its start is a services notice.
            Err(DiscoveryError::Unavailable) => {}
            Err(DiscoveryError::Refused(Errno::Busy)) => {
                self.retry_at = Some(now.saturating_add(RATE_RETRY_NS));
            }
            Err(error @ DiscoveryError::Refused(Errno::PermissionDenied | Errno::OutOfRange)) => {
                self.done = true;
                log(
                    sink,
                    Level::Warn,
                    events::ANNOUNCE_REFUSED,
                    "file sharing may not be announced",
                    error,
                );
            }
            Err(error) => {
                let wait = self.failed_wait.map_or(FAILED_RETRY_NS, |wait| {
                    wait.saturating_mul(2).min(FAILED_RETRY_MAX_NS)
                });
                self.failed_wait = Some(wait);
                self.retry_at = Some(now.saturating_add(wait));
                log(
                    sink,
                    Level::Warn,
                    events::ANNOUNCE_FAILED,
                    "file sharing could not be announced",
                    error,
                );
            }
        }
    }
}

/// Record that file sharing is live on `interface` under `label`, reached
/// at `host`.
fn announced(sink: &dyn Sink, interface: &[u8; IF_NAME_LEN], label: &Label, host: &Label) {
    tairix_log::log(
        sink,
        &Event {
            level: Level::Info,
            id: events::ANNOUNCED,
            message: "file sharing announced on the network",
            fields: &[
                Field {
                    key: "interface",
                    value: FieldValue::Str(if_name_str(interface)),
                },
                Field {
                    key: "label",
                    value: FieldValue::Str(core::str::from_utf8(label).unwrap_or("")),
                },
                Field {
                    key: "host",
                    value: FieldValue::Str(core::str::from_utf8(host).unwrap_or("")),
                },
            ],
        },
    );
}

/// An entry with its labels owned, so it outlives the reply it came in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedEntry {
    /// The request it is for.
    pub request: u32,
    /// The interface it names, or none.
    pub interface: [u8; IF_NAME_LEN],
    /// What it says.
    pub kind: EntryKind,
}

/// What an entry says of a publication.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EntryKind {
    /// Announced there under `label`, reached at `host`.
    Live {
        /// The instance label.
        label: Label,
        /// The host label peers reach it at.
        host: Label,
    },
    /// No longer announced there for now.
    Lapsed,
    /// Given up there to conflicting claims.
    Conflicted,
    /// The publication ended with its socket.
    Released,
    /// News for the request was lost: nothing more reaches it.
    Lost,
    /// Nothing the announcer acts on.
    Other,
}

impl OwnedEntry {
    /// `entry`, owned.
    #[must_use]
    pub fn of(entry: &Entry<'_>) -> Self {
        let request = tairix_discovery::request_of(entry);
        let (interface, kind) = match *entry {
            Entry::Publication {
                interface,
                standing,
                ..
            } => (interface, owned_standing(standing)),
            Entry::Released { .. } => ([0; IF_NAME_LEN], EntryKind::Released),
            Entry::Lost { .. } => ([0; IF_NAME_LEN], EntryKind::Lost),
            _ => ([0; IF_NAME_LEN], EntryKind::Other),
        };
        Self {
            request,
            interface,
            kind,
        }
    }
}

/// `standing`, owned; labels past their bound, which the wire never
/// carries, say nothing.
fn owned_standing(standing: Standing<'_>) -> EntryKind {
    match standing {
        Standing::Live { label, host } => match (Label::try_from(label), Label::try_from(host)) {
            (Ok(label), Ok(host)) => EntryKind::Live { label, host },
            _ => EntryKind::Other,
        },
        Standing::Lapsed => EntryKind::Lapsed,
        Standing::Conflicted => EntryKind::Conflicted,
    }
}

/// Collect everything the session holds into `entries`.
fn collect_all(
    discovery: &mut dyn Discovery,
    entries: &mut Vec<OwnedEntry>,
) -> Result<(), DiscoveryError> {
    while discovery.collect(&mut |entry| {
        if entries.try_reserve(1).is_ok() {
            entries.push(OwnedEntry::of(entry));
        }
    })? {}
    Ok(())
}

fn log(sink: &dyn Sink, level: Level, id: EventId, message: &str, error: DiscoveryError) {
    let errno = match error {
        DiscoveryError::Refused(errno) | DiscoveryError::Transport(errno) => errno.to_syscall(),
        DiscoveryError::Unavailable => Errno::NotFound.to_syscall(),
        DiscoveryError::Malformed => Errno::BadMagic.to_syscall(),
    };
    tairix_log::log(
        sink,
        &Event {
            level,
            id,
            message,
            fields: &[Field {
                key: "errno",
                value: FieldValue::SignedInt(errno),
            }],
        },
    );
}

#[cfg(test)]
#[path = "announce_tests.rs"]
mod tests;
