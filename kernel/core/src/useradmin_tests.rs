//! Host tests for the `CAP_USER_ADMIN` account-administration engine
//! (`plans/CAPABILITY_USE.md` CU4): every rule the engine enforces on
//! top of the dispatch gate, the whole-or-nothing commit, and the
//! next-spawn/next-login binding semantics.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::users_admin::{
    decode_group_list, decode_user_list, gid_list_into, grant_list_into, AccountStateCode,
    CreateUser, ModifyUser, SmbSignInState, UsersAdminRequest,
};
use tairix_abi::{CapabilityId, CapabilityQuery, Errno};
use tairix_caps::CapabilitySet;
use tairix_crypto::ntlm::NtHash;
use tairix_sync::SpinLock;
use tairix_users::{
    AccountState, Gid, GroupRecord, GroupsDb, Identity, NtlmStore, PasswordRecord, SecurityFile,
    StoredPassword, Uid, UserRecord, UsersDb,
};

use crate::fs::LateIdentity;
use crate::groups::{GroupsDbSource, LateGroupsDb};
use crate::ntlm::LoadedNtlm;
use crate::test_sink::TestSink;
use crate::useradmin::{BootAccounts, UserAdminBacking, UserAdminEngine, UsersAdmin};
use crate::users::{HeldUsersDbSource, LateUsersDb, UsersDbSource};

// Each password's stored record under a `0x22` salt at the minimum accepted
// cost, carried rather than derived: a derivation costs minutes under the UB
// oracle, and the engine only ever decodes the records it is handed.
const ROOT_RECORD: &str = "pbkdf2-sha256$1000$22222222222222222222222222222222$\
                           37660a26bd970e33d69e92877cb69ffb51026b036371d60523ed518ac733de6d";
const BYRON_RECORD: &str = "pbkdf2-sha256$1000$22222222222222222222222222222222$\
                            3f9195e27c4edaa84488da91edb6e6665a46d0e14e45cdaa01241f07d1800260";
const LOVELACE_RECORD: &str = "pbkdf2-sha256$1000$22222222222222222222222222222222$\
                               ad69b426cc22ca1ccb87551738dc3d717fd88c3f9c5c62f69975cce8452bbbe9";
const PW_RECORD: &str = "pbkdf2-sha256$1000$22222222222222222222222222222222$\
                         a32365b35089aa50c3ad560acf535829dfaf7dac2e82c5eb679458e13218d66d";
const NEW_SECRET_RECORD: &str = "pbkdf2-sha256$1000$22222222222222222222222222222222$\
                                 70423014b07e8bf6d36e7ddf3b53fd934644b06eae49f93b6100ecf606a3cf60";

/// A caller holding the debug administrator's effective set.
struct AdminCaller;

impl CapabilityQuery for AdminCaller {
    fn holds(&self, cap: CapabilityId) -> bool {
        tairix_users::administrator_ceiling().contains(cap)
    }
}

/// A caller holding only the session baseline (no `CAP_TIME_SET`, …).
struct BaselineCaller;

impl CapabilityQuery for BaselineCaller {
    fn holds(&self, cap: CapabilityId) -> bool {
        tairix_users::SESSION_BASELINE.contains(&cap)
    }
}

/// One commit's writes, in the order made.
type Commit = Vec<(SecurityFile, Vec<u8>)>;

/// A recording, fault-injectable [`UserAdminBacking`].
#[derive(Default)]
struct RecordingBacking {
    persisted: SpinLock<Vec<Commit>>,
    homes: SpinLock<Vec<(String, u32, u32)>>,
    fail_persist: SpinLock<bool>,
}

impl RecordingBacking {
    fn persist_count(&self) -> usize {
        self.persisted.lock().len()
    }

    fn set_fail(&self) {
        *self.fail_persist.lock() = true;
    }

    fn clear_fail(&self) {
        *self.fail_persist.lock() = false;
    }

