//! SAE's protocol (802.11-2020 §12.4): the commit and confirm a station
//! exchanges as authentication frames around `tairix_crypto::sae`'s group
//! arithmetic, and the PMKSA cache that lets a later association skip it.
//!
//! The bodies here are the authentication frame's body — algorithm,
//! transaction, status and SAE's fields — which a radio wraps in its
//! management header. Every body from the AP is parsed totally; a commit
//! reflecting the station's own back is discarded, a group other than 19 ends
//! the attempt, and the confirm is checked in constant time.

use alloc::vec::Vec;

use tairix_abi::time::{NANOS_PER_MILLI, NANOS_PER_SEC_U64};
use tairix_abi::wlan::NetworkKey;
use tairix_abi::wlan::PMKID_LEN;
use tairix_crypto::ieee80211::PMK_LEN;
use tairix_crypto::sae::{
    commit, confirm, derive_keys, shared_secret, Commit, CommitSecret, PeerCommit, Pt, Pwe,
    SaeKeys, SAE_CONFIRM_LEN, SAE_ELEMENT_LEN, SAE_GROUP, SAE_SCALAR_LEN,
};
use tairix_util::secret::{Wiped, WipedBuf};

use crate::ie::{self, ext};
use crate::status::{
    ANTI_CLOGGING_TOKEN_REQUIRED, FINITE_CYCLIC_GROUP_NOT_SUPPORTED, SAE_HASH_TO_ELEMENT, SUCCESS,
};
use crate::{MacAddress, Rng};

/// The authentication algorithm number of SAE.
pub const AUTH_ALGORITHM_SAE: u16 = 3;
/// The transaction number of a commit.
pub const SEQ_COMMIT: u16 = 1;
/// The transaction number of a confirm.
pub const SEQ_CONFIRM: u16 = 2;
/// The longest anti-clogging token taken from an AP: a fixed validation
/// bound, well above the 32 octets APs use.
pub const MAX_TOKEN: usize = 256;
/// Frames one exchange sends past its first before it gives up
/// (dot11RSNASAESync).
pub const MAX_SYNC: u8 = 5;
/// How long the station waits for an answer before retransmitting.
pub const RETRANSMIT_NS: u64 = 300 * NANOS_PER_MILLI;
/// Draws a commit may take before its draws are deemed broken; each fails
/// with probability below 2⁻³¹.
const COMMIT_DRAWS: usize = 8;

/// How the station derives its password element.
#[derive(Copy, Clone)]
pub enum Credential<'a> {
    /// Hunting-and-pecking from the password.
    HuntAndPeck {
        /// The password.
        password: &'a [u8],
    },
    /// Hash-to-element from the network's cached `PT`.
    HashToElement {
        /// The network's `PT`.
        pt: &'a Pt,
    },
}

/// Why an SAE exchange ended without a PMK.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SaeFailure {
    /// A body that does not parse.
    Malformed,
    /// The AP does not support group 19.
    UnsupportedGroup,
    /// The AP refused with this status code.
    Refused(u16),
    /// The AP's confirm did not verify: its password is not this one.
    Confirm,
    /// No answer after [`MAX_SYNC`] retransmissions.
    Retries,
    /// The group arithmetic refused: a broken draw or an AP's values forcing
    /// the identity.
    Crypto,
}

/// A PMK an exchange yielded, with the PMKID naming it.
pub struct Accepted {
    /// The PMK.
    pub pmk: Wiped<PMK_LEN>,
    /// The PMKID.
    pub pmkid: [u8; PMKID_LEN],
}

impl core::fmt::Debug for Accepted {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Accepted(..)")
    }
}

/// What a body from the AP leads to.
#[derive(Debug)]
pub enum Step {
    /// Send this body.
    Send(Vec<u8>),
    /// The exchange succeeded.
    Accepted(Accepted),
    /// Nothing to do: a reflected or out-of-turn body, discarded.
    Wait,
}

enum State {
    Committed,
    Confirmed {
        keys: SaeKeys,
        peer_scalar: [u8; SAE_SCALAR_LEN],
        peer_element: [u8; SAE_ELEMENT_LEN],
        send_confirm: u16,
    },
    Accepted,
}

/// A station's SAE exchange with one AP.
pub struct Initiator {
    h2e: bool,
    pwe: Pwe,
    secret: CommitSecret,
    commit: Commit,
    token: Option<Vec<u8>>,
    state: State,
    sync: u8,
    last: Vec<u8>,
}

