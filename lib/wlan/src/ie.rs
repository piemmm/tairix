//! Information elements (802.11-2020 §9.4.2): the walk over an element list,
//! building one, and the elements a BSS is read from.
//!
//! Every list is attacker-controlled. The walk refuses a truncated element
//! and stops at [`MAX_ELEMENTS`]; [`bss_elements`] refuses any element it
//! reads that is malformed or appears twice, since two RSNEs, two SSIDs or two
//! operation elements let a hostile beacon say one thing to one reader and
//! another to the next.

use alloc::vec::Vec;

use tairix_abi::wlan::{ChannelWidth, SSID_MAX};

/// Element IDs this engine reads or writes.
pub mod id {
    /// SSID.
    pub const SSID: u8 = 0;
    /// Supported Rates and BSS Membership Selectors.
    pub const SUPPORTED_RATES: u8 = 1;
    /// BSS Load.
    pub const BSS_LOAD: u8 = 11;
    /// RSN.
    pub const RSN: u8 = 48;
    /// Extended Supported Rates and BSS Membership Selectors.
    pub const EXT_SUPPORTED_RATES: u8 = 50;
    /// HT Operation.
    pub const HT_OPERATION: u8 = 61;
    /// VHT Operation.
    pub const VHT_OPERATION: u8 = 192;
    /// Vendor Specific.
    pub const VENDOR: u8 = 221;
    /// RSN Extension.
    pub const RSNX: u8 = 244;
    /// Element ID Extension: the extension ID is the body's first octet.
    pub const EXTENSION: u8 = 255;
}

/// Element ID Extensions this engine reads or writes.
pub mod ext {
    /// HE Operation.
    pub const HE_OPERATION: u8 = 36;
    /// Rejected Groups.
    pub const REJECTED_GROUPS: u8 = 92;
    /// Anti-Clogging Token Container.
    pub const ANTI_CLOGGING_TOKEN: u8 = 93;
}

/// Elements one list may hold: a fixed bound on the walk, above any real
/// beacon's count.
pub const MAX_ELEMENTS: usize = 256;

/// The BSS Membership Selector a BSS that accepts only SAE hash-to-element
/// carries among its rates (802.11-2020 Table 9-90), basic bit set.
const SAE_H2E_ONLY_SELECTOR: u8 = 0x80 | 0x7b;

/// What a WPA1 element's body begins with: Microsoft's OUI and type 1.
const WPA1_VENDOR_PREFIX: [u8; 4] = [0x00, 0x50, 0xf2, 1];

/// Why an element list was refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum IeError {
    /// An element's length runs past the list.
    Truncated,
    /// More than [`MAX_ELEMENTS`] elements.
    TooMany,
    /// The element with this ID appears twice.
    Duplicate(u8),
    /// The element with this ID is malformed.
    Malformed(u8),
}

/// One element.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Element<'a> {
    /// Its ID.
    pub id: u8,
    /// Its extension ID, for an [`id::EXTENSION`] element.
    pub ext: Option<u8>,
    /// Its body, after any extension ID.
    pub body: &'a [u8],
    /// The whole element: ID, length and body.
    pub raw: &'a [u8],
}

/// The elements of a list, in order; yields one error and then nothing.
pub struct Elements<'a> {
    rest: &'a [u8],
    count: usize,
    done: bool,
}

/// Walk `bytes` as an element list.
#[must_use]
pub const fn elements(bytes: &[u8]) -> Elements<'_> {
    Elements {
        rest: bytes,
        count: 0,
        done: false,
    }
}

