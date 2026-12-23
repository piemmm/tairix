//! The firmware's station structures: chanspecs, scans and their results,
//! joins and their security, keys, and the frames a host-run SAE relays.
//! Every decoder is total and bounded: what the firmware sends is checked
//! against its own lengths before any of it is believed.
//!
//! Reference: the ISC-licensed Linux brcmfmac `cfg80211.c`, `fwil_types.h`
//! and `brcmu_d11.c`.

use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{
    ChannelFlags, JoinAuth, KeyKind, KeyParams, Mfp, RegChannel, MAX_BSS_IES, MAX_SCAN_CHANNELS,
};
use tairix_abi::wlan::{Akm, Band, Channel, ChannelWidth, Cipher, Ssid, SSID_MAX};
use tairix_abi::Errno;

/// How the firmware lays out a chanspec.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum IoType {
    /// The 802.11n layout.
    N,
    /// The 802.11ac layout.
    Ac,
}

impl IoType {
    /// The layout the firmware's interface version names.
    #[must_use]
    pub const fn from_version(version: u32) -> Self {
        if version & 0xFF == 1 {
            Self::N
        } else {
            Self::Ac
        }
    }
}

/// The chanspec of a 20 MHz `channel`.
#[must_use]
pub fn chanspec(io: IoType, channel: Channel) -> u16 {
    let number = u16::from(channel.number());
    let five = channel.band() != Band::Ghz2_4;
    match io {
        IoType::Ac => number | 0x1000 | if five { 0xC000 } else { 0 },
        IoType::N => number | 0x0300 | 0x0800 | if five { 0x1000 } else { 0x2000 },
    }
}

/// A chanspec decoded: its control channel and width.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Spec {
    /// The control channel.
    pub channel: Channel,
    /// The width.
    pub width: ChannelWidth,
}

/// Decode `spec`, or [`None`] for a band or width this driver does not run.
#[must_use]
pub fn decode_chanspec(io: IoType, spec: u16) -> Option<Spec> {
    let centre = i16::from(spec.to_le_bytes()[0]);
    let sideband = i16::from((spec >> 8).to_le_bytes()[0] & 0x7);
    let (band, width, control) = match io {
        IoType::Ac => {
            let band = match spec & 0xC000 {
                0x0000 => Band::Ghz2_4,
                0xC000 => Band::Ghz5,
                _ => return None,
            };
            let (width, offset) = match spec & 0x3800 {
                0x1000 => (ChannelWidth::Mhz20, 0),
                0x1800 if sideband < 2 => (ChannelWidth::Mhz40, sideband * 4 - 2),
                0x2000 if sideband < 4 => (ChannelWidth::Mhz80, sideband * 4 - 6),
                0x2800 => (ChannelWidth::Mhz160, sideband * 4 - 14),
                _ => return None,
            };
            (band, width, centre + offset)
        }
        IoType::N => {
            let band = match spec & 0x3000 {
                0x2000 => Band::Ghz2_4,
                0x1000 => Band::Ghz5,
                _ => return None,
            };
            let (width, offset) = match spec & 0x0C00 {
                0x0800 => (ChannelWidth::Mhz20, 0),
                0x0C00 if spec & 0x0300 == 0x0100 => (ChannelWidth::Mhz40, -2),
                0x0C00 => (ChannelWidth::Mhz40, 2),
                _ => return None,
            };
            (band, width, centre + offset)
        }
    };
    let number = u8::try_from(control).ok()?;
    Some(Spec {
        channel: Channel::new(band, number).ok()?,
        width,
    })
}

/// The escan request's fixed header.
const ESCAN_HEADER: usize = 8;
const ESCAN_START: u16 = 1;
/// A scan parameter block's fixed part, in each version.
const PARAMS_V1: usize = 64;
const PARAMS_V2: usize = 72;
/// One SSID entry.
const SSID_ENTRY: usize = 4 + SSID_MAX;
/// Any BSS type.
const BSS_ANY: u8 = 2;

