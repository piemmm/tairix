//! Unit tests for the shared icon-artwork layer.
//!
//! The crate is `no_std`, but a test module may use `std`: the shipped-asset
//! walk reads the crate's own `assets/` directory off the host filesystem.

extern crate std;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use tairix_abi::{
    AppInfoHeader, APPINFO_MAGIC, BUNDLE_ID_MAX, BUNDLE_NAME_MAX, BUNDLE_VERSION_MAX,
    LIBRARY_ICON_MAX, SYSCALL_TABLE_HASH_LEN,
};
use tairix_log::DiscardSink;
use tairix_reclaim::pressure::{PressureBand, ReportedPressure};

use super::{
    artwork_cache, artwork_kind_for_file, glyph_mask, icon_artwork_path, icon_vector_path,
    render_artwork, ArtworkCache, ArtworkKey, ArtworkOutcome, ArtworkRasteriser, ArtworkReader,
    ArtworkResolver, BundleFiles, BundleVersion, IconArtwork, IconArtworkSource, IconRequest,
    InlineArtwork, ListedBundle, NoArtwork, Resolved, Surface, MAX_ARTWORK_BYTES, VECTOR_SUFFIX,
};
use crate::glyph::IconKind;
use crate::load::ICON_KINDS;
use crate::picture::{Artwork, IconPicture};
use tairix_svg::font::NoFonts;

/// A reader over an in-memory file table that counts every read, so a test
/// can prove a second lookup for the same key served from the cache rather
/// than reading the asset again.
struct CountingReader {
    files: BTreeMap<String, Vec<u8>>,
    reads: usize,
    read_paths: Vec<String>,
}

impl CountingReader {
    fn new() -> Self {
        Self {
            files: BTreeMap::new(),
            reads: 0,
            read_paths: Vec::new(),
        }
    }

    fn with(mut self, path: &str, bytes: Vec<u8>) -> Self {
        self.files.insert(path.to_string(), bytes);
        self
    }
}

impl ArtworkReader for CountingReader {
    fn read(&mut self, path: &str) -> Option<Vec<u8>> {
        self.reads += 1;
        self.read_paths.push(path.to_string());
        self.files.get(path).cloned()
    }
}

/// A rasteriser that returns a correctly-shaped `side`×`side` block, so the
/// verified surface builds.
struct SquareRasteriser;

impl ArtworkRasteriser for SquareRasteriser {
    fn rasterise(&mut self, side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
        Some(vec![0xff; (side as usize) * (side as usize) * 4])
    }
}

/// A rasteriser whose reply is too short, so the length check rejects it.
struct ShortRasteriser;

impl ArtworkRasteriser for ShortRasteriser {
    fn rasterise(&mut self, _side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
        Some(vec![0u8; 3])
    }
}

/// A rasteriser that must never be called: the caller must refuse the input
/// before rasterisation.
struct PanicRasteriser;

impl ArtworkRasteriser for PanicRasteriser {
    fn rasterise(&mut self, _side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
        panic!("oversize input must be refused before rasterising");
    }
}

/// A cache wired like a real seat's, at a normal pressure band so it retains
/// entries.
/// Metered so a draw can be held to allocating nothing.
#[global_allocator]
static ALLOC: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

fn cache() -> ArtworkCache {
    let gauge: &'static ReportedPressure = Box::leak(Box::new(ReportedPressure::unknown()));
    gauge.report(PressureBand::Normal);
    let sink: &'static DiscardSink = Box::leak(Box::new(DiscardSink));
    artwork_cache("test.icon-artwork", 1, (1920 * 1080 * 4, 0), gauge, sink)
}

#[test]
fn icon_paths_spell_the_asset_id() {
    assert_eq!(
        icon_vector_path(IconKind::Folder).expect("room for a path"),
        "/System/Graphics/Icons/folder.svg"
    );
    assert_eq!(
        icon_artwork_path(IconKind::Folder).expect("room for a path"),
        "/System/Graphics/Icons/folder.png"
    );
    assert_eq!(
        icon_artwork_path(IconKind::DiskHard).expect("room for a path"),
        "/System/Graphics/Icons/disk-hard.png"
    );
    assert_eq!(
        icon_vector_path(IconKind::ImageSvg).expect("room for a path"),
        "/System/Graphics/Icons/image-svg-xml.svg"
    );
}

#[test]
fn artwork_kind_for_file_round_trips_every_kind_in_both_formats() {
    for kind in ICON_KINDS {
        for suffix in [".png", ".svg"] {
            let name = format!("{}{suffix}", kind.asset_id());
            assert_eq!(artwork_kind_for_file(&name), Some(kind), "{kind:?}{suffix}");
        }
    }
}

#[test]
fn artwork_kind_for_file_refuses_illegal_names() {
    // An unknown id in either class format.
    assert_eq!(artwork_kind_for_file("not-a-real-icon.png"), None);
    assert_eq!(artwork_kind_for_file("not-a-real-icon.svg"), None);
    // A known id in a format no class tier reads.
    assert_eq!(artwork_kind_for_file("folder.jpg"), None);
    // No extension at all.
    assert_eq!(artwork_kind_for_file("folder"), None);
    // An empty name, and each bare extension.
    assert_eq!(artwork_kind_for_file(""), None);
    assert_eq!(artwork_kind_for_file(".png"), None);
    assert_eq!(artwork_kind_for_file(".svg"), None);
    // A directory-bearing name (a path-traversal attempt) is not a bare id.
    assert_eq!(artwork_kind_for_file("../../etc/x.png"), None);
    assert_eq!(artwork_kind_for_file("../../etc/x.svg"), None);
    assert_eq!(artwork_kind_for_file("Icons/folder.png"), None);
    assert_eq!(artwork_kind_for_file("Icons/folder.svg"), None);
}

#[test]
fn a_readable_asset_rasterises_to_a_surface() {
    let mut c = cache();
    let mut reader = CountingReader::new().with("/a.png", vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    let surface = c
        .path_artwork(&mut InlineArtwork::new(&mut reader, &mut ras), "/a.png", 4)
        .expect("artwork");
    assert_eq!(surface.width(), 4);
    assert_eq!(surface.height(), 4);
}

#[test]
fn a_cached_hit_does_not_re_read() {
    let mut c = cache();
    let mut reader = CountingReader::new().with("/a.png", vec![1, 2, 3]);
    let mut ras = SquareRasteriser;
    assert!(c
        .path_artwork(&mut InlineArtwork::new(&mut reader, &mut ras), "/a.png", 8)
        .is_some());
    assert!(c
        .path_artwork(&mut InlineArtwork::new(&mut reader, &mut ras), "/a.png", 8)
        .is_some());
    assert_eq!(reader.reads, 1, "the second lookup served from the cache");
}

#[test]
fn an_unreadable_asset_caches_the_refusal() {
    let mut c = cache();
    let mut reader = CountingReader::new();
    let mut ras = SquareRasteriser;
    assert!(c
        .path_artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            "/missing.png",
            8
        )
        .is_none());
    assert!(c
        .path_artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            "/missing.png",
            8
        )
        .is_none());
    assert_eq!(reader.reads, 1, "the negative result was cached");
}

#[test]
fn an_oversize_asset_is_refused_before_rasterising() {
    let mut c = cache();
    let mut reader = CountingReader::new().with("/big.png", vec![0u8; MAX_ARTWORK_BYTES + 1]);
    let mut ras = PanicRasteriser;
    assert!(c
        .path_artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            "/big.png",
            8
        )
        .is_none());
}

#[test]
fn a_wrong_length_reply_is_refused() {
    let mut c = cache();
    let mut reader = CountingReader::new().with("/a.png", vec![0u8; 10]);
    let mut ras = ShortRasteriser;
    assert!(c
        .path_artwork(&mut InlineArtwork::new(&mut reader, &mut ras), "/a.png", 8)
        .is_none());
}

#[test]
fn a_zero_side_is_refused_without_reading() {
    let mut c = cache();
    let mut reader = CountingReader::new().with("/a.png", vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    assert!(c
        .path_artwork(&mut InlineArtwork::new(&mut reader, &mut ras), "/a.png", 0)
        .is_none());
    assert_eq!(reader.reads, 0, "a zero side never reaches the reader");
}

#[test]
fn a_kind_request_resolves_the_raster_class_master() {
    let mut c = cache();
    let path = icon_artwork_path(IconKind::Folder).expect("room for a path");
    let mut reader = CountingReader::new().with(&path, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::kind(IconKind::Folder),
            8
        )
        .is_some());
}

