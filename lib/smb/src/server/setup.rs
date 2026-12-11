//! Negotiation, sign-in, trees and logoff: everything before and around the
//! file operations.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_crypto::ntlm::NtlmKey;
use zeroize::Zeroizing;

use super::{
    error_body, Chain, Environment, Negotiated, Ready, Request, Server, Session, Stage, Step, Tree,
    TreeAccess, Verified, Wait,
};
use crate::crypt::{KeyInputs, PreauthHash, SessionKeys, NONCE_SEED_LEN};
use crate::header::Header;
use crate::negotiate::{
    Capabilities, Cipher, Dialect, NegotiateContext, NegotiateRequest, NegotiateResponse,
    SecurityMode, SigningAlgorithm, SALT_LEN, SHA512,
};
use crate::ntlm::acceptor::{mech_list_mics, Acceptor, Authenticate, Negotiate};
use crate::ntlm::{self, SIGNATURE as NTLMSSP};
use crate::session::{SessionFlags, SessionSetupRequest, SessionSetupResponse};
use crate::spnego::{self, Init, NegState, Reply};
use crate::status::NtStatus;
use crate::tree::{ShareType, TreeConnectRequest, TreeConnectResponse, SHARE_FLAG_ENCRYPT_DATA};
use crate::wire::{filetime_floor, owned, Encoder};
use crate::{Role, SmbError};

/// The access a read-write tree's share grants: everything a file allows.
const READ_WRITE_ACCESS: u32 = 0x001f_01ff;

/// The access a read-only tree's share grants: reading data, attributes,
/// extended attributes and the security descriptor, traversal, and
/// synchronisation.
const READ_ONLY_ACCESS: u32 = 0x0012_00a9;

/// `SMB2_SHAREFLAG_NO_CACHING`, which `IPC$` answers with.
const SHARE_FLAG_NO_CACHING: u32 = 0x0000_0030;

/// The longest share name, in UTF-16 units.
const MAX_SHARE_UNITS: usize = 80;

/// How a session's tokens are wrapped.
#[derive(Debug)]
enum Wrapping {
    /// Not yet known: no leg has arrived.
    Unknown,
    /// SPNEGO, with the client's `MechTypeList` as encoded.
    Spnego(Vec<u8>),
    /// Raw NTLMSSP.
    Raw,
}

/// A sign-in under way.
#[derive(Debug)]
pub(super) struct Setup {
    wrapping: Wrapping,
    acceptor: Option<Acceptor>,
    /// The session's pre-auth hash, for a first sign-in on 3.1.1.
    preauth: Option<PreauthHash>,
    previous: u64,
}

/// Where a sign-in stands between its legs.
#[derive(Debug)]
pub(super) enum Signing {
    /// Waiting for the client's next leg.
    Between(Setup),
    /// A leg is being answered: no other may be taken until it is.
    Answering,
}

/// How a challenge reaches the client.
#[derive(Copy, Clone, Debug)]
enum ChallengeWrap {
    /// As a raw `CHALLENGE_MESSAGE`.
    Raw,
    /// In a SPNEGO reply, naming NTLMSSP when the client's token arrived
    /// optimistically in its first.
    Spnego { name_mechanism: bool },
}

/// A sign-in waiting on the challenge its first leg is answered with.
#[derive(Debug)]
pub(super) struct Challenging {
    session: u64,
    setup: Setup,
    negotiate: Negotiate,
    wrap: ChallengeWrap,
    renewal: bool,
}

/// A sign-in waiting on the kernel's verification.
#[derive(Debug)]
pub(super) struct Verifying {
    session: u64,
    setup: Setup,
    authenticate: Vec<u8>,
    mic: Option<Vec<u8>>,
    renewal: bool,
}

/// What one sign-in leg came to.
enum Leg {
    /// Answer with this token; more legs follow.
    Continue(Vec<u8>),
    /// Answer this `NEGOTIATE_MESSAGE` with a challenge the driver issues.
    Challenge(Negotiate, ChallengeWrap),
    /// Verify this sign-in.
    Verify(super::SignIn, Vec<u8>, Option<Vec<u8>>),
    /// Refuse the sign-in.
    Refuse,
}

impl Setup {
    const fn new(preauth: Option<PreauthHash>, previous: u64) -> Self {
        Self {
            wrapping: Wrapping::Unknown,
            acceptor: None,
            preauth,
            previous,
        }
    }

