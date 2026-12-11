//! Host tests for the NT-hash store's load and the SMB sign-in verifier.
//!
//! The verification vectors are MS-NLMP §4.2.4's worked example: user `User`,
//! domain `Domain`, password `Password`, server challenge `0123456789abcdef`,
//! whose proof `lib/crypto`'s own tests check independently.

use alloc::vec::Vec;

use tairix_abi::ntlm::NtlmVerifyRequest;
use tairix_abi::Errno;
use tairix_crypto::ntlm::NtHash;
use tairix_users::{
    AccountState, Gid, Identity, NtlmStore, StoredPassword, Uid, UserRecord, UsersDb,
    COOLDOWN_BASE_SECS, FREE_ATTEMPTS,
};

use super::{load_ntlm_store, NtlmVerifier};
use crate::test_sink::TestSink;
use crate::test_store::MockStore;

const NT_HASH: [u8; 16] = [
    0xa4, 0xf4, 0x9c, 0x40, 0x65, 0x10, 0xbd, 0xca, 0xb6, 0x82, 0x4e, 0xe7, 0xc3, 0x0f, 0xd8, 0x52,
];
const CHALLENGE: [u8; 8] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
const PROOF: [u8; 16] = [
    0x68, 0xcd, 0x0a, 0xb8, 0x51, 0xe5, 0x1c, 0x96, 0xaa, 0xbc, 0x92, 0x7b, 0xeb, 0xef, 0x6a, 0x1c,
];
const SESSION_BASE_KEY: [u8; 16] = [
    0x8d, 0xe4, 0x0c, 0xca, 0xdb, 0xc1, 0x4a, 0x82, 0xf1, 0x5c, 0xb0, 0xad, 0x0d, 0xe9, 0x5c, 0xa3,
];
/// The worked example's client challenge: the versions, time zero, `aa…aa`,
/// and the server's target info (`Domain`, `Server`).
const BLOB: [u8; 68] = [
    1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa,
    0, 0, 0, 0, 2, 0, 12, 0, b'D', 0, b'o', 0, b'm', 0, b'a', 0, b'i', 0, b'n', 0, 1, 0, 12, 0,
    b'S', 0, b'e', 0, b'r', 0, b'v', 0, b'e', 0, b'r', 0, 0, 0, 0, 0, 0, 0, 0, 0,
];
const RECORD: &str = "pbkdf2-sha256$1000$22222222222222222222222222222222$\
                      37660a26bd970e33d69e92877cb69ffb51026b036371d60523ed518ac733de6d";
const SECOND: u64 = tairix_abi::time::NANOS_PER_SEC_U64;

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn account(name: &str, uid: u32, state: AccountState) -> UserRecord {
    UserRecord::new(
        Identity {
            username: name,
            uid: Uid(uid),
            primary_gid: Gid(1000),
            supplementary_gids: &[Gid(1001), Gid(1002)],
            display_name: "",
            home: Some("/Users/test"),
            shell: Some("/System/Commands/elsh.app/Run"),
            capabilities: tairix_caps::CapabilitySet::empty(),
            state,
        },
        StoredPassword::decode(RECORD).expect("a fixture record decodes"),
    )
    .expect("valid record")
}

/// A verifier over the account `user` (uid 1000) in `state`, its sign-in
/// ready with the example's hash when `ready`, and waiting otherwise.
fn verifier(state: AccountState, ready: bool) -> NtlmVerifier {
    let users = UsersDb::new(alloc::vec![account("user", 1000, state)]).expect("valid");
    let mut store = NtlmStore::new();
    store.turn_on(Uid(1000)).expect("room");
    if ready {
        assert!(store.capture(Uid(1000), NtHash::from_bytes(NT_HASH)));
    }
    let verifier = NtlmVerifier::new();
    verifier.install(NtlmVerifier::prepare(&store, &users).expect("held"));
    verifier
}

/// The example's sign-in as `user`, sent as `name`, with `proof`.
fn verify_as(
    verifier: &NtlmVerifier,
    name: &str,
    proof: [u8; 16],
    now_ns: u64,
) -> Result<tairix_abi::ntlm::NtlmVerified, Errno> {
    let (user, domain) = (utf16le(name), utf16le("Domain"));
    let request = NtlmVerifyRequest {
        user: &user,
        domain: &domain,
        server_challenge: CHALLENGE,
        proof,
        blob: &BLOB,
    };
    verifier.verify(&request, now_ns, &TestSink::new())
}

#[test]
fn a_proof_of_the_kept_hash_answers_the_account_and_its_session_key() {
    let ready = verifier(AccountState::Active, true);
    // The name is matched as account names are, lowercased.
    let answer = verify_as(&ready, "User", PROOF, 0).expect("verifies");
    assert_eq!((answer.uid, answer.gid), (1000, 1000));
    assert_eq!(answer.groups(), &[1001, 1002]);
    assert_eq!(answer.session_base_key, SESSION_BASE_KEY);
    assert_eq!(answer.target_name(), None);
}