/// A path the heap refuses falls the kind tiers through to nothing, rather
/// than aborting the draw: the caller's built-in glyph covers it.
#[test]
fn a_refused_asset_path_falls_a_tier_instead_of_aborting() {
    let path = icon_artwork_path(IconKind::Folder).expect("room for a path");
    let mut reader = CountingReader::new().with(&path, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    for key in [
        ArtworkKey::Raster(IconKind::Folder),
        ArtworkKey::Vector(IconKind::Folder),
    ] {
        let drawn = tairix_fuzzseed::meter::refusing_above(path.len() - 1, || {
            render_artwork(&mut reader, &mut ras, &key, 8)
        });
        assert!(drawn.is_none(), "{key:?}");
    }
    assert_eq!(reader.reads, 0, "no path was built to read");
    assert!(render_artwork(
        &mut reader,
        &mut ras,
        &ArtworkKey::Raster(IconKind::Folder),
        8
    )
    .is_some());
}

/// A class shipping only a vector master still draws: the class tier falls
/// through the absent raster to the vector before the glyph.
#[test]
fn a_kind_with_only_a_vector_master_resolves_through_the_vector_tier() {
    let mut c = cache();
    let vector = icon_vector_path(IconKind::Folder).expect("room for a path");
    let mut reader = CountingReader::new().with(&vector, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::kind(IconKind::Folder),
            8
        )
        .is_some());
    assert_eq!(
        reader.read_paths,
        vec![
            icon_artwork_path(IconKind::Folder).expect("room for a path"),
            vector
        ],
        "the raster is tried first, the vector second"
    );
}

/// Shipping one kind in both formats is a packaging defect the image build
/// refuses; the runtime is deterministic about it regardless — the raster
/// wins and the vector is never read.
#[test]
fn a_kind_shipping_both_formats_prefers_the_raster() {
    let mut c = cache();
    let raster = icon_artwork_path(IconKind::Folder).expect("room for a path");
    let vector = icon_vector_path(IconKind::Folder).expect("room for a path");
    let mut reader = CountingReader::new()
        .with(&raster, vec![0u8; 10])
        .with(&vector, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::kind(IconKind::Folder),
            8
        )
        .is_some());
    assert_eq!(reader.read_paths, vec![raster], "the vector was never read");
}

/// A class shipping neither master falls back to the glyph, and both
/// refusals are retained: such a kind costs one read per class format once,
/// not one per frame.
#[test]
fn a_kind_with_no_class_master_is_remembered_as_having_none() {
    let mut c = cache();
    let mut reader = CountingReader::new();
    let mut ras = SquareRasteriser;
    let request = IconRequest::kind(IconKind::Folder);
    assert!(
        matches!(
            c.artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 8),
            Some(p) if p.is_mask()
        ),
        "neither class master resolved, so the built-in glyph answers"
    );
    assert_eq!(reader.reads, 2, "each class format was tried once");
    assert!(matches!(
        c.artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 8),
        Some(p) if p.is_mask()
    ));
    assert_eq!(reader.reads, 2, "both refusals were retained");
}

#[test]
fn no_artwork_never_resolves() {
    let mut none = NoArtwork;
    assert!(none
        .artwork(IconRequest::kind(IconKind::Folder), 16)
        .is_none());
}

#[test]
fn icon_artwork_source_resolves_through_the_cache() {
    let mut c = cache();
    let path = icon_artwork_path(IconKind::AppBundle).expect("room for a path");
    let mut reader = CountingReader::new().with(&path, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    let mut inline = InlineArtwork::new(&mut reader, &mut ras);
    let mut source = IconArtworkSource::new(&mut c, &mut inline);
    assert!(source
        .artwork(IconRequest::kind(IconKind::AppBundle), 8)
        .is_some());
}

/// A structurally valid manifest naming `icon` as the bundle's own icon (or
/// declaring none when `icon` is empty).
///
/// The artwork layer decodes the header's shape, not its signature — the
/// signed load gate is what admits a bundle — so a test manifest needs only
/// to be well-formed.
fn manifest(icon: &str) -> Vec<u8> {
    fn inline<const N: usize>(text: &str) -> ([u8; N], u8) {
        let mut buf = [0u8; N];
        buf[..text.len()].copy_from_slice(text.as_bytes());
        (buf, u8::try_from(text.len()).expect("short"))
    }
    let (id, id_len) = inline::<BUNDLE_ID_MAX>("os.tairix.test");
    let (name, name_len) = inline::<BUNDLE_NAME_MAX>("test");
    let (version, version_len) = inline::<BUNDLE_VERSION_MAX>("0.1.0");
    let (library_icon, library_icon_len) = inline::<LIBRARY_ICON_MAX>(icon);
    AppInfoHeader {
        magic: APPINFO_MAGIC,
        abi_version: tairix_abi::ABI_VERSION_CURRENT,
        flags: 0,
        capability_count: 0,
        mime_count: 0,
        browse_count: 0,
        kind: tairix_abi::ProgramKind::Application.to_wire(),
        option_count: 0,
        id_len,
        name_len,
        version_len,
        purpose_len: 0,
        author_len: 0,
        library_icon_len,
        library: 0,
        title_len: 0,
        documents_folder_len: 0,
        publish_count: 0,
        padding: [0; 2],
        id,
        name,
        version,
        library_icon,
        purpose: [0; tairix_abi::BUNDLE_PURPOSE_MAX],
        author: [0; tairix_abi::BUNDLE_AUTHOR_MAX],
        title: [0; tairix_abi::BUNDLE_TITLE_MAX],
        documents_folder: [0; tairix_abi::DOCUMENTS_FOLDER_MAX],
        syscall_table_hash: [0; SYSCALL_TABLE_HASH_LEN],
        content_hash: [0; 32],
        signer_pubkey: [0; 32],
        publisher_pubkey: [0; 32],
        publisher_cert: [0; 64],
        signature: [0; 64],
    }
    .to_le_bytes()
    .to_vec()
}

#[test]
fn a_bundle_draws_the_icon_its_own_manifest_names() {
    let mut c = cache();
    let mut reader = CountingReader::new()
        .with("/System/Applications/x.app/AppInfo", manifest("x.png"))
        .with("/System/Applications/x.app/Resources/x.png", vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    let surface = c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::bundle(IconKind::AppBundle, "/System/Applications/x.app"),
            8,
        )
        .expect("the bundle's own icon")
        .artwork()
        .expect("shipped artwork, not a glyph mask");
    assert_eq!(surface.width(), 8);
    assert_eq!(reader.reads, 2, "the manifest and the asset it names");
}

/// A process is named by the kernel, never by itself, so a monitor listing
/// tasks resolves each one's picture from that name through the fixed store
/// order — the system stores first, so a user-writable one cannot shadow them.
/// The service store is on that list because most of what a quiet machine runs
/// is services.
#[test]
fn a_program_name_resolves_to_the_first_store_bundle_of_that_name() {
    let mut c = cache();
    let mut reader = CountingReader::new()
        .with(
            "/System/Applications/terminal.app/AppInfo",
            manifest("t.png"),
        )
        .with(
            "/System/Applications/terminal.app/Resources/t.png",
            vec![0u8; 10],
        );
    let mut ras = SquareRasteriser;
    let surface = c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::program(IconKind::Executable, "terminal", None),
            8,
        )
        .expect("the program's own bundle icon")
        .artwork()
        .expect("shipped artwork, not a glyph mask");
    assert_eq!(surface.width(), 8);
    // The command store is tried first and holds no such bundle, so its
    // manifest read is attempted and misses before the application store
    // answers.
    assert_eq!(reader.reads, 3, "one miss, then the manifest and its asset");
}

/// A name no store holds is not an error and not a guess: the request falls to
/// the class tier exactly as a process with no bundle always did.
#[test]
fn a_program_name_no_store_holds_falls_back_to_its_kind() {
    let mut c = cache();
    let mut reader = CountingReader::new();
    let mut ras = SquareRasteriser;
    let picture = c.artwork(
        &mut InlineArtwork::new(&mut reader, &mut ras),
        IconRequest::program(IconKind::Executable, "kthread", None),
        8,
    );
    assert!(
        picture.is_some_and(|p| p.artwork().is_none()),
        "an unresolved name draws its built-in glyph, never nothing"
    );
}

/// A service resolves its own picture too: it is the shape of process a
/// monitor's busiest rows actually are.
#[test]
fn a_service_name_resolves_through_the_service_store() {
    let mut c = cache();
    let mut reader = CountingReader::new()
        .with("/System/Services/netstack.app/AppInfo", manifest("n.png"))
        .with(
            "/System/Services/netstack.app/Resources/n.png",
            vec![0u8; 10],
        );
    let mut ras = SquareRasteriser;
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::program(IconKind::Executable, "netstack", None),
            8,
        )
        .and_then(super::IconPicture::artwork)
        .is_some());
}

