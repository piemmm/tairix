//! The RSN element and the RSN Extension element (802.11-2020 §9.4.2.24,
//! §9.4.2.241): reading a BSS's, classifying its security, negotiating what
//! to join with, and building the station's.

use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{DeviceFeatures, Mfp};
use tairix_abi::wlan::{Akm, AkmSet, Cipher, CipherSet, SecurityClass, IEEE80211_OUI};

use crate::ie::{self, IeError};

/// Suites one list in an RSNE may name: a fixed validation bound, above any
/// real AP's.
pub const MAX_SUITES: usize = 8;

/// PMKIDs one RSNE may carry.
pub const MAX_PMKIDS: usize = 4;

pub use tairix_abi::wlan::PMKID_LEN;

/// The RSN Capabilities bit an AP sets to require management-frame
/// protection.
const CAP_MFPR: u16 = 1 << 6;
/// The RSN Capabilities bit an AP sets when it can protect management frames.
const CAP_MFPC: u16 = 1 << 7;

/// The RSNXE's SAE hash-to-element bit (802.11-2020 Table 9-345).
const RSNX_SAE_H2E: u8 = 1 << 5;

/// A suite selector: an OUI and a type.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct Suite {
    /// The organisation.
    pub oui: [u8; 3],
    /// The type within it.
    pub kind: u8,
}

impl Suite {
    const fn ieee(kind: u8) -> Self {
        Self {
            oui: IEEE80211_OUI,
            kind,
        }
    }

    /// The cipher it names, if it is an IEEE suite this vocabulary has.
    #[must_use]
    pub fn cipher(self) -> Option<Cipher> {
        (self.oui == IEEE80211_OUI)
            .then(|| Cipher::from_suite_type(self.kind))
            .flatten()
    }

    /// The AKM it names, if it is one this system joins with.
    #[must_use]
    pub fn akm(self) -> Option<Akm> {
        (self.oui == IEEE80211_OUI)
            .then(|| Akm::from_suite_type(self.kind))
            .flatten()
    }

    /// Whether it is an IEEE 802.1X AKM: an enterprise network's.
    #[must_use]
    pub fn is_enterprise(self) -> bool {
        self.oui == IEEE80211_OUI && matches!(self.kind, 1 | 3 | 5 | 11 | 12 | 13)
    }

    const fn to_bytes(self) -> [u8; 4] {
        [self.oui[0], self.oui[1], self.oui[2], self.kind]
    }
}

/// A parsed RSN element.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Rsne {
    /// The group data cipher.
    pub group: Suite,
    pairwise_count: u8,
    pairwise: [Suite; MAX_SUITES],
    akm_count: u8,
    akms: [Suite; MAX_SUITES],
    /// The RSN Capabilities field.
    pub capabilities: u16,
    pmkid_count: u8,
    pmkids: [[u8; PMKID_LEN]; MAX_PMKIDS],
    /// The group management cipher, when the element names one.
    pub group_mgmt: Option<Suite>,
}

/// Read `count` suites from `bytes` at `at`, refusing a list past its bound.
fn suites(body: &[u8], at: &mut usize, out: &mut [Suite; MAX_SUITES]) -> Result<u8, IeError> {
    let malformed = IeError::Malformed(ie::id::RSN);
    let Some(&[c0, c1]) = body.get(*at..*at + 2) else {
        return Err(malformed);
    };
    let count = usize::from(u16::from_le_bytes([c0, c1]));
    if count == 0 || count > MAX_SUITES {
        return Err(malformed);
    }
    *at += 2;
    for slot in &mut out[..count] {
        let Some(&[a, b, c, kind]) = body.get(*at..*at + 4) else {
            return Err(malformed);
        };
        *slot = Suite {
            oui: [a, b, c],
            kind,
        };
        *at += 4;
    }
    u8::try_from(count).map_err(|_| malformed)
}

