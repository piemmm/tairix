//! Wi-Fi's shared vocabulary and `wlan-v1`, the channel programs reach the
//! wireless service (`wland`) through (`plans/WIRELESS.md` §5).
//!
//! The vocabulary — [`Ssid`], [`Band`], [`Channel`], [`Cipher`], [`Akm`],
//! [`SecurityClass`] — is defined once here and shared by `wlan-v1`, the
//! driver channel (`crate::driver::wlan_channel`) and the 802.11 engine
//! (`lib/wlan`), so the three cannot disagree about what a value means.
//!
//! # `wlan-v1`
//!
//! Every request is one fixed little-endian frame of [`WLAN_REQUEST_LEN`]
//! bytes; a field an operation does not use must be zero, so no request
//! smuggles one field through another's:
//!
//! ```text
//! 0   u32   magic           WLAN_REQUEST_MAGIC
//! 4   u16   version         WLAN_VERSION_V1
//! 6   u16   op
//! 8   [16]  iface           the operations naming a radio
//! 24  [33]  ssid            Join, Forget, SetAutojoin, SetPrivate
//! 57  u8    family          Join, Forget, SetAutojoin, SetPrivate
//! 58  u8    flags           Join; SetAutojoin, SetPrivate, SetRadio (bit 0: on)
//! 59  u8    reserved
//! 60  u16   passphrase_len  Join
//! 62  [256] passphrase      Join, zero past passphrase_len
//! ```
//!
//! A listing — `Interfaces`, `Networks`, `Known` — is answered whole in one
//! reply, so it is one reading of the service, never pages of different ones.
//!
//! Who may ask is decided by the service from the caller's kernel-attested
//! origin, never from the frame. A passphrase crosses only in a `Join`, and
//! both sides wipe the frame that carried it; no reply ever carries one.

use crate::driver::net::MacAddress;
use crate::le::{exact_len, put_u16, put_u32, put_u64, read_u16, read_u32, read_u64};
use crate::net_ipc::{validate_if_name, IF_NAME_LEN};
use crate::origin::{Origin, TrustDomain};
use crate::reply::{decode_status_reply, put_refusal, take_payload, STATUS_REPLY_LEN};
use crate::secret::Secret;
use crate::system_account::WLAND_UID;
use crate::time::NANOS_PER_SEC_U64;
use crate::Errno;

/// The longest SSID (802.11-2020 §9.4.2.2).
pub const SSID_MAX: usize = 32;

/// A network name: 0 to 32 arbitrary octets, never assumed to be text.
///
/// Its `Debug` escapes every octet that is not printable ASCII, so a hostile
/// name reaching a diagnostic cannot carry control sequences with it.
///
/// Names order as their octets do, byte by byte, a prefix first.
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
pub struct Ssid {
    len: u8,
    octets: [u8; SSID_MAX],
}

impl Ord for Ssid {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.as_bytes().cmp(other.as_bytes())
    }
}

impl PartialOrd for Ssid {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ssid {
    /// The empty name a hidden network beacons with.
    pub const EMPTY: Self = Self {
        len: 0,
        octets: [0; SSID_MAX],
    };

    /// Encoded size: a length octet, then 32 octets zero past the length.
    pub const WIRE_LEN: usize = 1 + SSID_MAX;

    /// The name `octets`.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for more than [`SSID_MAX`] octets.
    pub fn new(octets: &[u8]) -> Result<Self, Errno> {
        if octets.len() > SSID_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        let mut out = Self::EMPTY;
        out.octets[..octets.len()].copy_from_slice(octets);
        out.len = u8::try_from(octets.len()).map_err(|_| Errno::LengthOutOfRange)?;
        Ok(out)
    }

    /// Its octets.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.octets[..usize::from(self.len)]
    }

    /// Whether it is the empty name.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Its wire form: the length, then the octets zero-padded.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0] = self.len;
        out[1..].copy_from_slice(&self.octets);
        out
    }

    /// Read one from `bytes`, which is exactly [`Self::WIRE_LEN`] long.
    ///
    /// # Errors
    ///
    /// [`Errno::LengthOutOfRange`] for a length past 32, [`Errno::OutOfRange`]
    /// for a non-zero octet past the length.
    pub fn read(bytes: &[u8]) -> Result<Self, Errno> {
        exact_len(bytes, Self::WIRE_LEN)?;
        let len = usize::from(bytes[0]);
        if len > SSID_MAX {
            return Err(Errno::LengthOutOfRange);
        }
        if bytes[1 + len..].iter().any(|&b| b != 0) {
            return Err(Errno::OutOfRange);
        }
        Self::new(&bytes[1..=len])
    }
}

impl core::fmt::Debug for Ssid {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Ssid(\"")?;
        for &b in self.as_bytes() {
            if (b.is_ascii_graphic() && b != b'"' && b != b'\\') || b == b' ' {
                write!(f, "{}", char::from(b))?;
            } else {
                write!(f, "\\x{b:02x}")?;
            }
        }
        f.write_str("\")")
    }
}

/// A frequency band.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Band {
    /// 2.4 GHz.
    Ghz2_4 = 1,
    /// 5 GHz.
    Ghz5 = 2,
    /// 6 GHz.
    Ghz6 = 3,
}

impl Band {
    /// Every band, lowest first.
    pub const ALL: [Self; 3] = [Self::Ghz2_4, Self::Ghz5, Self::Ghz6];

    /// The band a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            1 => Ok(Self::Ghz2_4),
            2 => Ok(Self::Ghz5),
            3 => Ok(Self::Ghz6),
            _ => Err(Errno::OutOfRange),
        }
    }

    const fn bit(self) -> u8 {
        1 << (self as u8 - 1)
    }

    /// Its one machine spelling, as readings and listings give it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ghz2_4 => "2.4GHz",
            Self::Ghz5 => "5GHz",
            Self::Ghz6 => "6GHz",
        }
    }
}

/// A set of bands.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct BandSet(u8);

impl BandSet {
    /// No band.
    pub const EMPTY: Self = Self(0);

    const DEFINED: u8 = 0b111;

    /// The set holding `band` alone.
    #[must_use]
    pub const fn of(band: Band) -> Self {
        Self(band.bit())
    }

    /// The set `bits` encode.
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

    /// Whether `band` is in it.
    #[must_use]
    pub const fn contains(self, band: Band) -> bool {
        self.0 & band.bit() != 0
    }

    /// It with `band` added.
    #[must_use]
    pub const fn with(self, band: Band) -> Self {
        Self(self.0 | band.bit())
    }
}

/// A 20 MHz channel: its band and its number there.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct Channel {
    band: Band,
    number: u8,
}

impl Channel {
    /// Encoded size: band, then number.
    pub const WIRE_LEN: usize = 2;

    /// Channel 1 at 2.4 GHz, filling the unused slots of a fixed-capacity
    /// channel list.
    pub(crate) const FILLER: Self = Self {
        band: Band::Ghz2_4,
        number: 1,
    };

    /// The channel `number` in `band`, where that band numbers a 20 MHz
    /// channel so: 1–14 at 2.4 GHz; 32–144 in steps of four and 149–177 at
    /// 5 GHz; 1–233 at one more than a multiple of four, and 2, at 6 GHz.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other number.
    pub const fn new(band: Band, number: u8) -> Result<Self, Errno> {
        let valid = match band {
            Band::Ghz2_4 => number >= 1 && number <= 14,
            Band::Ghz5 => {
                (number >= 32 && number <= 144 && number.is_multiple_of(4))
                    || (number >= 149 && number <= 177 && number % 4 == 1)
            }
            Band::Ghz6 => number == 2 || (number >= 1 && number <= 233 && number % 4 == 1),
        };
        if valid {
            Ok(Self { band, number })
        } else {
            Err(Errno::OutOfRange)
        }
    }

    /// Its band.
    #[must_use]
    pub const fn band(self) -> Band {
        self.band
    }

    /// Its number within the band.
    #[must_use]
    pub const fn number(self) -> u8 {
        self.number
    }