/// A user's own program store resolves their own programs' icons — and comes
/// *after* every system store, so planting a bundle of a system program's name
/// cannot change the picture that program wears.
#[test]
fn a_users_own_store_resolves_their_own_programs_but_shadows_no_system_one() {
    let home = "/Users/ian";
    let dirs = super::program_bundles("foo", Some(home)).expect("room for the paths");
    assert_eq!(
        dirs.len(),
        tairix_appstore::IDENTITY_MACHINE_ROOTS.len() + 2,
        "{dirs:?}"
    );
    let own: Vec<&String> = dirs.iter().filter(|d| d.starts_with(home)).collect();
    assert_eq!(own.len(), 2, "the user's two stores: {dirs:?}");
    let first_own = dirs
        .iter()
        .position(|d| d.starts_with(home))
        .expect("the user's stores are searched");
    let last_system = dirs
        .iter()
        .rposition(|d| d.starts_with("/System"))
        .expect("the system stores are searched");
    assert!(
        last_system < first_own,
        "a user-writable store must not precede a system one: {dirs:?}"
    );

    // A system program's name resolves to the system bundle even when the
    // user has planted one of their own under the same name.
    let mut reader = CountingReader::new()
        .with(
            "/System/Services/netstack.app/AppInfo",
            manifest("real.png"),
        )
        .with(
            "/System/Services/netstack.app/Resources/real.png",
            vec![0u8; 10],
        )
        .with(
            "/Users/ian/Commands/netstack.app/AppInfo",
            manifest("fake.png"),
        )
        .with(
            "/Users/ian/Commands/netstack.app/Resources/fake.png",
            vec![0u8; 10],
        );
    let mut ras = SquareRasteriser;
    let mut c = cache();
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::program(IconKind::Executable, "netstack", Some(home)),
            8,
        )
        .and_then(super::IconPicture::artwork)
        .is_some());
    assert!(
        reader
            .read_paths
            .iter()
            .all(|path| !path.contains("/Users/")),
        "the user's store was consulted for a system program: {:?}",
        reader.read_paths
    );
}

/// A home that is not an absolute path, or that could climb out of one, is not
/// a home: nothing is guessed in its place.
#[test]
fn a_home_that_is_not_an_absolute_path_contributes_no_store() {
    for home in [
        "",
        "relative/path",
        "/Users/../System",
        "Users/ian",
        "/Users/ian/..",
    ] {
        assert_eq!(
            super::program_bundles("foo", Some(home))
                .expect("room for the paths")
                .len(),
            tairix_appstore::IDENTITY_MACHINE_ROOTS.len(),
            "{home:?} was treated as a home"
        );
    }
}

/// A name that is not a plain file name names no bundle at all rather than
/// being pasted into a store path.
#[test]
fn a_program_name_with_a_path_separator_names_no_bundle() {
    assert!(super::program_bundles("../../etc/x", None)
        .expect("room for the paths")
        .is_empty());
    assert!(super::program_bundles("", None)
        .expect("room for the paths")
        .is_empty());
    assert_eq!(
        super::program_bundles("ls", None)
            .expect("room for the paths")
            .len(),
        tairix_appstore::IDENTITY_MACHINE_ROOTS.len()
    );
}

#[test]
fn a_bundle_with_no_icon_of_its_own_falls_back_to_its_kind() {
    let mut c = cache();
    let kind_path = icon_artwork_path(IconKind::AppBundle).expect("room for a path");
    let mut reader = CountingReader::new()
        .with("/System/Applications/x.app/AppInfo", manifest(""))
        .with(&kind_path, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::bundle(IconKind::AppBundle, "/System/Applications/x.app"),
            8,
        )
        .is_some());
}

#[test]
fn a_bundle_whose_icon_will_not_serve_falls_back_and_never_blanks() {
    let mut c = cache();
    let kind_path = icon_artwork_path(IconKind::AppBundle).expect("room for a path");
    // The manifest names an icon, but the asset is absent from the bundle.
    let mut reader = CountingReader::new()
        .with("/System/Applications/x.app/AppInfo", manifest("gone.png"))
        .with(&kind_path, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::bundle(IconKind::AppBundle, "/System/Applications/x.app"),
            8,
        )
        .is_some());

    // A bundle with no manifest at all resolves the same way.
    let mut bare = CountingReader::new().with(&kind_path, vec![0u8; 10]);
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut bare, &mut ras),
            IconRequest::bundle(IconKind::AppBundle, "/System/Applications/bare.app"),
            8,
        )
        .is_some());
}

#[test]
fn a_bundle_icon_escaping_its_own_resources_is_refused() {
    let mut c = cache();
    let kind_path = icon_artwork_path(IconKind::AppBundle).expect("room for a path");
    let mut reader = CountingReader::new()
        .with("/System/Applications/x.app/AppInfo", manifest("../../../System/secret"))
        // The file the hostile name aims at, reachable if the name were ever
        // joined as a path rather than validated as a leaf.
        .with("/System/secret", vec![0u8; 10])
        .with(&kind_path, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    let surface = c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::bundle(IconKind::AppBundle, "/System/Applications/x.app"),
            8,
        )
        .expect("the class artwork still resolves")
        .artwork()
        .expect("shipped artwork, not a glyph mask");
    assert_eq!(surface.width(), 8);
    assert!(
        !reader
            .read_paths
            .iter()
            .any(|path| path == "/System/secret"),
        "a traversing icon name must never be read: {:?}",
        reader.read_paths
    );
}

#[test]
fn a_bundle_with_no_icon_re_reads_neither_its_manifest_nor_the_kind_asset() {
    let mut c = cache();
    let kind_path = icon_artwork_path(IconKind::AppBundle).expect("room for a path");
    let mut reader = CountingReader::new()
        .with("/System/Applications/x.app/AppInfo", manifest(""))
        .with(&kind_path, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    let request = IconRequest::bundle(IconKind::AppBundle, "/System/Applications/x.app");
    assert!(c
        .artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 8)
        .is_some());
    let after_first = reader.reads;
    assert!(c
        .artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 8)
        .is_some());
    assert_eq!(
        reader.reads, after_first,
        "both the manifest refusal and the class artwork were retained"
    );
}

#[test]
fn an_asset_request_prefers_the_named_asset_over_the_kind() {
    let mut c = cache();
    let kind_path = icon_artwork_path(IconKind::AppBundle).expect("room for a path");
    let mut reader = CountingReader::new()
        .with("/System/Applications/x.app/Resources/x.png", vec![0u8; 10])
        .with(&kind_path, vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    assert!(c
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            IconRequest::asset(
                IconKind::AppBundle,
                "/System/Applications/x.app/Resources/x.png"
            ),
            8,
        )
        .is_some());
    assert_eq!(reader.reads, 1, "the class asset was never consulted");
}

#[test]
fn charged_bytes_grows_on_admit_and_teardown_clears() {
    let mut c = cache();
    assert_eq!(c.charged_bytes(), 0);
    let mut reader = CountingReader::new().with("/a.png", vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    assert!(c
        .path_artwork(&mut InlineArtwork::new(&mut reader, &mut ras), "/a.png", 8)
        .is_some());
    assert!(c.charged_bytes() > 0);
    c.teardown();
    assert_eq!(c.charged_bytes(), 0);
}

#[test]
fn trim_under_normal_pressure_releases_nothing() {
    let mut c = cache();
    assert_eq!(c.trim(), 0);
}

#[test]
fn ledger_forwards_the_wrapped_caches_ledger() {
    let c = cache();
    let ledger = c.ledger().expect("a classified cache has a ledger");
    assert_eq!(ledger.label(), "test.icon-artwork");
}

/// Every shipped class master is artwork the desktop can resolve and draw:
/// its name maps back to exactly one kind in one of the two class formats,
/// it is within the artwork byte bound, and a vector one decodes through the
/// shared SVG decoder to a visible silhouette.
///
/// A kind ships at most one master. Two files claiming one asset id in
/// different formats would leave the vector unreachable, because the class
/// tier prefers the raster.
#[test]
fn every_shipped_asset_is_artwork_the_desktop_can_resolve_and_draw() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/assets");
    let mut ids = BTreeSet::new();
    let mut vectors = 0usize;
    for entry in std::fs::read_dir(dir).expect("assets directory") {
        let entry = entry.expect("directory entry");
        let name = entry.file_name();
        let name = name.to_str().expect("utf-8 asset name");
        let kind = artwork_kind_for_file(name)
            .unwrap_or_else(|| panic!("shipped asset {name} is not a resolvable artwork name"));
        assert!(
            ids.insert(kind.asset_id()),
            "asset id {} ships a master in both formats ({name})",
            kind.asset_id()
        );
        let len = entry.metadata().expect("asset metadata").len();
        assert!(
            usize::try_from(len).is_ok_and(|bytes| bytes <= MAX_ARTWORK_BYTES),
            "shipped asset {name} is {len} bytes, over the artwork cap"
        );
        if name.strip_suffix(VECTOR_SUFFIX).is_some() {
            let bytes = std::fs::read(entry.path()).expect("asset bytes");
            let icon = crate::svg::decode(&bytes, &mut NoFonts)
                .unwrap_or_else(|err| panic!("shipped vector {name} is out of subset: {err:?}"));
            let image = icon.rasterise(64).expect("renderable");
            assert!(
                image.pixels().iter().any(|pixel| pixel.a > 0),
                "shipped vector {name} rasterised to nothing"
            );
            vectors += 1;
        }
    }
    assert!(
        ids.len() >= 20,
        "expected the shipped icon assets, found {}",
        ids.len()
    );
    assert!(vectors > 0, "the vector class tier ships no master");
}

