//! SAE's frame codecs and the PMKSA cache. The exchange end to end, against
//! a responder, is `tests/sae.rs`'s.

use alloc::vec::Vec;

use tairix_abi::wlan::{NetworkKey, SecurityFamily, Ssid};
use tairix_util::secret::Wiped;

use super::{
    read_commit, read_confirm, read_header, write_commit, write_confirm, Accepted, PmksaCache,
    SaeFailure, PMKSA_MAX, PMK_LIFETIME_NS, SEQ_COMMIT, SEQ_CONFIRM,
};
use crate::ie::{self, ext};
use crate::MacAddress;

const SCALAR: [u8; 32] = [0x11; 32];
const ELEMENT: [u8; 64] = [0x22; 64];

#[test]
fn a_hunting_and_pecking_commit_round_trips_with_its_bare_token() {
    let body = write_commit(false, Some(b"cookie"), &SCALAR, &ELEMENT);
    let (seq, status, rest) = read_header(&body).unwrap();
    assert_eq!((seq, status), (SEQ_COMMIT, 0));
    let frame = read_commit(false, rest).unwrap();
    assert_eq!(frame.token, Some(&b"cookie"[..]));
    assert_eq!((frame.scalar, frame.element), (SCALAR, ELEMENT));
    let bare = write_commit(false, None, &SCALAR, &ELEMENT);
    assert_eq!(read_commit(false, &bare[6..]).unwrap().token, None);
    let huge = alloc::vec![0u8; super::MAX_TOKEN + 1];
    let long = write_commit(false, Some(&huge), &SCALAR, &ELEMENT);
    assert_eq!(read_commit(false, &long[6..]), Err(SaeFailure::Malformed));
}

#[test]
fn a_hash_to_element_commit_carries_its_token_and_rejected_groups_in_elements() {
    let mut body = write_commit(true, Some(b"cookie"), &SCALAR, &ELEMENT);
    ie::push_ext(&mut body, ext::REJECTED_GROUPS, &[20, 0]).unwrap();
    let (_, status, rest) = read_header(&body).unwrap();
    assert_eq!(status, crate::status::SAE_HASH_TO_ELEMENT);
    let frame = read_commit(true, rest).unwrap();
    assert_eq!(frame.token, Some(&b"cookie"[..]));
    assert_eq!(frame.rejected, Some(&[20u8, 0][..]));
    let mut odd = write_commit(true, None, &SCALAR, &ELEMENT);
    ie::push_ext(&mut odd, ext::REJECTED_GROUPS, &[20]).unwrap();
    assert_eq!(read_commit(true, &odd[6..]), Err(SaeFailure::Malformed));
}

#[test]
fn bodies_lay_out_as_the_standard_places_their_fields() {
    // Algorithm 3, transaction, status, then group 19 (802.11-2020 Table 9-41).
    let mut pecking = Vec::from([3, 0, 1, 0, 0, 0, 19, 0]);
    pecking.extend_from_slice(b"tok");
    pecking.extend_from_slice(&SCALAR);
    pecking.extend_from_slice(&ELEMENT);
    assert_eq!(
        write_commit(false, Some(b"tok"), &SCALAR, &ELEMENT),
        pecking
    );
    // Hash-to-element: status 126, and the token in container element 255/93.
    let mut h2e = Vec::from([3, 0, 1, 0, 126, 0, 19, 0]);
    h2e.extend_from_slice(&SCALAR);
    h2e.extend_from_slice(&ELEMENT);
    h2e.extend_from_slice(&[255, 4, 93]);
    h2e.extend_from_slice(b"tok");
    assert_eq!(write_commit(true, Some(b"tok"), &SCALAR, &ELEMENT), h2e);
    let mut confirm = Vec::from([3, 0, 2, 0, 0, 0, 7, 1]);
    confirm.extend_from_slice(&[0x33; 32]);
    assert_eq!(write_confirm(0x0107, &[0x33; 32]), confirm);
}

#[test]
fn a_hash_to_element_commit_refuses_a_repeated_token_or_rejected_groups_list() {
    let mut two_tokens = write_commit(true, Some(b"cookie"), &SCALAR, &ELEMENT);
    ie::push_ext(&mut two_tokens, ext::ANTI_CLOGGING_TOKEN, b"other").unwrap();
    assert_eq!(
        read_commit(true, &two_tokens[6..]),
        Err(SaeFailure::Malformed)
    );
    let mut two_lists = write_commit(true, None, &SCALAR, &ELEMENT);
    ie::push_ext(&mut two_lists, ext::REJECTED_GROUPS, &[20, 0]).unwrap();
    ie::push_ext(&mut two_lists, ext::REJECTED_GROUPS, &[21, 0]).unwrap();
    assert_eq!(
        read_commit(true, &two_lists[6..]),
        Err(SaeFailure::Malformed)
    );
}