impl Rsne {
    /// Parse an RSN element's body.
    ///
    /// A field the element omits takes the standard's default — CCMP-128 for
    /// the ciphers, 802.1X for the AKM — and, as the standard requires, so do
    /// all after it. Bytes past the last field are a later revision's and
    /// are tolerated: the 4-way handshake compares the whole element, so
    /// nothing in them can change what is negotiated unseen.
    ///
    /// # Errors
    ///
    /// [`IeError::Malformed`] for a version other than 1, an empty or
    /// oversize list, or a field cut short.
    pub fn parse(body: &[u8]) -> Result<Self, IeError> {
        let malformed = IeError::Malformed(ie::id::RSN);
        let ccmp = Suite::ieee(4);
        let mut rsne = Self {
            group: ccmp,
            pairwise_count: 1,
            pairwise: [ccmp; MAX_SUITES],
            akm_count: 1,
            akms: [Suite::ieee(1); MAX_SUITES],
            capabilities: 0,
            pmkid_count: 0,
            pmkids: [[0; PMKID_LEN]; MAX_PMKIDS],
            group_mgmt: None,
        };
        let Some(&[v0, v1]) = body.get(..2) else {
            return Err(malformed);
        };
        if u16::from_le_bytes([v0, v1]) != 1 {
            return Err(malformed);
        }
        let mut at = 2;
        if body.len() == at {
            return Ok(rsne);
        }
        let Some(&[a, b, c, kind]) = body.get(at..at + 4) else {
            return Err(malformed);
        };
        rsne.group = Suite {
            oui: [a, b, c],
            kind,
        };
        at += 4;
        if body.len() == at {
            return Ok(rsne);
        }
        rsne.pairwise_count = suites(body, &mut at, &mut rsne.pairwise)?;
        if body.len() == at {
            return Ok(rsne);
        }
        rsne.akm_count = suites(body, &mut at, &mut rsne.akms)?;
        if body.len() == at {
            return Ok(rsne);
        }
        let Some(&[k0, k1]) = body.get(at..at + 2) else {
            return Err(malformed);
        };
        rsne.capabilities = u16::from_le_bytes([k0, k1]);
        at += 2;
        if body.len() == at {
            return Ok(rsne);
        }
        let Some(&[p0, p1]) = body.get(at..at + 2) else {
            return Err(malformed);
        };
        let count = usize::from(u16::from_le_bytes([p0, p1]));
        if count > MAX_PMKIDS {
            return Err(malformed);
        }
        at += 2;
        for slot in &mut rsne.pmkids[..count] {
            let pmkid = body.get(at..at + PMKID_LEN).ok_or(malformed)?;
            slot.copy_from_slice(pmkid);
            at += PMKID_LEN;
        }
        rsne.pmkid_count = u8::try_from(count).map_err(|_| malformed)?;
        if body.len() == at {
            return Ok(rsne);
        }
        let Some(&[a, b, c, kind]) = body.get(at..at + 4) else {
            return Err(malformed);
        };
        rsne.group_mgmt = Some(Suite {
            oui: [a, b, c],
            kind,
        });
        Ok(rsne)
    }

    /// The pairwise ciphers offered.
    #[must_use]
    pub fn pairwise(&self) -> &[Suite] {
        &self.pairwise[..usize::from(self.pairwise_count)]
    }

    /// The AKMs offered.
    #[must_use]
    pub fn akms(&self) -> &[Suite] {
        &self.akms[..usize::from(self.akm_count)]
    }

    /// The PMKIDs carried.
    #[must_use]
    pub fn pmkids(&self) -> &[[u8; PMKID_LEN]] {
        &self.pmkids[..usize::from(self.pmkid_count)]
    }

    /// Whether its sender can protect management frames.
    #[must_use]
    pub const fn mfp_capable(&self) -> bool {
        self.capabilities & CAP_MFPC != 0
    }

    /// Whether its sender requires management-frame protection.
    #[must_use]
    pub const fn mfp_required(&self) -> bool {
        self.capabilities & CAP_MFPR != 0
    }

    /// The cipher broadcast management frames are protected with, BIP-CMAC-128
    /// where the element names none; [`None`] for one outside the vocabulary.
    fn management_cipher(&self) -> Option<Cipher> {
        self.group_mgmt
            .map_or(Some(Cipher::BipCmac128), Suite::cipher)
    }

    fn offers_cipher(&self, cipher: Cipher) -> bool {
        self.pairwise()
            .iter()
            .any(|suite| suite.cipher() == Some(cipher))
    }

    fn offers_akm(&self, akm: Akm) -> bool {
        self.akms().iter().any(|suite| suite.akm() == Some(akm))
    }
}

