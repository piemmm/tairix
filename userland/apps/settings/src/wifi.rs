//! The Wi-Fi pane (`plans/WIRELESS.md` §8): the radio, what it is joined to,
//! the networks in range — a secured one asking for its passphrase on rows
//! opened beneath it — a network by its name, and the networks this computer
//! remembers.
//!
//! Every control acts on the wireless service directly, which admits it for
//! an administrator or for whoever is at the machine while the machine's
//! policy leaves Wi-Fi to them; the pane holds no authority of its own and
//! draws a control the service would refuse as denied. The policy is the
//! machine store's, staged like every other row of it.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

use tairix_abi::field::MacAddr;
use tairix_abi::net_ipc::if_name_str;
use tairix_abi::window_ipc::{AlertButton, AlertButtonRole, AlertSeverity, AlertSpec};
use tairix_abi::wlan::{
    IfName, JoinOutcome, NetworkKey, SecurityFamily, Ssid, WlanAccess, WlanKnownRecord, WlanLink,
    WlanNetworkRecord, WlanState, WlanStatus, PASSPHRASE_MAX,
};
use tairix_controls::{
    AuthorityState, Button, ButtonContent, Checkbox, ComboBox, ControlRole, ControlState,
    FieldControl, FieldGroup, FieldRow, SecretField, SelectionState, StatusPill, TextField,
    ValidationState,
};
use tairix_theme::SignalRole;
use tairix_util::sentence::sentence;
use tairix_visible::MIXED_SCRIPTS;
use tairix_wlanclient::trip::{
    asks_passphrase, label as join_label, primary, Answer, Command, Unjoinable, NAMED_SECURITY,
    NAME_TYPED_MAX,
};
use tairix_wlanclient::{
    bands_text, channel_text, drawn_status, failure_text, listing_order, networks_draw_alike,
    rate_text, security_text, signal_reading, signal_text, ssid_mixes_scripts, ssid_shown,
    Sighting, Standing, WlanError, NOT_SUPPORTED,
};

/// What a reader may search for to reach the pane: its networks are
/// discovered, so the index names the subjects rather than each network.
pub(crate) const WIFI_FACTS: [&str; 8] = [
    "Wi-Fi",
    "Wireless",
    join_label::NAME,
    join_label::PASSPHRASE,
    "Hidden network",
    "Known networks",
    AUTOJOIN_LABEL,
    PRIVATE_LABEL,
];

const RADIO_CAPTION: &str = "WI-FI";
const CONNECTION_CAPTION: &str = "CONNECTION";
const NETWORKS_CAPTION: &str = "NETWORKS";
const KNOWN_CAPTION: &str = "KNOWN NETWORKS";

const AUTOJOIN_LABEL: &str = "Join automatically";
const PRIVATE_LABEL: &str = "Private address";
const IN_RANGE_LABEL: &str = "In range";
const REMEMBERED_LABEL: &str = "Remembered";

/// The answer of [`forget_question`] that forgets the network.
pub(crate) const FORGET_ANSWER: u8 = 0;

/// What the wireless service last answered the pane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WifiReading {
    /// What this window may do.
    access: Result<WlanAccess, WlanError>,
    /// The radios.
    radios: Result<Vec<WlanStatus>, WlanError>,
    /// The radio `networks` are of.
    networks_of: Option<IfName>,
    /// The networks around it.
    networks: Result<Vec<WlanNetworkRecord>, WlanError>,
    /// The networks this computer remembers, by name.
    known: Result<Vec<WlanKnownRecord>, WlanError>,
}

impl WifiReading {
    /// What `answer` read: what is remembered in the order it is shown, and
    /// the networks in range in the order they are found by.
    pub(crate) fn of(answer: Answer) -> Self {
        let mut known = answer.known;
        if let Ok(known) = known.as_mut() {
            known.sort_by(|a, b| known_order(&a.network, &b.network));
        }
        let mut networks = answer.networks;
        if let Ok(networks) = networks.as_mut() {
            networks.sort_by_key(Sighting::of);
        }
        Self {
            access: answer.access,
            radios: answer.radios,
            networks_of: answer.networks_of,
            networks,
            known,
        }
    }

