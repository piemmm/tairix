//! Host tests for the grid's icon-artwork arrangement.
//!
//! The pinned defect is that a paint used to read and decode: the first frame
//! of a folder blocked on a sandbox round trip per visible tile. These drive
//! the real cache and desk over counting seams, so what a paint costs is
//! asserted rather than argued.
//!
//! The split the `Run` binary carries with a mutex and a reader thread is
//! driven here as direct calls: the paint side's [`IconPipeline`], the desk it
//! records misses on, and the reader's take/decode/deliver turn. The rules are
//! the same either way, because the decode is the shared
//! [`render_artwork`](tairix_icon::render_artwork) in both.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use tairix_icon::{
    artwork_cache, render_artwork, ArtworkCache, ArtworkDesk, ArtworkKey, ArtworkRasteriser,
    ArtworkReader, ArtworkResolver, BundleVersion, IconArtwork, IconKind, IconRequest,
    InlineArtwork, Resolved,
};
use tairix_log::DiscardSink;
use tairix_reclaim::{PressureBand, ReportedPressure};

use super::IconPipeline;

/// The seat the caches under test are charged to.
const TEST_SEAT: u64 = 1;

/// The key the desks under test index their listed bundles under.
const DESK_KEYS: tairix_hash::BuildSipHash13 =
    tairix_hash::BuildSipHash13::with_seed(tairix_hash::HashSeed::from_words(7, 7));

/// A 1080p 32-bit screen with no memory figure, so the budget is the
/// screenful the shared policy never goes below.
const TEST_FRAME_BYTES: usize = 1920 * 1080 * 4;

/// The tile side every test resolves at.
const SIDE: u32 = 32;

/// The asset one tile's icon resolves to.
const ASSET: &str = "/System/Graphics/Icons/one.png";

/// How many tiers the tested request resolves through: the tile's own asset,
/// then its kind's raster master, then its kind's vector master.
const TIERS: usize = 3;

/// A frame with no room for a single [`SIDE`]-square decode's pixels, so the
/// artwork budget it derives has none either.
const FRAME_TOO_SMALL_FOR_ONE_ICON: usize = 1024;

/// The gauge the pipelines under test are governed by, held at normal for its
/// whole life so tests running in parallel cannot perturb one another.
static NORMAL_PRESSURE: ReportedPressure = ReportedPressure::unknown();

/// Discards audit records; the caches' own audit path is covered where it is
/// defined.
static TEST_SINK: DiscardSink = DiscardSink;

/// A cache built through the one shared constructor, so the budget and
/// classification are the shipping policy's.
fn cache() -> ArtworkCache {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    artwork_cache(
        "files.test-artwork",
        TEST_SEAT,
        (TEST_FRAME_BYTES, 0),
        &NORMAL_PRESSURE,
        &TEST_SINK,
    )
}

/// What the seams have been asked to do, shared rather than owned so a
/// resolver the pipeline has boxed is still countable.
#[derive(Default)]
struct Calls {
    /// How many reads have been asked for.
    reads: Cell<usize>,
    /// How many decodes — the sandbox round trip, in the tests' terms — have
    /// been asked for.
    decodes: Cell<usize>,
}

/// A reader over a fixed path→bytes table that counts every read.
struct CountingReader {
    /// The asset bytes the reader will serve, by path.
    assets: Vec<(String, Vec<u8>)>,
    calls: Rc<Calls>,
}

impl CountingReader {
    /// A reader holding [`ASSET`] alone.
    fn new(calls: &Rc<Calls>) -> Self {
        Self::over(vec![(String::from(ASSET), vec![0u8; 8])], calls)
    }

    /// A reader over exactly `assets`.
    fn over(assets: Vec<(String, Vec<u8>)>, calls: &Rc<Calls>) -> Self {
        Self {
            assets,
            calls: Rc::clone(calls),
        }
    }
}

impl ArtworkReader for CountingReader {
    fn read(&mut self, path: &str) -> Option<Vec<u8>> {
        self.calls.reads.set(self.calls.reads.get() + 1);
        self.assets
            .iter()
            .find(|(held, _)| held == path)
            .map(|(_, bytes)| bytes.clone())
    }
}

/// A rasteriser that answers the exact square it was asked for and counts
/// every decode.
struct CountingRasteriser {
    calls: Rc<Calls>,
}

impl CountingRasteriser {
    /// A rasteriser that has decoded nothing yet.
    fn new(calls: &Rc<Calls>) -> Self {
        Self {
            calls: Rc::clone(calls),
        }
    }
}

impl ArtworkRasteriser for CountingRasteriser {
    fn rasterise(&mut self, side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
        self.calls.decodes.set(self.calls.decodes.get() + 1);
        // Opaque, so a served picture is observably artwork rather than an
        // empty surface.
        Some(vec![255u8; (side as usize) * (side as usize) * 4])
    }
}

