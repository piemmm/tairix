//! Host unit tests for the [`FontService`] dispatcher.
//!
//! Fixtures are built from the small committed assets
//! (`mono/Inconsolata-EX.ttf`, static; `inter/Inter-Variable.ttf`, variable;
//! `mono/NotoSansHebrew-ExtraCondensed.ttf`, static and tiny) through the
//! in-memory [`MemoryStore`] and the real [`discover`] scan, so the whole
//! discovery-to-serve pipeline is exercised end to end without any
//! `/System/Fonts` and without the multi-megabyte CJK companion faces.

use std::path::PathBuf;

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::font_ipc::{
    decode_glyphs_reply, decode_metrics_reply, decode_outlines_reply, FamilyKey, FontRequest,
    FontStretch, FontStyle, FontWeight, GlyphRun, Synthesis, FONT_MAX_GLYPH_REPLY,
    FONT_MAX_GLYPH_RUN, FONT_MAX_OUTLINE_REPLY, FONT_MAX_PIXEL_HEIGHT, FONT_MIN_PIXEL_HEIGHT,
};
use tairix_abi::Errno;
use tairix_fontface::{AxisSetting, Face};
use tairix_log::DiscardSink;
use tairix_reclaim::{PressureBand, ReportedPressure};
use tairix_theme::{FontSpec, TextRole, ThemeRegistry};
use tairix_visible::is_hidden;

use crate::discovery::discover;
use crate::discovery::fixtures::{MemoryFamily, MemoryStore, TalliedStore, Tally};
use crate::service::{interface_text, FaceCache, FontService, Form, GlyphCache, Maps};

/// A machine with plenty of RAM, so a test that is not about the bound gets
/// a cache that comfortably holds what it asks for.
const ROOMY_MACHINE_BYTES: u64 = 64 << 30;

/// The workspace root (the fontd crate is `userland/system/fontd`).
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("workspace root")
}

/// Read a committed asset's bytes by its path under `lib/font/assets/`.
fn asset(rel: &str) -> Vec<u8> {
    std::fs::read(workspace_root().join("lib/font/assets").join(rel)).expect("committed asset")
}

/// A cache built exactly as the `Run` binary builds one — the shared
/// classification and the shared RAM-derived budget — but from a gauge the
/// test drives and a sink a host test has nowhere to send records to.
fn cache_for(total_ram_bytes: u64, band: PressureBand) -> (GlyphCache, &'static ReportedPressure) {
    static SINK: DiscardSink = DiscardSink;
    let gauge: &'static ReportedPressure = Box::leak(Box::new(ReportedPressure::unknown()));
    gauge.report(band);
    (
        crate::service::glyph_cache(total_ram_bytes, gauge, &SINK, crate::service::TEST_HASH_KEY),
        gauge,
    )
}

/// A roomy-cache service discovered from `store`.
fn discover_roomy<'a>(store: &mut MemoryStore<'a>) -> FontService<'a> {
    let (cache, _gauge) = cache_for(ROOMY_MACHINE_BYTES, PressureBand::Normal);
    discover(store, cache, &DiscardSink).expect("discovers")
}

/// A single-family `mono` store: the static, monospace committed face.
fn mono_only_store(mono: &[u8]) -> MemoryStore<'_> {
    MemoryStore {
        dirs: vec![(
            "mono",
            MemoryFamily {
                manifest: "label = Mono\nkind = monospace\nface = Inconsolata-EX.ttf\n",
                faces: vec![("Inconsolata-EX.ttf", mono)],
            },
        )],
    }
}

/// One glyph record: the geometry and the coverage bytes.
type Rendered = (u32, u32, u32, i32, Vec<u8>);

/// Ask for a run and return every record the batch answered.
fn request_glyphs(
    svc: &mut FontService<'_>,
    family: FamilyKey,
    scalars: &[char],
    pixel_height: u32,
    weight: FontWeight,
) -> Result<Vec<Rendered>, Errno> {
    let mut reply = vec![0u8; FONT_MAX_GLYPH_REPLY];
    let n = svc.handle(
        &FontRequest::Glyphs {
            family,
            scalars: GlyphRun::new(scalars).expect("a well-formed run"),
            pixel_height,
            weight,
        }
        .to_le_bytes(),
        &mut reply,
    );
    decode_glyphs_reply(&reply[..n]).map(|batch| {
        batch
            .glyphs()
            .iter()
            .map(|g| (g.width, g.height, g.advance, g.left, g.coverage.to_vec()))
            .collect()
    })
}

/// Ask for one scalar, as a run of one.
fn request_glyph(
    svc: &mut FontService<'_>,
    family: FamilyKey,
    scalar: char,
    pixel_height: u32,
    weight: FontWeight,
) -> Result<Rendered, Errno> {
    let batch = request_glyphs(svc, family, &[scalar], pixel_height, weight)?;
    batch.into_iter().next().ok_or(Errno::NotFound)
}

#[test]
fn the_glyph_cache_reports_under_a_renderable_label() {
    use tairix_abi::sysinfo::CACHE_LABEL_MAX;

    let (cache, _gauge) = cache_for(ROOMY_MACHINE_BYTES, PressureBand::Normal);
    let ledger = cache
        .ledger()
        .expect("the glyph cache is a classified reclaim cache");
    let record = ledger.to_record().expect("the label fits the wire record");
    assert_eq!(record.label(), "fontd.glyphs");
    assert!(record.label().len() <= CACHE_LABEL_MAX);
}

#[test]
fn an_unknown_family_key_fails_closed() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let unknown = FamilyKey::new("nope").expect("a well-formed key");
    assert_eq!(
        request_glyph(&mut svc, unknown, 'A', 28, FontWeight::REGULAR),
        Err(Errno::NotFound)
    );

    let mut reply = vec![0u8; FONT_MAX_GLYPH_REPLY];
    let n = svc.handle(
        &FontRequest::Metrics {
            family: unknown,
            pixel_height: 28,
            weight: FontWeight::REGULAR,
        }
        .to_le_bytes(),
        &mut reply,
    );
    assert_eq!(decode_metrics_reply(&reply[..n]), Err(Errno::NotFound));
}

#[test]
fn proportional_and_monospace_families_report_distinct_metrics() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let inter = asset("inter/Inter-Variable.ttf");
    let mut store = MemoryStore {
        dirs: vec![
            (
                "mono",
                MemoryFamily {
                    manifest: "label = Mono\nkind = monospace\nface = Inconsolata-EX.ttf\n",
                    faces: vec![("Inconsolata-EX.ttf", &mono)],
                },
            ),
            (
                "inter",
                MemoryFamily {
                    manifest: "label = Inter\nkind = proportional\nface = Inter-Variable.ttf\n",
                    faces: vec![("Inter-Variable.ttf", &inter)],
                },
            ),
        ],
    };
    let mut svc = discover_roomy(&mut store);

    let mut reply = vec![0u8; FONT_MAX_GLYPH_REPLY];
    let n = svc.handle(
        &FontRequest::Metrics {
            family: FamilyKey::new("mono").expect("key"),
            pixel_height: 28,
            weight: FontWeight::REGULAR,
        }
        .to_le_bytes(),
        &mut reply,
    );
    let mono_metrics = decode_metrics_reply(&reply[..n]).expect("mono metrics decode");
    assert!(
        mono_metrics.monospace_advance > 0,
        "a monospace family reports its uniform advance"
    );

    let n = svc.handle(
        &FontRequest::Metrics {
            family: FamilyKey::new("inter").expect("key"),
            pixel_height: 28,
            weight: FontWeight::REGULAR,
        }
        .to_le_bytes(),
        &mut reply,
    );
    let inter_metrics = decode_metrics_reply(&reply[..n]).expect("inter metrics decode");
    assert_eq!(
        inter_metrics.monospace_advance, 0,
        "a proportional family never reports a monospace advance"
    );
    assert_eq!(mono_metrics.pixel_height, 28);
    assert_eq!(inter_metrics.pixel_height, 28);
}

