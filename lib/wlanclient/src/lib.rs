//! The one client of `wlan-v1` (`plans/WIRELESS.md` §5): what the `wifi`
//! command, the desktop session and Settings ask the wireless service, and
//! the words they tell a person its answers in.
//!
//! The client adds no authority of its own: the service admits every request
//! by the kernel-attested caller, and a refusal arrives as the
//! [`WlanError::Refused`] it chose, told apart from a service that could not
//! be reached or answered out of shape. A request carrying a passphrase is
//! built in a buffer erased once its call returns, whatever the call
//! answered.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write};

use tairix_abi::reply::{decode_page_reply, decode_status_reply, STATUS_REPLY_LEN};
use tairix_abi::wlan::{
    decode_access_reply, decode_join_reply, signal_bars, AskedJoin, Band, BandSet, Channel, IfName,
    JoinFailure, JoinOutcome, JoinRequest, Listing, NetworkKey, SecurityClass, Ssid, WlanAccess,
    WlanInterfaceRecord, WlanKnownRecord, WlanLink, WlanNetworkRecord, WlanRequest, WlanState,
    WlanStatus, ACCESS_REPLY_LEN, SIGNAL_BAR_EDGES, WLAN_REQUEST_LEN,
};
use tairix_abi::Errno;
use tairix_util::secret::wipe;
use tairix_visible::Faithful;

pub mod trip;

#[cfg(all(feature = "program", target_os = "none"))]
mod rt;
#[cfg(all(feature = "program", target_os = "none"))]
pub use rt::{published_moves, RtTransport};

/// The transport that carries one encoded request to the wireless service.
///
/// On a running system this is an IPC call to
/// [`WLAN_ENDPOINT`](tairix_abi::wlan::WLAN_ENDPOINT); in tests, a service
/// in memory.
pub trait Transport {
    /// Send `request`, writing the reply into `reply` and answering its
    /// length.
    ///
    /// # Errors
    ///
    /// The kernel's refusal of the call.
    fn call(&mut self, request: &[u8], reply: &mut [u8]) -> Result<usize, Errno>;
}

/// Why a request came to nothing.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WlanError {
    /// The wireless service could not be reached: the kernel refused the call.
    Unreachable(Errno),
    /// The request was refused, by the service or because the protocol cannot
    /// carry it.
    Refused(Errno),
    /// The service's answer is not one the protocol allows.
    Malformed,
}

impl WlanError {
    /// The one error code it stands for, as a reading that forwards it gives
    /// it.
    #[must_use]
    pub const fn errno(self) -> Errno {
        match self {
            Self::Unreachable(errno) | Self::Refused(errno) => errno,
            Self::Malformed => Errno::BadMagic,
        }
    }
}

/// Worded once for every surface, and without the full stop a sentence of
/// the surface's own ends it with.
impl fmt::Display for WlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Unreachable(Errno::NotFound) => "the wireless service is not running",
            Self::Unreachable(Errno::TimedOut) => "the wireless service did not answer in time",
            Self::Unreachable(errno) => {
                return write!(f, "the wireless service could not be reached: {errno}");
            }
            Self::Refused(Errno::PermissionDenied) => {
                "only an administrator or the person at this computer can see or change Wi-Fi"
            }
            Self::Refused(Errno::ReadOnly) => {
                "only an administrator can change Wi-Fi on this computer"
            }
            Self::Refused(Errno::NotFound) => "there is no such Wi-Fi interface or network",
            Self::Refused(Errno::DeviceOffline) => "the Wi-Fi radio is off",
            Self::Refused(Errno::DeviceFault) => "the Wi-Fi radio has failed",
            Self::Refused(Errno::LengthOutOfRange) => {
                "the passphrase is not one this network can use"
            }
            Self::Refused(Errno::OutOfRange) => "the wireless service does not take that request",
            Self::Refused(Errno::NoSpace) => "no more networks can be remembered",
            Self::Refused(Errno::Busy) => "Wi-Fi is not ready yet; try again in a moment",
            Self::Refused(errno) => return write!(f, "the wireless service refused: {errno}"),
            Self::Malformed => "the wireless service answered out of shape",
        };
        f.write_str(text)
    }
}