/// The transaction, status and remainder of an SAE body.
///
/// # Errors
///
/// [`SaeFailure::Malformed`] for a body too short or not SAE's.
pub fn read_header(body: &[u8]) -> Result<(u16, u16, &[u8]), SaeFailure> {
    let [a0, a1, s0, s1, t0, t1, rest @ ..] = body else {
        return Err(SaeFailure::Malformed);
    };
    if u16::from_le_bytes([*a0, *a1]) != AUTH_ALGORITHM_SAE {
        return Err(SaeFailure::Malformed);
    }
    Ok((
        u16::from_le_bytes([*s0, *s1]),
        u16::from_le_bytes([*t0, *t1]),
        rest,
    ))
}

fn group_of(rest: &[u8]) -> Result<&[u8], SaeFailure> {
    let [g0, g1, rest @ ..] = rest else {
        return Err(SaeFailure::Malformed);
    };
    if u16::from_le_bytes([*g0, *g1]) != SAE_GROUP {
        return Err(SaeFailure::UnsupportedGroup);
    }
    Ok(rest)
}

/// The elements of a hash-to-element body: its token container's token and
/// its raw rejected-groups list, each at most once.
#[derive(Default)]
struct H2eElements<'a> {
    token: Option<&'a [u8]>,
    rejected: Option<&'a [u8]>,
}

fn h2e_elements(elements: &[u8]) -> Result<H2eElements<'_>, SaeFailure> {
    let mut out = H2eElements::default();
    for element in ie::elements(elements) {
        let element = element.map_err(|_| SaeFailure::Malformed)?;
        let slot = match element.ext {
            Some(ext::ANTI_CLOGGING_TOKEN) => &mut out.token,
            Some(ext::REJECTED_GROUPS) => {
                if element.body.is_empty() || element.body.len() % 2 != 0 {
                    return Err(SaeFailure::Malformed);
                }
                &mut out.rejected
            }
            _ => continue,
        };
        if slot.replace(element.body).is_some() {
            return Err(SaeFailure::Malformed);
        }
    }
    Ok(out)
}

/// A commit's fields.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CommitFrame<'a> {
    /// The anti-clogging token it echoes.
    pub token: Option<&'a [u8]>,
    /// The scalar.
    pub scalar: [u8; SAE_SCALAR_LEN],
    /// The element.
    pub element: [u8; SAE_ELEMENT_LEN],
    /// A hash-to-element commit's rejected-groups list, raw.
    pub rejected: Option<&'a [u8]>,
}

/// Write a commit body: hash-to-element's status and token container, or
/// hunting-and-pecking's bare token before the scalar.
#[must_use]
pub fn write_commit(
    h2e: bool,
    token: Option<&[u8]>,
    scalar: &[u8; SAE_SCALAR_LEN],
    element: &[u8; SAE_ELEMENT_LEN],
) -> Vec<u8> {
    let mut body =
        Vec::with_capacity(8 + SAE_SCALAR_LEN + SAE_ELEMENT_LEN + token.map_or(0, |t| t.len() + 3));
    body.extend_from_slice(&AUTH_ALGORITHM_SAE.to_le_bytes());
    body.extend_from_slice(&SEQ_COMMIT.to_le_bytes());
    let status = if h2e { SAE_HASH_TO_ELEMENT } else { SUCCESS };
    body.extend_from_slice(&status.to_le_bytes());
    body.extend_from_slice(&SAE_GROUP.to_le_bytes());
    if let (false, Some(token)) = (h2e, token) {
        body.extend_from_slice(token);
    }
    body.extend_from_slice(scalar);
    body.extend_from_slice(element);
    if let (true, Some(token)) = (h2e, token) {
        // A token is at most MAX_TOKEN octets, inside an element's body.
        let _ = ie::push_ext(&mut body, ext::ANTI_CLOGGING_TOKEN, token);
    }
    body
}