/// The printable-ASCII scalar whose advance the `wght` axis moves furthest
/// in the face `bytes` describe.
///
/// Probed rather than named outright: a capital's advance barely moves with
/// weight (its side bearings absorb the thicker stem), so a hard-coded letter
/// can hide a genuine variation behind pixel rounding, while the
/// widest-moving glyph shows it at any usable size.
fn most_weight_sensitive_scalar(bytes: &[u8]) -> char {
    let instance = |weight: FontWeight| {
        Face::parse_instance(
            bytes,
            &[AxisSetting {
                tag: *b"wght",
                value: f32::from(weight.axis_value()),
            }],
        )
        .expect("a variable face instances at a standard weight")
    };
    let light = instance(FontWeight::REGULAR);
    let heavy = instance(FontWeight::BOLD);
    (0x21..0x7F)
        .filter_map(|code| {
            let light_advance = light.advance(light.glyph_for(code)?).ok()?;
            let heavy_advance = heavy.advance(heavy.glyph_for(code)?).ok()?;
            Some((heavy_advance - light_advance, code))
        })
        .max()
        .and_then(|(_, code)| char::from_u32(code))
        .expect("the face maps printable ASCII")
}

#[test]
fn a_variable_faces_bold_advance_differs_from_its_regular_advance() {
    let inter = asset("inter/Inter-Variable.ttf");
    let mut store = MemoryStore {
        dirs: vec![(
            "inter",
            MemoryFamily {
                manifest: "label = Inter\nkind = proportional\nface = Inter-Variable.ttf\n",
                faces: vec![("Inter-Variable.ttf", &inter)],
            },
        )],
    };
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("inter").expect("key");
    let scalar = most_weight_sensitive_scalar(&inter);

    let regular = request_glyph(&mut svc, key, scalar, 32, FontWeight::REGULAR).expect("regular");
    let bold = request_glyph(&mut svc, key, scalar, 32, FontWeight::BOLD).expect("bold");

    assert_ne!(
        regular.2, bold.2,
        "a real wght axis must change the reported advance"
    );
    let regular_ink: u32 = regular.4.iter().map(|&c| u32::from(c)).sum();
    let bold_ink: u32 = bold.4.iter().map(|&c| u32::from(c)).sum();
    assert!(
        bold_ink > regular_ink,
        "a heavier real instance must ink more of the glyph"
    );
}

#[test]
fn a_static_faces_synthetic_bold_leaves_the_advance_unchanged() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");

    let regular = request_glyph(&mut svc, key, 'H', 28, FontWeight::REGULAR).expect("regular");
    let bold = request_glyph(&mut svc, key, 'H', 28, FontWeight::BOLD).expect("bold");

    assert_eq!(
        regular.2, bold.2,
        "synthetic emboldening must never move the advance a client laid out with"
    );
    assert_eq!(regular.0, bold.0, "geometry width stays put");
    assert_eq!(regular.1, bold.1, "geometry height stays put");
    let regular_ink: u32 = regular.4.iter().map(|&c| u32::from(c)).sum();
    let bold_ink: u32 = bold.4.iter().map(|&c| u32::from(c)).sum();
    assert!(
        bold_ink > regular_ink,
        "the synthetic stroke must still ink more of the glyph"
    );
}

#[test]
fn a_glyph_request_is_served_from_cache_on_a_second_call() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");

    let first = request_glyph(&mut svc, key, 'g', 24, FontWeight::REGULAR).expect("first");
    let second = request_glyph(&mut svc, key, 'g', 24, FontWeight::REGULAR).expect("second");
    assert_eq!(
        first, second,
        "a cache hit must serve the same bytes a miss did"
    );
}

/// Set difference of two faces' mapped codepoints: every scalar `a` maps
/// that `b` does not, leaving out those that draw nothing, which the service
/// answers without consulting a face.
fn mapped_only_in<'x>(a: &'x Face<'_>, b: &'x Face<'_>) -> impl Iterator<Item = u32> + 'x {
    a.mapped()
        .iter()
        .map(|&(code, _)| code)
        .filter(|&code| char::from_u32(code).is_some_and(|scalar| !is_hidden(scalar)))
        .filter(|code| b.glyph_for(*code).is_none())
}

#[test]
fn resolution_walks_primary_then_companion_then_fallback_then_replacement() {
    let hebrew_bytes = asset("mono/NotoSansHebrew-ExtraCondensed.ttf");
    let mono_bytes = asset("mono/Inconsolata-EX.ttf");
    let inter_bytes = asset("inter/Inter-Variable.ttf");

    // Probe real coverage with the same engine the service uses, so the test
    // picks scalars that genuinely exercise each resolution step rather than
    // guessing at font content.
    let hebrew_face = Face::parse(&hebrew_bytes).expect("hebrew face parses");
    let mono_face = Face::parse(&mono_bytes).expect("mono face parses");
    let inter_face = Face::parse(&inter_bytes).expect("inter face parses");

    let own_primary_scalar = char::from_u32(
        mapped_only_in(&hebrew_face, &mono_face)
            .next()
            .expect("the Hebrew face maps something the companion does not"),
    )
    .expect("a valid scalar");

    // A scalar the companion (second, Latin) face covers but the Hebrew
    // primary does not — resolved from the second face in the family's own
    // list.
    let own_companion_scalar = 'A';
    assert!(hebrew_face
        .glyph_for(u32::from(own_companion_scalar))
        .is_none());
    assert!(mono_face
        .glyph_for(u32::from(own_companion_scalar))
        .is_some());

    // A scalar only the fallback family's face covers.
    let fallback_only = mapped_only_in(&inter_face, &hebrew_face)
        .find(|&code| mono_face.glyph_for(code).is_none())
        .and_then(char::from_u32)
        .expect("Inter maps something neither of the family's own faces do");

    let mut store = MemoryStore {
        dirs: vec![
            (
                "test-order",
                MemoryFamily {
                    manifest: "label = Order\nkind = proportional\n\
                               face = NotoSansHebrew-ExtraCondensed.ttf\n\
                               face = Inconsolata-EX.ttf\nfallback = test-fallback\n",
                    faces: vec![
                        ("NotoSansHebrew-ExtraCondensed.ttf", &hebrew_bytes),
                        ("Inconsolata-EX.ttf", &mono_bytes),
                    ],
                },
            ),
            (
                "test-fallback",
                MemoryFamily {
                    manifest: "label = Fallback\nkind = fallback\nface = Inter-Variable.ttf\n",
                    faces: vec![("Inter-Variable.ttf", &inter_bytes)],
                },
            ),
        ],
    };
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("test-order").expect("key");

    assert!(
        request_glyph(&mut svc, key, own_primary_scalar, 28, FontWeight::REGULAR).is_ok(),
        "a scalar the primary face maps must resolve from it"
    );
    assert!(
        request_glyph(&mut svc, key, own_companion_scalar, 28, FontWeight::REGULAR).is_ok(),
        "a scalar only the companion face maps must still resolve within the family"
    );
    assert!(
        request_glyph(&mut svc, key, fallback_only, 28, FontWeight::REGULAR).is_ok(),
        "a scalar only the fallback family maps must resolve through it"
    );

    // A scalar no face anywhere maps still renders — U+FFFD from the
    // primary — never a refusal for lack of coverage.
    let never_mapped = '\u{10FFFF}';
    match request_glyph(&mut svc, key, never_mapped, 28, FontWeight::REGULAR) {
        Ok((_, _, _, _, coverage)) => {
            assert!(
                coverage.iter().any(|&c| c > 0),
                "the U+FFFD fallback must have visible ink"
            );
        }
        Err(err) => {
            // Only acceptable when the primary face itself maps no
            // replacement glyph at all — the documented, structurally
            // defensive edge case.
            assert_eq!(err, Errno::NotFound);
            assert!(hebrew_face.glyph_for(0xFFFD).is_none());
        }
    }
}