    /// The files the last commit wrote, in order.
    fn last_files(&self) -> Vec<SecurityFile> {
        self.persisted
            .lock()
            .last()
            .map(|commit| commit.iter().map(|(file, _)| *file).collect())
            .unwrap_or_default()
    }

    /// The store the last commit that wrote one wrote.
    fn last_store(&self) -> NtlmStore {
        let persisted = self.persisted.lock();
        let text = persisted
            .iter()
            .rev()
            .find_map(|commit| {
                commit
                    .iter()
                    .find(|(file, _)| *file == SecurityFile::Ntlm)
                    .map(|(_, text)| text.clone())
            })
            .expect("a store was written");
        NtlmStore::parse(&text).expect("the written store parses")
    }
}

impl UserAdminBacking for RecordingBacking {
    fn persist(&self, files: &[(SecurityFile, &[u8])]) -> Result<(), Errno> {
        if *self.fail_persist.lock() {
            return Err(Errno::NoSpace);
        }
        self.persisted.lock().push(
            files
                .iter()
                .map(|(file, text)| (*file, text.to_vec()))
                .collect(),
        );
        Ok(())
    }

    fn provision_home(&self, home: &str, uid: u32, gid: u32) -> Result<(), Errno> {
        self.homes.lock().push((String::from(home), uid, gid));
        Ok(())
    }
}

fn record(username: &str, uid: u32, grants: CapabilitySet, stored: &str) -> UserRecord {
    UserRecord::new(
        Identity {
            username,
            uid: Uid(uid),
            primary_gid: Gid(1000),
            supplementary_gids: &[],
            display_name: "",
            home: Some("/Users/test"),
            shell: Some("/System/Commands/elsh.app/Run"),
            capabilities: grants,
            state: AccountState::Active,
        },
        StoredPassword::decode(stored).expect("a fixture record decodes"),
    )
    .expect("valid record")
}

struct Fixture {
    engine: UserAdminEngine,
    users_cell: &'static LateUsersDb,
    identity_cell: &'static LateIdentity,
    groups_cell: &'static LateGroupsDb,
    backing: &'static RecordingBacking,
    sink: &'static TestSink,
}

/// Build an engine over a two-account, two-group state on an encrypted root
/// with every account's SMB sign-in off.
fn fixture() -> Fixture {
    fixture_with(
        LoadedNtlm {
            store: NtlmStore::new(),
            settled: true,
        },
        true,
    )
}

/// Build an engine over a two-account, two-group state with `ntlm` as the
/// store the unlock read, on a root `protected` or not, with the boot
/// databases installed into the live cells exactly as the boot path does.
fn fixture_with(ntlm: LoadedNtlm, protected: bool) -> Fixture {
    let admin_grants = tairix_users::administrator_ceiling();
    let mut baseline = CapabilitySet::empty();
    for cap in tairix_users::SESSION_BASELINE {
        baseline.insert(*cap);
    }
    let users = UsersDb::new(alloc::vec![
        record("root", 1000, admin_grants, ROOT_RECORD),
        record("ada", 1001, baseline, BYRON_RECORD),
    ])
    .expect("valid users db");
    let groups = GroupsDb::new(alloc::vec![
        GroupRecord::new("wheel", Gid(1000)).expect("valid group"),
        GroupRecord::new("staff", Gid(1001)).expect("valid group"),
    ])
    .expect("valid groups db");

    let sink: &'static TestSink = crate::forever(Box::new(TestSink::new()));
    let users_cell: &'static LateUsersDb = crate::forever(Box::new(LateUsersDb::new()));
    let identity_cell: &'static LateIdentity = crate::forever(Box::new(LateIdentity::new()));
    users_cell
        .install(HeldUsersDbSource::new(
            users.serialise().expect("serialises").into_bytes(),
        ))
        .expect("boot install");
    identity_cell
        .install(crate::groups::build_identity_table(&users, &groups, sink).expect("boot verify"))
        .expect("boot install");
    let groups_cell: &'static LateGroupsDb = crate::forever(Box::new(LateGroupsDb::new()));
    groups_cell.publish(groups.serialise().expect("serialises").into_bytes());
    let backing: &'static RecordingBacking = crate::forever(Box::new(RecordingBacking::default()));
    sink.clear();

    Fixture {
        engine: UserAdminEngine::new(
            BootAccounts {
                users,
                groups,
                ntlm,
                protected,
            },
            users_cell,
            identity_cell,
            groups_cell,
            backing,
            sink,
        )
        .expect("the engine builds"),
        users_cell,
        identity_cell,
        groups_cell,
        backing,
        sink,
    }
}

