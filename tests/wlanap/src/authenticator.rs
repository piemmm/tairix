//! The authenticator's half of the 4-way and group handshakes
//! (802.11-2020 §12.7.6, §12.7.7), as a well-behaved AP runs it, with the
//! hooks a test uses to replay and re-key.

use alloc::vec::Vec;

use tairix_abi::wlan::{Akm, Cipher};
use tairix_crypto::ieee80211::{aes128_key_wrap, KEK_LEN, KEY_WRAP_OVERHEAD};
use tairix_wlan::eapol::{info, set_mic, KeyFrame, KeyFrameSpec, NONCE_LEN};
use tairix_wlan::keys::{derive_ptk, descriptor_version, mic, mic_verifies, Ptk};
use tairix_wlan::{MacAddress, Rng};

// KDE selectors as 802.11-2020 Table 12-9 and the WPA3 specification spell
// them, written out rather than taken from the station under test.
const GTK_KDE: [u8; 4] = [0x00, 0x0f, 0xac, 0x01];
const IGTK_KDE: [u8; 4] = [0x00, 0x0f, 0xac, 0x09];
const TRANSITION_DISABLE_KDE: [u8; 4] = [0x50, 0x6f, 0x9a, 0x20];

fn push_kde(out: &mut Vec<u8>, selector: [u8; 4], data: &[u8]) {
    out.push(0xdd);
    out.push(u8::try_from(selector.len() + data.len()).expect("a test KDE fits an element"));
    out.extend_from_slice(&selector);
    out.extend_from_slice(data);
}

/// Key data padded as 802.11-2020 §12.7.2 requires, to a multiple of eight
/// octets and at least sixteen with `0xdd` then zeros, and wrapped under
/// `kek`.
fn wrap_key_data(kek: &[u8; KEK_LEN], plain: &[u8]) -> Vec<u8> {
    let padded_len = plain.len().max(16).next_multiple_of(8);
    let mut padded = plain.to_vec();
    if padded_len > plain.len() {
        padded.push(0xdd);
        padded.resize(padded_len, 0);
    }
    let mut wrapped = alloc::vec![0u8; padded_len + KEY_WRAP_OVERHEAD];
    aes128_key_wrap(kek, &padded, &mut wrapped).expect("padded key data wraps");
    wrapped
}

/// What one association's authenticator is for.
#[derive(Clone, Debug)]
pub struct AuthenticatorConfig {
    /// The AKM negotiated.
    pub akm: Akm,
    /// The pairwise cipher negotiated.
    pub pairwise: Cipher,
    /// The group cipher.
    pub group: Cipher,
    /// The group management cipher, when management frames are protected.
    pub group_mgmt: Option<Cipher>,
    /// The AP's address.
    pub aa: MacAddress,
    /// The station's address.
    pub spa: MacAddress,
    /// The PMK.
    pub pmk: [u8; 32],
    /// The AP's whole RSNE, as beaconed.
    pub ap_rsne: Vec<u8>,
    /// The AP's whole RSNXE, as beaconed.
    pub ap_rsnxe: Option<Vec<u8>>,
    /// The station's RSNE and RSNXE as its association request carried them,
    /// which message 2 must repeat.
    pub sta_ies: Vec<u8>,
}

/// Why the authenticator refused a frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ApError {
    /// Not a frame it expects now.
    Unexpected,
    /// The MIC did not verify: the station's PMK is not the AP's.
    Mic,
    /// Message 2's elements are not the association request's.
    Mismatch,
}

/// The group keys the AP hands out.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GroupKeys {
    /// The GTK's index.
    pub gtk_index: u8,
    /// The GTK.
    pub gtk: [u8; 16],
    /// The IGTK's index, when management frames are protected.
    pub igtk_index: u8,
    /// The IGTK.
    pub igtk: [u8; 16],
}

/// One association's authenticator.
pub struct Authenticator {
    config: AuthenticatorConfig,
    replay: u64,
    anonce: [u8; NONCE_LEN],
    ptk: Option<Ptk>,
    groups: GroupKeys,
    transition_disable: Option<u8>,
    pairwise_assignment: Option<Vec<u8>>,
    done: bool,
}

impl Authenticator {
    /// An authenticator handing out `groups`, drawing its nonce from `rng`.
    pub fn new(config: AuthenticatorConfig, groups: GroupKeys, rng: &mut dyn Rng) -> Self {
        let mut anonce = [0u8; NONCE_LEN];
        rng.fill(&mut anonce);
        Self {
            config,
            replay: 0,
            anonce,
            ptk: None,
            groups,
            transition_disable: None,
            pairwise_assignment: None,
            done: false,
        }
    }

    /// Carry a Transition Disable indication of `bits` in message 3.
    #[must_use]
    pub const fn with_transition_disable(mut self, bits: u8) -> Self {
        self.transition_disable = Some(bits);
        self
    }

    /// Carry `rsne`, whole, as message 3's second RSNE: the AP's pairwise
    /// assignment (802.11-2020 §12.7.6.4).
    #[must_use]
    pub fn with_pairwise_assignment(mut self, rsne: Vec<u8>) -> Self {
        self.pairwise_assignment = Some(rsne);
        self
    }