    /// What `fresh` moves of what the pane's rows draw from this reading:
    /// what no row shows aside, and everything when the window may do other
    /// than it could.
    pub(crate) fn moved(&self, fresh: &Self) -> Moved {
        if self.access != fresh.access {
            return Moved::EVERYTHING;
        }
        let radios_alike = match (&self.radios, &fresh.radios) {
            (Ok(held), Ok(fresh)) => {
                held.len() == fresh.len()
                    && held
                        .iter()
                        .zip(fresh)
                        .all(|(held, fresh)| drawn_status(held) == drawn_status(fresh))
            }
            (held, fresh) => held == fresh,
        };
        Moved {
            radios: !radios_alike,
            networks: self.networks_of != fresh.networks_of
                || !networks_draw_alike(&self.networks, &fresh.networks),
            known: self.known != fresh.known,
        }
    }

    /// Whether this window may change what the radios do and what the
    /// machine remembers.
    pub(crate) fn may_change(&self) -> bool {
        self.access == Ok(WlanAccess::Control)
    }

    fn radios(&self) -> &[WlanStatus] {
        self.radios.as_deref().unwrap_or_default()
    }

    /// The radio `iface`, and whether it is on.
    pub(crate) fn radio_on(&self, iface: IfName) -> Option<(IfName, bool)> {
        self.radio(iface).map(|status| (status.iface, status.radio))
    }

    /// The radio at `index` of the device chooser.
    pub(crate) fn radio_at(&self, index: usize) -> Option<IfName> {
        self.radios().get(index).map(|status| status.iface)
    }

    /// The radio the networks in range are of.
    pub(crate) const fn networks_of(&self) -> Option<IfName> {
        self.networks_of
    }

    /// The radio the pane shows for `view`.
    pub(crate) fn shown(&self, view: &WifiView) -> Option<&WlanStatus> {
        let radios = self.radios();
        view.radio
            .and_then(|iface| radios.iter().find(|status| status.iface == iface))
            .or_else(|| primary(radios))
    }

    fn radio(&self, iface: IfName) -> Option<&WlanStatus> {
        self.radios().iter().find(|status| status.iface == iface)
    }

    /// The network in range `seen` names, while the shown radio's listing
    /// holds it.
    pub(crate) fn seen(&self, seen: Sighting) -> Option<&WlanNetworkRecord> {
        let networks = self.networks.as_deref().unwrap_or_default();
        let at = networks.partition_point(|network| Sighting::of(network) < seen);
        networks
            .get(at)
            .filter(|network| Sighting::of(network) == seen)
    }

    fn known(&self) -> &[WlanKnownRecord] {
        self.known.as_deref().unwrap_or_default()
    }

    /// The remembered network `network`.
    fn remembered(&self, network: NetworkKey) -> Option<&WlanKnownRecord> {
        let known = self.known();
        known
            .binary_search_by(|record| known_order(&record.network, &network))
            .ok()
            .and_then(|at| known.get(at))
    }

    /// The remembered network at `index` of the chooser.
    pub(crate) fn known_at(&self, index: usize) -> Option<NetworkKey> {
        self.known().get(index).map(|record| record.network)
    }

    /// The remembered network the pane shows the controls of for `view`.
    pub(crate) fn chosen_known(&self, view: &WifiView) -> Option<&WlanKnownRecord> {
        view.known
            .and_then(|network| self.remembered(network))
            .or_else(|| self.known().first())
    }

    /// Show `command` in the reading `shared` holds as the service will
    /// hold it once carried, answering whether it moved anything the pane
    /// shows. The reading is copied, where another holds it too, only for a
    /// command that changes it.
    pub(crate) fn apply(shared: &mut Rc<Self>, command: &Command) -> bool {
        match *command {
            Command::SetRadio { iface, on } => {
                let Some(at) = shared.radios.as_ref().ok().and_then(|radios| {
                    radios
                        .iter()
                        .position(|status| status.iface == iface && status.radio != on)
                }) else {
                    return false;
                };
                if let Ok(radios) = Rc::make_mut(shared).radios.as_mut() {
                    radios[at].radio = on;
                }
                true
            }
            Command::SetAutojoin { network, on } | Command::SetPrivate { network, on } => {
                let autojoin = matches!(command, Command::SetAutojoin { .. });
                let Some(at) = shared.known.as_ref().ok().and_then(|known| {
                    known.iter().position(|record| {
                        record.network == network
                            && on
                                != if autojoin {
                                    record.autojoin
                                } else {
                                    record.private
                                }
                    })
                }) else {
                    return false;
                };
                if let Ok(known) = Rc::make_mut(shared).known.as_mut() {
                    let record = &mut known[at];
                    if autojoin {
                        record.autojoin = on;
                    } else {
                        record.private = on;
                    }
                }
                true
            }
            _ => false,
        }
    }
}

