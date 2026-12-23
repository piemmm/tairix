//! `wlanchan-v1`: the control channel a Wi-Fi radio's driver serves to the
//! wireless service (`plans/WIRELESS.md` §3).
//!
//! A radio serves two channels: `netchan-v1` carries its Ethernet-framed data
//! to the network stack, and this one carries everything else — the radio's
//! facts, scans and their results, joins, keys, the controlled port, and
//! the EAPOL and SAE frames the station's handshakes exchange — to `wland`.
//! The stack never sees a management frame and `wland` never sees a data
//! frame.
//!
//! The driver serves a call endpoint from [`WLAN_CHANNEL_ENDPOINTS`], bound
//! restricted-sender to holders of
//! [`CapabilityId::NET_RAW`](crate::CapabilityId::NET_RAW) — the handshake
//! frames are link-layer frames — and admits the wireless service's account
//! alone ([`crate::wlan::from_wireless_service`]), then only the instance
//! attached. Events go to the port `wland` names in
//! [`WlanChannelRequest::Attach`]; they are small, and scan results are
//! pulled with [`WlanChannelRequest::Results`] rather than pushed, so a scan
//! cannot flood the port.
//!
//! Every join carries an id the host chose, and every request and event
//! about that join names it: the driver answers [`Errno::Stale`] for a
//! request about a join it has left, and the host ignores an event about a
//! join it has abandoned, so neither side can credit one join's frames to
//! another.
//!
//! Every frame is little-endian: a request is a header — magic, version,
//! operation — and that operation's body; a reply is the shared status word
//! and, for the operations answering data, its body. Every decode is total
//! and fails closed, and a frame carrying a key or credential is wiped by
//! whichever side owns its buffer once the call resolves.

use crate::driver::net::{AttachedTo, MacAddress, MAC_ADDRESS_LEN};
use crate::hwtree::NodeEndpointBlock;
use crate::le::{decode_bool, Reader, Writer};
use crate::reply::{decode_status_reply, encode_status_reply, STATUS_REPLY_LEN};
use crate::wlan::{
    Akm, AkmSet, BandSet, Channel, ChannelWidth, Cipher, CipherSet, Ssid, PASSPHRASE_MAX,
};
use crate::Errno;

/// The device-channel call endpoints, one per radio's hardware-tree node; a
/// driver binds the id of the node it was loaded for.
pub const WLAN_CHANNEL_ENDPOINTS: NodeEndpointBlock = NodeEndpointBlock::tagged(*b"WC");

/// `compatible` of the child node a radio's driver publishes to advertise its
/// control channel, beside its `tairix,netchan`.
pub const WLANCHAN_NODE_COMPATIBLE: &[u8] = b"tairix,wlanchan";

/// Magic of a request (`"WCRQ"`).
pub const WLAN_CHANNEL_REQUEST_MAGIC: u32 = u32::from_le_bytes(*b"WCRQ");

/// Magic of an event (`"WCEV"`).
pub const WLAN_CHANNEL_EVENT_MAGIC: u32 = u32::from_le_bytes(*b"WCEV");

/// The `wlanchan-v1` protocol version.
pub const WLAN_CHANNEL_VERSION_V1: u16 = 1;

/// High tag of a wireless service's event-port id (see
/// [`wlan_notify_endpoint_for`]).
const WLAN_NOTIFY_ENDPOINT_TAG: u64 = 0x574E_0000_0000_0000;

/// Event ports one wireless-service process can name: the slot is a byte.
pub const WLAN_NOTIFY_SLOTS: u64 = crate::ipc::TAGGED_PORT_SLOTS;

/// The event-port id the wireless service binds for its `index`th radio: its
/// task id and the slot under a fixed tag, so it is non-reserved, collision
/// free, and bound without privilege; the service admits only the driver
/// instance it attached. [`None`] for an `index` past [`WLAN_NOTIFY_SLOTS`].
#[must_use]
pub const fn wlan_notify_endpoint_for(pid: u64, index: u64) -> Option<u64> {
    if index >= WLAN_NOTIFY_SLOTS {
        return None;
    }
    Some(crate::ipc::tagged_port(
        WLAN_NOTIFY_ENDPOINT_TAG,
        pid,
        index,
    ))
}

/// Whether `id` is one of the event ports [`wlan_notify_endpoint_for`]
/// derives for `pid`: the only ports a radio's driver is told to send to.
#[must_use]
pub const fn is_wlan_notify_endpoint_of(pid: u64, id: u64) -> bool {
    crate::ipc::is_tagged_port_of(WLAN_NOTIFY_ENDPOINT_TAG, pid, id)
}

/// The Ethernet type of an EAPOL frame (IEEE 802.1X-2010 §11.1): the one data
/// frame a radio's driver diverts to this channel instead of the network
/// stack, and the only one it passes while the port is closed.
pub const ETHERTYPE_EAPOL: u16 = 0x888e;

/// SSIDs one scan probes for.
pub const MAX_SCAN_SSIDS: usize = 8;
/// Channels one scan names; none means every channel the radio may use.
pub const MAX_SCAN_CHANNELS: usize = 64;
/// Channels a radio's regulatory report lists.
pub const MAX_DEVICE_CHANNELS: usize = 64;
/// Information-element bytes a BSS record carries: the 802.11 body bound.
pub const MAX_BSS_IES: usize = 2304;
/// Information-element bytes a join adds to its association request.
pub const MAX_JOIN_IES: usize = 256;
/// Information-element bytes an association request is reported with.
pub const MAX_ASSOC_IES: usize = 512;
/// An EAPOL frame's bytes.
pub const MAX_EAPOL: usize = 2048;
/// An SAE authentication body's bytes.
pub const MAX_SAE_BODY: usize = 1024;
/// A key's bytes.
pub const MAX_KEY: usize = 32;
/// BSS records one results page carries.
pub const RESULTS_LIMIT_MAX: u16 = 16;
/// BSS records a driver's table holds: a fixed containment bound, so a
/// beacon flood cannot grow the driver.
pub const BSS_TABLE_MAX: usize = 128;

const HEADER_LEN: usize = 8;

/// What a radio can do beyond the base vocabulary.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct DeviceFeatures(u16);

impl DeviceFeatures {
    /// It relays SAE authentication frames for the host to run.
    pub const SAE_HOST: Self = Self(1 << 0);
    /// Its firmware runs SAE and the 4-way given the password.
    pub const SAE_OFFLOAD: Self = Self(1 << 1);
    /// It protects management frames.
    pub const MFP: Self = Self(1 << 2);
    /// It scans from an address it is given.
    pub const SCAN_ADDRESS: Self = Self(1 << 3);
    /// It joins from an address it is given.
    pub const SET_ADDRESS: Self = Self(1 << 4);
    /// It saves power while joined.
    pub const POWER_SAVE: Self = Self(1 << 5);
    /// It reports a signal crossing thresholds it is given.
    pub const SIGNAL_THRESHOLDS: Self = Self(1 << 6);
    /// Its association request carries every element a join gives it, not
    /// the RSNE alone: the host's RSNXE among them, which SAE's
    /// hash-to-element needs.
    pub const JOIN_ELEMENTS: Self = Self(1 << 7);