/// How a join stands, read from its radio's status.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum JoinProgress {
    /// Still under way.
    Joining,
    /// Joined.
    Connected(WlanLink),
    /// It failed; the code is the status or reason code the network gave.
    Failed {
        /// Why.
        failure: JoinFailure,
        /// The code.
        code: u16,
    },
    /// Another join, a disconnect, or the radio turned off took its place.
    Superseded,
}

/// The wireless service's client.
pub struct Client<T: Transport> {
    transport: T,
    /// What listings are answered into, kept between calls: only the part a
    /// reply fills is ever read.
    reply: Vec<u8>,
}

impl<T: Transport> Client<T> {
    /// A client calling over `transport`.
    pub const fn new(transport: T) -> Self {
        Self {
            transport,
            reply: Vec::new(),
        }
    }

    /// Send `request`, answering the reply's length in `reply` once its
    /// status says the service took it. The request buffer is erased once
    /// the call returns.
    fn call(
        transport: &mut T,
        request: &WlanRequest<'_>,
        reply: &mut [u8],
    ) -> Result<usize, WlanError> {
        let mut frame = [0u8; WLAN_REQUEST_LEN];
        let sent = match request.encode(&mut frame) {
            Ok(len) => transport
                .call(&frame[..len], reply)
                .map_err(WlanError::Unreachable),
            Err(errno) => Err(WlanError::Refused(errno)),
        };
        wipe(&mut frame);
        let len = sent?;
        if len < STATUS_REPLY_LEN {
            return Err(WlanError::Malformed);
        }
        decode_status_reply(&reply[..len]).map_err(WlanError::Refused)?;
        Ok(len)
    }

    fn call_status(&mut self, request: &WlanRequest<'_>) -> Result<(), WlanError> {
        let mut reply = [0u8; STATUS_REPLY_LEN];
        Self::call(&mut self.transport, request, &mut reply).map(drop)
    }

    /// Read a listing whole, its one reply shaped as `listing` says,
    /// decoding each record with `decode`.
    fn list<R>(
        &mut self,
        request: &WlanRequest<'_>,
        listing: Listing,
        decode: impl Fn(&[u8]) -> Result<R, Errno>,
    ) -> Result<Vec<R>, WlanError> {
        let needed = listing.reply_len();
        if self.reply.len() < needed {
            self.reply.resize(needed, 0);
        }
        let len = Self::call(&mut self.transport, request, &mut self.reply[..needed])?;
        let (_, body) = decode_page_reply(&self.reply[..len], listing.width, listing.most)
            .map_err(|_| WlanError::Malformed)?;
        body.chunks_exact(listing.width)
            .map(|record| decode(record).map_err(|_| WlanError::Malformed))
            .collect()
    }