impl WifiAsk {
    /// The command that carries this ask, where it needs nothing more: a join
    /// takes the join the pane holds, and forgetting asks a question first.
    pub(crate) fn command(self) -> Option<Command> {
        match self {
            Self::Scan(iface) => Some(Command::Scan(iface)),
            Self::SetRadio { iface, on } => Some(Command::SetRadio { iface, on }),
            Self::Disconnect(iface) => Some(Command::Disconnect(iface)),
            Self::SetAutojoin { network, on } => Some(Command::SetAutojoin { network, on }),
            Self::SetPrivate { network, on } => Some(Command::SetPrivate { network, on }),
            Self::Join | Self::Forget(_) => None,
        }
    }
}

/// What the reader asked of the wireless service.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WifiAsk {
    /// Look for the networks around a radio afresh.
    Scan(IfName),
    /// Turn a radio on or off.
    SetRadio {
        /// The radio.
        iface: IfName,
        /// On.
        on: bool,
    },
    /// Leave the network a radio joined, or stop joining one.
    Disconnect(IfName),
    /// Join the network the pane holds the join for, taken from it once.
    Join,
    /// Forget a remembered network, once the reader has confirmed it.
    Forget(NetworkKey),
    /// Turn joining a remembered network on its own on or off.
    SetAutojoin {
        /// The network.
        network: NetworkKey,
        /// On.
        on: bool,
    },
    /// Turn joining a remembered network from its private address on or off.
    SetPrivate {
        /// The network.
        network: NetworkKey,
        /// On.
        on: bool,
    },
}

/// The order remembered networks are shown, and found, in: by name, then
/// family.
fn known_order(a: &NetworkKey, b: &NetworkKey) -> Ordering {
    a.ssid.cmp(&b.ssid).then(a.family.cmp(&b.family))
}

/// Which join a passphrase is typed for.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum JoinTarget {
    /// A network in range.
    Nearby(Sighting),
    /// A network by its name.
    Named,
}

/// What a row of the pane shows or changes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum WifiRow {
    /// A sentence standing where there is nothing else to show.
    Statement(Said),
    /// Which radio the pane shows, where there are several.
    Device,
    /// A radio's power.
    Power(IfName),
    /// What the shown radio is doing.
    Status,
    /// One fact of the shown radio's connection.
    Detail(Detail),
    /// Leave the network a radio joined, or stop joining it.
    Disconnect(IfName),
    /// A network in range, and its join.
    Nearby(Sighting),
    /// The passphrase typed for the join open on a target.
    Passphrase(JoinTarget),
    /// Whether the join open on a target remembers its network.
    Remember(JoinTarget),
    /// A network by its name, and its join.
    Named,
    /// The name typed for it.
    NamedName,
    /// How it is secured.
    NamedSecurity,
    /// Which remembered network the rows below change.
    Known,
    /// Joining the chosen remembered network on its own.
    Autojoin,
    /// Joining the chosen remembered network from its private address.
    Private,
    /// Forgetting the chosen remembered network.
    Forget,
}

/// Which sentence a [`WifiRow::Statement`] says.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Said {
    /// Nothing has been read yet.
    Unread,
    /// The radios could not be read.
    Radios,
    /// There is no radio.
    NoRadio,
    /// The shown radio's networks are still to be read.
    NetworksUnread,
    /// They could not be read.
    Networks,
    /// None is in range but the one the radio joined.
    NoneInRange,
    /// The remembered networks could not be read.
    Known,
    /// None is remembered.
    NoneKnown,
}

/// One fact of a connection.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum Detail {
    Network,
    Security,
    Signal,
    Channel,
    Width,
    Rate,
    Address,
    AccessPoint,
}

/// The parts of a reading the pane's rows draw from that a fresh one moved.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Moved {
    /// The radios: their power, standing and connections.
    radios: bool,
    /// The networks in range.
    networks: bool,
    /// The remembered networks.
    known: bool,
}

impl Moved {
    /// Every part, as a reading arriving or leaving moves them.
    pub(crate) const EVERYTHING: Self = Self {
        radios: true,
        networks: true,
        known: true,
    };

    /// Whether anything a row draws moved.
    pub(crate) const fn any(self) -> bool {
        self.radios || self.networks || self.known
    }

