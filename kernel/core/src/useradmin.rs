//! The `CAP_USER_ADMIN` account-administration engine behind the
//! `users_admin` syscall (`plans/CAPABILITY_USE.md` CU4), and the NT-hash
//! store SMB sign-in is verified against (`plans/SHARING.md` §2).
//!
//! The engine is the single kernel-side writer of the account state: it
//! owns the parsed user and group databases and the NT-hash store, applies
//! one validated, typed operation at a time, re-verifies the whole identity
//! table with the same checks the boot load runs, persists what changed to
//! the root volume, and only then swaps the live [`LateUsersDb`] text,
//! [`LateIdentity`] table and sign-in verifier. A change therefore binds at
//! the *next* spawn, login or sign-in; running processes keep the
//! capability record they were derived with.
//!
//! Enforcement the engine adds on top of the dispatch-level
//! `CAP_USER_ADMIN` gate:
//!
//! * **Delegation narrows** — a grant edit may add only capabilities the
//!   *caller's own* effective set holds.
//! * **User management cannot be bricked** — the last active account
//!   holding `CAP_USER_ADMIN` can be neither deleted, locked, nor stripped
//!   of that grant.
//! * **The on-disk format bounds hold** — every field passes the
//!   `lib/users` validating constructors, and a serialised text past the
//!   format maxima the next boot's parser enforces is refused.
//! * **The NT-hash store is never wider than the accounts beside it** — a
//!   password set, a lock and a deletion return the account's sign-in to
//!   waiting or off, written to the store before the account database, so
//!   no crash leaves an old password's hash beside a new password; and no
//!   hash is kept on a root that is not encrypted.
//!
//! Every operation outcome is audited with a stable event id and the
//! caller's kernel-attested uid; no password material ever appears in a
//! record or a response.

use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::ntlm::{NtlmVerified, NtlmVerifyRequest, PASSWORD_DIGEST_LEN};
use tairix_abi::users_admin::{
    gid_list_into, grant_list_into, AccountStateCode, GroupEntry, ListResponseBuilder,
    SmbSignInState, UserEntry, UsersAdminRequest,
};
use tairix_abi::{CapabilityId, CapabilityQuery, Errno};
use tairix_caps::CapabilitySet;
use tairix_crypto::ct_eq;
use tairix_crypto::ntlm::NtHash;
use tairix_kernel_sec::IdentityTable;
use tairix_log::{Field, FieldValue, Level, Sink};
use tairix_users::{
    AccountState, Gid, GroupRecord, GroupsDb, Identity, NtlmStanding, NtlmStore, NtlmStoreError,
    ParseError, PasswordRecord, SecurityFile, StoredPassword, Uid, UserRecord, UsersDb, MAX_DB_LEN,
    MAX_GROUPS_DB_LEN, NO_PATH_MARKER,
};
use tairix_util::fmt::{format_u64, format_usize};

use crate::audit::{emit, AuditEvent};
use crate::fs::LateIdentity;
use crate::groups::build_identity_table;
use crate::groups::LateGroupsDb;
use crate::ntlm::{LoadedNtlm, NtlmVerifier};
use crate::sleeplock::SleepLock;
use crate::users::{HeldUsersDbSource, LateUsersDb};

/// The facility seam the `users_admin`, `ntlm_capture` and `ntlm_verify`
/// syscall handlers dispatch into (mirrors [`crate::users::UsersDbSource`]).
///
/// `Sync` because the single installed engine is shared by the per-CPU
/// syscall handlers.
pub trait UsersAdmin: Sync {
    /// Apply one decoded request under the caller's kernel-attested
    /// identity, writing any list response into `out` and returning the
    /// response byte length (`0` for a mutating operation).
    ///
    /// # Errors
    ///
    /// The stable [`Errno`] for the refusal; every failure leaves the
    /// account state untouched (an operation applies whole or not at
    /// all).
    fn handle(
        &self,
        caller_uid: u32,
        caller_caps: &dyn CapabilityQuery,
        request: &UsersAdminRequest<'_>,
        out: &mut [u8],
    ) -> Result<u64, Errno>;

    /// Keep `hash` as `uid`'s NT hash: the hash of the password `login` just
    /// verified against the record whose digest is `digest`. Answers whether
    /// it was kept, which it is only for an active account whose sign-in
    /// waits and whose password record is still that one.
    ///
    /// # Errors
    ///
    /// The stable [`Errno`] for a commit that failed; nothing changed.
    fn ntlm_capture(
        &self,
        uid: u32,
        digest: &[u8; PASSWORD_DIGEST_LEN],
        hash: NtHash,
    ) -> Result<bool, Errno>;

