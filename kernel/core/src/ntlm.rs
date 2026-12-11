//! The kernel's part in SMB sign-in (`plans/SHARING.md` §2): the NT-hash
//! store read at unlock, and the verifier `ntlm_verify` asks.
//!
//! The account engine ([`crate::useradmin`]) owns the persisted
//! [`NtlmStore`] beside the user and group databases. What a verification
//! reads is [`NtlmVerifier`]: the store's accounts joined to their
//! identities and metered one by one, behind a lock no disk write is ever
//! made under, so a sign-in never waits on a commit.

use alloc::vec::Vec;

use tairix_abi::account::{MAX_SUPPLEMENTARY_GIDS, MAX_USERNAME_LEN};
use tairix_abi::driver::filesystem::{FilesystemRead, FilesystemSecurity};
use tairix_abi::ntlm::{NtlmVerified, NtlmVerifyRequest, NTLM_DOMAIN_MAX, NTLM_USER_MAX};
use tairix_abi::time::NANOS_PER_SEC_U64;
use tairix_abi::Errno;
use tairix_crypto::ntlm::{ntlmv2_verify, NtHash};
use tairix_log::{Field, FieldValue, Level, Sink};
use tairix_sync::SpinLock;
use tairix_users::{
    cooldown_secs, AccountState, NtlmStanding, NtlmStore, SecurityFile, UsersDb, MAX_NTLM_LEN,
};
use tairix_util::fmt::{format_u64, format_usize};
use tairix_util::secret::wipe;
use zeroize::Zeroize;

use crate::audit::{emit, AuditEvent};
use crate::fs::{read_bootstrap_file, BootstrapFile};

/// The store as the boot reads it.
pub const NTLM_STORE: BootstrapFile = BootstrapFile {
    path: SecurityFile::Ntlm.path(),
    max_len: MAX_NTLM_LEN,
};

/// The store the unlock read, and whether the volume holds exactly it.
#[derive(Debug)]
pub struct LoadedNtlm {
    /// The store read, or an empty one where it was refused.
    pub store: NtlmStore,
    /// `false` where the volume holds something other than `store`: the
    /// engine writes `store` before the first commit that relies on it.
    pub settled: bool,
}

impl LoadedNtlm {
    /// No store read: every account's sign-in off, and the volume's store to
    /// be rewritten as the empty one.
    #[must_use]
    pub const fn unread() -> Self {
        Self {
            store: NtlmStore::new(),
            settled: false,
        }
    }
}

/// Read `/System/Security/Ntlm` off the mounted root volume.
///
/// Never fails the unlock: a store that cannot be read or parsed, or one
/// holding any account on a root that is not `protected`, is refused and
/// audited, every account's sign-in starts off, and the volume's store is
/// rewritten empty. An unencrypted disk never keeps an NT hash.
pub fn load_ntlm_store<F>(fs: &mut F, protected: bool, audit: &dyn Sink) -> LoadedNtlm
where
    F: FilesystemRead + FilesystemSecurity + ?Sized,
{
    let Ok(mut bytes) = read_bootstrap_file(fs, NTLM_STORE) else {
        refuse(audit, "unreadable");
        return LoadedNtlm::unread();
    };
    let parsed = NtlmStore::parse(&bytes);
    wipe(&mut bytes);
    match parsed {
        Err(refused) => {
            refuse(audit, refused.kind.cause());
            LoadedNtlm::unread()
        }
        Ok(store) if !protected && !store.is_empty() => {
            refuse(audit, "unprotected_root");
            LoadedNtlm::unread()
        }
        Ok(store) => {
            let mut count = [0u8; 12];
            emit(
                audit,
                Level::Info,
                AuditEvent::NtlmStoreLoaded,
                &[Field {
                    key: "accounts",
                    value: FieldValue::Str(format_usize(store.len(), &mut count)),
                }],
            );
            LoadedNtlm {
                store,
                settled: true,
            }
        }
    }
}

fn refuse(audit: &dyn Sink, cause: &str) {
    emit(
        audit,
        Level::Error,
        AuditEvent::NtlmStoreRejected,
        &[Field {
            key: "cause",
            value: FieldValue::Str(cause),
        }],
    );
}

/// One account a sign-in may name: who it is, the hash a proof is checked
/// against (none while waiting), and its meter of wrong proofs.
struct Signer {
    name: [u8; MAX_USERNAME_LEN],
    name_len: usize,
    uid: u32,
    gid: u32,
    groups: [u32; MAX_SUPPLEMENTARY_GIDS],
    group_count: usize,
    hash: Option<NtHash>,
    failures: u32,
    ready_at_ns: u64,
}

impl Signer {
    fn name(&self) -> &[u8] {
        &self.name[..self.name_len]
    }

    /// The meter carried over from `held`, the same account's entry in the
    /// table this one replaces.
    fn carry(&mut self, held: &Self) {
        if held.uid == self.uid {
            self.failures = held.failures;
            self.ready_at_ns = held.ready_at_ns;
        }
    }
}

/// A verifier table built before a commit and installed once it is durable,
/// so installing it cannot fail.
pub struct Signers(Vec<Signer>);