fn served_db(users_cell: &LateUsersDb) -> UsersDb {
    let text = users_cell.text().expect("served text");
    let text = String::from(core::str::from_utf8(&text).expect("utf8"));
    UsersDb::parse(&text).expect("served text parses")
}

fn handle(fixture: &Fixture, request: &UsersAdminRequest<'_>) -> Result<u64, Errno> {
    fixture.engine.handle(0, &AdminCaller, request, &mut [])
}

#[test]
fn create_user_provisions_home_persists_and_binds_at_next_resolution() {
    let f = fixture();
    let mut grant_backing = [0u8; 8];
    let grants = grant_list_into(
        &[CapabilityId::FS_ACCESS, CapabilityId::PROC_SPAWN],
        &mut grant_backing,
    )
    .expect("fits");
    let mut gid_backing = [0u8; 4];
    let supplementary_gids = gid_list_into(&[1001], &mut gid_backing).expect("fits");
    let request = UsersAdminRequest::CreateUser(CreateUser {
        username: "grace",
        uid: 1002,
        primary_gid: 1001,
        supplementary_gids,
        display_name: "Grace Hopper",
        home: "/Users/grace",
        shell: "/System/Commands/elsh.app/Run",
        grants,
        password_record: LOVELACE_RECORD,
    });
    assert_eq!(handle(&f, &request), Ok(0));

    // Persisted, home provisioned under the new identity.
    assert_eq!(f.backing.persist_count(), 1);
    assert_eq!(
        f.backing.homes.lock().as_slice(),
        &[(String::from("/Users/grace"), 1002, 1001)]
    );

    // The next login sees the account: the served text authenticates it.
    let db = served_db(f.users_cell);
    db.authenticate("grace", b"lovelace")
        .expect("new account authenticates");

    // The next spawn resolves the new ceiling from the live table.
    let (gid, sups, ceiling) = f
        .identity_cell
        .resolve_credential(1002)
        .expect("new uid resolves");
    assert_eq!(gid.0, 1001);
    assert_eq!(sups.len(), 1);
    assert!(ceiling.contains(CapabilityId::FS_ACCESS));
    assert!(!ceiling.contains(CapabilityId::USER_ADMIN));

    // The decision was audited as applied (the commit's identity
    // re-verification emits its own record first).
    assert_eq!(f.sink.event_ids().last(), Some(&4045));
}

#[test]
fn a_grant_the_caller_does_not_hold_is_never_minted() {
    let f = fixture();
    // A baseline caller tries to create an account holding CAP_TIME_SET.
    let mut grant_backing = [0u8; 2];
    let grants = grant_list_into(&[CapabilityId::TIME_SET], &mut grant_backing).expect("fits");
    let mut gid_backing = [0u8; 0];
    let supplementary_gids = gid_list_into(&[], &mut gid_backing).expect("fits");
    let request = UsersAdminRequest::CreateUser(CreateUser {
        username: "mallory",
        uid: 2000,
        primary_gid: 1000,
        supplementary_gids,
        display_name: "",
        home: "/Users/mallory",
        shell: "/System/Commands/elsh.app/Run",
        grants,
        password_record: PW_RECORD,
    });
    assert_eq!(
        f.engine.handle(1001, &BaselineCaller, &request, &mut []),
        Err(Errno::PermissionDenied)
    );
    // Nothing changed anywhere.
    assert_eq!(f.backing.persist_count(), 0);
    assert!(served_db(f.users_cell).lookup("mallory").is_none());
    assert_eq!(f.sink.event_ids().last(), Some(&4046));

    // The same widening through SetGrants is refused too.
    let mut grant_backing = [0u8; 2];
    let grants = grant_list_into(&[CapabilityId::TIME_SET], &mut grant_backing).expect("fits");
    assert_eq!(
        f.engine.handle(
            1001,
            &BaselineCaller,
            &UsersAdminRequest::SetGrants {
                username: "ada",
                grants,
            },
            &mut [],
        ),
        Err(Errno::PermissionDenied)
    );
}

