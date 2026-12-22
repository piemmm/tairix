//! What the wireless service remembers: the networks the machine joins, each
//! with its credential and settings, the secret their private addresses are
//! derived from, and each radio's power.
//!
//! One binary document, [`STORE_NAME`] in the service's owner-only directory,
//! replaced whole. Its decoder is total and strict — every length bounded,
//! every flag defined, no field unread — so a damaged document is refused
//! whole rather than half believed. Passphrases are as safe at rest as the
//! volume and no safer: the document is plain, and every buffer that holds it
//! is wiped.

use alloc::vec::Vec;

use tairix_abi::wlan::{
    NetworkKey, SecurityFamily, Ssid, KNOWN_NETWORKS_MAX, PASSPHRASE_MAX, SSID_MAX,
};
use tairix_abi::Errno;
use tairix_crypto::HMAC_SHA256_KEY_LEN;
use tairix_util::secret::{Wiped, WipedBuf};
use tairix_wlan::profile::{Credential, Known, Profile};
use tairix_wlan::{MacAddress, Rng};

/// The document's name in [`tairix_abi::wlan::WIRELESS_STATE_DIR`].
pub const STORE_NAME: &str = "known";

/// Radios whose power the store remembers at most: a containment bound on
/// the document, the radio set longest ago given up first.
pub const RADIOS_REMEMBERED: usize = 64;

/// Each radio's power, by its own address, in the order the powers were last
/// set.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Powers(Vec<(MacAddress, bool)>);

impl Powers {
    /// The power `radio` was last set to.
    #[must_use]
    pub fn get(&self, radio: MacAddress) -> Option<bool> {
        self.0
            .iter()
            .find(|(held, _)| *held == radio)
            .map(|&(_, on)| on)
    }

    /// Remember `radio` set to `on`, the most recent setting; past
    /// [`RADIOS_REMEMBERED`] the radio set longest ago gives way. Answers
    /// whether anything remembered changed.
    pub fn set(&mut self, radio: MacAddress, on: bool) -> bool {
        if self.0.last() == Some(&(radio, on)) {
            return false;
        }
        self.0.retain(|(held, _)| *held != radio);
        if self.0.len() == RADIOS_REMEMBERED {
            self.0.remove(0);
        }
        self.0.push((radio, on));
        true
    }

    /// How many radios it remembers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether it remembers none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The radios and their powers, the one set longest ago first.
    pub fn iter(&self) -> impl Iterator<Item = (MacAddress, bool)> + '_ {
        self.0.iter().copied()
    }
}

const MAGIC: [u8; 4] = *b"WLKS";
const VERSION: u16 = 1;
const HEADER_LEN: usize = 4 + 2 + 2 + HMAC_SHA256_KEY_LEN + 2 + 2;
const RADIO_LEN: usize = 6 + 2;
const NETWORK_FIXED_LEN: usize = 1 + 1 + 1 + 1 + 2;
const NETWORK_MAX: usize = NETWORK_FIXED_LEN + SSID_MAX + PASSPHRASE_MAX;

/// The longest document.
pub const STORE_MAX: usize =
    HEADER_LEN + RADIOS_REMEMBERED * RADIO_LEN + KNOWN_NETWORKS_MAX * NETWORK_MAX;

const AUTOJOIN: u8 = 1 << 0;
const HIDDEN: u8 = 1 << 1;
const PRIVATE: u8 = 1 << 2;
const WPA3_ONLY: u8 = 1 << 3;
const FLAGS: u8 = AUTOJOIN | HIDDEN | PRIVATE | WPA3_ONLY;

const NO_CREDENTIAL: u8 = 0;
const PASSPHRASE: u8 = 1;

/// What the store holds.
pub struct Stored {
    /// The networks remembered, and the installation's private-address
    /// secret they are joined under.
    pub known: Known,
    /// Each radio's power, by its own address.
    pub radios: Powers,
}

impl Stored {
    /// What a machine that has never joined a network starts with: a secret
    /// drawn from `rng`, nothing remembered, every radio on.
    pub fn fresh(rng: &mut dyn Rng) -> Self {
        let mut address_key = Wiped::<HMAC_SHA256_KEY_LEN>::new();
        rng.fill(&mut *address_key);
        Self {
            known: Known::new(&address_key),
            radios: Powers::default(),
        }
    }
}

/// Encode what the store holds.
///
/// # Errors
///
/// [`Errno::OutOfMemory`] when the buffer cannot be allocated, and
/// [`Errno::LengthOutOfRange`] for a count its field cannot hold.
pub fn encode(known: &Known, radios: &Powers) -> Result<WipedBuf, Errno> {
    let radio_count = u16::try_from(radios.len()).map_err(|_| Errno::LengthOutOfRange)?;
    let network_count = u16::try_from(known.len()).map_err(|_| Errno::LengthOutOfRange)?;
    let len = HEADER_LEN
        + radios.len() * RADIO_LEN
        + known
            .iter()
            .map(|profile| {
                NETWORK_FIXED_LEN
                    + profile.network().ssid.as_bytes().len()
                    + secret(profile).1.len()
            })
            .sum::<usize>();
    let mut out = Writer(WipedBuf::with_capacity(len).map_err(|_| Errno::OutOfMemory)?);
    out.put(&MAGIC)?;
    out.put(&VERSION.to_le_bytes())?;
    out.put(&[0, 0])?;
    out.put(known.address_key())?;
    out.put(&radio_count.to_le_bytes())?;
    out.put(&network_count.to_le_bytes())?;
    for (radio, on) in radios.iter() {
        out.put(radio.as_octets())?;
        out.put(&[u8::from(on), 0])?;
    }
    for profile in known.iter() {
        let network = profile.network();
        let ssid = network.ssid.as_bytes();
        let (kind, bytes) = secret(profile);
        // An SSID is at most 32 octets and a credential at most 256.
        let ssid_len = u8::try_from(ssid.len()).map_err(|_| Errno::LengthOutOfRange)?;
        let secret_len = u16::try_from(bytes.len()).map_err(|_| Errno::LengthOutOfRange)?;
        out.put(&[ssid_len])?;
        out.put(ssid)?;
        out.put(&[network.family as u8, flags(profile), kind])?;
        out.put(&secret_len.to_le_bytes())?;
        out.put(bytes)?;
    }
    Ok(out.0)
}

