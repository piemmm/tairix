//! Headless unit tests for the desktop session glue.

/// Every request this binary makes, metered per thread, so a test can have the
/// heap refuse a buffer as an exhausted one would.
#[global_allocator]
static ALLOC: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use tairix_abi::driver::display::{
    DamageList, DamageRect, DisplayFormat, DisplayMode, DisplayPower, RefreshRate,
};
use tairix_abi::notify_ipc::{NotifyBody, NotifyRequest, NotifySeverity, NotifyTitle};
use tairix_abi::switchboard_ipc::{
    CommandSection, FrameReport, MachineReport, SeatReport, SwitchboardCommand, SwitchboardRequest,
    OWNER_BUNDLE_MAX, SEAT_REPORT_OWNERS_MAX,
};
use tairix_abi::sysinfo::CACHE_LABEL_MAX;
use tairix_abi::window_ipc::{
    AppBar, AppBarClick, AppMenu, AppMenuEntry, AppMenuEntryText, AppMenuItem, AppMenuItemId,
    AppMenuLabel, AppMenuRow, AppMenuSymbol, ClipboardKind, CursorShape, LayerDepth, MenuRefusal,
    PointerAction, ScrollBarPlace, ScrollBars, ScrollSpan, StackPlace, ToolOver, WindowEvent,
    WindowFurniture, WindowRegion,
};
use tairix_abi::window_ipc::{MenuAnchor, MenuOwner};
use tairix_abi::{
    manifest_header, AppIdentity as AttestedApp, AppInfoHeader, DriverError, Errno, ProcId,
    NANOS_PER_SEC_U64, NO_TIMEOUT_NS, SWITCHBOARD_RUN_PATH,
};
use tairix_controls::damage::Repaint;
use tairix_controls::{ChainModel, ChainRow, ControlState, Fact, FactList, MenuItem, PointerState};
use tairix_cursor::CursorTheme;
use tairix_display::Presenter;
use tairix_greeter::{Ticket, Tickets, Verdict, Verifier, UNNAMED_ACCOUNT};
use tairix_hash::BuildFastHash;
use tairix_icon::{
    artwork_cache, icon_artwork_path, ArtworkCache, ArtworkDesk, ArtworkJob, ArtworkKey,
    ArtworkRasteriser, ArtworkResolver, IconArtworkSource, IconKind, IconSet, InlineArtwork,
    Landed, NoArtwork, Resolved, MAX_ARTWORK_BYTES,
};
use tairix_log::{Event, FieldValue, Sink};
use tairix_proglib::{
    BundlePath, Catalog, DisplayName, EntryId, IconAsset, LibraryCategory, LibraryEntry,
    LIBRARY_PATH, LIBRARY_PUBLISHER, MAX_ENTRIES,
};
use tairix_reclaim::{CacheLedger, PressureBand, ReclaimCache, ReportedPressure};
use tairix_taskbar::{
    icon_cache, Edge, EntryRow, IconEpoch, ItemAt, TaskId, TaskbarConfig, TaskbarRenderer,
    TaskbarRepaint, TaskbarResponse, PICKER_CLOSE_GRACE_NS, PICKER_OPEN_DELAY_NS,
};
use tairix_theme::{
    Appearance, CursorKind, CursorSet, CursorSetId, Metrics, MotionInteraction, SurfaceGround,
    Theme, ThemeError, ThemeId, ThemeRegistry, Timeline,
};
use tairix_wm::{
    chrome_cache, cursor_cache, frost_cache, ChromeEpoch, Color, Compositor, Corners, FrostEpoch,
    FrostField, InputEvent, InputResponse, Key, NamedKey, Point, PointerButton, PointerCatch, Rect,
    Scale, Surface, WindowActivationState, WindowChrome, WindowControlKind, WindowId,
};

use crate::apps::{SlotKey, UNATTRIBUTED_LABEL};
use crate::menu::{
    ChainAction, ChainAnswer, ChainGeometry, ChainOutcome, ChainOwner, MenuChain, SurfaceKind,
};
use crate::shell::{SettleWork, Timed};
use crate::{
    deliver_pending_open, desktop_info, drop_is_noteworthy, is_installed, load_cursor_theme,
    load_icon_set, load_installed, load_library, maybe_send_seat_report, open_tray, picker_cells,
    resolve_launch, resolve_library_icons, resolve_window_identities, serve_switchboard_request,
    tool_move_abandoned_event, tool_move_event, AppBarService, AppGroup, ArtworkFileReader,
    BundleIndex, DesktopSession, DesktopShell, DocumentRelay, FrameContent, FramePacer,
    FrameReportGate, Handover, InputSource, Launch, LaunchHost, LaunchTable, LaunchTarget,
    LockOutcome, OwnerBundleGate, OwnerWindow, Paper, PresentedOwners, Programs, ScreenFade,
    ScreenLock, SessionFileReader, SessionInputResponse, SessionInputRouter, SessionWindows,
    ShellOutcome, ShellWindowHost, Stopped, SwitchboardMailbox, SwitchboardOutcome,
    SwitchboardRefusal, SwitchboardServe, TaskBridge, TaskbarPresenter, UnlockAnswer, UnlockAsk,
    DESKTOP_REVEALED, DESKTOP_REVEALED_MESSAGE, DESKTOP_SESSION_RANGE_END,
    DESKTOP_SESSION_RANGE_START, MAX_BAR_APPS, MIN_FRAME_REPORT_INTERVAL_NS,
};
use tairix_svg::font::NoFonts;
use tairix_window::WindowSizing;

/// A valid SVG asset (a single filled triangle on a square grid) that decodes
/// to a non-empty vector form, so loading it is observably different from the
/// built-in fallback.
const VALID_SVG: &[u8] = br##"<svg viewBox="0 0 24 24">
    <polygon points="2,2 22,2 12,22" fill="#ffaa00"/>
</svg>"##;

/// Bytes that are not a decodable SVG document at all, so the per-kind decode
/// returns an error and the loader falls back to the built-in artwork.
const MALFORMED_SVG: &[u8] = b"this is not an SVG document";

/// An in-memory [`SessionFileReader`]: a path→bytes table standing in for
/// the VFS, returning [`Errno::NotFound`] for any path it does not hold.
#[derive(Default)]
pub(crate) struct MemoryAssets {
    files: Vec<(String, Vec<u8>)>,
    /// Every path read, in order, so a test can count reads. Shared rather
    /// than owned because the store walk reads through a shared borrow.
    reads: core::cell::RefCell<Vec<String>>,
    /// A directory whose listing is refused, as a store the session may not
    /// read is.
    unlistable: Option<String>,
}

impl MemoryAssets {
    pub(crate) fn with(mut self, path: &str, bytes: &[u8]) -> Self {
        self.files.push((String::from(path), bytes.to_vec()));
        self
    }

    /// These assets with the directory `path` refusing to be listed.
    pub(crate) fn with_unlistable(mut self, path: &str) -> Self {
        self.unlistable = Some(String::from(path));
        self
    }

    /// How many times `path` has been read, so a test can assert that a
    /// resolution reads a manifest once rather than once per slot.
    fn reads(&self, path: &str) -> usize {
        self.reads
            .borrow()
            .iter()
            .filter(|read| read.as_str() == path)
            .count()
    }

    /// The bytes at `path`, recording the read.
    fn get(&self, path: &str) -> Result<Vec<u8>, Errno> {
        self.reads.borrow_mut().push(String::from(path));
        self.files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, bytes)| bytes.clone())
            .ok_or(Errno::NotFound)
    }
}

/// Answers as the VFS reader does: at most one byte past `max`, so a caller
/// that names the wrong bound reads a prefix here exactly as it would there.
impl SessionFileReader for MemoryAssets {
    fn read(&mut self, path: &str, max: usize) -> Result<Vec<u8>, Errno> {
        let mut bytes = self.get(path)?;
        bytes.truncate(max.saturating_add(1));
        Ok(bytes)
    }
}

/// The store tree the walk sees, derived from the very path table the file
/// reads come from: a directory lists the distinct next components of every
/// path beneath it, and holds no entries at all when nothing is beneath it —
/// which is how an absent store root reads.
impl tairix_appstore::StoreReader for MemoryAssets {
    fn list_dir(&self, path: &str) -> Result<Option<Vec<tairix_appstore::DirEntry>>, Errno> {
        if self.unlistable.as_deref() == Some(path) {
            return Err(Errno::PermissionDenied);
        }
        let prefix = format!("{path}/");
        let mut entries: Vec<tairix_appstore::DirEntry> = Vec::new();
        for (held, _) in &self.files {
            let Some(rest) = held.strip_prefix(&prefix) else {
                continue;
            };
            let (name, directory) = match rest.split_once('/') {
                Some((head, _)) => (head, true),
                None => (rest, false),
            };
            if entries.iter().any(|entry| entry.name == name) {
                continue;
            }
            entries.push(tairix_appstore::DirEntry {
                name: String::from(name),
                directory,
            });
        }
        Ok((!entries.is_empty()).then_some(entries))
    }

    fn read_appinfo(&self, bundle: &str) -> Result<Option<Vec<u8>>, Errno> {
        match self.get(&tairix_appstore::manifest_path(bundle)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(Errno::NotFound) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

impl SessionFileReader for &mut MemoryAssets {
    fn read(&mut self, path: &str, max: usize) -> Result<Vec<u8>, Errno> {
        (**self).read(path, max)
    }
}

/// The seat every shell under test is charged to.
const TEST_SEAT: u64 = 1;

/// A 1080p 32-bit frame: the backing the shells under test derive their
/// rasterised-asset budgets from, so the ceiling exercised here is the
/// real derivation rather than a number invented for the test.
const TEST_FRAME_BYTES: usize = 1920 * 1080 * 4;

/// The memory the test machine reports: none, so its frost ceiling is the one
/// screenful a machine that cannot read its memory keeps.
const TEST_MEMORY: usize = 0;

/// Discards audit records. These tests assert session behaviour; the
/// caches' audit path is covered where it is defined.
struct SilentSink;

impl Sink for SilentSink {
    fn write_event(&self, _event: &Event<'_>) {}
}

static TEST_SINK: SilentSink = SilentSink;

/// The gauge the shells under test are governed by, held at normal for
/// its whole life so tests running in parallel cannot perturb one
/// another. A test that moves the band declares its own gauge.
static NORMAL_PRESSURE: ReportedPressure = ReportedPressure::unknown();

/// A glyph cache at normal pressure for a renderer used on its own,
/// outside a whole shell.
fn test_icon_cache() -> ReclaimCache<IconKind, Surface, IconEpoch, BuildFastHash> {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    icon_cache(TEST_SEAT, TEST_FRAME_BYTES, &NORMAL_PRESSURE, &TEST_SINK)
}

/// The window-furniture cache every compositor under test is built with,
/// at normal pressure and through the shipping desktop policy — the
/// compositor takes it as an argument exactly as the session hands it one.
pub(crate) fn test_chrome_cache() -> ReclaimCache<WindowId, WindowChrome, ChromeEpoch, BuildFastHash>
{
    NORMAL_PRESSURE.report(PressureBand::Normal);
    chrome_cache(TEST_SEAT, TEST_FRAME_BYTES, &NORMAL_PRESSURE, &TEST_SINK)
}

/// The frosted-backdrop cache every compositor under test is built with, on
/// the same terms as its furniture cache.
pub(crate) fn test_frost_cache() -> ReclaimCache<WindowId, FrostField, FrostEpoch, BuildFastHash> {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    frost_cache(
        TEST_SEAT,
        TEST_FRAME_BYTES,
        TEST_MEMORY,
        &NORMAL_PRESSURE,
        &TEST_SINK,
    )
}

/// The pressure gauge every compositor under test is built over — the same
/// one its caches read, so the desktop under test has a single notion of
/// how tight memory is, exactly as the shipping session does.
pub(crate) fn test_pressure() -> &'static ReportedPressure {
    &NORMAL_PRESSURE
}

/// A distinct attested window owner. The bytes are opaque to everything
/// but equality, so `fill` only has to differ between owners.
pub(crate) fn window_owner(fill: u8) -> ProcId {
    ProcId::from_raw([fill; tairix_abi::PROC_ID_LEN])
}

/// The application every test opening a chain for one of its windows names.
pub(crate) const MENU_CLIENT: ProcId = ProcId::from_raw([0x6D; tairix_abi::PROC_ID_LEN]);

/// The process a modelled bar slot stands for, apart from every window owner
/// these tests mint, so a slot never groups a window it was not given.
pub(crate) fn slot_owner(index: u8) -> ProcId {
    let mut raw = [0xA5; tairix_abi::PROC_ID_LEN];
    raw[0] = index;
    ProcId::from_raw(raw)
}

/// A distinct attested process per `index`, for tests that need more of them
/// than a single byte spells.
fn window_owner_wide(index: usize) -> ProcId {
    let mut raw = [0u8; tairix_abi::PROC_ID_LEN];
    raw[..core::mem::size_of::<u64>()].copy_from_slice(&(index as u64 + 1).to_le_bytes());
    ProcId::from_raw(raw)
}

/// An icon-bar declaration offering *Quit*, answering a click as given.
pub(crate) fn app_bar(click: AppBarClick) -> AppBar {
    let mut menu = AppMenu::EMPTY;
    menu.push(AppMenuRow::Item(AppMenuItem::new(
        AppMenuItemId::new(1).expect("non-zero"),
        AppMenuLabel::new("Quit").expect("short"),
        AppMenuSymbol::Quit,
    )))
    .expect("fits");
    AppBar {
        event_endpoint: 4,
        click,
        menu,
        revision: 0,
    }
}

/// Run `resolve` over a real artwork cache and a resolver that serves
/// nothing, so a slot's icon resolution is exercised without a decode.
fn with_artwork<T>(resolve: impl FnOnce(&mut dyn ArtworkResolver, &mut ArtworkCache) -> T) -> T {
    with_artwork_over(MemoryAssets::default(), resolve)
}

/// The same, reading `assets`, for a test whose subject is a bundle's own
/// declared icon rather than the resolution around it.
fn with_artwork_over<T>(
    assets: MemoryAssets,
    resolve: impl FnOnce(&mut dyn ArtworkResolver, &mut ArtworkCache) -> T,
) -> T {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut reader = ArtworkFileReader(assets);
    let mut rasteriser = TaggedRasteriser::new();
    let mut inline = InlineArtwork::new(&mut reader, &mut rasteriser);
    resolve(&mut inline, &mut cache)
}

/// A deferring [`ArtworkResolver`] over a shared [`ArtworkDesk`], as the serve
/// loop's own resolver is: it answers only what the desk has already been
/// delivered, records everything else, and keys a listed bundle by what its
/// desk last read it from.
struct Deferring(Rc<RefCell<ArtworkDesk>>);

impl ArtworkResolver for Deferring {
    fn resolve(&mut self, key: &tairix_icon::ArtworkKey, side: u32) -> Resolved {
        self.0.borrow_mut().collect(key, side).0
    }

    fn prefetch(&mut self, key: &tairix_icon::ArtworkKey, side: u32) {
        self.0.borrow_mut().want(key, side);
    }

    fn bundle_version(
        &mut self,
        dir: &str,
        listed: tairix_abi::fs::DocumentStamp,
        side: u32,
    ) -> tairix_icon::BundleVersion {
        self.0.borrow_mut().version_of(dir, listed, side)
    }
}

/// The key the desks under test index their listed bundles under.
pub(crate) const DESK_KEYS: tairix_hash::BuildSipHash13 =
    tairix_hash::BuildSipHash13::with_seed(tairix_hash::HashSeed::from_words(7, 7));

/// Install a deferring desk as `shell`'s artwork resolver, so a paint records
/// every decode it asks for and the test decides which of them land.
pub(crate) fn deferred_artwork(shell: &mut DesktopShell) -> Rc<RefCell<ArtworkDesk>> {
    let desk = Rc::new(RefCell::new(ArtworkDesk::new(DESK_KEYS)));
    shell.set_artwork_resolver(alloc::boxed::Box::new(Deferring(Rc::clone(&desk))));
    desk
}

/// Answer every decode `desk` was asked for that `wanted` admits, each as
/// refused, and hand back the batch that landed.
pub(crate) fn land(desk: &RefCell<ArtworkDesk>, wanted: impl Fn(&ArtworkJob) -> bool) -> Landed {
    let mut desk = desk.borrow_mut();
    while let Some(job) = desk.next_job() {
        if wanted(&job) {
            let _ = desk.deliver(&job, None);
        }
    }
    desk.take_landed()
}

/// Counts the asks for a listed bundle's version that reach the resolver the
/// shell was given.
struct CountingVersions(Rc<core::cell::Cell<usize>>);

impl ArtworkResolver for CountingVersions {
    fn resolve(&mut self, _key: &ArtworkKey, _side: u32) -> Resolved {
        Resolved::Pending
    }

    fn bundle_version(
        &mut self,
        _dir: &str,
        listed: tairix_abi::fs::DocumentStamp,
        _side: u32,
    ) -> tairix_icon::BundleVersion {
        self.0.set(self.0.get() + 1);
        tairix_icon::BundleVersion::Listed(listed)
    }
}

/// A turn of the serve loop asks each listed bundle's version once however
/// many tiles draw it, taking the readers' lock once, and the next turn asks
/// again.
#[test]
fn a_turn_asks_each_bundles_version_once_however_many_tiles_draw_it() {
    let asked = Rc::new(core::cell::Cell::new(0));
    let mut shell = shell();
    shell.set_artwork_resolver(alloc::boxed::Box::new(CountingVersions(Rc::clone(&asked))));
    let listed = tairix_abi::fs::DocumentStamp {
        size: 1,
        modified: tairix_abi::time::Time64::UNIX_EPOCH,
        id: tairix_abi::FileId {
            volume: [1; 16],
            node: 7,
        },
        content_gen: 1,
    };
    let one = "/Users/ann/Desktop/One.app";
    let request = tairix_icon::IconRequest::listed_bundle(IconKind::AppBundle, one, listed);
    let draw = |shell: &mut DesktopShell| {
        let (cache, resolver) = shell.artwork_parts();
        let mut source = IconArtworkSource::new(cache, resolver);
        let _ = tairix_icon::IconArtwork::artwork(&mut source, request, 48);
    };
    shell.begin_artwork_turn();
    for _ in 0..3 {
        draw(&mut shell);
    }
    assert_eq!(asked.get(), 1, "a turn asked once per tile");
    shell.begin_artwork_turn();
    draw(&mut shell);
    assert_eq!(asked.get(), 2, "a new turn did not ask again");
}

/// No window at all, for a strip of declarations alone.
const NO_WINDOWS: [(SlotKey, TaskId); 0] = [];

/// The processes the strip holds, in display order.
fn owners(service: &mut AppBarService, windows: &[(ProcId, TaskId)]) -> Vec<ProcId> {
    service
        .strip(windows, |_| None, &BundleIndex::new())
        .into_iter()
        .map(|group| group.owner)
        .collect()
}

/// A shell for `config`, with both rasterised-asset caches built through
/// the shipping desktop policy at normal pressure.
pub(crate) fn shell_for(config: TaskbarConfig) -> DesktopShell {
    shell_audited(config, &TEST_SINK)
}

/// [`shell_for`], recording its security decisions on `audit`.
pub(crate) fn shell_audited(
    config: TaskbarConfig,
    audit: &'static (dyn Sink + Sync),
) -> DesktopShell {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    DesktopShell::new(
        config,
        TEST_SEAT,
        (TEST_FRAME_BYTES, 0),
        &NORMAL_PRESSURE,
        audit,
    )
}

/// A shell and a compositor for `config`, both governed by `pressure`
/// rather than the shared gauge — what a test that *moves* the band needs,
/// since the shared one must stay at normal for the tests beside it.
pub(crate) fn desktop_over(
    config: TaskbarConfig,
    display: DisplayMode,
    pressure: &'static ReportedPressure,
) -> (DesktopShell, Compositor) {
    let shell = DesktopShell::new(
        config,
        TEST_SEAT,
        (TEST_FRAME_BYTES, 0),
        pressure,
        &TEST_SINK,
    );
    let compositor = Compositor::new(
        display,
        shell.session().active_theme().clone(),
        chrome_cache(TEST_SEAT, TEST_FRAME_BYTES, pressure, &TEST_SINK),
        frost_cache(
            TEST_SEAT,
            TEST_FRAME_BYTES,
            TEST_MEMORY,
            pressure,
            &TEST_SINK,
        ),
        pressure,
    )
    .expect("the compositor allocates");
    (shell, compositor)
}

/// The desktop's caches, built exactly as the session composes them: its own
/// artwork, the taskbar's icon glyphs, the window manager's cursors, the
/// decorated windows' furniture, and the frosted windows' backdrops. All five
/// live in the session process, so all five are its rows to report.
fn desktop_caches() -> Vec<Option<CacheLedger>> {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    vec![
        artwork_cache(
            "session.desktop-artwork",
            TEST_SEAT,
            (TEST_FRAME_BYTES, 0),
            &NORMAL_PRESSURE,
            &TEST_SINK,
        )
        .ledger(),
        test_icon_cache().ledger(),
        cursor_cache(TEST_SEAT, TEST_FRAME_BYTES, &NORMAL_PRESSURE, &TEST_SINK).ledger(),
        test_chrome_cache().ledger(),
        test_frost_cache().ledger(),
    ]
}

#[test]
fn every_desktop_cache_reports_under_a_renderable_label() {
    // The session hands these ledgers to the system's cache monitor, which
    // renders each label verbatim as its own row. A label the wire record
    // refuses would cost the desktop a row rather than show a broken one, so
    // every name is checked where the session composes it.
    for ledger in desktop_caches() {
        let ledger = ledger.expect("a desktop cache is a classified reclaim cache");
        let record = ledger.to_record().expect("the label fits the wire record");
        assert!(record.label().len() <= CACHE_LABEL_MAX);
        assert!(record
            .label()
            .bytes()
            .all(|byte| (0x20..0x7f).contains(&byte)));
    }
}

#[test]
fn the_desktop_caches_report_under_distinct_labels() {
    // The reporter is keyed by label so a rebuilt cache replaces its own row
    // instead of double-counting. Two of the desktop's caches sharing a name
    // would silently collapse into one row, hiding whichever registered
    // first.
    let mut labels: Vec<String> = desktop_caches()
        .into_iter()
        .map(|ledger| {
            String::from(
                ledger
                    .expect("a desktop cache is a classified reclaim cache")
                    .to_record()
                    .expect("the label fits the wire record")
                    .label(),
            )
        })
        .collect();
    let composed = labels.len();
    labels.sort();
    labels.dedup();
    assert_eq!(labels.len(), composed);
}

#[test]
fn loads_icon_assets_and_falls_back_per_kind() {
    let mut reader = MemoryAssets::default()
        .with("/System/Graphics/Icons/network.svg", VALID_SVG)
        .with("/System/Graphics/Icons/volume.svg", VALID_SVG);
    let icons = load_icon_set(&mut reader, &mut NoFonts);

    assert!(icons.is_loaded(IconKind::Network));
    assert!(icons.is_loaded(IconKind::Volume));
    // The kinds whose assets were absent keep their built-in glyph.
    assert!(!icons.is_loaded(IconKind::Battery));
    assert!(!icons.is_loaded(IconKind::Bell));
    assert!(!icons.is_loaded(IconKind::Generic));
}

#[test]
fn empty_icon_source_is_the_builtin_set() {
    let icons = load_icon_set(&mut MemoryAssets::default(), &mut NoFonts);
    assert_eq!(icons, IconSet::builtin());
}

#[test]
fn malformed_icon_asset_falls_back_to_builtin() {
    let mut reader = MemoryAssets::default().with("/System/Graphics/Icons/bell.svg", MALFORMED_SVG);
    let icons = load_icon_set(&mut reader, &mut NoFonts);
    assert!(!icons.is_loaded(IconKind::Bell));
}

/// A cursor set the store might carry.
fn test_set() -> CursorSetId {
    CursorSetId::new("High Visibility").expect("a legal set name")
}

/// The test set as `reader` holds it.
fn cursors_from(reader: &mut MemoryAssets) -> CursorTheme {
    load_cursor_theme(reader, test_set(), &CursorSet::canonical(), &mut NoFonts)
}

#[test]
fn a_cursor_sets_assets_load_and_a_kind_without_one_falls_back() {
    let mut reader = MemoryAssets::default().with(
        "/System/Graphics/Cursors/High Visibility/cursor.arrow.svg",
        VALID_SVG,
    );
    let cursors = cursors_from(&mut reader);

    let builtin = CursorTheme::builtin();
    // The arrow asset loaded, so its cursor differs from the built-in arrow.
    assert_ne!(
        cursors.cursor(CursorKind::Arrow),
        builtin.cursor(CursorKind::Arrow)
    );
    // Every other kind had no asset, so it kept the built-in cursor.
    for kind in [
        CursorKind::Text,
        CursorKind::Pointer,
        CursorKind::Move,
        CursorKind::Busy,
    ] {
        assert_eq!(cursors.cursor(kind), builtin.cursor(kind), "{kind:?}");
    }
}

#[test]
fn empty_cursor_source_is_the_builtin_set() {
    let cursors = cursors_from(&mut MemoryAssets::default());

    let builtin = CursorTheme::builtin();
    for kind in [
        CursorKind::Arrow,
        CursorKind::Text,
        CursorKind::Pointer,
        CursorKind::Move,
        CursorKind::Busy,
    ] {
        assert_eq!(cursors.cursor(kind), builtin.cursor(kind), "{kind:?}");
    }
}

#[test]
fn malformed_cursor_asset_falls_back_to_builtin() {
    let mut reader = MemoryAssets::default().with(
        "/System/Graphics/Cursors/High Visibility/cursor.arrow.svg",
        MALFORMED_SVG,
    );
    let cursors = cursors_from(&mut reader);
    assert_eq!(
        cursors.cursor(CursorKind::Arrow),
        CursorTheme::builtin().cursor(CursorKind::Arrow)
    );
}

fn session() -> DesktopSession {
    DesktopSession::new(TaskbarConfig::bottom_bar(1920, 1080))
}

// ---- fixtures --------------------------------------------------------

/// A validated catalog entry for `/System/Applications/<stem>.app`.
fn entry(stem: &str, name: &str, category: LibraryCategory) -> LibraryEntry {
    LibraryEntry::new(
        EntryId::new(&alloc::format!("os.tairix.{stem}")).expect("id"),
        DisplayName::new(name).expect("name"),
        BundlePath::new(&alloc::format!("/System/Applications/{stem}.app")).expect("bundle"),
        category,
        None,
    )
}

/// A catalog declaring one entry per `(stem, name, category)` triple.
fn catalog(entries: &[(&str, &str, LibraryCategory)]) -> Catalog {
    let mut catalog = Catalog::new();
    for &(stem, name, category) in entries {
        catalog.insert(entry(stem, name, category)).expect("fits");
    }
    catalog
}

/// The standard fixture: two Office entries and one Games entry, so the
/// popup shows two folders (taxonomy order: Office before Games) and the
/// Office names sort as Calc before Write.
fn office_and_games() -> Catalog {
    catalog(&[
        ("write", "Write", LibraryCategory::Office),
        ("calc", "Calc", LibraryCategory::Office),
        ("chess", "Chess", LibraryCategory::Games),
    ])
}

/// Long past every movement the launcher makes after the instant the fixtures
/// open and close it at, so a step this late lands it at its end.
const SETTLED_NS: u64 = 10_000_000_000;

/// Toggle the open program-library popup shut with a press on the Library
/// button, through the taskbar's own router. The counterpart of
/// [`open_library`], and asserted the same way.
fn close_library(taskbar: &mut tairix_taskbar::Taskbar) {
    let mut input = tairix_taskbar::TaskbarInput::new();
    let at = centre(taskbar.layout(Scale::ONE).library);
    input.handle(InputEvent::PointerMoved { to: at }, taskbar, Scale::ONE, 0);
    assert_eq!(
        input.handle(
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            },
            taskbar,
            Scale::ONE,
            0,
        ),
        TaskbarResponse::LibraryDismissed
    );
    assert!(!taskbar.library().is_open());
}

/// Open the program-library popup through the taskbar's *own* router, which is
/// the only thing that can open it.
///
/// The tests that use this are about what the presenter draws and what the
/// artwork store resolves, not about which surface the desktop's seat hands a
/// press to. Driving the bar directly is therefore the honest fixture: no
/// window stack, no seat, nothing that could make the setup itself the thing
/// under test. The seat's own routing is exercised by [`Seat`].
fn open_library(taskbar: &mut tairix_taskbar::Taskbar) {
    let mut input = tairix_taskbar::TaskbarInput::new();
    let at = centre(taskbar.layout(Scale::ONE).library);
    input.handle(InputEvent::PointerMoved { to: at }, taskbar, Scale::ONE, 0);
    assert_eq!(
        input.handle(
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            },
            taskbar,
            Scale::ONE,
            0,
        ),
        TaskbarResponse::OpenLibrary
    );
    assert!(taskbar.library().is_open());
}

/// Hand `shell`'s bar the program library `catalog` and show it, as the serve
/// loop does one that has landed.
fn hand_library(shell: &mut DesktopShell, comp: &mut Compositor, catalog: Catalog) {
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(catalog);
    shell.present(comp);
}

/// Open the popup by pressing the Library button on a shell that has
/// presented its bar, asserting it opened.
///
/// The shell routes the press against its own presenter, so this is the bar
/// as the user finds it: on screen, in the window stack, and claiming a press
/// nothing covers.
fn open_library_on(shell: &mut DesktopShell, comp: &mut Compositor) {
    shell.handle(moved(24, 1060), comp, 0);
    assert_eq!(
        shell.handle(PRIMARY_PRESS, comp, 0),
        ShellOutcome::Taskbar(TaskbarResponse::OpenLibrary)
    );
    assert!(shell.session().taskbar().library().is_open());
}

/// A headless 1920×1080 RGBA compositor in the desktop's default theme, as
/// the session builds one.
pub(crate) fn compositor() -> Compositor {
    let mode = DisplayMode {
        width_px: 1920,
        height_px: 1080,
        stride_bytes: 1920 * 4,
        format: DisplayFormat::Rgba8888,
    };
    Compositor::new(
        mode,
        ThemeRegistry::with_builtins().active().clone(),
        test_chrome_cache(),
        test_frost_cache(),
        test_pressure(),
    )
    .expect("the compositor allocates")
}

#[test]
fn present_adds_a_bar_window_placed_and_rounded() {
    let session = session();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );

    let id = presenter.bar_window().expect("the bar was presented");
    assert_eq!(comp.window_count(), 1);
    assert!(presenter.popup_window().is_none(), "the menu is closed");

    let layout = session.taskbar().layout(Scale::ONE);
    let window = comp.window(id).expect("the bar window exists");
    assert_eq!(window.origin(), layout.bar.origin);
    assert_eq!(window.corners(), Corners::painted(layout.corner_radius));
    assert_eq!(window.client_size(), (layout.bar.width, layout.bar.height));
    assert!(
        !window.casts_shadow(),
        "the bar is the desktop's edge, not a surface raised over it"
    );
}

#[test]
fn presenting_twice_reuses_the_bar_window() {
    let session = session();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    let first = presenter.bar_window().expect("first present");
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    let second = presenter.bar_window().expect("second present");

    assert_eq!(first, second, "the same window is reused");
    assert_eq!(comp.window_count(), 1, "no second bar window is created");
}

/// The screen rectangle a presented window occupies, for asserting which
/// surface a repaint actually touched.
fn window_rect(comp: &Compositor, id: WindowId) -> Rect {
    let window = comp.window(id).expect("the window is presented");
    Rect::new(
        window.origin().x,
        window.origin().y,
        window.client_size().0,
        window.client_size().1,
    )
}

#[test]
fn presenting_an_empty_latch_repaints_nothing() {
    let session = session();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    comp.composite();
    assert!(!comp.has_damage(), "the first paint has been drained");

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::NONE,
        &mut NoArtwork,
    );

    assert!(
        !comp.has_damage(),
        "a pointer that changed nothing must not dirty a pixel"
    );
}

#[test]
fn presenting_one_latched_surface_leaves_the_others_alone() {
    let mut session = session();
    session
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    let mut comp = compositor();
    open_library(session.taskbar_mut());

    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    comp.composite();
    let popup = presenter.popup_window().expect("the popup is presented");
    let popup_rect = window_rect(&comp, popup);

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::LIBRARY,
        &mut NoArtwork,
    );

    assert_eq!(
        comp.composite().bounds(),
        popup_rect,
        "only the popup was repainted; the bar keeps its pixels"
    );
}

#[test]
fn an_account_owing_one_control_repaints_it_in_place_and_marks_nothing_wider() {
    let session = session();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    comp.composite();
    let bar = presenter.bar_window().expect("the bar is presented");
    let bar_rect = window_rect(&comp, bar);

    // What a hover over the Library button owes: that button's rectangle, in
    // the bar surface's own pixels.
    let button = session.taskbar().layout(comp.scale()).library;
    let mut owed = Repaint::clean();
    owed.add(tairix_wm::Rect::new(
        button.left() - bar_rect.left(),
        button.top() - bar_rect.top(),
        button.width,
        button.height,
    ));
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint {
            bar: owed,
            ..TaskbarRepaint::NONE
        },
        &mut NoArtwork,
    );

    assert_eq!(
        presenter.bar_window(),
        Some(bar),
        "the bar's pixels were updated in place, not replaced"
    );
    assert_eq!(
        comp.composite().bounds(),
        button,
        "the named button is the whole of what the frame recomposes"
    );
    assert!(
        button.width * button.height * 8 < bar_rect.width * bar_rect.height,
        "and that is a small fraction of the bar it sits on"
    );
}

/// A pointer sweeping the length of the icon bar repaints the controls it
/// crosses and never the strip they sit on.
///
/// The host-side twin of the A.4 hover vertical, and the deterministic one:
/// the samples are injected singly and every bound is over counted pixels, so
/// the reading is the same on any machine under any load, where the guest's own
/// bracket also carries the slot presses around it and whatever the desktop's
/// services answer meanwhile.
#[test]
fn sweeping_the_bar_repaints_the_controls_crossed_and_never_the_strip() {
    const MOVES: i32 = 32;

    let mut shell = shell();
    let mut comp = compositor();
    shell.session_mut().taskbar_mut().set_apps(
        alloc::vec![tairix_taskbar::AppSlot::new(
            slot_owner(0),
            "Files",
            IconKind::AppBundle
        )],
        Scale::ONE,
    );
    shell.present(&mut comp);
    comp.composite();

    // The bar's own centre line, launcher to account capsule: one pass
    // between them crosses every control the bar draws.
    let layout = shell.session().taskbar().layout(comp.scale());
    let start = centre(layout.library);
    let end = centre(layout.switchboard);
    let bar_px = u64::from(layout.bar.width) * u64::from(layout.bar.height);

    let mut frames = 0u64;
    let mut damaged = 0u64;
    for step in 0..=MOVES {
        let x = start.x + (end.x - start.x) * step / MOVES;
        shell.handle(moved(x, start.y), &mut comp, 0);
        if comp.composite().is_empty() {
            continue;
        }
        frames += 1;
        let frame = comp.frame_stats().damaged_px;
        damaged += frame;
        assert!(
            frame < bar_px,
            "sample {step} recomposed {frame} px, a whole bar being {bar_px}"
        );
    }

    assert!(
        frames > 0,
        "the sweep composed nothing, so it measured nothing"
    );
    let mean = damaged / frames;
    assert!(
        mean <= bar_px / 8,
        "the sweep averaged {mean} px per frame against a bar of {bar_px}"
    );
}

/// One launch through the launcher under reduced motion — open it, turn to a
/// program's folder, open the program — costs the launcher's footprint to
/// open and again to close, and less than one panel for the page and the
/// pointer's marks between: the fixed work the A.4 hover vertical carries,
/// with every event composed on its own, the most any host can split it into.
/// While it is open, handing it again what it already shows composes nothing.
#[test]
fn a_launch_through_the_launcher_costs_its_footprint_twice_and_one_page() {
    let mut shell = shell();
    let mut comp = compositor();
    hand_library(&mut shell, &mut comp, office_and_games());
    shell
        .session_mut()
        .set_accessibility(tairix_theme::Accessibility {
            contrast: tairix_theme::Contrast::Normal,
            density: tairix_theme::Density::Normal,
            motion: tairix_theme::Motion::Reduced,
        });
    shell.sync_theme(&mut comp);
    shell.present(&mut comp);
    comp.composite();
    let taskbar = shell.session().taskbar();
    let route = taskbar
        .library_route_to(&EntryId::new("os.tairix.chess").expect("id"), Scale::ONE)
        .expect("chess is on its folder's first screen");
    let button = centre(taskbar.layout(Scale::ONE).library);
    let area = |rect: Rect| u64::from(rect.width) * u64::from(rect.height);
    let cost = |event: InputEvent, shell: &mut DesktopShell, comp: &mut Compositor| {
        shell.handle(event, comp, 0);
        let drew = comp.composite().bounds();
        (comp.frame_stats().damaged_px, drew)
    };

    cost(moved(button.x, button.y), &mut shell, &mut comp);
    let (opened, footprint) = cost(PRIMARY_PRESS, &mut shell, &mut comp);
    let panel = shell.session().taskbar().library_layout(Scale::ONE).panel;
    assert_eq!(
        footprint.intersection(&panel),
        panel,
        "opening drew the panel"
    );
    assert!(opened <= area(footprint));

    let taskbar = shell.session_mut().taskbar_mut();
    taskbar.set_library_catalog(office_and_games());
    taskbar.set_library_facts(alloc::collections::BTreeMap::new());
    shell.set_library_running(&mut comp, alloc::collections::BTreeSet::new());
    shell.present(&mut comp);
    assert!(
        comp.composite().is_empty(),
        "handing the launcher what it already shows composes nothing"
    );

    let (folder, picture) = (centre(route.folder), centre(route.picture));
    let between: u64 = [
        PRIMARY_RELEASE,
        moved(folder.x, folder.y),
        PRIMARY_PRESS,
        PRIMARY_RELEASE,
        moved(picture.x, picture.y),
        PRIMARY_PRESS,
    ]
    .into_iter()
    .map(|event| cost(event, &mut shell, &mut comp).0)
    .sum();
    assert!(
        between < area(panel),
        "the page and the pointer's marks repaint less than one panel: {between}"
    );
    let outcome = shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    assert_eq!(
        outcome,
        ShellOutcome::Taskbar(TaskbarResponse::LibraryLaunch {
            entry: EntryId::new("os.tairix.chess").expect("id")
        })
    );
    comp.composite();
    let closed = comp.frame_stats().damaged_px;
    assert!(
        closed <= area(footprint),
        "closing costs the footprint: {closed}"
    );
}

#[test]
fn a_present_the_heap_refuses_keeps_what_the_surface_still_owes() {
    let mut session = session();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    comp.composite();
    let bar = presenter.bar_window().expect("the bar is presented");

    // An output no buffer can cover: the bar's pixels are refused, so the
    // window on screen keeps the ones it has.
    session
        .taskbar_mut()
        .set_config(TaskbarConfig::bottom_bar(u32::MAX, 1080));
    let owed = session.taskbar_mut().take_repaint();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        owed,
        &mut NoArtwork,
    );
    assert_eq!(
        presenter.bar_window(),
        Some(bar),
        "a refusal leaves what is on screen alone"
    );
    comp.composite();

    // Back to an output that fits, latching nothing new: the presenter still
    // owes the bar, so it is drawn rather than left stale for ever.
    session
        .taskbar_mut()
        .set_config(TaskbarConfig::bottom_bar(1920, 1080));
    let _ = session.taskbar_mut().take_repaint();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::NONE,
        &mut NoArtwork,
    );
    assert!(
        comp.has_damage(),
        "the surface the heap refused was still owed, and was drawn"
    );
}

#[test]
fn a_surface_with_no_window_is_presented_however_empty_the_latch() {
    let session = session();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::NONE,
        &mut NoArtwork,
    );

    assert!(
        presenter.bar_window().is_some(),
        "the first paint cannot wait for a latch that only reports changes"
    );
}

#[test]
fn the_presenter_owns_only_the_surfaces_it_placed() {
    // What the input router asks of whatever the compositor finds on top: a
    // window that is not one of these is something drawn *over* the bar, and
    // the press there is its own.
    let mut session = session();
    let mut comp = compositor();
    open_library(session.taskbar_mut());
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();
    let intruder = opaque_window(&mut comp, Point::new(0, 0), 40, 40);

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );

    let bar = presenter.bar_window().expect("the bar is presented");
    let popup = presenter
        .popup_window()
        .expect("the open popup is presented");
    assert!(presenter.owns_window(bar));
    assert!(presenter.owns_window(popup));
    assert!(
        !presenter.owns_window(intruder),
        "a window the presenter never placed is not the bar's"
    );
}

#[test]
fn a_density_change_repaints_every_surface() {
    let session = session();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    comp.composite();
    let bar = presenter.bar_window().expect("the bar is presented");
    let before = window_rect(&comp, bar);

    assert!(comp.set_scale(Scale::from_percent(200).expect("a valid density")));
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::NONE,
        &mut NoArtwork,
    );

    let after = window_rect(&comp, bar);
    assert_ne!(
        before, after,
        "the bar re-laid at the new density, though the taskbar model never changed"
    );
}

#[test]
fn opening_the_popup_presents_a_popup_window() {
    let mut session = session();
    session
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    let mut comp = compositor();
    open_library(session.taskbar_mut());

    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );

    let popup = presenter.popup_window().expect("the popup was presented");
    assert_eq!(comp.window_count(), 2, "bar and popup are both present");

    let layout = session.taskbar().library_layout(Scale::ONE);
    let (rise, strength) = session.taskbar().library().placement();
    assert!(rise > 0, "it opens a little below its place");
    let window = comp.window(popup).expect("the popup window exists");
    assert_eq!(window.origin(), layout.placed_at(rise));
    assert_eq!(window.opacity(), strength);
    assert_eq!(window.corners(), Corners::painted(layout.corner_radius));
    assert!(window.casts_shadow(), "the popup floats over the desktop");

    // Each frame of the rise moves the window it painted once.
    assert!(session
        .taskbar_mut()
        .advance_library(SETTLED_NS, Scale::ONE));
    let owed = session.taskbar_mut().take_repaint();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        owed,
        &mut NoArtwork,
    );
    assert_eq!(presenter.popup_window(), Some(popup), "the same window");
    let window = comp.window(popup).expect("the popup window exists");
    assert_eq!(window.origin(), layout.panel.origin, "risen into place");
    assert_eq!(window.opacity(), u8::MAX);
}

/// The step that ends the rise owes no pixel, and the present after it still
/// lands the window at rest: placement follows the motion, not the repaint.
#[test]
fn the_frame_that_ends_the_rise_lands_the_window_owing_nothing() {
    let mut session = session();
    session
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    let mut comp = compositor();
    open_library(session.taskbar_mut());
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    let popup = presenter.popup_window().expect("the popup was presented");
    assert!(session.taskbar().library().placement().0 > 0, "rising");

    assert!(session
        .taskbar_mut()
        .advance_library(SETTLED_NS, Scale::ONE));
    let _ = session.taskbar_mut().take_repaint();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::NONE,
        &mut NoArtwork,
    );
    let layout = session.taskbar().library_layout(Scale::ONE);
    let window = comp.window(popup).expect("the popup window exists");
    assert_eq!(window.origin(), layout.panel.origin, "risen into place");
    assert_eq!(window.opacity(), u8::MAX);
}

/// The window a launch opens takes the screen from the launcher still leaving
/// it: the frame that first carries the window carries no launcher.
#[test]
fn a_window_opening_ends_the_launchers_departure_in_the_same_frame() {
    let mut shell = shell();
    let mut comp = compositor();
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    open_library_on(&mut shell, &mut comp);
    let popup = shell
        .presenter()
        .popup_window()
        .expect("the launcher is presented");
    shell.handle(moved(24, 1060), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert!(shell.session().taskbar().library().is_departing());
    assert!(comp.window(popup).is_some(), "it is still leaving");

    let surface =
        Surface::filled(200, 100, Color::rgb(0x20, 0x20, 0x24).premultiply()).expect("surface");
    let window = shell
        .open_window(&mut comp, Point::new(300, 300), surface, "Write")
        .expect("the window opens");
    assert!(!shell.session().taskbar().library().is_departing());
    assert_eq!(shell.presenter().popup_window(), None);
    assert!(
        comp.window(popup).is_none(),
        "gone in the frame that shows the window"
    );
    assert!(comp.window(window).is_some());
}

/// The same for an application's window, which a launch opens: its first
/// present maps it, and the frame that does carries no launcher.
#[test]
fn a_served_windows_first_frame_ends_the_launchers_departure() {
    let mut shell = shell();
    let mut comp = compositor();
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    open_library_on(&mut shell, &mut comp);
    let popup = shell
        .presenter()
        .popup_window()
        .expect("the launcher is presented");
    shell.handle(moved(24, 1060), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert!(shell.session().taskbar().library().is_departing());
    let window = shell
        .open_unpresented_window(&mut comp, Point::new(300, 300), (200, 100), "Write")
        .expect("the window opens");
    assert!(
        shell.session().taskbar().library().is_departing(),
        "a window not yet on screen takes nothing from it"
    );
    assert!(shell.map_window(&mut comp, window));
    assert!(!shell.session().taskbar().library().is_departing());
    assert!(
        comp.window(popup).is_none(),
        "gone in the frame that shows it"
    );
}

#[test]
fn closing_the_popup_removes_the_popup_window() {
    let mut session = session();
    session
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    let mut comp = compositor();
    open_library(session.taskbar_mut());

    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    let popup = presenter.popup_window().expect("the popup is open");

    // The Library button toggles the popup it opened shut, through the bar's
    // own router — the same one that opened it.
    close_library(session.taskbar_mut());
    assert!(!session.taskbar().library().is_open());

    // The window sinks away with the pixels it had, and the pointer passes
    // through it to whatever lies beneath.
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    assert_eq!(presenter.popup_window(), Some(popup), "still leaving");
    assert_eq!(
        comp.window(popup).map(Window::pointer_catch),
        Some(PointerCatch::None)
    );

    assert!(session
        .taskbar_mut()
        .advance_library(SETTLED_NS, Scale::ONE));
    let owed = session.taskbar_mut().take_repaint();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        owed,
        &mut NoArtwork,
    );

    assert!(
        presenter.popup_window().is_none(),
        "the popup was dismissed"
    );
    assert!(comp.window(popup).is_none(), "its window was removed");
    assert_eq!(comp.window_count(), 1, "only the bar remains");
    assert!(presenter.bar_window().is_some(), "the bar stays presented");
}

#[test]
fn teardown_removes_every_window() {
    let mut session = session();
    let mut comp = compositor();
    session
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    open_library(session.taskbar_mut());

    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    assert_eq!(comp.window_count(), 2);

    presenter.teardown(&mut comp);
    assert_eq!(comp.window_count(), 0);
    assert!(presenter.bar_window().is_none());
    assert!(presenter.popup_window().is_none());
}

#[test]
fn present_recreates_the_bar_when_its_window_was_removed() {
    let session = session();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    let first = presenter.bar_window().expect("first present");

    assert!(comp.remove(first), "an embedder removed the bar window");
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );

    let second = presenter.bar_window().expect("the bar was re-created");
    assert_ne!(first, second, "a fresh window id is minted");
    assert!(comp.window(second).is_some());
    assert_eq!(comp.window_count(), 1);
}

/// The bar is presented as the stadium its layout describes, and a theme
/// switch that re-lays it keeps it one: the radius follows the bar's own
/// thickness, so it is the same window, re-cut, rather than a new one.
#[test]
fn the_presented_bar_is_shaped_to_its_stadium() {
    let mut session = session();
    session
        .register_theme(custom_dark(ThemeId(100), 20))
        .unwrap();
    let mut comp = compositor();
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();

    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    let id = presenter.bar_window().expect("the bar was presented");
    let bar = session.taskbar().layout(Scale::ONE).bar;
    assert_eq!(
        comp.window(id).expect("the bar window").corners(),
        Corners::painted(bar.height / 2),
        "each end of the presented bar is a semicircle"
    );

    session.set_theme(ThemeId(100)).unwrap();
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );

    let widened = session.taskbar().layout(Scale::ONE).bar;
    assert_ne!(
        widened.width, bar.width,
        "the switched margin re-laid the bar"
    );
    assert_eq!(
        comp.window(id).expect("the same bar window").corners(),
        Corners::painted(widened.height / 2),
        "and the re-laid bar is still a stadium across its thickness"
    );
    assert_eq!(comp.window_count(), 1);
}

/// A custom theme cloned from a built-in but with a distinctive taskbar
/// margin, so a test can *observe* that a theme switch reached the taskbar.
fn custom_dark(id: ThemeId, taskbar_margin: u32) -> Theme {
    let base = Theme::dark();
    Theme::new(
        id,
        "Custom Dark",
        Appearance::Dark,
        *base.palette(),
        Metrics {
            taskbar_margin,
            ..*base.metrics()
        },
        *base.fonts(),
        base.cursors().clone(),
        base.motion(),
        base.density(),
        base.contrast(),
    )
}

#[test]
fn new_starts_light_with_an_empty_library() {
    let session = session();
    assert_eq!(session.active_theme().id(), ThemeId::LIGHT);
    assert!(session.taskbar().library().catalog().is_empty());
    assert!(!session.taskbar().library().is_open());
}

#[test]
fn switching_theme_re_themes_the_taskbar() {
    let mut session = session();
    session
        .register_theme(custom_dark(ThemeId(100), 99))
        .expect("a fresh id registers");

    session
        .set_theme(ThemeId(100))
        .expect("the id is registered");
    assert_eq!(session.active_theme().id(), ThemeId(100));
    assert_eq!(
        session.taskbar().layout(Scale::ONE).bar.left(),
        99,
        "set_theme relays the new metrics to the taskbar"
    );

    session.set_theme(ThemeId::LIGHT).expect("light theme");
    assert_eq!(session.active_theme().id(), ThemeId::LIGHT);
    assert_eq!(
        u32::try_from(session.taskbar().layout(Scale::ONE).bar.left()).expect("on screen"),
        Theme::light().metrics().taskbar_margin,
        "switching theme relays the light metrics to the taskbar"
    );
}

#[test]
fn set_theme_fails_closed_on_unknown_id() {
    let mut session = session();
    let before = session.taskbar().theme().id();

    let unknown = ThemeId(424_242);
    assert_eq!(
        session.set_theme(unknown),
        Err(ThemeError::UnknownTheme(unknown))
    );
    assert_eq!(session.active_theme().id(), ThemeId::LIGHT);
    assert_eq!(
        session.taskbar().theme().id(),
        before,
        "a refused switch leaves the taskbar untouched"
    );
}

#[test]
fn register_theme_rejects_a_duplicate_id() {
    let mut session = session();
    assert_eq!(
        session.register_theme(custom_dark(ThemeId::DARK, 20)),
        Err(ThemeError::DuplicateId(ThemeId::DARK))
    );
}

/// A filled opaque test window the input router can hit-test against.
pub(crate) fn opaque_window(
    comp: &mut Compositor,
    origin: Point,
    width: u32,
    height: u32,
) -> WindowId {
    let surface =
        Surface::filled(width, height, Color::rgb(0, 120, 255).premultiply()).expect("surface");
    comp.add_window(origin, surface)
}

/// The desktop's seat over a **presented** bar.
///
/// The seat resolves every pointer event against the window stack, so a bar
/// that was never presented is not a bar the pointer can rest on — it is
/// nowhere. These tests therefore stand up what the desktop stands up: the
/// session's taskbar model, a compositor, and the presenter that places the
/// bar's windows in it, and they bring the screen back up to date after each
/// event exactly as the shell's own settle does. Nothing here is a stand-in
/// for the production path; it *is* the production path, minus the shell's
/// window bookkeeping.
struct Seat {
    session: DesktopSession,
    comp: Compositor,
    presenter: TaskbarPresenter,
    renderer: TaskbarRenderer,
    router: SessionInputRouter,
}

impl Seat {
    /// A seat with the bar placed and nothing else on screen.
    fn new() -> Self {
        let mut seat = Self {
            session: session(),
            comp: compositor(),
            presenter: TaskbarPresenter::new(),
            renderer: TaskbarRenderer::new(test_icon_cache()),
            router: SessionInputRouter::new(),
        };
        seat.settle();
        seat
    }

    /// Re-resolve the pointer's focus and bring the bar's windows up to date —
    /// the two halves of the shell's own present, in the shell's own order.
    fn settle(&mut self) {
        self.router.refresh_pointer_focus(
            &mut self.comp,
            self.session.taskbar_mut(),
            &self.presenter,
        );
        let parts = self.session.taskbar_mut().take_repaint();
        self.presenter.present(
            &mut self.comp,
            &mut self.renderer,
            self.session.taskbar(),
            parts,
            &mut NoArtwork,
        );
    }

    /// Route one event at the monotonic time `now_ns`, then settle.
    fn at(&mut self, event: InputEvent, now_ns: u64) -> SessionInputResponse {
        let out = self.router.handle(
            event,
            &mut self.comp,
            self.session.taskbar_mut(),
            &self.presenter,
            now_ns,
        );
        self.settle();
        out
    }

    /// Route one event at time zero, then settle.
    fn handle(&mut self, event: InputEvent) -> SessionInputResponse {
        self.at(event, 0)
    }

    /// Move the pointer to `(x, y)`.
    fn moved_to(&mut self, x: i32, y: i32) -> SessionInputResponse {
        self.handle(moved(x, y))
    }

    /// Move the pointer to `(x, y)` and press the primary button there.
    fn press_at(&mut self, x: i32, y: i32) -> SessionInputResponse {
        self.moved_to(x, y);
        self.handle(PRIMARY_PRESS)
    }

    /// The centre of one of the bar's own laid-out regions, so a test aims
    /// where the bar actually draws rather than at a copied coordinate.
    fn centre_of(&self, region: impl Fn(&tairix_taskbar::BarLayout) -> Rect) -> Point {
        centre(region(&self.session.taskbar().layout(Scale::ONE)))
    }

    /// Add an opaque window to the stack, above everything already in it.
    fn window(&mut self, origin: Point, width: u32, height: u32) -> WindowId {
        opaque_window(&mut self.comp, origin, width, height)
    }
}

#[test]
fn primary_press_over_the_bar_routes_to_the_taskbar() {
    let mut seat = Seat::new();
    let library = seat.centre_of(|layout| layout.library);

    assert_eq!(
        seat.press_at(library.x, library.y),
        SessionInputResponse::Taskbar(TaskbarResponse::OpenLibrary)
    );
}

#[test]
fn primary_press_on_the_clock_is_claimed_by_the_bar_and_opens_no_menu() {
    let mut seat = Seat::new();
    // The clock's own layout rectangle, rather than a hand-copied coordinate.
    let clock = seat.centre_of(|layout| layout.clock);

    // The bar claimed it — a press it let through would have reached the
    // desktop behind and reported it — and the clock, being a reading rather
    // than a control, did nothing with it. A menu is what a *secondary* press
    // asks for, so `Ignored` is also the proof that none was asked for: an ask
    // would have arrived here as `TaskbarResponse::OpenMenu`.
    assert_eq!(
        seat.press_at(clock.x, clock.y),
        SessionInputResponse::Ignored,
        "a press on the bar is the bar's, even where it acts on nothing"
    );
}

#[test]
fn the_bar_wins_over_a_window_beneath_it() {
    let mut shell = shell();
    let mut comp = compositor();
    // A window placed under the bottom bar must not steal a press on the bar.
    // It is added before the bar is presented, so the bar is stacked above it
    // — which is what makes the press the bar's, and what a window dragged
    // over the bar afterwards undoes.
    opaque_window(&mut comp, Point::new(0, 1000), 400, 80);
    shell.present(&mut comp);

    shell.handle(moved(24, 1060), &mut comp, 0);

    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Taskbar(TaskbarResponse::OpenLibrary)
    );
}

#[test]
fn primary_press_over_a_window_routes_to_the_window_manager() {
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);

    assert_eq!(
        seat.press_at(250, 250),
        SessionInputResponse::WindowManager(InputResponse::Activated {
            window,
            local: Point::new(50, 50),
        })
    );
    assert_eq!(seat.router.focused(), Some(window));
}

#[test]
fn secondary_press_over_a_window_routes_to_the_window_manager() {
    // A right-click over a window must reach the window manager (which
    // delivers it to the client so it can open its context menu) — the
    // seat must not swallow it, as its catch-all once did.
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);

    seat.moved_to(250, 250);

    assert_eq!(
        seat.handle(SECONDARY_PRESS),
        SessionInputResponse::WindowManager(InputResponse::SecondaryActivated {
            window,
            local: Point::new(50, 50),
        })
    );
    assert_eq!(seat.router.focused(), Some(window));
}

#[test]
fn primary_press_on_the_empty_desktop_routes_to_the_window_manager() {
    let mut seat = Seat::new();

    assert_eq!(
        seat.press_at(900, 500),
        SessionInputResponse::WindowManager(InputResponse::DesktopPressed)
    );
}

#[test]
fn the_open_popup_is_modal_and_a_press_off_it_dismisses_it() {
    let mut seat = Seat::new();
    seat.session
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    // A window beneath the popup's click-away press; it must stay unfocused.
    let _window = seat.window(Point::new(200, 200), 300, 300);
    let library = seat.centre_of(|layout| layout.library);

    assert_eq!(
        seat.press_at(library.x, library.y),
        SessionInputResponse::Taskbar(TaskbarResponse::OpenLibrary)
    );

    // A press over a window beneath is claimed by the modal popup and
    // dismisses it, rather than reaching the window manager. The popup holds
    // an active grab on the pointer, so where the pointer is does not matter.
    assert_eq!(
        seat.press_at(250, 250),
        SessionInputResponse::Taskbar(TaskbarResponse::LibraryDismissed)
    );
    assert!(!seat.session.taskbar().library().is_open());
    assert_eq!(
        seat.router.focused(),
        None,
        "the window beneath was not activated"
    );

    // While open, a KeyPressed routes to the popup.
    assert_eq!(
        seat.press_at(library.x, library.y),
        SessionInputResponse::Taskbar(TaskbarResponse::OpenLibrary)
    );
    assert_eq!(
        seat.handle(InputEvent::KeyPressed {
            key: tairix_wm::Key::Named(tairix_wm::NamedKey::Down),
            modifiers: tairix_wm::Modifiers::default(),
        }),
        SessionInputResponse::Ignored
    );
    assert_eq!(
        seat.session.taskbar().library().selection(),
        Some(ItemAt {
            section: 0,
            item: 0
        })
    );

    // Escape closes the popup.
    assert_eq!(
        seat.handle(InputEvent::KeyPressed {
            key: tairix_wm::Key::Named(tairix_wm::NamedKey::Escape),
            modifiers: tairix_wm::Modifiers::default(),
        }),
        SessionInputResponse::Taskbar(TaskbarResponse::LibraryDismissed)
    );
    assert!(!seat.session.taskbar().library().is_open());

    // A PointerScrolled while open does NOT reach the window manager.
    assert_eq!(
        seat.press_at(library.x, library.y),
        SessionInputResponse::Taskbar(TaskbarResponse::OpenLibrary)
    );
    assert_eq!(
        seat.handle(InputEvent::PointerScrolled { dx: 0, dy: 10 }),
        SessionInputResponse::Ignored
    );
}

#[test]
fn motion_updates_the_pointer_and_reaches_the_desktop_when_it_hits_no_window() {
    let mut seat = Seat::new();

    // Motion that lands on no window is the desktop's: it reaches the
    // session rather than being swallowed, which is what lets an icon being
    // carried follow the pointer.
    assert_eq!(
        seat.moved_to(640, 480),
        SessionInputResponse::WindowManager(InputResponse::DesktopPointerMoved)
    );
    assert_eq!(seat.router.pointer(), Point::new(640, 480));
}

#[test]
fn a_window_drag_continues_while_the_pointer_is_over_the_bar() {
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);

    seat.press_at(250, 250);
    assert!(
        seat.router.begin_move(&seat.comp),
        "a focused window starts a move-grab"
    );

    // Dragging the pointer down over the bar must keep moving the window, not
    // hand the motion to the taskbar: the held button holds the pointer.
    assert_eq!(
        seat.moved_to(250, 1060),
        SessionInputResponse::WindowManager(InputResponse::Moved {
            window,
            origin: Point::new(200, 1010),
        })
    );
    assert!(seat.router.is_moving());
}

#[test]
fn a_primary_release_ends_a_move_grab() {
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);

    seat.press_at(250, 250);
    assert!(seat.router.begin_move(&seat.comp));
    seat.moved_to(280, 270);

    assert_eq!(
        seat.handle(PRIMARY_RELEASE),
        SessionInputResponse::WindowManager(InputResponse::MoveEnded { window })
    );
    assert!(!seat.router.is_moving());
}

#[test]
fn a_secondary_press_on_the_bar_that_offers_no_menu_does_nothing() {
    let mut seat = Seat::new();
    let library = seat.centre_of(|layout| layout.library);

    seat.moved_to(library.x, library.y);

    assert_eq!(seat.handle(SECONDARY_PRESS), SessionInputResponse::Ignored);
    assert!(
        !seat.session.taskbar().library().is_open(),
        "a secondary press did nothing"
    );
}

/// A held button holds the pointer, so a gesture completes where it started
/// even once the pointer has left. A press inside a window's content, dragged
/// onto the bar and released there, is delivered to that window from start to
/// finish: the bar never sees any of it, and the window's own in-content drag
/// completes.
#[test]
fn a_held_button_keeps_the_gesture_where_it_started() {
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);
    let library = seat.centre_of(|layout| layout.library);

    seat.press_at(250, 250);
    // Dragged onto the bar. The window holds the pointer, so the bar is not
    // offered the motion and the window is told the drag continues.
    assert_eq!(
        seat.moved_to(library.x, library.y),
        SessionInputResponse::WindowManager(InputResponse::ClientPointerMoved {
            window,
            local: Point::new(0, 299),
        })
    );
    assert_eq!(
        seat.handle(PRIMARY_RELEASE),
        SessionInputResponse::WindowManager(InputResponse::ClientPointerReleased {
            window,
            local: Point::new(0, 299),
            button: tairix_wm::PointerButton::Primary,
        }),
        "the release was claimed by the bar the pointer had reached"
    );

    // The grab over, the pointer is the bar's — it is what is drawn there — so
    // the next press opens the launcher rather than going back to the window.
    assert_eq!(
        seat.handle(PRIMARY_PRESS),
        SessionInputResponse::Taskbar(TaskbarResponse::OpenLibrary)
    );
}

/// The same, the other way round: a press on the bar keeps the pointer while
/// it slides onto a window, so the window is never told the pointer is in its
/// content and never activates behind the gesture.
#[test]
fn a_press_on_the_bar_keeps_the_pointer_while_it_slides_onto_a_window() {
    let mut seat = Seat::new();
    let _window = seat.window(Point::new(200, 200), 300, 300);
    let capsule = seat.centre_of(|layout| layout.switchboard);

    seat.press_at(capsule.x, capsule.y);
    assert_eq!(
        seat.moved_to(250, 250),
        SessionInputResponse::Ignored,
        "the window was told the pointer had entered its content mid-gesture"
    );
    // The capsule's own rule then applies: a press dragged off it fires
    // nothing at all (fail closed), so the release opens no section.
    assert_eq!(
        seat.at(PRIMARY_RELEASE, QUICK_PRESS_NS),
        SessionInputResponse::Ignored
    );

    // And with the grab over, the pointer is the window's again.
    assert!(matches!(
        seat.handle(PRIMARY_PRESS),
        SessionInputResponse::WindowManager(InputResponse::Activated { .. })
    ));
}

/// The grab ends when the *last* button comes up, not the first. Otherwise a
/// chord — press primary, press secondary, release primary — would hand the
/// rest of the gesture to whatever the pointer had wandered over.
#[test]
fn a_chord_keeps_the_grab_until_the_last_button_is_up() {
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);
    let library = seat.centre_of(|layout| layout.library);

    seat.press_at(250, 250);
    seat.handle(SECONDARY_PRESS);
    seat.moved_to(library.x, library.y);
    // Primary up, secondary still down: the window still owns the pointer.
    assert_eq!(
        seat.handle(PRIMARY_RELEASE),
        SessionInputResponse::WindowManager(InputResponse::ClientPointerReleased {
            window,
            local: Point::new(0, 299),
            button: tairix_wm::PointerButton::Primary,
        })
    );
    // The last button is still down, so the pointer is still the window's: the
    // bar does not take a hover while another surface holds it.
    seat.moved_to(library.x, library.y + 1);
    assert_eq!(
        seat.session.taskbar().library_button().state().pointer,
        PointerState::None,
        "the bar lit up while another surface held the pointer"
    );

    // The last button up releases it, and the pointer goes to the bar it is
    // actually over.
    seat.handle(InputEvent::PointerReleased {
        button: PointerButton::Secondary,
    });
    assert_eq!(
        seat.handle(PRIMARY_PRESS),
        SessionInputResponse::Taskbar(TaskbarResponse::OpenLibrary)
    );
}

/// The seat's implicit grab is a function of the presses and releases it
/// *sees*, and an embedder-owned modal surface — the screen lock, the
/// pinboard's backdrop menu — takes the stream away mid-gesture: the release
/// that would end the grab is drained straight into that surface and never
/// reaches the seat.
///
/// `yield_pointer` is how the embedder says so. Without it the seat would hold
/// a grab for a button that can never come up, and the pointer could never be
/// resolved against the stack again — the bar would be unreachable for the rest
/// of the session.
#[test]
fn yielding_the_pointer_ends_a_gesture_whose_release_the_seat_will_never_see() {
    let mut seat = Seat::new();
    let _window = seat.window(Point::new(200, 200), 300, 300);
    let library = seat.centre_of(|layout| layout.library);

    // A press on the window takes the grab, and its release is then taken away
    // from the seat by a modal surface it does not route.
    seat.press_at(250, 250);
    seat.router
        .yield_pointer(&mut seat.comp, seat.session.taskbar_mut());

    // The pointer resolves against the stack again, so the bar can be reached.
    assert_eq!(
        seat.press_at(library.x, library.y),
        SessionInputResponse::Taskbar(TaskbarResponse::OpenLibrary)
    );
}

/// The client whose press the yield took is owed word that it is over, with
/// where in its client the pointer was; asked again, nothing more is owed.
#[test]
fn yielding_the_pointer_answers_the_client_whose_press_it_took() {
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);
    seat.press_at(250, 260);

    let abandoned = seat
        .router
        .yield_pointer(&mut seat.comp, seat.session.taskbar_mut());
    assert_eq!(abandoned.client, Some((window, Point::new(50, 60))));
    assert_eq!(
        seat.router
            .yield_pointer(&mut seat.comp, seat.session.taskbar_mut()),
        tairix_wm::Abandoned::default()
    );
}

/// A press the bar holds is ended on the bar itself: the capsule's gesture
/// is abandoned, so the release after the plate goes opens nothing.
#[test]
fn yielding_the_pointer_abandons_a_press_the_bar_holds() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let capsule = capsule_point(&shell);
    let _ = shell.handle(moved(capsule.x, capsule.y), &mut comp, 0);
    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Ignored
    );

    shell.yield_pointer(&mut comp);
    assert_eq!(shell.take_abandoned(), tairix_wm::Abandoned::default());
    assert_eq!(
        shell.handle(PRIMARY_RELEASE, &mut comp, QUICK_PRESS_NS),
        ShellOutcome::Ignored,
        "the gesture the plate took away opens nothing"
    );
}

/// Yielding also drops the hover, so nothing is left showing a lit control
/// behind a plate the user is looking at.
#[test]
fn yielding_the_pointer_drops_the_hover_it_was_showing() {
    let mut seat = Seat::new();
    let library = seat.centre_of(|layout| layout.library);
    seat.moved_to(library.x, library.y);
    assert_eq!(
        seat.session.taskbar().library_button().state().pointer,
        PointerState::Hover
    );

    seat.router
        .yield_pointer(&mut seat.comp, seat.session.taskbar_mut());

    assert_eq!(
        seat.session.taskbar().library_button().state().pointer,
        PointerState::None,
        "the bar kept a hover behind a surface it cannot be reached through"
    );
    // Said twice it changes nothing.
    seat.router
        .yield_pointer(&mut seat.comp, seat.session.taskbar_mut());
    assert_eq!(
        seat.session.taskbar().library_button().state().pointer,
        PointerState::None
    );
}

/// The stream is the seat's again from the pointer event it is next routed:
/// what then covers the bar takes its hover with no event of its own.
#[test]
fn the_pointer_is_resolved_again_once_an_event_follows_a_yield() {
    let mut seat = Seat::new();
    let library = seat.centre_of(|layout| layout.library);
    seat.router
        .yield_pointer(&mut seat.comp, seat.session.taskbar_mut());
    assert!(seat.router.yielded());
    seat.moved_to(library.x, library.y);
    assert!(!seat.router.yielded());
    let hovered = |seat: &Seat| seat.session.taskbar().library_button().state().pointer;
    assert_eq!(hovered(&seat), PointerState::Hover);
    let _ = seat.window(Point::new(library.x - 40, library.y - 40), 80, 80);
    seat.settle();
    assert_eq!(hovered(&seat), PointerState::None);
}

/// Keys follow the keyboard's own focus. A pointer resting on the bar must
/// never divert a keystroke from the window the user is typing in — the two
/// focuses are separate facts, and only a modal surface of the bar's takes the
/// keyboard.
#[test]
fn a_pointer_resting_on_the_bar_does_not_divert_the_keyboard() {
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);
    seat.press_at(250, 250);
    seat.handle(PRIMARY_RELEASE);
    assert_eq!(seat.router.focused(), Some(window));

    // The pointer moves onto the bar, which now holds it.
    let library = seat.centre_of(|layout| layout.library);
    seat.moved_to(library.x, library.y);

    let key = InputEvent::KeyPressed {
        key: tairix_wm::Key::Char('x'),
        modifiers: tairix_wm::Modifiers::default(),
    };
    assert_eq!(
        seat.handle(key),
        SessionInputResponse::WindowManager(InputResponse::Key {
            window,
            key: tairix_wm::Key::Char('x'),
            modifiers: tairix_wm::Modifiers::default(),
            pressed: true,
        }),
        "the typed key went to the bar the pointer happened to be over"
    );
}

/// Re-resolving the focus must not take the pointer away from a gesture: a
/// window being raised mid-drag (this very drag may have raised it) cannot be
/// allowed to hand the rest of the drag to something else.
#[test]
fn refreshing_the_focus_never_interrupts_a_drag() {
    let mut seat = Seat::new();
    let window = seat.window(Point::new(200, 200), 300, 300);
    seat.press_at(250, 250);
    assert!(seat.router.begin_move(&seat.comp));

    // The pointer is dragged over the bar and the screen is settled there,
    // which is where a refresh would otherwise retarget.
    seat.moved_to(250, 1060);
    seat.settle();

    assert!(seat.router.is_moving(), "the drag was interrupted");
    assert_eq!(
        seat.moved_to(250, 1050),
        SessionInputResponse::WindowManager(InputResponse::Moved {
            window,
            origin: Point::new(200, 1000),
        })
    );
}

#[test]
fn a_press_on_an_app_slot_reaches_the_taskbar_through_the_seat() {
    let mut seat = Seat::new();
    seat.session
        .taskbar_mut()
        .tasks_mut()
        .add(TaskId(1), "Editor");
    seat.session.taskbar_mut().set_apps(
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(1), "Editor", IconKind::AppBundle)
                .with_windows(vec![TaskId(1)]),
        ],
        Scale::ONE,
    );
    seat.settle();

    let slot = seat
        .session
        .taskbar()
        .layout(Scale::ONE)
        .apps
        .first()
        .copied()
        .expect("the seated application has a slot");
    let at = Point::new(slot.left() + 1, slot.top() + 1);

    assert_eq!(
        seat.press_at(at.x, at.y),
        SessionInputResponse::Taskbar(TaskbarResponse::AppRaise { app: 0 }),
        "the application declared no default action, so the session raises its window"
    );
}

// ---- desktop shell: driving the desktop from a live input stream ----

/// An in-memory [`InputSource`]: a queue of events, optionally faulting once
/// the queue is drained, standing in for the kernel's input channel.
pub(crate) struct MemoryInput {
    /// Each event, and when its device reported it; `None` reads as the
    /// instant it is polled.
    events: Vec<(InputEvent, Option<u64>)>,
    next: usize,
    fault: Option<Errno>,
    /// Whether the shell last asked for motion read as a locked pointer's.
    pub(crate) locked: bool,
}

impl MemoryInput {
    pub(crate) fn new(events: &[InputEvent]) -> Self {
        Self {
            events: events.iter().map(|&event| (event, None)).collect(),
            next: 0,
            fault: None,
            locked: false,
        }
    }

    pub(crate) fn faulting(events: &[InputEvent], fault: Errno) -> Self {
        Self {
            fault: Some(fault),
            ..Self::new(events)
        }
    }

    /// Events each reported at the instant beside it.
    pub(crate) fn timed(events: &[(InputEvent, u64)]) -> Self {
        Self {
            events: events
                .iter()
                .map(|&(event, at_ns)| (event, Some(at_ns)))
                .collect(),
            next: 0,
            fault: None,
            locked: false,
        }
    }

    /// Queued events no poll has taken yet.
    pub(crate) fn remaining(&self) -> usize {
        self.events.len() - self.next
    }
}

/// One `pump` batch of `source`: its outcomes, and where it stopped.
fn pump_once<S: InputSource + ?Sized>(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    source: &mut S,
) -> Result<(Vec<ShellOutcome>, Stopped), Errno> {
    let mut outcomes = Vec::new();
    let stopped = shell.pump(source, comp, 0, &mut outcomes)?;
    Ok((
        outcomes.into_iter().map(|timed| timed.value).collect(),
        stopped,
    ))
}

/// Every outcome `events` produce, drained batch after batch as the serve loop
/// drains one wake: another batch for as long as the last ended at an edge.
fn pump_to_empty(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    events: &[InputEvent],
) -> Vec<ShellOutcome> {
    let mut source = MemoryInput::new(events);
    let mut outcomes = Vec::new();
    loop {
        let (batch, stopped) =
            pump_once(shell, comp, &mut source).expect("an in-memory source does not fault");
        outcomes.extend(batch);
        if stopped == Stopped::Empty {
            return outcomes;
        }
    }
}

impl InputSource for MemoryInput {
    fn poll(&mut self, now_ns: u64) -> Result<Option<Timed<InputEvent>>, Errno> {
        if let Some((value, at_ns)) = self.events.get(self.next).copied() {
            self.next += 1;
            return Ok(Some(Timed {
                value,
                at_ns: at_ns.unwrap_or(now_ns),
            }));
        }
        match self.fault.take() {
            Some(errno) => Err(errno),
            None => Ok(None),
        }
    }

    fn set_pointer_locked(&mut self, locked: bool) {
        self.locked = locked;
    }
}

pub(crate) fn shell() -> DesktopShell {
    shell_for(TaskbarConfig::bottom_bar(1920, 1080))
}

pub(crate) fn moved(x: i32, y: i32) -> InputEvent {
    InputEvent::PointerMoved {
        to: Point::new(x, y),
    }
}

pub(crate) const PRIMARY_PRESS: InputEvent = InputEvent::PointerPressed {
    button: PointerButton::Primary,
};

pub(crate) const SECONDARY_PRESS: InputEvent = InputEvent::PointerPressed {
    button: PointerButton::Secondary,
};

pub(crate) const SECONDARY_RELEASE: InputEvent = InputEvent::PointerReleased {
    button: PointerButton::Secondary,
};

pub(crate) const PRIMARY_RELEASE: InputEvent = InputEvent::PointerReleased {
    button: PointerButton::Primary,
};

/// A press released well inside the bar's long-press threshold, in
/// monotonic nanoseconds since the press.
const QUICK_PRESS_NS: u64 = 50_000_000;

/// A press held far past the bar's long-press threshold, in monotonic
/// nanoseconds since the press. The bar owns the threshold itself; the
/// session only needs a hold no reasonable threshold could call quick.
const LONG_PRESS_NS: u64 = 5_000_000_000;

#[test]
fn pump_opens_the_popup_and_presents_it() {
    let mut shell = shell();
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    let mut comp = compositor();
    // The bar is placed before any input, exactly as the desktop places it:
    // a press is the bar's because the bar is what is drawn under it, so a bar
    // that is not on screen claims nothing (fail closed).
    shell.present(&mut comp);

    let outcomes = pump_once(
        &mut shell,
        &mut comp,
        &mut MemoryInput::new(&[moved(24, 1060), PRIMARY_PRESS]),
    )
    .expect("an in-memory source does not fault")
    .0;

    assert_eq!(
        outcomes,
        [
            // The motion lands on the bar, so it is the bar's: a hover is a
            // pixel-only change, latched rather than reported.
            ShellOutcome::Ignored,
            ShellOutcome::Taskbar(TaskbarResponse::OpenLibrary),
        ]
    );
    assert!(shell.session().taskbar().library().is_open());
    assert!(
        shell.presenter().popup_window().is_some(),
        "opening the popup re-presents and adds the popup window"
    );
    assert_eq!(comp.window_count(), 2, "the bar and popup are both present");
}

#[test]
fn handle_routes_a_window_press_to_the_window_manager() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    shell.present(&mut comp);
    let bar = shell.presenter().bar_window();
    assert!(bar.is_some(), "the desktop paints its bar before any input");

    shell.handle(moved(250, 250), &mut comp, 0);
    comp.composite();
    let outcome = shell.handle(PRIMARY_PRESS, &mut comp, 0);

    assert_eq!(
        outcome,
        ShellOutcome::WindowManager(InputResponse::Activated {
            window,
            local: Point::new(50, 50),
        })
    );
    assert_eq!(shell.router().focused(), Some(window));
    assert_eq!(
        shell.presenter().bar_window(),
        bar,
        "a window-manager action reuses the bar window rather than re-creating it"
    );
    let bar_rect = window_rect(&comp, bar.expect("the bar is painted"));
    assert!(
        comp.composite().bounds().intersection(&bar_rect).is_empty(),
        "activating a window repaints that window's furniture, never the bar"
    );
}

/// The centre of `rect`, where a test aims a click at a laid-out region.
fn rect_centre(rect: Rect) -> Point {
    Point::new(
        rect.left() + i32::try_from(rect.width / 2).unwrap_or(0),
        rect.top() + i32::try_from(rect.height / 2).unwrap_or(0),
    )
}

/// The reported defect: a window dragged over the bar covers the clock, and a
/// click where the clock is drawn was claimed by the bar — the clock popped
/// its menu instead of the click reaching the window that owns those pixels.
/// Nothing pins the bar topmost, so a window over it really is what the user
/// clicked.
#[test]
fn a_press_on_a_window_covering_the_bar_reaches_that_window() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let clock = rect_centre(shell.session().taskbar().layout(comp.scale()).clock);

    // A window dragged over the trailing end of the bar. It is added last, so
    // it sits above the bar exactly as raising it leaves it.
    let window = opaque_window(&mut comp, Point::new(clock.x - 40, clock.y - 40), 200, 200);
    assert_eq!(
        comp.window_at(clock),
        Some(window),
        "the window is what is drawn where the clock is"
    );

    shell.handle(moved(clock.x, clock.y), &mut comp, 0);
    let outcome = shell.handle(PRIMARY_PRESS, &mut comp, 0);

    assert_eq!(
        outcome,
        ShellOutcome::WindowManager(InputResponse::Activated {
            window,
            local: Point::new(40, 40),
        })
    );
    assert!(
        !matches!(outcome, ShellOutcome::Taskbar(TaskbarResponse::OpenMenu(_))),
        "the covered bar asked for the clock's menu on a click that was not its own"
    );
}

/// A window covers part of the bar, not all of it: the covered pixels are the
/// window's and the pixels still on show are the bar's. The claim is decided
/// per press position, never by "a window overlaps the bar somewhere".
#[test]
fn the_bar_still_claims_a_press_where_no_window_covers_it() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let clock = rect_centre(shell.session().taskbar().layout(comp.scale()).clock);
    let _covering = opaque_window(&mut comp, Point::new(clock.x - 40, clock.y - 40), 200, 200);

    // The Library button, at the leading end and clear of that window.
    shell.handle(moved(24, 1060), &mut comp, 0);
    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Taskbar(TaskbarResponse::OpenLibrary)
    );
}

/// The same rule for the other button: a secondary press where a window
/// covers the bar opens that window's own context path, not the bar's menu.
#[test]
fn a_secondary_press_on_a_window_covering_the_bar_reaches_that_window() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let clock = rect_centre(shell.session().taskbar().layout(comp.scale()).clock);
    let window = opaque_window(&mut comp, Point::new(clock.x - 40, clock.y - 40), 200, 200);

    shell.handle(moved(clock.x, clock.y), &mut comp, 0);
    let outcome = shell.handle(SECONDARY_PRESS, &mut comp, 0);

    assert_eq!(
        outcome,
        ShellOutcome::WindowManager(InputResponse::SecondaryActivated {
            window,
            local: Point::new(40, 40),
        })
    );
    assert!(!matches!(
        outcome,
        ShellOutcome::Taskbar(TaskbarResponse::OpenMenu(_))
    ));
}

/// The regression this exists for: the compositor draws every decorated
/// window's furniture from the theme it holds, so a session that switched
/// appearance without pushing the whole theme left every window framed in the
/// appearance the user just left — and the desktop background with it.
#[test]
fn sync_theme_relays_a_programmatic_switch_to_the_compositor() {
    let mut shell = shell();
    let mode = DisplayMode {
        width_px: 1920,
        height_px: 1080,
        stride_bytes: 1920 * 4,
        format: DisplayFormat::Rgba8888,
    };
    let mut comp = Compositor::new(
        mode,
        shell.session().active_theme().clone(),
        test_chrome_cache(),
        test_frost_cache(),
        test_pressure(),
    )
    .expect("the compositor allocates");

    assert!(
        !shell.sync_theme(&mut comp),
        "a compositor built over the active theme is already in step"
    );
    let before = comp.chrome_epoch();

    shell.session_mut().set_theme(ThemeId::DARK).unwrap();
    assert!(shell.sync_theme(&mut comp));
    // The whole theme, not just its desktop colour: the furniture is drawn
    // from the palette the compositor holds.
    assert_eq!(comp.theme(), shell.session().active_theme());
    assert_eq!(
        comp.background(),
        shell.session().active_theme().palette().desktop.into()
    );
    // Retained furniture keys on the epoch, so the switch must move it or
    // every window would re-composite its old chrome from the cache.
    assert_ne!(comp.chrome_epoch(), before);
}

/// Reduced motion changes how long things take, never how they rest: the
/// whole desktop takes it, and nothing is composed or restyled for it.
#[test]
fn a_change_of_motion_alone_composes_nothing_and_restyles_nothing() {
    let mut shell = shell();
    let mut comp = compositor();
    hand_library(&mut shell, &mut comp, office_and_games());
    shell.present(&mut comp);
    comp.composite();
    let (epoch, style) = (comp.chrome_epoch(), shell.style_generation());
    let theme = shell.session().active_theme().clone();
    assert!(shell
        .session_mut()
        .set_accessibility(tairix_theme::Accessibility {
            contrast: theme.contrast(),
            density: theme.density(),
            motion: tairix_theme::Motion::Reduced,
        }));
    assert!(!shell.sync_theme(&mut comp), "the look did not change");
    shell.present(&mut comp);
    assert!(comp.composite().is_empty());
    assert_eq!(
        (comp.chrome_epoch(), shell.style_generation()),
        (epoch, style)
    );
    assert!(comp.theme().motion().reduced_motion());
    assert!(shell.session().taskbar().theme().motion().reduced_motion());
}

/// An appearance switch — the taskbar's light/dark toggle — is the same
/// relay, and it is the path that was broken: the compositor was built
/// hard-coded dark and nothing ever told it otherwise.
#[test]
fn set_appearance_re_themes_the_compositor() {
    let (mut shell, mut comp) = desktop_over(
        TaskbarConfig::bottom_bar(1024, 768),
        DisplayMode {
            width_px: 1024,
            height_px: 768,
            stride_bytes: 1024 * 4,
            format: DisplayFormat::Rgba8888,
        },
        test_pressure(),
    );
    assert_eq!(
        comp.theme().appearance(),
        shell.session().active_theme().appearance(),
        "the compositor starts in the session's own appearance"
    );

    let switched = match comp.theme().appearance() {
        Appearance::Dark => Appearance::Light,
        Appearance::Light => Appearance::Dark,
    };
    shell.session_mut().set_appearance(switched);
    assert!(shell.sync_theme(&mut comp));
    assert_eq!(comp.theme().appearance(), switched);
    assert_eq!(
        comp.background(),
        shell.session().active_theme().palette().desktop.into()
    );
}

/// A text choice is resolved against the store's families, drawn by the
/// compositor and published to every application; a family the store does
/// not hold falls back to the theme's own and is named.
#[test]
fn a_text_choice_reaches_the_compositor_and_the_published_desktop() {
    use tairix_abi::font_ipc::{FamilyEntry, FamilyKind};
    use tairix_wallpaper::{TextFamily, TextSize};

    let (mut shell, mut comp) = desktop_over(
        TaskbarConfig::bottom_bar(1024, 768),
        DisplayMode {
            width_px: 1024,
            height_px: 768,
            stride_bytes: 1024 * 4,
            format: DisplayFormat::Rgba8888,
        },
        test_pressure(),
    );
    let inter = tairix_theme::FamilyKey::new("inter").expect("a family key");
    let serif = tairix_theme::FamilyKey::new("noto-serif").expect("a family key");
    shell.session_mut().set_font_families(alloc::vec![
        FamilyEntry::new(inter, "Inter", FamilyKind::Proportional, 1210).expect("entry"),
        FamilyEntry::new(serif, "Noto Serif", FamilyKind::Proportional, 1362).expect("entry"),
    ]);
    let shipped = desktop_info(&comp, &shell).expect("described").text();
    assert_eq!(
        shipped.map(|text| (text.family(), text.size_px())),
        Some((inter, 16))
    );

    let gone = shell
        .session_mut()
        .set_text(TextFamily::Named(serif), TextSize::Points(12));
    assert_eq!(gone, None);
    assert!(shell.sync_theme(&mut comp));
    let published = desktop_info(&comp, &shell).expect("described").text();
    // Twelve points in Noto's taller line box.
    assert_eq!(
        published.map(|text| (text.family(), text.size_px())),
        Some((serif, 22))
    );
    assert_eq!(comp.theme().fonts().ui_family(), serif);

    let missing = tairix_theme::FamilyKey::new("gone-family").expect("a family key");
    let gone = shell
        .session_mut()
        .set_text(TextFamily::Named(missing), TextSize::Theme);
    assert_eq!(gone, Some(missing), "a family the store lacks is named");
    assert!(shell.sync_theme(&mut comp));
    assert_eq!(comp.theme().fonts().ui_family(), inter);
    assert_eq!(comp.theme().fonts().base_size_px(), 16);
}

/// A change of look moves the generation a retaining surface follows, and is
/// announced once, by the first frame after the reveal that carries it; one
/// made before the reveal is part of the desktop the reveal announced.
#[test]
fn a_restyle_is_announced_once_by_the_first_frame_after_the_reveal() {
    let (mut shell, mut comp) = desktop_over(
        TaskbarConfig::bottom_bar(1024, 768),
        DisplayMode {
            width_px: 1024,
            height_px: 768,
            stride_bytes: 1024 * 4,
            format: DisplayFormat::Rgba8888,
        },
        test_pressure(),
    );
    let mut said = Vec::new();
    let first = shell.style_generation();
    shell.session_mut().set_appearance(Appearance::Dark);
    assert!(shell.sync_theme(&mut comp));
    assert_ne!(shell.style_generation(), first);
    shell.report_restyled(false, |appearance| said.push(appearance));
    shell.report_restyled(true, |appearance| said.push(appearance));
    assert!(
        said.is_empty(),
        "a look adopted before the reveal: {said:?}"
    );

    shell.session_mut().set_appearance(Appearance::Light);
    assert!(shell.sync_theme(&mut comp));
    shell.report_restyled(true, |appearance| said.push(appearance));
    shell.report_restyled(true, |appearance| said.push(appearance));
    assert_eq!(said, [Appearance::Light], "once, in the look it now has");

    let unchanged = shell.style_generation();
    assert!(!shell.sync_theme(&mut comp), "nothing moved");
    assert_eq!(shell.style_generation(), unchanged);
    let larger = Scale::from_percent(150).expect("a supported scale");
    assert!(shell.set_scale(larger, &mut comp));
    assert_ne!(
        shell.style_generation(),
        unchanged,
        "a rescale is a restyle"
    );
    shell.report_restyled(true, |appearance| said.push(appearance));
    assert_eq!(said, [Appearance::Light, Appearance::Light]);
}

#[test]
fn pump_propagates_a_source_fault_after_applying_prior_events() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let mut source = MemoryInput::faulting(&[moved(24, 1060), PRIMARY_PRESS], Errno::NotFound);

    // The press is an edge, so its batch ends before the fault queued behind it.
    assert_eq!(
        pump_once(&mut shell, &mut comp, &mut source),
        Ok((
            vec![
                ShellOutcome::Ignored,
                ShellOutcome::Taskbar(TaskbarResponse::OpenLibrary),
            ],
            Stopped::AtEdge,
        ))
    );
    assert_eq!(
        pump_once(&mut shell, &mut comp, &mut source),
        Err(Errno::NotFound)
    );
    assert!(
        shell.session().taskbar().library().is_open(),
        "the events drained before the fault were still applied"
    );
}

#[test]
fn pump_coalesces_adjacent_pointer_motions_over_one_window() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    // Initial move to window and focus it so we get ClientPointerMoved.
    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);

    // A run of N pointer motions over one window.
    let events = &[moved(251, 251), moved(252, 252), moved(253, 253)];
    let outcomes = pump_once(&mut shell, &mut comp, &mut MemoryInput::new(events))
        .expect("source does not fault")
        .0;

    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0],
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved {
            window,
            local: Point::new(53, 53),
        })
    );
    // Observable: pointer position reflects the last sample.
    assert_eq!(shell.router().pointer(), Point::new(253, 253));
}

#[test]
fn pump_times_a_folded_motion_run_by_its_newest_sample() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    let mut outcomes = Vec::new();
    shell
        .pump(
            &mut MemoryInput::timed(&[(moved(251, 251), 10), (moved(252, 252), 20)]),
            &mut comp,
            90,
            &mut outcomes,
        )
        .expect("source does not fault");
    assert_eq!(
        outcomes,
        [Timed {
            value: ShellOutcome::WindowManager(InputResponse::ClientPointerMoved {
                window,
                local: Point::new(52, 52),
            }),
            at_ns: 20,
        }],
        "the sample a fold delivers is the newest, and so is its time"
    );
}

/// A point on `window`'s title bar that grips the window rather than pressing
/// one of its commands.
fn title_bar_grip(comp: &Compositor, window: WindowId) -> Point {
    let bounds = comp.window(window).expect("live").bounds();
    (bounds.top()..bounds.bottom())
        .flat_map(|y| (bounds.left()..bounds.right()).map(move |x| Point::new(x, y)))
        .find(|&at| comp.frame_hit(window, at) == Some(tairix_controls::FurniturePart::TitleBar))
        .expect("a decorated window has a title bar")
}

/// Whether the user can reach `window`'s title bar to drag it by.
fn in_reach(comp: &Compositor, window: WindowId) -> bool {
    let bounds = comp.window(window).expect("live").bounds();
    let shown = bounds.intersection(&comp.screen_rect());
    (shown.top()..shown.bottom())
        .flat_map(|y| (shown.left()..shown.right()).map(move |x| Point::new(x, y)))
        .any(|at| comp.frame_hit(window, at) == Some(tairix_controls::FurniturePart::TitleBar))
}

/// What the second of two clicks on a title bar comes to when its device
/// reported it `gap_ns` after the first, both drained by one wake a second
/// after that.
fn second_title_press(gap_ns: u64) -> ShellOutcome {
    let mut shell = shell();
    let mut comp = compositor();
    let window = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    let grip = title_bar_grip(&comp, window);
    let mut source = MemoryInput::timed(&[
        (moved(grip.x, grip.y), 0),
        (PRIMARY_PRESS, 0),
        (PRIMARY_RELEASE, 1),
        (PRIMARY_PRESS, gap_ns),
    ]);
    let wake_ns = gap_ns + NANOS_PER_SEC_U64;
    let mut outcomes = Vec::new();
    while source.remaining() > 0 {
        shell
            .pump(&mut source, &mut comp, wake_ns, &mut outcomes)
            .expect("an in-memory source does not fault");
    }
    outcomes.pop().expect("the press is routed").value
}

#[test]
fn title_bar_clicks_drained_together_pair_by_when_their_device_reported_them() {
    let interval_ns = compositor().double_click().saturating_total_nanos();
    assert!(
        matches!(
            second_title_press(interval_ns / 2),
            ShellOutcome::WindowManager(InputResponse::WindowControl {
                control: WindowControlKind::SizeToggle,
                ..
            })
        ),
        "presses within the interval pair"
    );
    assert!(
        matches!(
            second_title_press(interval_ns + 1),
            ShellOutcome::WindowManager(InputResponse::FurniturePressed { .. })
        ),
        "two clicks the user made apart are two clicks, however late they are drained"
    );
}

/// The desktop state a drain leaves, as one value two drains can be
/// compared on: where the pointer is, what holds focus, which surfaces are
/// placed, and the whole taskbar model behind them (hover, highlight, open
/// popup, drained repaint latch).
fn desktop_state(
    shell: &DesktopShell,
    comp: &Compositor,
) -> (Point, Option<WindowId>, TaskbarPresenter, usize, String) {
    (
        shell.router().pointer(),
        shell.router().focused(),
        shell.presenter().clone(),
        comp.window_count(),
        format!("{:?}", shell.session().taskbar()),
    )
}

/// The per-frame work a drain cost: presents, active-frame syncs, cursor
/// refreshes.
fn work_since(shell: &DesktopShell, before: SettleWork) -> (u32, u32, u32) {
    let now = shell.settle_work();
    (
        now.presents - before.presents,
        now.focus_syncs - before.focus_syncs,
        now.cursor_refreshes - before.cursor_refreshes,
    )
}

/// The regression: the shell settled the frame per *sample*, so a burst of
/// N motion samples cost N taskbar presents, N active-frame syncs and N
/// cursor refreshes to publish the one frame the run loop then presented.
#[test]
fn pump_settles_one_frame_for_a_whole_motion_batch() {
    let mut shell = shell();
    let mut comp = compositor();
    let _window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    shell.handle(PRIMARY_RELEASE, &mut comp, 0);

    let path: Vec<InputEvent> = (0..16).map(|step| moved(251 + step, 251 + step)).collect();
    let before = shell.settle_work();
    let outcomes = pump_once(&mut shell, &mut comp, &mut MemoryInput::new(&path))
        .expect("source does not fault")
        .0;

    assert_eq!(outcomes.len(), 1, "the motion run folds app-ward too");
    assert_eq!(
        work_since(&shell, before),
        (1, 1, 1),
        "sixteen samples settle the one frame they produced"
    );
    assert_eq!(shell.router().pointer(), Point::new(266, 266));
}

/// Folding the shell's own per-frame work may not change the desktop it
/// leaves: a scripted path drained as one batch must land exactly where the
/// same path lands when every sample settles its own frame.
#[test]
fn pump_leaves_the_same_desktop_as_one_handle_per_sample() {
    // Over the window, off it, along the bar, back over the window: the
    // path crosses every surface a hover repaints.
    let path = &[
        moved(251, 251),
        moved(260, 260),
        moved(700, 700),
        moved(24, 1060),
        moved(120, 1060),
        moved(400, 1075),
        moved(255, 255),
        moved(250, 250),
    ];

    let mut batched = shell();
    let mut batched_comp = compositor();
    let mut sampled = shell();
    let mut sampled_comp = compositor();
    for (shell, comp) in [
        (&mut batched, &mut batched_comp),
        (&mut sampled, &mut sampled_comp),
    ] {
        let _window = opaque_window(comp, Point::new(200, 200), 300, 300);
        shell.handle(moved(250, 250), comp, 0);
        shell.handle(PRIMARY_PRESS, comp, 0);
        shell.handle(PRIMARY_RELEASE, comp, 0);
    }

    let batched_before = batched.settle_work();
    let batched_outcomes = pump_once(&mut batched, &mut batched_comp, &mut MemoryInput::new(path))
        .expect("source does not fault")
        .0;
    let sampled_before = sampled.settle_work();
    let sampled_outcomes: Vec<ShellOutcome> = path
        .iter()
        .map(|event| sampled.handle(*event, &mut sampled_comp, 0))
        .collect();

    assert_eq!(
        desktop_state(&batched, &batched_comp),
        desktop_state(&sampled, &sampled_comp),
        "one batch leaves the desktop the per-sample path leaves"
    );
    assert_eq!(
        work_since(&batched, batched_before),
        (1, 1, 1),
        "the batch settles once"
    );
    assert_eq!(
        work_since(&sampled, sampled_before),
        (
            u32::try_from(path.len()).expect("the path is short"),
            u32::try_from(path.len()).expect("the path is short"),
            u32::try_from(path.len()).expect("the path is short")
        ),
        "the per-sample path settles once per sample — the work the batch drops"
    );
    assert!(
        batched_outcomes.len() < sampled_outcomes.len(),
        "the app-ward outcomes still fold"
    );
}

/// Only latest-wins motion folds, and a drain ends at every edge. A press, a
/// release, and a key each act on the state the samples around them left, so
/// the stream must still apply in order and report every event — one batch per
/// edge, each settling its frame once.
#[test]
fn pump_applies_an_order_sensitive_stream_in_order() {
    let script = &[
        moved(251, 251),
        PRIMARY_PRESS,
        moved(260, 260),
        InputEvent::KeyPressed {
            key: Key::Named(NamedKey::Down),
            modifiers: tairix_wm::Modifiers::default(),
        },
    ];

    let mut batched = shell();
    let mut batched_comp = compositor();
    let mut sampled = shell();
    let mut sampled_comp = compositor();
    let mut windows = Vec::new();
    for (shell, comp) in [
        (&mut batched, &mut batched_comp),
        (&mut sampled, &mut sampled_comp),
    ] {
        windows.push(opaque_window(comp, Point::new(200, 200), 300, 300));
        shell.handle(moved(250, 250), comp, 0);
        shell.handle(PRIMARY_PRESS, comp, 0);
        shell.handle(PRIMARY_RELEASE, comp, 0);
        // As another test's may: text landing between the two desktops'
        // layouts tells them apart in nothing the desktop shows.
        tairix_font::note_text_landed();
    }
    let window = windows[0];

    let batched_before = batched.settle_work();
    let mut source = MemoryInput::new(script);
    let first = pump_once(&mut batched, &mut batched_comp, &mut source)
        .expect("source does not fault")
        .0;
    let second = pump_once(&mut batched, &mut batched_comp, &mut source)
        .expect("source does not fault")
        .0;
    assert_eq!(
        source.remaining(),
        0,
        "the key ends the stream's last batch"
    );
    let sampled_outcomes: Vec<ShellOutcome> = script
        .iter()
        .map(|event| sampled.handle(*event, &mut sampled_comp, 0))
        .collect();

    assert!(
        matches!(
            first.as_slice(),
            [
                ShellOutcome::WindowManager(InputResponse::ClientPointerMoved { .. }),
                ShellOutcome::WindowManager(InputResponse::Activated { .. }),
            ]
        ),
        "the press ends the first batch: {first:?}"
    );
    assert!(
        matches!(
            second.as_slice(),
            [
                ShellOutcome::WindowManager(InputResponse::ClientPointerMoved { .. }),
                ShellOutcome::WindowManager(InputResponse::Key { .. }),
            ]
        ),
        "the key ends the second: {second:?}"
    );
    assert_eq!(
        [first, second].concat(),
        sampled_outcomes,
        "the stream reports every event, in order"
    );
    assert_eq!(
        desktop_state(&batched, &batched_comp),
        desktop_state(&sampled, &sampled_comp),
        "the batches leave the desktop the per-sample path leaves"
    );
    assert_eq!(
        work_since(&batched, batched_before),
        (2, 2, 2),
        "each batch settles its frame once"
    );
    assert_eq!(
        batched.router().focused(),
        Some(window),
        "the press in the middle of the stream still moved focus"
    );
}

/// A batch stops at each edge and leaves what follows queued, because routing
/// the edge can hand the seat to another holder; a run of samples still drains
/// as one batch.
#[test]
fn pump_stops_at_each_edge_and_leaves_the_rest_queued() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);

    let mut source = MemoryInput::new(&[
        moved(251, 251),
        moved(252, 252),
        PRIMARY_RELEASE,
        moved(253, 253),
        PRIMARY_PRESS,
        moved(254, 254),
    ]);
    let batches: Vec<(Vec<ShellOutcome>, Stopped, usize)> = (0..3)
        .map(|_| {
            let (outcomes, stopped) =
                pump_once(&mut shell, &mut comp, &mut source).expect("source does not fault");
            (outcomes, stopped, source.remaining())
        })
        .collect();

    let moved_to = |x: i32| {
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved {
            window,
            local: Point::new(x - 200, x - 200),
        })
    };
    assert_eq!(
        batches,
        [
            (
                vec![
                    moved_to(252),
                    ShellOutcome::WindowManager(InputResponse::ClientPointerReleased {
                        window,
                        local: Point::new(52, 52),
                        button: tairix_wm::PointerButton::Primary,
                    }),
                ],
                Stopped::AtEdge,
                3,
            ),
            (
                vec![
                    moved_to(253),
                    ShellOutcome::WindowManager(InputResponse::Activated {
                        window,
                        local: Point::new(53, 53),
                    }),
                ],
                Stopped::AtEdge,
                1,
            ),
            (vec![moved_to(254)], Stopped::Empty, 0),
        ]
    );
}

/// The outcome buffer is the caller's to reuse: a batch replaces whatever it
/// held rather than folding into it.
#[test]
fn pump_replaces_what_its_buffer_held() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    // An outcome nothing folds into, so a batch appended to it would show.
    let mut outcomes = vec![Timed {
        value: ShellOutcome::Ignored,
        at_ns: 0,
    }];
    let stopped = shell
        .pump(
            &mut MemoryInput::new(&[moved(251, 251)]),
            &mut comp,
            0,
            &mut outcomes,
        )
        .expect("source does not fault");
    assert_eq!(stopped, Stopped::Empty);
    assert_eq!(
        outcomes,
        [Timed {
            value: ShellOutcome::WindowManager(InputResponse::ClientPointerMoved {
                window,
                local: Point::new(51, 51),
            }),
            at_ns: 0,
        }]
    );
}

/// An idle wake costs nothing: a drain that found no event has no frame to
/// settle.
#[test]
fn pump_settles_nothing_when_the_source_is_empty() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);

    let before = shell.settle_work();
    let outcomes = pump_once(&mut shell, &mut comp, &mut MemoryInput::new(&[]))
        .expect("source does not fault")
        .0;

    assert!(outcomes.is_empty());
    assert_eq!(work_since(&shell, before), (0, 0, 0));
}

/// A faulting source still leaves the screen showing the state the events it
/// did deliver put the model in.
#[test]
fn pump_settles_the_events_applied_before_a_fault() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let onto = centre(shell.session().taskbar().layout(Scale::ONE).library);

    let before = shell.settle_work();
    let result = pump_once(
        &mut shell,
        &mut comp,
        &mut MemoryInput::faulting(&[moved(onto.x, onto.y)], Errno::NotFound),
    );

    assert_eq!(result, Err(Errno::NotFound));
    assert_eq!(
        shell.session().taskbar().library_button().state().pointer,
        PointerState::Hover
    );
    assert_eq!(
        work_since(&shell, before),
        (1, 1, 1),
        "the hover the sample left is presented despite the fault"
    );
}

#[test]
fn pump_motion_run_interrupted_by_different_outcome_does_not_collapse_across_interruption() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);

    // Motion, then Release, then Motion.
    let events = &[moved(251, 251), PRIMARY_RELEASE, moved(252, 252)];
    let outcomes = pump_to_empty(&mut shell, &mut comp, events);

    assert_eq!(outcomes.len(), 3);
    assert_eq!(
        outcomes[0],
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved {
            window,
            local: Point::new(51, 51),
        })
    );
    assert_eq!(
        outcomes[1],
        ShellOutcome::WindowManager(InputResponse::ClientPointerReleased {
            window,
            local: Point::new(51, 51),
            button: tairix_wm::PointerButton::Primary,
        })
    );
    assert_eq!(
        outcomes[2],
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved {
            window,
            local: Point::new(52, 52),
        })
    );
}

/// A wheel delta is additive, so a run of ticks one way is one app-ward
/// event carrying their sum.
///
/// The regression: wheel ticks were the one gesture `pump` never folded, so
/// a fast scroll sent the owning app one event — and cost it one full
/// repaint — per tick, and could outrun its bounded event mailbox.
#[test]
fn pump_folds_a_run_of_wheel_ticks_over_one_window() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    shell.handle(PRIMARY_RELEASE, &mut comp, 0);

    let events = &[
        InputEvent::PointerScrolled { dx: 0, dy: 1 },
        InputEvent::PointerScrolled { dx: 0, dy: 1 },
        InputEvent::PointerScrolled { dx: 0, dy: 1 },
    ];
    let outcomes = pump_once(&mut shell, &mut comp, &mut MemoryInput::new(events))
        .expect("source does not fault")
        .0;

    assert_eq!(
        outcomes,
        alloc::vec![ShellOutcome::WindowManager(InputResponse::AppScroll {
            window,
            local: Point::new(50, 50),
            dx: 0,
            dy: 3,
            modifiers: tairix_wm::Modifiers::default(),
        })]
    );
}

/// A wheel turn is stamped with the modifiers the seat holds, which reach the
/// window manager from the keyboard between pointer drains, so a Ctrl-wheel
/// and the plain turn after it leave as the two gestures they are.
#[test]
fn a_wheel_run_carries_the_modifiers_held_while_it_turned() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    let ctrl = tairix_wm::Modifiers {
        ctrl: true,
        ..tairix_wm::Modifiers::default()
    };
    let turned = |shell: &mut DesktopShell, comp: &mut Compositor| {
        let events = &[
            InputEvent::PointerScrolled { dx: 0, dy: 1 },
            InputEvent::PointerScrolled { dx: 0, dy: 1 },
        ];
        pump_once(shell, comp, &mut MemoryInput::new(events))
            .expect("source does not fault")
            .0
    };
    shell.handle(
        InputEvent::ModifiersChanged { modifiers: ctrl },
        &mut comp,
        0,
    );
    assert_eq!(
        turned(&mut shell, &mut comp),
        alloc::vec![ShellOutcome::WindowManager(InputResponse::AppScroll {
            window,
            local: Point::new(50, 50),
            dx: 0,
            dy: 2,
            modifiers: ctrl,
        })]
    );
    shell.handle(
        InputEvent::ModifiersChanged {
            modifiers: tairix_wm::Modifiers::default(),
        },
        &mut comp,
        0,
    );
    assert!(matches!(
        turned(&mut shell, &mut comp).as_slice(),
        [ShellOutcome::WindowManager(InputResponse::AppScroll { dy: 2, modifiers, .. })]
            if *modifiers == tairix_wm::Modifiers::default()
    ));
}

/// A reversal is a separate gesture: folding it would move the app's scroll
/// model somewhere the tick-by-tick sequence would not, because a tick that
/// clamps at a range end is not recovered by the tick back.
#[test]
fn pump_ends_a_wheel_run_at_a_reversal() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    shell.handle(PRIMARY_RELEASE, &mut comp, 0);

    let events = &[
        InputEvent::PointerScrolled { dx: 0, dy: 1 },
        InputEvent::PointerScrolled { dx: 0, dy: 1 },
        InputEvent::PointerScrolled { dx: 0, dy: -1 },
    ];
    let outcomes = pump_once(&mut shell, &mut comp, &mut MemoryInput::new(events))
        .expect("source does not fault")
        .0;

    assert_eq!(
        outcomes,
        alloc::vec![
            ShellOutcome::WindowManager(InputResponse::AppScroll {
                window,
                local: Point::new(50, 50),
                dx: 0,
                dy: 2,
                modifiers: tairix_wm::Modifiers::default(),
            }),
            ShellOutcome::WindowManager(InputResponse::AppScroll {
                window,
                local: Point::new(50, 50),
                dx: 0,
                dy: -1,
                modifiers: tairix_wm::Modifiers::default(),
            }),
        ]
    );
}

/// A pinch's scale is relative to where it began, so a run of updates folds
/// to the newest; its beginning and end are edges that end a batch.
#[test]
fn pump_folds_a_run_of_pinch_updates_and_stops_at_its_edges() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    let one = tairix_abi::touch::PINCH_SCALE_ONE;
    let pinch = |phase, scale, x| InputEvent::Pinch {
        phase,
        scale,
        at: Point::new(x, 250),
    };
    let events = &[
        pinch(tairix_wm::PinchPhase::Begin, one, 250),
        pinch(tairix_wm::PinchPhase::Update, one + 10, 251),
        pinch(tairix_wm::PinchPhase::Update, one + 20, 252),
        pinch(tairix_wm::PinchPhase::End, one + 20, 252),
    ];
    let mut source = MemoryInput::new(events);
    let first = pump_once(&mut shell, &mut comp, &mut source)
        .expect("source does not fault")
        .0;
    assert!(
        matches!(
            first.as_slice(),
            [ShellOutcome::WindowManager(InputResponse::AppPinch {
                phase: tairix_wm::PinchPhase::Begin,
                ..
            })]
        ),
        "the beginning is an edge: {first:?}"
    );
    let rest = pump_once(&mut shell, &mut comp, &mut source)
        .expect("source does not fault")
        .0;
    assert_eq!(
        rest,
        alloc::vec![
            ShellOutcome::WindowManager(InputResponse::AppPinch {
                window,
                local: Point::new(52, 50),
                phase: tairix_wm::PinchPhase::Update,
                scale: one + 20,
                modifiers: tairix_wm::Modifiers::default(),
            }),
            ShellOutcome::WindowManager(InputResponse::AppPinch {
                window,
                local: Point::new(52, 50),
                phase: tairix_wm::PinchPhase::End,
                scale: one + 20,
                modifiers: tairix_wm::Modifiers::default(),
            }),
        ],
        "the updates fold to the newest, the end is kept"
    );
}

/// Motion and wheel are different gestures over the same window, so neither
/// swallows the other.
#[test]
fn pump_keeps_a_wheel_tick_and_a_motion_apart() {
    let mut shell = shell();
    let mut comp = compositor();
    let _window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    shell.handle(PRIMARY_RELEASE, &mut comp, 0);

    let events = &[
        InputEvent::PointerScrolled { dx: 0, dy: 1 },
        moved(251, 251),
        InputEvent::PointerScrolled { dx: 0, dy: 1 },
    ];
    let outcomes = pump_once(&mut shell, &mut comp, &mut MemoryInput::new(events))
        .expect("source does not fault")
        .0;

    assert_eq!(outcomes.len(), 3);
    assert!(matches!(
        outcomes[0],
        ShellOutcome::WindowManager(InputResponse::AppScroll { dy: 1, .. })
    ));
    assert!(matches!(
        outcomes[1],
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved { .. })
    ));
    assert!(matches!(
        outcomes[2],
        ShellOutcome::WindowManager(InputResponse::AppScroll { dy: 1, .. })
    ));
}

#[test]
fn pump_does_not_coalesce_adjacent_non_motion_outcomes() {
    let mut shell = shell();
    let mut comp = compositor();
    let _window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);

    // Release, then Press.
    let events = &[PRIMARY_RELEASE, PRIMARY_PRESS];
    let outcomes = pump_to_empty(&mut shell, &mut comp, events);

    assert_eq!(outcomes.len(), 2);
    assert!(matches!(
        outcomes[0],
        ShellOutcome::WindowManager(InputResponse::ClientPointerReleased { .. })
    ));
    assert!(matches!(
        outcomes[1],
        ShellOutcome::WindowManager(InputResponse::Activated { .. })
    ));
}

#[test]
fn pump_does_not_coalesce_interleaved_motions_over_two_windows() {
    let mut shell = shell();
    let mut comp = compositor();
    let w1 = opaque_window(&mut comp, Point::new(100, 100), 100, 100);
    let w2 = opaque_window(&mut comp, Point::new(300, 300), 100, 100);

    // Focus w1.
    shell.handle(moved(150, 150), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);

    // Sequence that forces different window motion outcomes by changing focus.
    let events = &[
        moved(151, 151), // Moved(w1)
        moved(155, 155), // Moved(w1) - collapses into event 0
        moved(350, 350), // Moved(w1) - still collapses (w1 focused), local is (250, 250) clamped to 99
        PRIMARY_PRESS,   // Activated(w2) - Interrupts the run
        moved(351, 351), // Moved(w2)
        moved(150, 150), // Moved(w2) - collapses (w2 focused)
        PRIMARY_PRESS,   // Activated(w1) - Interrupts the run
        moved(152, 152), // Moved(w1)
    ];
    let outcomes = pump_to_empty(&mut shell, &mut comp, events);

    // Expected sequence:
    // 0: Moved(w1) (collapsed events 0, 1, 2)
    // 1: Activated(w2)
    // 2: Moved(w2) (collapsed events 3, 4)
    // 3: Activated(w1)
    // 4: Moved(w1)
    assert_eq!(outcomes.len(), 5);
    assert!(matches!(
        outcomes[0],
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved { window, .. }) if window == w1
    ));
    assert!(matches!(
        outcomes[1],
        ShellOutcome::WindowManager(InputResponse::Activated { window, .. }) if window == w2
    ));
    assert!(matches!(
        outcomes[2],
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved { window, .. }) if window == w2
    ));
    assert!(matches!(
        outcomes[3],
        ShellOutcome::WindowManager(InputResponse::Activated { window, .. }) if window == w1
    ));
    assert!(matches!(
        outcomes[4],
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved { window, .. }) if window == w1
    ));
}

#[test]
fn pump_coalescing_is_safe_because_handle_runs_per_event() {
    let mut shell = shell();
    let mut comp = compositor();
    let _window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    // Focus the window.
    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);

    // Run of motions.
    let events = &[moved(251, 251), moved(252, 252), moved(253, 253)];
    let _ = pump_once(&mut shell, &mut comp, &mut MemoryInput::new(events))
        .expect("source does not fault");

    // Observable: pointer position reflects the last sample.
    assert_eq!(shell.router().pointer(), Point::new(253, 253));
}

#[test]
fn motion_is_ignored_and_repaints_only_when_the_hover_changes() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let bar = shell.presenter().bar_window().expect("the bar is painted");
    comp.composite();

    // Motion over the empty desktop (far from the bar). It reaches the
    // session as the desktop's own motion — the bar draws nothing for it.
    let outcomes = pump_once(
        &mut shell,
        &mut comp,
        &mut MemoryInput::new(&[moved(900, 500)]),
    )
    .expect("source does not fault")
    .0;

    assert_eq!(
        outcomes,
        [ShellOutcome::WindowManager(
            InputResponse::DesktopPointerMoved
        )]
    );
    let bar_rect = window_rect(&comp, bar);
    assert!(
        comp.composite().bounds().intersection(&bar_rect).is_empty(),
        "a motion that crosses no control repaints no part of the bar"
    );

    // Motion onto the library button, asked of the layout rather than
    // spelled out: the bar floats clear of the screen edge, so its buttons
    // are nowhere a screen coordinate can name. The pointer now rests on the
    // bar, so the motion is the bar's alone — the window manager is told the
    // pointer left and reports nothing, and nothing is forwarded to a client,
    // because the bar has none. A hover is a pixel-only change, latched on the
    // model rather than reported.
    let onto = centre(shell.session().taskbar().layout(Scale::ONE).library);
    let outcomes = pump_once(
        &mut shell,
        &mut comp,
        &mut MemoryInput::new(&[moved(onto.x, onto.y)]),
    )
    .expect("source does not fault")
    .0;
    assert_eq!(outcomes, [ShellOutcome::Ignored]);

    // The hover changed, so the bar — and only the bar — was repainted.
    assert_eq!(
        shell.presenter().bar_window(),
        Some(bar),
        "the same bar window is reused"
    );
    assert_eq!(
        shell.session().taskbar().library_button().state().pointer,
        PointerState::Hover
    );
    // The button the pointer arrived on is repainted, and the rest of the bar
    // keeps its pixels: a hover costs the control it changed, not the strip.
    let mut damage = comp.composite();
    let button = shell.session().taskbar().layout(Scale::ONE).library;
    assert!(
        damage.bounds().union(&button) == damage.bounds(),
        "the button that took the hover was repainted"
    );
    damage.clip(bar_rect);
    let on_bar: u64 = damage
        .rects()
        .iter()
        .map(|rect| u64::from(rect.width) * u64::from(rect.height))
        .sum();
    let bar_area = u64::from(bar_rect.width) * u64::from(bar_rect.height);
    let button_area = u64::from(button.width) * u64::from(button.height);
    assert!(
        on_bar < bar_area / 8,
        "a hover repaints a control, not the bar: {on_bar} of {bar_area} px"
    );
    assert!(
        on_bar >= button_area,
        "and it does repaint the whole of that control: {on_bar} px"
    );
}

#[test]
fn begin_move_through_the_shell_arms_a_grab_on_the_focused_window() {
    let mut shell = shell();
    let mut comp = compositor();
    opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    shell.handle(moved(250, 250), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert!(shell.begin_move(&comp));
    assert!(shell.router().is_moving());
}

/// A pointer moving a window carries what the frame moves, so its cursor
/// plane goes with the frame; a pointer merely moving does not.
#[test]
fn a_pointer_moving_a_window_carries_it_and_a_free_one_does_not() {
    let mut shell = shell();
    let mut comp = compositor();
    opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    shell.handle(moved(250, 250), &mut comp, 0);
    assert!(
        !shell.pointer_carries(),
        "a pointer moving alone carries nothing"
    );
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert!(shell.begin_move(&comp));
    assert!(shell.pointer_carries(), "the move carries the window");
    shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    assert!(!shell.pointer_carries(), "the release lets it go");
}

#[test]
fn set_icons_installs_a_loaded_set_and_the_bar_still_presents() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut reader = MemoryAssets::default().with("/System/Graphics/Icons/network.svg", VALID_SVG);
    shell.set_icons(load_icon_set(&mut reader, &mut NoFonts));

    shell.present(&mut comp);

    assert!(shell.presenter().bar_window().is_some());
    assert_eq!(comp.window_count(), 1);
}

// ---- desktop shell: the pointer cursor ----

#[test]
fn refresh_cursor_installs_the_pointer_from_the_first_frame() {
    let mut shell = shell();
    let mut comp = compositor();

    assert!(
        comp.cursor_bounds().is_none(),
        "no pointer is shown before the shell installs one"
    );

    shell.refresh_cursor(&mut comp);

    assert!(
        comp.cursor_bounds().is_some(),
        "the shell installs a pointer cursor so the desktop shows one"
    );
    assert_eq!(
        shell.cursor().kind(),
        CursorKind::Arrow,
        "the plain arrow shows over the empty desktop"
    );
}

/// Following the device to where it starts places the seat and the cursor
/// there without routing a motion, so the first frame's cursor is where the
/// device resolves its first motion from rather than at the origin.
#[test]
fn the_seat_follows_the_device_to_its_starting_point_unrouted() {
    let mut shell = shell();
    let mut comp = compositor();
    let start = Point::new(960, 540);
    assert_ne!(
        shell.router().pointer(),
        start,
        "a fresh seat starts elsewhere"
    );

    shell.track_pointer(start, &mut comp);
    shell.refresh_cursor(&mut comp);

    assert_eq!(shell.router().pointer(), start);
    let cursor = comp.cursor_bounds().expect("the pointer is shown");
    assert!(
        cursor.contains(start),
        "{cursor:?} is drawn away from the pointer at {start:?}"
    );
    assert!(
        !cursor.contains(Point::ORIGIN),
        "the cursor is still at the origin"
    );
}

#[test]
fn the_pointer_tracks_motion() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.refresh_cursor(&mut comp);
    let before = comp.cursor_bounds().expect("the pointer is shown");

    shell.handle(moved(300, 400), &mut comp, 0);

    let after = comp.cursor_bounds().expect("the pointer is still shown");
    assert_eq!(shell.router().pointer(), Point::new(300, 400));
    assert_eq!(
        (after.left() - before.left(), after.top() - before.top()),
        (300, 400),
        "the cursor hotspot moved with the pointer"
    );
}

#[test]
fn the_pointer_shape_follows_the_window_under_it() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    assert!(comp.set_window_cursor(window, tairix_wm::CursorHint::Shape(CursorKind::Text)));

    shell.handle(moved(250, 250), &mut comp, 0);
    assert_eq!(
        shell.cursor().kind(),
        CursorKind::Text,
        "over the window the pointer takes the window's cursor hint"
    );

    shell.handle(moved(900, 500), &mut comp, 0);
    assert_eq!(
        shell.cursor().kind(),
        CursorKind::Arrow,
        "back over the desktop it is the plain arrow"
    );
}

#[test]
fn set_cursors_offers_the_loaded_sets_beside_the_builtin_one() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.refresh_cursor(&mut comp);
    let mut reader = MemoryAssets::default().with(
        "/System/Graphics/Cursors/High Visibility/cursor.arrow.svg",
        VALID_SVG,
    );
    let theme = cursors_from(&mut reader);

    shell.set_cursors(alloc::vec![(test_set(), theme)], &mut comp);

    // A store set is a *choice*, not a replacement: the built-in stays
    // registered and active until the document asks for another.
    assert_eq!(shell.cursor().registry().len(), 2);
    assert_eq!(
        shell.cursor().registry().active_id(),
        CursorSetId::builtin()
    );
    assert!(shell.cursor().registry().get(test_set()).is_some());
    assert!(
        comp.cursor_bounds().is_some(),
        "installing the sets re-renders the pointer rather than blanking it"
    );
}

#[test]
fn the_cursor_look_follows_the_document_and_falls_back_to_the_builtin() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.refresh_cursor(&mut comp);
    let mut reader = MemoryAssets::default().with(
        "/System/Graphics/Cursors/High Visibility/cursor.arrow.svg",
        VALID_SVG,
    );
    let theme = cursors_from(&mut reader);
    shell.set_cursors(alloc::vec![(test_set(), theme)], &mut comp);
    let native = comp.cursor_bounds().expect("a pointer is shown").width;

    assert!(shell.set_cursor_look(test_set(), CursorSize::Larger, false, &mut comp));
    assert_eq!(shell.cursor().registry().active_id(), test_set());
    assert_eq!(
        comp.cursor_bounds().expect("a pointer is shown").width,
        native * 2,
        "the chosen size reaches the pixels"
    );

    // A stored choice outlives the image that shipped it: a set this seat
    // does not hold leaves a pointer drawn from the built-in artwork rather
    // than none at all.
    let gone = CursorSetId::new("Gone Away").expect("a legal set name");
    assert!(shell.set_cursor_look(gone, CursorSize::Normal, false, &mut comp));
    assert_eq!(
        shell.cursor().registry().active_id(),
        CursorSetId::builtin()
    );
    assert_eq!(
        comp.cursor_bounds().expect("a pointer is shown").width,
        native
    );
}

#[test]
fn set_scale_rescales_the_bar_transparently_and_is_idempotent() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let bar = shell
        .presenter()
        .bar_window()
        .expect("the bar is presented");
    let unscaled = comp.window(bar).expect("bar window").client_size().1;

    // Switching the desktop density drives the compositor (the single source
    // of truth) and re-lays the bar in place, transparent to the taskbar.
    let doubled = Scale::from_percent(200).expect("200% is in range");
    assert!(
        shell.set_scale(doubled, &mut comp),
        "a new output scale changes the desktop"
    );
    assert_eq!(comp.scale(), doubled, "the compositor owns the new density");
    let scaled = comp
        .window(bar)
        .expect("the bar window is reused")
        .client_size()
        .1;
    assert_eq!(scaled, unscaled * 2, "the bar re-laid at the new density");

    // An app reads its window's density here; it never sets it.
    assert_eq!(comp.window_scale(bar), Some(doubled));

    // Setting the scale already in effect re-presents nothing.
    assert!(!shell.set_scale(doubled, &mut comp));
}

#[test]
fn teardown_removes_the_presented_windows() {
    let mut shell = shell();
    let mut comp = compositor();
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    // Move onto the library button and press.
    shell.handle(moved(24, 1060), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    shell.present(&mut comp);
    assert_eq!(comp.window_count(), 2, "bar and popup present");

    shell.teardown(&mut comp);

    assert_eq!(comp.window_count(), 0);
    assert!(shell.presenter().bar_window().is_none());
    assert!(shell.presenter().popup_window().is_none());
}

// ---- running-task list ↔ window stack ----

/// A small opaque application content surface for an opened window.
fn app_surface() -> Surface {
    Surface::filled(320, 240, Color::rgb(40, 160, 90).premultiply()).expect("surface allocates")
}

/// The centre of the application slot at `index` on the bar laid out at
/// 100%.
fn slot_point(shell: &DesktopShell, index: usize) -> Point {
    let slot = shell
        .session()
        .taskbar()
        .layout(Scale::ONE)
        .apps
        .get(index)
        .copied()
        .expect("the application has a slot");
    assert!(!slot.is_empty(), "the application slot has a region");
    Point::new(slot.left() + 1, slot.top() + 1)
}

#[test]
fn open_window_lists_focuses_and_presents() {
    let mut shell = shell();
    let mut comp = compositor();

    let window = shell
        .open_window(&mut comp, Point::new(300, 200), app_surface(), "Editor")
        .expect("a fresh task id is available");

    // The window is on screen and focused; the bar lists it as the focused task.
    assert!(comp.window(window).is_some());
    assert_eq!(shell.router().focused(), Some(window));
    let task = shell
        .tasks()
        .task_for(window)
        .expect("the window is tracked");
    assert_eq!(shell.session().taskbar().tasks().len(), 1);
    assert_eq!(shell.session().taskbar().tasks().focused(), Some(task));
    // Opening re-presents the bar, so both the app window and the bar exist.
    assert!(shell.presenter().bar_window().is_some());
    assert_eq!(comp.window_count(), 2);
}

/// A window lent to the menu chain takes the keyboard while it stands there
/// and hands it back to the window that held it once it is let go; moving
/// the lend moves the window and nothing else.
#[test]
fn a_window_lent_to_the_chain_hands_the_keyboard_back_when_let_go() {
    let mut shell = shell();
    let mut comp = compositor();
    let lent = shell
        .open_window(&mut comp, Point::new(500, 200), app_surface(), "Info")
        .expect("opens");
    let held = shell
        .open_window(&mut comp, Point::new(300, 200), app_surface(), "Calc")
        .expect("opens");
    assert_eq!(
        shell.router().focused(),
        Some(held),
        "the newest holds the keyboard"
    );
    shell.lend_to_chain(&mut comp, Some((lent, Point::new(40, 50))));
    assert_eq!(shell.router().focused(), Some(lent));
    assert!(comp.window(lent).is_some_and(tairix_wm::Window::is_visible));
    shell.lend_to_chain(&mut comp, Some((lent, Point::new(60, 70))));
    assert_eq!(
        comp.window(lent)
            .map(|window| Point::new(window.bounds().left(), window.bounds().top())),
        Some(Point::new(60, 70))
    );
    shell.lend_to_chain(&mut comp, None);
    assert!(comp.window(lent).is_some_and(|window| !window.is_visible()));
    assert_eq!(
        shell.router().focused(),
        Some(held),
        "the keyboard went back where the lend took it from"
    );

    shell.lend_to_chain(&mut comp, Some((lent, Point::new(40, 50))));
    assert!(shell.close_window(&mut comp, held));
    shell.lend_to_chain(&mut comp, None);
    assert_eq!(
        shell.router().focused(),
        None,
        "with that window gone nothing keeps the keyboard"
    );
}

#[test]
fn close_window_removes_the_task_and_unfocuses() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = shell
        .open_window(&mut comp, Point::new(300, 200), app_surface(), "Editor")
        .expect("opens");

    assert!(shell.close_window(&mut comp, window));

    assert!(comp.window(window).is_none(), "the window is gone");
    assert!(shell.tasks().is_empty(), "the bridge forgot it");
    assert!(shell.session().taskbar().tasks().is_empty());
    assert_eq!(shell.router().focused(), None, "focus was dropped");
    // Closing an already-closed window changes nothing.
    assert!(!shell.close_window(&mut comp, window));
}

/// The activation state of `window`'s decoration frame.
fn activation(comp: &Compositor, window: WindowId) -> WindowActivationState {
    comp.window_frame(window)
        .expect("the window is decorated")
        .furniture()
        .activation
}

/// Open and decorate a served application window, exactly as
/// `ShellWindowHost::window_opened` does in the live serve loop: the shell
/// opens the bare window, then the window manager dresses it with frame
/// furniture.
fn open_app(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    origin: Point,
    title: &str,
) -> WindowId {
    let window = shell
        .open_window(comp, origin, app_surface(), title)
        .expect("opens");
    assert!(
        shell.decorate_window(comp, window, title, false),
        "a served application window is decorated"
    );
    window
}

#[test]
fn open_window_decorates_the_window_with_a_titled_frame() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");

    // The window manager owns the frame; the channel title labels its title bar.
    let frame = comp.window_frame(window).expect("the window is decorated");
    assert_eq!(frame.title_bar().title(), "Editor");
    let furniture = frame.furniture();
    assert!(furniture.movable, "the title bar can move the window");
    assert!(
        !furniture.resizable,
        "the default app presents a fixed-size window"
    );
    // Freshly opened and focused, so its frame shows active.
    assert_eq!(furniture.activation, WindowActivationState::Active);

    // The decoration reserves a band *around* the content: the outer bounds
    // grow, the client insets, and the client never covers the furniture.
    let client = comp.window_client_rect(window).expect("client");
    let outer = comp.window(window).expect("live").bounds();
    assert!(
        outer.width > client.width && outer.height > client.height,
        "the reserved frame band grows the outer bounds"
    );
    assert_eq!(
        (client.width, client.height),
        (app_surface().width(), app_surface().height()),
        "the client keeps the app's requested content size"
    );
}

#[test]
fn the_active_frame_follows_the_focused_window() {
    let mut shell = shell();
    let mut comp = compositor();
    let first = open_app(&mut shell, &mut comp, Point::new(100, 100), "First");
    let second = open_app(&mut shell, &mut comp, Point::new(900, 100), "Second");

    // The most-recently opened window holds focus and shows the active frame;
    // the other is inactive. Exactly one active frame at a time.
    assert_eq!(activation(&comp, second), WindowActivationState::Active);
    assert_eq!(activation(&comp, first), WindowActivationState::Inactive);

    // A direct click on the first window's content moves focus, and the active
    // frame follows it.
    shell.handle(moved(150, 150), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(shell.router().focused(), Some(first));
    assert_eq!(activation(&comp, first), WindowActivationState::Active);
    assert_eq!(activation(&comp, second), WindowActivationState::Inactive);
}

/// The reported defect: every frame was made active and only the one last
/// activated was ever put out, so an alert or a dialog opened without the
/// keyboard — or behind a seat held elsewhere — wore the look of the window
/// being worked in beside the window that was.
#[test]
fn a_window_opened_without_the_focus_wears_an_inactive_frame() {
    let mut shell = shell();
    let mut comp = compositor();
    let a = open_app(&mut shell, &mut comp, Point::new(100, 100), "A");
    let b = open_app(&mut shell, &mut comp, Point::new(900, 100), "B");
    assert_eq!(shell.router().focused(), Some(b));

    let waiting = shell
        .open_alert_window(
            &mut comp,
            Some(a),
            app_surface(),
            "Waiting",
            (0, false, false),
        )
        .expect("opens");
    assert_eq!(activation(&comp, waiting), WindowActivationState::Inactive);
    assert_eq!(activation(&comp, b), WindowActivationState::Active);

    let behind = shell
        .open_alert_window(&mut comp, Some(b), app_surface(), "Behind", (0, true, true))
        .expect("opens");
    assert_eq!(activation(&comp, behind), WindowActivationState::Inactive);
    assert_eq!(activation(&comp, b), WindowActivationState::Active);
}

/// A focus change reaches the shadows too: the window that took the focus is
/// owed a lift and the one that lost it a rest, eased from the next frame.
#[test]
fn moving_the_focus_eases_the_windows_shadows() {
    let mut shell = shell();
    let mut comp = compositor();
    let _a = open_app(&mut shell, &mut comp, Point::new(100, 100), "A");
    let _b = open_app(&mut shell, &mut comp, Point::new(900, 100), "B");
    let settled = 10_000_000_000;
    comp.step_elevations(0);
    comp.step_elevations(settled);
    assert_eq!(comp.next_elevation_frame_in(settled), None);

    shell.handle(moved(150, 150), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(
        comp.next_elevation_frame_in(settled),
        Some(0),
        "the change of focus owes the shadows a step"
    );
}

#[test]
fn minimizing_or_closing_the_focused_window_leaves_no_active_frame() {
    let mut shell = shell();
    let mut comp = compositor();
    let a = open_app(&mut shell, &mut comp, Point::new(100, 100), "A");
    let b = open_app(&mut shell, &mut comp, Point::new(900, 100), "B");

    // Minimizing the focused window drops focus and deactivates its frame; no
    // other window becomes active.
    assert!(shell.minimize_window(&mut comp, b));
    assert_eq!(shell.router().focused(), None);
    assert_eq!(activation(&comp, b), WindowActivationState::Inactive);
    assert_eq!(activation(&comp, a), WindowActivationState::Inactive);

    // Focusing then closing a window likewise leaves no active frame.
    shell.handle(moved(150, 150), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(activation(&comp, a), WindowActivationState::Active);
    assert!(shell.close_window(&mut comp, a));
    assert_eq!(shell.router().focused(), None);
    assert_eq!(activation(&comp, b), WindowActivationState::Inactive);
}

#[test]
fn a_minimised_window_comes_back_by_being_chosen_in_the_picker() {
    // A slot is an application, so clicking it never minimises. The title
    // bar's control minimises and the picker's cell brings it back.
    let mut shell = shell();
    let mut comp = compositor();
    let window = shell
        .open_window(&mut comp, Point::new(300, 200), app_surface(), "Editor")
        .expect("opens");
    let task = shell.tasks().task_for(window).expect("tracked");
    shell.set_apps(
        &mut comp,
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(2), "Editor", IconKind::AppBundle)
                .with_windows(vec![task]),
        ],
    );
    let at = slot_point(&shell, 0);

    assert!(shell.minimize_window(&mut comp, window));
    assert!(!comp.window(window).expect("still tracked").is_visible());
    assert_eq!(shell.router().focused(), None);
    assert!(shell.session().taskbar().tasks().is_minimised(task));

    // A click on the slot raises rather than toggling: the window comes
    // back and no press can put it away again.
    shell.handle(moved(at.x, at.y), &mut comp, 0);
    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Taskbar(TaskbarResponse::AppRaise { app: 0 })
    );
    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Taskbar(TaskbarResponse::AppRaise { app: 0 }),
        "a second click is still a raise, never a minimise"
    );

    // Raising it — what a chosen picker cell asks the session for — shows,
    // raises, and focuses it.
    assert!(shell.raise_window(&mut comp, window));
    assert!(comp.window(window).expect("tracked").is_visible());
    assert_eq!(shell.router().focused(), Some(window));
    assert!(!shell.session().taskbar().tasks().is_minimised(task));
}

#[test]
fn a_lone_minimised_window_is_recovered_through_its_own_picker() {
    // The reported defect: with one window, minimised, the slot's picker
    // needed two windows to open at all — and an app whose declared click
    // opens a *new* window could not raise the hidden one either. The whole
    // route back, driven end to end.
    let mut shell = shell();
    let mut comp = compositor();
    let window = shell
        .open_window(&mut comp, Point::new(300, 200), app_surface(), "Editor")
        .expect("opens");
    let task = shell.tasks().task_for(window).expect("tracked");
    shell.set_apps(
        &mut comp,
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(3), "Editor", IconKind::AppBundle)
                .with_windows(vec![task]),
        ],
    );
    assert!(shell.minimize_window(&mut comp, window));
    assert!(shell.session().taskbar().tasks().is_minimised(task));

    // Resting on the slot now opens a picker, which a lone *visible* window
    // would not have.
    let at = app_slot_point(&shell, 0);
    shell.handle(moved(at.x, at.y), &mut comp, 0);
    shell.tick_taskbar(&mut comp, PICKER_OPEN_DELAY_NS);
    assert!(
        shell.session().taskbar().picker().is_open(),
        "a minimised sole window has something to recover, so it has a picker"
    );

    // Its one cell says the window is minimised...
    let entries = shell.session().taskbar().picker().entries();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].is_minimised());

    // ...and choosing it shows, raises and focuses the window.
    let layout = shell
        .session()
        .taskbar()
        .picker_layout(Scale::ONE)
        .expect("open");
    let cell = centre(layout.cells[0]);
    shell.handle(moved(cell.x, cell.y), &mut comp, 0);
    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Taskbar(TaskbarResponse::WindowChosen { id: task })
    );
    assert!(comp.window(window).expect("tracked").is_visible());
    assert_eq!(shell.router().focused(), Some(window));
    assert!(!shell.session().taskbar().tasks().is_minimised(task));
    assert!(!shell.session().taskbar().picker().is_open());
}

#[test]
fn clicking_a_window_directly_moves_the_bar_highlight() {
    let mut shell = shell();
    let mut comp = compositor();
    let first = shell
        .open_window(&mut comp, Point::new(100, 100), app_surface(), "First")
        .expect("opens");
    let second = shell
        .open_window(&mut comp, Point::new(900, 100), app_surface(), "Second")
        .expect("opens");
    let first_task = shell.tasks().task_for(first).expect("tracked");

    // The second window is focused; clicking the first window directly moves
    // both the window manager's focus and the bar's highlight to it.
    shell.handle(moved(150, 150), &mut comp, 0);
    let outcome = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert!(matches!(
        outcome,
        ShellOutcome::WindowManager(InputResponse::Activated { window, .. }) if window == first
    ));
    assert_eq!(shell.router().focused(), Some(first));
    assert_eq!(
        shell.session().taskbar().tasks().focused(),
        Some(first_task),
        "the bar highlight followed the direct click"
    );
    let _ = second;
}

#[test]
fn pressing_the_desktop_clears_the_bar_highlight() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = shell
        .open_window(&mut comp, Point::new(300, 200), app_surface(), "Editor")
        .expect("opens");
    assert!(shell.session().taskbar().tasks().focused().is_some());

    // A press on empty desktop drops window-manager focus and clears the
    // highlight, leaving the task listed.
    shell.handle(moved(700, 400), &mut comp, 0);
    let outcome = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(
        outcome,
        ShellOutcome::WindowManager(InputResponse::DesktopPressed)
    );
    assert_eq!(shell.session().taskbar().tasks().focused(), None);
    assert!(
        shell.tasks().task_for(window).is_some(),
        "the task is still listed"
    );
}

#[test]
fn the_bridge_maps_windows_to_tasks_both_ways() {
    let mut bridge = TaskBridge::new();
    let mut comp = compositor();
    let mut router = SessionInputRouter::new();
    let mut session = session();

    let window = bridge
        .open(
            &mut comp,
            &mut router,
            session.taskbar_mut(),
            Point::new(10, 10),
            app_surface(),
            "App",
        )
        .expect("opens");
    let task = bridge.task_for(window).expect("tracked");
    assert_eq!(bridge.window_for(task), Some(window));
    assert_eq!(bridge.len(), 1);
}

#[test]
fn raising_an_unknown_task_changes_nothing() {
    let bridge = TaskBridge::new();
    let mut comp = compositor();
    let mut router = SessionInputRouter::new();
    assert!(!bridge.raise(&mut comp, &mut router, TaskId(999)));
    assert_eq!(router.focused(), None);
}

#[test]
fn syncing_focus_to_an_untracked_window_leaves_the_highlight() {
    let mut bridge = TaskBridge::new();
    let mut comp = compositor();
    let mut router = SessionInputRouter::new();
    let mut session = session();
    let tracked = bridge
        .open(
            &mut comp,
            &mut router,
            session.taskbar_mut(),
            Point::new(10, 10),
            app_surface(),
            "App",
        )
        .expect("opens");
    let task = bridge.task_for(tracked).expect("tracked");
    assert_eq!(session.taskbar().tasks().focused(), Some(task));

    // A window the bridge never tracked (the bar's own surface, say) does not
    // disturb the highlighted task.
    let stranger = opaque_window(&mut comp, Point::new(500, 500), 100, 100);
    bridge.sync_focus(session.taskbar_mut(), Some(stranger));
    assert_eq!(session.taskbar().tasks().focused(), Some(task));

    // Clearing focus (a desktop press) does drop it.
    bridge.sync_focus(session.taskbar_mut(), None);
    assert_eq!(session.taskbar().tasks().focused(), None);
}

/// The AW3 QEMU vertical's full click-through, replayed on the host with
/// the production shell construction and the ramfb console geometry:
/// start button (menu opens) → "Files" row (launch) → the served
/// window (activate) → start button (menu reopens) → the appearance
/// toggle (theme switches) → the window again (activate). Each staged
/// outcome must appear exactly as the vertical's marker chain assumes,
/// so a routing regression fails here in milliseconds, never as a QEMU
/// timeout.
#[test]
#[allow(clippy::too_many_lines)] // One linear replay of the whole staged click-through.
fn aw3_click_through_produces_the_staged_outcomes() {
    const WIDTH: u32 = 1024;
    const HEIGHT: u32 = 768;
    let mut shell = shell_for(TaskbarConfig::bottom_bar(WIDTH, HEIGHT));
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(catalog(&[("files", "Files", LibraryCategory::Office)]));
    let mode = DisplayMode {
        width_px: WIDTH,
        height_px: HEIGHT,
        stride_bytes: WIDTH * 4,
        format: DisplayFormat::Rgba8888,
    };
    let mut comp = Compositor::new(
        mode,
        Theme::dark(),
        test_chrome_cache(),
        test_frost_cache(),
        test_pressure(),
    )
    .expect("compositor");

    let centre = |rect: tairix_wm::Rect| -> Point {
        assert!(!rect.is_empty());
        rect.center()
    };
    let start = centre(shell.session().taskbar().layout(Scale::ONE).library);

    let click = |shell: &mut DesktopShell, comp: &mut Compositor, at: Point| -> Vec<ShellOutcome> {
        vec![
            shell.handle(moved(at.x, at.y), comp, 0),
            shell.handle(PRIMARY_PRESS, comp, 0),
            shell.handle(
                InputEvent::PointerReleased {
                    button: PointerButton::Primary,
                },
                comp,
                0,
            ),
        ]
    };

    // Library button: the popup opens.
    let outcomes = click(&mut shell, &mut comp, start);
    assert!(
        outcomes.contains(&ShellOutcome::Taskbar(TaskbarResponse::OpenLibrary)),
        "library click must open the popup, got {outcomes:?}"
    );

    // The "Files" tile: the launcher fires and the popup closes.
    let files = library_program_at(&shell, "Files");
    let outcomes = click(&mut shell, &mut comp, files);
    assert!(
        outcomes.iter().any(|o| matches!(
            o,
            ShellOutcome::Taskbar(TaskbarResponse::LibraryLaunch { entry }) if entry.as_str() == "os.tairix.files"
        )),
        "a click on the Files tile must launch, got {outcomes:?}"
    );
    assert!(!shell.session().taskbar().library().is_open());

    // The spawned app's window opens exactly as the production serve
    // path opens it: through the shell (composited window + taskbar
    // task + running-task bookkeeping), at the session's cascade
    // origin, sized as the shipped file manager sizes itself.
    let origin = Point::new(
        crate::windows::CASCADE_ORIGIN,
        crate::windows::CASCADE_ORIGIN,
    );
    let surface =
        Surface::filled(480, 320, Color::rgb(0x20, 0x20, 0x24).premultiply()).expect("surface");
    let window = shell
        .open_window(&mut comp, origin, surface, "Files")
        .expect("the served window opens");
    // The window manager decorates the served window, exactly as
    // `ShellWindowHost::window_opened` does in the live serve loop — the app
    // itself draws no chrome.
    assert!(shell.decorate_window(&mut comp, window, "Files", false));
    assert_eq!(
        comp.window_frame(window)
            .expect("the presented window is decorated")
            .title_bar()
            .title(),
        "Files"
    );
    let in_window = Point::new(origin.x + 240, origin.y + 160);

    // Clicking the window activates it (the session delivers Focus +
    // Pressed app-ward — the vertical's second and third witnesses).
    let outcomes = click(&mut shell, &mut comp, in_window);
    assert!(
        outcomes.iter().any(|o| matches!(
            o,
            ShellOutcome::WindowManager(InputResponse::Activated { window: w, .. }) if *w == window
        )),
        "window click must activate the window, got {outcomes:?}"
    );

    // Clicking the library button again reopens the popup.
    let outcomes = click(&mut shell, &mut comp, start);
    assert!(
        outcomes.contains(&ShellOutcome::Taskbar(TaskbarResponse::OpenLibrary)),
        "second library click must reopen the popup, got {outcomes:?}"
    );

    // A click away — on the window, clear of the popup — dismisses it.
    let away = Point::new(origin.x + 240, origin.y + 20);
    assert!(!shell
        .session()
        .taskbar()
        .library_layout(Scale::ONE)
        .panel
        .contains(away));
    let outcomes = click(&mut shell, &mut comp, away);
    assert!(
        outcomes.contains(&ShellOutcome::Taskbar(TaskbarResponse::LibraryDismissed)),
        "click away must dismiss the popup, got {outcomes:?}"
    );
    assert!(!shell.session().taskbar().library().is_open());

    // The window once more: activated again.
    let outcomes = click(&mut shell, &mut comp, in_window);
    assert!(
        outcomes.iter().any(|o| matches!(
            o,
            ShellOutcome::WindowManager(InputResponse::Activated { window: w, .. }) if *w == window
        )),
        "post-dismiss window click must activate the window, got {outcomes:?}"
    );
}

// --- The trusted file picker (plans/APPWIN.md AW5, CU6) -----------------

use crate::picker::{
    picker_origin, OwnPick, PickAccess, PickAsk, PickEnd, PickId, PickSources, PickStep,
    PickerSlot, Requester, SessionPicker, Typing, PICKER_ORIGIN, PICKS_MAX,
};
use tairix_abi::input::{KeyInput, KeyValue, Modifiers, NamedKeyCode, PhysicalKey};
use tairix_abi::window_ipc::{DocumentName, PickPurpose, SaveFormat, SaveFormats};
use tairix_browse::render::listing_top;
use tairix_browse::ViewMode;
use tairix_browse::{DirectorySource, Entry, EntryChange, Listing, WatchUpdate};

/// An in-memory directory tree keyed by the joined component path, the
/// picker's stand-in for the session-authority VFS listing.
struct TreeSource {
    dirs: alloc::collections::BTreeMap<String, Vec<Entry>>,
}

impl TreeSource {
    /// `/` holding `Docs/` (with `notes.txt`) and the file `readme.md`.
    fn fixture() -> Self {
        let mut dirs = alloc::collections::BTreeMap::new();
        dirs.insert(
            String::new(),
            vec![Entry::directory("Docs"), Entry::file("readme.md")],
        );
        dirs.insert(String::from("Docs"), vec![Entry::file("notes.txt")]);
        Self { dirs }
    }
}

impl DirectorySource for TreeSource {
    fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
        let key = components.join("/");
        self.dirs
            .get(&key)
            .cloned()
            .map(Listing::Ready)
            .ok_or(Errno::NotFound)
    }
}

/// A point on the program the open launcher lists as `label` — its tile's
/// picture, or anywhere on its row — where a click opens it.
fn library_program_at(shell: &DesktopShell, label: &str) -> Point {
    let bar = shell.session().taskbar();
    let layout = bar.library_layout(Scale::ONE);
    let at = bar
        .library()
        .sections()
        .iter()
        .enumerate()
        .find_map(|(section, listed)| {
            let item = listed.items.iter().position(|item| item.name == label)?;
            Some(ItemAt { section, item })
        })
        .expect("the program is listed");
    let shown = layout.item_rect(at).expect("the program is shown");
    if layout.sections[at.section].kind.is_list() {
        return centre(shown);
    }
    centre(
        layout
            .tile
            .core_rect(shown, Scale::ONE, bar.theme())
            .expect("the tile has a picture"),
    )
}

/// The geometry a chain on `comp` is placed against, over `theme`.
///
/// The caller clones the session's floating ground into `theme`, so the chain
/// holds no borrow of the shell across the events it drives next.
pub(crate) fn chain_geometry_over<'t>(comp: &Compositor, theme: &'t Theme) -> ChainGeometry<'t> {
    ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme,
        epoch: comp.chrome_epoch(),
    }
}

/// Open and draw the chain a bar `request` asks for, as `open_bar_menu` does,
/// returning it with the centre of its row labelled `label`.
pub(crate) fn open_bar_chain(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    request: tairix_taskbar::MenuRequest,
    label: &str,
    geom: &ChainGeometry<'_>,
) -> (MenuChain, Point) {
    let row = request
        .model
        .rows()
        .iter()
        .position(|row| row.drawn().label() == label)
        .expect("labelled row");
    let mut chain = MenuChain::new();
    chain
        .open(
            ChainOwner::Bar(request.subject),
            request.model,
            request.placement,
            geom,
        )
        .expect("the bar's model opens");
    assert!(
        shell.present_menu_chain(comp, &mut chain, None),
        "a plate drawn"
    );
    let at = centre(chain.row_rect(0, row, geom).expect("the row lays out"));
    (chain, at)
}

/// Drive one of the bar's own menus end to end: open the chain the bar asked
/// for, click the row labelled `label`, and answer the chosen row back through
/// the bar.
///
/// The whole round trip the session's serve loop drives, minus its own
/// plumbing: the bar hands over a model and an anchor, the chain places, draws
/// and grabs, and the bar reads the chosen row back into the typed response the
/// embedder carries out.
fn choose_bar_menu_row(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    request: tairix_taskbar::MenuRequest,
    label: &str,
) -> Option<TaskbarResponse> {
    let theme = shell.session().floating_theme().clone();
    let geom = chain_geometry_over(comp, &theme);
    let subject = request.subject.clone();
    let (mut chain, at) = open_bar_chain(shell, comp, request, label, &geom);
    chain.handle(&moved(at.x, at.y), at, &geom, 0);
    chain.handle(&PRIMARY_PRESS, at, &geom, 0);
    let acted = chain.handle(&PRIMARY_RELEASE, at, &geom, 0);
    assert_eq!(acted, ChainAction::Closed, "the chosen row ends the chain");
    let answers = chain.take_answers();
    assert_eq!(answers.len(), 1, "exactly one answer per chain");
    let (owner, outcome) = answers.into_iter().next().expect("one answer");
    assert_eq!(owner, ChainOwner::Bar(subject.clone()));
    let ChainAnswer::Ended(ChainOutcome::Chosen(item)) = outcome else {
        panic!("expected a chosen row, got {outcome:?}");
    };
    let scale = comp.scale();
    shell
        .session_mut()
        .taskbar_mut()
        .menu_chosen(&subject, item, 0, scale)
}

/// A source refusing every listing, standing in for a session whose
/// filesystem reach was stripped.
struct RefusingSource;

impl DirectorySource for RefusingSource {
    fn list(&mut self, _components: &[String]) -> Result<Listing, Errno> {
        Err(Errno::PermissionDenied)
    }
}

/// A headless desktop for the session's own trusted windows: a shell over a
/// bottom taskbar and a compositor at a small fixed mode.
pub(crate) fn headless_desktop() -> (DesktopShell, Compositor) {
    let shell = shell_for(TaskbarConfig::bottom_bar(640, 480));
    let mode = DisplayMode {
        width_px: 640,
        height_px: 480,
        stride_bytes: 640 * 4,
        format: DisplayFormat::Rgba8888,
    };
    let compositor = Compositor::new(
        mode,
        shell.session().active_theme().clone(),
        test_chrome_cache(),
        test_frost_cache(),
        test_pressure(),
    )
    .expect("compositor builds");
    (shell, compositor)
}

fn pressed(key: KeyValue) -> KeyInput {
    KeyInput::Pressed {
        key: Some(key),
        modifiers: Modifiers::default(),
        physical: PhysicalKey::A,
    }
}

/// A pick choosing a file to open.
const OPEN: PickPurpose = PickPurpose::Open;

/// What window `window_id` of the viewer, which holds the front, asks a pick
/// of `purpose` with.
fn ask(window_id: u64, purpose: &PickPurpose) -> PickAsk<'_> {
    PickAsk {
        window_id,
        held: None,
        speaker: "view",
        purpose,
        focus: true,
    }
}

/// A present carrying `picker`'s picks once their choosing input has armed,
/// counting each announcement in `count`.
fn presented<S: DirectorySource, F: PickSources<S>>(
    picker: &mut SessionPicker<S, F>,
    count: &mut usize,
) {
    picker.stamp(0);
    picker.report_newly_shown(ALERT_ARM_NS, true, || *count += 1);
}

/// A key `record` on pick `pick`, once its choosing keys have armed.
fn key<S: DirectorySource, F: PickSources<S>>(
    picker: &mut SessionPicker<S, F>,
    pick: PickId,
    record: &KeyInput,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) -> Option<PickStep> {
    picker.stamp(0);
    picker.handle_key(pick, record, ALERT_ARM_NS, shell, comp)
}

/// A primary click at `local` on pick `pick`, once its clicks have armed.
fn tap<S: DirectorySource, F: PickSources<S>>(
    picker: &mut SessionPicker<S, F>,
    pick: PickId,
    local: Point,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) -> Option<PickStep> {
    picker.stamp(0);
    picker.handle_click(pick, local, ALERT_ARM_NS, shell, comp)
}

/// Follow `update` on pick `pick`, every other open pick hearing nothing.
fn follow_one<S: DirectorySource, F: PickSources<S>>(
    picker: &mut SessionPicker<S, F>,
    (pick, update): (PickId, WatchUpdate),
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) {
    let mut update = Some(update);
    picker.follow_each(
        |open| {
            if open == pick {
                update.take().unwrap_or_default()
            } else {
                WatchUpdate::Quiet
            }
        },
        shell,
        comp,
    );
}

/// Where a picker of its own in cascade slot `slot` stands: its slot's
/// origin, kept on the work area.
fn slot_origin(shell: &DesktopShell, comp: &Compositor, wm: WindowId, slot: usize) -> Point {
    let bounds = comp.window(wm).expect("live").bounds();
    let at = picker_origin(slot, comp.scale());
    Rect::new(at.x, at.y, bounds.width, bounds.height)
        .clamped_onto(shell.work_area(comp))
        .origin
}

/// A pick choosing where to save, offering `name`, under any name.
fn save_as(name: &str) -> PickPurpose {
    save_held(name, &SaveFormats::ANY)
}

/// A pick choosing where to save, offering `name`, in `formats`.
fn save_held(name: &str, formats: &SaveFormats) -> PickPurpose {
    PickPurpose::Save {
        suggested: DocumentName::new(name).expect("a valid name"),
        formats: *formats,
    }
}

/// A format of RISC OS file type `filetype`, or of none, named by
/// `extensions`.
fn save_format(filetype: Option<u16>, extensions: &[&str]) -> SaveFormat {
    let mut format = SaveFormat::new(filetype.and_then(tairix_abi::fs::Filetype::new));
    for extension in extensions {
        format.push_extension(extension).expect("an extension");
    }
    format
}

/// `formats` offered in order, the one at `current` the document's.
fn offering(formats: &[SaveFormat], current: usize) -> SaveFormats {
    let mut offered = SaveFormats::ANY;
    for (at, format) in formats.iter().enumerate() {
        offered.push(*format, at == current).expect("a format");
    }
    offered
}

/// A picture offered as a PNG or a JPEG, the PNG current.
fn png_or_jpeg() -> SaveFormats {
    offering(
        &[
            save_format(Some(0xB60), &[".png"]),
            save_format(Some(0xC85), &[".jpg"]),
        ],
        0,
    )
}

/// How far below the picker window's top its listing's first row begins.
fn picker_rows_top(theme: &Theme) -> u32 {
    listing_top(
        ViewMode::List,
        Scale::ONE,
        theme,
        crate::picker::PICKER_TOOLBAR,
    )
}

/// The path an open pick asked to be opened for reading.
fn asked_path(step: Option<PickStep>) -> String {
    match step {
        Some(PickStep::Open {
            path,
            access: PickAccess::Read,
            ..
        }) => path,
        other => panic!("expected an open to be asked for, got {other:?}"),
    }
}

/// The serial, path and access a pick asked to be opened with.
fn asked(step: Option<PickStep>) -> (u64, String, PickAccess) {
    match step {
        Some(PickStep::Open {
            serial,
            path,
            access,
            ..
        }) => (serial, path, access),
        other => panic!("expected an open to be asked for, got {other:?}"),
    }
}

/// The title the taskbar lists window `wm` under.
fn task_title(shell: &DesktopShell, wm: WindowId) -> String {
    let task = shell.tasks().task_for(wm).expect("a task");
    shell
        .session()
        .taskbar()
        .tasks()
        .entries()
        .iter()
        .find(|entry| entry.id == task)
        .map(|entry| entry.title.clone())
        .expect("listed")
}

/// Picks of different windows are up at once, each a picker of its own in
/// the lowest cascade slot free; a window has one pick at a time, and the
/// desktop shows no more than its bound together.
#[test]
fn picks_open_beside_each_other_one_to_a_window() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let origin = |comp: &Compositor, wm: WindowId| comp.window(wm).expect("live").origin();
    assert_eq!(picker_origin(0, comp.scale()), PICKER_ORIGIN);
    let (first, wm) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(picker.window_of(first), Some(wm));
    assert_eq!(origin(&comp, wm), slot_origin(&shell, &comp, wm, 0));
    assert_eq!(
        picker.begin(&ask(7, &OPEN), &mut shell, &mut comp),
        Err(Errno::AlreadyExists),
        "one pick to a window"
    );
    let (second, beside) = picker
        .begin(&ask(9, &OPEN), &mut shell, &mut comp)
        .expect("another window's pick opens beside it");
    assert_ne!(second, first, "a pick's id is its own");
    let cascaded = slot_origin(&shell, &comp, beside, 1);
    assert_eq!(origin(&comp, beside), cascaded);
    for window_id in (10..).take(PICKS_MAX - 2) {
        picker
            .begin(&ask(window_id, &OPEN), &mut shell, &mut comp)
            .expect("within what the desktop shows");
    }
    assert_eq!(
        picker.begin(&ask(99, &OPEN), &mut shell, &mut comp),
        Err(Errno::Busy),
        "one past what the desktop shows together"
    );
    assert_eq!(
        picker.window_of(first),
        Some(wm),
        "and nothing open changed"
    );
}

/// A change a pick's folder watch reported is merged into its listing in
/// place, so a file another program saved there can be chosen.
#[test]
fn picker_follows_a_reported_change_into_the_listing() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    picker.follow_each(|_| WatchUpdate::Rescan, &mut shell, &mut comp);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let added = WatchUpdate::Changes(vec![EntryChange::Upsert(Entry::file("a.txt"))]);
    follow_one(&mut picker, (pick, added), &mut shell, &mut comp);
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(
        asked_path(key(&mut picker, pick, &enter, &mut shell, &mut comp)),
        "/a.txt",
        "the reported file sits after the folder, ahead of readme.md"
    );
}

/// A tree a test may change while a pick is showing it.
struct SharedTree(Rc<RefCell<TreeSource>>);

impl DirectorySource for SharedTree {
    fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
        self.0.borrow_mut().list(components)
    }
}

/// A pick whose folder went from its path, and cannot be read again, moves to
/// the folder's parent rather than offering files that are no longer there.
#[test]
fn picker_leaves_a_folder_gone_from_its_path_for_its_parent() {
    let (mut shell, mut comp) = headless_desktop();
    let tree = Rc::new(RefCell::new(TreeSource::fixture()));
    let source = Rc::clone(&tree);
    let mut picker = SessionPicker::new(move || SharedTree(Rc::clone(&source)));
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp).is_none(),
        "into Docs"
    );
    {
        let mut tree = tree.borrow_mut();
        tree.dirs.remove("Docs");
        tree.dirs
            .insert(String::new(), vec![Entry::file("readme.md")]);
    }
    picker.follow_each(|_| WatchUpdate::Gone, &mut shell, &mut comp);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(
        asked_path(key(&mut picker, pick, &enter, &mut shell, &mut comp)),
        "/readme.md",
        "the pick is at the root, not in the folder that went"
    );
}

/// A file removed under the focus leaves nothing selected, and Enter then
/// hands the requesting application nothing rather than the neighbour the
/// focus came to rest on.
#[test]
fn picker_enter_chooses_nothing_once_the_chosen_file_went() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let added = WatchUpdate::Changes(vec![
        EntryChange::Upsert(Entry::file("a.txt")),
        EntryChange::Upsert(Entry::file("b.txt")),
    ]);
    follow_one(&mut picker, (pick, added), &mut shell, &mut comp);
    // Docs, a.txt, b.txt, readme.md: the user chooses b.txt.
    for _ in 0..3 {
        key(&mut picker, pick, &down, &mut shell, &mut comp);
    }
    let removed = WatchUpdate::Changes(vec![EntryChange::Remove(String::from("b.txt"))]);
    follow_one(&mut picker, (pick, removed), &mut shell, &mut comp);
    assert!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp).is_none(),
        "Enter chose readme.md, a file the user never selected"
    );
}

/// A refused root listing refuses the pick verbatim and leaves nothing
/// half-open for a later request.
#[test]
fn picker_begin_fails_closed_when_the_listing_is_refused() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(|| RefusingSource);
    assert_eq!(
        picker.begin(&ask(7, &OPEN), &mut shell, &mut comp),
        Err(Errno::PermissionDenied)
    );
    assert!(!picker.is_open(), "nothing half-open remains");
}

/// `starting_at` opens the picker at the named directory (the user's home
/// in production), so its first listing is that directory's — proven by
/// choosing the file directly, without first descending from the root.
#[test]
fn picker_starting_at_opens_at_the_named_directory() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker =
        SessionPicker::new(TreeSource::fixture).starting_at(vec![String::from("Docs")]);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    // `Docs/` holds only `notes.txt`; Down selects it and Enter chooses it,
    // so the picker must have opened *in* `Docs`, not the root.
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(
        asked_path(key(&mut picker, pick, &enter, &mut shell, &mut comp)),
        "/Docs/notes.txt"
    );
}

/// A start refused at once climbs to the nearest folder above it that lists,
/// not straight to the root: the picker opens in `Docs`, so Down then Enter
/// chooses `notes.txt`.
#[test]
fn a_refused_picker_start_climbs_to_its_nearest_listable_folder() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture)
        .starting_at(vec![String::from("Docs"), String::from("Gone")]);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("a refused start climbs rather than refusing the pick");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(
        asked_path(key(&mut picker, pick, &enter, &mut shell, &mut comp)),
        "/Docs/notes.txt"
    );
}

/// A file chosen to import is asked to be opened read-only, whatever the
/// requester may edit: what it reads in is the document's.
#[test]
fn a_file_chosen_to_import_is_opened_read_only() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &PickPurpose::Import), &mut shell, &mut comp)
        .expect("accepted");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(key(&mut picker, pick, &enter, &mut shell, &mut comp), None);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    let (_, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Docs/notes.txt", PickAccess::Import)
    );
    assert_eq!(PickAccess::Import.save_flags(), None, "nothing is written");
    assert!(
        PickAccess::Read.opens_to_edit(true),
        "a document its editor opens"
    );
    assert!(
        !PickAccess::Import.opens_to_edit(true),
        "never a file read in"
    );
    assert!(!PickAccess::Read.opens_to_edit(false));
    assert!(!PickAccess::Folder.opens_to_edit(true));
}

/// A start with nothing listable above it but the root opens at the root,
/// where Down selects `Docs/` and Enter descends rather than choosing.
#[test]
fn a_picker_start_with_no_listable_folder_above_it_opens_at_the_root() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture)
        .starting_at(vec![String::from("Nowhere"), String::from("missing")]);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("the root still lists");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(key(&mut picker, pick, &enter, &mut shell, &mut comp), None);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(
        asked_path(key(&mut picker, pick, &enter, &mut shell, &mut comp)),
        "/Docs/notes.txt"
    );
}

/// Enter descends into a selected directory and chooses a selected file,
/// asking for it through the shared absolute-path spelling; the picker waits
/// for the open and closes once it is answered.
#[test]
fn picker_keys_navigate_and_choose_the_selected_file() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");

    // A listing opens with nothing chosen, so Enter alone does nothing; the
    // first Down selects `Docs/`, Enter descends, and Down then Enter on
    // `notes.txt` asks for it.
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(key(&mut picker, pick, &enter, &mut shell, &mut comp), None);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(key(&mut picker, pick, &enter, &mut shell, &mut comp), None);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    let (serial, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Docs/notes.txt", PickAccess::Read)
    );
    assert!(
        picker.window_of(pick).is_some(),
        "the picker waits for the open"
    );
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "nothing more is asked while it is answered"
    );
    assert_eq!(
        picker.opened(pick, serial, (Ok(()), None), &mut shell, &mut comp),
        Some(PickEnd::Chosen {
            pick,
            for_window: 7,
            name: String::from("notes.txt"),
        })
    );
    assert_eq!(picker.window_of(pick), None, "the picker window is closed");
    assert!(comp.window(wm).is_none(), "and gone from the compositor");
}

/// An open the kernel refused ends the pick with nothing chosen, and an
/// answer for an attempt that has gone is nobody's.
#[test]
fn a_refused_open_ends_the_pick_and_a_late_answer_is_not_the_picks() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));

    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    let (serial, _, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        picker.opened(
            pick,
            serial,
            (Err(Errno::PermissionDenied), None),
            &mut shell,
            &mut comp
        ),
        Some(PickEnd::Refused {
            pick,
            for_window: 7,
        })
    );
    assert_eq!(picker.window_of(pick), None);

    let (later, _) = picker
        .begin(&ask(9, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    key(&mut picker, later, &down, &mut shell, &mut comp);
    key(&mut picker, later, &down, &mut shell, &mut comp);
    let Some(PickStep::Open {
        serial,
        for_window: 9,
        ..
    }) = key(&mut picker, later, &enter, &mut shell, &mut comp)
    else {
        panic!("the open is asked for the window that asked for the pick");
    };
    assert_eq!(
        key(&mut picker, later, &escape, &mut shell, &mut comp),
        Some(PickStep::Cancelled {
            pick: later,
            for_window: 9,
        }),
        "the user may still walk away while the open is answered"
    );
    assert_eq!(
        picker.opened(later, serial, (Ok(()), None), &mut shell, &mut comp),
        None
    );
    assert_eq!(
        picker.opened(pick, serial, (Ok(()), None), &mut shell, &mut comp),
        None,
        "nor is one for a pick that has ended"
    );
}

/// The session picks a sound's file for itself through the same picker: the
/// choice concludes there, asking nothing of the embedder; a window's pick
/// opens beside it, and that window closing does not take the session's own
/// pick down.
#[test]
fn the_session_picks_a_sounds_file_for_itself() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    let sound = Requester::Sound(tairix_abi::sound_cue::SoundEvent::Error);
    let own = picker
        .begin_for(sound, &OPEN, &mut shell, &mut comp)
        .expect("accepted");
    let (other, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("a window's pick opens beside the session's own");
    picker.abort_for(7, &mut shell, &mut comp);
    assert_eq!(picker.window_of(other), None);
    assert!(picker.window_of(own).is_some(), "no window's to abort");
    key(&mut picker, own, &down, &mut shell, &mut comp);
    key(&mut picker, own, &down, &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, own, &enter, &mut shell, &mut comp),
        None,
        "nothing is opened for the session"
    );
    assert_eq!(picker.window_of(own), None, "the choice closed it");
    assert_eq!(
        picker.take_own(),
        Some(OwnPick {
            requester: sound,
            path: Some(String::from("/readme.md")),
        })
    );
    assert_eq!(picker.take_own(), None, "taken once");

    let own = picker
        .begin_for(sound, &OPEN, &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(key(&mut picker, own, &escape, &mut shell, &mut comp), None);
    assert_eq!(
        picker.take_own(),
        Some(OwnPick {
            requester: sound,
            path: None,
        }),
        "walked away from"
    );
}

/// A navigation step is painted once its input has drained, into the buffer
/// the picker's window already holds: a step never changes the window's size,
/// so nothing is reallocated, and a key paints nothing by itself.
#[test]
fn a_picker_navigation_step_repaints_into_the_buffer_it_holds() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let content = |comp: &Compositor| {
        comp.window(wm)
            .and_then(tairix_wm::Window::content)
            .map(|held| (held.pixels().as_ptr(), held.pixels().to_vec()))
            .expect("the picker holds a painted buffer")
    };
    let (buffer, drawn) = content(&comp);
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    assert_eq!(key(&mut picker, pick, &down, &mut shell, &mut comp), None);
    assert_eq!(key(&mut picker, pick, &down, &mut shell, &mut comp), None);
    assert_eq!(content(&comp).1, drawn, "input paints nothing itself");
    picker.paint_owed(&mut shell, &mut comp);
    let (after, redrawn) = content(&comp);
    assert_eq!(after, buffer, "the step allocated a fresh buffer");
    assert_ne!(redrawn, drawn, "the moved selection was not painted");
}

/// Down then Enter chooses the second root entry (the file) without
/// descending; Backspace climbs back up after a descent.
#[test]
fn picker_selection_and_climb_track_the_browser() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");

    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    // The first Down selects the entry the focus rests on; the second moves on.
    assert_eq!(key(&mut picker, pick, &down, &mut shell, &mut comp), None);
    assert_eq!(key(&mut picker, pick, &down, &mut shell, &mut comp), None);
    assert_eq!(
        asked_path(key(&mut picker, pick, &enter, &mut shell, &mut comp)),
        "/readme.md"
    );
}

/// A primary click resolves through the one shared hit-test: the first
/// entry row descends into `Docs/`, and the file row inside concludes.
#[test]
fn picker_clicks_resolve_rows_through_the_shared_hit_test() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");

    // The click row must be computed at the scale and theme the picker draws
    // with, so it lands on row 0.
    let theme = shell.session().active_theme();
    // The first entry row sits below the command toolbar and the column
    // header, where the shared renderer says the listing begins.
    let row = i32::try_from(picker_rows_top(theme)).expect("a small chrome height");
    let first_row = Point::new(4, row);
    assert_eq!(
        tap(&mut picker, pick, first_row, &mut shell, &mut comp),
        None,
        "a directory row descends without concluding"
    );
    assert_eq!(
        asked_path(tap(&mut picker, pick, first_row, &mut shell, &mut comp)),
        "/Docs/notes.txt"
    );
    // A click on the chrome strip above the rows concludes nothing.
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(
        tap(&mut picker, pick, Point::new(4, 0), &mut shell, &mut comp),
        None
    );
}

/// A folder pick goes into the folder Enter has selected, chooses the folder
/// shown when a file or nothing is selected, and is titled for what it asks.
#[test]
fn a_folder_pick_chooses_the_folder_shown() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &PickPurpose::Folder), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(
        task_title(&shell, wm),
        "view \u{2014} Choose a folder: /",
        "the title names who asks, and says what is being chosen"
    );
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "a selected folder is gone into"
    );
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    let (serial, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Docs", PickAccess::Folder),
        "with a file selected, the folder shown is chosen"
    );
    assert_eq!(
        picker.opened(pick, serial, (Ok(()), None), &mut shell, &mut comp),
        Some(PickEnd::Chosen {
            pick,
            for_window: 7,
            name: String::from("Docs"),
        })
    );
    assert_eq!(picker.window_of(pick), None);
}

/// A folder that cannot be read keeps the picker up to say so, and a file row
/// clicked in a folder pick chooses nothing.
#[test]
fn a_refused_folder_keeps_the_picker_up_and_a_file_row_chooses_nothing() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &PickPurpose::Folder), &mut shell, &mut comp)
        .expect("accepted");
    let theme = shell.session().active_theme();
    let row = i32::try_from(picker_rows_top(theme)).expect("a small chrome height");
    let row_height =
        i32::try_from(tairix_browse::render::row_height(Scale::ONE, theme)).expect("a small row");
    let file_row = Point::new(4, row + row_height);
    assert_eq!(
        tap(&mut picker, pick, file_row, &mut shell, &mut comp),
        None,
        "a file row chooses nothing in a folder pick"
    );
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let (serial, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/", "the root is a folder too");
    assert_eq!(
        picker.opened(
            pick,
            serial,
            (Err(Errno::PermissionDenied), None),
            &mut shell,
            &mut comp
        ),
        None
    );
    assert!(
        picker.window_of(pick).is_some(),
        "the picker stays up to say why"
    );
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert_eq!(
        key(&mut picker, pick, &escape, &mut shell, &mut comp),
        Some(PickStep::Cancelled {
            pick,
            for_window: 7,
        })
    );
}

/// A subtree pick is titled for handing a folder over, never hands over the
/// top level, asks for the folder shown once inside one, and stays up to say
/// why a folder could not be shared.
#[test]
fn a_subtree_pick_shares_the_folder_shown_but_never_the_top_level() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &PickPurpose::Subtree), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(task_title(&shell, wm), "view \u{2014} Share a folder: /");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "the top level is not handed over"
    );
    assert!(picker.window_of(pick).is_some(), "and the picker stays up");
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    key(&mut picker, pick, &enter, &mut shell, &mut comp);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    let (serial, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!((path.as_str(), access), ("/Docs", PickAccess::Subtree));
    assert_eq!(
        picker.opened(
            pick,
            serial,
            (Err(Errno::PermissionDenied), None),
            &mut shell,
            &mut comp
        ),
        None
    );
    assert!(picker.window_of(pick).is_some(), "it stays up to say why");
    let (serial, _, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        picker.opened(pick, serial, (Ok(()), None), &mut shell, &mut comp),
        Some(PickEnd::Chosen {
            pick,
            for_window: 7,
            name: String::from("Docs"),
        })
    );
    assert_eq!(picker.window_of(pick), None);
}

/// A folder-path pick names the folder shown and opens nothing, never names
/// the top level, and is cancelled like any other.
#[test]
fn a_folder_path_pick_names_the_folder_shown_and_opens_nothing() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &PickPurpose::FolderPath), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(task_title(&shell, wm), "view \u{2014} Choose a folder: /");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "the top level is not named"
    );
    assert!(picker.window_of(pick).is_some(), "and the picker stays up");
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    key(&mut picker, pick, &enter, &mut shell, &mut comp);
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        Some(PickStep::Path {
            pick,
            for_window: 7,
            path: String::from("/Docs"),
        }),
        "the folder shown is named, with nothing opened"
    );
    assert_eq!(picker.window_of(pick), None);

    let (pick, _) = picker
        .begin(&ask(7, &PickPurpose::FolderPath), &mut shell, &mut comp)
        .expect("asked again");
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert_eq!(
        key(&mut picker, pick, &escape, &mut shell, &mut comp),
        Some(PickStep::Cancelled {
            pick,
            for_window: 7,
        })
    );
}

/// A folder handed over is writable only for a requester that edits
/// documents, and none is opened as a save is.
#[test]
fn a_subtree_is_handed_over_to_change_only_to_an_editor() {
    assert!(PickAccess::Subtree.opens_to_edit(true));
    assert!(!PickAccess::Subtree.opens_to_edit(false));
    assert_eq!(PickAccess::Subtree.save_flags(), None);
}

/// A folder hands over the regular files its requester opens, in the order
/// the picker lists them and no more than a folder pick delegates.
#[test]
fn a_folder_selection_keeps_the_requesters_files_in_listing_order_within_the_bound() {
    use crate::picker::folder_selection;
    use tairix_abi::window_ipc::WINDOW_FOLDER_PICK_MAX;
    let player = tairix_browse::AppAssociation::new(
        "Music",
        "/System/Applications/Music.app",
        vec![String::from("audio/flac"), String::from("Audio/WAV")],
    );
    let mut entries = vec![
        Entry::file("b.flac"),
        Entry::directory("Extras.flac"),
        Entry::file("cover.png"),
        Entry::file("A.wav"),
        Entry::file("notes"),
        Entry::file("Fanfare")
            .with_filetype(tairix_abi::fs::Filetype::new(0xFB1).expect("12 bits")),
        Entry::file("Speech").with_filetype(tairix_abi::fs::Filetype::new(0xFFF).expect("12 bits")),
        Entry::new(
            "link.flac",
            tairix_browse::EntryKind::for_listing(
                tairix_abi::fs::FileKind::Symlink,
                "link.flac",
                Some(&tairix_browse::LinkInfo {
                    target: "elsewhere.flac".into(),
                    kind: Some(tairix_abi::fs::FileKind::Regular),
                }),
            ),
            0,
            tairix_abi::time::Time64::UNIX_EPOCH,
        ),
    ];
    assert_eq!(folder_selection(&mut entries, Some(&player)), 0);
    let names: Vec<&str> = entries.iter().map(Entry::name).collect();
    assert_eq!(
        names,
        ["A.wav", "b.flac", "Fanfare"],
        "a recorded WAVE kept, and a declaration matches however it is cased"
    );
    assert_eq!(folder_selection(&mut entries, None), 0);
    assert!(
        entries.is_empty(),
        "nothing for a requester no installed bundle is attested to"
    );

    let editor = tairix_browse::AppAssociation::new(
        "TextEdit",
        "/System/Applications/TextEdit.app",
        vec![String::from("text/plain")],
    );
    let mut sources = vec![Entry::file("main.rs"), Entry::file("logo.png")];
    assert_eq!(folder_selection(&mut sources, Some(&editor)), 0);
    assert_eq!(
        sources.iter().map(Entry::name).collect::<Vec<_>>(),
        ["main.rs"],
        "a type is kept for the broader type its requester opens, as Open With offers it"
    );

    let mut many: Vec<Entry> = (0..WINDOW_FOLDER_PICK_MAX + 3)
        .map(|at| Entry::file(format!("{at:03}.flac")))
        .collect();
    assert_eq!(folder_selection(&mut many, Some(&player)), 3);
    assert_eq!(many.len(), WINDOW_FOLDER_PICK_MAX);
    assert_eq!(many.first().map(Entry::name), Some("000.flac"));
}

/// `/` holding `count` files, named in listing order — more than the picker's
/// window shows, so its listing scrolls.
fn long_root(count: usize) -> TreeSource {
    let mut dirs = alloc::collections::BTreeMap::new();
    dirs.insert(
        String::new(),
        (0..count)
            .map(|index| Entry::file(format!("f{index:03}")))
            .collect(),
    );
    TreeSource { dirs }
}

/// A wheel turn over the showing picker scrolls its listing in-process, so
/// the row under a later click is the one the turn brought there.
///
/// Regression: the session forwards no wheel over the picker to any app, and
/// the picker scrolled nothing either, so a listing longer than its window
/// could be reached only with the keyboard.
#[test]
fn a_wheel_turn_over_the_picker_scrolls_its_listing() {
    use tairix_abi::driver::input::SCROLL_UNITS_PER_DETENT;
    use tairix_browse::render::row_height;
    use tairix_controls::scroll::WHEEL_STEP;

    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(|| long_root(60));
    assert!(
        !picker.scroll(
            PickId::numbered(1),
            (0, SCROLL_UNITS_PER_DETENT),
            &mut shell,
            &mut comp
        ),
        "no such pick is open"
    );
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    assert!(
        !picker.scroll(pick, (0, -SCROLL_UNITS_PER_DETENT), &mut shell, &mut comp),
        "already at the top"
    );
    let turned = (0, 3 * SCROLL_UNITS_PER_DETENT);
    assert!(picker.scroll(pick, turned, &mut shell, &mut comp));

    let theme = shell.session().active_theme();
    let top = picker_rows_top(theme);
    let scrolled = 3 * Scale::ONE.scale_length(WHEEL_STEP);
    let under = scrolled / row_height(Scale::ONE, theme);
    let click = Point::new(4, i32::try_from(top).expect("a small chrome height"));
    assert_eq!(
        asked_path(tap(&mut picker, pick, click, &mut shell, &mut comp)),
        format!("/f{under:03}"),
        "the row at the top of the list is the one the wheel scrolled there"
    );
}

/// A held increment button on the picker's bar steps again on the bar's own
/// cadence when the serve loop's timed wake comes, and stops at the release.
#[test]
fn a_held_picker_bar_arrow_repeats_on_the_loops_timed_wake() {
    use tairix_browse::render::scrollbar_bounds;
    use tairix_browse::{WIN_HEIGHT, WIN_WIDTH};

    let (mut shell, mut comp) = headless_desktop();
    let theme = shell.session().active_theme().clone();
    let viewport = Rect::new(
        0,
        0,
        Scale::ONE.scale_length(WIN_WIDTH),
        Scale::ONE.scale_length(WIN_HEIGHT),
    );
    let bar = scrollbar_bounds(Scale::ONE, &theme, viewport, crate::picker::PICKER_TOOLBAR)
        .expect("the picker reserves a gutter");
    let x = bar.left() + i32::try_from(bar.width / 2).expect("a narrow bar");
    let top = i32::try_from(picker_rows_top(&theme)).expect("a small chrome height");
    let first_row = Point::new(4, top);
    let mut picker = SessionPicker::new(|| long_root(60));
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let increment = Point::new(x, bar.bottom() - 1);
    assert_eq!(
        tap(&mut picker, pick, increment, &mut shell, &mut comp),
        None
    );

    let due = picker
        .scroll_repeat_deadline(0)
        .expect("a held arrow arms a repeat");
    picker.scroll_repeat(due, &mut shell, &mut comp);
    let release = InputEvent::PointerReleased {
        button: PointerButton::Primary,
    };
    assert!(picker.handle_pointer(pick, increment, &release, &mut shell, &mut comp));
    assert_eq!(picker.scroll_repeat_deadline(due), None, "let go");
    assert_eq!(
        asked_path(tap(&mut picker, pick, first_row, &mut shell, &mut comp)),
        "/f002",
        "the press stepped once and the hold once more"
    );
}

/// The picker's scroll bar is live: a press on its increment button steps the
/// listing a row without landing on one, a drag on its thumb carries the
/// listing with it, and the release hands the pointer back.
///
/// Regression: the picker drew the bar but routed it nothing, so a press on it
/// resolved to no row and a drag moved nothing.
#[test]
fn the_picker_scroll_bar_steps_and_drags_its_listing() {
    use tairix_browse::render::scrollbar_bounds;
    use tairix_browse::{WIN_HEIGHT, WIN_WIDTH};

    let (mut shell, mut comp) = headless_desktop();
    let theme = shell.session().active_theme().clone();
    let viewport = Rect::new(
        0,
        0,
        Scale::ONE.scale_length(WIN_WIDTH),
        Scale::ONE.scale_length(WIN_HEIGHT),
    );
    let bar = scrollbar_bounds(Scale::ONE, &theme, viewport, crate::picker::PICKER_TOOLBAR)
        .expect("the picker reserves a gutter");
    let x = bar.left() + i32::try_from(bar.width / 2).expect("a narrow bar");
    let top = i32::try_from(picker_rows_top(&theme)).expect("a small chrome height");
    let first_row = Point::new(4, top);
    let release = InputEvent::PointerReleased {
        button: PointerButton::Primary,
    };

    let mut picker = SessionPicker::new(|| long_root(60));
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let increment = Point::new(x, bar.bottom() - 1);
    assert_eq!(
        tap(&mut picker, pick, increment, &mut shell, &mut comp),
        None,
        "a press on the bar is not a press on a row"
    );
    assert!(picker.handle_pointer(pick, increment, &release, &mut shell, &mut comp));
    assert_eq!(
        asked_path(tap(&mut picker, pick, first_row, &mut shell, &mut comp)),
        "/f001",
        "the increment button stepped the listing one row"
    );

    let mut picker = SessionPicker::new(|| long_root(60));
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    // At rest the thumb starts where the track does, just past the decrement
    // button, which is as long as the bar is wide.
    let breadth = i32::try_from(bar.width).expect("a narrow bar");
    let thumb = Point::new(x, bar.top() + breadth + 2);
    assert_eq!(tap(&mut picker, pick, thumb, &mut shell, &mut comp), None);
    let dragged = Point::new(x, thumb.y + 120);
    assert!(
        picker.handle_pointer(
            pick,
            dragged,
            &InputEvent::PointerMoved { to: dragged },
            &mut shell,
            &mut comp
        ),
        "the drag is the bar's"
    );
    assert!(picker.handle_pointer(pick, dragged, &release, &mut shell, &mut comp));
    let away = Point::new(4, top + 40);
    assert!(
        !picker.handle_pointer(
            pick,
            away,
            &InputEvent::PointerMoved { to: away },
            &mut shell,
            &mut comp
        ),
        "after the release the pointer is the listing's again"
    );
    assert_ne!(
        asked_path(tap(&mut picker, pick, first_row, &mut shell, &mut comp)),
        "/f000",
        "the drag carried the listing down"
    );
}

/// The picker's window title names the application it asks for, then the
/// directory it is browsing, and follows every navigation, so the user can
/// always see where the session is looking and on whose behalf.
#[test]
fn picker_title_carries_the_location_and_follows_a_navigation() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let labelled = |shell: &DesktopShell| task_title(shell, wm);

    assert_eq!(labelled(&shell), "view \u{2014} Choose a file: /");

    // Descending into `Docs/` moves the title with it.
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(key(&mut picker, pick, &down, &mut shell, &mut comp), None);
    assert_eq!(key(&mut picker, pick, &enter, &mut shell, &mut comp), None);
    assert_eq!(labelled(&shell), "view \u{2014} Choose a file: /Docs");

    // Moving the selection inside one directory is not a navigation, so the
    // title stands.
    assert_eq!(key(&mut picker, pick, &down, &mut shell, &mut comp), None);
    assert_eq!(labelled(&shell), "view \u{2014} Choose a file: /Docs");

    // Climbing back returns it.
    let back = pressed(KeyValue::Named(NamedKeyCode::Backspace));
    assert_eq!(key(&mut picker, pick, &back, &mut shell, &mut comp), None);
    assert_eq!(labelled(&shell), "view \u{2014} Choose a file: /");
}

/// A click anywhere on the shared command toolbar strip runs a read-only
/// navigation command (the same toolbar the file manager draws) — it never
/// concludes or cancels the pick, and the picker window stays showing.
#[test]
fn picker_toolbar_clicks_never_conclude_the_pick() {
    use tairix_browse::render::toolbar_height;
    use tairix_browse::WIN_WIDTH;

    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");

    // Sweep the toolbar strip's middle row: every click is a read-only
    // command (or an inert gap / disabled tool), so none may conclude the
    // pick or tear the window down.
    let y = i32::try_from(toolbar_height(Scale::ONE, shell.session().active_theme()) / 2)
        .expect("a small strip height");
    let width = i32::try_from(WIN_WIDTH).expect("a bounded window width");
    let mut x = 0;
    while x < width {
        assert_eq!(
            tap(&mut picker, pick, Point::new(x, y), &mut shell, &mut comp),
            None,
            "a toolbar-strip click must not conclude the pick"
        );
        assert!(picker.window_of(pick).is_some(), "the picker stays showing");
        x += 4;
    }
}

/// Escape cancels: the conclusion is `Cancelled`, the window is closed, and
/// the window that asked may ask again.
#[test]
fn picker_escape_cancels_and_frees_the_slot() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert_eq!(
        key(&mut picker, pick, &escape, &mut shell, &mut comp),
        Some(PickStep::Cancelled {
            pick,
            for_window: 7,
        })
    );
    assert_eq!(picker.window_of(pick), None);
    picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("the window may ask again");
}

/// The chooser is a dialog, not bare session chrome: it wears the window
/// manager's frame, so the user can see whose window it is, move it by its
/// title bar, and close it.
///
/// The reported defect was a chooser with no decorations at all, while
/// `PICKER_TITLE`'s own contract said the title showed "in the window
/// chrome". It is fixed-size, because the shared browser view renders at one
/// geometry, so the frame offers no size toggle.
#[test]
fn the_chooser_wears_the_window_frame_and_is_titled_in_it() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (_, wm) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");

    let frame = comp.window_frame(wm).expect("the chooser is decorated");
    assert!(
        frame.furniture().movable,
        "a dialog is moved by its title bar"
    );
    assert!(
        !frame.furniture().resizable,
        "the shared browser view renders at one geometry"
    );
    let title = frame.title_bar().title();
    assert!(
        title
            .strip_prefix("view \u{2014} ")
            .is_some_and(|asked| asked.starts_with(crate::PICKER_TITLE)),
        "the frame is titled {title:?}, which does not name the asker and the chooser"
    );
    // The frame is composed *around* the browser's own geometry: the outer
    // rectangle grew and the client kept its size, so the listing is drawn
    // inside the frame rather than under it.
    let client = comp.window_client_rect(wm).expect("a decorated client");
    let bounds = comp.window(wm).expect("live").bounds();
    let scale = comp.scale();
    assert_eq!(
        bounds.origin,
        slot_origin(&shell, &comp, wm, 0),
        "the outer top-left is its slot's"
    );
    assert_eq!(
        (client.width, client.height),
        (
            scale.scale_length(tairix_browse::WIN_WIDTH),
            scale.scale_length(tairix_browse::WIN_HEIGHT)
        ),
        "the furniture ate into the browser's own geometry"
    );
    assert!(
        client.top() > bounds.top(),
        "the client was not inset below the title bar"
    );
}

/// The frame's close control cancels the pick, exactly as Escape does.
///
/// The window is the session's, so the shared control mapping performs no
/// close of its own and raises no app-ward event — what dismissal *means* is
/// the owner's, and the owner answers by concluding the pick.
#[test]
fn the_choosers_close_control_cancels_the_pick() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let mut windows = SessionWindows::new();

    let work_area = shell.work_area(&comp);
    assert_eq!(
        crate::windows::window_control_event(
            tairix_wm::WindowControlKind::Close,
            wm,
            work_area,
            &mut shell,
            &mut comp,
            &mut windows,
        ),
        None,
        "a session-owned window has no client to tell"
    );
    assert!(
        comp.window(wm).is_some(),
        "the mapping closed the window behind the owner's back"
    );

    assert_eq!(
        picker.cancel(pick, &mut shell, &mut comp),
        Some(PickStep::Cancelled {
            pick,
            for_window: 7,
        }),
        "the owner concludes the pick"
    );
    assert_eq!(picker.window_of(pick), None);
    assert!(comp.window(wm).is_none(), "the chooser window is gone");
}

/// `abort_for` takes down only the pick of the window that went, delivering
/// no conclusion.
#[test]
fn picker_abort_is_scoped_to_the_requesting_window() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let (other, _) = picker
        .begin(&ask(9, &OPEN), &mut shell, &mut comp)
        .expect("accepted");

    // Another window's death takes its own pick down and leaves this one.
    picker.abort_for(9, &mut shell, &mut comp);
    assert_eq!(picker.window_of(other), None);
    assert!(picker.window_of(pick).is_some());
    // A window that asked for nothing changes nothing.
    picker.abort_for(5, &mut shell, &mut comp);
    assert!(picker.window_of(pick).is_some());
    // The requesting window's death takes it down.
    picker.abort_for(7, &mut shell, &mut comp);
    assert!(!picker.is_open());
}

/// A source that answers the first request for a directory with `Pending` and
/// every later one from the tree, standing in for the session's real listing
/// worker: the picker opens showing its cue and the rows arrive on a `resume`.
struct DeferredSource {
    tree: TreeSource,
    deferred: alloc::collections::BTreeSet<String>,
}

impl DeferredSource {
    fn fixture() -> Self {
        Self {
            tree: TreeSource::fixture(),
            deferred: alloc::collections::BTreeSet::new(),
        }
    }
}

impl DirectorySource for DeferredSource {
    fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
        let key = components.join("/");
        if self.deferred.insert(key) {
            return Ok(Listing::Pending);
        }
        self.tree.list(components)
    }
}

/// The picker announcement waits for the rows, not merely for the window, and
/// is made once.
///
/// A pick whose listing is still in flight has a window on screen and nothing
/// in it to choose, so announcing there would hand a waiter a picker it cannot
/// use. The announcement therefore holds until the listing lands, and then
/// fires exactly once however many frames follow.
#[test]
fn the_picker_witness_waits_for_its_listing_and_is_announced_once() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(DeferredSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    assert!(
        picker.window_of(pick).is_some(),
        "the picker window is up while its listing is in flight"
    );

    let mut announcements = 0;
    presented(&mut picker, &mut announcements);
    assert_eq!(
        announcements, 0,
        "a picker with no rows yet is not announced as usable"
    );

    // The listing lands and the view commits.
    picker.resume(&mut shell, &mut comp);

    presented(&mut picker, &mut announcements);
    assert_eq!(announcements, 1, "announced on the frame that carries rows");
    presented(&mut picker, &mut announcements);
    assert_eq!(announcements, 1, "and never again for the same pick");
}

/// A start whose listing is refused once it is read — a home without the
/// user-files folder the picker opens at — climbs to the nearest folder above
/// it that lists, rather than leaving the user an empty pick.
#[test]
fn a_picker_start_refused_on_reading_climbs_to_the_nearest_listable_folder() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(DeferredSource::fixture)
        .starting_at(vec![String::from("Docs"), String::from("Gone")]);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted while the start is read");
    // The start is refused, and the climb's own read of `Docs` lands next.
    picker.resume(&mut shell, &mut comp);
    picker.resume(&mut shell, &mut comp);

    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, pick, &down, &mut shell, &mut comp);
    assert_eq!(
        asked_path(key(&mut picker, pick, &enter, &mut shell, &mut comp)),
        "/Docs/notes.txt"
    );
}

/// With no pick showing there is nothing to announce, so every present is
/// silent — the announcement can never describe a picker that is not there.
#[test]
fn the_picker_witness_is_silent_with_no_pick_showing() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);

    let mut announcements = 0;
    presented(&mut picker, &mut announcements);
    assert_eq!(announcements, 0, "no pick, no announcement");

    // A pick taken down leaves none open, and a later present with none open
    // is silent too.
    picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    presented(&mut picker, &mut announcements);
    assert_eq!(announcements, 1, "the showing pick is announced");
    picker.abort_for(7, &mut shell, &mut comp);
    presented(&mut picker, &mut announcements);
    assert_eq!(announcements, 1, "the taken-down pick announces nothing");
}

/// The one-shot is per *pick*, not per session: the next pick is a new picker
/// the user has not seen yet, so it is announced in its own right. A waiter
/// that gated on the first announcement alone would otherwise act on a stale
/// one.
#[test]
fn the_picker_witness_is_announced_again_for_a_later_pick() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);

    let mut announcements = 0;
    picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    presented(&mut picker, &mut announcements);
    picker.abort_for(7, &mut shell, &mut comp);

    picker
        .begin(&ask(9, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    presented(&mut picker, &mut announcements);
    assert_eq!(announcements, 2, "a second pick is announced too");
}

/// Press *Show Folders* on pick `pick`'s save, so its listing is there to
/// press a row of.
fn show_folders<S: DirectorySource, F: PickSources<S>>(
    picker: &mut SessionPicker<S, F>,
    pick: PickId,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) {
    let layout = picker
        .panel_for_test(pick, comp.scale(), shell.session().active_theme())
        .expect("a save");
    let at = Point::new(
        layout.browse.left().saturating_add(2),
        layout.browse.top().saturating_add(2),
    );
    assert_eq!(tap(picker, pick, at, shell, comp), None);
}

/// Press the part `part` names of pick `pick`'s save panel.
fn press_panel<S: DirectorySource, F: PickSources<S>>(
    picker: &mut SessionPicker<S, F>,
    pick: PickId,
    part: fn(&crate::savepanel::PanelLayout) -> Rect,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) -> Option<PickStep> {
    let layout = picker
        .panel_for_test(pick, comp.scale(), shell.session().active_theme())
        .expect("a save");
    let rect = part(&layout);
    let at = Point::new(rect.left().saturating_add(2), rect.top().saturating_add(2));
    tap(picker, pick, at, shell, comp)
}

/// A save opens as a dialog of the window that asked, so it reads as that
/// document's question; an open is a picker of its own.
#[test]
fn a_save_opens_over_the_window_that_asked() {
    let (mut shell, mut comp) = headless_desktop();
    let owner = shell
        .open_window(&mut comp, Point::new(40, 40), app_surface(), "Editor")
        .expect("the window opens");
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let save = save_as("notes.txt");
    let over = PickAsk {
        held: Some(owner),
        ..ask(7, &save)
    };
    let (pick, wm) = picker
        .begin(&over, &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(comp.window(wm).expect("on screen").parent(), Some(owner));
    assert!(picker.cancel(pick, &mut shell, &mut comp).is_some());
    let opening = PickAsk {
        held: Some(owner),
        ..ask(7, &OPEN)
    };
    let (_, wm) = picker
        .begin(&opening, &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(comp.window(wm).expect("on screen").parent(), None);
}

/// A save's dialog leaves the screen however its pick ends — *Cancel*,
/// `Escape`, or the window that asked going away — and the keyboard goes back
/// to the window that asked.
#[test]
fn a_save_dialog_leaves_the_screen_and_gives_the_keyboard_back() {
    let (mut shell, mut comp) = headless_desktop();
    let owner = shell
        .open_window(&mut comp, Point::new(40, 40), app_surface(), "Editor")
        .expect("the window opens");
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    let save = save_as("notes.txt");
    let over = PickAsk {
        held: Some(owner),
        ..ask(7, &save)
    };
    for ending in ["cancel", "escape", "abort"] {
        let (pick, dialog) = picker
            .begin(&over, &mut shell, &mut comp)
            .expect("accepted");
        assert_eq!(shell.router().focused(), Some(dialog), "{ending}");
        match ending {
            "cancel" => {
                picker.cancel(pick, &mut shell, &mut comp);
            }
            "escape" => {
                key(&mut picker, pick, &escape, &mut shell, &mut comp);
            }
            _ => picker.abort_for(7, &mut shell, &mut comp),
        }
        assert!(picker.window_of(pick).is_none(), "{ending}: the pick ended");
        assert!(
            comp.window(dialog).is_none(),
            "{ending}: the dialog is gone"
        );
        if ending != "abort" {
            assert_eq!(shell.router().focused(), Some(owner), "{ending}");
        }
    }
}

/// Showing the folders grows the dialog upward, so the panel — the name being
/// typed and the toggle under the pointer — stays where it was on screen; the
/// browser opens at no more than half an open's height.
#[test]
fn showing_the_folders_keeps_the_panel_where_it_was() {
    let (mut shell, mut comp) = headless_desktop();
    let owner = shell
        .open_window(&mut comp, Point::new(200, 360), app_surface(), "Editor")
        .expect("the window opens");
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let save = save_as("notes.txt");
    let over = PickAsk {
        held: Some(owner),
        ..ask(7, &save)
    };
    let (pick, wm) = picker
        .begin(&over, &mut shell, &mut comp)
        .expect("accepted");
    let panel_on_screen = |picker: &TestPicker, shell: &DesktopShell, comp: &Compositor| {
        let panel = picker
            .panel_for_test(pick, comp.scale(), shell.session().active_theme())
            .expect("a save")
            .panel;
        window_rect(comp, wm).top() + panel.top()
    };
    let before = panel_on_screen(&picker, &shell, &comp);
    let compact = window_rect(&comp, wm).height;
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    assert_eq!(panel_on_screen(&picker, &shell, &comp), before);
    let grown = window_rect(&comp, wm).height - compact;
    assert!(grown > 0 && grown <= Scale::ONE.scale_length(tairix_browse::WIN_HEIGHT) / 2);
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    assert_eq!(
        panel_on_screen(&picker, &shell, &comp),
        before,
        "folding them away keeps it put too"
    );
}

/// The picker draws its pictures through the session's artwork, as the file
/// manager does: a paint asks for the save's own document picture and the
/// listing's, so neither is left a glyph once its decode lands.
#[test]
fn the_picker_draws_its_pictures_through_the_sessions_artwork() {
    let (mut shell, mut comp) = headless_desktop();
    let desk = deferred_artwork(&mut shell);
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &save_as("notes.txt")), &mut shell, &mut comp)
        .expect("accepted");
    let icon = picker
        .panel_for_test(pick, comp.scale(), shell.session().active_theme())
        .expect("a save")
        .icon;
    let kind = tairix_browse::media::media_for_name("notes.txt")
        .map_or(IconKind::File, tairix_browse::media::MediaType::icon);
    // Answered with a picture, so the panel never asks for it again and what
    // the listing asks for is all that is left to land.
    let landed = {
        let mut desk = desk.borrow_mut();
        while let Some(job) = desk.next_job() {
            let picture = Surface::new(job.side, job.side).map(tairix_icon::Artwork::new);
            let _ = desk.deliver(&job, picture);
        }
        desk.take_landed()
    };
    assert!(
        landed.resolves(tairix_icon::IconRequest::kind(kind), icon.width),
        "the document's picture was asked for"
    );
    picker.artwork_landed(&landed, &mut shell, &mut comp);
    assert!(land(&desk, |_| true).is_empty(), "nothing else was asked");
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    assert!(
        !land(&desk, |_| true).is_empty(),
        "the listing's pictures were asked for once it showed"
    );
}

/// A sweep withdraws only what nothing shows: before it the picks ask for
/// every picture they show, as the desktop does, so a pick's thumbnail still
/// being produced is kept and the bundle it lists stays followed, however many
/// sweeps pass while the picker repaints nothing.
#[test]
fn a_sweep_keeps_what_an_open_pick_shows() {
    let (mut shell, mut comp) = headless_desktop();
    let desk = deferred_artwork(&mut shell);
    // The follower has made its wait, so the bundles shown are followed.
    desk.borrow_mut().follow_bundles();
    let written = tairix_abi::time::Time64::from_secs(1_700_000_000);
    let listed = |name: &str, kind, node| {
        Entry::new(name, kind, 640, written).with_id(tairix_abi::FileId {
            volume: [7; 16],
            node,
        })
    };
    let tool = listed("Tool.app", tairix_browse::EntryKind::Bundle, 2);
    let bundle = tairix_icon::ListedBundle {
        dir: String::from("/Tool.app"),
        listed: tool.stamp(),
    };
    let tree = Rc::new(RefCell::new(TreeSource::fixture()));
    tree.borrow_mut().dirs.insert(
        String::new(),
        vec![listed("photo.png", tairix_browse::EntryKind::File, 1), tool],
    );
    let source = Rc::clone(&tree);
    let mut picker = SessionPicker::new(move || SharedTree(Rc::clone(&source)));
    picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    assert!(
        desk.borrow_mut().follows(&bundle),
        "the bundle the pick shows is followed"
    );
    for sweep in 1..=3 {
        shell.begin_artwork_turn();
        picker.want_shown_artwork(&mut shell, &comp);
        let mut desk = desk.borrow_mut();
        desk.sweep_thumbnails();
        assert!(
            desk.sweep_follows().is_empty(),
            "sweep {sweep} let go of the bundle the pick shows"
        );
    }
    let mut desk = desk.borrow_mut();
    while desk.next_job().is_some() {}
    let thumbnail = desk.next_thumbnail().map(|job| job.key);
    assert!(
        matches!(&thumbnail, Some(ArtworkKey::Thumbnail(t)) if t.path == "/photo.png"),
        "the pick's thumbnail was withdrawn: {thumbnail:?}"
    );
}

/// *Format* offers each format the requester writes, and choosing one puts
/// the name in it, keeping the stem.
#[test]
fn a_format_chosen_from_its_menu_renames_the_document() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let holiday = save_held("Holiday.png", &png_or_jpeg());
    let (pick, _) = picker
        .begin(&ask(7, &holiday), &mut shell, &mut comp)
        .expect("accepted");
    let Some(PickStep::Menu { model, .. }) = press_panel(
        &mut picker,
        pick,
        |layout| layout.format_box.expect("two formats"),
        &mut shell,
        &mut comp,
    ) else {
        panic!("the format menu is asked for");
    };
    assert_eq!(model.rows().len(), 2);
    let jpg = tairix_abi::window_ipc::AppMenuItemId::for_index(1).expect("an id");
    picker.menu_answered(pick, &ChainOutcome::Chosen(jpg), &mut shell, &mut comp);
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let (_, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/Holiday.jpg");
}

/// A save starts in the folder the last one went to, and *Where* still leads
/// back to where saves began.
#[test]
fn a_save_starts_where_the_last_one_went() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let (pick, _) = picker
        .begin(&ask(7, &save_as("Docs")), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "into Docs"
    );
    type_into(&mut picker, pick, "fresh.txt", &mut shell, &mut comp);
    let (serial, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/Docs/fresh.txt");
    assert!(picker
        .opened(pick, serial, (Ok(()), None), &mut shell, &mut comp)
        .is_some());

    let (pick, _) = picker
        .begin(&ask(7, &save_as("next.txt")), &mut shell, &mut comp)
        .expect("accepted");
    let (serial, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/Docs/next.txt", "where the last save went");
    assert!(picker
        .opened(pick, serial, (Ok(()), None), &mut shell, &mut comp)
        .is_some());

    let (pick, _) = picker
        .begin(&ask(7, &save_as("other.txt")), &mut shell, &mut comp)
        .expect("accepted");
    let Some(PickStep::Menu { model, .. }) = press_panel(
        &mut picker,
        pick,
        |layout| layout.where_box,
        &mut shell,
        &mut comp,
    ) else {
        panic!("the places are asked for");
    };
    assert_eq!(
        model.rows().len(),
        2,
        "the folder shown, which the last save's is, and the start"
    );
    let start = tairix_abi::window_ipc::AppMenuItemId::for_index(1).expect("an id");
    picker.menu_answered(pick, &ChainOutcome::Chosen(start), &mut shell, &mut comp);
    let (_, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/other.txt");
}

/// A save of `name` for window 7, its listing folded away, and the pick it is.
fn begin_save(name: &str, shell: &mut DesktopShell, comp: &mut Compositor) -> (TestPicker, PickId) {
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &save_as(name)), shell, comp)
        .expect("accepted");
    (picker, pick)
}

/// The document's icon, held and carried past the drag slop, is the
/// document: the press is the drag's from there, and a press anywhere else
/// carries nothing.
#[test]
fn the_icon_carried_past_the_slop_is_the_document() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    assert_eq!(
        picker.icon_drag(pick, Point::new(40, 40), Scale::ONE),
        None,
        "nothing held"
    );
    assert_eq!(
        press_panel(
            &mut picker,
            pick,
            |layout| layout.icon,
            &mut shell,
            &mut comp
        ),
        None
    );
    let icon = picker
        .panel_for_test(pick, comp.scale(), shell.session().active_theme())
        .expect("a save")
        .icon;
    let held = Point::new(icon.left() + 2, icon.top() + 2);
    assert_eq!(
        picker.icon_drag(pick, Point::new(held.x + 1, held.y), Scale::ONE),
        None,
        "a hand holding still"
    );
    let (document, for_window) = picker
        .icon_drag(pick, Point::new(held.x + 40, held.y + 10), Scale::ONE)
        .expect("carried");
    assert_eq!(for_window, 7);
    assert_eq!(document.name, "Report.txt");
    assert_eq!(
        picker.icon_drag(pick, Point::new(300, 300), Scale::ONE),
        None,
        "taken once"
    );

    show_folders(&mut picker, pick, &mut shell, &mut comp);
    assert_eq!(
        press_panel(
            &mut picker,
            pick,
            |layout| layout.new_folder.expect("the folders show"),
            &mut shell,
            &mut comp
        ),
        None
    );
    let icon = picker
        .panel_for_test(pick, comp.scale(), shell.session().active_theme())
        .expect("a save")
        .icon;
    assert_eq!(
        press_panel(
            &mut picker,
            pick,
            |layout| layout.icon,
            &mut shell,
            &mut comp
        ),
        None
    );
    assert_eq!(
        picker.icon_drag(
            pick,
            Point::new(icon.left() + 60, icon.top() + 2),
            Scale::ONE
        ),
        None,
        "while a folder is named the field holds no document name to carry"
    );
}

/// Dropped on a folder, the save creates its file there exclusively, and a
/// name already taken there is asked about before it is replaced.
#[test]
fn a_save_dropped_in_a_folder_creates_its_file_there() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let into = crate::drag::SaveDrop::Folder(String::from("/Users/ann/Desktop"));
    let (serial, path, access) = asked(picker.save_dropped(pick, into, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Users/ann/Desktop/Report.txt", PickAccess::Create)
    );
    assert_eq!(
        picker.opened(
            pick,
            serial,
            (Err(Errno::AlreadyExists), None),
            &mut shell,
            &mut comp
        ),
        None
    );
    assert!(
        picker.question_of(pick).is_some(),
        "asked though the folder is not the one shown"
    );
    let tab = pressed(KeyValue::Named(NamedKeyCode::Tab));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(
        on_question(&mut picker, pick, &tab, &mut shell, &mut comp),
        None
    );
    let (serial, path, access) = asked(on_question(
        &mut picker,
        pick,
        &enter,
        &mut shell,
        &mut comp,
    ));
    assert_eq!(
        (path.as_str(), access),
        ("/Users/ann/Desktop/Report.txt", PickAccess::Replace)
    );
    assert_eq!(
        picker.opened(pick, serial, (Ok(()), None), &mut shell, &mut comp),
        Some(PickEnd::Chosen {
            pick,
            for_window: 7,
            name: String::from("Report.txt"),
        })
    );
}

/// A name a folder or a link already holds is refused, never replaced, and
/// the panel goes back to the name.
#[test]
fn a_name_held_by_a_folder_or_a_link_is_refused_not_replaced() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    for taken in [Errno::IsADirectory, Errno::LinkLoop] {
        let into = crate::drag::SaveDrop::Folder(String::from("/Docs"));
        let (serial, ..) = asked(picker.save_dropped(pick, into, &mut shell, &mut comp));
        assert_eq!(
            picker.opened(pick, serial, (Err(taken), None), &mut shell, &mut comp),
            None
        );
        assert_eq!(
            picker.question_of(pick),
            None,
            "{taken:?} is not asked about"
        );
        let (_, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
        assert_eq!(path, "/Report.txt", "the panel saves again");
        assert_eq!(
            picker.opened(
                pick,
                serial + 1,
                (Err(Errno::NoSpace), None),
                &mut shell,
                &mut comp
            ),
            None
        );
    }
}

/// Dropped on a window, the save waits for that window's application to
/// name the folder, hearing only *Cancel* meanwhile; the folder named for
/// that drop and no other is where the file is created.
#[test]
fn a_save_dropped_on_a_window_waits_for_its_folder() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let dropped = crate::drag::SaveDrop::Offer {
        window_id: 9,
        serial: 4,
    };
    assert_eq!(
        picker.save_dropped(pick, dropped, &mut shell, &mut comp),
        None
    );
    assert!(picker.awaits_drop(pick, 9, 4));
    assert!(!picker.awaits_drop(pick, 9, 5), "another drop's number");
    assert!(!picker.awaits_drop(pick, 8, 4), "another window");
    assert_eq!(
        press_panel(
            &mut picker,
            pick,
            |layout| layout.save,
            &mut shell,
            &mut comp
        ),
        None,
        "Save waits with everything else"
    );
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(key(&mut picker, pick, &enter, &mut shell, &mut comp), None);
    let docs = Some(String::from("/Docs"));
    assert_eq!(
        picker.save_folder_answered((9, 5), docs.clone(), &mut shell, &mut comp),
        Err(Errno::NotFound),
        "an answer for another drop"
    );
    assert_eq!(picker.take_owed_step(), None);
    assert_eq!(
        picker.save_folder_answered((9, 4), docs, &mut shell, &mut comp),
        Ok(())
    );
    let (serial, path, access) = asked(picker.take_owed_step());
    assert_eq!(
        (path.as_str(), access),
        ("/Docs/Report.txt", PickAccess::Create)
    );
    assert_eq!(picker.take_owed_step(), None, "owed once");
    assert!(picker
        .opened(pick, serial, (Ok(()), None), &mut shell, &mut comp)
        .is_some());

    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let dropped = crate::drag::SaveDrop::Offer {
        window_id: 9,
        serial: 6,
    };
    assert_eq!(
        picker.save_dropped(pick, dropped, &mut shell, &mut comp),
        None
    );
    assert_eq!(
        press_panel(
            &mut picker,
            pick,
            |layout| layout.cancel,
            &mut shell,
            &mut comp
        ),
        Some(PickStep::Cancelled {
            pick,
            for_window: 7,
        }),
        "Cancel still answers"
    );
    assert_eq!(
        picker.save_folder_answered((9, 6), Some(String::from("/Docs")), &mut shell, &mut comp),
        Err(Errno::NotFound),
        "nothing waits once cancelled"
    );
}

/// The open a drop target's answer owed the pick is owed nobody once the pick
/// is cancelled, so no file is made for a save the user gave up on.
#[test]
fn a_cancelled_pick_owes_no_step() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let dropped = crate::drag::SaveDrop::Offer {
        window_id: 9,
        serial: 4,
    };
    assert_eq!(
        picker.save_dropped(pick, dropped, &mut shell, &mut comp),
        None
    );
    assert_eq!(
        picker.save_folder_answered((9, 4), Some(String::from("/Docs")), &mut shell, &mut comp),
        Ok(())
    );
    assert!(picker.cancel(pick, &mut shell, &mut comp).is_some());
    assert_eq!(picker.take_owed_step(), None);
}

/// A drop its window could not be told of ends the wait at once: nothing is
/// saved, the panel says why, and it saves again.
#[test]
fn a_drop_its_window_never_heard_of_ends_the_wait() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let dropped = crate::drag::SaveDrop::Offer {
        window_id: 9,
        serial: 4,
    };
    assert_eq!(
        picker.save_dropped(pick, dropped, &mut shell, &mut comp),
        None
    );
    picker.drop_unreached(pick, &mut shell, &mut comp);
    assert!(!picker.awaits_drop(pick, 9, 4));
    assert_eq!(
        picker.save_folder_answered((9, 4), Some(String::from("/Docs")), &mut shell, &mut comp),
        Err(Errno::NotFound),
        "a late answer finds nothing waiting"
    );
    assert!(matches!(
        press_panel(
            &mut picker,
            pick,
            |layout| layout.save,
            &mut shell,
            &mut comp
        ),
        Some(PickStep::Open { .. })
    ));
}

/// The window a save was dropped on closing before it names a folder ends
/// the wait, and the panel saves again; another window closing changes
/// nothing.
#[test]
fn a_drop_targets_window_closing_ends_the_wait() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let dropped = crate::drag::SaveDrop::Offer {
        window_id: 9,
        serial: 4,
    };
    assert_eq!(
        picker.save_dropped(pick, dropped, &mut shell, &mut comp),
        None
    );
    picker.abort_for(5, &mut shell, &mut comp);
    assert_eq!(
        press_panel(
            &mut picker,
            pick,
            |layout| layout.save,
            &mut shell,
            &mut comp
        ),
        None,
        "still waiting on window 9"
    );
    picker.abort_for(9, &mut shell, &mut comp);
    assert!(picker.window_of(pick).is_some(), "the pick stays up");
    assert_eq!(
        picker.save_folder_answered((9, 4), Some(String::from("/Docs")), &mut shell, &mut comp),
        Err(Errno::NotFound)
    );
    let (_, path, _) = asked(press_panel(
        &mut picker,
        pick,
        |layout| layout.save,
        &mut shell,
        &mut comp,
    ));
    assert_eq!(path, "/Report.txt");
}

/// The keyboard reaches every control: `Tab` walks to each, `Enter` answers
/// the one it is on, `Shift+Tab` walks back, and `Escape` cancels from any.
#[test]
fn the_keyboard_reaches_every_save_control() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let holiday = save_held("Holiday.png", &png_or_jpeg());
    let (pick, _) = picker
        .begin(&ask(7, &holiday), &mut shell, &mut comp)
        .expect("accepted");
    let tab = pressed(KeyValue::Named(NamedKeyCode::Tab));
    let back_tab = KeyInput::Pressed {
        key: Some(KeyValue::Named(NamedKeyCode::Tab)),
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::default()
        },
        physical: PhysicalKey::A,
    };
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(
        key(&mut picker, pick, &tab, &mut shell, &mut comp),
        None,
        "to Where"
    );
    assert!(
        matches!(
            key(&mut picker, pick, &enter, &mut shell, &mut comp),
            Some(PickStep::Menu { .. })
        ),
        "Enter opens Where"
    );
    picker.menu_answered(pick, &ChainOutcome::Dismissed, &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, pick, &back_tab, &mut shell, &mut comp),
        None,
        "back to the name"
    );
    assert_eq!(
        key(&mut picker, pick, &back_tab, &mut shell, &mut comp),
        None,
        "round to Save"
    );
    let (_, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Holiday.png", PickAccess::Create)
    );
    picker.cancel(pick, &mut shell, &mut comp);

    let (pick, _) = picker
        .begin(&ask(7, &save_as("notes.txt")), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(key(&mut picker, pick, &tab, &mut shell, &mut comp), None);
    assert_eq!(
        key(
            &mut picker,
            pick,
            &pressed(KeyValue::Named(NamedKeyCode::Escape)),
            &mut shell,
            &mut comp
        ),
        Some(PickStep::Cancelled {
            pick,
            for_window: 7,
        })
    );
}

/// *New Folder* names a folder in the field, makes it once named — a name
/// the folder already shows refused first — and the save goes on into it;
/// `Escape` while naming goes back to the document, not out of the pick.
#[test]
fn a_new_folder_is_named_made_and_saved_into() {
    let (mut shell, mut comp) = headless_desktop();
    let tree = Rc::new(RefCell::new(TreeSource::fixture()));
    let source = Rc::clone(&tree);
    let mut picker = SessionPicker::new(move || SharedTree(Rc::clone(&source)));
    let (pick, _) = picker
        .begin(&ask(7, &save_as("Report.txt")), &mut shell, &mut comp)
        .expect("accepted");
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    let new_folder = |picker: &mut SessionPicker<SharedTree, _>,
                      shell: &mut DesktopShell,
                      comp: &mut Compositor| {
        press_panel(
            picker,
            pick,
            |layout| layout.new_folder.expect("the folders show"),
            shell,
            comp,
        )
    };
    assert_eq!(new_folder(&mut picker, &mut shell, &mut comp), None);
    assert_eq!(
        key(&mut picker, pick, &escape, &mut shell, &mut comp),
        None,
        "back to the document"
    );
    let (serial, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/Report.txt");
    assert_eq!(
        picker.opened(
            pick,
            serial,
            (Err(Errno::NoSpace), None),
            &mut shell,
            &mut comp
        ),
        None
    );

    assert_eq!(new_folder(&mut picker, &mut shell, &mut comp), None);
    for c in "Docs".chars() {
        let _ = key(
            &mut picker,
            pick,
            &pressed(KeyValue::Char(c)),
            &mut shell,
            &mut comp,
        );
    }
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "a name the folder shows is refused before anything is made"
    );
    let backspace = pressed(KeyValue::Named(NamedKeyCode::Backspace));
    for _ in 0.."Docs".len() {
        let _ = key(&mut picker, pick, &backspace, &mut shell, &mut comp);
    }
    for c in "Projects".chars() {
        let _ = key(
            &mut picker,
            pick,
            &pressed(KeyValue::Char(c)),
            &mut shell,
            &mut comp,
        );
    }
    let Some(PickStep::NewFolder { serial, path, .. }) =
        key(&mut picker, pick, &enter, &mut shell, &mut comp)
    else {
        panic!("the folder is asked to be made");
    };
    assert_eq!(path, "/Projects");
    picker.folder_made(
        pick,
        serial,
        Err(Errno::PermissionDenied),
        &mut shell,
        &mut comp,
    );
    let Some(PickStep::NewFolder { serial, .. }) =
        key(&mut picker, pick, &enter, &mut shell, &mut comp)
    else {
        panic!("a refused folder can be asked for again");
    };
    tree.borrow_mut()
        .dirs
        .insert(String::from("Projects"), Vec::new());
    picker.folder_made(pick, serial, Ok(()), &mut shell, &mut comp);
    let (_, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Projects/Report.txt", PickAccess::Create),
        "into the new folder, under the document's name"
    );
}

/// `Escape` while a new folder is being made lets that go and gives the field
/// back to the document, rather than cancelling the save; the folder's late
/// answer is heeded no more.
#[test]
fn escape_while_a_folder_is_made_goes_back_to_the_document() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert_eq!(
        press_panel(
            &mut picker,
            pick,
            |layout| layout.new_folder.expect("the folders show"),
            &mut shell,
            &mut comp
        ),
        None
    );
    type_into(&mut picker, pick, "Projects", &mut shell, &mut comp);
    let Some(PickStep::NewFolder { serial, .. }) =
        key(&mut picker, pick, &enter, &mut shell, &mut comp)
    else {
        panic!("the folder is asked to be made");
    };
    assert_eq!(key(&mut picker, pick, &escape, &mut shell, &mut comp), None);
    assert!(picker.window_of(pick).is_some(), "the save stays up");
    picker.folder_made(pick, serial, Ok(()), &mut shell, &mut comp);
    let (_, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/Report.txt", "the document, where it was");
}

/// A window that names no folder leaves the panel to say so, and the save
/// goes back to its name.
#[test]
fn a_declined_drop_leaves_the_panel_saving_again() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let dropped = crate::drag::SaveDrop::Offer {
        window_id: 9,
        serial: 2,
    };
    assert_eq!(
        picker.save_dropped(pick, dropped, &mut shell, &mut comp),
        None
    );
    assert_eq!(
        picker.save_folder_answered((9, 2), None, &mut shell, &mut comp),
        Ok(())
    );
    assert_eq!(picker.take_owed_step(), None);
    let (_, path, _) = asked(press_panel(
        &mut picker,
        pick,
        |layout| layout.save,
        &mut shell,
        &mut comp,
    ));
    assert_eq!(path, "/Report.txt");
}

/// A save dropped on a window that had not yet said whether it takes one saves
/// nothing, and the panel says so on its status line rather than nothing
/// happening at all.
#[test]
fn a_drop_the_window_never_answered_is_stated_not_silent() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    let unanswered = crate::drag::SaveDrop::Unanswered;
    assert_eq!(
        picker.save_dropped(pick, unanswered, &mut shell, &mut comp),
        None
    );
    picker.paint_owed(&mut shell, &mut comp);
    let status = picker
        .panel_for_test(pick, comp.scale(), shell.session().active_theme())
        .expect("a save")
        .status;
    let danger = shell.session().active_theme().palette().danger;
    let content = comp
        .window(picker.window_of(pick).expect("still up"))
        .and_then(tairix_wm::Window::content)
        .expect("painted");
    let stated = (status.left()..status.right()).any(|x| {
        (status.top()..status.bottom()).any(|y| {
            let at = (u32::try_from(x).ok(), u32::try_from(y).ok());
            matches!(at, (Some(x), Some(y)) if content.get(x, y).is_some_and(|pixel| {
                (pixel.r, pixel.g, pixel.b) == (danger.r, danger.g, danger.b)
            }))
        })
    });
    assert!(stated, "the status line states why");
}

/// The folder listing holding the keyboard wears the shared Focus Ring, and
/// gives it up as the keyboard moves on, so which control Tab reached shows.
#[test]
fn the_folder_listing_wears_the_focus_ring_while_it_holds_the_keyboard() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    let ring = shell.session().active_theme().palette().rim_active;
    let tab = pressed(KeyValue::Named(NamedKeyCode::Tab));
    let mut ringed = Vec::new();
    for _ in 0..8 {
        assert_eq!(key(&mut picker, pick, &tab, &mut shell, &mut comp), None);
        picker.paint_owed(&mut shell, &mut comp);
        let content = comp
            .window(picker.window_of(pick).expect("still up"))
            .and_then(tairix_wm::Window::content)
            .expect("painted");
        ringed.push(
            content
                .get(content.width() / 2, 0)
                .is_some_and(|pixel| (pixel.r, pixel.g, pixel.b) == (ring.r, ring.g, ring.b)),
        );
    }
    assert_eq!(
        ringed.iter().filter(|ringed| **ringed).count(),
        1,
        "ringed while it holds the keyboard, once round the panel: {ringed:?}"
    );
}

/// A drop is held to the names the requester writes exactly as *Save* is:
/// a name the spelling refuses saves nowhere.
#[test]
fn a_dropped_save_holds_its_name_as_save_does() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut picker, pick) = begin_save("Report.txt", &mut shell, &mut comp);
    type_into(&mut picker, pick, "a/b", &mut shell, &mut comp);
    let into = || crate::drag::SaveDrop::Folder(String::from("/Docs"));
    assert_eq!(
        picker.save_dropped(pick, into(), &mut shell, &mut comp),
        None
    );
    let backspace = pressed(KeyValue::Named(NamedKeyCode::Backspace));
    for _ in 0..3 {
        assert_eq!(
            key(&mut picker, pick, &backspace, &mut shell, &mut comp),
            None
        );
    }
    type_into(&mut picker, pick, "ok", &mut shell, &mut comp);
    assert_eq!(
        picker.save_dropped(pick, crate::drag::SaveDrop::Nothing, &mut shell, &mut comp),
        None
    );
    let (_, path, _) = asked(picker.save_dropped(pick, into(), &mut shell, &mut comp));
    assert_eq!(path, "/Docs/ok.txt", "the name once it holds");
}

/// Type `text` into pick `pick`.
fn type_into(
    picker: &mut TestPicker,
    pick: PickId,
    text: &str,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) {
    for c in text.chars() {
        assert_eq!(
            key(picker, pick, &pressed(KeyValue::Char(c)), shell, comp),
            None
        );
    }
}

/// A save offers its name, creates a file of it exclusively, and ends with
/// the name the user kept once the open is answered.
#[test]
fn a_save_offers_its_name_and_creates_the_file() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &save_as("notes")), &mut shell, &mut comp)
        .expect("accepted");
    let listing = Scale::ONE.scale_length(tairix_browse::WIN_HEIGHT);
    let compact = window_rect(&comp, wm).height;
    assert!(
        compact < listing,
        "the panel opens with its folders folded away"
    );
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    let expanded = window_rect(&comp, wm).height;
    assert!(
        expanded > compact && expanded - compact <= listing / 2,
        "the listing shows above the panel, at most half an open's height"
    );

    let end = pressed(KeyValue::Named(NamedKeyCode::End));
    assert_eq!(key(&mut picker, pick, &end, &mut shell, &mut comp), None);
    type_into(&mut picker, pick, ".txt", &mut shell, &mut comp);
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let (serial, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!((path.as_str(), access), ("/notes.txt", PickAccess::Create));
    let flags = access.save_flags().expect("a save opens to write");
    assert!(
        flags.contains(tairix_abi::fs::OpenFlags::EXCLUSIVE),
        "an unconfirmed save never overwrites"
    );
    assert!(
        !flags.contains(tairix_abi::fs::OpenFlags::READ),
        "a save is handed nothing to read"
    );
    assert_eq!(
        picker.opened(pick, serial, (Ok(()), None), &mut shell, &mut comp),
        Some(PickEnd::Chosen {
            pick,
            for_window: 7,
            name: String::from("notes.txt"),
        })
    );
    assert_eq!(picker.window_of(pick), None);
}

/// A save in the requester's format refuses a name ending as another type
/// before any file is made, and gives a name with none the format's
/// extension; a name offered ending as another type is offered without it.
#[test]
fn a_save_holds_the_name_to_what_the_requester_writes() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let png = offering(&[save_format(Some(0xB60), &[".png"])], 0);
    let picture = save_held("picture.bmp", &png);
    let (pick, _) = picker
        .begin(&ask(7, &picture), &mut shell, &mut comp)
        .expect("accepted");
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let end = pressed(KeyValue::Named(NamedKeyCode::End));
    assert_eq!(key(&mut picker, pick, &end, &mut shell, &mut comp), None);
    type_into(&mut picker, pick, ".bmp", &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "an ending of another type makes no file"
    );
    assert!(
        picker.window_of(pick).is_some(),
        "the save stays up to say why"
    );
    let backspace = pressed(KeyValue::Named(NamedKeyCode::Backspace));
    for _ in 0..".bmp".len() {
        key(&mut picker, pick, &backspace, &mut shell, &mut comp);
    }
    let (_, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/picture.png", PickAccess::Create),
        "offered without the bitmap's ending, and given the format's"
    );
}

/// A name already ending as the requester's format is taken as typed,
/// whatever its case, its own file type after a comma among the endings.
#[test]
fn a_save_takes_a_name_ending_as_asked_as_typed() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let png = offering(&[save_format(Some(0xB60), &[".png"])], 0);
    let logo = save_held("Logo,B60", &png);
    let (pick, _) = picker
        .begin(&ask(7, &logo), &mut shell, &mut comp)
        .expect("accepted");
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let (_, path, _) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/Logo,B60");
}

/// A save in a format named by an extension still goes into a folder named,
/// and a name whose comma starts no file type takes the extension rather than
/// being refused.
#[test]
fn a_save_held_to_endings_goes_into_a_folder_named() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let png = offering(&[save_format(Some(0xB60), &[".png"])], 0);
    let (pick, _) = picker
        .begin(&ask(7, &save_held("Docs", &png)), &mut shell, &mut comp)
        .expect("accepted");
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "the folder is gone into, not made a file"
    );
    let backspace = pressed(KeyValue::Named(NamedKeyCode::Backspace));
    for _ in 0.."Docs".len() {
        key(&mut picker, pick, &backspace, &mut shell, &mut comp);
    }
    type_into(&mut picker, pick, "Smith, J", &mut shell, &mut comp);
    let (_, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Docs/Smith, J.png", PickAccess::Create)
    );
}

/// A sprite file is named by its file type alone: the save opens on the
/// document's format whatever its name ends in, asks for the name bare, and
/// leaves the folder to type it — recorded where the volume records types,
/// `,ff9` where not — whether or not its name was taken.
#[test]
fn a_sprite_file_is_saved_bare_for_its_folder_to_type() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let formats = offering(
        &[
            save_format(Some(0xB60), &[".png"]),
            save_format(Some(0xFF9), &[]),
        ],
        1,
    );
    let photo = save_held("photo.png", &formats);
    let (pick, _) = picker
        .begin(&ask(7, &photo), &mut shell, &mut comp)
        .expect("accepted");
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let Some(PickStep::Open {
        path,
        access,
        typing,
        ..
    }) = key(&mut picker, pick, &enter, &mut shell, &mut comp)
    else {
        panic!("the save is asked for");
    };
    assert_eq!(
        (path.as_str(), access),
        ("/photo", PickAccess::Create),
        "the PNG's ending is left off a sprite file"
    );
    assert_eq!(
        typing,
        Typing {
            filetype: tairix_abi::fs::Filetype::new(0xFF9),
            bare: true,
        }
    );
}

/// A bare name takes its type's `,xxx` only where the volume records no file
/// type; an exact one is made as it is; one too long once typed is refused.
#[test]
fn a_bare_name_is_finished_by_its_folder() {
    let typing = Typing {
        filetype: tairix_abi::fs::Filetype::new(0xFF9),
        bare: true,
    };
    assert_eq!(typing.leaf("Sprites", true).as_deref(), Some("Sprites"));
    assert_eq!(
        typing.leaf("Sprites", false).as_deref(),
        Some("Sprites,ff9")
    );
    assert_eq!(
        typing.exact().leaf("Sprites", false).as_deref(),
        Some("Sprites")
    );
    assert_eq!(
        Typing::default().leaf("notes", false).as_deref(),
        Some("notes")
    );
    let long = "s".repeat(tairix_abi::FS_NAME_MAX - 2);
    assert!(typing.leaf(&long, true).is_some());
    assert_eq!(typing.leaf(&long, false), None, "too long once typed");
}

/// A name that already names a file is replaced only once the user says so;
/// `Escape` while asked goes back to the name rather than ending the pick.
#[test]
fn a_save_over_a_file_is_asked_about_first() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &save_as("readme.md")), &mut shell, &mut comp)
        .expect("accepted");
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    let tab = pressed(KeyValue::Named(NamedKeyCode::Tab));

    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "asked, not saved"
    );
    let question = picker.question_of(pick).expect("the question is up");
    assert_eq!(
        comp.window(question).expect("on screen").parent(),
        Some(wm),
        "an alert of its own, holding the picker"
    );
    assert_eq!(shell.router().focused(), Some(question));
    assert_eq!(
        on_question(&mut picker, pick, &escape, &mut shell, &mut comp),
        None,
        "Escape goes back to the name"
    );
    assert!(comp.window(question).is_none(), "the question is down");
    assert_eq!(shell.router().focused(), Some(wm));
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "asked again"
    );
    assert_eq!(
        on_question(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "Enter answers the safe button the question opens on"
    );
    assert_eq!(key(&mut picker, pick, &enter, &mut shell, &mut comp), None);
    assert_eq!(
        on_question(&mut picker, pick, &tab, &mut shell, &mut comp),
        None
    );
    let (_, path, access) = asked(on_question(
        &mut picker,
        pick,
        &enter,
        &mut shell,
        &mut comp,
    ));
    assert_eq!((path.as_str(), access), ("/readme.md", PickAccess::Replace));
    let flags = access.save_flags().expect("a save opens to write");
    assert!(
        !flags.contains(tairix_abi::fs::OpenFlags::TRUNCATE),
        "the requester cuts the file once it has written, so an abandoned save loses nothing"
    );
    assert!(
        flags.contains(tairix_abi::fs::OpenFlags::NO_FOLLOW),
        "a planted link cannot redirect it"
    );
}

/// Press `key` on pick `pick`'s question once its buttons have armed.
fn on_question<S: DirectorySource, F: PickSources<S>>(
    picker: &mut SessionPicker<S, F>,
    pick: PickId,
    key: &KeyInput,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) -> Option<PickStep> {
    picker.stamp(0);
    picker.question_key(pick, key, ALERT_ARM_NS, shell, comp)
}

/// The row a listing shows first, at the scale and theme the picker draws.
fn first_picker_row(shell: &DesktopShell) -> Point {
    let row = i32::try_from(picker_rows_top(shell.session().active_theme()))
        .expect("a small chrome height");
    Point::new(4, row)
}

/// While the user is asked whether to replace a file the picker answers
/// nothing: a press on it hands the keyboard to the question, so no yes can
/// land on a file in a folder the user has since gone to.
#[test]
fn a_replace_question_holds_the_picker_until_it_is_answered() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &save_as("readme.md")), &mut shell, &mut comp)
        .expect("accepted");
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "asked about /readme.md"
    );
    let question = picker.question_of(pick).expect("asked");
    let docs = first_picker_row(&shell);
    assert_eq!(tap(&mut picker, pick, docs, &mut shell, &mut comp), None);
    assert_eq!(
        shell.router().focused(),
        Some(question),
        "the press hands the keyboard to the question"
    );
    assert_eq!(picker.question_of(pick), Some(question), "and goes nowhere");
    assert_eq!(
        on_question(&mut picker, pick, &escape, &mut shell, &mut comp),
        None
    );
    assert_eq!(
        tap(&mut picker, pick, docs, &mut shell, &mut comp),
        None,
        "into Docs"
    );
    let (_, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Docs/readme.md", PickAccess::Create),
        "a new file where the user now is, not the one the question named"
    );
}

/// A question whose folder went from under it comes down with the move to
/// the folder above: a yes there would replace a file the user cannot see.
#[test]
fn a_replace_question_ends_when_its_folder_goes() {
    let tree = Rc::new(RefCell::new(TreeSource::fixture()));
    let (mut shell, mut comp) = headless_desktop();
    let shared = Rc::clone(&tree);
    let mut picker = SessionPicker::new(move || SharedTree(Rc::clone(&shared)))
        .starting_at(vec![String::from("Docs")]);
    let (pick, _) = picker
        .begin(&ask(7, &save_as("notes.txt")), &mut shell, &mut comp)
        .expect("accepted");
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(key(&mut picker, pick, &enter, &mut shell, &mut comp), None);
    let question = picker
        .question_of(pick)
        .expect("asked about /Docs/notes.txt");
    tree.borrow_mut().dirs.remove("Docs");
    picker.follow_each(|_| WatchUpdate::Gone, &mut shell, &mut comp);
    assert_eq!(picker.question_of(pick), None, "it went with the folder");
    assert!(comp.window(question).is_none());
}

/// A name found taken only once the picker has moved to another folder is
/// reported, never turned into a question a yes would answer elsewhere.
#[test]
fn a_name_taken_after_the_folder_changed_is_not_asked_about() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(DeferredSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &save_as("fresh.txt")), &mut shell, &mut comp)
        .expect("accepted");
    picker.resume(&mut shell, &mut comp);
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    let docs = first_picker_row(&shell);
    assert_eq!(tap(&mut picker, pick, docs, &mut shell, &mut comp), None);
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let (serial, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/fresh.txt", PickAccess::Create),
        "saved where the listing still showed"
    );
    picker.resume(&mut shell, &mut comp);
    assert_eq!(
        picker.opened(
            pick,
            serial,
            (Err(Errno::AlreadyExists), None),
            &mut shell,
            &mut comp
        ),
        None
    );
    let (_, path, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(
        (path.as_str(), access),
        ("/Docs/fresh.txt", PickAccess::Create),
        "nothing was queued to replace /fresh.txt"
    );
}

/// A name taken after the listing was read is asked about when the exclusive
/// create is refused, and any other refusal leaves the save up to say why.
#[test]
fn a_refused_save_stays_up() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &save_as("fresh.txt")), &mut shell, &mut comp)
        .expect("accepted");
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));

    let (serial, _, access) = asked(key(&mut picker, pick, &enter, &mut shell, &mut comp));
    assert_eq!(access, PickAccess::Create);
    assert_eq!(
        picker.opened(
            pick,
            serial,
            (Err(Errno::AlreadyExists), None),
            &mut shell,
            &mut comp
        ),
        None
    );
    assert!(
        picker.question_of(pick).is_some(),
        "the user is asked instead"
    );
    let tab = pressed(KeyValue::Named(NamedKeyCode::Tab));
    assert_eq!(
        on_question(&mut picker, pick, &tab, &mut shell, &mut comp),
        None
    );
    let (serial, _, access) = asked(on_question(
        &mut picker,
        pick,
        &enter,
        &mut shell,
        &mut comp,
    ));
    assert_eq!(access, PickAccess::Replace);
    assert_eq!(
        picker.opened(
            pick,
            serial,
            (Err(Errno::PermissionDenied), None),
            &mut shell,
            &mut comp
        ),
        None
    );
    assert!(
        picker.window_of(pick).is_some(),
        "and told why it was not saved"
    );
}

/// Naming a folder goes into it and offers the name again, a name that is not
/// one is refused where it was typed, and clicking a file offers its name.
#[test]
fn a_save_names_folders_files_and_nonsense_in_place() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let (pick, wm) = picker
        .begin(&ask(7, &save_as("")), &mut shell, &mut comp)
        .expect("accepted");
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));

    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "an empty name is refused"
    );
    type_into(&mut picker, pick, "a/b", &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "so is a path"
    );
    for _ in 0..3 {
        key(
            &mut picker,
            pick,
            &pressed(KeyValue::Named(NamedKeyCode::Backspace)),
            &mut shell,
            &mut comp,
        );
    }
    type_into(&mut picker, pick, "Docs", &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "a folder is gone into"
    );
    assert_eq!(task_title(&shell, wm), "view \u{2014} Save as: /Docs");

    // The only row in `Docs/` is `notes.txt`: a click offers its name, which
    // then names a file to replace.
    show_folders(&mut picker, pick, &mut shell, &mut comp);
    let theme = shell.session().active_theme();
    let row = i32::try_from(picker_rows_top(theme)).expect("a small chrome height");
    assert_eq!(
        tap(&mut picker, pick, Point::new(4, row), &mut shell, &mut comp),
        None
    );
    assert_eq!(
        key(&mut picker, pick, &enter, &mut shell, &mut comp),
        None,
        "asked to replace it"
    );
    let tab = pressed(KeyValue::Named(NamedKeyCode::Tab));
    assert_eq!(
        on_question(&mut picker, pick, &tab, &mut shell, &mut comp),
        None
    );
    let (_, path, access) = asked(on_question(
        &mut picker,
        pick,
        &enter,
        &mut shell,
        &mut comp,
    ));
    assert_eq!(
        (path.as_str(), access),
        ("/Docs/notes.txt", PickAccess::Replace)
    );
}

/// Two applications' picks are up at once and conclude on their own: each
/// answer names its own pick, and one for a pick reaches neither the other nor
/// a pick that has closed.
#[test]
fn two_applications_picks_conclude_independently() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let paint = PickAsk {
        speaker: "Paint",
        ..ask(7, &OPEN)
    };
    let files = PickAsk {
        speaker: "Files",
        ..ask(9, &OPEN)
    };
    let (first, _) = picker
        .begin(&paint, &mut shell, &mut comp)
        .expect("accepted");
    let (second, _) = picker
        .begin(&files, &mut shell, &mut comp)
        .expect("opened beside it");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, first, &down, &mut shell, &mut comp);
    key(&mut picker, first, &down, &mut shell, &mut comp);
    let (one, path, _) = asked(key(&mut picker, first, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/readme.md");
    key(&mut picker, second, &down, &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, second, &enter, &mut shell, &mut comp),
        None,
        "into Docs, the first pick's walk moving nothing here"
    );
    key(&mut picker, second, &down, &mut shell, &mut comp);
    let (two, path, _) = asked(key(&mut picker, second, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/Docs/notes.txt");
    assert_eq!(
        picker.opened(second, one, (Ok(()), None), &mut shell, &mut comp),
        None,
        "one pick's answer is not another's"
    );
    assert_eq!(
        picker.opened(second, two, (Ok(()), None), &mut shell, &mut comp),
        Some(PickEnd::Chosen {
            pick: second,
            for_window: 9,
            name: String::from("notes.txt"),
        })
    );
    assert!(
        picker.window_of(first).is_some(),
        "the first still waits for its own"
    );
    assert_eq!(
        picker.opened(first, one, (Ok(()), None), &mut shell, &mut comp),
        Some(PickEnd::Chosen {
            pick: first,
            for_window: 7,
            name: String::from("readme.md"),
        })
    );
    assert_eq!(
        picker.opened(first, one, (Ok(()), None), &mut shell, &mut comp),
        None,
        "an answer for a pick that has closed is nobody's"
    );
    assert!(!picker.is_open());
}

/// A pick whose application had not earned the front opens beneath the window
/// with the keyboard and leaves the keyboard there, still the user's to take.
#[test]
fn a_pick_without_the_front_opens_beneath_without_the_keyboard() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    for window_id in [7, 9] {
        let (_, wm) = picker
            .begin(&ask(window_id, &OPEN), &mut shell, &mut comp)
            .expect("accepted");
        assert_eq!(
            shell.router().focused(),
            Some(wm),
            "earned, it takes the keyboard"
        );
    }
    let front = shell.router().focused();
    let unearned = PickAsk {
        focus: false,
        ..ask(11, &OPEN)
    };
    let (third, beneath) = picker
        .begin(&unearned, &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(
        shell.router().focused(),
        front,
        "the keyboard stays where it was"
    );
    let slot = slot_origin(&shell, &comp, beneath, 2);
    let inside = Point::new(slot.x + 8, slot.y + 40);
    assert_eq!(
        comp.window_at(inside),
        front,
        "it waits beneath the window in front"
    );
    assert!(picker.window_of(third).is_some());
    assert!(
        picker.holds_keyboard(Some(beneath)),
        "and is the user's to take"
    );
}

/// A pick refused — the desktop showing all it may, or the window already
/// asking — records nothing: no window, no task and no pick, so the next pick
/// that fits is numbered on from the last one opened.
#[test]
fn a_refused_pick_records_nothing() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let mut last = None;
    for window_id in (1..).take(PICKS_MAX) {
        let (pick, _) = picker
            .begin(&ask(window_id, &OPEN), &mut shell, &mut comp)
            .expect("within the bound");
        last = Some(pick);
    }
    let tasks = |shell: &DesktopShell| shell.session().taskbar().tasks().entries().len();
    let (windows, listed) = (comp.window_count(), tasks(&shell));
    assert_eq!(
        picker.begin(&ask(99, &OPEN), &mut shell, &mut comp),
        Err(Errno::Busy)
    );
    assert_eq!(
        picker.begin(&ask(1, &OPEN), &mut shell, &mut comp),
        Err(Errno::AlreadyExists)
    );
    assert_eq!((comp.window_count(), tasks(&shell)), (windows, listed));
    picker.abort_for(1, &mut shell, &mut comp);
    let (next, _) = picker
        .begin(&ask(99, &OPEN), &mut shell, &mut comp)
        .expect("room again");
    let last = last.expect("picks opened");
    assert_eq!(next.get(), last.get() + 1, "the refusals minted nothing");
}

/// The keyboard moves between picks as the user moves it, each picker's keys
/// its own, and a picker closing with it hands it back to the window that
/// asked rather than to another picker.
#[test]
fn the_keyboard_moves_between_picks_and_goes_back_to_who_asked() {
    let (mut shell, mut comp) = headless_desktop();
    let painting = shell
        .open_window(&mut comp, Point::new(10, 300), app_surface(), "Paint")
        .expect("the window opens");
    let listing = shell
        .open_window(&mut comp, Point::new(300, 300), app_surface(), "Files")
        .expect("the window opens");
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let asks = [
        PickAsk {
            held: Some(painting),
            ..ask(7, &OPEN)
        },
        PickAsk {
            held: Some(listing),
            ..ask(9, &OPEN)
        },
    ];
    let (one, first) = picker
        .begin(&asks[0], &mut shell, &mut comp)
        .expect("accepted");
    let (two, second) = picker
        .begin(&asks[1], &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(shell.router().focused(), Some(second));
    // A press on the first picker where the second does not cover it.
    let left = slot_origin(&shell, &comp, first, 0);
    let at = Point::new(left.x + 4, left.y + 200);
    shell.handle(moved(at.x, at.y), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    assert_eq!(shell.router().focused(), Some(first));
    assert_eq!(picker.shown_in(first), Some(one), "its keys are its own");
    assert!(picker.holds_keyboard(shell.router().focused()));
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert!(key(&mut picker, one, &escape, &mut shell, &mut comp).is_some());
    assert_eq!(
        shell.router().focused(),
        Some(painting),
        "back to the window that asked, not to the other picker"
    );
    assert!(!picker.holds_keyboard(shell.router().focused()));
    assert!(picker.cancel(two, &mut shell, &mut comp).is_some());
    assert_eq!(
        shell.router().focused(),
        Some(painting),
        "a picker closing without the keyboard leaves it where it is"
    );
}

/// Nothing that may draw over windows stands over a file choice while any pick
/// is open, however many are and whichever has the keyboard: the desktop
/// layer comes back only with the last.
#[test]
fn the_desktop_layer_waits_for_the_last_pick_to_close() {
    let (mut shell, mut comp) = headless_desktop();
    let lock = ScreenLock::new();
    let confirm = ConfirmPrompt::new();
    let elevate = AuthorisePrompt::new();
    let resolution = crate::ResolutionPrompt::new();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let up = |picker: &SessionPicker<_, _>| {
        crate::trusted_up(&lock, picker, (&confirm, &elevate, &resolution))
    };
    assert!(!up(&picker));
    let (first, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    picker
        .begin(&ask(9, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    assert!(up(&picker));
    assert!(picker.cancel(first, &mut shell, &mut comp).is_some());
    assert!(up(&picker), "one pick still shows a file choice");
    picker.abort_for(9, &mut shell, &mut comp);
    assert!(!up(&picker), "the layer may come back with the last");
}

/// Nothing one pick is answered reaches another: a menu its panel opened, and
/// the folder a window names for a save dropped on it, go to the pick named.
#[test]
fn nothing_crosses_between_picks() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker: TestPicker = SessionPicker::new(TreeSource::fixture);
    let holiday = save_held("Holiday.png", &png_or_jpeg());
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let (one, _) = picker
        .begin(&ask(7, &holiday), &mut shell, &mut comp)
        .expect("accepted");
    let (two, _) = picker
        .begin(&ask(9, &holiday), &mut shell, &mut comp)
        .expect("accepted");
    let Some(PickStep::Menu { pick, .. }) = press_panel(
        &mut picker,
        two,
        |layout| layout.format_box.expect("two formats"),
        &mut shell,
        &mut comp,
    ) else {
        panic!("the format menu is asked for");
    };
    assert_eq!(pick, two, "for the pick whose panel was pressed");
    let jpg = tairix_abi::window_ipc::AppMenuItemId::for_index(1).expect("an id");
    picker.menu_answered(one, &ChainOutcome::Chosen(jpg), &mut shell, &mut comp);
    picker.menu_answered(two, &ChainOutcome::Chosen(jpg), &mut shell, &mut comp);
    let (_, path, _) = asked(key(&mut picker, one, &enter, &mut shell, &mut comp));
    assert_eq!(
        path, "/Holiday.png",
        "a menu another pick opened chose nothing here"
    );
    let (_, path, _) = asked(key(&mut picker, two, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/Holiday.jpg");
    picker.abort_for(7, &mut shell, &mut comp);
    picker.abort_for(9, &mut shell, &mut comp);

    let (one, _) = picker
        .begin(&ask(7, &holiday), &mut shell, &mut comp)
        .expect("accepted");
    let (two, _) = picker
        .begin(&ask(9, &holiday), &mut shell, &mut comp)
        .expect("accepted");
    for (pick, serial) in [(one, 4), (two, 6)] {
        let dropped = crate::drag::SaveDrop::Offer {
            window_id: 5,
            serial,
        };
        assert_eq!(
            picker.save_dropped(pick, dropped, &mut shell, &mut comp),
            None
        );
    }
    let docs = Some(String::from("/Docs"));
    assert_eq!(
        picker.save_folder_answered((5, 6), docs, &mut shell, &mut comp),
        Ok(())
    );
    let Some(PickStep::Open { pick, path, .. }) = picker.take_owed_step() else {
        panic!("the save the folder was named for is owed its open");
    };
    assert_eq!((pick, path.as_str()), (two, "/Docs/Holiday.png"));
    assert!(
        picker.awaits_drop(one, 5, 4),
        "the other still waits for its own folder"
    );
}

/// Each picker's title names the application it asks for first, as the window
/// channel attests it, so two up at once are told apart; the session's own
/// says it is the desktop's.
#[test]
fn each_pickers_title_names_its_requester() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let title = task_title;
    let save = save_as("notes.txt");
    let asks = [
        PickAsk {
            speaker: "Paint",
            ..ask(7, &OPEN)
        },
        PickAsk {
            speaker: "TextEdit",
            ..ask(9, &save)
        },
    ];
    let (_, painting) = picker
        .begin(&asks[0], &mut shell, &mut comp)
        .expect("accepted");
    let (_, editing) = picker
        .begin(&asks[1], &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(title(&shell, painting), "Paint \u{2014} Choose a file: /");
    assert_eq!(title(&shell, editing), "TextEdit \u{2014} Save as: /");
    let sound = Requester::Sound(tairix_abi::sound_cue::SoundEvent::Error);
    let own = picker
        .begin_for(sound, &OPEN, &mut shell, &mut comp)
        .expect("accepted");
    let desktop = picker.window_of(own).expect("showing");
    assert_eq!(title(&shell, desktop), "Desktop \u{2014} Choose a file: /");
}

/// A picker of its own takes the lowest cascade slot free, so one closing
/// leaves its place to the next.
#[test]
fn a_picker_takes_the_lowest_cascade_slot_free() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    for window_id in [7, 8, 9] {
        picker
            .begin(&ask(window_id, &OPEN), &mut shell, &mut comp)
            .expect("accepted");
    }
    picker.abort_for(8, &mut shell, &mut comp);
    let (_, wm) = picker
        .begin(&ask(10, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let left = slot_origin(&shell, &comp, wm, 1);
    assert_eq!(
        comp.window(wm).expect("live").origin(),
        left,
        "the slot window 8's pick left"
    );
}

/// A click on a picker before it has been on screen for the arm delay chooses
/// nothing — it was aimed at what was there before — and one after does.
#[test]
fn a_pickers_clicks_arm_once_it_has_been_seen() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let row = first_picker_row(&shell);
    let armed = 1_000 + ALERT_ARM_NS;
    assert_eq!(
        picker.handle_click(pick, row, armed, &mut shell, &mut comp),
        None,
        "not yet seen on screen"
    );
    picker.stamp(1_000);
    assert_eq!(
        picker.handle_click(pick, row, armed - 1, &mut shell, &mut comp),
        None,
        "begun as it appeared"
    );
    assert_eq!(
        picker.handle_click(pick, row, armed, &mut shell, &mut comp),
        None,
        "into Docs"
    );
    assert_eq!(
        asked_path(picker.handle_click(pick, row, armed, &mut shell, &mut comp)),
        "/Docs/notes.txt",
        "the early clicks moved nothing"
    );
}

/// An Enter on a picker before it has been on screen for the arm delay
/// chooses nothing, as a click does, and one after does.
#[test]
fn a_pickers_enter_arms_once_it_has_been_seen() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (pick, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let armed = 1_000 + ALERT_ARM_NS;
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    picker.stamp(1_000);
    for _ in 0..2 {
        picker.handle_key(pick, &down, armed - 1, &mut shell, &mut comp);
    }
    assert_eq!(
        picker.handle_key(pick, &enter, armed - 1, &mut shell, &mut comp),
        None,
        "begun as it appeared"
    );
    assert_eq!(
        asked_path(picker.handle_key(pick, &enter, armed, &mut shell, &mut comp)),
        "/readme.md",
        "the early Enter chose nothing, so the pick was still open"
    );
}

/// The picker is announced only once a presented frame carried its rows and
/// its choosing input has armed, on the wake its arm falls due if no frame
/// follows. Regression: it was announced on the first frame, so a click it
/// invited landed in the arm delay and was dropped.
#[test]
fn the_picker_witness_waits_for_its_arm() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    picker.stamp(1_000);
    let armed = 1_000 + ALERT_ARM_NS;
    let mut shown = 0;
    picker.report_newly_shown(1_000, true, || shown += 1);
    assert_eq!(shown, 0, "on screen, not yet armed");
    assert_eq!(
        picker.shown_deadline(),
        Some(armed),
        "a wake is owed at the arm"
    );
    picker.report_newly_shown(armed - 1, false, || shown += 1);
    assert_eq!(shown, 0);
    picker.report_newly_shown(armed, false, || shown += 1);
    assert_eq!(
        shown, 1,
        "announced on the arm's wake, with nothing presented"
    );
    assert_eq!(picker.shown_deadline(), None);
}

/// A picker the user cannot see gives its pixels back under memory pressure
/// and is painted whole from its state once it shows again; one on screen
/// keeps them.
#[test]
fn a_hidden_picker_gives_its_pixels_back() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (_, shown) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let (_, hidden) = picker
        .begin(&ask(9, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    let pixels = |comp: &Compositor, wm: WindowId| {
        comp.window(wm)
            .and_then(tairix_wm::Window::content)
            .map(|held| held.pixels().to_vec())
    };
    let painted = pixels(&comp, hidden).expect("painted as it opened");
    assert_eq!(picker.release_hidden(&mut comp), 0, "both are on screen");
    assert!(comp.set_visible(hidden, false));
    assert!(picker.release_hidden(&mut comp) > 0);
    assert_eq!(pixels(&comp, hidden), None, "given back");
    assert!(
        pixels(&comp, shown).is_some(),
        "the one on screen keeps them"
    );
    assert!(comp.set_visible(hidden, true));
    picker.paint_owed(&mut shell, &mut comp);
    assert_eq!(
        pixels(&comp, hidden),
        Some(painted),
        "painted whole from its state"
    );
}

/// The sources of picks on two volumes, one hung: pick `hung` reads a volume
/// whose listings never land, and every other pick the tree.
struct Volumes {
    hung: PickId,
}

/// A directory source on a volume that may have hung.
enum Volume {
    Hung,
    Live(TreeSource),
}

impl DirectorySource for Volume {
    fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
        match self {
            Self::Hung => Ok(Listing::Pending),
            Self::Live(tree) => tree.list(components),
        }
    }
}

impl PickSources<Volume> for Volumes {
    fn source_for(&mut self, pick: PickId) -> Volume {
        if pick == self.hung {
            Volume::Hung
        } else {
            Volume::Live(TreeSource::fixture())
        }
    }
}

/// A listing that never lands — its volume hung — holds only the pick
/// reading it: another pick lists, is announced and concludes while it waits,
/// and it stays the user's to dismiss.
#[test]
fn a_hung_volume_stalls_only_its_own_picks() {
    let (mut shell, mut comp) = headless_desktop();
    let mut picker = SessionPicker::new(Volumes {
        hung: PickId::numbered(1),
    });
    let (stalled, _) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("a pick waits on its listing");
    let (live, _) = picker
        .begin(&ask(9, &OPEN), &mut shell, &mut comp)
        .expect("another opens beside it");
    let mut shown = 0;
    presented(&mut picker, &mut shown);
    assert_eq!(shown, 1, "only the pick with rows to choose from");
    let down = pressed(KeyValue::Named(NamedKeyCode::Down));
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    key(&mut picker, stalled, &down, &mut shell, &mut comp);
    assert_eq!(
        key(&mut picker, stalled, &enter, &mut shell, &mut comp),
        None,
        "nothing to choose while it waits"
    );
    key(&mut picker, live, &down, &mut shell, &mut comp);
    key(&mut picker, live, &down, &mut shell, &mut comp);
    let (serial, path, _) = asked(key(&mut picker, live, &enter, &mut shell, &mut comp));
    assert_eq!(path, "/readme.md");
    picker.resume(&mut shell, &mut comp);
    assert!(picker
        .opened(live, serial, (Ok(()), None), &mut shell, &mut comp)
        .is_some());
    assert!(
        picker.window_of(stalled).is_some(),
        "the hung pick still waits"
    );
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert!(key(&mut picker, stalled, &escape, &mut shell, &mut comp).is_some());
    assert!(!picker.is_open());
}

/// A fake app-data service standing in for the library-admin command's
/// published scope, holding `overlay` when the account has one.
///
/// It speaks the real `appdata-v1` codec, so the session's foreign read goes
/// over the wire the service actually answers rather than a mock of it. The
/// word it is built with selects nothing: a published scope has no
/// bundle-shipped layer.
fn library_host(overlay: Option<&str>) -> tairix_appdata::fake::FakeService {
    let service = tairix_appdata::fake::FakeService::for_word("desktop");
    match overlay {
        Some(text) => service.with_foreign(LIBRARY_PUBLISHER, text),
        None => service,
    }
}

/// The bundles are **discovered**, not taken from the program library: an
/// installed bundle nobody listed there still declares its file types and still
/// names itself on the icon bar, and a row naming a bundle that is not installed
/// contributes nothing. Nor is the library read by the walk, which is long: the
/// two are read apart so neither waits for the other.
#[test]
fn the_walk_finds_what_is_installed_whatever_the_library_lists() {
    let machine_conf = "os.tairix.editor.name = Editor\nos.tairix.editor.bundle = /System/Applications/editor.app\nos.tairix.editor.category = Office\nos.tairix.ghost.name = Ghost\nos.tairix.ghost.bundle = /System/Applications/ghost.app\nos.tairix.ghost.category = Office\n";
    let mut reader = MemoryAssets::default()
        .with(LIBRARY_PATH, machine_conf.as_bytes())
        .with(
            "/System/Applications/editor.app/AppInfo",
            &manifest_fixture(EDITOR_ID, "Editor", None),
        )
        .with(
            "/System/Applications/view.app/AppInfo",
            &manifest_fixture("os.tairix.view", "View", None),
        );

    let programs = load_installed(&reader, None);
    assert_eq!(programs.warning, None);
    assert_eq!(reader.reads(LIBRARY_PATH), 0);

    let mut claimed: Vec<&str> = programs
        .associations
        .iter()
        .map(tairix_browse::AppAssociation::bundle_path)
        .collect();
    claimed.sort_unstable();
    assert_eq!(
        claimed,
        [
            "/System/Applications/editor.app",
            "/System/Applications/view.app"
        ],
        "every installed bundle claims its types; the catalogued ghost claims none"
    );

    assert_eq!(
        programs.bundles.path_of(&attested(EDITOR_ID)),
        Some("/System/Applications/editor.app")
    );
    assert_eq!(
        programs.bundles.path_of(&attested("os.tairix.view")),
        Some("/System/Applications/view.app"),
        "an uncatalogued bundle still names itself"
    );
    assert_eq!(
        programs.bundles.path_of(&attested("os.tairix.ghost")),
        None,
        "a catalogue row with no installed bundle attributes nothing"
    );
    let manifest = "/System/Applications/editor.app/AppInfo";
    assert_eq!(reader.reads(manifest), 1, "one read per installed bundle");

    let library = load_library(&mut reader, &mut library_host(None));
    assert_eq!(library.catalog.len(), 2);
    assert_eq!(
        reader.reads(manifest),
        1,
        "nor does the library read a bundle"
    );
}

/// A store that cannot be listed has the desktop act on nothing the walk found
/// before it, and say so; a component asked of alone answers as the walk would.
#[test]
fn a_refused_walk_finds_nothing_and_one_bundle_can_be_asked_of_alone() {
    const VIEW: &str = "/System/Applications/view.app";
    let installed = MemoryAssets::default()
        .with(
            &format!("{VIEW}/AppInfo"),
            &manifest_fixture("os.tairix.view", "View", None),
        )
        .with("/System/Applications/torn.app/AppInfo", b"not a manifest");
    let walk = load_installed(&installed, None).bundles;
    assert!(walk.identity_of(VIEW).is_some());
    assert!(is_installed(&installed, VIEW));
    for absent in [
        "/System/Applications/torn.app",
        "/System/Applications/no.app",
    ] {
        assert!(walk.identity_of(absent).is_none(), "{absent}");
        assert!(!is_installed(&installed, absent), "{absent}");
    }

    let refused = load_installed(&installed.with_unlistable("/System/Services"), None);
    let warning = refused.warning.expect("the refusal is stated");
    assert!(warning.contains("could not be listed"), "{warning}");
    assert!(refused.associations.is_empty() && refused.bundles.identity_of(VIEW).is_none());
}

/// What a program may ask of the desktop is judged by its manifest, so one opened
/// from the library before the installed bundles are known is started when they
/// are: once, however often it was pressed meanwhile, and whatever the walk found.
#[test]
fn a_program_opened_before_the_walk_lands_is_started_when_it_does() {
    let entry = |name: &str| EntryId::new(&format!("os.tairix.{name}")).expect("id");
    let walk = || load_installed(&MemoryAssets::default(), None);
    let mut programs = Programs::new();
    for name in ["write", "chess", "write"] {
        assert_eq!(programs.open(entry(name)), None);
    }
    assert!(programs.take_opened().is_empty() && !programs.take_adopted());
    assert!(programs.known().is_none());

    assert_eq!(programs.adopt(walk()), None);
    assert!(
        programs.take_adopted(),
        "a slot no bundle names is told so by the walk's end"
    );
    assert!(programs.known().is_some_and(<[_]>::is_empty));
    assert_eq!(programs.take_opened(), [entry("write"), entry("chess")]);
    assert!(programs.take_opened().is_empty());
    assert_eq!(programs.open(entry("write")), Some(entry("write")));

    assert_eq!(programs.adopt(walk()), None);
    assert!(!programs.take_adopted(), "it found what was known");
}

/// A running service is a process whose window takes a slot and a title band
/// like any other, so the identity index walks the service store too, ranked
/// with the read-only system stores: a bundle planted in a writable store
/// cannot claim a shipped service's identity. A service opens no file, so it
/// names no association.
#[test]
fn the_service_store_names_its_bundles_identities_and_no_file_types() {
    const SWITCHBOARD: &str = "/System/Services/switchboard.app";
    let reader = MemoryAssets::default()
        .with(
            &format!("{SWITCHBOARD}/AppInfo"),
            &iconless_manifest_fixture("os.tairix.switchboard", "Switchboard"),
        )
        .with(
            "/Users/ada/Applications/planted.app/AppInfo",
            &manifest_fixture("os.tairix.switchboard", "Planted", None),
        )
        .with(
            "/System/Applications/view.app/AppInfo",
            &manifest_fixture("os.tairix.view", "View", None),
        );

    let programs = load_installed(&reader, Some("/Users/ada"));
    assert_eq!(programs.warning, None);
    assert_eq!(
        programs.bundles.path_of(&attested("os.tairix.switchboard")),
        Some(SWITCHBOARD),
        "the shipped service outranks a planted claim to its identity"
    );
    let claimed: Vec<&str> = programs
        .associations
        .iter()
        .map(tairix_browse::AppAssociation::bundle_path)
        .collect();
    assert!(!claimed.contains(&SWITCHBOARD), "a service opens no file");
    assert!(claimed.contains(&"/System/Applications/view.app"));
}

#[test]
fn load_library_merges_the_machine_store_and_the_published_overlay() {
    let machine_conf = "os.tairix.editor.name = Editor\nos.tairix.editor.bundle = /System/Applications/editor.app\nos.tairix.editor.category = Office\n";
    let user_conf = "os.tairix.editor.name = My Editor\nos.tairix.files.name = Files\nos.tairix.files.bundle = /System/Applications/files.app\nos.tairix.files.category = Office\n";

    // (a) neither layer present -> empty catalog, no warnings. An
    // application that publishes nothing is the ordinary fresh-account state
    // and is deliberately indistinguishable from one that has never run.
    let mut host = library_host(None);
    let loaded = load_library(&mut MemoryAssets::default(), &mut host);
    assert!(loaded.catalog.is_empty());
    assert!(loaded.warnings.is_empty());

    // (b) machine store reads -> entries listed
    let mut reader = MemoryAssets::default().with(LIBRARY_PATH, machine_conf.as_bytes());
    let mut host = library_host(None);
    let loaded = load_library(&mut reader, &mut host);
    assert_eq!(loaded.catalog.len(), 1);
    assert!(loaded.warnings.is_empty());

    // (c) the published overlay merges over it (the overlay's name wins)
    let mut host = library_host(Some(user_conf));
    let loaded = load_library(&mut reader, &mut host);
    assert_eq!(loaded.catalog.len(), 2);
    let record = loaded
        .catalog
        .get(&EntryId::new("os.tairix.editor").unwrap())
        .unwrap();
    let tairix_proglib::Record::Entry(entry) = record else {
        panic!("expected entry")
    };
    assert_eq!(entry.name().as_str(), "My Editor");

    // (d) a machine store the registry refuses -> empty catalog + warning
    let mut reader = MemoryAssets::default().with(LIBRARY_PATH, b"malformed");
    let mut host = library_host(None);
    let loaded = load_library(&mut reader, &mut host);
    assert!(loaded.catalog.is_empty());
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].contains(LIBRARY_PATH));
    assert!(loaded.warnings[0].ends_with("; using an empty catalog\n"));

    // (e) a machine store past the format's own document bound
    let mut reader = MemoryAssets::default().with(
        LIBRARY_PATH,
        &vec![b'a'; tairix_appconf::MAX_DOCUMENT_LEN + 1],
    );
    let mut host = library_host(None);
    let loaded = load_library(&mut reader, &mut host);
    assert!(loaded.catalog.is_empty());
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].contains("too large"));

    // (f) non-UTF-8
    let mut reader = MemoryAssets::default().with(LIBRARY_PATH, b"\xff\xfe");
    let mut host = library_host(None);
    let loaded = load_library(&mut reader, &mut host);
    assert!(loaded.catalog.is_empty());
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].contains("not valid UTF-8"));

    // (g) the overlay alone: its editor line names no bundle, so it is a
    // patch, and a patch whose identifier no layer declares is discarded by
    // the merge. Its own declaration (files) stands.
    let mut host = library_host(Some(user_conf));
    let loaded = load_library(&mut MemoryAssets::default(), &mut host);
    assert_eq!(loaded.catalog.len(), 1);
    assert!(
        loaded
            .catalog
            .entry(&EntryId::new("os.tairix.files").unwrap())
            .is_some(),
        "the overlay's own declaration stands without a machine store"
    );

    // (h) an overlay the session could not reach at all is its own warning:
    // that is the caller's refusal, not the publisher's silence.
    let mut host = library_host(None);
    host.refusal().set(Some(Errno::DeviceOffline));
    let loaded = load_library(&mut MemoryAssets::default(), &mut host);
    assert!(loaded.catalog.is_empty());
    assert_eq!(loaded.warnings.len(), 1);
    assert!(loaded.warnings[0].contains(LIBRARY_PUBLISHER));
    assert!(loaded.warnings[0].contains("DeviceOffline"));
}

#[test]
fn an_open_launcher_shows_the_library_and_the_facts_that_land_under_it() {
    let mut shell = shell();
    let mut comp = compositor();

    let cat1 = catalog(&[("write", "Write", LibraryCategory::Office)]);
    hand_library(&mut shell, &mut comp, cat1);
    assert_eq!(shell.session().taskbar().library().catalog().len(), 1);

    // Open popup.
    shell.handle(moved(24, 1060), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert!(shell.session().taskbar().library().is_open());
    let listed = |shell: &DesktopShell| -> usize {
        shell
            .session()
            .taskbar()
            .library()
            .sections()
            .iter()
            .map(|section| section.items.len())
            .sum()
    };
    assert_eq!(listed(&shell), 1);

    // Refresh in place.
    let cat2 = office_and_games();
    hand_library(&mut shell, &mut comp, cat2);
    assert_eq!(shell.session().taskbar().library().catalog().len(), 3);
    assert!(
        shell.session().taskbar().library().is_open(),
        "popup stays open"
    );
    assert_eq!(listed(&shell), 3, "and lists what was handed over");

    comp.composite();
    let write = EntryId::new("os.tairix.write").expect("id");
    let facts = tairix_taskbar::AppIdentity {
        purpose: Some(String::from("Writes letters")),
        ..tairix_taskbar::AppIdentity::default()
    };
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_facts(alloc::collections::BTreeMap::from([(write, facts)]));
    shell.present(&mut comp);
    assert!(comp.has_damage(), "facts landing alone are drawn");
}

#[test]
fn shell_raise_window_shows_and_focuses_tracked_tasks() {
    let mut shell = shell();
    let mut comp = compositor();

    let id = shell
        .open_window(&mut comp, Point::new(200, 200), app_surface(), "Files")
        .unwrap();

    // Minimised from its title bar, so it is hidden and unfocused.
    assert!(shell.minimize_window(&mut comp, id));
    assert!(!comp.window(id).unwrap().is_visible());
    assert_eq!(shell.router().focused(), None);

    // Raised again — what a chosen picker cell asks for.
    assert!(shell.raise_window(&mut comp, id));
    assert!(comp.window(id).unwrap().is_visible());
    assert_eq!(shell.router().focused(), Some(id));
}

/// A raise brings the window's own transients up with it, so the keyboard must
/// land on the sheet that ended up on top and not on the window underneath it.
///
/// Focusing the owner instead is how a key reaches an application's client
/// while that client's modal sheet is still on screen — nothing dismisses the
/// sheet, because a picker cell is not a press on the client — so the
/// application would run a menu accelerator behind its own open sheet.
#[test]
fn shell_raise_window_focuses_the_sheet_its_window_has_open() {
    let mut shell = shell();
    let mut comp = compositor();

    let id = shell
        .open_window(&mut comp, Point::new(200, 200), app_surface(), "Terminal")
        .unwrap();
    let wm = comp.window(id).map(|_| id).expect("the window is placed");
    let sheet = shell
        .open_popup_window(&mut comp, wm, Point::new(210, 210), app_surface())
        .expect("the parent is a window");
    assert_eq!(shell.router().focused(), Some(sheet));

    // The bar's hover picker chooses the owner's window.
    assert!(shell.raise_window(&mut comp, id));

    assert_eq!(
        shell.router().focused(),
        Some(sheet),
        "the raise focused the window behind its own open sheet"
    );
}

#[test]
fn full_launch_flow() {
    let mut shell = shell();
    let mut comp = compositor();
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(catalog(&[("calc", "Calc", LibraryCategory::Office)]));

    // Open popup.
    shell.handle(moved(24, 1060), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);

    // A press on a program arms the click; the launch is the release that
    // follows without the pointer leaving it.
    let at = library_program_at(&shell, "Calc");
    let outcome = shell.handle(moved(at.x, at.y), &mut comp, 0);
    assert_eq!(outcome, ShellOutcome::Ignored);
    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Ignored
    );
    let outcome = shell.handle(PRIMARY_RELEASE, &mut comp, 0);

    let ShellOutcome::Taskbar(TaskbarResponse::LibraryLaunch { entry }) = outcome else {
        panic!("expected launch, got {outcome:?}");
    };
    assert_eq!(entry.as_str(), "os.tairix.calc");
}

#[test]
fn the_entry_menus_shortcut_row_asks_the_embedder_to_make_one() {
    let mut shell = shell();
    let mut comp = compositor();
    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(catalog(&[("chess", "Chess", LibraryCategory::Games)]));

    // Open the popup, then ask for the program's own context menu.
    shell.handle(moved(24, 1060), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    let at = library_program_at(&shell, "Chess");
    shell.handle(moved(at.x, at.y), &mut comp, 0);
    let ShellOutcome::Taskbar(TaskbarResponse::OpenMenu(request)) =
        shell.handle(SECONDARY_PRESS, &mut comp, 0)
    else {
        panic!("a secondary press on a library program asked for no menu");
    };

    // The shortcut row, found by the label its one definition gives it.
    let answered = choose_bar_menu_row(&mut shell, &mut comp, request, EntryRow::Shortcut.label());

    let Some(TaskbarResponse::CreateDesktopShortcut { entry }) = answered else {
        panic!("expected a shortcut request, got {answered:?}");
    };
    assert_eq!(entry.as_str(), "os.tairix.chess");
    assert!(
        !shell.session().taskbar().library().is_open(),
        "the modal popup gets out of the way of the icon it just asked for"
    );
}

#[test]
fn the_strip_groups_windows_under_the_process_that_owns_them() {
    let mut service = AppBarService::new();
    let one = window_owner(1);
    let two = window_owner(2);
    let windows = vec![(one, TaskId(0)), (two, TaskId(1)), (one, TaskId(2))];
    let strip = service.strip(
        &windows,
        |owner| (owner == one).then(|| String::from("/System/Applications/terminal.app")),
        &BundleIndex::new(),
    );
    assert_eq!(strip.len(), 2, "one slot per process, not per window");
    assert_eq!(strip[0].owner, one);
    assert_eq!(
        strip[0].bundle.as_deref(),
        Some("/System/Applications/terminal.app")
    );
    assert_eq!(strip[0].windows, vec![TaskId(0), TaskId(2)]);
    assert_eq!(strip[1].owner, two);
    assert_eq!(
        strip[1].bundle, None,
        "a process whose attested identity resolved to no installed bundle"
    );
    assert_eq!(strip[1].windows, vec![TaskId(1)]);
}

/// The index resolves an attested identity only where a manifest declares
/// **both** halves of it.
///
/// A publisher key is public — it sits in every copy of a bundle — so a
/// manifest is copyable text. Matching the identifier alone would let a
/// bundle planted in a user-writable store supply the name, purpose, author
/// and icon the desktop draws in system chrome for a shipped application.
#[test]
fn the_index_matches_an_identity_on_its_publisher_as_well_as_its_identifier() {
    let assets = MemoryAssets::default().with(
        "/System/Applications/view.app/AppInfo",
        &manifest_fixture("os.tairix.view", "View", None),
    );
    let index = installed_index(&assets);

    assert_eq!(
        index.path_of(&attested("os.tairix.view")),
        Some("/System/Applications/view.app")
    );

    let mut foreign = *fixture_publisher().as_bytes();
    foreign[0] ^= 0xFF;
    let impostor = AttestedApp::new("os.tairix.view", tairix_abi::PublisherId::from_raw(foreign))
        .expect("a well-formed identity");
    assert_eq!(
        index.path_of(&impostor),
        None,
        "the same identifier under another developer resolves to no bundle"
    );
}

/// A read-only, system-signed store wins an identifier a user-writable one
/// also claims, whatever order the walk happened to see them in — and two
/// bundles in the *same* store claiming one identifier leave it
/// unattributed rather than letting whichever sorts first wear the other's
/// identity.
#[test]
fn store_precedence_settles_a_duplicate_and_a_tie_inside_one_store_attributes_nothing() {
    let mut index = BundleIndex::new();
    let view = attested("os.tairix.view");
    // Recorded in the order the breadth-first walk really produces: a
    // top-level bundle in a later store is seen before a nested one in an
    // earlier store, so precedence rather than visit order must decide.
    index.record(
        &view,
        2,
        "/System/Applications/planted.app",
        &fixture_header("os.tairix.view"),
    );
    index.record(
        &view,
        1,
        "/System/Applications/nested/view.app",
        &fixture_header("os.tairix.view"),
    );
    assert_eq!(
        index.path_of(&view),
        Some("/System/Applications/nested/view.app"),
        "the earlier store owns the identifier"
    );

    let mut tied = BundleIndex::new();
    tied.record(
        &view,
        1,
        "/System/Applications/aaa.app",
        &fixture_header("os.tairix.view"),
    );
    tied.record(
        &view,
        1,
        "/System/Applications/view.app",
        &fixture_header("os.tairix.view"),
    );
    assert_eq!(
        tied.path_of(&view),
        None,
        "one store cannot say which bundle a process came from"
    );

    // An earlier store still resolves what a later one left tied.
    tied.record(
        &view,
        0,
        "/System/Commands/view.app",
        &fixture_header("os.tairix.view"),
    );
    assert_eq!(tied.path_of(&view), Some("/System/Commands/view.app"));
}

/// The reported defect, and the whole point of this resolution: opening two
/// pictures from the file manager produced **two** icon-bar slots, both
/// labelled `Application`, both drawn with the built-in glyph, because the
/// file manager — not the desktop — spawned the viewer, so the desktop's own
/// launch bookkeeping had never heard of it.
///
/// Resolved from the identity the *kernel* attests, one process the desktop
/// launched nothing for wears its bundle's own name and icon, and — the half
/// that stops the second slot ever existing — is found by `resident`, so the
/// single-instance funnel hands the next document to it instead of spawning.
#[test]
fn a_process_the_desktop_did_not_launch_wears_its_attested_identity_and_is_resident() {
    const VIEW_BUNDLE: &str = "/System/Applications/view.app";
    const VIEW_TINT: u8 = 0x7E;

    let assets = identity_bundle(MemoryAssets::default(), VIEW_BUNDLE, "View", &[VIEW_TINT]);
    let index = installed_index(&assets);
    let viewer = window_owner(1);
    let mut service = AppBarService::new();
    service
        .declare(viewer, &app_bar(AppBarClick::Open))
        .expect("the viewer declares its bar presence");

    let reader = MemoryAssets::default().with(
        &format!("{VIEW_BUNDLE}/AppInfo"),
        &manifest_fixture(&bundle_id_of(VIEW_BUNDLE), "View", Some("icon.svg")),
    );
    let strip = service.strip(
        &[(viewer, TaskId(0))],
        // Exactly what the serve loop resolves with: the kernel's attestation
        // through the installed-store index, and no launch table at all.
        |owner| {
            index
                .path_of(&attested(&bundle_id_of(VIEW_BUNDLE)))
                .filter(|_| owner == viewer)
                .map(String::from)
        },
        &installed_index(&reader),
    );
    assert_eq!(strip.len(), 1);
    assert_eq!(strip[0].bundle.as_deref(), Some(VIEW_BUNDLE));

    let slots = with_artwork_over(assets, |resolver, cache| {
        service.slots(&strip, (resolver, cache, 24))
    });
    assert_eq!(
        slots[0].label(),
        "View",
        "the manifest's name, not a fallback"
    );
    assert_eq!(slots[0].identity().version, "1.0.0");
    assert_eq!(
        slots[0]
            .artwork()
            .and_then(|art| art.pixels().first().map(|pixel| pixel.r)),
        Some(VIEW_TINT),
        "and the bundle's own declared icon, not the built-in glyph"
    );

    // The half that stops a second viewer: a hand-over naming this bundle
    // finds the running instance and reuses it.
    assert_eq!(service.resident(VIEW_BUNDLE), Some(viewer));
    let mut host = CountingReach::default();
    assert_eq!(
        resolve_launch(
            &mut host,
            service.resident(VIEW_BUNDLE),
            service.runs_one_instance(VIEW_BUNDLE),
            None
        ),
        Launch::Reused {
            app: viewer,
            by: Handover::Default
        },
        "the next document reaches the instance already running"
    );
}

/// Fail closed on both halves of the absence: a process with no attested
/// identity, and one whose attested identity no installed bundle declares,
/// each keep the neutral label and are not resident — so a slot never wears
/// a name the desktop could not read, and a hand-over never reaches a
/// process whose bundle it could not confirm.
#[test]
fn an_unresolvable_identity_keeps_the_neutral_label_and_is_not_resident() {
    let unattested = window_owner(1);
    let unknown = window_owner(2);
    let mut service = AppBarService::new();
    for owner in [unattested, unknown] {
        service
            .declare(owner, &app_bar(AppBarClick::Open))
            .expect("declared");
    }

    let reader = MemoryAssets::default();
    let index = installed_index(&reader);
    let strip = service.strip(
        &[(unattested, TaskId(0)), (unknown, TaskId(1))],
        |owner| {
            (owner == unknown)
                .then(|| index.path_of(&attested("os.tairix.nowhere")))
                .flatten()
                .map(String::from)
        },
        &installed_index(&reader),
    );
    assert_eq!(strip.len(), 2);
    assert!(strip.iter().all(|group| group.bundle.is_none()));

    let slots = with_artwork(|resolver, cache| service.slots(&strip, (resolver, cache, 24)));
    for slot in &slots {
        assert_eq!(slot.label(), "Application");
        assert_eq!(slot.identity().version, "");
        assert_eq!(slot.identity().author, None);
    }
    assert_eq!(service.resident("/System/Applications/nowhere.app"), None);
}

#[test]
fn a_declaration_holds_a_slot_with_no_windows_and_leaves_on_withdrawal() {
    let mut service = AppBarService::new();
    let owner = window_owner(1);
    assert!(!service.take_dirty());
    service
        .declare(owner, &app_bar(AppBarClick::Open))
        .expect("declared");
    assert!(
        service.take_dirty(),
        "a declaration latches the strip dirty"
    );

    let strip = service.strip(&NO_WINDOWS, |_| None, &BundleIndex::new());
    assert_eq!(strip.len(), 1, "a declaring application keeps its slot");
    assert_eq!(strip[0].windows, Vec::new());
    assert!(service.declaration(owner).is_some());

    // Re-declaring replaces the declaration whole rather than adding a slot.
    let mut menu = AppMenu::EMPTY;
    menu.push(AppMenuRow::Info).expect("fits");
    service
        .declare(
            owner,
            &AppBar {
                event_endpoint: 9,
                click: AppBarClick::Raise,
                menu,
                revision: 1,
            },
        )
        .expect("re-declared");
    assert_eq!(
        service
            .strip(&NO_WINDOWS, |_| None, &BundleIndex::new())
            .len(),
        1
    );
    let declared = service.declaration(owner).expect("held");
    assert_eq!(declared.click, AppBarClick::Raise);
    assert_eq!(declared.menu.len(), 1);
    assert_eq!(declared.revision, 1, "recorded with the declaration");

    // The window engine proved the process gone: the slot goes with it.
    service.withdraw(owner);
    assert!(service.take_dirty());
    assert!(service.declaration(owner).is_none());
    assert!(service
        .strip(&NO_WINDOWS, |_| None, &BundleIndex::new())
        .is_empty());
}

#[test]
fn a_slot_is_announced_once_it_is_on_screen_and_again_only_if_it_returns() {
    // The only honest witness that a *resident* application is clickable: it
    // may never open a window, so nothing about a window can say when its
    // slot appeared. Announced after a frame reached the display, which is
    // when the claim becomes true, and latched so a steady desktop does not
    // repeat it on every frame.
    let mut service = AppBarService::new();
    let owner = window_owner(1);
    let mut announced = Vec::new();
    service.report_newly_shown(|app| announced.push(app));
    assert!(
        announced.is_empty(),
        "nothing is seated, so nothing is on screen"
    );

    service
        .declare(owner, &app_bar(AppBarClick::Open))
        .expect("declared");
    let _ = service.strip(&NO_WINDOWS, |_| None, &BundleIndex::new());
    service.report_newly_shown(|app| announced.push(app));
    assert_eq!(
        announced,
        vec![owner],
        "a declaring application with no window still has a slot to click"
    );
    announced.clear();
    service.report_newly_shown(|app| announced.push(app));
    assert!(
        announced.is_empty(),
        "once on screen, it is not re-announced"
    );

    // The process going takes the latch with it, so an application that comes
    // back is announced afresh rather than staying silent for ever.
    service.withdraw(owner);
    let _ = service.strip(&NO_WINDOWS, |_| None, &BundleIndex::new());
    service
        .declare(owner, &app_bar(AppBarClick::Open))
        .expect("re-declared");
    let _ = service.strip(&NO_WINDOWS, |_| None, &BundleIndex::new());
    service.report_newly_shown(|app| announced.push(app));
    assert_eq!(announced, vec![owner]);
}

#[test]
fn the_bar_settles_only_once_it_is_revealed_and_holding_its_resolved_pictures() {
    const SIDE: u32 = 24;

    // The witness a reader comparing the bar's pixels across two frames keys
    // on, and the two races that made the slot witness unusable for it: the
    // screen may still be dark when a slot first appears, and the slot may
    // still hold its built-in glyph while its bundle's artwork is decoded.
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let desk = Rc::new(RefCell::new(ArtworkDesk::new(DESK_KEYS)));
    let mut resolver = Deferring(Rc::clone(&desk));
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut art = ArtworkFileReader(identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    ));
    let manifests = MemoryAssets::default().with(
        &format!("{EDITOR_BUNDLE}/AppInfo"),
        &manifest_fixture(EDITOR_ID, "Editor", Some("icon.svg")),
    );
    let bundle = String::from(EDITOR_BUNDLE);

    let owner = window_owner(1);
    let mut service = AppBarService::new();
    let mut settled = 0usize;
    service.report_settled(true, || settled += 1);
    assert_eq!(settled, 0, "an empty bar has not finished coming up");

    service
        .declare(owner, &app_bar(AppBarClick::Open))
        .expect("declared");
    let strip = service.strip(
        &NO_WINDOWS,
        |_| Some(bundle.clone()),
        &installed_index(&manifests),
    );
    service.report_settled(true, || settled += 1);
    assert_eq!(
        settled, 0,
        "a strip just re-seated has had no picture resolved for it yet"
    );

    let slots = service.slots(&strip, (&mut resolver, &mut cache, SIDE));
    assert!(
        slots[0].artwork().is_none(),
        "the decode is in flight, so the slot draws its built-in glyph"
    );
    service.report_settled(true, || settled += 1);
    assert_eq!(
        settled, 0,
        "a slot whose picture is still coming is not the picture it settles on"
    );

    // The decode lands, exactly as the serve loop's worker delivers it.
    let mut rasteriser = TaggedRasteriser::new();
    while let Some(job) = {
        let taken = desk.borrow_mut().next_job();
        taken
    } {
        let artwork = tairix_icon::render_artwork(&mut art, &mut rasteriser, &job.key, job.side);
        assert!(desk.borrow_mut().deliver(&job, artwork).kept());
    }
    let slots = service.slots(&strip, (&mut resolver, &mut cache, SIDE));
    assert_eq!(
        slots[0]
            .artwork()
            .and_then(|art| art.pixels().first().map(|pixel| pixel.r)),
        Some(EDITOR_TINT),
        "the slot now holds the bundle's own artwork"
    );

    service.report_settled(false, || settled += 1);
    assert_eq!(
        settled, 0,
        "the screen is still dark, so nothing on it has been seen"
    );
    service.report_settled(true, || settled += 1);
    assert_eq!(settled, 1, "revealed, seated, and resolved");
    service.report_settled(true, || settled += 1);
    assert_eq!(settled, 1, "and said once");
}

/// A slot that appears before the installed bundles have been walked wears the
/// glyph of a process nobody vouches for, and changes once the walk names its
/// bundle: the bar settles only on what the walk leaves it, which for a process no
/// bundle claims, or a walk that was refused, is that glyph.
#[test]
fn a_bar_slot_no_walk_has_named_yet_has_not_settled() {
    let owner = window_owner(1);
    let mut service = AppBarService::new();
    service
        .declare(owner, &app_bar(AppBarClick::Open))
        .expect("declared");
    let refused = load_installed(
        &MemoryAssets::default().with_unlistable("/System/Services"),
        None,
    );
    assert!(refused.warning.is_some());
    with_artwork_over(MemoryAssets::default(), |resolver, cache| {
        let mut settles_on = |index: &BundleIndex| {
            let strip = service.strip(&NO_WINDOWS, |_| None, index);
            let _ = service.slots(&strip, (&mut *resolver, &mut *cache, 24));
            let mut settled = false;
            service.report_settled(true, || settled = true);
            settled
        };
        assert!(
            !settles_on(&BundleIndex::new()),
            "the walk is still to come"
        );
        assert!(settles_on(&refused.bundles), "nothing more is coming");
    });
}

#[test]
fn a_bar_slot_whose_artwork_is_refused_settles_on_its_glyph() {
    // A bundle that ships no icon the desktop can draw never gets artwork, so
    // waiting for one would hold the witness back for ever. Its glyph *is*
    // the settled picture.
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let owner = window_owner(1);
    let mut service = AppBarService::new();
    service
        .declare(owner, &app_bar(AppBarClick::Open))
        .expect("declared");

    let manifests = MemoryAssets::default().with(
        &format!("{EDITOR_BUNDLE}/AppInfo"),
        &manifest_fixture(EDITOR_ID, "Editor", Some("icon.svg")),
    );
    let bundle = String::from(EDITOR_BUNDLE);
    let slots = with_artwork_over(
        identity_bundle(MemoryAssets::default(), EDITOR_BUNDLE, "Editor", &[]),
        |resolver, cache| {
            let strip = service.strip(
                &NO_WINDOWS,
                |_| Some(bundle.clone()),
                &installed_index(&manifests),
            );
            service.slots(&strip, (resolver, cache, 24))
        },
    );
    assert!(slots[0].artwork().is_none(), "the asset is undecodable");

    let mut settled = 0usize;
    service.report_settled(true, || settled += 1);
    assert_eq!(settled, 1, "a final refusal is a settled picture");
}

#[test]
fn a_resident_instance_is_found_by_the_bundle_it_was_launched_from() {
    // What a hand-over resolves a live instance through: the bundle each
    // slot-holder was launched from, which the strip already records for its
    // icons. An application with no slot is not resident and is not found —
    // it has no application-scoped route to reach either.
    let mut service = AppBarService::new();
    let resident = window_owner(1);
    let barless = window_owner(2);
    service
        .declare(resident, &app_bar(AppBarClick::Open))
        .expect("declared");
    let _ = service.strip(
        &[(resident, TaskId(0)), (barless, TaskId(1))],
        |owner| {
            (owner == resident)
                .then(|| String::from("/System/Applications/view.app"))
                .or_else(|| {
                    (owner == barless).then(|| String::from("/System/Applications/other.app"))
                })
        },
        &BundleIndex::new(),
    );
    assert_eq!(
        service.resident("/System/Applications/view.app"),
        Some(resident)
    );
    assert_eq!(
        service.resident("/System/Applications/other.app"),
        None,
        "an application that declared no icon-bar presence is not resident"
    );
    assert_eq!(service.resident("/System/Applications/absent.app"), None);

    // And it stops being resident the moment its process goes.
    service.withdraw(resident);
    let _ = service.strip(&NO_WINDOWS, |_| None, &BundleIndex::new());
    assert_eq!(service.resident("/System/Applications/view.app"), None);
}

#[test]
fn a_window_alone_holds_a_slot_with_no_menu_and_a_raising_click() {
    let mut service = AppBarService::new();
    let owner = window_owner(1);
    let strip = service.strip(&[(owner, TaskId(0))], |_| None, &BundleIndex::new());
    assert_eq!(strip.len(), 1, "no window is ever unreachable");
    let slots = with_artwork(|resolver, cache| service.slots(&strip, (resolver, cache, 24)));
    assert!(
        slots[0].menu().is_empty(),
        "the session invents no menu on an application's behalf"
    );
    assert_eq!(slots[0].click(), AppBarClick::Raise);
}

#[test]
fn a_slot_keeps_its_place_while_it_lives() {
    let mut service = AppBarService::new();
    let (first, second, third) = (window_owner(1), window_owner(2), window_owner(3));
    service
        .declare(first, &app_bar(AppBarClick::Open))
        .expect("declared");
    service
        .declare(second, &app_bar(AppBarClick::Open))
        .expect("declared");
    assert_eq!(
        owners(&mut service, &[]),
        vec![first, second],
        "slots appear in the order the session first saw them"
    );

    // The middle application exits and a new one starts: the survivor keeps
    // its place and the newcomer joins the end, so the strip never
    // reshuffles under the pointer.
    service.withdraw(first);
    service
        .declare(third, &app_bar(AppBarClick::Raise))
        .expect("declared");
    assert_eq!(owners(&mut service, &[]), vec![second, third]);
}

#[test]
fn a_declaration_is_refused_past_the_strips_bound() {
    let mut service = AppBarService::new();
    for index in 0..MAX_BAR_APPS {
        service
            .declare(window_owner_wide(index), &app_bar(AppBarClick::Raise))
            .expect("fits");
    }
    assert_eq!(
        service.declare(
            window_owner_wide(MAX_BAR_APPS),
            &app_bar(AppBarClick::Raise)
        ),
        Err(Errno::NoSpace),
        "a fork bomb cannot grow the strip without bound"
    );
    // An application already on the bar may still re-declare at the bound.
    assert_eq!(
        service.declare(window_owner_wide(0), &app_bar(AppBarClick::Open)),
        Ok(())
    );
}

#[test]
fn a_slots_identity_is_the_signed_manifests_and_a_missing_one_states_only_a_name() {
    let mut service = AppBarService::new();
    let (named, bare, none) = (window_owner(1), window_owner(2), window_owner(3));
    let reader = MemoryAssets::default().with(
        "/System/Applications/terminal.app/AppInfo",
        &described_manifest_fixture("os.tairix.terminal", "Terminal", "Runs a shell", "TAIRiX"),
    );
    let strip = service.strip(
        &[(named, TaskId(0)), (bare, TaskId(1)), (none, TaskId(2))],
        |owner| {
            if owner == named {
                Some(String::from("/System/Applications/terminal.app"))
            } else if owner == bare {
                Some(String::from("/System/Applications/ghost.app"))
            } else {
                None
            }
        },
        &installed_index(&reader),
    );
    let slots = with_artwork(|resolver, cache| service.slots(&strip, (resolver, cache, 24)));

    // The manifest's own fields, never anything the process claims.
    assert_eq!(slots[0].label(), "Terminal");
    assert_eq!(slots[0].identity().version, "1.0.0");
    assert_eq!(slots[0].identity().purpose.as_deref(), Some("Runs a shell"));
    assert_eq!(slots[0].identity().author.as_deref(), Some("TAIRiX"));

    // A bundle with no readable manifest states its leaf name and nothing
    // it did not read.
    assert_eq!(slots[1].label(), "ghost");
    assert_eq!(slots[1].identity().version, "");
    assert_eq!(slots[1].identity().purpose, None);

    // A process the desktop did not launch has nothing attesting an
    // identity, so its slot never wears a name it was handed.
    assert_eq!(slots[2].label(), "Application");
    assert_eq!(slots[2].identity().version, "");
}

/// The strip reads no manifest: an identity is what the store walk decoded on
/// its worker, so the loop that draws the bar never waits on a file. A bundle
/// nothing runs from is forgotten, and taken from the index again when an
/// application from it returns.
#[test]
fn the_strip_reads_no_manifest_and_forgets_a_bundle_nothing_runs_from() {
    let mut service = AppBarService::new();
    let (one, two) = (window_owner(1), window_owner(2));
    let reader = MemoryAssets::default().with(
        "/System/Applications/terminal.app/AppInfo",
        &manifest_fixture("os.tairix.terminal", "Terminal", None),
    );
    let index = installed_index(&reader);
    let walked = reader.reads("/System/Applications/terminal.app/AppInfo");
    let bundle = |_| Some(String::from("/System/Applications/terminal.app"));

    let strip = service.strip(&[(one, TaskId(0)), (two, TaskId(1))], bundle, &index);
    let slots = with_artwork(|resolver, cache| service.slots(&strip, (resolver, cache, 24)));
    assert_eq!(
        slots[0].label(),
        "Terminal",
        "the identity the walk decoded"
    );

    let strip = service.strip(&NO_WINDOWS, bundle, &index);
    assert!(strip.is_empty());
    let strip = service.strip(&[(one, TaskId(0))], bundle, &index);
    let slots = with_artwork(|resolver, cache| service.slots(&strip, (resolver, cache, 24)));
    assert_eq!(slots[0].label(), "Terminal", "taken from the index again");
    assert_eq!(
        reader.reads("/System/Applications/terminal.app/AppInfo"),
        walked,
        "no manifest is read after the walk"
    );
}

#[test]
fn a_slot_carries_the_declaration_its_own_process_made() {
    let mut service = AppBarService::new();
    let (declaring, silent) = (window_owner(1), window_owner(2));
    service
        .declare(declaring, &app_bar(AppBarClick::Open))
        .expect("declared");
    let strip = service.strip(&[(silent, TaskId(0))], |_| None, &BundleIndex::new());
    let slots = with_artwork(|resolver, cache| service.slots(&strip, (resolver, cache, 24)));
    assert_eq!(slots.len(), 2);
    assert_eq!(
        slots[0].click(),
        AppBarClick::Open,
        "the declaring process's slot"
    );
    assert!(!slots[0].menu().is_empty());
    assert_eq!(
        slots[1].click(),
        AppBarClick::Raise,
        "one process's declaration never reaches another's slot"
    );
    assert!(slots[1].menu().is_empty());
}

/// A bundle whose signed manifest presents no icon-bar slot gets none, by
/// either of the two routes onto the strip — the Switchboard and the
/// Settings are already reached another way, so a slot would be a
/// duplicate.
#[test]
fn a_bundle_that_presents_no_icon_bar_slot_is_off_the_strip_either_way() {
    const ICONLESS: &str = "/System/Services/switchboard.app";
    const ORDINARY: &str = "/System/Applications/terminal.app";
    let reader = MemoryAssets::default()
        .with(
            &format!("{ICONLESS}/AppInfo"),
            &iconless_manifest_fixture("os.tairix.switchboard", "Switchboard"),
        )
        .with(
            &format!("{ORDINARY}/AppInfo"),
            &manifest_fixture("os.tairix.terminal", "Terminal", None),
        );
    let (quiet, ordinary) = (window_owner(1), window_owner(2));
    let bundle = move |owner: ProcId| {
        Some(String::from(if owner == quiet {
            ICONLESS
        } else {
            ORDINARY
        }))
    };

    // A window alone would otherwise be enough, and so would a declaration.
    let index = installed_index(&reader);
    let mut service = AppBarService::new();
    service
        .declare(quiet, &app_bar(AppBarClick::Open))
        .expect("declared");
    let strip = service.strip(&[(quiet, TaskId(0)), (ordinary, TaskId(1))], bundle, &index);
    assert_eq!(
        strip.len(),
        1,
        "only the ordinary application is on the bar"
    );
    assert_eq!(strip[0].owner, ordinary);
    assert!(
        service.is_iconless(quiet),
        "and the embedder is told, so the absent window does not read as a stale strip"
    );
    assert!(!service.is_iconless(ordinary));

    // A window of it is still named in the log, though nothing hands it a
    // launch as if it held a slot.
    assert_eq!(
        service
            .attested_identity(quiet)
            .map(|identity| identity.name.as_str()),
        Some("Switchboard")
    );
    assert_eq!(service.resident(ICONLESS), None);

    // A refresh reads no manifest, though the bundle never appears on the
    // strip.
    let before = reader.reads(&format!("{ICONLESS}/AppInfo"));
    let _ = service.strip(&[(quiet, TaskId(0)), (ordinary, TaskId(1))], bundle, &index);
    assert_eq!(reader.reads(&format!("{ICONLESS}/AppInfo")), before);
}

/// The Switchboard's window takes no slot when its bundle is resolved the way
/// the desktop resolves it — through the identity walk over the installed
/// stores, which reaches the service store and so the service's signed opt-out.
/// An identity the walk could not resolve would keep the slot, as any process
/// with no manifest to opt out in does.
#[test]
fn the_switchboards_window_takes_no_slot_through_the_desktops_own_identity_walk() {
    let reader = MemoryAssets::default().with(
        "/System/Services/switchboard.app/AppInfo",
        &iconless_manifest_fixture("os.tairix.switchboard", "Switchboard"),
    );
    let index = installed_index(&reader);
    let switchboard = window_owner(1);
    let mut service = AppBarService::new();
    let strip = service.strip(
        &[(switchboard, TaskId(0))],
        |_| {
            index
                .path_of(&attested("os.tairix.switchboard"))
                .map(String::from)
        },
        &index,
    );
    assert!(
        strip.is_empty(),
        "the capsule is already the route to this window"
    );
    assert!(service.is_iconless(switchboard));
}

/// A manifest a *process* could not have forged: the claim is a signed
/// header bit, so a bundle opts out of the bar and a running program cannot.
#[test]
fn only_the_manifest_takes_a_bundle_off_the_bar_not_an_unreadable_one() {
    let bundle = |_| Some(String::from("/System/Applications/ghost.app"));
    let mut service = AppBarService::new();
    let strip = service.strip(&[(window_owner(1), TaskId(0))], bundle, &BundleIndex::new());
    assert_eq!(
        strip.len(),
        1,
        "an absent or undecodable manifest never gives a slot up"
    );

    let mut service = AppBarService::new();
    let strip = service.strip(
        &[(window_owner(1), TaskId(0))],
        |_| None,
        &BundleIndex::new(),
    );
    assert_eq!(
        strip.len(),
        1,
        "and a process the desktop did not launch has no manifest to opt out in"
    );
}

#[test]
fn picker_cells_caption_each_window_and_refuse_below_a_choice() {
    let mut bar = tairix_taskbar::Taskbar::new(
        TaskbarConfig::bottom_bar(1000, 800),
        &tairix_theme::Theme::dark().floating(),
    );
    bar.tasks_mut().add(TaskId(1), "Shell");
    bar.tasks_mut().add(TaskId(2), "Logs");
    bar.set_apps(
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(4), "Terminal", IconKind::AppBundle)
                .with_windows(vec![TaskId(1), TaskId(2)]),
            tairix_taskbar::AppSlot::new(slot_owner(5), "Editor", IconKind::AppBundle)
                .with_windows(vec![TaskId(1)]),
        ],
        Scale::ONE,
    );
    let magenta = Color {
        r: 255,
        g: 0,
        b: 255,
        a: 255,
    };

    let cells = picker_cells(&bar, 0, |task| {
        (task == TaskId(1))
            .then(|| Surface::filled(32, 20, magenta.premultiply()).expect("thumbnail"))
    });
    assert_eq!(cells.len(), 2);
    assert_eq!(cells[0].window(), TaskId(1));
    assert_eq!(cells[0].title(), "Shell");
    assert_eq!(
        cells[0].thumbnail().map(|art| (art.width(), art.height())),
        Some((32, 20))
    );
    assert_eq!(cells[1].title(), "Logs");
    assert!(
        cells[1].thumbnail().is_none(),
        "a window whose thumbnail is not prepared yet draws the glyph"
    );

    // One window is no choice, and an unknown application is no application.
    assert!(picker_cells(&bar, 1, |_| None).is_empty());
    assert!(picker_cells(&bar, 9, |_| None).is_empty());
}

#[test]
fn the_window_host_relays_a_declaration_and_its_withdrawal() {
    let (mut shell, mut comp) = (shell(), compositor());
    let mut windows = SessionWindows::new();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let mut apps = AppBarService::new();
    let owner = window_owner(1);
    {
        let mut unserved = Unserved::new();
        let mut host = unserved.host(
            (&mut shell, &mut comp, &mut windows),
            &mut picker,
            &mut apps,
        );
        tairix_window::WindowHost::app_bar_declared(&mut host, owner, &app_bar(AppBarClick::Open))
            .expect("the session lists it");
        tairix_window::WindowHost::app_bar_withdrawn(&mut host, window_owner(9));
    }
    assert!(apps.declaration(owner).is_some());
    assert!(
        apps.declaration(window_owner(9)).is_none(),
        "withdrawing a presence nobody declared changes nothing"
    );
    {
        let mut unserved = Unserved::new();
        let mut host = unserved.host(
            (&mut shell, &mut comp, &mut windows),
            &mut picker,
            &mut apps,
        );
        tairix_window::WindowHost::app_bar_withdrawn(&mut host, owner);
    }
    assert!(apps.declaration(owner).is_none());
}

#[test]
fn secondary_press_over_an_app_slot_opens_the_menu_it_declared() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut menu = AppMenu::EMPTY;
    menu.push(AppMenuRow::Item(AppMenuItem::new(
        AppMenuItemId::new(1).expect("non-zero"),
        AppMenuLabel::new("Quit").expect("short"),
        AppMenuSymbol::Quit,
    )))
    .expect("fits");
    let terminal = tairix_abi::ProcId::from_raw([0x7E; 16]);
    shell.set_apps(
        &mut comp,
        vec![
            tairix_taskbar::AppSlot::new(terminal, "Terminal", IconKind::AppBundle)
                .with_declaration(menu, AppBarClick::Open),
        ],
    );

    let at = app_slot_point(&shell, 0);
    shell.handle(moved(at.x, at.y), &mut comp, 0);
    let ShellOutcome::Taskbar(TaskbarResponse::OpenMenu(request)) =
        shell.handle(SECONDARY_PRESS, &mut comp, 0)
    else {
        panic!("a secondary press on a slot asked for no menu");
    };
    assert_eq!(
        request.subject,
        tairix_taskbar::MenuSubject::App {
            owner: terminal,
            revision: 0,
        },
        "the menu names the slot's own application"
    );

    // The declared row is relayed back to the application by its own id: the
    // bar never interprets one.
    assert_eq!(
        choose_bar_menu_row(&mut shell, &mut comp, request, "Quit"),
        Some(TaskbarResponse::AppMenuChosen {
            owner: terminal,
            item: AppMenuItemId::new(1).expect("non-zero"),
            revision: 0,
        })
    );
}

/// A bar menu's row is answered with the revision its chain's subject
/// carries — the declaration the rows were built from — never the slot's
/// latest, which a re-declaration has already moved on: the service records
/// each declaration's revision and the slot it derives carries it into the
/// menu.
#[test]
fn a_bar_menu_row_answers_the_revision_its_menu_was_opened_from() {
    let owner = window_owner(1);
    let mut service = AppBarService::new();
    let mut declare = |revision| {
        service
            .declare(
                owner,
                &AppBar {
                    revision,
                    ..app_bar(AppBarClick::Open)
                },
            )
            .expect("declared");
        let strip = service.strip(&NO_WINDOWS, |_| None, &BundleIndex::new());
        with_artwork(|resolver, cache| service.slots(&strip, (resolver, cache, 24)))
    };
    let mut shell = shell();
    let mut comp = compositor();
    shell.set_apps(&mut comp, declare(1));
    let at = app_slot_point(&shell, 0);
    shell.handle(moved(at.x, at.y), &mut comp, 0);
    let ShellOutcome::Taskbar(TaskbarResponse::OpenMenu(request)) =
        shell.handle(SECONDARY_PRESS, &mut comp, 0)
    else {
        panic!("a secondary press on a slot asked for no menu");
    };
    shell.set_apps(&mut comp, declare(2));
    assert_eq!(
        choose_bar_menu_row(&mut shell, &mut comp, request, "Quit"),
        Some(TaskbarResponse::AppMenuChosen {
            owner,
            item: AppMenuItemId::new(1).expect("non-zero"),
            revision: 1,
        })
    );
}

#[test]
fn hovering_a_two_window_app_shows_the_picker_as_its_own_window() {
    let mut shell = shell();
    let mut comp = compositor();
    shell
        .session_mut()
        .taskbar_mut()
        .tasks_mut()
        .add(TaskId(1), "Shell");
    shell
        .session_mut()
        .taskbar_mut()
        .tasks_mut()
        .add(TaskId(2), "Logs");
    shell.set_apps(
        &mut comp,
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(6), "Terminal", IconKind::AppBundle)
                .with_windows(vec![TaskId(1), TaskId(2)]),
        ],
    );
    assert!(shell.presenter().picker_window().is_none());

    let at = app_slot_point(&shell, 0);
    assert_eq!(
        shell.handle(moved(at.x, at.y), &mut comp, 0),
        ShellOutcome::Ignored,
        "arriving on the slot opens nothing: the picker waits out its dwell"
    );
    assert!(shell.presenter().picker_window().is_none());

    // The clock opens it, and the shell builds the cells out of the
    // thumbnails it prepared while the dwell ran.
    shell.tick_taskbar(&mut comp, PICKER_OPEN_DELAY_NS);
    assert!(shell.session().taskbar().picker().is_open());
    assert!(shell.presenter().picker_window().is_some());

    // Pressing a cell chooses that window: the shell raises it and the
    // picker goes down with the choice.
    let layout = shell
        .session()
        .taskbar()
        .picker_layout(Scale::ONE)
        .expect("open");
    let cell = centre(layout.cells[1]);
    shell.handle(moved(cell.x, cell.y), &mut comp, 0);
    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Taskbar(TaskbarResponse::WindowChosen { id: TaskId(2) })
    );
    assert!(!shell.session().taskbar().picker().is_open());
    assert!(shell.presenter().picker_window().is_none());
    assert_eq!(
        shell.session().taskbar().tasks().focused(),
        Some(TaskId(2)),
        "the chosen window is the focused one"
    );
}

/// The reported freeze: a picker over a screenful of windows must not be built
/// by scaling every one of their frames in a single turn of the serve loop.
///
/// The dwell is the budget. One window is scaled per turn while the pointer
/// rests, the loop is free to serve everything else between those turns, and
/// the picker opens already drawn. What proves it here is the *shape* of the
/// work: one call, one thumbnail, and a park deadline that says more is owed.
#[test]
fn a_pickers_thumbnails_are_scaled_one_turn_at_a_time() {
    let mut shell = shell();
    let mut comp = compositor();
    // Three real windows with real pixels, all owned by one application.
    let frame = || Surface::filled(400, 300, Color::rgb(0, 120, 255).premultiply());
    let windows: Vec<TaskId> = (1..=3)
        .map(|n| {
            let surface = frame().expect("surface");
            let window = shell
                .open_window(&mut comp, Point::new(10 * n, 10 * n), surface, "Terminal")
                .expect("opens");
            shell
                .session()
                .taskbar()
                .tasks()
                .entries()
                .iter()
                .map(|entry| entry.id)
                .find(|task| shell.tasks().window_for(*task) == Some(window))
                .expect("a task")
        })
        .collect();
    shell.set_apps(
        &mut comp,
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(7), "Terminal", IconKind::AppBundle)
                .with_windows(windows.clone()),
        ],
    );
    assert!(
        !shell.window_thumbnails_owed(),
        "nothing is hovered, so nothing is owed"
    );

    // Rest the pointer on the slot: the dwell arms and the work begins.
    let at = app_slot_point(&shell, 0);
    assert_eq!(
        shell.handle(moved(at.x, at.y), &mut comp, 0),
        ShellOutcome::Ignored
    );
    for owed in (0..windows.len()).rev() {
        assert!(
            shell.window_thumbnails_owed(),
            "{owed} windows still to scale, so the park is due now"
        );
        assert!(
            !shell.advance_window_thumbnails(&mut comp),
            "no picker is open yet, so nothing is drawn"
        );
    }
    assert!(
        !shell.window_thumbnails_owed(),
        "every window was scaled, one turn each"
    );

    // The dwell elapses and the picker opens already populated.
    shell.tick_taskbar(&mut comp, PICKER_OPEN_DELAY_NS);
    let picker = shell.session().taskbar().picker();
    assert!(picker.is_open());
    assert_eq!(picker.entries().len(), 3);
    let (width, height) = shell
        .session()
        .taskbar()
        .picker_thumbnail_size(comp.scale());
    for (index, entry) in picker.entries().iter().enumerate() {
        assert_eq!(
            entry.thumbnail().map(|art| (art.width(), art.height())),
            Some((width, height)),
            "cell {index} opened without its thumbnail"
        );
    }
}

/// A pointer that leaves drops the prepared pixels: thumbnails are held only
/// while there is a picker to show them in.
#[test]
fn leaving_a_slot_drops_the_thumbnails_it_was_preparing() {
    let mut shell = shell();
    let mut comp = compositor();
    let surface =
        Surface::filled(400, 300, Color::rgb(0, 120, 255).premultiply()).expect("surface");
    let window = shell
        .open_window(&mut comp, Point::new(10, 10), surface, "Terminal")
        .expect("opens");
    let task = shell
        .session()
        .taskbar()
        .tasks()
        .entries()
        .iter()
        .map(|entry| entry.id)
        .find(|task| shell.tasks().window_for(*task) == Some(window))
        .expect("a task");
    shell
        .session_mut()
        .taskbar_mut()
        .tasks_mut()
        .add(TaskId(90), "Second");
    shell.set_apps(
        &mut comp,
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(8), "Terminal", IconKind::AppBundle)
                .with_windows(vec![task, TaskId(90)]),
        ],
    );

    let at = app_slot_point(&shell, 0);
    let _ = shell.handle(moved(at.x, at.y), &mut comp, 0);
    assert!(shell.window_thumbnails_owed());

    // Away, well inside the dwell.
    let _ = shell.handle(moved(at.x, at.y - 400), &mut comp, 1);
    assert!(!shell.advance_window_thumbnails(&mut comp));
    assert!(
        !shell.window_thumbnails_owed(),
        "the preparation went with the pointer"
    );
    shell.tick_taskbar(&mut comp, PICKER_OPEN_DELAY_NS);
    assert!(!shell.session().taskbar().picker().is_open());
}

// ---- the pointer's focus: what is drawn there is what gets the pointer ----

/// Seat a two-window application on the bar and rest the pointer on its slot
/// with the hover picker open, returning the slot's centre.
///
/// The picker is the strongest witness the bar has for "the pointer is on me":
/// it is a whole surface that exists only for as long as that is true.
fn hover_a_two_window_slot(shell: &mut DesktopShell, comp: &mut Compositor) -> Point {
    shell
        .session_mut()
        .taskbar_mut()
        .tasks_mut()
        .add(TaskId(1), "Shell");
    shell
        .session_mut()
        .taskbar_mut()
        .tasks_mut()
        .add(TaskId(2), "Logs");
    shell.set_apps(
        comp,
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(9), "Terminal", IconKind::AppBundle)
                .with_windows(vec![TaskId(1), TaskId(2)]),
        ],
    );
    let at = app_slot_point(shell, 0);
    assert_eq!(
        shell.handle(moved(at.x, at.y), comp, 0),
        ShellOutcome::Ignored
    );
    shell.tick_taskbar(comp, PICKER_OPEN_DELAY_NS);
    assert!(shell.session().taskbar().picker().is_open());
    assert_eq!(shell.session().taskbar().apps().hover(), Some(0));
    at
}

/// The reported defect with no click in it at all: with the pointer resting on
/// an application slot, a window raised over the bar takes the pointer with it.
/// The slot must stop being hovered and the picker must go — a panel of window
/// thumbnails left floating over the window the user just brought forward is a
/// surface nobody asked for, and the next click on it would act on a gesture
/// the user made at something else.
///
/// Nothing moved, so nothing can be inferred from a position: the pointer is
/// still at the slot's own coordinates. Only the seat, which can see the stack,
/// knows — so it tells the bar.
#[test]
fn a_window_raised_over_a_hovered_slot_takes_the_hover_with_it() {
    let mut shell = shell();
    let mut comp = compositor();
    let at = hover_a_two_window_slot(&mut shell, &mut comp);

    // A window is raised over the bar, exactly where the pointer is resting.
    let covering = opaque_window(&mut comp, Point::new(at.x - 40, at.y - 40), 200, 200);
    assert_eq!(comp.window_at(at), Some(covering));
    shell.present(&mut comp);

    assert_eq!(
        shell.session().taskbar().apps().hover(),
        None,
        "the slot stayed lit under a window that took the pointer"
    );

    // The panel is on its closing grace, not gone on the instant: the same
    // grace is what lets a pointer travelling *towards* a cell cross the gap.
    // The clock ends it, so nothing is left floating over the window.
    shell.tick_taskbar(&mut comp, PICKER_OPEN_DELAY_NS + PICKER_CLOSE_GRACE_NS);
    assert!(
        !shell.session().taskbar().picker().is_open(),
        "the hover picker was left open over the window in front of the bar"
    );
    assert!(
        shell.presenter().picker_window().is_none(),
        "and its window was left in the stack"
    );
}

/// The same rule the ordinary way round: the pointer moves off the bar onto a
/// window. The hover goes with it, and the window gets the motion.
#[test]
fn moving_the_pointer_onto_a_window_takes_the_bars_hover_with_it() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);
    hover_a_two_window_slot(&mut shell, &mut comp);

    assert_eq!(
        shell.handle(moved(250, 250), &mut comp, 0),
        ShellOutcome::WindowManager(InputResponse::ClientPointerMoved {
            window,
            local: Point::new(50, 50),
        })
    );
    assert_eq!(shell.session().taskbar().apps().hover(), None);
    shell.tick_taskbar(&mut comp, PICKER_OPEN_DELAY_NS + PICKER_CLOSE_GRACE_NS);
    assert!(!shell.session().taskbar().picker().is_open());
}

/// The pointer can *arrive* without moving too: the window covering the bar
/// closes, and the slot under the pointer is hovered again — no jiggling the
/// mouse to provoke it.
///
/// The panel that was open over that slot survives the whole crossing. The
/// pointer never left it, so the window passing over the bar must not be what
/// takes it down: the arrival cancels the closing grace the departure armed.
#[test]
fn closing_a_covering_window_hands_the_hover_back_without_a_motion() {
    let mut shell = shell();
    let mut comp = compositor();
    let at = hover_a_two_window_slot(&mut shell, &mut comp);
    let covering = opaque_window(&mut comp, Point::new(at.x - 40, at.y - 40), 200, 200);
    shell.present(&mut comp);
    assert_eq!(shell.session().taskbar().apps().hover(), None);

    comp.remove(covering);
    shell.present(&mut comp);

    assert_eq!(
        shell.session().taskbar().apps().hover(),
        Some(0),
        "the pointer is on the slot again, so the slot is hovered again"
    );
    assert!(
        shell.session().taskbar().picker().is_open(),
        "the panel went down behind a window that merely passed over the bar"
    );
    shell.tick_taskbar(&mut comp, PICKER_OPEN_DELAY_NS + PICKER_CLOSE_GRACE_NS);
    assert!(
        shell.session().taskbar().picker().is_open(),
        "and the grace it was on was cancelled, not merely postponed"
    );
}

/// An arrival is not a gesture: the pointer being revealed on a multi-window
/// slot hovers it but opens no hover surface, and arms no dwell either. Only a
/// real motion, rested out, asks for a picker.
#[test]
fn an_arrival_on_a_slot_opens_no_hover_surface() {
    let mut shell = shell();
    let mut comp = compositor();
    shell
        .session_mut()
        .taskbar_mut()
        .tasks_mut()
        .add(TaskId(1), "Shell");
    shell
        .session_mut()
        .taskbar_mut()
        .tasks_mut()
        .add(TaskId(2), "Logs");
    shell.set_apps(
        &mut comp,
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(10), "Terminal", IconKind::AppBundle)
                .with_windows(vec![TaskId(1), TaskId(2)]),
        ],
    );
    let at = app_slot_point(&shell, 0);
    // A window over the slot, then gone: the pointer arrives without moving.
    let covering = opaque_window(&mut comp, Point::new(at.x - 40, at.y - 40), 200, 200);
    let _ = shell.handle(moved(at.x, at.y), &mut comp, 0);
    comp.remove(covering);
    shell.present(&mut comp);

    assert_eq!(shell.session().taskbar().apps().hover(), Some(0));
    shell.tick_taskbar(&mut comp, PICKER_OPEN_DELAY_NS * 4);
    assert!(
        !shell.session().taskbar().picker().is_open(),
        "a window closing is not a gesture: it must not open a hover surface"
    );
}

/// The Switchboard capsule's instrument readout is the case where a stranded
/// hover surface is plainly visible: it opens *above* the bar, so a window
/// raised over the bar alone does not cover it. It has to close with the
/// pointer that opened it.
#[test]
fn a_window_raised_over_the_capsule_collapses_its_readout() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let capsule = capsule_point(&shell);
    let _ = shell.handle(moved(capsule.x, capsule.y), &mut comp, 0);
    assert!(shell.session().taskbar().tray().is_expanded());
    assert!(shell.presenter().readout_window().is_some());

    let covering = opaque_window(
        &mut comp,
        Point::new(capsule.x - 20, capsule.y - 20),
        60,
        60,
    );
    assert_eq!(comp.window_at(capsule), Some(covering));
    shell.present(&mut comp);

    assert!(
        !shell.session().taskbar().tray().is_expanded(),
        "the readout stayed expanded over the window that took the pointer"
    );
    assert!(shell.presenter().readout_window().is_none());
}

/// The pointer state of `window`'s Close command.
fn close_command_pointer(comp: &Compositor, window: WindowId) -> PointerState {
    comp.window_frame(window)
        .expect("the window is decorated")
        .title_bar()
        .control(WindowControlKind::Close)
        .expect("a window band seats every command")
        .state()
        .pointer
}

/// The other side of the same contract: a *window's* own decoration hover is
/// dropped when the pointer crosses onto the bar. The window manager is told
/// the pointer left, exactly as the bar is — otherwise a title-bar command
/// would stay lit while the user works the bar, advertising a press that would
/// no longer land on it.
#[test]
fn moving_the_pointer_onto_the_bar_unlights_a_windows_title_bar() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    // The Close command's own cell, asked of the title bar that laid it out
    // inside the band the frame reserved for it.
    let outer = comp.window(window).expect("live").bounds();
    let theme = shell.session().active_theme().clone();
    let frame = comp.window_frame(window).expect("the window is decorated");
    let band = frame.layout(outer, comp.scale(), &theme).title_bar;
    let cell = frame
        .title_bar()
        .layout(band, comp.scale(), &theme)
        .controls()
        .iter()
        .find(|(kind, _)| *kind == WindowControlKind::Close)
        .map(|(_, rect)| *rect)
        .expect("the frame seats a Close command");
    let on_close = centre(cell);

    shell.handle(moved(on_close.x, on_close.y), &mut comp, 0);
    assert_eq!(
        close_command_pointer(&comp, window),
        PointerState::Hover,
        "the pointer is on the Close command, so it is lit"
    );

    let onto = centre(shell.session().taskbar().layout(Scale::ONE).library);
    shell.handle(moved(onto.x, onto.y), &mut comp, 0);

    assert_eq!(
        close_command_pointer(&comp, window),
        PointerState::None,
        "a command stayed lit after the pointer crossed onto the bar"
    );
}

#[test]
fn secondary_press_over_window_reaches_window_manager() {
    let mut shell = shell();
    let mut comp = compositor();

    let _win = opaque_window(&mut comp, Point::new(100, 100), 200, 200);
    shell.handle(moved(150, 150), &mut comp, 0);
    let outcome = shell.handle(SECONDARY_PRESS, &mut comp, 0);

    // Existing behaviour: secondary press over window is handled by WM (e.g. for context menu).
    if let ShellOutcome::WindowManager(InputResponse::SecondaryActivated { .. }) = outcome {
        // ok
    } else {
        panic!("expected SecondaryActivated, got {outcome:?}");
    }
}

#[test]
fn shell_set_apps_re_presents_and_updates_the_strip() {
    let mut shell = shell();
    let mut comp = compositor();

    assert_eq!(shell.session().taskbar().apps().len(), 0);

    shell.set_apps(
        &mut comp,
        vec![
            tairix_taskbar::AppSlot::new(slot_owner(11), "One", IconKind::AppBundle),
            tairix_taskbar::AppSlot::new(slot_owner(12), "Two", IconKind::AppBundle),
        ],
    );
    assert_eq!(shell.session().taskbar().apps().len(), 2);
    assert!(shell.presenter().bar_window().is_some());
}

fn centre(rect: tairix_wm::Rect) -> Point {
    assert!(!rect.is_empty());
    rect.center()
}

pub(crate) fn app_slot_point(shell: &DesktopShell, index: usize) -> Point {
    let layout = shell.session().taskbar().layout(Scale::ONE);
    let slot = layout.apps.get(index).expect("an application slot");
    centre(*slot)
}

/// A manifest stating the two optional identity fields as well, for the
/// information panel's own attestation.
fn described_manifest_fixture(id: &str, name: &str, purpose: &str, author: &str) -> Vec<u8> {
    let mut bytes = manifest_fixture(id, name, None);
    let mut header = AppInfoHeader::from_bytes(&bytes).expect("the fixture decodes");
    header.purpose_len = u8::try_from(purpose.len()).expect("short");
    header.purpose[..purpose.len()].copy_from_slice(purpose.as_bytes());
    header.author_len = u8::try_from(author.len()).expect("short");
    header.author[..author.len()].copy_from_slice(author.as_bytes());
    bytes = header.to_le_bytes().to_vec();
    bytes
}

pub(crate) fn manifest_fixture(id: &str, name: &str, icon: Option<&str>) -> Vec<u8> {
    let mut header = manifest_header(id, name);
    header.library = tairix_abi::LibraryCategory::to_wire(Some(tairix_abi::LibraryCategory::Other));
    if let Some(icon) = icon {
        header.library_icon_len = u8::try_from(icon.len()).expect("fits");
        header.library_icon[..icon.len()].copy_from_slice(icon.as_bytes());
    }
    header.to_le_bytes().to_vec()
}

/// A manifest whose signed header says the bundle presents no icon-bar slot.
fn iconless_manifest_fixture(id: &str, name: &str) -> Vec<u8> {
    let bytes = manifest_fixture(id, name, None);
    let mut header = AppInfoHeader::from_bytes(&bytes).expect("the fixture decodes");
    header.flags |= tairix_abi::APPINFO_FLAG_NO_ICON_BAR;
    header.to_le_bytes().to_vec()
}

// ---- notification relay ---------------------------------------------

/// The full producer→desktop notification path on the host: a producer's
/// raise lands keyed to its attested identity; another producer cannot clear
/// it; the click-to-dismiss gesture routes through the session router to the
/// bar and clears the model; and a producer clearing its own is idempotent.
/// The attested origin of a producer instance `fill` running `bundle`.
fn producer_origin(fill: u8, pid: u64, bundle: &str) -> tairix_abi::Origin {
    tairix_abi::Origin::new(
        tairix_abi::origin::TrustDomain::User,
        1000,
        1000,
        pid,
        tairix_abi::ProcId::from_raw([fill; 16]),
        tairix_abi::origin::CapabilitySummary::EMPTY,
        tairix_abi::origin::ORIGIN_CONSOLE_NONE,
    )
    .with_app(
        tairix_abi::AppIdentity::new(bundle, tairix_abi::PublisherId::from_raw([1; 32]))
            .expect("a well-formed identity"),
    )
}

/// A raise of `key` at `severity`.
fn raise(key: u32, severity: NotifySeverity) -> NotifyRequest {
    NotifyRequest::Raise {
        key,
        severity,
        title: NotifyTitle::new("Battery low").expect("title"),
        body: NotifyBody::new("12% remaining").expect("body"),
    }
}

fn notification_count(shell: &DesktopShell) -> usize {
    shell
        .session()
        .taskbar()
        .notifications()
        .notification_count()
}

/// Step `shell`'s notifications to `until_ns` as its loop does, whenever a
/// step is due.
fn step_notifications(shell: &mut DesktopShell, comp: &mut Compositor, until_ns: u64) {
    let mut now_ns = 0;
    loop {
        let wait = shell.notifications_park_deadline_ns(now_ns, u64::MAX, RefreshRate::ASSUMED);
        now_ns = now_ns.saturating_add(wait.max(1));
        if now_ns > until_ns {
            break;
        }
        shell.advance_notifications(comp, now_ns);
    }
}

#[test]
fn notifications_relay_raise_dismiss_and_isolate_producers() {
    const W: u32 = 1024;
    const H: u32 = 768;
    let mut shell = shell_for(TaskbarConfig::bottom_bar(W, H));
    let mode = DisplayMode {
        width_px: W,
        height_px: H,
        stride_bytes: W * 4,
        format: DisplayFormat::Rgba8888,
    };
    let mut comp = Compositor::new(
        mode,
        Theme::dark(),
        test_chrome_cache(),
        test_frost_cache(),
        test_pressure(),
    )
    .expect("compositor");
    let policy = tairix_wallpaper::NotifyPolicy::default();
    let battery = producer_origin(42, 42, "os.tairix.battery");

    // The producer raises a notification: it lands keyed to that instance,
    // and a warning is heard as one.
    assert_eq!(
        shell.serve_notify(
            &mut comp,
            &battery,
            raise(1, NotifySeverity::Warning),
            &policy
        ),
        Ok(Some(tairix_abi::sound_cue::SoundEvent::Warning))
    );
    // Updated in place under its key, it is not heard again.
    assert_eq!(
        shell.serve_notify(
            &mut comp,
            &battery,
            raise(1, NotifySeverity::Critical),
            &policy
        ),
        Ok(None)
    );
    assert_eq!(notification_count(&shell), 1);
    let note = shell
        .session()
        .taskbar()
        .notifications()
        .notification(0)
        .expect("present");
    assert_eq!(note.producer.instance, battery.proc_id());
    assert_eq!(note.producer.source.as_str(), "os.tairix.battery");
    assert_eq!(note.title.as_str(), "Battery low");
    assert_eq!(note.severity, NotifySeverity::Critical);

    // A different producer cannot clear it.
    let other = producer_origin(99, 99, "com.example.other");
    assert_eq!(
        shell.serve_notify(&mut comp, &other, NotifyRequest::Clear { key: 1 }, &policy),
        Ok(None)
    );
    assert_eq!(notification_count(&shell), 1);

    // Clicking the card routes through the session router to the bar, which
    // has it leave — proving the router forwards a press on the popover
    // (which sits above the bar, not on it) to the taskbar.
    let card = {
        let layout = shell
            .session()
            .taskbar()
            .notifications_layout(Scale::ONE)
            .expect("popover");
        layout.cards[0].card.center()
    };
    let _ = shell.handle(moved(card.x, card.y), &mut comp, 0);
    let outcome = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(
        outcome,
        ShellOutcome::Taskbar(TaskbarResponse::DismissNotification {
            producer: battery.proc_id(),
            key: 1,
        })
    );
    step_notifications(&mut shell, &mut comp, NANOS_PER_SEC_U64);
    assert_eq!(notification_count(&shell), 0);

    // The producer clearing its own now-gone notification is a harmless no-op.
    assert_eq!(
        shell.serve_notify(
            &mut comp,
            &battery,
            NotifyRequest::Clear { key: 1 },
            &policy
        ),
        Ok(None)
    );
    assert_eq!(notification_count(&shell), 0);
}

/// A notification's popover rises, is read undisturbed, and sinks away by
/// itself: a window placed where its motion stands, catching the pointer only
/// while it stays, and gone once it has left.
#[test]
fn a_notification_leaves_the_screen_by_itself() {
    let (mut shell, mut comp) = headless_desktop();
    assert!(shell
        .serve_notify(
            &mut comp,
            &producer_origin(42, 42, "os.tairix.battery"),
            raise(1, NotifySeverity::Warning),
            &tairix_wallpaper::NotifyPolicy::default(),
        )
        .is_ok());
    let id = shell
        .presenter()
        .notifications_window()
        .expect("the popover is up");
    let catch = |comp: &Compositor| comp.window(id).map(tairix_wm::Window::pointer_catch);
    let opacity = |comp: &Compositor| comp.window(id).map(tairix_wm::Window::opacity);
    assert_eq!(opacity(&comp), Some(0), "unseen until it rises");

    step_notifications(&mut shell, &mut comp, NANOS_PER_SEC_U64);
    let panel = shell
        .session()
        .taskbar()
        .notifications_layout(Scale::ONE)
        .expect("a popover")
        .panel;
    assert_eq!(comp.window(id).expect("up").origin(), panel.origin);
    assert_eq!(opacity(&comp), Some(u8::MAX));
    assert_eq!(catch(&comp), Some(PointerCatch::Bounds));

    let read_ns =
        shell.notifications_park_deadline_ns(NANOS_PER_SEC_U64, u64::MAX, RefreshRate::ASSUMED);
    assert!(
        read_ns > 3 * NANOS_PER_SEC_U64,
        "{read_ns} ns to read it in"
    );
    let leaves_ns = NANOS_PER_SEC_U64 + read_ns;
    assert!(!shell.advance_notifications(&mut comp, leaves_ns));
    assert!(!shell.advance_notifications(&mut comp, leaves_ns + 100_000_000));
    let faded = opacity(&comp).expect("still leaving");
    assert!(0 < faded && faded < u8::MAX);
    assert_ne!(comp.window(id).expect("leaving").origin(), panel.origin);
    assert_eq!(catch(&comp), Some(PointerCatch::None));

    assert!(shell.advance_notifications(&mut comp, leaves_ns + NANOS_PER_SEC_U64));
    assert_eq!(shell.presenter().notifications_window(), None);
    assert!(comp.window(id).is_none());
    assert_eq!(
        shell.notifications_park_deadline_ns(leaves_ns, u64::MAX, RefreshRate::ASSUMED),
        u64::MAX,
        "nothing is left to wake for"
    );
}

/// A notice the policy refuses is never shown, is answered as accepted, and
/// withdraws what the same key showed before.
#[test]
fn a_notice_the_policy_refuses_is_never_shown() {
    let (mut shell, mut comp) = headless_desktop();
    let chat = producer_origin(7, 7, "com.example.chat");
    let mut policy = tairix_wallpaper::NotifyPolicy::default();
    assert!(shell
        .serve_notify(&mut comp, &chat, raise(1, NotifySeverity::Info), &policy)
        .is_ok());
    assert_eq!(notification_count(&shell), 1);

    let chat_id = tairix_abi::BundleId::new("com.example.chat").expect("a bounded identity");
    assert!(policy
        .set_level(chat_id, tairix_wallpaper::NotifyLevel::Critical)
        .is_ok());
    assert_eq!(
        shell.serve_notify(&mut comp, &chat, raise(1, NotifySeverity::Warning), &policy),
        Ok(None),
        "a suppressed notice is not the producer's fault, and is not heard"
    );
    assert_eq!(
        notification_count(&shell),
        0,
        "the replaced notice went too"
    );
    assert!(shell
        .serve_notify(
            &mut comp,
            &chat,
            raise(2, NotifySeverity::Critical),
            &policy
        )
        .is_ok());
    assert_eq!(notification_count(&shell), 1);

    policy.set_enabled(false);
    assert!(shell
        .serve_notify(
            &mut comp,
            &chat,
            raise(3, NotifySeverity::Critical),
            &policy
        )
        .is_ok());
    assert_eq!(
        notification_count(&shell),
        1,
        "the switch shows nothing new"
    );
}

/// A policy change holds what is already showing to the new policy.
#[test]
fn a_changed_policy_withdraws_what_it_no_longer_admits() {
    let (mut shell, mut comp) = headless_desktop();
    let policy = tairix_wallpaper::NotifyPolicy::default();
    for (fill, bundle) in [(1, "com.example.chat"), (2, "os.tairix.netstack")] {
        let origin = producer_origin(fill, u64::from(fill), bundle);
        assert!(shell
            .serve_notify(&mut comp, &origin, raise(1, NotifySeverity::Info), &policy)
            .is_ok());
    }
    let mut muted = policy.clone();
    let chat = tairix_abi::BundleId::new("com.example.chat").expect("a bounded identity");
    assert!(muted
        .set_level(chat, tairix_wallpaper::NotifyLevel::None)
        .is_ok());
    shell.withdraw_unadmitted(&mut comp, &muted);
    let left: Vec<&str> = shell
        .session()
        .taskbar()
        .notifications()
        .notifications()
        .map(|note| note.producer.source.as_str())
        .collect();
    assert_eq!(left, ["os.tairix.netstack"]);
}

/// A producer running no verified bundle has no name a policy could hold, so
/// it is refused and nothing is shown or remembered for it.
#[test]
fn a_producer_with_no_bundle_is_refused() {
    let (mut shell, mut comp) = headless_desktop();
    let bare = tairix_abi::Origin::new(
        tairix_abi::origin::TrustDomain::User,
        1000,
        1000,
        5,
        tairix_abi::ProcId::from_raw([5; 16]),
        tairix_abi::origin::CapabilitySummary::EMPTY,
        tairix_abi::origin::ORIGIN_CONSOLE_NONE,
    );
    let policy = tairix_wallpaper::NotifyPolicy::default();
    assert_eq!(
        shell.serve_notify(
            &mut comp,
            &bare,
            raise(1, NotifySeverity::Critical),
            &policy
        ),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(notification_count(&shell), 0);
}

/// Only the desktop's own Settings application learns which programs have
/// notified, and it learns every one that has, suppressed or not.
#[test]
fn the_sources_that_notified_are_answered_to_settings_alone() {
    let (mut shell, mut comp) = headless_desktop();
    let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
    let own = tairix_abi::AppIdentity::new("os.tairix.desktop", publisher).expect("identity");
    shell.set_own_app(Some(own));
    let mut policy = tairix_wallpaper::NotifyPolicy::default();
    policy.set_enabled(false);
    let chat = producer_origin(7, 7, "com.example.chat");
    assert!(shell
        .serve_notify(&mut comp, &chat, raise(1, NotifySeverity::Info), &policy)
        .is_ok());

    let settings = tairix_abi::AppIdentity::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher)
        .expect("identity");
    let answered: Vec<&str> = shell
        .notify_sources(Some(&settings))
        .expect("Settings is answered")
        .iter()
        .map(tairix_abi::BundleId::as_str)
        .collect();
    assert_eq!(answered, ["com.example.chat"]);
    let files = tairix_abi::AppIdentity::new("os.tairix.files", publisher).expect("identity");
    assert_eq!(
        shell.notify_sources(Some(&files)).map(<[_]>::len),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        shell.notify_sources(None).map(<[_]>::len),
        Err(Errno::PermissionDenied)
    );
}

/// Only the desktop's own Settings application may ask for the lock, and
/// only where a password can be verified to open it again.
#[test]
fn a_lock_is_asked_for_by_settings_alone_and_only_where_it_can_open() {
    let (mut shell, mut comp) = headless_desktop();
    let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
    let own = tairix_abi::AppIdentity::new("os.tairix.desktop", publisher).expect("identity");
    let settings = tairix_abi::AppIdentity::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher)
        .expect("identity");
    let files = tairix_abi::AppIdentity::new("os.tairix.files", publisher).expect("identity");
    shell.set_own_app(Some(own));

    assert_eq!(
        shell.request_lock(Some(&settings)),
        Err(Errno::NotSupported),
        "no broker: a lock nothing could open would strand the user"
    );
    shell.set_elevation_available(&mut comp, true);
    assert_eq!(
        shell.request_lock(Some(&files)),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(shell.request_lock(None), Err(Errno::PermissionDenied));
    assert!(!shell.take_lock_request());
    assert_eq!(shell.request_lock(Some(&settings)), Ok(()));
    assert!(shell.take_lock_request());
    assert!(!shell.take_lock_request(), "one request, one lock");
}

/// The fixture zone store, held as if read through descriptor 9.
fn held_zones() -> crate::HeldZones {
    let bytes: &'static [u8] =
        alloc::boxed::Box::leak(tairix_tz::testkit::store().into_boxed_slice());
    let info = alloc::boxed::Box::leak(alloc::boxed::Box::new(
        tairix_tz::ZoneInfo::parse(bytes).expect("the fixture parses"),
    ));
    crate::HeldZones { info, fd: 9 }
}

/// A region's conventions hand the bar the widest lines they write, so its
/// clock keeps room for them; conventions writing the same lines reshape
/// nothing.
#[test]
fn adopting_a_region_hands_the_bar_its_widest_lines() {
    let (mut shell, _comp) = headless_desktop();
    shell.set_zones(Some(held_zones()));
    let widest = |shell: &DesktopShell| shell.session().taskbar().clock().widest().to_vec();
    let mut settings = DesktopSettings::default();
    let adopted = shell.adopt_civil(&settings);
    assert_eq!(
        (adopted.zone, adopted.region, adopted.reshaped),
        (
            tairix_tz::Decided::StoreDefault,
            tairix_tz::Decided::StoreDefault,
            true
        )
    );
    assert_eq!(widest(&shell)[1].time, "22:58");
    assert_eq!(widest(&shell)[1].date, "28/12/2088");
    assert!(!shell.adopt_civil(&settings).reshaped, "the same choice");
    settings.region = tairix_wallpaper::RegionCode::new("IE");
    assert!(!shell.adopt_civil(&settings).reshaped, "the same patterns");
    settings.region = tairix_wallpaper::RegionCode::new("US");
    assert!(shell.adopt_civil(&settings).reshaped);
    assert_eq!(widest(&shell)[1].time, "10:58 PM");
    assert_eq!(widest(&shell)[1].date, "12/28/2088");
}

/// A new region is read at once rather than at the next minute, and the bar
/// is presented once for it.
#[test]
fn a_civil_change_is_told_at_once_and_presented_once() {
    let (mut shell, mut comp) = headless_desktop();
    shell.set_zones(Some(held_zones()));
    let mut settings = DesktopSettings::default();
    let _ = shell.adopt_civil(&settings);
    // 2026-10-18 13:05 UTC.
    let reading = tairix_abi::time::WallClockReading::new(
        tairix_abi::time::Time64::from_secs(1_792_328_700),
        tairix_abi::time::WallTimeState::Trusted,
    );
    let lines = |shell: &DesktopShell| shell.session().taskbar().clock().lines().clone();
    assert!(shell.tell_time(&mut comp, Some(reading), 0));
    assert_eq!(
        (lines(&shell).time, lines(&shell).date),
        (String::from("14:05"), String::from("18/10/2026"))
    );
    assert!(
        !shell.tell_time(&mut comp, Some(reading), 1),
        "nothing moved"
    );

    settings.region = tairix_wallpaper::RegionCode::new("US");
    let _ = shell.adopt_civil(&settings);
    assert!(shell.clock().is_due(2), "due at once");
    let before = shell.settle_work();
    assert!(shell.tell_time(&mut comp, Some(reading), 2));
    assert_eq!(
        (lines(&shell).time, lines(&shell).date),
        (String::from("2:05 PM"), String::from("10/18/2026"))
    );
    assert_eq!(work_since(&shell, before).0, 1, "one present");
}

/// Any application the kernel attests is delegated the zone store, public and
/// read-only as it is, but only where the session holds one; a caller no
/// application is attested as is refused.
#[test]
fn the_zone_store_is_delegated_to_any_attested_application() {
    let (mut shell, _comp) = headless_desktop();
    let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
    let own = tairix_abi::AppIdentity::new("os.tairix.desktop", publisher).expect("identity");
    let settings = tairix_abi::AppIdentity::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher)
        .expect("identity");
    let other = tairix_abi::AppIdentity::new(
        "org.example.clock",
        tairix_abi::PublisherId::from_raw([2; 32]),
    )
    .expect("identity");
    shell.set_own_app(Some(own));

    assert_eq!(
        shell.zone_store_descriptor(Some(&settings), ASKER),
        Err(Errno::NotFound),
        "no store held"
    );
    shell.set_zones(Some(held_zones()));
    assert_eq!(shell.zone_store_descriptor(Some(&settings), ASKER), Ok(9));
    assert_eq!(shell.zone_store_descriptor(Some(&other), ASKER), Ok(9));
    assert_eq!(
        shell.zone_store_descriptor(None, ASKER),
        Err(Errno::PermissionDenied)
    );
}

/// The process a zone-store request in these tests comes from.
const ASKER: tairix_abi::ProcId = tairix_abi::ProcId::from_raw([0x11; 16]);

/// The zone the clock reads, resolved against the store, is what every
/// windowed application is told; with no store there is none to tell.
#[test]
fn the_clock_s_zone_is_published_as_it_was_resolved() {
    let (mut shell, _comp) = headless_desktop();
    let settings = DesktopSettings::default();
    shell.adopt_civil(&settings);
    assert_eq!(shell.clock_zone(), None, "no store");
    shell.set_zones(Some(held_zones()));
    shell.adopt_civil(&settings);
    assert_eq!(
        shell.clock_zone().map(|zone| String::from(zone.as_str())),
        Some(String::from("Europe/London")),
        "the store's default"
    );
    let chosen = DesktopSettings {
        time_zone: tairix_abi::zone::ZoneName::new("Asia/Kolkata"),
        ..DesktopSettings::default()
    };
    shell.adopt_civil(&chosen);
    assert_eq!(
        shell.clock_zone().map(|zone| String::from(zone.as_str())),
        Some(String::from("Asia/Kolkata")),
        "the user's choice"
    );
}

/// A change of the zone alone moves the zone the desktop describes to every
/// application, which the session tells once its clock has adopted it.
#[test]
fn a_zone_changed_alone_is_the_zone_the_desktop_describes() {
    let (mut shell, comp) = headless_desktop();
    shell.set_zones(Some(held_zones()));
    let described = |shell: &DesktopShell| {
        desktop_info(&comp, shell)
            .expect("described")
            .zone()
            .map(|zone| String::from(zone.as_str()))
    };
    let _ = shell.adopt_civil(&DesktopSettings::default());
    assert_eq!(described(&shell), Some(String::from("Europe/London")));
    let chosen = DesktopSettings {
        time_zone: tairix_abi::zone::ZoneName::new("Asia/Kolkata"),
        ..DesktopSettings::default()
    };
    let _ = shell.adopt_civil(&chosen);
    assert_eq!(described(&shell), Some(String::from("Asia/Kolkata")));
}

/// The documents folders installed manifests name, by bundle id, and the
/// requests handed on for the file worker.
#[derive(Default)]
struct Manifests {
    named: Vec<(&'static str, &'static str)>,
    asks: Vec<crate::documents::DocumentsAsk>,
}

impl crate::documents::DocumentsFolders for Manifests {
    fn named(&self, app: &tairix_abi::AppIdentity) -> Option<String> {
        self.named
            .iter()
            .find(|(bundle, _)| *bundle == app.bundle_id())
            .map(|(_, folder)| String::from(*folder))
    }

    fn ask(&mut self, ask: crate::documents::DocumentsAsk) {
        self.asks.push(ask);
    }
}

/// Counts the documents folders refused it is handed.
struct DocumentsRefusals(core::sync::atomic::AtomicUsize);

impl tairix_log::Sink for DocumentsRefusals {
    fn write_event(&self, event: &tairix_log::Event<'_>) {
        if event.id == crate::documents::DOCUMENTS_FOLDER_REFUSED {
            self.0.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// A request for the documents folder an installed manifest names is handed
/// on with its owner and application; one from a caller running no
/// verified bundle, or whose manifest names none or no one visible folder,
/// is refused before any folder is looked at, and recorded.
#[test]
fn the_window_host_hands_on_only_a_documents_folder_its_manifest_names() {
    static REFUSED: DocumentsRefusals = DocumentsRefusals(core::sync::atomic::AtomicUsize::new(0));
    let mut shell = shell_audited(TaskbarConfig::bottom_bar(640, 480), &REFUSED);
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let mut apps = AppBarService::new();
    let mut manifests = Manifests {
        named: vec![
            ("os.tairix.openmicro", "Open Micro"),
            ("com.example.hidden", ".Open Micro"),
            ("com.example.nested", "Open/Micro"),
        ],
        asks: Vec::new(),
    };
    let app = |bundle| {
        tairix_abi::AppIdentity::new(bundle, tairix_abi::PublisherId::from_raw([7; 32]))
            .expect("an identity")
    };
    let owner = window_owner(1);
    let mut unserved = Unserved::new();
    let mut host = ShellWindowHost {
        documents: &mut manifests,
        ..unserved.host(
            (&mut shell, &mut comp, &mut windows),
            &mut picker,
            &mut apps,
        )
    };
    let mut ask = |app: Option<&tairix_abi::AppIdentity>| {
        tairix_window::WindowHost::documents_folder_requested(&mut host, owner, app)
    };
    assert_eq!(ask(Some(&app("os.tairix.openmicro"))), Ok(()));
    for refused in [
        None,
        Some(app("com.example.undeclared")),
        Some(app("com.example.hidden")),
        Some(app("com.example.nested")),
    ] {
        assert_eq!(
            ask(refused.as_ref()),
            Err(Errno::PermissionDenied),
            "{refused:?}"
        );
    }
    assert_eq!(REFUSED.0.load(core::sync::atomic::Ordering::Relaxed), 4);
    assert_eq!(
        manifests.asks,
        vec![crate::documents::DocumentsAsk {
            owner,
            app: app("os.tairix.openmicro"),
            name: String::from("Open Micro"),
        }]
    );
}

/// Counts the events of one id it is handed.
struct RefusalCount(tairix_log::EventId, core::sync::atomic::AtomicUsize);

impl tairix_log::Sink for RefusalCount {
    fn write_event(&self, event: &tairix_log::Event<'_>) {
        if event.id == self.0 {
            self.1.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Every request only Settings may make, refused to another caller, is on
/// the audit trail; one Settings makes is not, nor is one any application
/// may make.
#[test]
fn a_settings_only_request_refused_to_another_caller_is_recorded() {
    static REFUSALS: RefusalCount = RefusalCount(
        crate::COMPONENT_REQUEST_REFUSED,
        core::sync::atomic::AtomicUsize::new(0),
    );
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut shell = DesktopShell::new(
        TaskbarConfig::bottom_bar(640, 480),
        TEST_SEAT,
        (TEST_FRAME_BYTES, 0),
        &NORMAL_PRESSURE,
        &REFUSALS,
    );
    let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
    let own = tairix_abi::AppIdentity::new("os.tairix.desktop", publisher).expect("identity");
    let settings = tairix_abi::AppIdentity::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher)
        .expect("identity");
    let files = tairix_abi::AppIdentity::new("os.tairix.files", publisher).expect("identity");
    shell.set_own_app(Some(own));
    let refused = || REFUSALS.1.load(core::sync::atomic::Ordering::Relaxed);
    let desktop = tairix_wallpaper::DesktopSettings::default();
    let document = "screensaver.saver = os.tairix.saver.life\n";

    assert_eq!(shell.notify_sources(Some(&settings)).map(<[_]>::len), Ok(0));
    assert_eq!(
        shell.request_screensaver_preview(Some(&settings), document, (&desktop, true)),
        Ok(())
    );
    assert_eq!(refused(), 0, "Settings asking is not a refusal");
    assert!(shell.notify_sources(Some(&files)).is_err());
    assert_eq!(shell.request_lock(None), Err(Errno::PermissionDenied));
    assert_eq!(
        shell.request_screensaver_preview(Some(&files), document, (&desktop, true)),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(refused(), 3);
    assert_eq!(
        shell.zone_store_descriptor(Some(&files), ASKER),
        Err(Errno::NotFound),
        "any application may take the zone store: this session holds none"
    );
    assert_eq!(refused(), 3, "the zone store is no component's alone");
}

/// Counts the events of one id that name [`ASKER`] as the process asking.
struct NamingAsker(tairix_log::EventId, core::sync::atomic::AtomicUsize);

impl tairix_log::Sink for NamingAsker {
    fn write_event(&self, event: &tairix_log::Event<'_>) {
        let mut hex = [0u8; tairix_abi::PROC_ID_HEX_LEN];
        let asker = tairix_log::FieldValue::Str(ASKER.write_hex(&mut hex));
        let named = event
            .fields
            .iter()
            .any(|field| field.key == "process" && field.value == asker);
        if event.id == self.0 && named {
            self.1.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// The zone store refused to a caller no application is attested as is on
/// the audit trail, naming the process that asked.
#[test]
fn the_zone_store_refused_to_an_unattested_caller_is_recorded() {
    static REFUSALS: NamingAsker = NamingAsker(
        crate::UNATTESTED_REQUEST_REFUSED,
        core::sync::atomic::AtomicUsize::new(0),
    );
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let shell = DesktopShell::new(
        TaskbarConfig::bottom_bar(640, 480),
        TEST_SEAT,
        (TEST_FRAME_BYTES, 0),
        &NORMAL_PRESSURE,
        &REFUSALS,
    );
    let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
    let files = tairix_abi::AppIdentity::new("os.tairix.files", publisher).expect("identity");
    let refused = || REFUSALS.1.load(core::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        shell.zone_store_descriptor(Some(&files), ASKER),
        Err(Errno::NotFound)
    );
    assert_eq!(refused(), 0, "an attested caller is answered");
    assert_eq!(
        shell.zone_store_descriptor(None, ASKER),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(refused(), 1);
}

/// Only the desktop's own Settings application may preview a screensaver,
/// only while nothing holds the seat, and only by the screensaver's keys.
#[test]
fn a_screensaver_preview_is_asked_for_by_settings_alone_by_its_own_keys() {
    use tairix_abi::bounded_text::BoundedText;
    use tairix_abi::saver::{
        Choice, ChoiceValue, Choices, OptionKey, SaverOption, SaverOptionKind, SaverValue,
    };
    use tairix_wallpaper::DesktopSettings;

    let (mut shell, _comp) = headless_desktop();
    let publisher = tairix_abi::PublisherId::from_raw([1; 32]);
    let own = tairix_abi::AppIdentity::new("os.tairix.desktop", publisher).expect("identity");
    let settings = tairix_abi::AppIdentity::new(tairix_taskbar::system::SETTINGS_BUNDLE, publisher)
        .expect("identity");
    let files = tairix_abi::AppIdentity::new("os.tairix.files", publisher).expect("identity");
    shell.set_own_app(Some(own));
    let desktop = DesktopSettings::default();
    let document =
        "screensaver.saver = os.tairix.saver.life\nsaver.os.tairix.saver.life.speed = fast\n";
    let mut ask = |caller: Option<&tairix_abi::AppIdentity>, document: &str, seat_free: bool| {
        shell.request_screensaver_preview(caller, document, (&desktop, seat_free))
    };

    assert_eq!(
        ask(Some(&files), document, true),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(ask(None, document, true), Err(Errno::PermissionDenied));
    assert_eq!(ask(Some(&settings), document, false), Err(Errno::SeatBusy));
    assert_eq!(
        ask(Some(&settings), "wallpaper = a.jpg\n", true),
        Err(Errno::OutOfRange),
        "a key outside the screensaver's own"
    );
    assert_eq!(
        ask(
            Some(&settings),
            "saver.os.tairix.saver.life.speed = Fast\n",
            true
        ),
        Err(Errno::OutOfRange),
        "a value no option could hold"
    );
    assert!(shell.take_screensaver_preview().is_none());

    assert_eq!(
        shell.request_screensaver_preview(Some(&settings), document, (&desktop, true)),
        Ok(())
    );
    let asked = shell.take_screensaver_preview().expect("a preview");
    assert_eq!(asked.choice.as_str(), "os.tairix.saver.life");
    let choice = |value: &str| Choice {
        value: ChoiceValue::new(value).expect("a value"),
        label: BoundedText::new(value).expect("a label"),
    };
    let speed = SaverOption::new(
        OptionKey::new("speed").expect("a key"),
        (
            BoundedText::new("Speed").expect("a label"),
            BoundedText::EMPTY,
        ),
        SaverOptionKind::Choice {
            choices: Choices::new(&[choice("slow"), choice("normal"), choice("fast")])
                .expect("three"),
            default: 1,
        },
    )
    .expect("an option");
    let life = tairix_abi::BundleId::new("os.tairix.saver.life").expect("an identifier");
    assert_eq!(
        asked.values.value(&life, &speed),
        SaverValue::Choice(ChoiceValue::new("fast").expect("a value"))
    );
    assert_eq!(
        (&asked.slides, asked.names),
        (&desktop.slides, desktop.task_names),
        "a key the pane did not name keeps what the desktop holds"
    );
    assert!(
        shell.take_screensaver_preview().is_none(),
        "one request, one preview"
    );
}

/// The screensaver's ground is the backdrop alone: the colour where no
/// picture is installed.
#[test]
fn the_backdrop_ground_is_the_colour_where_no_picture_is_installed() {
    let (shell, _comp) = headless_desktop();
    let ground = shell
        .backdrop_ground(
            tairix_wallpaper::Backdrop::Colour(tairix_colour::Rgb::new(10, 20, 30)),
            8,
            4,
        )
        .expect("a ground");
    assert_eq!((ground.width(), ground.height()), (8, 4));
    assert_eq!(
        ground.get(3, 2),
        Some(tairix_wm::Color::rgb(10, 20, 30).premultiply())
    );
}

// ---- window-owner responsiveness (vigil) -----------------------------

#[test]
fn hang_tracker_flags_only_after_threshold_of_backpressure() {
    let mut tracker = crate::HangTracker::new();

    // The first refusal opens the suspicion window but proves nothing yet.
    assert!(!tracker.note_refused(7, tairix_abi::Errno::WouldBlock, 1_000));
    assert!(!tracker.is_unresponsive(7));
    assert_eq!(tracker.unresponsive_count(), 0);

    // Refusals inside the threshold keep the verdict unchanged.
    assert!(!tracker.note_refused(
        7,
        tairix_abi::Errno::WouldBlock,
        1_000 + crate::UNRESPONSIVE_AFTER_NS / 2,
    ));
    assert!(!tracker.is_unresponsive(7));

    // The refusal that crosses the threshold flags the owner — exactly once.
    assert!(tracker.note_refused(
        7,
        tairix_abi::Errno::WouldBlock,
        1_000 + crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert!(tracker.is_unresponsive(7));
    assert_eq!(tracker.unresponsive_count(), 1);
    assert!(!tracker.note_refused(
        7,
        tairix_abi::Errno::WouldBlock,
        2_000 + crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert_eq!(tracker.unresponsive_count(), 1);
}

#[test]
fn hang_tracker_clears_on_an_accepted_delivery() {
    let mut tracker = crate::HangTracker::new();

    // A suspect that drains before the threshold was never unresponsive:
    // clearing it changes nothing the tray must repaint.
    assert!(!tracker.note_refused(7, tairix_abi::Errno::WouldBlock, 0));
    assert!(!tracker.note_delivered(7));

    // A flagged owner that drains recovers, and the change is reported.
    assert!(!tracker.note_refused(7, tairix_abi::Errno::WouldBlock, 0));
    assert!(tracker.note_refused(
        7,
        tairix_abi::Errno::WouldBlock,
        crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert!(tracker.note_delivered(7));
    assert!(!tracker.is_unresponsive(7));
    assert_eq!(tracker.unresponsive_count(), 0);

    // The suspicion window restarts from scratch after a recovery.
    assert!(!tracker.note_refused(
        7,
        tairix_abi::Errno::WouldBlock,
        2 * crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert!(!tracker.is_unresponsive(7));
}

#[test]
fn hang_tracker_treats_only_backpressure_as_evidence() {
    let mut tracker = crate::HangTracker::new();

    // A torn-down mailbox is the reap path's business, not hang evidence —
    // and it drops any standing suspicion so a recycled task id starts clean.
    assert!(!tracker.note_refused(7, tairix_abi::Errno::WouldBlock, 0));
    assert!(!tracker.note_refused(7, tairix_abi::Errno::NotFound, 1));
    assert!(!tracker.note_refused(
        7,
        tairix_abi::Errno::WouldBlock,
        crate::UNRESPONSIVE_AFTER_NS + 2,
    ));
    assert!(!tracker.is_unresponsive(7));

    // Any other refusal is no evidence either way — including
    // `LengthOutOfRange`, the syscall layer's malformed-call error, which
    // must never be miscounted as the receiver hanging.
    assert!(!tracker.note_refused(9, tairix_abi::Errno::PermissionDenied, 0));
    assert!(!tracker.note_refused(9, tairix_abi::Errno::MessageTooLarge, 0));
    assert!(!tracker.note_refused(9, tairix_abi::Errno::LengthOutOfRange, 0));
    assert!(!tracker.is_unresponsive(9));
    assert_eq!(tracker.unresponsive_count(), 0);
}

/// A continuous run of `LengthOutOfRange` refusals — the syscall layer's
/// malformed-call error, not the mailbox-full backpressure signal — never
/// accumulates into a verdict, even once enough time has passed that real
/// backpressure would have crossed the threshold. This is the regression
/// case for the bug where the tracker keyed on an errno that also meant
/// "malformed call": a bug in the sender must never read as the receiver
/// hanging.
#[test]
fn hang_tracker_never_flags_a_malformed_call_refusal() {
    let mut tracker = crate::HangTracker::new();

    assert!(!tracker.note_refused(7, tairix_abi::Errno::LengthOutOfRange, 0));
    assert!(!tracker.note_refused(
        7,
        tairix_abi::Errno::LengthOutOfRange,
        crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert!(!tracker.note_refused(
        7,
        tairix_abi::Errno::LengthOutOfRange,
        10 * crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert!(!tracker.is_unresponsive(7));
    assert_eq!(tracker.unresponsive_count(), 0);
}

#[test]
fn hang_tracker_forget_reports_only_a_standing_verdict() {
    let mut tracker = crate::HangTracker::new();

    // Forgetting an unknown or merely-suspect owner changes nothing.
    assert!(!tracker.forget(7));
    assert!(!tracker.note_refused(7, tairix_abi::Errno::WouldBlock, 0));
    assert!(!tracker.forget(7));

    // Forgetting a flagged owner (its exit was reaped) clears the verdict
    // and reports the change so the tray repaints.
    assert!(!tracker.note_refused(8, tairix_abi::Errno::WouldBlock, 0));
    assert!(tracker.note_refused(
        8,
        tairix_abi::Errno::WouldBlock,
        crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert!(tracker.forget(8));
    assert!(!tracker.is_unresponsive(8));
    assert_eq!(tracker.unresponsive_count(), 0);
}

#[test]
fn hang_tracker_counts_every_flagged_owner_and_saturates() {
    let mut tracker = crate::HangTracker::new();
    for owner in 0..3u64 {
        assert!(!tracker.note_refused(owner, tairix_abi::Errno::WouldBlock, 0));
        assert!(tracker.note_refused(
            owner,
            tairix_abi::Errno::WouldBlock,
            crate::UNRESPONSIVE_AFTER_NS,
        ));
    }
    assert_eq!(tracker.unresponsive_count(), 3);

    // The count is a u16 for the tray summary; a pathological census
    // saturates rather than wrapping.
    for owner in 3..70_000u64 {
        let _ = tracker.note_refused(owner, tairix_abi::Errno::WouldBlock, 0);
        let _ = tracker.note_refused(
            owner,
            tairix_abi::Errno::WouldBlock,
            crate::UNRESPONSIVE_AFTER_NS,
        );
    }
    assert_eq!(tracker.unresponsive_count(), u16::MAX);
}

/// `unresponsive_owners` walks exactly the flagged set, in ascending
/// order, naming neither a merely-suspect owner nor one that has since
/// recovered or been forgotten.
#[test]
fn hang_tracker_unresponsive_owners_names_exactly_the_flagged_set() {
    let mut tracker = crate::HangTracker::new();
    assert_eq!(
        tracker.unresponsive_owners().collect::<Vec<_>>(),
        Vec::<u64>::new()
    );

    // A merely-suspect owner (below the threshold) is not named.
    assert!(!tracker.note_refused(9, tairix_abi::Errno::WouldBlock, 0));
    assert!(tracker.unresponsive_owners().next().is_none());

    // Two owners cross the threshold and are both named, ascending.
    assert!(tracker.note_refused(
        9,
        tairix_abi::Errno::WouldBlock,
        crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert!(!tracker.note_refused(3, tairix_abi::Errno::WouldBlock, 0));
    assert!(tracker.note_refused(
        3,
        tairix_abi::Errno::WouldBlock,
        crate::UNRESPONSIVE_AFTER_NS,
    ));
    assert_eq!(
        tracker.unresponsive_owners().collect::<Vec<_>>(),
        vec![3, 9]
    );

    // A recovered owner drops out; a forgotten one too.
    assert!(tracker.note_delivered(3));
    assert_eq!(tracker.unresponsive_owners().collect::<Vec<_>>(), vec![9]);
    assert!(tracker.forget(9));
    assert!(tracker.unresponsive_owners().next().is_none());
}

// ---- switchboard tray relay -------------------------------------------

/// A well-formed summary fixture: `jobs` background jobs, nothing else
/// notable, a modest CPU reading.
fn tray_summary(jobs: u16) -> tairix_abi::switchboard_ipc::TraySummary {
    tairix_abi::switchboard_ipc::TraySummary {
        jobs,
        recovery: 0,
        cpu_busy_permille: tairix_abi::switchboard_ipc::Permille::new(120).expect("permille"),
        pressure: None,
        top_task: None,
        power_capable: false,
    }
}

/// The centre of the Switchboard capsule's slot on the bar laid out at 100%.
fn capsule_point(shell: &DesktopShell) -> Point {
    let slot = shell.session().taskbar().layout(Scale::ONE).switchboard;
    assert!(!slot.is_empty(), "the capsule slot has a region");
    slot.center()
}

/// The relay drives the capsule from the published summary and falls back to
/// calm when the feed clears (the service exited): the session-side halves of
/// the T9/T10 feed contract.
#[test]
fn tray_relay_drives_the_capsule_and_clears_to_calm() {
    let mut shell = shell();
    let mut comp = compositor();

    // No feed yet: the capsule rests calm.
    let state = shell.session().taskbar().tray().signal().state();
    assert_eq!(state.activity, tairix_controls::ActivityState::Idle);

    // A published summary with background jobs drives the working seam.
    shell.set_tray_summary(&mut comp, Some(tray_summary(2)));
    let state = shell.session().taskbar().tray().signal().state();
    assert_eq!(state.activity, tairix_controls::ActivityState::Working);

    // The service died: the reap path clears the feed and the capsule
    // returns to calm rather than freezing the dead service's last summary.
    shell.set_tray_summary(&mut comp, None);
    let state = shell.session().taskbar().tray().signal().state();
    assert_eq!(state.activity, tairix_controls::ActivityState::Idle);
}

/// The session's own delivery evidence flags the capsule's hung posture and
/// releases it — independent of the service feed.
#[test]
fn tray_relay_flags_and_releases_the_hung_posture() {
    let mut shell = shell();
    let mut comp = compositor();

    shell.set_tray_unresponsive(&mut comp, 1);
    let state = shell.session().taskbar().tray().signal().state();
    assert_eq!(state.recovery, tairix_controls::RecoveryState::Hung);

    shell.set_tray_unresponsive(&mut comp, 0);
    let state = shell.session().taskbar().tray().signal().state();
    assert_eq!(state.recovery, tairix_controls::RecoveryState::None);
}

/// The capsule's gestures reach the session as the bar's own open request:
/// a quick press and release asks for the live task list, and a press held
/// past the bar's long-press threshold asks for recovery instead. The press
/// itself acts on nothing — the gesture resolves on release.
#[test]
fn capsule_gestures_ask_the_session_to_open_switchboard() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);

    // Hovering the capsule expands its instrument readout as a popover
    // window; that is presentation, and the press only begins the gesture.
    let capsule = capsule_point(&shell);
    let _ = shell.handle(moved(capsule.x, capsule.y), &mut comp, 0);
    assert!(shell.session().taskbar().tray().is_expanded());
    assert!(shell.presenter().readout_window().is_some());
    assert_eq!(
        shell.handle(PRIMARY_PRESS, &mut comp, 0),
        ShellOutcome::Ignored,
        "the press begins the gesture and acts on nothing yet"
    );

    // Released promptly, it asks for what the machine is doing.
    assert_eq!(
        shell.handle(PRIMARY_RELEASE, &mut comp, QUICK_PRESS_NS),
        ShellOutcome::Taskbar(TaskbarResponse::OpenSwitchboard {
            section: CommandSection::Resources,
        })
    );

    // Held past the threshold, the same gesture asks for recovery.
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(
        shell.handle(PRIMARY_RELEASE, &mut comp, LONG_PRESS_NS),
        ShellOutcome::Taskbar(TaskbarResponse::OpenSwitchboard {
            section: CommandSection::Recovery,
        })
    );
}

/// A wheel where a window covers the capsule is that window's, not the task
/// list's: the same "whatever is drawn there owns the gesture" rule as a
/// press, applied to the one scroll the bar claims.
#[test]
fn a_scroll_where_a_window_covers_the_capsule_reaches_that_window() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let capsule = capsule_point(&shell);
    let window = opaque_window(
        &mut comp,
        Point::new(capsule.x - 40, capsule.y - 40),
        200,
        200,
    );

    let _ = shell.handle(moved(capsule.x, capsule.y), &mut comp, 0);

    assert_eq!(
        shell.handle(InputEvent::PointerScrolled { dx: 0, dy: 1 }, &mut comp, 0),
        ShellOutcome::WindowManager(InputResponse::AppScroll {
            window,
            local: Point::new(40, 40),
            dx: 0,
            dy: 1,
            modifiers: tairix_wm::Modifiers::default(),
        })
    );
}

/// A primary release the taskbar does not claim still ends the window
/// manager's in-flight move-grab: offering releases to the bar first must
/// not swallow them.
#[test]
fn a_release_off_the_capsule_still_ends_a_window_grab() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = opaque_window(&mut comp, Point::new(200, 200), 300, 300);

    let _ = shell.handle(moved(250, 250), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert!(shell.begin_move(&comp), "the focused window is grabbable");
    let _ = shell.handle(moved(280, 280), &mut comp, 0);

    assert_eq!(
        shell.handle(PRIMARY_RELEASE, &mut comp, 0),
        ShellOutcome::WindowManager(InputResponse::MoveEnded { window })
    );
}

/// A scroll over the capsule cycles the running tasks through the session
/// router (the bar activates the next task); a scroll elsewhere never
/// touches the task list.
#[test]
fn scroll_over_the_capsule_cycles_tasks_through_the_router() {
    let mut shell = shell();
    let mut comp = compositor();
    let first = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    let _second = open_app(&mut shell, &mut comp, Point::new(360, 240), "Files");
    let first_task = shell.tasks().task_for(first).expect("tracked");

    // The second window holds focus; scrolling forward over the capsule
    // wraps to the first task and activates it.
    let capsule = capsule_point(&shell);
    let _ = shell.handle(moved(capsule.x, capsule.y), &mut comp, 0);
    let outcome = shell.handle(InputEvent::PointerScrolled { dx: 0, dy: 1 }, &mut comp, 0);
    assert_eq!(
        outcome,
        ShellOutcome::Taskbar(TaskbarResponse::WindowChosen { id: first_task })
    );
    assert_eq!(
        shell.session().taskbar().tasks().focused(),
        Some(first_task)
    );

    // A scroll away from the capsule leaves the task list alone.
    let _ = shell.handle(moved(600, 300), &mut comp, 0);
    let outcome = shell.handle(InputEvent::PointerScrolled { dx: 0, dy: 1 }, &mut comp, 0);
    assert!(!matches!(outcome, ShellOutcome::Taskbar(_)));
    assert_eq!(
        shell.session().taskbar().tasks().focused(),
        Some(first_task)
    );
}

/// A middle press over the capsule switches to the previous task (the
/// MRU-of-two), and is inert anywhere else.
#[test]
fn middle_press_over_the_capsule_switches_to_the_previous_task() {
    const MIDDLE_PRESS: InputEvent = InputEvent::PointerPressed {
        button: PointerButton::Middle,
    };
    let mut shell = shell();
    let mut comp = compositor();
    let first = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    let second = open_app(&mut shell, &mut comp, Point::new(360, 240), "Files");
    let first_task = shell.tasks().task_for(first).expect("tracked");
    let second_task = shell.tasks().task_for(second).expect("tracked");

    // Opening `second` after `first` made `first` the previous task.
    let capsule = capsule_point(&shell);
    let _ = shell.handle(moved(capsule.x, capsule.y), &mut comp, 0);
    let outcome = shell.handle(MIDDLE_PRESS, &mut comp, 0);
    assert_eq!(
        outcome,
        ShellOutcome::Taskbar(TaskbarResponse::WindowChosen { id: first_task })
    );

    // The handover made the second task the previous one: middle-click
    // toggles back.
    let outcome = shell.handle(MIDDLE_PRESS, &mut comp, 0);
    assert_eq!(
        outcome,
        ShellOutcome::Taskbar(TaskbarResponse::WindowChosen { id: second_task })
    );

    // A middle press on the open desktop is inert.
    let _ = shell.handle(moved(600, 300), &mut comp, 0);
    assert_eq!(
        shell.handle(MIDDLE_PRESS, &mut comp, 0),
        ShellOutcome::Ignored
    );
}

// ---- switchboard command channel --------------------------------------

/// The pid the launch table records the desktop's own monitor instance
/// under, launched from the session's one `SWITCHBOARD_RUN_PATH`.
const MONITOR_PID: u64 = 40;

/// This session's own kernel-attested identity, as the window channel's
/// create reply already carries it.
fn session_proc_id() -> ProcId {
    ProcId::from_raw([7u8; tairix_abi::PROC_ID_LEN])
}

/// The monitor instance's own kernel-attested identity — what every route
/// to a live instance actually addresses.
fn monitor_instance() -> ProcId {
    ProcId::from_raw([40u8; tairix_abi::PROC_ID_LEN])
}

/// A launch table holding a live monitor instance, exactly as bring-up
/// records it.
fn monitor_launched() -> LaunchTable {
    let mut launched = LaunchTable::new();
    launched.record(MONITOR_PID, "Switchboard", SWITCHBOARD_RUN_PATH, 0);
    launched
}

/// A live monitor is attested by *its own* launch record, so an earlier
/// instance still sitting in the table — one that has exited but not yet
/// been reaped — cannot answer for it.
///
/// The reported defect: the gate used to compare the caller against the
/// lowest-numbered entry for the monitor's bundle path, so a leftover
/// entry below the live instance turned every one of its calls into a
/// permission denial. The instance then read the denial as the session
/// disowning it and vanished, intermittently and silently.
#[test]
fn a_live_monitor_is_attested_beneath_an_older_entry_for_the_same_bundle() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = LaunchTable::new();
    launched.record(MONITOR_PID - 1, "Switchboard", SWITCHBOARD_RUN_PATH, 0);
    launched.record(MONITOR_PID, "Switchboard", SWITCHBOARD_RUN_PATH, 0);
    let mut relaunches = Relaunches::default();

    let outcome = serve_as_monitor(
        &mut shell,
        &mut comp,
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut relaunches,
        &SwitchboardRequest::PublishSummary {
            summary: tray_summary(2),
        },
    );

    assert_eq!(
        outcome,
        Ok(SwitchboardOutcome::Published {
            session: session_proc_id(),
            publisher: MONITOR_PID,
        }),
        "the caller's own launch record attests it, whatever else the table holds"
    );
    assert_eq!(
        shell.session().taskbar().tray().signal().state().activity,
        tairix_controls::ActivityState::Working,
        "the published summary drove the capsule"
    );
}

/// An accepted publish names the instance that made it, so the session
/// talks back to the one it just attested rather than to whichever entry
/// the table lists first. Self-healing: publishing is the proof of life.
#[test]
fn an_accepted_publish_names_the_publishing_instance_not_the_lowest_entry() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = LaunchTable::new();
    launched.record(MONITOR_PID - 1, "Switchboard", SWITCHBOARD_RUN_PATH, 0);
    launched.record(MONITOR_PID, "Switchboard", SWITCHBOARD_RUN_PATH, 0);
    let mut relaunches = Relaunches::default();

    let outcome = serve_as_monitor(
        &mut shell,
        &mut comp,
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut relaunches,
        &SwitchboardRequest::PublishSummary {
            summary: tray_summary(2),
        },
    );

    let Ok(SwitchboardOutcome::Published { publisher, .. }) = outcome else {
        panic!("the attested monitor's publish is accepted");
    };
    assert_eq!(publisher, MONITOR_PID);
    assert_ne!(
        Some(publisher),
        launched.running_from(SWITCHBOARD_RUN_PATH),
        "the lowest entry is deliberately not the answer"
    );
}

/// A caller with a launch record for some *other* bundle is refused: a
/// recorded launch is not authority in itself, only a recorded launch of
/// the monitor's own bundle is.
#[test]
fn a_caller_launched_from_another_bundle_is_refused() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    launched.record(41, "Editor", "/System/Applications/Editor.app/Run", 0);
    let mut relaunches = Relaunches::default();
    let mut saver = unwatched;

    let refusal = serve_switchboard_request(
        SwitchboardServe {
            shell: &mut shell,
            compositor: &mut comp,
            launched: &mut launched,
            owner_windows: &FakeOwnerWindows::none(),
            relaunch: &mut |_: &mut LaunchTable, run_path: &str, label: &str| {
                relaunches
                    .launched
                    .push((String::from(run_path), String::from(label)));
            },
            self_proc_id: session_proc_id(),
            machine: &mut saver,
        },
        41,
        &SwitchboardRequest::PublishSummary {
            summary: tray_summary(2),
        }
        .to_le_bytes(),
    );

    assert_eq!(refusal, Err(SwitchboardRefusal::Unattested));
    assert_eq!(
        shell.session().taskbar().tray().signal().state().activity,
        tairix_controls::ActivityState::Idle,
        "a refused call publishes nothing"
    );
}

/// The monitor is deduplicated by the one launch rule every bundle goes
/// through, not by a rule of its own: a recorded instance is found and
/// nothing is started.
#[test]
fn relaunching_the_monitor_reaches_the_recorded_instance() {
    let launched = monitor_launched();
    let mut host = CountingReach::default();
    assert_eq!(
        resolve_launch(
            &mut host,
            launched
                .running_from(SWITCHBOARD_RUN_PATH)
                .map(|_| monitor_instance()),
            true,
            None
        ),
        Launch::Reused {
            app: monitor_instance(),
            by: Handover::Default
        },
        "the recorded instance is the live one"
    );
    assert_eq!(launched.len(), 1);
}

/// With no instance recorded there is nothing to reach, so the launch is a
/// spawn — and no route is even tried.
#[test]
fn relaunching_the_monitor_with_none_live_spawns() {
    let mut launched = LaunchTable::new();
    launched.record(3, "Files", tairix_abi::FILES_RUN_PATH, 0);
    let mut host = CountingReach::default();
    assert_eq!(
        resolve_launch(
            &mut host,
            launched
                .running_from(SWITCHBOARD_RUN_PATH)
                .map(|_| monitor_instance()),
            true,
            None
        ),
        Launch::Spawn
    );
    assert_eq!(host.asked, 0, "there is no instance to ask");
}

/// A desktop offering no shipped wallpapers: this suite exercises the icon
/// bar and the hand-over, and the gallery's own policy is
/// `crate::wallpaper`'s suite.
struct NoGallery;

impl crate::wallpaper::WallpaperService for NoGallery {
    fn catalog(&self) -> &[tairix_window::WallpaperName] {
        &[]
    }

    fn render(
        &mut self,
        _window: u64,
        _region: tairix_window::ClientRegion,
        _request: tairix_window::PreviewSize,
    ) -> Result<(), Errno> {
        Err(Errno::NotSupported)
    }
}

/// A document relay that hands nothing on: the relay of a test that is not
/// about hand-overs.
pub(crate) struct RefusingRelay;

impl DocumentRelay for RefusingRelay {
    fn redeem(&mut self, _: u64, _: ProcId) -> Result<u32, Errno> {
        Err(Errno::NotSupported)
    }

    fn mint(&mut self, _: u32, _: bool, _: ProcId) -> Result<u64, Errno> {
        Err(Errno::NotSupported)
    }

    fn close(&mut self, _: u32) {}

    fn decline(&mut self, _: u64, _: ProcId) {}

    fn locate(&mut self, _: u64, _: ProcId) -> Result<String, Errno> {
        Err(Errno::NotSupported)
    }

    fn path_of(&mut self, _: u32) -> Result<String, Errno> {
        Err(Errno::NotSupported)
    }
}

/// A reach that counts what it was asked and refuses everything: the
/// unreachable instance a launch must fall back to spawning for.
#[derive(Default)]
struct CountingReach {
    asked: usize,
}

impl LaunchHost for CountingReach {
    fn queue_open_target(&mut self, _app: ProcId, _target: LaunchTarget<'_>) -> bool {
        self.asked += 1;
        false
    }

    fn ask_default(&mut self, _app: ProcId) -> bool {
        self.asked += 1;
        true
    }

    fn raise_recent_window(&mut self, _app: ProcId) -> bool {
        self.asked += 1;
        false
    }
}

/// A fixed owner→window map standing in for the session's live window
/// registry: an owner not in it currently owns no window on this seat.
struct FakeOwnerWindows {
    windows: Vec<(u64, WindowId)>,
}

impl FakeOwnerWindows {
    fn none() -> Self {
        Self {
            windows: Vec::new(),
        }
    }

    fn of(owner: u64, window: WindowId) -> Self {
        Self {
            windows: vec![(owner, window)],
        }
    }
}

impl OwnerWindow for FakeOwnerWindows {
    fn window_of(&self, owner: u64) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|(id, _)| *id == owner)
            .map(|(_, window)| *window)
    }
}

/// A recording [`SwitchboardMailbox`] whose every send lands: each command
/// the session sent, in order, addressed to the instance it named. The
/// live seam makes one attempt per event, never a retry loop, so counting
/// sends here is exactly the guarantee under test.
#[derive(Default)]
struct RecordingMailbox {
    sent: Vec<(u64, SwitchboardCommand)>,
}

impl SwitchboardMailbox for RecordingMailbox {
    fn send(&mut self, pid: u64, command: SwitchboardCommand) -> bool {
        self.sent.push((pid, command));
        true
    }
}

/// A relaunch seam recording what it was asked to launch, standing in for
/// the session's one attested spawn-and-record path.
#[derive(Default)]
struct Relaunches {
    launched: Vec<(String, String)>,
}

/// Serve one request as the attested monitor would send it.
fn serve_as_monitor(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    launched: &mut LaunchTable,
    owners: &dyn OwnerWindow,
    relaunches: &mut Relaunches,
    request: &SwitchboardRequest,
) -> Result<SwitchboardOutcome, SwitchboardRefusal> {
    serve_frame_as_monitor(
        (shell, comp),
        launched,
        owners,
        relaunches,
        &mut unwatched,
        &request.to_le_bytes(),
    )
}

/// Serve one frame of `bytes` as the attested monitor would send it, with
/// `machine` handing a machine report to the screensaver.
fn serve_frame_as_monitor(
    (shell, comp): (&mut DesktopShell, &mut Compositor),
    launched: &mut LaunchTable,
    owners: &dyn OwnerWindow,
    relaunches: &mut Relaunches,
    machine: &mut dyn FnMut(MachineReport, &mut Compositor) -> bool,
    bytes: &[u8],
) -> Result<SwitchboardOutcome, SwitchboardRefusal> {
    serve_switchboard_request(
        SwitchboardServe {
            shell,
            compositor: comp,
            launched,
            owner_windows: owners,
            relaunch: &mut |_: &mut LaunchTable, run_path: &str, label: &str| {
                relaunches
                    .launched
                    .push((String::from(run_path), String::from(label)));
            },
            self_proc_id: session_proc_id(),
            machine,
        },
        MONITOR_PID,
        bytes,
    )
}

/// A successful publish answers with this session's own attested identity,
/// which the monitor needs to authenticate the commands the session later
/// sends it; the summary reaches the capsule on the same call.
#[test]
fn a_publish_relays_the_summary_and_answers_with_the_session_identity() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut relaunches = Relaunches::default();

    let outcome = serve_as_monitor(
        &mut shell,
        &mut comp,
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut relaunches,
        &SwitchboardRequest::PublishSummary {
            summary: tray_summary(2),
        },
    );

    assert_eq!(
        outcome,
        Ok(SwitchboardOutcome::Published {
            session: session_proc_id(),
            publisher: MONITOR_PID,
        })
    );
    assert_eq!(
        shell.session().taskbar().tray().signal().state().activity,
        tairix_controls::ActivityState::Working,
        "the published summary drove the capsule"
    );
}

/// Only the monitor this session launched may call: every operation from an
/// unattested caller is refused as a permission denial and leaves the model
/// untouched.
#[test]
fn an_unattested_caller_is_refused_for_every_operation() {
    let window = {
        let mut shell = shell();
        let mut comp = compositor();
        open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor")
    };
    let requests = [
        SwitchboardRequest::PublishSummary {
            summary: tray_summary(2),
        },
        SwitchboardRequest::ActivateOwner { owner: 41 },
        SwitchboardRequest::RestartOwner { owner: 41 },
    ];

    for request in &requests {
        let mut shell = shell();
        let mut comp = compositor();
        let mut launched = monitor_launched();
        launched.record(41, "Editor", "/System/Applications/Editor.app/Run", 0);
        let mut relaunches = Relaunches::default();
        let mut saver = unwatched;

        let refusal = serve_switchboard_request(
            SwitchboardServe {
                shell: &mut shell,
                compositor: &mut comp,
                launched: &mut launched,
                owner_windows: &FakeOwnerWindows::of(41, window),
                relaunch: &mut |_: &mut LaunchTable, run_path: &str, label: &str| {
                    relaunches
                        .launched
                        .push((String::from(run_path), String::from(label)));
                },
                self_proc_id: session_proc_id(),
                machine: &mut saver,
            },
            // No launch record of its own: an orphan, a foreign process,
            // or a copy launched by hand.
            MONITOR_PID + 1,
            &request.to_le_bytes(),
        );

        assert_eq!(refusal, Err(SwitchboardRefusal::Unattested));
        assert_eq!(
            refusal.unwrap_err().errno(),
            Errno::PermissionDenied,
            "an unattested caller is a permission denial"
        );
        assert_eq!(
            shell.session().taskbar().tray().signal().state().activity,
            tairix_controls::ActivityState::Idle,
            "a refused call publishes nothing"
        );
        assert!(
            relaunches.launched.is_empty(),
            "a refused call launches nothing"
        );
    }
}

/// A malformed frame from the attested monitor is refused fail-closed and
/// changes nothing.
#[test]
fn a_malformed_switchboard_frame_is_refused() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut relaunches = Relaunches::default();

    let refusal = serve_frame_as_monitor(
        (&mut shell, &mut comp),
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut relaunches,
        &mut unwatched,
        b"not a switchboard frame",
    )
    .expect_err("a malformed frame is refused");

    assert!(matches!(refusal, SwitchboardRefusal::Malformed(_)));
    assert_eq!(
        shell.session().taskbar().tray().signal().state().activity,
        tairix_controls::ActivityState::Idle
    );
}

/// An `ActivateOwner` naming an owner with no live window on this seat is
/// `NotFound`: the session never guesses which window was meant.
#[test]
fn activate_owner_refuses_an_owner_with_no_live_window() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut relaunches = Relaunches::default();

    let refusal = serve_as_monitor(
        &mut shell,
        &mut comp,
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut relaunches,
        &SwitchboardRequest::ActivateOwner { owner: 41 },
    )
    .expect_err("an unknown owner is refused");

    assert_eq!(refusal, SwitchboardRefusal::UnknownOwner);
    assert_eq!(refusal.errno(), Errno::NotFound);
}

/// An `ActivateOwner` for a live owner raises exactly that owner's window,
/// through the same focus path a taskbar press drives.
#[test]
fn activate_owner_raises_the_named_owners_window() {
    let mut shell = shell();
    let mut comp = compositor();
    let wanted = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    let other = open_app(&mut shell, &mut comp, Point::new(360, 240), "Files");
    let wanted_task = shell.tasks().task_for(wanted).expect("tracked");
    assert_eq!(shell.router().focused(), Some(other), "the later window");
    let mut launched = monitor_launched();
    let mut relaunches = Relaunches::default();

    let outcome = serve_as_monitor(
        &mut shell,
        &mut comp,
        &mut launched,
        &FakeOwnerWindows::of(41, wanted),
        &mut relaunches,
        &SwitchboardRequest::ActivateOwner { owner: 41 },
    );

    assert_eq!(outcome, Ok(SwitchboardOutcome::Plain));
    assert_eq!(shell.router().focused(), Some(wanted));
    assert_eq!(
        shell.session().taskbar().tasks().focused(),
        Some(wanted_task)
    );
}

/// A `RestartOwner` naming an owner the desktop never launched is
/// `NotFound`, and nothing is spawned on a guess.
#[test]
fn restart_owner_refuses_an_owner_with_no_recorded_launch() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut relaunches = Relaunches::default();

    let refusal = serve_as_monitor(
        &mut shell,
        &mut comp,
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut relaunches,
        &SwitchboardRequest::RestartOwner { owner: 41 },
    )
    .expect_err("an unrecorded owner is refused");

    assert_eq!(refusal, SwitchboardRefusal::UnknownOwner);
    assert_eq!(refusal.errno(), Errno::NotFound);
    assert!(relaunches.launched.is_empty());
}

/// A `RestartOwner` re-launches exactly the bundle the launch table
/// recorded that owner from — its attested bundle identity, never a name
/// the caller supplied.
#[test]
fn restart_owner_relaunches_the_recorded_bundle() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    launched.record(41, "Editor", "/System/Applications/Editor.app/Run", 0);
    let mut relaunches = Relaunches::default();

    let outcome = serve_as_monitor(
        &mut shell,
        &mut comp,
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut relaunches,
        &SwitchboardRequest::RestartOwner { owner: 41 },
    );

    assert_eq!(outcome, Ok(SwitchboardOutcome::Plain));
    assert_eq!(
        relaunches.launched,
        vec![(
            String::from("/System/Applications/Editor.app/Run"),
            String::from("Editor")
        )]
    );
}

/// With an instance live, the press sends exactly one `OpenPanel` on the
/// section the bar asked for, and nothing is left pending.
#[test]
fn the_tray_press_sends_one_open_panel_on_the_asked_section() {
    let mut pending = None;
    let mut mailbox = RecordingMailbox::default();
    let mut revived = false;

    let spawned = open_tray(
        &mut pending,
        CommandSection::Recovery,
        Some(MONITOR_PID),
        &mut mailbox,
        || {
            revived = true;
            None
        },
    );

    assert_eq!(spawned, None, "a live instance is not respawned");
    assert!(!revived, "a live instance is not revived");
    assert_eq!(
        mailbox.sent,
        vec![(
            MONITOR_PID,
            SwitchboardCommand::OpenPanel {
                section: CommandSection::Recovery,
            }
        )]
    );
    assert_eq!(pending, None, "a delivered open is not also pending");
}

/// With no instance live the press is the demand for one: the session
/// revives it and holds the section until that instance's first publish
/// proves it is listening. A second press replaces the pending open rather
/// than queueing behind it, and the delivered open is never re-sent.
#[test]
fn a_pending_open_is_delivered_on_the_next_publish_and_not_re_sent() {
    let mut pending = None;
    let mut mailbox = RecordingMailbox::default();

    let spawned = open_tray(
        &mut pending,
        CommandSection::Tasks,
        None,
        &mut mailbox,
        || Some(MONITOR_PID),
    );
    assert_eq!(spawned, Some(MONITOR_PID), "the press revived an instance");
    assert_eq!(pending, Some(CommandSection::Tasks));
    assert!(
        mailbox.sent.is_empty(),
        "nothing is sent to a dead instance"
    );

    // Pressing again before it comes up replaces the pending section.
    let _ = open_tray(
        &mut pending,
        CommandSection::Recovery,
        None,
        &mut mailbox,
        || Some(MONITOR_PID),
    );
    assert_eq!(pending, Some(CommandSection::Recovery));
    assert!(mailbox.sent.is_empty());

    // The instance's first publish delivers it, exactly once.
    deliver_pending_open(&mut pending, MONITOR_PID, &mut mailbox);
    assert_eq!(
        mailbox.sent,
        vec![(
            MONITOR_PID,
            SwitchboardCommand::OpenPanel {
                section: CommandSection::Recovery,
            }
        )]
    );
    assert_eq!(pending, None);

    deliver_pending_open(&mut pending, MONITOR_PID, &mut mailbox);
    assert_eq!(mailbox.sent.len(), 1, "a delivered open is never re-sent");
}

/// The seat report is sent only when the unresponsive set changed and only
/// to a live instance, and it always carries the truthful total even when
/// more owners are hung than one frame can name.
#[test]
fn the_seat_report_is_sent_only_on_change_and_tells_the_whole_truth() {
    let mut mailbox = RecordingMailbox::default();

    maybe_send_seat_report(false, Some(MONITOR_PID), 3, &[11, 12, 13], &mut mailbox);
    assert!(mailbox.sent.is_empty(), "an unchanged set sends nothing");

    maybe_send_seat_report(true, None, 3, &[11, 12, 13], &mut mailbox);
    assert!(mailbox.sent.is_empty(), "nothing is sent with none live");

    // More owners hung than the frame can name: the named few are bounded,
    // the total stays truthful.
    let hung: Vec<u64> = (1..=u64::try_from(SEAT_REPORT_OWNERS_MAX).unwrap() + 4).collect();
    maybe_send_seat_report(true, Some(MONITOR_PID), 12, &hung, &mut mailbox);

    let (pid, command) = mailbox.sent.first().copied().expect("one report");
    assert_eq!(pid, MONITOR_PID);
    let SwitchboardCommand::SeatReport { report } = command else {
        panic!("the change sent a seat report");
    };
    assert_eq!(report.total(), 12, "the total counts every hung owner");
    assert_eq!(report.owners(), &hung[..SEAT_REPORT_OWNERS_MAX]);
    assert_eq!(mailbox.sent.len(), 1);
}

/// A window owner on the strip: the process, and the bundle (if any) the
/// desktop launched it from.
fn group(tag: u8, bundle: Option<&str>) -> AppGroup {
    AppGroup {
        owner: ProcId::from_raw([tag; tairix_abi::PROC_ID_LEN]),
        hosted: None,
        bundle: bundle.map(alloc::string::String::from),
        windows: Vec::new(),
    }
}

/// The `(owner, bundle)` pairs a recording mailbox was told, in order.
fn owner_bundles(mailbox: &RecordingMailbox) -> Vec<(ProcId, alloc::string::String)> {
    mailbox
        .sent
        .iter()
        .filter_map(|(_, command)| match command {
            SwitchboardCommand::OwnerBundle { owner, bundle } => {
                Some((*owner, alloc::string::String::from(bundle.as_str())))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn each_owners_bundle_is_told_once_and_only_while_it_is_on_the_strip() {
    let mut gate = OwnerBundleGate::new();
    let mut mailbox = RecordingMailbox::default();
    let strip = alloc::vec![
        group(1, Some("/System/Applications/terminal.app")),
        group(2, None),
    ];

    // An instance that has not published yet ignores every command, so
    // nothing is told into that gap.
    gate.publish(Some(MONITOR_PID), &strip, &mut mailbox);
    assert!(
        mailbox.sent.is_empty(),
        "a roster sent before the instance attested would be dropped unread"
    );

    gate.attest(MONITOR_PID);
    gate.publish(Some(MONITOR_PID), &strip, &mut mailbox);
    assert_eq!(
        owner_bundles(&mailbox),
        alloc::vec![(
            ProcId::from_raw([1; tairix_abi::PROC_ID_LEN]),
            alloc::string::String::from("/System/Applications/terminal.app")
        )],
        "a process the desktop did not launch attests no bundle, so it is \
         never reported"
    );

    // The strip is re-resolved on every window open and close; a fact that has
    // not changed must not be re-sent.
    mailbox.sent.clear();
    gate.publish(Some(MONITOR_PID), &strip, &mut mailbox);
    assert!(mailbox.sent.is_empty(), "nothing new to tell");
}

#[test]
fn a_fresh_monitor_instance_is_told_the_whole_strip_again() {
    let mut gate = OwnerBundleGate::new();
    let mut mailbox = RecordingMailbox::default();
    let strip = alloc::vec![group(1, Some("/System/Applications/A.app"))];
    gate.attest(MONITOR_PID);
    gate.publish(Some(MONITOR_PID), &strip, &mut mailbox);
    assert_eq!(owner_bundles(&mailbox).len(), 1);

    // A monitor that has just started holds no roster, and nothing else would
    // ever tell it.
    mailbox.sent.clear();
    gate.attest(MONITOR_PID + 1);
    gate.publish(Some(MONITOR_PID + 1), &strip, &mut mailbox);
    assert_eq!(owner_bundles(&mailbox).len(), 1, "told again");

    // With none live there is nobody to tell, and the next instance is told
    // everything once it has published.
    mailbox.sent.clear();
    gate.publish(None, &strip, &mut mailbox);
    assert!(mailbox.sent.is_empty());
    gate.attest(MONITOR_PID + 1);
    gate.publish(Some(MONITOR_PID + 1), &strip, &mut mailbox);
    assert_eq!(owner_bundles(&mailbox).len(), 1);
}

#[test]
fn an_owner_that_leaves_the_strip_is_told_again_when_it_returns() {
    let mut gate = OwnerBundleGate::new();
    let mut mailbox = RecordingMailbox::default();
    let strip = alloc::vec![group(3, Some("/System/Applications/C.app"))];
    gate.attest(MONITOR_PID);
    gate.publish(Some(MONITOR_PID), &strip, &mut mailbox);
    assert_eq!(owner_bundles(&mailbox).len(), 1);

    mailbox.sent.clear();
    gate.publish(Some(MONITOR_PID), &[], &mut mailbox);
    assert!(mailbox.sent.is_empty(), "an empty strip tells nothing");

    gate.publish(Some(MONITOR_PID), &strip, &mut mailbox);
    assert_eq!(owner_bundles(&mailbox).len(), 1, "and is told afresh");
}

#[test]
fn a_path_the_frame_cannot_carry_is_not_sent_at_all() {
    let mut gate = OwnerBundleGate::new();
    let mut mailbox = RecordingMailbox::default();
    let long = "x".repeat(OWNER_BUNDLE_MAX + 1);
    let strip = alloc::vec![group(4, Some(&long))];

    gate.attest(MONITOR_PID);
    gate.publish(Some(MONITOR_PID), &strip, &mut mailbox);
    assert!(
        mailbox.sent.is_empty(),
        "a truncated path would resolve to somebody else's bundle"
    );
}

#[test]
fn a_refused_send_leaves_the_owner_to_be_told_on_the_next_strip_change() {
    /// A mailbox that refuses everything: a spawned instance that has not
    /// bound its command mailbox yet.
    #[derive(Default)]
    struct RefusingMailbox {
        offered: usize,
    }
    impl SwitchboardMailbox for RefusingMailbox {
        fn send(&mut self, _pid: u64, _command: SwitchboardCommand) -> bool {
            self.offered += 1;
            false
        }
    }

    let mut gate = OwnerBundleGate::new();
    let mut refusing = RefusingMailbox::default();
    let strip = alloc::vec![group(5, Some("/System/Applications/E.app"))];
    gate.attest(MONITOR_PID);
    gate.publish(Some(MONITOR_PID), &strip, &mut refusing);
    assert_eq!(refusing.offered, 1);

    // Not marked told, so the next strip change carries it — no retry loop,
    // and no lost fact.
    let mut accepting = RecordingMailbox::default();
    gate.publish(Some(MONITOR_PID), &strip, &mut accepting);
    assert_eq!(owner_bundles(&accepting).len(), 1);
}

/// A machine report nobody draws: no screensaver given the machine feed is
/// up.
fn unwatched(_: MachineReport, _: &mut Compositor) -> bool {
    false
}

/// A machine report a saver given the machine feed draws.
fn watched(_: MachineReport, _: &mut Compositor) -> bool {
    true
}

/// A report that read nothing.
fn unread() -> MachineReport {
    MachineReport::unread(
        tairix_abi::switchboard_ipc::ReportPeriod::from_millis(2_000).expect("a period"),
        tairix_abi::switchboard_ipc::MachineScope::Machine,
    )
}

#[test]
fn a_machine_report_reaches_a_system_monitor_that_is_up() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut saver = watched;

    let outcome = serve_frame_as_monitor(
        (&mut shell, &mut comp),
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut Relaunches::default(),
        &mut saver,
        &unread().to_le_bytes(),
    );

    assert_eq!(outcome, Ok(SwitchboardOutcome::Plain));
}

/// With nothing up to draw it, a report is answered as one nobody reads, so
/// the monitor stops publishing them — and nothing on the desktop changes.
#[test]
fn a_machine_report_nobody_watches_is_answered_as_unread() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut saver = unwatched;

    let outcome = serve_frame_as_monitor(
        (&mut shell, &mut comp),
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut Relaunches::default(),
        &mut saver,
        &unread().to_le_bytes(),
    );

    assert_eq!(outcome, Ok(SwitchboardOutcome::Unwatched));
    let mut reply = [0u8; tairix_abi::switchboard_ipc::SWITCHBOARD_PUBLISH_REPLY_LEN];
    let len =
        crate::encode_switchboard_reply(&outcome.map_err(SwitchboardRefusal::errno), &mut reply);
    assert_eq!(
        tairix_abi::reply::decode_status_reply(&reply[..len]),
        Err(Errno::BrokenPipe)
    );
}

/// The report is drawn over the lock, so who sent it is checked before a byte
/// of it is read.
#[test]
fn a_machine_report_from_anyone_but_the_launched_monitor_is_refused_unread() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut saver = watched;

    let refusal = serve_switchboard_request(
        SwitchboardServe {
            shell: &mut shell,
            compositor: &mut comp,
            launched: &mut launched,
            owner_windows: &FakeOwnerWindows::none(),
            relaunch: &mut |_: &mut LaunchTable, _: &str, _: &str| {},
            self_proc_id: session_proc_id(),
            machine: &mut saver,
        },
        MONITOR_PID + 1,
        b"SWM1 and then nothing a decoder should ever see",
    );

    assert_eq!(refusal, Err(SwitchboardRefusal::Unattested));
}

#[test]
fn a_malformed_machine_report_is_refused() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut saver = watched;
    let mut bytes = unread().to_le_bytes();
    bytes[6] = 0xff;
    bytes[7] = 0xff;

    let refusal = serve_frame_as_monitor(
        (&mut shell, &mut comp),
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut Relaunches::default(),
        &mut saver,
        &bytes,
    );

    assert!(matches!(refusal, Err(SwitchboardRefusal::Malformed(_))));
}

/// One Ethernet interface with a preferred IPv4 address, as the monitor
/// reports it.
pub(crate) fn connected_network() -> tairix_abi::switchboard_ipc::NetworkReport {
    use tairix_abi::net_ipc::{
        NetAddrFamily, NetAddrState, NetIfAddr, NetInterfaceStateRecord, IF_NAME_LEN,
        NET_IF_MAX_ADDRS,
    };
    use tairix_abi::switchboard_ipc::NetworkReport;
    let mut name = [0u8; IF_NAME_LEN];
    name[..4].copy_from_slice(b"eth0");
    let mut addrs = [NetInterfaceStateRecord::EMPTY_ADDR; NET_IF_MAX_ADDRS];
    let mut addr = [0u8; 16];
    addr[..4].copy_from_slice(&[10, 0, 2, 15]);
    addrs[0] = NetIfAddr {
        family: NetAddrFamily::V4,
        prefix: 24,
        state: NetAddrState::Preferred,
        addr,
        temporary: false,
    };
    NetworkReport::measured(&[NetInterfaceStateRecord {
        name,
        kind: tairix_abi::net_ipc::NetIfKind::Ethernet,
        link_up: true,
        addr_count: 1,
        addrs,
        discovery: tairix_abi::net_ipc::DiscoveryPosture::Browse,
    }])
}

fn network_signal(shell: &DesktopShell) -> Option<tairix_taskbar::StatusKind> {
    shell
        .session()
        .taskbar()
        .notifications()
        .signals()
        .iter()
        .find(|signal| signal.id == tairix_taskbar::network::NETWORK_SIGNAL)
        .map(|signal| signal.kind)
}

#[test]
fn a_network_report_from_the_launched_monitor_reaches_the_bar() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let mut launched = monitor_launched();

    let outcome = serve_frame_as_monitor(
        (&mut shell, &mut comp),
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut Relaunches::default(),
        &mut unwatched,
        &connected_network().to_le_bytes(),
    );

    assert_eq!(outcome, Ok(SwitchboardOutcome::Plain));
    assert_eq!(
        network_signal(&shell),
        Some(tairix_taskbar::StatusKind::Network)
    );
    shell.set_network_report(&mut comp, None);
    assert_eq!(
        network_signal(&shell),
        None,
        "a gone monitor states nothing"
    );
}

#[test]
fn a_network_report_from_anyone_but_the_launched_monitor_is_refused_unread() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut saver = unwatched;

    let refusal = serve_switchboard_request(
        SwitchboardServe {
            shell: &mut shell,
            compositor: &mut comp,
            launched: &mut launched,
            owner_windows: &FakeOwnerWindows::none(),
            relaunch: &mut |_: &mut LaunchTable, _: &str, _: &str| {},
            self_proc_id: session_proc_id(),
            machine: &mut saver,
        },
        MONITOR_PID + 1,
        &connected_network().to_le_bytes(),
    );

    assert_eq!(refusal, Err(SwitchboardRefusal::Unattested));
    assert_eq!(network_signal(&shell), None);
}

#[test]
fn a_malformed_network_report_is_refused_and_states_nothing() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut launched = monitor_launched();
    let mut bytes = connected_network().to_le_bytes();
    bytes[6] = 0xff;

    let refusal = serve_frame_as_monitor(
        (&mut shell, &mut comp),
        &mut launched,
        &FakeOwnerWindows::none(),
        &mut Relaunches::default(),
        &mut unwatched,
        &bytes,
    );

    assert!(matches!(refusal, Err(SwitchboardRefusal::Malformed(_))));
    assert_eq!(network_signal(&shell), None);
}

/// The readout is a window of the bar's own, so the pointer travelling onto
/// it is still on the bar's surfaces and keeps it open.
#[test]
fn the_network_readout_is_a_bar_window_that_follows_the_pointer() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    shell.set_network_report(&mut comp, Some(connected_network()));
    let slot = shell.session().taskbar().layout(Scale::ONE).notifications[0];
    let _ = shell.handle(moved(slot.center().x, slot.center().y), &mut comp, 0);
    let readout = shell
        .presenter()
        .network_window()
        .expect("hovering the signal presents its readout");
    assert!(shell.presenter().owns_window(readout));

    let panel = shell
        .session()
        .taskbar()
        .network_readout_layout(Scale::ONE)
        .expect("open")
        .panel;
    assert_eq!(comp.window_at(panel.center()), Some(readout));
    let _ = shell.handle(moved(panel.center().x, panel.center().y), &mut comp, 0);
    assert_eq!(shell.presenter().network_window(), Some(readout));

    let _ = shell.handle(moved(5, 5), &mut comp, 0);
    assert!(shell.presenter().network_window().is_none());
}

#[test]
fn each_outcome_is_answered_with_its_own_frame() {
    use tairix_abi::reply::decode_status_reply;
    use tairix_abi::switchboard_ipc::{decode_publish_reply, SWITCHBOARD_PUBLISH_REPLY_LEN};

    let mut reply = [0u8; SWITCHBOARD_PUBLISH_REPLY_LEN];
    let published = Ok(SwitchboardOutcome::Published {
        session: session_proc_id(),
        publisher: MONITOR_PID,
    });
    let len = crate::encode_switchboard_reply(&published, &mut reply);
    assert_eq!(decode_publish_reply(&reply[..len]), Ok(session_proc_id()));
    let len = crate::encode_switchboard_reply(&Ok(SwitchboardOutcome::Plain), &mut reply);
    assert_eq!(decode_status_reply(&reply[..len]), Ok(()));
    let len = crate::encode_switchboard_reply(&Err(Errno::NotFound), &mut reply);
    assert_eq!(decode_status_reply(&reply[..len]), Err(Errno::NotFound));
}

/// The watch commands the mailbox received, in order.
fn watches(mailbox: &RecordingMailbox) -> Vec<(u64, bool)> {
    mailbox
        .sent
        .iter()
        .filter_map(|(pid, command)| match command {
            SwitchboardCommand::WatchMachine { watch } => Some((*pid, *watch)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_watch_is_told_to_the_attested_monitor_once_and_ended_once() {
    let mut watch = crate::MachineWatch::new();
    let mut mailbox = RecordingMailbox::default();
    assert!(watch.want(true, &mut mailbox), "the watch turned on");
    assert!(
        watches(&mailbox).is_empty(),
        "no instance takes commands yet"
    );

    watch.attest(MONITOR_PID, &mut mailbox);
    watch.attest(MONITOR_PID, &mut mailbox);
    assert!(
        !watch.want(true, &mut mailbox),
        "an unchanged wish is no new demand"
    );
    assert_eq!(watches(&mailbox), [(MONITOR_PID, true)]);

    assert!(!watch.want(false, &mut mailbox));
    assert_eq!(
        watches(&mailbox),
        [(MONITOR_PID, true), (MONITOR_PID, false)]
    );
    watch.attest(MONITOR_PID, &mut mailbox);
    assert_eq!(
        watches(&mailbox).len(),
        2,
        "nothing is told while nothing watches"
    );
}

#[test]
fn a_watch_the_mailbox_refused_is_offered_on_the_next_publish() {
    #[derive(Default)]
    struct RefusingMailbox {
        offered: usize,
    }
    impl SwitchboardMailbox for RefusingMailbox {
        fn send(&mut self, _pid: u64, _command: SwitchboardCommand) -> bool {
            self.offered += 1;
            false
        }
    }

    let mut watch = crate::MachineWatch::new();
    let mut refusing = RefusingMailbox::default();
    watch.attest(MONITOR_PID, &mut refusing);
    let _ = watch.want(true, &mut refusing);
    assert_eq!(refusing.offered, 1);

    let mut accepting = RecordingMailbox::default();
    watch.attest(MONITOR_PID, &mut accepting);
    assert_eq!(watches(&accepting), [(MONITOR_PID, true)]);
}

#[test]
fn a_new_monitor_is_told_of_a_standing_watch_and_a_gone_one_is_forgotten() {
    let mut watch = crate::MachineWatch::new();
    let mut mailbox = RecordingMailbox::default();
    watch.attest(MONITOR_PID, &mut mailbox);
    let _ = watch.want(true, &mut mailbox);
    watch.forget(MONITOR_PID);
    watch.attest(MONITOR_PID + 7, &mut mailbox);
    assert_eq!(
        watches(&mailbox),
        [(MONITOR_PID, true), (MONITOR_PID + 7, true)]
    );
    // A stop goes to the instance that was told, and to no other.
    let _ = watch.want(false, &mut mailbox);
    assert_eq!(watches(&mailbox).last(), Some(&(MONITOR_PID + 7, false)));
}

/// The frame report the mailbox received, or `None` when it received
/// something else.
fn frame_of(command: SwitchboardCommand) -> Option<FrameReport> {
    match command {
        SwitchboardCommand::FrameReport { report } => Some(report),
        _ => None,
    }
}

/// The frame report is sent only to a live instance and only when the
/// counts moved: a desktop redrawing the same rectangles sends nothing.
#[test]
fn the_frame_report_is_sent_only_on_change_and_only_to_a_live_instance() {
    let mut shell = shell();
    let mut comp = compositor();
    let _ = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    comp.composite();
    let mut mailbox = RecordingMailbox::default();
    let mut gate = FrameReportGate::new();

    gate.maybe_send(&comp, None, FrameContent::Foreign, 0, &mut mailbox);
    assert!(
        mailbox.sent.is_empty(),
        "nothing is sent with no instance live"
    );

    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        0,
        &mut mailbox,
    );
    let (pid, command) = mailbox.sent.first().copied().expect("one report");
    assert_eq!(pid, MONITOR_PID);
    let report = frame_of(command).expect("a frame report");
    let mode = comp.mode();
    assert_eq!(
        report.screen_px,
        u64::from(mode.width_px) * u64::from(mode.height_px)
    );
    assert_eq!(report.damaged_px, comp.frame_stats().damaged_px);

    // A desktop drawn smaller than its output is reported on its own pixels,
    // the ones its damage is counted in.
    let mut scaled = compositor();
    assert!(scaled.set_desktop_size(mode.width_px / 2, mode.height_px / 2));
    scaled.composite();
    let mut scaled_box = RecordingMailbox::default();
    FrameReportGate::new().maybe_send(
        &scaled,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        0,
        &mut scaled_box,
    );
    let (_, command) = scaled_box.sent.first().copied().expect("one report");
    let screen = scaled.screen_rect();
    assert_eq!(
        frame_of(command).expect("a frame report").screen_px,
        u64::from(screen.width) * u64::from(screen.height)
    );
    assert!(report.damaged_px > 0, "the composed frame changed pixels");

    // Offered far enough past the first that the rate limit cannot be what
    // silences it, so this tests the change gate alone — and proves the
    // accepted report is what the gate remembers holding.
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        10 * MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );
    assert_eq!(
        mailbox.sent.len(),
        1,
        "the same frame twice over is one report"
    );
}

/// Whatever the compositor really produces, the receiver's own validation
/// accepts it: a rule that refused a legitimate frame would blank the page
/// as surely as a missing check would trust a hostile one.
#[test]
fn every_reported_frame_survives_the_receivers_validation() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    let mut mailbox = RecordingMailbox::default();
    let mut gate = FrameReportGate::new();

    // A busy frame with a window and its furniture, an idle one that
    // recomposed nothing, and one over bare desktop with the window gone —
    // the frame that blends nothing at all.
    // Each offered a full interval after the last, so the rate limit never
    // hides a frame this test is about.
    comp.composite();
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        0,
        &mut mailbox,
    );
    comp.composite();
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::None,
        MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );
    shell.close_window(&mut comp, window);
    comp.composite();
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::None,
        2 * MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );

    assert!(mailbox.sent.len() >= 2, "the frames above differ");
    for (_, command) in &mailbox.sent {
        assert_eq!(
            SwitchboardCommand::from_bytes(&command.to_le_bytes()),
            Ok(*command),
            "the receiver must accept a frame the compositor really composed"
        );
    }
    assert!(
        mailbox
            .sent
            .iter()
            .filter_map(|(_, command)| frame_of(*command))
            .any(|report| report.damaged_px == 0),
        "a desktop that recomposed nothing reports a frame of noughts"
    );
}

/// A mailbox whose every send is refused — the instance is gone, or is
/// still starting and has not bound one — counting the attempts the
/// session made.
#[derive(Default)]
struct RefusingMailbox {
    attempts: usize,
}

impl SwitchboardMailbox for RefusingMailbox {
    fn send(&mut self, _pid: u64, _command: SwitchboardCommand) -> bool {
        self.attempts += 1;
        false
    }
}

/// A refused send is attempted exactly once, never retried in place: the
/// seam is one attempt per event, so a wedged monitor cannot spin the
/// desktop.
#[test]
fn a_refused_mailbox_send_is_attempted_once_rather_than_retried() {
    let mut mailbox = RefusingMailbox::default();
    let mut pending = None;

    let _ = open_tray(
        &mut pending,
        CommandSection::Tasks,
        Some(MONITOR_PID),
        &mut mailbox,
        || None,
    );
    assert_eq!(mailbox.attempts, 1, "one press is one attempt");

    maybe_send_seat_report(true, Some(MONITOR_PID), 1, &[11], &mut mailbox);
    assert_eq!(mailbox.attempts, 2, "one change is one attempt");

    // A refused frame report is dropped, and not remembered as sent: the
    // panel never saw it, so the next frame must offer it again.
    let mut shell = shell();
    let mut comp = compositor();
    let _ = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    comp.composite();
    let mut gate = FrameReportGate::new();
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        0,
        &mut mailbox,
    );
    assert_eq!(mailbox.attempts, 3, "one frame is one attempt");

    // A refused report is not what the panel holds: the very same frame,
    // offered again once the limit allows, is offered again rather than
    // silenced as something the monitor already has.
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );
    assert_eq!(
        mailbox.attempts, 4,
        "a refused report is offered again, never recorded as sent"
    );
}

/// A frame whose only served content is the Switchboard's own paint must
/// not be reported: that is the monitor measuring itself, and reporting it
/// re-excites another paint forever.
#[test]
fn a_switchboard_only_frame_is_not_reported() {
    let mut shell = shell();
    let mut comp = compositor();
    let _ = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    comp.composite();
    let mut mailbox = RecordingMailbox::default();
    let mut gate = FrameReportGate::new();

    // A real desktop frame still reports.
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        0,
        &mut mailbox,
    );
    assert_eq!(mailbox.sent.len(), 1, "real work is reported");

    // The Switchboard rebuilds from that report and presents only itself.
    // Counters differ (its paint is real work for the compositor) but the
    // content gate must drop the report so the loop cannot restart. Offered
    // past the interval, so the content gate is what has to stop it.
    let _ = open_app(&mut shell, &mut comp, Point::new(100, 100), "Switchboard");
    comp.composite();
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::SwitchboardOnly,
        MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );
    assert_eq!(
        mailbox.sent.len(),
        1,
        "the monitor's own paint must not re-excite a report"
    );

    // A suppressed report is not remembered either: that very frame, once
    // some other window's content lands in it, is still news to the monitor.
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        2 * MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );
    assert_eq!(
        mailbox.sent.len(),
        2,
        "a report the content gate dropped was never recorded as sent"
    );

    // Chrome-only or idle work with no served present still reports when
    // the counters move — the gate is content, not a blanket silence.
    shell.close_window(&mut comp, shell.router().focused().expect("live"));
    // Close the editor too so the settle is not another app present.
    if let Some(other) = shell.router().focused() {
        shell.close_window(&mut comp, other);
    }
    comp.composite();
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::None,
        3 * MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );
    assert!(
        mailbox.sent.len() >= 3,
        "a non-Switchboard frame whose counts moved still reports"
    );
}

/// A desktop whose frame counts move on *every* frame still reports at the
/// limited rate, not at frame rate.
///
/// This is the regression for the pointer-over-wallpaper storm: a pointer
/// crossing bare desktop redamages the rectangle the cursor leaves and the
/// one it arrives in, and those two overlap by a different amount each
/// frame, so `damaged_px` and `dirty_rects` differ from the previous frame
/// even though the desktop did nothing new. Change detection alone cannot
/// see that, so without the rate limit every frame became one command — and
/// the monitor rebuilt its whole overview model for each one, burning half a
/// core with its window closed.
#[test]
fn a_frame_report_storm_is_capped_at_one_report_per_interval() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    let mut mailbox = RecordingMailbox::default();
    let mut gate = FrameReportGate::new();

    // Twenty frames inside a single interval, each damaging a different pair
    // of rectangles — the counters moving every frame, as motion moves them.
    let mut counts = Vec::new();
    for step in 0..20i32 {
        assert!(
            comp.move_window(window, Point::new(300 + step * step, 200 + step)),
            "the window this test moves must exist"
        );
        comp.composite();
        counts.push(comp.frame_stats().damaged_px);
        gate.maybe_send(
            &comp,
            Some(MONITOR_PID),
            FrameContent::Foreign,
            u64::try_from(step).expect("a small step") * (MIN_FRAME_REPORT_INTERVAL_NS / 100),
            &mut mailbox,
        );
    }

    // The premise: these really are frames the change gate would have let
    // through, so the limit is what this test measures.
    assert!(
        counts.windows(2).any(|pair| pair[0] != pair[1]),
        "the frames this test composes must differ from one another"
    );
    assert_eq!(
        mailbox.sent.len(),
        1,
        "counts that move every frame are still one report per interval"
    );
}

/// A change the limit held back goes out once the interval has elapsed, and
/// it carries the counts of the frame on screen *then* — not the stale ones
/// it was holding.
#[test]
fn a_held_back_frame_report_goes_out_with_the_counts_it_has_when_it_can() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    let mut mailbox = RecordingMailbox::default();
    let mut gate = FrameReportGate::new();

    comp.composite();
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        0,
        &mut mailbox,
    );
    assert_eq!(mailbox.sent.len(), 1, "the first frame reports at once");

    // A different frame inside the interval is held back.
    assert!(comp.move_window(window, Point::new(320, 220)));
    comp.composite();
    let held = comp.frame_stats().damaged_px;
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        MIN_FRAME_REPORT_INTERVAL_NS / 2,
        &mut mailbox,
    );
    assert_eq!(mailbox.sent.len(), 1, "a change inside the interval waits");

    // A different frame again, now that the interval has elapsed.
    assert!(comp.move_window(window, Point::new(500, 400)));
    comp.composite();
    let fresh = comp.frame_stats().damaged_px;
    assert_ne!(held, fresh, "the two frames this test compares must differ");
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );

    let (_, command) = mailbox.sent.get(1).copied().expect("the held-back report");
    let report = frame_of(command).expect("a frame report");
    assert_eq!(
        report.damaged_px, fresh,
        "a held-back report is re-read, never replayed: the page must show the frame on screen"
    );
}

/// The rate limit costs the desktop no report and no poll: a held-back
/// change tightens the session's park to the moment it may go out, and
/// nothing else ever arms a timer.
#[test]
fn the_frame_report_park_deadline_arms_only_while_a_change_is_held_back() {
    let mut shell = shell();
    let mut comp = compositor();
    let window = open_app(&mut shell, &mut comp, Point::new(300, 200), "Editor");
    let mut mailbox = RecordingMailbox::default();
    let mut gate = FrameReportGate::new();

    assert_eq!(
        gate.park_deadline_ns(0, NO_TIMEOUT_NS),
        NO_TIMEOUT_NS,
        "a session that has reported nothing arms no timer"
    );

    comp.composite();
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        0,
        &mut mailbox,
    );
    assert_eq!(mailbox.sent.len(), 1);
    assert_eq!(
        gate.park_deadline_ns(0, NO_TIMEOUT_NS),
        NO_TIMEOUT_NS,
        "a report that went out holds nothing back"
    );

    assert!(comp.move_window(window, Point::new(340, 240)));
    comp.composite();
    let held_at = MIN_FRAME_REPORT_INTERVAL_NS / 4;
    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        held_at,
        &mut mailbox,
    );
    assert_eq!(mailbox.sent.len(), 1, "held back inside the interval");
    assert_eq!(
        gate.park_deadline_ns(held_at, NO_TIMEOUT_NS),
        MIN_FRAME_REPORT_INTERVAL_NS - held_at,
        "the park tightens to exactly when the held-back report may go"
    );
    assert_eq!(
        gate.park_deadline_ns(held_at, 5),
        5,
        "folding in only ever shortens a caller's own deadline"
    );

    gate.maybe_send(
        &comp,
        Some(MONITOR_PID),
        FrameContent::Foreign,
        MIN_FRAME_REPORT_INTERVAL_NS,
        &mut mailbox,
    );
    assert_eq!(mailbox.sent.len(), 2, "the held-back change goes out");
    assert_eq!(
        gate.park_deadline_ns(MIN_FRAME_REPORT_INTERVAL_NS, NO_TIMEOUT_NS),
        NO_TIMEOUT_NS,
        "the flush must not re-arm: a desktop gone quiet stays quiet"
    );
}

/// A dropped frame reading says nothing on the console; every command with
/// a consequence a user can see still does.
///
/// The readings are offered again on the very next frame that differs, so
/// a full mailbox produces one refusal per frame — and it fills precisely
/// when the desktop is busy, which is the load the reading describes.
/// Narrating each would put a synchronous console write on every frame of
/// exactly that load.
#[test]
fn a_dropped_frame_reading_is_not_worth_stating() {
    let report = FrameReport {
        screen_px: 1,
        damaged_px: 1,
        blended_px: 0,
        opaque_px: 1,
        dirty_rects: 1,
        present_calls: 1,
        chrome_hits: 0,
        chrome_misses: 0,
        layers: 0,
    };
    assert!(
        !drop_is_noteworthy(SwitchboardCommand::FrameReport { report }),
        "a reading the monitor may ignore is not news"
    );

    for command in [
        SwitchboardCommand::OpenPanel {
            section: CommandSection::Tasks,
        },
        SwitchboardCommand::Power {
            action: PowerAction::PowerOff,
        },
        SwitchboardCommand::SeatReport {
            report: SeatReport::HEALTHY,
        },
    ] {
        assert!(
            drop_is_noteworthy(command),
            "a command with a visible consequence is stated when it is dropped: {command:?}"
        );
    }
}

/// Owner classification: only a present whose owner is exactly the live
/// Switchboard is Switchboard-only; anything else is foreign work.
#[test]
fn presented_owners_classify_switchboard_only_versus_foreign() {
    let mut owners = PresentedOwners::default();
    assert_eq!(owners.content(), FrameContent::None);

    owners.note(Some(MONITOR_PID), Some(MONITOR_PID));
    assert_eq!(owners.content(), FrameContent::SwitchboardOnly);

    owners.note(Some(MONITOR_PID + 1), Some(MONITOR_PID));
    assert_eq!(owners.content(), FrameContent::Foreign);

    let mut only_unknown = PresentedOwners::default();
    only_unknown.note(None, Some(MONITOR_PID));
    assert_eq!(
        only_unknown.content(),
        FrameContent::Foreign,
        "an unresolved owner is not assumed to be the Switchboard"
    );

    let mut no_live = PresentedOwners::default();
    no_live.note(Some(MONITOR_PID), None);
    assert_eq!(
        no_live.content(),
        FrameContent::Foreign,
        "without a live Switchboard every present is foreign work"
    );
}

/// A press that lands while the monitor is still starting is held, not
/// lost, and the instance's own first publish carries it through.
///
/// The gap is real and wide: the launch table names the instance from the
/// moment it is spawned, but the process binds its command mailbox only
/// once its bundle has loaded and its program runs — whole seconds on a
/// cold boot. A press in that gap used to be sent to a mailbox that did
/// not exist yet and silently vanish, so the capsule did nothing.
#[test]
fn a_press_while_the_monitor_is_still_starting_opens_on_its_first_publish() {
    let mut starting = RefusingMailbox::default();
    let mut pending = None;

    let revived = open_tray(
        &mut pending,
        CommandSection::Recovery,
        Some(MONITOR_PID),
        &mut starting,
        || panic!("a live instance is never revived; it is about to publish"),
    );
    assert_eq!(revived, None);
    assert_eq!(starting.attempts, 1, "the press is attempted once");
    assert_eq!(
        pending,
        Some(CommandSection::Recovery),
        "the refused gesture is held, section and all"
    );

    // The instance finishes starting and publishes its first summary.
    let mut ready = RecordingMailbox::default();
    deliver_pending_open(&mut pending, MONITOR_PID, &mut ready);
    assert_eq!(
        ready.sent,
        vec![(
            MONITOR_PID,
            SwitchboardCommand::OpenPanel {
                section: CommandSection::Recovery
            }
        )],
        "the held press opens the section the user asked for"
    );
    assert_eq!(pending, None, "delivered once, never re-sent");
}

/// A pending open the monitor's mailbox refuses is put back rather than
/// dropped, so back-pressure delays the panel by one publish instead of
/// losing the press.
#[test]
fn a_pending_open_refused_by_a_full_mailbox_survives_to_the_next_publish() {
    let mut full = RefusingMailbox::default();
    let mut pending = Some(CommandSection::Resources);

    deliver_pending_open(&mut pending, MONITOR_PID, &mut full);
    assert_eq!(full.attempts, 1, "one publish is one attempt");
    assert_eq!(
        pending,
        Some(CommandSection::Resources),
        "a refused delivery keeps the press pending"
    );

    let mut drained = RecordingMailbox::default();
    deliver_pending_open(&mut pending, MONITOR_PID, &mut drained);
    assert_eq!(drained.sent.len(), 1, "the next publish delivers it");
    assert_eq!(pending, None);
}

// --- The system quick-actions menu's session half (T13) -----------------

use crate::alert::ALERT_ARM_NS;
use crate::confirm::{Answer, ConfirmPrompt};
use crate::relay_power;
use tairix_abi::PowerAction;

/// The prompt-local centre of the showing prompt's button at `index`,
/// resolved through the very alert the prompt draws, so a test presses the
/// button rather than a re-derived guess at where it sits.
fn prompt_action_centre(
    confirm: &ConfirmPrompt,
    index: usize,
    shell: &DesktopShell,
    comp: &Compositor,
) -> Point {
    confirm
        .button_centre(index, shell, comp)
        .expect("a prompt is showing")
}

/// A prompt cannot be moved, so wherever the screen is smaller or denser than
/// the prompt was drawn for, it is moved wholly onto it rather than opened
/// with its buttons out of reach.
#[test]
fn a_session_prompt_opens_wholly_on_any_screen_it_fits() {
    for (screen, size) in [
        (Rect::new(0, 0, 640, 360), (460, 170)),
        (Rect::new(0, 0, 1024, 768), (920, 340)),
        (Rect::new(0, 0, 400, 300), (460, 170)),
    ] {
        let at = crate::shell::prompt_origin(screen, size);
        let placed = Rect::new(at.x, at.y, size.0, size.1);
        assert!(
            placed.left() >= 0 && placed.top() >= 0,
            "{placed:?} on {screen:?}"
        );
        if size.0 <= screen.width && size.1 <= screen.height {
            assert!(placed.right() <= screen.right() && placed.bottom() <= screen.bottom());
            assert_eq!(
                placed.left() - screen.left(),
                screen.right() - placed.right(),
                "centred across {screen:?}"
            );
        }
    }
}

/// `ask` opens exactly one prompt, where every session prompt opens; a second
/// request while one is showing is refused rather than stacking a prompt
/// over the question already asked.
#[test]
fn the_confirmation_prompt_opens_once_and_refuses_a_second() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();

    assert!(confirm.ask(PowerAction::PowerOff, &mut shell, &mut comp));
    let wm = confirm.wm_id().expect("a prompt window is showing");
    let bounds = comp.window(wm).expect("live").bounds();
    assert_eq!(
        bounds.origin,
        crate::shell::prompt_origin(comp.screen_rect(), (bounds.width, bounds.height))
    );
    assert_eq!(confirm.pending(), Some(PowerAction::PowerOff));

    assert!(
        !confirm.ask(PowerAction::Restart, &mut shell, &mut comp),
        "one prompt at a time"
    );
    assert_eq!(
        confirm.pending(),
        Some(PowerAction::PowerOff),
        "the question already asked stands"
    );
}

/// `Escape` declines: the prompt closes, the answer is a decline, and a
/// decline relays nothing to the holder of the authority.
#[test]
fn escape_declines_the_prompt_and_relays_nothing() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();
    assert!(confirm.ask(PowerAction::Restart, &mut shell, &mut comp));
    confirm.stamp(0);
    let wm = confirm.wm_id().expect("showing");

    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert_eq!(
        confirm.handle_key(&escape, ALERT_ARM_NS, &mut shell, &mut comp),
        Some(Answer::Declined)
    );
    assert_eq!(confirm.wm_id(), None, "the prompt window is closed");
    assert!(comp.window(wm).is_none(), "and gone from the compositor");

    let mut mailbox = RecordingMailbox::default();
    assert_eq!(
        relay_power(Answer::Declined, Some(MONITOR_PID), &mut mailbox),
        None
    );
    assert!(mailbox.sent.is_empty(), "a decline sends nothing");
}

/// A prompt's arm runs from the moment it is first on screen, so an answer
/// before it is stamped there, or before the arm delay since, is no answer.
#[test]
fn a_prompt_answers_nothing_until_it_has_been_on_screen_for_the_arm_delay() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();
    assert!(confirm.ask(PowerAction::PowerOff, &mut shell, &mut comp));
    let escape = pressed(KeyValue::Named(NamedKeyCode::Escape));
    assert_eq!(
        confirm.handle_key(&escape, ALERT_ARM_NS * 4, &mut shell, &mut comp),
        None,
        "not yet on screen"
    );
    let shown = ALERT_ARM_NS * 2;
    confirm.stamp(shown);
    assert_eq!(
        confirm.handle_key(&escape, shown + ALERT_ARM_NS - 1, &mut shell, &mut comp),
        None
    );
    assert_eq!(
        confirm.handle_key(&escape, shown + ALERT_ARM_NS, &mut shell, &mut comp),
        Some(Answer::Declined)
    );
}

/// The safe button holds keyboard focus when the prompt opens, so `Enter`
/// without a deliberate move to the other button answers "no".
#[test]
fn enter_on_an_untouched_prompt_declines() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();
    assert!(confirm.ask(PowerAction::PowerOff, &mut shell, &mut comp));
    confirm.stamp(0);

    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    assert_eq!(
        confirm.handle_key(&enter, ALERT_ARM_NS, &mut shell, &mut comp),
        Some(Answer::Declined),
        "the answer a stray Enter gives is the safe one"
    );
}

/// Moving focus to the destructive button and pressing `Enter` confirms the
/// transition that was asked about, and confirming relays exactly one
/// command to the holder.
#[test]
fn moving_focus_then_enter_confirms_and_relays_exactly_once() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();
    assert!(confirm.ask(PowerAction::Restart, &mut shell, &mut comp));
    confirm.stamp(0);

    let tab = pressed(KeyValue::Named(NamedKeyCode::Tab));
    assert_eq!(
        confirm.handle_key(&tab, ALERT_ARM_NS, &mut shell, &mut comp),
        None,
        "moving focus is not an answer"
    );
    let enter = pressed(KeyValue::Named(NamedKeyCode::Enter));
    let answer = confirm
        .handle_key(&enter, ALERT_ARM_NS, &mut shell, &mut comp)
        .expect("the focused button answers");
    assert_eq!(answer, Answer::Confirmed(PowerAction::Restart));
    assert_eq!(confirm.wm_id(), None, "the prompt is already down");

    let mut mailbox = RecordingMailbox::default();
    assert_eq!(relay_power(answer, Some(MONITOR_PID), &mut mailbox), None);
    assert_eq!(
        mailbox.sent,
        vec![(
            MONITOR_PID,
            SwitchboardCommand::Power {
                action: PowerAction::Restart
            }
        )],
        "one confirmation is one command"
    );
}

/// A press on the safe button declines; a press on the destructive one
/// confirms. Both resolve through the shared dialog's own button geometry.
#[test]
fn prompt_clicks_answer_through_the_shared_button_geometry() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();

    assert!(confirm.ask(PowerAction::PowerOff, &mut shell, &mut comp));
    confirm.stamp(0);
    let cancel = prompt_action_centre(&confirm, 0, &shell, &comp);
    assert_eq!(
        confirm.handle_click(cancel, ALERT_ARM_NS, &mut shell, &mut comp),
        Some(Answer::Declined)
    );

    assert!(confirm.ask(PowerAction::PowerOff, &mut shell, &mut comp));
    confirm.stamp(0);
    let accept = prompt_action_centre(&confirm, 1, &shell, &comp);
    assert_eq!(
        confirm.handle_click(accept, ALERT_ARM_NS - 1, &mut shell, &mut comp),
        None,
        "a press the moment it appeared was meant for what was there"
    );
    assert_eq!(
        confirm.handle_click(accept, ALERT_ARM_NS, &mut shell, &mut comp),
        Some(Answer::Confirmed(PowerAction::PowerOff))
    );
}

/// A press inside the prompt but on neither button changes nothing and
/// leaves the question up, so no transition follows an idle click.
#[test]
fn a_press_off_the_prompt_buttons_answers_nothing() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();
    assert!(confirm.ask(PowerAction::Restart, &mut shell, &mut comp));

    assert_eq!(
        confirm.handle_click(Point::new(4, 4), ALERT_ARM_NS, &mut shell, &mut comp),
        None
    );
    assert_eq!(
        confirm.pending(),
        Some(PowerAction::Restart),
        "the question is still being asked"
    );
}

/// An abandoned prompt (the session tearing down, a log-out) is never a
/// confirmation: the window closes and nothing is left pending.
#[test]
fn an_abandoned_prompt_is_not_a_confirmation() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();
    assert!(confirm.ask(PowerAction::PowerOff, &mut shell, &mut comp));
    let wm = confirm.wm_id().expect("showing");

    confirm.abandon(&mut shell, &mut comp);

    assert_eq!(confirm.pending(), None);
    assert_eq!(confirm.wm_id(), None);
    assert!(comp.window(wm).is_none());
}

/// A confirmed transition with no live holder is not attempted here: the
/// desktop holds no power capability, so nothing is sent and the caller is
/// handed the reason to state.
#[test]
fn a_confirmation_with_no_live_holder_sends_nothing_and_says_why() {
    let mut mailbox = RecordingMailbox::default();

    let reason = relay_power(Answer::Confirmed(PowerAction::PowerOff), None, &mut mailbox)
        .expect("a reason to state");

    assert!(
        reason.contains("nothing was done"),
        "the diagnosis says the machine is untouched: {reason}"
    );
    assert!(mailbox.sent.is_empty(), "and nothing was relayed");
}

/// A confirmed transition the holder's mailbox refuses says so, rather
/// than passing for success. A shutdown the user confirmed and the machine
/// then ignored in silence is the worst outcome this prompt has.
#[test]
fn a_confirmation_the_holder_refuses_says_why_rather_than_passing_silently() {
    let mut mailbox = RefusingMailbox::default();

    let reason = relay_power(
        Answer::Confirmed(PowerAction::Restart),
        Some(MONITOR_PID),
        &mut mailbox,
    )
    .expect("a reason to state");

    assert!(
        reason.contains("nothing was done"),
        "the diagnosis says the machine is untouched: {reason}"
    );
    assert_eq!(mailbox.attempts, 1, "attempted once, not retried");
}

/// A theme switch behind a showing prompt redraws it, so nothing on screen
/// is left in the appearance just left behind.
#[test]
fn the_prompt_repaints_on_a_theme_switch() {
    let (mut shell, mut comp) = headless_desktop();
    let mut confirm = ConfirmPrompt::new();
    assert!(confirm.ask(PowerAction::PowerOff, &mut shell, &mut comp));
    let wm = confirm.wm_id().expect("showing");
    let before: Vec<_> = comp
        .window(wm)
        .expect("live")
        .content()
        .expect("content is retained")
        .pixels()
        .to_vec();

    shell.session_mut().set_appearance(Appearance::Dark);
    confirm.repaint(&mut shell, &mut comp);

    let after = comp
        .window(wm)
        .expect("still live")
        .content()
        .expect("content is retained")
        .pixels();
    assert_ne!(
        before.as_slice(),
        after,
        "the prompt is drawn in the appearance now in use"
    );
}

/// Adopting another appearance switches the desktop's theme in place: the
/// registry's active theme changes and the taskbar is re-themed with it, so
/// the bar and the desktop never disagree about which appearance is in use.
#[test]
fn setting_an_appearance_switches_the_theme_and_re_themes_the_bar() {
    let mut session = DesktopSession::new(TaskbarConfig::bottom_bar(640, 480));
    assert_eq!(
        session.active_theme().appearance(),
        Appearance::Light,
        "light is the default"
    );

    assert_eq!(session.set_appearance(Appearance::Dark), ThemeId::DARK);
    assert_eq!(session.active_theme().appearance(), Appearance::Dark);
    assert_eq!(
        session.taskbar().theme().id(),
        ThemeId::DARK,
        "the bar re-themed with the desktop"
    );

    assert_eq!(session.set_appearance(Appearance::Light), ThemeId::LIGHT);
    assert_eq!(session.active_theme().appearance(), Appearance::Light);
    assert_eq!(session.taskbar().theme().id(), ThemeId::LIGHT);
}

// ---- screen lock ----

/// A fake [`Verifier`] that answers from a scripted list of verdicts, oldest
/// first, and records every password it was ever offered — so a test can
/// assert both what was typed and what came back for it. Asking only records
/// the question, as the broker's worker would; [`Self::answer`] brings the
/// next verdict back.
#[derive(Default)]
pub(crate) struct ScriptedUnlocker {
    answers: Vec<Verdict>,
    offered: Vec<String>,
    tickets: Tickets,
    waiting: Vec<Ticket>,
}

impl ScriptedUnlocker {
    /// Answers `answers` in order as it is offered passwords, one verdict
    /// per offer. Offered past the end of the script, it refuses.
    fn scripted(mut answers: Vec<Verdict>) -> Self {
        answers.reverse();
        Self {
            answers,
            ..Self::default()
        }
    }

    /// Refuses every password it is ever offered.
    pub(crate) fn refusing() -> Self {
        Self::scripted(Vec::new())
    }

    /// Answer the oldest question still waiting at `lock` with the next
    /// scripted verdict, or `None` when none is waiting.
    fn answer(
        &mut self,
        lock: &mut ScreenLock,
        now_ns: u64,
        shell: &DesktopShell,
        comp: &mut Compositor,
    ) -> Option<LockOutcome> {
        if self.waiting.is_empty() {
            return None;
        }
        let ticket = self.waiting.remove(0);
        let verdict = self.answers.pop().unwrap_or(Verdict::Refused);
        Some(lock.answer(UnlockAnswer::of(ticket, verdict), now_ns, shell, comp))
    }
}

impl Verifier for ScriptedUnlocker {
    /// The account name is ignored here as it is in the running desktop: the
    /// lock re-authenticates the caller the kernel attests to.
    fn ask(&mut self, _account: &str, password: &str) -> Ticket {
        self.offered.push(String::from(password));
        let ticket = self.tickets.issue();
        self.waiting.push(ticket);
        ticket
    }
}

/// A key press with no modifiers held.
fn key_press(key: Key) -> InputEvent {
    InputEvent::KeyPressed {
        key,
        modifiers: tairix_wm::Modifiers::default(),
    }
}

/// The instant the lock tests that exercise event handling hand the lock.
///
/// They assert what a key or a click *does*, never how anything moves, so
/// one named instant serves all of them; the motion tests below name their
/// own so the arithmetic reads.
const LOCK_EVENT_NS: u64 = 3_000_000_000;

/// Type `password`'s characters into the lock one key at a time, press
/// Enter, and bring the broker's answer back, returning what that answer did.
/// Every key lands at `now_ns`, as one burst of typing does.
fn submit(
    lock: &mut ScreenLock,
    password: &str,
    now_ns: u64,
    unlocker: &mut ScriptedUnlocker,
    shell: &DesktopShell,
    comp: &mut Compositor,
) -> LockOutcome {
    for ch in password.chars() {
        lock.handle(&key_press(Key::Char(ch)), now_ns, unlocker, shell, comp);
    }
    lock.handle(
        &key_press(Key::Named(NamedKey::Enter)),
        now_ns,
        unlocker,
        shell,
        comp,
    );
    unlocker
        .answer(lock, now_ns, shell, comp)
        .unwrap_or(LockOutcome::Pending)
}

/// The lock's own window, found the same way the rest of this suite finds a
/// window it has no id for: by asking the compositor what is showing there.
/// A `ScreenLock` exposes no window-id accessor of its own, and the lock
/// covers its own origin for as long as it is engaged.
fn locked_window(comp: &Compositor) -> WindowId {
    comp.window_at(Point::new(0, 0))
        .expect("the lock covers its own origin while engaged")
}

#[test]
fn engaging_locks_the_screen_and_covers_the_whole_screen_rectangle() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();

    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));

    assert!(lock.is_locked());
    assert_eq!(comp.window_count(), 1, "exactly one lock window");
    let id = locked_window(&comp);
    assert_eq!(window_rect(&comp, id), comp.screen_rect());
}

#[test]
fn engaging_an_already_locked_screen_is_idempotent() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));

    assert!(
        lock.engage(("someone else", "someone else"), &shell, &mut comp),
        "a lock already up answers true and changes nothing"
    );

    assert!(lock.is_locked());
    assert_eq!(comp.window_count(), 1, "still exactly one lock window");
}

/// An empty account name heads the prompt with exactly [`UNNAMED_ACCOUNT`] —
/// not merely with some other, unspecified stand-in text — and a non-empty
/// name is used instead. Neither string is observable through a public
/// accessor, so this probes the one thing that is: what the lock draws.
/// The lock is headed and marked by the name the account is *shown* under, not
/// the login name a broker is offered: it is the login screen's own surface
/// asking the same person, so it must read the same. The two travel separately
/// so naming the prompt cannot change what is offered.
#[test]
fn the_lock_prompt_is_headed_by_the_shown_name_not_the_login_name() {
    let shell = shell();
    let mut by_login = compositor();
    let mut by_shown = compositor();
    let mut shown_alone = compositor();
    let mut a = ScreenLock::new();
    let mut b = ScreenLock::new();
    let mut c = ScreenLock::new();

    assert!(a.engage(("root", "root"), &shell, &mut by_login));
    assert!(b.engage(("root", "System Administrator"), &shell, &mut by_shown));
    // The same shown name under a different login: what is drawn follows the
    // shown name alone.
    assert!(c.engage(("other", "System Administrator"), &shell, &mut shown_alone));

    let content = |comp: &Compositor| {
        comp.window(locked_window(comp))
            .expect("live")
            .content()
            .expect("content is retained")
            .clone()
    };
    assert_ne!(
        content(&by_login),
        content(&by_shown),
        "the prompt reads the shown name, so a different one draws differently"
    );
    assert_eq!(
        content(&by_shown),
        content(&shown_alone),
        "and the login name offered to the broker never reaches the pixels"
    );
}

#[test]
fn an_empty_account_name_heads_the_prompt_with_the_unnamed_placeholder() {
    let shell = shell();
    let mut comp_empty = compositor();
    let mut comp_placeholder = compositor();
    let mut comp_named = compositor();
    let mut empty = ScreenLock::new();
    let mut placeholder = ScreenLock::new();
    let mut named = ScreenLock::new();

    assert!(empty.engage(("", ""), &shell, &mut comp_empty));
    assert!(placeholder.engage(
        (UNNAMED_ACCOUNT, UNNAMED_ACCOUNT),
        &shell,
        &mut comp_placeholder
    ));
    assert!(named.engage(("ann", "ann"), &shell, &mut comp_named));

    let empty_id = locked_window(&comp_empty);
    let placeholder_id = locked_window(&comp_placeholder);
    let named_id = locked_window(&comp_named);
    let content = |comp: &Compositor, id: WindowId| {
        comp.window(id)
            .expect("live")
            .content()
            .expect("content is retained")
            .clone()
    };
    let empty_surface = content(&comp_empty, empty_id);
    let placeholder_surface = content(&comp_placeholder, placeholder_id);
    let named_surface = content(&comp_named, named_id);

    assert_eq!(
        empty_surface, placeholder_surface,
        "an empty account name renders exactly like the UNNAMED_ACCOUNT placeholder"
    );
    assert_ne!(
        empty_surface, named_surface,
        "a non-empty account name is used instead of the placeholder"
    );
}

#[test]
fn a_wrong_password_leaves_the_screen_locked() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::scripted(vec![Verdict::Refused]);

    let outcome = submit(
        &mut lock,
        "wrong",
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );

    assert_eq!(outcome, LockOutcome::Pending);
    assert!(
        lock.is_locked(),
        "a refused password leaves the screen locked"
    );
}

#[test]
fn a_lockout_the_broker_reports_counts_down_and_holds_every_password_back() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::scripted(Vec::new());
    for ch in "wrong".chars() {
        lock.handle(
            &key_press(Key::Char(ch)),
            LOCK_EVENT_NS,
            &mut unlocker,
            &shell,
            &mut comp,
        );
    }
    let enter = key_press(Key::Named(NamedKey::Enter));
    lock.handle(&enter, LOCK_EVENT_NS, &mut unlocker, &shell, &mut comp);
    let ticket = unlocker.waiting.remove(0);
    let cooling = UnlockAnswer {
        ticket,
        verdict: Verdict::Refused,
        retry_after: tairix_abi::time::Duration64::new(4, 500_000_000).expect("canonical"),
    };
    assert_eq!(
        lock.answer(cooling, LOCK_EVENT_NS, &shell, &mut comp),
        LockOutcome::Pending
    );
    lock.advance(LOCK_EVENT_NS, &shell, &mut comp);

    // While it runs no password reaches the broker, the right one included.
    let offered = unlocker.offered.len();
    for ch in "secret".chars() {
        lock.handle(
            &key_press(Key::Char(ch)),
            LOCK_EVENT_NS,
            &mut unlocker,
            &shell,
            &mut comp,
        );
    }
    lock.handle(&enter, LOCK_EVENT_NS, &mut unlocker, &shell, &mut comp);
    assert_eq!(
        unlocker.offered.len(),
        offered,
        "nothing is checked during a lockout"
    );

    // The lock wakes when the second it shows turns over, not a second late.
    let settled = LOCK_EVENT_NS + 2 * NANOS_PER_SEC_U64;
    lock.advance(settled, &shell, &mut comp);
    assert!(
        lock.park_deadline_ns(settled, u64::MAX, RefreshRate::ASSUMED) <= NANOS_PER_SEC_U64 / 2,
        "2.5 s left shows as 3 until 2 s are left"
    );

    // Once it has run out, a password is checked again.
    let after = LOCK_EVENT_NS + 5 * NANOS_PER_SEC_U64;
    lock.advance(after, &shell, &mut comp);
    for ch in "secret".chars() {
        lock.handle(
            &key_press(Key::Char(ch)),
            after,
            &mut unlocker,
            &shell,
            &mut comp,
        );
    }
    lock.handle(&enter, after, &mut unlocker, &shell, &mut comp);
    assert_eq!(unlocker.offered.len(), offered + 1);
}

/// A broker the lock cannot reach at all is not the same answer as a real
/// refusal, and it is certainly not the same as a verified user: both are
/// "still locked", which is the fail-closed property under test here.
#[test]
fn an_unreachable_broker_leaves_the_screen_locked() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::scripted(vec![Verdict::Unreachable]);

    let outcome = submit(
        &mut lock,
        "whatever",
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );

    assert_eq!(
        outcome,
        LockOutcome::Pending,
        "a broker that cannot be reached never unlocks the screen"
    );
    assert!(
        lock.is_locked(),
        "an error from the broker fails closed, exactly like a real refusal"
    );
}

#[test]
fn a_correct_password_unlocks_the_screen_and_removes_the_lock_window() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let id = locked_window(&comp);
    let mut unlocker = ScriptedUnlocker::scripted(vec![Verdict::Verified]);

    let outcome = submit(
        &mut lock,
        "correct horse battery staple",
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );

    assert_eq!(outcome, LockOutcome::Unlocked);
    assert!(!lock.is_locked());
    assert!(
        comp.window(id).is_none(),
        "the lock window is gone from the compositor"
    );
}

#[test]
fn the_typed_password_is_offered_to_the_verifier_exactly_as_typed() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::scripted(vec![Verdict::Verified]);

    submit(
        &mut lock,
        "Hunter2!",
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );

    assert_eq!(unlocker.offered, vec![String::from("Hunter2!")]);
}

/// After a refusal the next submission must offer a password typed fresh,
/// never the previous attempt still sitting in the field with more
/// characters appended to or retained alongside it.
#[test]
fn the_password_is_erased_after_every_attempt() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::scripted(vec![Verdict::Refused, Verdict::Verified]);

    submit(
        &mut lock,
        "wrong",
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );
    submit(
        &mut lock,
        "right",
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );

    assert_eq!(
        unlocker.offered,
        vec![String::from("wrong"), String::from("right")],
        "the second attempt is never the first with more characters appended"
    );
}

/// Escape, Enter on an empty field, Tab, and a printable key are all
/// harmless against a verifier that refuses everything: none of them is a
/// second way out of the lock besides a verified password. Escape especially
/// must not be mistaken for a cancel-and-dismiss.
#[test]
fn no_key_dismisses_the_lock_without_a_verified_password() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::refusing();

    lock.handle(
        &key_press(Key::Named(NamedKey::Escape)),
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );
    assert!(lock.is_locked(), "Escape does not unlock the screen");

    lock.handle(
        &key_press(Key::Named(NamedKey::Enter)),
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );
    assert!(lock.is_locked(), "Enter on an empty field does not unlock");

    lock.handle(
        &key_press(Key::Named(NamedKey::Tab)),
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );
    assert!(lock.is_locked(), "Tab does not unlock");

    lock.handle(
        &key_press(Key::Char('x')),
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );
    assert!(
        lock.is_locked(),
        "a printable key does not unlock by itself"
    );
}

#[test]
fn a_pointer_press_does_not_unlock_and_reaches_nothing_else() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::refusing();

    lock.handle(
        &PRIMARY_PRESS,
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );

    assert!(lock.is_locked(), "a pointer press never unlocks the screen");
    assert_eq!(
        comp.window_count(),
        1,
        "the press reaches nothing beyond the lock's own window"
    );
    assert!(
        unlocker.offered.is_empty(),
        "a press alone offers the verifier no password"
    );
}

#[test]
fn keep_topmost_raises_the_lock_above_a_window_added_after_it() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let lock_id = locked_window(&comp);

    let intruder = opaque_window(&mut comp, Point::new(0, 0), 10, 10);
    assert_eq!(
        comp.window_at(Point::new(0, 0)),
        Some(intruder),
        "a window added after the lock is on top of it by default"
    );

    lock.keep_topmost(&shell, &mut comp, None);

    assert_eq!(
        comp.window_at(Point::new(0, 0)),
        Some(lock_id),
        "keep_topmost raises the lock back above it"
    );
}

/// The screen can grow under a locked session — a resume onto another
/// account's larger mode, a larger monitor plugged in — and a lock drawn for
/// the old screen would leave the session showing around it.
#[test]
fn a_lock_redraws_itself_over_a_screen_that_grew_beneath_it() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let lock_id = locked_window(&comp);
    let small = comp.mode();
    let large = DisplayMode {
        width_px: small.width_px * 2,
        height_px: small.height_px * 2,
        stride_bytes: small.stride_bytes * 2,
        format: small.format,
    };
    assert!(comp.set_mode(large));
    assert!(
        lock.uncovered(&comp),
        "the old frame covers the old screen only"
    );

    lock.keep_topmost(&shell, &mut comp, None);

    assert!(!lock.uncovered(&comp));
    assert_eq!(
        comp.window(lock_id).map(Window::bounds),
        Some(comp.screen_rect()),
        "the lock covers the whole of the screen now drawn"
    );
}

/// A lock the heap cannot redraw over a grown screen stays uncovered, so the
/// embedder presents nothing, and asks for no wake of its own: the frame it
/// owes cannot be presented, so a wake for it would spin the loop against the
/// exhausted heap. The loop's next wake draws it.
#[test]
fn a_lock_refused_its_frame_over_a_grown_screen_stays_uncovered_without_spinning() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let small = comp.mode();
    assert!(comp.set_mode(DisplayMode {
        width_px: small.width_px * 2,
        height_px: small.height_px * 2,
        stride_bytes: small.stride_bytes * 2,
        format: small.format,
    }));
    let screenful = usize::try_from(small.stride_bytes * small.height_px).expect("a host size");

    tairix_fuzzseed::meter::refusing_above(screenful, || {
        lock.keep_topmost(&shell, &mut comp, None);
    });

    assert!(
        lock.uncovered(&comp),
        "the old frame covers the old screen only"
    );
    assert_eq!(
        lock.park_deadline_ns(LOCK_EVENT_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "and the refused frame arms no wake"
    );
    lock.keep_topmost(&shell, &mut comp, None);
    assert!(
        !lock.uncovered(&comp),
        "the next wake covers the new screen"
    );
}

/// A screensaver up over a lock stays above it, and holding that order is
/// free: the lock sits directly beneath the screensaver rather than being
/// raised over it and lowered back on every wake, which would recomposite the
/// whole screen each time.
#[test]
fn a_lock_under_a_screensaver_keeps_its_place_without_restacking() {
    type Blank = crate::Screensaver<crate::saver::fixtures::Pipes, tairix_log::DiscardSink>;
    let blank = |comp: &mut Compositor| {
        let mut saver = Blank::new(tairix_log::DiscardSink);
        let setup = crate::SaverSetup::<crate::saver::fixtures::Launches> {
            ground: None,
            launch: None,
        };
        assert_eq!(saver.start(setup, comp, 0), Ok(()));
        saver
    };
    let shell = shell();
    let keep = |saver: &Blank, lock: &mut ScreenLock, comp: &mut Compositor| {
        saver.keep_topmost(comp);
        lock.keep_topmost(&shell, comp, saver.window());
    };
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let lock_id = locked_window(&comp);

    let mut saver = blank(&mut comp);
    let intruder = opaque_window(&mut comp, Point::new(0, 0), 10, 10);
    comp.raise(intruder);
    keep(&saver, &mut lock, &mut comp);
    assert_eq!(comp.window_at(Point::new(0, 0)), saver.window());
    assert_eq!(saver.dismiss(&mut comp, None), Ok(true));
    assert_eq!(
        comp.window_at(Point::new(0, 0)),
        Some(lock_id),
        "the lock was directly beneath the screensaver, over the intruder"
    );

    let saver = blank(&mut comp);
    keep(&saver, &mut lock, &mut comp);
    let _ = comp.composite();
    keep(&saver, &mut lock, &mut comp);
    assert!(
        !comp.has_damage(),
        "holding an order that already stands repaints nothing"
    );
}

#[test]
fn abandon_takes_the_lock_down_and_unlocks_nothing() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let id = locked_window(&comp);

    lock.abandon(&mut comp);

    assert!(!lock.is_locked());
    assert!(
        comp.window(id).is_none(),
        "the lock window is gone from the compositor"
    );
}

#[test]
fn repaint_while_locked_keeps_exactly_one_lock_window_and_stays_locked() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));

    lock.repaint(&shell, &mut comp);

    assert!(lock.is_locked(), "a repaint never uncovers the session");
    assert_eq!(
        comp.window_count(),
        1,
        "a repaint never adds a second lock window"
    );
}

fn lock_content(comp: &Compositor) -> tairix_wm::Surface {
    comp.window(locked_window(comp))
        .expect("live")
        .content()
        .expect("content is retained")
        .clone()
}

/// A key-repeat burst at the lock owes the frame rather than painting it:
/// nothing is drawn or damaged per key, the loop is asked to wake for the
/// frame, and the frame draws the field alone, landing exactly the pixels a
/// whole repaint would.
#[test]
fn a_burst_of_keys_at_the_lock_is_painted_once_at_the_frame_and_only_the_field() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let _ = comp.composite();
    let before = lock_content(&comp);
    let mut unlocker = ScriptedUnlocker::refusing();

    for ch in "hunter".chars() {
        lock.handle(
            &key_press(Key::Char(ch)),
            LOCK_EVENT_NS,
            &mut unlocker,
            &shell,
            &mut comp,
        );
    }
    assert!(!comp.has_damage(), "no key paints or damages anything");
    assert!(lock_content(&comp) == before, "the kept frame is untouched");
    assert_eq!(
        lock.park_deadline_ns(LOCK_EVENT_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        0,
        "an owed frame wakes the loop for the next frame"
    );

    lock.advance(LOCK_EVENT_NS, &shell, &mut comp);
    let drawn = comp.composite();
    let block = tairix_greeter::panel_rect(comp.screen_rect(), comp.scale());
    assert!(!drawn.is_empty(), "the frame draws what the keys changed");
    assert!(
        drawn
            .rects()
            .iter()
            .all(|rect| block.intersection(rect) == *rect),
        "and only within the prompt, never the whole screen: {:?}",
        drawn.rects()
    );
    let partial = lock_content(&comp);
    assert!(partial != before, "the typed characters are drawn");

    lock.repaint(&shell, &mut comp);
    assert!(
        lock_content(&comp) == partial,
        "a part repainted lands the pixels a whole repaint does"
    );
}

/// A change of look behind a lock that repaints in parts would leave the
/// untouched parts in the old look, so the next frame redraws it whole.
#[test]
fn a_lock_redraws_itself_whole_in_a_changed_look() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let before = lock_content(&comp);
    let switched = match shell.session().active_theme().appearance() {
        Appearance::Dark => Appearance::Light,
        Appearance::Light => Appearance::Dark,
    };
    shell.session_mut().set_appearance(switched);
    assert!(shell.sync_theme(&mut comp));
    let _ = comp.composite();

    lock.advance(LOCK_EVENT_NS, &shell, &mut comp);

    assert_eq!(
        comp.composite().bounds(),
        comp.screen_rect(),
        "the whole lock is redrawn"
    );
    let mut fresh = ScreenLock::new();
    let mut fresh_comp = compositor();
    assert!(fresh_comp.set_theme(shell.session().active_theme().clone()));
    assert!(fresh.engage(("ann", "ann"), &shell, &mut fresh_comp));
    let restyled = lock_content(&comp);
    assert!(restyled != before, "in the new look");
    assert!(
        restyled == lock_content(&fresh_comp),
        "exactly as a lock put up in that look"
    );
}

// --- The locked drain -------------------------------------------------
//
/// The broker's answer is adopted only by the offer it names: one asked of a
/// lock since abandoned, or of none at all, unlocks nothing.
#[test]
fn an_answer_to_an_offer_the_lock_is_not_waiting_on_unlocks_nothing() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::scripted(vec![Verdict::Verified]);
    for ch in "correct".chars() {
        lock.handle(
            &key_press(Key::Char(ch)),
            LOCK_EVENT_NS,
            &mut unlocker,
            &shell,
            &mut comp,
        );
    }
    lock.handle(
        &key_press(Key::Named(NamedKey::Enter)),
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );
    lock.abandon(&mut comp);
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));

    let late = unlocker.answer(&mut lock, LOCK_EVENT_NS, &shell, &mut comp);
    assert_eq!(late, Some(LockOutcome::Pending));
    assert!(
        lock.is_locked(),
        "the new lock never asked about that password"
    );
    let foreign = Tickets::default().issue();
    assert_eq!(
        lock.answer(
            UnlockAnswer::of(foreign, Verdict::Verified),
            LOCK_EVENT_NS,
            &shell,
            &mut comp
        ),
        LockOutcome::Pending
    );
    assert!(lock.is_locked());
}

/// Keys typed while the broker checks a password reach nothing: the field is
/// checking, so a second Enter offers no second password.
#[test]
fn keys_typed_while_a_password_is_checked_reach_nothing() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::scripted(vec![Verdict::Refused]);
    for ch in "first".chars() {
        lock.handle(
            &key_press(Key::Char(ch)),
            LOCK_EVENT_NS,
            &mut unlocker,
            &shell,
            &mut comp,
        );
    }
    for key in [
        Key::Named(NamedKey::Enter),
        Key::Char('s'),
        Key::Named(NamedKey::Enter),
    ] {
        lock.handle(
            &key_press(key),
            LOCK_EVENT_NS,
            &mut unlocker,
            &shell,
            &mut comp,
        );
    }
    assert_eq!(unlocker.offered, vec![String::from("first")]);
    assert_eq!(
        unlocker.answer(&mut lock, LOCK_EVENT_NS, &shell, &mut comp),
        Some(LockOutcome::Pending)
    );
    assert!(lock.is_locked());
}

/// The question carried to the broker holds the password until it is erased,
/// and nothing of it after.
#[test]
fn an_unlock_question_holds_its_password_until_it_is_erased() {
    let mut ask =
        UnlockAsk::new(Tickets::default().issue(), "Hunter2!").expect("a small password fits");
    assert_eq!(ask.password(), Some("Hunter2!"));
    ask.erase();
    assert!(ask
        .password()
        .is_some_and(|left| left.bytes().all(|byte| byte == 0)));
}

/// A `ScreenLock` that was never engaged is inert: every method is a
/// harmless no-op against a compositor that never sees a lock window.
#[test]
fn an_unengaged_lock_is_harmless() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    let mut unlocker = ScriptedUnlocker::refusing();

    lock.handle(
        &PRIMARY_PRESS,
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );
    assert_eq!(
        lock.answer(
            UnlockAnswer::of(Tickets::default().issue(), Verdict::Verified),
            LOCK_EVENT_NS,
            &shell,
            &mut comp
        ),
        LockOutcome::Pending
    );
    assert!(!lock.is_locked());
    assert_eq!(comp.window_count(), 0, "nothing was ever added");

    lock.keep_topmost(&shell, &mut comp, None);
    lock.repaint(&shell, &mut comp);
    lock.abandon(&mut comp);

    assert!(!lock.is_locked());
    assert_eq!(
        comp.window_count(),
        0,
        "an idle lock never touches the compositor"
    );
}

/// Rasterises a solid square of the requested size, counting how many
/// times it was asked, so a test can prove a decode was reused rather
/// than repeated. `refuse` makes it reject everything, standing in for a
/// malformed asset.
struct CountingRasteriser {
    calls: usize,
    refuse: bool,
}

impl CountingRasteriser {
    const fn working() -> Self {
        Self {
            calls: 0,
            refuse: false,
        }
    }

    const fn refusing() -> Self {
        Self {
            calls: 0,
            refuse: true,
        }
    }
}

impl ArtworkRasteriser for CountingRasteriser {
    fn rasterise(&mut self, side: u32, _icon: &[u8]) -> Option<Vec<u8>> {
        self.calls += 1;
        if self.refuse {
            return None;
        }
        let area = (side as usize).checked_mul(side as usize)?.checked_mul(4)?;
        Some(vec![0xC3; area])
    }
}

/// The launcher's shipped picture is larger than a configuration document, so
/// it must be read to the artwork bound: read to the document cap it arrived
/// cut short, failed to decode, and the bar drew the built-in grid instead.
#[test]
fn class_artwork_larger_than_a_document_reaches_the_decoder_whole() {
    struct Lengths(Vec<usize>);
    impl ArtworkRasteriser for Lengths {
        fn rasterise(&mut self, side: u32, icon: &[u8]) -> Option<Vec<u8>> {
            self.0.push(icon.len());
            let area = (side as usize).checked_mul(side as usize)?.checked_mul(4)?;
            Some(vec![0xC3; area])
        }
    }
    let size = tairix_appconf::MAX_DOCUMENT_LEN + 1024;
    assert!(size <= MAX_ARTWORK_BYTES);
    let assets = MemoryAssets::default().with(
        &icon_artwork_path(IconKind::Library).expect("room for a path"),
        &vec![0x89; size],
    );
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut reader = ArtworkFileReader(assets);
    let mut rasteriser = Lengths(Vec::new());
    let drawn = cache
        .artwork(
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
            tairix_icon::IconRequest::kind(IconKind::Library),
            32,
        )
        .and_then(tairix_icon::IconPicture::artwork)
        .is_some();
    assert!(drawn, "the shipped artwork, not the built-in glyph");
    assert_eq!(rasteriser.0, [size]);
}

/// The path of a bundle asset the fake reader will serve. The bytes never
/// reach a real decoder here — the rasteriser above is injected — so any
/// non-empty payload stands for the artwork.
fn artwork_source(bundle: &str) -> String {
    format!("{bundle}/Resources/icon.svg")
}

fn artwork_assets(bundles: &[&str]) -> ArtworkFileReader<MemoryAssets> {
    let mut assets = MemoryAssets::default();
    for bundle in bundles {
        assets = assets.with(&artwork_source(bundle), VALID_SVG);
    }
    ArtworkFileReader(assets)
}

/// The shared decode cache, built through the one desktop policy the
/// session itself uses, so these tests exercise the shipping budget.
fn test_artwork_cache(gauge: &'static ReportedPressure, output_bytes: usize) -> ArtworkCache {
    artwork_cache(
        "session.test-artwork",
        TEST_SEAT,
        (output_bytes, 0),
        gauge,
        &TEST_SINK,
    )
}

#[test]
fn pin_artwork_is_decoded_once_per_path_and_side() {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut reader = artwork_assets(&["/System/Applications/One.app"]);
    let mut rasteriser = CountingRasteriser::working();
    let path = artwork_source("/System/Applications/One.app");

    assert!(cache
        .path_artwork(
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
            &path,
            16
        )
        .is_some());
    assert!(cache
        .path_artwork(
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
            &path,
            16
        )
        .is_some());
    assert_eq!(rasteriser.calls, 1, "the second lookup is a cache hit");

    // A different side is a different entry: the artwork is rasterised
    // again at the new geometry rather than scaled from the old one.
    assert!(cache
        .path_artwork(
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
            &path,
            32
        )
        .is_some());
    assert_eq!(rasteriser.calls, 2);
}

#[test]
fn a_refused_pin_icon_is_refused_once_not_on_every_refresh() {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut reader = artwork_assets(&["/System/Applications/Bad.app"]);
    let mut rasteriser = CountingRasteriser::refusing();
    let path = artwork_source("/System/Applications/Bad.app");

    assert!(cache
        .path_artwork(
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
            &path,
            16
        )
        .is_none());
    assert!(cache
        .path_artwork(
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
            &path,
            16
        )
        .is_none());
    assert_eq!(rasteriser.calls, 1, "the refusal is remembered");
}

#[test]
fn pin_artwork_never_outgrows_the_budget_its_output_allows() {
    // A store full of distinct icon paths must not be able to grow the
    // session without limit: the keys come from bundles, so the bound is
    // the budget, not the caller's restraint. That bound is the output the
    // icons are drawn on — no more of them can be visible at once than fill
    // it — so it is stated here as the output rather than as a second
    // spelling of the constructor's arithmetic.
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let tiny_output_bytes = 320 * 240 * 4;
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, tiny_output_bytes);
    // Enough distinct bundles for the store to overrun that bound several
    // times over, so it is reached by evicting rather than by never filling.
    let bundles: Vec<String> = (0..192)
        .map(|i| format!("/System/Applications/App{i}.app"))
        .collect();
    let refs: Vec<&str> = bundles.iter().map(String::as_str).collect();
    let mut reader = artwork_assets(&refs);
    let mut rasteriser = CountingRasteriser::working();

    for bundle in &bundles {
        let path = artwork_source(bundle);
        assert!(
            cache
                .path_artwork(
                    &mut InlineArtwork::new(&mut reader, &mut rasteriser),
                    &path,
                    32
                )
                .is_some(),
            "every slot still gets its artwork, cached or not"
        );
    }
    assert!(
        cache.charged_bytes() <= tiny_output_bytes,
        "charged {} exceeds the {tiny_output_bytes}-byte output it is bounded by",
        cache.charged_bytes()
    );
    // …and the ceiling was reached by evicting, not by refusing
    // everything: the cache is still doing its job at its bound.
    assert!(
        cache.charged_bytes() > 0,
        "a bounded cache still retains what it can"
    );
}

#[test]
fn pin_artwork_survives_tightening_pressure_and_is_wiped_on_teardown() {
    // A gauge of this test's own, so moving the band cannot perturb the
    // shared one other tests hold at normal.
    static PRESSURED: ReportedPressure = ReportedPressure::unknown();
    PRESSURED.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&PRESSURED, TEST_FRAME_BYTES);
    let mut reader = artwork_assets(&["/System/Applications/One.app"]);
    let mut rasteriser = CountingRasteriser::working();
    let path = artwork_source("/System/Applications/One.app");
    let mut drawn = |cache: &mut ArtworkCache| {
        cache
            .path_artwork(
                &mut InlineArtwork::new(&mut reader, &mut rasteriser),
                &path,
                16,
            )
            .is_some()
    };

    assert!(drawn(&mut cache));
    let held = cache.charged_bytes();
    assert!(held > 0);

    // Tightening memory does not take the desktop's pictures away. A
    // decoded icon is not local work the session can repeat at will: it is
    // a capability-gated read plus a parser-sandbox round trip, so dropping
    // it frees a fraction of one screenful and then costs both again, per
    // icon, on the next repaint — with the machine already short. On this
    // output the whole budget is inside the shared UI reserve, so no band
    // takes it: the desktop keeps drawing its real artwork however deep
    // pressure goes, and only the session's own teardown clears it.
    for band in [
        PressureBand::Mild,
        PressureBand::Moderate,
        PressureBand::Severe,
        PressureBand::Critical,
    ] {
        PRESSURED.report(band);
        assert_eq!(cache.trim(), 0, "{band:?} keeps the icon working set");
        assert_eq!(cache.charged_bytes(), held);
        assert!(drawn(&mut cache), "{band:?} still draws real artwork");
    }

    PRESSURED.report(PressureBand::Normal);
    assert!(drawn(&mut cache));
    assert!(cache.charged_bytes() > 0, "retention resumes when it may");

    cache.teardown();
    assert_eq!(
        cache.charged_bytes(),
        0,
        "a seat's rendered artwork does not outlive its session"
    );
}

/// The tint the fake rasteriser paints an application's *own* bundle icon
/// in, so a test can prove a slot came from the bundle and not the shipped
/// fallback.
const BUNDLE_TINT: u8 = 0xB1;

/// The tint it paints the shipped application-bundle master in.
const SHIPPED_TINT: u8 = 0x5A;

/// Rasterises a solid square tinted by the asset's first byte, so a test
/// can tell which asset a slot was painted from. Alpha is opaque, so the
/// tint survives premultiplication unchanged.
struct TaggedRasteriser {
    calls: usize,
}

impl TaggedRasteriser {
    const fn new() -> Self {
        Self { calls: 0 }
    }
}

impl ArtworkRasteriser for TaggedRasteriser {
    fn rasterise(&mut self, side: u32, icon: &[u8]) -> Option<Vec<u8>> {
        self.calls += 1;
        let tag = *icon.first()?;
        let area = (side as usize).checked_mul(side as usize)?;
        let mut pixels = Vec::with_capacity(area.checked_mul(4)?);
        for _ in 0..area {
            pixels.extend_from_slice(&[tag, tag, tag, 0xFF]);
        }
        Some(pixels)
    }
}

/// A [`SessionFileReader`] that counts every read, so a test can prove the
/// shared cache read an asset once and served the rest from memory.
struct CountingAssets {
    assets: MemoryAssets,
    reads: usize,
}

impl CountingAssets {
    const fn new(assets: MemoryAssets) -> Self {
        Self { assets, reads: 0 }
    }
}

impl SessionFileReader for CountingAssets {
    fn read(&mut self, path: &str, max: usize) -> Result<Vec<u8>, Errno> {
        self.reads += 1;
        self.assets.read(path, max)
    }
}

/// A catalog entry for `/System/Applications/<stem>.app` declaring its own icon asset, so
/// the library popup has an application icon to resolve.
fn entry_with_icon(stem: &str, name: &str, asset: Option<&str>) -> LibraryEntry {
    LibraryEntry::new(
        EntryId::new(&format!("os.tairix.{stem}")).expect("id"),
        DisplayName::new(name).expect("name"),
        BundlePath::new(&format!("/System/Applications/{stem}.app")).expect("bundle"),
        LibraryCategory::Utilities,
        asset.map(|asset| IconAsset::new(asset).expect("asset")),
    )
}

/// The shipped application-bundle master, so the fallback rung has
/// something to resolve to.
fn shipped_app_bundle_master(assets: MemoryAssets) -> MemoryAssets {
    assets.with(
        &icon_artwork_path(IconKind::AppBundle).expect("room for a path"),
        &[SHIPPED_TINT],
    )
}

/// A session showing an open library popup over `catalog`.
fn open_library_over(catalog: Catalog) -> (DesktopSession, Compositor) {
    let mut session = session();
    session.taskbar_mut().set_library_catalog(catalog);
    let comp = compositor();
    open_library(session.taskbar_mut());
    (session, comp)
}

/// The programs the open popup currently shows: exactly the places that may
/// carry an application's own artwork.
fn shown_programs(session: &DesktopSession) -> Vec<ItemAt> {
    session
        .taskbar()
        .library_layout(Scale::ONE)
        .shown()
        .map(|(at, _)| at)
        .collect()
}

/// The opaque tint the program at `at` was painted in, or `None` when it
/// carries no artwork at all and the shared slot draws its built-in glyph.
fn program_tint(session: &DesktopSession, at: ItemAt) -> Option<u8> {
    let popup = session.taskbar().library();
    popup
        .artwork(&popup.item(at)?.id)
        .and_then(|art| art.pixels().first().copied())
        .map(|pixel| pixel.r)
}

#[test]
fn a_bundle_icon_is_read_and_decoded_once_and_reused_by_the_shared_cache() {
    // Two resolutions of the same strip must cost one read and one decode:
    // the icon bar and the library share the one cache the shell owns, so a
    // re-resolve before a paint is a lookup, not a fresh decode of the same
    // file.
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let bundle = "/System/Applications/One.app";
    let mut reader = ArtworkFileReader(CountingAssets::new(
        MemoryAssets::default()
            .with(
                &format!("{bundle}/AppInfo"),
                &manifest_fixture("os.tairix.one", "One", Some("icon.svg")),
            )
            .with(&artwork_source(bundle), &[BUNDLE_TINT]),
    ));
    let mut rasteriser = TaggedRasteriser::new();
    let manifests = MemoryAssets::default().with(
        &format!("{bundle}/AppInfo"),
        &manifest_fixture("os.tairix.one", "One", Some("icon.svg")),
    );
    let mut service = AppBarService::new();
    let strip = service.strip(
        &[(window_owner(1), TaskId(0))],
        |_| Some(String::from(bundle)),
        &installed_index(&manifests),
    );

    let mut resolve = || {
        let mut inline = InlineArtwork::new(&mut reader, &mut rasteriser);
        service.slots(&strip, (&mut inline, &mut cache, 24))
    };
    let first = resolve();
    let again = resolve();

    assert_eq!(reader.0.reads, 2, "the manifest and the asset, each once");
    assert_eq!(rasteriser.calls, 1, "and one decode");
    let tint = |slots: &[tairix_taskbar::AppSlot]| {
        slots
            .first()
            .and_then(tairix_taskbar::AppSlot::artwork)
            .and_then(|art| art.pixels().first().copied())
            .map(|pixel| pixel.r)
    };
    assert_eq!(tint(&first), Some(BUNDLE_TINT));
    assert_eq!(
        tint(&again),
        Some(BUNDLE_TINT),
        "the reused entry is the same artwork, not an empty slot"
    );
}

#[test]
fn a_library_row_draws_its_own_applications_icon() {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut cat = Catalog::new();
    cat.insert(entry_with_icon("one", "One", Some("icon.svg")))
        .expect("fits");
    let (mut session, _comp) = open_library_over(cat);
    let mut reader = ArtworkFileReader(shipped_app_bundle_master(MemoryAssets::default().with(
        "/System/Applications/one.app/Resources/icon.svg",
        &[BUNDLE_TINT],
    )));
    let mut rasteriser = TaggedRasteriser::new();

    resolve_library_icons(
        session.taskbar_mut(),
        Scale::ONE,
        &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        &mut cache,
    );

    let shown = shown_programs(&session);
    assert_eq!(shown.len(), 1, "one entry, one tile");
    assert_eq!(
        program_tint(&session, shown[0]),
        Some(BUNDLE_TINT),
        "the tile shows the application's own icon, not the shipped master"
    );
}

/// The reported defect: with the decode on a worker thread, the launcher
/// popup and the application strip drew a screenful of built-in glyphs and
/// only replaced them a round trip *per icon* later — so a user opening the
/// launcher saw generic pictures, and a running application wore its
/// fallback.
///
/// The fix is that the desktop asks for the whole set the moment the catalog
/// naming it is known, which is long before either surface is shown. This is
/// that contract: after the warm-up and the decodes it started, the popup's
/// very first resolution has every row's own icon, with nothing left for the
/// worker to do.
#[test]
fn the_launcher_has_its_icons_before_it_is_first_drawn() {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let assets = shipped_app_bundle_master(MemoryAssets::default().with(
        "/System/Applications/one.app/Resources/icon.svg",
        &[BUNDLE_TINT],
    ));
    let mut cat = Catalog::new();
    cat.insert(entry_with_icon("one", "One", Some("icon.svg")))
        .expect("fits");

    let mut comp = compositor();
    let mut shell = shell();
    let desk = deferred_artwork(&mut shell);
    hand_library(&mut shell, &mut comp, cat);
    shell.warm_icon_artwork(&comp);

    // The desktop has the catalog, so the decoder is asked for the whole set
    // now — before the popup is opened or the strip is looked at.
    assert!(
        desk.borrow().has_work(),
        "knowing the catalog must start the decodes"
    );

    // The worker does its work, and the desktop asks again as each batch lands
    // — the serve loop's own round, since a tier that refuses is what makes the
    // next one wanted. It runs dry, which is what makes the wait finite.
    let mut reader = ArtworkFileReader(assets);
    let mut rasteriser = TaggedRasteriser::new();
    let mut decoded = 0;
    let mut rounds = 0;
    while desk.borrow().has_work() {
        while let Some(job) = {
            let taken = desk.borrow_mut().next_job();
            taken
        } {
            let artwork =
                tairix_icon::render_artwork(&mut reader, &mut rasteriser, &job.key, job.side);
            assert!(
                desk.borrow_mut().deliver(&job, artwork).kept(),
                "the delivery of an in-flight decode was refused"
            );
            decoded += 1;
            assert!(decoded < 64, "the warm-up must be a bounded set");
        }
        shell.warm_icon_artwork(&comp);
        rounds += 1;
        assert!(
            rounds < 8,
            "the warm-up must run dry, not chase its own tail"
        );
    }
    assert!(decoded > 0, "the warm-up asked for nothing at all");

    // Now the user opens the launcher. Its very first paint draws the
    // application's own icon, not a glyph it would replace a frame later.
    open_library_on(&mut shell, &mut comp);
    shell.present(&mut comp);

    let shown = shown_programs(shell.session());
    assert_eq!(shown.len(), 1, "one entry, one tile");
    assert_eq!(
        program_tint(shell.session(), shown[0]),
        Some(BUNDLE_TINT),
        "the first frame of the popup shows the application's own icon"
    );
    assert!(
        rounds <= 3,
        "one warm-up per tier at most, and there are three tiers"
    );
}

/// Resolving the popup's rows before a paint owes the rows whose picture it
/// actually changed, and — since it runs before *every* paint — owes nothing
/// at all on the next one. A whole-popup latch here repainted the panel on
/// every frame it was drawn; no latch at all left a decode that landed while
/// the popup was up unshown until something unrelated moved.
#[test]
fn resolving_the_popups_rows_owes_the_rows_whose_picture_changed() {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut cat = Catalog::new();
    cat.insert(entry_with_icon("one", "One", Some("icon.svg")))
        .expect("fits");
    let (mut session, _comp) = open_library_over(cat);
    let mut reader = ArtworkFileReader(shipped_app_bundle_master(MemoryAssets::default().with(
        "/System/Applications/one.app/Resources/icon.svg",
        &[BUNDLE_TINT],
    )));
    let mut rasteriser = TaggedRasteriser::new();
    let layout = session.taskbar().library_layout(Scale::ONE);
    let shown = shown_programs(&session);
    assert_eq!(shown.len(), 1, "one entry, one tile");
    let rect = layout.item_rect(shown[0]).expect("the tile is laid out");
    let _ = session.taskbar_mut().take_repaint();

    let mut resolve = |session: &mut DesktopSession, cache: &mut _| {
        resolve_library_icons(
            session.taskbar_mut(),
            Scale::ONE,
            &mut InlineArtwork::new(&mut reader, &mut rasteriser),
            cache,
        );
        session.taskbar_mut().take_repaint()
    };

    let owed = resolve(&mut session, &mut cache);
    let mut tiles = tairix_controls::damage::sink();
    tiles.add(rect);
    tiles.translate(-layout.panel.left(), -layout.panel.top());
    assert_eq!(
        owed,
        TaskbarRepaint {
            library: Repaint::Parts(tiles),
            ..TaskbarRepaint::NONE
        },
        "the one tile that gained a picture is the one that repaints"
    );
    assert_eq!(
        resolve(&mut session, &mut cache),
        TaskbarRepaint::NONE,
        "resolving again before the next paint changes nothing and owes nothing"
    );
}

#[test]
fn a_library_row_whose_asset_will_not_serve_falls_back_and_never_blanks() {
    // Three ways an application's own icon can fail — the file is absent,
    // it is over the artwork read bound, and it will not decode — and all
    // three land on the shipped application-bundle artwork rather than
    // leaving a hole in the popup.
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut cat = Catalog::new();
    for (stem, name) in [("gone", "Gone"), ("huge", "Huge"), ("junk", "Junk")] {
        cat.insert(entry_with_icon(stem, name, Some("icon.svg")))
            .expect("fits");
    }
    let (mut session, _comp) = open_library_over(cat);
    let oversize = vec![BUNDLE_TINT; MAX_ARTWORK_BYTES + 1];
    let mut reader = ArtworkFileReader(shipped_app_bundle_master(
        MemoryAssets::default()
            .with(
                "/System/Applications/huge.app/Resources/icon.svg",
                &oversize,
            )
            .with("/System/Applications/junk.app/Resources/icon.svg", &[]),
    ));
    let mut rasteriser = TaggedRasteriser::new();

    resolve_library_icons(
        session.taskbar_mut(),
        Scale::ONE,
        &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        &mut cache,
    );

    let shown = shown_programs(&session);
    assert_eq!(shown.len(), 3, "three entries, three tiles");
    for at in shown {
        assert_eq!(
            program_tint(&session, at),
            Some(SHIPPED_TINT),
            "{at:?} falls back to the shipped artwork rather than blanking"
        );
    }
}

#[test]
fn a_library_row_with_no_declared_icon_falls_back_to_the_shipped_artwork() {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut cat = Catalog::new();
    cat.insert(entry_with_icon("plain", "Plain", None))
        .expect("fits");
    let (mut session, _comp) = open_library_over(cat);
    let mut reader = ArtworkFileReader(shipped_app_bundle_master(MemoryAssets::default()));
    let mut rasteriser = TaggedRasteriser::new();

    resolve_library_icons(
        session.taskbar_mut(),
        Scale::ONE,
        &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        &mut cache,
    );

    let shown = shown_programs(&session);
    assert_eq!(
        program_tint(&session, shown[0]),
        Some(SHIPPED_TINT),
        "an application that declares no icon still shows one"
    );
}

#[test]
fn the_library_resolves_artwork_only_for_the_rows_it_shows() {
    // A big library must not decode an icon nobody is looking at: only the
    // rows inside the popup's viewport are resolved, and the decode count
    // is exactly the shown rows.
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut cat = Catalog::new();
    let mut assets = MemoryAssets::default();
    for index in 0..MAX_ENTRIES.min(96) {
        let stem = format!("app{index:02}");
        cat.insert(entry_with_icon(
            &stem,
            &format!("App {index:02}"),
            Some("icon.svg"),
        ))
        .expect("fits");
        assets = assets.with(
            &format!("/System/Applications/{stem}.app/Resources/icon.svg"),
            &[BUNDLE_TINT],
        );
    }
    let (mut session, _comp) = open_library_over(cat);
    let mut reader = ArtworkFileReader(CountingAssets::new(shipped_app_bundle_master(assets)));
    let mut rasteriser = TaggedRasteriser::new();

    let shown = shown_programs(&session);
    let listed: Vec<ItemAt> = session
        .taskbar()
        .library()
        .sections()
        .iter()
        .enumerate()
        .flat_map(|(section, listed)| {
            (0..listed.items.len()).map(move |item| ItemAt { section, item })
        })
        .collect();
    assert!(
        shown.len() < listed.len(),
        "the fixture must overflow its viewport: {} shown of {}",
        shown.len(),
        listed.len()
    );

    resolve_library_icons(
        session.taskbar_mut(),
        Scale::ONE,
        &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        &mut cache,
    );

    assert_eq!(
        rasteriser.calls,
        shown.len(),
        "one decode per shown program, none for the rest"
    );
    assert_eq!(
        reader.0.reads,
        shown.len(),
        "and one read per shown program"
    );
    for at in listed {
        let resolved = program_tint(&session, at).is_some();
        assert_eq!(
            resolved,
            shown.contains(&at),
            "{at:?} resolved={resolved} but shown={}",
            shown.contains(&at)
        );
    }
}

#[test]
fn a_desktop_with_no_artwork_at_all_still_draws_every_icon_from_its_glyphs() {
    // The freshly-installed and headless-graphics case: nothing under the
    // shipped graphics store, no bundle icons, nothing readable at all.
    // Every surface the bar and its popup draw must still be the one the
    // built-in glyph path produces — no blank slot anywhere.
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut cache = test_artwork_cache(&NORMAL_PRESSURE, TEST_FRAME_BYTES);
    let mut cat = Catalog::new();
    cat.insert(entry_with_icon("one", "One", Some("icon.svg")))
        .expect("fits");
    let (mut session, mut comp) = open_library_over(cat);
    let mut reader = ArtworkFileReader(MemoryAssets::default());
    let mut rasteriser = TaggedRasteriser::new();

    // The application strip: a slot whose bundle declares an icon nothing
    // will serve still exists, so the strip keeps it.
    let mut service = AppBarService::new();
    let manifests = MemoryAssets::default();
    let strip = service.strip(
        &[(window_owner(1), TaskId(0))],
        |_| Some(String::from("/System/Applications/one.app")),
        &installed_index(&manifests),
    );
    let slots = {
        let mut inline = InlineArtwork::new(&mut reader, &mut rasteriser);
        service.slots(&strip, (&mut inline, &mut cache, 24))
    };
    assert_eq!(slots.len(), 1, "the slot is still shown");
    assert!(
        slots[0].artwork().is_none(),
        "with nothing to read there is no artwork — the slot draws its glyph"
    );

    session.taskbar_mut().tasks_mut().add(TaskId(1), "Editor");
    resolve_library_icons(
        session.taskbar_mut(),
        Scale::ONE,
        &mut InlineArtwork::new(&mut reader, &mut rasteriser),
        &mut cache,
    );
    for at in shown_programs(&session) {
        assert_eq!(program_tint(&session, at), None, "{at:?} has no artwork");
    }

    // Present the whole bar and popup twice: once through the seams that
    // can serve nothing, once through the do-nothing lookup. Identical
    // pixels means the empty-store desktop is exactly the glyph desktop,
    // and a bar drawn from glyphs is not a blank bar.
    session.taskbar_mut().set_apps(slots, Scale::ONE);
    let mut renderer = TaskbarRenderer::new(test_icon_cache());
    let mut presenter = TaskbarPresenter::new();
    let mut inline = InlineArtwork::new(&mut reader, &mut rasteriser);
    let mut source = IconArtworkSource::new(&mut cache, &mut inline);
    presenter.present(
        &mut comp,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut source,
    );
    let drawn: Vec<(Vec<_>, Vec<_>)> = [presenter.bar_window(), presenter.popup_window()]
        .into_iter()
        .map(|id| {
            let content = comp
                .window(id.expect("presented"))
                .expect("live")
                .content()
                .expect("content is retained")
                .pixels()
                .to_vec();
            let uniform: Vec<_> = content.iter().take(1).copied().collect();
            (content, uniform)
        })
        .collect();
    for (content, uniform) in &drawn {
        assert!(
            content.iter().any(|pixel| Some(pixel) != uniform.first()),
            "a bar or popup drawn from glyphs is not one flat colour"
        );
    }

    let mut glyphs = TaskbarPresenter::new();
    let mut plain = compositor();
    glyphs.present(
        &mut plain,
        &mut renderer,
        session.taskbar(),
        TaskbarRepaint::ALL,
        &mut NoArtwork,
    );
    for (index, id) in [glyphs.bar_window(), glyphs.popup_window()]
        .into_iter()
        .enumerate()
    {
        let content = plain
            .window(id.expect("presented"))
            .expect("live")
            .content()
            .expect("content is retained")
            .pixels();
        assert_eq!(
            drawn[index].0.as_slice(),
            content,
            "an unreadable artwork store draws exactly the glyph desktop"
        );
    }
}

// --- The pinboard: the desktop layer and its context menu -----------------

use crate::desktop::Desktop;
use tairix_browse::GridView;
use tairix_colour::Rgb;
use tairix_wallpaper::{Backdrop, CursorSize, DesktopSettings};
use tairix_window::WindowHost;
use tairix_wm::{Region, Window};

/// The row stride, in bytes, of the [`headless_desktop`] frame.
const FRAME_STRIDE: usize = 640 * 4;

/// A point on the headless screen clear of both the icon column and the bar.
const CLEAR_OF_EVERYTHING: (usize, usize) = (600, 200);

/// The desktop's own folder over the in-memory tree, already listed.
fn pinboard_desktop() -> Desktop<TreeSource> {
    let mut desktop = Desktop::new(TreeSource::fixture(), Vec::new());
    desktop.relist();
    desktop
}

/// The centre of the icon at `index`, in screen coordinates.
fn centre_of(layout: &GridView, index: usize) -> Point {
    let cell = layout.shown_rect(0, index).expect("a shown icon");
    Point::new(
        cell.left() + i32::try_from(cell.width / 2).unwrap_or(0),
        cell.top() + i32::try_from(cell.height / 2).unwrap_or(0),
    )
}

/// A point on the backdrop that no icon reaches: inside the margin the icon
/// column is inset by.
const EMPTY_BACKDROP: Point = Point::new(2, 2);

/// One desktop gesture, reporting the cells it changed into a damage sink.
/// The lifetime is spelled because each gesture borrows the layout it acts on.
type Gesture<'a> = dyn Fn(&mut Desktop<TreeSource>, &mut Region) + 'a;

/// The session picker over the fixture tree.
type TestPicker = SessionPicker<TreeSource, fn() -> TreeSource>;

/// `desktop` with its backdrop set to the flat colour `rgb`.
fn with_backdrop(desktop: &mut Desktop<TreeSource>, rgb: Rgb) {
    let base = desktop.settings().clone();
    let _ = desktop.apply_settings(DesktopSettings {
        backdrop: Backdrop::Colour(rgb),
        ..base
    });
}

/// The instant every test that is not about the crossfade itself installs a
/// wallpaper at.
const WALLPAPER_AT_NS: u64 = 4_000_000_000;

/// How long the desktop's own theme gives a backdrop change, in nanoseconds:
/// read from the theme so a retimed dissolve cannot leave a test measuring a
/// frame part-way through one.
fn backdrop_span_ns(shell: &DesktopShell) -> u64 {
    u64::from(
        shell
            .session()
            .active_theme()
            .motion()
            .duration(tairix_theme::MotionInteraction::BackdropChange),
    ) * 1_000_000
}

/// Install `paper` as the desktop's ground over `backdrop` and let the
/// crossfade arrive, so what follows measures the ground itself rather than a
/// frame part-way through the dissolve.
fn install_wallpaper(
    (shell, comp): (&mut DesktopShell, &mut Compositor),
    backdrop: Backdrop,
    paper: Option<tairix_wm::Surface>,
) {
    shell.set_wallpaper(paper.map(Paper::new), backdrop, WALLPAPER_AT_NS);
    let span = backdrop_span_ns(shell);
    shell.advance_backdrop(comp, WALLPAPER_AT_NS + span);
}

/// The composited pixel at (`x`, `y`) as its four raw frame bytes.
fn frame_pixel(comp: &Compositor, x: usize, y: usize) -> [u8; 4] {
    let start = y * FRAME_STRIDE + x * 4;
    let bytes = comp
        .frame()
        .get(start..start.saturating_add(4))
        .expect("a pixel inside the frame");
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

/// Whether any composited pixel inside `area` differs from `colour`.
fn any_pixel_differs(comp: &Compositor, area: Rect, colour: [u8; 4]) -> bool {
    let left = usize::try_from(area.left().max(0)).unwrap_or(0);
    let top = usize::try_from(area.top().max(0)).unwrap_or(0);
    let right = usize::try_from(area.right().max(0)).unwrap_or(0);
    let bottom = usize::try_from(area.bottom().max(0)).unwrap_or(0);
    for y in top..bottom {
        for x in left..right {
            if frame_pixel(comp, x, y) != colour {
                return true;
            }
        }
    }
    false
}

/// Text drawn provisionally landing owes the desktop layer its icons' cells
/// — the only text it draws — and never the ground between them. Repainting
/// the layer whole recomposed the screen for every landing, and every frost
/// above it, so a readout's first figures cost a screen.
#[test]
fn landing_text_repaints_the_icons_and_never_the_ground() {
    let (mut shell, mut comp) = headless_desktop();
    let mut desktop = pinboard_desktop();
    with_backdrop(&mut desktop, Rgb::new(10, 20, 30));
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    let whole: Vec<u8> = comp.frame().to_vec();

    shell.present_desktop_text(&mut comp, &desktop);
    let composed = comp.composite();
    let layout = shell.desktop_layout(&comp, &desktop);
    assert!(!composed.is_empty(), "the names are drawn again");
    let mut outside = composed;
    for index in 0..2 {
        outside.subtract(layout.shown_rect(0, index).expect("a shown icon"));
    }
    assert!(
        outside.is_empty(),
        "{:?} lies outside the icons' cells",
        outside.rects()
    );
    assert_eq!(
        comp.frame(),
        whole.as_slice(),
        "and the cells repainted alone land what the whole layer laid"
    );

    let mut bare = Desktop::new(
        TreeSource {
            dirs: alloc::collections::BTreeMap::new(),
        },
        Vec::new(),
    );
    bare.relist();
    shell.present_desktop(&mut comp, &bare);
    comp.composite();
    shell.present_desktop_text(&mut comp, &bare);
    assert!(
        comp.composite().is_empty(),
        "a desktop showing no icon draws no text to redraw"
    );
}

#[test]
fn the_desktop_layer_paints_the_backdrop_colour_the_settings_name_under_the_icons() {
    let (mut shell, mut comp) = headless_desktop();
    let mut desktop = pinboard_desktop();
    with_backdrop(&mut desktop, Rgb::new(10, 20, 30));

    shell.present_desktop(&mut comp, &desktop);
    comp.composite();

    let (x, y) = CLEAR_OF_EVERYTHING;
    let empty = frame_pixel(&comp, x, y);
    assert_eq!(empty[3], 255, "the desktop layer is opaque");
    assert!(
        empty.contains(&10) && empty.contains(&20) && empty.contains(&30),
        "the layer shows the colour the settings name, got {empty:?}"
    );

    let layout = shell.desktop_layout(&comp, &desktop);
    let cell = layout.shown_rect(0, 0).expect("a shown icon");
    assert!(
        any_pixel_differs(&comp, cell, empty),
        "the icons are drawn over the backdrop"
    );
}

#[test]
fn the_desktop_layer_paints_the_wallpaper_when_one_is_set() {
    let (mut shell, mut comp) = headless_desktop();
    let mut desktop = pinboard_desktop();
    with_backdrop(&mut desktop, Rgb::new(10, 20, 30));
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    let (x, y) = CLEAR_OF_EVERYTHING;
    let without = frame_pixel(&comp, x, y);

    let mut paper = Surface::new(640, 480).expect("a screen-sized wallpaper");
    paper.fill_rect(0, 0, 640, 480, Color::rgb(200, 100, 50));
    install_wallpaper(
        (&mut shell, &mut comp),
        desktop.settings().backdrop,
        Some(paper),
    );
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();

    let with = frame_pixel(&comp, x, y);
    assert_ne!(
        with, without,
        "the wallpaper is the layer's base, not the backdrop colour"
    );
    assert!(
        with.contains(&200) && with.contains(&100) && with.contains(&50),
        "the layer shows the wallpaper's own pixels, got {with:?}"
    );
    let layout = shell.desktop_layout(&comp, &desktop);
    let cell = layout.shown_rect(0, 0).expect("a shown icon");
    assert!(
        any_pixel_differs(&comp, cell, with),
        "the icons are drawn over the wallpaper"
    );

    install_wallpaper((&mut shell, &mut comp), desktop.settings().backdrop, None);
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    assert_eq!(
        frame_pixel(&comp, x, y),
        without,
        "taking the wallpaper away brings the backdrop colour back"
    );
}

/// A wallpaper arriving over the plain backdrop colour dissolves into it: the
/// frame at the instant it is installed still shows the colour, a frame
/// part-way through is the mix of the two, and the picture only stands alone
/// once the fade has arrived.
///
/// The whole screen changing between two frames is the one change on a desktop
/// nobody can miss, which is why the login wallpaper fades up rather than
/// appearing the moment the worker hands it over.
#[test]
fn a_wallpaper_arriving_over_the_backdrop_colour_fades_up_into_it() {
    let (mut shell, mut comp) = headless_desktop();
    let mut desktop = pinboard_desktop();
    with_backdrop(&mut desktop, Rgb::new(10, 20, 30));
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    let (x, y) = CLEAR_OF_EVERYTHING;
    let colour_alone = frame_pixel(&comp, x, y);

    let mut paper = Surface::new(640, 480).expect("a screen-sized wallpaper");
    paper.fill_rect(0, 0, 640, 480, Color::rgb(200, 100, 50));
    shell.set_wallpaper(
        Some(Paper::new(paper)),
        desktop.settings().backdrop,
        WALLPAPER_AT_NS,
    );
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    assert_eq!(
        frame_pixel(&comp, x, y),
        colour_alone,
        "the picture is invisible at the instant it is installed, so nothing jumps"
    );

    let span = backdrop_span_ns(&shell);
    assert!(shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span / 2));
    comp.composite();
    let midway = frame_pixel(&comp, x, y);
    for channel in 0..3 {
        let (from, to) = (colour_alone[channel], [200, 100, 50][channel]);
        let between = midway[channel] > from.min(to) && midway[channel] < from.max(to);
        assert!(
            between,
            "channel {channel} reads {} part-way from {from} to {to}",
            midway[channel]
        );
    }

    assert!(shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span));
    comp.composite();
    let arrived = frame_pixel(&comp, x, y);
    assert!(
        arrived.contains(&200) && arrived.contains(&100) && arrived.contains(&50),
        "the picture stands alone once the fade has arrived, got {arrived:?}"
    );
    assert!(shell.backdrop_settled(), "and nothing more is owed");
}

/// One wallpaper replacing another crossfades: a frame part-way through is the
/// mix of the two pictures, and neither is what is on screen on its own.
///
/// Including in the margins of the outgoing picture, where the ground being
/// left was the backdrop colour.
#[test]
fn one_wallpaper_replacing_another_crossfades_margins_and_all() {
    let (mut shell, mut comp) = headless_desktop();
    let mut desktop = pinboard_desktop();
    with_backdrop(&mut desktop, Rgb::new(10, 20, 30));

    // The outgoing picture is pillarboxed: it covers the screen as far as the
    // column below and leaves the backdrop colour showing beyond it, which is
    // where the margin is sampled.
    let mut leaving = Surface::new(640, 480).expect("a screen-sized wallpaper");
    leaving.fill_rect(0, 0, 500, 480, Color::rgb(200, 0, 0));
    install_wallpaper(
        (&mut shell, &mut comp),
        desktop.settings().backdrop,
        Some(leaving),
    );
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    let (x, y) = CLEAR_OF_EVERYTHING;
    let margin_before = frame_pixel(&comp, x, y);
    assert!(
        margin_before.contains(&10) && margin_before.contains(&20) && margin_before.contains(&30),
        "the margin starts on the backdrop colour, got {margin_before:?}"
    );

    // The arriving one covers the whole screen, so both the picture and its
    // margins have somewhere to dissolve to.
    let mut arriving = Surface::new(640, 480).expect("a screen-sized wallpaper");
    arriving.fill_rect(0, 0, 640, 480, Color::rgb(0, 0, 200));
    shell.set_wallpaper(
        Some(Paper::new(arriving)),
        desktop.settings().backdrop,
        WALLPAPER_AT_NS,
    );
    shell.present_desktop(&mut comp, &desktop);
    let span = backdrop_span_ns(&shell);
    shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span / 2);
    comp.composite();

    let covered = frame_pixel(&comp, 300, 200);
    assert!(
        covered[0] > 0 && covered[2] > 0,
        "where both pictures reach is the mix of the two, got {covered:?}"
    );
    let margin = frame_pixel(&comp, x, y);
    assert!(
        margin[2] > margin_before[2] && margin[2] < 200,
        "the margin dissolves from the colour to the arriving picture, got {margin:?}"
    );

    shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span);
    comp.composite();
    let arrived = frame_pixel(&comp, x, y);
    assert!(
        arrived[2] > 190 && arrived[0] < 10,
        "the arriving picture stands alone everywhere, got {arrived:?}"
    );
}

/// A desktop showing a flat blue ground.
fn blue_desktop() -> (DesktopShell, Compositor, Desktop<TreeSource>) {
    let (mut shell, mut comp) = headless_desktop();
    let mut desktop = pinboard_desktop();
    with_backdrop(&mut desktop, Rgb::new(0, 0, 200));
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    (shell, comp, desktop)
}

/// Give it a flat red wallpaper, so a step's mix can be told from either ground.
fn install_red_paper(shell: &mut DesktopShell, desktop: &Desktop<TreeSource>) {
    let paper = Paper::new(red_picture(640, 480));
    shell.set_wallpaper(Some(paper), desktop.settings().backdrop, WALLPAPER_AT_NS);
}

fn red_picture(width: u32, height: u32) -> Surface {
    let mut picture = Surface::new(width, height).expect("a wallpaper");
    picture.fill(Color::rgb(200, 0, 0));
    picture
}

/// The red wallpaper without the layer it would bring, as from a preparer that had no
/// room to lay one.
fn red_paper_alone(width: u32, height: u32) -> Paper {
    let picture = red_picture(width, height);
    tairix_fuzzseed::meter::refusing_above(1024, || Paper::new(picture))
}

/// A desktop with a band being dragged from its ground over an icon, whose blue it
/// leaves for `paper`; `seen` is whether anybody saw the blue.
fn arriving_over_icons(paper: Paper, seen: bool) -> (DesktopShell, Compositor) {
    let (mut shell, mut comp, mut desktop) = blue_desktop();
    let layout = shell.desktop_layout(&comp, &desktop);
    let (scale, theme) = (comp.scale(), shell.session().active_theme().clone());
    let modifiers = tairix_input::Modifiers::default();
    let mut cells = Region::new();
    let ground = Point::new(500, 300);
    desktop.press(
        ground, modifiers, &layout, scale, &theme, 0, None, &mut cells,
    );
    desktop.follow_press(
        centre_of(&layout, 1),
        true,
        &layout,
        scale,
        &theme,
        &mut cells,
    );
    assert!(desktop.band().is_some() && desktop.selected() == Some(1));
    shell.present_desktop_area(&mut comp, &desktop, &cells);
    comp.composite();
    shell.set_wallpaper(Some(paper), desktop.settings().backdrop, WALLPAPER_AT_NS);
    if !seen {
        shell.settle_backdrop();
    }
    shell.present_desktop(&mut comp, &desktop);
    (shell, comp)
}

/// A wallpaper that brings its layer shows, at every step and whether or not it
/// dissolves in, exactly what one the desktop laid itself would.
#[test]
fn a_layer_the_wallpaper_brought_shows_what_one_laid_here_would() {
    for seen in [true, false] {
        for (width, height) in [(640, 480), (320, 200), (700, 500)] {
            let [brought, laid_here] = [
                Paper::new(red_picture(width, height)),
                red_paper_alone(width, height),
            ]
            .map(|paper| {
                let (mut shell, mut comp) = arriving_over_icons(paper, seen);
                let span = backdrop_span_ns(&shell);
                [0, 1, 2, 3, 4].map(|quarters| {
                    shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span * quarters / 4);
                    comp.composite();
                    comp.frame().to_vec()
                })
            });
            for (step, (left, right)) in brought.iter().zip(&laid_here).enumerate() {
                assert!(
                    left == right,
                    "{width}x{height}, seen {seen}: step {step} differs"
                );
            }
        }
    }
}

/// The loop lays no screenful for a wallpaper that brings its layer: it dissolves in, or
/// is there, with no room for one.
///
/// Regression: a wallpaper landing in a login's fade held one frame up for five frames'
/// time while a screen-sized layer was made, filled, and copied into.
#[test]
fn a_wallpaper_that_brings_its_layer_needs_no_other() {
    let paper = Paper::new(red_picture(640, 480));
    let (mut shell, mut comp, desktop) = blue_desktop();
    shell.set_wallpaper(Some(paper), desktop.settings().backdrop, WALLPAPER_AT_NS);
    tairix_fuzzseed::meter::refusing_above(640 * 480, || {
        shell.present_desktop(&mut comp, &desktop);
    });
    assert!(!shell.backdrop_settled(), "it dissolves in");
    let span = backdrop_span_ns(&shell);
    shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span / 2);
    comp.composite();
    let (x, y) = CLEAR_OF_EVERYTHING;
    let [red, _, blue, _] = frame_pixel(&comp, x, y);
    assert!(red > 0 && blue > 0, "the mix, got {red} {blue}");
}

/// A layer a wallpaper brought goes with it: one replaced before the desktop was painted
/// over it is never shown.
#[test]
fn a_layer_goes_with_the_wallpaper_that_brought_it() {
    let (mut shell, mut comp, desktop) = blue_desktop();
    install_red_paper(&mut shell, &desktop);
    install_wallpaper((&mut shell, &mut comp), desktop.settings().backdrop, None);
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    let (x, y) = CLEAR_OF_EVERYTHING;
    assert_eq!(frame_pixel(&comp, x, y)[..3], [0, 0, 200]);
}

/// The two with the desktop painted over the red, so it is dissolving.
fn dissolving_desktop() -> (DesktopShell, Compositor, Desktop<TreeSource>) {
    let (mut shell, mut comp, desktop) = blue_desktop();
    install_red_paper(&mut shell, &desktop);
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    (shell, comp, desktop)
}

/// A wallpaper ready before the screen has shown anything is simply there: it has no
/// ground anyone saw to dissolve from.
#[test]
fn a_wallpaper_up_before_the_screen_is_seen_does_not_dissolve_in() {
    let (mut shell, mut comp, desktop) = blue_desktop();
    install_red_paper(&mut shell, &desktop);
    shell.settle_backdrop();
    assert!(shell.backdrop_settled());
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    let at = CLEAR_OF_EVERYTHING;
    let [red, _, blue, _] = frame_pixel(&comp, at.0, at.1);
    assert!(
        red > 190 && blue < 10,
        "the picture alone, got {red} {blue}"
    );
    assert!(!shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + 1));
}

/// A step paints neither layer: what the desktop would now draw differently is not on
/// screen until it is asked to draw.
///
/// Regression: each step filled, blended and drew the whole desktop again on one core.
#[test]
fn a_step_of_the_dissolve_paints_nothing() {
    let (mut shell, mut comp, mut desktop) = dissolving_desktop();
    let at = CLEAR_OF_EVERYTHING;
    with_backdrop(&mut desktop, Rgb::new(0, 250, 0));
    let span = backdrop_span_ns(&shell);
    for quarter in 1..=3 {
        assert!(shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span * quarter / 4));
        comp.composite();
        let [red, green, blue, _] = frame_pixel(&comp, at.0, at.1);
        assert_eq!(green, 0, "the new colour is not drawn by a step");
        assert!(
            red > 0 && blue > 0,
            "the mix of the two grounds, got {red} {blue}"
        );
    }
    assert_eq!(comp.composite().rects(), [], "and nothing more is owed");
}

/// An icon repainted part-way through is repainted on both layers, so the ground in its
/// cell goes on dissolving with the ground around it.
#[test]
fn a_cell_repainted_part_way_goes_on_dissolving_with_its_neighbours() {
    let (mut shell, mut comp, desktop) = dissolving_desktop();
    let layout = shell.desktop_layout(&comp, &desktop);
    let cell = layout.shown_rect(0, 1).expect("a shown icon");
    let corner = |rect: Rect| {
        let at = |v: i32| usize::try_from(v).expect("on screen");
        (at(rect.left()), at(rect.top()))
    };
    let (inside, (x, y)) = (corner(cell), CLEAR_OF_EVERYTHING);
    let span = backdrop_span_ns(&shell);
    for quarter in 1..=4 {
        shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span * quarter / 4);
        comp.composite();
        shell.present_desktop_area(&mut comp, &desktop, &Region::from(cell));
        assert_eq!(comp.composite().rects(), [cell], "the cell alone");
        let (cell_shows, beside) = (
            frame_pixel(&comp, inside.0, inside.1),
            frame_pixel(&comp, x, y),
        );
        for channel in 0..3 {
            assert!(
                cell_shows[channel].abs_diff(beside[channel]) <= 1,
                "{quarter} quarters through the cell shows {cell_shows:?} by {beside:?}"
            );
        }
    }
}

/// Press the desktop's second icon and repaint the cells that changed.
fn select_an_icon(
    (shell, comp): (&mut DesktopShell, &mut Compositor),
    desktop: &mut Desktop<TreeSource>,
) {
    let layout = shell.desktop_layout(comp, desktop);
    let (scale, theme) = (comp.scale(), shell.session().active_theme().clone());
    let mut cells = Region::new();
    desktop.press(
        centre_of(&layout, 1),
        tairix_input::Modifiers::default(),
        &layout,
        scale,
        &theme,
        0,
        Some(&[]),
        &mut cells,
    );
    assert_eq!(desktop.selected(), Some(1));
    shell.present_desktop_area(comp, desktop, &cells);
}

/// An icon selected part-way through a dissolve is drawn selected on both layers, so
/// every step from there shows what it would have, had it been selected all along.
#[test]
fn an_icon_selected_part_way_shows_as_if_it_had_been_all_along() {
    let quarter = |shell: &DesktopShell, quarters: u64| {
        WALLPAPER_AT_NS + backdrop_span_ns(shell) * quarters / 4
    };
    let [all_along, part_way] = [true, false].map(|from_the_start| {
        let (mut shell, mut comp, mut desktop) = blue_desktop();
        if from_the_start {
            select_an_icon((&mut shell, &mut comp), &mut desktop);
        }
        install_red_paper(&mut shell, &desktop);
        shell.present_desktop(&mut comp, &desktop);
        shell.advance_backdrop(&mut comp, quarter(&shell, 1));
        comp.composite();
        if !from_the_start {
            select_an_icon((&mut shell, &mut comp), &mut desktop);
        }
        [1, 2, 3, 4].map(|quarters| {
            shell.advance_backdrop(&mut comp, quarter(&shell, quarters));
            comp.composite();
            comp.frame().to_vec()
        })
    });
    for (step, (left, right)) in all_along.iter().zip(part_way.iter()).enumerate() {
        assert!(left == right, "step {step} differs");
    }
}

/// A dissolve the desktop is first painted for part-way through its span comes in at the
/// strength it has reached, rather than showing the ground being left once more.
#[test]
fn a_dissolve_first_painted_part_way_comes_in_at_its_strength() {
    let (mut shell, mut comp, desktop) = blue_desktop();
    install_red_paper(&mut shell, &desktop);
    let span = backdrop_span_ns(&shell);
    shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span / 2);

    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    let (x, y) = CLEAR_OF_EVERYTHING;
    let [red, _, blue, _] = frame_pixel(&comp, x, y);
    assert!(red > 0 && blue > 0, "the mix, got {red} {blue}");
}

/// A desktop the heap gives no second layer takes the wallpaper at once, whole, and
/// owes no step.
#[test]
fn a_wallpaper_there_is_no_room_to_dissolve_in_is_simply_there() {
    let (mut shell, mut comp, desktop) = blue_desktop();
    let alone = red_paper_alone(640, 480);
    shell.set_wallpaper(Some(alone), desktop.settings().backdrop, WALLPAPER_AT_NS);
    let cell = Region::from(Rect::new(0, 0, 8, 8));
    tairix_fuzzseed::meter::refusing_above(640 * 480, || {
        shell.present_desktop_area(&mut comp, &desktop, &cell);
    });
    assert!(shell.backdrop_settled());
    comp.composite();
    let (x, y) = CLEAR_OF_EVERYTHING;
    assert_eq!(frame_pixel(&comp, x, y)[..3], [200, 0, 0]);
    let span = backdrop_span_ns(&shell);
    assert!(!shell.advance_backdrop(&mut comp, WALLPAPER_AT_NS + span / 2));
}

/// A wallpaper that does not cover the screen — a centred or letterboxed
/// picture, delivered as a screen-sized surface with transparent margins —
/// shows the backdrop colour the settings name in the margins it leaves.
///
/// The layer is painted into the same buffer every frame, so a margin that
/// took no paint would keep whatever the previous frame drew there: an icon
/// that has since moved, or nothing at all.
#[test]
fn a_wallpaper_that_does_not_cover_the_screen_shows_the_backdrop_in_its_margins() {
    let (mut shell, mut comp) = headless_desktop();
    let mut desktop = pinboard_desktop();
    with_backdrop(&mut desktop, Rgb::new(10, 20, 30));

    // The sandbox draws an under-sized placement into a screen-sized canvas
    // and leaves every pixel outside it fully transparent.
    let mut paper = Surface::new(640, 480).expect("a screen-sized wallpaper");
    paper.fill_rect(220, 140, 200, 200, Color::rgb(200, 100, 50));
    install_wallpaper(
        (&mut shell, &mut comp),
        desktop.settings().backdrop,
        Some(paper),
    );
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();

    let inside = frame_pixel(&comp, 300, 200);
    assert!(
        inside.contains(&200) && inside.contains(&100) && inside.contains(&50),
        "the picture itself is drawn, got {inside:?}"
    );
    let (x, y) = CLEAR_OF_EVERYTHING;
    let margin = frame_pixel(&comp, x, y);
    assert_eq!(margin[3], 255, "the layer is opaque everywhere");
    assert!(
        margin.contains(&10) && margin.contains(&20) && margin.contains(&30),
        "the margin shows the chosen backdrop, not the root fill, got {margin:?}"
    );
}

/// A window over the desktop, translucent and backdrop-blurred: a terminal on
/// frosted glass, which is what makes a needless desktop repaint expensive.
fn frosted_window(shell: &mut DesktopShell, comp: &mut Compositor) -> WindowId {
    let window = shell
        .open_window(comp, Point::new(200, 60), app_surface(), "Terminal")
        .expect("opens");
    assert!(comp.set_opacity(window, 128));
    assert!(comp.set_backdrop_blur(window, 8));
    window
}

/// Clicking between a window and the wallpaper moves the keyboard, which
/// moves the desktop's Focus Ring — one icon's worth of pixels.
///
/// It must cost that. The desktop is the bottom layer, so repainting it whole
/// marks the whole screen: every window above it recomposites and every
/// frosted backdrop over it is thrown away and blurred again. On a 1080p
/// screen that is most of a megapixel of blur per click, which is felt as the
/// pointer freezing.
#[test]
fn moving_focus_between_a_window_and_the_desktop_repaints_one_icon() {
    let (mut shell, mut comp) = headless_desktop();
    let mut desktop = pinboard_desktop();
    with_backdrop(&mut desktop, Rgb::new(10, 20, 30));
    let window = frosted_window(&mut shell, &mut comp);
    shell.present_desktop(&mut comp, &desktop);
    let layout = shell.desktop_layout(&comp, &desktop);
    let cell = layout.shown_rect(0, 1).expect("a shown icon");

    // An icon is selected and the desktop holds the keyboard, exactly as it
    // does before the user clicks into the terminal.
    let mut damage = Region::new();
    let (scale, theme) = (comp.scale(), shell.session().active_theme().clone());
    desktop.press(
        centre_of(&layout, 1),
        tairix_input::Modifiers::default(),
        &layout,
        scale,
        &theme,
        0,
        Some(&[]),
        &mut damage,
    );
    shell.present_desktop_area(&mut comp, &desktop, &damage);
    comp.composite();
    assert!(!comp.has_damage(), "the opening frames have been drained");
    assert_eq!(desktop.selected(), Some(1));

    // The click into the terminal: the window takes the keyboard, so the ring
    // leaves the selected icon.
    damage.clear();
    desktop.set_focused(false, &layout, &mut damage);
    assert_eq!(damage.rects(), [cell], "the ring's own cell, nothing more");
    shell.present_desktop_area(&mut comp, &desktop, &damage);
    let composed = comp.composite();
    assert_eq!(composed.rects(), [cell], "the frame recomposed one cell");
    assert_eq!(
        comp.frame_stats().blur_px,
        0,
        "the window's frosted backdrop was kept, not blurred again"
    );
    assert!(
        comp.frame_stats().damaged_px < 640 * 480 / 10,
        "a focus click must not cost a screen, got {}",
        comp.frame_stats().damaged_px
    );

    // And the click back onto the wallpaper, which brings the ring back.
    damage.clear();
    desktop.set_focused(true, &layout, &mut damage);
    assert_eq!(damage.rects(), [cell]);
    shell.present_desktop_area(&mut comp, &desktop, &damage);
    comp.composite();
    assert_eq!(comp.frame_stats().blur_px, 0, "still no re-blur");

    // With nothing selected there is no ring to move, so the same click
    // changes no pixel at all and asks for no frame.
    damage.clear();
    desktop.press(
        EMPTY_BACKDROP,
        tairix_input::Modifiers::default(),
        &layout,
        scale,
        &theme,
        1,
        Some(&[]),
        &mut damage,
    );
    shell.present_desktop_area(&mut comp, &desktop, &damage);
    comp.composite();
    assert_eq!(desktop.selected(), None);
    damage.clear();
    desktop.set_focused(false, &layout, &mut damage);
    assert!(damage.is_empty(), "no selection, no ring, no repaint");
    shell.present_desktop_area(&mut comp, &desktop, &damage);
    assert!(!comp.has_damage(), "and no frame to compose");
    assert_eq!(comp.window(window).map(Window::opacity), Some(128));
}

/// Icon artwork arriving from the decode desk repaints the icons, not the
/// ground they sit on.
///
/// The reported defect: every delivered batch repainted the desktop layer
/// whole, so a 48-pixel picture landing recomposited the screen and
/// re-blurred every frosted surface over it — one screenful of work per
/// batch, and during bring-up there are many. Only a tile's own pixels can
/// change when a decode lands; the backdrop and the wallpaper cannot.
#[test]
fn arriving_icon_artwork_repaints_the_cells_and_not_the_ground() {
    let (mut shell, mut comp) = headless_desktop();
    let desk = deferred_artwork(&mut shell);
    let desktop = pinboard_desktop();
    let window = frosted_window(&mut shell, &mut comp);
    shell.present_desktop(&mut comp, &desktop);
    comp.composite();
    assert!(!comp.has_damage(), "the opening frames have been drained");

    let layout = shell.desktop_layout(&comp, &desktop);
    let mut icons = tairix_controls::damage::sink();
    shell.mark_desktop_artwork(&comp, &desktop, &land(&desk, |_| true), &mut icons);
    assert!(!icons.is_empty(), "the fixture column shows icons");
    let cells = icons.bounds();

    shell.present_desktop_area(&mut comp, &desktop, &icons);
    let composed = comp.composite();
    assert!(
        layout
            .shown_rect(0, 0)
            .is_some_and(|cell| cells.intersection(&cell) == cell),
        "every shown cell is inside what the artwork repaints"
    );
    assert!(
        comp.frame_stats().damaged_px < 640 * 480 / 4,
        "a landed decode must not cost a screen, got {}",
        comp.frame_stats().damaged_px
    );
    assert!(
        composed.bounds().intersection(&Rect::new(0, 0, 640, 480)) != Rect::new(0, 0, 640, 480),
        "the ground outside the column is left alone"
    );
    assert_eq!(comp.window(window).map(Window::opacity), Some(128));
}

/// A landed decode repaints the icons that draw through it and no others.
///
/// Marking every shown icon for any batch repainted the whole column each time
/// one landed, and a desktop filling at bring-up receives a batch per picture.
#[test]
fn arriving_icon_artwork_repaints_only_the_icons_it_pictures() {
    let (mut shell, mut comp) = headless_desktop();
    let desk = deferred_artwork(&mut shell);
    let desktop = pinboard_desktop();
    shell.present_desktop(&mut comp, &desktop);
    let kind_of = |index: usize| tairix_browse::icon_for_entry(&desktop.entries()[index], &[]);
    let folder = kind_of(0);
    assert_ne!(
        folder,
        kind_of(1),
        "the fixture's two icons draw different pictures"
    );

    let pictures_the_folder = |job: &ArtworkJob| matches!(&job.key, ArtworkKey::Raster(kind) | ArtworkKey::Vector(kind) if *kind == folder);
    let landed = land(&desk, pictures_the_folder);
    assert!(!landed.is_empty(), "the folder's picture was asked for");

    let layout = shell.desktop_layout(&comp, &desktop);
    let mut cells = tairix_controls::damage::sink();
    shell.mark_desktop_artwork(&comp, &desktop, &landed, &mut cells);
    let cell = |index| layout.shown_rect(0, index).expect("a shown icon");
    assert_eq!(
        cells.bounds().intersection(&cell(0)),
        cell(0),
        "the folder repaints"
    );
    assert!(
        cells.bounds().intersection(&cell(1)).is_empty(),
        "the file's picture did not move"
    );
}

/// A desktop folder with nothing in it has no icon to redraw, so a landed
/// decode costs no frame at all rather than a screenful.
#[test]
fn arriving_artwork_over_an_empty_column_repaints_nothing() {
    let (shell, comp) = headless_desktop();
    let desktop: Desktop<TreeSource> = Desktop::new(TreeSource::fixture(), Vec::new());
    let desk = RefCell::new(ArtworkDesk::new(DESK_KEYS));
    desk.borrow_mut()
        .want(&ArtworkKey::Raster(IconKind::Folder), 48);
    let landed = land(&desk, |_| true);
    assert!(!landed.is_empty(), "a decode landed");
    let mut icons = tairix_controls::damage::sink();
    shell.mark_desktop_artwork(&comp, &desktop, &landed, &mut icons);
    assert!(icons.is_empty(), "no icons, no cells, no repaint");
}

/// A desktop folder tree whose cues are answered through a probe desk the test
/// delivers to, standing in for the session's listing worker.
struct CuedTree {
    tree: TreeSource,
    probes: Rc<RefCell<tairix_browse::Probes>>,
}

impl DirectorySource for CuedTree {
    fn list(&mut self, components: &[String]) -> Result<Listing, Errno> {
        self.tree.list(components)
    }

    fn has_children(&mut self, components: &[String]) -> Result<tairix_browse::Probe, Errno> {
        self.probes.borrow_mut().ask(components).0
    }
}

/// A desktop of `Docs/` (holding a text file), `Empty/` and `readme.md`, with
/// the probe desk its cues are answered through.
fn cued_desktop() -> (Desktop<CuedTree>, Rc<RefCell<tairix_browse::Probes>>) {
    let mut tree = TreeSource::fixture();
    tree.dirs.insert(
        String::new(),
        vec![
            Entry::directory("Docs"),
            Entry::directory("Empty"),
            Entry::file("readme.md"),
        ],
    );
    tree.dirs.insert(String::from("Empty"), Vec::new());
    let probes = Rc::new(RefCell::new(tairix_browse::Probes::new()));
    let source = CuedTree {
        tree,
        probes: Rc::clone(&probes),
    };
    let mut desktop = Desktop::new(source, Vec::new());
    desktop.relist();
    (desktop, probes)
}

/// The sample the fixture's occupied folder is answered with.
fn docs_sample() -> tairix_icon::FolderSample {
    tairix_icon::FolderSample::new([tairix_icon::SampleCard::Kind(IconKind::Text)])
}

/// Answer every folder `probes` was asked about: `Docs` holds text, anything
/// else is empty.
fn answer_cues(probes: &RefCell<tairix_browse::Probes>) {
    let mut probes = probes.borrow_mut();
    let batch = probes
        .next_batch()
        .expect("the shown folders were asked about");
    let answers = batch
        .into_iter()
        .map(|folder| {
            let answer = if folder == ["Docs"] {
                tairix_browse::Probe::Holds(docs_sample())
            } else {
                tairix_browse::Probe::Empty
            };
            (folder, Ok(answer))
        })
        .collect();
    assert!(probes.deliver(answers));
    assert!(probes.take_landed());
}

/// The index of the icon named `name`.
fn icon_named<S: DirectorySource>(desktop: &Desktop<S>, name: &str) -> usize {
    desktop
        .entries()
        .iter()
        .position(|entry| entry.name() == name)
        .expect("listed")
}

/// A desktop folder's cue is asked for without a read on the loop, and lands
/// as the one cell whose picture it changes: the empty folder draws the plain
/// folder it already drew, so it costs no repaint.
#[test]
fn a_landed_folder_cue_repaints_only_the_icon_it_changes() {
    let (shell, comp) = headless_desktop();
    let (mut desktop, probes) = cued_desktop();
    let layout = shell.desktop_layout(&comp, &desktop);

    let mut cells = tairix_controls::damage::sink();
    desktop.resolve_occupancy(&layout, &mut cells);
    assert!(
        cells.is_empty(),
        "an ask draws nothing until its answer lands"
    );

    answer_cues(&probes);
    desktop.resolve_occupancy(&layout, &mut cells);
    let (docs, empty) = (icon_named(&desktop, "Docs"), icon_named(&desktop, "Empty"));
    let cell = |index| layout.shown_rect(0, index).expect("a shown icon");
    assert_eq!(
        cells.bounds(),
        cell(docs),
        "only the occupied folder repaints"
    );
    assert_eq!(
        tairix_browse::icon_for_entry(&desktop.entries()[docs], &[]),
        IconKind::FolderFilled
    );
    assert_eq!(
        desktop.entries()[empty].occupancy(),
        &tairix_browse::Occupancy::Empty,
        "the empty folder is answered too"
    );

    let mut again = tairix_controls::damage::sink();
    desktop.resolve_occupancy(&layout, &mut again);
    assert!(again.is_empty(), "nothing is left to draw");
    assert_eq!(
        probes.borrow_mut().next_batch(),
        None,
        "and nothing is asked twice"
    );
}

/// An occupied desktop folder is drawn as the picture of what it holds,
/// asked for by its sample, as the file manager's grid draws it.
#[test]
fn an_occupied_desktop_folder_asks_for_the_picture_of_its_contents() {
    let (mut shell, mut comp) = headless_desktop();
    let artwork = deferred_artwork(&mut shell);
    let (mut desktop, probes) = cued_desktop();
    let layout = shell.desktop_layout(&comp, &desktop);
    desktop.resolve_occupancy(&layout, &mut tairix_controls::damage::sink());
    answer_cues(&probes);
    desktop.resolve_occupancy(&layout, &mut tairix_controls::damage::sink());
    shell.present_desktop(&mut comp, &desktop);

    let mut asked = Vec::new();
    while let Some(job) = artwork.borrow_mut().next_job() {
        asked.push(job.key);
    }
    assert!(
        asked.contains(&ArtworkKey::Folder(docs_sample())),
        "the occupied folder asks for its composite: {asked:?}"
    );
}

/// Asking for every icon the desktop shows before a sweep keeps the
/// thumbnails still on screen and withdraws the one whose file has left it.
#[test]
fn a_sweep_after_asking_for_the_shown_icons_withdraws_only_what_left_the_desktop() {
    let (mut shell, mut comp) = headless_desktop();
    let artwork = deferred_artwork(&mut shell);
    let written = tairix_abi::time::Time64::from_secs(1_700_000_000);
    let picture = |name: &str, node: u64| {
        Entry::new(name, tairix_browse::EntryKind::File, 640, written).with_id(tairix_abi::FileId {
            volume: [7; 16],
            node,
        })
    };
    let tree = Rc::new(RefCell::new(TreeSource::fixture()));
    tree.borrow_mut().dirs.insert(
        String::new(),
        vec![picture("kept.png", 1), picture("gone.png", 2)],
    );
    let mut desktop = Desktop::new(SharedTree(Rc::clone(&tree)), Vec::new());
    desktop.relist();
    shell.present_desktop(&mut comp, &desktop);
    artwork.borrow_mut().sweep_thumbnails();

    tree.borrow_mut()
        .dirs
        .insert(String::new(), vec![picture("kept.png", 1)]);
    desktop.relist();
    shell.want_desktop_artwork(&comp, &desktop);
    let mut desk = artwork.borrow_mut();
    desk.sweep_thumbnails();
    while desk.next_job().is_some() {}
    let mut thumbnails = Vec::new();
    while let Some(job) = desk.next_thumbnail() {
        thumbnails.push(job.key);
    }
    assert_eq!(thumbnails.len(), 1, "{thumbnails:?}");
    assert!(
        matches!(&thumbnails[0], ArtworkKey::Thumbnail(t) if t.path == "/kept.png"),
        "{thumbnails:?}"
    );
}

/// A picture file on the desktop asks for its own content under the file,
/// path, size and time its listing reports, behind every icon decode.
#[test]
fn a_desktop_picture_file_asks_for_its_own_content_after_the_icons() {
    let (mut shell, mut comp) = headless_desktop();
    let artwork = deferred_artwork(&mut shell);
    let written = tairix_abi::time::Time64::from_secs(1_700_000_000);
    let id = tairix_abi::FileId {
        volume: [7; 16],
        node: 42,
    };
    let mut tree = TreeSource::fixture();
    tree.dirs.insert(
        String::new(),
        vec![Entry::new("photo.png", tairix_browse::EntryKind::File, 640, written).with_id(id)],
    );
    let mut desktop = Desktop::new(tree, Vec::new());
    desktop.relist();
    shell.present_desktop(&mut comp, &desktop);

    let thumbnail = ArtworkKey::Thumbnail(tairix_icon::Thumbnail {
        path: String::from("/photo.png"),
        stamp: tairix_abi::fs::DocumentStamp {
            size: 640,
            modified: written,
            id,
            content_gen: 0,
        },
    });
    let mut desk = artwork.borrow_mut();
    while let Some(job) = desk.next_job() {
        assert_ne!(job.key, thumbnail, "never handed out as an icon");
    }
    assert_eq!(
        desk.next_thumbnail().map(|job| job.key),
        Some(thumbnail),
        "asked for once the icons are drained"
    );
}

/// A source that cannot probe leaves every desktop folder plain and asks
/// nothing again, which is the session with no worker to probe on.
#[test]
fn a_desktop_that_cannot_probe_draws_plain_folders_and_asks_once() {
    let (shell, comp) = headless_desktop();
    let (mut desktop, probes) = cued_desktop();
    probes.borrow_mut().stop();
    let layout = shell.desktop_layout(&comp, &desktop);
    let mut cells = tairix_controls::damage::sink();
    desktop.resolve_occupancy(&layout, &mut cells);
    assert!(cells.is_empty());
    let docs = icon_named(&desktop, "Docs");
    assert_eq!(
        desktop.entries()[docs].occupancy(),
        &tairix_browse::Occupancy::Indeterminate,
        "latched, so the next resolve asks nothing"
    );
    assert_eq!(
        tairix_browse::icon_for_entry(&desktop.entries()[docs], &[]),
        IconKind::Folder
    );
}

/// Repainting part of the desktop layer must produce the very pixels a whole
/// repaint would have: the same backdrop, the same wallpaper over it, and the
/// same icons over that.
///
/// Two identical screens are driven through the same gestures, one presenting
/// the cells the model reported and the other presenting the whole layer, and
/// their scan-out is compared byte for byte — so a partial paint that forgot
/// the wallpaper, mis-clipped a tile, or left a stale highlight behind cannot
/// pass as the cheaper path.
#[test]
fn a_partial_desktop_repaint_draws_what_a_whole_one_would() {
    let mut cheap = headless_desktop();
    let mut whole = headless_desktop();
    // Striped on both axes, at periods no cell origin is a multiple of: the
    // partial paint draws the wallpaper at its true screen position and
    // writes only inside the cell, so a picture shifted by even a few pixels
    // would show here where a flat one could not.
    let mut paper = Surface::new(640, 480).expect("a screen-sized wallpaper");
    for row in 0..480 / 8 {
        let shade = u8::try_from(row * 3 % 200).unwrap_or(0);
        paper.fill_rect(0, row * 8, 640, 4, Color::rgb(shade, 100, 200 - shade));
    }
    for column in 0..640 / 16 {
        let shade = u8::try_from(column * 5 % 200).unwrap_or(0);
        paper.fill_rect(column * 16, 0, 8, 480, Color::rgb(40, shade, 120));
    }
    for (shell, comp) in [&mut cheap, &mut whole] {
        install_wallpaper(
            (shell, comp),
            Backdrop::Colour(Rgb::new(10, 20, 30)),
            Some(paper.clone()),
        );
        frosted_window(shell, comp);
    }
    let mut desktops = [pinboard_desktop(), pinboard_desktop()];
    for desktop in &mut desktops {
        with_backdrop(desktop, Rgb::new(10, 20, 30));
    }
    let layout = cheap.0.desktop_layout(&cheap.1, &desktops[0]);
    let (scale, theme) = (cheap.1.scale(), cheap.0.session().active_theme().clone());

    // Every gesture the pointer and keyboard produce over the icon column,
    // each of which reports its own cells.
    let first = centre_of(&layout, 0);
    let second = centre_of(&layout, 1);
    let gestures: [&Gesture<'_>; 5] = [
        &|d, dmg| {
            d.press(
                first,
                tairix_input::Modifiers::default(),
                &layout,
                scale,
                &theme,
                1,
                Some(&[]),
                dmg,
            );
        },
        &|d, dmg| {
            d.press(
                second,
                tairix_input::Modifiers::default(),
                &layout,
                scale,
                &theme,
                2,
                Some(&[]),
                dmg,
            );
        },
        &|d, dmg| d.set_focused(false, &layout, dmg),
        &|d, dmg| d.set_focused(true, &layout, dmg),
        &|d, dmg| {
            d.press(
                first,
                tairix_input::Modifiers::default(),
                &layout,
                scale,
                &theme,
                3,
                Some(&[]),
                dmg,
            );
        },
    ];
    for (step, gesture) in gestures.iter().enumerate() {
        let mut damage = Region::new();
        gesture(&mut desktops[0], &mut damage);
        cheap
            .0
            .present_desktop_area(&mut cheap.1, &desktops[0], &damage);
        cheap.1.composite();

        gesture(&mut desktops[1], &mut Region::new());
        whole.0.present_desktop(&mut whole.1, &desktops[1]);
        whole.1.composite();

        assert_eq!(
            cheap.1.frame(),
            whole.1.frame(),
            "the cheap path drew a different screen at step {step}"
        );
    }
}

/// The desktop's own menu is a chain like every other, so the shell draws it
/// as compositor windows it reconciles against the chain's own list — and the
/// backdrop menu keeps no window of its own to be left behind.
#[test]
fn the_backdrop_menu_is_drawn_as_chain_plates_and_taken_down_when_it_closes() {
    let (mut shell, mut comp) = headless_desktop();
    shell.present(&mut comp);
    let before = comp.window_count();
    let mut chain = MenuChain::new();
    let theme = shell.session().floating_theme().clone();
    let (screen, scale, epoch) = (comp.screen_rect(), comp.scale(), comp.chrome_epoch());
    let geom = ChainGeometry {
        screen,
        scale,
        theme: &theme,
        epoch,
    };

    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    assert_eq!(
        comp.window_count(),
        before,
        "a seat with no chain places nothing"
    );

    let at = Point::new(100, 100);
    chain
        .open(
            ChainOwner::Backdrop { on_icon: false },
            crate::pinboard::model(crate::pinboard::Over::Icon, &DesktopSettings::default()),
            crate::windows::window_menu_placement(Rect::new(at.x, at.y, 0, 0)),
            &geom,
        )
        .expect("the backdrop model opens");
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    assert_eq!(comp.window_count(), before + 1, "one plate, one window");
    let plate = chain.row_rect(0, 0, &geom).expect("the plate has a row");
    assert!(
        plate.left() >= at.x && plate.top() >= at.y,
        "the plate opens at the pointer, got {plate:?}"
    );

    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    assert_eq!(
        comp.window_count(),
        before + 1,
        "re-presenting reuses the plate's window"
    );

    // A menu opened in the far corner is placed wholly on screen.
    chain
        .open(
            ChainOwner::Backdrop { on_icon: false },
            crate::pinboard::model(crate::pinboard::Over::Backdrop, &DesktopSettings::default()),
            crate::windows::window_menu_placement(Rect::new(
                screen.right() - 1,
                screen.bottom() - 1,
                0,
                0,
            )),
            &geom,
        )
        .expect("the backdrop model opens");
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    assert_eq!(comp.window_count(), before + 1);
    let corner = chain.surfaces().first().expect("the root plate").rect;
    assert!(
        corner.right() <= screen.right() && corner.bottom() <= screen.bottom(),
        "a menu opened in the corner is clamped wholly on screen, got {corner:?}"
    );

    assert!(chain.dismiss());
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    assert_eq!(
        comp.window_count(),
        before,
        "dismissing the chain takes its plates down"
    );
}

/// A chain that displaces another under a different owner opens fresh
/// windows. A plate is composited as its owner's transient, so a re-used
/// window would leave the new menu riding the displaced owner's family: raised
/// with it, and stacked under whatever was raised between them.
#[test]
fn a_chain_under_a_new_owner_does_not_inherit_the_displaced_chains_windows() {
    let (mut shell, mut comp) = headless_desktop();
    let first = comp.add_window(
        Point::new(0, 0),
        Surface::new(200, 150).expect("an owner surface"),
    );
    let second = comp.add_window(
        Point::new(220, 0),
        Surface::new(200, 150).expect("a second owner surface"),
    );
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let mut chain = MenuChain::new();
    let open = |chain: &mut MenuChain| {
        chain
            .open(
                ChainOwner::Backdrop { on_icon: false },
                crate::pinboard::model(crate::pinboard::Over::Icon, &DesktopSettings::default()),
                crate::windows::window_menu_placement(Rect::new(100, 100, 0, 0)),
                &geom,
            )
            .expect("the backdrop model opens");
    };

    open(&mut chain);
    assert!(shell.present_menu_chain(&mut comp, &mut chain, Some(first)));
    let plate = chain.surfaces().first().expect("the root plate").rect;
    let owned = comp
        .window_at(centre(plate))
        .expect("the plate is on screen");
    assert_eq!(comp.window(owned).expect("live").parent(), Some(first));

    // The next open is another window's, and the plate it puts on screen
    // hangs from that window instead.
    open(&mut chain);
    assert!(shell.present_menu_chain(&mut comp, &mut chain, Some(second)));
    let plate = chain.surfaces().first().expect("the root plate").rect;
    let owned = comp
        .window_at(centre(plate))
        .expect("the plate is on screen");
    assert_eq!(
        comp.window(owned).expect("live").parent(),
        Some(second),
        "the plate is the new owner's transient, not the displaced one's"
    );

    // And a chain the desktop opens for itself hangs from nothing.
    open(&mut chain);
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    let plate = chain.surfaces().first().expect("the root plate").rect;
    let owned = comp
        .window_at(centre(plate))
        .expect("the plate is on screen");
    assert_eq!(comp.window(owned).expect("live").parent(), None);
}

/// A plate on screen is retained chrome: moving the highlight recomposites the
/// row the mark left and the row it arrived on, never the plate. On a frosted,
/// translucent surface the difference is the whole plate re-blended against
/// what it stands over, once per pointer sample that crosses a row boundary.
#[test]
fn moving_a_menu_highlight_recomposites_two_rows_and_not_the_plate() {
    let (mut shell, mut comp) = headless_desktop();
    shell.present(&mut comp);
    let mut chain = MenuChain::new();
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    chain
        .open(
            ChainOwner::Backdrop { on_icon: false },
            crate::pinboard::model(crate::pinboard::Over::Icon, &DesktopSettings::default()),
            crate::windows::window_menu_placement(Rect::new(100, 100, 0, 0)),
            &geom,
        )
        .expect("the backdrop model opens");
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    comp.composite();
    assert!(!comp.has_damage(), "the plate is on screen and settled");
    let plate = chain.surfaces().first().expect("the root plate").rect;

    let first = chain.row_rect(0, 0, &geom).expect("the first row");
    let at = centre(first);
    assert_eq!(
        chain.handle(&moved(at.x, at.y), at, &geom, 0),
        ChainAction::Redraw
    );
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    comp.composite();

    let third = chain.row_rect(0, 2, &geom).expect("the third row");
    let at = centre(third);
    assert_eq!(
        chain.handle(&moved(at.x, at.y), at, &geom, 0),
        ChainAction::Redraw
    );
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));

    let mut rows = Region::new();
    rows.add(first);
    rows.add(third);
    assert_eq!(
        comp.composite().rects(),
        rows.rects(),
        "the two rows the mark moved between, and nothing else"
    );
    assert!(
        rows.bounds().height < plate.height,
        "and not the plate: {:?} of {plate:?}",
        rows.bounds()
    );
}

/// A chain of one offered row and one refused row that explains itself, open
/// on the backdrop at `(40, 40)`.
fn explained_chain(shell: &DesktopShell, comp: &Compositor, chain: &mut MenuChain) {
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let mut model = ChainModel::new("Files");
    model.push(ChainRow::item(
        AppMenuItemId::new(1).expect("a non-zero id"),
        AppMenuSymbol::Open,
        MenuItem::new("Open"),
    ));
    model.push(
        ChainRow::item(
            AppMenuItemId::new(2).expect("a non-zero id"),
            AppMenuSymbol::Open,
            MenuItem::new("Open With\u{2026}")
                .with_state(ControlState::default().with_enabled(false)),
        )
        .explained(REFUSAL),
    );
    chain
        .open(
            ChainOwner::Backdrop { on_icon: false },
            model,
            crate::windows::window_menu_placement(Rect::new(40, 40, 0, 0)),
            &geom,
        )
        .expect("the model opens");
}

/// Why the refused row cannot be chosen — the very text that used to be drawn
/// beside its label and made the plate as wide as itself.
const REFUSAL: &str = "only a file opens with an application";

/// The compositor window the chain's root plate is drawn in.
fn chain_plate(shell: &DesktopShell, comp: &Compositor, chain: &MenuChain) -> Option<WindowId> {
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    comp.window_at(centre(chain.row_rect(0, 0, &geom)?))
}

/// The centre of row `row` of the chain's root plate, in screen pixels.
fn chain_row_centre(
    shell: &DesktopShell,
    comp: &Compositor,
    chain: &MenuChain,
    row: usize,
) -> Point {
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    centre(
        chain
            .row_rect(0, row, &geom)
            .unwrap_or_else(|| panic!("row {row} is laid out")),
    )
}

/// Every surface the seat floats over the desktop — a chain plate with its
/// last row lit, and the tooltip explaining it — shapes its own corners, casts
/// a shadow, and keeps inside the silhouette it declared.
#[test]
fn the_seats_floating_chrome_is_painted_casts_and_keeps_to_its_corners() {
    let (mut shell, mut comp) = headless_desktop();
    shell.present(&mut comp);
    let mut chain = MenuChain::new();
    explained_chain(&shell, &comp, &mut chain);
    let at = chain_row_centre(&shell, &comp, &chain, 1);
    chain_event((&mut shell, &mut comp, &mut chain), moved(at.x, at.y), 0);
    assert!(tip_up(&mut shell, &mut comp, crate::tip::TOOLTIP_DWELL_NS));

    let radius = comp
        .scale()
        .scale_length(comp.theme().metrics().popup_corner_radius);
    let floating: Vec<WindowId> = shell.floating_windows().collect();
    assert_eq!(floating.len(), 2, "one plate and one tip");
    for id in floating {
        let window = comp.window(id).expect("placed");
        assert_eq!(window.corners(), Corners::painted(radius));
        assert!(window.casts_shadow(), "{id:?} floats without a shadow");
        let content = window.content().expect("painted");
        assert_eq!(
            tairix_controls::testkit::beyond_round_rect(content, radius),
            None,
            "{id:?} draws past its own corners"
        );
    }
}

/// An application's popup floats over its parent, so it casts a shadow cut to
/// the popup radius its plate rounds by — and its pixels are taken as painted,
/// never cut a second time.
#[test]
fn an_application_popup_casts_a_shadow_from_the_corners_it_paints() {
    let mut shell = shell();
    let mut comp = compositor();
    let id = shell
        .open_window(&mut comp, Point::new(200, 200), app_surface(), "Terminal")
        .unwrap();
    let sheet = shell
        .open_popup_window(&mut comp, id, Point::new(210, 210), app_surface())
        .expect("the parent is a window");
    let radius = comp
        .scale()
        .scale_length(comp.theme().metrics().popup_corner_radius);
    let window = comp.window(sheet).expect("placed");
    assert_eq!(window.corners(), Corners::painted(radius));
    assert!(window.casts_shadow());
}

/// A refused chain row is explained by the seat's tooltip: declared when the
/// pointer arrives, shown only once it has rested for the dwell, and never
/// drawn on the row itself.
///
/// The reported defect was the row carrying that text as a caption, which made
/// every plate as wide as its longest excuse.
#[test]
fn a_refused_chain_row_is_explained_by_a_tip_only_after_the_dwell() {
    let (mut shell, mut comp) = headless_desktop();
    shell.present(&mut comp);
    let mut chain = MenuChain::new();
    explained_chain(&shell, &comp, &mut chain);
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    let with_chain = comp.window_count();

    // Nothing is hovered, so nothing is declared and no plate is placed.
    assert!(!shell.present_tooltip(&mut comp));
    assert_eq!(comp.window_count(), with_chain);

    // Rest on the refused row. The chain declares its explanation as it
    // presents, and the pointer arms the dwell — but a tip answers a *rest*,
    // so nothing is on screen yet.
    let at = chain_row_centre(&shell, &comp, &chain, 1);
    chain_event((&mut shell, &mut comp, &mut chain), moved(at.x, at.y), 0);
    assert_eq!(
        comp.window_count(),
        with_chain,
        "a pointer merely arriving shows nothing"
    );

    // Re-presenting while the pointer has not moved must not restart the
    // rest: a declaration that has not changed is not a new one.
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));

    // The dwell elapses, which is what the session's frame tick resolves.
    assert!(tip_up(&mut shell, &mut comp, crate::tip::TOOLTIP_DWELL_NS));
    assert_eq!(comp.window_count(), with_chain + 1, "one plate, one window");

    // And a re-present with the shown tip's row unchanged leaves it alone: a
    // declaration equal to the one held is not a new one, so the plate does
    // not blink off and back once per frame.
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    assert!(shell.present_tooltip(&mut comp));
    assert_eq!(
        comp.window_count(),
        with_chain + 1,
        "the tip stayed up across a re-present"
    );

    // The plate hangs below the row, so the row it explains is still what the
    // pointer is on. (That the plate could not take the pointer even where it
    // does overlap is the compositor's own input-transparency rule.)
    assert_eq!(
        comp.window_at(at),
        Some(chain_plate(&shell, &comp, &chain).expect("the chain's plate is on screen")),
        "the tip did not come between the pointer and the row"
    );

    // A press is not about the tip, so it takes it down.
    chain_event(
        (&mut shell, &mut comp, &mut chain),
        PRIMARY_PRESS,
        crate::tip::TOOLTIP_DWELL_NS,
    );
    assert_eq!(
        comp.window_count(),
        with_chain,
        "a press takes the tip down"
    );
}

/// Leaving the row withdraws the explanation, and a row that explains nothing
/// replaces the declaration rather than joining it.
#[test]
fn a_tip_is_withdrawn_when_the_pointer_leaves_the_row_it_explains() {
    let (mut shell, mut comp) = headless_desktop();
    shell.present(&mut comp);
    let mut chain = MenuChain::new();
    explained_chain(&shell, &comp, &mut chain);
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    let with_chain = comp.window_count();

    let refused = chain_row_centre(&shell, &comp, &chain, 1);
    chain_event(
        (&mut shell, &mut comp, &mut chain),
        moved(refused.x, refused.y),
        0,
    );
    assert!(tip_up(&mut shell, &mut comp, crate::tip::TOOLTIP_DWELL_NS));
    assert_eq!(comp.window_count(), with_chain + 1);

    // Travel to the row above, which is offered and explains nothing. The
    // chain withdraws the declaration as it presents, so the plate goes.
    let offered = chain_row_centre(&shell, &comp, &chain, 0);
    chain_event(
        (&mut shell, &mut comp, &mut chain),
        moved(offered.x, offered.y),
        crate::tip::TOOLTIP_DWELL_NS,
    );
    assert_eq!(
        comp.window_count(),
        with_chain,
        "the row under the pointer has nothing to explain"
    );
    assert!(
        !shell.tooltip_tick(crate::tip::TOOLTIP_DWELL_NS * 4, &comp),
        "and no dwell is left running for a withdrawn declaration"
    );
}

/// Route `event` into `chain` as the seat's drain does, bringing the screen
/// into line with it after.
fn chain_event(
    (shell, comp, chain): (&mut DesktopShell, &mut Compositor, &mut MenuChain),
    event: InputEvent,
    at_ns: u64,
) {
    let mut clipboard = crate::clipboard::SessionClipboard::new(());
    let lent = shell.route_to_chain(comp, chain, &event, &mut clipboard, at_ns);
    assert_eq!(lent, None, "no window is lent");
    shell.settle(comp);
    assert!(shell.present_menu_chain(comp, chain, None));
    let _ = shell.present_tooltip(comp);
}

/// Whether a tip's plate is on screen, resolving one due at `at_ns` first.
fn tip_up(shell: &mut DesktopShell, comp: &mut Compositor, at_ns: u64) -> bool {
    let plates = shell.floating_windows().count();
    if shell.tooltip_tick(at_ns, comp) {
        let _ = shell.present_tooltip(comp);
    }
    shell.floating_windows().count() > plates
}

/// A window that explains the whole of itself, and the pointer resting in it.
fn explaining_window() -> (DesktopShell, Compositor, WindowId, Point) {
    let mut shell = shell();
    let mut comp = compositor();
    let window = shell
        .open_window(&mut comp, Point::new(300, 200), app_surface(), "Editor")
        .expect("opens");
    let at = comp
        .window_client_rect(window)
        .expect("a client area")
        .center();
    let _ = shell.handle(moved(at.x, at.y), &mut comp, 0);
    explain(&mut shell, &comp, window);
    (shell, comp, window, at)
}

/// Have `window` explain the whole of its client area.
fn explain(shell: &mut DesktopShell, comp: &Compositor, window: WindowId) {
    let client = comp.window_client_rect(window).expect("a client area");
    let region = crate::shell::tip_region(Rect::new(0, 0, client.width, client.height))
        .expect("representable");
    let _ = shell.declare_tooltip(crate::tip::TipSource::Window(window), region, "Why", comp);
}

/// A window's tip explains what the pointer is on, and a pointer over a window
/// drawn in front is not on it: neither the rest nor a declaration made under
/// it puts a line of the covered window's over the one in front.
#[test]
fn a_covered_window_puts_no_tip_over_what_covers_it() {
    let (mut shell, mut comp, window, at) = explaining_window();
    assert!(tip_up(&mut shell, &mut comp, crate::tip::TOOLTIP_DWELL_NS));

    let front = shell
        .open_window(&mut comp, Point::new(300, 200), app_surface(), "Front")
        .expect("opens");
    assert_eq!(comp.window_at(at), Some(front));
    assert_eq!(
        shell.floating_windows().count(),
        0,
        "the tip went as the window opened over it"
    );
    let later = 10 * crate::tip::TOOLTIP_DWELL_NS;
    let waits = |shell: &DesktopShell| shell.tooltip_park_deadline_ns(later, u64::MAX) != u64::MAX;
    let _ = shell.handle(moved(at.x + 1, at.y), &mut comp, later);
    assert!(!waits(&shell), "a rest over it waits for nothing");
    assert!(!tip_up(&mut shell, &mut comp, 2 * later), "a new rest");
    let _ = shell.forget_tooltip(crate::tip::TipSource::Window(window));
    explain(&mut shell, &comp, window);
    assert!(!waits(&shell), "nor does a declaration beneath it");
    assert!(
        !tip_up(&mut shell, &mut comp, 3 * later),
        "a new declaration"
    );
    explain(&mut shell, &comp, front);
    assert!(
        tip_up(&mut shell, &mut comp, 3 * later),
        "the one in front explains itself"
    );

    assert!(shell.close_window(&mut comp, front));
    assert!(
        !tip_up(&mut shell, &mut comp, 4 * later),
        "a window closing asks for no tip"
    );
    let _ = shell.handle(moved(at.x, at.y), &mut comp, 5 * later);
    assert!(
        tip_up(&mut shell, &mut comp, 6 * later),
        "a rest on it does"
    );
}

/// A window that came in front with nothing brought up to date since is found
/// as the tip falls due, not after it was shown over it.
#[test]
fn a_tip_falling_due_is_asked_of_what_is_drawn_there_by_then() {
    let (mut shell, mut comp, _, at) = explaining_window();
    let front = opaque_window(&mut comp, Point::new(at.x - 5, at.y - 5), 40, 40);
    assert_eq!(comp.window_at(at), Some(front));
    assert!(!tip_up(&mut shell, &mut comp, crate::tip::TOOLTIP_DWELL_NS));
}

/// The library opened from the keyboard over a tip, or over a rest that was
/// about to show one, is what the user asked for: no tip stands over it.
#[test]
fn a_popup_of_the_bars_takes_down_the_tip_it_opens_over() {
    for shown in [true, false] {
        let (mut shell, mut comp, _, at) = explaining_window();
        if shown {
            assert!(tip_up(&mut shell, &mut comp, crate::tip::TOOLTIP_DWELL_NS));
        }
        let _ = shell.toggle_library(&mut comp, 0);
        assert_eq!(shell.floating_windows().count(), 0, "shown: {shown}");
        let later = 10 * crate::tip::TOOLTIP_DWELL_NS;
        assert!(!tip_up(&mut shell, &mut comp, later));
        let _ = shell.handle(moved(at.x + 1, at.y), &mut comp, later);
        assert!(!tip_up(&mut shell, &mut comp, 2 * later));
    }
}

/// While a menu is up only its own rows are explained: the window it opened
/// over cannot be reached, whether the pointer is on a plate or beside it.
#[test]
fn an_open_menu_takes_down_and_keeps_down_a_windows_tip() {
    let (mut shell, mut comp, _, at) = explaining_window();
    assert!(tip_up(&mut shell, &mut comp, crate::tip::TOOLTIP_DWELL_NS));
    let mut chain = MenuChain::new();
    explained_chain(&shell, &comp, &mut chain);
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    let plate = chain_plate(&shell, &comp, &chain).expect("a plate");
    assert_eq!(
        shell.floating_windows().collect::<Vec<_>>(),
        [plate],
        "the tip went as the menu opened"
    );
    let row = chain_row_centre(&shell, &comp, &chain, 0);
    let mut now = crate::tip::TOOLTIP_DWELL_NS;
    for to in [Point::new(at.x + 1, at.y), row, at] {
        now += 10 * crate::tip::TOOLTIP_DWELL_NS;
        chain_event((&mut shell, &mut comp, &mut chain), moved(to.x, to.y), now);
        assert!(
            !tip_up(&mut shell, &mut comp, now + crate::tip::TOOLTIP_DWELL_NS),
            "at {to:?}"
        );
    }
    let refused = chain_row_centre(&shell, &comp, &chain, 1);
    chain_event(
        (&mut shell, &mut comp, &mut chain),
        moved(refused.x, refused.y),
        now,
    );
    assert!(tip_up(
        &mut shell,
        &mut comp,
        now + crate::tip::TOOLTIP_DWELL_NS
    ));
}

/// The backdrop blur `window` asks the compositor for.
fn blur_of(comp: &Compositor, window: Option<WindowId>, what: &str) -> u16 {
    let id = window.unwrap_or_else(|| panic!("{what} is on screen"));
    comp.window(id)
        .expect("a placed window is live")
        .blur_radius()
}

/// The blur the active theme asks for behind its floating chrome — read through
/// the production rule, so a test cannot assert a frosting the desktop does not
/// ask for, and guarded against zero so no assertion below is vacuous.
fn chrome_blur(shell: &DesktopShell) -> u16 {
    let blur = shell.session().floating_theme().backdrop_blur();
    assert!(blur > 0, "the theme asks for no frosting at all");
    blur
}

/// Every surface the taskbar puts on screen is floating chrome: it is drawn
/// on the theme's translucent fill, which reads as frosted glass only if the
/// compositor blurs what is behind it, so each asks for that as it is placed.
#[test]
fn the_bar_and_its_library_popup_frost_what_is_behind_them() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let blur = chrome_blur(&shell);
    assert_eq!(
        blur_of(&comp, shell.presenter().bar_window(), "the bar"),
        blur
    );

    shell
        .session_mut()
        .taskbar_mut()
        .set_library_catalog(office_and_games());
    let library = centre(shell.session().taskbar().layout(Scale::ONE).library);
    shell.handle(moved(library.x, library.y), &mut comp, 0);
    shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(
        blur_of(&comp, shell.presenter().popup_window(), "the library popup"),
        blur
    );
}

/// The bar's popover surfaces are the same chrome. Each is opened the way the
/// desktop opens it, on its own shell: the ones that are modal would otherwise
/// swallow the input that raises the next.
#[test]
fn the_bars_popover_and_readout_frost_what_is_behind_them() {
    let mut hovered = shell();
    let mut comp = compositor();
    let blur = chrome_blur(&hovered);
    hovered.present(&mut comp);
    let capsule = capsule_point(&hovered);
    hovered.handle(moved(capsule.x, capsule.y), &mut comp, 0);
    assert_eq!(
        blur_of(&comp, hovered.presenter().readout_window(), "the readout"),
        blur
    );

    let mut notified = shell();
    let mut comp = compositor();
    assert!(notified
        .serve_notify(
            &mut comp,
            &producer_origin(42, 42, "os.tairix.battery"),
            raise(1, NotifySeverity::Warning),
            &tairix_wallpaper::NotifyPolicy::default(),
        )
        .is_ok());
    assert_eq!(
        blur_of(
            &comp,
            notified.presenter().notifications_window(),
            "the notification popover"
        ),
        blur
    );
}

/// A menu plate is the desktop's floating chrome like the bar and its popups:
/// it is translucent, so it asks the compositor to frost what it opens over —
/// every surface of the chain, the information panel included.
///
/// The chain is reconciled surface by surface and its windows are obtained
/// three ways (created standalone, re-surfaced on a later present, and — in the
/// sibling test — created as an owner's transient), so a look applied on only
/// one of those paths would leave a surface sharp for as long as it lived.
#[test]
fn every_menu_chain_surface_frosts_what_is_behind_it() {
    let (mut shell, mut comp) = headless_desktop();
    let blur = chrome_blur(&shell);
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let sheet = tairix_controls::AboutSheet::new(
        "App",
        "1.0",
        None,
        FactList::new(vec![Fact::new("Author", "TAIRiX")]),
        IconKind::AppBundle,
    );
    let mut wire = app_bar(AppBarClick::Raise).menu;
    wire.push(AppMenuRow::Info)
        .expect("an information row fits");
    let mut chain = MenuChain::new();
    chain
        .open(
            ChainOwner::Backdrop { on_icon: false },
            ChainModel::from_app_menu("App", &wire, Some(&sheet)),
            crate::windows::window_menu_placement(Rect::new(100, 100, 0, 0)),
            &geom,
        )
        .expect("an attested model opens");
    // Hover the information row so the panel hangs: the chain then lists a
    // plate and a panel, which are painted by two different arms.
    let info = chain.row_rect(0, 1, &geom).expect("the information row");
    let at = Point::new(
        info.left() + i32::try_from(info.width / 2).expect("small"),
        info.top() + i32::try_from(info.height / 2).expect("small"),
    );
    chain.handle(&moved(at.x, at.y), at, &geom, 0);
    assert!(
        chain
            .surfaces()
            .iter()
            .any(|placed| placed.kind == SurfaceKind::Info),
        "the panel hangs"
    );

    // Once to create the windows, again to re-surface the ones it kept.
    for round in ["created", "re-used"] {
        assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
        let surfaces = chain.surfaces();
        assert!(
            surfaces
                .iter()
                .any(|placed| placed.kind == SurfaceKind::Info),
            "the panel is one of the surfaces presented"
        );
        for placed in surfaces {
            let id = comp
                .window_at(centre(placed.rect))
                .expect("a chain surface is the window over its own centre");
            assert_eq!(
                comp.window(id).expect("live").blur_radius(),
                blur,
                "{round}: a translucent {:?} over a sharp backdrop has its text on detail",
                placed.kind
            );
        }
    }
}

/// The regression: an *Info* sheet opened before its bundle's picture was
/// decoded kept the built-in glyph for good, and only a second opening drew
/// the picture.
#[test]
fn an_information_sheet_opened_before_its_picture_landed_is_drawn_with_it() {
    let landed = Rc::new(Cell::new(false));
    let assets = identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    );
    let (mut shell, mut comp) = headless_desktop();
    shell.set_artwork_resolver(alloc::boxed::Box::new(Gated::over(assets, &landed)));
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let sheet = tairix_controls::AboutSheet::new(
        "Editor",
        "1.0",
        None,
        FactList::new(vec![Fact::new("Author", "TAIRiX")]),
        IconKind::AppBundle,
    );
    let mut wire = app_bar(AppBarClick::Raise).menu;
    wire.push(AppMenuRow::Info)
        .expect("an information row fits");
    let mut model = ChainModel::from_app_menu("Editor", &wire, Some(&sheet));
    model.set_info_source(&tairix_controls::RowIcon::Bundle(String::from(
        EDITOR_BUNDLE,
    )));
    let mut chain = MenuChain::new();
    chain
        .open(
            ChainOwner::Backdrop { on_icon: false },
            model,
            crate::windows::window_menu_placement(Rect::new(100, 100, 0, 0)),
            &geom,
        )
        .expect("an attested model opens");
    let info_row = chain.row_rect(0, 1, &geom).expect("the information row");
    let at = centre(info_row);
    chain.handle(&moved(at.x, at.y), at, &geom, 0);
    let side = comp.scale().scale_length(tairix_controls::ABOUT_ICON_SIDE);
    let pictured = |comp: &Compositor, chain: &MenuChain| {
        let panel = chain
            .surfaces()
            .into_iter()
            .find(|placed| placed.kind == SurfaceKind::Info)
            .expect("the panel hangs");
        let id = comp
            .window_at(centre(panel.rect))
            .expect("the panel's window");
        comp.window(id)
            .and_then(Window::content)
            .expect("the panel is painted")
            .pixels()
            .iter()
            .filter(|pixel| (pixel.r, pixel.g, pixel.b) == (EDITOR_TINT, EDITOR_TINT, EDITOR_TINT))
            .count()
    };

    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    let before = pictured(&comp, &chain);
    landed.set(true);
    assert!(shell.present_menu_chain(&mut comp, &mut chain, None));
    let after = pictured(&comp, &chain);
    let whole = usize::try_from(side * side).expect("small");
    assert!(
        after >= whole && before < whole / 2,
        "the picture is drawn once it lands: {before} then {after} of {whole} pixels"
    );
}

/// The model of a chain whose one row is chooseable *and* carries a
/// quick-entry field, as the file manager's Rename row is.
pub(crate) fn renaming_menu() -> ChainModel {
    let mut wire = AppMenu::titled(AppMenuLabel::new("Files").expect("a valid title"));
    wire.push(AppMenuRow::Item(
        AppMenuItem::new(
            AppMenuItemId::new(4).expect("a valid id"),
            AppMenuLabel::new("Rename").expect("a valid label"),
            AppMenuSymbol::Open,
        )
        .with_entry(
            AppMenuEntry::new(
                AppMenuItemId::new(90).expect("a valid id"),
                AppMenuEntryText::new("report.txt").expect("a valid name"),
            )
            .with_selection(0..6)
            .expect("the stem lies on the name's boundaries"),
        ),
    ))
    .expect("the rename row fits");
    wire.push(AppMenuRow::Item(AppMenuItem::new(
        AppMenuItemId::new(5).expect("a valid id"),
        AppMenuLabel::new("Delete").expect("a valid label"),
        AppMenuSymbol::Open,
    )))
    .expect("a second row fits");
    ChainModel::from_app_menu("Files", &wire, None)
}

/// A chain with the rename row's field open, and the geometry it was opened
/// against.
fn chain_with_entry_open(geom: &ChainGeometry<'_>) -> MenuChain {
    let mut chain = MenuChain::new();
    chain
        .open(
            ChainOwner::App {
                client: MENU_CLIENT,
                owner: MenuOwner::Window(1),
                open_id: 7,
                revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
            },
            renaming_menu(),
            crate::windows::window_menu_placement(Rect::new(100, 100, 0, 0)),
            geom,
        )
        .expect("the model opens");
    let row = chain.row_rect(0, 0, geom).expect("the rename row");
    let at = centre(row);
    assert_eq!(
        chain.handle(&moved(at.x, at.y), at, geom, 0),
        ChainAction::Redraw,
        "arriving on the row opens its field"
    );
    chain
}

/// The quick-entry field is a child the desktop draws, opened by arrival like
/// a submenu and dying with the chain like the information panel — and it owns
/// the keyboard while it is up, so a commit answers the text the user typed.
#[test]
fn a_quick_entry_field_opens_on_arrival_owns_the_keyboard_and_answers_its_text() {
    let (shell, comp) = headless_desktop();
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let mut chain = chain_with_entry_open(&geom);
    let entry = chain
        .surfaces()
        .into_iter()
        .find(|placed| placed.kind == SurfaceKind::Entry)
        .expect("the field hangs where a submenu would");
    let plate = chain.surfaces().first().expect("the root plate").rect;
    assert!(
        entry.rect.intersection(&plate).is_empty(),
        "and beside its parent plate, not over it"
    );

    // Keys reach the field: a letter is text, not a traversal, and it
    // replaces the stem the field opened with selected.
    assert_eq!(
        chain.handle(&key_press(Key::Char('2')), Point::ORIGIN, &geom, 0),
        ChainAction::Redraw
    );
    // Committing answers the field's own id and the whole text.
    assert_eq!(
        chain.handle(
            &key_press(Key::Named(NamedKey::Enter)),
            Point::ORIGIN,
            &geom,
            0
        ),
        ChainAction::Closed
    );
    let answers = chain.take_answers();
    assert_eq!(answers.len(), 1, "one chain, one answer");
    match &answers[0].1 {
        ChainAnswer::Ended(ChainOutcome::Entered(id, text)) => {
            assert_eq!(id.get(), 90, "the field's own id, never the row's");
            assert_eq!(text, "2.txt", "the text as the user left it");
        }
        other => panic!("a commit answers Entered, not {other:?}"),
    }
    assert!(chain.surfaces().is_empty(), "and the chain is gone");
}

/// The field hears the modifiers the seat reported with each key, so Shift
/// extends a selection there as it does in any field.
#[test]
fn a_quick_entry_field_extends_a_selection_with_shift() {
    let (shell, comp) = headless_desktop();
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let mut chain = chain_with_entry_open(&geom);
    let shifted = |key| InputEvent::KeyPressed {
        key,
        modifiers: tairix_wm::Modifiers {
            shift: true,
            ..tairix_wm::Modifiers::default()
        },
    };
    let mut press = |event: InputEvent| chain.handle(&event, Point::ORIGIN, &geom, 0);
    press(key_press(Key::Named(NamedKey::End)));
    for _ in 0..3 {
        press(shifted(Key::Named(NamedKey::Left)));
    }
    press(key_press(Key::Char('m')));
    press(key_press(Key::Char('d')));
    assert_eq!(
        press(key_press(Key::Named(NamedKey::Enter))),
        ChainAction::Closed
    );
    match &chain.take_answers()[..] {
        [(_, ChainAnswer::Ended(ChainOutcome::Entered(_, text)))] => {
            assert_eq!(
                text, "report.md",
                "Shift+Left selected the ending it replaced"
            );
        }
        other => panic!("one commit answers, not {other:?}"),
    }
}

/// Cut, copy and paste reach the open field through the desktop clipboard,
/// and a cut whose copy is refused keeps the text it would have taken.
#[test]
fn a_quick_entry_field_cuts_copies_and_pastes_through_the_clipboard() {
    use crate::clipboard::{NoClipboard, SessionClipboard, TextClipboard};
    use tairix_controls::ClipboardChord;

    let (shell, comp) = headless_desktop();
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let mut chain = chain_with_entry_open(&geom);
    assert_eq!(
        chain.entry_chord(ClipboardChord::Cut, &mut NoClipboard, &geom),
        Some(ChainAction::Consumed),
        "a cut the clipboard refused takes nothing out"
    );
    let mut clipboard = SessionClipboard::new(());
    assert_eq!(
        chain.entry_chord(ClipboardChord::Copy, &mut clipboard, &geom),
        Some(ChainAction::Consumed)
    );
    assert_eq!(clipboard.text(), Some("report"), "the selected stem");
    assert_eq!(
        chain.entry_chord(ClipboardChord::Cut, &mut clipboard, &geom),
        Some(ChainAction::Redraw)
    );
    for _ in 0..2 {
        assert_eq!(
            chain.entry_chord(ClipboardChord::Paste, &mut clipboard, &geom),
            Some(ChainAction::Redraw)
        );
    }
    chain.handle(
        &key_press(Key::Named(NamedKey::Enter)),
        Point::ORIGIN,
        &geom,
        0,
    );
    match &chain.take_answers()[..] {
        [(_, ChainAnswer::Ended(ChainOutcome::Entered(_, text)))] => {
            assert_eq!(text, "reportreport.txt");
        }
        other => panic!("one commit answers, not {other:?}"),
    }
    assert_eq!(
        chain.entry_chord(ClipboardChord::Paste, &mut clipboard, &geom),
        None,
        "with no field open the chord is the chain's to route"
    );
}

/// Escape closes the field before it dismisses the chain, so repeated Escape
/// still gets the user out — and a field the user never committed answers
/// nothing.
#[test]
fn escape_closes_a_quick_entry_field_before_the_chain_and_discards_its_text() {
    let (shell, comp) = headless_desktop();
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let mut chain = chain_with_entry_open(&geom);
    assert_eq!(
        chain.handle(
            &key_press(Key::Named(NamedKey::Escape)),
            Point::ORIGIN,
            &geom,
            0
        ),
        ChainAction::Redraw
    );
    assert!(
        !chain
            .surfaces()
            .iter()
            .any(|placed| placed.kind == SurfaceKind::Entry),
        "the field closed"
    );
    assert!(chain.is_open(), "and the chain did not");
    assert!(
        chain.take_answers().is_empty(),
        "an uncommitted field answers nothing"
    );
    assert_eq!(
        chain.handle(
            &key_press(Key::Named(NamedKey::Escape)),
            Point::ORIGIN,
            &geom,
            0
        ),
        ChainAction::Closed,
        "and the next Escape gets the user out"
    );
    assert_eq!(
        chain.take_answers().first().map(|(_, out)| out.clone()),
        Some(ChainAnswer::Ended(ChainOutcome::Dismissed))
    );
}

/// Clicking the row itself is still the row's own answer, and the chain's
/// grab is unchanged: a press outside it dismisses and is consumed.
#[test]
fn clicking_a_field_bearing_row_answers_the_rows_own_id() {
    let (shell, comp) = headless_desktop();
    let theme = shell.session().floating_theme().clone();
    let geom = ChainGeometry {
        screen: comp.screen_rect(),
        scale: comp.scale(),
        theme: &theme,
        epoch: comp.chrome_epoch(),
    };
    let mut chain = chain_with_entry_open(&geom);
    let row = chain.row_rect(0, 0, &geom).expect("the rename row");
    let at = centre(row);
    chain.handle(&PRIMARY_PRESS, at, &geom, 0);
    assert_eq!(
        chain.handle(&PRIMARY_RELEASE, at, &geom, 0),
        ChainAction::Closed
    );
    assert_eq!(
        chain.take_answers().first().map(|(_, out)| out.clone()),
        Some(ChainAnswer::Ended(ChainOutcome::Chosen(
            AppMenuItemId::new(4).expect("a valid id")
        ))),
        "the row answers its own id, not its field's"
    );

    // And a chain displaced while a field is open drops the text: the commit
    // is the answer, so there is nothing else for an unanswered field to say.
    let mut chain = chain_with_entry_open(&geom);
    chain
        .open(
            ChainOwner::Backdrop { on_icon: false },
            renaming_menu(),
            crate::windows::window_menu_placement(Rect::new(10, 10, 0, 0)),
            &geom,
        )
        .expect("the next open displaces it");
    let answers = chain.take_answers();
    assert_eq!(answers.len(), 1);
    assert_eq!(
        answers[0].1,
        ChainAnswer::Ended(ChainOutcome::Dismissed),
        "a displaced chain is dismissed, never Entered"
    );

    // The grab is unchanged: a press with nothing of the chain under it ends
    // it and is consumed.
    let mut chain = chain_with_entry_open(&geom);
    let outside = Point::new(
        comp.screen_rect().right() - 1,
        comp.screen_rect().bottom() - 1,
    );
    assert_eq!(
        chain.handle(&PRIMARY_PRESS, outside, &geom, 0),
        ChainAction::Closed
    );
    assert_eq!(
        chain.take_answers().first().map(|(_, out)| out.clone()),
        Some(ChainAnswer::Ended(ChainOutcome::Dismissed))
    );
}

/// A plate the chain hangs on an owner window is composited as that window's
/// transient, which is a different path to a compositor window — and it is the
/// same chrome.
#[test]
fn an_owned_menu_plate_frosts_what_is_behind_it() {
    let (mut shell, mut comp) = headless_desktop();
    let blur = chrome_blur(&shell);
    let owner = comp.add_window(
        Point::new(0, 0),
        Surface::new(400, 300).expect("an owner surface"),
    );
    let mut chain = MenuChain::new();
    let geom = crate::windows::chain_geometry(shell.session(), &comp);
    chain
        .open(
            ChainOwner::Backdrop { on_icon: false },
            crate::pinboard::model(crate::pinboard::Over::Icon, &DesktopSettings::default()),
            crate::windows::window_menu_placement(Rect::new(100, 100, 0, 0)),
            &geom,
        )
        .expect("the backdrop model opens");
    assert!(shell.present_menu_chain(&mut comp, &mut chain, Some(owner)));
    let plate = chain.surfaces().first().expect("the root plate").rect;
    let id = comp
        .window_at(centre(plate))
        .expect("the plate is the window over its own centre");
    assert_ne!(id, owner, "the plate is its own window over the owner");
    assert_eq!(comp.window(id).expect("live").blur_radius(), blur);
}

/// The bar and every menu plate ground themselves in **one** floating theme the
/// session derives, and a theme switch moves that one value — so no surface can
/// be left on the ground it had before, and a plate's pixels and the row
/// rectangles it is hit-tested against cannot come from two themes.
#[test]
fn one_floating_theme_grounds_the_bar_and_every_plate() {
    let mut shell = shell();
    let comp = compositor();
    for appearance in [Appearance::Light, Appearance::Dark] {
        shell.session_mut().set_appearance(appearance);
        let session = shell.session();
        let floating = session.floating_theme();
        assert_eq!(
            floating.ground(),
            SurfaceGround::Floating,
            "the desktop's chrome theme is the floating one"
        );
        assert_eq!(
            floating.appearance(),
            appearance,
            "and it followed the switch"
        );
        assert_eq!(
            session.taskbar().theme(),
            floating,
            "the bar grounds itself in it"
        );
        assert_eq!(
            crate::windows::chain_geometry(session, &comp).theme,
            floating,
            "and so does every plate"
        );
    }
}

/// The bar stands clear of the screen edges it faces, and the band it
/// reserves runs from its own edge to its inner side. A maximized window
/// therefore never covers the bar, and never claims the wallpaper gap behind
/// it either — that gap can only be reached through the bar.
#[test]
fn a_floating_bar_reserves_the_whole_band_from_its_screen_edge() {
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        let shell = shell_for(TaskbarConfig {
            edge,
            ..TaskbarConfig::bottom_bar(1920, 1080)
        });
        let comp = compositor();
        let screen = comp.screen_rect();
        let bar = shell.session().taskbar().layout(comp.scale()).bar;
        let area = shell.work_area(&comp);

        let gap = match edge {
            Edge::Top => bar.top() - screen.top(),
            Edge::Bottom => screen.bottom() - bar.bottom(),
            Edge::Left => bar.left() - screen.left(),
            Edge::Right => screen.right() - bar.right(),
        };
        assert!(
            gap > 0,
            "{edge:?}: the bar hugs its screen edge, so nothing below tests a gap"
        );

        // Toward the screen edge from the bar is the wallpaper gap; away from
        // it is the first row or column a window may have.
        let (in_gap, in_bar, past_bar) = match edge {
            Edge::Top => (
                Point::new(bar.left(), screen.top()),
                Point::new(bar.left(), bar.top()),
                Point::new(bar.left(), bar.bottom()),
            ),
            Edge::Bottom => (
                Point::new(bar.left(), screen.bottom() - 1),
                Point::new(bar.left(), bar.bottom() - 1),
                Point::new(bar.left(), bar.top() - 1),
            ),
            Edge::Left => (
                Point::new(screen.left(), bar.top()),
                Point::new(bar.left(), bar.top()),
                Point::new(bar.right(), bar.top()),
            ),
            Edge::Right => (
                Point::new(screen.right() - 1, bar.top()),
                Point::new(bar.right() - 1, bar.top()),
                Point::new(bar.left() - 1, bar.top()),
            ),
        };
        assert!(
            !area.contains(in_gap),
            "{edge:?}: the wallpaper gap {in_gap:?} was handed to a window ({area:?})"
        );
        assert!(
            !area.contains(in_bar),
            "{edge:?}: a maximized window would cover the bar ({area:?} over {bar:?})"
        );
        assert!(
            area.contains(past_bar),
            "{edge:?}: the row past the bar {past_bar:?} is usable ({area:?})"
        );
        assert!(
            area.width <= screen.width && area.height <= screen.height,
            "{edge:?}: the work area left the screen"
        );
    }
}

/// Every session-owned surface reads the compositor's density rather than
/// hard-coding its own, so a change to it is reflected in what each one
/// lays out at its next repaint — not just that a repaint ran.
#[test]
fn session_surfaces_adapt_to_display_scale() {
    let (mut shell, mut comp) = headless_desktop();
    let scale_200 = Scale::from_percent(200).expect("200% is in range");

    // 1. The confirmation prompt's window is laid out again at the density:
    // it takes the extent its content asks for at each, which on a screen
    // this small is wider only up to the screen's share but always taller.
    let mut confirm = ConfirmPrompt::new();
    assert!(confirm.ask(PowerAction::Restart, &mut shell, &mut comp));
    let confirm_id = confirm.wm_id().expect("confirm window exists");
    let prompt = tairix_controls::Alert::from_spec(
        &crate::confirm::build_spec(PowerAction::Restart).expect("the prompt fits an alert"),
    );
    let wanted = |comp: &Compositor, shell: &DesktopShell, scale| {
        crate::alert::extent(
            &prompt,
            comp.screen_rect(),
            scale,
            shell.session().active_theme(),
        )
    };
    let size_100 = window_rect(&comp, confirm_id);
    assert_eq!(
        (size_100.width, size_100.height),
        wanted(&comp, &shell, Scale::ONE)
    );

    assert!(comp.set_scale(scale_200));
    confirm.repaint(&mut shell, &mut comp);
    let size_200 = window_rect(&comp, confirm_id);
    assert_eq!(
        (size_200.width, size_200.height),
        wanted(&comp, &shell, scale_200),
        "laid out again at the density"
    );
    assert!(
        size_200.height > size_100.height,
        "it grows with the density: {size_100:?} then {size_200:?}"
    );
    let screen = comp.screen_rect();
    assert!(size_200.width <= screen.width && size_200.height <= screen.height);

    // 2. The picker's window grows the same way, at the browser-view
    // extent it shares with the file manager.
    let (mut shell2, mut comp2) = headless_desktop();
    assert!(comp2.set_scale(scale_200));
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let (_, picker_id) = picker
        .begin(&ask(1, &OPEN), &mut shell2, &mut comp2)
        .expect("picker window exists");
    let p_size_200 = window_rect(&comp2, picker_id);
    assert_eq!(
        p_size_200.width,
        scale_200.scale_length(tairix_browse::WIN_WIDTH)
    );
    assert_eq!(
        p_size_200.height,
        scale_200.scale_length(tairix_browse::WIN_HEIGHT)
    );

    // 3. The lock's window is always the whole screen, so the density
    // shows up in what gets laid out *inside* it instead. Asserted on the
    // laid-out extent and on the whole rendered surface rather than on one
    // chosen coordinate, which a later layout change could silently make
    // meaningless.
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("user", "user"), &shell, &mut comp));
    let lock_id = locked_window(&comp);
    let screen = comp.screen_rect();

    let block_100 = tairix_greeter::panel_rect(screen, Scale::ONE);
    let block_200 = tairix_greeter::panel_rect(screen, scale_200);
    assert!(
        block_200.width > block_100.width && block_200.height > block_100.height,
        "the prompt block is authored in logical pixels, so it grows with the density"
    );

    assert!(comp.set_scale(Scale::ONE));
    lock.repaint(&shell, &mut comp);
    let frame_100 = lock_surface(&comp, lock_id);

    assert!(comp.set_scale(scale_200));
    lock.repaint(&shell, &mut comp);
    let frame_200 = lock_surface(&comp, lock_id);

    assert_ne!(
        frame_100, frame_200,
        "the density reaches the pixels the lock actually paints"
    );
}

/// Every pixel `id`'s retained content holds, so a test can compare two
/// renders whole instead of guessing a coordinate that discriminates them.
fn lock_surface(comp: &Compositor, id: WindowId) -> Vec<tairix_raster::Pixel> {
    let content = comp
        .window(id)
        .expect("the window is presented")
        .content()
        .expect("content is retained");
    let width = content.width();
    (0..content.height())
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| content.get(x, y).expect("the walk stays on-surface"))
        .collect()
}

/// `desktop_info` answers with the compositor's own screen rectangle,
/// density, and active appearance — the same three facts
/// [`tairix_window::WindowHost::desktop`] hands back to an application,
/// since [`ShellWindowHost`] answers it by delegating to this very
/// function.
#[test]
fn desktop_info_reports_compositor_state() {
    let mut comp = compositor();
    let scale_200 = Scale::from_percent(200).expect("200% is in range");
    assert!(comp.set_scale(scale_200));

    let fast = RefreshRate::from_mhz(144_000);
    assert!(comp.set_refresh_rate(fast));

    let mut shell = shell();
    let info = desktop_info(&comp, &shell).expect("info exists");
    assert_eq!(info.scale_percent(), 200);
    assert_eq!(info.screen_width_px(), 1920);
    assert_eq!(info.screen_height_px(), 1080);
    let work = shell.work_area(&comp);
    assert_eq!(
        (info.work_width_px(), info.work_height_px()),
        (work.width, work.height),
        "the screen less the taskbar"
    );
    assert!(info.work_height_px() < 1080, "the taskbar takes some of it");
    assert_eq!(info.appearance(), Appearance::Light);
    assert_eq!(
        Some(info.refresh()),
        fast,
        "the rate the output is composed for"
    );

    assert_eq!(info.settings_generation(), 0);
    shell.adopt_files(tairix_browse::FilerPreferences::default(), u32::MAX);
    let generation = |shell: &DesktopShell| {
        desktop_info(&comp, shell)
            .expect("info exists")
            .settings_generation()
    };
    assert_eq!(
        generation(&shell),
        u32::MAX,
        "the count starts where the session drew it, and the store it started on is no \
         publication"
    );
    shell.adopt_published_files(tairix_browse::FilerPreferences::default());
    assert_eq!(
        generation(&shell),
        u32::MAX,
        "a publication that left the file manager's settings as they were is no news to it"
    );
    shell.adopt_published_files(tairix_browse::FilerPreferences {
        view: tairix_browse::ViewMode::List,
        ..tairix_browse::FilerPreferences::default()
    });
    let info = desktop_info(&comp, &shell).expect("info exists");
    assert_eq!(
        info.settings_generation(),
        0,
        "one that changed them moves the generation, wrapping past the top"
    );
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let mut apps = AppBarService::new();
    let mut windows = SessionWindows::new();
    let mut unserved = Unserved::new();
    let mut host = unserved.host(
        (&mut shell, &mut comp, &mut windows),
        &mut picker,
        &mut apps,
    );

    // What an application is actually handed, whole: the record is one
    // value, so comparing it field by field could miss a field added
    // later.
    assert_eq!(WindowHost::desktop(&mut host), Ok(info));
}

// --- App-owned popup surfaces ---------------------------------------------

/// A resizable window declaring no minimum client extent of its own, so a
/// drag is bounded by the window manager's furniture floor alone.
fn resizable_sizing() -> WindowSizing {
    WindowSizing::Resizable {
        min_width_px: 0,
        min_height_px: 0,
        max_width_px: 0,
        max_height_px: 0,
    }
}

/// A frame geometry of `width`×`height` in the compositor's own format —
/// what the window engine hands the host for a create or a popup.
fn served_mode(width: u32, height: u32) -> DisplayMode {
    DisplayMode {
        width_px: width,
        height_px: height,
        stride_bytes: width * 4,
        format: DisplayFormat::Rgba8888,
    }
}

/// Damage covering the whole of `mode`.
pub(crate) fn whole(mode: &DisplayMode) -> DamageList {
    DamageList::new(&[DamageRect::full(mode)]).expect("a non-empty frame")
}

/// The parts of a [`ShellWindowHost`] a test does not look at, held so a
/// host can borrow them for as long as the test needs it: the one place a
/// test host is assembled, so a part the bridge gains is added once.
pub(crate) struct Unserved {
    menu: MenuChain,
    relay: RefusingRelay,
    gallery: NoGallery,
    clipboard: crate::clipboard::NoClipboard,
    documents: crate::documents::NoDocuments,
    riscos: crate::riscos::NoRiscOs,
    manifests: BundleIndex,
}

impl Unserved {
    pub(crate) fn new() -> Self {
        Self {
            menu: MenuChain::new(),
            relay: RefusingRelay,
            gallery: NoGallery,
            clipboard: crate::clipboard::NoClipboard,
            documents: crate::documents::NoDocuments,
            riscos: crate::riscos::NoRiscOs::default(),
            manifests: BundleIndex::new(),
        }
    }

    /// A bridge over the parts a test names, with the seat free and every
    /// other part absent or refusing.
    pub(crate) fn host<'a>(
        &'a mut self,
        (shell, compositor, windows): (
            &'a mut DesktopShell,
            &'a mut Compositor,
            &'a mut SessionWindows,
        ),
        picker: &'a mut dyn crate::picker::PickerSlot,
        apps: &'a mut dyn crate::apps::AppBarBridge,
    ) -> ShellWindowHost<'a> {
        ShellWindowHost {
            shell,
            compositor,
            windows,
            picker,
            apps,
            menu: &mut self.menu,
            seat_held: false,
            screensaver: None,
            relay: &mut self.relay,
            wallpapers: &mut self.gallery,
            cursor_sets: &[],
            clipboard: &mut self.clipboard,
            authorise: None,
            documents: &mut self.documents,
            riscos: &mut self.riscos,
            manifests: &self.manifests,
        }
    }
}

/// Run `body` against a [`ShellWindowHost`] built over `shell`, `comp` and
/// `windows`, so a test drives the very bridge the serve loop drives.
pub(crate) fn with_window_host<R>(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    windows: &mut SessionWindows,
    body: impl FnOnce(&mut ShellWindowHost<'_>) -> R,
) -> R {
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let mut apps = AppBarService::new();
    let mut unserved = Unserved::new();
    body(&mut unserved.host((shell, comp, windows), &mut picker, &mut apps))
}

/// A served parent window (channel id 1) plus a popup (channel id 2) at
/// `offset` from the parent's client origin, opened exactly as the serve
/// loop opens them.
fn open_parent_and_popup(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    windows: &mut SessionWindows,
    offset: (i32, i32),
    popup: (u32, u32),
) -> (WindowId, WindowId) {
    with_window_host(shell, comp, windows, |host| {
        assert_eq!(
            host.window_opened(
                window_owner(1),
                1,
                &served_mode(320, 240),
                "Terminal",
                resizable_sizing(),
            ),
            Ok(())
        );
        // A served window is mapped by its client's first present, which the
        // terminal sends before it ever opens a popup.
        assert_eq!(
            host.window_presented(
                1,
                &served_mode(320, 240),
                &vec![0u8; 320 * 240 * 4],
                &whole(&served_mode(320, 240)),
            ),
            Ok(())
        );
        assert_eq!(
            host.popup_opened(2, 1, offset.0, offset.1, &served_mode(popup.0, popup.1)),
            Ok(())
        );
    });
    let parent = windows.wm_id(1).expect("the parent window is live");
    let popup = windows.wm_id(2).expect("the popup window is live");
    (parent, popup)
}

/// A served parent window (channel id 1) and its tool window (channel id 2)
/// of a `size` client at `offset` from the parent's client origin, carried at
/// `carry`, opened as the serve loop opens them.
fn open_parent_and_tool(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    windows: &mut SessionWindows,
    (offset, size): ((i32, i32), (u32, u32)),
    carry: Option<u32>,
) -> (WindowId, Result<WindowId, Errno>) {
    with_window_host(shell, comp, windows, |host| {
        assert_eq!(
            host.window_opened(
                window_owner(1),
                1,
                &served_mode(320, 240),
                "Paint",
                resizable_sizing()
            ),
            Ok(())
        );
        assert_eq!(
            host.window_presented(
                1,
                &served_mode(320, 240),
                &vec![0u8; 320 * 240 * 4],
                &whole(&served_mode(320, 240)),
            ),
            Ok(())
        );
        let spec = tairix_window::ToolSpec {
            transient: tairix_window::TransientSpec {
                parent_window_id: 1,
                shm_handle: 0,
                event_endpoint: 0,
                frame_count: 1,
                surface: served_mode(size.0, size.1),
            },
            offset_x: offset.0,
            offset_y: offset.1,
            carry,
            title: tairix_abi::window_ipc::WindowTitle::new("Colour").expect("a title"),
            sizing: tairix_window::WindowSizing::Fixed,
        };
        let opened = host.tool_opened(2, &spec);
        (
            host.windows.wm_id(1).expect("the parent is live"),
            opened.map(|()| host.windows.wm_id(2).expect("the tool window is live")),
        )
    })
}

#[test]
fn a_tool_window_is_framed_off_the_taskbar_and_leaves_the_keyboard_alone() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, tool) = open_parent_and_tool(
        &mut shell,
        &mut comp,
        &mut windows,
        ((10, 20), (80, 60)),
        None,
    );
    let tool = tool.expect("opens");
    let parent_client = comp.window_client_rect(parent).expect("decorated");
    let client = comp.window_client_rect(tool).expect("framed");
    assert_eq!(
        (client.left(), client.top(), client.width, client.height),
        (parent_client.left() + 10, parent_client.top() + 20, 80, 60),
        "its client lands at the offset from the parent's"
    );
    let frame = comp
        .window_frame(tool)
        .expect("framed by the window manager");
    assert_eq!(frame.title_bar().title(), "Colour");
    assert_eq!(
        frame.title_bar().commands(),
        tairix_controls::TitleBarCommands::Tool
    );
    assert_eq!(
        shell.session().taskbar().tasks().len(),
        1,
        "off the taskbar"
    );
    assert_eq!(shell.router().focused(), Some(parent), "the keyboard stays");
    assert_eq!(
        activation(&comp, tool),
        WindowActivationState::Active,
        "a palette is lit while its family is in front"
    );
    assert!(!shell.router().is_moving(), "no press to carry");
    assert_eq!(comp.family_front(parent), Some(parent));

    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(host.window_retitled(2, "Tools"), Ok(()));
    });
    assert_eq!(
        comp.window_frame(tool)
            .map(|frame| frame.title_bar().title()),
        Some("Tools")
    );

    // A palette the user pressed takes the keyboard, and does not keep it
    // once hidden with its owner.
    let on_tool = client.center();
    let _ = shell.handle(moved(on_tool.x, on_tool.y), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    let _ = shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    assert_eq!(shell.router().focused(), Some(tool));
    assert!(shell.minimize_window(&mut comp, parent));
    assert!(
        !comp.window(tool).is_some_and(tairix_wm::Window::is_visible),
        "hidden with it"
    );
    assert_eq!(shell.router().focused(), None, "and the keyboard with it");
    assert_eq!(
        activation(&comp, tool),
        WindowActivationState::Inactive,
        "and dims once nothing of its family holds the focus"
    );
    assert!(comp.set_visible(parent, true));
    assert!(
        comp.window(tool).is_some_and(tairix_wm::Window::is_visible),
        "and shown with it"
    );
}

/// The moves owed since the last take.
fn owed_moves(windows: &mut SessionWindows) -> Vec<WindowEvent> {
    windows
        .take_owed_events()
        .into_iter()
        .filter(|event| matches!(event, WindowEvent::Moved { .. }))
        .collect()
}

/// Window 1 told it was moved, `held` where the user has hold of it yet.
const fn moved_by(dx: i32, dy: i32, held: bool) -> WindowEvent {
    WindowEvent::Moved {
        window_id: 1,
        dx,
        dy,
        held,
    }
}

#[test]
fn a_window_moved_by_the_desktop_is_told_the_distance_and_of_its_owner_s_own_move_what_it_fell_short(
) {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (0, 0), (8, 8));
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    assert_eq!(owed_moves(&mut windows), [], "where it opened is not told");
    let client = |comp: &Compositor| comp.window_client_rect(parent).expect("shown").origin;
    let start = client(&comp);
    let move_by =
        |shell: &mut DesktopShell, comp: &mut Compositor, windows: &mut SessionWindows, dx, dy| {
            with_window_host(shell, comp, windows, |host| {
                host.window_move_requested(1, dx, dy)
            })
        };
    assert_eq!(move_by(&mut shell, &mut comp, &mut windows, 40, 30), Ok(()));
    assert_eq!(
        client(&comp),
        Point::new(start.x + 40, start.y + 30),
        "its owner's move made"
    );
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    assert_eq!(owed_moves(&mut windows), [], "and not told it");
    let bounds = comp.window(parent).expect("shown").bounds();
    assert!(comp.move_window(
        parent,
        Point::new(bounds.origin.x - 25, bounds.origin.y + 10)
    ));
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    assert_eq!(
        owed_moves(&mut windows),
        [moved_by(-25, 10, false)],
        "the desktop's move told as its distance"
    );
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    assert_eq!(owed_moves(&mut windows), [], "once");
    let before = client(&comp);
    assert_eq!(
        move_by(&mut shell, &mut comp, &mut windows, -100_000, -100_000),
        Ok(())
    );
    let stands = client(&comp);
    assert!(in_reach(&comp, parent), "kept where the user can drag it");
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    assert_eq!(
        owed_moves(&mut windows),
        [moved_by(
            stands.x - (before.x - 100_000),
            stands.y - (before.y - 100_000),
            false
        )],
        "how far short of where its owner had it, so its owner knows where it is"
    );
}

/// The user's hold of a window, by its title bar, over its owner's own moves:
/// they are refused while it lasts, the user's say it lasts, and its end is
/// told once whether or not the user moved the window at all.
#[test]
fn a_window_the_user_has_hold_of_refuses_its_owner_s_move_and_tells_it_when_they_let_go() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (0, 0), (8, 8));
    windows.owe_moves(&mut comp, None);
    let _ = owed_moves(&mut windows);
    let grip = title_bar_grip(&comp, parent);
    let own_move = |shell: &mut DesktopShell, comp: &mut Compositor, windows: &mut _| {
        with_window_host(shell, comp, windows, |host| {
            host.window_move_requested(1, 5, 5)
        })
    };
    let owed = |shell: &DesktopShell, comp: &mut Compositor, windows: &mut SessionWindows| {
        windows.owe_moves(comp, shell.router().wm().grabbed());
        owed_moves(windows)
    };
    let _ = shell.handle(moved(grip.x, grip.y), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(shell.router().wm().grabbed(), Some(parent));
    assert_eq!(
        own_move(&mut shell, &mut comp, &mut windows),
        Err(Errno::SeatBusy)
    );
    assert_eq!(owed(&shell, &mut comp, &mut windows), [], "held yet");
    let _ = shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    assert_eq!(
        owed(&shell, &mut comp, &mut windows),
        [moved_by(0, 0, false)],
        "let go unmoved, which its owner was waiting for"
    );
    assert_eq!(owed(&shell, &mut comp, &mut windows), [], "told once");

    // Each press late enough to be no double click with the last.
    let later = 10 * NANOS_PER_SEC_U64;
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, later);
    let _ = shell.handle(moved(grip.x + 30, grip.y + 8), &mut comp, later);
    let [WindowEvent::Moved {
        dx: 30,
        dy: 8,
        held: true,
        ..
    }] = owed(&shell, &mut comp, &mut windows)[..]
    else {
        panic!("a drag is told as it goes, as one still held");
    };
    let _ = shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    assert_eq!(
        owed(&shell, &mut comp, &mut windows),
        [moved_by(0, 0, false)],
        "and its end"
    );
    assert_eq!(own_move(&mut shell, &mut comp, &mut windows), Ok(()));
    assert_eq!(
        owed(&shell, &mut comp, &mut windows),
        [],
        "an owner's own move is no user's"
    );
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 2 * later);
    assert_eq!(
        own_move(&mut shell, &mut comp, &mut windows),
        Err(Errno::SeatBusy)
    );
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.window_closed(1);
    });
    assert_eq!(
        owed(&shell, &mut comp, &mut windows),
        [],
        "one gone is owed nothing"
    );
}

/// A window of a hosted desktop opens where its program put it on the work
/// area, or as near as the user could have dragged it, and only before it is
/// seen.
#[test]
fn a_window_is_placed_on_the_work_area_before_it_is_shown_and_told_what_it_fell_short() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let placed = |shell: &mut DesktopShell, comp: &mut Compositor, windows: &mut _, x, y| {
        with_window_host(shell, comp, windows, |host| {
            host.window_place_requested(1, x, y)
        })
    };
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.window_opened(
                window_owner(1),
                1,
                &served_mode(320, 240),
                "Edit",
                resizable_sizing(),
            ),
            Ok(())
        );
    });
    let wm = windows.wm_id(1).expect("live");
    let work_area = shell.work_area(&comp).origin;
    let client = |comp: &Compositor| comp.window_client_rect(wm).expect("live").origin;
    assert_eq!(placed(&mut shell, &mut comp, &mut windows, 412, 96), Ok(()));
    assert_eq!(
        client(&comp),
        Point::new(work_area.x + 412, work_area.y + 96)
    );
    windows.owe_moves(&mut comp, None);
    assert_eq!(owed_moves(&mut windows), [], "where it asked");

    assert_eq!(
        placed(&mut shell, &mut comp, &mut windows, 412, 9_000),
        Ok(())
    );
    assert!(in_reach(&comp, wm));
    windows.owe_moves(&mut comp, None);
    assert_eq!(
        owed_moves(&mut windows),
        [moved_by(0, client(&comp).y - work_area.y - 9_000, false)],
        "how far short of there it was kept"
    );

    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.window_presented(
            1,
            &served_mode(320, 240),
            &vec![0u8; 320 * 240 * 4],
            &whole(&served_mode(320, 240)),
        )
    })
    .expect("presented");
    let stands = client(&comp);
    assert_eq!(
        placed(&mut shell, &mut comp, &mut windows, 0, 0),
        Err(Errno::Busy),
        "one the user may have seen is moved, never put"
    );
    assert_eq!(client(&comp), stands);
    assert_eq!(
        with_window_host(&mut shell, &mut comp, &mut windows, |host| {
            host.window_place_requested(9, 0, 0)
        }),
        Err(Errno::NotFound)
    );
}

/// The work area starts past the bar, so a place on it does too.
#[test]
fn a_window_is_placed_from_the_work_area_s_own_corner() {
    for edge in [Edge::Top, Edge::Left] {
        let mut shell = shell_for(TaskbarConfig {
            edge,
            ..TaskbarConfig::bottom_bar(1920, 1080)
        });
        let mut comp = compositor();
        let mut windows = SessionWindows::new();
        with_window_host(&mut shell, &mut comp, &mut windows, |host| {
            assert_eq!(
                host.window_opened(
                    window_owner(1),
                    1,
                    &served_mode(320, 240),
                    "Edit",
                    resizable_sizing(),
                ),
                Ok(())
            );
            assert_eq!(host.window_place_requested(1, 412, 96), Ok(()));
        });
        let corner = shell.work_area(&comp).origin;
        assert_ne!(corner, Point::new(0, 0), "the bar is in the way");
        let wm = windows.wm_id(1).expect("live");
        assert_eq!(
            comp.window_client_rect(wm).expect("live").origin,
            Point::new(corner.x + 412, corner.y + 96)
        );
    }
}

/// Open and map top-level window `id` of `owner`'s.
fn open_mapped(host: &mut ShellWindowHost<'_>, owner: u8, id: u64) {
    let mode = served_mode(64, 48);
    assert_eq!(
        host.window_opened(window_owner(owner), id, &mode, "Window", resizable_sizing()),
        Ok(())
    );
    assert_eq!(
        host.window_presented(id, &mode, &vec![0u8; 64 * 48 * 4], &whole(&mode)),
        Ok(())
    );
}

/// The restack reports owed since the last walk, taken.
fn owed_restacks(windows: &mut SessionWindows, comp: &Compositor) -> Vec<(u64, u32, bool)> {
    windows.owe_restacks(comp);
    windows
        .take_owed_events()
        .into_iter()
        .filter_map(|event| match event {
            WindowEvent::Restacked {
                window_id,
                depth,
                moved,
            } => Some((window_id, depth, moved)),
            _ => None,
        })
        .collect()
}

#[test]
fn each_window_is_told_where_it_stands_among_its_owner_s_and_never_another_s() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    // Back to front: 1 and 2 are one owner's, 3 another's, 4 the first's.
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        for (owner, id) in [(1, 1), (1, 2), (2, 3), (1, 4)] {
            open_mapped(host, owner, id);
        }
    });
    assert_eq!(
        owed_restacks(&mut windows, &comp),
        [(4, 0, true), (3, 0, true), (2, 1, true), (1, 2, true)],
        "every window's first place, front to back, another owner's never counted"
    );
    assert_eq!(owed_restacks(&mut windows, &comp), [], "once");

    // The user raising another application's window changes no window's
    // place among its own owner's but that window's own.
    let third = windows.wm_id(3).expect("live");
    assert!(comp.raise(third));
    assert_eq!(owed_restacks(&mut windows, &comp), [(3, 0, true)]);

    // The user raising one of the first owner's: it is told it was moved,
    // the two it went in front of that they were not.
    let first = windows.wm_id(1).expect("live");
    assert!(comp.raise(first));
    assert_eq!(
        owed_restacks(&mut windows, &comp),
        [(1, 0, true), (4, 1, false), (2, 2, false)]
    );

    // Closing one tells the window that stood behind it.
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.window_closed(4);
    });
    assert_eq!(owed_restacks(&mut windows, &comp), [(2, 1, false)]);
}

#[test]
fn an_owner_restacks_its_windows_among_its_own_never_over_another_application_s() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    // Back to front: 1, then another owner's 3, then 2.
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        for (owner, id) in [(1, 1), (2, 3), (1, 2)] {
            open_mapped(host, owner, id);
        }
    });
    let _ = owed_restacks(&mut windows, &comp);
    let restack = |shell: &mut DesktopShell,
                   comp: &mut Compositor,
                   windows: &mut SessionWindows,
                   (id, anchor): (u64, u64),
                   place| {
        with_window_host(shell, comp, windows, |host| {
            host.window_restack_requested(id, anchor, place)
        })
    };
    let order = |comp: &Compositor, windows: &SessionWindows| -> Vec<u64> {
        comp.stacking()
            .filter_map(|(wm, _)| windows.ipc_id(wm))
            .collect()
    };
    assert_eq!(order(&comp, &windows), [1, 3, 2]);

    // Lifting 1 to in front of 2 would bring it over another application's.
    assert_eq!(
        restack(
            &mut shell,
            &mut comp,
            &mut windows,
            (1, 2),
            StackPlace::InFront
        ),
        Err(Errno::PermissionDenied)
    );
    assert_eq!(
        restack(
            &mut shell,
            &mut comp,
            &mut windows,
            (1, 2),
            StackPlace::Behind
        ),
        Err(Errno::PermissionDenied),
        "directly behind it as much"
    );
    assert_eq!(order(&comp, &windows), [1, 3, 2], "and nothing moved");
    assert_eq!(owed_restacks(&mut windows, &comp), []);

    // Lowering 2 under it is the owner's to do, and told as any change is.
    assert_eq!(
        restack(
            &mut shell,
            &mut comp,
            &mut windows,
            (2, 1),
            StackPlace::Behind
        ),
        Ok(())
    );
    assert_eq!(order(&comp, &windows), [2, 1, 3]);
    assert_eq!(
        owed_restacks(&mut windows, &comp),
        [(1, 0, false), (2, 1, true)]
    );

    // And once its windows are together it arranges them as it likes.
    assert_eq!(
        restack(
            &mut shell,
            &mut comp,
            &mut windows,
            (2, 1),
            StackPlace::InFront
        ),
        Ok(())
    );
    assert_eq!(order(&comp, &windows), [1, 2, 3]);
    assert_eq!(
        restack(
            &mut shell,
            &mut comp,
            &mut windows,
            (9, 1),
            StackPlace::InFront
        ),
        Err(Errno::NotFound),
        "a window it does not have"
    );
}

#[test]
fn nothing_is_restacked_while_the_seat_is_held() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
        open_mapped(host, 1, 2);
        host.seat_held = true;
        assert_eq!(
            host.window_restack_requested(2, 1, StackPlace::Behind),
            Err(Errno::SeatBusy)
        );
    });
}

/// Scroll bars down a window: 2000 pixels of content shown from the top.
const fn tall_bars(place: ScrollBarPlace) -> ScrollBars {
    ScrollBars {
        place,
        vertical: Some(ScrollSpan {
            content: 2000,
            offset: 0,
            line: 16,
        }),
        horizontal: None,
        repeats: true,
    }
}

#[test]
fn a_restored_window_s_bars_widen_its_frame_and_its_client_keeps_its_size() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
    });
    let wm = windows.wm_id(1).expect("live");
    let before = comp.window(wm).expect("live").bounds();
    let _ = windows.take_owed_events();
    let declared = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.scroll_bars_declared(1, &tall_bars(ScrollBarPlace::Beside))
    });
    assert_eq!(declared, Ok(()));
    let after = comp.window(wm).expect("live").bounds();
    assert!(after.width > before.width, "the frame holds the bar");
    assert_eq!(comp.window_client_rect(wm).map(|c| c.width), Some(64));
    assert!(
        !windows
            .take_owed_events()
            .iter()
            .any(|event| matches!(event, WindowEvent::Resized { .. })),
        "and the window is told nothing of a size"
    );
}

#[test]
fn a_maximized_window_keeps_its_place_and_is_told_the_client_its_bars_leave() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
    });
    let wm = windows.wm_id(1).expect("live");
    let work_area = shell.work_area(&comp);
    assert!(comp
        .set_window_size_state(wm, tairix_controls::WindowSizeState::Maximized, work_area)
        .is_some());
    let filled = comp.window(wm).expect("live").bounds();
    let client = comp.window_client_rect(wm).expect("decorated");
    let _ = windows.take_owed_events();
    let declared = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.scroll_bars_declared(1, &tall_bars(ScrollBarPlace::Beside))
    });
    assert_eq!(declared, Ok(()));
    assert_eq!(
        comp.window(wm).expect("live").bounds(),
        filled,
        "its place kept"
    );
    let narrowed = comp.window_client_rect(wm).expect("decorated");
    assert!(narrowed.width < client.width);
    assert!(windows.take_owed_events().contains(&WindowEvent::Resized {
        window_id: 1,
        width_px: narrowed.width,
        height_px: narrowed.height,
        state: tairix_controls::WindowSizeState::Maximized,
    }));
}

#[test]
fn a_maximized_window_whose_bars_moved_under_a_press_is_told_its_client_when_it_ends() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
        assert_eq!(
            host.scroll_bars_declared(1, &tall_bars(ScrollBarPlace::Over)),
            Ok(())
        );
    });
    let wm = windows.wm_id(1).expect("live");
    let work_area = shell.work_area(&comp);
    assert!(comp
        .set_window_size_state(wm, tairix_controls::WindowSizeState::Maximized, work_area)
        .is_some());
    let client = comp.window_client_rect(wm).expect("decorated");
    let bar = comp
        .window(wm)
        .and_then(tairix_wm::Window::viewport)
        .and_then(|viewport| viewport.layout(client).vertical)
        .expect("a bar");
    let _ = shell.handle(moved(bar.left() + 4, bar.bottom() - 20), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.scroll_bars_declared(1, &tall_bars(ScrollBarPlace::Beside)),
            Ok(())
        );
    });
    let _ = windows.take_owed_events();
    let _ = shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    windows.owe_rebanded(&mut comp);
    let narrowed = comp.window_client_rect(wm).expect("decorated");
    assert!(narrowed.width < client.width);
    assert_eq!(
        windows.take_owed_events(),
        [WindowEvent::Resized {
            window_id: 1,
            width_px: narrowed.width,
            height_px: narrowed.height,
            state: tairix_controls::WindowSizeState::Maximized,
        }]
    );
}

#[test]
fn a_close_its_application_does_not_support_leaves_the_title_band() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
    });
    let wm = windows.wm_id(1).expect("live");
    let close = |comp: &Compositor| {
        let bounds = comp.window(wm).expect("live").bounds();
        let scale = comp.scale();
        let frame = comp.window_frame(wm).expect("decorated");
        let band = frame.layout(bounds, scale, comp.theme()).title_bar;
        let layout = frame.title_bar().layout(band, scale, comp.theme());
        let seated = layout.controls().iter();
        seated
            .copied()
            .find_map(|(kind, cell)| (kind == WindowControlKind::Close).then(|| cell.center()))
    };
    let was = close(&comp).expect("every command until it says otherwise");
    let declared = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.furniture_declared(
            1,
            WindowFurniture {
                closes: false,
                ..WindowFurniture::ALL
            },
        )
    });
    assert_eq!(declared, Ok(()));
    assert!(comp.has_damage(), "the band is drawn without it");
    assert_eq!(close(&comp), None);
    let _ = shell.handle(moved(was.x, was.y), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    let released = shell.handle(PRIMARY_RELEASE, &mut comp, 0);
    assert!(
        !matches!(
            released,
            crate::ShellOutcome::WindowManager(InputResponse::WindowControl {
                control: WindowControlKind::Close,
                ..
            })
        ),
        "{released:?}"
    );
}

#[test]
fn a_window_without_a_title_band_keeps_its_client_and_loses_the_band() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
    });
    let wm = windows.wm_id(1).expect("live");
    let titled = comp.window(wm).expect("live").bounds();
    let declared = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.furniture_declared(
            1,
            WindowFurniture {
                titled: false,
                ..WindowFurniture::ALL
            },
        )
    });
    assert_eq!(declared, Ok(()));
    let bare = comp.window(wm).expect("live").bounds();
    assert!(bare.height < titled.height);
    assert_eq!(
        comp.window_client_rect(wm).map(|client| client.height),
        Some(48)
    );
}

#[test]
fn a_window_with_no_frame_has_nowhere_to_hold_bars() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let refused = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.layer_opened(
                window_owner(1),
                2,
                &served_mode(32, 32),
                40,
                40,
                LayerDepth::Above,
            ),
            Ok(())
        );
        host.scroll_bars_declared(2, &tall_bars(ScrollBarPlace::Over))
    });
    assert_eq!(refused, Err(Errno::NotSupported));
}

/// A layer surface grows no larger by a resize than it may be opened: a refusal
/// leaves it the size it was.
#[test]
fn a_layer_surface_is_resized_only_within_the_bound_it_opens_in() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let max = tairix_abi::window_ipc::DESKTOP_LAYER_MAX_SIDE_LOGICAL;
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        let opened = host.layer_opened(
            window_owner(1),
            2,
            &served_mode(32, 32),
            40,
            40,
            LayerDepth::Above,
        );
        assert_eq!(opened, Ok(()));
        for (size, resized) in [
            ((max, 48), Ok(())),
            ((max + 1, 48), Err(Errno::LengthOutOfRange)),
            ((48, max + 1), Err(Errno::LengthOutOfRange)),
        ] {
            let resize = host.window_resized(2, &served_mode(size.0, size.1), None);
            assert_eq!(resize, resized, "{size:?}");
        }
    });
    let wm = windows.wm_id(2).expect("live");
    let size = comp.window(wm).map(tairix_wm::Window::client_size);
    assert_eq!(size, Some((max, 48)));
}

#[test]
fn a_layer_surface_s_own_placement_is_never_told_it_as_a_move_or_a_place() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
        assert_eq!(
            host.layer_opened(
                window_owner(1),
                2,
                &served_mode(32, 32),
                40,
                40,
                LayerDepth::Above,
            ),
            Ok(())
        );
    });
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    let _ = owed_restacks(&mut windows, &comp);
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(host.layer_placed(2, 90, 70, LayerDepth::Below), Ok(()));
    });
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    let told = windows.take_owed_events();
    assert!(
        !told.iter().any(|event| event.window_id() == Some(2)),
        "{told:?}"
    );
    assert_eq!(
        owed_restacks(&mut windows, &comp),
        [],
        "nor its owner's window told the surface as a neighbour"
    );
}

#[test]
fn a_second_layer_surface_leaves_the_first_placed_by_depth() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        for (owner, window_id, x) in [(1, 2, 40), (2, 3, 200)] {
            assert_eq!(
                host.layer_opened(
                    window_owner(owner),
                    window_id,
                    &served_mode(32, 32),
                    x,
                    40,
                    LayerDepth::Above,
                ),
                Ok(())
            );
        }
    });
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    let _ = owed_restacks(&mut windows, &comp);
    let _ = windows.take_owed_events();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(host.layer_placed(2, 90, 70, LayerDepth::Below), Ok(()));
    });
    windows.owe_moves(&mut comp, shell.router().wm().grabbed());
    let told = windows.take_owed_events();
    assert!(
        !told
            .iter()
            .any(|event| matches!(event.window_id(), Some(2 | 3))),
        "{told:?}"
    );
    assert_eq!(owed_restacks(&mut windows, &comp), []);
}

/// Whether an attached-window refusal was recorded against the process the
/// kernel attests rather than only the name a bar slot shows.
struct NamesProcess(core::sync::atomic::AtomicBool);

impl Sink for NamesProcess {
    fn write_event(&self, event: &Event<'_>) {
        let process = event.fields.iter().find(|field| field.key == "process");
        let named = process.is_some_and(|field| {
            matches!(field.value, tairix_log::FieldValue::Str(hex)
                if hex.len() == tairix_abi::PROC_ID_HEX_LEN)
        });
        if event.id == crate::windows::ATTACHED_REFUSED && named {
            self.0.store(true, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[test]
fn a_refused_attached_window_is_recorded_against_the_attested_process() {
    static NAMED: NamesProcess = NamesProcess(core::sync::atomic::AtomicBool::new(false));
    let mut shell = shell_audited(TaskbarConfig::bottom_bar(1920, 1080), &NAMED);
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let refused = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.foreign_desktop_admitted(
            window_owner(1),
            None,
            tairix_window::HostedAsk::AttachedWindow,
        )
    });
    assert_eq!(refused, Err(Errno::PermissionDenied));
    assert!(NAMED.0.load(core::sync::atomic::Ordering::Relaxed));
}

#[test]
fn a_window_the_user_carries_or_fills_the_screen_with_is_not_moved_by_its_owner() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (0, 0), (8, 8));
    let refused = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.seat_held = true;
        host.window_move_requested(1, 10, 10)
    });
    assert_eq!(refused, Err(Errno::SeatBusy), "the seat held");
    let work_area = shell.work_area(&comp);
    assert!(comp
        .set_window_size_state(
            parent,
            tairix_controls::WindowSizeState::Maximized,
            work_area
        )
        .is_some());
    let refused = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.window_move_requested(1, 10, 10)
    });
    assert_eq!(refused, Err(Errno::Busy), "filling the work area");
}

#[test]
fn a_window_the_user_is_moving_is_not_moved_by_its_owner() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
        open_mapped(host, 2, 2);
    });
    let carried = windows.wm_id(1).expect("live");
    let client = comp.window_client_rect(carried).expect("decorated");
    let at = Point::new(client.left() + 10, client.top() + 10);
    comp.raise(carried);
    let _ = shell.handle(moved(at.x, at.y), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert!(shell.begin_move(&comp));
    assert_eq!(shell.router().wm().moving(), Some(carried));
    let (refused, other) = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        (
            host.window_move_requested(1, 10, 10),
            host.window_move_requested(2, 10, 10),
        )
    });
    assert_eq!(refused, Err(Errno::SeatBusy));
    assert_eq!(other, Ok(()), "only the carried window is the user's");
}

#[test]
fn a_window_the_user_is_resizing_is_not_moved_by_its_owner() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        open_mapped(host, 1, 1);
    });
    let resized = windows.wm_id(1).expect("live");
    let bounds = comp.window(resized).expect("live").bounds();
    let edge = Point::new(bounds.right() - 1, bounds.top() + 4);
    let _ = shell.handle(moved(edge.x, edge.y), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(shell.router().wm().resizing(), Some(resized));
    let refused = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.window_move_requested(1, 10, 10)
    });
    assert_eq!(refused, Err(Errno::SeatBusy));
}

#[test]
fn a_tool_window_torn_out_under_a_held_press_follows_it_and_reports_its_moves() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (0, 0), (8, 8));
    let client = comp.window_client_rect(parent).expect("decorated");
    let held = Point::new(client.left() + 30, client.top() + 40);
    let _ = shell.handle(moved(held.x, held.y), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    let spec = tairix_window::ToolSpec {
        transient: tairix_window::TransientSpec {
            parent_window_id: 1,
            shm_handle: 0,
            event_endpoint: 0,
            frame_count: 1,
            surface: served_mode(80, 60),
        },
        offset_x: 400,
        offset_y: 400,
        carry: Some(40),
        title: tairix_abi::window_ipc::WindowTitle::new("Tools").expect("a title"),
        sizing: tairix_window::WindowSizing::Fixed,
    };
    let tool = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(host.tool_opened(3, &spec), Ok(()));
        host.windows.wm_id(3).expect("live")
    });
    assert!(shell.router().is_moving(), "the press carries it");
    assert_eq!(
        shell.router().pressed_in(),
        None,
        "and the parent holds it no more"
    );
    let span = comp.window_drag_surface(tool).expect("a band");
    let tool_client = comp.window_client_rect(tool).expect("framed");
    assert_eq!(
        held.x,
        tool_client.left() + 40,
        "held where it asked along the band"
    );
    assert!(span.contains(held), "by its band, halfway down");

    // Over the parent's own content the owner is told where; off it, not.
    let over = Point::new(client.left() + 200, client.top() + 150);
    let _ = shell.handle(moved(over.x, over.y), &mut comp, 0);
    assert_eq!(
        tool_move_event(tool, false, over, &comp, &windows),
        Some(WindowEvent::ToolMoved {
            window_id: 3,
            over: ToolOver::Parent { x: 200, y: 150 },
            ended: false,
        })
    );
    let off = Point::new(client.right() + 20, client.top() + 10);
    let _ = shell.handle(moved(off.x, off.y), &mut comp, 0);
    assert_eq!(
        tool_move_event(tool, true, off, &comp, &windows),
        Some(WindowEvent::ToolMoved {
            window_id: 3,
            over: ToolOver::Elsewhere,
            ended: true,
        })
    );
    assert_eq!(
        shell.handle(PRIMARY_RELEASE, &mut comp, 0),
        crate::ShellOutcome::WindowManager(InputResponse::MoveEnded { window: tool })
    );
    assert_eq!(
        tool_move_event(parent, true, off, &comp, &windows),
        None,
        "only a tool window"
    );
}

/// A tool window's move the seat takes away is over, let go over nothing:
/// its owner clears any dock it marked and docks nothing.
#[test]
fn a_yielded_tool_window_move_is_owed_its_end_over_nothing() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (0, 0), (8, 8));
    let client = comp.window_client_rect(parent).expect("decorated");
    let _ = shell.handle(moved(client.left() + 30, client.top() + 40), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    let spec = tairix_window::ToolSpec {
        transient: tairix_window::TransientSpec {
            parent_window_id: 1,
            shm_handle: 0,
            event_endpoint: 0,
            frame_count: 1,
            surface: served_mode(80, 60),
        },
        offset_x: 400,
        offset_y: 400,
        carry: Some(40),
        title: tairix_abi::window_ipc::WindowTitle::new("Tools").expect("a title"),
        sizing: tairix_window::WindowSizing::Fixed,
    };
    let tool = with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(host.tool_opened(3, &spec), Ok(()));
        host.windows.wm_id(3).expect("live")
    });
    let _ = shell.handle(moved(client.left() + 200, client.top() + 150), &mut comp, 0);

    shell.yield_pointer(&mut comp);
    let abandoned = shell.take_abandoned();
    assert_eq!(abandoned.moved, Some(tool));
    assert_eq!(
        tool_move_abandoned_event(tool, &windows),
        Some(WindowEvent::ToolMoved {
            window_id: 3,
            over: ToolOver::Elsewhere,
            ended: true,
        })
    );
    assert_eq!(
        tool_move_abandoned_event(parent, &windows),
        None,
        "only a tool window"
    );
    assert_eq!(
        shell.take_abandoned(),
        tairix_wm::Abandoned::default(),
        "owed once"
    );
    assert!(!shell.router().is_moving());
}

#[test]
fn no_tool_window_opens_while_the_seat_is_held() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    open_parent_and_popup(&mut shell, &mut comp, &mut windows, (0, 0), (8, 8));
    let spec = tairix_window::ToolSpec {
        transient: tairix_window::TransientSpec {
            parent_window_id: 1,
            shm_handle: 0,
            event_endpoint: 0,
            frame_count: 1,
            surface: served_mode(80, 60),
        },
        offset_x: 0,
        offset_y: 0,
        carry: None,
        title: tairix_abi::window_ipc::WindowTitle::new("Tools").expect("a title"),
        sizing: tairix_window::WindowSizing::Fixed,
    };
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let mut apps = AppBarService::new();
    let mut unserved = Unserved::new();
    let mut host = ShellWindowHost {
        seat_held: true,
        ..unserved.host(
            (&mut shell, &mut comp, &mut windows),
            &mut picker,
            &mut apps,
        )
    };
    assert_eq!(host.tool_opened(3, &spec), Err(Errno::SeatBusy));
    assert_eq!(host.windows.wm_id(3), None);
}

/// The clipboard answers only the window the user is working in: the one
/// holding the keyboard that the seat last carried a key or a button press
/// to. A window that took the keyboard by opening has had nothing from the
/// user and is refused, as is every other, before the clipboard is reached.
#[test]
fn only_the_window_the_user_is_working_in_reaches_the_clipboard() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    let focused = shell
        .router()
        .focused()
        .and_then(|wm| windows.ipc_id(wm))
        .expect("a window has the keyboard");
    let other = if focused == 1 { 2 } else { 1 };
    let region = tairix_window::ClientRegion::of(window_owner(1), 7);
    let answers =
        |windows: &mut SessionWindows, shell: &mut DesktopShell, comp: &mut Compositor| {
            with_window_host(shell, comp, windows, |host| {
                [focused, other].map(|id| {
                    let got = host.clipboard_get(id, region).err();
                    let set = host.clipboard_set(id, region, 1, ClipboardKind::Text).err();
                    assert_eq!(got, set, "window {id}");
                    got
                })
            })
        };
    let refused = Some(Errno::PermissionDenied);
    let reached = Some(Errno::NotSupported);

    assert_eq!(
        answers(&mut windows, &mut shell, &mut comp),
        [refused, refused],
        "the keyboard alone, taken by opening, is not the user's act"
    );

    windows.note_delivered(&WindowEvent::Pointer {
        window_id: focused,
        x: 1,
        y: 1,
        action: PointerAction::Pressed(tairix_abi::input::PointerButtonCode::Primary),
        modifiers: tairix_abi::input::Modifiers::default(),
        at_ns: 0,
    });
    assert_eq!(
        answers(&mut windows, &mut shell, &mut comp),
        [reached, refused]
    );

    windows.note_delivered(&WindowEvent::Pointer {
        window_id: focused,
        x: 2,
        y: 2,
        action: PointerAction::Moved,
        modifiers: tairix_abi::input::Modifiers::default(),
        at_ns: 0,
    });
    assert_eq!(
        answers(&mut windows, &mut shell, &mut comp),
        [reached, refused],
        "a motion sample is no new act"
    );

    // A release, or a key that typed nothing, reaching another window is no
    // act of the user's in it: a window that opened under a held key sees its
    // release.
    let modifiers = tairix_abi::input::Modifiers::default();
    for key in [
        tairix_abi::input::KeyInput::Released {
            key: Some(tairix_abi::input::KeyValue::Char('a')),
            modifiers,
            physical: tairix_abi::input::PhysicalKey::A,
        },
        tairix_abi::input::KeyInput::Released {
            key: None,
            modifiers,
            physical: tairix_abi::input::PhysicalKey::LEFT_SHIFT,
        },
    ] {
        windows.note_delivered(&WindowEvent::Key {
            window_id: other,
            key,
        });
        assert_eq!(
            answers(&mut windows, &mut shell, &mut comp),
            [reached, refused],
            "{key:?} is no new act"
        );
    }

    windows.note_delivered(&WindowEvent::Key {
        window_id: other,
        key: tairix_abi::input::KeyInput::Pressed {
            key: Some(tairix_abi::input::KeyValue::Char('a')),
            modifiers,
            physical: tairix_abi::input::PhysicalKey::A,
        },
    });
    assert_eq!(
        answers(&mut windows, &mut shell, &mut comp),
        [refused, refused],
        "the user moved on to a window that does not hold the keyboard"
    );
}

/// An application cannot open a menu under a carried drag: the chain would
/// take the release that drops the drag, and the user's next click with it.
#[test]
fn no_application_menu_opens_under_a_carried_drag() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    let client = comp.window_client_rect(parent).expect("decorated");
    let inside = Point::new(
        client.left() + i32::try_from(client.width / 2).expect("small"),
        client.top() + i32::try_from(client.height / 2).expect("small"),
    );
    let _ = shell.handle(moved(inside.x, inside.y), &mut comp, 0);
    let _ = shell.handle(PRIMARY_PRESS, &mut comp, 0);
    assert_eq!(
        shell.router().pressed_in(),
        Some(parent),
        "a press held in content"
    );
    shell
        .begin_drag(&mut comp, 1, parent, crate::drain_tests::notes())
        .expect("carried");
    let mut menu = MenuChain::new();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let mut apps = AppBarService::new();
    let mut rows = AppMenu::EMPTY;
    rows.push(AppMenuRow::Item(AppMenuItem::new(
        AppMenuItemId::new(1).expect("non-zero"),
        AppMenuLabel::new("Cut").expect("short"),
        AppMenuSymbol::Open,
    )))
    .expect("fits");
    let mut unserved = Unserved::new();
    let mut host = ShellWindowHost {
        menu: &mut menu,
        ..unserved.host(
            (&mut shell, &mut comp, &mut windows),
            &mut picker,
            &mut apps,
        )
    };
    let anchor = WindowRegion::new(0, 0, 10, 10).expect("an anchor");
    assert_eq!(
        host.menu_open_requested(
            MENU_CLIENT,
            MenuAnchor::Window {
                window_id: 1,
                region: anchor
            },
            5,
            &rows
        ),
        Ok(())
    );
    assert!(!menu.is_open());
    assert_eq!(
        menu.take_answers(),
        alloc::vec![(
            ChainOwner::App {
                client: MENU_CLIENT,
                owner: MenuOwner::Window(1),
                open_id: 5,
                revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
            },
            ChainAnswer::Ended(ChainOutcome::Refused(MenuRefusal::SeatBusy))
        )]
    );
}

/// A window's restate is its open's own: one naming another open restates
/// nothing, and the revision it names is what every later answer carries.
#[test]
fn a_window_restate_names_the_revision_its_chains_answers_carry_from_then_on() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let _ = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        let mut rows = AppMenu::EMPTY;
        rows.push(AppMenuRow::Item(
            AppMenuItem::new(
                AppMenuItemId::new(1).expect("non-zero"),
                AppMenuLabel::new("Wrap").expect("short"),
                AppMenuSymbol::Open,
            )
            .repeatable(),
        ))
        .expect("fits");
        let anchor = WindowRegion::new(0, 0, 10, 10).expect("an anchor");
        assert_eq!(
            host.menu_open_requested(
                MENU_CLIENT,
                MenuAnchor::Window {
                    window_id: 1,
                    region: anchor
                },
                5,
                &rows
            ),
            Ok(())
        );
        let owner = |revision| ChainOwner::App {
            client: MENU_CLIENT,
            owner: MenuOwner::Window(1),
            open_id: 5,
            revision,
        };
        assert_eq!(
            host.menu.owner(),
            Some(&owner(tairix_abi::window_ipc::MENU_OPEN_REVISION))
        );
        assert_eq!(
            host.menu_restate_requested(MENU_CLIENT, MenuOwner::Window(1), (6, 3), &rows),
            Ok(())
        );
        assert_eq!(
            host.menu.owner(),
            Some(&owner(tairix_abi::window_ipc::MENU_OPEN_REVISION)),
            "another open's restate finds no chain of its own"
        );
        assert_eq!(
            host.menu_restate_requested(MENU_CLIENT, MenuOwner::Window(1), (5, 3), &rows),
            Ok(())
        );
        assert_eq!(host.menu.owner(), Some(&owner(3)));
        assert_eq!(
            host.menu_restate_requested(MENU_CLIENT, MenuOwner::Window(1), (5, 4), &AppMenu::EMPTY),
            Err(Errno::OutOfRange),
            "rows that show nothing are refused"
        );
        assert_eq!(host.menu.owner(), Some(&owner(3)), "and change nothing");
        assert!(host.menu.dismiss());
        assert_eq!(
            host.menu.take_answers(),
            alloc::vec![(owner(3), ChainAnswer::Ended(ChainOutcome::Dismissed))]
        );
        assert_eq!(
            host.menu_restate_requested(MENU_CLIENT, MenuOwner::Window(1), (5, 5), &rows),
            Ok(()),
            "a restate crossing the answer is no fault"
        );
    });
}

/// An application's pointer shape lands on its own compositor window, and a
/// window the session does not know is refused rather than guessed at.
#[test]
fn a_set_cursor_request_reaches_the_window_it_names() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(host.cursor_set(1, CursorShape::Text), Ok(()));
        assert_eq!(host.cursor_set(99, CursorShape::Text), Err(Errno::NotFound));
    });
    assert_eq!(
        comp.window_cursor(parent),
        Some(tairix_wm::CursorHint::Shape(tairix_theme::CursorKind::Text))
    );
}

/// A session that is leaving asks each application's own window to close,
/// never a popup: a popup is its parent's to dismiss and goes with it.
#[test]
fn only_a_top_level_window_is_one_a_leaving_session_asks_to_close() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    assert_eq!(windows.top_level().collect::<Vec<u64>>(), [1]);
}

#[test]
fn a_popup_opens_undecorated_over_its_parent_and_off_the_taskbar() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();

    let (parent, popup) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));

    // Placed against the parent's *client* origin, which is what the app's
    // own coordinates are relative to — never the decorated outer bounds.
    let client = comp.window_client_rect(parent).expect("parent client");
    let bounds = comp.window(popup).expect("popup is live").bounds();
    assert_eq!(
        (bounds.left(), bounds.top()),
        (client.left() + 10, client.top() + 20)
    );
    assert_eq!((bounds.width, bounds.height), (100, 80));

    // Undecorated: no frame furniture at all, so the whole window is client.
    assert!(comp.window_frame(popup).is_none(), "a popup wears no frame");
    assert_eq!(
        comp.window_client_rect(popup),
        Some(bounds),
        "an undecorated popup reserves no band around its content"
    );

    // Not a task: the bar lists the parent alone.
    assert_eq!(shell.session().taskbar().tasks().len(), 1);
    assert!(shell.tasks().task_for(popup).is_none());

    // Above its parent, and routed back to the app under its own id.
    assert_eq!(
        comp.window_at(Point::new(bounds.left() + 1, bounds.top() + 1)),
        Some(popup)
    );
    assert_eq!(windows.ipc_id(popup), Some(2));
}

#[test]
fn a_popup_is_clamped_wholly_onto_the_screen() {
    let (mut shell, mut comp) = headless_desktop();
    let mut windows = SessionWindows::new();
    let screen = comp.screen_rect();

    // An offset that would hang the popup off the bottom-right corner.
    let (_, popup) = open_parent_and_popup(
        &mut shell,
        &mut comp,
        &mut windows,
        (screen.width.cast_signed(), screen.height.cast_signed()),
        (200, 100),
    );

    let bounds = comp.window(popup).expect("popup is live").bounds();
    assert_eq!(
        (bounds.left(), bounds.top()),
        (screen.right() - 200, screen.bottom() - 100),
        "the whole popup is pulled back onto the screen"
    );
}

#[test]
fn a_popup_for_an_unknown_parent_is_refused() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();

    let before = comp.window_count();
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.popup_opened(2, 99, 0, 0, &served_mode(100, 80)),
            Err(Errno::NotFound),
            "a parent the session has no window for places nothing"
        );
    });

    assert!(windows.wm_id(2).is_none(), "no record was committed");
    assert_eq!(comp.window_count(), before, "no window was opened");
}

#[test]
fn closing_a_popup_leaves_its_parent_and_its_task_alone() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, popup) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));

    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.window_closed(2);
    });

    assert!(comp.window(popup).is_none(), "the popup surface is gone");
    assert!(windows.wm_id(2).is_none());
    assert!(comp.window(parent).is_some(), "the parent stands");
    assert_eq!(
        shell.session().taskbar().tasks().len(),
        1,
        "the parent's task is untouched"
    );

    // And the parent then leaves through the task path, taking its entry.
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.window_closed(1);
    });
    assert!(comp.window(parent).is_none());
    assert!(shell.session().taskbar().tasks().is_empty());
}

/// A popup is opened as its parent's transient, so the window manager keeps
/// the pair together by itself. The session re-asserts nothing per frame: it
/// is the restack that holds the arrangement, wherever the raise comes from.
#[test]
fn a_popup_is_glued_above_its_parent_by_every_restack() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, popup) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (200, 160));
    let bounds = comp.window(popup).expect("popup is live").bounds();
    let over_popup = Point::new(bounds.left() + 1, bounds.top() + 1);
    let client = comp.window_client_rect(parent).expect("parent client");

    // A third window opened over the pair is simply in front of both: the
    // popup is buried *with* its parent, never separated from it.
    let intruder = shell
        .open_window(&mut comp, bounds.origin, app_surface(), "Intruder")
        .expect("opens");
    assert_eq!(comp.window_at(over_popup), Some(intruder));

    // Raising the parent — a click on the terminal, the taskbar activating
    // its task — brings its popup back with it, still directly above it.
    assert!(comp.raise(parent));
    assert_eq!(
        comp.window_at(over_popup),
        Some(popup),
        "the pair rose as a unit, popup on top"
    );
    // Directly above: a point the parent covers but the popup does not is
    // the parent's, so nothing landed between them.
    assert_eq!(comp.window_at(client.origin), Some(parent));

    // And the intruder raised again takes the front from both of them
    // without ever slipping between them.
    assert!(comp.raise(intruder));
    assert_eq!(comp.window_at(over_popup), Some(intruder));
    assert!(comp.raise(popup), "a raise of the popup arranges the pair");
    assert_eq!(comp.window_at(over_popup), Some(popup));
    assert_eq!(comp.window_at(client.origin), Some(parent));
}

/// Hovering an open menu is the frame the desktop draws most often: the app
/// repaints its popup, and *nothing else about the screen changes*. With a
/// translucent, backdrop-blurred parent — a terminal set to frosted glass —
/// that frame must cost the popup's rectangle and no more, or every pointer
/// sample re-blurs a whole window.
#[test]
fn hovering_an_open_popup_repaints_only_the_popup() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, popup) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (200, 160));
    assert!(comp.set_opacity(parent, 128));
    assert!(comp.set_backdrop_blur(parent, 8));
    comp.composite();
    assert!(!comp.has_damage(), "the opening frame has been drained");

    // The app redraws its menu row and presents it; the session serves that
    // present exactly as the serve loop does.
    let popup_bounds = comp.window(popup).expect("popup is live").bounds();
    let content = comp
        .window_client_rect(popup)
        .expect("the popup has a client");
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.window_presented(
                2,
                &served_mode(popup_bounds.width, popup_bounds.height),
                &vec![0x40; (popup_bounds.width * popup_bounds.height * 4) as usize],
                &whole(&served_mode(popup_bounds.width, popup_bounds.height)),
            ),
            Ok(())
        );
    });

    let damage = comp.composite();
    assert_eq!(
        damage.rects(),
        &[content],
        "the hover repainted more than the popup itself"
    );
    assert_eq!(
        comp.frame_stats().blur_px,
        0,
        "the parent's frosted backdrop was thrown away and blurred again"
    );
}

/// The whole point of the frame deadline, driven exactly as the serve loop
/// drives it: a hand on the mouse delivers samples several times faster than
/// any screen shows a frame, and each one moves the cursor and so damages the
/// screen. Compositing per sample would spend a whole frame's blending on
/// pixels the next sample overwrites.
#[test]
fn a_flood_of_pointer_samples_inside_one_period_is_one_composite() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut pacer = FramePacer::new();

    // The bar coming up is the desktop's first frame, and a first frame is
    // admitted at once.
    shell.present(&mut comp);
    assert!(pacer.admit(0, comp.has_damage(), true, RefreshRate::ASSUMED));
    comp.composite();
    assert!(!comp.has_damage(), "the opening frame has been drained");

    // Sixteen samples crossing the bar, all inside one frame period.
    let step = RefreshRate::ASSUMED.frame_ns() / 16;
    let mut composites = 0u32;
    let mut outcomes = Vec::new();
    for sample in 1..=16i32 {
        let at = u64::try_from(sample).expect("a positive sample") * step;
        shell
            .pump(
                &mut MemoryInput::new(&[moved(24 + sample * 8, 1060)]),
                &mut comp,
                at,
                &mut outcomes,
            )
            .expect("the in-memory source never faults");
        assert!(comp.has_damage(), "sample {sample} changed nothing");
        if pacer.admit(at, comp.has_damage(), true, RefreshRate::ASSUMED) {
            comp.composite();
            composites += 1;
        }
    }
    assert_eq!(
        composites, 0,
        "a sample inside the period composited a frame of its own"
    );

    // What the flood accumulated reaches the screen on the deadline the pacer
    // armed for it, not on some later unrelated wake — and the park folds back
    // to indefinite once it has.
    let last_ns = 16 * step;
    let due = pacer.park_deadline_ns(last_ns, NO_TIMEOUT_NS, RefreshRate::ASSUMED);
    assert!(due > 0, "a deadline of nothing would be a busy poll");
    assert!(
        due < RefreshRate::ASSUMED.frame_ns(),
        "one period at most, not {due}ns"
    );
    assert!(pacer.admit(last_ns + due, comp.has_damage(), true, RefreshRate::ASSUMED));
    assert!(
        !comp.composite().is_empty(),
        "the held frame reached the screen having drawn nothing"
    );
    assert_eq!(
        pacer.park_deadline_ns(last_ns + due, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS
    );
}

// ---- the desktop's reveal from black ----

/// The instant a test session starts. Well clear of zero, so anything that
/// silently read an unset clock instead of this one could not pass by
/// accident.
const SESSION_START_NS: u64 = 9_000_000_000;

/// A finite park some other part of the loop already asked for, so a test can
/// show that a settled animation neither shortens it nor replaces it.
const OTHER_PARK_NS: u64 = 7_000_000;

/// A dark theme that animates nothing, for the reduced-motion path.
fn still_dark() -> Theme {
    let base = Theme::dark();
    Theme::new(
        ThemeId(101),
        "Still Dark",
        Appearance::Dark,
        *base.palette(),
        *base.metrics(),
        *base.fonts(),
        base.cursors().clone(),
        base.motion().with_reduced_motion(true),
        base.density(),
        base.contrast(),
    )
}

/// Walk `timeline` exactly as the run loop does — waking only when it asks to
/// — and collect the instants it wakes at. The last is its end, so a test
/// reads its span off the theme instead of spelling a duration of its own.
///
/// A running timeline asks for its terminal frame the moment the span runs
/// out; the loop draws that frame and settles, so the walk ends on it rather
/// than asking again from the instant it already stands at.
fn motion_wakes(timeline: Timeline, start_ns: u64) -> Vec<u64> {
    let mut at = start_ns;
    let mut wakes = Vec::new();
    while let Some(delta) = timeline
        .next_frame_in(at, RefreshRate::ASSUMED)
        .filter(|delta| *delta > 0)
    {
        at = at.saturating_add(delta);
        wakes.push(at);
    }
    wakes
}

/// The session fade `comp`'s own theme asks for, and the instants a loop
/// driving it from [`SESSION_START_NS`] would wake at.
fn session_fade(comp: &Compositor) -> (Timeline, Vec<u64>) {
    let span = comp
        .theme()
        .motion()
        .duration(MotionInteraction::SessionFade);
    assert!(span > 0, "the shipped theme fades a session in");
    let timeline = Timeline::start(SESSION_START_NS, span);
    let wakes = motion_wakes(timeline, SESSION_START_NS);
    assert!(!wakes.is_empty(), "a running fade wakes at least once");
    (timeline, wakes)
}

/// The fade of a session that arrives on `comp`'s screen at [`SESSION_START_NS`].
fn arriving(comp: &mut Compositor) -> ScreenFade {
    let mut fade = ScreenFade::dark(SESSION_START_NS, comp);
    fade.arrive(SESSION_START_NS, comp);
    fade
}

/// A display that refuses every frame it is handed, so a test can prove a
/// fade nobody could put on screen still ends fully revealed.
struct RefusingDisplay {
    mode: DisplayMode,
    refusals: u32,
}

impl Presenter for RefusingDisplay {
    fn mode(&self) -> DisplayMode {
        self.mode
    }

    fn ready(&self) -> bool {
        true
    }

    fn present(&mut self, _frame: &[u8], _damage: &[DamageRect]) -> Result<(), DriverError> {
        self.refusals += 1;
        Err(DriverError::DeviceFault)
    }

    fn set_power(&mut self, _power: DisplayPower) -> Result<(), DriverError> {
        Ok(())
    }
}

/// Keeps every record it is handed, so a test can count the desktop's
/// one-shot reveal witness and check the exact text a log consumer keys on.
struct RecordingSink {
    events: RefCell<Vec<(u32, String)>>,
}

impl RecordingSink {
    fn new() -> Self {
        Self {
            events: RefCell::new(Vec::new()),
        }
    }

    /// How many reveal witnesses have been recorded, by id *and* rendered
    /// text — the vertical keys on the text, so a test that ignored it could
    /// pass while the gate it stands for never fired.
    fn witnesses(&self) -> usize {
        self.events
            .borrow()
            .iter()
            .filter(|(id, message)| {
                *id == DESKTOP_REVEALED.0 && message.as_str() == DESKTOP_REVEALED_MESSAGE
            })
            .count()
    }
}

impl Sink for RecordingSink {
    fn write_event(&self, event: &Event<'_>) {
        self.events
            .borrow_mut()
            .push((event.id.0, String::from(event.message)));
    }
}

/// The screen stays black while the session is still being brought up, however long that
/// takes, asking for no frame and announcing nothing; the fade then runs its whole span
/// from there.
///
/// Regression: the fade began with the first frame, and its first steps went by while
/// the session bound its endpoints and started its programs.
#[test]
fn a_session_still_being_brought_up_spends_none_of_its_fade() {
    let mut comp = compositor();
    let sink = RecordingSink::new();
    let mut fade = ScreenFade::dark(SESSION_START_NS, &mut comp);
    assert_eq!(comp.reveal(), 0);
    fade.presented(SESSION_START_NS, false, &sink);
    let ready = SESSION_START_NS + 700_000_000;
    assert_eq!(
        fade.park_deadline_ns(ready, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS
    );
    assert!(!fade.advance(ready, &mut comp));
    assert_eq!((comp.reveal(), sink.witnesses()), (0, 0));

    fade.arrive(ready, &mut comp);
    assert_eq!(comp.reveal(), 0, "from the black it stood at");
    let (reference, wakes) = session_fade(&comp);
    for at in wakes {
        fade.advance(at + (ready - SESSION_START_NS), &mut comp);
        assert_eq!(comp.reveal(), reference.progress(at));
    }
    assert_eq!(comp.reveal(), u8::MAX);
}

#[test]
fn the_desktop_reveals_from_black_over_the_themes_session_fade() {
    let mut comp = compositor();
    let (reference, wakes) = session_fade(&comp);

    let mut fade = arriving(&mut comp);

    assert_eq!(
        comp.reveal(),
        0,
        "the desktop starts from the black the login screen left behind"
    );
    assert_eq!(
        fade.park_deadline_ns(SESSION_START_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        RefreshRate::ASSUMED.frame_ns(),
        "an indefinite park is bounded to the fade's next frame"
    );

    let mut shown = 0u8;
    for at in &wakes {
        let expected = reference.progress(*at);
        assert_eq!(
            fade.advance(*at, &mut comp),
            expected != shown,
            "a step repaints exactly when the strength moved"
        );
        assert_eq!(comp.reveal(), expected, "at {at}");
        shown = expected;
    }

    let end = wakes[wakes.len() - 1];
    assert_eq!(
        comp.reveal(),
        u8::MAX,
        "the fade ends on the fully composed desktop"
    );
    assert!(
        !fade.advance(end, &mut comp),
        "a settled fade is no further work"
    );
    assert_eq!(
        fade.park_deadline_ns(end, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "and arms no further timer"
    );
}

/// The reveal witness must not fire while the user's own backdrop is still being
/// prepared: the wallpaper is read and decoded on a worker thread, and the frame
/// on screen until it lands carries the fallback colour in its place. The
/// desktop QEMU verticals gate their scan-out readback on this witness and check
/// a wallpaper pixel, so a witness that fired early would read the wrong screen.
#[test]
fn the_reveal_witness_waits_for_the_first_backdrop() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let end = wakes[wakes.len() - 1];
    let sink = RecordingSink::new();
    let mut fade = arriving(&mut comp);

    fade.set_awaiting_backdrop(true);
    fade.advance(end + 1, &mut comp);
    assert_eq!(comp.reveal(), u8::MAX, "the fade itself is unaffected");
    fade.presented(SESSION_START_NS, false, &sink);
    assert_eq!(
        sink.witnesses(),
        0,
        "the desktop was announced visible before its wallpaper arrived"
    );

    // The preparation resolves — installed, refused, or never wanted — and the
    // frame that carries it is the one the witness follows.
    fade.set_awaiting_backdrop(false);
    fade.presented(SESSION_START_NS, false, &sink);
    assert_eq!(sink.witnesses(), 1);
    fade.presented(SESSION_START_NS, false, &sink);
    assert_eq!(sink.witnesses(), 1, "the witness is still one-shot");
}

/// The stall this guards: the loop steps the reveal, spends real time
/// presenting that frame, and only then works out its park. A span that ended
/// in between still owes the frame that completes the reveal, or the desktop
/// parks indefinitely one step short of visible.
#[test]
fn a_fade_that_ended_while_its_frame_was_presented_still_tightens_the_park() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let end = wakes[wakes.len() - 1];
    let mut fade = arriving(&mut comp);

    fade.advance(end - 1, &mut comp);
    assert!(comp.reveal() < u8::MAX, "a step short of the desktop");

    let asked = end + 1;
    for park in [NO_TIMEOUT_NS, OTHER_PARK_NS] {
        assert_eq!(
            fade.park_deadline_ns(asked, park, RefreshRate::ASSUMED),
            0,
            "the frame that completes the reveal is owed now"
        );
    }

    assert!(fade.advance(asked, &mut comp), "and drawing it finishes");
    assert_eq!(comp.reveal(), u8::MAX);
    for park in [NO_TIMEOUT_NS, OTHER_PARK_NS] {
        assert_eq!(
            fade.park_deadline_ns(asked, park, RefreshRate::ASSUMED),
            park,
            "only then is the park left alone"
        );
    }
}

/// The whole point of folding rather than replacing: with nothing animating,
/// the park is byte-for-byte the value the loop already carried.
#[test]
fn an_idle_desktop_parks_exactly_as_it_would_without_a_fade() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let end = wakes[wakes.len() - 1];
    let mut fade = arriving(&mut comp);
    let lock = ScreenLock::new();

    fade.advance(end, &mut comp);

    for park in [NO_TIMEOUT_NS, OTHER_PARK_NS] {
        assert_eq!(
            fade.park_deadline_ns(end, park, RefreshRate::ASSUMED),
            park,
            "a settled fade arms no timer"
        );
        assert_eq!(
            lock.park_deadline_ns(end, park, RefreshRate::ASSUMED),
            park,
            "nor does an unengaged lock"
        );
    }
}

#[test]
fn reduced_motion_shows_the_desktop_as_it_arrives_in_one_frame_and_no_timer() {
    let mut comp = compositor();
    assert!(comp.set_theme(still_dark()));
    let mut fade = ScreenFade::dark(SESSION_START_NS, &mut comp);
    comp.composite();
    assert!(!comp.has_damage(), "the black is already drawn");

    fade.arrive(SESSION_START_NS, &mut comp);

    assert_eq!(comp.reveal(), u8::MAX, "the desktop is simply there");
    comp.composite();
    assert!(!comp.has_damage(), "in the one frame");
    assert!(
        !fade.advance(SESSION_START_NS, &mut comp),
        "and no frame is owed"
    );
    assert_eq!(
        fade.park_deadline_ns(SESSION_START_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "nor a timer"
    );
}

/// The fade is driven by the clock, not by the screen: a display that refuses
/// the frames cannot leave the desktop stranded dark.
#[test]
fn a_refused_present_mid_fade_still_reaches_a_fully_revealed_desktop() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let mid = wakes[wakes.len() / 2];
    let end = wakes[wakes.len() - 1];
    let mut display = RefusingDisplay {
        mode: comp.mode(),
        refusals: 0,
    };

    let mut fade = arriving(&mut comp);
    fade.advance(mid, &mut comp);
    assert!(comp.reveal() < u8::MAX, "the fade is still in flight");
    assert!(
        comp.present(&mut display).is_err(),
        "the display refuses the frame"
    );
    assert!(display.refusals > 0, "and really was asked for it");

    assert!(fade.advance(end, &mut comp));

    assert_eq!(
        comp.reveal(),
        u8::MAX,
        "time finishes the fade, never a present that succeeded"
    );
    assert_eq!(
        fade.park_deadline_ns(end, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "and it stops asking for frames"
    );
}

/// The witness is the desktop being *visible*, not merely presented: every
/// frame of the fade is black to a degree, so nothing is announced until the
/// screen stands at full strength — and then only once.
#[test]
fn the_desktop_announces_itself_visible_once_the_fade_has_completed() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let sink = RecordingSink::new();

    let mut fade = arriving(&mut comp);
    fade.presented(SESSION_START_NS, false, &sink);
    assert_eq!(
        comp.reveal(),
        0,
        "the first frame is the black it starts on"
    );
    assert_eq!(sink.witnesses(), 0, "which nobody could see the desktop in");

    for at in &wakes {
        fade.advance(*at, &mut comp);
        fade.presented(SESSION_START_NS, false, &sink);
        assert_eq!(
            sink.witnesses(),
            usize::from(comp.reveal() == u8::MAX),
            "announced exactly when the screen first stands at full strength, at {at}"
        );
    }

    let end = wakes[wakes.len() - 1];
    fade.advance(end, &mut comp);
    fade.presented(SESSION_START_NS, false, &sink);
    fade.presented(SESSION_START_NS, false, &sink);
    assert_eq!(
        sink.witnesses(),
        1,
        "once per arrival, never once per frame"
    );
    assert!(fade.revealed());
}

/// A session brought back to the screen fades up from black again, and is no more
/// visible until it has than one that has just been started.
#[test]
fn a_desktop_brought_back_to_the_screen_announces_itself_visible_again() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let sink = RecordingSink::new();
    let mut fade = arriving(&mut comp);
    let span = wakes[wakes.len() - 1] - SESSION_START_NS;

    let mut at = SESSION_START_NS + span;
    fade.advance(at, &mut comp);
    fade.presented(at, false, &sink);
    assert_eq!(sink.witnesses(), 1);

    fade.depart(at, &mut comp);
    at += span;
    fade.advance(at, &mut comp);
    assert_eq!(comp.reveal(), 0);

    fade.arrive(at, &mut comp);
    fade.presented(at, false, &sink);
    assert!(!fade.revealed(), "it is back, and dark");
    assert_eq!(sink.witnesses(), 1);
    at += span;
    fade.advance(at, &mut comp);
    fade.presented(at, false, &sink);
    assert!(fade.revealed());
    assert_eq!(sink.witnesses(), 2);
}

/// Keeps what each arrival it is told of came to, field by field.
#[derive(Default)]
struct ArrivalSink(RefCell<Vec<Vec<(&'static str, u64)>>>);

impl Sink for ArrivalSink {
    fn write_event(&self, event: &Event<'_>) {
        let told = event.fields.iter().map(|field| {
            let key = [
                "frames",
                "longest_us",
                "longest_from_us",
                "dark_us",
                "papered_us",
            ]
            .into_iter()
            .find(|key| *key == field.key);
            match (key, &field.value) {
                (Some(key), FieldValue::UnsignedInt(value)) => (key, *value),
                _ => panic!("no field of an arrival"),
            }
        });
        self.0.borrow_mut().push(told.collect());
    }
}

/// Each arrival tells how long the screen was its session's and black before it
/// began, and its own frames alone: a login's from when the desktop took the screen,
/// and a return's from when it was handed back, not from when the session first had it.
#[test]
fn an_arrival_tells_how_long_the_screen_stood_dark_before_it() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let span = wakes[wakes.len() - 1] - SESSION_START_NS;
    let sink = ArrivalSink::default();
    let mut fade = ScreenFade::dark(SESSION_START_NS, &mut comp);
    let arrive = |fade: &mut ScreenFade, comp: &mut Compositor, at| {
        fade.arrive(at, comp);
        fade.presented(at, false, &sink);
        fade.advance(at + span, comp);
        fade.presented(at + span, false, &sink);
    };
    let first = SESSION_START_NS + 70_000_000;
    arrive(&mut fade, &mut comp, first);
    let left = first + 2 * span;
    fade.depart(left, &mut comp);
    fade.advance(left + span, &mut comp);
    let back = left + 600 * span;
    fade.retaken(back);
    arrive(&mut fade, &mut comp, back + 4_000_000);
    let told = |dark_us| {
        vec![
            ("frames", 1),
            ("longest_us", span / 1000),
            ("longest_from_us", 0),
            ("dark_us", dark_us),
            ("papered_us", 0),
        ]
    };
    assert_eq!(*sink.0.borrow(), [told(70_000), told(4_000)]);
}

/// A wallpaper that came into an arrival already under way is told of by how far in it
/// came, by that arrival alone.
#[test]
fn an_arrival_tells_how_far_into_it_the_wallpaper_came() {
    let mut comp = compositor();
    let sink = ArrivalSink::default();
    let mut fade = arriving(&mut comp);
    fade.papered(SESSION_START_NS + 195_000_000);
    for came in [195_000, 0] {
        let began = SESSION_START_NS + came;
        fade.presented(began, false, &sink);
        fade.advance(u64::MAX, &mut comp);
        fade.presented(began + 1, false, &sink);
        let told = sink.0.borrow_mut().pop().expect("an arrival");
        assert_eq!(told.last(), Some(&("papered_us", came)));
        fade.arrive(SESSION_START_NS, &mut comp);
    }
}

/// A theme that reports a zero duration is fully revealed from its first
/// frame, so its witness lands there rather than never — a consumer waiting
/// on it would otherwise wait for ever.
#[test]
fn reduced_motion_announces_the_desktop_visible_on_its_first_frame() {
    let mut comp = compositor();
    assert!(comp.set_theme(still_dark()));
    let sink = RecordingSink::new();

    let mut fade = arriving(&mut comp);
    assert_eq!(comp.reveal(), u8::MAX, "nothing was dimmed");

    fade.presented(SESSION_START_NS, false, &sink);
    assert_eq!(sink.witnesses(), 1, "so the desktop is visible at once");

    fade.presented(SESSION_START_NS, false, &sink);
    assert_eq!(sink.witnesses(), 1, "and is still announced only once");
}

/// The witness's id sits inside the block this crate reserves, so it cannot
/// collide with another subsystem's.
#[test]
fn the_reveal_witness_id_is_inside_the_sessions_reserved_range() {
    assert!((DESKTOP_SESSION_RANGE_START..DESKTOP_SESSION_RANGE_END).contains(&DESKTOP_REVEALED.0));
    assert!(
        (DESKTOP_SESSION_RANGE_START..DESKTOP_SESSION_RANGE_END).contains(&crate::PICKER_SHOWN.0),
        "the picker witness is in the same reserved block"
    );
}

/// Logging out and stepping aside hand the seat on cleared, so the desktop
/// dims into that black over the same span it arrived on rather than
/// vanishing from a lit screen.
#[test]
fn the_desktop_dissolves_back_to_black_when_it_gives_the_screen_up() {
    let mut comp = compositor();
    let (reference, wakes) = session_fade(&comp);
    let arrived = wakes[wakes.len() - 1];
    let mut fade = arriving(&mut comp);
    fade.advance(arrived, &mut comp);
    assert_eq!(comp.reveal(), u8::MAX, "a fully revealed desktop");

    fade.depart(arrived, &mut comp);

    assert_eq!(comp.reveal(), u8::MAX, "the departure starts from the lit");
    assert!(!fade.settled(), "and has a span to run");
    assert_eq!(
        fade.park_deadline_ns(arrived, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        RefreshRate::ASSUMED.frame_ns(),
        "which the park is bounded to"
    );

    for at in &wakes {
        let elapsed = at - SESSION_START_NS;
        fade.advance(arrived + elapsed, &mut comp);
        assert_eq!(
            u32::from(comp.reveal()),
            u32::from(u8::MAX) - u32::from(reference.progress(*at)),
            "the same span, run the other way, at {at}"
        );
    }

    assert_eq!(comp.reveal(), 0, "and it ends on black");
    assert!(fade.settled(), "with nothing further owed");
    assert_eq!(
        fade.park_deadline_ns(
            arrived + (arrived - SESSION_START_NS),
            NO_TIMEOUT_NS,
            RefreshRate::ASSUMED
        ),
        NO_TIMEOUT_NS,
        "and no timer armed"
    );
}

/// A log-out chosen while the desktop is still appearing must not flash it
/// bright first: the departure begins from the strength actually on screen.
#[test]
fn a_departure_mid_reveal_dims_from_what_is_on_screen() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let mid = wakes[wakes.len() / 2];
    let mut fade = arriving(&mut comp);
    fade.advance(mid, &mut comp);
    let part_way = comp.reveal();
    assert!(part_way > 0 && part_way < u8::MAX, "part-way through");

    fade.depart(mid, &mut comp);

    assert_eq!(comp.reveal(), part_way, "no jump either way");
    let (_, from_mid) = session_fade(&comp);
    let span = from_mid[from_mid.len() - 1] - SESSION_START_NS;
    fade.advance(mid + span, &mut comp);
    assert_eq!(comp.reveal(), 0, "and it still finishes on black");
}

/// The witness says the desktop became *visible*. A session on its way out
/// reaches black, not visibility, so it must never announce — including one
/// that departs before it ever finished arriving.
#[test]
fn a_departing_desktop_never_announces_itself_visible() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let mid = wakes[wakes.len() / 2];
    let end = wakes[wakes.len() - 1];
    let span = end - SESSION_START_NS;
    let sink = RecordingSink::new();

    let mut fade = arriving(&mut comp);
    fade.advance(mid, &mut comp);
    fade.depart(mid, &mut comp);
    for at in [mid, mid + span / 2, mid + span] {
        fade.advance(at, &mut comp);
        fade.presented(SESSION_START_NS, false, &sink);
    }

    assert_eq!(comp.reveal(), 0, "the screen is black");
    assert_eq!(
        sink.witnesses(),
        0,
        "and nothing claimed the desktop was ever visible"
    );
}

/// A session resumed from the background comes back to a seat the login
/// screen handed over cleared, so it fades in exactly as a fresh one does
/// rather than reappearing on black or snapping on.
#[test]
fn a_resumed_desktop_fades_in_rather_than_returning_to_black() {
    let mut comp = compositor();
    let (_, wakes) = session_fade(&comp);
    let end = wakes[wakes.len() - 1];
    let span = end - SESSION_START_NS;
    let mut fade = arriving(&mut comp);
    fade.advance(end, &mut comp);
    fade.depart(end, &mut comp);
    fade.advance(end + span, &mut comp);
    assert_eq!(comp.reveal(), 0, "stepped aside, screen black");

    let resumed = end + span;
    fade.arrive(resumed, &mut comp);

    assert_eq!(comp.reveal(), 0, "the first frame back is still the black");
    assert!(!fade.settled(), "with the reveal now in flight");
    fade.advance(resumed + span / 2, &mut comp);
    assert!(comp.reveal() > 0, "and it lifts");
    fade.advance(resumed + span, &mut comp);
    assert_eq!(comp.reveal(), u8::MAX, "to the whole desktop");
}

/// Under a reduced-motion theme a departure is black from its first frame
/// and asks for nothing, exactly as its arrival is fully revealed at once.
#[test]
fn reduced_motion_blacks_the_screen_at_once_with_no_frame_and_no_timer() {
    let mut comp = compositor();
    assert!(comp.set_theme(still_dark()));
    let mut fade = arriving(&mut comp);
    assert_eq!(comp.reveal(), u8::MAX);

    fade.depart(SESSION_START_NS, &mut comp);

    assert_eq!(comp.reveal(), 0, "black immediately");
    assert!(fade.settled(), "with no frame owed");
    assert_eq!(
        fade.park_deadline_ns(SESSION_START_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "nor a timer"
    );
}

/// The lock screen is the login screen's engine, so a refused unlock shakes
/// the question and the lock folds that into the session's park.
///
/// This is also what proves the clock is really threaded: a surface handed a
/// frozen zero would start the shake at zero, and by the instant the test
/// asks it would already be long over and ask for nothing at all.
#[test]
fn a_refused_unlock_animates_on_the_sessions_clock() {
    let shell = shell();
    let mut comp = compositor();
    let mut lock = ScreenLock::new();
    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    let mut unlocker = ScriptedUnlocker::refusing();
    assert_eq!(
        lock.park_deadline_ns(LOCK_EVENT_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "an idle lock screen arms no timer"
    );

    submit(
        &mut lock,
        "wrong",
        LOCK_EVENT_NS,
        &mut unlocker,
        &shell,
        &mut comp,
    );

    assert_eq!(
        lock.park_deadline_ns(LOCK_EVENT_NS, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        0,
        "the refusal owes its frame at once"
    );
    comp.composite();
    let mut at = LOCK_EVENT_NS;
    lock.advance(at, &shell, &mut comp);
    let mut repainted = comp.has_damage();
    let mut frames = 0u32;
    loop {
        let due = lock.park_deadline_ns(at, NO_TIMEOUT_NS, RefreshRate::ASSUMED);
        if due == NO_TIMEOUT_NS {
            break;
        }
        assert!(
            due > 0,
            "a drawn frame leaves none due now, which would spin the loop"
        );
        assert_eq!(
            lock.park_deadline_ns(at, OTHER_PARK_NS, RefreshRate::ASSUMED),
            OTHER_PARK_NS.min(due),
            "an animating lock shortens a park it already has, never lengthens it"
        );
        at = at.saturating_add(due);
        lock.advance(at, &shell, &mut comp);
        repainted |= comp.has_damage();
        frames += 1;
        assert!(frames < 1_000, "the shake must end");
    }

    assert!(frames > 0, "the refusal really animated");
    assert!(repainted, "and redrew the lock while it did");
    assert!(lock.is_locked(), "a refusal never unlocks");
    assert_eq!(
        lock.park_deadline_ns(at, NO_TIMEOUT_NS, RefreshRate::ASSUMED),
        NO_TIMEOUT_NS,
        "a settled lock screen is back to arming no timer"
    );
}

// --- The owning application's identity icon -------------------------------

/// Lends one counting double to the shell's boxed artwork seam while the
/// test keeps reading its counts — the shell owns its seams outright, so a
/// shared handle is the only way to ask afterwards what was read or decoded.
struct Shared<T>(Rc<RefCell<T>>);

impl<T: SessionFileReader> SessionFileReader for Shared<T> {
    fn read(&mut self, path: &str, max: usize) -> Result<Vec<u8>, Errno> {
        self.0.borrow_mut().read(path, max)
    }
}

impl<T: ArtworkRasteriser> ArtworkRasteriser for Shared<T> {
    fn rasterise(&mut self, side: u32, icon: &[u8]) -> Option<Vec<u8>> {
        self.0.borrow_mut().rasterise(side, icon)
    }
}

/// The bundle each identity test's window owner was launched from.
const EDITOR_BUNDLE: &str = "/System/Applications/editor.app";
const CHESS_BUNDLE: &str = "/System/Applications/chess.app";

/// The bundle identifiers those bundles' own manifests declare — what the
/// kernel attests for a process running from each.
const EDITOR_ID: &str = "os.tairix.editor";
const CHESS_ID: &str = "os.tairix.chess";

/// The task id the launch table records the editor's launch under, for the
/// one thing that table still answers: warming a launch's artwork before any
/// window or attestation exists.
const EDITOR_PID: u64 = 41;

/// The tint each bundle's own icon rasterises to, so a drawn slot names the
/// bundle it came from.
const EDITOR_TINT: u8 = 0xE1;
const CHESS_TINT: u8 = 0xC5;

/// An asset table holding `bundle`'s manifest (declaring its own icon) and
/// that icon's bytes, whose first byte is the tint it rasterises to. Empty
/// `icon` bytes stand for an asset the decoder refuses.
fn identity_bundle(assets: MemoryAssets, bundle: &str, name: &str, icon: &[u8]) -> MemoryAssets {
    assets
        .with(
            &format!("{bundle}/AppInfo"),
            &manifest_fixture(&bundle_id_of(bundle), name, Some("icon.svg")),
        )
        .with(&format!("{bundle}/Resources/icon.svg"), icon)
}

/// The identifier the bundle installed at `bundle` declares: its leaf name
/// without the suffix, under the project's reverse-DNS prefix.
fn bundle_id_of(bundle: &str) -> String {
    let leaf = bundle.rsplit('/').next().unwrap_or(bundle);
    format!(
        "os.tairix.{}",
        leaf.strip_suffix(tairix_abi::BUNDLE_SUFFIX).unwrap_or(leaf)
    )
}

/// A desktop whose artwork seams read `assets` and rasterise by tint, with
/// the reader and rasteriser shared back so a test can count what the
/// resolution actually cost.
#[allow(clippy::type_complexity)] // The two shared doubles are the point.
fn identity_desktop(
    assets: MemoryAssets,
) -> (
    DesktopShell,
    Compositor,
    Rc<RefCell<CountingAssets>>,
    Rc<RefCell<TaggedRasteriser>>,
) {
    let reader = Rc::new(RefCell::new(CountingAssets::new(assets)));
    let rasteriser = Rc::new(RefCell::new(TaggedRasteriser::new()));
    let mut shell = shell();
    shell.set_artwork_resolver(alloc::boxed::Box::new(InlineArtwork::new(
        ArtworkFileReader(Shared(Rc::clone(&reader))),
        Shared(Rc::clone(&rasteriser)),
    )));
    (shell, compositor(), reader, rasteriser)
}

/// Open served window `window_id` exactly as the serve loop does, for the
/// attested `owner`.
fn open_owned_window(
    shell: &mut DesktopShell,
    comp: &mut Compositor,
    windows: &mut SessionWindows,
    owner: ProcId,
    window_id: u64,
) {
    with_window_host(shell, comp, windows, |host| {
        host.window_opened(
            owner,
            window_id,
            &served_mode(320, 240),
            "App",
            resizable_sizing(),
        )
        .expect("the window opens");
    });
}

/// The bundle index the desktop builds by walking `reader`'s store tree —
/// the production walk over the real roots and manifests, so a test's attested
/// identity is matched exactly as a running system matches one.
fn installed_index(reader: &MemoryAssets) -> BundleIndex {
    let installed = load_installed(reader, None);
    assert_eq!(installed.warning, None, "the fixture store walks");
    installed.bundles
}

/// The identity the kernel attests for a process running from the bundle
/// whose manifest declares `id`, with the publisher the test fixtures use.
fn attested(id: &str) -> AttestedApp {
    AttestedApp::new(id, fixture_publisher()).expect("a well-formed identity")
}

/// The publisher every manifest fixture names, derived through the one
/// derivation the load gate attests with.
fn fixture_publisher() -> tairix_abi::PublisherId {
    let bytes = manifest_fixture("os.tairix.probe", "Probe", None);
    let header = tairix_abi::AppInfoHeader::from_bytes(&bytes).expect("the fixture decodes");
    tairix_appload::publisher_id_of(&header)
}

/// The decoded manifest a fixture bundle declaring `id` carries.
fn fixture_header(id: &str) -> tairix_abi::AppInfoHeader {
    tairix_abi::AppInfoHeader::from_bytes(&manifest_fixture(id, "Fixture", None))
        .expect("the fixture decodes")
}

/// The identity the decorated window `wm` wears, and the opaque tint of the
/// artwork drawn in its slot when it has any.
fn window_identity(comp: &Compositor, wm: WindowId) -> (Option<IconKind>, Option<u8>) {
    let window = comp.window(wm).expect("the window is live");
    let identity = window
        .frame()
        .expect("a served window is decorated")
        .title_bar()
        .identity();
    let tint = window
        .identity_artwork()
        .and_then(|art| art.pixels().first().map(|pixel| pixel.r));
    (identity, tint)
}

#[test]
fn a_windows_identity_comes_from_the_bundle_the_kernel_attested() {
    let assets = identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    );
    let index = installed_index(&assets);
    let (mut shell, mut comp, _reader, _rasteriser) = identity_desktop(assets);
    let mut windows = SessionWindows::new();
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(1), 1);
    let wm = windows.wm_id(1).expect("the window is live");
    let side = comp
        .window_title_icon_side(wm)
        .expect("a decorated window draws an identity slot");

    resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |owner| {
        (owner == window_owner(1)).then_some(attested(EDITOR_ID))
    });

    assert_eq!(
        window_identity(&comp, wm),
        (Some(IconKind::AppBundle), Some(EDITOR_TINT)),
        "the bundle the kernel attested supplies the icon"
    );
    let artwork = comp
        .window(wm)
        .expect("live")
        .identity_artwork()
        .expect("the bundle's icon was drawn");
    assert_eq!(
        artwork.width(),
        side,
        "rasterised at exactly the slot the title bar draws"
    );
}

/// A window opened before the installed bundles are known cannot be told whose it
/// is, and is asked about again when they are rather than left bare for good.
#[test]
fn a_window_opened_before_the_walk_lands_wears_its_icon_once_it_has() {
    let assets = identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    );
    let walked = installed_index(&assets);
    let (mut shell, mut comp, _reader, _rasteriser) = identity_desktop(assets);
    let mut windows = SessionWindows::new();
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(1), 1);
    let wm = windows.wm_id(1).expect("the window is live");
    let mut identified = |index: &BundleIndex| {
        resolve_window_identities(&mut shell, &mut comp, &mut windows, index, |_| {
            Some(attested(EDITOR_ID))
        });
        window_identity(&comp, wm)
    };
    assert_eq!(identified(&BundleIndex::new()), (None, None));
    assert_eq!(
        identified(&walked),
        (Some(IconKind::AppBundle), Some(EDITOR_TINT))
    );
}

#[test]
fn a_window_whose_owner_has_no_attested_bundle_gets_no_identity() {
    let assets = identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    );
    let index = installed_index(&assets);
    let (mut shell, mut comp, _reader, _rasteriser) = identity_desktop(assets);
    let mut windows = SessionWindows::new();
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(9), 1);
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(8), 2);
    let unattested = windows.wm_id(1).expect("the window is live");
    let unknown = windows.wm_id(2).expect("the window is live");

    // The first owner was not admitted from a signed bundle, so the kernel
    // attests no application for it. The second was, but names a bundle no
    // installed manifest declares — fail closed rather than guess.
    resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |owner| {
        (owner == window_owner(8)).then(|| attested("os.tairix.nowhere"))
    });

    assert_eq!(
        window_identity(&comp, unattested),
        (None, None),
        "an application that cannot be named wears no badge"
    );
    assert_eq!(
        window_identity(&comp, unknown),
        (None, None),
        "an attested identity no installed bundle declares names nothing"
    );
    assert!(
        windows.take_opened_owners().is_empty(),
        "and neither is asked about for ever"
    );
}

/// The identity a slot wears is the manifest's *and* the publisher's: a
/// bundle planted in a store may copy a shipped application's identifier and
/// its public publisher key from any copy of it, so matching the identifier
/// alone would let it supply the name and icon drawn in system chrome.
#[test]
fn a_bundle_claiming_another_publishers_identifier_names_nothing() {
    let assets = identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    );
    let index = installed_index(&assets);
    let (mut shell, mut comp, _reader, _rasteriser) = identity_desktop(assets);
    let mut windows = SessionWindows::new();
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(1), 1);
    let wm = windows.wm_id(1).expect("the window is live");

    let mut foreign = *fixture_publisher().as_bytes();
    foreign[0] ^= 0xFF;
    let elsewhere = AttestedApp::new(EDITOR_ID, tairix_abi::PublisherId::from_raw(foreign))
        .expect("a well-formed identity");
    resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |_| {
        Some(elsewhere)
    });

    assert_eq!(
        window_identity(&comp, wm),
        (None, None),
        "the same identifier under another developer resolves to no bundle"
    );
}

#[test]
fn one_owners_identity_cannot_yield_another_bundles_icon() {
    let assets = identity_bundle(
        identity_bundle(
            MemoryAssets::default(),
            EDITOR_BUNDLE,
            "Editor",
            &[EDITOR_TINT],
        ),
        CHESS_BUNDLE,
        "Chess",
        &[CHESS_TINT],
    );
    let index = installed_index(&assets);
    let (mut shell, mut comp, _reader, _rasteriser) = identity_desktop(assets);
    let mut windows = SessionWindows::new();
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(1), 1);
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(2), 2);

    resolve_window_identities(
        &mut shell,
        &mut comp,
        &mut windows,
        &index,
        |owner| match owner {
            owner if owner == window_owner(1) => Some(attested(EDITOR_ID)),
            owner if owner == window_owner(2) => Some(attested(CHESS_ID)),
            _ => None,
        },
    );

    let editor = windows.wm_id(1).expect("live");
    let chess = windows.wm_id(2).expect("live");
    assert_eq!(window_identity(&comp, editor).1, Some(EDITOR_TINT));
    assert_eq!(
        window_identity(&comp, chess).1,
        Some(CHESS_TINT),
        "each window wears the icon of the bundle its own attested owner runs"
    );
}

#[test]
fn a_window_opens_and_keeps_its_identity_when_the_icon_cannot_be_resolved() {
    // The bundle declares an icon whose bytes the decoder refuses, and no
    // shipped application-bundle master stands behind it.
    let assets = identity_bundle(MemoryAssets::default(), EDITOR_BUNDLE, "Editor", &[]);
    let index = installed_index(&assets);
    let (mut shell, mut comp, _reader, _rasteriser) = identity_desktop(assets);
    let mut windows = SessionWindows::new();
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(1), 1);
    let wm = windows.wm_id(1).expect("the window opened regardless");

    resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |_| {
        Some(attested(EDITOR_ID))
    });

    assert_eq!(windows.len(), 1, "the window is live");
    assert_eq!(
        window_identity(&comp, wm),
        (Some(IconKind::AppBundle), None),
        "a refused picture leaves the identity on its built-in glyph"
    );
}

#[test]
fn a_second_window_of_the_same_application_reuses_the_resolved_icon() {
    let assets = identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    );
    let index = installed_index(&assets);
    let (mut shell, mut comp, reader, rasteriser) = identity_desktop(assets);
    let mut windows = SessionWindows::new();

    let mut costs = Vec::new();
    for window_id in 1..=2 {
        let before = (reader.borrow().reads, rasteriser.borrow().calls);
        open_owned_window(
            &mut shell,
            &mut comp,
            &mut windows,
            window_owner(1),
            window_id,
        );
        resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |_| {
            Some(attested(EDITOR_ID))
        });
        costs.push((
            reader.borrow().reads - before.0,
            rasteriser.borrow().calls - before.1,
        ));
    }

    let second = windows.wm_id(2).expect("live");
    assert_eq!(
        window_identity(&comp, second).1,
        Some(EDITOR_TINT),
        "the second window wears the same icon"
    );
    assert_eq!(
        costs[0].1, 1,
        "the first window decodes the bundle's own icon once, at its slot side"
    );
    assert_eq!(
        costs[1],
        (0, 0),
        "and the second is served out of the one shared cache — the bundle's \
         manifest is not read again either, because the cache is keyed by the \
         bundle directory rather than by the asset it names"
    );
}

/// The desktop's production resolver decodes on a worker thread, so a paint
/// that misses is answered "not yet" and draws the built-in glyph. A window's
/// title-bar and taskbar identity *store* the picture rather than re-resolving
/// as they paint, so they have to be offered it again when it lands — this is
/// that contract, exercised through the real resolution path with the landing
/// under the test's control instead of a thread's.
/// Answers every decode as still in flight until `landed` is set, exactly as
/// the desk does while its worker is still reading and rasterising.
struct Gated {
    inner: InlineArtwork<ArtworkFileReader<MemoryAssets>, TaggedRasteriser>,
    landed: Rc<Cell<bool>>,
}

impl Gated {
    /// A resolver over `assets` whose decodes land once `landed` is set.
    fn over(assets: MemoryAssets, landed: &Rc<Cell<bool>>) -> Self {
        Self {
            inner: InlineArtwork::new(ArtworkFileReader(assets), TaggedRasteriser::new()),
            landed: Rc::clone(landed),
        }
    }
}

impl ArtworkResolver for Gated {
    fn resolve(&mut self, key: &tairix_icon::ArtworkKey, side: u32) -> Resolved {
        if self.landed.get() {
            self.inner.resolve(key, side)
        } else {
            Resolved::Pending
        }
    }
}

#[test]
fn a_window_identity_pending_at_open_is_pictured_when_the_decode_lands() {
    let landed = Rc::new(Cell::new(false));
    let assets = identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    );
    let index = installed_index(&assets);
    let mut shell = shell();
    shell.set_artwork_resolver(alloc::boxed::Box::new(Gated::over(assets, &landed)));
    let mut comp = compositor();
    let mut windows = SessionWindows::new();

    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(1), 1);
    resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |_| {
        Some(attested(EDITOR_ID))
    });
    let wm = windows.wm_id(1).expect("live");
    assert_eq!(
        window_identity(&comp, wm),
        (Some(IconKind::AppBundle), None),
        "a decode still in flight leaves the slot on its built-in glyph"
    );

    // The decode lands. Nothing else about the desktop changed, so the window
    // is pictured only because it kept its place on the identification list.
    landed.set(true);
    resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |_| {
        Some(attested(EDITOR_ID))
    });
    assert_eq!(
        window_identity(&comp, wm).1,
        Some(EDITOR_TINT),
        "the landing pictures the title bar"
    );

    // Pictured, so it is off the list: a later landing has nothing to redo.
    resolve_window_identities(
        &mut shell,
        &mut comp,
        &mut windows,
        &index,
        |_| -> Option<AttestedApp> {
            panic!("a window already wearing its picture was offered identification again")
        },
    );
}

/// A window opens a spawn, a load, and an application's own bring-up after the
/// launch that started it, so its icon can be decoded in between. This is that:
/// warming from the launch table leaves the window wearing its own picture on
/// the frame it first appears in, rather than the shared application glyph.
#[test]
fn a_window_wears_its_own_icon_on_the_frame_it_opens_in() {
    NORMAL_PRESSURE.report(PressureBand::Normal);
    let mut comp = compositor();
    let mut shell = shell();
    let desk = deferred_artwork(&mut shell);
    let mut windows = SessionWindows::new();
    let assets = identity_bundle(
        MemoryAssets::default(),
        EDITOR_BUNDLE,
        "Editor",
        &[EDITOR_TINT],
    );
    let index = installed_index(&assets);
    // Warming is the one thing the launch table still answers: it is about
    // what the desktop *started*, before any window or attestation exists.
    let mut launched = LaunchTable::new();
    launched.record(
        EDITOR_PID,
        "App",
        &tairix_appstore::entry_path(EDITOR_BUNDLE),
        0,
    );

    // The launch is recorded; no window exists yet. The desktop asks for the
    // application's picture at both the bar's and the title band's slot
    // sides all the same.
    shell.warm_launched_artwork(&comp, launched.bundles());
    assert!(
        desk.borrow().has_work(),
        "a recorded launch must start its icon"
    );

    let mut reader = ArtworkFileReader(assets);
    let mut rasteriser = TaggedRasteriser::new();
    let mut rounds = 0;
    while desk.borrow().has_work() {
        while let Some(job) = {
            let taken = desk.borrow_mut().next_job();
            taken
        } {
            let artwork =
                tairix_icon::render_artwork(&mut reader, &mut rasteriser, &job.key, job.side);
            assert!(
                desk.borrow_mut().deliver(&job, artwork).kept(),
                "the delivery of an in-flight decode was refused"
            );
        }
        shell.warm_launched_artwork(&comp, launched.bundles());
        rounds += 1;
        assert!(rounds < 8, "the warm-up must run dry");
    }

    // Only now does the window open. Its first identification wears the
    // picture, with nothing deferred for a later pass to finish.
    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(1), 1);
    resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |_| {
        Some(attested(EDITOR_ID))
    });
    let wm = windows.wm_id(1).expect("live");
    assert_eq!(
        window_identity(&comp, wm).1,
        Some(EDITOR_TINT),
        "the window opens wearing its application's own icon"
    );
    resolve_window_identities(
        &mut shell,
        &mut comp,
        &mut windows,
        &index,
        |_| -> Option<AttestedApp> {
            panic!("a window pictured on its first pass was offered identification again")
        },
    );
}

/// A window whose application has no picture at all must not stay on the
/// identification list: a refusal is an answer, and re-offering it on every
/// landing for as long as the window is open would be work with no end.
#[test]
fn a_window_whose_application_has_no_picture_leaves_the_identification_list() {
    // The bundle is installed and attested, so it has an identity; its
    // manifest declares no icon and no class master stands behind it.
    let assets = MemoryAssets::default().with(
        &format!("{EDITOR_BUNDLE}/AppInfo"),
        &manifest_fixture(EDITOR_ID, "Editor", None),
    );
    let index = installed_index(&assets);
    let (mut shell, mut comp, _reader, _rasteriser) = identity_desktop(assets);
    let mut windows = SessionWindows::new();

    open_owned_window(&mut shell, &mut comp, &mut windows, window_owner(1), 1);
    resolve_window_identities(&mut shell, &mut comp, &mut windows, &index, |_| {
        Some(attested(EDITOR_ID))
    });
    let wm = windows.wm_id(1).expect("live");
    assert_eq!(
        window_identity(&comp, wm),
        (Some(IconKind::AppBundle), None),
        "no manifest and no class master: the built-in glyph, for good"
    );

    resolve_window_identities(
        &mut shell,
        &mut comp,
        &mut windows,
        &index,
        |_| -> Option<AttestedApp> { panic!("a refused identity was offered again") },
    );
}

/// The reported stall, through the real window host: right-clicking a frosted,
/// translucent terminal and dismissing the menu must not re-blur the window.
///
/// The hand-built compositor scenes prove the restack rule; this proves the
/// *session's* own sequence obeys it — a popup opened above a window that sits
/// under the taskbar, painted, closed, and the owner refocused.
#[test]
fn a_popup_over_a_frosted_window_never_reblurs_it() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();

    comp.set_desktop(
        Surface::filled(1920, 1080, Color::rgb(40, 60, 90).premultiply()).expect("desktop"),
    );
    // The bar window exists before any app window, as in a live session.
    shell.present(&mut comp);
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.window_opened(
                window_owner(1),
                1,
                &served_mode(1000, 700),
                "Terminal",
                resizable_sizing(),
            ),
            Ok(())
        );
    });
    let parent = windows.wm_id(1).expect("parent live");
    assert!(comp.set_opacity(parent, 128));
    assert!(comp.set_backdrop_blur(parent, 12));
    // Compose until nothing is dirty, so the backdrop is retained.
    for _ in 0..4 {
        comp.composite();
    }
    // The bar is frosted too, so the count is the session's, not a constant;
    // what matters is that none of the gestures below drops one.
    let retained = comp.frost_cache_len();
    assert!(retained >= 1, "the window retained no backdrop");
    let window_px = 1000 * 700;

    // The right-click: the app opens its menu as a popup.
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.popup_opened(2, 1, 100, 100, &served_mode(220, 180)),
            Ok(())
        );
    });
    comp.composite();
    let opened = comp.frame_stats();
    assert_eq!(opened.blur_px, 0, "opening the menu re-blurred the window");
    assert!(
        opened.damaged_px < window_px / 8,
        "opening the menu repainted most of the window: {opened:?}"
    );
    assert_eq!(
        comp.frost_cache_len(),
        retained,
        "a backdrop was thrown away"
    );

    // The app paints the menu into its popup.
    let frame = vec![0xffu8; 220 * 180 * 4];
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.window_presented(
                2,
                &served_mode(220, 180),
                &frame,
                &whole(&served_mode(220, 180))
            ),
            Ok(())
        );
    });
    comp.composite();
    let painted = comp.frame_stats();
    assert_eq!(
        painted.blur_px, 0,
        "painting the menu re-blurred the window"
    );
    assert_eq!(painted.damaged_px, 220 * 180, "{painted:?}");

    // The dismissing click: the popup goes and the terminal takes focus back.
    let popup = windows.wm_id(2).expect("popup live");
    assert!(shell.close_transient_window(&mut comp, popup, None));
    comp.follow_focus(Some(parent));
    comp.composite();
    let closed = comp.frame_stats();
    assert_eq!(
        closed.blur_px, 0,
        "dismissing the menu re-blurred the window"
    );
    assert!(
        closed.damaged_px < window_px / 8,
        "dismissing the menu repainted most of the window: {closed:?}"
    );
    assert_eq!(
        comp.frost_cache_len(),
        retained,
        "a backdrop was thrown away"
    );
}

// --- The system authorisation prompt -------------------------------------

use crate::elevate::{
    Answer as ElevateAnswer, AuthorisePrompt, Done, ElevateAsk, Elevation, Elevator,
    Listing as Authorisers, PromptOutcome, Refusal, Request,
};
use alloc::string::ToString;
use tairix_abi::DATETIME_RUN_PATH;
use tairix_greeter::AccountTile;

/// The set-date-and-time request, as the clock menu makes it.
fn set_time() -> Request {
    Request {
        program: DATETIME_RUN_PATH.to_string(),
        elevation: Elevation::Launch,
        requester: "Date & Time".to_string(),
        bundle: None,
        purpose: crate::systask::SET_TIME_PURPOSE.to_string(),
        asker: None,
    }
}

/// A broker stand-in recording every question and leaving the answers to the
/// test.
///
/// It records the plaintext deliberately: a test has to be able to prove the
/// prompt offered exactly what was typed, once.
#[derive(Default)]
struct ScriptedElevator {
    listings: Vec<(Ticket, String)>,
    offers: Vec<(Ticket, String, String, Request)>,
    tickets: Tickets,
}

impl Elevator for ScriptedElevator {
    fn authorisers(&mut self, program: &str) -> Ticket {
        let ticket = self.tickets.issue();
        self.listings.push((ticket, program.to_string()));
        ticket
    }

    fn offer(&mut self, username: &str, password: &str, request: &Request) -> Ticket {
        let ticket = self.tickets.issue();
        self.offers.push((
            ticket,
            username.to_string(),
            password.to_string(),
            request.clone(),
        ));
        ticket
    }
}

fn ada() -> AccountTile {
    AccountTile::new("Ada Lovelace", "ada")
}

/// A prompt asked about `request` whose listing has come back as `listing`.
fn listed(
    request: Request,
    listing: Authorisers,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) -> (AuthorisePrompt, ScriptedElevator) {
    let mut prompt = AuthorisePrompt::new();
    let mut elevator = ScriptedElevator::default();
    assert!(prompt.ask(request, &mut elevator, shell, comp));
    let (ticket, _) = elevator.listings[0].clone();
    assert_eq!(
        prompt.answer(
            ElevateAnswer::Listing(ticket, Some(listing)),
            0,
            shell,
            comp
        ),
        PromptOutcome::Pending
    );
    (prompt, elevator)
}

fn own_only() -> Authorisers {
    Authorisers {
        own: Some(ada()),
        others: Vec::new(),
    }
}

fn press_key(
    prompt: &mut AuthorisePrompt,
    key: Key,
    elevator: &mut ScriptedElevator,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) -> PromptOutcome {
    prompt.handle(&key_press(key), 0, elevator, shell, comp)
}

fn type_into_prompt(
    prompt: &mut AuthorisePrompt,
    text: &str,
    elevator: &mut ScriptedElevator,
    shell: &mut DesktopShell,
    comp: &mut Compositor,
) {
    for ch in text.chars() {
        let _ = press_key(prompt, Key::Char(ch), elevator, shell, comp);
    }
}

/// The seat is held while any one of the lock, the trusted picker, the
/// authorisation prompt, a confirmation or a resolution trial is up, and only
/// then.
#[test]
fn the_seat_is_held_by_the_lock_the_picker_and_any_prompt() {
    let (mut shell, mut comp) = headless_desktop();
    let mut lock = ScreenLock::new();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let mut confirm = ConfirmPrompt::new();
    let mut elevate = AuthorisePrompt::new();
    let mut elevator = ScriptedElevator::default();
    let mut resolution = crate::ResolutionPrompt::new();
    let held = |lock: &ScreenLock,
                picker: &SessionPicker<_, _>,
                confirm: &ConfirmPrompt,
                elevate: &AuthorisePrompt,
                resolution: &crate::ResolutionPrompt| {
        // As if the one pick this opens had the keyboard.
        crate::seat_held(
            lock,
            (
                picker,
                picker.numbered(1).and_then(|pick| picker.window_of(pick)),
            ),
            (confirm, elevate, resolution),
        )
    };
    assert!(!held(&lock, &picker, &confirm, &elevate, &resolution));

    let trial = crate::Trial {
        request: String::from("resolution = native\n"),
        ticket: 1,
    };
    assert!(resolution.ask(trial, &mut shell, &mut comp).is_ok());
    assert!(held(&lock, &picker, &confirm, &elevate, &resolution));
    assert!(resolution.abandon(&mut shell, &mut comp));
    assert!(!held(&lock, &picker, &confirm, &elevate, &resolution));

    assert!(confirm.ask(PowerAction::PowerOff, &mut shell, &mut comp));
    assert!(held(&lock, &picker, &confirm, &elevate, &resolution));
    confirm.abandon(&mut shell, &mut comp);
    assert!(!held(&lock, &picker, &confirm, &elevate, &resolution));

    assert!(elevate.ask(set_time(), &mut elevator, &shell, &mut comp));
    assert!(held(&lock, &picker, &confirm, &elevate, &resolution));
    let _ = elevate.abandon(&mut comp);
    assert!(!held(&lock, &picker, &confirm, &elevate, &resolution));

    let (pick, shown) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(picker.window_of(pick), Some(shown));
    assert!(held(&lock, &picker, &confirm, &elevate, &resolution));
    assert!(
        !crate::seat_held(&lock, (&picker, None), (&confirm, &elevate, &resolution)),
        "a picker the user has left holds nothing"
    );
    assert!(
        crate::trusted_up(&lock, &picker, (&confirm, &elevate, &resolution)),
        "but it still shows a file choice nothing may stand over"
    );
    picker.abort_for(7, &mut shell, &mut comp);
    assert!(!held(&lock, &picker, &confirm, &elevate, &resolution));
    assert!(!crate::trusted_up(
        &lock,
        &picker,
        (&confirm, &elevate, &resolution)
    ));

    assert!(lock.engage(("ann", "ann"), &shell, &mut comp));
    assert!(held(&lock, &picker, &confirm, &elevate, &resolution));
    assert!(crate::trusted_up(
        &lock,
        &picker,
        (&confirm, &elevate, &resolution)
    ));
}

/// The trusted picker holds only the window that asked for its pick: while it
/// has the keyboard no application may take the seat from it, but a press on
/// the bar opens the bar's menu over it, which takes the keyboard while it is
/// up and leaves it with the picker as it closes. A prompt holding the whole
/// seat refuses the bar too.
///
/// Regression: the bar's menus were refused while the picker had the
/// keyboard, until the user first clicked into another window.
#[test]
fn a_press_on_the_bar_opens_its_menu_over_a_picker_with_the_keyboard() {
    let mut shell = shell();
    let mut comp = compositor();
    shell.present(&mut comp);
    let lock = ScreenLock::new();
    let mut picker = SessionPicker::new(TreeSource::fixture);
    let confirm = ConfirmPrompt::new();
    let mut elevate = AuthorisePrompt::new();
    let mut elevator = ScriptedElevator::default();
    let resolution = crate::ResolutionPrompt::new();
    let (_, shown) = picker
        .begin(&ask(7, &OPEN), &mut shell, &mut comp)
        .expect("accepted");
    assert_eq!(
        shell.router().focused(),
        Some(shown),
        "the picker has the keyboard"
    );
    assert!(crate::seat_held(
        &lock,
        (&picker, shell.router().focused()),
        (&confirm, &elevate, &resolution)
    ));
    let modal = crate::seat_modal(&lock, (&confirm, &elevate, &resolution));
    assert!(!modal, "only the lock or a prompt holds the whole seat");

    let clock = rect_centre(shell.session().taskbar().layout(comp.scale()).clock);
    shell.handle(moved(clock.x, clock.y), &mut comp, 0);
    let ShellOutcome::Taskbar(TaskbarResponse::OpenMenu(request)) =
        shell.handle(SECONDARY_PRESS, &mut comp, 0)
    else {
        panic!("a secondary press on the clock asked for no menu");
    };
    let theme = shell.session().floating_theme().clone();
    let geom = chain_geometry_over(&comp, &theme);
    let open = |menu: &mut MenuChain, seat_modal: bool| {
        crate::menu::open_desktop_menu(
            menu,
            ChainOwner::Bar(request.subject.clone()),
            request.model.clone(),
            request.placement,
            seat_modal,
            &geom,
        )
    };
    let mut menu = MenuChain::new();
    assert_eq!(
        open(&mut menu, modal),
        Ok(()),
        "the bar's menu opens over it"
    );
    let escape = key_press(Key::Named(NamedKey::Escape));
    assert_eq!(menu.handle(&escape, clock, &geom, 0), ChainAction::Closed);
    assert_eq!(
        shell.router().focused(),
        Some(shown),
        "and leaves the keyboard with it"
    );

    assert!(elevate.ask(set_time(), &mut elevator, &shell, &mut comp));
    let modal = crate::seat_modal(&lock, (&confirm, &elevate, &resolution));
    assert_eq!(
        open(&mut menu, modal),
        Err(crate::menu::DesktopMenuRefused::Seat(MenuRefusal::SeatBusy)),
        "a prompt holding the whole seat refuses the bar too"
    );
}

#[test]
fn the_prompt_dims_the_whole_screen_and_stands_its_sheet_above_everything() {
    let (shell, mut comp) = headless_desktop();
    let _behind = comp.add_window(
        Point::new(40, 40),
        Surface::new(100, 100).expect("a small window"),
    );
    let mut prompt = AuthorisePrompt::new();
    let mut elevator = ScriptedElevator::default();
    assert!(prompt.ask(set_time(), &mut elevator, &shell, &mut comp));
    let scrim = prompt.scrim_id().expect("a scrim covers the screen");
    let sheet = prompt.wm_id().expect("the sheet stands on it");
    assert_eq!(window_rect(&comp, scrim), comp.screen_rect());
    let placed = window_rect(&comp, sheet);
    assert!(comp.screen_rect().contains(placed.origin));
    // The scrim lets the live desktop show through, dimmed.
    let dim = comp
        .window(scrim)
        .and_then(|window| window.content())
        .and_then(|cover| cover.get(0, 0))
        .expect("the scrim is painted");
    assert!(dim.a > 0 && dim.a < u8::MAX, "{dim:?}");
    // A window opened after the prompt cannot surface above it.
    let late = comp.add_window(
        Point::new(10, 10),
        Surface::new(50, 50).expect("a small window"),
    );
    prompt.keep_topmost(&mut comp, None);
    assert_eq!(comp.window_at(placed.origin), Some(sheet));
    assert_eq!(comp.window_at(Point::new(12, 12)), Some(scrim));
    // The screensaver still comes up over it.
    prompt.keep_topmost(&mut comp, Some(late));
    assert!(comp.stack_against(sheet, late, StackPlace::Behind));
}

#[test]
fn the_broker_is_asked_who_may_before_anything_is_asked_of_the_user() {
    let (mut shell, mut comp) = headless_desktop();
    let mut prompt = AuthorisePrompt::new();
    let mut elevator = ScriptedElevator::default();
    assert!(prompt.ask(set_time(), &mut elevator, &shell, &mut comp));
    assert_eq!(
        elevator
            .listings
            .iter()
            .map(|(_, program)| program.as_str())
            .collect::<Vec<_>>(),
        [DATETIME_RUN_PATH]
    );
    type_into_prompt(&mut prompt, "hunter2", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    assert!(
        elevator.offers.is_empty(),
        "nothing is asked until the listing lands"
    );
    assert!(
        !prompt.advance(0, &shell, &mut comp),
        "and nothing is announced as asking"
    );
}

#[test]
fn an_account_that_may_is_asked_only_its_password_and_an_allowed_request_concludes() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut prompt, mut elevator) = listed(set_time(), own_only(), &mut shell, &mut comp);
    assert!(
        prompt.advance(0, &shell, &mut comp),
        "the question is announced once drawn"
    );
    assert!(!prompt.advance(0, &shell, &mut comp), "and only once");
    type_into_prompt(&mut prompt, "byron", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    let (ticket, username, password, request) = elevator.offers[0].clone();
    assert_eq!((username.as_str(), password.as_str()), ("ada", "byron"));
    assert_eq!(request, set_time());
    assert!(prompt
        .sheet()
        .is_some_and(tairix_greeter::AuthoriseSheet::is_checking));
    assert_eq!(
        prompt
            .sheet()
            .and_then(tairix_greeter::AuthoriseSheet::secret),
        Some(""),
        "the password handed over is erased"
    );
    let (scrim, sheet) = (prompt.scrim_id(), prompt.wm_id());
    let outcome = prompt.answer(
        ElevateAnswer::Offer(ticket, Ok(Done::Launched { pid: 4210 })),
        0,
        &shell,
        &mut comp,
    );
    assert_eq!(
        outcome,
        PromptOutcome::Done {
            request: set_time(),
            done: Done::Launched { pid: 4210 },
        }
    );
    assert!(!prompt.is_up());
    for window in [scrim, sheet].into_iter().flatten() {
        assert!(
            comp.window(window).is_none(),
            "everything it showed is gone"
        );
    }
}

#[test]
fn a_refused_password_keeps_the_question_up_and_asks_again() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut prompt, mut elevator) = listed(set_time(), own_only(), &mut shell, &mut comp);
    type_into_prompt(&mut prompt, "wrong", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    let (ticket, ..) = elevator.offers[0].clone();
    assert_eq!(
        prompt.answer(
            ElevateAnswer::Offer(ticket, Err(Refusal::Refused)),
            0,
            &shell,
            &mut comp
        ),
        PromptOutcome::Pending
    );
    let sheet = prompt.sheet().expect("still up");
    assert!(!sheet.is_checking());
    assert!(
        sheet.stated().contains("not accepted"),
        "{}",
        sheet.stated()
    );
    type_into_prompt(&mut prompt, "right", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    assert_eq!(elevator.offers.len(), 2, "asked again");
}

#[test]
fn a_lockout_the_broker_reports_counts_down_on_the_sheet() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut prompt, mut elevator) = listed(set_time(), own_only(), &mut shell, &mut comp);
    type_into_prompt(&mut prompt, "wrong", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    let (ticket, ..) = elevator.offers[0].clone();
    let wait = tairix_abi::time::Duration64::new(4, 500_000_000).expect("canonical");
    let _ = prompt.answer(
        ElevateAnswer::Offer(ticket, Err(Refusal::Cooling(wait))),
        0,
        &shell,
        &mut comp,
    );
    let stated = prompt
        .sheet()
        .map(tairix_greeter::AuthoriseSheet::stated)
        .unwrap_or_default();
    assert!(stated.contains("5s"), "{stated}");
    assert!(
        prompt.park_deadline_ns(0, u64::MAX, RefreshRate::ASSUMED) <= 500_000_000,
        "it wakes when the shown second turns over"
    );
    type_into_prompt(&mut prompt, "right", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    assert_eq!(elevator.offers.len(), 1, "nothing is offered while it runs");
    let _ = prompt.advance(5_000_000_000, &shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    assert_eq!(elevator.offers.len(), 2, "and once it has run out, it is");
}

#[test]
fn only_the_answer_the_prompt_waits_on_is_adopted() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut prompt, _elevator) = listed(set_time(), own_only(), &mut shell, &mut comp);
    let stale = Tickets::default().issue();
    assert_eq!(
        prompt.answer(
            ElevateAnswer::Offer(stale, Ok(Done::Launched { pid: 1 })),
            0,
            &shell,
            &mut comp
        ),
        PromptOutcome::Pending
    );
    assert!(
        prompt.is_up(),
        "an answer nothing asked for concludes nothing"
    );
}

#[test]
fn escape_cancels_and_takes_everything_down() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut prompt, mut elevator) = listed(set_time(), own_only(), &mut shell, &mut comp);
    let outcome = press_key(
        &mut prompt,
        Key::Named(NamedKey::Escape),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    assert_eq!(
        outcome,
        PromptOutcome::Cancelled {
            request: Some(set_time()),
        }
    );
    assert!(!prompt.is_up());
    assert!(elevator.offers.is_empty());
}

#[test]
fn an_account_that_may_not_chooses_another_and_its_password_is_offered_for_it() {
    let (mut shell, mut comp) = headless_desktop();
    let listing = Authorisers {
        own: None,
        others: alloc::vec![AccountTile::new("Grace Hopper", "grace")],
    };
    let (mut prompt, mut elevator) = listed(set_time(), listing, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    type_into_prompt(&mut prompt, "cobol", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    assert_eq!(elevator.offers[0].1, "grace");
}

#[test]
fn a_listing_the_broker_could_not_give_says_so_and_only_closes() {
    let (mut shell, mut comp) = headless_desktop();
    let mut prompt = AuthorisePrompt::new();
    let mut elevator = ScriptedElevator::default();
    assert!(prompt.ask(set_time(), &mut elevator, &shell, &mut comp));
    let (ticket, _) = elevator.listings[0].clone();
    let _ = prompt.answer(ElevateAnswer::Listing(ticket, None), 0, &shell, &mut comp);
    assert_eq!(
        press_key(
            &mut prompt,
            Key::Named(NamedKey::Enter),
            &mut elevator,
            &mut shell,
            &mut comp
        ),
        PromptOutcome::Cancelled {
            request: Some(set_time()),
        }
    );
}

#[test]
fn the_secure_attention_key_shows_the_systems_notice_when_nothing_is_waiting() {
    let (mut shell, mut comp) = headless_desktop();
    let mut prompt = AuthorisePrompt::new();
    let mut elevator = ScriptedElevator::default();
    assert!(prompt.attend(0, &shell, &mut comp));
    assert!(prompt.is_up(), "the system's own surface comes up");
    assert!(prompt.pending().is_none(), "asking about nothing");
    assert!(
        !prompt.ask(set_time(), &mut elevator, &shell, &mut comp),
        "one at a time"
    );
    assert_eq!(
        press_key(
            &mut prompt,
            Key::Named(NamedKey::Enter),
            &mut elevator,
            &mut shell,
            &mut comp
        ),
        PromptOutcome::Cancelled { request: None }
    );

    // At a question already up it answers on that question, not with a second.
    let (mut prompt, _elevator) = listed(set_time(), own_only(), &mut shell, &mut comp);
    let sheet = prompt.wm_id();
    assert!(prompt.attend(0, &shell, &mut comp));
    assert_eq!(prompt.wm_id(), sheet);
    assert!(prompt.pending().is_some());
}

#[test]
fn abandoning_the_prompt_concludes_it_unanswered() {
    let (mut shell, mut comp) = headless_desktop();
    let (mut prompt, _elevator) = listed(set_time(), own_only(), &mut shell, &mut comp);
    assert_eq!(
        prompt.abandon(&mut comp),
        PromptOutcome::Cancelled {
            request: Some(set_time()),
        }
    );
    assert!(!prompt.is_up());
    assert_eq!(
        prompt.abandon(&mut comp),
        PromptOutcome::Pending,
        "nothing left to abandon"
    );
}

/// The system task Settings asks for its window 12, as the bridge maps it.
fn settings_task(task: &tairix_abi::window_ipc::SystemTask) -> Request {
    crate::systask::request_for(
        task,
        crate::elevate::Asker::App(tairix_window::AuthoriseFor::Window(12)),
    )
    .expect("a well-formed task")
}

/// What a request asked for an application window ends with is owed to that
/// window exactly once, a capture with what it printed.
#[test]
fn a_task_asked_for_a_window_is_owed_to_it_once_with_its_capture() {
    use tairix_abi::window_ipc::{AuthorisedOutcome, SystemTask};
    let (mut shell, mut comp) = headless_desktop();
    let request = settings_task(&SystemTask::ShowAccounts);
    let (mut prompt, mut elevator) = listed(request.clone(), own_only(), &mut shell, &mut comp);
    assert!(prompt.take_concluded().is_empty(), "nothing has ended yet");
    type_into_prompt(&mut prompt, "byron", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Enter),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    let (ticket, ..) = elevator.offers[0].clone();
    let printed = b"ada 1000\n".to_vec();
    let outcome = prompt.answer(
        ElevateAnswer::Offer(
            ticket,
            Ok(Done::Captured {
                exit_code: 0,
                output: printed.clone(),
            }),
        ),
        0,
        &shell,
        &mut comp,
    );
    assert!(matches!(outcome, PromptOutcome::Done { .. }));
    assert_eq!(
        prompt.take_concluded(),
        [crate::elevate::Concluded {
            asker: crate::elevate::Asker::App(tairix_window::AuthoriseFor::Window(12)),
            outcome: AuthorisedOutcome::Captured {
                exit_code: 0,
                len: u32::try_from(printed.len()).expect("short"),
            },
            output: printed,
            wired: None,
        }]
    );
    assert!(prompt.take_concluded().is_empty(), "once");
}

/// A task's prompt the user cancels, or the session abandons, is owed to its
/// window as nothing having run; the desktop's own requests owe nothing.
#[test]
fn a_cancelled_or_abandoned_task_is_owed_as_declined() {
    use tairix_abi::window_ipc::{AuthorisedOutcome, SystemTask};
    let (mut shell, mut comp) = headless_desktop();
    let declined = [crate::elevate::Concluded {
        asker: crate::elevate::Asker::App(tairix_window::AuthoriseFor::Window(12)),
        outcome: AuthorisedOutcome::Declined,
        output: Vec::new(),
        wired: None,
    }];

    let request = settings_task(&SystemTask::SetClock);
    let (mut prompt, mut elevator) = listed(request.clone(), own_only(), &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Escape),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    assert_eq!(prompt.take_concluded(), declined);

    let (mut prompt, _elevator) = listed(request, own_only(), &mut shell, &mut comp);
    let _ = prompt.abandon(&mut comp);
    assert_eq!(prompt.take_concluded(), declined);

    let (mut prompt, _elevator) = listed(set_time(), own_only(), &mut shell, &mut comp);
    let _ = prompt.abandon(&mut comp);
    assert!(prompt.take_concluded().is_empty());
}

/// A recording's question is asked through the one prompt for the recorder,
/// wired: its end is owed to the recording with the recorder the broker
/// started, and an abandoned one owes it nothing to take up.
#[test]
fn a_recordings_question_is_owed_to_it_with_the_recorder_an_administrator_started() {
    use tairix_abi::recorder_ipc::{RecordSound, RECORDER_RUN_PATH};
    use tairix_abi::window_ipc::AuthorisedOutcome;
    let (mut shell, mut comp) = headless_desktop();
    let request = crate::capture::administrator_request(RecordSound::Both);
    let listing = Authorisers {
        own: None,
        others: alloc::vec![AccountTile::new("Grace Hopper", "grace")],
    };
    let (mut prompt, mut elevator) =
        listed(request.clone(), listing.clone(), &mut shell, &mut comp);
    assert_eq!(elevator.listings[0].1, RECORDER_RUN_PATH);
    let enter = Key::Named(NamedKey::Enter);
    let _ = press_key(&mut prompt, enter, &mut elevator, &mut shell, &mut comp);
    type_into_prompt(&mut prompt, "cobol", &mut elevator, &mut shell, &mut comp);
    let _ = press_key(&mut prompt, enter, &mut elevator, &mut shell, &mut comp);
    let (ticket, account, _, offered) = elevator.offers[0].clone();
    assert_eq!(account, "grace");
    assert_eq!(offered.elevation, Elevation::Wired);
    let launch = tairix_abi::elevate::WiredLaunch {
        instance: tairix_abi::ProcId::from_raw([9; 16]),
        input: core::num::NonZeroU64::MIN,
        output: core::num::NonZeroU64::MAX,
    };
    let answer = ElevateAnswer::Offer(ticket, Ok(Done::Wired(launch)));
    assert_eq!(answer.wired(), Some(launch));
    assert!(matches!(
        prompt.answer(answer, 0, &shell, &mut comp),
        PromptOutcome::Done { .. }
    ));
    assert_eq!(
        prompt.take_concluded(),
        [crate::elevate::Concluded {
            asker: crate::elevate::Asker::Recording,
            outcome: AuthorisedOutcome::Launched,
            output: Vec::new(),
            wired: Some(launch),
        }]
    );

    let (mut prompt, _elevator) = listed(request, listing, &mut shell, &mut comp);
    let _ = prompt.abandon(&mut comp);
    assert_eq!(
        prompt.take_concluded(),
        [crate::elevate::Concluded {
            asker: crate::elevate::Asker::Recording,
            outcome: AuthorisedOutcome::Declined,
            output: Vec::new(),
            wired: None,
        }]
    );
}

/// A window that closes takes the question it asked down and is owed nothing;
/// another window's closing leaves the question up.
#[test]
fn a_closing_window_takes_its_own_question_down() {
    use tairix_abi::window_ipc::SystemTask;
    let (mut shell, mut comp) = headless_desktop();
    let request = settings_task(&SystemTask::ShowAddressing);
    let (mut prompt, _elevator) = listed(request, own_only(), &mut shell, &mut comp);
    let (scrim, sheet) = (prompt.scrim_id(), prompt.wm_id());

    prompt.abort_for(tairix_window::AuthoriseFor::Window(13), &mut comp);
    assert!(prompt.is_up(), "another window's closing is not this one's");
    prompt.abort_for(tairix_window::AuthoriseFor::Window(12), &mut comp);
    assert!(!prompt.is_up());
    for window in [scrim, sheet].into_iter().flatten() {
        assert!(
            comp.window(window).is_none(),
            "everything it showed is gone"
        );
    }
    assert!(prompt.take_concluded().is_empty(), "nobody is left to tell");
}

/// An eject the file manager's icon-bar slot asked for is owed to that slot,
/// and comes down unanswered when the application goes; another
/// application's going leaves it up.
#[test]
fn a_slots_question_is_owed_to_it_and_goes_with_its_application() {
    use tairix_abi::window_ipc::{AuthorisedOutcome, SystemTask};
    use tairix_window::AuthoriseFor;
    let (mut shell, mut comp) = headless_desktop();
    let slot = AuthoriseFor::Slot(tairix_abi::ProcId::from_raw([4; 16]));
    let eject = SystemTask::Eject(
        tairix_abi::elevate::ElevateWords::new(&[
            "id::07070707-0707-0707-0707-070707070707/",
            "usb1",
        ])
        .expect("within bounds"),
    );
    let request =
        crate::systask::request_for(&eject, crate::elevate::Asker::App(slot)).expect("well formed");
    assert_eq!(request.requester, crate::config::FILES_LABEL);

    let (mut prompt, mut elevator) = listed(request.clone(), own_only(), &mut shell, &mut comp);
    let _ = press_key(
        &mut prompt,
        Key::Named(NamedKey::Escape),
        &mut elevator,
        &mut shell,
        &mut comp,
    );
    assert_eq!(
        prompt.take_concluded(),
        [crate::elevate::Concluded {
            asker: crate::elevate::Asker::App(slot),
            outcome: AuthorisedOutcome::Declined,
            output: Vec::new(),
            wired: None,
        }]
    );

    let (mut prompt, _elevator) = listed(request, own_only(), &mut shell, &mut comp);
    prompt.abort_for(
        AuthoriseFor::Slot(tairix_abi::ProcId::from_raw([5; 16])),
        &mut comp,
    );
    assert!(
        prompt.is_up(),
        "another application's going is not this one's"
    );
    prompt.abort_for(AuthoriseFor::Window(4), &mut comp);
    assert!(prompt.is_up(), "a window is not the slot");
    prompt.abort_for(slot, &mut comp);
    assert!(!prompt.is_up());
    assert!(prompt.take_concluded().is_empty(), "nobody is left to tell");
}

/// The question carried to the broker holds the password until it is erased,
/// and nothing of it after.
#[test]
fn an_offer_on_its_way_holds_its_password_until_it_is_erased() {
    let mut ask = ElevateAsk::offer(Tickets::default().issue(), "ada", "hunter2", &set_time())
        .expect("a small password fits");
    assert_eq!(ask.password(), Some("hunter2"));
    ask.erase();
    assert!(ask
        .password()
        .is_some_and(|left| left.bytes().all(|byte| byte == 0)));
}

#[test]
fn an_idle_prompt_ignores_every_event() {
    let (shell, mut comp) = headless_desktop();
    let mut prompt = AuthorisePrompt::new();
    let mut elevator = ScriptedElevator::default();
    for event in [
        key_press(Key::Named(NamedKey::Enter)),
        key_press(Key::Named(NamedKey::Escape)),
        key_press(Key::Char('a')),
        PRIMARY_PRESS,
    ] {
        assert_eq!(
            prompt.handle(&event, 0, &mut elevator, &shell, &mut comp),
            PromptOutcome::Pending
        );
    }
    assert!(elevator.offers.is_empty() && elevator.listings.is_empty());
    assert_eq!(
        prompt.park_deadline_ns(0, u64::MAX, RefreshRate::ASSUMED),
        u64::MAX,
        "and arms nothing"
    );
}

/// A keyboard-mode request sets how the window it names reads the keyboard,
/// and a window the session does not know is refused.
#[test]
fn a_keyboard_mode_request_reaches_the_window_it_names() {
    use tairix_abi::window_ipc::KeyboardMode;
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    let reads = |comp: &Compositor| comp.window(parent).map(Window::keyboard);
    assert_eq!(reads(&comp), Some(KeyboardMode::Text));
    for mode in [
        KeyboardMode::Raw,
        KeyboardMode::TextAndHeld,
        KeyboardMode::Text,
    ] {
        with_window_host(&mut shell, &mut comp, &mut windows, |host| {
            assert_eq!(host.keyboard_mode_set(1, mode), Ok(()));
            assert_eq!(host.keyboard_mode_set(99, mode), Err(Errno::NotFound));
        });
        assert_eq!(reads(&comp), Some(mode));
    }
}

/// A served window locks the pointer only while it holds the keyboard with
/// the pointer over it and no surface of the desktop's holds the seat; the
/// lock ends with the window, and every start and end is told.
#[test]
fn a_pointer_lock_request_is_honoured_only_where_the_seat_allows_it() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(
            host.pointer_lock_set(1, true),
            Err(Errno::PermissionDenied),
            "it holds neither the keyboard nor the pointer"
        );
        assert_eq!(host.pointer_lock_set(99, true), Err(Errno::NotFound));
    });
    let client = comp.window_client_rect(parent).expect("a client");
    let at = Point::new(client.right() - 20, client.bottom() - 20);
    for event in [moved(at.x, at.y), PRIMARY_PRESS, PRIMARY_RELEASE] {
        let _ = shell.handle(event, &mut comp, 0);
    }
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.seat_held = true;
        assert_eq!(host.pointer_lock_set(1, true), Err(Errno::PermissionDenied));
        host.seat_held = false;
        assert_eq!(host.pointer_lock_set(1, true), Ok(()));
        assert_eq!(
            host.pointer_lock_set(1, true),
            Ok(()),
            "asked again, nothing changes"
        );
    });
    assert_eq!(shell.pointer_lock(), Some(parent));
    assert_eq!(shell.take_lock_news(&mut comp), Some((parent, true)));
    assert_eq!(shell.take_lock_news(&mut comp), None);
    assert_eq!(
        tairix_wm::desired_cursor(shell.router().pointer(), shell.router().wm(), &comp),
        tairix_wm::CursorHint::Hidden,
        "the locked pointer is drawn nowhere"
    );
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        host.window_closed(1);
    });
    assert_eq!(shell.pointer_lock(), None);
    assert_eq!(shell.take_lock_news(&mut comp), Some((parent, false)));
}

/// Letting the pointer go is the window's own to ask, and asking with no lock
/// held changes nothing.
#[test]
fn a_window_lets_its_own_lock_go() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let (parent, _) =
        open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(host.pointer_lock_set(1, false), Ok(()));
    });
    assert_eq!(shell.take_lock_news(&mut comp), None);
    let client = comp.window_client_rect(parent).expect("a client");
    let at = Point::new(client.right() - 20, client.bottom() - 20);
    for event in [moved(at.x, at.y), PRIMARY_PRESS, PRIMARY_RELEASE] {
        let _ = shell.handle(event, &mut comp, 0);
    }
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        assert_eq!(host.pointer_lock_set(1, true), Ok(()));
        assert_eq!(host.pointer_lock_set(1, false), Ok(()));
    });
    assert_eq!(shell.take_lock_news(&mut comp), Some((parent, true)));
    assert_eq!(shell.take_lock_news(&mut comp), Some((parent, false)));
}

/// Guest slot `slot_id` of a host, at `place`, its picture `picture`.
fn guest(slot_id: u64, place: u32, label: &str) -> tairix_abi::window_ipc::HostedSlot {
    tairix_abi::window_ipc::HostedSlot {
        slot_id,
        event_endpoint: 0x900d,
        label: tairix_abi::window_ipc::WindowTitle::new(label).expect("a label"),
        picture: tairix_abi::window_ipc::HostedPicture {
            shm_handle: 7,
            width_px: 1,
            height_px: 1,
            stride_bytes: 4,
            format: DisplayFormat::Bgra8888,
        },
        place,
        revision: 4,
    }
}

/// A `width` by `height` picture, every pixel opaque red.
fn red(width: u32, height: u32) -> Surface {
    let opaque_red = tairix_raster::Pixel {
        r: 0xFF,
        g: 0,
        b: 0,
        a: 0xFF,
    };
    Surface::filled(width, height, opaque_red).expect("a picture")
}

/// A host's guest slots stand right after its own, in their declared
/// places, each with the windows shown under it; its other windows stay its
/// own.
#[test]
fn a_hosts_guest_slots_stand_after_its_own_with_the_windows_shown_under_them() {
    let mut service = AppBarService::new();
    let (host, other) = (window_owner(1), window_owner(2));
    service
        .declare_hosted(host, &guest(9, 2, "Draw"), red(1, 1))
        .expect("presented");
    service
        .declare_hosted(host, &guest(5, 1, "SciCalc"), red(1, 1))
        .expect("presented");
    service.set_window_slot(host, 100, 5);
    let windows = [
        (SlotKey::own(other), TaskId(0)),
        (service.window_slot(host, 100), TaskId(1)),
        (service.window_slot(host, 101), TaskId(2)),
    ];
    let strip = service.strip(&windows, |_| None, &BundleIndex::new());
    let shown: Vec<(ProcId, Option<u64>, Vec<TaskId>)> = strip
        .iter()
        .map(|group| (group.owner, group.hosted, group.windows.clone()))
        .collect();
    assert_eq!(
        shown,
        [
            (host, None, vec![TaskId(2)]),
            (host, Some(5), vec![TaskId(1)]),
            (host, Some(9), vec![]),
            (other, None, vec![TaskId(0)]),
        ],
        "the host first, as it presented first; its guests by place"
    );
}

/// A window goes back to its owner's own slot when the guest slot it was
/// shown under is withdrawn, and a window's going lets its slot go.
#[test]
fn a_guest_slots_windows_are_its_hosts_once_it_is_withdrawn() {
    let mut service = AppBarService::new();
    let host = window_owner(1);
    service
        .declare_hosted(host, &guest(5, 0, "SciCalc"), red(1, 1))
        .expect("presented");
    service.set_window_slot(host, 100, 5);
    service.set_window_slot(window_owner(2), 101, 5);
    assert_eq!(
        service.window_slot(window_owner(2), 101).hosted,
        None,
        "another's slot is no slot for its window"
    );
    assert_eq!(service.window_slot(host, 100).hosted, Some(5));
    service.withdraw_hosted(host, 5);
    assert_eq!(service.window_slot(host, 100).hosted, None);
    service
        .declare_hosted(host, &guest(5, 0, "SciCalc"), red(1, 1))
        .expect("presented again");
    service.set_window_slot(host, 100, 5);
    service.window_gone(100);
    assert_eq!(service.window_slot(host, 100).hosted, None);
    service.set_window_slot(host, 102, 6);
    assert_eq!(
        service.window_slot(host, 102).hosted,
        None,
        "a slot it does not present"
    );
}

/// The bar shows at most its bound of guest slots, whichever hosts present
/// them; presenting one again replaces it.
#[test]
fn the_bar_shows_at_most_its_bound_of_guest_slots() {
    let mut service = AppBarService::new();
    let each = u64::try_from(tairix_abi::window_ipc::HOSTED_SLOTS_MAX).expect("small");
    for slot in 0..each {
        service
            .declare_hosted(window_owner(1), &guest(slot + 1, 0, "Guest"), red(1, 1))
            .expect("within the host's bound");
    }
    assert_eq!(
        service.declare_hosted(window_owner(1), &guest(each + 1, 0, "Guest"), red(1, 1)),
        Err(Errno::NoSpace),
        "one host presents at most its bound"
    );
    service
        .declare_hosted(window_owner(1), &guest(2, 0, "Again"), red(1, 1))
        .expect("presented again");
    // Another host is not held to the first one's slots, only the bar's.
    let mut host = 2u8;
    let mut presented = tairix_abi::window_ipc::HOSTED_SLOTS_MAX;
    while presented < MAX_BAR_APPS {
        for slot in 0..each {
            if presented == MAX_BAR_APPS {
                break;
            }
            service
                .declare_hosted(window_owner(host), &guest(slot + 1, 0, "Guest"), red(1, 1))
                .expect("within the bar's bound");
            presented += 1;
        }
        host += 1;
    }
    assert_eq!(
        service.declare_hosted(window_owner(host + 1), &guest(1, 0, "Guest"), red(1, 1)),
        Err(Errno::NoSpace),
        "the bar shows at most its bound in all"
    );
}

/// A guest slot is labelled as the guest in its host, attested by its host's
/// identity, and wears its picture fitted to the strip: never enlarged, a
/// larger one shrunk to fit, each centred.
#[test]
fn a_guest_slot_is_the_guest_in_its_host_wearing_its_picture_fitted() {
    let mut service = AppBarService::new();
    let host = window_owner(1);
    service
        .declare_hosted(host, &guest(5, 0, "SciCalc"), red(10, 6))
        .expect("presented");
    service
        .declare_hosted(host, &guest(6, 1, "Draw"), red(64, 32))
        .expect("presented");
    let strip = service.strip(&NO_WINDOWS, |_| None, &BundleIndex::new());
    let slots = with_artwork(|resolver, cache| service.slots(&strip, (resolver, cache, 32)));
    let (small, large) = (&slots[1], &slots[2]);
    assert_eq!(
        small.label(),
        format!("SciCalc in {UNATTRIBUTED_LABEL}"),
        "named in its host"
    );
    assert_eq!(
        small.identity().name,
        UNATTRIBUTED_LABEL,
        "its host's identity"
    );
    assert_eq!(small.hosted().map(|hosted| hosted.slot_id), Some(5));
    let opaque = |art: &Surface| -> Vec<(u32, u32)> {
        (0..art.height())
            .flat_map(|y| (0..art.width()).map(move |x| (x, y)))
            .filter(|&(x, y)| art.pixels()[(y * art.width() + x) as usize].a == 0xFF)
            .collect()
    };
    let art = small.artwork().expect("its picture");
    assert_eq!((art.width(), art.height()), (32, 32));
    let shown = opaque(art);
    assert_eq!(shown.len(), 60, "ten by six, not enlarged");
    assert_eq!((shown[0], shown[59]), ((11, 13), (20, 18)), "centred");
    let art = large.artwork().expect("its picture");
    let shown = opaque(art);
    assert_eq!(shown.len(), 32 * 16, "halved to fit");
    assert_eq!((shown[0], shown[shown.len() - 1]), ((0, 8), (31, 23)));
}

/// Window 3 of the first client open beside window 1, and a chain hung from
/// window 1 whose one row wants its child given: the row's id, the chain's
/// owner and the chain.
fn chain_wanting_a_window(
    host: &mut ShellWindowHost<'_>,
) -> (AppMenuItemId, MenuOwner, ChainOwner) {
    assert_eq!(
        host.window_opened(
            window_owner(1),
            3,
            &served_mode(64, 48),
            "Info",
            resizable_sizing()
        ),
        Ok(())
    );
    assert_eq!(
        host.window_presented(
            3,
            &served_mode(64, 48),
            &vec![0u8; 64 * 48 * 4],
            &whole(&served_mode(64, 48)),
        ),
        Ok(())
    );
    let item = AppMenuItemId::new(1).expect("non-zero");
    let mut rows = AppMenu::EMPTY;
    rows.push(AppMenuRow::Item(
        AppMenuItem::new(
            item,
            AppMenuLabel::new("Info").expect("short"),
            AppMenuSymbol::Open,
        )
        .giving_its_child(),
    ))
    .expect("fits");
    let region = WindowRegion::new(0, 0, 10, 10).expect("an anchor");
    assert_eq!(
        host.menu_open_requested(
            MENU_CLIENT,
            MenuAnchor::Window {
                window_id: 1,
                region
            },
            5,
            &rows
        ),
        Ok(())
    );
    let geom = crate::windows::chain_geometry(host.shell.session(), host.compositor);
    let row = host.menu.row_rect(0, 0, &geom).expect("its row");
    let at = Point::new(
        row.left() + i32::try_from(row.width / 2).expect("small"),
        row.top() + i32::try_from(row.height / 2).expect("small"),
    );
    let _ = host.menu.handle(
        &tairix_wm::InputEvent::PointerMoved { to: at },
        at,
        &geom,
        0,
    );
    let owner = MenuOwner::Window(1);
    let chain = ChainOwner::App {
        client: MENU_CLIENT,
        owner,
        open_id: 5,
        revision: tairix_abi::window_ipc::MENU_OPEN_REVISION,
    };
    assert_eq!(
        host.menu.take_answers(),
        alloc::vec![(chain.clone(), ChainAnswer::ChildWanted(item))]
    );
    (item, owner, chain)
}

/// Window `window` given the chain [`chain_wanting_a_window`] made as its
/// row's child.
fn give_window(
    host: &mut ShellWindowHost<'_>,
    (owner, item): (MenuOwner, AppMenuItemId),
    window: u64,
) -> Result<(), Errno> {
    host.menu_child_given(
        MENU_CLIENT,
        owner,
        (5, item),
        &tairix_abi::window_ipc::MenuChild::Window(window),
    )
}

/// A window a host gives its chain as a row's child is lent only where it is
/// one of the owner's top-level windows but the one the chain hangs from, and
/// the owner's end answers the chain dismissed.
#[test]
fn a_window_given_a_chain_is_a_top_level_window_but_the_one_it_hangs_from() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let _ = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        let (item, owner, chain) = chain_wanting_a_window(host);
        assert_eq!(
            give_window(host, (owner, item), 1),
            Err(Errno::NotFound),
            "the window it hangs from"
        );
        assert_eq!(
            give_window(host, (owner, item), 2),
            Err(Errno::NotFound),
            "a popup"
        );
        assert_eq!(
            host.layer_opened(
                window_owner(1),
                4,
                &served_mode(32, 32),
                40,
                40,
                LayerDepth::Above,
            ),
            Ok(())
        );
        assert_eq!(
            give_window(host, (owner, item), 4),
            Err(Errno::NotFound),
            "a layer surface"
        );
        assert_eq!(give_window(host, (owner, item), 3), Ok(()));
        assert_eq!(host.menu.lent_window().map(|(window, _)| window), Some(3));
        assert_eq!(host.menu_end_requested(MENU_CLIENT, owner, 5), Ok(()));
        assert!(!host.menu.is_open());
        assert_eq!(
            host.menu.take_answers(),
            alloc::vec![(chain, ChainAnswer::Ended(ChainOutcome::Dismissed))]
        );
    });
}

/// A menu holds the seat's pointer, so the press held in a window lent to it
/// carries no drag out from under it: the drag would be the seat's only once
/// the menu had gone, its press long up.
#[test]
fn a_window_lent_a_chain_starts_no_drag_from_the_press_it_holds() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let _ = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        let (item, owner, _) = chain_wanting_a_window(host);
        assert_eq!(give_window(host, (owner, item), 3), Ok(()));
        let (_, rect) = host.menu.lent_window().expect("lent");
        let wm = host.windows.wm_id(3).expect("mapped");
        assert!(host
            .shell
            .present_menu_chain(host.compositor, host.menu, None));
        host.shell
            .lend_to_chain(host.compositor, Some((wm, rect.origin)));
        let at = rect.center();
        for event in [moved(at.x, at.y), PRIMARY_PRESS] {
            let routed = host.shell.route_to_chain(
                host.compositor,
                host.menu,
                &event,
                &mut crate::clipboard::SessionClipboard::new(()),
                0,
            );
            assert!(routed.is_some(), "the lent window's: {event:?}");
        }
        assert_eq!(host.shell.router().pressed_in(), Some(wm));
        assert_eq!(
            host.drag_requested(3, &crate::drain_tests::notes()),
            Err(Errno::SeatBusy)
        );
        assert!(!host.shell.drag_active());
        assert_eq!(host.shell.router().pressed_in(), Some(wm), "still held");
    });
}

/// A window lent a chain moves what the chain takes for it as its owner
/// resizes it.
#[test]
fn a_window_lent_a_chain_is_followed_through_its_owner_s_resize() {
    let mut shell = shell();
    let mut comp = compositor();
    let mut windows = SessionWindows::new();
    let _ = open_parent_and_popup(&mut shell, &mut comp, &mut windows, (10, 20), (100, 80));
    with_window_host(&mut shell, &mut comp, &mut windows, |host| {
        let (item, owner, _) = chain_wanting_a_window(host);
        assert_eq!(give_window(host, (owner, item), 3), Ok(()));
        assert_eq!(host.window_resized(3, &served_mode(96, 72), None), Ok(()));
        let wm = host.windows.wm_id(3).expect("mapped");
        let bounds = host
            .compositor
            .window(wm)
            .map(Window::bounds)
            .expect("shown");
        assert_eq!(
            host.menu
                .lent_window()
                .map(|(_, rect)| (rect.width, rect.height)),
            Some((bounds.width, bounds.height))
        );
    });
}