    const DEFINED: u16 = 0xff;

    /// No feature.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// The set `bits` encode.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an undefined bit.
    pub const fn from_bits(bits: u16) -> Result<Self, Errno> {
        if bits & !Self::DEFINED != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(bits))
    }

    /// Its bits.
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Whether every feature of `other` is in it.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// It with `other`'s features added.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A channel's regulatory standing.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ChannelFlags(u8);

impl ChannelFlags {
    /// Not usable in this country.
    pub const DISABLED: Self = Self(1 << 0);
    /// Listen only: no probe may be sent until a beacon is heard.
    pub const PASSIVE: Self = Self(1 << 1);
    /// Radar detection applies.
    pub const RADAR: Self = Self(1 << 2);

    const DEFINED: u8 = 0b111;

    /// No restriction.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// The flags `bits` encode.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an undefined bit.
    pub const fn from_bits(bits: u8) -> Result<Self, Errno> {
        if bits & !Self::DEFINED != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(bits))
    }

    /// Its bits.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether every flag of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// It with `other`'s flags added.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A channel the radio may use and how.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct RegChannel {
    /// The channel.
    pub channel: Channel,
    /// Its standing.
    pub flags: ChannelFlags,
    /// The most it may transmit, dBm.
    pub max_power_dbm: i8,
}

/// A radio's regulatory channel list: at most [`MAX_DEVICE_CHANNELS`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RegChannels {
    count: u8,
    list: [RegChannel; MAX_DEVICE_CHANNELS],
}

const FILLER_REG: RegChannel = RegChannel {
    channel: Channel::FILLER,
    flags: ChannelFlags::empty(),
    max_power_dbm: 0,
};

impl RegChannels {
    /// The list `channels`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for more than [`MAX_DEVICE_CHANNELS`].
    pub fn new(channels: &[RegChannel]) -> Result<Self, Errno> {
        if channels.len() > MAX_DEVICE_CHANNELS {
            return Err(Errno::LengthOutOfRange);
        }
        let mut list = [FILLER_REG; MAX_DEVICE_CHANNELS];
        list[..channels.len()].copy_from_slice(channels);
        Ok(Self {
            count: u8::try_from(channels.len()).map_err(|_| Errno::LengthOutOfRange)?,
            list,
        })
    }

    /// Its channels.
    #[must_use]
    pub fn as_slice(&self) -> &[RegChannel] {
        &self.list[..usize::from(self.count)]
    }
}

/// A radio's facts, as [`WlanChannelRequest::Info`] answers them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DeviceInfo {
    /// Its hardware address.
    pub permanent: MacAddress,
    /// The bands it serves.
    pub bands: BandSet,
    /// The ciphers it installs keys for.
    pub ciphers: CipherSet,
    /// The AKMs it can join with.
    pub akms: AkmSet,
    /// Its further abilities.
    pub features: DeviceFeatures,
    /// SSIDs one scan may probe for, at most [`MAX_SCAN_SSIDS`].
    pub max_scan_ssids: u8,
    /// The country its regulatory rules are for (ISO 3166 alpha-2, or `XX`
    /// for the world).
    pub country: [u8; 2],
    /// Its regulatory channel list.
    pub channels: RegChannels,
}

/// Whether `alpha2` is a country code's shape: two ASCII capitals.
fn is_country(alpha2: [u8; 2]) -> bool {
    alpha2.iter().all(u8::is_ascii_uppercase)
}

impl DeviceInfo {
    fn check(&self) -> Result<(), Errno> {
        if usize::from(self.max_scan_ssids) > MAX_SCAN_SSIDS {
            return Err(Errno::LengthOutOfRange);
        }
        if !is_country(self.country) {
            return Err(Errno::OutOfRange);
        }
        Ok(())
    }

    /// Encode the reply carrying it into `out`.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short `out`; [`Errno::LengthOutOfRange`]
    /// or [`Errno::OutOfRange`] for a scan-SSID count past its bound or a
    /// country that is not two capitals.
    pub fn encode_reply(&self, out: &mut [u8]) -> Result<usize, Errno> {
        self.check()?;
        let mut w = Writer::new(out);
        w.bytes(&encode_status_reply(Ok(())))?;
        w.bytes(self.permanent.as_octets())?;
        w.u8(self.bands.bits())?;
        w.u8(self.akms.bits())?;
        w.u16(self.ciphers.bits())?;
        w.u16(self.features.bits())?;
        w.u8(self.max_scan_ssids)?;
        w.bytes(&self.country)?;
        w.u8(self.channels.count)?;
        for reg in self.channels.as_slice() {
            put_channel(&mut w, reg.channel)?;
            w.u8(reg.flags.bits())?;
            w.bytes(&reg.max_power_dbm.to_le_bytes())?;
        }
        Ok(w.written())
    }

    /// Decode an [`WlanChannelRequest::Info`] reply.
    ///
    /// # Errors
    ///
    /// The driver's refusal, or [`Errno::LengthOutOfRange`] /
    /// [`Errno::OutOfRange`] for a malformed body.
    pub fn decode_reply(bytes: &[u8]) -> Result<Self, Errno> {
        decode_status_reply(bytes)?;
        let mut r = Reader::starting_at(bytes, STATUS_REPLY_LEN);
        let permanent = mac(&mut r)?;
        let bands = BandSet::from_bits(r.u8()?)?;
        let akms = AkmSet::from_bits(r.u8()?)?;
        let ciphers = CipherSet::from_bits(r.u16()?)?;
        let features = DeviceFeatures::from_bits(r.u16()?)?;
        let max_scan_ssids = r.u8()?;
        let country = [r.u8()?, r.u8()?];
        let count = usize::from(r.u8()?);
        if count > MAX_DEVICE_CHANNELS {
            return Err(Errno::LengthOutOfRange);
        }
        let mut list = [FILLER_REG; MAX_DEVICE_CHANNELS];
        for slot in &mut list[..count] {
            *slot = RegChannel {
                channel: Channel::read(r.take(Channel::WIRE_LEN)?)?,
                flags: ChannelFlags::from_bits(r.u8()?)?,
                max_power_dbm: i8::from_le_bytes([r.u8()?]),
            };
        }
        if !r.exhausted() {
            return Err(Errno::LengthOutOfRange);
        }
        let info = Self {
            permanent,
            bands,
            ciphers,
            akms,
            features,
            max_scan_ssids,
            country,
            channels: RegChannels::new(&list[..count])?,
        };
        info.check()?;
        Ok(info)
    }
}

/// The largest [`WlanChannelRequest::Info`] reply.
pub const INFO_REPLY_MAX: usize = STATUS_REPLY_LEN + MAC_ADDRESS_LEN + 10 + MAX_DEVICE_CHANNELS * 4;

fn mac(r: &mut Reader<'_>) -> Result<MacAddress, Errno> {
    MacAddress::read(r.take(MAC_ADDRESS_LEN)?, 0).ok_or(Errno::LengthOutOfRange)
}