/// How a BSS is secured, from its RSNE, its WPA1 element and its capability
/// field's Privacy bit.
///
/// A group cipher this system will not use — WEP or TKIP — makes the whole BSS
/// unsupported: its broadcast traffic would be protected by a broken cipher.
#[must_use]
pub fn classify(rsne: Option<&Rsne>, wpa1: bool, privacy: bool) -> SecurityClass {
    let Some(rsne) = rsne else {
        return if wpa1 || privacy {
            SecurityClass::Unsupported
        } else {
            SecurityClass::Open
        };
    };
    let usable_group = rsne
        .group
        .cipher()
        .is_some_and(|cipher| !cipher.is_management());
    let usable_pairwise = rsne
        .pairwise()
        .iter()
        .any(|suite| suite.cipher().is_some_and(|cipher| !cipher.is_management()));
    if !usable_group || !usable_pairwise {
        return SecurityClass::Unsupported;
    }
    let sae = rsne.offers_akm(Akm::Sae);
    let psk = rsne.offers_akm(Akm::Psk) || rsne.offers_akm(Akm::PskSha256);
    match (sae, psk) {
        (true, true) => SecurityClass::Wpa3Transition,
        (true, false) => SecurityClass::Wpa3Personal,
        (false, true) => SecurityClass::Wpa2Personal,
        (false, false) if rsne.akms().iter().any(|suite| suite.is_enterprise()) => {
            SecurityClass::Enterprise
        }
        (false, false) => SecurityClass::Unsupported,
    }
}

/// What the station and its radio can join with.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LocalCaps {
    /// The AKMs the radio supports.
    pub akms: AkmSet,
    /// The ciphers the radio installs keys for.
    pub ciphers: CipherSet,
    /// The radio's abilities.
    pub features: DeviceFeatures,
}

impl LocalCaps {
    fn sae(self) -> bool {
        self.akms.contains(Akm::Sae)
            && self.features.contains(DeviceFeatures::MFP)
            && (self.features.contains(DeviceFeatures::SAE_HOST)
                || self.features.contains(DeviceFeatures::SAE_OFFLOAD))
    }

    /// Whether SAE may use hash-to-element: the association request must
    /// carry the RSNXE saying so, or message 2's would differ from it.
    fn h2e(self) -> bool {
        self.features.contains(DeviceFeatures::JOIN_ELEMENTS)
    }
}

/// How SAE derives its password element.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SaePwe {
    /// Hunting-and-pecking.
    HuntAndPeck,
    /// Hash-to-element.
    HashToElement,
}

/// What a join was negotiated to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Negotiated {
    /// The AKM.
    pub akm: Akm,
    /// The pairwise cipher.
    pub pairwise: Cipher,
    /// The group cipher.
    pub group: Cipher,
    /// The group management cipher, when management frames are protected.
    pub group_mgmt: Option<Cipher>,
    /// Management-frame protection.
    pub mfp: Mfp,
    /// SAE's password-element method, for SAE.
    pub sae_pwe: Option<SaePwe>,
}

impl Negotiated {
    /// What the join is once its association request has carried the station
    /// RSNE `sent`: this, but unprotected where protection was only offered
    /// and `sent` does not offer it, since the AP goes by the request.
    /// [`None`] where `sent` asks for anything else.
    #[must_use]
    pub fn as_sent(self, sent: &Rsne) -> Option<Self> {
        let suites = sent.group.cipher() == Some(self.group)
            && matches!(sent.pairwise(), [suite] if suite.cipher() == Some(self.pairwise))
            && matches!(sent.akms(), [suite] if suite.akm() == Some(self.akm));
        if !suites {
            return None;
        }
        if sent.mfp_capable() {
            return (self.mfp == Mfp::Disabled || sent.management_cipher() == self.group_mgmt)
                .then_some(self);
        }
        (self.mfp != Mfp::Required).then_some(Self {
            group_mgmt: None,
            mfp: Mfp::Disabled,
            ..self
        })
    }
}

/// Why a BSS's security could not be joined.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// No AKM both ends support.
    NoCommonAkm,
    /// No pairwise cipher both ends support.
    NoCommonPairwise,
    /// The group cipher is broken or unsupported.
    UnsupportedGroup,
    /// The AP requires management-frame protection the radio cannot give.
    MfpUnsupported,
}

/// Pairwise ciphers, strongest first.
const PAIRWISE_PREFERENCE: [Cipher; 4] = [
    Cipher::Gcmp256,
    Cipher::Ccmp256,
    Cipher::Gcmp128,
    Cipher::Ccmp128,
];

