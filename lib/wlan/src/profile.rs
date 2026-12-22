//! The networks a station may join and what it joins them with: a profile
//! per remembered network, the set of them, and the address each network is
//! joined from.
//!
//! A passphrase's keys are derived when first needed and kept, wiped with the
//! profile: the PSK costs PBKDF2's 4096 rounds and SAE's `PT` two
//! hash-to-curve maps, which a store of many networks should not pay at load.

use alloc::collections::BTreeMap;
use core::cell::OnceCell;

use tairix_abi::wlan::{
    is_psk_passphrase, is_raw_psk, NetworkKey, SecurityFamily, KNOWN_NETWORKS_MAX, PASSPHRASE_MAX,
    RAW_PSK_DIGITS,
};
use tairix_crypto::ieee80211::{psk_from_passphrase, PMK_LEN};
use tairix_crypto::sae::Pt;
use tairix_crypto::{hmac_sha256_parts, HmacSha256Tag, HMAC_SHA256_KEY_LEN};
use tairix_util::secret::{Wiped, WipedBuf};

use crate::keys::Pmk;
use crate::MacAddress;

const _: () = assert!(RAW_PSK_DIGITS == 2 * PMK_LEN);

/// The label a private address is derived under.
const PRIVATE_ADDRESS_LABEL: &[u8] = b"TAIRiX Wi-Fi private address";

/// A tag binding `network`, under `key` and `label`, to `context`.
pub(crate) fn network_tag(
    key: &[u8; HMAC_SHA256_KEY_LEN],
    label: &[u8],
    context: &[u8],
    network: &NetworkKey,
) -> HmacSha256Tag {
    hmac_sha256_parts(
        key,
        &[
            label,
            context,
            &[network.family as u8],
            &network.ssid.to_bytes(),
        ],
    )
}

/// Why a profile or the set refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ProfileError {
    /// A passphrase for an open network, none for a secured one, or one past
    /// the longest a join carries.
    Passphrase,
    /// The set already holds [`KNOWN_NETWORKS_MAX`] networks.
    Full,
}

enum Secret {
    None,
    Passphrase {
        text: WipedBuf,
        pmk: OnceCell<Option<Pmk>>,
        pt: OnceCell<Option<Pt>>,
    },
}

/// A profile's credential, as a store keeps it.
#[derive(Copy, Clone, Eq, PartialEq)]
pub enum Credential<'a> {
    /// An open network's: none.
    None,
    /// A passphrase.
    Passphrase(&'a [u8]),
}

impl core::fmt::Debug for Credential<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::None => "None",
            Self::Passphrase(_) => "Passphrase",
        })
    }
}

/// A network the station may join, with its credential.
#[allow(clippy::struct_excessive_bools)] // Independent settings, not a state.
pub struct Profile {
    network: NetworkKey,
    secret: Secret,
    /// Join it on its own when in range.
    pub autojoin: bool,
    /// It does not beacon its name, so scans probe for it by name.
    pub hidden: bool,
    /// Join it from its private address.
    pub private: bool,
    /// Its access points ended WPA3 transition: never join it with a PSK.
    pub wpa3_only: bool,
}

impl core::fmt::Debug for Profile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Profile")
            .field("network", &self.network)
            .field("autojoin", &self.autojoin)
            .field("hidden", &self.hidden)
            .field("private", &self.private)
            .field("wpa3_only", &self.wpa3_only)
            .finish_non_exhaustive()
    }
}

fn raw_psk(passphrase: &[u8]) -> Option<Pmk> {
    if !is_raw_psk(passphrase) {
        return None;
    }
    let mut pmk = Pmk::new();
    for (slot, [high, low]) in pmk.iter_mut().zip(passphrase.as_chunks::<2>().0) {
        let digits = char::from(*high).to_digit(16)? * 16 + char::from(*low).to_digit(16)?;
        *slot = u8::try_from(digits).ok()?;
    }
    Some(pmk)
}

impl Profile {
    /// A profile for `network` with `passphrase` — empty for an open network
    /// — joined on its own and from its private address, until told
    /// otherwise.
    ///
    /// A secured network's passphrase is 1 to [`PASSPHRASE_MAX`] octets, and
    /// SAE's password whatever it spells; to WPA2 one of 8 to 63 printable
    /// characters is a passphrase, and 64 hexadecimal digits the PSK itself.
    ///
    /// # Errors
    ///
    /// [`ProfileError::Passphrase`] for a passphrase the network's family
    /// does not take.
    pub fn new(network: NetworkKey, passphrase: &[u8]) -> Result<Self, ProfileError> {
        let secret = match network.family {
            SecurityFamily::Open if passphrase.is_empty() => Secret::None,
            SecurityFamily::Personal if (1..=PASSPHRASE_MAX).contains(&passphrase.len()) => {
                Secret::Passphrase {
                    text: WipedBuf::new(passphrase.to_vec()),
                    pmk: OnceCell::new(),
                    pt: OnceCell::new(),
                }
            }
            _ => return Err(ProfileError::Passphrase),
        };
        Ok(Self {
            network,
            secret,
            autojoin: true,
            hidden: false,
            private: true,
            wpa3_only: false,
        })
    }

    /// This profile with `passphrase` in place of its own and every setting
    /// kept: a network that ended transition stays ended.
    ///
    /// # Errors
    ///
    /// As [`Self::new`].
    pub fn with_passphrase(&self, passphrase: &[u8]) -> Result<Self, ProfileError> {
        Ok(Self {
            autojoin: self.autojoin,
            hidden: self.hidden,
            private: self.private,
            wpa3_only: self.wpa3_only,
            ..Self::new(self.network, passphrase)?
        })
    }