/// Encode an escan request: an active scan probing for every network and
/// for each of `named` by name, or a passive one, over `chanspecs` (none:
/// every channel), in the v2 layout when `v2`, its results tagged `sync`.
///
/// # Errors
///
/// [`Errno::LengthOutOfRange`] for more channels than a scan carries.
pub fn escan(
    v2: bool,
    active: bool,
    named: &[Ssid],
    chanspecs: &[u16],
    sync: u16,
) -> Result<Vec<u8>, Errno> {
    if chanspecs.len() > MAX_SCAN_CHANNELS {
        return Err(Errno::LengthOutOfRange);
    }
    let ssids = if active { 1 + named.len() } else { 0 };
    let fixed = if v2 { PARAMS_V2 } else { PARAMS_V1 };
    let list = fixed + (2 * chanspecs.len()).next_multiple_of(4);
    let params_len = list + SSID_ENTRY * ssids;
    let mut out = alloc::vec![0u8; ESCAN_HEADER + params_len];
    out[..4].copy_from_slice(&if v2 { 2u32 } else { 1u32 }.to_le_bytes());
    out[4..6].copy_from_slice(&ESCAN_START.to_le_bytes());
    out[6..8].copy_from_slice(&sync.to_le_bytes());
    let params = &mut out[ESCAN_HEADER..];
    let count =
        u32::try_from(ssids << 16 | chanspecs.len()).map_err(|_| Errno::LengthOutOfRange)?;
    let scan_type = u32::from(!active);
    let (bssid, kind, times, channels) = if v2 {
        params[..2].copy_from_slice(&2u16.to_le_bytes());
        let length = u16::try_from(params_len).map_err(|_| Errno::LengthOutOfRange)?;
        params[2..4].copy_from_slice(&length.to_le_bytes());
        params[48..52].copy_from_slice(&scan_type.to_le_bytes());
        (40, 46, 52, 68)
    } else {
        params[43] = scan_type.to_le_bytes()[0];
        (36, 42, 44, 60)
    };
    params[bssid..bssid + 6].fill(0xFF);
    params[kind] = BSS_ANY;
    params[times..times + 16].fill(0xFF);
    params[channels..channels + 4].copy_from_slice(&count.to_le_bytes());
    for (index, spec) in chanspecs.iter().enumerate() {
        let at = fixed + 2 * index;
        params[at..at + 2].copy_from_slice(&spec.to_le_bytes());
    }
    let wildcard = Ssid::EMPTY;
    let probed = core::iter::once(&wildcard).chain(named).take(ssids);
    for (index, ssid) in probed.enumerate() {
        let at = list + SSID_ENTRY * index;
        let len = u32::try_from(ssid.as_bytes().len()).map_err(|_| Errno::LengthOutOfRange)?;
        params[at..at + 4].copy_from_slice(&len.to_le_bytes());
        params[at + 4..at + 4 + ssid.as_bytes().len()].copy_from_slice(ssid.as_bytes());
    }
    Ok(out)
}

/// A BSS a scan heard.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Heard {
    /// Its address.
    pub bssid: [u8; 6],
    /// Its channel.
    pub channel: Channel,
    /// Its signal, dBm.
    pub signal_dbm: i8,
    /// Its beacon interval, TU.
    pub beacon_interval: u16,
    /// Its capability field.
    pub capability: u16,
    /// Its elements.
    pub ies: Vec<u8>,
}

