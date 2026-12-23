//! The elements a test AP beacons for each kind of security.

use alloc::vec::Vec;

use tairix_wlan::ie::{self, id};

/// How a test AP is secured.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ApSecurity {
    /// Open.
    Open,
    /// WPA2-Personal: PSK, CCMP, no management-frame protection.
    Wpa2,
    /// WPA2-Personal: PSK, CCMP, management-frame protection capable.
    Wpa2Capable,
    /// WPA2-Personal over PSK-SHA256 with management-frame protection
    /// required.
    Wpa2Protected,
    /// WPA3-Personal: SAE, protection required; `h2e` advertises
    /// hash-to-element.
    Wpa3 {
        /// Hash-to-element advertised.
        h2e: bool,
    },
    /// WPA2/WPA3 transition: PSK and SAE, protection capable.
    Transition {
        /// Hash-to-element advertised.
        h2e: bool,
    },
}

const MFPC: u16 = 1 << 7;
const MFPR: u16 = 1 << 6;
/// The DSSS Parameter Set's element ID (802.11-2020 Table 9-92), which no
/// station engine reads.
const DS_PARAMS: u8 = 3;

/// The rates every simulated end supports: 1 to 11 Mb/s and four of OFDM's.
pub const RATES: [u8; 8] = [0x82, 0x84, 0x8b, 0x96, 0x0c, 0x12, 0x18, 0x24];

/// The AP's whole RSN element, or none for an open AP.
#[must_use]
pub fn rsne(security: ApSecurity) -> Option<Vec<u8>> {
    let (akms, capabilities): (&[u8], u16) = match security {
        ApSecurity::Open => return None,
        ApSecurity::Wpa2 => (&[2], 0),
        ApSecurity::Wpa2Capable => (&[2], MFPC),
        ApSecurity::Wpa2Protected => (&[6], MFPC | MFPR),
        ApSecurity::Wpa3 { .. } => (&[8], MFPC | MFPR),
        ApSecurity::Transition { .. } => (&[2, 8], MFPC),
    };
    let mut body = Vec::new();
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&[0x00, 0x0f, 0xac, 4]);
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&[0x00, 0x0f, 0xac, 4]);
    body.extend_from_slice(&u16::try_from(akms.len()).unwrap_or(u16::MAX).to_le_bytes());
    for akm in akms {
        body.extend_from_slice(&[0x00, 0x0f, 0xac, *akm]);
    }
    body.extend_from_slice(&capabilities.to_le_bytes());
    let mut out = Vec::new();
    ie::push(&mut out, id::RSN, &body).ok()?;
    Some(out)
}

/// The AP's whole RSN Extension element, when it advertises hash-to-element.
#[must_use]
pub fn rsnxe(security: ApSecurity) -> Option<Vec<u8>> {
    match security {
        ApSecurity::Wpa3 { h2e: true } | ApSecurity::Transition { h2e: true } => {
            Some(Vec::from([id::RSNX, 1, 0x20]))
        }
        _ => None,
    }
}

/// The capability field the AP's beacons carry: ESS, and Privacy when
/// secured.
#[must_use]
pub const fn capability(security: ApSecurity) -> u16 {
    match security {
        ApSecurity::Open => 0x0401,
        _ => 0x0411,
    }
}

/// The element list the AP beacons with: SSID, rates, the DSSS parameter,
/// and its RSNE and RSNXE.
#[must_use]
pub fn elements(ssid: &[u8], channel: u8, security: ApSecurity) -> Vec<u8> {
    let mut out = Vec::new();
    // A test SSID is within 32 octets and the rest are fixed short bodies.
    let _ = ie::push(&mut out, id::SSID, ssid);
    let _ = ie::push(&mut out, id::SUPPORTED_RATES, &RATES);
    let _ = ie::push(&mut out, DS_PARAMS, &[channel]);
    if let Some(rsne) = rsne(security) {
        out.extend_from_slice(&rsne);
    }
    if let Some(rsnxe) = rsnxe(security) {
        out.extend_from_slice(&rsnxe);
    }
    out
}
