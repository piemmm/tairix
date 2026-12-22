//! The supplicant's half of the 4-way and group key handshakes
//! (802.11-2020 §12.7.6, §12.7.7).
//!
//! # Defences
//!
//! - **No key is installed twice.** A retransmitted message 3 is answered and
//!   installs nothing; a group or integrity key equal to the one installed is
//!   not installed again — the key-reinstallation attacks reset a key's
//!   counters by replaying exactly those messages.
//! - **The replay counter only moves forward.** Once a frame's MIC has
//!   verified, no frame at or below its counter is read.
//! - **An unauthenticated message 1 changes nothing in force.** The PTK it
//!   leads to is held aside until a message 3 verifies under it, so a forged
//!   message 1 cannot replace the keys the AP's group re-keys are checked
//!   with.
//! - **Downgrade is refused.** Message 3 must carry the AP's RSNE (and RSNXE)
//!   byte for byte as its beacon did, so a forged beacon offering weaker
//!   security is caught by the AP's own authenticated copy. A second RSNE,
//!   the AP's pairwise assignment, must name the cipher negotiated alone.
//! - **Nothing is read before its MIC verifies**, except message 1, which
//!   carries nothing but the AP's nonce.

use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{KeyKind, KeyParams, KEY_RSC_LEN};
use tairix_abi::wlan::{Akm, Cipher};
use tairix_crypto::ieee80211::PMK_LEN;
use tairix_util::secret::Wiped;

use crate::eapol::{
    info, kde, key_data, EapolError, KdeSelector, KeyDataItem, KeyFrame, KeyFrameSpec, NONCE_LEN,
};
use crate::ie;
use crate::keys::{
    derive_ptk, descriptor_version, mic, mic_verifies, unwrap_key_data, Pmk, Ptk, MAX_TK_LEN,
};
use crate::rsn::Rsne;
use crate::{MacAddress, Rng};

/// What one association's handshakes are for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandshakeConfig {
    /// The negotiated AKM.
    pub akm: Akm,
    /// The negotiated pairwise cipher.
    pub pairwise: Cipher,
    /// The AP's group cipher.
    pub group: Cipher,
    /// The group management cipher, when management frames are protected.
    pub group_mgmt: Option<Cipher>,
    /// The AP's address.
    pub aa: MacAddress,
    /// This station's address.
    pub spa: MacAddress,
    /// The RSNE (and RSNXE) the association request carried, sent again in
    /// message 2.
    pub own_ies: Vec<u8>,
    /// The AP's whole RSNE as its beacon or probe response carried it.
    pub ap_rsne: Vec<u8>,
    /// The AP's whole RSNXE likewise, if it sent one.
    pub ap_rsnxe: Option<Vec<u8>>,
}

/// A key for the radio to install.
pub struct KeyInstall {
    kind: KeyKind,
    index: u8,
    cipher: Cipher,
    rsc: [u8; KEY_RSC_LEN],
    key: Wiped<MAX_TK_LEN>,
    len: usize,
}

impl KeyInstall {
    /// `key`, a `cipher` key, so at most [`MAX_TK_LEN`] octets.
    fn new(kind: KeyKind, index: u8, cipher: Cipher, rsc: [u8; KEY_RSC_LEN], key: &[u8]) -> Self {
        let mut held = Wiped::<MAX_TK_LEN>::new();
        held[..key.len()].copy_from_slice(key);
        Self {
            kind,
            index,
            cipher,
            rsc,
            key: held,
            len: key.len(),
        }
    }

    /// The request that installs it.
    #[must_use]
    pub fn params(&self) -> KeyParams<'_> {
        KeyParams {
            kind: self.kind,
            index: self.index,
            cipher: self.cipher,
            rsc: self.rsc,
            key: &self.key[..self.len],
        }
    }
}

impl core::fmt::Debug for KeyInstall {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KeyInstall")
            .field("kind", &self.kind)
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}

/// What one frame from the AP leads to.
#[derive(Debug, Default)]
pub struct Step {
    /// The EAPOL frame to send back.
    pub reply: Option<Vec<u8>>,
    /// Keys to install, after the reply has gone.
    pub installs: Vec<KeyInstall>,
    /// The 4-way handshake has just completed: the port may open.
    pub authorized: bool,
    /// The AP ended WPA3-Personal transition mode for its network: it is
    /// never again to be joined with a PSK.
    pub wpa3_only: bool,
}