    /// Verify an NTLMv2 sign-in at monotonic `now_ns`.
    ///
    /// # Errors
    ///
    /// [`Errno::Busy`] while the account cools down after wrong proofs, and
    /// [`Errno::PermissionDenied`] for every other refusal.
    fn ntlm_verify(
        &self,
        request: &NtlmVerifyRequest<'_>,
        now_ns: u64,
    ) -> Result<NtlmVerified, Errno>;
}

/// The fail-closed default: every operation reports
/// [`Errno::NotImplemented`] until the boot path installs the real
/// engine (mirrors [`crate::users::NullUsersDbSource`]).
#[derive(Debug, Default, Copy, Clone)]
pub struct NullUsersAdmin;

impl UsersAdmin for NullUsersAdmin {
    fn handle(
        &self,
        _caller_uid: u32,
        _caller_caps: &dyn CapabilityQuery,
        _request: &UsersAdminRequest<'_>,
        _out: &mut [u8],
    ) -> Result<u64, Errno> {
        Err(Errno::NotImplemented)
    }

    fn ntlm_capture(
        &self,
        _uid: u32,
        _digest: &[u8; PASSWORD_DIGEST_LEN],
        _hash: NtHash,
    ) -> Result<bool, Errno> {
        Err(Errno::NotImplemented)
    }

    fn ntlm_verify(
        &self,
        _request: &NtlmVerifyRequest<'_>,
        _now_ns: u64,
    ) -> Result<NtlmVerified, Errno> {
        Err(Errno::NotImplemented)
    }
}

/// The shared [`NullUsersAdmin`] instance the syscall handler defaults
/// to until a boot path installs the real engine.
pub static NULL_USERS_ADMIN: NullUsersAdmin = NullUsersAdmin;

/// An engine install was refused because one is already installed.
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq)]
pub struct UsersAdminAlreadyInstalled;

/// A set-once [`UsersAdmin`] cell the boot path installs the real
/// engine into after the unlock has loaded the account databases
/// (mirrors [`crate::users::LateUsersDb`]).
///
/// The engine can only be built once the root volume is unlocked and
/// both databases are verified, which is long past the point the
/// dispatch hook is wired. The hook therefore holds a
/// `&'static LateUsersAdmin` from boot; until the trusted unlock step
/// installs the engine every call fails closed with
/// [`Errno::NotImplemented`], and the install is set-once so no later
/// code path can swap the live engine.
pub struct LateUsersAdmin {
    engine: tairix_sync::OnceCell<UserAdminEngine>,
}

impl LateUsersAdmin {
    /// Construct an empty cell. `const` so a boot path can place it in
    /// a `static`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            engine: tairix_sync::OnceCell::new(),
        }
    }

    /// Publish the engine exactly once.
    ///
    /// # Errors
    ///
    /// [`UsersAdminAlreadyInstalled`] if an engine is already installed.
    pub fn install(&self, engine: UserAdminEngine) -> Result<(), UsersAdminAlreadyInstalled> {
        self.engine
            .set(engine)
            .map_err(|_| UsersAdminAlreadyInstalled)
    }

    /// Whether an engine has been installed.
    #[must_use]
    pub fn is_installed(&self) -> bool {
        self.engine.is_initialised()
    }

    fn engine(&self) -> Result<&UserAdminEngine, Errno> {
        match self.engine.get() {
            Ok(Some(engine)) => Ok(engine),
            _ => Err(Errno::NotImplemented),
        }
    }
}

impl Default for LateUsersAdmin {
    fn default() -> Self {
        Self::new()
    }
}

impl UsersAdmin for LateUsersAdmin {
    fn handle(
        &self,
        caller_uid: u32,
        caller_caps: &dyn CapabilityQuery,
        request: &UsersAdminRequest<'_>,
        out: &mut [u8],
    ) -> Result<u64, Errno> {
        self.engine()?.handle(caller_uid, caller_caps, request, out)
    }

    fn ntlm_capture(
        &self,
        uid: u32,
        digest: &[u8; PASSWORD_DIGEST_LEN],
        hash: NtHash,
    ) -> Result<bool, Errno> {
        self.engine()?.ntlm_capture(uid, digest, hash)
    }

    fn ntlm_verify(
        &self,
        request: &NtlmVerifyRequest<'_>,
        now_ns: u64,
    ) -> Result<NtlmVerified, Errno> {
        self.engine()?.ntlm_verify(request, now_ns)
    }
}

/// The storage the engine commits through: the root-volume writes only
/// the disk-owning boot path can perform.
///
/// Implemented by `tairix-kernel` over the mounted root volume's
/// concrete driver; kernel/core stays driver-agnostic. Both methods run
/// under the engine's operation lock, so implementations need no
/// ordering of their own.
pub trait UserAdminBacking: Sync {
    /// Replace each of `files` with its text, whole, in the order given, and
    /// make the replacements durable before returning.
    ///
    /// # Errors
    ///
    /// The stable [`Errno`] for the write failure; files before the failing
    /// one may already have been replaced.
    fn persist(&self, files: &[(SecurityFile, &[u8])]) -> Result<(), Errno>;