#[test]
fn two_families_sharing_a_fallback_face_key_the_cache_separately() {
    let mono_bytes = asset("mono/Inconsolata-EX.ttf");
    let inter_bytes = asset("inter/Inter-Variable.ttf");
    let hebrew_bytes = asset("mono/NotoSansHebrew-ExtraCondensed.ttf");

    let hebrew_face = Face::parse(&hebrew_bytes).expect("hebrew face parses");
    let mono_face = Face::parse(&mono_bytes).expect("mono face parses");
    let inter_face = Face::parse(&inter_bytes).expect("inter face parses");

    // A scalar neither `family-a`'s own face (mono) nor `family-b`'s own
    // face (inter) maps, but the shared fallback does.
    let shared_scalar = mapped_only_in(&hebrew_face, &mono_face)
        .find(|&code| inter_face.glyph_for(code).is_none())
        .and_then(char::from_u32)
        .expect("the Hebrew face maps something neither Latin face does");

    let mut store = MemoryStore {
        dirs: vec![
            (
                "family-a",
                MemoryFamily {
                    manifest: "label = A\nkind = proportional\nface = Inconsolata-EX.ttf\n\
                               fallback = shared-fallback\n",
                    faces: vec![("Inconsolata-EX.ttf", &mono_bytes)],
                },
            ),
            (
                "family-b",
                MemoryFamily {
                    manifest: "label = B\nkind = proportional\nface = Inter-Variable.ttf\n\
                               fallback = shared-fallback\n",
                    faces: vec![("Inter-Variable.ttf", &inter_bytes)],
                },
            ),
            (
                "shared-fallback",
                MemoryFamily {
                    manifest: "label = Fallback\nkind = fallback\n\
                               face = NotoSansHebrew-ExtraCondensed.ttf\n",
                    faces: vec![("NotoSansHebrew-ExtraCondensed.ttf", &hebrew_bytes)],
                },
            ),
        ],
    };
    let mut svc = discover_roomy(&mut store);
    let family_a = FamilyKey::new("family-a").expect("key");
    let family_b = FamilyKey::new("family-b").expect("key");

    assert!(request_glyph(&mut svc, family_a, shared_scalar, 28, FontWeight::REGULAR).is_ok());
    assert_eq!(svc.cache.len(), 1);
    assert!(request_glyph(&mut svc, family_b, shared_scalar, 28, FontWeight::REGULAR).is_ok());
    assert_eq!(
        svc.cache.len(),
        2,
        "the same physical glyph from two different requesting families must not collide"
    );
    // Repeating family A's request must hit the existing entry, not grow it.
    assert!(request_glyph(&mut svc, family_a, shared_scalar, 28, FontWeight::REGULAR).is_ok());
    assert_eq!(svc.cache.len(), 2);
}

#[test]
fn a_size_outside_the_permitted_range_is_refused() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");
    for height in [
        FONT_MIN_PIXEL_HEIGHT - 1,
        FONT_MAX_PIXEL_HEIGHT + 1,
        0,
        u32::MAX,
    ] {
        let mut reply = vec![0u8; FONT_MAX_GLYPH_REPLY];
        let n = svc.handle(
            &FontRequest::Glyphs {
                family: key,
                scalars: GlyphRun::new(&['A']).expect("a well-formed run"),
                pixel_height: height,
                weight: FontWeight::REGULAR,
            }
            .to_le_bytes(),
            &mut reply,
        );
        assert_eq!(
            decode_glyphs_reply(&reply[..n]).err(),
            Some(Errno::LengthOutOfRange),
            "pixel height {height} must stay refused"
        );
    }
}

#[test]
fn no_band_empties_the_atlas_below_its_reserve() {
    // Every glyph the desktop draws is served from here, so a service that
    // gave its atlas up would re-rasterise the whole visible text of every
    // client, per repaint, exactly when the machine can least afford it. The
    // atlas therefore declares an irreducible reserve no band takes.
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let (cache, gauge) = cache_for(ROOMY_MACHINE_BYTES, PressureBand::Normal);
    let mut svc = discover(&mut store, cache, &DiscardSink).expect("discovers");
    let key = FamilyKey::new("mono").expect("key");

    assert!(request_glyph(&mut svc, key, 'A', 28, FontWeight::REGULAR).is_ok());
    assert_eq!(svc.cache.len(), 1);

    for band in [
        PressureBand::Mild,
        PressureBand::Moderate,
        PressureBand::Severe,
        PressureBand::Critical,
    ] {
        gauge.report(band);
        assert_eq!(svc.trim_cache(), 0, "{band:?} took the reserve");
        assert_eq!(svc.cache.len(), 1, "{band:?}");
    }

    // And the reserve is fillable, not merely keepable: a glyph not seen
    // before is still rasterised *and* retained at the deepest band.
    assert!(
        request_glyph(&mut svc, key, 'B', 28, FontWeight::REGULAR).is_ok(),
        "the service still rasterises"
    );
    assert_eq!(svc.cache.len(), 2, "the reserve still admits");
}

#[test]
fn a_machine_that_answered_no_ram_reading_rasterises_every_glyph_uncached() {
    // Fail closed to uncached rather than to a hand-picked ceiling: the
    // budget is zero, so the reserve is zero too, and the service is correct
    // and merely slower.
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let (cache, _gauge) = cache_for(0, PressureBand::Normal);
    let mut svc = discover(&mut store, cache, &DiscardSink).expect("discovers");
    let key = FamilyKey::new("mono").expect("key");

    assert!(request_glyph(&mut svc, key, 'A', 28, FontWeight::REGULAR).is_ok());
    assert_eq!(svc.cache.len(), 0);
    assert!(request_glyph(&mut svc, key, 'A', 28, FontWeight::REGULAR).is_ok());
    assert_eq!(svc.cache.len(), 0);
    assert_eq!(svc.trim_cache(), 0);
}

#[test]
fn a_malformed_request_fails_closed_with_an_error_frame() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");
    let mut request = FontRequest::Glyphs {
        family: key,
        scalars: GlyphRun::new(&['A']).expect("a well-formed run"),
        pixel_height: 28,
        weight: FontWeight::REGULAR,
    }
    .to_le_bytes();
    request[0] ^= 0xFF;
    let mut reply = vec![0u8; FONT_MAX_GLYPH_REPLY];
    let n = svc.handle(&request, &mut reply);
    assert_eq!(
        decode_glyphs_reply(&reply[..n]).err(),
        Some(Errno::BadMagic)
    );
}

#[test]
fn a_run_is_answered_whole_and_in_order_at_a_desktop_size() {
    // The measured burst this batching removes: a window opening asked for
    // 32 glyphs one call at a time. At the sizes a desktop draws text the
    // whole run fits one reply, and it comes back in the order it was asked
    // for — which is what lets the client pair the records with its run.
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");

    let scalars: Vec<char> = ('A'..='Z').chain('0'..='5').collect();
    assert_eq!(scalars.len(), FONT_MAX_GLYPH_RUN);
    let batch = request_glyphs(&mut svc, key, &scalars, 28, FontWeight::REGULAR).expect("a batch");
    assert_eq!(
        batch.len(),
        FONT_MAX_GLYPH_RUN,
        "the longest permitted run fits one reply at a desktop size"
    );
    for (scalar, record) in scalars.iter().zip(&batch) {
        let alone =
            request_glyph(&mut svc, key, *scalar, 28, FontWeight::REGULAR).expect("one glyph");
        assert_eq!(
            *record, alone,
            "{scalar:?} must be the same glyph asked for in a run or alone"
        );
    }
}

#[test]
fn a_run_too_large_for_one_frame_is_answered_as_a_prefix() {
    // A glyph at the tallest permitted size is a large fraction of the reply
    // frame, so the batch answers what fits and says how many; the client
    // asks again for the remainder. It always answers at least one, or the
    // client could never make progress.
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");

    let scalars: Vec<char> = ('A'..='Z').collect();
    let batch = request_glyphs(
        &mut svc,
        key,
        &scalars,
        FONT_MAX_PIXEL_HEIGHT,
        FontWeight::REGULAR,
    )
    .expect("a batch");
    assert!(!batch.is_empty(), "a successful batch answers at least one");
    assert!(
        batch.len() < scalars.len(),
        "{} records of {} cannot all fit one frame at the tallest size",
        batch.len(),
        scalars.len()
    );
    // The prefix is the head of the run, so the remainder the client asks
    // for again starts exactly where this stopped.
    for (scalar, record) in scalars.iter().zip(&batch) {
        let alone = request_glyph(
            &mut svc,
            key,
            *scalar,
            FONT_MAX_PIXEL_HEIGHT,
            FontWeight::REGULAR,
        )
        .expect("one glyph");
        assert_eq!(*record, alone, "{scalar:?} must be the run's own prefix");
    }
}