/// A cache whose whole artwork budget is smaller than one decode's pixels, so
/// every admission is refused — the only state in which the cache genuinely
/// cannot keep a picture, since no pressure band empties this class below its
/// working-set floor.
fn cacheless() -> ArtworkCache {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    artwork_cache(
        "files.test-artwork-cacheless",
        TEST_SEAT,
        (FRAME_TOO_SMALL_FOR_ONE_ICON, 0),
        &NORMAL_PRESSURE,
        &TEST_SINK,
    )
}

/// The paint side's resolver over a desk the reader also holds — the shape the
/// `Run` binary builds over its reader's mutex, with an `Rc` standing in for
/// the `Arc` and a `RefCell` for the lock.
struct Deferring(Rc<RefCell<ArtworkDesk>>);

impl ArtworkResolver for Deferring {
    fn resolve(&mut self, key: &ArtworkKey, side: u32) -> Resolved {
        self.0.borrow_mut().collect(key, side).0
    }

    fn prefetch(&mut self, key: &ArtworkKey, side: u32) {
        self.0.borrow_mut().want(key, side);
    }

    fn declined(&mut self, key: &ArtworkKey, side: u32, bytes: usize) {
        self.0.borrow_mut().decline(key, side, bytes);
    }

    fn still_shown(&mut self, key: &ArtworkKey, side: u32) {
        self.0.borrow_mut().keep(key, side);
    }

    fn bundle_version(
        &mut self,
        dir: &str,
        listed: tairix_abi::fs::DocumentStamp,
        side: u32,
    ) -> BundleVersion {
        self.0.borrow_mut().version_of(dir, listed, side)
    }
}

/// The whole arrangement one tile is resolved through: the paint side, the
/// desk between it and the reader, and the seams the reader runs over.
struct Arrangement {
    pipeline: IconPipeline,
    desk: Rc<RefCell<ArtworkDesk>>,
    reader: CountingReader,
    rasteriser: CountingRasteriser,
    calls: Rc<Calls>,
}

impl Arrangement {
    /// An arrangement over `cache` and a reader holding exactly `assets`.
    fn over(cache: ArtworkCache, assets: Vec<(String, Vec<u8>)>) -> Self {
        let calls = Rc::new(Calls::default());
        let desk = Rc::new(RefCell::new(ArtworkDesk::new(DESK_KEYS)));
        Self {
            pipeline: IconPipeline::new(cache, Box::new(Deferring(Rc::clone(&desk)))),
            desk,
            reader: CountingReader::over(assets, &calls),
            rasteriser: CountingRasteriser::new(&calls),
            calls,
        }
    }

    /// An arrangement over a budgeted cache and a reader holding [`ASSET`].
    fn new() -> Self {
        Self::over(cache(), vec![(String::from(ASSET), vec![0u8; 8])])
    }

    /// What the seams have been asked to do so far.
    fn work(&self) -> (usize, usize) {
        (self.calls.reads.get(), self.calls.decodes.get())
    }

    /// Resolve one tile exactly as a paint does, reporting whether it drew
    /// real artwork rather than the built-in glyph's coverage mask.
    fn paint(&mut self) -> bool {
        matches!(
            self.pipeline.source().artwork(request(), SIDE),
            Some(picture) if !picture.is_mask()
        )
    }

    /// One turn of the reader: take a recorded decode, run it with nothing
    /// held, deliver it. Reports whether there was one to run.
    fn serve(&mut self) -> bool {
        let Some(job) = self.desk.borrow_mut().next_job() else {
            return false;
        };
        let artwork = render_artwork(&mut self.reader, &mut self.rasteriser, &job.key, job.side);
        self.desk.borrow_mut().deliver(&job, artwork);
        true
    }

    /// Whether a decode has landed since this was last asked.
    fn take_landed(&mut self) -> bool {
        !self.desk.borrow_mut().take_landed().is_empty()
    }

    /// The pressure wake's pair: the cache gives back what the new band no
    /// longer allows, and the desk re-offers what the old one refused.
    fn band_moved(&mut self) -> usize {
        let released = self.pipeline.trim();
        let pipeline = &self.pipeline;
        self.desk
            .borrow_mut()
            .retry_declined(|bytes| pipeline.holds(bytes));
        released
    }
}

/// The request one tile makes: a shipped asset, falling back to its kind.
fn request() -> IconRequest<'static> {
    IconRequest::asset(IconKind::File, ASSET)
}

/// The defect this arrangement exists to fix: a paint must perform no read and
/// no sandbox round trip. The tile draws its built-in glyph and the decode is
/// merely *recorded*.
#[test]
fn a_paint_reads_nothing_and_decodes_nothing() {
    let mut grid = Arrangement::new();

    assert!(
        !grid.paint(),
        "an unresolved tile draws its built-in glyph, never blank"
    );
    assert_eq!(
        grid.work(),
        (0, 0),
        "a paint performed a read or a sandbox round trip"
    );

    // Repainting the same unresolved tile — a scroll step, a hover — still
    // costs nothing, so a frozen window cannot come back by way of a repaint.
    assert!(!grid.paint());
    assert_eq!(grid.work(), (0, 0));
}