#[test]
fn the_last_active_administrator_is_protected() {
    let f = fixture();
    // Deleting the only administrator is refused.
    assert_eq!(
        handle(&f, &UsersAdminRequest::DeleteUser { username: "root" }),
        Err(Errno::PermissionDenied)
    );
    // Locking the only administrator is refused.
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::SetAccountState {
                username: "root",
                locked: true,
            },
        ),
        Err(Errno::PermissionDenied)
    );
    // Stripping CAP_USER_ADMIN from the only administrator is refused.
    let mut grant_backing = [0u8; 2];
    let grants = grant_list_into(&[CapabilityId::FS_ACCESS], &mut grant_backing).expect("fits");
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::SetGrants {
                username: "root",
                grants,
            },
        ),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(f.backing.persist_count(), 0);
}

#[test]
fn locking_binds_at_the_next_login_and_unlock_restores() {
    let f = fixture();
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::SetAccountState {
                username: "ada",
                locked: true,
            },
        ),
        Ok(0)
    );
    // The next login is refused indistinguishably; the identity row
    // stays resolvable, so the locked account's files keep their groups.
    let db = served_db(f.users_cell);
    assert!(db.authenticate("ada", b"byron").is_err());
    assert!(f.identity_cell.resolve_credential(1001).is_ok());

    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::SetAccountState {
                username: "ada",
                locked: false,
            },
        ),
        Ok(0)
    );
    served_db(f.users_cell)
        .authenticate("ada", b"byron")
        .expect("reactivated account authenticates");
}

#[test]
fn delete_user_removes_the_account_and_missing_targets_fail_closed() {
    let f = fixture();
    assert_eq!(
        handle(&f, &UsersAdminRequest::DeleteUser { username: "ada" }),
        Ok(0)
    );
    assert!(served_db(f.users_cell).lookup("ada").is_none());
    assert_eq!(
        f.identity_cell.resolve_credential(1001),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        handle(&f, &UsersAdminRequest::DeleteUser { username: "ada" }),
        Err(Errno::NotFound)
    );
}

#[test]
fn set_password_replaces_the_stored_record_and_rejects_malformed_ones() {
    let f = fixture();
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::SetPassword {
                username: "ada",
                password_record: NEW_SECRET_RECORD,
            },
        ),
        Ok(0)
    );
    let db = served_db(f.users_cell);
    db.authenticate("ada", b"new-secret").expect("new password");
    assert!(db.authenticate("ada", b"byron").is_err());

    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::SetPassword {
                username: "ada",
                password_record: "not-a-record",
            },
        ),
        Err(Errno::OutOfRange)
    );
}

#[test]
fn duplicate_accounts_and_groups_are_refused() {
    let f = fixture();
    let mut grant_backing = [0u8; 0];
    let grants = grant_list_into(&[], &mut grant_backing).expect("fits");
    let mut gid_backing = [0u8; 0];
    let supplementary_gids = gid_list_into(&[], &mut gid_backing).expect("fits");
    // Same name as an existing account.
    let request = UsersAdminRequest::CreateUser(CreateUser {
        username: "ada",
        uid: 3000,
        primary_gid: 1000,
        supplementary_gids,
        display_name: "",
        home: "/Users/ada2",
        shell: "/System/Commands/elsh.app/Run",
        grants,
        password_record: PW_RECORD,
    });
    assert_eq!(handle(&f, &request), Err(Errno::AlreadyExists));
    // Same gid as an existing group.
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::CreateGroup {
                name: "extra",
                gid: 1001,
            },
        ),
        Err(Errno::AlreadyExists)
    );
}