/// A scan's parameters.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ScanRequest {
    /// Names the scan in its [`WlanEvent::ScanDone`].
    pub id: u32,
    /// Probe rather than only listen.
    pub active: bool,
    /// The address probes go from; [`None`] for the radio's current one.
    pub address: Option<MacAddress>,
    ssid_count: u8,
    ssids: [Ssid; MAX_SCAN_SSIDS],
    channel_count: u8,
    channels: [Channel; MAX_SCAN_CHANNELS],
}

impl ScanRequest {
    /// A scan of `channels` (none: every channel the radio may use). An
    /// active scan probes for every network and, by name, for each of
    /// `ssids` — the hidden networks a wildcard probe does not reveal.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for more SSIDs or channels than a scan
    /// carries, or SSIDs named on a passive scan; [`Errno::OutOfRange`] for
    /// an address that names no one station.
    pub fn new(
        id: u32,
        active: bool,
        address: Option<MacAddress>,
        ssids: &[Ssid],
        channels: &[Channel],
    ) -> Result<Self, Errno> {
        if ssids.len() > MAX_SCAN_SSIDS
            || channels.len() > MAX_SCAN_CHANNELS
            || (!active && !ssids.is_empty())
        {
            return Err(Errno::LengthOutOfRange);
        }
        if address.is_some_and(|address| !address.is_individual()) {
            return Err(Errno::OutOfRange);
        }
        let mut out = Self {
            id,
            active,
            address,
            ssid_count: u8::try_from(ssids.len()).map_err(|_| Errno::LengthOutOfRange)?,
            ssids: [Ssid::EMPTY; MAX_SCAN_SSIDS],
            channel_count: u8::try_from(channels.len()).map_err(|_| Errno::LengthOutOfRange)?,
            channels: [Channel::FILLER; MAX_SCAN_CHANNELS],
        };
        out.ssids[..ssids.len()].copy_from_slice(ssids);
        out.channels[..channels.len()].copy_from_slice(channels);
        Ok(out)
    }

    /// The SSIDs probed for.
    #[must_use]
    pub fn ssids(&self) -> &[Ssid] {
        &self.ssids[..usize::from(self.ssid_count)]
    }

    /// The channels named.
    #[must_use]
    pub fn channels(&self) -> &[Channel] {
        &self.channels[..usize::from(self.channel_count)]
    }
}

/// How an association protects management frames.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Mfp {
    /// Not at all.
    Disabled = 0,
    /// Where the AP does.
    Capable = 1,
    /// Required.
    Required = 2,
}

impl Mfp {
    const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Disabled),
            1 => Ok(Self::Capable),
            2 => Ok(Self::Required),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Who authenticates a join, and with what.
#[derive(Copy, Clone, Eq, PartialEq)]
pub enum JoinAuth<'a> {
    /// Open System authentication; any 4-way is the host's, over EAPOL.
    Open,
    /// SAE run by the host through [`WlanChannelRequest::AuthTx`] and
    /// [`WlanEvent::AuthRx`], the driver relaying.
    SaeHost,
    /// SAE and the 4-way run by the radio's firmware with `password`, for a
    /// radio that cannot relay SAE to the host.
    SaeOffload {
        /// The SAE password.
        password: &'a [u8],
    },
}

impl core::fmt::Debug for JoinAuth<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Open => "Open",
            Self::SaeHost => "SaeHost",
            Self::SaeOffload { .. } => "SaeOffload(..)",
        })
    }
}

/// A join's parameters.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct JoinParams<'a> {
    /// The join's id, named by every later request and event about it.
    pub join: u32,
    /// The access point.
    pub bssid: MacAddress,
    /// The network's name.
    pub ssid: Ssid,
    /// The AP's channel.
    pub channel: Channel,
    /// The AKM, or [`None`] for an open network.
    pub akm: Option<Akm>,
    /// The pairwise cipher, with an AKM.
    pub pairwise: Option<Cipher>,
    /// The group cipher, with an AKM.
    pub group: Option<Cipher>,
    /// The group management cipher, when management frames are protected.
    pub group_mgmt: Option<Cipher>,
    /// Management-frame protection.
    pub mfp: Mfp,
    /// The station address to join from; [`None`] for the hardware address.
    pub address: Option<MacAddress>,
    /// The elements the association request carries: the RSNE and RSNXE the
    /// host built.
    pub ies: &'a [u8],
    /// Who authenticates.
    pub auth: JoinAuth<'a>,
}

/// Which key a [`KeyParams`] installs.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum KeyKind {
    /// The pairwise key, for traffic to and from the AP.
    Pairwise = 1,
    /// A group key, for group-addressed data (index 1–3).
    Group = 2,
    /// An integrity group key, for group-addressed management frames
    /// (index 4–5).
    Igtk = 3,
}

impl KeyKind {
    const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            1 => Ok(Self::Pairwise),
            2 => Ok(Self::Group),
            3 => Ok(Self::Igtk),
            _ => Err(Errno::OutOfRange),
        }
    }

    const fn admits(self, index: u8) -> bool {
        match self {
            Self::Pairwise => index == 0,
            Self::Group => index >= 1 && index <= 3,
            Self::Igtk => index == 4 || index == 5,
        }
    }
}

/// Length of the receive sequence counter a key is installed with: a packet
/// number, little-endian.
pub const KEY_RSC_LEN: usize = 8;

/// A key to install.
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct KeyParams<'a> {
    /// Which key.
    pub kind: KeyKind,
    /// Its index: 0 pairwise, 1–3 group, 4–5 integrity group.
    pub index: u8,
    /// Its cipher.
    pub cipher: Cipher,
    /// The receive sequence counter to start from, little-endian.
    pub rsc: [u8; KEY_RSC_LEN],
    /// The key, exactly the cipher's length.
    pub key: &'a [u8],
}

impl<'a> KeyParams<'a> {
    fn put(&self, w: &mut Writer<'_>) -> Result<(), Errno> {
        self.check()?;
        w.u8(self.kind as u8)?;
        w.u8(self.index)?;
        w.u8(self.cipher as u8)?;
        w.bytes(&self.rsc)?;
        w.bytes16(self.key)
    }

    fn take(r: &mut Reader<'a>) -> Result<Self, Errno> {
        let kind = KeyKind::from_u8(r.u8()?)?;
        let index = r.u8()?;
        let cipher = Cipher::from_u8(r.u8()?)?;
        let mut rsc = [0u8; KEY_RSC_LEN];
        rsc.copy_from_slice(r.take(KEY_RSC_LEN)?);
        let key = Self {
            kind,
            index,
            cipher,
            rsc,
            key: bounded(r, MAX_KEY)?,
        };
        key.check()?;
        Ok(key)
    }

    /// Refuse a key whose index its kind does not use, whose length is not
    /// its cipher's, or whose cipher is for the other kind of frame.
    fn check(&self) -> Result<(), Errno> {
        if self.kind.admits(self.index)
            && self.key.len() == self.cipher.key_len()
            && self.cipher.is_management() == (self.kind == KeyKind::Igtk)
        {
            Ok(())
        } else {
            Err(Errno::OutOfRange)
        }
    }
}

impl core::fmt::Debug for KeyParams<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KeyParams")
            .field("kind", &self.kind)
            .field("index", &self.index)
            .field("cipher", &self.cipher)
            .finish_non_exhaustive()
    }
}