/// What the paint used to cost, so the assertion above is not vacuous:
/// resolving the very same tile through the inline resolver reads and decodes
/// before it returns.
///
/// The inline resolver is still the right answer where there is nothing to
/// defer to — it is what the app installs when the kernel grants it no reader
/// thread — so this is a live path, not a relic.
#[test]
fn the_inline_resolver_is_what_made_the_paint_block() {
    let calls = Rc::new(Calls::default());
    let mut pipeline = IconPipeline::new(
        cache(),
        Box::new(InlineArtwork::new(
            CountingReader::new(&calls),
            CountingRasteriser::new(&calls),
        )),
    );

    assert!(
        matches!(
            pipeline.source().artwork(request(), SIDE),
            Some(picture) if !picture.is_mask()
        ),
        "the inline resolver draws the artwork in the frame that asked"
    );
    assert_eq!(
        (calls.reads.get(), calls.decodes.get()),
        (1, 1),
        "and pays a read and a sandbox round trip to do it"
    );
}

/// The reader runs the recorded decode off the paint, and the next paint
/// serves it. One job per turn, and it reports when there is nothing left.
#[test]
fn the_reader_delivers_what_the_paint_recorded() {
    let mut grid = Arrangement::new();
    assert!(!grid.paint());

    assert!(grid.serve(), "the paint recorded a decode to run");
    assert_eq!(grid.work(), (1, 1));
    assert!(grid.take_landed(), "a delivery owes the loop a repaint");
    assert!(!grid.serve(), "one paint records exactly one decode");

    assert!(grid.paint(), "the landed decode is drawn");
    assert_eq!(
        grid.work(),
        (1, 1),
        "the retained decode was produced a second time"
    );
    assert!(
        !grid.take_landed(),
        "a paint that landed nothing must not force a frame"
    );
}

/// A decode the reader has taken is not handed out again while it runs, and a
/// paint during that window records no second one: what makes it safe for the
/// read and the decode to happen with the lock dropped.
#[test]
fn a_decode_in_flight_is_neither_re_offered_nor_re_recorded() {
    let mut grid = Arrangement::new();
    assert!(!grid.paint());

    let job = grid
        .desk
        .borrow_mut()
        .next_job()
        .expect("the paint recorded a decode");
    assert!(
        grid.desk.borrow_mut().next_job().is_none(),
        "a decode already in flight was handed out a second time"
    );
    assert!(
        !grid.paint(),
        "a tile whose decode is in flight draws its built-in glyph"
    );
    assert!(
        grid.desk.borrow_mut().next_job().is_none(),
        "a repaint during the decode recorded a second one"
    );

    let artwork = render_artwork(&mut grid.reader, &mut grid.rasteriser, &job.key, job.side);
    assert!(
        grid.desk.borrow_mut().deliver(&job, artwork).kept(),
        "the delivery of an in-flight decode was refused"
    );
    assert!(grid.paint(), "the landed decode is drawn");
    assert_eq!(grid.work(), (1, 1));
}

/// A teardown while a decode is in flight keeps nothing and owes no repaint,
/// so the reader's last delivery cannot resurrect a window that has gone.
#[test]
fn a_delivery_after_teardown_keeps_nothing() {
    let mut grid = Arrangement::new();
    assert!(!grid.paint());
    let job = grid
        .desk
        .borrow_mut()
        .next_job()
        .expect("the paint recorded a decode");

    grid.desk.borrow_mut().stop();

    let artwork = render_artwork(&mut grid.reader, &mut grid.rasteriser, &job.key, job.side);
    assert!(
        !grid.desk.borrow_mut().deliver(&job, artwork).kept(),
        "a stopped desk kept a delivery"
    );
    assert!(
        !grid.take_landed(),
        "a stopped desk owed the loop a repaint"
    );
    assert!(
        !grid.paint(),
        "a stopped desk answered a paint with artwork"
    );
}

/// A tile none of whose assets exist settles on its built-in glyph, having
/// read each tier exactly once. A retained refusal is what makes the next tier
/// wanted, so the walk costs one paint/serve turn per tier and then stops.
#[test]
fn a_request_whose_every_tier_refuses_settles_on_the_glyph() {
    let mut grid = Arrangement::over(cache(), Vec::new());

    // The tile's own asset, then its kind's raster master, then its kind's
    // vector master.
    for tier in 1..=TIERS {
        assert!(!grid.paint(), "no tier has artwork to draw");
        assert!(grid.serve(), "tier {tier} was not offered");
        assert_eq!(
            grid.work(),
            (tier, 0),
            "an unreadable asset must never reach the decoder"
        );
    }

    assert!(
        !grid.paint(),
        "an exhausted request draws the built-in glyph, never blank"
    );
    assert!(
        !grid.serve(),
        "every tier is a retained refusal, so nothing is asked for again"
    );
    assert_eq!(grid.work(), (TIERS, 0));
}

/// A decode the cache retained is never produced again: the retained answer is
/// what serves every later paint, however many there are.
#[test]
fn a_retained_decode_is_never_produced_twice() {
    let mut grid = Arrangement::new();
    assert!(!grid.paint());
    assert!(grid.serve());
    assert!(grid.paint());

    assert!(grid.paint());
    assert!(!grid.serve(), "a repaint re-asked for a retained decode");
    assert_eq!(grid.work(), (1, 1));
}

