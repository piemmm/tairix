//! Driving the whole desktop from one live input stream.
//!
//! The session crate already holds the desktop's pieces apart: the
//! [`DesktopSession`] (the theme registry + taskbar model), the
//! [`SessionInputRouter`] (which fans one pointer-event stream to the window
//! manager and taskbar routers), the [`TaskbarPresenter`] (which paints the
//! bar and its program-library popup into compositor windows), and the
//! [`TaskbarRenderer`] (which holds the across-frame glyph cache). Composing
//! them into one event-driven frontend was the long-open "feed the router and
//! presenter from live device events" thread; [`DesktopShell`] is that
//! composition.
//!
//! A real desktop runs a loop: read the pending pointer events, route each to
//! the right part of the desktop, perform the session-level effect of a
//! taskbar action (the light/dark toggle), and bring the on-screen bar back in
//! step. [`DesktopShell`] owns the four pieces and runs exactly that loop over
//! an injected [`InputSource`] seam — a real pointer/keyboard channel on a
//! running system, an in-memory queue in tests, the same
//! injected-seam shape the default apps use for their backing channels.
//!
//! The shell holds no framebuffer and grants itself no authority: the
//! [`Compositor`] is the embedder's (it owns the framebuffer capability) and is passed in on each call. Composing the taskbar
//! and window-manager GUI crates this way is the permitted `userland/gui/*`
//! edge; nothing outside `userland/gui/*` depends on this glue.
//! It never panics: every routed sub-call and every present is itself total and
//! fails closed. A session-level effect the shell cannot
//! perform with its own state — relaying the switched theme to the window
//! manager and apps, performing a session control, launching an app — is
//! surfaced as a [`ShellOutcome`] for the embedder, which holds those
//! capabilities, to act on.
//!
//! [`DesktopSession`]: crate::DesktopSession
//! [`SessionInputRouter`]: crate::SessionInputRouter
//! [`TaskbarPresenter`]: crate::TaskbarPresenter
//! [`TaskbarRenderer`]: tairix_taskbar::TaskbarRenderer

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use tairix_abi::driver::display::RefreshRate;
use tairix_abi::input::KeyInput;
use tairix_abi::notify_ipc::NotifyRequest;
use tairix_abi::sound_cue::SoundEvent;
use tairix_abi::switchboard_ipc::{NetworkReport, TraySummary};
use tairix_abi::time::WallClockReading;
use tairix_abi::zone::ZoneName;
use tairix_abi::{AppIdentity, BundleId, Errno, Origin, ProcId};
use tairix_browse::{DirectorySource, FilerPreferences, GridView};
use tairix_controls::damage::{self, Repaint};
use tairix_controls::ClipboardChord;
use tairix_cursor::{CursorRegistry, CursorTheme, CURSOR_BASE_SIDE_PX};
use tairix_geometry::Region;
use tairix_icon::{
    artwork_cache, ArtworkCache, ArtworkResolver, ByTurn, IconArtworkSource, IconKind, IconRequest,
    IconSet, InlineArtwork, Landed, NoArtworkSeam,
};
use tairix_log::{EventId, Field, FieldValue, Level, Sink};
use tairix_proglib::Catalog;
use tairix_reclaim::PressureGauge;
use tairix_taskbar::system::SETTINGS_BUNDLE;
use tairix_taskbar::{
    arrival_sound, icon_cache, AppSlot, Edge, Raised, TaskbarConfig, TaskbarRenderer,
    TaskbarResponse, TransientNotification,
};
use tairix_theme::{Appearance, CursorSetId, MotionInteraction, Theme};
use tairix_tz::{CivilClock, ZoneInfo};
use tairix_wallpaper::{
    merge_within, Backdrop, CursorSize, DesktopSettings, NotifyPolicy, SaverValues,
    ScreensaverChoice, SettingsKey, SlideSource, TaskNames,
};
use tairix_wm::{
    cursor_cache, Abandoned, Color, Compositor, Corners, CursorController, InputEvent,
    InputResponse, Modifiers, PinchPhase, Point, PointerCatch, Rect, Scale, Surface, Window,
    WindowActivationState, WindowFrame, WindowFurnitureState, WindowId, WindowSizeState,
};

use crate::aids::{AidPolicy, PointerAids};
use crate::apps::{picker_cells, prefetch_bar_icons, resolve_library_icons};
use crate::clipboard::TextClipboard;
use crate::clock::{CivilAdoption, HeldZones, SessionClock};
use crate::desktop::Desktop;
use crate::fade::BackdropFade;
use crate::input::{SessionInputResponse, SessionInputRouter};
use crate::keyboard::{KeyInputChannel, KeyboardInputSource};
use crate::menu::{resolve_chain_icons, ChainAction, MenuChain, SurfaceKind};
use crate::notify::{is_own_component, producer_of, NotifySources};
use crate::presenter::TaskbarPresenter;
use crate::session::DesktopSession;
use crate::switchuser::park_within;
use crate::tasks::TaskBridge;
use crate::thumbs::WindowThumbnails;
use crate::tip::{SeatTooltip, TipSource};
use crate::windows::chain_geometry;
use tairix_abi::window_ipc::{StackPlace, WindowRegion};

/// Event id of the announcement that a frame drawn in a changed look — a new
/// appearance, contrast, density, motion or scale — reached the display, in
/// the desktop session's reserved range.
///
/// The session re-themes its own chrome in the frame it adopts the change in,
/// and only it sees that frame reach the display; each application redraws
/// its own window afterwards, on its own time. So this speaks for the desktop
/// the session draws, never for the windows on it.
pub const DESKTOP_RESTYLED: EventId = EventId(20_017);

/// The exact message [`DESKTOP_RESTYLED`] is emitted with. A log consumer
/// matches on this constant rather than on a copy of its text.
pub const DESKTOP_RESTYLED_MESSAGE: &str = "desktop restyled on screen";

/// Event id of a request only one of the desktop's own components may make —
/// Settings' lock, notifying sources and screensaver preview, the file
/// manager's eject — refused to another caller.
pub const COMPONENT_REQUEST_REFUSED: EventId = EventId(20_019);

/// The exact message [`COMPONENT_REQUEST_REFUSED`] is emitted with.
pub const COMPONENT_REQUEST_REFUSED_MESSAGE: &str =
    "request only a desktop component may make refused";

/// Event id of a request any application may make — the zone store —
/// refused to a caller the kernel attests as none.
pub const UNATTESTED_REQUEST_REFUSED: EventId = EventId(20_046);

/// The exact message [`UNATTESTED_REQUEST_REFUSED`] is emitted with.
pub const UNATTESTED_REQUEST_REFUSED_MESSAGE: &str =
    "request only an attested application may make refused";

/// Something the input path carries, with when the input it came from
/// happened on the monotonic clock — as its device reported it, where it did:
/// what clicks, double-clicks and strokes are timed by, whenever the desktop
/// gets round to draining them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Timed<T> {
    /// What happened.
    pub value: T,
    /// When it happened.
    pub at_ns: u64,
}

/// A source of live pointer/keyboard events for the desktop.
///
/// On a running system this is backed by the kernel's input channel; tests
/// back it with an in-memory queue. It is the only seam
/// through which device events reach the desktop, so the `no_std` GUI crates
/// hold no input capability of their own.
pub trait InputSource {
    /// Take the next pending input event with when it happened, or `None`
    /// when the stream is momentarily drained. `now_ns` is the monotonic time
    /// the stream is being drained at.
    ///
    /// # Errors
    ///
    /// Returns the kernel boundary's [`Errno`] when the source itself faults
    /// (for example the channel was closed). A faulting source ends the
    /// current [`pump`](DesktopShell::pump) without disturbing the desktop
    /// state already applied; the embedder replaces or re-polls the source.
    fn poll(&mut self, now_ns: u64) -> Result<Option<Timed<InputEvent>>, Errno>;

    /// Read the pointer's motion as its device's own displacement, moving no
    /// on-screen pointer (`locked`), or as the pointer moving.
    fn set_pointer_locked(&mut self, locked: bool);
}

/// What the [`DesktopShell`] did with one input event.
///
/// Each event is routed to exactly one part of the desktop, so its outcome is
/// either nothing, a window-manager action the embedder may observe (focus
/// change, a window move), or a taskbar response the embedder holds the
/// capabilities to act on (launch a library entry, open the file manager).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShellOutcome {
    /// The event changed no desktop state (a non-primary button, or a press or
    /// motion that no router acted on).
    Ignored,
    /// The event drove the window manager (focus, click-to-activate, a window
    /// move). The embedder may observe it; the compositor is already updated.
    WindowManager(InputResponse),
    /// The event drove the taskbar. The shell has already applied what it
    /// can with its own state (a task activate/minimise, the popup's own
    /// state changes, the re-present); a response needing a capability the
    /// shell does not hold — launching an application, opening the file
    /// manager — is the embedder's to perform.
    Taskbar(TaskbarResponse),
}

/// Where a [`DesktopShell::pump`] batch stopped.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Stopped {
    /// The source is empty.
    Empty,
    /// At an edge. The source may still hold input, which belongs to
    /// whoever routing the edge leaves holding the seat.
    AtEdge,
}

/// A screensaver to start, and what it is started from: the desktop's own
/// settings at the idle deadline, or the asking pane's for a preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScreensaverPreview {
    /// The screensaver.
    pub choice: ScreensaverChoice,
    /// The values given every saver's options.
    pub values: SaverValues,
    /// The pictures the slides feed offers.
    pub slides: SlideSource,
    /// Which tasks' names the machine feed may carry.
    pub names: TaskNames,
}

impl ScreensaverPreview {
    /// The screensaver `settings` choose, started as they say.
    #[must_use]
    pub fn of(settings: &DesktopSettings) -> Self {
        Self {
            choice: settings.screensaver,
            values: settings.saver_values.clone(),
            slides: settings.slides.clone(),
            names: settings.task_names,
        }
    }
}

/// What the desktop's Settings application asked for, which the embedder
/// carries out once the request that asked is answered.
#[derive(Default)]
struct SettingsAsked {
    /// The screen locked.
    lock: bool,
    /// A screensaver shown as a preview.
    preview: Option<ScreensaverPreview>,
    /// The screensavers listed to their end, so the stores are to be read
    /// again for the next listing.
    savers_listed: bool,
    /// The screensavers listed to their end, and no window has asked for a
    /// screensaver's picture since.
    savers_unshown: bool,
}

/// A window lent to the menu chain as a row's child: where it stands, and
/// the window that held the keyboard when it was lent.
#[derive(Clone, Copy, Debug)]
struct LentChild {
    window: WindowId,
    at: Point,
    focused: Option<WindowId>,
}

/// The desktop session frontend: the session state, the input router, the
/// taskbar presenter, and the taskbar renderer, driven by an [`InputSource`].
///
/// Build one with [`DesktopShell::new`], call [`present`](Self::present) once
/// to place the bar, then call [`pump`](Self::pump) each frame to apply the
/// pending input. Application windows are opened and closed as running tasks
/// with [`open_window`](Self::open_window) / [`close_window`](Self::close_window);
/// a title-bar drag is armed with [`begin_move`](Self::begin_move);
/// a loaded notification-icon set is installed with [`set_icons`](Self::set_icons);
/// tearing the desktop down is [`teardown`](Self::teardown).
///
/// Not `Clone`: the shell owns the seat's rasterised-asset caches, and
/// each holds a live pressure gauge and audit sink behind trait objects.
/// Copying a shell would double-count their charged bytes against the
/// seat and give the copy a cache the reclaim ledger does not know about.
pub struct DesktopShell {
    session: DesktopSession,
    router: SessionInputRouter,
    presenter: TaskbarPresenter,
    renderer: TaskbarRenderer,
    tasks: TaskBridge,
    cursor: CursorController,
    /// The seat's decoded desktop icon artwork — the shipped
    /// `/System/Graphics` masters and each application bundle's own icon —
    /// keyed by asset path and pixel side.
    artwork: ArtworkCache,
    /// How a miss in that cache becomes pixels — a read of the asset plus a
    /// decode of it, on a worker thread where the embedder has one — asked
    /// each listed bundle's version once a turn. The embedder installs its own
    /// over a starting resolver that finds and decodes nothing, so a shell that
    /// was never given one draws entirely from built-in glyphs rather than
    /// reaching for I/O it does not hold.
    artwork_resolver: ByTurn,
    /// What yielding the pointer left owed to the clients it took it from,
    /// until the serve loop delivers it.
    abandoned: Abandoned,
    /// Each window whose pointer lock began (`true`) or ended (`false`), in
    /// order, until the serve loop tells it.
    lock_news: VecDeque<(WindowId, bool)>,
    /// The screen-sized, already-fitted wallpaper the desktop layer is painted
    /// over, or `None` while the backdrop colour is the whole base. The
    /// embedder prepares it (it holds the read capability and the decode
    /// sandbox); the shell only blits it.
    wallpaper: Option<Surface>,
    /// The ground [`wallpaper`](Self::wallpaper) is dissolving out of, while
    /// it is: the whole screen changing at once is never cut to.
    backdrop_fade: BackdropFade,
    /// The compositor window each surface of the open menu chain is drawn in.
    ///
    /// Reconciled against the chain's own list on every present, so a plate
    /// the chain no longer has cannot be left on the screen and none has to
    /// be taken down by a second path.
    menu_windows: Vec<(SurfaceKind, WindowId)>,
    /// The seat's one tooltip: what each source has declared, the dwell in
    /// flight, and the tip on screen.
    tip: SeatTooltip,
    /// The compositor window the shown tip's plate is drawn in.
    ///
    /// Input-transparent, because a tip appears under the pointer it explains
    /// and a plate that took that pointer would fight the very hover it is
    /// answering.
    tip_window: Option<WindowId>,
    /// What the desktop does to help find and follow the pointer, and what
    /// each aid has in flight.
    aids: PointerAids,
    /// The drag the seat carries, when there is one.
    pub(crate) drag: crate::drag::DragCarrier,
    /// The owner window those surfaces were opened under, so a chain that
    /// displaced another under a different owner cannot inherit them.
    menu_owner: Option<WindowId>,
    /// The application window the chain has been lent as a row's child.
    lent: Option<LentChild>,
    /// The hover window picker's thumbnails, scaled a window at a time while
    /// the pointer rests out the picker's opening dwell.
    thumbs: WindowThumbnails,
    /// The generation [`style_generation`](Self::style_generation) answers.
    style: u64,
    /// The look [`DESKTOP_RESTYLED`] last spoke for.
    announced_style: u64,
    /// Whether the desktop changed size since a frame last showed it whole
    /// at its size, owing [`report_resized`](Self::report_resized) an
    /// announcement.
    resize_unannounced: bool,
    /// The sources that have posted a notice since the desktop started.
    notify_sources: NotifySources,
    /// The application this session runs as, which is what tells its own
    /// Settings application apart from a bundle merely claiming the name.
    own_app: Option<AppIdentity>,
    /// Where the decisions the shell makes about another application's
    /// request are recorded.
    audit: &'static (dyn Sink + Sync),
    /// Whether a password can be verified on this session's console, and so
    /// whether the screen may be locked at all.
    can_lock: bool,
    /// What the desktop's Settings application asked of the embedder.
    asked: SettingsAsked,
    /// The icon bar clock's reading.
    clock: SessionClock,
    /// The zone store the user's zone and region are resolved against, or
    /// `None` where none is planted and the clock reads UTC.
    zones: Option<HeldZones>,
    /// The machine's own zone, which a user who chose none reads.
    machine_zone: Option<ZoneName>,
    /// The zone the clock reads, as it was last resolved: none where there
    /// is no store.
    clock_zone: Option<ZoneName>,
    /// The file manager's settings in effect, published in the desktop's
    /// document.
    files: FilerPreferences,
    /// Which publication of the file manager's settings is in effect, as
    /// every windowed application is told it.
    settings_generation: u32,
    /// The per-frame shell work counted so far, so a test can prove a
    /// drained batch settles once rather than once per sample. Test-only:
    /// the product carries no counter.
    #[cfg(test)]
    settled: SettleWork,
}

/// Where a `size` prompt opens on `screen`: centred across it a third of the
/// way down, moved wholly onto it where it fits.
#[must_use]
pub fn prompt_origin(screen: Rect, (width, height): (u32, u32)) -> Point {
    Rect::new(
        screen
            .left()
            .saturating_add_unsigned(screen.width.saturating_sub(width) / 2),
        screen
            .top()
            .saturating_add_unsigned(screen.height.saturating_sub(height) / 3),
        width,
        height,
    )
    .clamped_onto(screen)
    .origin
}

/// A rectangle of `size` centred over `over`, which may lie partly off the
/// screen: the caller clamps it onto where it may stand.
#[must_use]
pub fn centred_over(over: Rect, (width, height): (u32, u32)) -> Rect {
    let half = |outer: u32, inner: u32| {
        tairix_geometry::to_i32(outer / 2).saturating_sub(tairix_geometry::to_i32(inner / 2))
    };
    Rect::new(
        over.left().saturating_add(half(over.width, width)),
        over.top().saturating_add(half(over.height, height)),
        width,
        height,
    )
}

/// Where an alert whose client is `client` opens on `screen`, frame included:
/// centred across it a third of the way down, set `cascade` pixels down and
/// across from those before it, and kept on the screen.
#[must_use]
pub fn alert_rect(
    screen: Rect,
    client: (u32, u32),
    cascade: u32,
    (scale, theme): (Scale, &Theme),
) -> Rect {
    let outer =
        WindowFrame::dialog().outer_for_client(Rect::new(0, 0, client.0, client.1), scale, theme);
    let centred = prompt_origin(screen, (outer.width, outer.height));
    let step = tairix_geometry::to_i32(cascade);
    Rect::new(
        centred.x.saturating_add(step),
        centred.y.saturating_add(step),
        outer.width,
        outer.height,
    )
    .clamped_onto(screen)
}

/// How many times the shell has run each piece of its per-frame work.
///
/// A drained batch of pointer samples must cost one taskbar present, one
/// active-frame sync, and one cursor refresh however many samples it held,
/// and "how much work" is the only load-independent way to assert that.
#[cfg(test)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SettleWork {
    /// Calls into [`DesktopShell::present`].
    pub(crate) presents: u32,
    /// Calls into `DesktopShell::follow_focus`.
    pub(crate) focus_syncs: u32,
    /// Calls into [`DesktopShell::refresh_cursor`].
    pub(crate) cursor_refreshes: u32,
}