    /// Act on one leg's security buffer.
    fn leg(&mut self, buffer: &[u8]) -> Result<Leg, SmbError> {
        match (&self.wrapping, &self.acceptor) {
            (Wrapping::Unknown, _) if buffer.starts_with(&NTLMSSP) => {
                self.wrapping = Wrapping::Raw;
                Ok(challenge_for(buffer, ChallengeWrap::Raw))
            }
            (Wrapping::Unknown, _) => {
                let Ok(init) = Init::decode(buffer) else {
                    return Ok(Leg::Refuse);
                };
                if !init.mechanisms.contains(&ntlm::OID) {
                    return Ok(Leg::Refuse);
                }
                self.wrapping = Wrapping::Spnego(owned(init.mech_types)?);
                // The optimistic token is for the client's first mechanism:
                // when that is not NTLMSSP, NTLMSSP is named and its first
                // token awaited.
                let optimistic = init.token.filter(|_| init.mechanisms[0] == ntlm::OID);
                let Some(negotiate) = optimistic else {
                    return Ok(Leg::Continue(spnego::accept(
                        NegState::AcceptIncomplete,
                        Some(ntlm::OID),
                        None,
                        None,
                    )?));
                };
                Ok(challenge_for(
                    negotiate,
                    ChallengeWrap::Spnego {
                        name_mechanism: true,
                    },
                ))
            }
            (Wrapping::Spnego(_), None) => {
                let Some(negotiate) = Reply::decode(buffer).ok().and_then(|reply| reply.token)
                else {
                    return Ok(Leg::Refuse);
                };
                Ok(challenge_for(
                    negotiate,
                    ChallengeWrap::Spnego {
                        name_mechanism: false,
                    },
                ))
            }
            (Wrapping::Raw, None) => Ok(Leg::Refuse),
            (wrapping, Some(acceptor)) => {
                let (authenticate, mic) = if let Wrapping::Raw = wrapping {
                    (buffer, None)
                } else {
                    let Ok(reply) = Reply::decode(buffer) else {
                        return Ok(Leg::Refuse);
                    };
                    // The mechListMIC proves the mechanism list untampered, so a
                    // client that sends none is refused.
                    let (Some(token), Some(mic)) = (reply.token, reply.mic) else {
                        return Ok(Leg::Refuse);
                    };
                    (token, Some(owned(mic)?))
                };
                let Ok(read) = Authenticate::read(authenticate) else {
                    return Ok(Leg::Refuse);
                };
                let sign_in = super::SignIn {
                    user: owned(read.user)?,
                    domain: owned(read.domain)?,
                    server_challenge: acceptor.server_challenge(),
                    proof: read.proof,
                    blob: owned(read.blob)?,
                };
                Ok(Leg::Verify(sign_in, owned(authenticate)?, mic))
            }
        }
    }
}

/// The leg a client's `NEGOTIATE_MESSAGE` comes to: a challenge to ask for,
/// or a refusal of a message no NTLMv2 client sends.
fn challenge_for(negotiate: &[u8], wrap: ChallengeWrap) -> Leg {
    Negotiate::read(negotiate).map_or(Leg::Refuse, |read| Leg::Challenge(read, wrap))
}