    /// Its centre frequency in MHz (802.11-2020 §17.3.8.4.2, §19.3.15.1,
    /// §27.3.23.2).
    #[must_use]
    pub const fn centre_mhz(self) -> u32 {
        let n = self.number as u32;
        match self.band {
            Band::Ghz2_4 if n == 14 => 2484,
            Band::Ghz2_4 => 2407 + 5 * n,
            Band::Ghz5 => 5000 + 5 * n,
            Band::Ghz6 if n == 2 => 5935,
            Band::Ghz6 => 5950 + 5 * n,
        }
    }

    /// Its wire form: the band, then the number.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; Self::WIRE_LEN] {
        [self.band as u8, self.number]
    }

    /// Read one from `bytes`, exactly [`Self::WIRE_LEN`] long.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an unknown band or a number it does not use.
    pub fn read(bytes: &[u8]) -> Result<Self, Errno> {
        exact_len(bytes, Self::WIRE_LEN)?;
        Self::new(Band::from_u8(bytes[0])?, bytes[1])
    }
}

/// The width an association operates at.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ChannelWidth {
    /// 20 MHz.
    Mhz20 = 0,
    /// 40 MHz.
    Mhz40 = 1,
    /// 80 MHz.
    Mhz80 = 2,
    /// 160 MHz.
    Mhz160 = 3,
    /// 320 MHz.
    Mhz320 = 4,
}

impl ChannelWidth {
    /// The width a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Mhz20),
            1 => Ok(Self::Mhz40),
            2 => Ok(Self::Mhz80),
            3 => Ok(Self::Mhz160),
            4 => Ok(Self::Mhz320),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Its width in megahertz.
    #[must_use]
    pub const fn mhz(self) -> u16 {
        match self {
            Self::Mhz20 => 20,
            Self::Mhz40 => 40,
            Self::Mhz80 => 80,
            Self::Mhz160 => 160,
            Self::Mhz320 => 320,
        }
    }
}

/// The OUI every IEEE 802.11 suite selector this vocabulary names carries
/// (802.11-2020 Table 9-149).
pub const IEEE80211_OUI: [u8; 3] = [0x00, 0x0f, 0xac];

/// Length, in bytes, of a PMKID: the name a PMK is cached and offered by
/// (802.11-2020 §12.7.1.3).
pub const PMKID_LEN: usize = 16;

/// A cipher suite a key may be installed for. Broken ciphers — WEP and TKIP —
/// have no variant: nothing here can ask for one.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Cipher {
    /// CCMP-128.
    Ccmp128 = 1,
    /// GCMP-128.
    Gcmp128 = 2,
    /// CCMP-256.
    Ccmp256 = 3,
    /// GCMP-256.
    Gcmp256 = 4,
    /// BIP-CMAC-128, protecting group-addressed management frames.
    BipCmac128 = 5,
    /// BIP-GMAC-128.
    BipGmac128 = 6,
    /// BIP-GMAC-256.
    BipGmac256 = 7,
    /// BIP-CMAC-256.
    BipCmac256 = 8,
}

impl Cipher {
    /// Every cipher.
    pub const ALL: [Self; 8] = [
        Self::Ccmp128,
        Self::Gcmp128,
        Self::Ccmp256,
        Self::Gcmp256,
        Self::BipCmac128,
        Self::BipGmac128,
        Self::BipGmac256,
        Self::BipCmac256,
    ];

    /// The cipher a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            1 => Ok(Self::Ccmp128),
            2 => Ok(Self::Gcmp128),
            3 => Ok(Self::Ccmp256),
            4 => Ok(Self::Gcmp256),
            5 => Ok(Self::BipCmac128),
            6 => Ok(Self::BipGmac128),
            7 => Ok(Self::BipGmac256),
            8 => Ok(Self::BipCmac256),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Its suite type under [`IEEE80211_OUI`].
    #[must_use]
    pub const fn suite_type(self) -> u8 {
        match self {
            Self::Ccmp128 => 4,
            Self::Gcmp128 => 8,
            Self::Ccmp256 => 10,
            Self::Gcmp256 => 9,
            Self::BipCmac128 => 6,
            Self::BipGmac128 => 11,
            Self::BipGmac256 => 12,
            Self::BipCmac256 => 13,
        }
    }

    /// The cipher a suite type names, if it is one this vocabulary has.
    #[must_use]
    pub const fn from_suite_type(suite_type: u8) -> Option<Self> {
        match suite_type {
            4 => Some(Self::Ccmp128),
            8 => Some(Self::Gcmp128),
            10 => Some(Self::Ccmp256),
            9 => Some(Self::Gcmp256),
            6 => Some(Self::BipCmac128),
            11 => Some(Self::BipGmac128),
            12 => Some(Self::BipGmac256),
            13 => Some(Self::BipCmac256),
            _ => None,
        }
    }

    /// Its key length in bytes.
    #[must_use]
    pub const fn key_len(self) -> usize {
        match self {
            Self::Ccmp128 | Self::Gcmp128 | Self::BipCmac128 | Self::BipGmac128 => 16,
            Self::Ccmp256 | Self::Gcmp256 | Self::BipGmac256 | Self::BipCmac256 => 32,
        }
    }

    /// Whether it protects group-addressed management frames rather than
    /// data.
    #[must_use]
    pub const fn is_management(self) -> bool {
        matches!(
            self,
            Self::BipCmac128 | Self::BipGmac128 | Self::BipGmac256 | Self::BipCmac256
        )
    }

    const fn bit(self) -> u16 {
        1 << (self as u8 - 1)
    }
}

/// A set of ciphers.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct CipherSet(u16);

impl CipherSet {
    /// No cipher.
    pub const EMPTY: Self = Self(0);

    const DEFINED: u16 = 0xff;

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

    /// Whether `cipher` is in it.
    #[must_use]
    pub const fn contains(self, cipher: Cipher) -> bool {
        self.0 & cipher.bit() != 0
    }

    /// It with `cipher` added.
    #[must_use]
    pub const fn with(self, cipher: Cipher) -> Self {
        Self(self.0 | cipher.bit())
    }
}

/// An authentication and key management suite TAIRiX joins with.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum Akm {
    /// PSK (suite 2): WPA2-Personal.
    Psk = 1,
    /// PSK over SHA-256 (suite 6).
    PskSha256 = 2,
    /// SAE (suite 8): WPA3-Personal.
    Sae = 3,
}

impl Akm {
    /// Every AKM, weakest first.
    pub const ALL: [Self; 3] = [Self::Psk, Self::PskSha256, Self::Sae];

    /// The AKM a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            1 => Ok(Self::Psk),
            2 => Ok(Self::PskSha256),
            3 => Ok(Self::Sae),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Its suite type under [`IEEE80211_OUI`].
    #[must_use]
    pub const fn suite_type(self) -> u8 {
        match self {
            Self::Psk => 2,
            Self::PskSha256 => 6,
            Self::Sae => 8,
        }
    }

    /// The AKM a suite type names, if it is one TAIRiX joins with.
    #[must_use]
    pub const fn from_suite_type(suite_type: u8) -> Option<Self> {
        match suite_type {
            2 => Some(Self::Psk),
            6 => Some(Self::PskSha256),
            8 => Some(Self::Sae),
            _ => None,
        }
    }

    const fn bit(self) -> u8 {
        1 << (self as u8 - 1)
    }
}

/// A set of AKMs.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct AkmSet(u8);

impl AkmSet {
    /// No AKM.
    pub const EMPTY: Self = Self(0);

    const DEFINED: u8 = 0b111;

    /// The set `bits` encode.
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

    /// Whether `akm` is in it.
    #[must_use]
    pub const fn contains(self, akm: Akm) -> bool {
        self.0 & akm.bit() != 0
    }

    /// It with `akm` added.
    #[must_use]
    pub const fn with(self, akm: Akm) -> Self {
        Self(self.0 | akm.bit())
    }

    /// It with `akm` taken out.
    #[must_use]
    pub const fn without(self, akm: Akm) -> Self {
        Self(self.0 & !akm.bit())
    }
}