    /// Create the directory `home` owned by `(uid, gid)` with an
    /// owner-only mode, so a freshly created account can use its home on
    /// first login. An already-existing directory is left untouched and
    /// reported as success (provisioning is idempotent).
    ///
    /// # Errors
    ///
    /// The stable [`Errno`] for the failure.
    fn provision_home(&self, home: &str, uid: u32, gid: u32) -> Result<(), Errno>;
}

/// Upper bound, in bytes, on any `users_admin` list response the kernel
/// will build (validation bound — a defence, not a capacity).
///
/// A [`UsersAdminOp::ListUsers`](tairix_abi::users_admin::UsersAdminOp)
/// response re-encodes the account records without their password
/// fields, so it is comfortably bounded by twice the on-disk database
/// maximum; the groups response is far smaller. The handler clamps its
/// response allocation here so a hostile capacity cannot drive an
/// unbounded kernel allocation.
pub const USERS_ADMIN_MAX_RESPONSE: usize = 2 * MAX_DB_LEN;

/// The verified account state the unlock read, which the engine starts
/// from.
pub struct BootAccounts {
    /// The parsed user database.
    pub users: UsersDb,
    /// The parsed group registry.
    pub groups: GroupsDb,
    /// The NT-hash store.
    pub ntlm: LoadedNtlm,
    /// Whether the root volume was unlocked through the encryption layer,
    /// without which no account may have SMB sign-in.
    pub protected: bool,
}

/// The parsed account state the engine owns and edits.
struct AdminState {
    users: UsersDb,
    groups: GroupsDb,
    ntlm: NtlmStore,
    /// Whether the volume is known to hold exactly `ntlm`.
    ntlm_settled: bool,
}

/// A proposed account state checked as the boot load checks it: the texts
/// the volume is given and the identity table spawns resolve against.
struct VerifiedAccounts {
    users_text: String,
    groups_text: String,
    table: IdentityTable,
}

/// The next account state an operation proposes: each part it changes,
/// every other part as held.
#[derive(Default)]
struct Next {
    users: Option<UsersDb>,
    groups: Option<GroupsDb>,
    ntlm: Option<NtlmStore>,
}

/// The production [`UsersAdmin`]: owns the parsed databases and the NT-hash
/// store, and commits each operation through validate → verify → persist →
/// swap.
///
/// Constructed by the boot path *after* the unlock has installed the
/// boot databases into the live cells, over the same parsed state, so
/// the engine and the cells can never start out disagreeing.
pub struct UserAdminEngine {
    /// The account state, serialised under a sleep lock: an operation
    /// parks on disk I/O while persisting, and operations are strictly
    /// one at a time (no lost updates, no partial interleavings).
    state: SleepLock<AdminState>,
    /// What `ntlm_verify` reads, swapped on every successful commit and
    /// never locked across a disk write.
    verifier: NtlmVerifier,
    /// Whether the root volume is encrypted.
    protected: bool,
    /// The live users-database text the `users_db_read` syscall serves;
    /// swapped on every successful mutation.
    users_cell: &'static LateUsersDb,
    /// The live identity table spawn/fs resolution reads; swapped on
    /// every successful mutation.
    identity_cell: &'static LateIdentity,
    /// The live group registry the ungated group directory renders names
    /// from; swapped on every successful mutation, so a created or deleted
    /// group is visible to a display as soon as it is durable.
    groups_cell: &'static LateGroupsDb,
    /// The root-volume writes the engine commits through.
    backing: &'static dyn UserAdminBacking,
    /// The audit sink every operation outcome is recorded to.
    audit: &'static (dyn Sink + Sync),
}

impl UserAdminEngine {
    /// Build the engine over the boot-loaded account state and the live
    /// cells it was installed into.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] when the sign-in verifier cannot be held.
    pub fn new(
        accounts: BootAccounts,
        users_cell: &'static LateUsersDb,
        identity_cell: &'static LateIdentity,
        groups_cell: &'static LateGroupsDb,
        backing: &'static dyn UserAdminBacking,
        audit: &'static (dyn Sink + Sync),
    ) -> Result<Self, Errno> {
        let BootAccounts {
            users,
            groups,
            ntlm,
            protected,
        } = accounts;
        let verifier = NtlmVerifier::new();
        verifier.install(NtlmVerifier::prepare(&ntlm.store, &users)?);
        Ok(Self {
            state: SleepLock::new(AdminState {
                users,
                groups,
                ntlm: ntlm.store,
                ntlm_settled: ntlm.settled,
            }),
            verifier,
            protected,
            users_cell,
            identity_cell,
            groups_cell,
            backing,
            audit,
        })
    }