/// A monospace family's cell width at `pixel_height`: the advance every
/// glyph of a character grid steps by.
fn cell_width(svc: &mut FontService<'_>, family: FamilyKey, pixel_height: u32) -> u32 {
    let mut reply = vec![0u8; FONT_MAX_GLYPH_REPLY];
    let n = svc.handle(
        &FontRequest::Metrics {
            family,
            pixel_height,
            weight: FontWeight::REGULAR,
        }
        .to_le_bytes(),
        &mut reply,
    );
    decode_metrics_reply(&reply[..n])
        .expect("metrics decode")
        .monospace_advance
}

#[test]
fn a_monospace_family_is_drawn_into_its_character_cell() {
    // A character grid steps by one advance per column, so a glyph belongs
    // *in* that cell: the client blits at the cell origin and the engine
    // fits the outline to the cell as it rasterises. Served tight to its own
    // ink instead, every glyph carries a bearing the grid rounds away and a
    // width that agrees with the column only by luck.
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");
    for pixel_height in [13, 16, 28] {
        let cell = cell_width(&mut svc, key, pixel_height);
        assert!(cell > 0, "the monospace face reports a cell");
        for scalar in ['i', 'M', 'g', '.', ' '] {
            let (width, height, advance, left, coverage) =
                request_glyph(&mut svc, key, scalar, pixel_height, FontWeight::REGULAR)
                    .expect("a covered scalar");
            assert_eq!(
                width, cell,
                "{scalar:?} at {pixel_height}px is not one cell"
            );
            assert_eq!(advance, cell, "{scalar:?} does not advance one cell");
            assert_eq!(left, 0, "{scalar:?} carries a bearing the grid cannot use");
            assert_eq!(height, pixel_height);
            assert_eq!(coverage.len(), (width * height) as usize);
        }
    }
}

#[test]
fn the_character_grid_is_sharp_at_the_terminal_size() {
    // The reader's complaint, as a number. A grid glyph fitted to its cell
    // puts its stems on whole pixels; drawn at the face's own subpixel
    // advance it lands between them and antialiases into two grey columns,
    // which is what a blurry terminal is. Measured over printable ASCII at
    // the size a terminal opens at, fitting takes the share of fully-opaque
    // ink from an eighth of the glyph to a third.
    const SOLID_SHARE_PERCENT: usize = 25;
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");
    let (mut ink, mut solid) = (0usize, 0usize);
    for code in 0x21..0x7F {
        let scalar = char::from_u32(code).expect("printable ASCII");
        let (.., coverage) =
            request_glyph(&mut svc, key, scalar, 13, FontWeight::REGULAR).expect("covered");
        for sample in coverage {
            ink += usize::from(sample > 0);
            solid += usize::from(sample == u8::MAX);
        }
    }
    assert!(ink > 0, "printable ASCII drew no ink at all");
    assert!(
        solid * 100 / ink >= SOLID_SHARE_PERCENT,
        "only {}% of inked pixels are solid; the grid has gone soft",
        solid * 100 / ink
    );
}

#[test]
fn a_border_character_is_pixel_exact_and_tiles() {
    // Box Drawing and Block Elements exist to tile: a rule has to join its
    // neighbours and a full block has to abut the next with no seam. An
    // outline gives that only where its hairlines land on pixel boundaries,
    // so a grid draws them as geometry instead — the same geometry the
    // compiled-in console atlas is built from, at whatever cell the desktop
    // asks for. Emboldening them would break the tiling, so a bold border is
    // the same picture as a regular one.
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");
    for weight in [FontWeight::REGULAR, FontWeight::BOLD] {
        let (width, height, advance, left, rule) =
            request_glyph(&mut svc, key, '─', 13, weight).expect("a border rule");
        assert_eq!(advance, width, "a rule occupies exactly its cell");
        assert_eq!(left, 0);
        assert!(
            rule.iter().all(|&s| s == 0 || s == u8::MAX),
            "an antialiased rule cannot join its neighbours"
        );
        assert!(
            (0..width)
                .all(|column| (0..height)
                    .any(|row| rule[(row * width + column) as usize] == u8::MAX)),
            "the rule stops short of its cell edge and leaves a gap"
        );
        let (.., block) = request_glyph(&mut svc, key, '█', 13, weight).expect("a full block");
        assert!(
            block.iter().all(|&sample| sample == u8::MAX),
            "a full block is not solid, so a filled area will show seams"
        );
    }
}

#[test]
fn a_proportional_family_is_still_drawn_tight_to_its_ink() {
    // The cell is a monospace family's contract, not every family's: text
    // laid out by per-glyph advance needs the ink and its bearing, and
    // squaring it into a column would space it like a typewriter.
    let inter = asset("inter/Inter-Variable.ttf");
    let mut store = MemoryStore {
        dirs: vec![(
            "inter",
            MemoryFamily {
                manifest: "label = Inter\nkind = proportional\nface = Inter-Variable.ttf\n",
                faces: vec![("Inter-Variable.ttf", &inter)],
            },
        )],
    };
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("inter").expect("key");
    let narrow = request_glyph(&mut svc, key, 'i', 28, FontWeight::REGULAR).expect("i");
    let wide = request_glyph(&mut svc, key, 'W', 28, FontWeight::REGULAR).expect("W");
    assert!(
        narrow.0 < wide.0 && narrow.2 < wide.2,
        "a proportional family must keep each glyph's own width and advance"
    );
}

#[test]
fn a_wide_scalar_does_not_lend_its_two_cells_to_a_narrow_one() {
    // A face maps many scalars onto one glyph — every scalar it does not
    // cover falls back to the replacement — and how many cells that glyph is
    // drawn across is a property of the *scalar*, not the glyph. Ask for a
    // double-width one first and the cache must not then serve its two-cell
    // bitmap for a single-width scalar that resolved to the same glyph.
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("key");
    let cell = cell_width(&mut svc, key, 16);
    let wide = request_glyph(&mut svc, key, 'あ', 16, FontWeight::REGULAR).expect("uncovered");
    assert_eq!(wide.0, cell * 2, "a double-width scalar reserves two cells");
    assert_eq!(wide.2, cell * 2);
    let narrow = request_glyph(&mut svc, key, '\u{FFFD}', 16, FontWeight::REGULAR)
        .expect("the replacement is covered");
    assert_eq!(narrow.0, cell, "the replacement itself is one cell wide");
    assert_eq!(narrow.2, cell);
}

// ---------------------------------------------------------------------
// Outlines: the geometry a vector consumer draws text from
// ---------------------------------------------------------------------

/// Ask for a run's outlines and return the decoded batch's own facts:
/// the header geometry and one `(em, advance, contours, segments, synth)`
/// per glyph.
type Outlined = (u32, f64, u32, u32, Synthesis);

/// The requested family's own `(em, ascent, descent, line gap)`.
type FamilyUnits = (u32, i32, i32, i32);

fn request_outlines(
    svc: &mut FontService<'_>,
    family: FamilyKey,
    scalars: &[char],
    weight: FontWeight,
    style: FontStyle,
    stretch: FontStretch,
) -> Result<(FamilyUnits, Vec<Outlined>), Errno> {
    let mut reply = vec![0u8; FONT_MAX_OUTLINE_REPLY];
    let n = svc.handle(
        &FontRequest::Outlines {
            family,
            scalars: GlyphRun::new(scalars).expect("a well-formed run"),
            weight,
            style,
            stretch,
        }
        .to_le_bytes(),
        &mut reply,
    );
    decode_outlines_reply(&reply[..n]).map(|batch| {
        (
            (
                batch.units_per_em,
                batch.ascent,
                batch.descent,
                batch.line_gap,
            ),
            batch
                .glyphs()
                .iter()
                .map(|g| {
                    (
                        g.units_per_em,
                        g.advance.to_f64(),
                        g.contours,
                        g.segments,
                        g.synth,
                    )
                })
                .collect(),
        )
    })
}