/// Negotiate a join to a BSS with `rsne` and its RSN Extension element
/// `extension`, whole.
///
/// SAE is chosen wherever both ends offer it, so a transition network is
/// joined as WPA3; SAE always protects management frames. Hash-to-element is
/// used when the AP's RSNXE advertises it or the BSS admits nothing else,
/// and only through a radio whose association request carries the RSNXE: a
/// BSS admitting nothing else is joined some other way by one that cannot.
///
/// # Errors
///
/// [`Refusal`] naming what no common choice exists for.
pub fn negotiate(
    rsne: &Rsne,
    extension: Option<&[u8]>,
    h2e_only: bool,
    local: &LocalCaps,
) -> Result<Negotiated, Refusal> {
    let group = rsne
        .group
        .cipher()
        .filter(|cipher| !cipher.is_management() && local.ciphers.contains(*cipher))
        .ok_or(Refusal::UnsupportedGroup)?;
    let pairwise = PAIRWISE_PREFERENCE
        .into_iter()
        .find(|&cipher| rsne.offers_cipher(cipher) && local.ciphers.contains(cipher))
        .ok_or(Refusal::NoCommonPairwise)?;
    let local_mfp = local.features.contains(DeviceFeatures::MFP);
    let group_mgmt = rsne
        .management_cipher()
        .filter(|cipher| cipher.is_management() && local.ciphers.contains(*cipher));
    let sae = rsne.offers_akm(Akm::Sae)
        && local.sae()
        && rsne.mfp_capable()
        && group_mgmt.is_some()
        && (local.h2e() || !h2e_only);
    let akm = if sae {
        Akm::Sae
    } else if rsne.offers_akm(Akm::PskSha256) && local.akms.contains(Akm::PskSha256) {
        Akm::PskSha256
    } else if rsne.offers_akm(Akm::Psk) && local.akms.contains(Akm::Psk) {
        Akm::Psk
    } else {
        return Err(Refusal::NoCommonAkm);
    };
    let mfp = if akm == Akm::Sae {
        Mfp::Required
    } else if rsne.mfp_required() {
        if !local_mfp || group_mgmt.is_none() {
            return Err(Refusal::MfpUnsupported);
        }
        Mfp::Required
    } else if rsne.mfp_capable() && local_mfp && group_mgmt.is_some() {
        Mfp::Capable
    } else {
        Mfp::Disabled
    };
    let sae_pwe = (akm == Akm::Sae).then(|| {
        let advertised =
            extension.is_some_and(|raw| raw.get(2).is_some_and(|byte| byte & RSNX_SAE_H2E != 0));
        if (advertised || h2e_only) && local.h2e() {
            SaePwe::HashToElement
        } else {
            SaePwe::HuntAndPeck
        }
    });
    Ok(Negotiated {
        akm,
        pairwise,
        group,
        group_mgmt: if mfp == Mfp::Disabled {
            None
        } else {
            group_mgmt
        },
        mfp,
        sae_pwe,
    })
}

/// Append the station's RSN element for `negotiated` to `out`, naming `pmkid`
/// when a cached PMK is offered.
pub fn build_rsne(negotiated: &Negotiated, pmkid: Option<&[u8; PMKID_LEN]>, out: &mut Vec<u8>) {
    let mut body = Vec::with_capacity(40);
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&Suite::ieee(negotiated.group.suite_type()).to_bytes());
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&Suite::ieee(negotiated.pairwise.suite_type()).to_bytes());
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&Suite::ieee(negotiated.akm.suite_type()).to_bytes());
    let capabilities = match negotiated.mfp {
        Mfp::Disabled => 0,
        Mfp::Capable => CAP_MFPC,
        Mfp::Required => CAP_MFPC | CAP_MFPR,
    };
    body.extend_from_slice(&capabilities.to_le_bytes());
    let explicit_mgmt = negotiated
        .group_mgmt
        .filter(|cipher| *cipher != Cipher::BipCmac128);
    if pmkid.is_some() || explicit_mgmt.is_some() {
        match pmkid {
            Some(pmkid) => {
                body.extend_from_slice(&1u16.to_le_bytes());
                body.extend_from_slice(pmkid);
            }
            None => body.extend_from_slice(&0u16.to_le_bytes()),
        }
    }
    if let Some(cipher) = explicit_mgmt {
        body.extend_from_slice(&Suite::ieee(cipher.suite_type()).to_bytes());
    }
    // A station RSNE is at most 2+4+2+4+2+4+2+2+16+4 = 42 bytes, inside an
    // element's 255.
    let _ = ie::push(out, ie::id::RSN, &body);
}

/// Append the station's RSN Extension element for `negotiated` to `out`, if
/// it has anything to say: the hash-to-element bit when SAE uses it.
pub fn build_rsnxe(negotiated: &Negotiated, out: &mut Vec<u8>) {
    if negotiated.sae_pwe == Some(SaePwe::HashToElement) {
        let _ = ie::push(out, ie::id::RSNX, &[RSNX_SAE_H2E]);
    }
}

#[cfg(test)]
#[path = "rsn_tests.rs"]
mod tests;