    /// Write the store the engine holds over one the volume holds otherwise
    /// — one refused at unlock — rather than leave it until the next commit.
    ///
    /// # Errors
    ///
    /// The stable [`Errno`] for a failed write; the next commit tries again.
    pub fn settle(&self) -> Result<(), Errno> {
        let mut state = self.state.lock();
        if state.ntlm_settled {
            return Ok(());
        }
        self.commit(&mut state, Next::default())
    }

    /// Validate `next` as the complete next account state, persist what
    /// changed, and swap the live views — the single commit path every
    /// mutating operation funnels through (whole or not at all).
    fn commit(&self, state: &mut AdminState, next: Next) -> Result<(), Errno> {
        let users = next.users.as_ref().unwrap_or(&state.users);
        let groups = next.groups.as_ref().unwrap_or(&state.groups);
        let store = next.ntlm.as_ref().unwrap_or(&state.ntlm);

        let accounts = if next.users.is_some() || next.groups.is_some() {
            Some(self.verified_accounts(users, groups)?)
        } else {
            None
        };
        let store_text = if next.ntlm.is_some() || !state.ntlm_settled {
            Some(store.serialise().map_err(store_errno)?)
        } else {
            None
        };
        let signers = NtlmVerifier::prepare(store, users)?;

        // The store first: every commit that changes the accounts beside it
        // only ever narrows it, so no crash leaves it the wider.
        let mut files: [(SecurityFile, &[u8]); 3] = [(SecurityFile::Ntlm, &[]); 3];
        let mut count = 0;
        if let Some(text) = &store_text {
            files[count] = (SecurityFile::Ntlm, text);
            count += 1;
        }
        if let Some(accounts) = &accounts {
            files[count] = (SecurityFile::Users, accounts.users_text.as_bytes());
            files[count + 1] = (SecurityFile::Groups, accounts.groups_text.as_bytes());
            count += 2;
        }
        if count > 0 {
            if let Err(err) = self.backing.persist(&files[..count]) {
                // Whether the store landed is unknown, so the next commit
                // writes it again.
                if store_text.is_some() {
                    state.ntlm_settled = false;
                }
                return Err(err);
            }
        }

        // The verifier first: a narrowed store binds even if a cell swap
        // below refuses.
        self.verifier.install(signers);
        if store_text.is_some() {
            state.ntlm_settled = true;
        }
        if let Some(store) = next.ntlm {
            state.ntlm = store;
        }
        if let Some(accounts) = accounts {
            // Both cells were installed at boot (the engine is only
            // constructed afterwards), so neither replace can refuse; a
            // refusal would mean the engine was mis-wired and the operation
            // reports it rather than half-applying.
            self.users_cell
                .replace(HeldUsersDbSource::new(accounts.users_text.into_bytes()))?;
            self.identity_cell.replace(accounts.table)?;
            self.groups_cell.publish(accounts.groups_text.into_bytes());
        }
        if let Some(users) = next.users {
            state.users = users;
        }
        if let Some(groups) = next.groups {
            state.groups = groups;
        }
        Ok(())
    }

    /// The texts and identity table of a proposed account state, checked as
    /// the boot load checks them, and refused where no active account could
    /// administer it again.
    fn verified_accounts(
        &self,
        users: &UsersDb,
        groups: &GroupsDb,
    ) -> Result<VerifiedAccounts, Errno> {
        let administrable = users.records().iter().any(|record| {
            record.state() == AccountState::Active
                && record.capabilities().contains(CapabilityId::USER_ADMIN)
        });
        if !administrable {
            return Err(Errno::PermissionDenied);
        }
        let table = build_identity_table(users, groups, self.audit)?;
        let users_text = users.serialise().map_err(parse_errno)?;
        let groups_text = groups.serialise().map_err(parse_errno)?;
        if users_text.len() > MAX_DB_LEN || groups_text.len() > MAX_GROUPS_DB_LEN {
            return Err(Errno::NoSpace);
        }
        Ok(VerifiedAccounts {
            users_text,
            groups_text,
            table,
        })
    }

    /// Record one operation outcome with the caller's attested uid.
    fn audit_outcome(&self, caller_uid: u32, op: &'static str, target: &str, err: Option<Errno>) {
        let mut uid_buf = [0u8; 20];
        let uid = format_u64(u64::from(caller_uid), &mut uid_buf);
        let mut errno_buf = [0u8; 12];
        let (event, level, errno) = match err {
            None => (AuditEvent::UserAdminApplied, Level::Info, ""),
            Some(err) => (
                AuditEvent::UserAdminRejected,
                Level::Warn,
                format_usize(err as usize, &mut errno_buf),
            ),
        };
        emit(
            self.audit,
            level,
            event,
            &[
                Field {
                    key: "op",
                    value: FieldValue::Str(op),
                },
                Field {
                    key: "target",
                    value: FieldValue::Str(target),
                },
                Field {
                    key: "caller_uid",
                    value: FieldValue::Str(uid),
                },
                Field {
                    key: "errno",
                    value: FieldValue::Str(errno),
                },
            ],
        );
    }

