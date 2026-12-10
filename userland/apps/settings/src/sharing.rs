//! The Sharing pane's discovered plates: the network shares this reader can
//! see connected, as the mount table states them, and what this computer
//! offers other machines, which is nothing yet.
//!
//! The one setting the pane stages, the machine's SMB floor, is a declared
//! machine row (`crate::machine`). A share is connected and disconnected by
//! `mount` and `unmount`.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

use tairix_abi::netshare_ipc::ShareSource;
use tairix_abi::sysinfo::{MountAvailability, VolumeClass, VolumeHealth};
use tairix_controls::{
    Button, ButtonContent, ControlRole, FieldControl, FieldGroup, FieldRow, StatusPill,
};
use tairix_procinfo::standing_name;
use tairix_theme::SignalRole;
use tairix_util::utf8::{reader_order, shown};

use crate::volumes::VolumeReading;

const SHARES_CAPTION: &str = "NETWORK SHARES";
/// What the plate's one row says the shares are while it lists none of them.
pub(crate) const SHARES_LABEL: &str = "Connected shares";
const LOOKING: &str = "Looking…";
const SHARES_FOOTNOTE: &str = "Shares are connected with mount //host/share and disconnected with \
                               unmount //host/share. One you connect is yours alone and lasts \
                               until you disconnect it or log out; one shared by an administrator \
                               others may use too.";
const SERVED_CAPTION: &str = "THIS COMPUTER";
const SERVED_LABEL: &str = "Shared with other computers";

/// Every caption and label the pane's discovered plates draw, for the search
/// index.
pub(crate) const SHARING_FACTS: &[&str] =
    &[SHARES_CAPTION, SHARES_LABEL, SERVED_CAPTION, SERVED_LABEL];

/// What the window knows of the network shares the mount table shows the
/// reader: those the last walk that read the table to its end found, once
/// one has, and whether a walk since failed.
///
/// The shares are held once and shared by every holder, so a rebuild or a
/// restate copies none of them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SharesKnown {
    /// The shares, sorted for the reader, or `None` while none has been read.
    pub(crate) shares: Option<Rc<[ShareReading]>>,
    /// Whether the last walk failed partway, leaving `shares` as last read.
    pub(crate) refused: bool,
}

/// One network share the mount table shows the reader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShareReading {
    /// The share's own name, ending `…` where the table cut it.
    share: String,
    /// The host it is on, as its source spells it, or nothing where the
    /// table cut the source before its share began.
    host: String,
    /// Where it is shown.
    place: String,
    read_only: bool,
    /// Whether an administrator connected it for others too.
    shared: bool,
    availability: MountAvailability,
}

impl ShareReading {
    /// The share `volume` is, or `None` for a volume that is not one.
    #[must_use]
    pub fn of(volume: &VolumeReading) -> Option<Self> {
        if volume.class() != VolumeClass::Network {
            return None;
        }
        let (spelled, cut) = volume.spelled_source();
        let ellipsis = if cut { "…" } else { "" };
        // A cut prefix still names its host, and the start of its share.
        let (share, host) = match ShareSource::parse(spelled) {
            Some(source) => (
                format!("{}{ellipsis}", shown(source.share)),
                shown(&format!("{}", source.host)).into_owned(),
            ),
            None => (format!("{}{ellipsis}", shown(spelled)), String::new()),
        };
        Some(Self {
            share,
            host,
            place: String::from(volume.target()),
            read_only: volume.read_only(),
            shared: !volume.private(),
            availability: volume.availability(),
        })
    }

    /// The order a reader looks shares up in: by name, then by host.
    #[must_use]
    pub fn reader_cmp(&self, other: &Self) -> Ordering {
        reader_order(&self.share, &other.share).then_with(|| reader_order(&self.host, &other.host))
    }

    /// Whether `other` is this share standing otherwise, if at all: its row
    /// then only restates its standing.
    #[must_use]
    pub fn same_share(&self, other: &Self) -> bool {
        let Self {
            share,
            host,
            place,
            read_only,
            shared,
            availability: _,
        } = self;
        (share, host, place, read_only, shared)
            == (
                &other.share,
                &other.host,
                &other.place,
                &other.read_only,
                &other.shared,
            )
    }