    /// What this caller may do: read the radios, change what they do, or
    /// neither.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn access(&mut self) -> Result<WlanAccess, WlanError> {
        let mut reply = [0u8; ACCESS_REPLY_LEN];
        let len = Self::call(&mut self.transport, &WlanRequest::Access, &mut reply)?;
        decode_access_reply(&reply[..len]).map_err(|_| WlanError::Malformed)
    }

    /// The radios.
    ///
    /// # Errors
    ///
    /// [`WlanError`]; a listing longer than the service can follow radios is
    /// [`WlanError::Malformed`].
    pub fn interfaces(&mut self) -> Result<Vec<WlanInterfaceRecord>, WlanError> {
        self.list(
            &WlanRequest::Interfaces,
            Listing::INTERFACES,
            WlanInterfaceRecord::from_bytes,
        )
    }

    /// The status of the radio `iface`.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn status(&mut self, iface: IfName) -> Result<WlanStatus, WlanError> {
        let mut reply = [0u8; tairix_abi::wlan::WLAN_STATUS_REPLY_LEN];
        let len = Self::call(
            &mut self.transport,
            &WlanRequest::Status { iface },
            &mut reply,
        )?;
        WlanStatus::decode_reply(&reply[..len]).map_err(|_| WlanError::Malformed)
    }

    /// Ask the radio `iface` to scan; what it finds is read with
    /// [`Self::networks`] once its status counts another finished scan.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn scan(&mut self, iface: IfName) -> Result<(), WlanError> {
        self.call_status(&WlanRequest::Scan { iface })
    }

    /// The networks the radio `iface` last saw.
    ///
    /// # Errors
    ///
    /// [`WlanError`]; a listing longer than a scan can hold is
    /// [`WlanError::Malformed`].
    pub fn networks(&mut self, iface: IfName) -> Result<Vec<WlanNetworkRecord>, WlanError> {
        self.list(
            &WlanRequest::Networks { iface },
            Listing::NETWORKS,
            WlanNetworkRecord::from_bytes,
        )
    }

    /// Join a network, answering the join's number; its outcome is read with
    /// [`Self::progress`] once the wireless notice moves.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn join(&mut self, join: &JoinRequest<'_>) -> Result<u32, WlanError> {
        let mut reply = [0u8; tairix_abi::wlan::JOIN_REPLY_LEN];
        let len = Self::call(&mut self.transport, &WlanRequest::Join(*join), &mut reply)?;
        decode_join_reply(&reply[..len]).map_err(|_| WlanError::Malformed)
    }

    /// How the join numbered `attempt` on the radio `iface` stands.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn progress(&mut self, iface: IfName, attempt: u32) -> Result<JoinProgress, WlanError> {
        let status = self.status(iface)?;
        Ok(progress_of(&status, attempt))
    }

    /// Leave the network the radio `iface` is joined to.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn disconnect(&mut self, iface: IfName) -> Result<(), WlanError> {
        self.call_status(&WlanRequest::Disconnect { iface })
    }

    /// The remembered networks.
    ///
    /// # Errors
    ///
    /// [`WlanError`]; a listing longer than the store can hold is
    /// [`WlanError::Malformed`].
    pub fn known(&mut self) -> Result<Vec<WlanKnownRecord>, WlanError> {
        self.list(
            &WlanRequest::Known,
            Listing::KNOWN,
            WlanKnownRecord::from_bytes,
        )
    }

    /// Forget `network`.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn forget(&mut self, network: NetworkKey) -> Result<(), WlanError> {
        self.call_status(&WlanRequest::Forget { network })
    }

    /// Turn joining `network` on its own on or off.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn set_autojoin(&mut self, network: NetworkKey, on: bool) -> Result<(), WlanError> {
        self.call_status(&WlanRequest::SetAutojoin { network, on })
    }

    /// Turn joining `network` from its private address on or off.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn set_private(&mut self, network: NetworkKey, on: bool) -> Result<(), WlanError> {
        self.call_status(&WlanRequest::SetPrivate { network, on })
    }

    /// Turn the radio `iface` on or off.
    ///
    /// # Errors
    ///
    /// [`WlanError`].
    pub fn set_radio(&mut self, iface: IfName, on: bool) -> Result<(), WlanError> {
        self.call_status(&WlanRequest::SetRadio { iface, on })
    }
}

/// A network's name as a terminal shows it: its text as it is, but a
/// backslash doubled and every byte of what is not text, of a character the
/// one rule for showing text from elsewhere escapes, of a blank other than the
/// space itself, or of a space leading or trailing it as `\xHH` — so a name
/// can neither act on a terminal nor hide what tells it from another, and
/// [`ssid_parse`] reads any name back from it. A name written wholly in letters
/// that look like another script's is shown as written:
/// [`ssid_mixes_scripts`] marks only a name that mixes them.
#[must_use]
pub fn ssid_shown(ssid: &Ssid) -> String {
    let bytes = ssid.as_bytes();
    let (lead, trail) = text_between_edges(bytes);
    let mut out = String::new();
    let mut rule = Faithful::default();
    let escape = |out: &mut String, bytes: &[u8]| {
        for byte in bytes {
            let _ = write!(out, "\\x{byte:02x}");
        }
    };
    let mut at = 0;
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            let edge = at < lead || at >= trail;
            if ch == '\\' {
                out.push_str("\\\\");
            } else if rule.escapes(ch) || (edge && ch.is_whitespace()) || passes_for_a_space(ch) {
                escape(&mut out, ch.encode_utf8(&mut [0u8; 4]).as_bytes());
            } else {
                out.push(ch);
            }
            at += ch.len_utf8();
        }
        escape(&mut out, chunk.invalid());
        at += chunk.invalid().len();
    }
    out
}