    /// Whether what `owner`'s row draws moved.
    pub(crate) const fn touches(self, owner: WifiRow) -> bool {
        match owner.reads() {
            Reads::Anything => self.any(),
            Reads::Radios => self.radios,
            Reads::Networks => self.networks,
            Reads::Known => self.known,
        }
    }
}

/// The part of a reading a row draws from.
#[derive(Copy, Clone)]
enum Reads {
    /// Whichever part it speaks of.
    Anything,
    /// The radios.
    Radios,
    /// The networks in range.
    Networks,
    /// The remembered networks.
    Known,
}

impl WifiRow {
    const fn reads(self) -> Reads {
        match self {
            Self::Statement(_) => Reads::Anything,
            Self::Device
            | Self::Power(_)
            | Self::Status
            | Self::Detail(_)
            | Self::Disconnect(_) => Reads::Radios,
            Self::Nearby(_)
            | Self::Passphrase(_)
            | Self::Remember(_)
            | Self::Named
            | Self::NamedName
            | Self::NamedSecurity => Reads::Networks,
            Self::Known | Self::Autojoin | Self::Private | Self::Forget => Reads::Known,
        }
    }
}

/// What the reader is doing on the pane, which no answer moves.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WifiView {
    /// The radio the reader chose, where there are several.
    pub(crate) radio: Option<IfName>,
    /// The join a passphrase or a name is being typed for.
    pub(crate) open: Option<JoinTarget>,
    /// Whether the open join remembers its network.
    pub(crate) remember: bool,
    /// The remembered network the reader chose.
    pub(crate) known: Option<NetworkKey>,
    /// The name typed for a network joined by its name.
    pub(crate) name: String,
    /// Its security, as its index in [`NAMED_SECURITY`].
    pub(crate) security: usize,
    /// Why the join last asked for a target could not be, said on the row
    /// at fault until either is typed in again.
    pub(crate) refused: Option<(JoinTarget, Unjoinable)>,
}

impl Default for WifiView {
    fn default() -> Self {
        Self::fresh()
    }
}

impl WifiView {
    const fn fresh() -> Self {
        Self {
            radio: None,
            open: None,
            remember: true,
            known: None,
            name: String::new(),
            security: 0,
            refused: None,
        }
    }

    /// How the network joined by its name is secured.
    pub(crate) fn named_family(&self) -> SecurityFamily {
        NAMED_SECURITY
            .get(self.security)
            .map_or(SecurityFamily::Personal, |(_, family)| *family)
    }
}

/// The row a join of `target` refused for `why` is at fault on.
pub(crate) const fn at_fault(target: JoinTarget, why: Unjoinable) -> WifiRow {
    if why.in_name() {
        WifiRow::NamedName
    } else {
        WifiRow::Passphrase(target)
    }
}

/// The pane's plates, and the row each of their rows is.
pub(crate) fn groups(
    reading: Option<&WifiReading>,
    view: &WifiView,
) -> (Vec<FieldGroup>, Vec<Vec<WifiRow>>) {
    let plates = plates(reading, view);
    let mut groups = Vec::with_capacity(plates.len());
    let mut owners = Vec::with_capacity(plates.len());
    for (caption, wanted) in plates {
        let (rows, held): (Vec<FieldRow>, Vec<WifiRow>) = wanted
            .into_iter()
            .filter_map(|owner| Some((row(owner, reading, view)?, owner)))
            .unzip();
        groups.push(FieldGroup::new(caption, rows));
        owners.push(held);
    }
    (groups, owners)
}

/// Each plate's caption and the rows it holds.
pub(crate) fn plates(
    reading: Option<&WifiReading>,
    view: &WifiView,
) -> Vec<(&'static str, Vec<WifiRow>)> {
    let Some(reading) = reading else {
        return alloc::vec![(RADIO_CAPTION, alloc::vec![WifiRow::Statement(Said::Unread)])];
    };
    if reading.radios.is_err() {
        return alloc::vec![(RADIO_CAPTION, alloc::vec![WifiRow::Statement(Said::Radios)])];
    }
    let mut plates = Vec::with_capacity(4);
    match reading.shown(view) {
        None => plates.push((
            RADIO_CAPTION,
            alloc::vec![WifiRow::Statement(Said::NoRadio)],
        )),
        Some(status) => {
            let mut rows = Vec::with_capacity(3);
            if reading.radios().len() > 1 {
                rows.push(WifiRow::Device);
            }
            rows.extend([WifiRow::Power(status.iface), WifiRow::Status]);
            plates.push((RADIO_CAPTION, rows));
            if let Some(link) = joined(status) {
                plates.push((CONNECTION_CAPTION, connection_rows(status, &link)));
            }
            if status.radio {
                plates.push((NETWORKS_CAPTION, nearby_rows(reading, status, view)));
            }
        }
    }
    plates.push((KNOWN_CAPTION, known_rows(reading, view)));
    plates
}