/// A cache with no room for the decode declines it, and the desk stops
/// offering it. Without that, the repaint the landing drove asks again, the
/// answer is refused again, and every tile on screen is read and decoded on
/// every frame — precisely when memory is short.
#[test]
fn a_declined_decode_is_never_offered_again_until_the_band_moves() {
    let mut grid = Arrangement::over(cacheless(), vec![(String::from(ASSET), vec![0u8; 8])]);

    assert!(!grid.paint());
    assert!(grid.serve());
    // Collected, and refused: nothing is retained, so the tile still draws
    // its glyph.
    assert!(!grid.paint());
    assert_eq!(grid.work(), (1, 1));

    assert!(!grid.paint());
    assert!(!grid.serve(), "a declined decode was offered again");
    assert_eq!(grid.work(), (1, 1));
}

/// A band change offers a declined decode again only once the cache would
/// keep it: a band that leaves the cache unable to hold it asks for nothing,
/// and room the cache has come to have is what makes it worth asking again.
///
/// Regression: every band change offered every declined decode again, though
/// between the deepest bands the room for them is the same, so each change
/// re-read and re-decoded every refused icon only to refuse it again.
#[test]
fn a_band_change_offers_again_only_what_the_cache_would_keep() {
    let mut grid = Arrangement::over(cacheless(), vec![(String::from(ASSET), vec![0u8; 8])]);
    assert!(!grid.paint());
    assert!(grid.serve());
    assert!(!grid.paint(), "the decode was declined");

    let _ = grid.band_moved();
    assert!(!grid.paint());
    assert!(
        !grid.serve(),
        "a cache that still cannot hold it was asked again"
    );
    assert_eq!(grid.work(), (1, 1));

    grid.pipeline.rescale(TEST_FRAME_BYTES);
    let _ = grid.band_moved();
    assert!(!grid.paint());
    assert!(grid.serve(), "a cache with room for it asks again");
    assert_eq!(grid.work(), (2, 2));
}

/// [`Deferring`], counting the asks for a listed bundle's version.
struct CountingVersions {
    inner: Deferring,
    asked: Rc<Cell<usize>>,
}

impl ArtworkResolver for CountingVersions {
    fn resolve(&mut self, key: &ArtworkKey, side: u32) -> Resolved {
        self.inner.resolve(key, side)
    }

    fn still_shown(&mut self, key: &ArtworkKey, side: u32) {
        self.inner.still_shown(key, side);
    }

    fn bundle_version(
        &mut self,
        dir: &str,
        listed: tairix_abi::fs::DocumentStamp,
        side: u32,
    ) -> BundleVersion {
        self.asked.set(self.asked.get() + 1);
        self.inner.bundle_version(dir, listed, side)
    }
}

/// A listed bundle's version is asked of the readers' desk once a turn,
/// however often the turn walks its tile — its paint and its note that it is
/// still shown — and asked again the next turn.
#[test]
fn a_bundles_version_is_asked_once_a_turn() {
    let asked = Rc::new(Cell::new(0));
    let desk = Rc::new(RefCell::new(ArtworkDesk::new(DESK_KEYS)));
    let resolver = CountingVersions {
        inner: Deferring(Rc::clone(&desk)),
        asked: Rc::clone(&asked),
    };
    let mut pipeline = IconPipeline::new(cache(), Box::new(resolver));
    let listed = tairix_abi::fs::DocumentStamp {
        size: 1,
        modified: tairix_abi::time::Time64::UNIX_EPOCH,
        id: tairix_abi::fs::FileId {
            volume: [1; 16],
            node: 7,
        },
        content_gen: 1,
    };
    let request = IconRequest::listed_bundle(IconKind::AppBundle, "/Users/ann/One.app", listed);
    let shown = tairix_browse::render::ShownArt {
        request,
        side: SIDE,
        at: tairix_geometry::Rect::new(0, 0, SIDE, SIDE),
    };
    pipeline.begin_turn();
    let _ = pipeline.source().artwork(request, SIDE);
    let landed = desk.borrow_mut().take_landed();
    assert!(!pipeline.moved_by(&landed, shown));
    assert_eq!(asked.get(), 1, "a turn asked more than once");
    pipeline.begin_turn();
    let _ = pipeline.source().artwork(request, SIDE);
    assert_eq!(asked.get(), 2, "a new turn did not ask again");
}

// ---------------------------------------------------------------------
// A whole window's grid, over the real renderer
// ---------------------------------------------------------------------
//
// The tests above drive one tile. These drive a window's worth through the
// real `lib/browse` grid renderer at the app's own default window size, which
// is what caught the defect the single-tile tests could not see: a repaint
// drew every tile's artwork *once* and then gave most of them back to the
// glyph, because the cache could not hold what one frame draws and an evicted
// key was answered "not yet" for ever.

mod grid {
    use alloc::boxed::Box;
    use alloc::format;
    use alloc::rc::Rc;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::cell::{Cell, RefCell};