/// Whether `ch` draws as a space without being one: a name holding it could
/// pass for one spelled with the space.
fn passes_for_a_space(ch: char) -> bool {
    (ch.is_whitespace() && ch != ' ') || ch == '\u{2800}'
}

/// Where the text of `bytes` begins after its leading whitespace, and where
/// its trailing whitespace begins.
fn text_between_edges(bytes: &[u8]) -> (usize, usize) {
    let (mut lead, mut trail, mut at) = (None, 0, 0);
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            if !ch.is_whitespace() {
                lead.get_or_insert(at);
                trail = at + ch.len_utf8();
            }
            at += ch.len_utf8();
        }
        if !chunk.invalid().is_empty() {
            lead.get_or_insert(at);
            at += chunk.invalid().len();
            trail = at;
        }
    }
    (lead.unwrap_or(at), trail)
}

/// Whether a network's name mixes scripts as an impersonation would, so a
/// surface can mark it with [`tairix_visible::MIXED_SCRIPTS`].
#[must_use]
pub fn ssid_mixes_scripts(ssid: &Ssid) -> bool {
    tairix_visible::mixes_scripts(&String::from_utf8_lossy(ssid.as_bytes()))
}

/// `status` as a surface draws it: what none shows — the scans run, the join
/// attempt it is on, the failure's raw code, the join a caller asked for, the
/// link's signal in dBm and when it was joined — set aside, so a change to them
/// alone redraws nothing.
#[must_use]
pub const fn drawn_status(status: &WlanStatus) -> WlanStatus {
    let link = match status.link {
        Some(link) => Some(WlanLink {
            signal_dbm: 0,
            since_ns: 0,
            ..link
        }),
        None => None,
    };
    WlanStatus {
        scans: 0,
        attempt: 0,
        failure_code: 0,
        asked: AskedJoin::NONE,
        link,
        ..*status
    }
}

/// `network` as a list draws it: its strength by bars alone, and what no list
/// shows — its signal in dBm, how many access points it was heard from — set
/// aside, so a reading that moves no bar redraws nothing.
#[must_use]
pub const fn drawn_network(network: &WlanNetworkRecord) -> WlanNetworkRecord {
    let quality = match signal_bars(network.quality) {
        0 => 0,
        bars => SIGNAL_BAR_EDGES[bars as usize - 1],
    };
    WlanNetworkRecord {
        signal_dbm: 0,
        quality,
        bss_count: 0,
        ..*network
    }
}

/// Whether two readings of a radio's networks draw alike: the same networks in
/// the same order, alike as [`drawn_network`] has them, or the same failure.
#[must_use]
pub fn networks_draw_alike(
    held: &Result<Vec<WlanNetworkRecord>, WlanError>,
    fresh: &Result<Vec<WlanNetworkRecord>, WlanError>,
) -> bool {
    match (held, fresh) {
        (Ok(held), Ok(fresh)) => {
            held.len() == fresh.len()
                && held
                    .iter()
                    .zip(fresh)
                    .all(|(held, fresh)| drawn_network(held) == drawn_network(fresh))
        }
        (held, fresh) => held == fresh,
    }
}

/// What a radio is doing, worded once for every surface.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Standing {
    /// The radio is off.
    Off,
    /// On, and joined to nothing.
    NotConnected,
    /// Joining the network named, where the radio has said which.
    Joining(Option<Ssid>),
    /// Joined to the network named.
    Connected(Ssid),
    /// Leaving the network.
    Disconnecting,
}