/// What a network's credential is: nothing, or a passphrase. A network is
/// remembered by its name and its family, so a network that moves from
/// WPA2 to WPA3 keeps its passphrase.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum SecurityFamily {
    /// No credential.
    Open = 0,
    /// A passphrase: WPA2-, WPA3- or transition-mode Personal.
    Personal = 1,
}

impl SecurityFamily {
    /// The family a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Open),
            1 => Ok(Self::Personal),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Its one machine spelling, as listings give it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Personal => "personal",
        }
    }
}

/// Characters a WPA2 passphrase holds at least and at most.
const PSK_PASSPHRASE_CHARS: core::ops::RangeInclusive<usize> = 8..=63;

/// Hexadecimal digits that spell a raw PSK.
pub const RAW_PSK_DIGITS: usize = 64;

/// Whether `passphrase` is a WPA2 passphrase: 8 to 63 ASCII characters, each
/// printable (IEEE 802.11-2020 Annex J.4.1).
#[must_use]
pub fn is_psk_passphrase(passphrase: &[u8]) -> bool {
    PSK_PASSPHRASE_CHARS.contains(&passphrase.len())
        && passphrase.iter().all(|byte| (b' '..=b'~').contains(byte))
}

/// Whether `passphrase` spells a raw PSK: 64 hexadecimal digits, which key a
/// WPA2 network directly; to SAE they are a password like any other.
#[must_use]
pub fn is_raw_psk(passphrase: &[u8]) -> bool {
    passphrase.len() == RAW_PSK_DIGITS && passphrase.iter().all(u8::is_ascii_hexdigit)
}

/// How a network is secured, as its beacons say.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum SecurityClass {
    /// No security.
    Open = 0,
    /// WPA2-Personal.
    Wpa2Personal = 1,
    /// WPA3-Personal.
    Wpa3Personal = 2,
    /// WPA2/WPA3 transition: both offered, WPA3 joined where possible.
    Wpa3Transition = 3,
    /// 802.1X: not joined by this system.
    Enterprise = 4,
    /// WEP, TKIP or WPA1: refused.
    Unsupported = 5,
}

impl SecurityClass {
    /// The class a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Open),
            1 => Ok(Self::Wpa2Personal),
            2 => Ok(Self::Wpa3Personal),
            3 => Ok(Self::Wpa3Transition),
            4 => Ok(Self::Enterprise),
            5 => Ok(Self::Unsupported),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Its one machine spelling, as readings and listings give it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Wpa2Personal => "wpa2-personal",
            Self::Wpa3Personal => "wpa3-personal",
            Self::Wpa3Transition => "wpa3-transition",
            Self::Enterprise => "enterprise",
            Self::Unsupported => "unsupported",
        }
    }

    /// Whether `passphrase`, UTF-8 text, can join a network of this class:
    /// nothing for an open one; for WPA2 a passphrase or a raw PSK; for WPA3
    /// any password of 1 to [`PASSPHRASE_MAX`] octets; for transition mode
    /// either.
    #[must_use]
    pub fn admits(self, passphrase: &[u8]) -> bool {
        let psk = || is_psk_passphrase(passphrase) || is_raw_psk(passphrase);
        let sae = || (1..=PASSPHRASE_MAX).contains(&passphrase.len());
        match self {
            Self::Open => passphrase.is_empty(),
            Self::Wpa2Personal => psk(),
            Self::Wpa3Personal => sae(),
            Self::Wpa3Transition => psk() || sae(),
            Self::Enterprise | Self::Unsupported => false,
        }
    }

    /// The family a network of this class is remembered in, or `None` for a
    /// class this system does not join.
    #[must_use]
    pub const fn family(self) -> Option<SecurityFamily> {
        match self {
            Self::Open => Some(SecurityFamily::Open),
            Self::Wpa2Personal | Self::Wpa3Personal | Self::Wpa3Transition => {
                Some(SecurityFamily::Personal)
            }
            Self::Enterprise | Self::Unsupported => None,
        }
    }
}

/// What a caller may do with the radios, as the wireless service answers it
/// for whoever asks.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum WlanAccess {
    /// Nothing.
    None = 0,
    /// Read the radios, the networks around them and those remembered.
    Read = 1,
    /// Read, and change what the radios do and what the machine remembers.
    Control = 2,
}

impl WlanAccess {
    /// The access a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::None),
            1 => Ok(Self::Read),
            2 => Ok(Self::Control),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Whether a request needing `needed` may go ahead.
    ///
    /// # Errors
    ///
    /// [`Errno::ReadOnly`] for a caller left reading only, and
    /// [`Errno::PermissionDenied`] for one short of reading.
    pub const fn admits(self, needed: Self) -> Result<(), Errno> {
        match (self, needed) {
            (Self::Control, _)
            | (Self::Read, Self::Read | Self::None)
            | (Self::None, Self::None) => Ok(()),
            (Self::Read, Self::Control) => Err(Errno::ReadOnly),
            (Self::None, _) => Err(Errno::PermissionDenied),
        }
    }
}

/// Where a radio stands.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum WlanState {
    /// The radio is off.
    Off = 0,
    /// On, joined to nothing.
    Idle = 1,
    /// Scanning, joined to nothing.
    Scanning = 2,
    /// Joining a network.
    Joining = 3,
    /// Joined.
    Connected = 4,
    /// Leaving a network.
    Disconnecting = 5,
}

impl WlanState {
    /// The state a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::Off),
            1 => Ok(Self::Idle),
            2 => Ok(Self::Scanning),
            3 => Ok(Self::Joining),
            4 => Ok(Self::Connected),
            5 => Ok(Self::Disconnecting),
            _ => Err(Errno::OutOfRange),
        }
    }

    /// Its one machine spelling, as readings and listings give it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Idle => "idle",
            Self::Scanning => "scanning",
            Self::Joining => "joining",
            Self::Connected => "connected",
            Self::Disconnecting => "disconnecting",
        }
    }
}

/// How the latest join attempt stands.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum JoinOutcome {
    /// No attempt yet.
    None = 0,
    /// Under way.
    Joining = 1,
    /// Joined.
    Connected = 2,
    /// Failed; [`JoinFailure`] says why.
    Failed = 3,
}

impl JoinOutcome {
    /// The outcome a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::None),
            1 => Ok(Self::Joining),
            2 => Ok(Self::Connected),
            3 => Ok(Self::Failed),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// Why a join failed, in the words a person is told.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum JoinFailure {
    /// It has not failed.
    None = 0,
    /// The passphrase is wrong.
    WrongPassphrase = 1,
    /// No such network is in range.
    NotFound = 2,
    /// The network refused the join; the status code names how.
    Refused = 3,
    /// The network stopped answering.
    NoAnswer = 4,
    /// The network's security is one this system or radio does not join.
    Unsupported = 5,
    /// The radio failed.
    DeviceFault = 6,
    /// Another join, a disconnect or the radio turned off replaced it.
    Superseded = 7,
    /// It was joined and then lost; the reason code names how.
    Lost = 8,
    /// The access point's security did not verify against what it beacons:
    /// it may be an impostor.
    SecurityCheck = 9,
}