/// A store holding the variable proportional face under two keys: one
/// claiming the `sans-serif` generic, one claiming none.
fn generic_store(inter: &[u8]) -> MemoryStore<'_> {
    MemoryStore {
        dirs: vec![
            (
                "inter",
                MemoryFamily {
                    manifest: "label = Inter\nkind = proportional\nface = Inter-Variable.ttf\n",
                    faces: vec![("Inter-Variable.ttf", inter)],
                },
            ),
            (
                "noto-sans",
                MemoryFamily {
                    manifest: "label = Noto Sans\nkind = proportional\n\
                               generic = sans-serif\nface = Inter-Variable.ttf\n",
                    faces: vec![("Inter-Variable.ttf", inter)],
                },
            ),
        ],
    }
}

#[test]
fn an_outline_reply_states_the_family_geometry_and_real_contours() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);

    let (header, glyphs) = request_outlines(
        &mut svc,
        FamilyKey::new("mono").expect("a key"),
        &['A', ' '],
        FontWeight::REGULAR,
        FontStyle::Normal,
        FontStretch::NORMAL,
    )
    .expect("the run outlines");

    assert!(header.0 >= 16, "the primary face states a real em");
    assert!(header.1 > 0, "the primary face states an ascent");
    assert_eq!(glyphs.len(), 2);

    let (em, advance, contours, segments, synth) = glyphs[0];
    assert_eq!(em, header.0, "one face, so the record's em is the family's");
    assert!(advance > 0.0, "a letter advances the pen");
    assert!(contours > 0 && segments > 0, "`A` has geometry");
    // A static face cannot furnish a heavier weight, but Regular asks for
    // none, so nothing is left for the caller to complete.
    assert!(synth.is_none());

    // A space is ink-less: no contours, and the pen still advances.
    let (_, space_advance, space_contours, _, _) = glyphs[1];
    assert_eq!(space_contours, 0);
    assert!(space_advance > 0.0);
}

#[test]
fn a_variable_face_renders_the_weight_rather_than_reporting_a_synthesis() {
    let inter = asset("inter/Inter-Variable.ttf");
    let mut store = MemoryStore {
        dirs: vec![(
            "inter",
            MemoryFamily {
                manifest: "label = Inter\nkind = proportional\nface = Inter-Variable.ttf\n",
                faces: vec![("Inter-Variable.ttf", &inter)],
            },
        )],
    };
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("inter").expect("a key");
    let ask = |svc: &mut FontService<'_>, weight| {
        request_outlines(
            svc,
            key,
            &['n'],
            weight,
            FontStyle::Normal,
            FontStretch::NORMAL,
        )
        .expect("the run outlines")
        .1[0]
    };

    let regular = ask(&mut svc, FontWeight::REGULAR);
    let bold = ask(&mut svc, FontWeight::BOLD);
    let between = ask(&mut svc, FontWeight::new(550).expect("on the axis"));

    assert!(regular.4.is_none(), "a `wght` face needs no synthetic bold");
    assert!(bold.4.is_none());
    assert!(
        bold.1 > regular.1,
        "the designer's bold advances wider than the regular"
    );
    assert!(
        between.1 > regular.1 && between.1 < bold.1,
        "a weight between the named ones renders between them, not snapped"
    );
}

#[test]
fn a_face_that_cannot_lean_reports_the_shear_for_the_caller_to_apply() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);

    let (_, glyphs) = request_outlines(
        &mut svc,
        FamilyKey::new("mono").expect("a key"),
        &['A'],
        FontWeight::REGULAR,
        FontStyle::Oblique,
        FontStretch::NORMAL,
    )
    .expect("the run outlines");
    let synth = glyphs[0].4;
    assert!(
        synth.shear() > 0.0,
        "no committed face carries `slnt`, so the posture must be reported"
    );
    assert!(
        synth.bold_fraction() < f64::EPSILON,
        "an upright regular weight needs no stroke"
    );
}

#[test]
fn a_static_face_reports_the_bold_stroke_the_ramp_states() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("mono").expect("a key");
    let ask = |svc: &mut FontService<'_>, weight| {
        request_outlines(
            svc,
            key,
            &['A'],
            weight,
            FontStyle::Normal,
            FontStretch::NORMAL,
        )
        .expect("the run outlines")
        .1[0]
            .4
    };

    assert!(
        ask(&mut svc, FontWeight::REGULAR).is_none(),
        "Regular asks for no stroke at all, not merely a small one"
    );
    let bold = ask(&mut svc, FontWeight::BOLD).bold_fraction();
    let half = ask(&mut svc, FontWeight::new(550).expect("on the axis")).bold_fraction();
    // The one ramp both sides of the service use: em/24 at Bold, and
    // linear in the axis distance above Regular.
    assert!(
        (bold - 1.0 / 24.0).abs() < 1e-3,
        "{bold} is not about em/24"
    );
    assert!((half * 2.0 - bold).abs() < 1e-3);
}

#[test]
fn a_generic_family_resolves_through_the_ladder_and_an_unknown_one_does_not() {
    let inter = asset("inter/Inter-Variable.ttf");
    let mut store = generic_store(&inter);
    let mut svc = discover_roomy(&mut store);
    let ask = |svc: &mut FontService<'_>, name: &str| {
        request_outlines(
            svc,
            FamilyKey::new(name).expect("a key"),
            &['a'],
            FontWeight::REGULAR,
            FontStyle::Normal,
            FontStretch::NORMAL,
        )
    };

    // A generic a family claims resolves to that family.
    assert!(ask(&mut svc, "sans-serif").is_ok());
    // A generic nothing claims falls through to `sans-serif`, then to the
    // first selectable family — a document asking for a kind always gets a
    // face.
    assert!(ask(&mut svc, "serif").is_ok());
    assert!(ask(&mut svc, "cursive").is_ok());
    // A concrete name the store does not hold is *not* substituted, so a
    // document can try the next family it listed.
    assert_eq!(ask(&mut svc, "helvetica").err(), Some(Errno::NotFound));
}

#[test]
fn an_installed_family_wins_over_the_generic_it_is_named_after() {
    let inter = asset("inter/Inter-Variable.ttf");
    let mut store = MemoryStore {
        dirs: vec![
            (
                "serif",
                MemoryFamily {
                    manifest: "label = Serif\nkind = proportional\nface = Inter-Variable.ttf\n",
                    faces: vec![("Inter-Variable.ttf", &inter)],
                },
            ),
            (
                "noto-sans",
                MemoryFamily {
                    manifest: "label = Noto Sans\nkind = proportional\n\
                               generic = serif\nface = Inter-Variable.ttf\n",
                    faces: vec![("Inter-Variable.ttf", &inter)],
                },
            ),
        ],
    };
    let svc = discover_roomy(&mut store);
    // Both could answer `serif`; the installed family of that exact key is
    // the one that does.
    assert_eq!(
        svc.family_for_key(FamilyKey::new("serif").expect("a key")),
        Some("Serif")
    );
}

#[test]
fn an_outline_request_for_an_unknown_family_is_an_error_frame() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    assert_eq!(
        request_outlines(
            &mut svc,
            FamilyKey::new("nothing").expect("a key"),
            &['A'],
            FontWeight::REGULAR,
            FontStyle::Normal,
            FontStretch::NORMAL,
        )
        .err(),
        Some(Errno::NotFound)
    );
}

#[test]
fn an_outline_batch_answers_a_prefix_of_a_long_run() {
    let mono = asset("mono/Inconsolata-EX.ttf");
    let mut store = mono_only_store(&mono);
    let mut svc = discover_roomy(&mut store);
    let run: Vec<char> = ('a'..='z').chain('A'..='F').collect();
    assert_eq!(run.len(), FONT_MAX_GLYPH_RUN);
    let (_, glyphs) = request_outlines(
        &mut svc,
        FamilyKey::new("mono").expect("a key"),
        &run,
        FontWeight::REGULAR,
        FontStyle::Normal,
        FontStretch::NORMAL,
    )
    .expect("the run outlines");
    assert!(!glyphs.is_empty() && glyphs.len() <= run.len());
}

/// What a survey may cost `face`: its table directory, its `cmap`, and the
/// thirty bytes that say how tall its line is.
fn survey_bytes(face: &[u8]) -> usize {
    let count = usize::from(u16::from_be_bytes([face[4], face[5]]));
    let cmap = (0..count)
        .map(|i| 12 + 16 * i)
        .find(|&at| &face[at..at + 4] == b"cmap")
        .expect("a cmap record");
    let len = u32::from_be_bytes(face[cmap + 12..cmap + 16].try_into().expect("a u32"));
    12 + 16 * count + usize::try_from(len).expect("a length") + 30
}