impl<'a> Iterator for Elements<'a> {
    type Item = Result<Element<'a>, IeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.rest.is_empty() {
            return None;
        }
        let fail = |this: &mut Self, err| {
            this.done = true;
            Some(Err(err))
        };
        if self.count == MAX_ELEMENTS {
            return fail(self, IeError::TooMany);
        }
        let [id, len, ..] = *self.rest else {
            return fail(self, IeError::Truncated);
        };
        let end = 2 + usize::from(len);
        let Some(raw) = self.rest.get(..end) else {
            return fail(self, IeError::Truncated);
        };
        self.rest = &self.rest[end..];
        self.count += 1;
        let body = &raw[2..];
        if id == id::EXTENSION {
            let Some((&ext, body)) = body.split_first() else {
                return fail(self, IeError::Malformed(id));
            };
            return Some(Ok(Element {
                id,
                ext: Some(ext),
                body,
                raw,
            }));
        }
        Some(Ok(Element {
            id,
            ext: None,
            body,
            raw,
        }))
    }
}

/// The first element `id` of the list `bytes`, as far as the list is well
/// formed.
#[must_use]
pub fn first(bytes: &[u8], id: u8) -> Option<Element<'_>> {
    elements(bytes)
        .map_while(Result::ok)
        .find(|element| element.id == id)
}

/// Append the element `id` with `body` to `out`.
///
/// # Errors
///
/// [`IeError::Malformed`] for a body longer than an element holds.
pub fn push(out: &mut Vec<u8>, id: u8, body: &[u8]) -> Result<(), IeError> {
    let len = u8::try_from(body.len()).map_err(|_| IeError::Malformed(id))?;
    out.push(id);
    out.push(len);
    out.extend_from_slice(body);
    Ok(())
}

/// Append the extension element `ext` with `body` to `out`.
///
/// # Errors
///
/// [`IeError::Malformed`] for a body longer than an extension element holds.
pub fn push_ext(out: &mut Vec<u8>, ext: u8, body: &[u8]) -> Result<(), IeError> {
    let len = u8::try_from(body.len() + 1).map_err(|_| IeError::Malformed(id::EXTENSION))?;
    out.push(id::EXTENSION);
    out.push(len);
    out.push(ext);
    out.extend_from_slice(body);
    Ok(())
}

/// The elements a BSS is read from, each at most once.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BssElements<'a> {
    /// The SSID, as beaconed; absent or empty for a hidden network.
    pub ssid: Option<&'a [u8]>,
    /// The whole RSN element.
    pub rsne: Option<&'a [u8]>,
    /// The whole RSN Extension element.
    pub rsnxe: Option<&'a [u8]>,
    /// The width the BSS operates at, as its operation elements describe.
    pub width: ChannelWidth,
    /// The channel utilisation its BSS Load element reports, out of 255.
    pub utilization: Option<u8>,
    /// A WPA1 element is present.
    pub wpa1: bool,
    /// The BSS admits only SAE hash-to-element.
    pub h2e_only: bool,
}

fn once<T>(slot: &mut Option<T>, value: T, id: u8) -> Result<(), IeError> {
    if slot.is_some() {
        return Err(IeError::Duplicate(id));
    }
    *slot = Some(value);
    Ok(())
}