/// The shipped vector master `name`, decoded.
#[track_caller]
fn shipped_vector(name: &str) -> crate::vector::VectorIcon {
    let path = format!("{}/assets/{name}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(&path).unwrap_or_else(|_| panic!("{name} should ship"));
    crate::svg::decode(&bytes, &mut NoFonts)
        .unwrap_or_else(|err| panic!("{name} should decode: {err:?}"))
}

/// How many of `icon`'s layers are painted flat in `color`.
fn layers_painted(icon: &crate::vector::VectorIcon, color: tairix_raster::Color) -> usize {
    crate::tests::fills(icon)
        .iter()
        .filter(|layer| layer.paint == tairix_raster::Paint::Solid(color))
        .count()
}

/// The vector class tier's whole shipped set: the folder masters, the back
/// and front a folder's picture of what it holds is composed from, and the
/// Home folder. Pinning what they decode to is what would catch the decoder
/// quietly dropping a shape and leaving a wrong picture on every folder on
/// screen.
///
/// The illustrative class masters beside them are raster, so nothing here
/// decodes those; the image build proves each is artwork the desktop will draw.
#[test]
fn the_folder_icons_draw_the_artwork_they_were_authored_with() {
    let plate = tairix_raster::Color::rgb(0x3A, 0x86, 0xE8);
    let body = tairix_raster::Color::rgb(0x4C, 0x9A, 0xF0);
    let accent = tairix_raster::Color::rgb(0x65, 0xAA, 0xF5);
    let paper = tairix_raster::Color::rgb(0xFF, 0xFF, 0xFF);

    // A back plate with its tab, a front body, and a flat top accent.
    let folder = shipped_vector("folder.svg");
    assert_eq!(crate::tests::fills(&folder).len(), 3);
    for ink in [plate, body, accent] {
        assert_eq!(layers_painted(&folder, ink), 1);
    }

    // The same folder with three papers stacked between plate and body, each
    // paper an edge, a fill, and a two-layer turned corner.
    let filled = shipped_vector("folder-filled.svg");
    assert_eq!(crate::tests::fills(&filled).len(), 15);
    for ink in [plate, body, accent] {
        assert_eq!(layers_painted(&filled, ink), 1);
    }
    assert_eq!(layers_painted(&filled, paper), 3, "one fill per paper");

    // The back alone, and the low front pocket with its accent.
    let back = shipped_vector("folder-back.svg");
    assert_eq!(crate::tests::fills(&back).len(), 1);
    assert_eq!(layers_painted(&back, plate), 1);
    let front = shipped_vector("folder-front.svg");
    assert_eq!(crate::tests::fills(&front).len(), 2);
    for ink in [body, accent] {
        assert_eq!(layers_painted(&front, ink), 1);
    }

    // The folder again with a house on its body: the house's shade in the
    // plate's blue, a chimney and a house in white, and a door cut through to
    // the body's blue.
    assert_eq!(artwork_kind_for_file("home.svg"), Some(IconKind::Home));
    let home = shipped_vector("home.svg");
    assert_eq!(crate::tests::fills(&home).len(), 7);
    assert_eq!(layers_painted(&home, plate), 2);
    assert_eq!(layers_painted(&home, body), 2);
    assert_eq!(layers_painted(&home, accent), 1);
    assert_eq!(layers_painted(&home, paper), 2);

    // Each covers a substantial part of its slot: a silhouette that decoded
    // but drew almost nothing would still pass a "not empty" check.
    for (name, icon) in [
        ("folder", &folder),
        ("folder-filled", &filled),
        ("home", &home),
    ] {
        let image = icon.rasterise(64).expect("renderable");
        let drawn = image.pixels().iter().filter(|pixel| pixel.a > 0).count();
        assert!(
            drawn > 64 * 64 / 4,
            "{name} covers only {drawn} of {} pixels",
            64 * 64
        );
    }
}

// ---------------------------------------------------------------------
// The deferring resolver
// ---------------------------------------------------------------------

/// A resolver standing in for a worker thread: it answers `Pending` for a key
/// it has not been *primed* with, records the ask, and answers `Done` once the
/// test says the decode has landed.
///
/// This is the whole of what an off-thread producer looks like to the cache, so
/// the rules below are the ones a real decoder thread depends on.
struct Deferring {
    ready: BTreeMap<(ArtworkKey, u32), Option<Surface>>,
    asked: Vec<(ArtworkKey, u32)>,
    warmed: Vec<(ArtworkKey, u32)>,
    shown: Vec<(ArtworkKey, u32)>,
}

impl Deferring {
    fn new() -> Self {
        Self {
            ready: BTreeMap::new(),
            asked: Vec::new(),
            warmed: Vec::new(),
            shown: Vec::new(),
        }
    }

    /// Say that the decode of `key` at `side` has landed, as `artwork`.
    fn land(&mut self, key: &ArtworkKey, side: u32, artwork: Option<Surface>) {
        self.ready.insert((key.clone(), side), artwork);
    }
}

impl ArtworkResolver for Deferring {
    fn resolve(&mut self, key: &ArtworkKey, side: u32) -> Resolved {
        self.asked.push((key.clone(), side));
        self.ready
            .remove(&(key.clone(), side))
            .map_or(Resolved::Pending, |art| {
                Resolved::Done(art.map(Artwork::new))
            })
    }

    fn prefetch(&mut self, key: &ArtworkKey, side: u32) {
        self.warmed.push((key.clone(), side));
    }

    fn still_shown(&mut self, key: &ArtworkKey, side: u32) {
        self.shown.push((key.clone(), side));
    }
}

fn square(side: u32) -> Surface {
    Surface::new(side, side).expect("a square surface")
}

#[test]
fn a_pending_decode_retains_nothing_and_draws_the_glyph() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    assert!(c.path_artwork(&mut deferring, "/a.png", 8).is_none());
    assert_eq!(c.charged_bytes(), 0, "an unfinished decode retains nothing");
    assert_eq!(deferring.asked.len(), 1);
}

#[test]
fn a_landed_decode_is_served_and_retained_on_the_next_ask() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    assert!(c.path_artwork(&mut deferring, "/a.png", 8).is_none());

    deferring.land(&ArtworkKey::Asset("/a.png".to_string()), 8, Some(square(8)));
    assert_eq!(
        c.path_artwork(&mut deferring, "/a.png", 8)
            .map(Surface::width),
        Some(8)
    );
    assert!(c.charged_bytes() > 0);

    // Retained, so the resolver is not consulted a third time.
    let asked = deferring.asked.len();
    assert!(c.path_artwork(&mut deferring, "/a.png", 8).is_some());
    assert_eq!(
        deferring.asked.len(),
        asked,
        "the third ask was a cache hit"
    );
}

/// Whether a later tier is reached at all depends on what this one turns out
/// to be, so a pending tier stops the walk rather than racing ahead and
/// decoding artwork the bundle's own icon would have replaced.
#[test]
fn a_pending_tier_stops_the_walk_rather_than_falling_through() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    let request = IconRequest::asset(
        IconKind::AppBundle,
        "/System/Applications/One.app/Resources/icon.png",
    );
    assert!(matches!(
        c.artwork(&mut deferring, request, 8),
        Some(p) if p.is_mask()
    ));
    assert_eq!(
        deferring.asked,
        vec![(
            ArtworkKey::Asset("/System/Applications/One.app/Resources/icon.png".to_string()),
            8
        )],
        "the class tiers were asked for before the thing's own icon resolved"
    );
}

/// A refusal is an answer: it advances the walk, one tier per landing, and the
/// request costs exactly the reads a synchronous walk would.
#[test]
fn a_landed_refusal_advances_the_walk_one_tier_at_a_time() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    let own = ArtworkKey::Asset("/System/Applications/One.app/Resources/icon.png".to_string());
    let raster = ArtworkKey::Raster(IconKind::AppBundle);
    let request = IconRequest::asset(
        IconKind::AppBundle,
        "/System/Applications/One.app/Resources/icon.png",
    );

    deferring.land(&own, 8, None);
    assert!(
        matches!(
            c.artwork(&mut deferring, request, 8),
            Some(p) if p.is_mask()
        ),
        "the own-icon tier refused, so the next tier is only now asked for"
    );
    assert_eq!(deferring.asked, vec![(own, 8), (raster.clone(), 8)]);

    deferring.land(&raster, 8, Some(square(8)));
    assert!(
        c.artwork(&mut deferring, request, 8).is_some(),
        "and the class master serves once it lands"
    );
}