    /// Enforce that `new_grants` adds nothing over `old_grants` the
    /// caller does not hold: delegation narrows, so an administrator can
    /// grant at most their own effective authority.
    fn check_never_widen(
        caller_caps: &dyn CapabilityQuery,
        old_grants: &CapabilitySet,
        new_grants: &CapabilitySet,
    ) -> Result<(), Errno> {
        for cap in new_grants {
            if !old_grants.contains(cap) && !caller_caps.holds(cap) {
                return Err(Errno::PermissionDenied);
            }
        }
        Ok(())
    }

    /// `username`'s record, or [`Errno::NotFound`].
    fn find_user<'s>(users: &'s UsersDb, username: &str) -> Result<(usize, &'s UserRecord), Errno> {
        users
            .records()
            .iter()
            .enumerate()
            .find(|(_, record)| record.username() == username)
            .ok_or(Errno::NotFound)
    }

    /// The user list with its records replaced wholesale, the
    /// whole-database invariants re-run.
    fn users_of(records: Vec<UserRecord>) -> Result<UsersDb, Errno> {
        UsersDb::new(records).map_err(parse_errno)
    }

    /// The store with `edit` applied, or `None` where it changes nothing.
    fn store_with(
        state: &AdminState,
        edit: impl FnOnce(&mut NtlmStore) -> Result<bool, NtlmStoreError>,
    ) -> Result<Option<NtlmStore>, Errno> {
        let mut store = state.ntlm.try_clone().map_err(store_errno)?;
        Ok(edit(&mut store).map_err(store_errno)?.then_some(store))
    }

    fn create_user(
        &self,
        caller_caps: &dyn CapabilityQuery,
        req: &tairix_abi::users_admin::CreateUser<'_>,
        state: &mut AdminState,
    ) -> Result<(), Errno> {
        let grants = capability_set(req.grants.iter());
        Self::check_never_widen(caller_caps, &CapabilitySet::empty(), &grants)?;
        let password = PasswordRecord::decode(req.password_record).map_err(parse_errno)?;
        let supplementary: Vec<Gid> = req.supplementary_gids.iter().map(Gid).collect();
        let record = UserRecord::new(
            Identity {
                username: req.username,
                uid: Uid(req.uid),
                primary_gid: Gid(req.primary_gid),
                supplementary_gids: &supplementary,
                display_name: req.display_name,
                home: Some(req.home),
                shell: Some(req.shell),
                capabilities: grants,
                state: AccountState::Active,
            },
            StoredPassword::Password(password),
        )
        .map_err(parse_errno)?;

        let mut records = state.users.records().to_vec();
        records.push(record);
        let users = Self::users_of(records)?;

        // Provision the home before the commit: creation is idempotent
        // and an orphaned directory from a later refusal is harmless,
        // whereas a committed account with no usable home is a defect.
        self.backing
            .provision_home(req.home, req.uid, req.primary_gid)?;
        self.commit(
            state,
            Next {
                users: Some(users),
                ..Next::default()
            },
        )
    }

    fn modify_user(
        &self,
        req: &tairix_abi::users_admin::ModifyUser<'_>,
        state: &mut AdminState,
    ) -> Result<(), Errno> {
        let (index, old) = Self::find_user(&state.users, req.username)?;
        let supplementary: Vec<Gid> = req.supplementary_gids.iter().map(Gid).collect();
        let rebuilt = UserRecord::new(
            Identity {
                username: old.username(),
                uid: old.uid(),
                primary_gid: Gid(req.primary_gid),
                supplementary_gids: &supplementary,
                display_name: req.display_name,
                home: Some(req.home),
                shell: Some(req.shell),
                capabilities: old.capabilities(),
                state: old.state(),
            },
            old.password().clone(),
        )
        .map_err(parse_errno)?;

        let home_changed = old.home() != Some(req.home);
        let (uid, gid) = (old.uid().0, Gid(req.primary_gid).0);
        let mut records = state.users.records().to_vec();
        records[index] = rebuilt;
        let users = Self::users_of(records)?;
        if home_changed {
            self.backing.provision_home(req.home, uid, gid)?;
        }
        self.commit(
            state,
            Next {
                users: Some(users),
                ..Next::default()
            },
        )
    }

    fn delete_user(&self, username: &str, state: &mut AdminState) -> Result<(), Errno> {
        let (index, record) = Self::find_user(&state.users, username)?;
        let uid = record.uid();
        let mut records = state.users.records().to_vec();
        records.remove(index);
        let next = Next {
            users: Some(Self::users_of(records)?),
            ntlm: Self::store_with(state, |store| Ok(store.turn_off(uid)))?,
            ..Next::default()
        };
        self.commit(state, next)
    }

    fn set_account_state(
        &self,
        username: &str,
        locked: bool,
        state: &mut AdminState,
    ) -> Result<(), Errno> {
        let target = if locked {
            AccountState::Locked
        } else {
            AccountState::Active
        };
        let (users, uid) = Self::rebuild_user(state, username, |old, supplementary| {
            UserRecord::new(
                Identity {
                    username: old.username(),
                    uid: old.uid(),
                    primary_gid: old.primary_gid(),
                    supplementary_gids: supplementary,
                    display_name: old.display_name(),
                    home: old.home(),
                    shell: old.shell(),
                    capabilities: old.capabilities(),
                    state: target,
                },
                old.password().clone(),
            )
        })?;
        // A locked account keeps no hash: whoever holds the password next
        // signs in through `login` first.
        let ntlm = if locked {
            Self::store_with(state, |store| Ok(store.forget_password(uid)))?
        } else {
            None
        };
        let next = Next {
            users: Some(users),
            ntlm,
            ..Next::default()
        };
        self.commit(state, next)
    }

    fn set_grants(
        &self,
        caller_caps: &dyn CapabilityQuery,
        username: &str,
        grants: CapabilitySet,
        state: &mut AdminState,
    ) -> Result<(), Errno> {
        let (_, old) = Self::find_user(&state.users, username)?;
        Self::check_never_widen(caller_caps, &old.capabilities(), &grants)?;
        let (users, _) = Self::rebuild_user(state, username, |old, supplementary| {
            UserRecord::new(
                Identity {
                    username: old.username(),
                    uid: old.uid(),
                    primary_gid: old.primary_gid(),
                    supplementary_gids: supplementary,
                    display_name: old.display_name(),
                    home: old.home(),
                    shell: old.shell(),
                    capabilities: grants,
                    state: old.state(),
                },
                old.password().clone(),
            )
        })?;
        self.commit(
            state,
            Next {
                users: Some(users),
                ..Next::default()
            },
        )
    }

    fn set_password(
        &self,
        username: &str,
        password_record: &str,
        state: &mut AdminState,
    ) -> Result<(), Errno> {
        let password =
            StoredPassword::Password(PasswordRecord::decode(password_record).map_err(parse_errno)?);
        let (users, uid) = Self::rebuild_user(state, username, |old, supplementary| {
            UserRecord::new(
                Identity {
                    username: old.username(),
                    uid: old.uid(),
                    primary_gid: old.primary_gid(),
                    supplementary_gids: supplementary,
                    display_name: old.display_name(),
                    home: old.home(),
                    shell: old.shell(),
                    capabilities: old.capabilities(),
                    state: old.state(),
                },
                password.clone(),
            )
        })?;
        let next = Next {
            users: Some(users),
            ntlm: Self::store_with(state, |store| Ok(store.forget_password(uid)))?,
            ..Next::default()
        };
        self.commit(state, next)
    }

    fn smb_sign_in(&self, username: &str, on: bool, state: &mut AdminState) -> Result<(), Errno> {
        let (_, record) = Self::find_user(&state.users, username)?;
        let uid = record.uid();
        let ntlm = if on {
            if !self.protected || record.state() != AccountState::Active {
                return Err(Errno::NotSupported);
            }
            Self::store_with(state, |store| store.turn_on(uid))?
        } else {
            Self::store_with(state, |store| Ok(store.turn_off(uid)))?
        };
        if ntlm.is_none() {
            return Ok(());
        }
        self.commit(
            state,
            Next {
                ntlm,
                ..Next::default()
            },
        )
    }

    /// Rebuild `username`'s record through `build` (which receives the
    /// old record and its supplementary-gid slice) into a candidate user
    /// database, answering it and the account's uid.
    fn rebuild_user(
        state: &AdminState,
        username: &str,
        build: impl Fn(&UserRecord, &[Gid]) -> Result<UserRecord, ParseError>,
    ) -> Result<(UsersDb, Uid), Errno> {
        let (index, old) = Self::find_user(&state.users, username)?;
        let supplementary: Vec<Gid> = old.supplementary_gids().to_vec();
        let rebuilt = build(old, &supplementary).map_err(parse_errno)?;
        let uid = old.uid();
        let mut records = state.users.records().to_vec();
        records[index] = rebuilt;
        Ok((Self::users_of(records)?, uid))
    }

    fn create_group(&self, name: &str, gid: u32, state: &mut AdminState) -> Result<(), Errno> {
        let record = GroupRecord::new(name, Gid(gid)).map_err(parse_errno)?;
        let mut records = state.groups.records().to_vec();
        records.push(record);
        let groups = GroupsDb::new(records).map_err(parse_errno)?;
        self.commit(
            state,
            Next {
                groups: Some(groups),
                ..Next::default()
            },
        )
    }

    fn delete_group(&self, name: &str, state: &mut AdminState) -> Result<(), Errno> {
        let index = state
            .groups
            .records()
            .iter()
            .position(|record| record.name() == name)
            .ok_or(Errno::NotFound)?;
        let mut records = state.groups.records().to_vec();
        records.remove(index);
        let groups = GroupsDb::new(records).map_err(parse_errno)?;
        // A group still referenced by any account fails the identity
        // verification inside `commit` (referential integrity), so the
        // deletion is refused rather than stranding a user.
        self.commit(
            state,
            Next {
                groups: Some(groups),
                ..Next::default()
            },
        )
    }

    /// Where `record`'s SMB sign-in stands, as the listing reports it.
    fn sign_in_state(&self, state: &AdminState, record: &UserRecord) -> SmbSignInState {
        match state.ntlm.standing(record.uid()) {
            Some(NtlmStanding::Waiting) => SmbSignInState::Waiting,
            Some(NtlmStanding::Ready(_)) => SmbSignInState::Ready,
            None if self.protected && record.state() == AccountState::Active => SmbSignInState::Off,
            None => SmbSignInState::Unavailable,
        }
    }

    fn list_users(&self, state: &AdminState, out: &mut [u8]) -> Result<u64, Errno> {
        let mut builder = ListResponseBuilder::new(out)?;
        for record in state.users.records() {
            let ids: Vec<CapabilityId> = record.capabilities().iter().collect();
            let mut grant_backing = alloc::vec![0u8; ids.len() * 2];
            let grants = grant_list_into(&ids, &mut grant_backing)?;
            let gids: Vec<u32> = record
                .supplementary_gids()
                .iter()
                .map(|gid| gid.0)
                .collect();
            let mut gid_backing = alloc::vec![0u8; gids.len() * 4];
            let supplementary_gids = gid_list_into(&gids, &mut gid_backing)?;
            builder.push_user(&UserEntry {
                username: record.username(),
                uid: record.uid().0,
                primary_gid: record.primary_gid().0,
                supplementary_gids,
                display_name: record.display_name(),
                home: record.home().unwrap_or(NO_PATH_MARKER),
                shell: record.shell().unwrap_or(NO_PATH_MARKER),
                grants,
                state: match record.state() {
                    AccountState::Active => AccountStateCode::Active,
                    AccountState::Locked => AccountStateCode::Locked,
                    AccountState::NoLogin => AccountStateCode::NoLogin,
                },
                smb_sign_in: self.sign_in_state(state, record),
            })?;
        }
        Ok(builder.finish() as u64)
    }

    fn list_groups(state: &AdminState, out: &mut [u8]) -> Result<u64, Errno> {
        let mut builder = ListResponseBuilder::new(out)?;
        for record in state.groups.records() {
            builder.push_group(&GroupEntry {
                name: record.name(),
                gid: record.gid().0,
            })?;
        }
        Ok(builder.finish() as u64)
    }
}