impl Server {
    pub(super) fn negotiate(
        &mut self,
        header: &Header,
        message: &[u8],
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        // A second negotiation on one connection is a protocol violation.
        if self.negotiated.is_some() {
            return Err(SmbError::Protocol);
        }
        let request = NegotiateRequest::decode(message)?;
        let Some(dialect) = Dialect::ALL.into_iter().rev().find(|&dialect| {
            dialect >= self.config.floor && request.dialects.contains(&dialect.code())
        }) else {
            return Ok(Step::Respond(NtStatus::NOT_SUPPORTED, error_body()?));
        };
        let chosen = match dialect {
            Dialect::Smb311 => match choose_311(&request.contexts) {
                Ok(chosen) => chosen,
                Err(_) => return Ok(Step::Respond(NtStatus::INVALID_PARAMETER, error_body()?)),
            },
            Dialect::Smb300 | Dialect::Smb302 => request
                .capabilities
                .contains(Capabilities::ENCRYPTION)
                .then_some((Cipher::Aes128Ccm, SigningAlgorithm::AesCmac, false)),
        };
        // Every session is sealed, so a client that cannot seal is refused.
        let Some((cipher, signing, signing_context)) = chosen else {
            return Ok(Step::Respond(NtStatus::NOT_SUPPORTED, error_body()?));
        };
        let mut contexts = Vec::new();
        let capabilities = match dialect {
            Dialect::Smb311 => {
                let mut salt = alloc::vec![0u8; SALT_LEN];
                env.random(&mut salt)?;
                contexts.push(NegotiateContext::PreauthIntegrity {
                    hash_algorithms: alloc::vec![SHA512],
                    salt,
                });
                contexts.push(NegotiateContext::Encryption {
                    ciphers: alloc::vec![cipher.code()],
                });
                if signing_context {
                    contexts.push(NegotiateContext::Signing {
                        algorithms: alloc::vec![signing.code()],
                    });
                }
                Capabilities::LARGE_MTU.with(Capabilities::LEASING)
            }
            Dialect::Smb300 | Dialect::Smb302 => Capabilities::LARGE_MTU
                .with(Capabilities::ENCRYPTION)
                .with(Capabilities::LEASING),
        };
        let response = NegotiateResponse {
            security_mode: SecurityMode::SIGNING_ENABLED.with(SecurityMode::SIGNING_REQUIRED),
            dialect: dialect.code(),
            server_guid: self.config.server_guid,
            capabilities,
            max_transact_size: self.config.max_io,
            max_read_size: self.config.max_io,
            max_write_size: self.config.max_io,
            system_time: filetime_floor(env.now()).unwrap_or(0),
            server_start_time: 0,
            security_buffer: spnego::hints(&[ntlm::OID])?,
            contexts,
        };
        let body = super::behind_header(|enc| response.encode(enc))?;
        let answer = self.response(header, NtStatus::SUCCESS, None, &body)?;
        let mut preauth = PreauthHash::new();
        if dialect == Dialect::Smb311 {
            preauth.update(message);
            preauth.update(&answer);
        }
        self.negotiated = Some(Negotiated {
            dialect,
            cipher,
            signing,
            request,
            response,
            preauth,
        });
        Ok(Step::Message(answer))
    }

    pub(super) fn session_setup(
        &mut self,
        chain: &Chain,
        header: &Header,
        message: &[u8],
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        let Some(negotiated) = &self.negotiated else {
            return Err(SmbError::Protocol);
        };
        let first_preauth =
            (negotiated.dialect == Dialect::Smb311).then(|| negotiated.preauth.clone());
        let request = SessionSetupRequest::decode(message)?;
        if request.binding {
            // One channel per session.
            return Ok(Step::Respond(NtStatus::REQUEST_NOT_ACCEPTED, error_body()?));
        }
        let renewal = chain.sealed.is_some();
        let session_id = if header.session_id == 0 && !renewal {
            if self.sessions.len() >= self.config.limits.sessions {
                return Ok(Step::Respond(
                    NtStatus::INSUFF_SERVER_RESOURCES,
                    error_body()?,
                ));
            }
            let id = self.fresh_session_id(env)?;
            self.sessions
                .try_reserve(1)
                .map_err(|_| SmbError::OutOfMemory)?;
            self.sessions.push(Session {
                id,
                stage: Stage::SigningIn(Signing::Between(Setup::new(
                    first_preauth,
                    request.previous_session_id,
                ))),
            });
            id
        } else {
            header.session_id
        };
        let mut setup = match self.take_setup(session_id, renewal) {
            Ok(setup) => setup,
            Err(status) => return Ok(Step::Respond(status, error_body()?)),
        };
        if let Some(preauth) = &mut setup.preauth {
            preauth.update(message);
        }
        match setup.leg(&request.security_buffer)? {
            Leg::Continue(token) => self.more_processing(header, session_id, setup, renewal, token),
            Leg::Challenge(negotiate, wrap) => Ok(Step::Ask(
                Request::Challenge { token: 0 },
                Wait::Challenge(Challenging {
                    session: session_id,
                    setup,
                    negotiate,
                    wrap,
                    renewal,
                }),
            )),
            Leg::Verify(sign_in, authenticate, mic) => {
                let verifying = Verifying {
                    session: session_id,
                    setup,
                    authenticate,
                    mic,
                    renewal,
                };
                Ok(Step::Ask(
                    Request::Verify {
                        token: 0,
                        session: session_id,
                        sign_in,
                    },
                    Wait::Verify(verifying),
                ))
            }
            Leg::Refuse => {
                self.sign_in_failed(header, session_id, renewal, NtStatus::LOGON_FAILURE)
            }
        }
    }