/// Read a commit's fields from what follows its status. A
/// hunting-and-pecking commit's token is whatever lies between its group and
/// its scalar, which only the frame's length tells; such a commit carries no
/// element after its own.
///
/// # Errors
///
/// [`SaeFailure::UnsupportedGroup`] for a group other than 19, and
/// [`SaeFailure::Malformed`] for fields cut short, a token past
/// [`MAX_TOKEN`], elements that do not walk, or a token container or
/// rejected-groups list given twice.
pub fn read_commit(h2e: bool, rest: &[u8]) -> Result<CommitFrame<'_>, SaeFailure> {
    let after_group = group_of(rest)?;
    let fixed = SAE_SCALAR_LEN + SAE_ELEMENT_LEN;
    let (token, fields) = if h2e {
        (None, after_group)
    } else {
        let token_len = after_group
            .len()
            .checked_sub(fixed)
            .ok_or(SaeFailure::Malformed)?;
        let (token, fields) = after_group.split_at(token_len);
        (Some(token).filter(|token| !token.is_empty()), fields)
    };
    let (scalar, after_scalar) = fields
        .split_at_checked(SAE_SCALAR_LEN)
        .ok_or(SaeFailure::Malformed)?;
    let (element, elements) = after_scalar
        .split_at_checked(SAE_ELEMENT_LEN)
        .ok_or(SaeFailure::Malformed)?;
    let (token, rejected) = if h2e {
        let found = h2e_elements(elements)?;
        (found.token, found.rejected)
    } else {
        (token, None)
    };
    if token.is_some_and(|token| token.len() > MAX_TOKEN) {
        return Err(SaeFailure::Malformed);
    }
    Ok(CommitFrame {
        token,
        scalar: scalar.try_into().map_err(|_| SaeFailure::Malformed)?,
        element: element.try_into().map_err(|_| SaeFailure::Malformed)?,
        rejected,
    })
}

/// Write a confirm body.
#[must_use]
pub fn write_confirm(send_confirm: u16, tag: &[u8; SAE_CONFIRM_LEN]) -> Vec<u8> {
    let mut body = Vec::with_capacity(8 + tag.len());
    body.extend_from_slice(&AUTH_ALGORITHM_SAE.to_le_bytes());
    body.extend_from_slice(&SEQ_CONFIRM.to_le_bytes());
    body.extend_from_slice(&SUCCESS.to_le_bytes());
    body.extend_from_slice(&send_confirm.to_le_bytes());
    body.extend_from_slice(tag);
    body
}

/// Read a confirm's send-confirm counter and tag from what follows its
/// status.
///
/// # Errors
///
/// [`SaeFailure::Malformed`] for a body of the wrong length.
pub fn read_confirm(rest: &[u8]) -> Result<(u16, [u8; SAE_CONFIRM_LEN]), SaeFailure> {
    let [c0, c1, tag @ ..] = rest else {
        return Err(SaeFailure::Malformed);
    };
    Ok((
        u16::from_le_bytes([*c0, *c1]),
        tag.try_into().map_err(|_| SaeFailure::Malformed)?,
    ))
}

impl Initiator {
    /// Begin an exchange between `own` and `peer`, answering the first commit
    /// to send.
    ///
    /// # Errors
    ///
    /// [`SaeFailure::Crypto`] when no element or commit can be derived.
    pub fn start(
        own: &MacAddress,
        peer: &MacAddress,
        credential: Credential<'_>,
        rng: &mut dyn Rng,
    ) -> Result<(Self, Vec<u8>), SaeFailure> {
        let (pwe, h2e) = match credential {
            Credential::HuntAndPeck { password } => {
                let mut stub = WipedBuf::new(alloc::vec![0u8; password.len()]);
                rng.fill(&mut stub);
                let pwe = Pwe::hunt_and_peck(own.as_octets(), peer.as_octets(), password, &stub)
                    .map_err(|_| SaeFailure::Crypto)?;
                (pwe, false)
            }
            Credential::HashToElement { pt } => (
                pt.pwe(own.as_octets(), peer.as_octets())
                    .map_err(|_| SaeFailure::Crypto)?,
                true,
            ),
        };
        let (secret, commit) = draw_commit(&pwe, rng)?;
        let mut initiator = Self {
            h2e,
            pwe,
            secret,
            commit,
            token: None,
            state: State::Committed,
            sync: 0,
            last: Vec::new(),
        };
        initiator.last = initiator.commit_body();
        let body = initiator.last.clone();
        Ok((initiator, body))
    }

    /// Whether the station has sent its confirm: the AP accepted its commit,
    /// so an exchange that fails from here failed on the password.
    #[must_use]
    pub const fn confirmed(&self) -> bool {
        !matches!(self.state, State::Committed)
    }

    fn commit_body(&self) -> Vec<u8> {
        write_commit(
            self.h2e,
            self.token.as_deref(),
            &self.commit.scalar,
            &self.commit.element,
        )
    }