    /// Its row: the share, where it is and what limits it, and how its
    /// server stands.
    fn row(&self) -> FieldRow {
        let mut description = String::new();
        if !self.host.is_empty() {
            description.push_str("on ");
            description.push_str(&self.host);
            description.push_str(" · ");
        }
        description.push_str(&self.place);
        if self.read_only {
            description.push_str(" · read only");
        }
        if self.shared {
            description.push_str(" · shared by an administrator");
        }
        let standing = standing_name(self.availability, VolumeClass::Network);
        let mut label = String::with_capacity(standing.len());
        let mut letters = standing.chars();
        if let Some(first) = letters.next() {
            label.extend(first.to_uppercase());
            label.push_str(letters.as_str());
        }
        let tone = SignalRole::for_volume_health(self.availability.health());
        FieldRow::new(
            self.share.clone(),
            FieldControl::Status(StatusPill::new(label).with_tone(tone)),
        )
        .with_description(description)
    }
}

/// The rows of the NETWORK SHARES plate: `retry` first, where a walk of the
/// table failed, then one row per share, or the one row stating there are
/// none, or that they are still being looked for.
#[must_use]
pub(crate) fn share_rows(
    shares: Option<&[ShareReading]>,
    retry: Option<FieldRow>,
) -> Vec<FieldRow> {
    let listed = match shares {
        // The retry row says why there is nothing to list.
        None if retry.is_some() => Vec::new(),
        None => alloc::vec![FieldRow::new(
            SHARES_LABEL,
            FieldControl::Unmeasured(String::from(LOOKING)),
        )],
        Some([]) => alloc::vec![FieldRow::new(
            SHARES_LABEL,
            FieldControl::Reading(String::from("none")),
        )],
        Some(shares) => shares.iter().map(ShareReading::row).collect(),
    };
    retry.into_iter().chain(listed).collect()
}

/// The pill the NETWORK SHARES caption wears while a share is not
/// connected: how many stand worst off, in their connection's words.
#[must_use]
pub(crate) fn shares_badge(shares: Option<&[ShareReading]>) -> Option<StatusPill> {
    let shares = shares?;
    let worst = shares
        .iter()
        .map(|share| share.availability.health())
        .max()?;
    if worst == VolumeHealth::Healthy {
        return None;
    }
    let mut standing = shares
        .iter()
        .filter(|share| share.availability.health() == worst);
    let first = standing.next()?.availability;
    let count = 1 + standing.count();
    let word = standing_name(first, VolumeClass::Network);
    Some(StatusPill::new(format!("{count} {word}")).with_tone(SignalRole::for_volume_health(worst)))
}

/// The row offering to read the shares again after a walk failed: what
/// failed, as a list is `listed` or none is, and *Try Again*.
#[must_use]
pub(crate) fn retry_row(listed: bool) -> FieldRow {
    let description = if listed {
        "The list could not be refreshed, so the shares below are as it was last read."
    } else {
        "The list of shares connected to this computer could not be read."
    };
    FieldRow::new(
        SHARES_LABEL,
        FieldControl::Button(Button::new(
            ButtonContent::Label(String::from("Try Again")),
            ControlRole::Neutral,
        )),
    )
    .with_description(description)
}

/// The NETWORK SHARES plate, `retry` its first row where a walk failed.
#[must_use]
pub(crate) fn shares_group(known: &SharesKnown, retry: Option<FieldRow>) -> FieldGroup {
    let shares = known.shares.as_deref();
    let group =
        FieldGroup::new(SHARES_CAPTION, share_rows(shares, retry)).with_footnote(SHARES_FOOTNOTE);
    match shares_badge(shares) {
        Some(badge) => group.with_badge(badge),
        None => group,
    }
}

/// The THIS COMPUTER plate: what the machine offers others, which no server
/// here provides yet.
#[must_use]
pub(crate) fn served_group() -> FieldGroup {
    let offered = FieldRow::new(SERVED_LABEL, FieldControl::Reading(String::from("nothing")))
        .with_description(
            "This computer runs no file server, no remote-screen server and no web server, so it \
             offers nothing to other machines.",
        );
    FieldGroup::new(SERVED_CAPTION, alloc::vec![offered])
}
