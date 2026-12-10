use core::sync::atomic::{AtomicUsize, Ordering};

use tairix_log::{Event, Sink};
use tairix_reclaim::{CacheBudget, PressureBand, PressureGauge, ReportedPressure, Unpressured};
use tairix_wintersun_world::ground::Ground;

use super::{MaterialCache, TileKey};
use crate::material::{Mip, Quality};

/// A sink that only counts, so a test can tell a silent cache from a
/// refused one without a journal.
struct CountingSink(AtomicUsize);

impl Sink for CountingSink {
    fn write_event(&self, _: &Event<'_>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

static SINK: CountingSink = CountingSink(AtomicUsize::new(0));

/// Tests run on parallel threads, so the only gauge they share is one
/// nothing writes; a test that moves the band owns its gauge.
static UNPRESSURED: Unpressured = Unpressured;

fn cache(backing_bytes: usize) -> MaterialCache {
    cache_under(backing_bytes, &UNPRESSURED)
}

fn cache_under(
    backing_bytes: usize,
    pressure: &'static (dyn PressureGauge + 'static),
) -> MaterialCache {
    MaterialCache::new("wintersun-art-test", backing_bytes, pressure, &SINK)
}

fn key(ground: Ground, level: u32) -> TileKey {
    TileKey {
        ground,
        mip: Mip::new(level).expect("level is in the chain"),
    }
}

#[test]
fn a_tile_is_synthesised_once_and_then_held() {
    let mut cache = cache(256 * 1024 * 1024);
    let tile = key(Ground::Gravel, 1);

    assert!(cache.ensure(Quality::FULL, tile));
    let first: alloc::vec::Vec<_> = cache
        .peek(Quality::FULL, &tile)
        .expect("just ensured")
        .texels()
        .to_vec();

    assert!(cache.ensure(Quality::FULL, tile));
    assert_eq!(
        cache
            .peek(Quality::FULL, &tile)
            .expect("still held")
            .texels(),
        first.as_slice(),
    );
    assert_eq!(cache.len(), 1);
}

#[test]
fn an_empty_cache_holds_nothing_and_peeks_nothing() {
    let cache = cache(256 * 1024 * 1024);
    assert!(cache.is_empty());
    assert_eq!(cache.charged_bytes(), 0);
    assert!(cache
        .peek(Quality::FULL, &key(Ground::Granite, 0))
        .is_none());
}

#[test]
fn the_cache_charges_for_what_it_holds() {
    let mut cache = cache(256 * 1024 * 1024);
    assert!(cache.ensure(Quality::FULL, key(Ground::Granite, 2)));
    let charged = cache.charged_bytes();
    let payload = cache
        .peek(Quality::FULL, &key(Ground::Granite, 2))
        .expect("held")
        .payload_bytes();
    assert!(charged >= payload, "charged {charged} for {payload} bytes");
}

#[test]
fn several_materials_and_mips_coexist() {
    let mut cache = cache(256 * 1024 * 1024);
    let keys = [
        key(Ground::Granite, 0),
        key(Ground::Granite, 3),
        key(Ground::GoldenSand, 0),
        key(Ground::Water, 2),
    ];
    for &tile in &keys {
        assert!(cache.ensure(Quality::FULL, tile));
    }
    assert_eq!(cache.len(), keys.len());
    for &tile in &keys {
        let held = cache.peek(Quality::FULL, &tile).expect("held");
        assert_eq!(held.ground(), tile.ground);
        assert_eq!(held.mip(), tile.mip);
    }
}

#[test]
fn a_quality_change_stales_every_tile() {
    // The generation token's whole job: a tile synthesised at one octave
    // count must not be served for another.
    let mut cache = cache(256 * 1024 * 1024);
    let tile = key(Ground::Peat, 1);
    assert!(cache.ensure(Quality::FULL, tile));
    assert!(cache.peek(Quality::FULL, &tile).is_some());
    assert!(cache.peek(Quality::new(1), &tile).is_none());
}

#[test]
fn a_budget_too_small_for_a_tile_refuses_rather_than_fails() {
    // A machine that cannot hold the tile still gets a `false`, never an
    // error and never a panic — the caller's answer is a coarser mip.
    let mut cache = cache(64 * 1024);
    assert!(!cache.ensure(Quality::FULL, key(Ground::Granite, 0)));
    assert!(cache
        .peek(Quality::FULL, &key(Ground::Granite, 0))
        .is_none());
}

#[test]
fn pressure_gives_the_tiles_back() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    PRESSURE.report(PressureBand::Normal);
    let mut cache = cache_under(256 * 1024 * 1024, &PRESSURE);
    for level in 0..4 {
        assert!(cache.ensure(Quality::FULL, key(Ground::Gravel, level)));
    }
    assert!(!cache.is_empty());

    PRESSURE.report(PressureBand::Critical);
    let released = cache.enforce_pressure();

    assert!(released > 0, "critical pressure released nothing");
    assert!(cache.charged_bytes() < 256 * 1024 * 1024);
}

#[test]
fn a_tile_the_band_refuses_is_counted_refused_and_not_held() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    PRESSURE.report(PressureBand::Moderate);
    let mut cache = cache_under(256 * 1024 * 1024, &PRESSURE);

    assert!(!cache.ensure(Quality::FULL, key(Ground::Granite, 0)));
    let accounting = cache.cache.accounting();
    assert_eq!((accounting.misses(), accounting.refusals()), (1, 1));
    assert!(cache.is_empty());
}

#[test]
fn a_tile_the_band_admits_is_still_synthesised_and_held() {
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();
    PRESSURE.report(PressureBand::Mild);
    let mut cache = cache_under(256 * 1024 * 1024, &PRESSURE);
    let tile = key(Ground::Granite, 0);

    assert!(cache.ensure(Quality::FULL, tile));
    assert!(cache.peek(Quality::FULL, &tile).is_some());
    assert_eq!(
        cache.charged_bytes(),
        tile.mip.tile_bytes() + super::ENTRY_METADATA_BYTES
    );
}

#[test]
fn a_held_tile_is_served_beside_a_larger_one_the_budget_refuses() {
    let coarse = key(Ground::Peat, 4);
    let base = key(Ground::Peat, 0);
    let cost = |tile: TileKey| tile.mip.tile_bytes() + super::ENTRY_METADATA_BYTES;
    let backing = (0..usize::BITS)
        .map(|shift| cost(coarse) << shift)
        .find(|&backing| CacheBudget::from_backing(backing).hard() >= cost(coarse))
        .expect("some backing holds the coarse tile");
    assert!(CacheBudget::from_backing(backing).hard() < cost(base));
    let mut cache = cache(backing);

    assert!(cache.ensure(Quality::FULL, coarse));
    assert!(!cache.ensure(Quality::FULL, base));
    assert!(
        cache.ensure(Quality::FULL, coarse),
        "the held tile is served"
    );
    let accounting = cache.cache.accounting();
    assert_eq!(
        (
            accounting.hits(),
            accounting.misses(),
            accounting.refusals()
        ),
        (1, 2, 1)
    );
}

#[test]
fn a_tile_charges_what_its_level_holds() {
    let mut cache = cache(256 * 1024 * 1024);
    for level in 0..crate::material::MIP_LEVELS {
        let tile = key(Ground::Chalk, level);
        assert!(cache.ensure(Quality::FULL, tile));
        let held = cache.peek(Quality::FULL, &tile).expect("held");
        assert_eq!(held.payload_bytes(), tile.mip.tile_bytes());
        assert_eq!(
            core::mem::size_of_val(held.texels()),
            tile.mip.tile_bytes(),
            "level {level}"
        );
    }
}