    /// Take a body from the AP.
    ///
    /// # Errors
    ///
    /// [`SaeFailure`] when the exchange has failed for good.
    pub fn on_frame(&mut self, body: &[u8]) -> Result<Step, SaeFailure> {
        let (seq, status, rest) = read_header(body)?;
        match (seq, status) {
            (SEQ_COMMIT, ANTI_CLOGGING_TOKEN_REQUIRED) => self.take_token(rest),
            (SEQ_COMMIT, FINITE_CYCLIC_GROUP_NOT_SUPPORTED) => Err(SaeFailure::UnsupportedGroup),
            (SEQ_COMMIT, SUCCESS | SAE_HASH_TO_ELEMENT) => {
                if (status == SAE_HASH_TO_ELEMENT) != self.h2e {
                    return Err(SaeFailure::Malformed);
                }
                self.peer_commit(rest)
            }
            (SEQ_CONFIRM, SUCCESS) => self.peer_confirm(rest),
            (SEQ_COMMIT | SEQ_CONFIRM, refused) => Err(SaeFailure::Refused(refused)),
            _ => Err(SaeFailure::Malformed),
        }
    }

    fn take_token(&mut self, rest: &[u8]) -> Result<Step, SaeFailure> {
        if !matches!(self.state, State::Committed) {
            return Ok(Step::Wait);
        }
        let after_group = group_of(rest)?;
        let token = if self.h2e {
            h2e_elements(after_group)?
                .token
                .ok_or(SaeFailure::Malformed)?
        } else {
            after_group
        };
        if token.is_empty() || token.len() > MAX_TOKEN {
            return Err(SaeFailure::Malformed);
        }
        self.token = Some(token.to_vec());
        self.last = self.commit_body();
        Ok(Step::Send(self.last.clone()))
    }

    fn peer_commit(&mut self, rest: &[u8]) -> Result<Step, SaeFailure> {
        let frame = read_commit(self.h2e, rest)?;
        let (peer_scalar, peer_element) = (frame.scalar, frame.element);
        if peer_scalar == self.commit.scalar && peer_element == self.commit.element {
            return Ok(Step::Wait);
        }
        match &mut self.state {
            State::Committed => {}
            State::Confirmed {
                keys,
                peer_scalar: confirmed_scalar,
                peer_element: confirmed_element,
                send_confirm,
            } => {
                if peer_scalar != *confirmed_scalar || peer_element != *confirmed_element {
                    return Ok(Step::Wait);
                }
                if self.sync >= MAX_SYNC {
                    return Err(SaeFailure::Retries);
                }
                self.sync += 1;
                *send_confirm = send_confirm.wrapping_add(1);
                let body = Self::confirm_with(
                    &self.commit,
                    keys,
                    confirmed_scalar,
                    confirmed_element,
                    *send_confirm,
                );
                self.last.clone_from(&body);
                return Ok(Step::Send(body));
            }
            State::Accepted => return Ok(Step::Wait),
        }
        let salt = frame.rejected.unwrap_or_default();
        let peer =
            PeerCommit::validate(&peer_scalar, &peer_element).map_err(|_| SaeFailure::Malformed)?;
        let k = shared_secret(&self.secret, &self.pwe, &peer).map_err(|_| SaeFailure::Crypto)?;
        let keys = derive_keys(&k, &self.commit, &peer, salt).map_err(|_| SaeFailure::Crypto)?;
        let body = Self::confirm_with(&self.commit, &keys, &peer_scalar, &peer_element, 1);
        self.state = State::Confirmed {
            keys,
            peer_scalar,
            peer_element,
            send_confirm: 1,
        };
        self.sync = 0;
        self.last.clone_from(&body);
        Ok(Step::Send(body))
    }

    fn confirm_with(
        commit: &Commit,
        keys: &SaeKeys,
        peer_scalar: &[u8; SAE_SCALAR_LEN],
        peer_element: &[u8; SAE_ELEMENT_LEN],
        send_confirm: u16,
    ) -> Vec<u8> {
        let tag = confirm(
            keys.kck(),
            send_confirm,
            &commit.scalar,
            &commit.element,
            peer_scalar,
            peer_element,
        );
        write_confirm(send_confirm, &tag)
    }

    fn peer_confirm(&mut self, rest: &[u8]) -> Result<Step, SaeFailure> {
        let State::Confirmed {
            keys,
            peer_scalar,
            peer_element,
            ..
        } = &self.state
        else {
            return Ok(Step::Wait);
        };
        let (peer_send_confirm, received) = read_confirm(rest)?;
        let expected = confirm(
            keys.kck(),
            peer_send_confirm,
            peer_scalar,
            peer_element,
            &self.commit.scalar,
            &self.commit.element,
        );
        if !tairix_crypto::ct_eq(&expected, &received) {
            return Err(SaeFailure::Confirm);
        }
        let mut pmk = Wiped::<PMK_LEN>::new();
        pmk.copy_from_slice(keys.pmk());
        let pmkid = *keys.pmkid();
        self.state = State::Accepted;
        Ok(Step::Accepted(Accepted { pmk, pmkid }))
    }