/// An escan result event's fixed part, before its one BSS.
const ESCAN_RESULT_FIXED: usize = 12;
/// A BSS description's fixed part.
const BSS_FIXED: usize = 128;
/// The longest result the firmware sends.
const ESCAN_RESULT_MAX: usize = 65_000;

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The BSS a partial escan result carries, or [`None`] for a malformed one
/// or a BSS on a channel this driver does not run.
#[must_use]
pub fn escan_result(io: IoType, data: &[u8]) -> Option<Heard> {
    if data.len() < ESCAN_RESULT_FIXED + BSS_FIXED {
        return None;
    }
    let buflen = usize::try_from(le32(data, 0)).ok()?;
    if buflen < ESCAN_RESULT_FIXED + BSS_FIXED || buflen > data.len().min(ESCAN_RESULT_MAX) {
        return None;
    }
    if le16(data, 10) != 1 {
        return None;
    }
    let bss = &data[ESCAN_RESULT_FIXED..buflen];
    let length = usize::try_from(le32(bss, 4)).ok()?;
    if length != bss.len() {
        return None;
    }
    bss_info(io, bss)
}

/// The tag of the escan an escan event reports on, or [`None`] for an event
/// too short to say.
#[must_use]
pub fn escan_sync(data: &[u8]) -> Option<u16> {
    (data.len() >= ESCAN_RESULT_FIXED).then(|| le16(data, 8))
}

/// Decode a BSS description of exactly its own length.
#[must_use]
pub fn bss_info(io: IoType, bss: &[u8]) -> Option<Heard> {
    if bss.len() < BSS_FIXED || usize::from(bss[18]) > SSID_MAX {
        return None;
    }
    let ie_offset = usize::from(le16(bss, 116));
    let ie_length = usize::try_from(le32(bss, 120)).ok()?;
    if ie_offset < BSS_FIXED || ie_length > MAX_BSS_IES {
        return None;
    }
    let ies = bss.get(ie_offset..ie_offset.checked_add(ie_length)?)?;
    let spec = decode_chanspec(io, le16(bss, 72))?;
    let channel = match bss[88] {
        0 => spec.channel,
        control => Channel::new(spec.channel.band(), control).ok()?,
    };
    let rssi = i16::from_le_bytes([bss[78], bss[79]]);
    let mut bssid = [0u8; 6];
    bssid.copy_from_slice(&bss[8..14]);
    Some(Heard {
        bssid,
        channel,
        signal_dbm: i8::try_from(rssi.clamp(i16::from(i8::MIN), i16::from(i8::MAX))).ok()?,
        beacon_interval: le16(bss, 14),
        capability: le16(bss, 16),
        ies: ies.to_vec(),
    })
}

/// The `join` variable's value: the network, the AP and its channel.
#[must_use]
pub fn join(ssid: &Ssid, bssid: [u8; 6], chanspec: u16) -> [u8; 70] {
    let mut out = [0u8; 70];
    let name = ssid.as_bytes();
    out[..4].copy_from_slice(&u32::try_from(name.len()).unwrap_or(0).to_le_bytes());
    out[4..4 + name.len()].copy_from_slice(name);
    out[36] = 0xFF;
    out[40..44].copy_from_slice(&16u32.to_le_bytes());
    out[44..48].copy_from_slice(&320u32.to_le_bytes());
    out[48..52].copy_from_slice(&400u32.to_le_bytes());
    out[52..56].copy_from_slice(&u32::MAX.to_le_bytes());
    out[56..62].copy_from_slice(&bssid);
    out[64..68].copy_from_slice(&1u32.to_le_bytes());
    out[68..70].copy_from_slice(&chanspec.to_le_bytes());
    out
}

/// The firmware's settings for a join's security: `wpa_auth`, `auth`,
/// `wsec` and `mfp`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Security {
    /// The key management.
    pub wpa_auth: u32,
    /// The authentication algorithm.
    pub auth: u32,
    /// The ciphers.
    pub wsec: u32,
    /// Management-frame protection.
    pub mfp: u32,
}

/// The firmware's ciphers word for AES (CCMP).
const WSEC_AES: u32 = 0x4;