    /// Answer a sign-in leg with `token`, the sign-in going on.
    fn more_processing(
        &mut self,
        header: &Header,
        session: u64,
        mut setup: Setup,
        renewal: bool,
        token: Vec<u8>,
    ) -> Result<Step, SmbError> {
        let response = SessionSetupResponse {
            session_flags: SessionFlags::default(),
            security_buffer: token,
        };
        let mut reply = *header;
        reply.session_id = session;
        let body = super::behind_header(|enc| response.encode(enc))?;
        let answer = self.response(&reply, NtStatus::MORE_PROCESSING_REQUIRED, None, &body)?;
        if let Some(preauth) = &mut setup.preauth {
            preauth.update(&answer);
        }
        self.put_setup(session, setup, renewal);
        Ok(Step::Message(answer))
    }

    /// The driver issued the challenge a sign-in's first leg waited on.
    pub(super) fn challenged(
        &mut self,
        header: &Header,
        challenging: Challenging,
        server_challenge: [u8; 8],
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        let Challenging {
            session,
            mut setup,
            negotiate,
            wrap,
            renewal,
        } = challenging;
        let filetime = filetime_floor(env.now())?;
        let acceptor = negotiate.challenge(server_challenge, &self.challenge_names(), filetime)?;
        let token = match wrap {
            ChallengeWrap::Raw => owned(acceptor.challenge_message())?,
            ChallengeWrap::Spnego { name_mechanism } => spnego::accept(
                NegState::AcceptIncomplete,
                name_mechanism.then_some(ntlm::OID),
                Some(acceptor.challenge_message()),
                None,
            )?,
        };
        setup.acceptor = Some(acceptor);
        self.more_processing(header, session, setup, renewal, token)
    }

    /// The kernel answered a sign-in.
    pub(super) fn verified(
        &mut self,
        header: &Header,
        verifying: Verifying,
        verified: Result<Verified, NtStatus>,
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        let Verifying {
            session,
            setup,
            authenticate,
            mic,
            renewal,
        } = verifying;
        let verified = match verified {
            Ok(verified) => verified,
            Err(status) => return self.sign_in_failed(header, session, renewal, status),
        };
        let Some(key) = self.conclude(&setup, &authenticate, &verified) else {
            return self.sign_in_failed(header, session, renewal, NtStatus::LOGON_FAILURE);
        };
        let key = Zeroizing::new(key);
        let server_mic = match (&setup.wrapping, &mic) {
            (Wrapping::Spnego(mech_types), Some(mic)) => {
                match mech_list_mics(&key, mech_types, mic) {
                    Ok(server_mic) => Some(server_mic),
                    Err(_) => {
                        return self.sign_in_failed(
                            header,
                            session,
                            renewal,
                            NtStatus::LOGON_FAILURE,
                        );
                    }
                }
            }
            _ => None,
        };
        let token = match server_mic {
            Some(server_mic) => {
                spnego::accept(NegState::AcceptCompleted, None, None, Some(&server_mic))?
            }
            None => Vec::new(),
        };
        let response = SessionSetupResponse {
            session_flags: SessionFlags::ENCRYPT_DATA,
            security_buffer: token,
        };
        let body = super::behind_header(|enc| response.encode(enc))?;
        let mut reply = *header;
        reply.session_id = session;
        if renewal {
            // A renewal proves the same account again; its keys stand.
            let Some(ready) = self
                .ready_mut(session)
                .filter(|ready| ready.uid == verified.uid)
            else {
                return self.sign_in_failed(header, session, renewal, NtStatus::ACCESS_DENIED);
            };
            ready.renewal = None;
            let answer = self.response(&reply, NtStatus::SUCCESS, None, &body)?;
            return Ok(Step::Message(answer));
        }
        self.establish(&reply, setup, &key, verified, &body, env)
    }