impl JoinFailure {
    /// The failure a wire byte names.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for any other byte.
    pub const fn from_u8(byte: u8) -> Result<Self, Errno> {
        match byte {
            0 => Ok(Self::None),
            1 => Ok(Self::WrongPassphrase),
            2 => Ok(Self::NotFound),
            3 => Ok(Self::Refused),
            4 => Ok(Self::NoAnswer),
            5 => Ok(Self::Unsupported),
            6 => Ok(Self::DeviceFault),
            7 => Ok(Self::Superseded),
            8 => Ok(Self::Lost),
            9 => Ok(Self::SecurityCheck),
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// The name the Settings pane for Wi-Fi is opened by — spelled once, because
/// the desktop session names it and the Settings application resolves it.
pub const WIFI_SETTINGS_PANE: &str = "wifi";

/// The directory the wireless service keeps the networks the machine joins
/// in, owner-only.
pub const WIRELESS_STATE_DIR: &str = "/System/Settings/Wireless";

/// Reserved well-known call endpoint of the wireless service (`"WLN1"`
/// little-endian), reserved to its account: a squatter would otherwise be
/// handed every passphrase a person types to join a network.
pub const WLAN_ENDPOINT: u64 = u64::from_le_bytes(*b"WLN1\0\0\0\0");

/// Whether a kernel-attested `origin` is the wireless service.
#[must_use]
pub fn from_wireless_service(origin: &Origin) -> bool {
    origin.trust_domain() == TrustDomain::User && origin.uid() == WLAND_UID
}

/// Magic of a `wlan-v1` request (`"WLNR"` little-endian).
pub const WLAN_REQUEST_MAGIC: u32 = u32::from_le_bytes(*b"WLNR");

/// The `wlan-v1` protocol version.
pub const WLAN_VERSION_V1: u16 = 1;

/// The longest passphrase a join carries, in octets: SAE's bound. A PSK
/// passphrase's own 8–63 printable characters are the service's rule.
pub const PASSPHRASE_MAX: usize = 256;

/// Networks the wireless service remembers at most: a fixed containment
/// bound on its store, and so on a `Known` listing.
pub const KNOWN_NETWORKS_MAX: usize = 256;

/// Radios the wireless service follows at once: a fixed containment bound,
/// far past any machine's, and so on an `Interfaces` listing.
pub const WLAN_RADIOS_MAX: usize = 64;

/// The longest a request waits for its answer, a store write included: no
/// request waits on a radio, so a client waiting longer is waiting on a
/// service that stopped answering.
pub const WLAN_ANSWER_WITHIN_NS: u64 = 10 * NANOS_PER_SEC_U64;

/// The longest a join stays under way: the wireless service ends every join,
/// joined or failed, within this of taking it, so a client that has waited
/// longer is waiting on a service that stopped answering.
pub const JOIN_SETTLE_NS: u64 = 90 * NANOS_PER_SEC_U64;

/// The longest a scan asked for takes to finish: at once while the radio is
/// idle or joined, once the join in hand settles otherwise.
pub const SCAN_SETTLE_NS: u64 = JOIN_SETTLE_NS + 30 * NANOS_PER_SEC_U64;

/// Length of every `wlan-v1` request frame.
pub const WLAN_REQUEST_LEN: usize = OFF_PASS + PASSPHRASE_MAX;

const OFF_IFACE: usize = 8;
const OFF_SSID: usize = 24;
const OFF_FAMILY: usize = 57;
const OFF_FLAGS: usize = 58;
const OFF_RESERVED: usize = 59;
const OFF_PASS_LEN: usize = 60;
const OFF_PASS: usize = 62;

/// How a join treats its network.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct JoinFlags(u8);

impl JoinFlags {
    /// The network does not beacon its name, so it is probed for by name.
    pub const HIDDEN: Self = Self(1 << 0);
    /// Remember the network once joined.
    pub const SAVE: Self = Self(1 << 1);
    /// Join it again on its own when in range.
    pub const AUTOJOIN: Self = Self(1 << 2);
    /// Join from its private address, whatever the machine's default.
    pub const PRIVATE: Self = Self(1 << 3);
    /// Join from the radio's own address, whatever the machine's default.
    /// With neither this nor [`Self::PRIVATE`] a network new to the machine
    /// is joined as its policy says.
    pub const HARDWARE: Self = Self(1 << 4);

    const DEFINED: u8 = 0x1f;

    /// No flag.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// The flags `bits` encode.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an undefined bit, or for both addresses at
    /// once.
    pub const fn from_bits(bits: u8) -> Result<Self, Errno> {
        let both = Self::PRIVATE.0 | Self::HARDWARE.0;
        if bits & !Self::DEFINED != 0 || bits & both == both {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(bits))
    }

    /// The address a join asks for: `Some(true)` the private one,
    /// `Some(false)` the radio's own, [`None`] the machine's default.
    #[must_use]
    pub const fn private(self) -> Option<bool> {
        if self.contains(Self::PRIVATE) {
            Some(true)
        } else if self.contains(Self::HARDWARE) {
            Some(false)
        } else {
            None
        }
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

    /// It with `other`'s flags added. The two addresses are one choice, so
    /// an address `other` asks for replaces the one it held.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        let addresses = Self::PRIVATE.0 | Self::HARDWARE.0;
        let kept = if other.0 & addresses == 0 {
            self.0
        } else {
            self.0 & !addresses
        };
        Self(kept | other.0)
    }
}

/// A radio's interface name, validated by the network stack's grammar.
pub type IfName = [u8; IF_NAME_LEN];

/// A remembered network's identity: its name and its security family.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct NetworkKey {
    /// Its name.
    pub ssid: Ssid,
    /// Its family.
    pub family: SecurityFamily,
}

/// A join.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct JoinRequest<'a> {
    /// The radio.
    pub iface: IfName,
    /// The network.
    pub network: NetworkKey,
    /// How the join treats it.
    pub flags: JoinFlags,
    /// The passphrase: empty for an open network.
    pub passphrase: Secret<'a>,
}

/// A `wlan-v1` request.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WlanRequest<'a> {
    /// What the caller may do.
    Access,
    /// The radios.
    Interfaces,
    /// One radio's status.
    Status {
        /// The radio.
        iface: IfName,
    },
    /// Scan now.
    Scan {
        /// The radio.
        iface: IfName,
    },
    /// The networks the radio last saw.
    Networks {
        /// The radio.
        iface: IfName,
    },
    /// Join a network.
    Join(JoinRequest<'a>),
    /// Leave the network.
    Disconnect {
        /// The radio.
        iface: IfName,
    },
    /// The remembered networks.
    Known,
    /// Forget a network.
    Forget {
        /// The network.
        network: NetworkKey,
    },
    /// Turn a network's joining on its own on or off.
    SetAutojoin {
        /// The network.
        network: NetworkKey,
        /// On.
        on: bool,
    },
    /// Turn a network's private address on or off.
    SetPrivate {
        /// The network.
        network: NetworkKey,
        /// On.
        on: bool,
    },
    /// Turn a radio on or off.
    SetRadio {
        /// The radio.
        iface: IfName,
        /// On.
        on: bool,
    },
}

#[repr(u16)]
#[derive(Copy, Clone)]
enum Op {
    Interfaces = 1,
    Status = 2,
    Scan = 3,
    Networks = 4,
    Join = 5,
    Disconnect = 6,
    Known = 7,
    Forget = 8,
    SetAutojoin = 9,
    SetPrivate = 10,
    SetRadio = 11,
    Access = 12,
}

impl WlanRequest<'_> {
    const fn op(&self) -> Op {
        match self {
            Self::Interfaces => Op::Interfaces,
            Self::Status { .. } => Op::Status,
            Self::Scan { .. } => Op::Scan,
            Self::Networks { .. } => Op::Networks,
            Self::Join(_) => Op::Join,
            Self::Disconnect { .. } => Op::Disconnect,
            Self::Known => Op::Known,
            Self::Forget { .. } => Op::Forget,
            Self::SetAutojoin { .. } => Op::SetAutojoin,
            Self::SetPrivate { .. } => Op::SetPrivate,
            Self::SetRadio { .. } => Op::SetRadio,
            Self::Access => Op::Access,
        }
    }