    /// The network.
    #[must_use]
    pub const fn network(&self) -> &NetworkKey {
        &self.network
    }

    /// Its credential, for a store to keep.
    #[must_use]
    pub fn credential(&self) -> Credential<'_> {
        match &self.secret {
            Secret::None => Credential::None,
            Secret::Passphrase { text, .. } => Credential::Passphrase(text),
        }
    }

    /// Whether a PSK join is open to it: it has a PSK and has not ended
    /// transition mode.
    #[must_use]
    pub fn can_psk(&self) -> bool {
        !self.wpa3_only
            && match &self.secret {
                Secret::None => false,
                Secret::Passphrase { text, .. } => is_psk_passphrase(text) || is_raw_psk(text),
            }
    }

    /// Whether its passphrase spells a raw PSK: what a network that takes a
    /// PSK is keyed by, before SAE takes it as a password.
    #[must_use]
    pub fn spells_raw_psk(&self) -> bool {
        matches!(&self.secret, Secret::Passphrase { text, .. } if is_raw_psk(text))
    }

    /// Whether an SAE join is open to it: it has a passphrase.
    #[must_use]
    pub const fn can_sae(&self) -> bool {
        matches!(self.secret, Secret::Passphrase { .. })
    }

    /// The PSK, derived on first use.
    #[must_use]
    pub fn pmk(&self) -> Option<&[u8; PMK_LEN]> {
        match &self.secret {
            Secret::None => None,
            Secret::Passphrase { text, pmk, .. } => pmk
                .get_or_init(|| {
                    raw_psk(text).or_else(|| {
                        is_psk_passphrase(text).then(|| {
                            let mut derived = Pmk::new();
                            psk_from_passphrase(text, self.network.ssid.as_bytes(), &mut derived);
                            derived
                        })
                    })
                })
                .as_deref(),
        }
    }

    /// The SAE password.
    #[must_use]
    pub fn sae_password(&self) -> Option<&[u8]> {
        match &self.secret {
            Secret::Passphrase { text, .. } => Some(text),
            Secret::None => None,
        }
    }

    /// SAE's hash-to-element `PT` for the network, derived on first use.
    #[must_use]
    pub fn pt(&self) -> Option<&Pt> {
        match &self.secret {
            Secret::Passphrase { text, pt, .. } => pt
                .get_or_init(|| Pt::derive(self.network.ssid.as_bytes(), text, None).ok())
                .as_ref(),
            Secret::None => None,
        }
    }
}

/// The networks a station may join, and the secret their private addresses
/// are derived from.
pub struct Known {
    profiles: BTreeMap<NetworkKey, Profile>,
    address_key: Wiped<HMAC_SHA256_KEY_LEN>,
}

impl core::fmt::Debug for Known {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Known")
            .field("profiles", &self.profiles.len())
            .finish_non_exhaustive()
    }
}

impl Known {
    /// An empty set whose private addresses are keyed by `address_key`, the
    /// installation's secret.
    #[must_use]
    pub fn new(address_key: &[u8; HMAC_SHA256_KEY_LEN]) -> Self {
        let mut key = Wiped::new();
        key.copy_from_slice(address_key);
        Self {
            profiles: BTreeMap::new(),
            address_key: key,
        }
    }

    /// The installation's secret its private addresses are keyed by, for the
    /// store that keeps it.
    #[must_use]
    pub fn address_key(&self) -> &[u8; HMAC_SHA256_KEY_LEN] {
        &self.address_key
    }

    /// The profile for `network`.
    #[must_use]
    pub fn get(&self, network: &NetworkKey) -> Option<&Profile> {
        self.profiles.get(network)
    }

    /// The profile for `network`, to change its settings.
    pub fn get_mut(&mut self, network: &NetworkKey) -> Option<&mut Profile> {
        self.profiles.get_mut(network)
    }

    /// Add `profile`, answering the one it replaces.
    ///
    /// # Errors
    ///
    /// [`ProfileError::Full`] for a new network past [`KNOWN_NETWORKS_MAX`].
    pub fn insert(&mut self, profile: Profile) -> Result<Option<Profile>, ProfileError> {
        if self.profiles.len() >= KNOWN_NETWORKS_MAX
            && !self.profiles.contains_key(&profile.network)
        {
            return Err(ProfileError::Full);
        }
        Ok(self.profiles.insert(profile.network, profile))
    }

    /// Remove the profile for `network`.
    pub fn remove(&mut self, network: &NetworkKey) -> Option<Profile> {
        self.profiles.remove(network)
    }

    /// The profiles, in network order.
    pub fn iter(&self) -> impl Iterator<Item = &Profile> {
        self.profiles.values()
    }

    /// How many it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// The address the radio with hardware address `permanent` joins
    /// `network` from: stable for the pair, unlinkable to any other network
    /// or radio, locally administered and unicast.
    #[must_use]
    pub fn private_address(&self, permanent: &MacAddress, network: &NetworkKey) -> MacAddress {
        let tag = network_tag(
            &self.address_key,
            PRIVATE_ADDRESS_LABEL,
            permanent.as_octets(),
            network,
        );
        let mut octets = [0u8; 6];
        octets.copy_from_slice(&tag[..6]);
        MacAddress::local_unicast(octets)
    }
}

#[cfg(test)]
#[path = "profile_tests.rs"]
mod tests;