impl UsersAdmin for UserAdminEngine {
    fn handle(
        &self,
        caller_uid: u32,
        caller_caps: &dyn CapabilityQuery,
        request: &UsersAdminRequest<'_>,
        out: &mut [u8],
    ) -> Result<u64, Errno> {
        let mut state = self.state.lock();
        let (op, target): (&'static str, &str) = match request {
            UsersAdminRequest::CreateUser(req) => ("create_user", req.username),
            UsersAdminRequest::ModifyUser(req) => ("modify_user", req.username),
            UsersAdminRequest::DeleteUser { username } => ("delete_user", username),
            UsersAdminRequest::SetAccountState { username, locked } => {
                (if *locked { "lock_user" } else { "unlock_user" }, *username)
            }
            UsersAdminRequest::SetGrants { username, .. } => ("set_grants", username),
            UsersAdminRequest::SetPassword { username, .. } => ("set_password", username),
            UsersAdminRequest::CreateGroup { name, .. } => ("create_group", name),
            UsersAdminRequest::DeleteGroup { name } => ("delete_group", name),
            UsersAdminRequest::ListUsers => ("list_users", ""),
            UsersAdminRequest::ListGroups => ("list_groups", ""),
            UsersAdminRequest::SmbSignIn { username, on } => (
                if *on {
                    "smb_sign_in_on"
                } else {
                    "smb_sign_in_off"
                },
                *username,
            ),
        };
        let result = match request {
            UsersAdminRequest::CreateUser(req) => self
                .create_user(caller_caps, req, &mut state)
                .map(|()| 0u64),
            UsersAdminRequest::ModifyUser(req) => self.modify_user(req, &mut state).map(|()| 0u64),
            UsersAdminRequest::DeleteUser { username } => {
                self.delete_user(username, &mut state).map(|()| 0u64)
            }
            UsersAdminRequest::SetAccountState { username, locked } => self
                .set_account_state(username, *locked, &mut state)
                .map(|()| 0u64),
            UsersAdminRequest::SetGrants { username, grants } => self
                .set_grants(
                    caller_caps,
                    username,
                    capability_set(grants.iter()),
                    &mut state,
                )
                .map(|()| 0u64),
            UsersAdminRequest::SetPassword {
                username,
                password_record,
            } => self
                .set_password(username, password_record, &mut state)
                .map(|()| 0u64),
            UsersAdminRequest::CreateGroup { name, gid } => {
                self.create_group(name, *gid, &mut state).map(|()| 0u64)
            }
            UsersAdminRequest::DeleteGroup { name } => {
                self.delete_group(name, &mut state).map(|()| 0u64)
            }
            UsersAdminRequest::ListUsers => self.list_users(&state, out),
            UsersAdminRequest::ListGroups => Self::list_groups(&state, out),
            UsersAdminRequest::SmbSignIn { username, on } => {
                self.smb_sign_in(username, *on, &mut state).map(|()| 0u64)
            }
        };
        self.audit_outcome(caller_uid, op, target, result.err());
        result
    }