/// A `wlanchan-v1` request.
// Encoded or decoded and handled at once, never held in bulk; lib/abi has no
// allocator to box the large scan.
#[allow(clippy::large_enum_variant)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WlanChannelRequest<'a> {
    /// The radio's facts.
    Info,
    /// Attach, naming the event port.
    Attach {
        /// The wireless service's event port for this radio.
        notify_endpoint: u64,
    },
    /// Detach: events stop and the radio leaves any network.
    Detach,
    /// Scan.
    Scan(ScanRequest),
    /// A page of the BSS table.
    Results {
        /// First record wanted.
        offset: u16,
        /// Most records wanted, at most [`RESULTS_LIMIT_MAX`].
        limit: u16,
    },
    /// Join, leaving any network the radio is in.
    Join(JoinParams<'a>),
    /// Send an SAE authentication body.
    AuthTx {
        /// The join.
        join: u32,
        /// The body: algorithm, transaction, status and SAE fields.
        body: &'a [u8],
    },
    /// The host's SAE ended: on success the radio associates, naming the
    /// PMK by `pmkid`; on failure it abandons the join.
    AuthDone {
        /// The join.
        join: u32,
        /// The 802.11 status: 0 for success.
        status: u16,
        /// The PMKID SAE derived; zero on failure.
        pmkid: [u8; crate::wlan::PMKID_LEN],
    },
    /// Send an EAPOL frame to the AP.
    EapolTx {
        /// The join.
        join: u32,
        /// The frame, from its 802.1X header.
        frame: &'a [u8],
    },
    /// Install a key, once every EAPOL frame sent before it has left the
    /// radio: message 4 must not go out under the key it installs.
    SetKey {
        /// The join.
        join: u32,
        /// The key.
        key: KeyParams<'a>,
    },
    /// Open the controlled port: data other than EAPOL may pass, and the
    /// link is up. It closes when the association ends.
    OpenPort {
        /// The join.
        join: u32,
        /// What the opening means to the stack.
        attachment: AttachedTo,
    },
    /// Leave the network. The reply comes once the radio has left, and a
    /// departure the host asked for posts no [`WlanEvent::Disassociated`].
    Disconnect {
        /// The 802.11 reason code.
        reason: u16,
    },
    /// Turn the radio on or off.
    Radio {
        /// On.
        on: bool,
    },
    /// Apply a country's regulatory rules.
    Country {
        /// ISO 3166 alpha-2, or `XX` for the world.
        alpha2: [u8; 2],
    },
    /// Turn power saving on or off.
    PowerSave {
        /// On.
        on: bool,
    },
    /// The joined link's signal and rates.
    Signal,
    /// Report the signal when it crosses these.
    Thresholds {
        /// Below this, dBm.
        low_dbm: i8,
        /// Above this, dBm.
        high_dbm: i8,
    },
}

mod op {
    pub const INFO: u16 = 1;
    pub const ATTACH: u16 = 2;
    pub const DETACH: u16 = 3;
    pub const SCAN: u16 = 4;
    pub const RESULTS: u16 = 5;
    pub const JOIN: u16 = 6;
    pub const AUTH_TX: u16 = 7;
    pub const EAPOL_TX: u16 = 8;
    pub const SET_KEY: u16 = 9;
    pub const OPEN_PORT: u16 = 10;
    pub const DISCONNECT: u16 = 11;
    pub const RADIO: u16 = 12;
    pub const COUNTRY: u16 = 13;
    pub const POWER_SAVE: u16 = 14;
    pub const SIGNAL: u16 = 15;
    pub const THRESHOLDS: u16 = 16;
    pub const AUTH_DONE: u16 = 17;
}

/// The largest join: its fixed fields, its elements and a credential.
const JOIN_REQUEST_MAX: usize = HEADER_LEN
    + 4
    + MAC_ADDRESS_LEN
    + Ssid::WIRE_LEN
    + Channel::WIRE_LEN
    + 5
    + MAC_ADDRESS_LEN
    + 2
    + MAX_JOIN_IES
    + 1
    + 2
    + PASSPHRASE_MAX;

/// The largest EAPOL transmission.
const EAPOL_REQUEST_MAX: usize = HEADER_LEN + 4 + 2 + MAX_EAPOL;

/// The largest request on the channel.
pub const WLAN_CHANNEL_MAX_REQUEST: usize = if JOIN_REQUEST_MAX > EAPOL_REQUEST_MAX {
    JOIN_REQUEST_MAX
} else {
    EAPOL_REQUEST_MAX
};

fn put_mac(w: &mut Writer<'_>, address: MacAddress) -> Result<(), Errno> {
    w.bytes(address.as_octets())
}

fn put_option_mac(w: &mut Writer<'_>, address: Option<MacAddress>) -> Result<(), Errno> {
    match address {
        Some(address) if address.as_octets() != &[0u8; MAC_ADDRESS_LEN] => put_mac(w, address),
        Some(_) => Err(Errno::OutOfRange),
        None => w.bytes(&[0u8; MAC_ADDRESS_LEN]),
    }
}

fn option_mac(r: &mut Reader<'_>) -> Result<Option<MacAddress>, Errno> {
    let address = mac(r)?;
    Ok((address.as_octets() != &[0u8; MAC_ADDRESS_LEN]).then_some(address))
}

fn put_ssid(w: &mut Writer<'_>, ssid: &Ssid) -> Result<(), Errno> {
    w.bytes(&ssid.to_bytes())
}

fn put_channel(w: &mut Writer<'_>, channel: Channel) -> Result<(), Errno> {
    w.bytes(&channel.to_bytes())
}

fn put_cipher(w: &mut Writer<'_>, cipher: Option<Cipher>) -> Result<(), Errno> {
    w.u8(cipher.map_or(0, |cipher| cipher as u8))
}

fn cipher(r: &mut Reader<'_>) -> Result<Option<Cipher>, Errno> {
    match r.u8()? {
        0 => Ok(None),
        byte => Cipher::from_u8(byte).map(Some),
    }
}

fn bounded<'a>(r: &mut Reader<'a>, max: usize) -> Result<&'a [u8], Errno> {
    let bytes = r.bytes16()?;
    if bytes.len() > max {
        return Err(Errno::LengthOutOfRange);
    }
    Ok(bytes)
}

fn put_bounded(w: &mut Writer<'_>, bytes: &[u8], max: usize) -> Result<(), Errno> {
    if bytes.len() > max {
        return Err(Errno::LengthOutOfRange);
    }
    w.bytes16(bytes)
}

