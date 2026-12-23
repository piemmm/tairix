//! A neighbour table whose allocator refuses gives up nothing for the entry it
//! could not make.
//!
//! A full table's index is rebuilt now and then as entries come and go, so
//! making room does not by itself guarantee the newcomer a place.

use tairix_abi::driver::net::MacAddress;
use tairix_abi::time::Duration64;
use tairix_fuzzseed::meter::{refusing_after, Metered};
use tairix_net::addr::{IpAddr, Ipv4Addr};
use tairix_net::neigh::{LookupResult, NeighborConfig, NeighborState, NeighborTable};

#[global_allocator]
static ALLOCATOR: Metered = Metered;

const KEY: tairix_hash::HashSeed =
    tairix_hash::HashSeed::from_words(0x4E45_4947_4800_0001, 0x4E45_4947_4800_0002);
const MAC: MacAddress = MacAddress([0x02, 0, 0, 0, 0, 1]);
/// Seven eighths of a power of two: as full as the index gets before it grows,
/// so removals leave it spent places only a rebuild reclaims.
const CAPACITY: usize = 448;
/// Newcomers to a full table, enough for its index to need several rebuilds.
const NEWCOMERS: usize = 4 * CAPACITY;

fn ip(n: u32) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(0x0A00_0000 | n))
}

/// The addresses that fill the table, then the newcomers.
fn addresses() -> (Vec<IpAddr>, Vec<IpAddr>) {
    let mut all = (0..).map(ip);
    (
        all.by_ref().take(CAPACITY).collect(),
        all.take(NEWCOMERS).collect(),
    )
}

fn empty() -> NeighborTable {
    NeighborTable::new(CAPACITY, NeighborConfig::default(), KEY)
}

fn held(table: &NeighborTable) -> Vec<(IpAddr, NeighborState, Option<MacAddress>)> {
    table.iter().collect()
}

#[test]
fn a_refused_resolution_abandons_no_other() {
    let mut table = empty();
    let (first, newcomers) = addresses();
    for ip in first {
        table.lookup(ip, Duration64::ZERO);
    }
    let mut refusals = 0;
    for newcomer in newcomers {
        let before = held(&table);
        match refusing_after(0, || table.lookup(newcomer, Duration64::ZERO)) {
            LookupResult::Refused => {
                refusals += 1;
                assert_eq!(held(&table), before);
                table.lookup(newcomer, Duration64::ZERO);
            }
            found => assert_eq!(
                found,
                LookupResult::Pending {
                    abandoned: Some(before[0].0)
                }
            ),
        }
        assert_eq!(table.len(), CAPACITY);
    }
    assert!(refusals > 0, "the index never needed the allocator");
}

#[test]
fn a_refused_neighbour_displaces_no_other() {
    let mut table = empty();
    let (first, newcomers) = addresses();
    for ip in first {
        table.learn(ip, MAC);
    }
    let mut refusals = 0;
    for newcomer in newcomers {
        let before = held(&table);
        refusing_after(0, || table.learn(newcomer, MAC));
        if table.entry(newcomer).is_none() {
            refusals += 1;
            assert_eq!(held(&table), before);
            table.learn(newcomer, MAC);
        }
        assert_eq!(table.entry(before[0].0), None);
        assert_eq!(table.len(), CAPACITY);
    }
    assert!(refusals > 0, "the index never needed the allocator");
}