/// The network `status` is joined to or joining; none while the radio is
/// off.
fn joined(status: &WlanStatus) -> Option<WlanLink> {
    status.link.filter(|_| Standing::of(status).joined())
}

fn connection_rows(status: &WlanStatus, link: &WlanLink) -> Vec<WifiRow> {
    let mut rows = alloc::vec![
        WifiRow::Detail(Detail::Network),
        WifiRow::Detail(Detail::Security)
    ];
    if status.state == WlanState::Connected {
        rows.extend([
            WifiRow::Detail(Detail::Signal),
            WifiRow::Detail(Detail::Channel),
            WifiRow::Detail(Detail::Width),
        ]);
        if link.tx_rate_kbps != 0 {
            rows.push(WifiRow::Detail(Detail::Rate));
        }
        rows.extend([
            WifiRow::Detail(Detail::Address),
            WifiRow::Detail(Detail::AccessPoint),
        ]);
    }
    rows.push(WifiRow::Disconnect(status.iface));
    rows
}

/// The networks in range but the one the radio joined, each with the rows
/// its open join adds, then the network by its name.
fn nearby_rows(reading: &WifiReading, status: &WlanStatus, view: &WifiView) -> Vec<WifiRow> {
    let mut rows = Vec::new();
    match reading.networks.as_deref() {
        _ if reading.networks_of != Some(status.iface) => {
            rows.push(WifiRow::Statement(Said::NetworksUnread));
        }
        Err(_) => rows.push(WifiRow::Statement(Said::Networks)),
        Ok(networks) => {
            let held = joined(status).map(|link| link.network);
            let listed: Vec<&WlanNetworkRecord> = listing_order(networks)
                .into_iter()
                .filter(|network| {
                    held.is_none_or(|held| {
                        network.ssid != held.ssid || network.security.family() != Some(held.family)
                    })
                })
                .collect();
            if listed.is_empty() {
                rows.push(WifiRow::Statement(Said::NoneInRange));
            }
            for network in &listed {
                let seen = Sighting::of(network);
                rows.push(WifiRow::Nearby(seen));
                let target = JoinTarget::Nearby(seen);
                if view.open == Some(target) && asks_passphrase(network) {
                    rows.extend([WifiRow::Passphrase(target), WifiRow::Remember(target)]);
                }
            }
        }
    }
    rows.push(WifiRow::Named);
    if view.open == Some(JoinTarget::Named) {
        rows.extend([WifiRow::NamedName, WifiRow::NamedSecurity]);
        if view.named_family() == SecurityFamily::Personal {
            rows.push(WifiRow::Passphrase(JoinTarget::Named));
        }
        rows.push(WifiRow::Remember(JoinTarget::Named));
    }
    rows
}

fn known_rows(reading: &WifiReading, view: &WifiView) -> Vec<WifiRow> {
    match (&reading.known, reading.chosen_known(view)) {
        (Err(_), _) => alloc::vec![WifiRow::Statement(Said::Known)],
        (Ok(_), None) => alloc::vec![WifiRow::Statement(Said::NoneKnown)],
        (Ok(_), Some(_)) => alloc::vec![
            WifiRow::Known,
            WifiRow::Autojoin,
            WifiRow::Private,
            WifiRow::Forget,
        ],
    }
}

/// The row `owner` is as `reading` and `view` have it, or `None` where what
/// it names is gone.
///
/// The one definition of each row, so a plate built afresh and a row brought
/// in line in place cannot disagree.
pub(crate) fn row(
    owner: WifiRow,
    reading: Option<&WifiReading>,
    view: &WifiView,
) -> Option<FieldRow> {
    let Some(reading) = reading else {
        return (owner == WifiRow::Statement(Said::Unread)).then(|| said(Said::Unread, None));
    };
    let state = access(reading.may_change());
    match (owner.reads(), owner) {
        (_, WifiRow::Statement(which)) => Some(said(which, Some(reading))),
        (Reads::Radios, _) => radio_row(owner, reading, view, state),
        (Reads::Networks, _) => join_row(owner, reading, view, state),
        (Reads::Known, _) => remembered_row(owner, reading, view, state),
        (Reads::Anything, _) => None,
    }
}