#[test]
fn a_committed_group_edit_moves_the_live_registry_the_directory_renders_from() {
    let f = fixture();
    let published = |cell: &LateGroupsDb| {
        let text = cell.text().expect("a registry is published");
        String::from_utf8(text).expect("the registry is text")
    };
    assert!(!published(f.groups_cell).contains("audio"));

    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::CreateGroup {
                name: "audio",
                gid: 2000,
            },
        ),
        Ok(0)
    );
    // The directory renders names from the published registry, so a
    // committed edit has to move it or a created group stays invisible
    // until the next boot.
    assert!(published(f.groups_cell).contains("audio:2000"));

    assert_eq!(
        handle(&f, &UsersAdminRequest::DeleteGroup { name: "audio" }),
        Ok(0)
    );
    assert!(!published(f.groups_cell).contains("audio"));
}

#[test]
fn a_refused_group_edit_leaves_the_live_registry_untouched() {
    let f = fixture();
    let before = f.groups_cell.text().expect("a registry is published");
    // Deleting a group an account references fails the identity
    // verification, so nothing is persisted and nothing is published.
    assert!(handle(&f, &UsersAdminRequest::DeleteGroup { name: "wheel" }).is_err());
    assert_eq!(f.groups_cell.text().expect("still published"), before);
}

#[test]
fn group_lifecycle_is_enforced_with_referential_integrity() {
    let f = fixture();
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::CreateGroup {
                name: "audio",
                gid: 2000,
            },
        ),
        Ok(0)
    );
    // Deleting an unreferenced group succeeds.
    assert_eq!(
        handle(&f, &UsersAdminRequest::DeleteGroup { name: "audio" }),
        Ok(0)
    );
    // Deleting a group an account references is refused: the identity
    // verification fails closed and nothing is persisted.
    let before = f.backing.persist_count();
    assert!(handle(&f, &UsersAdminRequest::DeleteGroup { name: "wheel" }).is_err());
    assert_eq!(f.backing.persist_count(), before);
    // A missing group fails closed.
    assert_eq!(
        handle(&f, &UsersAdminRequest::DeleteGroup { name: "ghost" }),
        Err(Errno::NotFound)
    );
}

#[test]
fn modify_user_replaces_identity_fields_and_provisions_a_changed_home() {
    let f = fixture();
    let mut gid_backing = [0u8; 4];
    let supplementary_gids = gid_list_into(&[1001], &mut gid_backing).expect("fits");
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::ModifyUser(ModifyUser {
                username: "ada",
                primary_gid: 1001,
                supplementary_gids,
                display_name: "Ada Lovelace",
                home: "/Users/ada",
                shell: "/System/Commands/elsh.app/Run",
            }),
        ),
        Ok(0)
    );
    // The home changed from the fixture's "/Users/test", so it was
    // provisioned under the account's identity.
    assert_eq!(
        f.backing.homes.lock().as_slice(),
        &[(String::from("/Users/ada"), 1001, 1001)]
    );
    let (gid, sups, ceiling) = f.identity_cell.resolve_credential(1001).expect("resolves");
    assert_eq!(gid.0, 1001);
    assert_eq!(sups.len(), 1);
    // The security fields are untouched by a modify.
    assert!(ceiling.contains(CapabilityId::FS_ACCESS));
    let db = served_db(f.users_cell);
    db.authenticate("ada", b"byron")
        .expect("password unchanged");
}

#[test]
fn a_failed_persist_changes_nothing() {
    let f = fixture();
    let before = served_db(f.users_cell).serialise();
    f.backing.set_fail();
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::SetAccountState {
                username: "ada",
                locked: true,
            },
        ),
        Err(Errno::NoSpace)
    );
    // The live view and the engine state are untouched.
    assert_eq!(served_db(f.users_cell).serialise(), before);
    served_db(f.users_cell)
        .authenticate("ada", b"byron")
        .expect("still active");
    assert_eq!(f.sink.event_ids().last(), Some(&4046));
}

