//! EAPOL-Key frames (IEEE 802.1X-2010 §11.3, 802.11-2020 §12.7.2) and the
//! key data they carry (§12.7.2, Table 12-6).
//!
//! The frame's fields are big-endian, as 802.1X's are, unlike the rest of
//! 802.11. Every frame is the AP's, so parsing is total and bounded: a frame
//! is read only as long as its own body length says, never past the bytes
//! given, and key data is walked under the element walk's bounds.

use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{KEY_RSC_LEN, MAX_EAPOL};
use tairix_abi::wlan::IEEE80211_OUI;

use crate::ie::{self, Element, IeError};

/// The 802.1X version this station sends (802.1X-2004).
pub const EAPOL_VERSION: u8 = 2;
/// The 802.1X packet type of an EAPOL-Key frame.
const PACKET_KEY: u8 = 3;
/// The descriptor type of an RSN EAPOL-Key frame.
const DESCRIPTOR_RSN: u8 = 2;
/// The 802.1X header: version, packet type, body length.
const HEADER_LEN: usize = 4;

/// Key Information bits (802.11-2020 Figure 12-33).
pub mod info {
    /// The key descriptor version field.
    pub const VERSION_MASK: u16 = 0x0007;
    /// Key Type: a pairwise key, rather than a group key.
    pub const PAIRWISE: u16 = 1 << 3;
    /// Install.
    pub const INSTALL: u16 = 1 << 6;
    /// Key Ack: the authenticator expects a reply.
    pub const ACK: u16 = 1 << 7;
    /// Key MIC: the frame carries a MIC.
    pub const MIC: u16 = 1 << 8;
    /// Secure: the keys are in place.
    pub const SECURE: u16 = 1 << 9;
    /// Error: a MIC failure report.
    pub const ERROR: u16 = 1 << 10;
    /// Request: the supplicant asks for a handshake.
    pub const REQUEST: u16 = 1 << 11;
    /// Encrypted Key Data.
    pub const ENCRYPTED: u16 = 1 << 12;
}

pub use tairix_crypto::ieee80211::EAPOL_MIC_LEN as MIC_LEN;

/// Length of a nonce.
pub const NONCE_LEN: usize = 32;
/// Length of the EAPOL-Key IV, which no RSN frame uses.
const IV_LEN: usize = 16;
/// Length of the reserved field after the Key RSC.
const RESERVED_LEN: usize = 8;

// The descriptor's fields after its type, in order (802.11-2020 Figure 12-32).
const INFO_AT: usize = HEADER_LEN + 1;
const KEY_LEN_AT: usize = INFO_AT + 2;
const REPLAY_AT: usize = KEY_LEN_AT + 2;
const NONCE_AT: usize = REPLAY_AT + 8;
const RSC_AT: usize = NONCE_AT + NONCE_LEN + IV_LEN;
const MIC_AT: usize = RSC_AT + KEY_RSC_LEN + RESERVED_LEN;
const DATA_LEN_AT: usize = MIC_AT + MIC_LEN;

/// Length of a frame with no key data: the 802.1X header, then the
/// descriptor's fixed fields.
pub const KEY_FRAME_MIN: usize = DATA_LEN_AT + 2;

/// Key data one frame may carry.
pub const MAX_KEY_DATA: usize = MAX_EAPOL - KEY_FRAME_MIN;

/// Why an EAPOL-Key frame was refused.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum EapolError {
    /// Shorter than its fixed fields or its own length fields say.
    Truncated,
    /// Not an RSN EAPOL-Key frame.
    NotKey,
    /// Key data that does not walk.
    KeyData(IeError),
}

/// A parsed EAPOL-Key frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct KeyFrame<'a> {
    /// Key Information.
    pub info: u16,
    /// Key Length.
    pub key_len: u16,
    /// Key Replay Counter.
    pub replay: u64,
    /// Key Nonce.
    pub nonce: [u8; NONCE_LEN],
    /// Key RSC: the starting receive sequence counter of the group key the
    /// frame delivers.
    pub rsc: [u8; KEY_RSC_LEN],
    /// Key MIC.
    pub mic: [u8; MIC_LEN],
    /// Key Data, as carried (encrypted where the frame says so).
    pub data: &'a [u8],
    /// The whole frame, up to the end its body length gives.
    pub raw: &'a [u8],
}

