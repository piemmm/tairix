//! The engine's own reckoning; its behaviour end to end is
//! `tests/sme.rs`'s, against the simulated radio.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use tairix_abi::driver::wlan_channel::{BssRecord, BSS_TABLE_MAX};
use tairix_abi::wlan::{signal_at_quality, Band, Channel, JoinFailure, SIGNAL_BAR_EDGES};

use super::join::sae_failure;
use super::link::thresholds_around;
use super::scan::take_record;
use crate::ie::{self, id};
use crate::sae::SaeFailure;
use crate::select::{ROAM_HIGH_DBM, ROAM_LOW_DBM};
use crate::status::{CHALLENGE_FAIL, FINITE_CYCLIC_GROUP_NOT_SUPPORTED, UNSPECIFIED_FAILURE};
use crate::MacAddress;

#[test]
fn thresholds_bracket_the_signal_at_the_edges_that_matter() {
    for signal in -100i8..=-30 {
        let (low, high) = thresholds_around(signal);
        assert!(low < high, "{signal}");
        assert!(
            low < signal && signal < high || high == 0,
            "{signal}: {low}..{high}"
        );
    }
    assert_eq!(thresholds_around(-68), (ROAM_LOW_DBM, ROAM_HIGH_DBM));
    let top_bar = signal_at_quality(SIGNAL_BAR_EDGES[2]);
    assert_eq!(
        thresholds_around(-76),
        (signal_at_quality(SIGNAL_BAR_EDGES[0]), ROAM_LOW_DBM)
    );
    assert_eq!(
        thresholds_around(-58),
        (top_bar, 0),
        "nothing to report above the top bar's edge"
    );
}

#[test]
fn thresholds_hold_off_a_signal_hovering_at_an_edge() {
    let (low, high) = thresholds_around(ROAM_LOW_DBM - 1);
    assert!(
        low < ROAM_LOW_DBM - 2 && high > ROAM_LOW_DBM,
        "{low}..{high}"
    );
}

#[test]
fn sae_failures_name_the_password_only_once_the_commit_was_accepted() {
    assert_eq!(
        sae_failure(SaeFailure::Confirm, true).0,
        JoinFailure::WrongPassphrase
    );
    assert_eq!(
        sae_failure(SaeFailure::Retries, true).0,
        JoinFailure::WrongPassphrase
    );
    assert_eq!(
        sae_failure(SaeFailure::Retries, false).0,
        JoinFailure::NoAnswer
    );
    assert_eq!(
        sae_failure(SaeFailure::Refused(CHALLENGE_FAIL), true),
        (JoinFailure::WrongPassphrase, CHALLENGE_FAIL)
    );
    assert_eq!(
        sae_failure(SaeFailure::Refused(UNSPECIFIED_FAILURE), false),
        (JoinFailure::Refused, UNSPECIFIED_FAILURE)
    );
    assert_eq!(
        sae_failure(SaeFailure::Refused(17), true),
        (JoinFailure::Refused, 17)
    );
    assert_eq!(
        sae_failure(SaeFailure::UnsupportedGroup, false),
        (JoinFailure::Unsupported, FINITE_CYCLIC_GROUP_NOT_SUPPORTED)
    );
    assert_eq!(
        sae_failure(SaeFailure::Crypto, true).0,
        JoinFailure::SecurityCheck
    );
}

fn record_ies(ssid: &[u8]) -> Vec<u8> {
    let mut ies = Vec::new();
    ie::push(&mut ies, id::SSID, ssid).unwrap();
    ies
}

#[test]
fn records_fold_by_bssid_and_stop_at_the_table_bound() {
    let ies = record_ies(b"home");
    let record = |last: u8, signal_dbm: i8| BssRecord {
        bssid: MacAddress::new([2, 0, 0, 0, 1, last]),
        channel: Channel::new(Band::Ghz2_4, 6).unwrap(),
        signal_dbm,
        beacon_interval: 100,
        capability: 0x0401,
        age_ms: 0,
        ies: &ies,
    };
    let mut found = BTreeMap::new();
    take_record(&mut found, &record(1, -70));
    take_record(&mut found, &record(1, -60));
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[&MacAddress::new([2, 0, 0, 0, 1, 1])].signal_dbm,
        -60,
        "the latest record wins"
    );
    let broken = [0u8, 40, 1];
    take_record(
        &mut found,
        &BssRecord {
            ies: &broken,
            ..record(2, -50)
        },
    );
    assert_eq!(found.len(), 1, "unreadable elements are left out");
    for last in 0..=u8::MAX {
        take_record(&mut found, &record(last, -50));
    }
    assert_eq!(found.len(), BSS_TABLE_MAX);
}