const HEBREW: &str = "NotoSansHebrew-ExtraCondensed.ttf";
const INTER: &str = "Inter-Variable.ttf";

/// A monospace family whose fallback set is the Hebrew face then Inter, each
/// face tallying what it is asked for.
fn tallied_store<'a>(mono: &'a [u8], hebrew: &'a [u8], inter: &'a [u8]) -> TalliedStore<'a> {
    TalliedStore {
        store: MemoryStore {
            dirs: vec![
                (
                    "mono",
                    MemoryFamily {
                        manifest: "label = Mono\nkind = monospace\nface = Inconsolata-EX.ttf\n\
                                   fallback = test-fallback\n",
                        faces: vec![("Inconsolata-EX.ttf", mono)],
                    },
                ),
                (
                    "test-fallback",
                    MemoryFamily {
                        manifest: "label = Fallback\nkind = fallback\n\
                                   face = NotoSansHebrew-ExtraCondensed.ttf\n\
                                   face = Inter-Variable.ttf\n",
                        faces: vec![(HEBREW, hebrew), (INTER, inter)],
                    },
                ),
            ],
        },
        tallies: Vec::new(),
    }
}

/// A scalar only Inter maps among the three faces.
fn inter_only(mono: &[u8], hebrew: &[u8], inter: &[u8]) -> char {
    let mono = Face::parse(mono).expect("mono parses");
    let hebrew = Face::parse(hebrew).expect("hebrew parses");
    let inter = Face::parse(inter).expect("inter parses");
    let only = mapped_only_in(&inter, &mono).find(|&code| hebrew.glyph_for(code).is_none());
    only.and_then(char::from_u32)
        .expect("Inter maps something the others do not")
}

/// The families `svc` lists, each as its key and its line box.
fn listed(svc: &mut FontService<'_>) -> Vec<(FamilyKey, u16)> {
    let mut reply = vec![0u8; tairix_abi::font_ipc::FONT_MAX_FAMILIES_REPLY];
    let len = svc.families_reply(&mut reply).expect("listed");
    let list = tairix_abi::font_ipc::decode_families_reply(&reply[..len]).expect("decodes");
    list.entries()
        .iter()
        .map(|entry| (entry.key, entry.line_box()))
        .collect()
}

/// Listing the families costs each primary face its survey, once, and its
/// fallbacks nothing: a desktop lists them as it starts, and reading megabytes
/// of faces it does not draw with would hold its first picture back.
#[test]
fn listing_the_families_reads_no_face_whole() {
    let (mono, hebrew, inter) = (
        asset("mono/Inconsolata-EX.ttf"),
        asset("mono/NotoSansHebrew-ExtraCondensed.ttf"),
        asset("inter/Inter-Variable.ttf"),
    );
    let mut store = tallied_store(&mono, &hebrew, &inter);
    let mut svc = discover_roomy_from(&mut store);
    let key = FamilyKey::new("mono").expect("a key");
    // Inconsolata EX's `hhea` is 939 up and 198 down on a 1024-unit em.
    for ask in 0..2 {
        assert_eq!(listed(&mut svc), [(key, 1110)], "ask {ask}");
    }
    let tally = store.tally("Inconsolata-EX.ttf");
    assert_eq!(tally.loads, 0);
    assert_eq!(tally.read, survey_bytes(&mono), "once");
    for face in [HEBREW, INTER] {
        assert_eq!(store.tally(face), Tally::default(), "{face} is not read");
    }

    request_glyph(&mut svc, key, 'A', 28, FontWeight::REGULAR).expect("drawn");
    let drawn = store.tally("Inconsolata-EX.ttf");
    assert_eq!((drawn.loads, drawn.read), (1, tally.read));
    assert_eq!(listed(&mut svc), [(key, 1110)], "as the face itself says");
}

/// A family whose face cannot be read just now is left out of this list and
/// tried for the next; one whose face will never draw is never listed.
#[test]
fn a_family_whose_face_cannot_be_surveyed_is_not_listed() {
    let (mono, hebrew, inter) = (
        asset("mono/Inconsolata-EX.ttf"),
        asset("mono/NotoSansHebrew-ExtraCondensed.ttf"),
        asset("inter/Inter-Variable.ttf"),
    );
    let mut store = tallied_store(&mono, &hebrew, &inter);
    let mut svc = discover_roomy_from(&mut store);
    let key = FamilyKey::new("mono").expect("a key");
    store.refuse("Inconsolata-EX.ttf", 1);
    assert_eq!(listed(&mut svc), [], "refused");
    assert_eq!(listed(&mut svc), [], "its backoff");
    assert_eq!(listed(&mut svc), [(key, 1110)]);

    let mut unmapped = mono.clone();
    let count = usize::from(u16::from_be_bytes([mono[4], mono[5]]));
    let glyf = (0..count)
        .map(|i| 12 + 16 * i)
        .find(|&at| &mono[at..at + 4] == b"glyf")
        .expect("a glyf record");
    unmapped[glyf..glyf + 4].copy_from_slice(b"none");
    let mut store = tallied_store(&unmapped, &hebrew, &inter);
    let mut svc = discover_roomy_from(&mut store);
    assert_eq!(listed(&mut svc), []);
    assert_eq!(store.tally("Inconsolata-EX.ttf").loads, 0);
}

/// A scalar no face maps costs each fallback face its survey alone, never
/// the whole face, before its U+FFFD.
#[test]
fn a_scalar_no_face_maps_costs_each_fallback_face_its_survey_alone() {
    let (mono, hebrew, inter) = (
        asset("mono/Inconsolata-EX.ttf"),
        asset("mono/NotoSansHebrew-ExtraCondensed.ttf"),
        asset("inter/Inter-Variable.ttf"),
    );
    let mut store = tallied_store(&mono, &hebrew, &inter);
    let mut svc = discover_roomy_from(&mut store);
    let key = FamilyKey::new("mono").expect("a key");

    request_glyph(&mut svc, key, '\u{10FFFF}', 28, FontWeight::REGULAR).expect("U+FFFD");
    request_glyph(&mut svc, key, '\u{10FFFE}', 28, FontWeight::REGULAR).expect("U+FFFD");
    for (face, bytes) in [(HEBREW, &hebrew), (INTER, &inter)] {
        let tally = store.tally(face);
        assert_eq!(tally.loads, 0, "{face} is never read whole");
        assert_eq!(tally.read, survey_bytes(bytes), "{face}: its survey, once");
    }

    let only = inter_only(&mono, &hebrew, &inter);
    request_glyph(&mut svc, key, only, 28, FontWeight::REGULAR).expect("from Inter");
    assert_eq!(store.tally(INTER).loads, 1, "the face that maps it is read");
    assert_eq!(store.tally(HEBREW).loads, 0, "the one that does not is not");
}

/// `text` outlined from `family`: each character's em, advance, contours and
/// segments.
fn outlined(svc: &mut FontService<'_>, family: FamilyKey, text: &str) -> Vec<Outlined> {
    let run: Vec<char> = text.chars().collect();
    let (_, glyphs) = request_outlines(
        svc,
        family,
        &run,
        FontWeight::REGULAR,
        FontStyle::Normal,
        FontStretch::NORMAL,
    )
    .expect("the run outlines");
    assert_eq!(glyphs.len(), run.len());
    glyphs
}

/// What `letters` make drawn side by side.
fn side_by_side(letters: &[Outlined]) -> Outlined {
    let first = letters[0];
    letters[1..].iter().fold(first, |all, letter| {
        (
            first.0,
            all.1 + letter.1,
            all.2 + letter.2,
            all.3 + letter.3,
            first.4,
        )
    })
}