/// A request is settled once the tier it serves from is held, not while a
/// decode it waits on is coming, and once every tier refused, on its glyph.
#[test]
fn a_request_settles_on_its_held_tier_or_on_its_glyph_once_every_tier_refused() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    let request = IconRequest::kind(IconKind::AppBundle);
    let raster = ArtworkKey::Raster(IconKind::AppBundle);
    let vector = ArtworkKey::Vector(IconKind::AppBundle);
    assert!(
        !c.settled(&mut deferring, request, 8),
        "nothing asked for yet"
    );
    let _ = c.artwork(&mut deferring, request, 8);
    assert!(
        !c.settled(&mut deferring, request, 8),
        "the class master is coming"
    );
    deferring.land(&raster, 8, Some(square(8)));
    let _ = c.artwork(&mut deferring, request, 8);
    assert!(
        c.settled(&mut deferring, request, 8),
        "and is drawn as it will stay"
    );

    let mut refusing = cache();
    deferring.land(&raster, 4, None);
    deferring.land(&vector, 4, None);
    let _ = refusing.artwork(&mut deferring, request, 4);
    let _ = refusing.artwork(&mut deferring, request, 4);
    assert!(
        refusing.settled(&mut deferring, request, 4),
        "every tier refused: the glyph stays"
    );
}

#[test]
fn owned_artwork_tells_a_storing_caller_pending_from_refused() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    let request = IconRequest::kind(IconKind::AppBundle);
    let raster = ArtworkKey::Raster(IconKind::AppBundle);
    let vector = ArtworkKey::Vector(IconKind::AppBundle);

    assert!(matches!(
        c.owned_artwork(&mut deferring, request, 8),
        ArtworkOutcome::Pending
    ));

    deferring.land(&raster, 8, None);
    assert!(
        matches!(
            c.owned_artwork(&mut deferring, request, 8),
            ArtworkOutcome::Pending
        ),
        "the raster tier refused, so the vector tier is only now asked for"
    );

    deferring.land(&vector, 8, None);
    assert!(
        matches!(
            c.owned_artwork(&mut deferring, request, 8),
            ArtworkOutcome::Refused
        ),
        "both class tiers refused, so asking again would only repeat them"
    );
}

#[test]
fn owned_artwork_hands_back_a_picture_the_cache_could_not_retain() {
    // An output too small for its budget to hold one decode: the state in
    // which the cache genuinely retains nothing, since no band empties it
    // below the reserve it declares.
    let (_gauge, mut c) = cache_at_on(PressureBand::Normal, FB_TOO_SMALL_FOR_ONE_ICON);
    let mut reader = CountingReader::new().with("/a.png", vec![0u8; 10]);
    let mut ras = SquareRasteriser;
    let request = IconRequest::asset(IconKind::AppBundle, "/a.png");

    let inline = &mut InlineArtwork::new(&mut reader, &mut ras);
    assert!(
        c.artwork(inline, request, 8).is_none(),
        "a borrow cannot be served out of a cache retaining nothing"
    );
    assert!(
        matches!(
            c.owned_artwork(inline, request, 8),
            ArtworkOutcome::Ready(_)
        ),
        "but a caller that copies the pixels out gets the decode rather than \
         seeing it thrown away"
    );
    assert_eq!(c.charged_bytes(), 0, "and still nothing is retained");
}

/// Warming asks the producer for the tier that will serve, and draws nothing —
/// which is what lets a desktop have its icons decoded before the surface that
/// shows them is ever painted.
#[test]
fn a_warm_up_asks_for_the_serving_tier_and_retains_nothing() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    let own = ArtworkKey::Asset("/System/Applications/One.app/Resources/icon.png".to_string());
    let request = IconRequest::asset(
        IconKind::AppBundle,
        "/System/Applications/One.app/Resources/icon.png",
    );

    c.prefetch(&mut deferring, request, 8);
    assert_eq!(deferring.warmed, vec![(own.clone(), 8)]);
    assert!(deferring.asked.is_empty(), "a warm-up resolves nothing");
    assert_eq!(c.charged_bytes(), 0, "and retains nothing");

    // Warming the same request again asks for nothing new: the producer is
    // already on it, and a desktop re-reading its catalog must not re-ask.
    c.prefetch(&mut deferring, request, 8);
    assert_eq!(
        deferring.warmed.len(),
        2,
        "the cache holds no record of what was asked for, so the producer \
         dedupes — this is only that it is asked, not that it decodes twice"
    );

    // Once it lands and is retained, the warm-up asks for nothing at all.
    deferring.land(&own, 8, Some(square(8)));
    assert!(c.artwork(&mut deferring, request, 8).is_some());
    let warmed = deferring.warmed.len();
    c.prefetch(&mut deferring, request, 8);
    assert_eq!(
        deferring.warmed.len(),
        warmed,
        "an icon already in the cache is not warmed again"
    );
}

/// The tier a warm-up asks for is the first one not already held, so a class
/// master whose raster form was refused is warmed at its vector form — the same
/// tier the paint would reach.
#[test]
fn a_warm_up_skips_the_tiers_already_refused() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    let raster = ArtworkKey::Raster(IconKind::AppBundle);
    let vector = ArtworkKey::Vector(IconKind::AppBundle);
    let request = IconRequest::kind(IconKind::AppBundle);

    deferring.land(&raster, 8, None);
    assert!(matches!(
        c.artwork(&mut deferring, request, 8),
        Some(p) if p.is_mask()
    ));

    deferring.warmed.clear();
    c.prefetch(&mut deferring, request, 8);
    assert_eq!(
        deferring.warmed,
        vec![(vector, 8)],
        "the refused raster tier is retained, so the vector tier is what is wanted"
    );
}

/// A resolver that counts decodes and records every key it was asked for,
/// so a test can prove the desktop does not ask again for an answer that
/// cannot be kept.
struct DecliningResolver<'r> {
    inner: InlineArtwork<&'r mut CountingReader, &'r mut SquareRasteriser>,
    declined: Vec<(ArtworkKey, u32)>,
    decodes: usize,
}

impl<'r> DecliningResolver<'r> {
    fn new(reader: &'r mut CountingReader, rasteriser: &'r mut SquareRasteriser) -> Self {
        Self {
            inner: InlineArtwork::new(reader, rasteriser),
            declined: Vec::new(),
            decodes: 0,
        }
    }
}

impl ArtworkResolver for DecliningResolver<'_> {
    fn resolve(&mut self, key: &ArtworkKey, side: u32) -> Resolved {
        self.decodes += 1;
        self.inner.resolve(key, side)
    }

    fn declined(&mut self, key: &ArtworkKey, side: u32, bytes: usize) {
        assert!(bytes > 0, "a declined decode reports what it would cost");
        self.declined.push((key.clone(), side));
    }
}

/// A cache at `band`, wired like a real seat's.
fn cache_at(band: PressureBand) -> (&'static ReportedPressure, ArtworkCache) {
    cache_at_on(band, 1920 * 1080 * 4)
}

/// The same, on an output of `fb_bytes` — how a caller reaches a budget too
/// small to hold one decode, which is the only state in which the cache
/// genuinely cannot keep a picture (no band empties it below its reserve).
fn cache_at_on(band: PressureBand, fb_bytes: usize) -> (&'static ReportedPressure, ArtworkCache) {
    let gauge: &'static ReportedPressure = Box::leak(Box::new(ReportedPressure::unknown()));
    gauge.report(band);
    let sink: &'static DiscardSink = Box::leak(Box::new(DiscardSink));
    (
        gauge,
        artwork_cache("test.icon-artwork", 1, (fb_bytes, 0), gauge, sink),
    )
}

/// An output whose whole artwork budget — one screenful of it — is smaller
/// than a single decode's pixels plus its bookkeeping, so every admission is
/// refused. The reserve is clamped to that ceiling, which is what makes
/// "retains nothing" reachable without a band that empties the cache.
const FB_TOO_SMALL_FOR_ONE_ICON: usize = 256;

#[test]
fn tightening_pressure_never_takes_the_drawn_icon_away() {
    // The regression: a desktop whose machine merely *tightened* — a screenful
    // of windows on a small board is enough — drew a built-in glyph in place of
    // every icon it had already decoded, and re-read and re-decoded each of
    // them on every repaint thereafter.
    let path = icon_artwork_path(IconKind::Folder).expect("room for a path");
    for band in [
        PressureBand::Normal,
        PressureBand::Mild,
        PressureBand::Moderate,
    ] {
        let (_gauge, mut cache) = cache_at(band);
        let mut reader = CountingReader::new().with(&path, vec![0u8; 64]);
        let mut ras = SquareRasteriser;
        let mut resolver = DecliningResolver::new(&mut reader, &mut ras);
        assert!(
            cache
                .artwork(&mut resolver, IconRequest::kind(IconKind::Folder), 32)
                .is_some(),
            "{band:?} draws the decoded artwork"
        );
        assert!(resolver.declined.is_empty(), "{band:?} retained the decode");
        // Drawing it again is a cache hit, so nothing is read twice.
        assert!(cache
            .artwork(&mut resolver, IconRequest::kind(IconKind::Folder), 32)
            .is_some());
        assert_eq!(resolver.decodes, 1, "{band:?} decoded once");
    }
}