/// Why a frame from the AP was refused. Every refusal leaves the handshake
/// where it was.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HandshakeError {
    /// Not a well-formed EAPOL-Key frame.
    Malformed(EapolError),
    /// A message this handshake does not expect now.
    Unexpected,
    /// A replay counter at or below one already verified.
    Replayed,
    /// The MIC did not verify.
    Mic,
    /// Message 3's nonce is not message 1's.
    Nonce,
    /// Message 3's RSNE or RSNXE is not the AP's beacon's, or its pairwise
    /// assignment is not the cipher negotiated.
    Downgrade,
    /// A group or integrity key is missing or malformed.
    MissingKey,
    /// The key data failed its integrity check.
    Unwrap,
    /// No PTK could be derived for the negotiated cipher.
    Derivation,
}

impl From<EapolError> for HandshakeError {
    fn from(err: EapolError) -> Self {
        Self::Malformed(err)
    }
}

/// An installed group or integrity key, remembered so it is never installed
/// again.
struct Installed {
    index: u8,
    key: Wiped<MAX_TK_LEN>,
    len: usize,
}

impl Installed {
    fn is(&self, index: u8, key: &[u8]) -> bool {
        self.index == index && tairix_crypto::ct_eq(&self.key[..self.len], key)
    }
}

/// A PTK and the nonces it was derived from.
struct Keyed {
    anonce: [u8; NONCE_LEN],
    snonce: [u8; NONCE_LEN],
    ptk: Ptk,
}

/// The Transition Disable bit for WPA3-Personal.
const TRANSITION_DISABLE_PERSONAL: u8 = 1 << 0;

/// One association's supplicant.
pub struct Supplicant {
    config: HandshakeConfig,
    pmk: Pmk,
    /// From the latest message 1; in force only once a message 3 verifies.
    pending: Option<Keyed>,
    /// In force: its temporal key is installed.
    current: Option<Keyed>,
    replay: Option<u64>,
    gtk: Option<Installed>,
    igtk: Option<Installed>,
    message_1_answers: u8,
}

impl core::fmt::Debug for Supplicant {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Supplicant")
            .field("completed", &self.completed())
            .finish_non_exhaustive()
    }
}

/// The GTK KDE's data: key index, Tx bit, a reserved octet, the key.
fn gtk_of(data: &[u8], cipher: Cipher) -> Option<(u8, &[u8])> {
    let [id, _reserved, key @ ..] = data else {
        return None;
    };
    let index = id & 0b11;
    (index != 0 && key.len() == cipher.key_len()).then_some((index, key))
}

/// The IGTK KDE's IPN: a 48-bit packet number.
const IPN_LEN: usize = 6;

/// The IGTK KDE's data: key ID (little-endian), IPN, the key.
fn igtk_of(data: &[u8], cipher: Cipher) -> Option<(u8, [u8; KEY_RSC_LEN], &[u8])> {
    let [id0, id1, rest @ ..] = data else {
        return None;
    };
    let index = u16::from_le_bytes([*id0, *id1]);
    let (ipn, key) = rest.split_at_checked(IPN_LEN)?;
    if !(index == 4 || index == 5) || key.len() != cipher.key_len() {
        return None;
    }
    let mut counter = [0u8; KEY_RSC_LEN];
    counter[..IPN_LEN].copy_from_slice(ipn);
    Some((u8::try_from(index).ok()?, counter, key))
}

impl Supplicant {
    /// A supplicant for one association, keyed by `pmk`.
    #[must_use]
    pub fn new(config: HandshakeConfig, pmk: &[u8; PMK_LEN]) -> Self {
        let mut held = Pmk::new();
        held.copy_from_slice(pmk);
        Self {
            config,
            pmk: held,
            pending: None,
            current: None,
            replay: None,
            gtk: None,
            igtk: None,
            message_1_answers: 0,
        }
    }

    /// Whether the 4-way handshake has completed.
    #[must_use]
    pub const fn completed(&self) -> bool {
        self.current.is_some()
    }

    /// How many message 1s have been answered: each answer hands the AP a
    /// message 2 whose MIC shows whether the passphrase is right.
    #[must_use]
    pub const fn message_1_answers(&self) -> u8 {
        self.message_1_answers
    }

    /// Process one EAPOL frame from the AP.
    ///
    /// # Errors
    ///
    /// [`HandshakeError`] for a frame refused; the handshake is unchanged.
    pub fn on_frame(&mut self, frame: &[u8], rng: &mut dyn Rng) -> Result<Step, HandshakeError> {
        let key = KeyFrame::parse(frame)?;
        if key.has(info::REQUEST) || key.has(info::ERROR) || !key.has(info::ACK) {
            return Err(HandshakeError::Unexpected);
        }
        if key.version() != descriptor_version(self.config.akm) {
            return Err(HandshakeError::Malformed(EapolError::NotKey));
        }
        if self.replay.is_some_and(|last| key.replay <= last) {
            return Err(HandshakeError::Replayed);
        }
        match (key.has(info::PAIRWISE), key.has(info::MIC)) {
            (true, false) => self.message_1(&key, rng),
            (true, true) => self.message_3(&key),
            (false, true) => self.group_message_1(&key),
            (false, false) => Err(HandshakeError::Unexpected),
        }
    }