#[test]
fn list_users_and_groups_answer_the_non_secret_view() {
    let f = fixture();
    let mut out = alloc::vec![0u8; 4096];
    let len = handle_list(&f, &UsersAdminRequest::ListUsers, &mut out);
    let response = &out[..len];
    // No password material: not even the scheme tag appears.
    assert!(!contains(response, b"pbkdf2"));
    let entries: Vec<_> = decode_user_list(response)
        .expect("decodes")
        .collect::<Result<_, _>>()
        .expect("all entries decode");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].username, "root");
    assert_eq!(entries[0].state, AccountStateCode::Active);
    assert!(entries[0]
        .grants
        .iter()
        .any(|cap| cap == CapabilityId::USER_ADMIN));
    assert_eq!(entries[1].username, "ada");

    let len = handle_list(&f, &UsersAdminRequest::ListGroups, &mut out);
    let entries: Vec<_> = decode_group_list(&out[..len])
        .expect("decodes")
        .collect::<Result<_, _>>()
        .expect("all entries decode");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "wheel");
    assert_eq!(entries[1].gid, 1001);

    // An undersized buffer fails closed whole-or-nothing.
    let mut tiny = [0u8; 8];
    assert_eq!(
        f.engine
            .handle(0, &AdminCaller, &UsersAdminRequest::ListUsers, &mut tiny),
        Err(Errno::BufferTooSmall)
    );
}

#[test]
fn a_caller_uid_past_i32_max_is_audited_in_full() {
    let f = fixture();
    let _ = f.engine.handle(
        u32::MAX,
        &AdminCaller,
        &UsersAdminRequest::ListGroups,
        &mut [],
    );
    let uid = f.sink.snapshot().into_iter().find_map(|event| {
        event
            .fields
            .into_iter()
            .find_map(|(key, value)| (key == "caller_uid").then_some(value))
    });
    assert_eq!(uid.as_deref(), Some("4294967295"));
}