impl Standing {
    /// What `status` says its radio is doing.
    #[must_use]
    pub fn of(status: &WlanStatus) -> Self {
        if !status.radio {
            return Self::Off;
        }
        let named = status.link.map(|link| link.network.ssid);
        match (status.state, named) {
            (WlanState::Connected, Some(ssid)) => Self::Connected(ssid),
            (WlanState::Joining, ssid) => Self::Joining(ssid),
            (WlanState::Disconnecting, _) => Self::Disconnecting,
            _ => Self::NotConnected,
        }
    }

    /// Whether the radio is joined to a network, or joining one, so it may
    /// be asked to leave.
    #[must_use]
    pub const fn joined(&self) -> bool {
        matches!(self, Self::Connected(_) | Self::Joining(_))
    }

    /// What the control asking the radio to leave says: to stop a join under
    /// way, or to leave the network joined.
    #[must_use]
    pub const fn leave_label(&self) -> &'static str {
        match self {
            Self::Joining(_) => "Stop Joining",
            _ => "Disconnect",
        }
    }
}

/// What a network this system cannot join is said to be, wherever it is
/// listed.
pub const NOT_SUPPORTED: &str = "Not supported";

/// A network in range as a listing tells it from another: its name and how it
/// is secured, since one name may be offered secured in more than one way.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Sighting {
    /// Its name.
    pub ssid: Ssid,
    /// How it is secured.
    pub security: SecurityClass,
}

impl Sighting {
    /// How `network` is told apart.
    #[must_use]
    pub const fn of(network: &WlanNetworkRecord) -> Self {
        Self {
            ssid: network.ssid,
            security: network.security,
        }
    }
}

impl fmt::Display for Standing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("Off"),
            Self::NotConnected => f.write_str("Not connected"),
            Self::Joining(Some(ssid)) => {
                write!(f, "Joining \u{201c}{}\u{201d}\u{2026}", ssid_shown(ssid))
            }
            Self::Joining(None) => f.write_str("Joining\u{2026}"),
            Self::Connected(ssid) => write!(f, "Connected to \u{201c}{}\u{201d}", ssid_shown(ssid)),
            Self::Disconnecting => f.write_str("Disconnecting\u{2026}"),
        }
    }
}

/// The network name `text` spells in [`ssid_shown`]'s form.
///
/// # Errors
///
/// [`Errno::OutOfRange`] for a backslash that begins neither `\\` nor
/// `\xHH`, and [`Errno::LengthOutOfRange`] for a name past 32 octets.
pub fn ssid_parse(text: &str) -> Result<Ssid, Errno> {
    let mut octets = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte != b'\\' {
            octets.push(byte);
            continue;
        }
        match rest {
            [b'\\', after @ ..] => {
                octets.push(b'\\');
                rest = after;
            }
            [b'x', high, low, after @ ..] => {
                let digit = |byte: u8| char::from(byte).to_digit(16).ok_or(Errno::OutOfRange);
                let value = digit(*high)? * 16 + digit(*low)?;
                octets.push(u8::try_from(value).map_err(|_| Errno::OutOfRange)?);
                rest = after;
            }
            _ => return Err(Errno::OutOfRange),
        }
    }
    Ssid::new(&octets)
}

/// How the join numbered `attempt`, one a caller asked for, stands, from a
/// radio's `status`: its own outcome, whatever the radio joined on its own
/// since.
#[must_use]
pub fn progress_of(status: &WlanStatus, attempt: u32) -> JoinProgress {
    let asked = status.asked;
    if asked.attempt != attempt {
        return JoinProgress::Superseded;
    }
    match asked.outcome {
        JoinOutcome::Connected => match status.link {
            Some(link) if status.attempt == attempt => JoinProgress::Connected(link),
            _ => JoinProgress::Superseded,
        },
        JoinOutcome::Failed if asked.failure == JoinFailure::Superseded => JoinProgress::Superseded,
        JoinOutcome::Failed => JoinProgress::Failed {
            failure: asked.failure,
            code: asked.code,
        },
        JoinOutcome::None | JoinOutcome::Joining => JoinProgress::Joining,
    }
}