/// A row of the radio and its connection.
fn radio_row(
    owner: WifiRow,
    reading: &WifiReading,
    view: &WifiView,
    state: ControlState,
) -> Option<FieldRow> {
    Some(match owner {
        WifiRow::Device => {
            let radios = reading.radios();
            let shown = reading.shown(view)?.iface;
            let names = radios
                .iter()
                .map(|status| String::from(if_name_str(&status.iface)))
                .collect();
            let at = radios.iter().position(|status| status.iface == shown)?;
            FieldRow::new(
                "Device",
                FieldControl::Combo(ComboBox::new(names).with_selected(at)),
            )
        }
        WifiRow::Power(iface) => {
            FieldRow::toggle("Wi-Fi", reading.radio(iface)?.radio).with_state(state)
        }
        WifiRow::Status => status_row(reading.shown(view)?),
        WifiRow::Detail(detail) => detail_row(detail, &joined(reading.shown(view)?)?),
        WifiRow::Disconnect(iface) => {
            let label = Standing::of(reading.radio(iface)?).leave_label();
            button_row("", label, ControlRole::Neutral).with_state(state)
        }
        _ => return None,
    })
}

/// A row of a network in range, or of one joined by its name, and the rows
/// its open join adds.
fn join_row(
    owner: WifiRow,
    reading: &WifiReading,
    view: &WifiView,
    state: ControlState,
) -> Option<FieldRow> {
    Some(match owner {
        WifiRow::Nearby(seen) => nearby_row(reading.seen(seen)?, view, state),
        WifiRow::Passphrase(_) => refused_on(
            FieldRow::new(
                join_label::PASSPHRASE,
                FieldControl::Secret(SecretField::new(PASSPHRASE_MAX)),
            )
            .with_state(state),
            owner,
            view,
        ),
        WifiRow::Remember(_) => FieldRow::new(
            join_label::REMEMBER,
            FieldControl::Checkbox(Checkbox::new("", SelectionState::of(view.remember))),
        )
        .with_description("Joins it again on its own whenever it is in range.")
        .with_state(state),
        WifiRow::Named => {
            let (label, role) = if view.open == Some(JoinTarget::Named) {
                ("Join", ControlRole::Recommended)
            } else {
                ("Join Other Network\u{2026}", ControlRole::Neutral)
            };
            button_row("Other network", label, role)
                .with_description("A network that does not show its name, or one out of view.")
                .with_state(state)
        }
        WifiRow::NamedName => refused_on(
            FieldRow::new(
                join_label::NAME,
                FieldControl::Text(
                    TextField::new()
                        .with_max_len(NAME_TYPED_MAX)
                        .with_text(&view.name),
                ),
            )
            .with_state(state),
            owner,
            view,
        ),
        WifiRow::NamedSecurity => {
            let labels: Vec<&str> = NAMED_SECURITY.iter().map(|(label, _)| *label).collect();
            FieldRow::choice(join_label::SECURITY, &labels, view.security).with_state(state)
        }
        _ => return None,
    })
}

/// A row of the remembered networks: which one, and how it is joined.
fn remembered_row(
    owner: WifiRow,
    reading: &WifiReading,
    view: &WifiView,
    state: ControlState,
) -> Option<FieldRow> {
    let chosen = reading.chosen_known(view)?;
    Some(match owner {
        WifiRow::Known => {
            let known = reading.known();
            let at = known
                .binary_search_by(|record| known_order(&record.network, &chosen.network))
                .ok()?;
            let row = FieldRow::new(
                "Network",
                FieldControl::Combo(ComboBox::new(known_names(reading)).with_selected(at)),
            );
            if chosen.hidden {
                row.with_description("It does not show its name, so it is asked for by name.")
            } else {
                row
            }
        }
        WifiRow::Autojoin => FieldRow::new(
            AUTOJOIN_LABEL,
            FieldControl::Checkbox(Checkbox::new("", SelectionState::of(chosen.autojoin))),
        )
        .with_description("Joins this network on its own whenever it is in range.")
        .with_state(state),
        WifiRow::Private => FieldRow::new(
            PRIVATE_LABEL,
            FieldControl::Checkbox(Checkbox::new("", SelectionState::of(chosen.private))),
        )
        .with_description(
            "Joins from an address made for this network alone, so this computer cannot be \
             followed from one network to another.",
        )
        .with_state(state),
        WifiRow::Forget => {
            button_row("", "Forget This Network\u{2026}", ControlRole::Neutral).with_state(state)
        }
        _ => return None,
    })
}