fn handle_list(f: &Fixture, request: &UsersAdminRequest<'_>, out: &mut [u8]) -> usize {
    let len = f
        .engine
        .handle(0, &AdminCaller, request, out)
        .expect("list succeeds");
    usize::try_from(len).expect("fits")
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn sign_in(f: &Fixture, username: &str, on: bool) -> Result<u64, Errno> {
    handle(f, &UsersAdminRequest::SmbSignIn { username, on })
}

fn listed_sign_in(f: &Fixture, username: &str) -> SmbSignInState {
    let mut out = alloc::vec![0u8; 4096];
    let len = handle_list(f, &UsersAdminRequest::ListUsers, &mut out);
    decode_user_list(&out[..len])
        .expect("decodes")
        .map(|entry| entry.expect("an entry decodes"))
        .find(|entry| entry.username == username)
        .expect("listed")
        .smb_sign_in
}

fn digest_of(record: &str) -> [u8; 32] {
    PasswordRecord::decode(record).expect("decodes").digest()
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// `ada` turned on and her NT hash kept for the password `byron`.
fn ready_ada() -> Fixture {
    let f = fixture();
    assert_eq!(sign_in(&f, "ada", true), Ok(0));
    let hash = NtHash::of_password("byron");
    assert_eq!(
        f.engine.ntlm_capture(1001, &digest_of(BYRON_RECORD), hash),
        Ok(true)
    );
    f
}

const CHALLENGE: [u8; 8] = [7; 8];
const BLOB: [u8; 32] = [
    1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa,
    0, 0, 0, 0, 0, 0, 0, 0,
];

/// A client's NTLMv2 sign-in as `name` with `password`.
fn sign_in_over_smb(f: &Fixture, name: &str, password: &str) -> Result<u32, Errno> {
    let domain = utf16le("HALL");
    let mut identity = utf16le(&name.to_ascii_uppercase());
    identity.extend_from_slice(&domain);
    let key = NtHash::of_password(password).response_key(&identity);
    let proof = tairix_crypto::ntlm::ntlm_hmac(&key, &[&CHALLENGE, &BLOB]);
    let user = utf16le(name);
    let request = tairix_abi::ntlm::NtlmVerifyRequest {
        user: &user,
        domain: &domain,
        server_challenge: CHALLENGE,
        proof,
        blob: &BLOB,
    };
    f.engine
        .ntlm_verify(&request, 0)
        .map(|verified| verified.uid)
}

#[test]
fn smb_sign_in_turns_on_waiting_and_off_erasing_writing_the_store_alone() {
    let f = fixture();
    assert_eq!(listed_sign_in(&f, "ada"), SmbSignInState::Off);
    assert_eq!(sign_in(&f, "ada", true), Ok(0));
    assert_eq!(f.backing.last_files(), [SecurityFile::Ntlm]);
    assert_eq!(listed_sign_in(&f, "ada"), SmbSignInState::Waiting);
    let hash = NtHash::of_password("byron");
    assert_eq!(
        f.engine.ntlm_capture(1001, &digest_of(BYRON_RECORD), hash),
        Ok(true)
    );
    assert_eq!(f.sink.event_ids().last(), Some(&4049));
    assert_eq!(f.backing.last_files(), [SecurityFile::Ntlm]);
    assert_eq!(listed_sign_in(&f, "ada"), SmbSignInState::Ready);

    // On again leaves the kept hash where it is and writes nothing.
    let commits = f.backing.persist_count();
    assert_eq!(sign_in(&f, "ada", true), Ok(0));
    assert_eq!(f.backing.persist_count(), commits);
    assert_eq!(listed_sign_in(&f, "ada"), SmbSignInState::Ready);

    assert_eq!(sign_in(&f, "ada", false), Ok(0));
    assert!(f.backing.last_store().is_empty(), "off erases the hash");
    assert_eq!(listed_sign_in(&f, "ada"), SmbSignInState::Off);
    assert_eq!(
        sign_in_over_smb(&f, "ada", "byron"),
        Err(Errno::PermissionDenied)
    );
}

#[test]
fn smb_sign_in_needs_an_encrypted_root_and_an_active_account() {
    let unprotected = fixture_with(
        LoadedNtlm {
            store: NtlmStore::new(),
            settled: true,
        },
        false,
    );
    assert_eq!(sign_in(&unprotected, "ada", true), Err(Errno::NotSupported));
    assert_eq!(unprotected.sink.event_ids().last(), Some(&4046));
    assert_eq!(
        listed_sign_in(&unprotected, "ada"),
        SmbSignInState::Unavailable
    );
    assert_eq!(unprotected.backing.persist_count(), 0);

    let f = fixture();
    let lock = |locked| UsersAdminRequest::SetAccountState {
        username: "ada",
        locked,
    };
    assert_eq!(handle(&f, &lock(true)), Ok(0));
    assert_eq!(listed_sign_in(&f, "ada"), SmbSignInState::Unavailable);
    assert_eq!(sign_in(&f, "ada", true), Err(Errno::NotSupported));
    assert_eq!(handle(&f, &lock(false)), Ok(0));
    assert_eq!(sign_in(&f, "ada", true), Ok(0));
    assert_eq!(sign_in(&f, "nobody", true), Err(Errno::NotFound));
}

#[test]
fn a_password_set_lock_or_deletion_narrows_the_store_before_the_accounts() {
    let narrowing: [UsersAdminRequest<'_>; 3] = [
        UsersAdminRequest::SetPassword {
            username: "ada",
            password_record: NEW_SECRET_RECORD,
        },
        UsersAdminRequest::SetAccountState {
            username: "ada",
            locked: true,
        },
        UsersAdminRequest::DeleteUser { username: "ada" },
    ];
    for (index, request) in narrowing.iter().enumerate() {
        let f = ready_ada();
        assert_eq!(sign_in_over_smb(&f, "ada", "byron"), Ok(1001));
        assert_eq!(handle(&f, request), Ok(0));
        assert_eq!(
            f.backing.last_files(),
            [
                SecurityFile::Ntlm,
                SecurityFile::Users,
                SecurityFile::Groups
            ],
            "{request:?}"
        );
        let store = f.backing.last_store();
        let left = store.standing(Uid(1001)).is_some();
        assert_eq!(
            left,
            index < 2,
            "a deletion erases, the rest wait: {request:?}"
        );
        assert!(!matches!(
            store.standing(Uid(1001)),
            Some(tairix_users::NtlmStanding::Ready(_))
        ));
        assert_eq!(
            sign_in_over_smb(&f, "ada", "byron"),
            Err(Errno::PermissionDenied),
            "the old password no longer signs in: {request:?}"
        );
    }
}

#[test]
fn a_capture_is_kept_only_for_an_active_waiting_account_and_its_current_record() {
    let f = fixture();
    let hash = || NtHash::of_password("byron");
    // Off: nothing to wait for, so not even the operation lock is taken.
    assert_eq!(
        f.engine
            .ntlm_capture(1001, &digest_of(BYRON_RECORD), hash()),
        Ok(false)
    );
    assert_eq!(sign_in(&f, "ada", true), Ok(0));
    let commits = f.backing.persist_count();
    // A record read before the password changed is not the one held now.
    assert_eq!(
        f.engine
            .ntlm_capture(1001, &digest_of(NEW_SECRET_RECORD), hash()),
        Ok(false)
    );
    assert_eq!(f.engine.ntlm_capture(4242, &[0; 32], hash()), Ok(false));
    assert_eq!(f.backing.persist_count(), commits, "nothing written");
    assert_eq!(listed_sign_in(&f, "ada"), SmbSignInState::Waiting);
    assert_eq!(
        f.engine
            .ntlm_capture(1001, &digest_of(BYRON_RECORD), hash()),
        Ok(true)
    );
    assert_eq!(sign_in_over_smb(&f, "ada", "byron"), Ok(1001));
    assert_eq!(
        sign_in_over_smb(&f, "ADA", "byron"),
        Ok(1001),
        "names match as typed"
    );
    assert_eq!(
        sign_in_over_smb(&f, "ada", "lovelace"),
        Err(Errno::PermissionDenied)
    );
}

#[test]
fn a_store_refused_at_unlock_is_settled_and_a_failed_write_is_written_again() {
    let f = fixture_with(LoadedNtlm::unread(), true);
    assert_eq!(f.engine.settle(), Ok(()));
    assert_eq!(f.backing.last_files(), [SecurityFile::Ntlm]);
    assert!(f.backing.last_store().is_empty());
    assert_eq!(f.engine.settle(), Ok(()));
    assert_eq!(
        f.backing.persist_count(),
        1,
        "a settled store is not rewritten"
    );

    assert_eq!(sign_in(&f, "ada", true), Ok(0));
    f.backing.set_fail();
    assert_eq!(sign_in(&f, "ada", false), Err(Errno::NoSpace));
    f.backing.clear_fail();
    // Whether the failed write landed is unknown, so the next commit writes
    // the store it holds again, first.
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::CreateGroup {
                name: "audio",
                gid: 2000,
            },
        ),
        Ok(0)
    );
    assert_eq!(
        f.backing.last_files(),
        [
            SecurityFile::Ntlm,
            SecurityFile::Users,
            SecurityFile::Groups
        ]
    );
    assert!(f.backing.last_store().standing(Uid(1001)).is_some());
}

#[test]
fn an_accounts_only_commit_leaves_a_settled_store_unwritten() {
    let f = ready_ada();
    assert_eq!(
        handle(
            &f,
            &UsersAdminRequest::CreateGroup {
                name: "audio",
                gid: 2000,
            },
        ),
        Ok(0)
    );
    assert_eq!(
        f.backing.last_files(),
        [SecurityFile::Users, SecurityFile::Groups]
    );
    assert_eq!(sign_in_over_smb(&f, "ada", "byron"), Ok(1001));
}