/// The accounts SMB sign-in may name, as `ntlm_verify` reads them.
pub struct NtlmVerifier {
    /// Ordered by name.
    signers: SpinLock<Vec<Signer>>,
}

/// What a proof is checked against for a name no ready account answers to,
/// so that refusal costs what a wrong proof costs.
const NO_ACCOUNT: [u8; 16] = [0; 16];

/// The longest NTLMv2 identity: the name and the domain, as UTF-16LE.
const IDENTITY_MAX: usize = NTLM_USER_MAX + NTLM_DOMAIN_MAX;

/// What a charged attempt checks its proof against: a copy of the account's
/// hash and the identity it answers.
struct Charged {
    hash: NtHash,
    uid: u32,
    gid: u32,
    groups: [u32; MAX_SUPPLEMENTARY_GIDS],
    group_count: usize,
}

/// Why a sign-in was refused, as its audit record states it.
#[derive(Copy, Clone)]
enum Refusal {
    /// No account by that name has SMB sign-in on.
    Unknown,
    /// The account's sign-in waits for its password to reach `login`.
    Waiting,
    /// The account is cooling down after wrong proofs.
    Cooling,
    /// The proof was wrong.
    Proof,
}

impl Refusal {
    const fn cause(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Waiting => "waiting",
            Self::Cooling => "cooling",
            Self::Proof => "proof",
        }
    }
}

impl NtlmVerifier {
    /// A verifier naming no account.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            signers: SpinLock::new(Vec::new()),
        }
    }

    /// The table for `store`'s accounts as `users` describes them: only an
    /// active account's hash is ever checked.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the table cannot be held.
    pub fn prepare(store: &NtlmStore, users: &UsersDb) -> Result<Signers, Errno> {
        let mut signers = Vec::new();
        signers
            .try_reserve_exact(store.len())
            .map_err(|_| Errno::OutOfMemory)?;
        for record in users.records() {
            let Some(standing) = store.standing(record.uid()) else {
                continue;
            };
            let username = record.username().as_bytes();
            let mut name = [0u8; MAX_USERNAME_LEN];
            name.get_mut(..username.len())
                .ok_or(Errno::LengthOutOfRange)?
                .copy_from_slice(username);
            let supplementary = record.supplementary_gids();
            let mut groups = [0u32; MAX_SUPPLEMENTARY_GIDS];
            for (slot, gid) in groups.iter_mut().zip(supplementary) {
                *slot = gid.0;
            }
            if signers.len() == signers.capacity() {
                return Err(Errno::OutOfRange);
            }
            signers.push(Signer {
                name,
                name_len: username.len(),
                uid: record.uid().0,
                gid: record.primary_gid().0,
                groups,
                group_count: supplementary.len().min(MAX_SUPPLEMENTARY_GIDS),
                hash: match standing {
                    NtlmStanding::Ready(hash) if record.state() == AccountState::Active => {
                        Some(NtHash::from_bytes(*hash.as_bytes()))
                    }
                    _ => None,
                },
                failures: 0,
                ready_at_ns: 0,
            });
        }
        signers.sort_unstable_by(|a, b| a.name().cmp(b.name()));
        Ok(Signers(signers))
    }

    /// Make `next` the table sign-ins are checked against, each account
    /// keeping the meter it had.
    pub fn install(&self, next: Signers) {
        let Signers(mut next) = next;
        let mut held = self.signers.lock();
        let mut old = held.iter().peekable();
        for signer in &mut next {
            while old.next_if(|o| o.name() < signer.name()).is_some() {}
            if let Some(same) = old.next_if(|o| o.name() == signer.name()) {
                signer.carry(same);
            }
        }
        core::mem::swap(&mut *held, &mut next);
        drop(held);
        // The table replaced, its hashes erased as it drops, outside the lock.
        drop(next);
    }

    /// Whether `uid`'s sign-in is waiting for its password.
    #[must_use]
    pub fn waiting(&self, uid: u32) -> bool {
        self.signers
            .lock()
            .iter()
            .any(|signer| signer.uid == uid && signer.hash.is_none())
    }

    /// Verify the NTLMv2 sign-in `request` describes, at monotonic `now_ns`.
    ///
    /// Every refusal for want of a ready account costs a proof's work, so
    /// none says whether the account exists or has sign-in on. A wrong proof
    /// is charged to the account before it is checked, so concurrent guesses
    /// meet the cooldown the earlier ones earned.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] while the account cools down after wrong proofs, and
    /// [`Errno::PermissionDenied`] for every other refusal.
    pub fn verify(
        &self,
        request: &NtlmVerifyRequest<'_>,
        now_ns: u64,
        audit: &dyn Sink,
    ) -> Result<NtlmVerified, Errno> {
        let name = account_name(request.user);
        let charged = self.charge(name.as_ref().map(|(name, len)| &name[..*len]), now_ns);
        let (charged, refusal) = match charged {
            Ok(charged) => (Some(charged), Refusal::Proof),
            Err(Refusal::Cooling) => {
                refused(audit, None, Refusal::Cooling);
                return Err(Errno::Busy);
            }
            Err(refusal) => (None, refusal),
        };

        let mut identity = [0u8; IDENTITY_MAX];
        let identity = ntlmv2_identity(request, &mut identity);
        let no_account = NtHash::from_bytes(NO_ACCOUNT);
        let hash = charged
            .as_ref()
            .map_or(&no_account, |charged| &charged.hash);
        let mut response_key = hash.response_key(identity);
        let proved = ntlmv2_verify(
            &response_key,
            &request.server_challenge,
            &request.proof,
            request.blob,
        );
        response_key.zeroize();

        let (Some(charged), Some(proved)) = (charged.as_ref(), proved.as_ref()) else {
            refused(audit, charged.as_ref().map(|c| c.uid), refusal);
            return Err(Errno::PermissionDenied);
        };
        self.settle(charged.uid);
        let answer = NtlmVerified::new(
            (
                charged.uid,
                charged.gid,
                &charged.groups[..charged.group_count],
            ),
            proved.session_base_key,
            proved.target_name,
        )?;
        let mut uid = [0u8; 20];
        emit(
            audit,
            Level::Info,
            AuditEvent::NtlmSignInVerified,
            &[Field {
                key: "uid",
                value: FieldValue::Str(format_u64(u64::from(charged.uid), &mut uid)),
            }],
        );
        Ok(answer)
    }

    /// Charge an attempt to the ready account `name`, answering what its
    /// proof is checked against, or why there is nothing to check.
    fn charge(&self, name: Option<&[u8]>, now_ns: u64) -> Result<Charged, Refusal> {
        let mut signers = self.signers.lock();
        let at = name
            .and_then(|name| signers.binary_search_by(|s| s.name().cmp(name)).ok())
            .ok_or(Refusal::Unknown)?;
        let signer = &mut signers[at];
        let held = signer.hash.as_ref().ok_or(Refusal::Waiting)?;
        let hash = NtHash::from_bytes(*held.as_bytes());
        if now_ns < signer.ready_at_ns {
            return Err(Refusal::Cooling);
        }
        signer.failures = signer.failures.saturating_add(1);
        signer.ready_at_ns =
            now_ns.saturating_add(cooldown_secs(signer.failures).saturating_mul(NANOS_PER_SEC_U64));
        Ok(Charged {
            hash,
            uid: signer.uid,
            gid: signer.gid,
            groups: signer.groups,
            group_count: signer.group_count,
        })
    }

    /// Refund `uid`'s meter after a proof that verified.
    fn settle(&self, uid: u32) {
        if let Some(signer) = self.signers.lock().iter_mut().find(|s| s.uid == uid) {
            signer.failures = 0;
            signer.ready_at_ns = 0;
        }
    }
}

