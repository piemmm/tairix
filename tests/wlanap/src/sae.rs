//! SAE's responder, as an AP runs it: it answers a station's commit with its
//! own commit and confirm, and accepts the station's confirm. Hooks demand an
//! anti-clogging token or refuse the group.

use alloc::vec::Vec;

use tairix_crypto::sae::{
    commit, confirm, derive_keys, shared_secret, Commit, CommitSecret, PeerCommit, Pt, Pwe,
    SaeKeys, SAE_GROUP,
};
use tairix_wlan::ie::{self, ext};
use tairix_wlan::sae::{
    read_commit, read_confirm, read_header, write_commit, write_confirm, AUTH_ALGORITHM_SAE,
    SEQ_COMMIT, SEQ_CONFIRM,
};
use tairix_wlan::status::{
    ANTI_CLOGGING_TOKEN_REQUIRED, FINITE_CYCLIC_GROUP_NOT_SUPPORTED, SAE_HASH_TO_ELEMENT, SUCCESS,
};
use tairix_wlan::{MacAddress, Rng};

/// Why the responder refused a body.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ResponderError {
    /// A body that does not parse, or out of turn.
    Malformed,
    /// The station's confirm did not verify: its password is not the AP's.
    Confirm,
}

/// One station's SAE exchange, AP side.
pub struct Responder {
    h2e: bool,
    pwe: Pwe,
    secret: CommitSecret,
    commit: Commit,
    demand: Option<Vec<u8>>,
    refuse_group: bool,
    keys: Option<(SaeKeys, [u8; 32], [u8; 64])>,
    accepted: bool,
}

impl Responder {
    /// A responder for the AP `ap` and the station `sta` on the network named
    /// `ssid` with `password`.
    ///
    /// # Panics
    ///
    /// On test inputs SAE refuses: an empty password.
    pub fn new(
        ap: &MacAddress,
        sta: &MacAddress,
        ssid: &[u8],
        password: &[u8],
        h2e: bool,
        rng: &mut dyn Rng,
    ) -> Self {
        let pwe = if h2e {
            Pt::derive(ssid, password, None)
                .and_then(|pt| pt.pwe(ap.as_octets(), sta.as_octets()))
                .expect("a test password derives a PT")
        } else {
            let stub = alloc::vec![0x5au8; password.len()];
            Pwe::hunt_and_peck(ap.as_octets(), sta.as_octets(), password, &stub)
                .expect("a test password derives a PWE")
        };
        let (secret, commit) = loop {
            let mut rand = [0u8; 32];
            let mut mask = [0u8; 32];
            rng.fill(&mut rand);
            rng.fill(&mut mask);
            if let Ok(drawn) = commit(&pwe, &rand, &mask) {
                break drawn;
            }
        };
        Self {
            h2e,
            pwe,
            secret,
            commit,
            demand: None,
            refuse_group: false,
            keys: None,
            accepted: false,
        }
    }

    /// Demand `token` before answering a commit.
    #[must_use]
    pub fn demanding_token(mut self, token: Vec<u8>) -> Self {
        self.demand = Some(token);
        self
    }

    /// Refuse group 19.
    #[must_use]
    pub fn refusing_group(mut self) -> Self {
        self.refuse_group = true;
        self
    }

    /// Whether the station's confirm has verified.
    #[must_use]
    pub const fn accepted(&self) -> bool {
        self.accepted
    }

    /// The PMK both ends now hold.
    #[must_use]
    pub fn pmk(&self) -> Option<[u8; 32]> {
        self.keys
            .as_ref()
            .filter(|_| self.accepted)
            .map(|(keys, ..)| *keys.pmk())
    }

    /// The PMKID naming that PMK.
    #[must_use]
    pub fn pmkid(&self) -> Option<[u8; 16]> {
        self.keys
            .as_ref()
            .filter(|_| self.accepted)
            .map(|(keys, ..)| *keys.pmkid())
    }

    fn status_body(&self, status: u16, token: Option<&[u8]>) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&AUTH_ALGORITHM_SAE.to_le_bytes());
        body.extend_from_slice(&SEQ_COMMIT.to_le_bytes());
        body.extend_from_slice(&status.to_le_bytes());
        body.extend_from_slice(&SAE_GROUP.to_le_bytes());
        match (self.h2e, token) {
            (true, Some(token)) => {
                let _ = ie::push_ext(&mut body, ext::ANTI_CLOGGING_TOKEN, token);
            }
            (false, Some(token)) => body.extend_from_slice(token),
            (_, None) => {}
        }
        body
    }

    /// Take the station's body, answering the bodies to send back.
    ///
    /// # Errors
    ///
    /// [`ResponderError`] for a body refused.
    pub fn on_frame(&mut self, body: &[u8]) -> Result<Vec<Vec<u8>>, ResponderError> {
        let (seq, status, rest) = read_header(body).map_err(|_| ResponderError::Malformed)?;
        match seq {
            SEQ_COMMIT => {
                if self.refuse_group {
                    return Ok(alloc::vec![
                        self.status_body(FINITE_CYCLIC_GROUP_NOT_SUPPORTED, None)
                    ]);
                }
                let expected = if self.h2e {
                    SAE_HASH_TO_ELEMENT
                } else {
                    SUCCESS
                };
                if status != expected {
                    return Err(ResponderError::Malformed);
                }
                let frame = read_commit(self.h2e, rest).map_err(|_| ResponderError::Malformed)?;
                if let Some(demand) = &self.demand {
                    if frame.token != Some(demand.as_slice()) {
                        return Ok(alloc::vec![
                            self.status_body(ANTI_CLOGGING_TOKEN_REQUIRED, Some(demand))
                        ]);
                    }
                }
                let peer = PeerCommit::validate(&frame.scalar, &frame.element)
                    .map_err(|_| ResponderError::Malformed)?;
                let k = shared_secret(&self.secret, &self.pwe, &peer)
                    .map_err(|_| ResponderError::Malformed)?;
                let keys = derive_keys(&k, &self.commit, &peer, &[])
                    .map_err(|_| ResponderError::Malformed)?;
                let tag = confirm(
                    keys.kck(),
                    1,
                    &self.commit.scalar,
                    &self.commit.element,
                    &frame.scalar,
                    &frame.element,
                );
                let answers = alloc::vec![
                    write_commit(self.h2e, None, &self.commit.scalar, &self.commit.element),
                    write_confirm(1, &tag),
                ];
                self.keys = Some((keys, frame.scalar, frame.element));
                Ok(answers)
            }
            SEQ_CONFIRM => {
                let (keys, sta_scalar, sta_element) =
                    self.keys.as_ref().ok_or(ResponderError::Malformed)?;
                let (send_confirm, tag) =
                    read_confirm(rest).map_err(|_| ResponderError::Malformed)?;
                let expected = confirm(
                    keys.kck(),
                    send_confirm,
                    sta_scalar,
                    sta_element,
                    &self.commit.scalar,
                    &self.commit.element,
                );
                if !tairix_crypto::ct_eq(&expected, &tag) {
                    return Err(ResponderError::Confirm);
                }
                self.accepted = true;
                Ok(Vec::new())
            }
            _ => Err(ResponderError::Malformed),
        }
    }
}