impl WlanChannelRequest<'_> {
    /// Encode the request into `out`, answering its length.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short `out`; [`Errno::LengthOutOfRange`]
    /// or [`Errno::OutOfRange`] for a field past its bound or inconsistent
    /// with the rest.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Errno> {
        let mut w = Writer::new(out);
        w.u32(WLAN_CHANNEL_REQUEST_MAGIC)?;
        w.u16(WLAN_CHANNEL_VERSION_V1)?;
        match self {
            Self::Info => w.u16(op::INFO)?,
            Self::Attach { notify_endpoint } => {
                w.u16(op::ATTACH)?;
                w.u64(*notify_endpoint)?;
            }
            Self::Detach => w.u16(op::DETACH)?,
            Self::Scan(scan) => {
                w.u16(op::SCAN)?;
                scan.put(&mut w)?;
            }
            Self::Results { offset, limit } => {
                if *limit == 0 || *limit > RESULTS_LIMIT_MAX {
                    return Err(Errno::LengthOutOfRange);
                }
                w.u16(op::RESULTS)?;
                w.u16(*offset)?;
                w.u16(*limit)?;
            }
            Self::Join(join) => {
                w.u16(op::JOIN)?;
                join.put(&mut w)?;
            }
            Self::AuthTx { join, body } => {
                w.u16(op::AUTH_TX)?;
                w.u32(*join)?;
                put_bounded(&mut w, body, MAX_SAE_BODY)?;
            }
            Self::AuthDone {
                join,
                status,
                pmkid,
            } => {
                if (*status == 0) == (pmkid == &[0u8; crate::wlan::PMKID_LEN]) {
                    return Err(Errno::OutOfRange);
                }
                w.u16(op::AUTH_DONE)?;
                w.u32(*join)?;
                w.u16(*status)?;
                w.bytes(pmkid)?;
            }
            Self::EapolTx { join, frame } => {
                w.u16(op::EAPOL_TX)?;
                w.u32(*join)?;
                put_bounded(&mut w, frame, MAX_EAPOL)?;
            }
            Self::SetKey { join, key } => {
                w.u16(op::SET_KEY)?;
                w.u32(*join)?;
                key.put(&mut w)?;
            }
            Self::OpenPort { join, attachment } => {
                w.u16(op::OPEN_PORT)?;
                w.u32(*join)?;
                w.u8(u8::from(attachment.roam))?;
                w.u64(attachment.network)?;
            }
            Self::Disconnect { reason } => {
                w.u16(op::DISCONNECT)?;
                w.u16(*reason)?;
            }
            Self::Radio { on } => {
                w.u16(op::RADIO)?;
                w.u8(u8::from(*on))?;
            }
            Self::Country { alpha2 } => {
                if !is_country(*alpha2) {
                    return Err(Errno::OutOfRange);
                }
                w.u16(op::COUNTRY)?;
                w.bytes(alpha2)?;
            }
            Self::PowerSave { on } => {
                w.u16(op::POWER_SAVE)?;
                w.u8(u8::from(*on))?;
            }
            Self::Signal => w.u16(op::SIGNAL)?,
            Self::Thresholds { low_dbm, high_dbm } => {
                if low_dbm >= high_dbm {
                    return Err(Errno::OutOfRange);
                }
                w.u16(op::THRESHOLDS)?;
                w.bytes(&low_dbm.to_le_bytes())?;
                w.bytes(&high_dbm.to_le_bytes())?;
            }
        }
        Ok(w.written())
    }

    /// Decode a request, borrowing its variable fields from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BadMagic`], [`Errno::AbiVersionUnsupported`], and
    /// [`Errno::OutOfRange`] / [`Errno::LengthOutOfRange`] for an unknown
    /// operation, a field past its bound or inconsistent, or trailing bytes.
    pub fn decode(bytes: &[u8]) -> Result<WlanChannelRequest<'_>, Errno> {
        let mut r = Reader::new(bytes);
        if r.u32()? != WLAN_CHANNEL_REQUEST_MAGIC {
            return Err(Errno::BadMagic);
        }
        if r.u16()? != WLAN_CHANNEL_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        let request = match r.u16()? {
            op::INFO => WlanChannelRequest::Info,
            op::ATTACH => WlanChannelRequest::Attach {
                notify_endpoint: r.u64()?,
            },
            op::DETACH => WlanChannelRequest::Detach,
            op::SCAN => WlanChannelRequest::Scan(ScanRequest::take(&mut r)?),
            op::RESULTS => {
                let offset = r.u16()?;
                let limit = r.u16()?;
                if limit == 0 || limit > RESULTS_LIMIT_MAX {
                    return Err(Errno::LengthOutOfRange);
                }
                WlanChannelRequest::Results { offset, limit }
            }
            op::JOIN => WlanChannelRequest::Join(JoinParams::take(&mut r)?),
            op::AUTH_TX => WlanChannelRequest::AuthTx {
                join: r.u32()?,
                body: bounded(&mut r, MAX_SAE_BODY)?,
            },
            op::AUTH_DONE => {
                let join = r.u32()?;
                let status = r.u16()?;
                let mut pmkid = [0u8; 16];
                pmkid.copy_from_slice(r.take(16)?);
                if (status == 0) == (pmkid == [0u8; 16]) {
                    return Err(Errno::OutOfRange);
                }
                WlanChannelRequest::AuthDone {
                    join,
                    status,
                    pmkid,
                }
            }
            op::EAPOL_TX => WlanChannelRequest::EapolTx {
                join: r.u32()?,
                frame: bounded(&mut r, MAX_EAPOL)?,
            },
            op::SET_KEY => WlanChannelRequest::SetKey {
                join: r.u32()?,
                key: KeyParams::take(&mut r)?,
            },
            op::OPEN_PORT => WlanChannelRequest::OpenPort {
                join: r.u32()?,
                attachment: AttachedTo {
                    roam: decode_bool(r.u8()?)?,
                    network: r.u64()?,
                },
            },
            op::DISCONNECT => WlanChannelRequest::Disconnect { reason: r.u16()? },
            op::RADIO => WlanChannelRequest::Radio {
                on: decode_bool(r.u8()?)?,
            },
            op::COUNTRY => {
                let alpha2 = [r.u8()?, r.u8()?];
                if !is_country(alpha2) {
                    return Err(Errno::OutOfRange);
                }
                WlanChannelRequest::Country { alpha2 }
            }
            op::POWER_SAVE => WlanChannelRequest::PowerSave {
                on: decode_bool(r.u8()?)?,
            },
            op::SIGNAL => WlanChannelRequest::Signal,
            op::THRESHOLDS => {
                let low_dbm = i8::from_le_bytes([r.u8()?]);
                let high_dbm = i8::from_le_bytes([r.u8()?]);
                if low_dbm >= high_dbm {
                    return Err(Errno::OutOfRange);
                }
                WlanChannelRequest::Thresholds { low_dbm, high_dbm }
            }
            _ => return Err(Errno::OutOfRange),
        };
        if !r.exhausted() {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(request)
    }
}

impl ScanRequest {
    fn put(&self, w: &mut Writer<'_>) -> Result<(), Errno> {
        w.u32(self.id)?;
        w.u8(u8::from(self.active))?;
        put_option_mac(w, self.address)?;
        w.u8(self.ssid_count)?;
        for ssid in self.ssids() {
            put_ssid(w, ssid)?;
        }
        w.u8(self.channel_count)?;
        for channel in self.channels() {
            put_channel(w, *channel)?;
        }
        Ok(())
    }