#[test]
fn a_decode_the_cache_cannot_keep_is_reported_once_not_repeated() {
    // A budget with no room for the decode at all. What must not happen is the
    // desktop asking for it again on every frame: the resolver is told the
    // answer was declined, so it can hold the key back until something moves.
    let path = icon_artwork_path(IconKind::Folder).expect("room for a path");
    let (_gauge, mut cache) = cache_at_on(PressureBand::Normal, FB_TOO_SMALL_FOR_ONE_ICON);
    let mut reader = CountingReader::new().with(&path, vec![0u8; 64]);
    let mut ras = SquareRasteriser;
    let mut resolver = DecliningResolver::new(&mut reader, &mut ras);
    let request = IconRequest::kind(IconKind::Folder);

    assert!(
        cache.artwork(&mut resolver, request, 32).is_none(),
        "a budget that cannot hold the decode falls back to the glyph tier"
    );
    assert_eq!(
        resolver.declined,
        vec![(ArtworkKey::Raster(IconKind::Folder), 32)],
        "the refusal is reported to the resolver that produced it"
    );
    assert_eq!(cache.charged_bytes(), 0);

    // On an output whose budget does hold it, the picture is retained.
    let (_gauge, mut roomy) = cache_at(PressureBand::Normal);
    assert!(roomy.artwork(&mut resolver, request, 32).is_some());
    assert!(roomy.charged_bytes() > 0);
}

#[test]
fn no_band_takes_the_decoded_icons_away() {
    // The whole icon working set is a fraction of one frame, and rebuilding an
    // entry costs a capability-gated read plus a parser-sandbox round trip —
    // the resources a machine short of memory has least of. So the reserve
    // holds at every band, critical included, and a desktop under pressure
    // keeps drawing its real artwork rather than re-deriving it per repaint.
    let request = IconRequest::kind(IconKind::Folder);
    for band in PressureBand::ALL {
        let (gauge, mut cache) = cache_at(PressureBand::Normal);
        let path = icon_artwork_path(IconKind::Folder).expect("room for a path");
        let mut reader = CountingReader::new().with(&path, vec![0u8; 64]);
        let mut ras = SquareRasteriser;
        let mut resolver = DecliningResolver::new(&mut reader, &mut ras);
        assert!(cache.artwork(&mut resolver, request, 32).is_some());
        let charged = cache.charged_bytes();
        assert!(charged > 0);

        gauge.report(band);
        assert_eq!(cache.trim(), 0, "{band:?} released a decoded icon");
        assert_eq!(cache.charged_bytes(), charged, "{band:?}");
        assert!(
            cache.artwork(&mut resolver, request, 32).is_some(),
            "{band:?} draws the retained artwork"
        );
        assert_eq!(resolver.decodes, 1, "{band:?} decoded once");
    }
}

/// The glyph tier is retained like any other: a kind drawn on a hundred rows
/// resolves its coverage once, not once per draw.
///
/// This is the defect the tier exists to close. Resolving a multi-layer glyph
/// means painting its layers enlarged and averaging them back down, and doing
/// that per icon per frame is what made a long listing crawl.
#[test]
fn a_glyph_is_resolved_once_however_many_times_it_is_drawn() {
    let mut c = cache();
    let mut reader = CountingReader::new();
    let mut ras = SquareRasteriser;
    // A kind that ships no asset, so every request falls through to the glyph.
    let request = IconRequest::kind(IconKind::Refresh);

    let first = c.artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 18);
    let Some(mask) = first.filter(|p| p.is_mask()).map(IconPicture::surface) else {
        panic!("the glyph tier always resolves");
    };
    assert_eq!(mask.width(), 18);
    assert_eq!(mask.height(), 18);
    let after_first = reader.reads;

    // Ninety-nine more draws of the same kind at the same side read nothing
    // further and produce the same retained mask.
    for _ in 0..99 {
        assert!(matches!(
            c.artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 18),
            Some(p) if p.is_mask()
        ));
    }
    assert_eq!(
        reader.reads, after_first,
        "a retained glyph costs no further asset reads"
    );

    // A different pixel side is a different picture, so it resolves on its own.
    let Some(other) = c
        .artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 24)
        .filter(|p| p.is_mask())
        .map(IconPicture::surface)
    else {
        panic!("the glyph tier always resolves at any side");
    };
    assert_eq!(other.width(), 24);
}

/// A settings category's built-in tier is its ready-coloured badge, retained
/// like a glyph mask is: resolved once per side, then served in place.
#[test]
fn a_badge_is_retained_ready_coloured() {
    let mut c = cache();
    let mut reader = CountingReader::new();
    let mut ras = SquareRasteriser;
    let request = IconRequest::kind(IconKind::Display);

    let Some(badge) = c
        .artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 22)
        .and_then(IconPicture::artwork)
    else {
        panic!("a category's built-in picture is artwork, not a mask");
    };
    assert_eq!((badge.width(), badge.height()), (22, 22));
    let charged = c.charged_bytes();
    let reads = reader.reads;
    for _ in 0..10 {
        assert!(matches!(
            c.artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 22),
            Some(p) if !p.is_mask()
        ));
    }
    assert_eq!(c.charged_bytes(), charged, "the badge is rasterised once");
    assert_eq!(reader.reads, reads, "and costs no further asset reads");
}

/// A glyph mask carries coverage, not colour, so the same retained mask serves
/// every tint a control draws it in — which is what keeps the cache key free of
/// the theme's state colours.
#[test]
fn one_glyph_mask_serves_every_tint() {
    let mask = glyph_mask(IconKind::Folder, 16).expect("mask");
    // Opaque white: the alpha channel is the coverage and the colour channels
    // never tint what is drawn from it.
    let opaque = (0..16)
        .flat_map(|y| (0..16).map(move |x| (x, y)))
        .filter_map(|(x, y)| mask.get(x, y))
        .find(|pixel| pixel.a == 255)
        .expect("the glyph covers some pixel fully");
    assert_eq!((opaque.r, opaque.g, opaque.b), (255, 255, 255));
}

/// A shadow that cannot be cast is withheld for the draw and remembered
/// nowhere, so the picture is asked about again rather than left unshadowed
/// for the rest of the session.
#[test]
fn a_shadow_that_cannot_be_cast_is_withheld_and_not_remembered() {
    use tairix_raster::ShadowCast;

    let mut c = cache();
    let mut reader = CountingReader::new();
    let mut ras = SquareRasteriser;
    let request = IconRequest::kind(IconKind::Refresh);
    c.artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 18)
        .expect("served");
    let charged = c.charged_bytes();
    let none = ShadowCast {
        drop_x: 0,
        drop_y: 1,
        radius: 0,
    };
    let picture = c
        .shadowed(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            request,
            18,
            Some(none),
        )
        .expect("served");
    assert!(picture.shadow().is_none());
    assert!(picture.shadow_withheld(), "the draw site casts none itself");
    assert_eq!(c.charged_bytes(), charged, "no refusal is kept");
}

/// A shadow with no room beside its picture is withheld, never retained in
/// the picture's place: the tile keeps its picture, and drawing it again reads,
/// decodes, casts and evicts nothing. The shadow here fits the cache alone, so
/// an admission free to evict would have taken the picture to hold it.
#[test]
fn a_shadow_never_pushes_its_own_picture_out_of_the_cache() {
    use tairix_raster::ShadowCast;

    let gauge: &'static ReportedPressure = Box::leak(Box::new(ReportedPressure::unknown()));
    gauge.report(PressureBand::Normal);
    let sink: &'static DiscardSink = Box::leak(Box::new(DiscardSink));
    let mut c = artwork_cache("test.icon-artwork", 1, (4096, 0), gauge, sink);
    let mut reader = CountingReader::new();
    let mut ras = SquareRasteriser;
    let request = IconRequest::kind(IconKind::Refresh);
    let cast = ShadowCast {
        drop_x: 0,
        drop_y: 1,
        radius: 2,
    };
    let (width, height) = cast.extent(18, 18).expect("small");
    let alone =
        usize::try_from(width * height * 4).expect("small") + crate::ARTWORK_ENTRY_METADATA_BYTES;
    assert!(alone < 4096, "the shadow alone fits the cache");
    let mut draw = |c: &mut ArtworkCache, reader: &mut CountingReader| {
        let picture = c
            .shadowed(
                &mut InlineArtwork::new(reader, &mut ras),
                request,
                18,
                Some(cast),
            )
            .expect("the picture is served");
        assert!(picture.shadow_withheld(), "with its shadow withheld");
    };
    draw(&mut c, &mut reader);
    let (charged, reads) = (c.charged_bytes(), reader.reads);
    for _ in 0..4 {
        draw(&mut c, &mut reader);
    }
    assert_eq!(reader.reads, reads, "the picture is never read again");
    assert_eq!(c.charged_bytes(), charged, "and nothing trades places");
}