/// Whether `row` shows what a change to `changed`'s control moves: the radio
/// turned on or off moves its own toggle and what it is doing, choosing
/// another remembered network moves every row of it, and a remembered
/// network's box moves itself.
pub(crate) fn touches(changed: WifiRow, row: WifiRow) -> bool {
    match changed {
        WifiRow::Power(_) => row == changed || row == WifiRow::Status,
        WifiRow::Known => matches!(
            row,
            WifiRow::Known | WifiRow::Autojoin | WifiRow::Private | WifiRow::Forget
        ),
        WifiRow::Remember(_)
        | WifiRow::Autojoin
        | WifiRow::Private
        | WifiRow::Nearby(_)
        | WifiRow::Named
        | WifiRow::Passphrase(_)
        | WifiRow::NamedName => row == changed,
        _ => false,
    }
}

/// `row` as `owner` stands while `view` holds a refused join: marked, and
/// saying why, where the refusal is at fault on it.
fn refused_on(row: FieldRow, owner: WifiRow, view: &WifiView) -> FieldRow {
    let Some((_, why)) = view
        .refused
        .filter(|(target, why)| at_fault(*target, *why) == owner)
    else {
        return row;
    };
    let state = row.state();
    row.with_description(sentence(&format!("{why}")))
        .with_state(ControlState {
            validation: ValidationState::of(false),
            ..state
        })
}

/// The sentence row `which` stands for.
fn said(which: Said, reading: Option<&WifiReading>) -> FieldRow {
    let failed = |error: Option<WlanError>| {
        FieldControl::Unmeasured(error.map_or_else(
            || String::from(crate::machine::UNREAD),
            |error| format!("{error}"),
        ))
    };
    match which {
        Said::Unread => FieldRow::new("Wi-Fi", failed(None)),
        Said::Radios => FieldRow::new(
            "Wi-Fi",
            failed(reading.and_then(|reading| reading.radios.as_ref().err().copied())),
        ),
        Said::NoRadio => FieldRow::new("Device", FieldControl::Reading(String::from("None")))
            .with_description("This computer has no Wi-Fi device, or its driver has not started."),
        Said::NetworksUnread => FieldRow::new(IN_RANGE_LABEL, failed(None)),
        Said::Networks => FieldRow::new(
            IN_RANGE_LABEL,
            failed(reading.and_then(|reading| reading.networks.as_ref().err().copied())),
        ),
        Said::NoneInRange => FieldRow::new(
            IN_RANGE_LABEL,
            FieldControl::Reading(String::from("No other networks")),
        )
        .with_description("Networks are looked for again on their own."),
        Said::Known => FieldRow::new(
            REMEMBERED_LABEL,
            failed(reading.and_then(|reading| reading.known.as_ref().err().copied())),
        ),
        Said::NoneKnown => FieldRow::new(
            REMEMBERED_LABEL,
            FieldControl::Reading(String::from("None")),
        )
        .with_description(
            "A network is remembered once it is joined with Remember this network ticked.",
        ),
    }
}

/// What `status`'s radio is doing, toned where it is joined, and why its
/// last join failed where it did.
fn status_row(status: &WlanStatus) -> FieldRow {
    let standing = Standing::of(status);
    let pill = StatusPill::new(format!("{standing}"));
    let pill = if matches!(standing, Standing::Connected(_)) {
        pill.with_tone(SignalRole::Success)
    } else {
        pill
    };
    let row = FieldRow::new("Status", FieldControl::Status(pill));
    if status.radio && status.outcome == JoinOutcome::Failed {
        return row.with_description(sentence(&format!(
            "the last join failed: {}",
            failure_text(status.failure)
        )));
    }
    row
}