    /// Whether message 3 has gone out and message 4 is yet to be verified.
    #[must_use]
    pub const fn awaits_message_4(&self) -> bool {
        self.ptk.is_some() && !self.done
    }

    /// Whether message 4 has been verified.
    #[must_use]
    pub const fn done(&self) -> bool {
        self.done
    }

    /// The temporal key both ends should now hold.
    #[must_use]
    pub fn tk(&self) -> Option<&[u8]> {
        self.ptk.as_ref().map(Ptk::tk)
    }

    fn frame(&mut self, bits: u16, key_len: u16, nonce: [u8; NONCE_LEN], data: &[u8]) -> Vec<u8> {
        self.replay += 1;
        let mut frame = KeyFrameSpec {
            info: descriptor_version(self.config.akm) | bits,
            key_len,
            replay: self.replay,
            nonce,
            rsc: [0; 8],
            data,
        }
        .build()
        .unwrap_or_default();
        if bits & info::MIC != 0 {
            if let Some(ptk) = &self.ptk {
                let tag = mic(self.config.akm, ptk.kck(), &[&frame]);
                set_mic(&mut frame, &tag);
            }
        }
        frame
    }

    fn key_len(&self) -> u16 {
        u16::try_from(self.config.pairwise.key_len()).unwrap_or(u16::MAX)
    }

    /// Message 1: the AP's nonce.
    pub fn message_1(&mut self) -> Vec<u8> {
        let key_len = self.key_len();
        self.frame(info::PAIRWISE | info::ACK, key_len, self.anonce, &[])
    }

    fn group_data(&self, with_rsn: bool) -> Vec<u8> {
        let mut plain = Vec::new();
        if with_rsn {
            plain.extend_from_slice(&self.config.ap_rsne);
            if let Some(assignment) = &self.pairwise_assignment {
                plain.extend_from_slice(assignment);
            }
            if let Some(rsnxe) = &self.config.ap_rsnxe {
                plain.extend_from_slice(rsnxe);
            }
            if let Some(bits) = self.transition_disable {
                push_kde(&mut plain, TRANSITION_DISABLE_KDE, &[bits]);
            }
        }
        let mut gtk = Vec::from([self.groups.gtk_index, 0]);
        gtk.extend_from_slice(&self.groups.gtk);
        push_kde(&mut plain, GTK_KDE, &gtk);
        if self.config.group_mgmt.is_some() {
            let mut igtk = Vec::from([self.groups.igtk_index, 0]);
            igtk.extend_from_slice(&[0; 6]);
            igtk.extend_from_slice(&self.groups.igtk);
            push_kde(&mut plain, IGTK_KDE, &igtk);
        }
        plain
    }

    /// Message 3, built fresh: what a retransmission sends.
    pub fn message_3(&mut self) -> Vec<u8> {
        let plain = self.group_data(true);
        let wrapped = self
            .ptk
            .as_ref()
            .map_or_else(Vec::new, |ptk| wrap_key_data(ptk.kek(), &plain));
        let key_len = self.key_len();
        self.frame(
            info::PAIRWISE | info::ACK | info::MIC | info::INSTALL | info::SECURE | info::ENCRYPTED,
            key_len,
            self.anonce,
            &wrapped,
        )
    }

    /// A group handshake's message 1 delivering `groups`.
    pub fn rekey_group(&mut self, groups: GroupKeys) -> Vec<u8> {
        self.groups = groups;
        let plain = self.group_data(false);
        let wrapped = self
            .ptk
            .as_ref()
            .map_or_else(Vec::new, |ptk| wrap_key_data(ptk.kek(), &plain));
        self.frame(
            info::ACK | info::MIC | info::SECURE | info::ENCRYPTED,
            0,
            [0; NONCE_LEN],
            &wrapped,
        )
    }

    /// Take the station's frame: message 2 is answered with message 3,
    /// message 4 and a group message 2 with nothing.
    ///
    /// # Errors
    ///
    /// [`ApError`] for a frame refused.
    pub fn on_frame(&mut self, frame: &[u8]) -> Result<Option<Vec<u8>>, ApError> {
        let key = KeyFrame::parse(frame).map_err(|_| ApError::Unexpected)?;
        if !key.has(info::MIC) || key.has(info::ACK) || key.replay != self.replay {
            return Err(ApError::Unexpected);
        }
        if key.has(info::PAIRWISE) && !key.has(info::SECURE) {
            let ptk = derive_ptk(
                self.config.akm,
                self.config.pairwise,
                &self.config.pmk,
                &self.config.aa,
                &self.config.spa,
                &self.anonce,
                &key.nonce,
            )
            .expect("a negotiated cipher's PTK derives");
            if !mic_verifies(self.config.akm, ptk.kck(), &key.mic_input(), &key.mic) {
                return Err(ApError::Mic);
            }
            if key.data != self.config.sta_ies.as_slice() {
                return Err(ApError::Mismatch);
            }
            self.ptk = Some(ptk);
            return Ok(Some(self.message_3()));
        }
        let ptk = self.ptk.as_ref().ok_or(ApError::Unexpected)?;
        if !mic_verifies(self.config.akm, ptk.kck(), &key.mic_input(), &key.mic) {
            return Err(ApError::Mic);
        }
        if key.has(info::PAIRWISE) {
            self.done = true;
        }
        Ok(None)
    }
}