    fn take(r: &mut Reader<'_>) -> Result<Self, Errno> {
        let id = r.u32()?;
        let active = decode_bool(r.u8()?)?;
        let address = option_mac(r)?;
        let ssid_count = usize::from(r.u8()?);
        if ssid_count > MAX_SCAN_SSIDS {
            return Err(Errno::LengthOutOfRange);
        }
        let mut ssids = [Ssid::EMPTY; MAX_SCAN_SSIDS];
        for slot in &mut ssids[..ssid_count] {
            *slot = Ssid::read(r.take(Ssid::WIRE_LEN)?)?;
        }
        let channel_count = usize::from(r.u8()?);
        if channel_count > MAX_SCAN_CHANNELS {
            return Err(Errno::LengthOutOfRange);
        }
        let mut channels = [Channel::FILLER; MAX_SCAN_CHANNELS];
        for slot in &mut channels[..channel_count] {
            *slot = Channel::read(r.take(Channel::WIRE_LEN)?)?;
        }
        Self::new(
            id,
            active,
            address,
            &ssids[..ssid_count],
            &channels[..channel_count],
        )
    }
}

impl<'a> JoinParams<'a> {
    fn put(&self, w: &mut Writer<'_>) -> Result<(), Errno> {
        self.check()?;
        w.u32(self.join)?;
        put_mac(w, self.bssid)?;
        put_ssid(w, &self.ssid)?;
        put_channel(w, self.channel)?;
        w.u8(self.akm.map_or(0, |akm| akm as u8))?;
        put_cipher(w, self.pairwise)?;
        put_cipher(w, self.group)?;
        put_cipher(w, self.group_mgmt)?;
        w.u8(self.mfp as u8)?;
        put_option_mac(w, self.address)?;
        put_bounded(w, self.ies, MAX_JOIN_IES)?;
        let (kind, credential): (u8, &[u8]) = match self.auth {
            JoinAuth::Open => (0, &[]),
            JoinAuth::SaeHost => (1, &[]),
            JoinAuth::SaeOffload { password } => (2, password),
        };
        w.u8(kind)?;
        put_bounded(w, credential, PASSPHRASE_MAX)
    }

    fn take(r: &mut Reader<'a>) -> Result<Self, Errno> {
        let join = r.u32()?;
        let bssid = mac(r)?;
        let ssid = Ssid::read(r.take(Ssid::WIRE_LEN)?)?;
        let channel = Channel::read(r.take(Channel::WIRE_LEN)?)?;
        let akm = match r.u8()? {
            0 => None,
            byte => Some(Akm::from_u8(byte)?),
        };
        let pairwise = cipher(r)?;
        let group = cipher(r)?;
        let group_mgmt = cipher(r)?;
        let mfp = Mfp::from_u8(r.u8()?)?;
        let address = option_mac(r)?;
        let ies = bounded(r, MAX_JOIN_IES)?;
        let kind = r.u8()?;
        let credential = bounded(r, PASSPHRASE_MAX)?;
        let auth = match (kind, credential.is_empty()) {
            (0, true) => JoinAuth::Open,
            (1, true) => JoinAuth::SaeHost,
            (2, false) => JoinAuth::SaeOffload {
                password: credential,
            },
            _ => return Err(Errno::OutOfRange),
        };
        let params = Self {
            join,
            bssid,
            ssid,
            channel,
            akm,
            pairwise,
            group,
            group_mgmt,
            mfp,
            address,
            ies,
            auth,
        };
        params.check()?;
        Ok(params)
    }
}

impl JoinParams<'_> {
    /// Refuse a join whose parts disagree: an AKM without both ciphers (or
    /// ciphers without one), SAE authentication for another AKM, a
    /// management cipher as a data cipher, MFP required without a management
    /// cipher, or SAE without MFP required, and a BSSID or address that names
    /// no one station. Open System authentication is any AKM's: the host's
    /// 4-way follows it, and an SAE network joined with a cached PMK names it
    /// by PMKID instead of running SAE.
    fn check(&self) -> Result<(), Errno> {
        if !self.bssid.is_individual()
            || self.address.is_some_and(|address| !address.is_individual())
        {
            return Err(Errno::OutOfRange);
        }
        let data_cipher = |c: Option<Cipher>| c.is_some_and(|c| !c.is_management());
        let consistent = match self.akm {
            None => {
                self.pairwise.is_none()
                    && self.group.is_none()
                    && self.group_mgmt.is_none()
                    && self.mfp == Mfp::Disabled
                    && matches!(self.auth, JoinAuth::Open)
            }
            Some(akm) => {
                data_cipher(self.pairwise)
                    && data_cipher(self.group)
                    && self.group_mgmt.is_none_or(Cipher::is_management)
                    && (self.mfp == Mfp::Disabled) == self.group_mgmt.is_none()
                    && (akm != Akm::Sae || self.mfp == Mfp::Required)
                    && match self.auth {
                        JoinAuth::Open => true,
                        JoinAuth::SaeHost | JoinAuth::SaeOffload { .. } => akm == Akm::Sae,
                    }
            }
        };
        if consistent {
            Ok(())
        } else {
            Err(Errno::OutOfRange)
        }
    }
}

/// A BSS the radio heard, as [`WlanChannelRequest::Results`] pages them.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BssRecord<'a> {
    /// Its address.
    pub bssid: MacAddress,
    /// Its channel.
    pub channel: Channel,
    /// The signal it was last heard at, dBm.
    pub signal_dbm: i8,
    /// Its beacon interval, in time units of 1024 µs.
    pub beacon_interval: u16,
    /// Its capability information field.
    pub capability: u16,
    /// Milliseconds since it was last heard.
    pub age_ms: u32,
    /// Its beacon's or probe response's information elements, raw.
    pub ies: &'a [u8],
}

/// The fixed part of an encoded [`BssRecord`], before its elements.
const BSS_FIXED_LEN: usize = MAC_ADDRESS_LEN + Channel::WIRE_LEN + 1 + 2 + 2 + 4 + 2;

/// The largest encoded [`BssRecord`].
pub const BSS_RECORD_MAX: usize = BSS_FIXED_LEN + MAX_BSS_IES;

/// The largest [`WlanChannelRequest::Results`] reply.
pub const RESULTS_REPLY_MAX: usize =
    STATUS_REPLY_LEN + 4 + RESULTS_LIMIT_MAX as usize * BSS_RECORD_MAX;

/// The largest reply on the channel.
pub const WLAN_CHANNEL_MAX_REPLY: usize = RESULTS_REPLY_MAX;

/// Writes a [`WlanChannelRequest::Results`] reply record by record.
pub struct ResultsWriter<'a> {
    w: Writer<'a>,
    count_at: usize,
    count: u16,
}

impl<'a> ResultsWriter<'a> {
    /// Begin a reply into `out` telling the reader the table holds `total`
    /// records.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short `out`.
    pub fn new(out: &'a mut [u8], total: u16) -> Result<Self, Errno> {
        let mut w = Writer::new(out);
        w.bytes(&encode_status_reply(Ok(())))?;
        w.u16(total)?;
        let count_at = w.written();
        w.u16(0)?;
        Ok(Self {
            w,
            count_at,
            count: 0,
        })
    }

    /// Whether `record` still fits.
    #[must_use]
    pub fn fits(&self, record: &BssRecord<'_>) -> bool {
        self.count < RESULTS_LIMIT_MAX && self.w.room() >= BSS_FIXED_LEN + record.ies.len()
    }