    /// A first sign-in verified: its keys derived, its session made ready, and
    /// its success answered signed.
    fn establish(
        &mut self,
        reply: &Header,
        mut setup: Setup,
        key: &NtlmKey,
        mut verified: Verified,
        body: &[u8],
        env: &mut dyn Environment,
    ) -> Result<Step, SmbError> {
        let session = reply.session_id;
        let Some(negotiated) = &self.negotiated else {
            return Err(SmbError::Protocol);
        };
        let preauth = setup.preauth.take().unwrap_or_default();
        let mut nonce_seed = [0u8; NONCE_SEED_LEN];
        env.random(&mut nonce_seed)?;
        let keys = SessionKeys::derive(
            &KeyInputs {
                dialect: negotiated.dialect,
                cipher: negotiated.cipher,
                signing: negotiated.signing,
                session_key: key,
                preauth: &preauth,
            },
            Role::Server,
            &nonce_seed,
        )?;
        let mut answer = self.response(reply, NtStatus::SUCCESS, None, body)?;
        keys.sign(&mut answer)?;
        let uid = verified.uid;
        let ready = Ready {
            uid,
            keys,
            shares: core::mem::take(&mut verified.shares),
            trees: Vec::new(),
            next_tree: 0,
            opens: tairix_collections::HashMap::with_hasher(tairix_hash::BuildFastHash::new()),
            renewal: None,
        };
        let Some(slot) = self.sessions.iter_mut().find(|s| s.id == session) else {
            return Err(SmbError::Protocol);
        };
        slot.stage = Stage::Ready(Box::new(ready));
        self.framer.set_limit(self.signed_in_frame_max());
        self.sign_in_by = None;
        if setup.previous != 0 && setup.previous != session {
            self.requests
                .try_reserve(1)
                .map_err(|_| SmbError::OutOfMemory)?;
            self.requests.push_back(Request::Replaces {
                session,
                previous: setup.previous,
                uid,
            });
        }
        Ok(Step::Message(answer))
    }

    /// The session key a verified sign-in establishes, once the MIC and the
    /// service the client named both hold.
    fn conclude(&self, setup: &Setup, authenticate: &[u8], verified: &Verified) -> Option<NtlmKey> {
        let acceptor = setup.acceptor.as_ref()?;
        let read = Authenticate::read(authenticate).ok()?;
        if let Some(target) = read.target {
            if !super::binds_this_server(target, &self.config.names.targets) {
                return None;
            }
        }
        acceptor.conclude(&read, &verified.session_base_key).ok()
    }

    /// Refuse a sign-in with `status`, ending a first sign-in's session, and
    /// the connection once it has failed too often.
    fn sign_in_failed(
        &mut self,
        header: &Header,
        session: u64,
        renewal: bool,
        status: NtStatus,
    ) -> Result<Step, SmbError> {
        if renewal {
            if let Some(ready) = self.ready_mut(session) {
                ready.renewal = None;
            }
        } else {
            self.sessions.retain(|s| s.id != session);
        }
        self.failed_sign_ins = self.failed_sign_ins.saturating_add(1);
        if self.failed_sign_ins > self.config.limits.failed_sign_ins {
            return Err(SmbError::Status(status));
        }
        let mut reply = *header;
        reply.session_id = session;
        let answer = self.response(&reply, status, None, &error_body()?)?;
        Ok(Step::Message(answer))
    }

    /// A session id unused on this connection, unpredictable to a client.
    fn fresh_session_id(&self, env: &mut dyn Environment) -> Result<u64, SmbError> {
        loop {
            let mut bytes = [0u8; 8];
            env.random(&mut bytes)?;
            let id = u64::from_le_bytes(bytes);
            if id != 0 && id != u64::MAX && self.sessions.iter().all(|s| s.id != id) {
                return Ok(id);
            }
        }
    }

    /// Take the sign-in under way on `session` — a first sign-in's, or a
    /// signed-in session's renewal — to answer one leg of it.
    ///
    /// # Errors
    ///
    /// `STATUS_USER_SESSION_DELETED` for no such sign-in, and
    /// `STATUS_REQUEST_NOT_ACCEPTED` while another of its legs is answered.
    fn take_setup(&mut self, session: u64, renewal: bool) -> Result<Setup, NtStatus> {
        let slot = self
            .sessions
            .iter_mut()
            .find(|s| s.id == session)
            .ok_or(NtStatus::USER_SESSION_DELETED)?;
        let held = match (&mut slot.stage, renewal) {
            (Stage::SigningIn(signing), false) => signing,
            (Stage::Ready(ready), true) => ready
                .renewal
                .get_or_insert_with(|| Signing::Between(Setup::new(None, 0))),
            _ => return Err(NtStatus::USER_SESSION_DELETED),
        };
        match core::mem::replace(held, Signing::Answering) {
            Signing::Between(setup) => Ok(setup),
            Signing::Answering => Err(NtStatus::REQUEST_NOT_ACCEPTED),
        }
    }