impl<'a> KeyFrame<'a> {
    /// Parse `frame`, from its 802.1X header.
    ///
    /// Bytes past the body length are padding (a short frame padded to the
    /// minimum Ethernet length) and are ignored.
    ///
    /// # Errors
    ///
    /// [`EapolError::Truncated`] for a frame shorter than its fields,
    /// [`EapolError::NotKey`] for any packet but an RSN EAPOL-Key.
    pub fn parse(frame: &'a [u8]) -> Result<Self, EapolError> {
        if frame.len() < KEY_FRAME_MIN {
            return Err(EapolError::Truncated);
        }
        if !(1..=3).contains(&frame[0])
            || frame[1] != PACKET_KEY
            || frame[HEADER_LEN] != DESCRIPTOR_RSN
        {
            return Err(EapolError::NotKey);
        }
        let body_len = usize::from(u16::from_be_bytes([frame[2], frame[3]]));
        let raw = frame
            .get(..HEADER_LEN + body_len)
            .ok_or(EapolError::Truncated)?;
        if raw.len() < KEY_FRAME_MIN {
            return Err(EapolError::Truncated);
        }
        let be16 = |at: usize| u16::from_be_bytes([raw[at], raw[at + 1]]);
        let data_len = usize::from(be16(DATA_LEN_AT));
        let data = raw
            .get(KEY_FRAME_MIN..KEY_FRAME_MIN + data_len)
            .ok_or(EapolError::Truncated)?;
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&raw[NONCE_AT..NONCE_AT + NONCE_LEN]);
        let mut rsc = [0u8; KEY_RSC_LEN];
        rsc.copy_from_slice(&raw[RSC_AT..RSC_AT + KEY_RSC_LEN]);
        let mut mic = [0u8; MIC_LEN];
        mic.copy_from_slice(&raw[MIC_AT..DATA_LEN_AT]);
        let mut replay = [0u8; 8];
        replay.copy_from_slice(&raw[REPLAY_AT..NONCE_AT]);
        Ok(Self {
            info: be16(INFO_AT),
            key_len: be16(KEY_LEN_AT),
            replay: u64::from_be_bytes(replay),
            nonce,
            rsc,
            mic,
            data,
            raw,
        })
    }

    /// Whether every bit of `bits` is set in Key Information.
    #[must_use]
    pub const fn has(&self, bits: u16) -> bool {
        self.info & bits == bits
    }

    /// The key descriptor version.
    #[must_use]
    pub const fn version(&self) -> u16 {
        self.info & info::VERSION_MASK
    }

    /// What the MIC is computed over, in parts: the frame with its MIC field
    /// zeroed.
    #[must_use]
    pub fn mic_input(&self) -> [&'a [u8]; 3] {
        let (head, rest) = self.raw.split_at(MIC_AT);
        [head, &[0; MIC_LEN], &rest[MIC_LEN..]]
    }
}

/// The fields of an EAPOL-Key frame this station sends.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct KeyFrameSpec<'a> {
    /// Key Information.
    pub info: u16,
    /// Key Length.
    pub key_len: u16,
    /// Key Replay Counter.
    pub replay: u64,
    /// Key Nonce.
    pub nonce: [u8; NONCE_LEN],
    /// Key RSC.
    pub rsc: [u8; KEY_RSC_LEN],
    /// Key Data.
    pub data: &'a [u8],
}

impl KeyFrameSpec<'_> {
    /// Build the frame with its MIC field zeroed; [`set_mic`] fills it.
    ///
    /// # Errors
    ///
    /// [`EapolError::Truncated`] for key data past [`MAX_KEY_DATA`].
    pub fn build(&self) -> Result<Vec<u8>, EapolError> {
        if self.data.len() > MAX_KEY_DATA {
            return Err(EapolError::Truncated);
        }
        let mut out = Vec::with_capacity(KEY_FRAME_MIN + self.data.len());
        let body_len = u16::try_from(KEY_FRAME_MIN - HEADER_LEN + self.data.len())
            .map_err(|_| EapolError::Truncated)?;
        let data_len = u16::try_from(self.data.len()).map_err(|_| EapolError::Truncated)?;
        out.extend_from_slice(&[EAPOL_VERSION, PACKET_KEY]);
        out.extend_from_slice(&body_len.to_be_bytes());
        out.push(DESCRIPTOR_RSN);
        out.extend_from_slice(&self.info.to_be_bytes());
        out.extend_from_slice(&self.key_len.to_be_bytes());
        out.extend_from_slice(&self.replay.to_be_bytes());
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&[0; IV_LEN]);
        out.extend_from_slice(&self.rsc);
        out.extend_from_slice(&[0; RESERVED_LEN]);
        out.extend_from_slice(&[0; MIC_LEN]);
        out.extend_from_slice(&data_len.to_be_bytes());
        out.extend_from_slice(self.data);
        Ok(out)
    }
}