    fn ntlm_capture(
        &self,
        uid: u32,
        digest: &[u8; PASSWORD_DIGEST_LEN],
        hash: NtHash,
    ) -> Result<bool, Errno> {
        // Every successful login offers a hash; only a waiting account takes
        // the operation lock.
        if !self.verifier.waiting(uid) {
            return Ok(false);
        }
        let mut state = self.state.lock();
        let current = state.users.records().iter().find(|record| {
            record.uid() == Uid(uid)
                && record.state() == AccountState::Active
                && matches!(record.password(), StoredPassword::Password(held)
                    if ct_eq(&held.digest(), digest))
        });
        if current.is_none()
            || !matches!(state.ntlm.standing(Uid(uid)), Some(NtlmStanding::Waiting))
        {
            return Ok(false);
        }
        let ntlm = Self::store_with(&state, |store| Ok(store.capture(Uid(uid), hash)))?;
        self.commit(
            &mut state,
            Next {
                ntlm,
                ..Next::default()
            },
        )?;
        let mut buf = [0u8; 20];
        emit(
            self.audit,
            Level::Info,
            AuditEvent::NtlmCaptured,
            &[Field {
                key: "uid",
                value: FieldValue::Str(format_u64(u64::from(uid), &mut buf)),
            }],
        );
        Ok(true)
    }