/// A ligature a family has no glyph for is drawn by the family's own letters,
/// at no cost to its fallback: the desktop's font lacks "ﬁ", which a fallback
/// face of many megabytes has.
#[test]
fn a_ligature_a_family_lacks_is_drawn_by_its_letters_and_no_other_family_is_read() {
    let (inter, noto) = (
        asset("inter/Inter-Variable.ttf"),
        asset("noto-sans/NotoSans-Variable.ttf"),
    );
    let mut store = TalliedStore {
        store: MemoryStore {
            dirs: vec![
                (
                    "inter",
                    MemoryFamily {
                        manifest: "label = Inter\nkind = proportional\n\
                                   face = Inter-Variable.ttf\nfallback = test-fallback\n",
                        faces: vec![(INTER, &inter)],
                    },
                ),
                (
                    "test-fallback",
                    MemoryFamily {
                        manifest: "label = Fallback\nkind = fallback\nface = Noto.ttf\n",
                        faces: vec![("Noto.ttf", &noto)],
                    },
                ),
            ],
        },
        tallies: Vec::new(),
    };
    let mut svc = discover_roomy_from(&mut store);
    let key = FamilyKey::new("inter").expect("a key");

    let glyphs = outlined(&mut svc, key, "\u{FB01}\u{FB04}fil");
    let (fi, ffl, f, i, l) = (glyphs[0], glyphs[1], glyphs[2], glyphs[3], glyphs[4]);
    assert_eq!(fi, side_by_side(&[f, i]));
    assert_eq!(ffl, side_by_side(&[f, f, l]));

    let rendered = |svc: &mut FontService<'_>, ch: char| {
        request_glyph(svc, key, ch, 200, FontWeight::REGULAR).expect("drawn")
    };
    let (fi, fl) = (
        rendered(&mut svc, '\u{FB01}'),
        rendered(&mut svc, '\u{FB02}'),
    );
    let (f, i) = (rendered(&mut svc, 'f'), rendered(&mut svc, 'i'));
    assert!(
        fi.2.abs_diff(f.2 + i.2) <= 1,
        "{} against {} + {}",
        fi.2,
        f.2,
        i.2
    );
    assert_ne!(fi, fl, "each ligature is kept as itself");
    assert_eq!(
        fi,
        rendered(&mut svc, '\u{FB01}'),
        "and served from the cache so"
    );

    assert_eq!(store.tally("Noto.ttf"), Tally::default(), "never touched");
}

/// A family with a ligature's own glyph in any of its faces draws that one,
/// though an earlier face maps its letters.
#[test]
fn a_family_s_own_ligature_is_drawn_before_its_letters() {
    let (inter, noto) = (
        asset("inter/Inter-Variable.ttf"),
        asset("noto-sans/NotoSans-Variable.ttf"),
    );
    let mut store = MemoryStore {
        dirs: vec![(
            "test-both",
            MemoryFamily {
                manifest: "label = Both\nkind = proportional\n\
                           face = Inter-Variable.ttf\nface = Noto.ttf\n",
                faces: vec![(INTER, &inter), ("Noto.ttf", &noto)],
            },
        )],
    };
    let mut svc = discover_roomy(&mut store);
    let key = FamilyKey::new("test-both").expect("a key");
    let own = Face::parse(&noto).expect("parses");
    let glyph = own.glyph_for(0xFB01).expect("Noto Sans has the ligature");
    let outline = own.glyph_outline(glyph).expect("outlines");
    let segments = outline.iter().map(|contour| contour.segments.len()).sum();
    let count = |n: usize| u32::try_from(n).expect("a count");
    assert_eq!(
        outlined(&mut svc, key, "\u{FB01}"),
        [(
            own.units_per_em().unsigned_abs(),
            f64::from(own.advance(glyph).expect("an advance")),
            count(outline.len()),
            count(segments),
            Synthesis::NONE,
        )]
    );
}

/// A character cell holds one glyph: a monospace family with no glyph for a
/// ligature draws the replacement there, never two letters squeezed into one
/// cell, though its text off the grid is drawn by them.
#[test]
fn a_character_cell_is_never_given_a_ligature_s_letters() {
    let (mono, hebrew, inter) = (
        asset("mono/Inconsolata-EX.ttf"),
        asset("mono/NotoSansHebrew-ExtraCondensed.ttf"),
        asset("inter/Inter-Variable.ttf"),
    );
    let mut store = tallied_store(&mono, &hebrew, &inter);
    let mut svc = discover_roomy_from(&mut store);
    let key = FamilyKey::new("mono").expect("a key");
    let glyphs = request_glyphs(
        &mut svc,
        key,
        &['\u{FB01}', char::REPLACEMENT_CHARACTER],
        28,
        FontWeight::REGULAR,
    )
    .expect("answered");
    assert_eq!(glyphs[0], glyphs[1]);
    let outlines = outlined(&mut svc, key, "\u{FB01}fi");
    assert_eq!(outlines[0], side_by_side(&outlines[1..]));
}

#[test]
fn a_scalar_that_draws_nothing_is_answered_empty_without_consulting_a_face() {
    let (mono, hebrew, inter) = (
        asset("mono/Inconsolata-EX.ttf"),
        asset("mono/NotoSansHebrew-ExtraCondensed.ttf"),
        asset("inter/Inter-Variable.ttf"),
    );
    let mut store = tallied_store(&mono, &hebrew, &inter);
    let mut svc = discover_roomy_from(&mut store);
    let key = FamilyKey::new("mono").expect("a key");

    let batch = request_glyphs(&mut svc, key, &['\n', '\u{200d}'], 28, FontWeight::REGULAR)
        .expect("answered");
    assert_eq!(batch, vec![(0, 28, 0, 0, Vec::new()); 2]);
    let (units, outlines) = request_outlines(
        &mut svc,
        key,
        &['\t', '\u{feff}'],
        FontWeight::REGULAR,
        FontStyle::Normal,
        FontStretch::NORMAL,
    )
    .expect("answered");
    assert_eq!(outlines, vec![(units.0, 0.0, 0, 0, Synthesis::NONE); 2]);
    for face in [HEBREW, INTER] {
        assert_eq!(
            store.tally(face),
            Tally::default(),
            "{face} is never touched"
        );
    }
}

/// A failed read is not remembered as "this face covers nothing", nor answered
/// meanwhile with a replacement the client would keep as the scalar's glyph:
/// the scalar is refused, and the face read again once its backoff allows.
#[test]
fn a_survey_that_failed_is_refused_meanwhile_and_tried_again() {
    let (mono, hebrew, inter) = (
        asset("mono/Inconsolata-EX.ttf"),
        asset("mono/NotoSansHebrew-ExtraCondensed.ttf"),
        asset("inter/Inter-Variable.ttf"),
    );
    let mut store = tallied_store(&mono, &hebrew, &inter);
    let mut svc = discover_roomy_from(&mut store);
    let key = FamilyKey::new("mono").expect("a key");
    let only = inter_only(&mono, &hebrew, &inter);

    store.refuse(INTER, 1);
    for ask in 0..2 {
        assert_eq!(
            request_glyph(&mut svc, key, only, 28, FontWeight::REGULAR).err(),
            Some(Errno::WouldBlock),
            "ask {ask}"
        );
    }
    assert_eq!(store.tally(INTER).loads, 0);
    request_glyph(&mut svc, key, only, 28, FontWeight::REGULAR).expect("from Inter");
    assert_eq!(store.tally(INTER).loads, 1, "it was surveyed again");
}

/// A face that goes on failing is read at doubling intervals of asks rather
/// than at every one.
#[test]
fn a_face_that_keeps_failing_is_read_ever_less_often() {
    let (mono, hebrew, inter) = (
        asset("mono/Inconsolata-EX.ttf"),
        asset("mono/NotoSansHebrew-ExtraCondensed.ttf"),
        asset("inter/Inter-Variable.ttf"),
    );
    let mut store = tallied_store(&mono, &hebrew, &inter);
    let mut svc = discover_roomy_from(&mut store);
    let key = FamilyKey::new("mono").expect("a key");
    let only = inter_only(&mono, &hebrew, &inter);
    let refusals = 1 << 20;

    store.refuse(INTER, refusals);
    for _ in 0..64 {
        assert_eq!(
            request_glyph(&mut svc, key, only, 28, FontWeight::REGULAR).err(),
            Some(Errno::WouldBlock)
        );
    }
    let reads = refusals - store.tally(INTER).refusing;
    assert_eq!(reads, 6, "asks 1, 3, 6, 11, 20 and 37 read it");
}

/// A store file that could not be opened.
struct Unopened;