    fn reply(
        &self,
        ptk: &Ptk,
        bits: u16,
        replay: u64,
        nonce: [u8; NONCE_LEN],
        data: &[u8],
    ) -> Result<Vec<u8>, HandshakeError> {
        let mut frame = KeyFrameSpec {
            info: descriptor_version(self.config.akm) | info::MIC | bits,
            key_len: 0,
            replay,
            nonce,
            rsc: [0; 8],
            data,
        }
        .build()?;
        let tag = mic(self.config.akm, ptk.kck(), &[&frame]);
        crate::eapol::set_mic(&mut frame, &tag);
        Ok(frame)
    }

    fn message_1(&mut self, key: &KeyFrame<'_>, rng: &mut dyn Rng) -> Result<Step, HandshakeError> {
        if key.has(info::INSTALL) || key.has(info::ENCRYPTED) {
            return Err(HandshakeError::Unexpected);
        }
        let reply = match &self.pending {
            Some(pending) if pending.anonce == key.nonce => self.message_2(pending, key.replay)?,
            _ => {
                let mut snonce = [0u8; NONCE_LEN];
                rng.fill(&mut snonce);
                let ptk = derive_ptk(
                    self.config.akm,
                    self.config.pairwise,
                    &self.pmk,
                    &self.config.aa,
                    &self.config.spa,
                    &key.nonce,
                    &snonce,
                )
                .map_err(|_| HandshakeError::Derivation)?;
                let fresh = Keyed {
                    anonce: key.nonce,
                    snonce,
                    ptk,
                };
                let reply = self.message_2(&fresh, key.replay)?;
                self.pending = Some(fresh);
                reply
            }
        };
        self.message_1_answers = self.message_1_answers.saturating_add(1);
        Ok(Step {
            reply: Some(reply),
            ..Step::default()
        })
    }

    fn message_2(&self, keyed: &Keyed, replay: u64) -> Result<Vec<u8>, HandshakeError> {
        self.reply(
            &keyed.ptk,
            info::PAIRWISE,
            replay,
            keyed.snonce,
            &self.config.own_ies,
        )
    }

    fn verify<'a>(&self, keyed: &'a Keyed, key: &KeyFrame<'_>) -> Result<&'a Ptk, HandshakeError> {
        if mic_verifies(self.config.akm, keyed.ptk.kck(), &key.mic_input(), &key.mic) {
            Ok(&keyed.ptk)
        } else {
            Err(HandshakeError::Mic)
        }
    }

    fn message_3(&mut self, key: &KeyFrame<'_>) -> Result<Step, HandshakeError> {
        if !key.has(info::INSTALL | info::SECURE | info::ENCRYPTED) {
            return Err(HandshakeError::Unexpected);
        }
        let fresh = match (&self.pending, &self.current) {
            (Some(pending), _) if pending.anonce == key.nonce => true,
            (_, Some(current)) if current.anonce == key.nonce => false,
            (None, None) => return Err(HandshakeError::Unexpected),
            _ => return Err(HandshakeError::Nonce),
        };
        let keyed = if fresh {
            self.pending.as_ref()
        } else {
            self.current.as_ref()
        };
        let keyed = keyed.ok_or(HandshakeError::Unexpected)?;
        let ptk = self.verify(keyed, key)?;
        if usize::from(key.key_len) != self.config.pairwise.key_len() {
            return Err(HandshakeError::Malformed(EapolError::NotKey));
        }
        let plain = unwrap_key_data(ptk.kek(), key.data).map_err(|_| HandshakeError::Unwrap)?;
        let items = key_data(&plain)?;
        let mut rsnes = items.iter().filter_map(|item| match item {
            KeyDataItem::Element(element) if element.id == ie::id::RSN => Some(*element),
            _ => None,
        });
        if rsnes.next().map(|element| element.raw) != Some(self.config.ap_rsne.as_slice()) {
            return Err(HandshakeError::Downgrade);
        }
        // A second RSNE is the AP's pairwise assignment (802.11-2020
        // §12.7.6.4): the station keeps it only as the cipher it negotiated.
        if let Some(assigned) = rsnes.next() {
            let assigned = Rsne::parse(assigned.body).map_err(|_| HandshakeError::Downgrade)?;
            let keeps_ours = matches!(assigned.pairwise(),
                [suite] if suite.cipher() == Some(self.config.pairwise));
            if !keeps_ours || rsnes.next().is_some() {
                return Err(HandshakeError::Downgrade);
            }
        }
        let mut extensions = items.iter().filter_map(|item| match item {
            KeyDataItem::Element(element) if element.id == ie::id::RSNX => Some(element.raw),
            _ => None,
        });
        if extensions.next() != self.config.ap_rsnxe.as_deref() || extensions.next().is_some() {
            return Err(HandshakeError::Downgrade);
        }
        let groups = self.group_keys(&items, key.rsc)?;
        let wpa3_only = items.iter().any(|item| {
            matches!(item, KeyDataItem::Kde { selector: kde::TRANSITION_DISABLE, data: [bits, ..] }
                if bits & TRANSITION_DISABLE_PERSONAL != 0)
        });
        let reply = self.reply(
            ptk,
            info::PAIRWISE | info::SECURE,
            key.replay,
            [0; NONCE_LEN],
            &[],
        )?;
        let pairwise = fresh
            .then(|| KeyInstall::new(KeyKind::Pairwise, 0, self.config.pairwise, [0; 8], ptk.tk()));
        let authorized = self.current.is_none();
        if fresh {
            self.current = self.pending.take();
        }
        let mut installs = Vec::new();
        installs.extend(pairwise);
        self.replay = Some(key.replay);
        self.adopt(groups, &mut installs);
        Ok(Step {
            reply: Some(reply),
            installs,
            authorized,
            wpa3_only,
        })
    }