#[test]
fn every_refusal_but_a_cooldown_is_one_refusal() {
    let mut forged = PROOF;
    forged[0] ^= 1;
    let ready = verifier(AccountState::Active, true);
    assert_eq!(
        verify_as(&ready, "User", forged, 0).err(),
        Some(Errno::PermissionDenied)
    );
    assert_eq!(
        verify_as(&ready, "Nobody", PROOF, 0).err(),
        Some(Errno::PermissionDenied)
    );
    assert_eq!(
        verify_as(&ready, "Usér", PROOF, 0).err(),
        Some(Errno::PermissionDenied)
    );
    let waiting = verifier(AccountState::Active, false);
    assert_eq!(
        verify_as(&waiting, "User", PROOF, 0).err(),
        Some(Errno::PermissionDenied)
    );
    // A lock returns a hash to waiting; were one still kept, it is not used.
    let locked = verifier(AccountState::Locked, true);
    assert_eq!(
        verify_as(&locked, "User", PROOF, 0).err(),
        Some(Errno::PermissionDenied)
    );
}

#[test]
fn wrong_proofs_earn_a_cooldown_that_holds_even_a_right_one_back() {
    let verifier = verifier(AccountState::Active, true);
    let mut forged = PROOF;
    forged[15] ^= 1;
    for _ in 0..=FREE_ATTEMPTS {
        assert_eq!(
            verify_as(&verifier, "user", forged, 0).err(),
            Some(Errno::PermissionDenied)
        );
    }
    // One past the free attempts earned the first cooldown.
    assert_eq!(
        verify_as(&verifier, "user", PROOF, 0).err(),
        Some(Errno::Busy)
    );
    let cooled = COOLDOWN_BASE_SECS * SECOND;
    assert_eq!(
        verify_as(&verifier, "user", PROOF, cooled - 1).err(),
        Some(Errno::Busy)
    );
    assert!(verify_as(&verifier, "user", PROOF, cooled).is_ok());
    // The right proof refunded the meter: the free attempts are free again.
    for _ in 0..FREE_ATTEMPTS {
        assert_eq!(
            verify_as(&verifier, "user", forged, cooled).err(),
            Some(Errno::PermissionDenied)
        );
    }
    assert!(verify_as(&verifier, "user", PROOF, cooled).is_ok());
}

#[test]
fn a_new_table_keeps_each_accounts_meter_and_only_its_own() {
    let verifier = verifier(AccountState::Active, true);
    let mut forged = PROOF;
    forged[3] ^= 1;
    for _ in 0..=FREE_ATTEMPTS {
        let _ = verify_as(&verifier, "user", forged, 0);
    }
    let mut store = NtlmStore::new();
    store.turn_on(Uid(1000)).expect("room");
    assert!(store.capture(Uid(1000), NtHash::from_bytes(NT_HASH)));
    let same = UsersDb::new(alloc::vec![account("user", 1000, AccountState::Active)]).expect("ok");
    verifier.install(NtlmVerifier::prepare(&store, &same).expect("held"));
    assert_eq!(
        verify_as(&verifier, "user", PROOF, 0).err(),
        Some(Errno::Busy),
        "kept"
    );

    // An account re-created under the name with another uid starts afresh.
    let mut store = NtlmStore::new();
    store.turn_on(Uid(2000)).expect("room");
    assert!(store.capture(Uid(2000), NtHash::from_bytes(NT_HASH)));
    let other = UsersDb::new(alloc::vec![account("user", 2000, AccountState::Active)]).expect("ok");
    verifier.install(NtlmVerifier::prepare(&store, &other).expect("held"));
    assert_eq!(
        verify_as(&verifier, "user", PROOF, 0).map(|v| v.uid),
        Ok(2000)
    );
}

#[test]
fn only_a_waiting_account_is_waiting() {
    assert!(verifier(AccountState::Active, false).waiting(1000));
    assert!(!verifier(AccountState::Active, true).waiting(1000));
    assert!(!verifier(AccountState::Active, false).waiting(1001));
}

fn loaded(text: &[u8], protected: bool) -> (super::LoadedNtlm, Vec<u32>) {
    let mut fs = MockStore::new();
    let node = fs.add_file_with("/System/Security/Ntlm", text);
    fs.set_security(node, tairix_users::SecurityFile::Ntlm.record());
    let sink = TestSink::new();
    let loaded = crate::test_sink::with_log_level(tairix_log::Level::Info, || {
        load_ntlm_store(&mut fs, protected, &sink)
    });
    (loaded, sink.event_ids())
}

#[test]
fn the_store_loads_on_an_encrypted_root_and_is_refused_elsewhere_or_malformed() {
    let text = b"tairix-ntlm-v1\n1000:ready:a4f49c406510bdcab6824ee7c30fd852\n";
    let (store, events) = loaded(text, true);
    assert!(store.settled);
    assert_eq!(store.store.len(), 1);
    assert_eq!(events, [4047]);

    // An unencrypted disk never keeps a hash: refused, to be rewritten empty.
    let (store, events) = loaded(text, false);
    assert!(!store.settled && store.store.is_empty());
    assert_eq!(events, [4048]);
    let (store, events) = loaded(b"tairix-ntlm-v1\n", false);
    assert!(store.settled, "an empty store is no hash kept");
    assert_eq!(events, [4047]);

    let (store, events) = loaded(b"tairix-ntlm-v1\n1000:ready:zz\n", true);
    assert!(!store.settled && store.store.is_empty());
    assert_eq!(events, [4048]);

    let mut fs = MockStore::new();
    let sink = TestSink::new();
    let store = crate::test_sink::with_log_level(tairix_log::Level::Info, || {
        load_ntlm_store(&mut fs, true, &sink)
    });
    assert!(
        !store.settled,
        "a missing store is written at the first commit"
    );
    assert_eq!(sink.event_ids(), [4048]);
}
