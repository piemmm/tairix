//! The BSS table's bound, replacement, ageing and paging.

use alloc::vec;

use tairix_abi::driver::net::MacAddress;
use tairix_abi::driver::wlan_channel::{
    BssRecord, ResultsPage, BSS_TABLE_MAX, MAX_BSS_IES, RESULTS_REPLY_MAX,
};
use tairix_abi::time::NANOS_PER_MILLI;
use tairix_abi::wlan::{Band, Channel};
use tairix_abi::Errno;

use super::{BssTable, BSS_MAX_AGE_NS};

fn record(last: u8, signal_dbm: i8, ies: &[u8]) -> BssRecord<'_> {
    BssRecord {
        bssid: MacAddress::new([2, 0, 0, 0, last / 200, last]),
        channel: Channel::new(Band::Ghz2_4, 6).unwrap(),
        signal_dbm,
        beacon_interval: 100,
        capability: 0x0401,
        age_ms: 0,
        ies,
    }
}

fn page(table: &BssTable, offset: u16, now_ns: u64) -> (u16, vec::Vec<i8>) {
    let mut out = vec![0u8; RESULTS_REPLY_MAX];
    let len = table.page(offset, 16, now_ns, &mut out).unwrap();
    let page = ResultsPage::decode(&out[..len]).unwrap();
    let total = page.total;
    (total, page.map(|record| record.signal_dbm).collect())
}

#[test]
fn a_bss_heard_again_replaces_its_entry() {
    let mut table = BssTable::default();
    table.heard(&record(1, -70, b""), 0).unwrap();
    table.heard(&record(1, -50, b""), 1).unwrap();
    assert_eq!(table.len(), 1);
    assert_eq!(page(&table, 0, 1).1, [-50]);
}

#[test]
fn a_full_table_gives_way_by_the_bss_heard_longest_ago() {
    let mut table = BssTable::default();
    for at in 0..BSS_TABLE_MAX {
        let last = u8::try_from(at).unwrap();
        table
            .heard(&record(last, -60, b""), 10 + u64::from(last))
            .unwrap();
    }
    assert_eq!(table.len(), BSS_TABLE_MAX);
    table.heard(&record(250, -40, b""), 1_000).unwrap();
    assert_eq!(table.len(), BSS_TABLE_MAX, "a flood never grows the table");
    let (total, _) = page(&table, 0, 1_000);
    assert_eq!(usize::from(total), BSS_TABLE_MAX);
    let mut seen = 0;
    let mut offset = 0;
    while usize::from(offset) < BSS_TABLE_MAX {
        let (_, signals) = page(&table, offset, 1_000);
        seen += signals.iter().filter(|signal| **signal == -40).count();
        offset += 16;
    }
    assert_eq!(seen, 1, "the newest is kept");
}

/// Regression: eviction swapped the last entry into the evicted one's place,
/// so a walk under way skipped one BSS and paged another twice.
#[test]
fn eviction_keeps_the_order_a_walk_pages_in() {
    let mut table = BssTable::default();
    let tag = |at: usize| i8::try_from(-1 - i16::try_from(at).unwrap()).unwrap();
    for at in 0..BSS_TABLE_MAX {
        let last = u8::try_from(at).unwrap();
        let heard = if at == 5 { 0 } else { 10 + u64::from(last) };
        table.heard(&record(last, tag(at), b""), heard).unwrap();
    }
    table.heard(&record(250, 1, b""), 1_000).unwrap();
    let mut walked = vec::Vec::new();
    let mut offset = 0;
    while usize::from(offset) < BSS_TABLE_MAX {
        walked.extend(page(&table, offset, 1_000).1);
        offset += 16;
    }
    let mut expected: vec::Vec<i8> = (0..BSS_TABLE_MAX).filter(|at| *at != 5).map(tag).collect();
    expected.push(1);
    assert_eq!(walked, expected);
}

#[test]
fn a_bss_not_heard_again_ages_out() {
    let mut table = BssTable::default();
    table.heard(&record(1, -60, b""), 0).unwrap();
    table.heard(&record(2, -60, b""), BSS_MAX_AGE_NS).unwrap();
    table.expire(BSS_MAX_AGE_NS + 1);
    assert_eq!(table.len(), 1);
    table.clear();
    assert!(table.is_empty());
}

#[test]
fn a_record_is_paged_with_its_age_and_the_reported_age_counts() {
    let mut table = BssTable::default();
    let old = BssRecord {
        age_ms: 500,
        ..record(1, -60, b"\x00\x04home")
    };
    table.heard(&old, 10_000 * NANOS_PER_MILLI).unwrap();
    let mut out = vec![0u8; RESULTS_REPLY_MAX];
    let len = table
        .page(0, 16, 11_000 * NANOS_PER_MILLI, &mut out)
        .unwrap();
    let record = ResultsPage::decode(&out[..len]).unwrap().next().unwrap();
    assert_eq!(record.age_ms, 1_500);
    assert_eq!(record.ies, b"\x00\x04home");
}

#[test]
fn oversized_elements_are_refused() {
    let mut table = BssTable::default();
    let big = vec![0u8; MAX_BSS_IES + 1];
    assert_eq!(
        table.heard(&record(1, -60, &big), 0),
        Err(Errno::LengthOutOfRange)
    );
    assert!(table.is_empty());
}
