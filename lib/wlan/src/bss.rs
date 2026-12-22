//! A BSS as the engine reasons about it, read from a radio's scan record, and
//! scan results folded into the networks a person chooses between.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::BssRecord;
use tairix_abi::wlan::{
    signal_quality, BandSet, Channel, ChannelWidth, NetworkKey, SecurityClass, Ssid,
    WlanNetworkRecord,
};

use crate::ie::{self, bss_elements, IeError};
use crate::rsn::{classify, Rsne};
use crate::MacAddress;

/// The capability field's Privacy bit: set by a WEP or RSN BSS.
const CAPABILITY_PRIVACY: u16 = 1 << 4;

/// A BSS a radio heard.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bss {
    /// Its address.
    pub bssid: MacAddress,
    /// Its network's name; empty for a hidden network.
    pub ssid: Ssid,
    /// Its channel.
    pub channel: Channel,
    /// The width it operates at.
    pub width: ChannelWidth,
    /// The signal it was last heard at, dBm.
    pub signal_dbm: i8,
    /// Milliseconds since it was last heard, as of the scan.
    pub age_ms: u32,
    /// How it is secured.
    pub security: SecurityClass,
    /// Its RSNE, parsed.
    pub rsn: Option<Rsne>,
    /// Its whole RSN element, compared byte for byte against the one the
    /// 4-way handshake's third message carries.
    pub rsne: Option<Vec<u8>>,
    /// Its whole RSN Extension element, compared the same way.
    pub rsnxe: Option<Vec<u8>>,
    /// It admits only SAE hash-to-element.
    pub h2e_only: bool,
    /// Its channel utilisation, out of 255, when it says.
    pub utilization: Option<u8>,
}

impl Bss {
    /// Read a BSS from a radio's record of it.
    ///
    /// # Errors
    ///
    /// [`IeError`] for an element list the walk refuses or a malformed RSNE:
    /// a BSS whose security cannot be read is never offered.
    pub fn from_record(record: &BssRecord<'_>) -> Result<Self, IeError> {
        let elements = bss_elements(record.ies)?;
        let ssid = Ssid::new(elements.ssid.unwrap_or_default())
            .map_err(|_| IeError::Malformed(ie::id::SSID))?;
        let rsn = elements
            .rsne
            .map(|raw| Rsne::parse(&raw[2..]))
            .transpose()?;
        let security = classify(
            rsn.as_ref(),
            elements.wpa1,
            record.capability & CAPABILITY_PRIVACY != 0,
        );
        Ok(Self {
            bssid: record.bssid,
            ssid,
            channel: record.channel,
            width: elements.width,
            signal_dbm: record.signal_dbm,
            age_ms: record.age_ms,
            security,
            rsn,
            rsne: elements.rsne.map(<[u8]>::to_vec),
            rsnxe: elements.rsnxe.map(<[u8]>::to_vec),
            h2e_only: elements.h2e_only,
            utilization: elements.utilization,
        })
    }

    /// The network a person would remember it as, for a security this system
    /// joins.
    #[must_use]
    pub fn network(&self) -> Option<NetworkKey> {
        self.security.family().map(|family| NetworkKey {
            ssid: self.ssid,
            family,
        })
    }
}

/// The order a network's security is shown in when its BSSes differ: the
/// strongest wins.
const fn strength(security: SecurityClass) -> u8 {
    match security {
        SecurityClass::Wpa3Personal => 4,
        SecurityClass::Wpa3Transition => 3,
        SecurityClass::Wpa2Personal => 2,
        SecurityClass::Open => 1,
        SecurityClass::Enterprise | SecurityClass::Unsupported => 0,
    }
}

/// Fold `bsses` into networks: one per name and security family (one per
/// name and class for a security this system does not join), hidden BSSes
/// left out, in the order of their names, so a listing read again as signals
/// move lists them as it did; a surface orders them for showing.
#[must_use]
pub fn fold_networks<'a>(
    bsses: impl IntoIterator<Item = &'a Bss>,
    is_known: impl Fn(&NetworkKey) -> bool,
    connected: Option<&NetworkKey>,
) -> Vec<WlanNetworkRecord> {
    let mut folded: BTreeMap<(Ssid, u8), WlanNetworkRecord> = BTreeMap::new();
    for bss in bsses {
        if bss.ssid.is_empty() {
            continue;
        }
        let group = bss
            .security
            .family()
            .map_or(0x80 | bss.security as u8, |family| family as u8);
        let record = folded.entry((bss.ssid, group)).or_insert_with(|| {
            let key = bss.network();
            WlanNetworkRecord {
                ssid: bss.ssid,
                security: bss.security,
                signal_dbm: bss.signal_dbm,
                quality: signal_quality(bss.signal_dbm),
                bands: BandSet::EMPTY,
                bss_count: 0,
                known: key.as_ref().is_some_and(&is_known),
                connected: key
                    .as_ref()
                    .zip(connected)
                    .is_some_and(|(key, joined)| key == joined),
            }
        });
        if strength(bss.security) > strength(record.security) {
            record.security = bss.security;
        }
        if bss.signal_dbm > record.signal_dbm {
            record.signal_dbm = bss.signal_dbm;
            record.quality = signal_quality(bss.signal_dbm);
        }
        record.bands = record.bands.with(bss.channel.band());
        record.bss_count = record.bss_count.saturating_add(1);
    }
    folded.into_values().collect()
}

#[cfg(test)]
#[path = "bss_tests.rs"]
mod tests;