/// Write `mic` into a frame [`KeyFrameSpec::build`] made.
pub fn set_mic(frame: &mut [u8], mic: &[u8; MIC_LEN]) {
    frame[MIC_AT..MIC_AT + MIC_LEN].copy_from_slice(mic);
}

/// The Wi-Fi Alliance's OUI, which its own KDEs are defined under.
const WFA_OUI: [u8; 3] = [0x50, 0x6f, 0x9a];

/// What names a KDE: the OUI of the body that defines it, and its data type
/// there.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct KdeSelector {
    /// The defining body's OUI.
    pub oui: [u8; 3],
    /// The data type.
    pub kind: u8,
}

/// The KDEs the station reads.
pub mod kde {
    use super::{KdeSelector, IEEE80211_OUI, WFA_OUI};

    /// GTK (802.11-2020 Table 12-9).
    pub const GTK: KdeSelector = KdeSelector {
        oui: IEEE80211_OUI,
        kind: 1,
    };
    /// IGTK (802.11-2020 Table 12-9).
    pub const IGTK: KdeSelector = KdeSelector {
        oui: IEEE80211_OUI,
        kind: 9,
    };
    /// Transition Disable (Wi-Fi Alliance WPA3 Specification v3.1 §13): one
    /// octet naming the transition modes the network has ended.
    pub const TRANSITION_DISABLE: KdeSelector = KdeSelector {
        oui: WFA_OUI,
        kind: 0x20,
    };
}

/// The vendor-element ID a KDE is carried in.
const KDE_ID: u8 = ie::id::VENDOR;

/// One item of key data.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum KeyDataItem<'a> {
    /// An element: an RSNE or RSNXE.
    Element(Element<'a>),
    /// A KDE, whichever body defines it.
    Kde {
        /// What names it.
        selector: KdeSelector,
        /// The data.
        data: &'a [u8],
    },
}

/// Walk decrypted (or plaintext) key data, stopping at the padding
/// (`0xdd 0x00 …`) that rounds wrapped key data out. Every vendor element is
/// a KDE there (802.11-2020 §12.7.2).
///
/// # Errors
///
/// [`EapolError::KeyData`] for data the element walk refuses, or a KDE too
/// short to carry its selector.
pub fn key_data(data: &[u8]) -> Result<Vec<KeyDataItem<'_>>, EapolError> {
    let mut items = Vec::new();
    let mut rest = data;
    while let [first, len, ..] = *rest {
        if first == KDE_ID && len == 0 {
            break;
        }
        let element = ie::elements(rest)
            .next()
            .ok_or(EapolError::KeyData(IeError::Truncated))?
            .map_err(EapolError::KeyData)?;
        rest = &rest[element.raw.len()..];
        if element.id != KDE_ID {
            items.push(KeyDataItem::Element(element));
        } else if let [o0, o1, o2, kind, data @ ..] = element.body {
            let selector = KdeSelector {
                oui: [*o0, *o1, *o2],
                kind: *kind,
            };
            items.push(KeyDataItem::Kde { selector, data });
        } else {
            return Err(EapolError::KeyData(IeError::Malformed(KDE_ID)));
        }
        if items.len() > ie::MAX_ELEMENTS {
            return Err(EapolError::KeyData(IeError::TooMany));
        }
    }
    if rest.len() == 1 && rest[0] != KDE_ID {
        return Err(EapolError::KeyData(IeError::Truncated));
    }
    Ok(items)
}

#[cfg(test)]
#[path = "eapol_tests.rs"]
mod tests;