#[test]
fn commits_refuse_other_groups_and_short_or_trailing_bodies() {
    let body = write_commit(false, None, &SCALAR, &ELEMENT);
    let mut other_group = body.clone();
    other_group[6] = 20;
    assert_eq!(
        read_commit(false, &other_group[6..]),
        Err(SaeFailure::UnsupportedGroup)
    );
    assert_eq!(
        read_commit(false, &body[6..body.len() - 1]),
        Err(SaeFailure::Malformed)
    );
    let mut trailing = write_commit(true, None, &SCALAR, &ELEMENT);
    trailing.push(0);
    assert_eq!(
        read_commit(true, &trailing[6..]),
        Err(SaeFailure::Malformed),
        "a stray octet does not walk"
    );
    assert_eq!(read_header(&[3, 0, 1]), Err(SaeFailure::Malformed));
    assert_eq!(
        read_header(&[1, 0, 1, 0, 0, 0]),
        Err(SaeFailure::Malformed),
        "not SAE"
    );
}

#[test]
fn a_confirm_round_trips_and_refuses_another_length() {
    let body = write_confirm(7, &[0x33; 32]);
    let (seq, status, rest) = read_header(&body).unwrap();
    assert_eq!((seq, status), (SEQ_CONFIRM, 0));
    assert_eq!(read_confirm(rest), Ok((7, [0x33; 32])));
    assert_eq!(
        read_confirm(&rest[..rest.len() - 1]),
        Err(SaeFailure::Malformed)
    );
}

fn accepted(fill: u8) -> Accepted {
    let mut pmk = Wiped::new();
    pmk.copy_from_slice(&[fill; 32]);
    Accepted {
        pmk,
        pmkid: [fill; 16],
    }
}

fn network(name: &[u8]) -> NetworkKey {
    NetworkKey {
        ssid: Ssid::new(name).unwrap(),
        family: SecurityFamily::Personal,
    }
}

#[test]
fn the_cache_offers_a_live_pmk_for_its_bss_and_network_only() {
    let mut cache = PmksaCache::default();
    let ap = MacAddress::new([2, 0, 0, 0, 0, 1]);
    cache.insert(ap, network(b"home"), &accepted(1), 100);
    assert_eq!(
        cache.find(&ap, &network(b"home"), 101).map(|(_, id)| *id),
        Some([1; 16])
    );
    assert!(cache.find(&ap, &network(b"other"), 101).is_none());
    assert!(cache
        .find(&MacAddress::new([2, 0, 0, 0, 0, 2]), &network(b"home"), 101)
        .is_none());
    assert!(cache
        .find(&ap, &network(b"home"), 100 + PMK_LIFETIME_NS)
        .is_none());
    cache.insert(ap, network(b"home"), &accepted(2), 200);
    assert_eq!(
        cache.find(&ap, &network(b"home"), 201).map(|(pmk, _)| *pmk),
        Some([2; 32]),
        "replaced"
    );
    cache.remove(&ap);
    assert!(cache.find(&ap, &network(b"home"), 201).is_none());
}

#[test]
fn the_cache_is_bounded_and_forgets_by_network_and_age() {
    let mut cache = PmksaCache::default();
    let bssids: Vec<MacAddress> = (0..=u8::try_from(PMKSA_MAX).unwrap())
        .map(|i| MacAddress::new([2, 0, 0, 0, 0, i]))
        .collect();
    for (i, bssid) in (0u8..).zip(&bssids) {
        cache.insert(*bssid, network(b"home"), &accepted(i), u64::from(i));
    }
    assert!(
        cache.find(&bssids[0], &network(b"home"), 0).is_none(),
        "the oldest was evicted"
    );
    assert!(cache
        .find(&bssids[PMKSA_MAX], &network(b"home"), 0)
        .is_some());
    cache.forget(&network(b"home"));
    assert!(cache
        .find(&bssids[PMKSA_MAX], &network(b"home"), 0)
        .is_none());
    cache.insert(bssids[1], network(b"cafe"), &accepted(9), 0);
    cache.expire(PMK_LIFETIME_NS);
    assert!(cache.find(&bssids[1], &network(b"cafe"), 0).is_none());
}