    /// Encode the request into `out`, exactly [`WLAN_REQUEST_LEN`] long. The
    /// caller wipes `out` once the call it carried returns.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short `out`, [`Errno::LengthOutOfRange`]
    /// for a passphrase past [`PASSPHRASE_MAX`], and [`Errno::OutOfRange`] for
    /// an interface name the grammar refuses.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Errno> {
        let out = out
            .get_mut(..WLAN_REQUEST_LEN)
            .ok_or(Errno::BufferTooSmall)?;
        out.fill(0);
        put_u32(out, 0, WLAN_REQUEST_MAGIC);
        put_u16(out, 4, WLAN_VERSION_V1);
        put_u16(out, 6, self.op() as u16);
        match *self {
            Self::Access | Self::Interfaces | Self::Known => {}
            Self::Status { iface }
            | Self::Scan { iface }
            | Self::Disconnect { iface }
            | Self::Networks { iface } => {
                put_iface(out, &iface)?;
            }
            Self::Join(join) => {
                put_iface(out, &join.iface)?;
                put_network(out, &join.network);
                out[OFF_FLAGS] = join.flags.bits();
                let pass = join.passphrase.expose().as_bytes();
                if pass.len() > PASSPHRASE_MAX {
                    return Err(Errno::LengthOutOfRange);
                }
                put_u16(
                    out,
                    OFF_PASS_LEN,
                    u16::try_from(pass.len()).map_err(|_| Errno::LengthOutOfRange)?,
                );
                out[OFF_PASS..OFF_PASS + pass.len()].copy_from_slice(pass);
            }
            Self::Forget { network } => put_network(out, &network),
            Self::SetAutojoin { network, on } | Self::SetPrivate { network, on } => {
                put_network(out, &network);
                out[OFF_FLAGS] = u8::from(on);
            }
            Self::SetRadio { iface, on } => {
                put_iface(out, &iface)?;
                out[OFF_FLAGS] = u8::from(on);
            }
        }
        Ok(WLAN_REQUEST_LEN)
    }

    /// Decode a request, borrowing its passphrase from `bytes`.
    ///
    /// # Errors
    ///
    /// [`Errno::BadMagic`] for a wrong magic, [`Errno::AbiVersionUnsupported`]
    /// for another version, [`Errno::LengthOutOfRange`] for a frame of another
    /// length or a passphrase past its bound, and [`Errno::OutOfRange`] for an
    /// unknown operation, an invalid field, or any field the operation does
    /// not use left non-zero.
    pub fn decode(bytes: &[u8]) -> Result<WlanRequest<'_>, Errno> {
        if bytes.len() != WLAN_REQUEST_LEN {
            return Err(Errno::LengthOutOfRange);
        }
        if read_u32(bytes, 0) != WLAN_REQUEST_MAGIC {
            return Err(Errno::BadMagic);
        }
        if read_u16(bytes, 4) != WLAN_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        if bytes[OFF_RESERVED] != 0 {
            return Err(Errno::OutOfRange);
        }
        let used = Used::of(read_u16(bytes, 6))?;
        used.unused_are_zero(bytes)?;
        let request = match used.op {
            Op::Access => WlanRequest::Access,
            Op::Interfaces => WlanRequest::Interfaces,
            Op::Known => WlanRequest::Known,
            Op::Status => WlanRequest::Status {
                iface: iface(bytes)?,
            },
            Op::Scan => WlanRequest::Scan {
                iface: iface(bytes)?,
            },
            Op::Disconnect => WlanRequest::Disconnect {
                iface: iface(bytes)?,
            },
            Op::Networks => WlanRequest::Networks {
                iface: iface(bytes)?,
            },
            Op::Join => {
                let flags = JoinFlags::from_bits(bytes[OFF_FLAGS])?;
                let len = usize::from(read_u16(bytes, OFF_PASS_LEN));
                if len > PASSPHRASE_MAX {
                    return Err(Errno::LengthOutOfRange);
                }
                if bytes[OFF_PASS + len..].iter().any(|&b| b != 0) {
                    return Err(Errno::OutOfRange);
                }
                let text = core::str::from_utf8(&bytes[OFF_PASS..OFF_PASS + len])
                    .map_err(|_| Errno::OutOfRange)?;
                WlanRequest::Join(JoinRequest {
                    iface: iface(bytes)?,
                    network: network(bytes)?,
                    flags,
                    passphrase: Secret::new(text),
                })
            }
            Op::Forget => WlanRequest::Forget {
                network: network(bytes)?,
            },
            Op::SetAutojoin => WlanRequest::SetAutojoin {
                network: network(bytes)?,
                on: on_flag(bytes)?,
            },
            Op::SetPrivate => WlanRequest::SetPrivate {
                network: network(bytes)?,
                on: on_flag(bytes)?,
            },
            Op::SetRadio => WlanRequest::SetRadio {
                iface: iface(bytes)?,
                on: on_flag(bytes)?,
            },
        };
        Ok(request)
    }
}

/// The fields of a request frame, as an operation reads them.
mod field {
    pub const IFACE: u8 = 1 << 0;
    pub const NETWORK: u8 = 1 << 1;
    pub const FLAGS: u8 = 1 << 2;
    pub const PASSPHRASE: u8 = 1 << 3;
}

/// Which fields an operation reads, so every other must be zero.
struct Used {
    op: Op,
    fields: u8,
}

impl Used {
    fn of(op: u16) -> Result<Self, Errno> {
        use field::{FLAGS, IFACE, NETWORK, PASSPHRASE};
        let (op, fields) = match op {
            1 => (Op::Interfaces, 0),
            2 => (Op::Status, IFACE),
            3 => (Op::Scan, IFACE),
            4 => (Op::Networks, IFACE),
            5 => (Op::Join, IFACE | NETWORK | FLAGS | PASSPHRASE),
            6 => (Op::Disconnect, IFACE),
            7 => (Op::Known, 0),
            8 => (Op::Forget, NETWORK),
            9 => (Op::SetAutojoin, NETWORK | FLAGS),
            10 => (Op::SetPrivate, NETWORK | FLAGS),
            11 => (Op::SetRadio, IFACE | FLAGS),
            12 => (Op::Access, 0),
            _ => return Err(Errno::OutOfRange),
        };
        Ok(Self { op, fields })
    }

    fn unused_are_zero(&self, bytes: &[u8]) -> Result<(), Errno> {
        let spans = [
            (field::IFACE, OFF_IFACE, OFF_SSID),
            (field::NETWORK, OFF_SSID, OFF_FLAGS),
            (field::FLAGS, OFF_FLAGS, OFF_RESERVED),
            (field::PASSPHRASE, OFF_PASS_LEN, WLAN_REQUEST_LEN),
        ];
        if spans.iter().any(|&(used, from, to)| {
            self.fields & used == 0 && bytes[from..to].iter().any(|&b| b != 0)
        }) {
            return Err(Errno::OutOfRange);
        }
        Ok(())
    }
}

fn put_iface(out: &mut [u8], iface: &IfName) -> Result<(), Errno> {
    validate_if_name(iface)?;
    out[OFF_IFACE..OFF_SSID].copy_from_slice(iface);
    Ok(())
}

fn iface(bytes: &[u8]) -> Result<IfName, Errno> {
    let mut name = [0u8; IF_NAME_LEN];
    name.copy_from_slice(&bytes[OFF_IFACE..OFF_SSID]);
    validate_if_name(&name)?;
    Ok(name)
}

fn put_network(out: &mut [u8], network: &NetworkKey) {
    out[OFF_SSID..OFF_FAMILY].copy_from_slice(&network.ssid.to_bytes());
    out[OFF_FAMILY] = network.family as u8;
}

fn network(bytes: &[u8]) -> Result<NetworkKey, Errno> {
    Ok(NetworkKey {
        ssid: Ssid::read(&bytes[OFF_SSID..OFF_FAMILY])?,
        family: SecurityFamily::from_u8(bytes[OFF_FAMILY])?,
    })
}

fn on_flag(bytes: &[u8]) -> Result<bool, Errno> {
    crate::le::decode_bool(bytes[OFF_FLAGS])
}

/// Magic of a device hand-off (`"WLDV"` little-endian).
pub const WLAN_DEVICE_MAGIC: u32 = u32::from_le_bytes(*b"WLDV");

/// Length of every device hand-off frame.
pub const WLAN_DEVICE_REQUEST_LEN: usize = 40;