    use tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
    use tairix_abi::fs::DocumentStamp;
    use tairix_abi::{
        AppInfoHeader, Errno, FileId, Time64, APPINFO_MAGIC, BUNDLE_ID_MAX, BUNDLE_NAME_MAX,
        BUNDLE_VERSION_MAX, LIBRARY_ICON_MAX, SYSCALL_TABLE_HASH_LEN,
    };
    use tairix_browse::render::{entry_rect, manager_art, scroll_wheel};
    use tairix_browse::{
        render_into, Browser, DirectorySource, Entry, EntryChange, EntryKind, Listing,
        ManagerChrome, ManagerToolModel, ToolbarBand, ViewMode, MANAGER_TOOLS, WIN_HEIGHT,
        WIN_WIDTH,
    };
    use tairix_geometry::{Rect, Scale};
    use tairix_icon::{
        artwork_cache, render_artwork, ArtworkDesk, ArtworkRasteriser, ArtworkReader, BundleFiles,
        IconArtwork, IconArtworkSource, IconPicture, IconRequest, Landed, ListedBundle,
    };
    use tairix_log::DiscardSink;
    use tairix_raster::Surface;
    use tairix_reclaim::{PressureBand, ReportedPressure};
    use tairix_theme::Theme;

    use super::{Calls, Deferring, DESK_KEYS};
    use crate::icons::IconPipeline;

    /// Bundles in the browsed directory: more than a window shows, so the view
    /// scrolls and the visible set is a true subset.
    const BUNDLES: usize = 64;

    /// The bundle icon every fixture bundle names in its own manifest.
    const ICON: &str = "icon.png";

    /// The QEMU desktop's 1024×768 output.
    const SCREEN_BYTES: usize = 1024 * 768 * 4;

    /// The QEMU desktop's 256 MiB machine.
    const MACHINE_BYTES: usize = 256 << 20;

    /// Held at normal for its whole life, so tests running in parallel cannot
    /// perturb one another's band.
    static PRESSURE: ReportedPressure = ReportedPressure::unknown();

    /// Discards audit records; the cache's audit path is covered where it is
    /// defined.
    static SINK: DiscardSink = DiscardSink;

    /// A directory of application bundles, as `/System/Commands` is.
    struct Bundles;

    impl DirectorySource for Bundles {
        fn list(&mut self, _components: &[String]) -> Result<Listing, Errno> {
            Ok(Listing::Ready(
                (0..BUNDLES)
                    .map(|i| {
                        Entry::new(
                            format!("cmd-{i:03}.app"),
                            EntryKind::Bundle,
                            0,
                            Time64::UNIX_EPOCH,
                        )
                    })
                    .collect(),
            ))
        }
    }

    /// A structurally valid manifest naming [`ICON`] as the bundle's own icon.
    /// The artwork layer decodes the header's shape, not its signature.
    fn manifest() -> Vec<u8> {
        fn inline<const N: usize>(text: &str) -> ([u8; N], u8) {
            let mut buf = [0u8; N];
            buf[..text.len()].copy_from_slice(text.as_bytes());
            (buf, u8::try_from(text.len()).expect("short"))
        }
        let (id, id_len) = inline::<BUNDLE_ID_MAX>("os.tairix.test");
        let (name, name_len) = inline::<BUNDLE_NAME_MAX>("test");
        let (version, version_len) = inline::<BUNDLE_VERSION_MAX>("0.1.0");
        let (library_icon, library_icon_len) = inline::<LIBRARY_ICON_MAX>(ICON);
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

    /// Serves every bundle's manifest and its named icon, counting reads.
    struct BundleReader {
        calls: Rc<Calls>,
    }

    impl ArtworkReader for BundleReader {
        fn read(&mut self, path: &str) -> Option<Vec<u8>> {
            self.calls.reads.set(self.calls.reads.get() + 1);
            if path.ends_with("/AppInfo") {
                return Some(manifest());
            }
            path.ends_with(ICON).then(|| vec![0u8; 16])
        }
    }

    /// Answers the exact square asked for, opaque so a served picture is
    /// observably artwork, and counts every sandbox round trip.
    struct Decoder {
        calls: Rc<Calls>,
    }

    impl ArtworkRasteriser for Decoder {
        fn rasterise(&mut self, side: u32, _bytes: &[u8]) -> Option<Vec<u8>> {
            self.calls.decodes.set(self.calls.decodes.get() + 1);
            Some(vec![255u8; (side as usize) * (side as usize) * 4])
        }
    }

    /// What one frame drew: artwork tiles against glyph-mask ones.
    #[derive(Default)]
    struct Drawn {
        artwork: Cell<usize>,
        glyph: Cell<usize>,
    }

    /// The app's real lookup, tallying which tier each draw site ended on.
    struct Tally<'a> {
        source: IconArtworkSource<'a>,
        drawn: &'a Drawn,
    }