/// The security settings of a join with `akm`, its ciphers, `mfp` and
/// `auth`.
///
/// # Errors
///
/// [`Errno::NotSupported`] for a cipher or authentication path the firmware
/// does not run.
pub fn security(
    akm: Option<Akm>,
    pairwise: Option<Cipher>,
    group: Option<Cipher>,
    mfp: Mfp,
    auth: &JoinAuth<'_>,
) -> Result<Security, Errno> {
    let wpa_auth = match akm {
        None => 0,
        Some(Akm::Psk) => 0x0080,
        Some(Akm::PskSha256) => 0x8000,
        Some(Akm::Sae) => 0x4_0000,
    };
    let wsec = match (akm, pairwise, group) {
        (None, None, None) => 0,
        (Some(_), Some(Cipher::Ccmp128), Some(Cipher::Ccmp128)) => WSEC_AES,
        _ => return Err(Errno::NotSupported),
    };
    let auth = match auth {
        JoinAuth::Open => 0,
        JoinAuth::SaeHost => 3,
        JoinAuth::SaeOffload { .. } => return Err(Errno::NotSupported),
    };
    Ok(Security {
        wpa_auth,
        auth,
        wsec,
        mfp: u32::from(mfp as u8),
    })
}

/// The length of the `wsec_key` variable's value: the firmware's key record.
pub const WSEC_KEY_LEN: usize = 164;

/// Write into `out` the `wsec_key` variable's value installing `key`, the AP
/// `bssid`'s. The key is written into the caller's buffer alone, which the
/// caller wipes, so no copy of it is left behind.
///
/// # Errors
///
/// [`Errno::NotSupported`] for a cipher the firmware does not install.
pub fn wsec_key(
    key: &KeyParams<'_>,
    bssid: [u8; 6],
    out: &mut [u8; WSEC_KEY_LEN],
) -> Result<(), Errno> {
    if !matches!(key.cipher, Cipher::Ccmp128 | Cipher::BipCmac128) {
        return Err(Errno::NotSupported);
    }
    out.fill(0);
    out[..4].copy_from_slice(&u32::from(key.index).to_le_bytes());
    let len = u32::try_from(key.key.len()).map_err(|_| Errno::OutOfRange)?;
    out[4..8].copy_from_slice(&len.to_le_bytes());
    out[8..8 + key.key.len()].copy_from_slice(key.key);
    out[112..116].copy_from_slice(&4u32.to_le_bytes());
    if key.kind == KeyKind::Pairwise {
        out[156..162].copy_from_slice(&bssid);
    } else {
        out[116..120].copy_from_slice(&2u32.to_le_bytes());
        out[132..136].copy_from_slice(&1u32.to_le_bytes());
        out[140..144].copy_from_slice(&key.rsc[2..6]);
        out[144..146].copy_from_slice(&key.rsc[..2]);
    }
    Ok(())
}

/// A reason and an address: what leaving a network and reading a station's
/// signal take.
#[must_use]
pub fn scb_val(value: u32, addr: [u8; 6]) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[..4].copy_from_slice(&value.to_le_bytes());
    out[4..10].copy_from_slice(&addr);
    out
}

/// The `rssi_event` variable's value: events below `low` and above `high`.
#[must_use]
pub fn rssi_event(low: i8, high: i8) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[4] = 3;
    out[5] = low.min(125).to_le_bytes()[0];
    out[6] = high.clamp(-127, 126).to_le_bytes()[0];
    out[7] = 127;
    out
}

/// The `country` variable's value for ISO 3166 `alpha2`.
#[must_use]
pub fn country(alpha2: [u8; 2]) -> CountryValue {
    let mut out = [0u8; 12];
    out[..2].copy_from_slice(&alpha2);
    out[8..10].copy_from_slice(&alpha2);
    out
}

/// The world's own rules, which name no country.
pub const WORLD: [u8; 2] = *b"XX";

/// A `country` variable's value: the country's string, its rules' revision
/// and their own string.
pub type CountryValue = [u8; 12];