/// A radio handed to the wireless service or let go: the device manager's
/// hand-offs, which the service admits under `CAP_NET_ADMIN`. A frame of its
/// own, so nothing the device manager sends shares a layout with a request
/// that carries a passphrase.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WlanDeviceRequest {
    /// Serve the radio whose control channel is `endpoint`, published as the
    /// hardware-tree node `channel`, under `iface`, the name its interface
    /// has in the network stack. A channel already served is renamed; a name
    /// already served on another channel moves to this one, the radio's
    /// driver having restarted. The endpoint lies in
    /// [`WLAN_CHANNEL_ENDPOINTS`](crate::driver::wlan_channel::WLAN_CHANNEL_ENDPOINTS),
    /// whose ids only a driver the kernel loaded for a node may serve, so
    /// the passphrase a join hands a radio never reaches anything else.
    Bind {
        /// The control channel's endpoint.
        endpoint: u64,
        /// The interface's name.
        iface: IfName,
        /// The node the channel was published as.
        channel: u32,
    },
    /// Let the radio whose control channel is the node `channel` go: its
    /// device left.
    Unbind {
        /// The node the channel was published as.
        channel: u32,
    },
}

const DEVICE_OP_BIND: u16 = 1;
const DEVICE_OP_UNBIND: u16 = 2;
const DEVICE_OFF_ENDPOINT: usize = 8;
const DEVICE_OFF_IFACE: usize = 16;
const DEVICE_OFF_CHANNEL: usize = 32;
const DEVICE_OFF_RESERVED: usize = 36;

impl WlanDeviceRequest {
    /// Encode the hand-off.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an interface name the grammar refuses or an
    /// endpoint outside the radio channels' block.
    pub fn encode(&self) -> Result<[u8; WLAN_DEVICE_REQUEST_LEN], Errno> {
        let mut out = [0u8; WLAN_DEVICE_REQUEST_LEN];
        put_u32(&mut out, 0, WLAN_DEVICE_MAGIC);
        put_u16(&mut out, 4, WLAN_VERSION_V1);
        match *self {
            Self::Bind {
                endpoint,
                iface,
                channel,
            } => {
                validate_if_name(&iface)?;
                radio_channel(endpoint)?;
                put_u16(&mut out, 6, DEVICE_OP_BIND);
                put_u64(&mut out, DEVICE_OFF_ENDPOINT, endpoint);
                out[DEVICE_OFF_IFACE..DEVICE_OFF_CHANNEL].copy_from_slice(&iface);
                put_u32(&mut out, DEVICE_OFF_CHANNEL, channel);
            }
            Self::Unbind { channel } => {
                put_u16(&mut out, 6, DEVICE_OP_UNBIND);
                put_u32(&mut out, DEVICE_OFF_CHANNEL, channel);
            }
        }
        Ok(out)
    }

    /// Decode a hand-off.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] or [`Errno::LengthOutOfRange`] for a frame
    /// of another length, [`Errno::BadMagic`] for a wrong magic,
    /// [`Errno::AbiVersionUnsupported`] for another version, and
    /// [`Errno::OutOfRange`] for an unknown operation, an interface name the
    /// grammar refuses, an endpoint outside the radio channels' block, or any
    /// field the operation does not use left non-zero.
    pub fn decode(bytes: &[u8]) -> Result<Self, Errno> {
        exact_len(bytes, WLAN_DEVICE_REQUEST_LEN)?;
        if read_u32(bytes, 0) != WLAN_DEVICE_MAGIC {
            return Err(Errno::BadMagic);
        }
        if read_u16(bytes, 4) != WLAN_VERSION_V1 {
            return Err(Errno::AbiVersionUnsupported);
        }
        if bytes[DEVICE_OFF_RESERVED..].iter().any(|&b| b != 0) {
            return Err(Errno::OutOfRange);
        }
        let channel = read_u32(bytes, DEVICE_OFF_CHANNEL);
        match read_u16(bytes, 6) {
            DEVICE_OP_BIND => {
                let mut iface = [0u8; IF_NAME_LEN];
                iface.copy_from_slice(&bytes[DEVICE_OFF_IFACE..DEVICE_OFF_CHANNEL]);
                validate_if_name(&iface)?;
                Ok(Self::Bind {
                    endpoint: radio_channel(read_u64(bytes, DEVICE_OFF_ENDPOINT))?,
                    iface,
                    channel,
                })
            }
            DEVICE_OP_UNBIND => {
                if bytes[DEVICE_OFF_ENDPOINT..DEVICE_OFF_CHANNEL]
                    .iter()
                    .any(|&b| b != 0)
                {
                    return Err(Errno::OutOfRange);
                }
                Ok(Self::Unbind { channel })
            }
            _ => Err(Errno::OutOfRange),
        }
    }
}

/// `endpoint`, if it is a radio's control channel.
fn radio_channel(endpoint: u64) -> Result<u64, Errno> {
    crate::driver::wlan_channel::WLAN_CHANNEL_ENDPOINTS
        .contains(endpoint)
        .then_some(endpoint)
        .ok_or(Errno::OutOfRange)
}

/// The framed messages the wireless service's endpoint takes, told apart by
/// their leading magic.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WlanFrame {
    /// A [`WlanRequest`].
    Request,
    /// A [`WlanDeviceRequest`].
    Device,
}

impl WlanFrame {
    /// The message `bytes` claim to be, so each is decoded once, as itself,
    /// and refused with its own reason.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for fewer bytes than a magic, and
    /// [`Errno::BadMagic`] for a magic the endpoint takes no message under.
    pub fn of(bytes: &[u8]) -> Result<Self, Errno> {
        match crate::le::read_magic(bytes)? {
            WLAN_REQUEST_MAGIC => Ok(Self::Request),
            WLAN_DEVICE_MAGIC => Ok(Self::Device),
            _ => Err(Errno::BadMagic),
        }
    }
}

/// Length of a join's reply: the status word, then the attempt number.
pub const JOIN_REPLY_LEN: usize = STATUS_REPLY_LEN + 4;

/// Encode a join's reply: the attempt number, or the refusal.
#[must_use]
pub fn encode_join_reply(result: Result<u32, Errno>) -> [u8; JOIN_REPLY_LEN] {
    let mut out = [0u8; JOIN_REPLY_LEN];
    match result {
        Ok(attempt) => put_u32(&mut out, STATUS_REPLY_LEN, attempt),
        Err(err) => put_refusal(&mut out, err),
    }
    out
}

/// Decode a join's reply into the attempt number whose outcome the status
/// will report.
///
/// # Errors
///
/// [`Errno::BufferTooSmall`] for a short frame, or the service's refusal.
pub fn decode_join_reply(bytes: &[u8]) -> Result<u32, Errno> {
    decode_status_reply(bytes)?;
    Ok(read_u32(take_payload(bytes, JOIN_REPLY_LEN)?, 0))
}

/// Length of [`WlanRequest::Access`]'s reply: the status word, then the
/// access and three reserved bytes.
pub const ACCESS_REPLY_LEN: usize = STATUS_REPLY_LEN + 4;

/// Encode [`WlanRequest::Access`]'s reply.
#[must_use]
pub fn encode_access_reply(access: WlanAccess) -> [u8; ACCESS_REPLY_LEN] {
    let mut out = [0u8; ACCESS_REPLY_LEN];
    out[STATUS_REPLY_LEN] = access as u8;
    out
}

/// Decode [`WlanRequest::Access`]'s reply.
///
/// # Errors
///
/// [`Errno::BufferTooSmall`] for a short frame, [`Errno::OutOfRange`] for an
/// unknown access or a dirty reserved byte, or the service's refusal.
pub fn decode_access_reply(bytes: &[u8]) -> Result<WlanAccess, Errno> {
    decode_status_reply(bytes)?;
    let payload = take_payload(bytes, ACCESS_REPLY_LEN)?;
    if payload[1..] != [0; 3] {
        return Err(Errno::OutOfRange);
    }
    WlanAccess::from_u8(payload[0])
}

/// A radio, as [`WlanRequest::Interfaces`] lists it: how it stands, the
/// bands it serves and its hardware address, so one listing reads every
/// radio whole.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WlanInterfaceRecord {
    /// How it stands, as [`WlanRequest::Status`] answers.
    pub status: WlanStatus,
    /// The bands it serves.
    pub bands: BandSet,
    /// Its hardware address.
    pub permanent: MacAddress,
}

impl WlanInterfaceRecord {
    /// Encoded size: the status record, the bands, a reserved byte and the
    /// address.
    pub const WIRE_LEN: usize = STATUS_RECORD_LEN + 8;