impl crate::discovery::StoreFile for Unopened {
    fn size(&self) -> Result<u64, Errno> {
        Err(Errno::NotFound)
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::NotFound)
    }
}

/// A face that could not be opened is set aside for good: it covers nothing,
/// so a scalar only it might have drawn is answered with the replacement
/// rather than refused for ever.
#[test]
fn a_face_that_could_not_be_opened_is_set_aside_for_good() {
    let mut face = FaceCache::new(Box::new(crate::discovery::HandleFace::<Unopened>::new(
        None,
    )));
    assert_eq!(face.covers(Form::Own(u32::from('A'))), Maps::No);
    assert!(face.unusable());
}

/// The family the interface is set in beside the fixed-width one.
fn interface_store<'a>(inter: &'a [u8], mono: &'a [u8]) -> TalliedStore<'a> {
    TalliedStore {
        store: MemoryStore {
            dirs: vec![
                (
                    "inter",
                    MemoryFamily {
                        manifest: "label = Inter
kind = proportional
face = Inter-Variable.ttf
",
                        faces: vec![(INTER, inter)],
                    },
                ),
                (
                    "mono",
                    MemoryFamily {
                        manifest: "label = Mono
kind = monospace
face = Inconsolata-EX.ttf
",
                        faces: vec![("Inconsolata-EX.ttf", mono)],
                    },
                ),
            ],
        },
        tallies: Vec::new(),
    }
}

/// The styles a program in the built-in theme sets interface text in, once each.
fn interface_styles() -> Vec<FontSpec> {
    let themes = ThemeRegistry::with_builtins();
    let fonts = themes.active().fonts();
    let mut styles = Vec::new();
    for role in TextRole::ALL {
        let style = *fonts.spec(role);
        if role != TextRole::Monospace && !styles.contains(&style) {
            styles.push(style);
        }
    }
    styles
}

/// Printable ASCII in `style`, asked for as a client does.
fn ascii_in(svc: &mut FontService<'_>, style: FontSpec) -> Vec<Rendered> {
    let ascii: Vec<char> = (' '..='~').collect();
    let mut drawn = Vec::new();
    for run in ascii.chunks(FONT_MAX_GLYPH_RUN) {
        let glyphs = request_glyphs(
            svc,
            style.family,
            run,
            u32::from(style.size_px),
            style.weight,
        )
        .expect("answered");
        assert_eq!(glyphs.len(), run.len());
        drawn.extend(glyphs);
    }
    drawn
}

/// Once the service has drawn ahead, a program's first text in any of the
/// theme's styles is all in the cache, and is what the same request would have
/// drawn. The fixed-width face is left for the application that wants it.
#[test]
fn the_interface_s_first_text_is_drawn_before_it_is_asked_for() {
    let (inter, mono) = (
        asset("inter/Inter-Variable.ttf"),
        asset("mono/Inconsolata-EX.ttf"),
    );
    let mut store = interface_store(&inter, &mono);
    let mut svc = discover_roomy_from(&mut store);
    let mut text = interface_text();
    assert!(svc.draw_ahead(&mut text));
    assert_eq!(svc.cache.len(), FONT_MAX_GLYPH_RUN, "a request's worth");
    while svc.draw_ahead(&mut text) {}
    assert_eq!(text.next(), None);

    let styles = interface_styles();
    let held = svc.cache.len();
    assert_eq!(held, styles.len() * (' '..='~').count());
    assert_eq!(interface_text().count(), held, "each once");
    let mut plain = discover_roomy(&mut interface_store(&inter, &mono).store);
    for style in styles {
        assert_eq!(
            ascii_in(&mut svc, style),
            ascii_in(&mut plain, style),
            "{style:?}"
        );
    }
    assert_eq!(svc.cache.len(), held, "nothing was left to draw");
    assert_eq!(svc.cache.accounting().misses(), 0);
    assert_eq!(store.tally(INTER).loads, 1);
    assert_eq!(store.tally("Inconsolata-EX.ttf"), Tally::default());
}

/// A cache with no room for all of it takes what fits and evicts nothing for
/// the rest: a glyph somebody asked for is worth more than one nobody has.
#[test]
fn drawing_ahead_takes_no_other_glyph_s_place() {
    let (inter, mono) = (
        asset("inter/Inter-Variable.ttf"),
        asset("mono/Inconsolata-EX.ttf"),
    );
    let mut store = interface_store(&inter, &mono);
    let (cache, _gauge) = cache_for(256 << 20, PressureBand::Normal);
    let mut svc = discover(&mut store, cache, &DiscardSink).expect("discovers");
    let key = FamilyKey::new("inter").expect("a key");
    let asked = |svc: &mut FontService<'_>| {
        request_glyph(svc, key, 'é', 28, FontWeight::REGULAR).expect("drawn")
    };
    asked(&mut svc);

    let mut text = interface_text();
    while svc.draw_ahead(&mut text) {}
    assert!(text.next().is_some(), "there was no room for all of it");
    let held = svc.cache.len();
    assert!(held > FONT_MAX_GLYPH_RUN, "{held}");
    assert_eq!(svc.cache.accounting().evictions(), 0);
    asked(&mut svc);
    assert_eq!(svc.cache.len(), held, "still held");
}

/// A glyph a request drew first is kept as it is, not drawn again.
#[test]
fn drawing_ahead_leaves_a_glyph_already_held() {
    let (inter, mono) = (
        asset("inter/Inter-Variable.ttf"),
        asset("mono/Inconsolata-EX.ttf"),
    );
    let mut svc = discover_roomy(&mut interface_store(&inter, &mono).store);
    let (style, _) = interface_text().next().expect("some text");
    let height = u32::from(style.size_px);
    request_glyph(&mut svc, style.family, 'g', height, style.weight).expect("drawn");
    let family = svc.resolve_family(style.family).expect("installed");
    let geometry = svc.primary_geometry(family, height).expect("measured");
    let (_, key) = svc
        .source_of(style.family, family, &geometry, ('g', None), style.weight)
        .expect("resolved");
    let raster = |svc: &FontService<'_>| {
        let held = svc.cache.peek(&(), &key).expect("held");
        held.data.as_ptr()
    };
    let drawn = raster(&svc);
    assert!(svc.draw_ahead(&mut core::iter::repeat((style, 'g'))));
    assert_eq!(raster(&svc), drawn);
    assert_eq!(svc.cache.len(), 1);
}

/// Nothing is read for text that would not be kept: a machine that gave no
/// memory reading holds no glyph, and a store may lack the interface's family.
#[test]
fn nothing_is_read_to_draw_ahead_what_would_not_be_kept() {
    let (inter, mono) = (
        asset("inter/Inter-Variable.ttf"),
        asset("mono/Inconsolata-EX.ttf"),
    );
    let mut store = interface_store(&inter, &mono);
    let (cache, _gauge) = cache_for(0, PressureBand::Normal);
    let mut svc = discover(&mut store, cache, &DiscardSink).expect("discovers");
    assert!(!svc.draw_ahead(&mut interface_text()));
    assert_eq!(store.tally(INTER), Tally::default());

    let mut svc = discover_roomy(&mut mono_only_store(&mono));
    assert!(!svc.draw_ahead(&mut interface_text()));
    assert!(svc.cache.is_empty());
}

/// A face that cannot be read is tried once ahead of the requests, never at
/// each letter: every try may cost the disk's own time-out, and the tries it
/// is owed are theirs.
#[test]
fn drawing_ahead_tries_a_failing_face_once() {
    let (inter, mono) = (
        asset("inter/Inter-Variable.ttf"),
        asset("mono/Inconsolata-EX.ttf"),
    );
    let mut store = interface_store(&inter, &mono);
    let mut svc = discover_roomy_from(&mut store);
    let refusals = 8;
    store.refuse(INTER, refusals);
    assert!(!svc.draw_ahead(&mut interface_text()));
    assert_eq!(store.tally(INTER).refusing, refusals - 1);
}

/// A roomy-cache service discovered from a tallied `store`.
fn discover_roomy_from<'a>(store: &mut TalliedStore<'a>) -> FontService<'a> {
    let (cache, _gauge) = cache_for(ROOMY_MACHINE_BYTES, PressureBand::Normal);
    discover(store, cache, &DiscardSink).expect("discovers")
}