/// The country a `country` value names, or [`None`] for a value naming none:
/// the string is the firmware's own where it is not two letters.
#[must_use]
pub fn decode_country(value: &CountryValue) -> Option<[u8; 2]> {
    let &[first, second, 0, ..] = value else {
        return None;
    };
    (first.is_ascii_uppercase() && second.is_ascii_uppercase()).then_some([first, second])
}

/// The frame control of an authentication frame.
const FC_AUTH: u16 = 0x00B0;
/// How long the firmware stays on the AP's channel for a frame it sends.
const MGMT_DWELL_MS: u32 = 4000;
/// A management frame request's fixed part.
const MGMT_FIXED: usize = 32;

/// The `mgmt_frame` variable's value sending the authentication `body` to
/// `bssid` on channel `number`, as frame `packet`.
///
/// # Errors
///
/// [`Errno::LengthOutOfRange`] for a body the request cannot carry.
pub fn auth_frame(bssid: [u8; 6], number: u8, packet: u32, body: &[u8]) -> Result<Vec<u8>, Errno> {
    let len = u16::try_from(body.len()).map_err(|_| Errno::LengthOutOfRange)?;
    let mut out = alloc::vec![0u8; MGMT_FIXED + body.len()];
    out[4..8].copy_from_slice(&MGMT_DWELL_MS.to_le_bytes());
    out[8..10].copy_from_slice(&len.to_le_bytes());
    out[10..12].copy_from_slice(&FC_AUTH.to_le_bytes());
    out[12..14].copy_from_slice(&u16::from(number).to_le_bytes());
    out[14..20].copy_from_slice(&bssid);
    out[20..26].copy_from_slice(&bssid);
    out[28..32].copy_from_slice(&packet.to_le_bytes());
    out[MGMT_FIXED..].copy_from_slice(body);
    Ok(out)
}

/// External authentication's status words.
const EXTAUTH_FAIL: u16 = 3;
const EXTAUTH_SUCCESS: u16 = 4;
/// An authentication request's or status's length.
const AUTH_STATUS_LEN: usize = 60;

/// The `auth_status` variable's value: the host's SAE with `bssid` for
/// `ssid` ended with 802.11 `status`, yielding `pmkid`.
#[must_use]
pub fn auth_status(
    bssid: [u8; 6],
    ssid: &Ssid,
    status: u16,
    pmkid: &[u8; 16],
) -> [u8; AUTH_STATUS_LEN] {
    let mut out = [0u8; AUTH_STATUS_LEN];
    let flags = if status == 0 {
        EXTAUTH_SUCCESS
    } else {
        EXTAUTH_FAIL
    };
    out[..2].copy_from_slice(&flags.to_le_bytes());
    out[2..8].copy_from_slice(&bssid);
    let name = ssid.as_bytes();
    out[8..12].copy_from_slice(&u32::try_from(name.len()).unwrap_or(0).to_le_bytes());
    out[12..12 + name.len()].copy_from_slice(name);
    out[44..60].copy_from_slice(pmkid);
    out
}

/// The AP an external authentication request names, or [`None`] for a
/// malformed one.
#[must_use]
pub fn auth_request(data: &[u8]) -> Option<[u8; 6]> {
    let request = data.get(..AUTH_STATUS_LEN)?;
    let mut peer = [0u8; 6];
    peer.copy_from_slice(&request[2..8]);
    Some(peer)
}

/// What precedes a received management frame: version, chanspec, signal,
/// time and rate.
const RX_MGMT_FIXED: usize = 16;
/// A management frame's header.
const MGMT_HEADER: usize = 24;

/// The body of the authentication frame an event carries, or [`None`] for one
/// too short to have any. Its event says what it is and who sent it: the
/// vendor's driver writes the frame's own header over, trusting none of it.
#[must_use]
pub fn auth_frame_body(data: &[u8]) -> Option<&[u8]> {
    data.get(RX_MGMT_FIXED + MGMT_HEADER..)
}