    /// Append `record`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for elements past [`MAX_BSS_IES`] or a page
    /// already full; [`Errno::BufferTooSmall`] when it does not fit.
    pub fn push(&mut self, record: &BssRecord<'_>) -> Result<(), Errno> {
        if self.count >= RESULTS_LIMIT_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        put_mac(&mut self.w, record.bssid)?;
        put_channel(&mut self.w, record.channel)?;
        self.w.bytes(&record.signal_dbm.to_le_bytes())?;
        self.w.u16(record.beacon_interval)?;
        self.w.u16(record.capability)?;
        self.w.u32(record.age_ms)?;
        put_bounded(&mut self.w, record.ies, MAX_BSS_IES)?;
        self.count += 1;
        Ok(())
    }

    /// Finish the reply, answering its length.
    #[must_use]
    pub fn finish(mut self) -> usize {
        self.w.patch_u16(self.count_at, self.count);
        self.w.written()
    }
}

/// A decoded [`WlanChannelRequest::Results`] reply: how many records the
/// table holds, and this page's records, each checked before any is read.
pub struct ResultsPage<'a> {
    /// Records in the driver's table.
    pub total: u16,
    count: u16,
    r: Reader<'a>,
}

impl<'a> ResultsPage<'a> {
    /// Decode a reply, refusing the whole page for any fault in it.
    ///
    /// # Errors
    ///
    /// The driver's refusal, [`Errno::LengthOutOfRange`] for a page past
    /// [`RESULTS_LIMIT_MAX`], a short frame or bytes left after the last
    /// record, or [`Errno::OutOfRange`] for a malformed record.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, Errno> {
        decode_status_reply(bytes)?;
        let mut r = Reader::starting_at(bytes, STATUS_REPLY_LEN);
        let total = r.u16()?;
        let count = r.u16()?;
        if count > RESULTS_LIMIT_MAX || count > total {
            return Err(Errno::LengthOutOfRange);
        }
        let records = r;
        for _ in 0..count {
            read_record(&mut r)?;
        }
        if !r.exhausted() {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(Self {
            total,
            count,
            r: records,
        })
    }

    /// Records left on this page.
    #[must_use]
    pub const fn records(&self) -> u16 {
        self.count
    }
}

impl<'a> Iterator for ResultsPage<'a> {
    type Item = BssRecord<'a>;

    fn next(&mut self) -> Option<BssRecord<'a>> {
        self.count = self.count.checked_sub(1)?;
        // Every record was checked as the page was decoded.
        read_record(&mut self.r).ok()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = usize::from(self.count);
        (left, Some(left))
    }
}

impl ExactSizeIterator for ResultsPage<'_> {}

fn read_record<'a>(r: &mut Reader<'a>) -> Result<BssRecord<'a>, Errno> {
    Ok(BssRecord {
        bssid: mac(r)?,
        channel: Channel::read(r.take(Channel::WIRE_LEN)?)?,
        signal_dbm: i8::from_le_bytes([r.u8()?]),
        beacon_interval: r.u16()?,
        capability: r.u16()?,
        age_ms: r.u32()?,
        ies: bounded(r, MAX_BSS_IES)?,
    })
}
/// The joined link's signal and rates.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SignalReport {
    /// Signal, dBm.
    pub signal_dbm: i8,
    /// Noise floor, dBm; 0 where the radio does not report it.
    pub noise_dbm: i8,
    /// Transmit rate, kbit/s.
    pub tx_rate_kbps: u32,
    /// Receive rate, kbit/s.
    pub rx_rate_kbps: u32,
    /// The width joined at.
    pub width: Option<ChannelWidth>,
}

/// Length of a [`WlanChannelRequest::Signal`] reply.
pub const SIGNAL_REPLY_LEN: usize = STATUS_REPLY_LEN + 12;

impl SignalReport {
    /// Encode the reply carrying it.
    #[must_use]
    pub fn encode_reply(&self) -> [u8; SIGNAL_REPLY_LEN] {
        let mut out = [0u8; SIGNAL_REPLY_LEN];
        out[4] = self.signal_dbm.to_le_bytes()[0];
        out[5] = self.noise_dbm.to_le_bytes()[0];
        out[6] = self.width.map_or(0xff, |width| width as u8);
        out[8..12].copy_from_slice(&self.tx_rate_kbps.to_le_bytes());
        out[12..16].copy_from_slice(&self.rx_rate_kbps.to_le_bytes());
        out
    }

    /// Decode a [`WlanChannelRequest::Signal`] reply.
    ///
    /// # Errors
    ///
    /// The driver's refusal; [`Errno::BufferTooSmall`] for a short reply,
    /// [`Errno::LengthOutOfRange`] for one with trailing bytes, and
    /// [`Errno::OutOfRange`] for a malformed body.
    pub fn decode_reply(bytes: &[u8]) -> Result<Self, Errno> {
        decode_status_reply(bytes)?;
        let body = bytes
            .first_chunk::<SIGNAL_REPLY_LEN>()
            .ok_or(Errno::BufferTooSmall)?;
        if bytes.len() != SIGNAL_REPLY_LEN {
            return Err(Errno::LengthOutOfRange);
        }
        if body[7] != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            signal_dbm: i8::from_le_bytes([body[4]]),
            noise_dbm: i8::from_le_bytes([body[5]]),
            width: match body[6] {
                0xff => None,
                byte => Some(ChannelWidth::from_u8(byte)?),
            },
            tx_rate_kbps: u32::from_le_bytes([body[8], body[9], body[10], body[11]]),
            rx_rate_kbps: u32::from_le_bytes([body[12], body[13], body[14], body[15]]),
        })
    }
}

/// How a scan ended.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ScanStatus {
    /// Every channel was visited.
    Complete = 0,
    /// Cut short by a join or a radio turned off; what was heard is in the
    /// table.
    Aborted = 1,
    /// The radio could not scan.
    Failed = 2,
}