    impl IconArtwork for Tally<'_> {
        fn artwork(&mut self, request: IconRequest<'_>, side: u32) -> Option<IconPicture<'_>> {
            // Copied out before the lookup borrows `self` for the returned
            // picture's lifetime.
            let drawn = self.drawn;
            let picture = self.source.artwork(request, side);
            let counter = match picture {
                Some(picture) if !picture.is_mask() => &drawn.artwork,
                Some(_) | None => &drawn.glyph,
            };
            counter.set(counter.get() + 1);
            picture
        }
    }

    /// A window's worth of the real grid over the real arrangement.
    struct Window {
        pipeline: IconPipeline,
        desk: Rc<RefCell<ArtworkDesk>>,
        reader: BundleReader,
        rasteriser: Decoder,
        calls: Rc<Calls>,
        browser: Browser<Bundles>,
        surface: Surface,
        theme: Theme,
        viewport: Rect,
    }

    impl Window {
        /// A grid window of the app's own default client size, its artwork
        /// budgeted as the app budgets it: the share of the machine's memory,
        /// never below one screenful.
        fn open() -> Self {
            PRESSURE.report(PressureBand::Normal);
            let (w, h) = (WIN_WIDTH, WIN_HEIGHT);
            let mut browser = Browser::open_root(Bundles).expect("the fixture root lists");
            browser.set_view_mode(ViewMode::LargeIcons);
            let calls = Rc::new(Calls::default());
            let desk = Rc::new(RefCell::new(ArtworkDesk::new(DESK_KEYS)));
            Self {
                pipeline: IconPipeline::new(
                    artwork_cache(
                        "files.test-grid",
                        1,
                        (SCREEN_BYTES, MACHINE_BYTES),
                        &PRESSURE,
                        &SINK,
                    ),
                    Box::new(Deferring(Rc::clone(&desk))),
                ),
                desk,
                reader: BundleReader {
                    calls: Rc::clone(&calls),
                },
                rasteriser: Decoder {
                    calls: Rc::clone(&calls),
                },
                calls,
                browser,
                surface: Surface::new(w, h).expect("a window-sized surface"),
                theme: Theme::dark(),
                viewport: Rect::new(0, 0, w, h),
            }
        }

        /// How many sandbox round trips this window's tiles have cost.
        fn decodes(&self) -> usize {
            self.calls.decodes.get()
        }

        /// Paint the whole window, reporting what each tile drew.
        fn paint(&mut self) -> (usize, usize) {
            draw(
                &mut self.pipeline,
                &self.browser,
                &mut self.surface,
                &self.theme,
                self.viewport,
            )
        }

        /// Run every decode the last paint recorded, as the reader does before
        /// the nudge that drives the repaint drawing the batch.
        fn drain(&mut self) -> usize {
            let mut ran = 0;
            loop {
                // The take is its own statement so the borrow is dropped
                // before the decode runs, exactly as the reader drops the lock
                // before it reads.
                let Some(job) = self.desk.borrow_mut().next_job() else {
                    return ran;
                };
                let artwork =
                    render_artwork(&mut self.reader, &mut self.rasteriser, &job.key, job.side);
                self.desk.borrow_mut().deliver(&job, artwork);
                ran += 1;
            }
        }

        /// Scroll the grid by `detents` turns of the wheel.
        fn scroll(&mut self, detents: i32) {
            assert!(
                scroll_wheel(
                    &mut self.browser,
                    Scale::ONE,
                    &self.theme,
                    self.viewport,
                    ToolbarBand::Hidden,
                    (0, detents * SCROLL_UNITS_PER_DETENT),
                    &mut tairix_controls::damage::sink(),
                ),
                "the grid did not scroll"
            );
        }

        /// Paint and drain until a paint records nothing more, then report what
        /// that settled paint drew.
        fn settle(&mut self) -> (usize, usize) {
            for _ in 0..8 {
                let drawn = self.paint();
                if self.drain() == 0 {
                    return drawn;
                }
            }
            panic!("the grid never settled");
        }
    }