    /// Encode it.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..STATUS_RECORD_LEN].copy_from_slice(&self.status.to_le_bytes());
        out[STATUS_RECORD_LEN] = self.bands.bits();
        out[STATUS_RECORD_LEN + 2..].copy_from_slice(self.permanent.as_octets());
        out
    }

    /// Decode one.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] for an invalid field or a dirty reserved byte,
    /// [`Errno::BufferTooSmall`] for a short frame.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        let bytes = bytes.get(..Self::WIRE_LEN).ok_or(Errno::BufferTooSmall)?;
        if bytes[STATUS_RECORD_LEN + 1] != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            status: WlanStatus::from_bytes(bytes)?,
            bands: BandSet::from_bits(bytes[STATUS_RECORD_LEN])?,
            permanent: MacAddress::read(bytes, STATUS_RECORD_LEN + 2)
                .ok_or(Errno::BufferTooSmall)?,
        })
    }

    /// Its interface name, shared with the network stack.
    #[must_use]
    pub const fn iface(&self) -> IfName {
        self.status.iface
    }
}

/// A signal's quality, 0–100: −100 dBm and below is 0, −50 dBm and above
/// 100, linear between.
#[must_use]
pub const fn signal_quality(signal_dbm: i8) -> u8 {
    let clamped = if signal_dbm < -100 {
        -100
    } else if signal_dbm > -50 {
        -50
    } else {
        signal_dbm
    };
    (clamped + 100).unsigned_abs() * 2
}

/// The qualities at which a signal indicator gains a bar.
pub const SIGNAL_BAR_EDGES: [u8; 3] = [25, 50, 75];

/// The bars a signal indicator shows for `quality`: 0 to 3.
#[must_use]
pub const fn signal_bars(quality: u8) -> u8 {
    let mut bars = 0;
    let mut at = 0;
    while at < SIGNAL_BAR_EDGES.len() {
        if quality >= SIGNAL_BAR_EDGES[at] {
            bars += 1;
        }
        at += 1;
    }
    bars
}

/// The weakest signal whose quality reaches `quality`, 0–100.
#[must_use]
pub const fn signal_at_quality(quality: u8) -> i8 {
    let quality = if quality > 100 { 100 } else { quality };
    (-100i8).saturating_add_unsigned(quality.div_ceil(2))
}

/// The network a radio is joined to, or joining.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WlanLink {
    /// The network.
    pub network: NetworkKey,
    /// Its security as joined.
    pub security: SecurityClass,
    /// The access point.
    pub bssid: MacAddress,
    /// Its channel.
    pub channel: Channel,
    /// The width joined at.
    pub width: ChannelWidth,
    /// Signal strength, dBm.
    pub signal_dbm: i8,
    /// Signal quality, 0–100.
    pub quality: u8,
    /// The transmit rate, kbit/s; 0 where the radio does not report it.
    pub tx_rate_kbps: u32,
    /// Whether the radio joined from the network's private address.
    pub private: bool,
    /// The address the radio joined from.
    pub address: MacAddress,
    /// When it was joined, on the monotonic clock in nanoseconds.
    pub since_ns: u64,
}

/// The last join a caller asked for, and how it stands: what a caller follows
/// its own join by, whatever the radio joined on its own since.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AskedJoin {
    /// Its number, or 0 for none.
    pub attempt: u32,
    /// How it stands.
    pub outcome: JoinOutcome,
    /// Why it failed, when it did.
    pub failure: JoinFailure,
    /// The 802.11 status or reason code its refusal or loss carried; 0 for
    /// none.
    pub code: u16,
}

impl AskedJoin {
    /// No join asked for yet.
    pub const NONE: Self = Self {
        attempt: 0,
        outcome: JoinOutcome::None,
        failure: JoinFailure::None,
        code: 0,
    };
}

/// A radio's status.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WlanStatus {
    /// The radio.
    pub iface: IfName,
    /// Whether it is on.
    pub radio: bool,
    /// Where it stands.
    pub state: WlanState,
    /// The number of the latest join attempt, or 0 for none.
    pub attempt: u32,
    /// How that attempt stands.
    pub outcome: JoinOutcome,
    /// Why it failed, when it did.
    pub failure: JoinFailure,
    /// The 802.11 status or reason code a refusal or a loss carried; 0 for
    /// none.
    pub failure_code: u16,
    /// The network joined or being joined.
    pub link: Option<WlanLink>,
    /// Scans the radio has finished, whether or not they read any results,
    /// since its engine started: a client asking for one waits for this to
    /// move past what it saw before it asked.
    pub scans: u32,
    /// The last join a caller asked for.
    pub asked: AskedJoin,
}

/// Length of an encoded [`WlanStatus`]: what a status reply carries after its
/// status word, and a listing carries whole.
pub const STATUS_RECORD_LEN: usize = 108;

/// Length of [`WlanRequest::Status`]'s reply.
pub const WLAN_STATUS_REPLY_LEN: usize = STATUS_REPLY_LEN + STATUS_RECORD_LEN;

impl WlanStatus {
    /// Encode it as a record, as [`crate::SysinfoQueryId::NET_WIRELESS_STATE`]
    /// lists it.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; STATUS_RECORD_LEN] {
        let mut body = [0u8; STATUS_RECORD_LEN];
        body[..IF_NAME_LEN].copy_from_slice(&self.iface);
        body[16] = u8::from(self.radio);
        body[17] = self.state as u8;
        body[18] = self.outcome as u8;
        body[19] = self.failure as u8;
        put_u16(&mut body, 20, self.failure_code);
        put_u32(&mut body, 24, self.attempt);
        put_u32(&mut body, 96, self.scans);
        put_u32(&mut body, 100, self.asked.attempt);
        body[104] = self.asked.outcome as u8;
        body[105] = self.asked.failure as u8;
        put_u16(&mut body, 106, self.asked.code);
        if let Some(link) = &self.link {
            body[22] = 1;
            body[23] = link.network.family as u8;
            body[28..61].copy_from_slice(&link.network.ssid.to_bytes());
            body[61] = link.security as u8;
            body[62..68].copy_from_slice(link.bssid.as_octets());
            body[68..70].copy_from_slice(&link.channel.to_bytes());
            body[70] = link.width as u8;
            body[71] = link.signal_dbm.to_le_bytes()[0];
            body[72] = link.quality;
            body[73] = u8::from(link.private);
            put_u32(&mut body, 74, link.tx_rate_kbps);
            body[78..84].copy_from_slice(link.address.as_octets());
            put_u64(&mut body, 88, link.since_ns);
        }
        body
    }

    /// Decode a record.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short record, and
    /// [`Errno::OutOfRange`] for an invalid field or reserved bytes left
    /// dirty.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        let body = bytes
            .get(..STATUS_RECORD_LEN)
            .ok_or(Errno::BufferTooSmall)?;
        let mut iface = [0u8; IF_NAME_LEN];
        iface.copy_from_slice(&body[..IF_NAME_LEN]);
        validate_if_name(&iface)?;
        let has_link = crate::le::decode_bool(body[22])?;
        let link = if has_link {
            if body[84..88].iter().any(|&b| b != 0) {
                return Err(Errno::OutOfRange);
            }
            let quality = body[72];
            if quality > 100 {
                return Err(Errno::OutOfRange);
            }
            Some(WlanLink {
                network: NetworkKey {
                    ssid: Ssid::read(&body[28..61])?,
                    family: SecurityFamily::from_u8(body[23])?,
                },
                security: SecurityClass::from_u8(body[61])?,
                bssid: MacAddress::read(body, 62).ok_or(Errno::BufferTooSmall)?,
                channel: Channel::read(&body[68..70])?,
                width: ChannelWidth::from_u8(body[70])?,
                signal_dbm: i8::from_le_bytes([body[71]]),
                quality,
                private: crate::le::decode_bool(body[73])?,
                tx_rate_kbps: read_u32(body, 74),
                address: MacAddress::read(body, 78).ok_or(Errno::BufferTooSmall)?,
                since_ns: read_u64(body, 88),
            })
        } else {
            if body[23..24].iter().chain(&body[28..96]).any(|&b| b != 0) {
                return Err(Errno::OutOfRange);
            }
            None
        };
        let scans = read_u32(body, 96);
        Ok(Self {
            iface,
            radio: crate::le::decode_bool(body[16])?,
            state: WlanState::from_u8(body[17])?,
            outcome: JoinOutcome::from_u8(body[18])?,
            failure: JoinFailure::from_u8(body[19])?,
            failure_code: read_u16(body, 20),
            attempt: read_u32(body, 24),
            link,
            scans,
            asked: AskedJoin {
                attempt: read_u32(body, 100),
                outcome: JoinOutcome::from_u8(body[104])?,
                failure: JoinFailure::from_u8(body[105])?,
                code: read_u16(body, 106),
            },
        })
    }

    /// Encode the reply carrying it.
    #[must_use]
    pub fn encode_reply(&self) -> [u8; WLAN_STATUS_REPLY_LEN] {
        let mut out = [0u8; WLAN_STATUS_REPLY_LEN];
        out[STATUS_REPLY_LEN..].copy_from_slice(&self.to_le_bytes());
        out
    }

    /// Decode a status reply.
    ///
    /// # Errors
    ///
    /// The service's refusal, [`Errno::BufferTooSmall`] for a short frame,
    /// and whatever [`Self::from_bytes`] refuses.
    pub fn decode_reply(bytes: &[u8]) -> Result<Self, Errno> {
        decode_status_reply(bytes)?;
        Self::from_bytes(take_payload(bytes, WLAN_STATUS_REPLY_LEN)?)
    }

    /// Encode a refusal of a status request.
    #[must_use]
    pub fn encode_refusal(err: Errno) -> [u8; WLAN_STATUS_REPLY_LEN] {
        let mut out = [0u8; WLAN_STATUS_REPLY_LEN];
        put_refusal(&mut out, err);
        out
    }
}