/// How a network is secured, as a person reads it.
#[must_use]
pub const fn security_text(security: SecurityClass) -> &'static str {
    match security {
        SecurityClass::Open => "Open",
        SecurityClass::Wpa2Personal => "WPA2 Personal",
        SecurityClass::Wpa3Personal => "WPA3 Personal",
        SecurityClass::Wpa3Transition => "WPA2/WPA3 Personal",
        SecurityClass::Enterprise => "Enterprise",
        SecurityClass::Unsupported => "WEP, TKIP or WPA",
    }
}

/// A band's frequency in gigahertz, without the unit.
const fn gigahertz(band: Band) -> &'static str {
    match band {
        Band::Ghz2_4 => "2.4",
        Band::Ghz5 => "5",
        Band::Ghz6 => "6",
    }
}

/// The bands of `set`, as a person reads them: `2.4 and 5 GHz`; empty for
/// none.
#[must_use]
pub fn bands_text(set: BandSet) -> String {
    let held: Vec<&str> = Band::ALL
        .into_iter()
        .filter(|band| set.contains(*band))
        .map(gigahertz)
        .collect();
    let mut out = String::new();
    for (at, band) in held.iter().enumerate() {
        if at > 0 {
            out.push_str(if at + 1 == held.len() { " and " } else { ", " });
        }
        out.push_str(band);
    }
    if !out.is_empty() {
        out.push_str(" GHz");
    }
    out
}

/// A signal of `quality`, 0–100, in a word: its bars, as a person reads
/// them.
#[must_use]
pub const fn signal_text(quality: u8) -> &'static str {
    match signal_bars(quality) {
        0 => "Weak",
        1 => "Fair",
        2 => "Good",
        _ => "Excellent",
    }
}

/// A signal of `quality`, 0–100, in a word and as a percentage:
/// `Excellent (78%)`.
#[must_use]
pub fn signal_reading(quality: u8) -> String {
    alloc::format!("{} ({quality}%)", signal_text(quality))
}

/// A channel and its band: `36 (5 GHz)`.
#[must_use]
pub fn channel_text(channel: Channel) -> String {
    alloc::format!("{} ({} GHz)", channel.number(), gigahertz(channel.band()))
}

/// A transmit rate of `kbps`, to a tenth of a megabit: `866.7 Mbit/s`.
#[must_use]
pub fn rate_text(kbps: u32) -> String {
    alloc::format!("{}.{} Mbit/s", kbps / 1000, kbps % 1000 / 100)
}

/// `networks` in the order a surface lists them: the one joined, then those
/// remembered, then the rest this system can join, then those it cannot, each
/// by the bars of its strength and then by name, so a reading that moves no
/// bar moves no row. A network that hides its name is left out: it is joined
/// by name instead.
#[must_use]
pub fn listing_order(networks: &[WlanNetworkRecord]) -> Vec<&WlanNetworkRecord> {
    let mut listed: Vec<&WlanNetworkRecord> = networks
        .iter()
        .filter(|network| !network.ssid.is_empty())
        .collect();
    let rank = |network: &WlanNetworkRecord| {
        (
            !network.connected,
            !network.known,
            network.security.family().is_none(),
        )
    };
    listed.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then(signal_bars(b.quality).cmp(&signal_bars(a.quality)))
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    listed
}

/// What a join failure tells a person, without the full stop a sentence of
/// the surface's own ends it with.
#[must_use]
pub const fn failure_text(failure: JoinFailure) -> &'static str {
    match failure {
        JoinFailure::None => "it has not failed",
        JoinFailure::WrongPassphrase => "the passphrase is not this network's",
        JoinFailure::NotFound => "no such network is in range",
        JoinFailure::Refused => "the network refused the connection",
        JoinFailure::NoAnswer => "the network stopped answering",
        JoinFailure::Unsupported => "the network's security is not one this computer can use",
        JoinFailure::DeviceFault => "the Wi-Fi radio failed",
        JoinFailure::Superseded => "another request took its place",
        JoinFailure::Lost => "the connection was lost",
        JoinFailure::SecurityCheck => {
            "the network's security did not check out: its access point may be an impostor"
        }
    }
}

#[cfg(test)]
mod tests;