/// Decode a document.
///
/// # Errors
///
/// [`Errno::BadMagic`] for another kind of file or version, and
/// [`Errno::OutOfRange`] for any field out of its bounds, a network twice, or
/// a byte past the end.
pub fn decode(bytes: &[u8]) -> Result<Stored, Errno> {
    let mut at = Reader { bytes, at: 0 };
    if at.take(4)? != MAGIC || at.u16()? != VERSION || at.u16()? != 0 {
        return Err(Errno::BadMagic);
    }
    let mut address_key = Wiped::new();
    address_key.copy_from_slice(at.take(HMAC_SHA256_KEY_LEN)?);
    let radio_count = usize::from(at.u16()?);
    let network_count = usize::from(at.u16()?);
    if radio_count > RADIOS_REMEMBERED || network_count > KNOWN_NETWORKS_MAX {
        return Err(Errno::OutOfRange);
    }
    // Radios are kept in the order last set and networks in ascending
    // order, each once, so a document has exactly one spelling.
    let mut radios = Powers::default();
    for _ in 0..radio_count {
        let mut octets = [0u8; 6];
        octets.copy_from_slice(at.take(6)?);
        let radio = MacAddress::new(octets);
        let on = match at.take(2)? {
            [0, 0] => false,
            [1, 0] => true,
            _ => return Err(Errno::OutOfRange),
        };
        if radios.get(radio).is_some() {
            return Err(Errno::OutOfRange);
        }
        radios.0.push((radio, on));
    }
    let mut known = Known::new(&address_key);
    let mut last: Option<NetworkKey> = None;
    for _ in 0..network_count {
        let profile = network(&mut at)?;
        let key = *profile.network();
        if last.is_some_and(|last| last >= key) {
            return Err(Errno::OutOfRange);
        }
        last = Some(key);
        known.insert(profile).map_err(|_| Errno::OutOfRange)?;
    }
    if at.at != bytes.len() {
        return Err(Errno::OutOfRange);
    }
    Ok(Stored { known, radios })
}

fn network(at: &mut Reader<'_>) -> Result<Profile, Errno> {
    let ssid_len = usize::from(at.take(1)?[0]);
    let ssid = Ssid::new(at.take(ssid_len)?).map_err(|_| Errno::OutOfRange)?;
    let [family, flags, kind] =
        *<&[u8; 3]>::try_from(at.take(3)?).map_err(|_| Errno::OutOfRange)?;
    let family = SecurityFamily::from_u8(family)?;
    if flags & !FLAGS != 0 {
        return Err(Errno::OutOfRange);
    }
    let secret_len = usize::from(at.u16()?);
    let secret = at.take(secret_len)?;
    let network = NetworkKey { ssid, family };
    let mut profile = match kind {
        NO_CREDENTIAL | PASSPHRASE if (kind == PASSPHRASE) != secret.is_empty() => {
            Profile::new(network, secret)
        }
        _ => return Err(Errno::OutOfRange),
    }
    .map_err(|_| Errno::OutOfRange)?;
    profile.autojoin = flags & AUTOJOIN != 0;
    profile.hidden = flags & HIDDEN != 0;
    profile.private = flags & PRIVATE != 0;
    profile.wpa3_only = flags & WPA3_ONLY != 0;
    Ok(profile)
}

fn secret(profile: &Profile) -> (u8, &[u8]) {
    match profile.credential() {
        Credential::None => (NO_CREDENTIAL, &[]),
        Credential::Passphrase(text) => (PASSPHRASE, text),
    }
}

fn flags(profile: &Profile) -> u8 {
    [
        (profile.autojoin, AUTOJOIN),
        (profile.hidden, HIDDEN),
        (profile.private, PRIVATE),
        (profile.wpa3_only, WPA3_ONLY),
    ]
    .into_iter()
    .filter(|(set, _)| *set)
    .fold(0, |bits, (_, bit)| bits | bit)
}

struct Writer(WipedBuf);

impl Writer {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        self.0
            .extend_zeroed(bytes.len())
            .ok_or(Errno::LengthOutOfRange)?
            .copy_from_slice(bytes);
        Ok(())
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], Errno> {
        let end = self.at.checked_add(len).ok_or(Errno::OutOfRange)?;
        let taken = self.bytes.get(self.at..end).ok_or(Errno::OutOfRange)?;
        self.at = end;
        Ok(taken)
    }

    fn u16(&mut self) -> Result<u16, Errno> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