    /// The last body sent, again, after an answer did not come within
    /// [`RETRANSMIT_NS`]; a confirm goes with its send-confirm counter
    /// advanced.
    ///
    /// # Errors
    ///
    /// [`SaeFailure::Retries`] once [`MAX_SYNC`] retransmissions have gone.
    pub fn retransmit(&mut self) -> Result<Vec<u8>, SaeFailure> {
        if self.sync >= MAX_SYNC {
            return Err(SaeFailure::Retries);
        }
        self.sync += 1;
        if let State::Confirmed {
            keys,
            peer_scalar,
            peer_element,
            send_confirm,
        } = &mut self.state
        {
            *send_confirm = send_confirm.wrapping_add(1);
            self.last =
                Self::confirm_with(&self.commit, keys, peer_scalar, peer_element, *send_confirm);
        }
        Ok(self.last.clone())
    }
}

fn draw_commit(pwe: &Pwe, rng: &mut dyn Rng) -> Result<(CommitSecret, Commit), SaeFailure> {
    let mut rand = Wiped::<SAE_SCALAR_LEN>::new();
    let mut mask = Wiped::<SAE_SCALAR_LEN>::new();
    for _ in 0..COMMIT_DRAWS {
        rng.fill(&mut *rand);
        rng.fill(&mut *mask);
        if let Ok(drawn) = commit(pwe, &rand, &mask) {
            return Ok(drawn);
        }
    }
    Err(SaeFailure::Crypto)
}

/// PMKSAs the cache holds: a fixed bound, the oldest evicted first.
pub const PMKSA_MAX: usize = 32;

/// How long a cached PMK is offered (dot11RSNAConfigPMKLifetime, 12 hours).
pub const PMK_LIFETIME_NS: u64 = 43_200 * NANOS_PER_SEC_U64;

struct PmksaEntry {
    bssid: MacAddress,
    network: NetworkKey,
    pmk: Wiped<PMK_LEN>,
    pmkid: [u8; PMKID_LEN],
    expires_ns: u64,
}

/// The PMKs SAE exchanges yielded, offered by PMKID in later associations to
/// the same BSS.
#[derive(Default)]
pub struct PmksaCache {
    entries: Vec<PmksaEntry>,
}

impl PmksaCache {
    /// Remember `accepted` for `bssid` of `network` from `now`.
    pub fn insert(
        &mut self,
        bssid: MacAddress,
        network: NetworkKey,
        accepted: &Accepted,
        now_ns: u64,
    ) {
        self.entries.retain(|entry| entry.bssid != bssid);
        if self.entries.len() == PMKSA_MAX {
            self.entries.remove(0);
        }
        let mut pmk = Wiped::new();
        pmk.copy_from_slice(&*accepted.pmk);
        self.entries.push(PmksaEntry {
            bssid,
            network,
            pmk,
            pmkid: accepted.pmkid,
            expires_ns: now_ns.saturating_add(PMK_LIFETIME_NS),
        });
    }

    /// The PMK and PMKID cached for `bssid` of `network`, if live at `now`.
    #[must_use]
    pub fn find(
        &self,
        bssid: &MacAddress,
        network: &NetworkKey,
        now_ns: u64,
    ) -> Option<(&[u8; PMK_LEN], &[u8; PMKID_LEN])> {
        self.entries
            .iter()
            .find(|entry| {
                entry.bssid == *bssid && entry.network == *network && entry.expires_ns > now_ns
            })
            .map(|entry| (&*entry.pmk, &entry.pmkid))
    }

    /// Forget what is cached for `bssid`: the AP refused its PMKID.
    pub fn remove(&mut self, bssid: &MacAddress) {
        self.entries.retain(|entry| entry.bssid != *bssid);
    }

    /// Forget everything cached for `network`: forgotten, or its passphrase
    /// changed.
    pub fn forget(&mut self, network: &NetworkKey) {
        self.entries.retain(|entry| entry.network != *network);
    }

    /// Drop the entries expired by `now`.
    pub fn expire(&mut self, now_ns: u64) {
        self.entries.retain(|entry| entry.expires_ns > now_ns);
    }
}

#[cfg(test)]
#[path = "sae_tests.rs"]
mod tests;