fn detail_row(detail: Detail, link: &WlanLink) -> FieldRow {
    let mac =
        |address: tairix_abi::driver::net::MacAddress| format!("{}", MacAddr(*address.as_octets()));
    let (label, value) = match detail {
        Detail::Network => ("Network", ssid_shown(&link.network.ssid)),
        Detail::Security => ("Security", String::from(security_text(link.security))),
        Detail::Signal => ("Signal", signal_reading(link.quality)),
        Detail::Channel => ("Channel", channel_text(link.channel)),
        Detail::Width => ("Channel width", format!("{} MHz", link.width.mhz())),
        Detail::Rate => ("Transmit rate", rate_text(link.tx_rate_kbps)),
        Detail::Address => ("Address", mac(link.address)),
        Detail::AccessPoint => ("Access point", mac(link.bssid)),
    };
    let row = FieldRow::new(label, FieldControl::Reading(value));
    match detail {
        Detail::Address if link.private => {
            row.with_description("A private address, made for this network alone.")
        }
        Detail::Address => row.with_description("This device's own address."),
        _ => row,
    }
}

/// A network in range: its name, how it is secured, its signal and its
/// bands, whether its name may pass for another's, and its join — a
/// passphrase asked for on rows of its own, a network this computer cannot
/// join said instead.
fn nearby_row(network: &WlanNetworkRecord, view: &WifiView, state: ControlState) -> FieldRow {
    let mut description = format!(
        "{} \u{b7} {} signal",
        security_text(network.security),
        signal_text(network.quality)
    );
    let bands = bands_text(network.bands);
    if !bands.is_empty() {
        description.push_str(" \u{b7} ");
        description.push_str(&bands);
    }
    if network.known {
        description.push_str(" \u{b7} remembered");
    }
    if ssid_mixes_scripts(&network.ssid) {
        description.push_str(" \u{b7} ");
        description.push_str(MIXED_SCRIPTS);
    }
    let name = ssid_shown(&network.ssid);
    if network.security.family().is_none() {
        return FieldRow::new(name, FieldControl::Reading(String::from(NOT_SUPPORTED)))
            .with_description(description);
    }
    let open = view.open == Some(JoinTarget::Nearby(Sighting::of(network)));
    let (label, role) = match (asks_passphrase(network), open) {
        (true, true) => ("Join", ControlRole::Recommended),
        (true, false) => ("Join\u{2026}", ControlRole::Neutral),
        (false, _) => ("Join", ControlRole::Neutral),
    };
    button_row(name, label, role)
        .with_description(description)
        .with_state(state)
}

/// What each remembered network is called in its chooser: its name, with
/// how it is secured after one remembered both ways. The reading holds them
/// in the chooser's order, so a name remembered twice stands beside its twin.
fn known_names(reading: &WifiReading) -> Vec<String> {
    let known = reading.known();
    let named = |at: Option<usize>, ssid: &Ssid| {
        at.and_then(|at| known.get(at))
            .is_some_and(|record| record.network.ssid == *ssid)
    };
    known
        .iter()
        .enumerate()
        .map(|(at, record)| {
            let ssid = &record.network.ssid;
            let name = ssid_shown(ssid);
            let twin = named(at.checked_sub(1), ssid) || named(at.checked_add(1), ssid);
            match (twin, record.network.family) {
                (false, _) => name,
                (true, SecurityFamily::Open) => format!("{name} (open)"),
                (true, SecurityFamily::Personal) => format!("{name} (secured)"),
            }
        })
        .collect()
}

fn button_row(label: impl Into<String>, button: &str, role: ControlRole) -> FieldRow {
    FieldRow::new(
        label,
        FieldControl::Button(Button::new(
            ButtonContent::Label(String::from(button)),
            role,
        )),
    )
}

/// The state a row changing the radios takes: actionable where the caller
/// may change them, else refused under the Authority Mark.
fn access(may_change: bool) -> ControlState {
    if may_change {
        ControlState::idle()
    } else {
        ControlState::idle()
            .with_enabled(false)
            .with_authority(AuthorityState::Denied)
    }
}

/// The question put before `network` is forgotten, whose
/// [`FORGET_ANSWER`] forgets it.
pub(crate) fn forget_question(network: &NetworkKey) -> Option<AlertSpec> {
    let headline = format!("Forget \u{201c}{}\u{201d}?", ssid_shown(&network.ssid));
    let buttons = [
        AlertButton::new("Forget", AlertButtonRole::Destructive).ok()?,
        AlertButton::new("Cancel", AlertButtonRole::Cancel).ok()?,
    ];
    AlertSpec::fitted(
        AlertSeverity::Question,
        &headline,
        "Its passphrase is erased, and this computer no longer joins it on its own.",
        &buttons,
    )
    .ok()
}

#[cfg(test)]
#[path = "wifi_tests.rs"]
mod tests;
