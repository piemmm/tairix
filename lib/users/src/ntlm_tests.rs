//! Unit tests for the NT-hash store.

use alloc::vec::Vec;

use tairix_crypto::ntlm::NtHash;

use super::{NtlmStanding, NtlmStore, NtlmStoreError, MAX_NTLM_LEN, NTLM_FORMAT_HEADER};
use crate::{Uid, MAX_USERS};

const HASH: [u8; 16] = [
    0xa4, 0xf4, 0x9c, 0x40, 0x65, 0x10, 0xbd, 0xca, 0xb6, 0x82, 0x4e, 0xe7, 0xc3, 0x0f, 0xd8, 0x52,
];

const TEXT: &[u8] = b"tairix-ntlm-v1\n1000:waiting\n1001:ready:a4f49c406510bdcab6824ee7c30fd852\n";

fn ready(store: &NtlmStore, uid: u32) -> Option<[u8; 16]> {
    match store.standing(Uid(uid))? {
        NtlmStanding::Ready(hash) => Some(*hash.as_bytes()),
        NtlmStanding::Waiting => None,
    }
}

fn waiting(store: &NtlmStore, uid: u32) -> bool {
    matches!(store.standing(Uid(uid)), Some(NtlmStanding::Waiting))
}

#[test]
fn a_store_round_trips_through_its_one_spelling() {
    let store = NtlmStore::parse(TEXT).expect("parses");
    assert_eq!(store.len(), 2);
    assert!(waiting(&store, 1000));
    assert_eq!(ready(&store, 1001), Some(HASH));
    assert!(store.standing(Uid(1002)).is_none(), "off");
    assert_eq!(&*store.serialise().expect("held"), TEXT);
    let empty = NtlmStore::new().serialise().expect("held");
    assert_eq!(&*empty, b"tairix-ntlm-v1\n");
    assert!(NtlmStore::parse(&empty).expect("parses").is_empty());
}

#[test]
fn anything_but_that_spelling_is_refused_at_its_line() {
    let refused = |text: &[u8]| {
        NtlmStore::parse(text)
            .map(|_| ())
            .map_err(|e| (e.line, e.kind))
    };
    assert_eq!(refused(b""), Err((None, NtlmStoreError::Record)));
    assert_eq!(
        refused(b"tairix-ntlm-v2\n"),
        Err((Some(1), NtlmStoreError::Header))
    );
    assert_eq!(
        refused(b"tairix-ntlm-v1\n1000:waiting"),
        Err((None, NtlmStoreError::Record)),
        "the last line ends in a newline"
    );
    for line in [
        &b"01000:waiting"[..],
        b"1000:Waiting",
        b"1000:waiting:",
        b"1000:ready",
        b"1000:ready:A4F49C406510BDCAB6824EE7C30FD852",
        b"1000:ready:a4f49c406510bdcab6824ee7c30fd8",
        b"1000:ready:a4f49c406510bdcab6824ee7c30fd85200",
        b"1000:ready:a4f49c406510bdcab6824ee7c30fd852:x",
        b"",
        b" 1000:waiting",
        b"4294967296:waiting",
        b"1000:\xffwaiting",
    ] {
        let mut text = Vec::from(&b"tairix-ntlm-v1\n"[..]);
        text.extend_from_slice(line);
        text.push(b'\n');
        assert_eq!(
            refused(&text),
            Err((Some(2), NtlmStoreError::Record)),
            "{:?}",
            core::str::from_utf8(line)
        );
    }
    assert_eq!(
        refused(b"tairix-ntlm-v1\n1001:waiting\n1000:waiting\n"),
        Err((Some(3), NtlmStoreError::Order))
    );
    assert_eq!(
        refused(b"tairix-ntlm-v1\n1000:waiting\n1000:waiting\n"),
        Err((Some(3), NtlmStoreError::Order)),
        "a repeat is out of order"
    );
}

#[test]
fn the_bounds_hold_one_record_per_account_and_no_more() {
    let mut store = NtlmStore::new();
    for uid in 0..u32::try_from(MAX_USERS).expect("fits") {
        assert_eq!(store.turn_on(Uid(u32::MAX - uid)), Ok(true));
        assert!(store.capture(Uid(u32::MAX - uid), NtHash::from_bytes([0xff; 16])));
    }
    let full = store.serialise().expect("held");
    assert_eq!(
        full.len(),
        MAX_NTLM_LEN,
        "the longest store is the bound exactly"
    );
    assert_eq!(NtlmStore::parse(&full).expect("parses").len(), MAX_USERS);
    assert_eq!(store.turn_on(Uid(0)), Err(NtlmStoreError::TooMany));

    let mut over = Vec::from(&full[..]);
    over.extend_from_slice(b"0:waiting\n");
    assert_eq!(
        NtlmStore::parse(&over).map(|_| ()).map_err(|e| e.kind),
        Err(NtlmStoreError::TooLong)
    );
    let mut many = Vec::from(&b"tairix-ntlm-v1\n"[..]);
    for uid in 0..=MAX_USERS {
        many.extend_from_slice(alloc::format!("{uid}:waiting\n").as_bytes());
    }
    assert!(many.len() <= MAX_NTLM_LEN);
    let refused = NtlmStore::parse(&many).map(|_| ()).expect_err("refused");
    assert_eq!(
        (refused.line, refused.kind),
        (Some(MAX_USERS + 2), NtlmStoreError::TooMany)
    );
    assert_eq!(NTLM_FORMAT_HEADER, "tairix-ntlm-v1");
}

#[test]
fn turning_on_off_forgetting_and_capturing_move_one_account_only() {
    let mut store = NtlmStore::new();
    assert_eq!(store.turn_on(Uid(1001)), Ok(true));
    assert_eq!(store.turn_on(Uid(1000)), Ok(true));
    assert_eq!(store.turn_on(Uid(1001)), Ok(false), "already on");
    assert!(store.capture(Uid(1001), NtHash::from_bytes(HASH)));
    assert!(
        !store.capture(Uid(1001), NtHash::from_bytes([0; 16])),
        "only a waiting account captures"
    );
    assert!(
        !store.capture(Uid(7), NtHash::from_bytes(HASH)),
        "nor one that is off"
    );
    assert_eq!(ready(&store, 1001), Some(HASH));
    assert_eq!(
        &*store.serialise().expect("held"),
        TEXT,
        "kept in uid order"
    );

    let copy = store.try_clone().expect("held");
    assert_eq!(&*copy.serialise().expect("held"), TEXT);

    assert!(store.forget_password(Uid(1001)));
    assert!(waiting(&store, 1001));
    assert!(!store.forget_password(Uid(1001)), "nothing left to forget");
    assert!(store.turn_off(Uid(1000)));
    assert!(!store.turn_off(Uid(1000)));
    assert!(store.standing(Uid(1000)).is_none());
    let uids: Vec<u32> = store.entries().map(|(uid, _)| uid.0).collect();
    assert_eq!(uids, [1001]);
    assert_eq!(ready(&copy, 1001), Some(HASH), "the copy is its own");
}