    fn put_setup(&mut self, session: u64, setup: Setup, renewal: bool) {
        let Some(slot) = self.sessions.iter_mut().find(|s| s.id == session) else {
            return;
        };
        match (&mut slot.stage, renewal) {
            (Stage::SigningIn(held), false) => *held = Signing::Between(setup),
            (Stage::Ready(ready), true) => ready.renewal = Some(Signing::Between(setup)),
            _ => {}
        }
    }

    pub(super) fn logoff(&mut self, header: &Header) -> Result<Step, SmbError> {
        let session = header.session_id;
        let answer = self.response(header, NtStatus::SUCCESS, None, &super::echo_body()?)?;
        self.send(&[answer], Some(session))?;
        self.end_session(session);
        Ok(Step::Nothing)
    }

    /// End `session`: what waits on it is dropped, and its program told.
    pub(super) fn end_session(&mut self, session: u64) {
        self.sessions.retain(|s| s.id != session);
        let before = self.pending.len();
        let mut chained = 0;
        self.pending.retain(|_, pending| {
            let kept = pending.header.session_id != session;
            chained += usize::from(!kept && pending.chain.is_some());
            kept
        });
        let gone = before - self.pending.len() - chained;
        self.async_waiting = self.async_waiting.saturating_sub(gone);
        self.requests.push_back(Request::SessionClosed { session });
    }

    pub(super) fn tree_connect(
        &mut self,
        header: &Header,
        message: &[u8],
    ) -> Result<Step, SmbError> {
        let Ok(request) = TreeConnectRequest::decode(message) else {
            return Ok(Step::Respond(NtStatus::BAD_NETWORK_NAME, error_body()?));
        };
        let Some(share) = share_of(&request.path) else {
            return Ok(Step::Respond(NtStatus::BAD_NETWORK_NAME, error_body()?));
        };
        let limit = self.config.limits.trees;
        let Some(ready) = self.ready_mut(header.session_id) else {
            return Ok(Step::Respond(NtStatus::USER_SESSION_DELETED, error_body()?));
        };
        if ready.trees.len() >= limit {
            return Ok(Step::Respond(
                NtStatus::INSUFF_SERVER_RESOURCES,
                error_body()?,
            ));
        }
        ready.next_tree = ready.next_tree.wrapping_add(1).max(1);
        let tree = ready.next_tree;
        if same_share(share, "IPC$") {
            ready
                .trees
                .try_reserve(1)
                .map_err(|_| SmbError::OutOfMemory)?;
            ready.trees.push(Tree {
                id: tree,
                share: String::from("IPC$"),
                access: None,
                revoked: false,
            });
            return self.tree_answer(
                header,
                tree,
                ShareType::Pipe,
                SHARE_FLAG_NO_CACHING,
                READ_WRITE_ACCESS,
            );
        }
        // The administrative shares are a Windows server's, never this one's.
        if share.ends_with('$') {
            return Ok(Step::Respond(NtStatus::BAD_NETWORK_NAME, error_body()?));
        }
        let share = String::from(share);
        Ok(Step::Ask(
            Request::Connect {
                token: 0,
                session: header.session_id,
                share: share.clone(),
                tree,
            },
            Wait::Connect { share, tree },
        ))
    }

    /// A tree connect answered.
    pub(super) fn connected(
        &mut self,
        header: &Header,
        share: String,
        tree: u32,
        connected: Result<TreeAccess, NtStatus>,
    ) -> Result<Step, SmbError> {
        let access = match connected {
            Ok(access) => access,
            Err(status) => return Ok(Step::Respond(status, error_body()?)),
        };
        let Some(ready) = self.ready_mut(header.session_id) else {
            return Ok(Step::Nothing);
        };
        ready
            .trees
            .try_reserve(1)
            .map_err(|_| SmbError::OutOfMemory)?;
        ready.trees.push(Tree {
            id: tree,
            share,
            access: Some(access),
            revoked: false,
        });
        let maximal = match access {
            TreeAccess::ReadOnly => READ_ONLY_ACCESS,
            TreeAccess::ReadWrite => READ_WRITE_ACCESS,
        };
        self.tree_answer(
            header,
            tree,
            ShareType::Disk,
            SHARE_FLAG_ENCRYPT_DATA,
            maximal,
        )
    }