    fn group_message_1(&mut self, key: &KeyFrame<'_>) -> Result<Step, HandshakeError> {
        let Some(current) = &self.current else {
            return Err(HandshakeError::Unexpected);
        };
        if !key.has(info::SECURE | info::ENCRYPTED) {
            return Err(HandshakeError::Unexpected);
        }
        let ptk = self.verify(current, key)?;
        let plain = unwrap_key_data(ptk.kek(), key.data).map_err(|_| HandshakeError::Unwrap)?;
        let items = key_data(&plain)?;
        let groups = self.group_keys(&items, key.rsc)?;
        let reply = self.reply(ptk, info::SECURE, key.replay, [0; NONCE_LEN], &[])?;
        self.replay = Some(key.replay);
        let mut installs = Vec::new();
        self.adopt(groups, &mut installs);
        Ok(Step {
            reply: Some(reply),
            installs,
            ..Step::default()
        })
    }

    /// The GTK (required) and IGTK (required when management frames are
    /// protected) the key data carries, as installs not yet adopted.
    fn group_keys(
        &self,
        items: &[KeyDataItem<'_>],
        rsc: [u8; KEY_RSC_LEN],
    ) -> Result<(KeyInstall, Option<KeyInstall>), HandshakeError> {
        let kde_of = |wanted: KdeSelector| {
            items.iter().find_map(|item| match item {
                KeyDataItem::Kde { selector, data } if *selector == wanted => Some(*data),
                _ => None,
            })
        };
        let (index, key) = kde_of(kde::GTK)
            .and_then(|data| gtk_of(data, self.config.group))
            .ok_or(HandshakeError::MissingKey)?;
        let gtk = KeyInstall::new(KeyKind::Group, index, self.config.group, rsc, key);
        let igtk = match self.config.group_mgmt {
            None => None,
            Some(cipher) => {
                let (index, ipn, key) = kde_of(kde::IGTK)
                    .and_then(|data| igtk_of(data, cipher))
                    .ok_or(HandshakeError::MissingKey)?;
                Some(KeyInstall::new(KeyKind::Igtk, index, cipher, ipn, key))
            }
        };
        Ok((gtk, igtk))
    }

    /// Install `groups`' keys that differ from those installed, remembering
    /// them.
    fn adopt(
        &mut self,
        (gtk, igtk): (KeyInstall, Option<KeyInstall>),
        installs: &mut Vec<KeyInstall>,
    ) {
        for (install, slot) in [(Some(gtk), &mut self.gtk), (igtk, &mut self.igtk)] {
            let Some(install) = install else { continue };
            if slot
                .as_ref()
                .is_some_and(|held| held.is(install.index, &install.key[..install.len]))
            {
                continue;
            }
            let mut key = Wiped::<MAX_TK_LEN>::new();
            key.copy_from_slice(&*install.key);
            *slot = Some(Installed {
                index: install.index,
                key,
                len: install.len,
            });
            installs.push(install);
        }
    }
}

#[cfg(test)]
#[path = "supplicant_tests.rs"]
mod tests;