/// A shadowed picture is the same picture, casting the soft shadow its own
/// coverage casts from where the cast says; the shadow is cast once and then
/// served from the cache, so a frame composites a mask and never blurs.
#[test]
fn a_shadow_is_cast_once_from_the_served_picture_and_retained() {
    use tairix_raster::ShadowCast;

    let mut c = cache();
    let mut reader = CountingReader::new();
    let mut ras = SquareRasteriser;
    let request = IconRequest::kind(IconKind::Refresh);
    let cast = ShadowCast {
        drop_x: 0,
        drop_y: 1,
        radius: 1,
    };

    let picture = c
        .shadowed(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            request,
            18,
            Some(cast),
        )
        .expect("the glyph tier always resolves");
    assert!(picture.is_mask());
    let shadow = picture.shadow().expect("the picture casts a shadow");
    let (x, y) = cast.origin();
    assert_eq!((shadow.offset.x, shadow.offset.y), (x, y));
    assert_eq!(shadow.mask.width(), 18 + 2 * cast.reach());
    let charged = c.charged_bytes();

    for _ in 0..10 {
        let again = c
            .shadowed(
                &mut InlineArtwork::new(&mut reader, &mut ras),
                request,
                18,
                Some(cast),
            )
            .expect("served again");
        assert!(again.shadow().is_some());
    }
    assert_eq!(c.charged_bytes(), charged, "the shadow is cast once");

    // The unshadowed lookups of the same request carry no shadow.
    let plain = c
        .artwork(&mut InlineArtwork::new(&mut reader, &mut ras), request, 18)
        .expect("served");
    assert!(plain.shadow().is_none());
    let uncast = c
        .shadowed(
            &mut InlineArtwork::new(&mut reader, &mut ras),
            request,
            18,
            None,
        )
        .expect("served");
    assert!(uncast.shadow().is_none());
}

/// Once a request's pictures are retained, drawing them again builds no key:
/// an own icon, a class master and a shadowed glyph are served without one
/// allocation.
#[test]
fn a_retained_icon_is_drawn_again_without_allocating() {
    use tairix_raster::ShadowCast;

    fn draw(c: &mut ArtworkCache, reader: &mut CountingReader, own: &str) {
        let mut ras = SquareRasteriser;
        let mut inline = InlineArtwork::new(reader, &mut ras);
        let cast = ShadowCast {
            drop_x: 0,
            drop_y: 1,
            radius: 1,
        };
        assert!(c
            .artwork(&mut inline, IconRequest::asset(IconKind::File, own), 16)
            .is_some());
        assert!(c
            .artwork(&mut inline, IconRequest::kind(IconKind::Folder), 16)
            .is_some());
        let shadowed = c.shadowed(
            &mut inline,
            IconRequest::kind(IconKind::Refresh),
            16,
            Some(cast),
        );
        assert!(shadowed.is_some_and(|picture| picture.shadow().is_some()));
    }

    let own = "/System/Applications/One.app/Resources/icon.png";
    let mut c = cache();
    let mut reader = CountingReader::new().with(own, vec![0u8; 64]).with(
        &icon_artwork_path(IconKind::Folder).expect("room for a path"),
        vec![0u8; 64],
    );
    draw(&mut c, &mut reader, own);
    let ((), metering) = tairix_fuzzseed::meter::metered(|| draw(&mut c, &mut reader, own));
    assert_eq!(metering.allocations, 0, "{metering:?}");
}

/// What a surface says about a picture it shows but did not repaint names the
/// tier a warm-up would, and asks for, resolves and retains nothing: a cache
/// too small for what is on screen must not start re-decoding what the screen
/// already shows.
#[test]
fn still_shown_names_the_unheld_tier_and_starts_nothing() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    let own = ArtworkKey::Asset("/System/Applications/One.app/Resources/icon.png".to_string());
    let request = IconRequest::asset(
        IconKind::AppBundle,
        "/System/Applications/One.app/Resources/icon.png",
    );

    c.still_shown(&mut deferring, request, 8);
    assert_eq!(deferring.shown, vec![(own.clone(), 8)]);
    assert!(deferring.warmed.is_empty(), "still_shown warmed a decode");
    assert!(deferring.asked.is_empty(), "still_shown resolved a decode");
    assert_eq!(c.charged_bytes(), 0);

    deferring.land(&own, 8, Some(square(8)));
    assert!(c.artwork(&mut deferring, request, 8).is_some());
    deferring.shown.clear();
    c.still_shown(&mut deferring, request, 8);
    assert!(
        deferring.shown.is_empty(),
        "a picture the cache serves was named as waiting"
    );
}

/// A thumbnail being produced draws the tier beneath it, so both are what the
/// surface still shows.
#[test]
fn still_shown_names_a_pending_thumbnail_and_the_tier_beneath_it() {
    let c = cache();
    let mut deferring = Deferring::new();
    let stamp = tairix_abi::fs::DocumentStamp {
        size: 1,
        modified: tairix_abi::time::Time64::UNIX_EPOCH,
        id: tairix_abi::fs::FileId {
            volume: [1; 16],
            node: 1,
        },
        content_gen: 1,
    };
    let request = IconRequest::thumbnail(IconKind::ImagePng, "/Users/ann/Home/a.png", stamp);

    c.still_shown(&mut deferring, request, 8);
    let named: Vec<bool> = deferring
        .shown
        .iter()
        .map(|(key, _)| key.is_thumbnail_class())
        .collect();
    assert_eq!(
        named,
        vec![true, false],
        "the thumbnail, then its class picture"
    );
}

/// The version a listing named at `n`.
fn listed_stamp(n: u64) -> tairix_abi::fs::DocumentStamp {
    tairix_abi::fs::DocumentStamp {
        size: n,
        modified: tairix_abi::time::Time64::UNIX_EPOCH,
        id: tairix_abi::fs::FileId {
            volume: [2; 16],
            node: n,
        },
        content_gen: n,
    }
}

/// A bundle replaced or changed where its folder sees it is a different
/// picture: what was drawn for the old version is never served for the new
/// one, and nothing is let go of to make that so — the old answer stays until
/// least-recent use takes it. A bundle found in a program store, named with no
/// version, is a picture of its own.
#[test]
fn a_listed_bundle_at_a_new_version_is_a_new_picture() {
    let mut c = cache();
    let mut deferring = Deferring::new();
    let dir = "/Storage/B/One.app";
    let old = IconRequest::listed_bundle(IconKind::AppBundle, dir, listed_stamp(1));
    let new = IconRequest::listed_bundle(IconKind::AppBundle, dir, listed_stamp(2));
    let old_key = ArtworkKey::Bundle {
        dir: dir.to_string(),
        version: Some(BundleVersion::Listed(listed_stamp(1))),
    };
    deferring.land(&old_key, 8, Some(square(8)));
    assert!(matches!(c.artwork(&mut deferring, old, 8), Some(p) if !p.is_mask()));
    let held = c.charged_bytes();

    deferring.asked.clear();
    assert!(
        matches!(c.artwork(&mut deferring, new, 8), Some(p) if p.is_mask()),
        "the old version's picture was served for the new one"
    );
    assert_eq!(
        deferring.asked.first().map(|(key, _)| key.clone()),
        Some(ArtworkKey::Bundle {
            dir: dir.to_string(),
            version: Some(BundleVersion::Listed(listed_stamp(2))),
        })
    );
    assert!(c.charged_bytes() >= held, "the old answer was let go of");

    deferring.asked.clear();
    let stored = IconRequest::bundle(IconKind::AppBundle, dir);
    let _ = c.artwork(&mut deferring, stored, 8);
    assert_eq!(
        deferring.asked.first().map(|(key, _)| key.clone()),
        Some(ArtworkKey::Bundle {
            dir: dir.to_string(),
            version: None,
        })
    );
}