    /// A tree connect's success, its header naming the new tree rather than
    /// the one the request addressed.
    fn tree_answer(
        &mut self,
        header: &Header,
        tree: u32,
        share_type: ShareType,
        flags: u32,
        maximal: u32,
    ) -> Result<Step, SmbError> {
        let body = super::behind_header(|enc: &mut Encoder| {
            TreeConnectResponse {
                share_type,
                share_flags: flags,
                capabilities: 0,
                maximal_access: maximal,
            }
            .encode(enc);
        })?;
        let mut answered = *header;
        answered.address = crate::header::Address::Sync { tree_id: tree };
        let message = self.response(&answered, NtStatus::SUCCESS, None, &body)?;
        Ok(Step::Message(message))
    }

    pub(super) fn tree_disconnect(&mut self, header: &Header) -> Result<Step, SmbError> {
        let crate::header::Address::Sync { tree_id } = header.address else {
            return Ok(Step::Respond(NtStatus::INVALID_PARAMETER, error_body()?));
        };
        let session = header.session_id;
        let Some(ready) = self.ready_mut(session) else {
            return Ok(Step::Respond(NtStatus::USER_SESSION_DELETED, error_body()?));
        };
        let Some(at) = ready.trees.iter().position(|tree| tree.id == tree_id) else {
            return Ok(Step::Respond(NtStatus::NETWORK_NAME_DELETED, error_body()?));
        };
        ready.trees.swap_remove(at);
        ready.opens.retain(|_, open| open.tree != tree_id);
        self.requests
            .try_reserve(1)
            .map_err(|_| SmbError::OutOfMemory)?;
        self.requests.push_back(Request::TreeClosed {
            session,
            tree: tree_id,
        });
        Ok(Step::Respond(NtStatus::SUCCESS, super::echo_body()?))
    }
}

/// The cipher and signing algorithm a 3.1.1 request lets the server choose,
/// and whether it sent a signing context to answer; `None` where it offers
/// nothing this server seals with.
///
/// # Errors
///
/// [`SmbError::Malformed`] for a request without exactly one SHA-512
/// pre-auth integrity context, or with a context type twice.
fn choose_311(
    contexts: &[NegotiateContext],
) -> Result<Option<(Cipher, SigningAlgorithm, bool)>, SmbError> {
    let mut preauth = None;
    let mut ciphers = None;
    let mut signing = None;
    for context in contexts {
        let duplicate = match context {
            NegotiateContext::PreauthIntegrity {
                hash_algorithms, ..
            } => preauth.replace(hash_algorithms.as_slice()).is_some(),
            NegotiateContext::Encryption { ciphers: offered } => {
                ciphers.replace(offered.as_slice()).is_some()
            }
            NegotiateContext::Signing { algorithms } => {
                signing.replace(algorithms.as_slice()).is_some()
            }
            NegotiateContext::NetName(_) | NegotiateContext::Other { .. } => false,
        };
        if duplicate {
            return Err(SmbError::Malformed);
        }
    }
    if !preauth.is_some_and(|hashes| hashes.contains(&SHA512)) {
        return Err(SmbError::Malformed);
    }
    let Some(cipher) = Cipher::PREFERENCE
        .into_iter()
        .find(|cipher| ciphers.is_some_and(|offered| offered.contains(&cipher.code())))
    else {
        return Ok(None);
    };
    let algorithm = SigningAlgorithm::PREFERENCE
        .into_iter()
        .find(|algorithm| signing.is_some_and(|offered| offered.contains(&algorithm.code())))
        .unwrap_or(SigningAlgorithm::AesCmac);
    Ok(Some((cipher, algorithm, signing.is_some())))
}

/// The share a tree connect's `\\server\share` path names.
fn share_of(path: &str) -> Option<&str> {
    let (_, share) = path.strip_prefix(r"\\")?.split_once('\\')?;
    let units = share.encode_utf16().count();
    ((1..=MAX_SHARE_UNITS).contains(&units) && !share.contains('\\')).then_some(share)
}

/// Whether two share names are one, compared as an SMB server compares them.
pub(super) fn same_share(a: &str, b: &str) -> bool {
    tairix_unicode::eq_ignoring_case_bmp(a, b)
}