    /// The chrome the grid windows under test draw: none, so every picture is
    /// a tile's.
    const GRID_ONLY: ManagerChrome<'static> = ManagerChrome {
        tools: MANAGER_TOOLS,
        tool_model: ManagerToolModel::none(),
        sidebar: None,
        toolbar: ToolbarBand::Hidden,
        renaming: None,
    };

    /// Paint `browser` whole into `surface` through `pipeline` as a turn of
    /// the loop does, reporting what each tile drew.
    fn draw<S: DirectorySource>(
        pipeline: &mut IconPipeline,
        browser: &Browser<S>,
        surface: &mut Surface,
        theme: &Theme,
        viewport: Rect,
    ) -> (usize, usize) {
        pipeline.begin_turn();
        let drawn = Drawn::default();
        let mut tally = Tally {
            source: pipeline.source(),
            drawn: &drawn,
        };
        render_into(
            surface,
            browser,
            Scale::ONE,
            theme,
            viewport,
            &GRID_ONLY,
            &mut tally,
        );
        (drawn.artwork.get(), drawn.glyph.get())
    }

    /// The slots of `browser` a landing marks for repaint, as the loop marks
    /// them.
    fn marked(
        pipeline: &mut IconPipeline,
        browser: &Browser<Bundles>,
        theme: &Theme,
        viewport: Rect,
        landed: &Landed,
    ) -> Vec<Rect> {
        let mut moved = Vec::new();
        manager_art(
            browser,
            (Scale::ONE, theme),
            viewport,
            &GRID_ONLY,
            &mut |art| {
                if pipeline.moved_by(landed, art) {
                    moved.push(art.at);
                }
            },
        );
        moved
    }

    /// The reported defect: copying applications into a folder repainted
    /// every window whole each time one's icon landed — every tile of the
    /// folder they came from included. A landing marks the tiles drawn
    /// through what landed and nothing else: the new application's, in the
    /// window that shows it.
    #[test]
    fn a_landing_marks_only_the_tile_it_pictures_in_any_window() {
        let mut win = Window::open();
        let (tiles, glyphs) = win.settle();
        assert!(tiles > 0 && glyphs == 0, "the source window never settled");
        let mut dest = Browser::open_root(Bundles).expect("the fixture root lists");
        dest.set_view_mode(ViewMode::LargeIcons);
        let mut dest_surface =
            Surface::new(win.viewport.width, win.viewport.height).expect("a window-sized surface");
        let theme = Theme::dark();
        assert_eq!(
            draw(
                &mut win.pipeline,
                &dest,
                &mut dest_surface,
                &theme,
                win.viewport
            ),
            (tiles, 0)
        );
        // The loop takes every batch it is woken for; these were the settle's.
        let _ = win.desk.borrow_mut().take_landed();

        // The copy lands an application where the destination shows it.
        assert!(dest
            .apply_changes(vec![EntryChange::Upsert(Entry::new(
                "aaa.app",
                EntryKind::Bundle,
                0,
                Time64::UNIX_EPOCH,
            ))])
            .is_ok_and(|moved| moved.is_some()));
        let index = dest
            .entries()
            .iter()
            .position(|entry| entry.name() == "aaa.app")
            .expect("listed");
        let _ = draw(
            &mut win.pipeline,
            &dest,
            &mut dest_surface,
            &theme,
            win.viewport,
        );
        assert_eq!(win.drain(), 1, "the new tile asked for one decode");

        let landed = win.desk.borrow_mut().take_landed();
        let (browser, viewport) = (&win.browser, win.viewport);
        assert!(
            marked(&mut win.pipeline, browser, &theme, viewport, &landed).is_empty(),
            "the folder copied from repainted for a tile it does not show"
        );
        let tile = entry_rect(
            &dest,
            Scale::ONE,
            &theme,
            viewport,
            ToolbarBand::Hidden,
            index,
        )
        .expect("the new tile shows");
        assert_eq!(
            marked(&mut win.pipeline, &dest, &theme, viewport, &landed),
            vec![tile],
            "the destination repainted more than the tile that landed"
        );
    }

    /// The reported defect: after the decodes had landed and a frame had drawn
    /// them, the *next* frame of the same unchanged window gave most tiles back
    /// to the built-in glyph — and nothing re-decoded them, so the window sat
    /// like that until unrelated input arrived. Scrolling made it frequent
    /// because a scroll is what brings undecoded tiles into view.
    #[test]
    fn a_grid_keeps_every_tile_s_artwork_across_repaints() {
        let mut win = Window::open();
        let (tiles, glyphs) = win.settle();
        assert!(tiles > 0, "the grid drew no tiles at all");
        assert_eq!(glyphs, 0, "a settled grid still drew {glyphs} glyphs");

        let decodes = win.decodes();
        for frame in 1..=3 {
            assert_eq!(
                win.paint(),
                (tiles, 0),
                "repaint {frame} gave tiles back to the glyph"
            );
        }
        assert_eq!(
            win.decodes(),
            decodes,
            "a repaint of an unchanged window re-decoded artwork it already held"
        );
    }

    /// Scrolling to fresh tiles and back keeps every tile's artwork: the icons
    /// scrolled away are still retained, so returning to them costs no decode.
    #[test]
    fn scrolling_back_and_forth_costs_no_second_decode() {
        let mut win = Window::open();
        let (tiles, _) = win.settle();

        win.scroll(3);
        let (shown, glyphs) = win.settle();
        assert!(shown > 0, "a scrolled grid drew no tiles");
        assert_eq!(glyphs, 0, "a scrolled grid drew glyphs");
        let decodes = win.decodes();

        win.scroll(-3);
        assert_eq!(
            win.paint(),
            (tiles, 0),
            "scrolling back drew glyphs for artwork already decoded"
        );
        assert_eq!(
            win.decodes(),
            decodes,
            "scrolling back re-decoded what was still retained"
        );
    }

    /// The bundle a plain `cp` is writing, as the folder it is copied into
    /// lists it.
    const COPIED: &str = "Tool.app";

    /// Where its manifest names its icon.
    const COPIED_ICON: &str = "/Tool.app/Resources/icon.png";

    /// The folder a bundle is being copied into, listing it at the one version
    /// its directory had when the copy made it.
    struct CopyTarget;

    impl DirectorySource for CopyTarget {
        fn list(&mut self, _components: &[String]) -> Result<Listing, Errno> {
            let bundle = Entry::new(COPIED, EntryKind::Bundle, 0, Time64::UNIX_EPOCH);
            let id = FileId {
                volume: [1; 16],
                node: 7,
            };
            Ok(Listing::Ready(vec![bundle.with_id(id)]))
        }
    }

    /// A bundle half-written by a copy: its manifest is whole, and its icon is
    /// there only once `written` says the copy has reached it.
    struct Copying {
        written: Rc<Cell<bool>>,
    }

    impl Copying {
        /// What the bundle's picture is read from now, as a reader stats it:
        /// the manifest as written, and the icon once it is.
        fn files(&self) -> BundleFiles {
            let stamp = |node| DocumentStamp {
                size: 16,
                modified: Time64::UNIX_EPOCH,
                id: FileId {
                    volume: [1; 16],
                    node,
                },
                content_gen: 1,
            };
            BundleFiles {
                manifest: Some(stamp(8)),
                icon: self.written.get().then(|| stamp(9)),
            }
        }
    }

    impl ArtworkReader for Copying {
        fn read(&mut self, path: &str) -> Option<Vec<u8>> {
            match path {
                "/Tool.app/AppInfo" => Some(manifest()),
                COPIED_ICON if self.written.get() => Some(vec![0u8; 16]),
                _ => None,
            }
        }
    }

    /// Run every decode `desk` holds as the file manager's readers run one —
    /// a listed bundle's files read first, its follow armed as they are, and
    /// its picture decoded only where they moved — and deliver each. Answers
    /// how many ran.
    fn produce_all(
        desk: &RefCell<ArtworkDesk>,
        (reader, rasteriser): &mut (Copying, Decoder),
    ) -> usize {
        let mut ran = 0;
        loop {
            let Some(job) = desk.borrow_mut().next_job() else {
                return ran;
            };
            let produced = job.produce(
                (&mut *reader, &mut *rasteriser),
                |bundle, reader| {
                    desk.borrow_mut().follows(bundle);
                    reader.files()
                },
                |bundle| desk.borrow().files_of(bundle),
            );
            desk.borrow_mut()
                .deliver_produced(&job, produced, |_| (), &());
            ran += 1;
        }
    }

    /// The copy defect in a window: a bundle a plain `cp` was still writing
    /// was read before its icon was there, and the refusal stood until its
    /// folder's listing moved. Its picture is keyed by the files it was read
    /// from, which are followed while it shows, so the window shows its own
    /// icon once the copy writes it.
    #[test]
    fn a_bundle_whose_icon_arrives_after_a_refused_read_shows_its_own_icon() {
        PRESSURE.report(PressureBand::Normal);
        let (w, h) = (WIN_WIDTH, WIN_HEIGHT);
        let mut browser = Browser::open_root(CopyTarget).expect("the fixture root lists");
        browser.set_view_mode(ViewMode::LargeIcons);
        let desk = Rc::new(RefCell::new(ArtworkDesk::new(DESK_KEYS)));
        // The follower has made its wait, so the bundles shown are followed.
        desk.borrow_mut().follow_bundles();
        let mut pipeline = IconPipeline::new(
            artwork_cache(
                "files.test-copy",
                1,
                (SCREEN_BYTES, MACHINE_BYTES),
                &PRESSURE,
                &SINK,
            ),
            Box::new(Deferring(Rc::clone(&desk))),
        );
        let written = Rc::new(Cell::new(false));
        let calls = Rc::new(Calls::default());
        let mut seams = (
            Copying {
                written: Rc::clone(&written),
            },
            Decoder {
                calls: Rc::clone(&calls),
            },
        );
        let mut surface = Surface::new(w, h).expect("a window-sized surface");
        let (theme, viewport) = (Theme::dark(), Rect::new(0, 0, w, h));
        let mut settle = |pipeline: &mut IconPipeline, seams: &mut (Copying, Decoder)| {
            for _ in 0..8 {
                let drawn = draw(pipeline, &browser, &mut surface, &theme, viewport);
                if produce_all(&desk, seams) == 0 {
                    return drawn;
                }
            }
            panic!("the window never settled");
        };

        let (artwork, glyphs) = settle(&mut pipeline, &mut seams);
        assert!(
            artwork == 0 && glyphs > 0,
            "a half-written bundle draws its built-in picture"
        );
        let bundle = ListedBundle {
            dir: format!("/{COPIED}"),
            listed: browser.entries()[0].stamp(),
        };
        assert!(
            desk.borrow_mut().follows(&bundle),
            "a bundle a window shows is followed"
        );

        // The copy writes the icon, and the follower hears it.
        written.set(true);
        assert!(
            desk.borrow_mut().moved(&bundle),
            "a followed bundle's change has it read again"
        );
        let (artwork, glyphs) = settle(&mut pipeline, &mut seams);
        assert!(
            artwork > 0 && glyphs == 0,
            "the bundle shows its own icon once its icon is written"
        );
        assert_eq!(calls.decodes.get(), 1, "only the whole icon was decoded");
    }
}