impl Default for NtlmVerifier {
    fn default() -> Self {
        Self::new()
    }
}

fn refused(audit: &dyn Sink, uid: Option<u32>, refusal: Refusal) {
    let mut buf = [0u8; 20];
    let uid = uid.map_or("", |uid| format_u64(u64::from(uid), &mut buf));
    emit(
        audit,
        Level::Warn,
        AuditEvent::NtlmSignInRefused,
        &[
            Field {
                key: "uid",
                value: FieldValue::Str(uid),
            },
            Field {
                key: "cause",
                value: FieldValue::Str(refusal.cause()),
            },
        ],
    );
}

/// The account name `user` (UTF-16LE) spells, lowercased as account names
/// are, or `None` where it is not one an account could have.
fn account_name(user: &[u8]) -> Option<([u8; MAX_USERNAME_LEN], usize)> {
    let mut name = [0u8; MAX_USERNAME_LEN];
    let units = user.as_chunks::<2>().0;
    if units.len() > MAX_USERNAME_LEN {
        return None;
    }
    for (slot, unit) in name.iter_mut().zip(units) {
        let byte = u8::try_from(u16::from_le_bytes(*unit))
            .ok()
            .filter(u8::is_ascii)?;
        *slot = byte.to_ascii_lowercase();
    }
    Some((name, units.len()))
}

/// NTOWFv2's identity (MS-NLMP §3.3.2): the name as sent, uppercased, then
/// the domain as sent, as UTF-16LE, written into `buf`.
///
/// A request past the decoder's bounds has no identity, so its proof fails.
fn ntlmv2_identity<'b>(
    request: &NtlmVerifyRequest<'_>,
    buf: &'b mut [u8; IDENTITY_MAX],
) -> &'b [u8] {
    let len = request.user.len() + request.domain.len();
    let Some(held) = buf.get_mut(..len) else {
        return &[];
    };
    let (user, domain) = held.split_at_mut(request.user.len());
    for (out, unit) in user
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(request.user.as_chunks::<2>().0)
    {
        let unit = u16::from_le_bytes(*unit);
        let upper = match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_lowercase() => u16::from(byte.to_ascii_uppercase()),
            _ => unit,
        };
        *out = upper.to_le_bytes();
    }
    domain.copy_from_slice(request.domain);
    held
}

#[cfg(test)]
#[path = "ntlm_tests.rs"]
mod tests;