/// The association request's elements' length an `assoc_info` value gives,
/// or [`None`] for a malformed one. The firmware may count the request's
/// fixed fields too.
#[must_use]
pub fn assoc_request_len(value: &[u8]) -> Option<usize> {
    let word = value.first_chunk::<4>()?;
    usize::try_from(u32::from_le_bytes(*word)).ok()
}

/// A rate the firmware does not know.
const RATE_UNKNOWN: u32 = u32::MAX;

/// The transmit and receive rates, kbit/s, a `sta_info` value reports, zero
/// for one it does not know, or [`None`] where it reports none.
#[must_use]
pub fn sta_rates(value: &[u8]) -> Option<(u32, u32)> {
    let info = value.get(..76)?;
    let scb_stats = le32(info, 8) & 0x4000 != 0;
    let known = |rate| if rate == RATE_UNKNOWN { 0 } else { rate };
    (le16(info, 0) >= 3 && scb_stats).then(|| (known(le32(info, 68)), known(le32(info, 72))))
}

/// The most chanspecs a `chanspecs` value lists.
const CHANSPECS_MAX: usize = 383;

/// The longest `chanspecs` value: its count and the most chanspecs.
pub const CHANSPECS_LEN: usize = 4 + 4 * CHANSPECS_MAX;

/// The 20 MHz channels a `chanspecs` value lists, or none for a malformed
/// one.
#[must_use]
pub fn channels(io: IoType, value: &[u8]) -> Vec<(u16, Channel)> {
    let Some(count) = value
        .get(..4)
        .and_then(|c| usize::try_from(le32(c, 0)).ok())
    else {
        return Vec::new();
    };
    if count > CHANSPECS_MAX || value.len() < 4 + 4 * count {
        return Vec::new();
    }
    let mut out: Vec<(u16, Channel)> = Vec::new();
    for word in value[4..4 + 4 * count].as_chunks::<4>().0 {
        let spec = u16::from_le_bytes([word[0], word[1]]);
        if let Some(decoded) = decode_chanspec(io, spec).filter(|d| d.width == ChannelWidth::Mhz20)
        {
            if !out.iter().any(|(_, seen)| *seen == decoded.channel) {
                out.push((spec, decoded.channel));
            }
        }
    }
    out
}

/// A channel's regulatory standing, from its `per_chan_info` value.
#[must_use]
pub fn channel_flags(value: &[u8]) -> ChannelFlags {
    let flags = value.get(..4).map_or(0, |v| le32(v, 0));
    let mut out = ChannelFlags::empty();
    if flags & 0x08 != 0 {
        out = out.with(ChannelFlags::RADAR);
    }
    if flags & 0x28 != 0 {
        out = out.with(ChannelFlags::PASSIVE);
    }
    out
}

/// The most a channel may transmit where the firmware does not say: the
/// limit the regulatory blob enforces in the firmware itself.
const DEFAULT_MAX_POWER_DBM: i8 = 20;

/// A regulatory channel of `channel` with `flags`.
#[must_use]
pub const fn reg_channel(channel: Channel, flags: ChannelFlags) -> RegChannel {
    RegChannel {
        channel,
        flags,
        max_power_dbm: DEFAULT_MAX_POWER_DBM,
    }
}

/// Whether a `scan_ver` value is of the v2 scan layout: its major version
/// where it states one, else its own.
#[must_use]
pub fn takes_scan_v2(value: &[u8]) -> bool {
    let word = |at: usize| value.get(at..at + 2).map_or(0, |v| le16(v, 0));
    let version = match word(4) {
        0 => word(0),
        major => major,
    };
    version == 2
}

/// Whether the firmware's capability string `cap` names `token` whole.
#[must_use]
pub fn has_capability(cap: &[u8], token: &str) -> bool {
    let end = cap.iter().position(|&b| b == 0).unwrap_or(cap.len());
    cap[..end]
        .split(u8::is_ascii_whitespace)
        .any(|word| word == token.as_bytes())
}

#[cfg(test)]
#[path = "station_tests.rs"]
pub(crate) mod tests;