    fn ntlm_verify(
        &self,
        request: &NtlmVerifyRequest<'_>,
        now_ns: u64,
    ) -> Result<NtlmVerified, Errno> {
        self.verifier.verify(request, now_ns, self.audit)
    }
}

/// Collect capability ids into a [`CapabilitySet`].
fn capability_set(ids: impl Iterator<Item = CapabilityId>) -> CapabilitySet {
    let mut set = CapabilitySet::empty();
    for id in ids {
        set.insert(id);
    }
    set
}

/// Map a `lib/users` validation refusal onto the stable [`Errno`] the
/// syscall reports: duplicates collide with existing state, record
/// budgets are exhaustion, a heap refusal is the heap's, and every other
/// refusal is a malformed field.
fn parse_errno(err: ParseError) -> Errno {
    match err {
        ParseError::OutOfMemory => Errno::OutOfMemory,
        ParseError::DuplicateUsername
        | ParseError::DuplicateUserId
        | ParseError::DuplicateGroupName
        | ParseError::DuplicateGroupId => Errno::AlreadyExists,
        ParseError::TooManyUsers | ParseError::TooManyGroups => Errno::NoSpace,
        ParseError::TooLong | ParseError::LineTooLong => Errno::LengthOutOfRange,
        _ => Errno::OutOfRange,
    }
}

/// Map a store refusal onto the stable [`Errno`] the syscall reports.
fn store_errno(err: NtlmStoreError) -> Errno {
    match err {
        NtlmStoreError::OutOfMemory => Errno::OutOfMemory,
        NtlmStoreError::TooMany => Errno::NoSpace,
        NtlmStoreError::TooLong
        | NtlmStoreError::Header
        | NtlmStoreError::Record
        | NtlmStoreError::Order => Errno::OutOfRange,
    }
}

#[cfg(test)]
#[path = "useradmin_tests.rs"]
mod tests;