/// While a copy is writing a bundle, its tile draws the built-in picture and
/// nothing is read from it; once the copy is done the tile asks again and the
/// finished bundle is what is decoded.
#[test]
fn a_held_bundle_draws_its_glyph_until_released_then_decodes_once() {
    let mut c = cache();
    let mut desk = crate::ArtworkDesk::new(crate::desk::TEST_KEYS);
    let dir = "/Storage/B/One.app";
    let request = IconRequest::listed_bundle(IconKind::AppBundle, dir, listed_stamp(1));
    desk.hold_under(dir);
    for _ in 0..3 {
        assert!(matches!(c.artwork(&mut desk, request, 8), Some(p) if p.is_mask()));
    }
    assert!(!desk.has_work(), "a held bundle was queued for a decode");

    assert!(desk.release_under(dir));
    assert!(desk.take_landed().resolves(request, 8));
    assert!(matches!(c.artwork(&mut desk, request, 8), Some(p) if p.is_mask()));
    let job = desk
        .next_job()
        .expect("the released bundle was not asked for");
    assert!(desk.next_job().is_none(), "the bundle was queued twice");
    assert!(desk.deliver(&job, Some(Artwork::new(square(8)))).kept());
    assert!(matches!(c.artwork(&mut desk, request, 8), Some(p) if !p.is_mask()));
}

/// A RISC OS application is asked for by its own sprite, read from its own
/// files and so drawn as the tier beneath while it is produced; where the
/// sprite will not serve, by its picture of what it holds, then as the folder
/// it is.
#[test]
fn a_risc_os_application_asks_for_its_sprite_then_its_folder_picture_then_the_folder() {
    let c = cache();
    let mut deferring = Deferring::new();
    let dir = "/Storage/disc/!Edit";
    let own = ArtworkKey::RiscOsApplication {
        dir: dir.to_string(),
        stamp: None,
    };
    assert!(own.is_thumbnail_class());
    assert_eq!(own.read_path(), Some(dir));
    assert!(own.is_named_under("/Storage/disc"));
    assert!(!own.is_named_under("/Storage/other"));

    let request = IconRequest::riscos_application(IconKind::Folder, dir, None);
    c.still_shown(&mut deferring, request, 8);
    let named: Vec<ArtworkKey> = deferring.shown.iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(named, [own.clone(), ArtworkKey::Raster(IconKind::Folder)]);

    let sample = crate::FolderSample::new([crate::SampleCard::Kind(IconKind::Text)]);
    deferring.shown.clear();
    c.still_shown(&mut deferring, request.or_folder(&sample), 8);
    let named: Vec<ArtworkKey> = deferring.shown.iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(named, [own, ArtworkKey::Folder(sample)]);

    let empty = crate::FolderSample::new([]);
    assert_eq!(
        request.or_folder(&empty),
        request,
        "an empty folder adds no tier"
    );
}

/// A bundle's or a RISC OS application's request crosses a drag as its own
/// picture and comes back as the very request it was, so the desktop resolves
/// it by the one tier order; a request whose own picture no drag carries — a
/// kind alone, an asset, a program, a thumbnail, a folder's picture — or whose
/// path a drag cannot carry crosses as its kind.
#[test]
fn a_carried_request_comes_back_as_itself() {
    use tairix_abi::window_ipc::ICON_PATH_MAX;
    let stamp = listed_stamp(3);
    for request in [
        IconRequest::listed_bundle(IconKind::AppBundle, "/Storage/B/One.app", stamp),
        IconRequest::bundle(IconKind::AppBundle, "/System/Commands/ls.app"),
        IconRequest::riscos_application(IconKind::Folder, "/Storage/disc/!Edit", Some(stamp)),
        IconRequest::riscos_application(IconKind::FolderFilled, "/Storage/disc/!Draw", None),
    ] {
        let carried = request.carried().expect("an own picture a drag carries");
        assert_eq!(
            IconRequest::from_carried(request.icon_kind(), Some(&carried)),
            request
        );
    }
    let sample = crate::FolderSample::new([crate::SampleCard::Kind(IconKind::Text)]);
    let long = format!("/{}/x.app", "d".repeat(ICON_PATH_MAX));
    for request in [
        IconRequest::kind(IconKind::Text),
        IconRequest::asset(IconKind::AppBundle, "/own.png"),
        IconRequest::program(IconKind::Executable, "terminal", None),
        IconRequest::thumbnail(IconKind::ImagePng, "/Users/ann/Home/a.png", stamp),
        IconRequest::folder(&sample),
        IconRequest::bundle(IconKind::AppBundle, &long),
        IconRequest::bundle(IconKind::AppBundle, "Applications/x.app"),
        IconRequest::bundle(IconKind::AppBundle, "/Users/ann/Folder"),
    ] {
        assert_eq!(request.carried(), None, "{request:?}");
    }
    assert_eq!(
        IconRequest::from_carried(IconKind::Text, None),
        IconRequest::kind(IconKind::Text)
    );
}

/// The bundle at `dir` a listing named at `n`, as a resolver reading none of
/// its files keys its picture.
fn listed_key(dir: &str, n: u64) -> ArtworkKey {
    ArtworkKey::Bundle {
        dir: dir.to_string(),
        version: Some(BundleVersion::Listed(listed_stamp(n))),
    }
}

/// An item a drop is writing is drawn by the picture its drag carried while
/// its own is produced, and by its own once that serves; an own icon that was
/// refused falls to its class picture, never to the stand-in. The pictures
/// are told apart by their size.
#[test]
fn a_stand_in_is_drawn_while_the_own_icon_is_produced_and_never_for_a_refusal() {
    let (source, copy) = (
        "/System/Applications/Paint.app",
        "/Users/ann/Desktop/Paint.app",
    );
    let carried = IconRequest::listed_bundle(IconKind::AppBundle, source, listed_stamp(1));
    let request =
        IconRequest::listed_bundle(IconKind::AppBundle, copy, listed_stamp(2)).standing_in(carried);
    let drawn = |c: &mut ArtworkCache, deferring: &mut Deferring| {
        c.artwork(deferring, request, 8)
            .map(|picture| (picture.is_mask(), picture.surface().width()))
    };

    let mut c = cache();
    let mut deferring = Deferring::new();
    deferring.land(&listed_key(source, 1), 8, Some(square(7)));
    assert_eq!(
        drawn(&mut c, &mut deferring),
        Some((false, 7)),
        "the carried picture stands in while the copy's own is produced"
    );
    deferring.land(&listed_key(copy, 2), 8, Some(square(8)));
    assert_eq!(
        drawn(&mut c, &mut deferring),
        Some((false, 8)),
        "its own, once it serves"
    );

    let mut c = cache();
    let mut deferring = Deferring::new();
    deferring.land(&listed_key(source, 1), 8, Some(square(7)));
    deferring.land(&listed_key(copy, 2), 8, None);
    deferring.land(&ArtworkKey::Raster(IconKind::AppBundle), 8, Some(square(9)));
    assert_eq!(
        drawn(&mut c, &mut deferring),
        Some((false, 9)),
        "a refused own icon draws its class picture"
    );
}

/// A bundle a plain copy was still writing when it first showed — its icon
/// not yet there, so its first read refused — shows its own icon once its
/// files are complete and the change is reported: the refusal was kept under
/// the files it was read from, which are not the finished ones. An
/// application and a command alike.
#[test]
fn a_bundle_a_plain_copy_was_writing_shows_its_own_icon_once_its_files_are_complete() {
    for dir in ["/Users/ann/Desktop/Paint.app", "/Users/ann/Desktop/ls.app"] {
        let mut c = cache();
        let mut desk = crate::ArtworkDesk::new(crate::desk::TEST_KEYS);
        desk.follow_bundles();
        let request = IconRequest::listed_bundle(IconKind::AppBundle, dir, listed_stamp(1));
        let bundle = ListedBundle {
            dir: dir.to_string(),
            listed: listed_stamp(1),
        };
        assert!(matches!(c.artwork(&mut desk, request, 8), Some(p) if p.is_mask()));
        let first = desk.next_job().expect("the first read");
        assert!(
            desk.follows(&bundle),
            "{dir}: its files are followed from its first read"
        );
        let half = BundleFiles {
            manifest: Some(listed_stamp(10)),
            icon: None,
        };
        let _ = desk.deliver_listed(&first, None, half, |_| (), &());
        assert!(
            matches!(c.artwork(&mut desk, request, 8), Some(p) if p.is_mask()),
            "{dir}: the half-written bundle draws its glyph"
        );
        // The class picture it then asked for ships nothing here.
        while let Some(job) = desk.next_job() {
            let _ = desk.deliver(&job, None);
        }
        let _ = desk.take_landed();

        assert!(
            desk.moved(&bundle),
            "{dir}: the finished icon's change is a read again"
        );
        let again = desk.next_job().expect("the read again");
        let whole = BundleFiles {
            manifest: Some(listed_stamp(10)),
            icon: Some(listed_stamp(11)),
        };
        let picture = Some(Artwork::new(square(8)));
        assert!(desk
            .deliver_listed(&again, picture, whole, |_| (), &())
            .kept());
        assert!(
            desk.take_landed().resolves(request, 8),
            "{dir}: the tile is repainted"
        );
        assert!(
            matches!(c.artwork(&mut desk, request, 8), Some(p) if !p.is_mask()),
            "{dir}: drew the refusal read while it was being written"
        );
    }
}