/// A network a radio saw: its BSSes folded under one name and family.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WlanNetworkRecord {
    /// Its name.
    pub ssid: Ssid,
    /// Its security, as the best of its BSSes offers.
    pub security: SecurityClass,
    /// The strongest signal among its BSSes, dBm.
    pub signal_dbm: i8,
    /// That signal's quality, 0–100.
    pub quality: u8,
    /// The bands it was seen on.
    pub bands: BandSet,
    /// How many BSSes it was seen through.
    pub bss_count: u8,
    /// Whether it is remembered.
    pub known: bool,
    /// Whether the radio is joined to it.
    pub connected: bool,
}

const NETWORK_KNOWN: u8 = 1 << 0;
const NETWORK_CONNECTED: u8 = 1 << 1;

impl WlanNetworkRecord {
    /// Encoded size.
    pub const WIRE_LEN: usize = 40;

    /// Encode it.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..Ssid::WIRE_LEN].copy_from_slice(&self.ssid.to_bytes());
        out[33] = self.security as u8;
        out[34] = self.signal_dbm.to_le_bytes()[0];
        out[35] = self.quality;
        out[36] = self.bands.bits();
        out[37] = self.bss_count;
        out[38] =
            (u8::from(self.known) * NETWORK_KNOWN) | (u8::from(self.connected) * NETWORK_CONNECTED);
        out
    }

    /// Decode one.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short frame, [`Errno::OutOfRange`] for
    /// an invalid field or a dirty reserved byte.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        let bytes = bytes.get(..Self::WIRE_LEN).ok_or(Errno::BufferTooSmall)?;
        let flags = bytes[38];
        if bytes[39] != 0 || flags & !(NETWORK_KNOWN | NETWORK_CONNECTED) != 0 || bytes[35] > 100 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            ssid: Ssid::read(&bytes[..Ssid::WIRE_LEN])?,
            security: SecurityClass::from_u8(bytes[33])?,
            signal_dbm: i8::from_le_bytes([bytes[34]]),
            quality: bytes[35],
            bands: BandSet::from_bits(bytes[36])?,
            bss_count: bytes[37],
            known: flags & NETWORK_KNOWN != 0,
            connected: flags & NETWORK_CONNECTED != 0,
        })
    }
}

/// A remembered network.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WlanKnownRecord {
    /// Its identity.
    pub network: NetworkKey,
    /// Joined again on its own when in range.
    pub autojoin: bool,
    /// It does not beacon its name.
    pub hidden: bool,
    /// Joined from its private address.
    pub private: bool,
}

const KNOWN_AUTOJOIN: u8 = 1 << 0;
const KNOWN_HIDDEN: u8 = 1 << 1;
const KNOWN_PRIVATE: u8 = 1 << 2;

impl WlanKnownRecord {
    /// Encoded size.
    pub const WIRE_LEN: usize = 36;

    /// Encode it.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[..Ssid::WIRE_LEN].copy_from_slice(&self.network.ssid.to_bytes());
        out[33] = self.network.family as u8;
        out[34] = (u8::from(self.autojoin) * KNOWN_AUTOJOIN)
            | (u8::from(self.hidden) * KNOWN_HIDDEN)
            | (u8::from(self.private) * KNOWN_PRIVATE);
        out
    }

    /// Decode one.
    ///
    /// # Errors
    ///
    /// [`Errno::BufferTooSmall`] for a short frame, [`Errno::OutOfRange`] for
    /// an invalid field or a dirty reserved byte.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Errno> {
        let bytes = bytes.get(..Self::WIRE_LEN).ok_or(Errno::BufferTooSmall)?;
        let flags = bytes[34];
        if bytes[35] != 0 || flags & !(KNOWN_AUTOJOIN | KNOWN_HIDDEN | KNOWN_PRIVATE) != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self {
            network: NetworkKey {
                ssid: Ssid::read(&bytes[..Ssid::WIRE_LEN])?,
                family: SecurityFamily::from_u8(bytes[33])?,
            },
            autojoin: flags & KNOWN_AUTOJOIN != 0,
            hidden: flags & KNOWN_HIDDEN != 0,
            private: flags & KNOWN_PRIVATE != 0,
        })
    }
}

/// How a listing's one reply is shaped: the most records it holds and each
/// record's width.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Listing {
    /// The most records the reply holds.
    pub most: u16,
    /// Each record's width, in bytes.
    pub width: usize,
}

impl Listing {
    /// The radios the wireless service follows.
    pub const INTERFACES: Self = Self::of(WLAN_RADIOS_MAX as u64, WlanInterfaceRecord::WIRE_LEN);
    /// The networks around a radio: each is heard from at least one access
    /// point of the radio's bounded table.
    pub const NETWORKS: Self = Self::of(
        crate::driver::wlan_channel::BSS_TABLE_MAX as u64,
        WlanNetworkRecord::WIRE_LEN,
    );
    /// The remembered networks.
    pub const KNOWN: Self = Self::of(KNOWN_NETWORKS_MAX as u64, WlanKnownRecord::WIRE_LEN);

    // Each count is a fixed containment bound well within a reply header's
    // `u16`; one past it stops the build at the assertion, never wraps.
    #[allow(clippy::cast_possible_truncation)]
    const fn of(most: u64, width: usize) -> Self {
        assert!(most <= u16::MAX as u64);
        Self {
            most: most as u16,
            width,
        }
    }

    /// The length of the longest reply it is.
    #[must_use]
    pub const fn reply_len(self) -> usize {
        STATUS_REPLY_LEN + crate::reply::PAGE_HEADER_LEN + self.most as usize * self.width
    }
}

/// The largest `wlan-v1` reply: the longest listing.
pub const WLAN_MAX_REPLY: usize = {
    let mut longest = Listing::INTERFACES.reply_len();
    if Listing::NETWORKS.reply_len() > longest {
        longest = Listing::NETWORKS.reply_len();
    }
    if Listing::KNOWN.reply_len() > longest {
        longest = Listing::KNOWN.reply_len();
    }
    longest
};

#[cfg(test)]
#[path = "wlan_tests.rs"]
mod tests;