impl core::fmt::Debug for DesktopShell {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // The artwork seams are caller-supplied trait objects with no
        // formatting of their own; the cache is reported by what it costs.
        f.debug_struct("DesktopShell")
            .field("session", &self.session)
            .field("router", &self.router)
            .field("presenter", &self.presenter)
            .field("renderer", &self.renderer)
            .field("tasks", &self.tasks)
            .field("cursor", &self.cursor)
            .field("artwork_bytes", &self.artwork.charged_bytes())
            .finish_non_exhaustive()
    }
}

impl DesktopShell {
    /// Build a desktop shell for a taskbar placed by `config`, starting from
    /// the built-in themes with the default light theme active.
    ///
    /// The router starts with the pointer at the screen origin and no focus,
    /// until the embedder places it where its device starts
    /// ([`track_pointer`](Self::track_pointer)); the presenter has placed no
    /// window yet, the renderer draws the
    /// built-in icon set until [`set_icons`](Self::set_icons) installs a loaded
    /// one, and the program library is empty until
    /// [`set_library`](Self::set_library) hands it the resolved catalog.
    /// `output_bytes` is the byte size of one frame of the output this
    /// session drives; every rasterised-asset cache derives its budget
    /// from it, so a 4K desktop is allowed proportionately more cached
    /// pixels than a small panel and none carries a hand-picked
    /// ceiling. `memory_bytes` is the machine's memory, a share of which the
    /// decoded artwork may keep. `seat` owns those bytes in the reclaim ledger,
    /// `pressure` is the gauge the kernel reports the memory-pressure band
    /// into, and `sink` receives the caches' audit records.
    ///
    /// The shipped icon artwork starts unreachable — every icon draws its
    /// built-in glyph — until the embedder installs the seams that can read
    /// and decode it with [`set_artwork_resolver`](Self::set_artwork_resolver).
    #[must_use]
    pub fn new(
        config: TaskbarConfig,
        seat: u64,
        (output_bytes, memory_bytes): (usize, usize),
        pressure: &'static (dyn PressureGauge + 'static),
        sink: &'static (dyn Sink + Sync),
    ) -> Self {
        let artwork = artwork_cache(
            "session.desktop-artwork",
            seat,
            (output_bytes, memory_bytes),
            pressure,
            sink,
        );
        let icons = icon_cache(seat, output_bytes, pressure, sink);
        let cursors = cursor_cache(seat, output_bytes, pressure, sink);
        // All three caches are *this* process's memory: the taskbar's glyphs
        // and the window manager's cursors are composed here, out of the seat
        // and output size only the session knows, and the crates that define
        // them are libraries linked into this binary rather than processes of
        // their own — so the session is what a cache monitor must charge, and
        // this is the one point that knows all three. A cache declared
        // unclassifiable has no ledger and simply contributes no row.
        //
        // Only the running session binary reports: the host-testable
        // construction path the unit tests share links no reporter at all.
        #[cfg(freestanding)]
        for ledger in [artwork.ledger(), icons.ledger(), cursors.ledger()]
            .into_iter()
            .flatten()
        {
            tairix_rt::cachereport::register(ledger);
        }
        let starting = Box::new(InlineArtwork::new(NoArtworkSeam, NoArtworkSeam));
        Self {
            session: DesktopSession::new(config),
            router: SessionInputRouter::new(),
            presenter: TaskbarPresenter::new(),
            renderer: TaskbarRenderer::new(icons),
            tasks: TaskBridge::new(),
            cursor: CursorController::new(cursors),
            artwork,
            artwork_resolver: ByTurn::new(starting),
            abandoned: Abandoned::default(),
            lock_news: VecDeque::new(),
            wallpaper: None,
            backdrop_fade: BackdropFade::default(),
            menu_windows: Vec::new(),
            menu_owner: None,
            lent: None,
            tip: SeatTooltip::new(),
            tip_window: None,
            aids: PointerAids::new(),
            drag: crate::drag::DragCarrier::default(),
            thumbs: WindowThumbnails::new(),
            style: 0,
            announced_style: 0,
            resize_unannounced: false,
            notify_sources: NotifySources::new(),
            own_app: None,
            audit: sink,
            can_lock: false,
            asked: SettingsAsked::default(),
            clock: SessionClock::new(CivilClock::UTC),
            zones: None,
            machine_zone: None,
            clock_zone: None,
            files: FilerPreferences::default(),
            settings_generation: 0,
            #[cfg(test)]
            settled: SettleWork::default(),
        }
    }

    /// Hold the shell's caches — the desktop's artwork, the bar's glyphs and
    /// the cursors — to what an output of `fb_bytes` allows, the output
    /// having changed size: the budgets each was built under.
    pub fn rescale_caches(&mut self, fb_bytes: usize) {
        self.artwork.rescale(fb_bytes);
        self.renderer.rescale_cache(fb_bytes);
        self.cursor.rescale_cache(fb_bytes);
    }

    /// The per-frame shell work run so far, which a test diffs across a
    /// drain to count what one batch cost.
    #[cfg(test)]
    pub(crate) const fn settle_work(&self) -> SettleWork {
        self.settled
    }

    /// The compositor windows the seat floats its own chrome in: every surface
    /// of the menu chain, and the tooltip plate.
    #[cfg(test)]
    pub(crate) fn floating_windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.menu_windows
            .iter()
            .map(|(_, id)| *id)
            .chain(self.tip_window)
    }

    /// Install what the desktop's shipped and bundle-supplied icon artwork is
    /// produced through: a read of the asset bytes plus a decode of them.
    ///
    /// The embedder supplies the real one — the session's file reader and the
    /// parser sandbox that decodes untrusted image bytes outside this address
    /// space, either on the calling thread or on a worker. Until it does,
    /// resolution refuses and every icon draws its built-in glyph; a refusal
    /// after it is installed does the same, so no slot can blank whatever the
    /// store holds.
    pub fn set_artwork_resolver(&mut self, resolver: Box<dyn ArtworkResolver>) {
        self.artwork_resolver = ByTurn::new(resolver);
    }

    /// A turn of the serve loop begins: each listed bundle's version is asked
    /// of the installed resolver once more, the first time the turn needs it.
    pub fn begin_artwork_turn(&mut self) {
        self.artwork_resolver.begin_turn();
    }

    /// The artwork cache and the resolver it produces misses through,
    /// borrowed together.
    ///
    /// One accessor rather than two because a caller needs both at once (they
    /// are the arguments of a single resolution) and two separate borrows of
    /// the same shell cannot be held together.
    pub fn artwork_parts(&mut self) -> (&mut ArtworkCache, &mut dyn ArtworkResolver) {
        (&mut self.artwork, &mut self.artwork_resolver)
    }

    /// Whether the artwork cache would keep one picture of `bytes` at the
    /// band in force now.
    #[must_use]
    pub fn holds_artwork(&self, bytes: usize) -> bool {
        self.artwork.holds(bytes)
    }

    /// The active theme and the artwork lookup icons are drawn through, for a
    /// surface the shell does not paint itself — the picker — that needs both
    /// in one paint.
    pub fn theme_and_artwork(&mut self) -> (&Theme, IconArtworkSource<'_>) {
        (
            self.session.active_theme(),
            IconArtworkSource::new(&mut self.artwork, &mut self.artwork_resolver),
        )
    }

    /// [`theme_and_artwork`](Self::theme_and_artwork) for floating chrome the
    /// shell does not paint itself — the capture bar — drawn in the floating
    /// theme over a blurred backdrop.
    pub fn chrome_theme_and_artwork(&mut self) -> (&Theme, IconArtworkSource<'_>) {
        (
            self.session.floating_theme(),
            IconArtworkSource::new(&mut self.artwork, &mut self.artwork_resolver),
        )
    }

    /// Give back every rasterised pixel the current memory-pressure band
    /// requires, returning the bytes released across the seat's caches.
    ///
    /// Called when the kernel wakes the session with a deepened band, so
    /// the desktop releases its share at the moment pressure rises rather
    /// than at whatever later frame happens to touch a cache. A band that
    /// demands nothing releases nothing, so a spurious wake is cheap.
    ///
    /// `compositor` is trimmed alongside the shell's own caches because
    /// the desktop's remaining disposable-UI cache — the decorated
    /// windows' rendered furniture — belongs to the output, not the
    /// shell, and pressure is answered by the whole session at once.
    ///
    /// The same call runs the window-*content* release ladder
    /// ([`Compositor::release_content_under_pressure`]), which is a policy
    /// rather than a cache: the compositor holds the only copy of a
    /// window's pixels, so only windows nobody can see give theirs back, and
    /// each is queued for the notice the embedder drains with
    /// [`Compositor::take_released_notices`].
    pub fn trim_caches(&mut self, compositor: &mut Compositor) -> usize {
        self.cursor
            .trim()
            .saturating_add(self.renderer.trim())
            .saturating_add(self.artwork.trim())
            .saturating_add(compositor.trim_chrome())
            .saturating_add(compositor.trim_frost())
            .saturating_add(compositor.release_content_under_pressure())
    }

    /// The desktop session (theme registry + taskbar model).
    #[must_use]
    pub const fn session(&self) -> &DesktopSession {
        &self.session
    }

    /// The desktop session, mutably — e.g. to update the task list or clock
    /// before the next [`present`](Self::present).
    pub fn session_mut(&mut self) -> &mut DesktopSession {
        &mut self.session
    }

    /// The session input router (its tracked pointer and focused window).
    #[must_use]
    pub const fn router(&self) -> &SessionInputRouter {
        &self.router
    }

    /// Whether the pointer carries what the next frame moves: a window it
    /// moves or resizes, or what a drag carries. Its cursor plane then moves
    /// with that frame rather than ahead of it.
    #[must_use]
    pub fn pointer_carries(&self) -> bool {
        self.router.is_moving() || self.router.wm().resizing().is_some() || self.drag_active()
    }

    /// The taskbar presenter (its bar and popup window ids).
    #[must_use]
    pub const fn presenter(&self) -> &TaskbarPresenter {
        &self.presenter
    }

    /// The task bridge (the window↔task correspondence).
    #[must_use]
    pub const fn tasks(&self) -> &TaskBridge {
        &self.tasks
    }

    /// The pointer-cursor controller: the on-screen pointer shape and the
    /// cursor sets it draws from.
    #[must_use]
    pub const fn cursor(&self) -> &CursorController {
        &self.cursor
    }

    /// Bring the pointer cursor up to date and, the first time, install it —
    /// so the desktop shows a pointer from its very first frame.
    ///
    /// Runs the window manager's cursor-shape policy against the current
    /// interaction state (the plain arrow over the desktop background, a
    /// window's own [`cursor_hint`](tairix_wm::Window::cursor_hint) under the
    /// pointer, the double arrow of a resize edge the pointer is on or a
    /// resize-grab is dragging, the move cursor during an interactive
    /// move-grab), re-rasterising at
    /// the output density only when the chosen shape, the active cursor set,
    /// or the [`scale`](Compositor::scale) actually changed, and repositions
    /// the overlay so its hotspot tracks the pointer. It is called for you
    /// once per settled frame ([`handle`](Self::handle) / [`pump`](Self::pump))
    /// and on a runtime
    /// [`set_scale`](Self::set_scale); the embedder calls it once after the
    /// first [`present`](Self::present) to show the pointer at start-up.
    ///
    /// Fails closed: if the chosen shape cannot be rasterised the current
    /// cursor is left untouched rather than blanking the pointer.
    pub fn refresh_cursor(&mut self, compositor: &mut Compositor) {
        #[cfg(test)]
        {
            self.settled.cursor_refreshes += 1;
        }
        let at = self.router.pointer();
        self.cursor.refresh(at, self.router.wm(), compositor);
        compositor.move_cursor(at);
    }

    /// The pointer's shape controller, for a gesture of the seat's own that
    /// holds the pointer in one shape.
    pub(crate) fn cursor_mut(&mut self) -> &mut CursorController {
        &mut self.cursor
    }

    /// Install the cursor sets read from the shipped store as the pointer
    /// artwork this seat chooses from, and re-render the current shape so
    /// they show without waiting for the next interaction.
    ///
    /// Each set is a [`CursorTheme`] the session assembled from one store
    /// directory's SVG assets
    /// ([`DesktopSession::load_cursors`](crate::DesktopSession::load_cursors)),
    /// already failed closed per kind to the built-in cursor, so none of
    /// them can blank the pointer. The built-in set is always registered
    /// beside them, and a set whose id collides with one already registered
    /// is dropped rather than replacing it. It is the cursor counterpart of
    /// [`set_icons`](Self::set_icons).
    ///
    /// Every discovered set is loaded here, at bring-up, rather than when
    /// one is first chosen: activating a set must not read a directory,
    /// because the choice arrives on the loop that owes the user a frame.
    pub fn set_cursors(
        &mut self,
        sets: Vec<(CursorSetId, CursorTheme)>,
        compositor: &mut Compositor,
    ) {
        let mut registry = CursorRegistry::with_builtin();
        for (id, theme) in sets {
            let _ = registry.register(id, theme);
        }
        self.cursor
            .set_registry(registry, self.router.pointer(), compositor);
    }

    /// Draw the pointer from the set named `set` at `size`, answering
    /// whether anything on screen changed.
    ///
    /// Pure memory: every set the store offers was loaded at bring-up, so
    /// this reads no directory and is safe on the loop that owes a frame.
    /// A set this seat does not hold falls back to the built-in one — a
    /// stored choice outlives the image that shipped it, and an update that
    /// removes a set must not leave the desktop with no pointer.
    pub fn set_cursor_look(
        &mut self,
        set: CursorSetId,
        size: CursorSize,
        shadow: bool,
        compositor: &mut Compositor,
    ) -> bool {
        let wanted = if self.cursor.registry().get(set).is_some() {
            set
        } else {
            CursorSetId::builtin()
        };
        let at = self.router.pointer();
        // The fallback above already holds the set registered, so the only
        // refusal left would be a registry that lost its built-in — which
        // cannot happen — and taking it as "nothing changed" keeps this
        // total either way.
        let swapped = self
            .cursor
            .set_active_set(wanted, at, compositor)
            .unwrap_or(false);
        let resized = self
            .cursor
            .set_logical_side(size.side(CURSOR_BASE_SIDE_PX), at, compositor);
        let shaded = self.cursor.set_shadow(shadow, at, compositor);
        swapped || resized || shaded
    }

    /// Offer the pointer aids `policy` asks for from now on.
    pub fn set_pointer_aids(&mut self, policy: AidPolicy) {
        self.aids.set_policy(policy);
    }

    /// The pointer aids offered.
    #[must_use]
    pub const fn pointer_aids(&self) -> AidPolicy {
        self.aids.policy()
    }

    /// Show where the pointer is from `now_ns`, if the user asked for Ctrl
    /// to: the answer to a lone press of it.
    pub fn locate_pointer(&mut self, now_ns: u64) {
        self.aids.locate(now_ns);
    }

    /// Ring the pointer from `now_ns` whatever the user's aids: a press a
    /// screen recording shows.
    pub fn ring_pointer(&mut self, now_ns: u64) {
        self.aids.ring(now_ns);
    }

    /// Let the pointer aids take in where the pointer is at `now_ns`: on
    /// every wake.
    pub fn observe_pointer_aids(&mut self, now_ns: u64, compositor: &Compositor) {
        self.aids.observe(now_ns, self.router.pointer(), compositor);
    }

    /// Step the pointer aids to `now_ns` and put what they draw on screen:
    /// once a frame, before it is presented.
    pub fn advance_pointer_aids(&mut self, now_ns: u64, compositor: &mut Compositor) {
        let at = self.router.pointer();
        self.aids.advance(now_ns, at, &mut self.cursor, compositor);
    }

    /// Fold the next frame the pointer aids owe on a display refreshing at
    /// `refresh` into `park_ns`; nothing while every one of them is at rest.
    #[must_use]
    pub fn pointer_aids_park_deadline_ns(
        &self,
        now_ns: u64,
        park_ns: u64,
        refresh: RefreshRate,
    ) -> u64 {
        self.aids.park_deadline_ns(now_ns, park_ns, refresh)
    }

    /// Open `surface` as a top-level window at `origin`, list it on the taskbar
    /// titled `title`, and focus it, re-presenting the bar so the new task
    /// appears.
    ///
    /// Returns the new [`WindowId`]. Returns `None`, opening nothing, only if
    /// the task-id space is exhausted. The compositor is the
    /// embedder's, passed in here; the shell holds no framebuffer.
    ///
    /// This opens the bare window; a window the session paints itself is
    /// additionally decorated with the window-manager frame furniture through
    /// [`decorate_window`](Self::decorate_window) when it is a dialog the user
    /// closes (the trusted file picker), and left undecorated when it is
    /// chrome dismissed another way (the screen lock, a confirmation prompt).
    ///
    /// A *served* window opens through
    /// [`open_unpresented_window`](Self::open_unpresented_window) instead: its
    /// pixels are its application's, so there is nothing to show until the
    /// application presents.
    pub fn open_window(
        &mut self,
        compositor: &mut Compositor,
        origin: Point,
        surface: Surface,
        title: impl Into<String>,
    ) -> Option<WindowId> {
        let window = self.tasks.open(
            compositor,
            &mut self.router,
            self.session.taskbar_mut(),
            origin,
            surface,
            title,
        )?;
        // A window that arrives takes the screen from a launcher still
        // leaving it, so its first frame never shows the two together.
        self.session.taskbar_mut().finish_library_departure();
        // Focus moved to the new window; keep the decorated active frame in
        // step (a no-op for this bare window, but it deactivates whatever
        // decorated window previously held focus).
        self.follow_focus(compositor);
        self.present(compositor);
        Some(window)
    }

    /// Open `surface` as a top-level window at `origin` beneath the window
    /// holding the keyboard, list it on the taskbar titled `title`, and leave
    /// the keyboard where it is: a window the user did not ask to work in, such
    /// as a pick whose application had not earned the front.
    ///
    /// Returns `None`, opening nothing, only if the task-id space is
    /// exhausted.
    pub fn open_window_behind(
        &mut self,
        compositor: &mut Compositor,
        origin: Point,
        surface: Surface,
        title: impl Into<String>,
    ) -> Option<WindowId> {
        let front = self.router.focused();
        let window = self.tasks.open_behind(
            compositor,
            self.session.taskbar_mut(),
            (origin, front),
            surface,
            title,
        )?;
        self.follow_focus(compositor);
        self.present(compositor);
        Some(window)
    }

    /// Open a session prompt — a question the session itself puts to the
    /// user — through [`open_window`](Self::open_window), centred across the
    /// screen a third of the way down and wholly on it where it fits.
    ///
    /// The one place a prompt goes: a prompt is undecorated and cannot be
    /// moved, so one opened at a fixed point would strand its buttons off a
    /// screen smaller or denser than the one that point was chosen for.
    pub fn open_prompt(
        &mut self,
        compositor: &mut Compositor,
        surface: Surface,
        title: impl Into<String>,
    ) -> Option<WindowId> {
        let origin = prompt_origin(
            compositor.screen_rect(),
            (surface.width(), surface.height()),
        );
        self.open_window(compositor, origin, surface, title)
    }

    /// Open a top-level window of client extent `client` at `origin` whose
    /// pixels a client has yet to present, list it on the taskbar titled
    /// `title`, and re-present the bar — but leave it **off screen** until
    /// [`map_window`](Self::map_window).
    ///
    /// The task is listed, focusable, and retitleable from here on, so an
    /// application that is slow to render is reachable while it gets ready;
    /// what it is not is *visible*, because the session has no pixels of the
    /// application's to show and a stand-in fill is a blank window the user
    /// did not ask for.
    ///
    /// Returns `None`, opening nothing, only if the task-id space is
    /// exhausted.
    pub fn open_unpresented_window(
        &mut self,
        compositor: &mut Compositor,
        origin: Point,
        client: (u32, u32),
        title: impl Into<String>,
    ) -> Option<WindowId> {
        let window = self.tasks.open_unpresented(
            compositor,
            self.session.taskbar_mut(),
            origin,
            client,
            title,
        )?;
        self.present(compositor);
        Some(window)
    }

    /// Put the already-open `window` on screen: show, raise, and focus it,
    /// highlight its task, and re-present the bar — what a served window's
    /// first present asks for.
    ///
    /// Returns `false`, changing nothing, when `window` is not a tracked task.
    pub fn map_window(&mut self, compositor: &mut Compositor, window: WindowId) -> bool {
        if !self.tasks.map(
            compositor,
            &mut self.router,
            self.session.taskbar_mut(),
            window,
        ) {
            return false;
        }
        // As for a window the session opens: the frame that shows it shows no
        // launcher still leaving.
        self.session.taskbar_mut().finish_library_departure();
        self.follow_focus(compositor);
        self.present(compositor);
        true
    }

    /// Put the already-open `window` on screen beneath the window holding the
    /// keyboard, leaving the keyboard where it is — a served window's first
    /// present while a lock, the picker or a prompt holds the seat.
    ///
    /// Returns `false`, changing nothing, when `window` is not a tracked task.
    pub fn map_window_behind(&mut self, compositor: &mut Compositor, window: WindowId) -> bool {
        if !self
            .tasks
            .map_behind(compositor, self.router.focused(), window)
        {
            return false;
        }
        self.present(compositor);
        true
    }

    /// The sink the session records its security decisions on.
    #[must_use]
    pub fn audit(&self) -> &'static (dyn Sink + Sync) {
        self.audit
    }

    /// Open `surface` as an undecorated window at `origin` belonging to
    /// `parent`, and focus it — *without* listing it on the taskbar.
    ///
    /// This is how an app-owned popup surface (a context menu, a settings
    /// sheet) is placed. A popup belongs to the window that opened it, so it is
    /// not a running task of its own: it carries no taskbar entry, no title
    /// bar, and no window controls, and the owning app dismisses it. Focus
    /// moves to it so the keys the popup exists to collect arrive there, which
    /// deactivates the parent's frame exactly as the session's own trusted
    /// modal surfaces do.
    ///
    /// It is opened as its parent's *transient*
    /// ([`Compositor::add_transient_window`]), so the window manager stacks
    /// the pair together from here on and nothing has to re-assert the
    /// arrangement per frame. Returns `None`, opening nothing, for a parent
    /// the compositor does not know.
    ///
    /// It floats over its parent, so it casts a shadow, cut to the popup
    /// radius the application's own plate rounds by. Its pixels are its
    /// application's and are taken as they are: the plate has already rounded
    /// them, and cutting its corners again would weaken their edge twice.
    pub fn open_popup_window(
        &mut self,
        compositor: &mut Compositor,
        parent: WindowId,
        origin: Point,
        surface: Surface,
    ) -> Option<WindowId> {
        let window = compositor.add_transient_window(parent, origin, surface)?;
        let radius = compositor
            .scale()
            .scale_length(compositor.theme().metrics().popup_corner_radius);
        compositor.set_corners(window, Corners::painted(radius));
        compositor.set_casts_shadow(window, true);
        self.router.focus(window, compositor);
        self.follow_focus(compositor);
        Some(window)
    }

    /// Open `surface` as a tool window of `parent` whose client lands at
    /// `client` on screen, framed with the mini title band reading `title`
    /// and kept wholly on screen — *without* the keyboard and off the
    /// taskbar. A floating palette is part of the window that opened it: it
    /// stacks, hides and closes with it, and takes the keyboard only when the
    /// user presses it. A `resizable` one is resized by its edges, never
    /// maximized. Returns `None`, opening nothing, for a parent the
    /// compositor does not know.
    pub fn open_tool_window(
        &mut self,
        compositor: &mut Compositor,
        parent: WindowId,
        client: Point,
        surface: Surface,
        title: &str,
        resizable: bool,
    ) -> Option<WindowId> {
        let frame = WindowFrame::tool(resizable);
        let (scale, theme) = (compositor.scale(), compositor.theme());
        let client = Rect::new(client.x, client.y, surface.width(), surface.height());
        let outer = frame
            .outer_for_client(client, scale, theme)
            .clamped_onto(compositor.screen_rect());
        let window = compositor.add_floating_window(parent, outer.origin, surface)?;
        compositor.set_window_frame(window, frame);
        compositor.set_window_title(window, title);
        self.follow_focus(compositor);
        Some(window)
    }

    /// Open `surface` as a window attached to `parent`, its client at `offset`
    /// from `parent`'s client origin and kept there, framed with the rim
    /// alone when `framed`. It opens where its family stands and without the
    /// keyboard, which it takes only when pressed. `None`, opening nothing,
    /// for a parent the compositor will not attach to.
    pub fn open_attached_window(
        &mut self,
        compositor: &mut Compositor,
        parent: WindowId,
        offset: Point,
        surface: Surface,
        framed: bool,
    ) -> Option<WindowId> {
        let window = compositor.add_attached_window(parent, offset, surface)?;
        if framed {
            compositor.set_window_frame(window, WindowFrame::attached());
        }
        self.follow_focus(compositor);
        Some(window)
    }

    /// Open `surface` as an alert's client, framed as a dialog titled
    /// `title`: centred across the screen a third of the way down, `cascade`
    /// pixels further down and across, and wholly on it.
    ///
    /// An alert holding `owner` is that window's transient — lifted with its
    /// family and handed the keyboard when `focus`, else left waiting where
    /// its family stands. One holding no window opens over everything, off
    /// the task list. While the seat is held (`behind`) it opens beneath the
    /// window holding the keyboard and takes nothing. `None` for an owner the
    /// compositor does not know.
    pub fn open_alert_window(
        &mut self,
        compositor: &mut Compositor,
        owner: Option<WindowId>,
        surface: Surface,
        title: &str,
        (cascade, focus, behind): (u32, bool, bool),
    ) -> Option<WindowId> {
        let frame = WindowFrame::dialog();
        let origin = alert_rect(
            compositor.screen_rect(),
            (surface.width(), surface.height()),
            cascade,
            (compositor.scale(), compositor.theme()),
        )
        .origin;
        let focus = focus && !behind;
        let window = match owner {
            Some(parent) if focus => compositor.add_transient_window(parent, origin, surface)?,
            Some(parent) => compositor.add_transient_window_in_place(parent, origin, surface)?,
            None => compositor.add_window(origin, surface),
        };
        compositor.set_window_frame(window, frame);
        compositor.set_window_title(window, title);
        // An alert that has not earned the keyboard has not earned the front
        // either: it waits beneath what the user is working in.
        if behind || (owner.is_none() && !focus) {
            if let Some(front) = self.router.focused() {
                compositor.stack_against(window, front, StackPlace::Behind);
            }
        } else if focus {
            self.router.focus(window, compositor);
        }
        self.follow_focus(compositor);
        Some(window)
    }

    /// Take transient `window` down — a popup, a tool window, an alert or a
    /// dialog — handing the keyboard to `next` when `window` held it, and
    /// leaving it on the desktop when there is no `next` or it can no longer
    /// take it, a window already gone. Returns `false`, changing nothing, for
    /// a window the compositor does not know.
    ///
    /// The taskbar is untouched — a transient never had an entry there — so
    /// the bar needs no re-present.
    pub fn close_transient_window(
        &mut self,
        compositor: &mut Compositor,
        window: WindowId,
        next: Option<WindowId>,
    ) -> bool {
        let held = self.router.focused() == Some(window);
        if !compositor.remove(window) {
            return false;
        }
        if held && !next.is_some_and(|next| self.router.focus(next, compositor)) {
            self.router.unfocus();
        }
        self.follow_focus(compositor);
        true
    }

    /// Raise `holder` — an alert or an owner-modal dialog — with its owner's
    /// family and give it the keyboard: the user pressed the window it holds,
    /// or asked again for what it shows. Returns `false` for a window the
    /// compositor does not know.
    pub fn focus_holder(&mut self, compositor: &mut Compositor, holder: WindowId) -> bool {
        if !compositor.raise(holder) {
            return false;
        }
        let focused = self.router.focus(holder, compositor);
        self.follow_focus(compositor);
        focused
    }

    /// Open `surface` as a dialog window of `owner`, framed as a dialog titled
    /// `title`, centred over its owner and wholly within the work area.
    ///
    /// An owner-modal dialog (`modal`) is its family's front, so raising the
    /// family hands it the keyboard; a modeless one floats with the family
    /// and takes the keyboard only when pressed. Either takes it on opening
    /// only when `focus`, else it waits where its family stands; while the
    /// seat is held (`behind`) it opens beneath the window holding the
    /// keyboard and takes nothing. `None` for an owner the compositor does
    /// not know.
    pub fn open_dialog_window(
        &mut self,
        compositor: &mut Compositor,
        owner: WindowId,
        surface: Surface,
        title: &str,
        (modal, focus, behind): (bool, bool, bool),
    ) -> Option<WindowId> {
        let frame = WindowFrame::dialog();
        let over = compositor.window(owner)?.bounds();
        let client = Rect::new(0, 0, surface.width(), surface.height());
        let outer = frame.outer_for_client(client, compositor.scale(), compositor.theme());
        let origin = centred_over(over, (outer.width, outer.height))
            .clamped_onto(self.work_area(compositor))
            .origin;
        let raise = focus && !behind;
        let window = match (modal, raise) {
            (true, true) => compositor.add_transient_window(owner, origin, surface)?,
            (true, false) => compositor.add_transient_window_in_place(owner, origin, surface)?,
            (false, true) => compositor.add_floating_window(owner, origin, surface)?,
            (false, false) => compositor.add_floating_window_in_place(owner, origin, surface)?,
        };
        compositor.set_window_frame(window, frame);
        compositor.set_window_title(window, title);
        if behind {
            if let Some(front) = self.router.focused() {
                compositor.stack_against(window, front, StackPlace::Behind);
            }
        } else if raise {
            self.router.focus(window, compositor);
        }
        self.follow_focus(compositor);
        Some(window)
    }

    /// Carry the primary press `parent`'s content holds on as a move of its
    /// tool window `tool`, the pointer holding its band `along` pixels from
    /// the client's left edge, halfway down. Returns `false`, changing
    /// nothing, unless `parent` holds that press.
    pub fn carry_tool_window(
        &mut self,
        compositor: &mut Compositor,
        parent: WindowId,
        tool: WindowId,
        along: u32,
    ) -> bool {
        let (Some(origin), Some(client), Some(band)) = (
            compositor.window(tool).map(Window::origin),
            compositor.window_client_rect(tool),
            compositor.window_drag_surface(tool),
        ) else {
            return false;
        };
        let held = Point::new(
            client.left() - origin.x
                + tairix_geometry::to_i32(along.min(client.width.saturating_sub(1))),
            band.top() - origin.y + tairix_geometry::to_i32(band.height / 2),
        );
        self.router.carry(parent, tool, held, compositor)
    }

    /// Decorate the already-open window `window` with the window-manager frame
    /// furniture — the title bar (with the Close / Minimize / `PutToBack` /
    /// `SizeToggle` command controls), the frame rim, and the resize edges —
    /// labelled `title`, and bring its active frame in step with focus.
    /// Returns `false`, changing nothing, for a window the compositor does not
    /// know.
    ///
    /// The decoration is server-side: the window manager composes the furniture
    /// *around* the app's content surface (the window's origin becomes the
    /// outer top-left and the content insets to the client rectangle), so the
    /// app never draws its own chrome and its content never overlaps the
    /// furniture. Served application windows are decorated (the serve loop
    /// calls this when a window opens) and are always movable by their title
    /// bar.
    ///
    /// `resizable` is the opening app's own request (carried on its window
    /// create): when set, the window manager offers a live maximize/restore
    /// size toggle and the invisible resize edges — a grab zone over the
    /// client's own outer pixels, so an edge costs no visible space — and the
    /// app re-lays-out to each new client size it reports. A fixed-size app
    /// passes `false` — every client pixel reaches it and the size toggle is
    /// inert — so the mechanism is per-app opt-in, never forced on an app that
    /// renders at one size.
    ///
    /// A window the *session* paints is decorated on the same terms when it is
    /// a dialog the user closes — the trusted file picker — so it is moved,
    /// dismissed, and titled like anything else on screen. Its close control
    /// raises no app-ward event; the session interprets it
    /// ([`window_control_event`](crate::windows::window_control_event)).
    pub fn decorate_window(
        &mut self,
        compositor: &mut Compositor,
        window: WindowId,
        title: &str,
        resizable: bool,
    ) -> bool {
        let frame = WindowFrame::new(WindowFurnitureState {
            activation: WindowActivationState::Active,
            size: WindowSizeState::Restored,
            movable: true,
            resizable,
            closes: true,
            minimizes: true,
        });
        if !compositor.set_window_frame(window, frame) {
            return false;
        }
        compositor.set_window_title(window, title);
        self.follow_focus(compositor);
        true
    }

    /// Bring every window's look in step with the window manager's focused
    /// window: its frame is the active one, its family stands lifted, and
    /// every other window rests ([`Compositor::follow_focus`]).
    ///
    /// This is the single place activation follows focus, so every focus
    /// change — a click-to-activate press, a taskbar activation, an
    /// open/close/minimize, a window opened behind the one being worked in —
    /// leaves exactly the right frame active. Each look is derived from the
    /// focus as it stands rather than remembered, so a frame attached after
    /// the focus moved is put right on the same pass.
    fn follow_focus(&mut self, compositor: &mut Compositor) {
        #[cfg(test)]
        {
            self.settled.focus_syncs += 1;
        }
        compositor.follow_focus(self.router.focused());
    }

    /// Retitle `window`: relabel its taskbar entry and, when it wears the
    /// window-manager frame, its title bar, then re-present the bar so the
    /// new label shows.
    ///
    /// One call moves both, so a window that renames itself can never leave
    /// the bar naming the old subject — an application retitling its own
    /// window, or the trusted picker relabelling itself as the user
    /// navigates. A window wearing no title bar relabels on the bar alone.
    /// Returns `false`, changing nothing, when `window` is not a tracked
    /// task.
    pub fn retitle_window(
        &mut self,
        compositor: &mut Compositor,
        window: WindowId,
        title: &str,
    ) -> bool {
        if !self
            .tasks
            .retitle(compositor, self.session.taskbar_mut(), window, title)
        {
            return false;
        }
        self.present(compositor);
        true
    }

    /// Close `window`: remove it from the compositor and the taskbar, dropping
    /// focus if it held it, and re-present the bar so the task disappears.
    ///
    /// Returns `false`, changing nothing, when `window` is not a tracked task.
    pub fn close_window(&mut self, compositor: &mut Compositor, window: WindowId) -> bool {
        if !self.tasks.close(
            compositor,
            &mut self.router,
            self.session.taskbar_mut(),
            window,
        ) {
            return false;
        }
        self.follow_focus(compositor);
        self.present(compositor);
        true
    }

    /// Minimise `window`: mark its taskbar entry minimised, hide it in the
    /// compositor, drop focus if it held it, and re-present the bar so the
    /// entry shows its minimised state.
    ///
    /// Returns `false`, changing nothing, when `window` is not a tracked task.
    /// This is the title-bar minimize control's path — it minimises
    /// unconditionally, where a taskbar click toggles.
    pub fn minimize_window(&mut self, compositor: &mut Compositor, window: WindowId) -> bool {
        if !self.tasks.minimize(
            compositor,
            &mut self.router,
            self.session.taskbar_mut(),
            window,
        ) {
            return false;
        }
        self.follow_focus(compositor);
        self.present(compositor);
        true
    }

    /// The session work area: the screen with the taskbar's band removed, in
    /// physical pixels at the output's density.
    ///
    /// A maximized window fills this rectangle, not the whole physical display
    /// (spec §5), so it never covers the taskbar. The bar occupies a band on
    /// one screen edge, so the work area is the screen minus that band.
    #[must_use]
    pub fn work_area(&self, compositor: &Compositor) -> Rect {
        let screen = compositor.screen_rect();
        let taskbar = self.session.taskbar();
        let bar = taskbar.layout(compositor.scale()).bar;
        work_area_excluding(screen, bar, taskbar.config().edge)
    }

    /// Keep `window` wholly on the work area, moving it no further than it
    /// must: a dialog that grew past an edge comes back onto it.
    pub fn keep_on_work_area(&mut self, compositor: &mut Compositor, window: WindowId) {
        let Some(bounds) = compositor.window(window).map(tairix_wm::Window::bounds) else {
            return;
        };
        let fitted = bounds.clamped_onto(self.work_area(compositor));
        if fitted.origin != bounds.origin {
            compositor.move_window(window, fitted.origin);
        }
    }

    /// Install a loaded notification-icon set on the renderer, replacing the
    /// one in use. The next [`present`](Self::present) re-rasterises the
    /// notification glyphs from the new set.
    pub fn set_icons(&mut self, set: IconSet) {
        self.renderer.set_icons(set);
    }

    /// Switch the desktop UI scale for the output this desktop is on and, if
    /// it changed, re-present the taskbar at the new density, returning
    /// whether it changed.
    ///
    /// The density belongs to the output, not the desktop session, so this
    /// drives the compositor's [`set_scale`](Compositor::set_scale) — the
    /// single source of truth — and re-lays the bar in place. No desktop
    /// restart is needed and the taskbar holds no scale of its own, so the
    /// rescale is transparent to it. On a `true`
    /// return the pointer cursor is re-rasterised at the new density here
    /// ([`refresh_cursor`](Self::refresh_cursor)), and the embedder brings the
    /// other scale-dependent overlays it owns up to date: any app that sizes
    /// in physical pixels (each reads its own window's density through
    /// [`Compositor::window_scale`], never sets it). Setting the scale already
    /// in effect re-presents nothing and returns `false`.
    pub fn set_scale(&mut self, scale: Scale, compositor: &mut Compositor) -> bool {
        if !compositor.set_scale(scale) {
            return false;
        }
        self.style = self.style.wrapping_add(1);
        self.present(compositor);
        self.relay_drag(compositor);
        self.refresh_cursor(compositor);
        true
    }

    /// The active theme's desktop colour as the compositor's colour type,
    /// through the one shared theme→render edge (`From<Rgba> for Color`).
    ///
    /// What the session's own surfaces paint their backdrop with; the
    /// compositor derives the same colour from the theme it is given, so
    /// neither carries a copy of the other's.
    #[must_use]
    pub fn desktop_background(&self) -> Color {
        Color::from(self.session.active_theme().palette().desktop)
    }

    /// Bring the compositor's active theme in step with the session's,
    /// returning whether the look changed — a change of motion alone is taken
    /// and answers `false`.
    ///
    /// The whole theme, not just its desktop colour: the compositor draws
    /// every decorated window's furniture from it, so pushing only the
    /// background would leave a light session's windows framed in dark
    /// chrome. An embedder that switches appearance or theme (through
    /// [`session_mut`](Self::session_mut) and
    /// [`set_appearance`](DesktopSession::set_appearance) /
    /// [`set_theme`](DesktopSession::set_theme)) calls this, then
    /// [`present`](Self::present), to relay the switch.
    pub fn sync_theme(&mut self, compositor: &mut Compositor) -> bool {
        let changed = compositor.set_theme(self.session.active_theme().clone());
        if changed {
            self.style = self.style.wrapping_add(1);
            self.relay_drag(compositor);
        }
        changed
    }

    /// Which look the desktop is drawn in: it moves whenever the theme or the
    /// scale does, so a surface that retains its pixels — a prompt, a dialog —
    /// can tell that it is holding an old one.
    #[must_use]
    pub const fn style_generation(&self) -> u64 {
        self.style
    }

    /// Announce, through `report`, that the frame just handed to the display
    /// is the first to carry a change of look, naming the appearance it is
    /// drawn in; `revealed` says whether the desktop has been shown at all.
    ///
    /// A change made before the reveal is part of the desktop the reveal
    /// announced, so it is absorbed rather than announced a second time.
    pub fn report_restyled(&mut self, revealed: bool, report: impl FnOnce(Appearance)) {
        if self.announced_style == self.style {
            return;
        }
        self.announced_style = self.style;
        if revealed {
            report(self.session.active_theme().appearance());
        }
    }

    /// Note that the desktop is now drawn at a new size, which
    /// [`report_resized`](Self::report_resized) announces once it is shown
    /// whole.
    pub const fn note_resized(&mut self) {
        self.resize_unannounced = true;
    }

    /// Announce, through `report`, that the frame just handed to the display
    /// shows the desktop whole at `screen`, its new size: the wallpaper fitted
    /// to that size, or none, has arrived and finished dissolving in. Until
    /// then the frame still carries the old ground, cropped or stretched.
    ///
    /// `revealed` says whether the desktop has been shown at all; a resize
    /// before the reveal is part of the desktop the reveal announced.
    pub fn report_resized(&mut self, revealed: bool, screen: Rect, report: impl FnOnce(Rect)) {
        let fitted = self.wallpaper.as_ref().is_none_or(|picture| {
            (picture.width(), picture.height()) == (screen.width, screen.height)
        });
        if !self.resize_unannounced || !fitted || !self.backdrop_settled() {
            return;
        }
        self.resize_unannounced = false;
        if revealed {
            report(screen);
        }
    }

    /// Bring the compositor up to date with the taskbar's current model and
    /// its owned theme: repaint and place the bar and, while the
    /// program-library popup is open, its panel.
    ///
    /// Only the surfaces the taskbar latched as changed are repainted. The
    /// latch is the taskbar's own record of what its model altered, so a
    /// pointer crossing one open menu repaints that menu and leaves the
    /// bar, popup, popover, and readout exactly as they are — the whole
    /// point being that re-rendering all five and pushing them back into
    /// the compositor costs milliseconds and damages five window
    /// rectangles. Draining the latch here, at the one site that presents,
    /// means no caller has to reason about which surfaces its edit
    /// touched, and nothing can be presented twice.
    ///
    /// Fails closed: a render whose surface cannot be
    /// allocated leaves the existing on-screen window untouched.
    pub fn present(&mut self, compositor: &mut Compositor) {
        #[cfg(test)]
        {
            self.settled.presents += 1;
        }
        // Which surface the pointer rests on is resolved against the window
        // stack, so it goes stale whenever the stack does — a window opened,
        // closed, raised or hidden, a popover of the bar's placed or removed —
        // and none of those is a pointer event. Every such change ends here,
        // because that is how the screen is brought up to date, so this is the
        // one place the answer can be refreshed without a caller having to
        // remember to. It runs *before* the paint for two reasons: the stack
        // it resolves against is the one currently on screen, which is what
        // the pointer is actually resting on; and a hover it drops or takes up
        // latches a repaint that this very present then draws, rather than one
        // waiting for a frame that may never come.
        self.router
            .refresh_pointer_focus(compositor, self.session.taskbar_mut(), &self.presenter);
        // The same stack decides what a resting pointer asks a tip of.
        if self.recheck_tooltip(compositor) {
            self.present_tooltip(compositor);
        }
        // An open popup's shown rows get their applications' own icons
        // resolved before the paint, so a row that has just scrolled into
        // view is drawn with its icon in the same frame.
        resolve_library_icons(
            self.session.taskbar_mut(),
            compositor.scale(),
            &mut self.artwork_resolver,
            &mut self.artwork,
        );
        let parts = self.session.taskbar_mut().take_repaint();
        let mut artwork = IconArtworkSource::new(&mut self.artwork, &mut self.artwork_resolver);
        self.presenter.present(
            compositor,
            &mut self.renderer,
            self.session.taskbar(),
            parts,
            &mut artwork,
        );
    }

    /// Start decoding every icon the bar's surfaces will draw, so the surface
    /// drawing them is never the first thing to ask for them.
    ///
    /// A decode is a read plus a sandbox round trip. Left to the paint, a
    /// launcher opening on twenty applications shows twenty built-in glyphs and
    /// replaces them a round trip per icon later; asked for here — when the
    /// catalog or the application strip that names them changes, which is long
    /// before
    /// either surface is shown — the wait is already over. Nothing is drawn and
    /// nothing is waited for, and a shell whose resolver produces on the
    /// calling thread prefetches nothing at all.
    pub fn warm_icon_artwork(&mut self, compositor: &Compositor) {
        prefetch_bar_icons(
            self.session.taskbar(),
            compositor.scale(),
            &mut self.artwork_resolver,
            &mut self.artwork,
        );
    }

    /// Start decoding the icon of every application `bundles` names, at the two
    /// sides a window of it will wear it in — its title band and its taskbar
    /// slot.
    ///
    /// A window opens a good while after its application was launched: a spawn,
    /// a load, and the app's own bring-up. Asking on the wake that recorded the
    /// launch therefore has the picture ready by the time there is a window to
    /// put it on; left to the window-open pass, a window appears wearing the
    /// shared application glyph and swaps it for its own a decode later.
    pub fn warm_launched_artwork<'a>(
        &mut self,
        compositor: &Compositor,
        bundles: impl Iterator<Item = &'a str>,
    ) {
        let sides = [
            self.session.taskbar().app_icon_side(compositor.scale()),
            compositor.title_identity_icon_side(),
        ];
        for bundle in bundles {
            let request = IconRequest::bundle(IconKind::AppBundle, bundle);
            for side in sides {
                self.artwork
                    .prefetch(&mut self.artwork_resolver, request, side);
            }
        }
    }

    /// Repaint the bar's items whose picture the `landed` decodes moved,
    /// because the paint that wanted them fell back to a built-in glyph.
    ///
    /// The desktop's own icons are the other half of the same answer, marked by
    /// [`mark_desktop_artwork`](Self::mark_desktop_artwork) and presented with
    /// whatever else changed the column, so a decode that lands is drawn
    /// wherever it belongs without the embedder having to know which of the
    /// bar's surfaces show icons, or which of their items one picture is worth.
    pub fn present_icon_artwork(&mut self, compositor: &mut Compositor, landed: &Landed) {
        let scale = compositor.scale();
        self.session.taskbar_mut().adopt_icon_artwork(landed, scale);
        self.present(compositor);
        self.repaint_drag(compositor, landed);
    }

    /// Ask for the picture of every icon `desktop` shows, drawing nothing, so
    /// the artwork producer learns what is on screen after a pass that
    /// repainted only some of it.
    pub fn want_desktop_artwork<S: DirectorySource>(
        &mut self,
        compositor: &Compositor,
        desktop: &Desktop<S>,
    ) {
        let layout = self.desktop_layout(compositor, desktop);
        let theme = self.session.active_theme();
        let (artwork, resolver): (_, &mut dyn ArtworkResolver) =
            (&mut self.artwork, &mut self.artwork_resolver);
        desktop.want_shown_artwork(&layout, compositor.scale(), theme, |request, side| {
            artwork.prefetch(resolver, request, side);
        });
    }

    /// Ask for the picture of every card a carried drag shows, as
    /// [`want_desktop_artwork`](Self::want_desktop_artwork) asks for the
    /// desktop's: a RISC OS application's sprite is produced among the
    /// thumbnails a sweep withdraws when nothing asked for them.
    pub fn want_drag_artwork(&mut self, compositor: &Compositor) {
        let theme = self.session.active_theme();
        let (artwork, resolver): (_, &mut dyn ArtworkResolver) =
            (&mut self.artwork, &mut self.artwork_resolver);
        self.drag
            .each_picture((compositor.scale(), theme), |request, side| {
                artwork.prefetch(resolver, request, side);
            });
    }

    /// Ask for the picture of every slot `shown` names, drawing nothing: what
    /// a surface the shell does not paint itself, a picker, asks before a
    /// sweep, as [`want_desktop_artwork`](Self::want_desktop_artwork) asks
    /// for the desktop's. `shown` lays its slots out in the theme it is handed.
    pub fn want_artwork(
        &mut self,
        shown: impl FnOnce(&Theme, &mut dyn FnMut(IconRequest<'_>, u32)),
    ) {
        let theme = self.session.active_theme();
        let (artwork, resolver): (_, &mut dyn ArtworkResolver) =
            (&mut self.artwork, &mut self.artwork_resolver);
        shown(theme, &mut |request, side| {
            artwork.prefetch(resolver, request, side);
        });
    }

    /// Add to `damage` the cells of `desktop`'s icons whose picture the
    /// `landed` decodes moved, at the geometry and theme
    /// [`present_desktop_area`](Self::present_desktop_area) paints them in.
    pub fn mark_desktop_artwork<S: DirectorySource>(
        &self,
        compositor: &Compositor,
        desktop: &Desktop<S>,
        landed: &Landed,
        damage: &mut Region,
    ) {
        let layout = self.desktop_layout(compositor, desktop);
        let theme = self.session.active_theme();
        desktop.mark_artwork(&layout, compositor.scale(), theme, landed, damage);
    }

    /// Install the screen-sized, already-fitted `wallpaper` the desktop layer
    /// is painted over, or `None` to leave the backdrop colour as the whole
    /// base. The next [`present_desktop`](Self::present_desktop) shows it.
    ///
    /// The embedder prepares the pixels: it holds the capability to read the
    /// user's chosen image and the sandbox that decodes it, and it fits them
    /// to the screen through the one shared placement. The shell blits what it
    /// is handed and parses nothing.
    ///
    /// The new ground dissolves into place rather than replacing the old one
    /// between two frames — see [`BackdropFade`] — so this needs the clock and
    /// the `backdrop` the settings name, which is both the colour under a
    /// picture's margins and the whole ground when there is no picture. The
    /// desktop layer then owes a repaint per frame until
    /// [`backdrop_settled`](Self::backdrop_settled).
    pub fn set_wallpaper(&mut self, wallpaper: Option<Surface>, backdrop: Backdrop, now_ns: u64) {
        let leaving = self
            .wallpaper
            .take()
            .and_then(|picture| flatten_ground(&picture, self.backdrop_colour(backdrop)));
        self.wallpaper = wallpaper;
        // Neither ground has a picture in it, so there is nothing to dissolve
        // between: a desktop with no wallpaper, told again that it has none,
        // arms no timer and repaints nothing.
        if leaving.is_none() && self.wallpaper.is_none() {
            return;
        }
        let span = self
            .session
            .active_theme()
            .motion()
            .duration(MotionInteraction::BackdropChange);
        self.backdrop_fade.begin(now_ns, span, leaving);
    }

    /// Whether the backdrop has finished arriving, so the desktop layer owes
    /// no further repaint of its own.
    #[must_use]
    pub const fn backdrop_settled(&self) -> bool {
        self.backdrop_fade.settled()
    }

    /// Step the backdrop's crossfade to `now_ns`, answering whether the ground
    /// changed and the desktop layer owes a repaint.
    pub fn advance_backdrop(&mut self, now_ns: u64) -> bool {
        self.backdrop_fade.advance(now_ns)
    }

    /// `park_ns` shortened to the backdrop crossfade's next frame on a display
    /// refreshing at `refresh`, or left as it is when nothing is dissolving.
    #[must_use]
    pub fn backdrop_park_deadline_ns(
        &self,
        now_ns: u64,
        park_ns: u64,
        refresh: RefreshRate,
    ) -> u64 {
        self.backdrop_fade
            .park_deadline_ns(now_ns, park_ns, refresh)
    }

    /// Repaint the whole desktop layer — the wallpaper (or the backdrop colour
    /// the settings name) with the icon column over it — beneath every window.
    ///
    /// This is for the changes that genuinely alter the whole layer: bring-up,
    /// a new wallpaper, a theme switch, a re-list that moved the icons. A
    /// change confined to some icons goes through
    /// [`present_desktop_area`](Self::present_desktop_area) instead.
    ///
    /// The layer is repainted in place, into the screen-sized buffer the
    /// compositor already holds, so even a whole-layer repaint costs a paint
    /// rather than a paint plus a multi-megabyte allocation. Icons are laid out
    /// in the work area — which excludes the taskbar's band — so nothing is
    /// ever drawn under the bar. Each icon's artwork is resolved through the
    /// same seat-wide cache and seams the taskbar draws from, at exactly the
    /// slot side the tile will paint it in, and an icon the store cannot supply
    /// falls back to its built-in glyph.
    ///
    /// Fails closed: a screen-sized layer the heap will not give back leaves
    /// the desktop exactly as it was rather than blanking it.
    pub fn present_desktop<S: DirectorySource>(
        &mut self,
        compositor: &mut Compositor,
        desktop: &Desktop<S>,
    ) {
        let whole = Region::from(compositor.screen_rect());
        self.present_desktop_area(compositor, desktop, &whole);
    }

    /// Lay out and draw again the text the desktop layer shows — its icons'
    /// names — leaving the ground between them alone: what a landing of text
    /// drawn provisionally owes the layer.
    pub fn present_desktop_text<S: DirectorySource>(
        &mut self,
        compositor: &mut Compositor,
        desktop: &Desktop<S>,
    ) {
        let layout = self.desktop_layout(compositor, desktop);
        let mut cells = damage::sink();
        desktop.text_landed(&layout, &mut cells);
        if !cells.is_empty() {
            self.present_desktop_area(compositor, desktop, &cells);
        }
    }

    /// Repaint just the parts of the desktop layer covered by `area`.
    ///
    /// This is the ordinary path, and [`present_desktop`](Self::present_desktop)
    /// is the whole-screen case of it: the desktop's own gestures report the
    /// icon cells they changed, so moving a selection or gaining and losing
    /// the keyboard costs those cells. Repainting the layer
    /// whole for a highlight would recomposite every window above it and blur
    /// every frosted backdrop over it again, which is why the model reports
    /// cells rather than a flag.
    ///
    /// Every rectangle is painted the same way, so a partial repaint and a
    /// whole one cannot disagree about a pixel: the backdrop colour goes down
    /// first, the ground composites over it, and the icons that reach the
    /// rectangle draw over that. Laying the colour down under the wallpaper is
    /// what makes a letterboxed or centred picture show the user's chosen
    /// backdrop in the margins it does not cover, rather than whatever the
    /// previous frame happened to leave there. Mid-crossfade the ground is the
    /// mix of the two grounds, laid down by the one ground routine every
    /// rectangle paints through, so a rectangle repainted for a selection
    /// during a fade still comes out the same as its neighbours.
    pub fn present_desktop_area<S: DirectorySource>(
        &mut self,
        compositor: &mut Compositor,
        desktop: &Desktop<S>,
        area: &Region,
    ) {
        let screen = compositor.screen_rect();
        let scale = compositor.scale();
        let layout = self.desktop_layout(compositor, desktop);
        let backdrop = self.backdrop_colour(desktop.settings().backdrop);
        let theme = self.session.active_theme();
        let wallpaper = self.wallpaper.as_ref();
        let ground = wallpaper.is_none().then_some(backdrop);
        let fade = &self.backdrop_fade;
        let cache = &mut self.artwork;
        let resolver: &mut dyn ArtworkResolver = &mut self.artwork_resolver;
        compositor.repaint_desktop(area, |surface, rects| {
            let mut artwork = IconArtworkSource::new(cache, resolver);
            for rect in rects {
                // The layer sits at the screen origin and every rectangle is
                // clipped to it, so its corner is a surface coordinate; a
                // rectangle that somehow is not addressable is left alone
                // rather than painted somewhere else.
                let Some((x, y)) = rect.surface_origin() else {
                    continue;
                };
                surface.with_clip(x, y, rect.width, rect.height, |surface| {
                    surface.fill_rect(0, 0, screen.width, screen.height, backdrop);
                    paint_ground(surface, wallpaper, fade);
                    desktop.render(surface, &layout, scale, theme, &mut artwork, *rect, ground);
                });
            }
        });
    }

    /// Whether every icon `desktop` shows is drawn as it will stay: none waits
    /// on a picture still being produced.
    pub fn desktop_drawn_as_kept<S: DirectorySource>(
        &mut self,
        compositor: &Compositor,
        desktop: &Desktop<S>,
    ) -> bool {
        let layout = self.desktop_layout(compositor, desktop);
        let theme = self.session.active_theme();
        let cache = &self.artwork;
        let resolver: &mut dyn ArtworkResolver = &mut self.artwork_resolver;
        let mut kept = true;
        desktop.want_shown_artwork(&layout, compositor.scale(), theme, |request, side| {
            kept = kept && cache.settled(resolver, request, side);
        });
        kept
    }

    /// The colour the desktop layer shows wherever the wallpaper does not
    /// reach: the active theme's own desktop colour, or the flat colour the
    /// user's settings name.
    fn backdrop_colour(&self, backdrop: Backdrop) -> Color {
        match backdrop {
            Backdrop::Theme => self.desktop_background(),
            Backdrop::Colour(colour) => Color::from(colour),
        }
    }

    /// Bring the compositor's windows into line with the open menu chain:
    /// draw every plate and the information panel it lists, and take down
    /// everything it no longer has.
    ///
    /// Reconciliation rather than a set of add/remove calls, so a surface can
    /// never outlive the state that placed it and no path has to remember to
    /// take one down. A closed chain lists nothing, which is what clears the
    /// screen.
    ///
    /// Plates are composited as **transients of the owner window** when the
    /// chain has one, so they ride its stacking rather than re-asserting an
    /// arrangement per frame. A chain the desktop opened for itself has no
    /// owner and its plates are ordinary session surfaces.
    ///
    /// Every surface of the chain is desktop chrome like the bar and its
    /// popups: it is painted on the session's floating theme and asks the
    /// compositor to frost what is behind it by the same
    /// `chrome_backdrop_blur`. The rounding and the frosting are applied to
    /// every surface on one path, whichever way its window was obtained, so a
    /// re-used plate cannot keep a look the chain no longer asks for.
    ///
    /// **A surface already on screen keeps its pixels and is repainted only
    /// where the chain says they changed.** A plate is retained chrome, so
    /// moving a highlight costs the row the mark left and the row it arrived
    /// on — two rows re-derived and two rectangles marked — where re-handing
    /// the compositor a freshly rendered plate would allocate one, paint all
    /// of it, and mark the whole rectangle for recomposition over a frosted
    /// backdrop. A surface that has not changed at all is not touched, which
    /// is what keeps a highlight moving on the root plate from repainting its
    /// open submenu and the information panel beside it.
    ///
    /// Fails closed: a plate surface the heap will not give back leaves what
    /// is on screen untouched rather than showing an empty window, and the
    /// chain keeps what that surface owed so the next pass paints it.
    /// Returns `false` when a plate could not be given a surface, which the
    /// caller answers the chain's owner `NoResources` for: a chain the desktop
    /// cannot draw is refused honestly rather than left half on the screen.
    pub fn present_menu_chain(
        &mut self,
        compositor: &mut Compositor,
        chain: &mut MenuChain,
        owner: Option<WindowId>,
    ) -> bool {
        // A plate is composited as its owner's transient, so a chain opened
        // under a different owner cannot inherit the displaced chain's
        // windows: re-used, they would ride the wrong family's stacking.
        if self.menu_owner != owner {
            for (_, id) in core::mem::take(&mut self.menu_windows) {
                self.drop_menu_window(compositor, id);
            }
            self.menu_owner = owner;
        }
        let scale = compositor.scale();
        let geom = chain_geometry(&self.session, compositor);
        // A candidate row's own application icon is resolved before the
        // paint, so the row that asked for it is drawn with it in the same
        // frame — and the paint itself reads nothing.
        resolve_chain_icons(chain, &geom, &mut self.artwork_resolver, &mut self.artwork);
        // Every chain surface lays its own rounded plate, so the compositor
        // takes that shape as it is rather than cutting the corners again.
        let corners =
            Corners::painted(scale.scale_length(geom.theme.metrics().popup_corner_radius));
        let blur = geom.theme.backdrop_blur();
        let opening = self.menu_windows.is_empty();
        let mut kept: Vec<(SurfaceKind, WindowId)> = Vec::new();
        let mut drawn = true;
        for placed in chain.surfaces() {
            let size = (placed.rect.width, placed.rect.height);
            let live = self
                .menu_windows
                .iter()
                .find(|(kind, _)| *kind == placed.kind)
                .map(|(_, id)| *id)
                .filter(|id| compositor.window(*id).is_some());
            let painted = if let Some(id) = live {
                // Moved before it is painted, so the rectangles the repaint
                // marks are the ones the surface now occupies.
                compositor.move_window(id, placed.rect.origin);
                let area = match placed.repaint {
                    Repaint::Whole => Region::from(Rect::new(0, 0, size.0, size.1)),
                    Repaint::Parts(parts) => parts,
                };
                compositor
                    .repaint_window(id, size, &area, |surface, rects| {
                        damage::paint_parts(surface, rects, |surface| {
                            chain.render_surface(placed.kind, surface, &geom);
                        });
                    })
                    .then_some(id)
            } else {
                let Some(mut pixels) = Surface::new(size.0, size.1) else {
                    drawn = false;
                    continue;
                };
                chain.render_surface(placed.kind, &mut pixels, &geom);
                match owner {
                    Some(parent) => {
                        compositor.add_transient_window(parent, placed.rect.origin, pixels)
                    }
                    None => Some(compositor.add_window(placed.rect.origin, pixels)),
                }
            };
            let Some(id) = painted else {
                drawn = false;
                continue;
            };
            compositor.set_corners(id, corners);
            compositor.set_backdrop_blur(id, blur);
            compositor.set_casts_shadow(id, true);
            kept.push((placed.kind, id));
            chain.presented(placed.kind);
        }
        // What the row under the pointer explains, if it explains anything.
        // Read once the plates are placed, so the region names where the row
        // actually is; taken as an owned line because declaring it needs the
        // seat and the geometry is borrowed from the session.
        let explained = chain
            .hovered_tip(&geom)
            .and_then(|(rect, why)| tip_region(rect).map(|region| (region, String::from(why))));
        for (kind, id) in core::mem::take(&mut self.menu_windows) {
            if !kept.iter().any(|(live, _)| *live == kind) {
                self.drop_menu_window(compositor, id);
            }
        }
        self.menu_windows = kept;
        // The chain has the pointer from here, whether or not an event
        // follows: what its rest opened is not left up beside the menu.
        if opening && !self.menu_windows.is_empty() {
            self.yield_pointer(compositor);
            self.present(compositor);
        }
        match explained {
            Some((region, why)) => self.declare_chain_tooltip(region, &why),
            // A chain that closed, or a row that has nothing to explain, has
            // the same answer: nothing to show.
            None => self.withdraw_chain_tooltip(),
        };
        self.follow_focus(compositor);
        drawn
    }

    /// Route one seat event into `chain`, which holds the seat, at the pointer
    /// the shell tracks. A close queues its answer on the chain, and a
    /// clipboard chord reaches an open quick-entry field through `clipboard`.
    ///
    /// The shell follows the device and counts the rest a row's explanation
    /// waits on; nothing behind the chain is told of the event. What the chain
    /// answers is its lent window's, and all of a press held there until it
    /// comes up, is routed as the seat routes any event, and that outcome is
    /// the embedder's to carry out.
    pub fn route_to_chain(
        &mut self,
        compositor: &mut Compositor,
        chain: &mut MenuChain,
        event: &InputEvent,
        clipboard: &mut dyn TextClipboard,
        now_ns: u64,
    ) -> Option<ShellOutcome> {
        if let InputEvent::PointerMoved { to } = *event {
            self.router.track_pointer(to);
        }
        let geom = chain_geometry(&self.session, compositor);
        let key = match event {
            InputEvent::KeyPressed { key, modifiers } => {
                let chord = ClipboardChord::of(*key, *modifiers);
                if chord.is_some_and(|chord| chain.entry_chord(chord, clipboard, &geom).is_some()) {
                    return None;
                }
                true
            }
            InputEvent::KeyReleased { .. } => true,
            _ => false,
        };
        let held = !key && self.lent.is_some() && self.router.holds_press();
        let at = self.router.pointer();
        if held || chain.handle(event, at, &geom, now_ns) == ChainAction::Lent {
            return Some(self.apply(*event, compositor, now_ns));
        }
        self.yield_pointer(compositor);
        self.follow_tooltip(event, now_ns, compositor);
        None
    }

    /// Lend `window` to the chain as a row's child, standing with its top
    /// left at `at` in front of every window and holding the keyboard; none,
    /// to take back the window last lent, out of sight until its owner shows
    /// it again.
    pub fn lend_to_chain(&mut self, compositor: &mut Compositor, lent: Option<(WindowId, Point)>) {
        if let (Some(held), Some((window, at))) = (self.lent.as_mut(), lent) {
            if held.window == window {
                if held.at != at {
                    held.at = at;
                    compositor.move_window(window, at);
                }
                return;
            }
        }
        if let Some(was) = self.lent.take() {
            self.yield_pointer(compositor);
            compositor.set_visible(was.window, false);
            // The keyboard goes back where the lend took it from.
            if self.router.focused() == Some(was.window) {
                let back = was
                    .focused
                    .is_some_and(|before| self.router.focus(before, compositor));
                if !back {
                    self.router.unfocus();
                }
                self.follow_focus(compositor);
            }
        }
        let Some((window, at)) = lent else {
            return;
        };
        let focused = self.router.focused();
        compositor.move_window(window, at);
        compositor.set_visible(window, true);
        compositor.raise(window);
        if focused != Some(window) {
            self.router.focus(window, compositor);
            self.follow_focus(compositor);
        }
        self.lent = Some(LentChild {
            window,
            at,
            focused: focused.filter(|&before| before != window),
        });
    }

    /// Let `chain` settle a crossing, or stop drawing a row as just chosen,
    /// where the deadline has passed, answering whether it changed and so
    /// owes a presentation.
    pub fn tick_menu_chain(
        &self,
        compositor: &Compositor,
        chain: &mut MenuChain,
        now_ns: u64,
    ) -> bool {
        chain.tick(now_ns, &chain_geometry(&self.session, compositor))
    }

    /// Take the next key record from `keyboard`, keeping the seat's modifiers
    /// current whoever holds the seat.
    ///
    /// Every keyboard drain goes through here. A modifier edge is seat state,
    /// not a key any holder receives, so it reaches the window manager's copy
    /// that clicks are stamped with even while a menu chain, the lock or the
    /// screensaver takes the keys.
    ///
    /// # Errors
    ///
    /// The channel's fault, or the refusal of a malformed record.
    pub fn poll_key<C: KeyInputChannel>(
        &mut self,
        keyboard: &mut KeyboardInputSource<C>,
        compositor: &mut Compositor,
        now_ns: u64,
    ) -> Result<Option<(InputEvent, KeyInput)>, Errno> {
        let repeats = self
            .router
            .raw_keyboard(compositor, self.session.taskbar())
            .is_none();
        let polled = keyboard.poll_record(now_ns, self.router.focused(), repeats)?;
        if let Some((edge @ InputEvent::ModifiersChanged { .. }, _)) = polled {
            let _ = self.router.handle(
                edge,
                compositor,
                self.session.taskbar_mut(),
                &self.presenter,
                now_ns,
            );
        }
        Ok(polled)
    }

    /// Record what `src` declared for a region of its own client area, or
    /// withdraw it when `text` is empty. Answers whether the screen changed.
    ///
    /// A declaration landing under a pointer already at rest on it starts
    /// counting rather than waiting for a sample that will not come.
    pub fn declare_tooltip(
        &mut self,
        src: TipSource,
        region: WindowRegion,
        text: &str,
        compositor: &Compositor,
    ) -> bool {
        let origin = self
            .tip
            .resting_at()
            .and_then(|at| self.tip_under(at, compositor).origin_of(src));
        self.tip.declare(src, region, text, origin)
    }

    /// Forget everything `src` declared: it closed, or its owner died.
    pub fn forget_tooltip(&mut self, src: TipSource) -> bool {
        self.tip.forget(src)
    }

    /// Take any tip down and disarm the dwell — a press, a key, a scroll, or
    /// any change of scale, theme or mode. None of them is *about* the tip.
    pub fn dismiss_tooltip(&mut self) -> bool {
        self.tip.dismiss()
    }

    /// Note the pointer at screen `at`, arming or clearing the dwell.
    pub fn tooltip_pointer(&mut self, at: Point, now_ns: u64, compositor: &Compositor) -> bool {
        let under = if self.tip.has_declarations() {
            self.tip_under(at, compositor)
        } else {
            TipUnder(None)
        };
        self.tip
            .pointer_moved(at, now_ns, |src| under.origin_of(src))
    }

    /// Resolve a dwell that has come due, answering whether the screen
    /// changed.
    pub fn tooltip_tick(&mut self, now_ns: u64, compositor: &Compositor) -> bool {
        let gone = self.recheck_tooltip(compositor);
        self.tip.tick(now_ns) || gone
    }

    /// Take down a tip something has since come in front of, answering
    /// whether the screen changed.
    fn recheck_tooltip(&mut self, compositor: &Compositor) -> bool {
        let Some(at) = self.tip.pending_at() else {
            return false;
        };
        let under = self.tip_under(at, compositor);
        self.tip.recheck(|src| under.origin_of(src))
    }

    /// Follow one input `event`: a tip answers a *resting* pointer, so motion
    /// arms or clears the dwell, and every other event means the user has
    /// moved on from asking.
    fn follow_tooltip(&mut self, event: &InputEvent, now_ns: u64, compositor: &Compositor) {
        if matches!(event, InputEvent::PointerMoved { .. }) {
            self.tooltip_pointer(self.router.pointer(), now_ns, compositor);
        } else {
            self.dismiss_tooltip();
        }
    }

    /// The one tip source a pointer at `at` may ask. A tip is drawn over
    /// everything, so an application's window answers only where it is what is
    /// drawn there and the pointer is the applications' to use.
    fn tip_under(&self, at: Point, compositor: &Compositor) -> TipUnder {
        let over = compositor.window_at(at);
        let lent = self.lent.map(|lent| lent.window);
        let source = if !self.menu_windows.is_empty() && (over.is_none() || over != lent) {
            Some(TipSource::Chain)
        } else if self.router.yielded() {
            over.map(TipSource::Desktop)
        } else if self.session.taskbar().modal_open() {
            None
        } else {
            over.map(TipSource::Window)
        };
        TipUnder(source.and_then(|source| Some((source, tip_origin(source, compositor)?))))
    }

    /// The park this seat needs, shortened to the moment a pending tip is due.
    #[must_use]
    pub fn tooltip_park_deadline_ns(&self, now_ns: u64, park_ns: u64) -> u64 {
        self.tip.park_deadline_ns(now_ns, park_ns)
    }

    /// Declare the explanation for the chain row the pointer rests on, in
    /// screen pixels.
    ///
    /// The chain's plates are the desktop's own surfaces, so it knows where
    /// the row is and states the region directly rather than in some window's
    /// client space.
    fn declare_chain_tooltip(&mut self, region: WindowRegion, text: &str) -> bool {
        self.tip
            .declare(TipSource::Chain, region, text, Some(CHAIN_ORIGIN))
    }

    /// Withdraw it: no row under the pointer explains anything, or the chain
    /// closed.
    ///
    /// Its own call rather than an empty-text `declare`, because a withdrawal
    /// has no region to state and the desktop is the declarer here — there is
    /// no caller to invent one.
    fn withdraw_chain_tooltip(&mut self) -> bool {
        self.tip.withdraw(TipSource::Chain)
    }

    /// Put the shown tip's plate on screen, or take it down when none is
    /// shown. Answers whether anything was drawn.
    ///
    /// Presented after the menu chain so a tip explaining a row sits above the
    /// plate it explains, and marked input-transparent so it never becomes the
    /// pointer target it appeared under.
    pub fn present_tooltip(&mut self, compositor: &mut Compositor) -> bool {
        let scale = compositor.scale();
        let theme = self.session.floating_theme();
        let viewport = compositor.screen_rect();
        let placed = self
            .tip
            .placed(viewport, scale, theme, |src| tip_origin(src, compositor));
        let Some((tooltip, rect)) = placed else {
            if let Some(id) = self.tip_window.take() {
                compositor.remove(id);
            }
            return false;
        };
        let size = (rect.width, rect.height);
        let live = self
            .tip_window
            .filter(|id| compositor.window(*id).is_some());
        let painted = if let Some(id) = live {
            compositor.move_window(id, rect.origin);
            let area = Region::from(Rect::new(0, 0, size.0, size.1));
            compositor
                .repaint_window(id, size, &area, |surface, rects| {
                    damage::paint_parts(surface, rects, |surface| {
                        tooltip.render(surface, Rect::new(0, 0, size.0, size.1), scale, theme);
                    });
                })
                .then_some(id)
        } else {
            let Some(mut pixels) = Surface::new(size.0, size.1) else {
                return false;
            };
            tooltip.render(&mut pixels, Rect::new(0, 0, size.0, size.1), scale, theme);
            Some(compositor.add_window(rect.origin, pixels))
        };
        let Some(id) = painted else {
            return false;
        };
        compositor.set_pointer_catch(id, PointerCatch::None);
        let radius = scale.scale_length(theme.metrics().popup_corner_radius);
        compositor.set_corners(id, Corners::painted(radius));
        compositor.set_casts_shadow(id, true);
        compositor.raise(id);
        self.tip_window = Some(id);
        true
    }

    /// Take one of the chain's compositor windows down, giving the keyboard
    /// back if the router was pointing at it.
    fn drop_menu_window(&mut self, compositor: &mut Compositor, id: WindowId) {
        compositor.remove(id);
        if self.router.focused() == Some(id) {
            self.router.unfocus();
        }
    }

    /// The grid the desktop's icons occupy on this output: the shared column
    /// laid out in the work area at the output's density, arranged from the
    /// edge the user's settings name.
    ///
    /// The one place the desktop's geometry is decided, so what a press is
    /// hit-tested against and what [`present_desktop`](Self::present_desktop)
    /// paints can never be two different grids.
    #[must_use]
    pub fn desktop_layout<S: DirectorySource>(
        &self,
        compositor: &Compositor,
        desktop: &Desktop<S>,
    ) -> GridView {
        desktop.layout(
            self.work_area(compositor),
            compositor.scale(),
            self.session.active_theme(),
        )
    }

    /// Hand the taskbar's program-library popup the resolved `catalog` (the
    /// machine store merged with the user's overlay) and re-present, so an
    /// open popup refreshes in the same frame it is re-catalogued.
    pub fn set_library(&mut self, compositor: &mut Compositor, catalog: Catalog) {
        self.session.taskbar_mut().set_library_catalog(catalog);
        self.present(compositor);
    }

    /// Hand the launcher each entry's manifest facts, read in the same scan
    /// as the catalog.
    pub fn set_library_facts(
        &mut self,
        facts: alloc::collections::BTreeMap<tairix_proglib::EntryId, tairix_taskbar::AppIdentity>,
    ) {
        self.session.taskbar_mut().set_library_facts(facts);
    }

    /// Hand the launcher the account's shelf and re-present, so a favourite
    /// kept from its menu shows in the frame after the menu closes.
    pub fn set_library_shelf(&mut self, compositor: &mut Compositor, fresh: tairix_proglib::Shelf) {
        self.session.taskbar_mut().set_library_shelf(fresh);
        self.present(compositor);
    }

    /// Hand the launcher which bundle directories are running, presenting the
    /// marks that moved.
    pub fn set_library_running(
        &mut self,
        compositor: &mut Compositor,
        bundles: alloc::collections::BTreeSet<alloc::string::String>,
    ) {
        if self
            .session
            .taskbar_mut()
            .set_library_running(bundles, compositor.scale())
        {
            self.present(compositor);
        }
    }

    /// Open the launcher if it is closed, close it if open — the lone tap of
    /// the Meta key — at `now_ns`, answering what the bar asks the embedder
    /// for and presenting.
    pub fn toggle_library(&mut self, compositor: &mut Compositor, now_ns: u64) -> TaskbarResponse {
        let response = self
            .session
            .taskbar_mut()
            .toggle_library(now_ns, compositor.scale());
        self.present(compositor);
        response
    }

    /// Step the launcher's motion to `now_ns`, presenting what the frame
    /// changed: the window's rise and fade cost a placement, not a repaint.
    pub fn advance_library(&mut self, compositor: &mut Compositor, now_ns: u64) {
        if self
            .session
            .taskbar_mut()
            .advance_library(now_ns, compositor.scale())
        {
            self.present(compositor);
        }
    }

    /// `park_ns` shortened to the launcher's next frame of motion on a display
    /// refreshing at `refresh`, or left as it is while nothing moves.
    #[must_use]
    pub fn library_park_deadline_ns(&self, now_ns: u64, park_ns: u64, refresh: RefreshRate) -> u64 {
        park_within(
            park_ns,
            self.session
                .taskbar()
                .library_next_frame_in(now_ns, refresh),
        )
    }

    /// Hand the taskbar's application strip the session's freshly resolved
    /// slots and re-present, so the strip reflects a launch, an exit, a
    /// window opening or closing, or a re-declaration in the same frame.
    pub fn set_apps(&mut self, compositor: &mut Compositor, apps: Vec<AppSlot>) {
        let scale = compositor.scale();
        self.session.taskbar_mut().set_apps(apps, scale);
        self.forget_drop_slot(scale);
        self.present(compositor);
    }

    /// Open the bar's hover window picker over the application at strip
    /// index `app` with one cell per window, and re-present.
    ///
    /// The answer to
    /// [`ShowWindowPicker`](TaskbarResponse::ShowWindowPicker): the session
    /// owns the windows' pixels, so it builds the cells and the bar places
    /// and draws them. The thumbnails are whatever
    /// [`advance_window_thumbnails`](Self::advance_window_thumbnails)
    /// prepared while the pointer rested out the dwell — ordinarily all of
    /// them; a cell whose window was not reached yet opens on its
    /// application's glyph and is filled by a later slice. Refused, changing
    /// nothing, for fewer cells than there is a choice between.
    pub fn show_window_picker(&mut self, compositor: &mut Compositor, app: usize) {
        let scale = compositor.scale();
        let entries = {
            let (taskbar, thumbs) = (self.session.taskbar(), &mut self.thumbs);
            picker_cells(taskbar, app, |window| thumbs.take(window))
        };
        self.session
            .taskbar_mut()
            .show_window_picker(app, entries, scale);
        self.present(compositor);
    }

    /// Scale one window frame the hover window picker wants, returning
    /// whether the screen changed.
    ///
    /// The embedder calls this once per turn of its serve loop. It prepares
    /// the application the pointer is resting its dwell out on — so the
    /// picker opens already drawn — and goes on filling the cells of an open
    /// picker whose slices had not all landed. One window per turn is what
    /// keeps a screenful of windows from stopping the loop: the desktop
    /// serves input, presents, and IPC between the slices.
    ///
    /// A pointer resting on nothing drops the preparation, so prepared pixels
    /// are held only while there is a picker to show them in.
    pub fn advance_window_thumbnails(&mut self, compositor: &mut Compositor) -> bool {
        let open = self.session.taskbar().picker().app();
        let Some(app) = self.router.dwelling_app().or(open) else {
            self.thumbs.forget();
            return false;
        };
        let Some(windows) = self
            .session
            .taskbar()
            .apps()
            .get(app)
            .map(|slot| slot.windows().to_vec())
        else {
            self.thumbs.forget();
            return false;
        };
        self.thumbs.aim(app, &windows);
        let Some(window) = self.thumbs.next_owed() else {
            return false;
        };
        let (width, height) = self
            .session
            .taskbar()
            .picker_thumbnail_size(compositor.scale());
        // A window that has not presented, or whose content the pressure
        // ladder released, has no pixels to scale: its cell keeps the
        // application's glyph and the remaining slices carry on.
        let Some(scaled) = self
            .tasks
            .window_for(window)
            .and_then(|wm| compositor.window_thumbnail(wm, width, height))
        else {
            return false;
        };
        if open != Some(app) {
            self.thumbs.store(window, scaled);
            return false;
        }
        // The picker is already up over this application, so the cell that
        // has been showing a glyph takes the thumbnail now.
        let cell = self
            .session
            .taskbar()
            .picker()
            .entries()
            .iter()
            .position(|entry| entry.window() == window);
        let Some(cell) = cell else {
            return false;
        };
        if !self
            .session
            .taskbar_mut()
            .set_picker_thumbnail(cell, scaled)
        {
            return false;
        }
        self.present(compositor);
        true
    }

    /// Whether the hover window picker is owed a thumbnail, so the embedder's
    /// next park is due immediately.
    ///
    /// True from the moment the pointer comes to rest on a multi-window slot
    /// — the queue for it has not been built yet, which is itself work — until
    /// the last of that application's windows has been scaled.
    #[must_use]
    pub fn window_thumbnails_owed(&self) -> bool {
        let open = self.session.taskbar().picker().app();
        match self.router.dwelling_app().or(open) {
            Some(app) => self.thumbs.owed() || !self.thumbs.aimed_at(app),
            None => false,
        }
    }

    /// `park_ns` shortened to the next moment a time-driven bar gesture is
    /// due — the hover picker's opening dwell or closing grace, a held
    /// Switchboard capsule press, the next step of a press held on a popup's
    /// scrollbar — or left exactly as it is when none is pending.
    #[must_use]
    pub fn taskbar_park_deadline_ns(&mut self, now_ns: u64, park_ns: u64) -> u64 {
        let park = self.router.park_deadline_ns(now_ns, park_ns);
        let held = self.session.taskbar_mut().scroll_repeat_deadline(now_ns);
        park_within(park, held.map(|due| due.saturating_sub(now_ns)))
    }

    /// Resolve whatever timed bar gesture has come due at `now_ns`,
    /// re-presenting whatever it changed.
    ///
    /// The embedder calls this when the deadline
    /// [`taskbar_park_deadline_ns`](Self::taskbar_park_deadline_ns) asked for
    /// expires. A tick resolves the hover picker's own two edges — opening
    /// once the pointer has rested out its dwell, closing once it has rested
    /// elsewhere out the grace — and both are the shell's to carry out, so
    /// there is nothing here for the embedder to route.
    pub fn tick_taskbar(&mut self, compositor: &mut Compositor, now_ns: u64) {
        let scale = compositor.scale();
        let response = self.router.tick(self.session.taskbar_mut(), now_ns, scale);
        self.resolve_taskbar(&response, compositor);
        // A picker that went down is a surface going away: the pointer's
        // focus is re-resolved and the latched repaint drawn by the one
        // settling present.
        self.present(compositor);
    }

    /// Serve one notification request from the producer the kernel attests
    /// in `origin`, held to `policy`, re-presenting when the shown set changed
    /// and answering the sound a newly shown notification makes.
    ///
    /// A raise the policy refuses is never shown, and withdraws whatever the
    /// same key showed before: the producer asked for that notice to be
    /// replaced. It is answered as accepted, because the producer did nothing
    /// wrong and a refusal would only invite a retry. A clear always applies.
    /// Only a notification not showing before is heard; an update in place
    /// is not.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for a producer running no verified bundle,
    /// or the notification area's refusal of a raise past its bounds.
    pub fn serve_notify(
        &mut self,
        compositor: &mut Compositor,
        origin: &Origin,
        request: NotifyRequest,
        policy: &NotifyPolicy,
    ) -> Result<Option<SoundEvent>, Errno> {
        let producer = producer_of(origin)?;
        self.notify_sources.note(producer.source);
        let (changed, sound) = match request {
            NotifyRequest::Raise {
                key,
                severity,
                title,
                body,
            } if policy.admits(producer.source.as_str(), severity) => {
                let raised =
                    self.session
                        .taskbar_mut()
                        .raise_notification(TransientNotification::new(
                            producer,
                            key,
                            severity,
                            title.as_str(),
                            body.as_str(),
                        ))?;
                let sound = (raised == Raised::Shown).then(|| arrival_sound(severity));
                (raised.changed(), sound)
            }
            NotifyRequest::Raise { key, .. } | NotifyRequest::Clear { key } => (
                self.session
                    .taskbar_mut()
                    .clear_notification(producer.instance, key),
                None,
            ),
        };
        if changed {
            self.present(compositor);
        }
        Ok(sound)
    }

    /// Step the notifications to `now_ns`, presenting what the frame changed:
    /// a card read long enough leaving, or the popover arriving or gone.
    /// Answers whether the last of them left the screen in it.
    pub fn advance_notifications(&mut self, compositor: &mut Compositor, now_ns: u64) -> bool {
        let taskbar = self.session.taskbar_mut();
        if !taskbar.advance_notifications(now_ns, compositor.scale()) {
            return false;
        }
        let left = !taskbar.notifications().has_notifications();
        self.present(compositor);
        left
    }

    /// `park_ns` shortened to the notifications' next step on a display
    /// refreshing at `refresh`, or left as it is while nothing moves and
    /// nothing is being read.
    #[must_use]
    pub fn notifications_park_deadline_ns(
        &self,
        now_ns: u64,
        park_ns: u64,
        refresh: RefreshRate,
    ) -> u64 {
        park_within(
            park_ns,
            self.session
                .taskbar()
                .notifications_next_step_in(now_ns, refresh),
        )
    }

    /// Show the screen-recording indicator while the desktop records the
    /// screen and take it down after, re-presenting the bar only when that
    /// moved its pixels.
    pub fn set_screen_recording(&mut self, compositor: &mut Compositor, recording: bool) {
        let scale = compositor.scale();
        if self
            .session
            .taskbar_mut()
            .set_screen_recording(recording, scale)
        {
            self.present(compositor);
        }
    }

    /// Show what the audio service reports on the bar, re-presenting it only
    /// when that moved its pixels.
    pub fn set_sound(&mut self, compositor: &mut Compositor, state: tairix_taskbar::SoundState) {
        if self
            .session
            .taskbar_mut()
            .set_sound(state, compositor.scale())
        {
            self.present(compositor);
        }
    }

    /// Withdraw every shown notification `policy` no longer admits,
    /// re-presenting when any went.
    pub fn withdraw_unadmitted(&mut self, compositor: &mut Compositor, policy: &NotifyPolicy) {
        if self.session.taskbar_mut().retain_notifications(|note| {
            policy.admits(note.producer.source.as_str(), note.severity)
        }) {
            self.present(compositor);
        }
    }

    /// Clear every notification raised as `pid`, re-presenting when any were
    /// removed — how the embedder drops a reaped child's notifications, which
    /// it can no longer clear itself.
    pub fn clear_pid_notifications(&mut self, compositor: &mut Compositor, pid: u64) {
        if self.session.taskbar_mut().clear_pid_notifications(pid) {
            self.present(compositor);
        }
    }

    /// Record the application this session runs as.
    pub fn set_own_app(&mut self, app: Option<AppIdentity>) {
        self.own_app = app;
    }

    /// The sources that have posted a notice since the desktop started, for
    /// `caller`, the application the kernel attests is asking.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for any caller but the desktop's own
    /// Settings application: which programs a user runs is theirs to see.
    pub fn notify_sources(&self, caller: Option<&AppIdentity>) -> Result<&[BundleId], Errno> {
        if self.settings_only(caller, "notify-sources") {
            Ok(self.notify_sources.as_slice())
        } else {
            Err(Errno::PermissionDenied)
        }
    }

    /// Whether `caller` is the desktop's own Settings application, recording
    /// the refusal of `request` to any other caller.
    pub(crate) fn settings_only(
        &self,
        caller: Option<&AppIdentity>,
        request: &'static str,
    ) -> bool {
        self.component_only(caller, SETTINGS_BUNDLE, request)
    }

    /// Whether `caller` is the desktop's own component `bundle`, recording the
    /// refusal of `request` to any other caller: an application reaching for
    /// what only a component may do is a decision the audit trail keeps.
    pub(crate) fn component_only(
        &self,
        caller: Option<&AppIdentity>,
        bundle: &'static str,
        request: &'static str,
    ) -> bool {
        let own = is_own_component(caller, self.own_app.as_ref(), bundle);
        if !own {
            tairix_log::log(
                self.audit,
                &tairix_log::Event {
                    level: Level::Warn,
                    id: COMPONENT_REQUEST_REFUSED,
                    message: COMPONENT_REQUEST_REFUSED_MESSAGE,
                    fields: &[
                        Field {
                            key: "request",
                            value: FieldValue::Str(request),
                        },
                        Field {
                            key: "component",
                            value: FieldValue::Str(bundle),
                        },
                        Field {
                            key: "caller",
                            value: FieldValue::Str(caller.map_or("", AppIdentity::bundle_id)),
                        },
                    ],
                },
            );
        }
        own
    }

    /// Relay a tray-signal summary from the attested Switchboard service to
    /// the taskbar capsule, re-presenting when it changed the rendering.
    ///
    /// `None` is the honest "no feed" — the service is absent or exited —
    /// and derives the calm state; the capsule never fabricates. The
    /// embedder attests the producer on the endpoint before this call, so
    /// the model only ever renders what the desktop's own service published.
    pub fn set_tray_summary(&mut self, compositor: &mut Compositor, summary: Option<TraySummary>) {
        if self
            .session
            .taskbar_mut()
            .set_tray_summary(summary, compositor.scale())
        {
            self.present(compositor);
        }
    }

    /// Adopt the network report the Switchboard published (`None` once it is
    /// gone) into the bar's network signal and readout, re-presenting when
    /// either moved.
    pub fn set_network_report(
        &mut self,
        compositor: &mut Compositor,
        report: Option<NetworkReport>,
    ) {
        if self
            .session
            .taskbar_mut()
            .set_network(report, compositor.scale())
        {
            self.present(compositor);
        }
    }

    /// Adopt what the wireless service says of the radio the bar speaks for
    /// (`None` while there is none, or this session may not read it),
    /// re-presenting when it changed the rendering.
    pub fn set_wifi(
        &mut self,
        compositor: &mut Compositor,
        state: Option<tairix_taskbar::WifiState>,
    ) {
        if self
            .session
            .taskbar_mut()
            .set_wifi(state, compositor.scale())
        {
            self.present(compositor);
        }
    }

    /// Adopt the session's own count of unresponsive applications into the
    /// taskbar capsule, re-presenting when it changed the rendering.
    ///
    /// The count comes from the desktop's delivery evidence (the
    /// [`HangTracker`](crate::HangTracker)), not from the Switchboard
    /// service — the session is the one component that observes whether an
    /// app drains its window events.
    pub fn set_tray_unresponsive(&mut self, compositor: &mut Compositor, count: u16) {
        if self
            .session
            .taskbar_mut()
            .set_tray_unresponsive(count, compositor.scale())
        {
            self.present(compositor);
        }
    }

    /// Name the signed-in account to the taskbar, so its trailing capsule
    /// wears that account's identity disc, re-presenting when it changed the
    /// rendering.
    ///
    /// Only the embedder knows who is signed in. A session that never calls
    /// this leaves the capsule on the mark a nameless account gets, rather
    /// than an initial nobody chose.
    pub fn set_account(&mut self, compositor: &mut Compositor, name: &str) {
        if self
            .session
            .taskbar_mut()
            .set_account(name, compositor.scale())
        {
            self.present(compositor);
        }
    }

    /// Attest to the taskbar whether this session's console has a
    /// re-authentication broker, so every menu row that needs one is
    /// offered only where choosing it could really act: the system menu's
    /// *Lock Screen* row, and the clock menu's set-time row.
    ///
    /// Only the embedder knows: the answer turns on the console the session
    /// runs on, which it reads from the kernel. The bar refuses those rows
    /// until told otherwise, so a session that never calls this offers
    /// neither a lock with no way back nor a clock command that could only
    /// fail.
    pub fn set_elevation_available(&mut self, compositor: &mut Compositor, available: bool) {
        self.can_lock = available;
        self.session
            .taskbar_mut()
            .set_elevation_available(available);
        self.present(compositor);
    }

    /// Whether the screen may be locked: a lock nothing could open would
    /// strand the user.
    #[must_use]
    pub const fn can_lock(&self) -> bool {
        self.can_lock
    }

    /// Ask for the screen to be locked on behalf of `caller`, the application
    /// the kernel attests is asking.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for any caller but the desktop's own
    /// Settings application, and [`Errno::NotSupported`] where the screen
    /// cannot be locked at all.
    pub fn request_lock(&mut self, caller: Option<&AppIdentity>) -> Result<(), Errno> {
        if !self.settings_only(caller, "lock-screen") {
            return Err(Errno::PermissionDenied);
        }
        if !self.can_lock {
            return Err(Errno::NotSupported);
        }
        self.asked.lock = true;
        Ok(())
    }

    /// Take a lock request, answering whether one was made.
    pub fn take_lock_request(&mut self) -> bool {
        core::mem::take(&mut self.asked.lock)
    }

    /// Ask for the screensaver `document` describes to be shown now, on behalf
    /// of `caller`, the application the kernel attests is asking, over the
    /// desktop's `settings`; `seat_free` is whether nothing holds the seat.
    ///
    /// The document is read strictly as the screensaver keys and nothing else,
    /// over what the desktop holds, so the preview is the screensaver the
    /// asking pane shows; nothing it names is kept.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for any caller but the desktop's own
    /// Settings application, [`Errno::SeatBusy`] while a lock or the trusted
    /// picker holds the seat, and [`Errno::OutOfRange`] for a document the
    /// screensaver keys do not read.
    pub fn request_screensaver_preview(
        &mut self,
        caller: Option<&AppIdentity>,
        document: &str,
        (settings, seat_free): (&DesktopSettings, bool),
    ) -> Result<(), Errno> {
        if !self.settings_only(caller, "screensaver-preview") {
            return Err(Errno::PermissionDenied);
        }
        if !seat_free {
            return Err(Errno::SeatBusy);
        }
        let asked = merge_within(settings, document, &SettingsKey::SCREENSAVER)
            .map_err(|_| Errno::OutOfRange)?;
        self.asked.preview = Some(ScreensaverPreview::of(&asked));
        Ok(())
    }

    /// Take a screensaver preview request, if one was made.
    pub fn take_screensaver_preview(&mut self) -> Option<ScreensaverPreview> {
        self.asked.preview.take()
    }

    /// Note that Settings read the screensavers to the end of the list.
    pub(crate) fn note_savers_listed(&mut self) {
        self.asked.savers_listed = true;
        self.asked.savers_unshown = true;
    }

    /// Whether this is the first screensaver picture a window has asked for
    /// since the list was last read to its end.
    pub(crate) fn take_savers_unshown(&mut self) -> bool {
        core::mem::take(&mut self.asked.savers_unshown)
    }

    /// Whether Settings read the screensavers to the end of the list since
    /// this was last asked: the stores are then to be read again.
    pub fn take_savers_listed(&mut self) -> bool {
        core::mem::take(&mut self.asked.savers_listed)
    }

    /// The desktop's own backdrop at `width` by `height` — the colour and the
    /// picture over it, and nothing standing on it — or `None` when the heap
    /// will not give one.
    #[must_use]
    pub fn backdrop_ground(&self, backdrop: Backdrop, width: u32, height: u32) -> Option<Surface> {
        let colour = self.backdrop_colour(backdrop);
        match self.wallpaper.as_ref() {
            Some(picture) if picture.width() == width && picture.height() == height => {
                flatten_ground(picture, colour)
            }
            _ => {
                let mut ground = Surface::new(width, height)?;
                ground.fill(colour);
                Some(ground)
            }
        }
    }

    /// The icon bar clock.
    #[must_use]
    pub const fn clock(&self) -> &SessionClock {
        &self.clock
    }

    /// The zone store the clock resolves against.
    #[must_use]
    pub fn zones(&self) -> Option<&'static ZoneInfo<'static>> {
        self.zones.map(|held| held.info)
    }

    /// Hold `zones`: the store the next [`adopt_civil`](Self::adopt_civil)
    /// resolves the clock against, and the descriptor Settings is delegated
    /// it from.
    pub fn set_zones(&mut self, zones: Option<HeldZones>) {
        self.zones = zones;
    }

    /// The descriptor the zone store is delegated from, for `caller`, the
    /// application the kernel attests is asking from process `asker`: the
    /// store is public and read-only, so any application may read local time
    /// from it.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] for a caller no application is attested
    /// as, which the audit trail keeps with the process that asked;
    /// [`Errno::NotFound`] when the session holds no store.
    pub fn zone_store_descriptor(
        &self,
        caller: Option<&AppIdentity>,
        asker: ProcId,
    ) -> Result<u32, Errno> {
        if caller.is_none() {
            let mut hex = [0u8; tairix_abi::PROC_ID_HEX_LEN];
            tairix_log::log(
                self.audit,
                &tairix_log::Event {
                    level: Level::Warn,
                    id: UNATTESTED_REQUEST_REFUSED,
                    message: UNATTESTED_REQUEST_REFUSED_MESSAGE,
                    fields: &[
                        Field {
                            key: "request",
                            value: FieldValue::Str("zone-store"),
                        },
                        Field {
                            key: "process",
                            value: FieldValue::Str(asker.write_hex(&mut hex)),
                        },
                    ],
                },
            );
            return Err(Errno::PermissionDenied);
        }
        self.zones.map(|held| held.fd).ok_or(Errno::NotFound)
    }

    /// Hold `zone` as the machine's own, which the next
    /// [`adopt_civil`](Self::adopt_civil) reads for a user who chose none;
    /// answers whether it moved.
    pub fn set_machine_zone(&mut self, zone: Option<ZoneName>) -> bool {
        core::mem::replace(&mut self.machine_zone, zone) != zone
    }

    /// The machine's own zone, as every windowed application is told it.
    #[must_use]
    pub const fn machine_zone(&self) -> Option<ZoneName> {
        self.machine_zone
    }

    /// The zone the clock reads, as every windowed application is told it.
    #[must_use]
    pub const fn clock_zone(&self) -> Option<ZoneName> {
        self.clock_zone
    }

    /// The file manager's settings in effect.
    #[must_use]
    pub const fn files(&self) -> &FilerPreferences {
        &self.files
    }

    /// Hold `files` as the file manager's settings, read from the store the
    /// session started on, and count this session's publications of them
    /// from `first`.
    ///
    /// The `Desktop` notice carrying the count is machine-wide and every
    /// session publishes it in turn, so `first` is drawn per session: counted
    /// from zero, two sessions' counts would meet.
    pub fn adopt_files(&mut self, files: FilerPreferences, first: u32) {
        self.files = files;
        self.settings_generation = first;
    }

    /// Hold `files`, from a publish of the desktop's document that landed or
    /// the store read in its place, moving the generation every windowed
    /// application is told only when they changed, so the file manager reads
    /// them again exactly when there is something new.
    pub fn adopt_published_files(&mut self, files: FilerPreferences) {
        if self.files != files {
            self.files = files;
            self.settings_generation = self.settings_generation.wrapping_add(1);
        }
    }

    /// Which publication of the file manager's settings is in effect, as
    /// every windowed application is told it.
    #[must_use]
    pub const fn settings_generation(&self) -> u32 {
        self.settings_generation
    }

    /// Read the clock in the zone and region `settings` name — the machine's
    /// zone for a user who chose none — keeping the bar's room for its widest
    /// lines. The clock is due at once, so the change shows on the next wake.
    pub fn adopt_civil(&mut self, settings: &DesktopSettings) -> CivilAdoption {
        let machine = self.machine_zone.as_ref().map(ZoneName::as_str);
        let (civil, (zone, region)) =
            tairix_wallpaper::civil_clock(self.zones(), settings, machine);
        self.clock_zone = self
            .zones
            .as_ref()
            .and_then(|_| ZoneName::new(civil.zone().name()));
        self.clock.set_civil(civil);
        let widest = self.clock.widest();
        let reshaped = self.session.taskbar().clock().widest() != widest.as_slice();
        if reshaped {
            self.session.taskbar_mut().set_clock_widest(widest);
        }
        CivilAdoption {
            zone,
            region,
            reshaped,
        }
    }

    /// Adopt the wall clock's `reading` as of `now_ns`, or note there was
    /// none, presenting the bar where its lines changed; answers whether it
    /// presented.
    ///
    /// The embedder reads the wall clock — the bar and the shell hold no time
    /// source — and hands the reading over.
    pub fn tell_time(
        &mut self,
        compositor: &mut Compositor,
        reading: Option<WallClockReading>,
        now_ns: u64,
    ) -> bool {
        let Some(reading) = reading else {
            self.clock.missed(now_ns);
            return false;
        };
        if !self.clock.adopt(reading, now_ns) {
            return false;
        }
        let lines = self.clock.lines().clone();
        let heading = String::from(self.clock.heading());
        self.session
            .taskbar_mut()
            .set_clock_reading(lines, heading, compositor.scale());
        self.present(compositor);
        true
    }

    /// Attest to the taskbar whether this session can step aside for another
    /// user, so the system menu's *Switch User…* row exists only where the
    /// session could really be resumed afterwards.
    ///
    /// Only the embedder knows: the answer turns on whether it holds the
    /// wake mailbox a session authority resumes this desktop through. The
    /// bar leaves the row out until told otherwise, so a session that never
    /// calls this offers no switch rather than a one-way trip to the login
    /// screen.
    pub fn set_switch_user_available(&mut self, compositor: &mut Compositor, available: bool) {
        self.session
            .taskbar_mut()
            .set_switch_user_available(available);
        self.present(compositor);
    }

    /// Tell the bar whether the Settings component is installed. Only the
    /// menus that open it read this, and they are built when asked for, so
    /// nothing on screen changes with it.
    pub fn set_settings_installed(&mut self, installed: bool) {
        self.session.taskbar_mut().set_settings_installed(installed);
    }

    /// Re-lay the bar for an output whose extent changed under the session,
    /// and repaint every surface the desktop owns over the new screen.
    ///
    /// The compositor must already have adopted the new mode: the desktop's
    /// icons and the bar are placed against the extent it reports, so laying
    /// them out first would place them on the old screen. Used when a
    /// session that stepped aside comes back to a display the next account
    /// re-moded.
    pub fn set_output_layout(&mut self, config: TaskbarConfig, compositor: &mut Compositor) {
        self.session.taskbar_mut().set_config(config);
        self.present(compositor);
        self.refresh_cursor(compositor);
    }

    /// Show, raise, and focus the running task shown as `window`, restoring
    /// it if it was minimised — how the embedder brings an already-open
    /// window forward instead of launching a second copy (the file manager's
    /// idempotent open). Returns `false`, changing nothing, when `window` is
    /// not a tracked task.
    pub fn raise_window(&mut self, compositor: &mut Compositor, window: WindowId) -> bool {
        let Some(task) = self.tasks.task_for(window) else {
            return false;
        };
        // Restore the model first (a minimised task is shown again), then
        // apply the activation to the compositor and highlight the task.
        self.session
            .taskbar_mut()
            .tasks_mut()
            .set_focused(Some(task));
        let raised = self.tasks.raise(compositor, &mut self.router, task);
        if raised {
            self.follow_focus(compositor);
            self.present(compositor);
        }
        raised
    }

    /// Route one input `event` to the desktop, resolving any time-driven
    /// taskbar gesture against the monotonic `now_ns`, and return what it
    /// did.
    ///
    /// The event is applied and the frame it changed is then settled — one
    /// taskbar present, one active-frame sync, one cursor refresh. This is the
    /// single-event entry point; a whole batch of queued events goes through
    /// [`pump`](Self::pump), which applies each and settles the batch once, or
    /// through [`apply`](Self::apply) plus one [`settle`](Self::settle) where
    /// the embedder drains a channel itself.
    pub fn handle(
        &mut self,
        event: InputEvent,
        compositor: &mut Compositor,
        now_ns: u64,
    ) -> ShellOutcome {
        let outcome = self.apply(event, compositor, now_ns);
        self.settle(compositor);
        outcome
    }

    /// Apply one input `event` to the desktop's state, without presenting.
    ///
    /// The event is fanned to the window manager or taskbar by the
    /// [`SessionInputRouter`]'s policy, and a taskbar action is applied where
    /// the shell's own state suffices (the task activate/minimise outcome
    /// drives the compositor). Everything a surface *draws* is left latched on
    /// the taskbar model for `settle` to drain, so applying a
    /// run of samples costs one repaint of each surface that moved rather than
    /// one per sample.
    ///
    /// An embedder that drains its own channel (so it can pair each event
    /// with the device record the event carries) applies each event here in
    /// order and calls [`settle`](Self::settle) once for the batch.
    pub fn apply(
        &mut self,
        event: InputEvent,
        compositor: &mut Compositor,
        now_ns: u64,
    ) -> ShellOutcome {
        let routed = self.router.handle(
            event,
            compositor,
            self.session.taskbar_mut(),
            &self.presenter,
            now_ns,
        );
        self.follow_tooltip(&event, now_ns, compositor);
        match routed {
            SessionInputResponse::Ignored => ShellOutcome::Ignored,
            SessionInputResponse::WindowManager(response) => {
                self.mirror_focus(&response);
                ShellOutcome::WindowManager(response)
            }
            SessionInputResponse::Taskbar(response) => {
                self.resolve_taskbar(&response, compositor);
                ShellOutcome::Taskbar(response)
            }
        }
    }

    /// Carry out the part of a taskbar `response` the shell's own state
    /// suffices for, before the rest is handed to the embedder.
    ///
    /// The one site: an event and a timed
    /// [`tick_taskbar`](Self::tick_taskbar) resolve the same response the
    /// same way.
    fn resolve_taskbar(&mut self, response: &TaskbarResponse, compositor: &mut Compositor) {
        match *response {
            // Choosing a window — in the hover picker, or through the
            // Switchboard capsule's cycle and previous-task gestures —
            // raises it. The bar has already restored and highlighted it in
            // its own model.
            TaskbarResponse::WindowChosen { id } => {
                self.tasks.raise(compositor, &mut self.router, id);
            }
            // A dismissed notification leaves as one read long enough does:
            // the session's next step sets it going.
            TaskbarResponse::DismissNotification { producer, key } => {
                self.session
                    .taskbar_mut()
                    .dismiss_notification(producer, key);
            }
            // The pointer finished its dwell on a slot that has a picker: the
            // shell holds the thumbnails it scaled while that dwell ran, so
            // it opens the picker itself.
            TaskbarResponse::ShowWindowPicker { app } => {
                self.show_window_picker(compositor, app);
            }
            _ => {}
        }
    }

    /// Give the pointer up, because the embedder is taking the input stream
    /// away from the shell for a modal surface of its own — the screen lock, or
    /// the pinboard's backdrop menu.
    ///
    /// Both of those drain the seat's channels straight into themselves so that
    /// nothing behind the plate can be reached, which means the shell will not
    /// see the release that ends a gesture already in flight. This says so: the
    /// gesture ends, and both routers are told the pointer has left, so nothing
    /// sits there with a control lit under a plate the user is looking at. It is
    /// idempotent — the drain says it on every pass rather than working out
    /// which pass was the first. The drain follows the device with
    /// [`track_pointer`](Self::track_pointer), so a press straight after the
    /// stream comes back lands where the pointer is.
    ///
    /// The client whose press was taken, a window a resize settled, and a
    /// window a move left are owed word of it; they are kept for the serve
    /// loop to deliver ([`take_abandoned`](Self::take_abandoned)).
    pub fn yield_pointer(&mut self, compositor: &mut Compositor) {
        let _ = self.unlock_pointer(compositor);
        self.drop_guest_drag(compositor);
        let Abandoned {
            client,
            resized,
            moved,
            ..
        } = self
            .router
            .yield_pointer(compositor, self.session.taskbar_mut());
        self.abandoned.client = self.abandoned.client.or(client);
        self.abandoned.resized = self.abandoned.resized.or(resized);
        self.abandoned.moved = self.abandoned.moved.or(moved);
    }

    /// The window the pointer has left since this was last asked, with where
    /// in its client it last was, which its owner is to be told.
    pub fn take_client_left(&mut self) -> Option<(WindowId, Point)> {
        self.router.take_client_left()
    }

    /// Lock the pointer to `window`, which holds the keyboard and has the
    /// pointer over its content: it stays where it is, is drawn nowhere, and
    /// every pointer event is the window's until the lock ends.
    ///
    /// # Errors
    ///
    /// [`Errno::PermissionDenied`] when `window` may not lock it now — it
    /// does not hold the keyboard, the pointer is not over its content, a
    /// gesture holds the pointer, or a surface of the desktop's has the seat.
    pub fn lock_pointer(
        &mut self,
        window: WindowId,
        compositor: &mut Compositor,
    ) -> Result<(), Errno> {
        if self.router.pointer_lock() == Some(window) {
            return Ok(());
        }
        if !self
            .router
            .lock_pointer(window, compositor, self.session.taskbar())
        {
            return Err(Errno::PermissionDenied);
        }
        self.lock_news.push_back((window, true));
        self.refresh_cursor(compositor);
        Ok(())
    }

    /// End the pointer lock, naming the window it was of: the pointer shows
    /// again where it was locked.
    pub fn unlock_pointer(&mut self, compositor: &mut Compositor) -> Option<WindowId> {
        let window = self.router.unlock_pointer()?;
        self.lock_news.push_back((window, false));
        self.refresh_cursor(compositor);
        Some(window)
    }

    /// The window the pointer is locked to, if any.
    #[must_use]
    pub const fn pointer_lock(&self) -> Option<WindowId> {
        self.router.pointer_lock()
    }

    /// The next window whose pointer lock began (`true`) or ended (`false`)
    /// and is still to be told, oldest first: a lock the window manager ended
    /// itself, the keyboard having left its window, among them.
    pub fn take_lock_news(&mut self, compositor: &mut Compositor) -> Option<(WindowId, bool)> {
        if let Some(window) = self.router.take_lock_ended() {
            self.lock_news.push_back((window, false));
            self.refresh_cursor(compositor);
        }
        self.lock_news.pop_front()
    }

    /// What the last yields of the pointer left the serve loop to tell — the
    /// client whose press is over, a window a resize settled, a window a move
    /// left — and a window the pointer has since left that no routed event
    /// has told yet, leaving nothing owed. A window whose press is over is
    /// told once, not twice.
    pub fn take_abandoned(&mut self) -> Abandoned {
        let mut abandoned = core::mem::take(&mut self.abandoned);
        let held = abandoned.client.map(|(window, _)| window);
        abandoned.left = self
            .router
            .take_client_left()
            .filter(|&(window, _)| Some(window) != held);
        abandoned
    }

    /// Follow the device to `to` without routing a motion — the seat's
    /// position and the cursor's hotspot both, and nothing else — wherever the
    /// device's own position moves with no event: at bring-up, on a screen
    /// change, and while the stream is [yielded](Self::yield_pointer), so the
    /// pointer is where the device put it when the stream comes back.
    pub fn track_pointer(&mut self, to: Point, compositor: &mut Compositor) {
        self.router.track_pointer(to);
        let _ = compositor.move_cursor(to);
    }

    /// Bring the screen up to date with everything the applied events left
    /// changed: one taskbar present, one active-frame sync, one cursor
    /// refresh.
    ///
    /// All three read current state rather than an event, so running them
    /// once after a run of samples lands the same desktop as running them
    /// after each: the present repaints the union of surfaces the samples
    /// latched, the sync compares the *current* focus against the shown
    /// active frame, and the cursor's shape and hotspot follow the pointer's
    /// latest position. Skipping the intermediate passes therefore drops work
    /// nothing could observe — no frame was published between them.
    pub fn settle(&mut self, compositor: &mut Compositor) {
        // Every change to what a taskbar surface draws — an acted response
        // opening a popup, or a pixel-only hover that produced no response at
        // all — latches that surface on the model, so presenting straight from
        // the latch repaints exactly what moved and nothing when the pointer
        // merely crossed dead space.
        self.present(compositor);
        // Whatever the events did to focus — a click-to-activate, a taskbar
        // activate/minimise, a desktop press — keep the decorated active frame
        // in step, so exactly the focused window shows its active title bar.
        self.follow_focus(compositor);
        // A tip shown, moved, or taken down by this batch reaches the screen
        // with it, so the plate never lags the pointer that asked for it.
        self.present_tooltip(compositor);
        self.settle_drag(compositor);
        // The hotspot follows pointer motion and the shape follows what is
        // under it (or the move cursor during a drag), so the desktop always
        // shows a live pointer.
        self.refresh_cursor(compositor);
    }

    /// Keep the bar's highlighted task in step when the window manager moves
    /// focus by a direct click on a window or the desktop.
    ///
    /// A press that focused a window or the desktop relays the new focus into
    /// the task list, which latches the bar's repaint only when the
    /// highlighted task actually moved; a drag ([`Moved`](InputResponse::Moved)
    /// / [`MoveEnded`](InputResponse::MoveEnded)), a no-op, or a press on a
    /// window that owns no task changes no highlight and is left cheap.
    fn mirror_focus(&mut self, response: &InputResponse) {
        let focus = match *response {
            // A furniture press (a scrollbar) activated its window exactly as a
            // client press does, so the highlighted task follows it too; a
            // secondary (right) press activates+focuses the same way.
            InputResponse::Activated { window, .. }
            | InputResponse::SecondaryActivated { window, .. }
            | InputResponse::WindowControlAlternate { window, .. }
            | InputResponse::FurniturePressed { window } => Some(window),
            // A press on a bar focused its window; a wheel or a drag left the
            // focus where it was, so the router's answer covers both.
            InputResponse::ScrollRequested { .. } => self.router.focused(),
            InputResponse::DesktopPressed => None,
            // A secondary press on the backdrop opens the pinboard's context
            // menu; it neither raises a window nor drops the focused one, so
            // the highlighted task stands.
            InputResponse::DesktopSecondaryPressed
            // A drag, resize, command-control activation, key, or scroll acts
            // on the already-focused window (the press that started it moved
            // focus); a hover or key that reached the desktop rather than a
            // window leaves focus where the last press put it. Neither moves
            // the highlighted task.
            | InputResponse::DesktopPointerMoved
            | InputResponse::DesktopKey { .. }
            | InputResponse::Moved { .. }
            | InputResponse::MoveEnded { .. }
            | InputResponse::Unmaximized { .. }
            | InputResponse::Resized { .. }
            | InputResponse::ResizeEnded { .. }
            | InputResponse::WindowControl { .. }
            | InputResponse::Key { .. }
            | InputResponse::AppScroll { .. }
            | InputResponse::AppPinch { .. }
            // A client-area hover/drag/press/release acts on the
            // already-focused window (the press that armed the grab moved
            // focus), and so does what reaches a window holding the keyboard
            // raw or the pointer locked, so none of them changes the
            // highlighted task.
            | InputResponse::ClientPointerMoved { .. }
            | InputResponse::ClientPointerPressed { .. }
            | InputResponse::ClientPointerReleased { .. }
            | InputResponse::UntypedKey { .. }
            | InputResponse::LockedMotion { .. }
            | InputResponse::LockedButton { .. }
            | InputResponse::Ignored => return,
        };
        let _ = self.tasks.sync_focus(self.session.taskbar_mut(), focus);
    }

    /// Drain `source` into `outcomes`, which it clears first, up to and
    /// including the next edge, applying each event at the time it happened,
    /// and say where it stopped.
    ///
    /// An edge is any event but a motion, scroll or pinch-update sample.
    /// Routing one can
    /// hand the seat to another holder — a menu chain, the lock, another
    /// session — so the batch ends there and the embedder routes it before
    /// draining the rest into whoever holds the seat then. Samples never move
    /// the seat, so a burst of them drains as one batch. However a wake splits
    /// them, a press and its release are timed by when they happened, so a
    /// click's length and a double-click's gap are the user's and not the
    /// drain's.
    ///
    /// Every event is applied in order, so the window manager's hover, drag
    /// and cursor state follow the whole stream; only the outcomes handed on
    /// are folded, so a dense gesture does not flood the owning app's bounded
    /// mailbox. Motion, interactive-resize and pinch-update samples are
    /// level-triggered — a pinch's scale is relative to where it began — so
    /// the newest of a run supersedes the rest; wheel turns are additive, so a
    /// run in one direction with the same modifiers held sums and a reversal
    /// or a modifier change ends it. A run holds only over one window, or the
    /// bare desktop, which reads the one pointer the seat holds, and one kind
    /// of sample; anything else ends it, so nothing an app must see is
    /// dropped or reordered.
    ///
    /// The batch settles its frame once, at the end. The next batch's owner
    /// lookup hit-tests the windows the taskbar presenter placed, so a surface
    /// an edge opened must reach the compositor before the rest is resolved. A
    /// drain that found no event settles nothing.
    ///
    /// # Errors
    ///
    /// The [`Errno`] of a faulting [`InputSource::poll`]. The events drained
    /// before it stay applied and are settled.
    pub fn pump<S>(
        &mut self,
        source: &mut S,
        compositor: &mut Compositor,
        now_ns: u64,
        outcomes: &mut Vec<Timed<ShellOutcome>>,
    ) -> Result<Stopped, Errno>
    where
        S: InputSource + ?Sized,
    {
        outcomes.clear();
        source.set_pointer_locked(self.router.pointer_lock().is_some());
        let mut applied = false;
        let drained = loop {
            match source.poll(now_ns) {
                Ok(Some(Timed {
                    value: event,
                    at_ns,
                })) => {
                    let edge = !matches!(
                        event,
                        InputEvent::PointerMoved { .. }
                            | InputEvent::PointerMotion { .. }
                            | InputEvent::PointerScrolled { .. }
                            | InputEvent::Pinch {
                                phase: PinchPhase::Update,
                                ..
                            }
                    );
                    let outcome = self.apply(event, compositor, at_ns);
                    applied = true;
                    let unfolded = match outcomes.last_mut() {
                        Some(last) => {
                            let unfolded = fold_outcome(&mut last.value, outcome);
                            if unfolded.is_none() {
                                last.at_ns = at_ns;
                            }
                            unfolded
                        }
                        None => Some(outcome),
                    };
                    if let Some(value) = unfolded {
                        outcomes.push(Timed { value, at_ns });
                    }
                    if edge {
                        break Ok(Stopped::AtEdge);
                    }
                }
                Ok(None) => break Ok(Stopped::Empty),
                Err(err) => break Err(err),
            }
        };
        // The events applied before a fault are already in the desktop's
        // state, so the frame is settled either way: a faulting source must
        // not leave the bar and cursor showing a state the model has left.
        if applied {
            self.settle(compositor);
        }
        drained
    }

    /// Arm an interactive move-grab on the focused window, anchored at the
    /// current pointer position; the next pointer motion then drags it.
    ///
    /// Returns `false` (arming nothing) when there is no focused window or it
    /// is no longer known to `compositor`. Window
    /// decorations call this on a title-bar press.
    pub fn begin_move(&mut self, compositor: &Compositor) -> bool {
        self.router.begin_move(compositor)
    }

    /// Hold an in-flight resize to the range its window declares now, so a
    /// range restated mid-drag binds the drag at once
    /// ([`InputRouter::restate_resize`](tairix_wm::InputRouter::restate_resize)).
    pub fn restate_resize(&mut self, compositor: &mut Compositor) -> InputResponse {
        self.router.restate_resize(compositor)
    }

    /// The modifiers the seat currently holds, for stamping onto the pointer
    /// events the session delivers to applications.
    #[must_use]
    pub const fn modifiers(&self) -> Modifiers {
        self.router.modifiers()
    }

    /// Remove the bar and popup windows from `compositor` and forget them, so a
    /// later [`present`](Self::present) starts fresh, and wipe every rasterised
    /// cursor image, notification glyph, decoded icon, and window-furniture
    /// strip the seat's disposable-UI caches hold, along with any window
    /// content the compositor is still holding. Tearing the session down
    /// leaves no orphaned windows and no rendered user pixel data behind — the
    /// furniture carries window titles and the content is whatever the user
    /// was looking at, so both are overwritten rather than merely dropped.
    pub fn teardown(&mut self, compositor: &mut Compositor) {
        self.presenter.teardown(compositor);
        self.cursor.teardown();
        self.renderer.teardown();
        self.artwork.teardown();
        compositor.teardown_chrome();
        compositor.teardown_frost();
        compositor.teardown_content();
    }
}

/// Lay the desktop layer's ground over the backdrop colour already filled:
/// the `wallpaper`, and — while one ground is dissolving into another — the
/// ground being left, over it.
///
/// Both mid-fade cases come out as the straight mix of the two grounds. The
/// arriving picture lands at the fade's strength when the ground being left is
/// the plain colour the layer is already filled with; otherwise the arriving
/// ground is painted whole and the ground being left goes back over it at the
/// inverse strength. Either way an arrived fade costs one blit, exactly as it
/// did before there was a fade at all.
fn paint_ground(surface: &mut Surface, wallpaper: Option<&Surface>, fade: &BackdropFade) {
    let Some(strength) = fade.arriving() else {
        if let Some(paper) = wallpaper {
            surface.blit(0, 0, paper);
        }
        return;
    };
    match fade.leaving() {
        None => {
            if let Some(paper) = wallpaper {
                surface.blit_faded(0, 0, paper, strength);
            }
        }
        Some(previous) => {
            if let Some(paper) = wallpaper {
                surface.blit(0, 0, paper);
            }
            surface.blit_faded(0, 0, previous, u8::MAX - strength);
        }
    }
}

/// The ground a `picture` makes over `colour`: the two flattened into one
/// opaque surface, or `None` when the heap will not give one back.
///
/// A crossfade lays the ground it is leaving back over the ground it is
/// arriving at, and that only mixes to the right colour if what it lays is
/// opaque — a picture that letterboxes, or one with alpha of its own, would
/// otherwise let the arriving ground through at full strength in exactly the
/// places the outgoing one showed the backdrop colour.
///
/// Fails closed: a desktop that cannot afford the copy fades the arriving
/// ground in over the colour instead of holding a wrong one.
fn flatten_ground(picture: &Surface, colour: Color) -> Option<Surface> {
    let mut ground = Surface::new(picture.width(), picture.height())?;
    ground.fill(colour);
    ground.blit(0, 0, picture);
    Some(ground)
}

/// Fold `next` into `last` when the two are one continuing gesture over the
/// same window or the bare desktop — motion, resize and pinch updates by
/// latest-wins, wheel turns by summing a run in one direction made with the
/// same modifiers held, at the newest place — returning [`None`] once folded
/// and `Some(next)` when it must be kept as its own outcome.
/// [`DesktopShell::pump`] states the rules.
fn fold_outcome(last: &mut ShellOutcome, next: ShellOutcome) -> Option<ShellOutcome> {
    match (&mut *last, next) {
        (
            ShellOutcome::WindowManager(InputResponse::ClientPointerMoved { window: into, .. }),
            moved @ ShellOutcome::WindowManager(InputResponse::ClientPointerMoved {
                window, ..
            }),
        ) if *into == window => {
            *last = moved;
            None
        }
        (
            ShellOutcome::WindowManager(InputResponse::DesktopPointerMoved),
            ShellOutcome::WindowManager(InputResponse::DesktopPointerMoved),
        ) => None,
        // A locked pointer's displacements add: its window is owed how far it
        // moved, not where through.
        (
            ShellOutcome::WindowManager(InputResponse::LockedMotion {
                window: into,
                dx: rightward,
                dy: downward,
            }),
            ShellOutcome::WindowManager(InputResponse::LockedMotion { window, dx, dy }),
        ) if *into == window => {
            *rightward = rightward.saturating_add(dx);
            *downward = downward.saturating_add(dy);
            None
        }
        (
            ShellOutcome::WindowManager(InputResponse::Resized { window: into }),
            ShellOutcome::WindowManager(InputResponse::Resized { window }),
        ) if *into == window => None,
        (
            ShellOutcome::WindowManager(InputResponse::AppPinch {
                window: into,
                phase: PinchPhase::Update,
                modifiers: held,
                ..
            }),
            update @ ShellOutcome::WindowManager(InputResponse::AppPinch {
                window,
                phase: PinchPhase::Update,
                modifiers,
                ..
            }),
        ) if *into == window && *held == modifiers => {
            *last = update;
            None
        }
        (
            ShellOutcome::WindowManager(InputResponse::AppScroll {
                window: into,
                local: at,
                dx: sideways,
                dy: downward,
                modifiers: held,
            }),
            ShellOutcome::WindowManager(InputResponse::AppScroll {
                window,
                local,
                dx,
                dy,
                modifiers,
            }),
        ) if *into == window
            && *held == modifiers
            && continues(*sideways, dx)
            && continues(*downward, dy) =>
        {
            *sideways = sideways.saturating_add(dx);
            *downward = downward.saturating_add(dy);
            *at = local;
            None
        }
        (_, next) => Some(next),
    }
}

/// Whether `next` continues a run of `so_far` on one axis: a zero on either
/// side adds nothing to decide, and two ticks of the same sign are one
/// gesture. Opposite signs are not.
///
/// The one definition both wheel folds share — this drain's, and the
/// [`crate::holdback`] queue's, which folds again across drains when a
/// destination is behind.
pub(crate) const fn continues(so_far: i32, next: i32) -> bool {
    so_far == 0 || next == 0 || (so_far < 0) == (next < 0)
}

/// The screen rectangle with the band the taskbar occupies on `edge` removed.
///
/// Public because a host-side observer must reconstruct the same rectangle a
/// window is placed onto ([`windows::placed_outer`](crate::windows::placed_outer)),
/// and re-deriving it there would be a second definition of where the bar's
/// band ends.
///
/// The band runs from that screen edge to the bar's inner side, so it covers
/// the bar *and* the wallpaper margin the bar floats above: the gap is behind
/// the bar from the work area's point of view, and a window given it could
/// only be reached through the bar.
///
/// The bar's own edge is asked for rather than inferred from its rectangle,
/// because a floating bar spans no screen edge to infer it from. A bar the
/// screen does not contain leaves the whole screen usable rather than
/// guessing.
#[must_use]
pub fn work_area_excluding(screen: Rect, bar: Rect, edge: Edge) -> Rect {
    let clamp = |value: i32, lo: i32, hi: i32| value.max(lo).min(hi);
    let span = |from: i32, to: i32| u32::try_from(to.saturating_sub(from)).unwrap_or(0);
    match edge {
        Edge::Top => {
            let top = clamp(bar.bottom(), screen.top(), screen.bottom());
            Rect::new(screen.left(), top, screen.width, span(top, screen.bottom()))
        }
        Edge::Bottom => {
            let bottom = clamp(bar.top(), screen.top(), screen.bottom());
            Rect::new(
                screen.left(),
                screen.top(),
                screen.width,
                span(screen.top(), bottom),
            )
        }
        Edge::Left => {
            let left = clamp(bar.right(), screen.left(), screen.right());
            Rect::new(
                left,
                screen.top(),
                span(left, screen.right()),
                screen.height,
            )
        }
        Edge::Right => {
            let right = clamp(bar.left(), screen.left(), screen.right());
            Rect::new(
                screen.left(),
                screen.top(),
                span(screen.left(), right),
                screen.height,
            )
        }
    }
}

/// The chain states its rows in screen pixels already, so its regions are
/// resolved against the screen's own origin.
const CHAIN_ORIGIN: Point = Point::new(0, 0);

/// A screen rectangle as the region a tip is declared over, or `None` when it
/// is not a representable one.
pub(crate) fn tip_region(rect: Rect) -> Option<WindowRegion> {
    WindowRegion::new(rect.left(), rect.top(), rect.width, rect.height).ok()
}

/// Where the region a tip source declared begins, in screen pixels.
///
/// An application states its own client pixels and never learns where its
/// window sits, so the seat resolves them; the menu chain's rows are already
/// screen-space, because the chain placed the plates itself.
fn tip_origin(src: TipSource, compositor: &Compositor) -> Option<Point> {
    match src {
        TipSource::Chain => Some(CHAIN_ORIGIN),
        TipSource::Window(id) | TipSource::Desktop(id) => {
            Some(compositor.window(id)?.client_rect().origin)
        }
    }
}

/// The one tip source under the pointer, if any, and where its regions begin.
#[derive(Copy, Clone, Debug)]
struct TipUnder(Option<(TipSource, Point)>);

impl TipUnder {
    /// Where `src`'s regions begin, when it is the source under the pointer.
    fn origin_of(self, src: TipSource) -> Option<Point> {
        self.0
            .filter(|&(under, _)| under == src)
            .map(|(_, origin)| origin)
    }
}