/// Read the elements a BSS is described by from its beacon's or probe
/// response's element list.
///
/// # Errors
///
/// [`IeError`] for a list the walk refuses, or an element read here that is
/// malformed or repeated.
pub fn bss_elements(ies: &[u8]) -> Result<BssElements<'_>, IeError> {
    let mut found = BssElements {
        ssid: None,
        rsne: None,
        rsnxe: None,
        width: ChannelWidth::Mhz20,
        utilization: None,
        wpa1: false,
        h2e_only: false,
    };
    let (mut rates, mut ext_rates, mut ht, mut vht, mut he) = (None, None, None, None, None);
    for element in elements(ies) {
        let element = element?;
        let body = element.body;
        match (element.id, element.ext) {
            (id::SSID, _) => {
                if body.len() > SSID_MAX {
                    return Err(IeError::Malformed(id::SSID));
                }
                once(&mut found.ssid, body, id::SSID)?;
            }
            (id::BSS_LOAD, _) => {
                let [_, _, load, _, _] = *body else {
                    return Err(IeError::Malformed(id::BSS_LOAD));
                };
                once(&mut found.utilization, load, id::BSS_LOAD)?;
            }
            (id::RSN, _) => once(&mut found.rsne, element.raw, id::RSN)?,
            (id::RSNX, _) => {
                if body.is_empty() {
                    return Err(IeError::Malformed(id::RSNX));
                }
                once(&mut found.rsnxe, element.raw, id::RSNX)?;
            }
            (id::SUPPORTED_RATES, _) => {
                once(&mut rates, (), id::SUPPORTED_RATES)?;
                found.h2e_only |= body.contains(&SAE_H2E_ONLY_SELECTOR);
            }
            (id::EXT_SUPPORTED_RATES, _) => {
                once(&mut ext_rates, (), id::EXT_SUPPORTED_RATES)?;
                found.h2e_only |= body.contains(&SAE_H2E_ONLY_SELECTOR);
            }
            (id::HT_OPERATION, _) => once(&mut ht, ht_forty(body)?, id::HT_OPERATION)?,
            (id::VHT_OPERATION, _) => once(&mut vht, vht_width(body)?, id::VHT_OPERATION)?,
            (id::EXTENSION, Some(ext::HE_OPERATION)) => {
                once(&mut he, he_six_ghz_width(body)?, id::EXTENSION)?;
            }
            (id::VENDOR, _) => found.wpa1 |= body.starts_with(&WPA1_VENDOR_PREFIX),
            _ => {}
        }
    }
    found.width = he
        .flatten()
        .or(vht.flatten())
        .unwrap_or(if ht == Some(true) {
            ChannelWidth::Mhz40
        } else {
            ChannelWidth::Mhz20
        });
    Ok(found)
}

/// Whether an HT Operation body places a 40 MHz channel: a secondary channel
/// above or below the primary, and any width allowed (802.11-2020 §9.4.2.56).
fn ht_forty(body: &[u8]) -> Result<bool, IeError> {
    let [_primary, info, ..] = *body else {
        return Err(IeError::Malformed(id::HT_OPERATION));
    };
    if body.len() < 22 {
        return Err(IeError::Malformed(id::HT_OPERATION));
    }
    Ok(info & 0b100 != 0 && matches!(info & 0b11, 1 | 3))
}

/// The width a VHT Operation body sets, or none where it leaves the width to
/// HT's (802.11-2020 Table 9-274). An 80+80 MHz channel spans 160 MHz.
fn vht_width(body: &[u8]) -> Result<Option<ChannelWidth>, IeError> {
    let [width, ccfs0, ccfs1, _, _, ..] = *body else {
        return Err(IeError::Malformed(id::VHT_OPERATION));
    };
    Ok(match width {
        0 => None,
        1 if ccfs1 == 0 || ccfs1.abs_diff(ccfs0) < 8 => Some(ChannelWidth::Mhz80),
        _ => Some(ChannelWidth::Mhz160),
    })
}

/// The width an HE Operation body's 6 GHz Operation Information sets, if it
/// carries one (802.11ax-2021 §9.4.2.249).
fn he_six_ghz_width(body: &[u8]) -> Result<Option<ChannelWidth>, IeError> {
    let malformed = IeError::Malformed(id::EXTENSION);
    let [p0, p1, p2, _color, _mcs0, _mcs1, ..] = *body else {
        return Err(malformed);
    };
    let params = u32::from_le_bytes([p0, p1, p2, 0]);
    let mut at = 6;
    if params & (1 << 14) != 0 {
        at += 3;
    }
    if params & (1 << 15) != 0 {
        at += 1;
    }
    if params & (1 << 17) == 0 {
        return if body.len() >= at {
            Ok(None)
        } else {
            Err(malformed)
        };
    }
    let Some(&[_primary, control, _ccfs0, _ccfs1, _min_rate]) = body.get(at..at + 5) else {
        return Err(malformed);
    };
    Ok(Some(match control & 0b11 {
        0 => ChannelWidth::Mhz20,
        1 => ChannelWidth::Mhz40,
        2 => ChannelWidth::Mhz80,
        _ => ChannelWidth::Mhz160,
    }))
}

#[cfg(test)]
#[path = "ie_tests.rs"]
mod tests;