impl ScanStatus {
    /// The status a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Complete),
            1 => Ok(Self::Aborted),
            2 => Ok(Self::Failed),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Where a join failed.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum JoinStage {
    /// Authentication.
    Auth = 0,
    /// Association.
    Assoc = 1,
    /// No answer within the radio's deadline.
    Timeout = 2,
    /// An offloaded handshake.
    Security = 3,
}

impl JoinStage {
    /// The stage a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Auth),
            1 => Ok(Self::Assoc),
            2 => Ok(Self::Timeout),
            3 => Ok(Self::Security),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// An event a radio's driver posts to the wireless service.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WlanEvent<'a> {
    /// A scan ended; its results are in the table.
    ScanDone {
        /// The scan's id.
        id: u32,
        /// How it ended.
        status: ScanStatus,
    },
    /// The radio is ready for the host's SAE commit to `bssid`.
    AuthStart {
        /// The join.
        join: u32,
        /// The AP.
        bssid: MacAddress,
    },
    /// An SAE authentication body from the AP.
    AuthRx {
        /// The join.
        join: u32,
        /// The body.
        body: &'a [u8],
    },
    /// Associated.
    Associated {
        /// The join.
        join: u32,
        /// The AP.
        bssid: MacAddress,
        /// The elements the association request carried: a radio may send
        /// others than the join named, and the AP holds the station to what
        /// was sent. Empty where the radio cannot say; past the last element
        /// may come bytes that are none.
        request: &'a [u8],
    },
    /// The join failed.
    JoinFailed {
        /// The join.
        join: u32,
        /// Where.
        stage: JoinStage,
        /// The 802.11 status code, or 0.
        status: u16,
    },
    /// An EAPOL frame from the AP. The first may come before
    /// [`Self::Associated`]: a radio's frames and its events take separate
    /// paths.
    EapolRx {
        /// The join.
        join: u32,
        /// The frame, from its 802.1X header.
        frame: &'a [u8],
    },
    /// An offloaded handshake finished; the port is open in the firmware.
    PortAuthorized {
        /// The join.
        join: u32,
    },
    /// Left the network without the host asking.
    Disassociated {
        /// The join whose association ended.
        join: u32,
        /// The 802.11 reason code.
        reason: u16,
        /// The AP sent it, rather than the radio deciding.
        by_peer: bool,
    },
    /// The signal crossed a threshold.
    Signal {
        /// Signal, dBm.
        signal_dbm: i8,
    },
    /// The radio turned on or off by itself (a hardware switch).
    RadioChanged {
        /// On.
        on: bool,
    },
    /// The radio failed and is unusable until the driver restarts.
    DeviceFault {
        /// The driver's code for the fault.
        code: u16,
    },
}

mod event {
    pub const SCAN_DONE: u16 = 1;
    pub const AUTH_START: u16 = 2;
    pub const AUTH_RX: u16 = 3;
    pub const ASSOCIATED: u16 = 4;
    pub const JOIN_FAILED: u16 = 5;
    pub const EAPOL_RX: u16 = 6;
    pub const PORT_AUTHORIZED: u16 = 7;
    pub const DISASSOCIATED: u16 = 8;
    pub const SIGNAL: u16 = 9;
    pub const RADIO_CHANGED: u16 = 10;
    pub const DEVICE_FAULT: u16 = 11;
}

/// The largest event: an EAPOL frame.
pub const WLAN_EVENT_MAX: usize = HEADER_LEN + 4 + 2 + MAX_EAPOL;

impl WlanEvent<'_> {
    /// Encode the event into `out`, answering its length.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short `out`, [`Errno::LengthOutOfRange`]
    /// for a body past its bound.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Errno> {
        let mut w = Writer::new(out);
        w.u32(WLAN_CHANNEL_EVENT_MAGIC)?;
        w.u16(WLAN_CHANNEL_VERSION_V1)?;
        match self {
            Self::ScanDone { id, status } => {
                w.u16(event::SCAN_DONE)?;
                w.u32(*id)?;
                w.u8(*status as u8)?;
            }
            Self::AuthStart { join, bssid } => {
                w.u16(event::AUTH_START)?;
                w.u32(*join)?;
                put_mac(&mut w, *bssid)?;
            }
            Self::AuthRx { join, body } => {
                w.u16(event::AUTH_RX)?;
                w.u32(*join)?;
                put_bounded(&mut w, body, MAX_SAE_BODY)?;
            }
            Self::Associated {
                join,
                bssid,
                request,
            } => {
                w.u16(event::ASSOCIATED)?;
                w.u32(*join)?;
                put_mac(&mut w, *bssid)?;
                put_bounded(&mut w, request, MAX_ASSOC_IES)?;
            }
            Self::JoinFailed {
                join,
                stage,
                status,
            } => {
                w.u16(event::JOIN_FAILED)?;
                w.u32(*join)?;
                w.u8(*stage as u8)?;
                w.u16(*status)?;
            }
            Self::EapolRx { join, frame } => {
                w.u16(event::EAPOL_RX)?;
                w.u32(*join)?;
                put_bounded(&mut w, frame, MAX_EAPOL)?;
            }
            Self::PortAuthorized { join } => {
                w.u16(event::PORT_AUTHORIZED)?;
                w.u32(*join)?;
            }
            Self::Disassociated {
                join,
                reason,
                by_peer,
            } => {
                w.u16(event::DISASSOCIATED)?;
                w.u32(*join)?;
                w.u16(*reason)?;
                w.u8(u8::from(*by_peer))?;
            }
            Self::Signal { signal_dbm } => {
                w.u16(event::SIGNAL)?;
                w.bytes(&signal_dbm.to_le_bytes())?;
            }
            Self::RadioChanged { on } => {
                w.u16(event::RADIO_CHANGED)?;
                w.u8(u8::from(*on))?;
            }
            Self::DeviceFault { code } => {
                w.u16(event::DEVICE_FAULT)?;
                w.u16(*code)?;
            }
        }
        Ok(w.written())
    }

    /// Decode an event, borrowing its variable fields from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BadMagic`], [`Errno::AbiVersionUnsupported`], and
    /// [`Errno::OutOfRange`] / [`Errno::LengthOutOfRange`] for an unknown
    /// kind, a malformed field, or trailing bytes.
    pub fn decode(bytes: &[u8]) -> Result<WlanEvent<'_>, Errno> {
        let mut r = Reader::new(bytes);
        if r.u32()? != WLAN_CHANNEL_EVENT_MAGIC {
            return Err(Errno::BadMagic);
        }
        if r.u16()? != WLAN_CHANNEL_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        let event = match r.u16()? {
            event::SCAN_DONE => WlanEvent::ScanDone {
                id: r.u32()?,
                status: ScanStatus::from_u8(r.u8()?)?,
            },
            event::AUTH_START => WlanEvent::AuthStart {
                join: r.u32()?,
                bssid: mac(&mut r)?,
            },
            event::AUTH_RX => WlanEvent::AuthRx {
                join: r.u32()?,
                body: bounded(&mut r, MAX_SAE_BODY)?,
            },
            event::ASSOCIATED => WlanEvent::Associated {
                join: r.u32()?,
                bssid: mac(&mut r)?,
                request: bounded(&mut r, MAX_ASSOC_IES)?,
            },
            event::JOIN_FAILED => WlanEvent::JoinFailed {
                join: r.u32()?,
                stage: JoinStage::from_u8(r.u8()?)?,
                status: r.u16()?,
            },
            event::EAPOL_RX => WlanEvent::EapolRx {
                join: r.u32()?,
                frame: bounded(&mut r, MAX_EAPOL)?,
            },
            event::PORT_AUTHORIZED => WlanEvent::PortAuthorized { join: r.u32()? },
            event::DISASSOCIATED => WlanEvent::Disassociated {
                join: r.u32()?,
                reason: r.u16()?,
                by_peer: decode_bool(r.u8()?)?,
            },
            event::SIGNAL => WlanEvent::Signal {
                signal_dbm: i8::from_le_bytes([r.u8()?]),
            },
            event::RADIO_CHANGED => WlanEvent::RadioChanged {
                on: decode_bool(r.u8()?)?,
            },
            event::DEVICE_FAULT => WlanEvent::DeviceFault { code: r.u16()? },
            _ => return Err(Errno::OutOfRange),
        };
        if !r.exhausted() {
            return Err(Errno::LengthOutOfRange);
        }
        Ok(event)
    }
}

#[cfg(test)]
#[path = "wlan_channel_tests.rs"]
mod tests;
