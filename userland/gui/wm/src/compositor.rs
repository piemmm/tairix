//! The software compositor.
//!
//! A [`Compositor`] owns a stack of [`Window`]s (bottom-to-top
//! z-order), a screen-sized back buffer, and the [`Region`] that
//! records what changed since the last frame. [`Compositor::composite`]
//! recomputes only the damaged pixels — blending each covering window
//! *over* the opaque background through [`Pixel::over`] — and encodes
//! them into a scan-out byte frame laid out for the active
//! [`DisplayMode`]. [`Compositor::present`] hands that frame to a
//! [`Presenter`], or where the display composites layers in hardware, the
//! windows at the top of the stack on layers of their own and the pointer on
//! its cursor plane (see `layers`). A screen capture composes the scene afresh
//! ([`Compositor::compose_capture`], see `capture`), since nothing reads
//! scan-out back.
//!
//! All compositing policy is here, in user space; the kernel only ships
//! framebuffer access through a capability. The software path is the
//! fallback every platform always has.

use alloc::vec::Vec;
use core::ops::Range;

use tairix_abi::desktop::DOUBLE_CLICK_DEFAULT;
use tairix_abi::driver::display::{
    DamageList, DamageRect, DisplayMode, RefreshRate, MAX_ACCEL_LAYERS, MAX_DAMAGE_RECTS,
};
use tairix_abi::sysinfo::DesktopFrameTotals;
use tairix_abi::time::Duration64;
use tairix_abi::window_ipc::{
    ScrollAxis, ScrollBars, ScrollRequest, StackPlace, WindowFurniture, WindowView,
};
use tairix_abi::{DriverError, Errno};
use tairix_display::{damage_list, scanout_len, ChannelOrder, LayerPresenter, Presenter};

use tairix_collections::SmallVec;
use tairix_controls::{
    damage, FurniturePart, ResizeEdge, TitleBarCommands, TitleBarEvent, WindowFrame,
};
use tairix_cursor::CursorImage;
use tairix_hash::BuildFastHash;
use tairix_icon::IconKind;
use tairix_inline::ArrayVec;
use tairix_input::{InputEvent, Key};
use tairix_parallel::JobRunner;
use tairix_raster::{
    halved_reach, resample_reach, BlurScratch, Blurring, ResampleScratch, RoundRect,
};
use tairix_reclaim::{
    screenful_ui_budget, stacked_ui_budget, CacheAccounting, PressureBand, PressureGauge,
    ReclaimCache, Served,
};
use tairix_theme::{MotionInteraction, Theme};
use tairix_util::fallible;

use crate::chrome::{ChromeEpoch, WindowChrome};
use crate::color::{Color, DitherRow, Pixel};
use crate::corner::Corners;
use crate::frost::{
    self, field_bytes, span_rect, surface_span, FrostEpoch, FrostField, FROST_BANDS,
};
use crate::geometry::{Point, Rect, Region, Scale};
use crate::pointer::{Ghost, Halo, PointerOverlay, Sprite, SpriteRun, MAX_OWED, MAX_SPRITES};
use crate::shadow::ShadowKit;
use crate::stats::{area_px, FrameCounters, FrameStats};
use crate::surface::{blend_run, Surface};
use crate::view::View;
use crate::window::{
    Attachment, CursorHint, OpaqueRun, Placement, PointerCatch, ResizeBounds, RowLayer, Window,
    WindowId, WindowRow,
};
use tairix_controls::{FurnitureHit, RootViewport};

#[path = "layers.rs"]
mod layers;

#[path = "capture.rs"]
mod capture;

#[path = "direct.rs"]
mod direct;

pub use capture::{CaptureError, CaptureTap};
use layers::{Change, Depth};

/// The furniture a composite pass built for itself because the cache would
/// not retain it, kept alive for exactly that pass.
///
/// A reclaimable cache is an accelerator, never a correctness requirement:
/// a window whose entry is refused (the budget is exhausted, pressure
/// forbids growth, the cache is poisoned) must still draw its frame. A
/// short association list rather than a map is deliberate — it is empty on
/// every healthy frame, so it allocates nothing at all, and when it does
/// fill it holds only the windows covering the damage.
type ChromeFallback = Vec<(WindowId, WindowChrome)>;

/// The fewest pixels a band of a composited rectangle carries before it is worth
/// handing to another core.
///
/// A dispatch costs a wake syscall and the workers' park syscalls; a band of this
/// many pixels costs hundreds of microseconds of blending, which dwarfs them
/// several times over even on a slow core. Below it the rectangle is composed on
/// the calling thread with no atomics at all, which is why a pointer-motion
/// repaint of a few rows pays exactly what it did before a pool existed.
const MIN_PARALLEL_BAND_PX: usize = 16_384;

/// Which tier of the frost ration a window is weighed in
/// ([`Compositor::grant_backdrops`]).
///
/// The ration is spent front to back, so a tier is the one thing that can put
/// a window ahead of the ones in front of it. Desktop chrome is permanently on
/// screen, wants a band-sized slice, and is deliberately not stacked topmost —
/// so weighed among the applications it would lose its retention to any pile
/// of frosted windows over it.
#[derive(Copy, Clone, Eq, PartialEq)]
enum FrostTier {
    /// A blurred window the embedder paints itself.
    Chrome,
    /// A blurred window whose pixels a client presents.
    App,
}

impl FrostTier {
    /// The order the ration is spent in.
    const ORDER: [Self; 2] = [Self::Chrome, Self::App];

    /// The tier `window` is weighed in.
    fn of(window: &Window) -> Self {
        if window.is_app_presented() {
            Self::App
        } else {
            Self::Chrome
        }
    }
}

/// What declaring what a window's frame holds did to it
/// ([`Compositor::declare_scroll_bars`], [`Compositor::declare_furniture`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Reframed {
    /// Its frame grew or shrank around the client it had.
    Framed,
    /// It keeps the place it fills, so its client was resized to this.
    Resized(Rect),
}

/// Where in the z-order a restack moves a window's family.
#[derive(Copy, Clone, Eq, PartialEq)]
enum StackTarget {
    /// The front, above every other window: a raise.
    Front,
    /// The back, below every other window: a put-to-back.
    Back,
    /// Immediately below the named window's family: what a surface placed
    /// in a desktop layer needs, since "above the applications but below
    /// the icon bar" is a position relative to another window rather than
    /// an end of the stack.
    Below(WindowId),
    /// Immediately above the named window's family.
    Above(WindowId),
}

impl StackTarget {
    /// Directly behind or in front of `anchor`'s family.
    const fn against(anchor: WindowId, place: StackPlace) -> Self {
        match place {
            StackPlace::Behind => Self::Below(anchor),
            StackPlace::InFront => Self::Above(anchor),
        }
    }
}

/// What the window stack claims a screen point for
/// ([`Compositor::pointer_target`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PointerTarget {
    /// The window's own outer rectangle covers the point; its furniture hit
    /// map ([`Compositor::frame_hit`]) says what within it.
    Window(WindowId),
    /// Only the window's outward resize band reaches the point, at `edge`.
    /// The band lies outside the window, so nothing of it is drawn there.
    ResizeBand(WindowId, ResizeEdge),
}

/// How the frame now on the display was produced
/// ([`Compositor::presentation`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Presentation {
    /// Composited in software into the one scan-out frame.
    Composited,
    /// Handed to the display's layer engine, a layer for each surface.
    Layered,
    /// This window alone, which covers the scan-out: the layer engine's one
    /// layer, or the whole of a frame the display draws in place.
    Promoted(WindowId),
    /// Handed to the layer engine as no layer at all: its own black, which
    /// this solid window shows across the scan-out.
    Blanked(WindowId),
}

impl Presentation {
    /// How a witness record names a promoted frame, whichever window it is.
    pub const PROMOTED: &'static str = "promoted";

    /// The name a witness record states the presentation by.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Composited => "composited",
            Self::Layered => "layered",
            Self::Promoted(_) => Self::PROMOTED,
            Self::Blanked(_) => "blanked",
        }
    }
}

/// A software compositing window manager surface.
///
/// The compositor owns its output's display density as a [`Scale`]: the
/// monitor it scans out to is a single output with one DPI, and the desktop's
/// logical lengths become physical pixels through that one factor. It is the single source of truth for this output's scale — the
/// cursor controller, the taskbar presenter, and apps all *read* it rather
/// than keeping a copy. A multi-monitor desktop is a set of such
/// outputs, each carrying its own scale; a window's effective density is the
/// scale of the output it is on ([`window_scale`](Self::window_scale)).
pub struct Compositor {
    mode: DisplayMode,
    /// The size the desktop is laid out and composed at: the output's own, or
    /// a smaller desktop resolution resampled onto it
    /// ([`set_desktop_size`](Self::set_desktop_size)).
    screen: (u32, u32),
    /// What drawing a desktop smaller than its output onto the output needs,
    /// while it is.
    scaled: Option<Scaled>,
    scale: Scale,
    theme: Theme,
    /// Bumped every time [`set_theme`](Compositor::set_theme) really
    /// changes the theme. It is the theme half of [`ChromeEpoch`], and a
    /// counter rather than the theme's own id because two distinct themes
    /// may share an id (a contrast or motion variant of the built-in dark
    /// theme keeps `ThemeId::DARK`), which would leave furniture painted
    /// from the superseded palette on screen.
    theme_generation: u64,
    /// Every decorated window's rendered furniture, bounded by one
    /// screenful and released under memory pressure (see [`crate::chrome`]).
    chrome: ReclaimCache<WindowId, WindowChrome, ChromeEpoch, BuildFastHash>,
    /// Every backdrop-blurred window's retained blur, bounded and released on
    /// the same terms (see [`crate::frost`]). A window's own repaint, its
    /// move inside its field, and a change of its shape therefore cost a row
    /// copy instead of two blur passes.
    frost: ReclaimCache<WindowId, FrostField, FrostEpoch, BuildFastHash>,
    /// The kernel and corner tiles every shadow on this output is drawn from
    /// (see [`crate::shadow`]), rebuilt with the scale or the theme.
    shadow: ShadowKit,
    /// The machine's memory-pressure band, shared with the furniture
    /// cache so the desktop has one notion of how tight memory is.
    pressure: &'static (dyn PressureGauge + 'static),
    /// Windows whose content the compositor released (or found missing on
    /// becoming visible) and whose owning app must therefore be asked to
    /// present again. The embedder drains this with
    /// [`pending_redraws`](Self::pending_redraws); the compositor never
    /// speaks the window protocol itself.
    pending_redraws: Vec<WindowId>,
    /// Windows whose content was released while nobody could see them, for
    /// the embedder to tell their clients they may let go of their own copies
    /// ([`take_released_notices`](Self::take_released_notices)).
    released_notices: Vec<WindowId>,
    /// Windows that fill a place and whose client was resized to keep it when
    /// their frame re-banded on the window manager's own account, each with
    /// its state and client then, for the embedder to tell their owners
    /// ([`take_rebanded`](Self::take_rebanded)).
    rebanded: Vec<(WindowId, tairix_controls::WindowSizeState, Rect)>,
    background: Color,
    order: ChannelOrder,
    /// The desktop's own layer: the session's wallpaper-and-icons surface,
    /// anchored at the screen origin and composited over the root fill but
    /// *under* every window. It is deliberately not a [`Window`]: it has no
    /// id, so it can never be raised, focused, moved, or restacked, and
    /// nothing in the ordinary z-order can end up beneath it by accident.
    desktop: Option<Surface>,
    windows: Vec<Window>,
    /// The cursor and the aids drawn with it, composed after every window
    /// (see [`crate::pointer`]).
    pointer: PointerOverlay,
    /// How much of the composed screen reaches scan-out: [`u8::MAX`] is the
    /// screen as composed, `0` is black (see [`set_reveal`](Compositor::set_reveal)).
    reveal: u8,
    back: Surface,
    frame: Vec<u8>,
    /// The surface every frost reads its backdrop from: a screen of pixels
    /// reserved with the back buffer, so a frost never waits on, or is
    /// refused, an allocation the size of the window it frosts.
    ///
    /// It holds nothing between frosts. A frost composes the windows beneath
    /// it into this, unfrosted, over the reach of what it blurs, and its
    /// blurred cells are written back over it.
    frost_plane: Surface,
    /// The rest of a frost's working memory, reserved for this output and the
    /// installed runner, so no frost grows it on the frame path.
    blur_scratch: BlurScratch,
    /// The bands a frost writes and the backdrop it composes for them, held
    /// here and cleared per use so a frost reuses their buffers.
    frost_bands: Region,
    frost_backdrop: Region,
    /// The bands a frost blurs as the column and row ranges a blur takes.
    frost_spans: Vec<(Range<u32>, Range<u32>)>,
    /// The windows beneath a frost its backdrop reaches, held for reuse like
    /// the regions above.
    backdrop_hits: Vec<usize>,
    /// Where the frame's frosts may compose their backdrops beyond the damage,
    /// gathered before the pass so the furniture there is resident.
    backdrop_reach: Vec<Rect>,
    /// Where each composite's per-pixel work is run
    /// ([`set_job_runner`](Self::set_job_runner)). The calling thread alone until
    /// an embedder hands over a worker pool.
    runner: &'static dyn JobRunner,
    damage: Region,
    /// Where the composed pixels are current but the scan-out bytes encoded
    /// from them are stale — the screen reveal's own channel
    /// ([`mark_scanout`](Self::mark_scanout)). Drained by the same
    /// [`recompose_damage`](Self::recompose_damage) that drains `damage`, and
    /// re-encoded rather than recomposed.
    scanout: Region,
    /// Where a segment of a damaged rectangle still has to compose the layers
    /// below a frosted window: the rectangle less whatever the frost is about
    /// to write over. Held here, and cleared per use, so a frame's segments
    /// reuse its buffers instead of allocating a region each.
    uncovered: Region,
    /// The damage [`repaint_window`](Self::repaint_window) and
    /// [`repaint_desktop`](Self::repaint_desktop) clip and paint, kept so a
    /// repaint copies into storage it already has.
    repaint_scratch: Region,
    /// The rectangles a composite recomposes, and the windows each reaches,
    /// held for reuse like the regions above.
    plan: Vec<Rect>,
    hits: Vec<usize>,
    /// What a present recomposed and sends, handed back emptied for the next.
    composed: Region,
    /// What the frame in flight has cost so far, reset by each
    /// [`composite`](Compositor::composite) and read back through
    /// [`frame_stats`](Compositor::frame_stats).
    stats: FrameCounters,
    /// How the frame on the display was produced; `None` before one got
    /// there.
    presented: Option<Presentation>,
    /// What the scan-out frame holds that the display refused to take: owed
    /// to the next present, which sends it again without recomposing it.
    undelivered: Region,
    /// Whether a frame drawn into a display's own memory left the compositor's
    /// own frame behind: the next composite into it encodes the whole output
    /// first.
    heap_behind: bool,
    /// The strength the display's frames were last encoded at: the reveal,
    /// or full while the engine shows it as its one layer's opacity.
    encoded_reveal: u8,
    /// What of a frame a display's back frame lacks beyond what its composite
    /// encodes, held for reuse.
    missed: Region,
    /// What a client's present changed in its window's content, held here and
    /// cleared per present so presenting allocates nothing.
    present_changes: Region,
    /// A region routed to a layer, clipped and made the layer's own, kept for
    /// its buffer.
    routed: Region,
    /// The layers the last layered present left on the display.
    layers: Option<layers::Stack>,
    /// What the display refused of its layers and cursor plane, so a refusal
    /// costs one request rather than one a frame.
    refused: layers::Refusals,
    /// What the display's cursor plane was last given, while it carries the
    /// pointer.
    plane: Option<layers::PlaneShown>,
    /// The pointer image as the cursor plane takes it, kept for reuse.
    plane_bytes: Vec<u8>,
    /// What of a damaged rectangle lies outside every composite zone, held
    /// for reuse.
    zone_rest: Region,
    /// The screen capture the session has armed, while it has one.
    capture: Option<capture::Armed>,
    /// The promoted window presented straight from its client's frame, while
    /// one is.
    direct: Option<direct::Direct>,
    /// What frames laid straight into a display's own memory showed that the
    /// back buffer has not composed.
    direct_hidden: Region,
    /// What a frame laid straight changed, held for reuse.
    direct_changed: Region,
    /// Which of the composite's specialisations may serve this compositor.
    /// Only a test turns one off, to compose the same scene the general way
    /// and hold the two to each other; production has no reason to and no way
    /// to.
    #[cfg(test)]
    fast_paths: FastPaths,
    next_id: u64,
    /// Moves on whenever a window joins or leaves the stack or the stack's
    /// order changes.
    stack_generation: u64,
    /// How far apart two presses on one thing may be and still be one
    /// double-click: the seat's one interval, which the title bars pair under
    /// and the session publishes to every application.
    double_click: Duration64,
    /// The rate the output is composed for.
    refresh_rate: RefreshRate,
}

/// The composite specialisations a test may withhold, so one scene can be
/// composed both ways and the two compared.
///
/// Each is a *loop* specialisation over the same blend and the same blur, so
/// withholding one must not change the frame it produces at all.
#[cfg(test)]
#[derive(Copy, Clone, Debug)]
struct FastPaths {
    /// Copying a fully opaque run of the front window's own pixels.
    opaque_runs: bool,
    /// Reusing a retained frost instead of blurring again.
    frost_reuse: bool,
}

#[cfg(test)]
impl FastPaths {
    /// Every specialisation allowed, which is what production always is.
    const ALL: Self = Self {
        opaque_runs: true,
        frost_reuse: true,
    };
}

/// A zeroed scan-out frame for `mode`, or `None` when the mode describes no
/// frame ([`scanout_len`]) or the allocator refuses one that size.
///
/// A screen's frame is megabytes, so the refusal is real and is reported.
fn scanout_frame(mode: &DisplayMode) -> Option<Vec<u8>> {
    fallible::filled(scanout_len(mode)?, 0u8)
}

/// A frost's whole working memory for `mode` spread across `runner`: the plane
/// it reads its backdrop from and the scratch it runs in, or `None` when the
/// allocator refuses them.
///
/// Reserved with the back buffer rather than grown on demand, because a frost
/// grown on demand is one a machine short of memory refuses, and a refused
/// frost is a window drawn without its glass.
fn frost_reserve(
    (width, height): (u32, u32),
    runner: &dyn JobRunner,
) -> Option<(Surface, BlurScratch)> {
    let plane = Surface::new(width, height)?;
    let mut scratch = BlurScratch::new();
    scratch
        .reserve_halved(width, height, FROST_BANDS, runner)
        .then_some((plane, scratch))
}

/// A desktop composed smaller than its output, and what resampling it onto
/// the output a damaged rectangle at a time needs.
struct Scaled {
    /// The composed desktop resampled to the output's size, which the scan-out
    /// frame is encoded from, so a fade re-encodes it rather than resampling.
    output: Surface,
    /// The filter's working memory, a slot per band the runner spreads a
    /// resample over.
    scratch: Vec<ResampleScratch>,
    /// The output pixels a frame resamples and those it encodes, held so a
    /// frame reuses their storage.
    resample: Region,
    encode: Region,
    /// Output pixels a resample could not grow its scratch for, stale until a
    /// later frame resamples them: the desktop behind them is already right.
    owed: Region,
}

impl Scaled {
    /// What an output of `width`×`height` needs under `runner`, or `None` when
    /// the allocator refuses it.
    fn reserve(width: u32, height: u32, runner: &dyn JobRunner) -> Option<Self> {
        let mut scaled = Self {
            output: Surface::new(width, height)?,
            scratch: Vec::new(),
            resample: Region::new(),
            encode: Region::new(),
            owed: Region::new(),
        };
        scaled.spread_over(runner).then_some(scaled)
    }

    /// Hold a filter slot for every band `runner` may split a resample into.
    /// A refusal keeps the slots held before, which costs parallelism and
    /// never the resample.
    fn spread_over(&mut self, runner: &dyn JobRunner) -> bool {
        let slots = tairix_parallel::bands(runner, usize::MAX, 1).max(1);
        if self.scratch.len() >= slots {
            return true;
        }
        if self
            .scratch
            .try_reserve(slots - self.scratch.len())
            .is_err()
        {
            return !self.scratch.is_empty();
        }
        self.scratch.resize_with(slots, ResampleScratch::new);
        true
    }
}

impl Compositor {
    /// Create a compositor for the given display `mode`, decorating windows
    /// with `theme` and clearing the screen to that theme's desktop colour.
    ///
    /// The theme is handed in rather than defaulted: it is what every
    /// decorated window's furniture and the desktop background are drawn
    /// from, so a compositor built with one theme and a session running
    /// another would show window chrome in the appearance the user is not
    /// in. The background is *derived* from it here for the same reason —
    /// one value, so the two cannot disagree — and its alpha is forced to
    /// opaque: the root surface has nothing behind it, so the composited
    /// screen is always fully opaque and its premultiplied pixels equal
    /// their straight-alpha form on scan-out.
    ///
    /// `chrome` and `frost` are the bounded, pressure-governed caches this
    /// output retains its decorated windows' rendered furniture and its
    /// backdrop-blurred windows' frosted backdrops in. They are handed in
    /// rather than built here ([`chrome_cache`](crate::chrome_cache) and
    /// [`frost_cache`](crate::frost_cache) are the one place each is
    /// assembled) because only the embedder knows the real output size, the
    /// owning seat, and the process's live pressure gauge and audit sink; a
    /// cache built without them would serve every lookup correctly while
    /// retaining nothing.
    ///
    /// `pressure` is that same live gauge, which the compositor also
    /// consults directly to decide when to release window *content*
    /// ([`release_content_under_pressure`](Self::release_content_under_pressure)).
    /// Content is not cached furniture and is deliberately not keyed into
    /// `chrome`; both mechanisms answer to the one gauge so the desktop
    /// never holds two disagreeing views of how tight memory is.
    ///
    /// Returns `None` if `mode` describes a surface too large to
    /// allocate or whose stride cannot hold one scanline, failing
    /// closed rather than panicking.
    #[must_use]
    pub fn new(
        mode: DisplayMode,
        theme: Theme,
        chrome: ReclaimCache<WindowId, WindowChrome, ChromeEpoch, BuildFastHash>,
        frost: ReclaimCache<WindowId, FrostField, FrostEpoch, BuildFastHash>,
        pressure: &'static (dyn PressureGauge + 'static),
    ) -> Option<Self> {
        let order = ChannelOrder::for_format(mode.format)?;
        let background = Color {
            a: 255,
            ..Color::from(theme.palette().desktop)
        };
        let screen = (mode.width_px, mode.height_px);
        let back = Surface::filled(screen.0, screen.1, background.premultiply())?;
        let frame = scanout_frame(&mode)?;
        let (frost_plane, blur_scratch) = frost_reserve(screen, &tairix_parallel::SERIAL)?;
        let shadow = ShadowKit::new(Scale::ONE, &theme);
        let mut compositor = Self {
            mode,
            screen,
            scaled: None,
            scale: Scale::ONE,
            theme,
            theme_generation: 0,
            chrome,
            frost,
            shadow,
            pressure,
            pending_redraws: Vec::new(),
            released_notices: Vec::new(),
            rebanded: Vec::new(),
            background,
            order,
            desktop: None,
            windows: Vec::new(),
            pointer: PointerOverlay::new(),
            reveal: u8::MAX,
            back,
            frame,
            frost_plane,
            blur_scratch,
            frost_bands: Region::with_budget(FROST_BANDS),
            frost_backdrop: Region::new(),
            frost_spans: Vec::new(),
            backdrop_hits: Vec::new(),
            backdrop_reach: Vec::new(),
            runner: &tairix_parallel::SERIAL,
            damage: Region::new(),
            scanout: Region::new(),
            uncovered: Region::new(),
            repaint_scratch: Region::new(),
            plan: Vec::new(),
            hits: Vec::new(),
            composed: Region::new(),
            stats: FrameCounters::new(),
            presented: None,
            undelivered: Region::new(),
            heap_behind: false,
            encoded_reveal: u8::MAX,
            missed: Region::new(),
            present_changes: Region::new(),
            routed: Region::new(),
            layers: None,
            refused: layers::Refusals::NONE,
            plane: None,
            plane_bytes: Vec::new(),
            zone_rest: Region::new(),
            capture: None,
            direct: None,
            direct_hidden: Region::new(),
            direct_changed: Region::new(),
            #[cfg(test)]
            fast_paths: FastPaths::ALL,
            next_id: 1,
            stack_generation: 0,
            double_click: DOUBLE_CLICK_DEFAULT,
            refresh_rate: RefreshRate::ASSUMED,
        };
        let screen = compositor.screen_rect();
        compositor.mark(screen);
        Some(compositor)
    }

    /// The active display mode.
    #[must_use]
    pub const fn mode(&self) -> DisplayMode {
        self.mode
    }

    /// Adopt a new display mode, rebuilding the back buffer and scan-out
    /// frame for it and marking the whole screen for redraw. The desktop is
    /// composed at the new mode's own size until
    /// [`set_desktop_size`](Self::set_desktop_size) says otherwise.
    ///
    /// Served windows survive: they keep their positions and are clipped to
    /// whatever screen the new mode describes, so a session resumed onto a
    /// different monitor keeps its apps rather than losing them. An armed
    /// capture is disarmed where the desktop's size changes with the mode:
    /// its area names the old desktop's pixels.
    ///
    /// The screen reveal ([`set_reveal`](Self::set_reveal)) carries over
    /// untouched: a session fading in that changes mode mid-fade keeps
    /// fading, and the whole-screen redraw below re-encodes every pixel at
    /// the strength in force.
    ///
    /// Returns `false` — leaving the compositor exactly as it was, still
    /// able to draw the old mode — when the new one cannot be adopted: a
    /// pixel format with no software encoding, a stride too small for one
    /// scanline, or buffers that could not be allocated. The caller decides
    /// what to do about a display it cannot draw; a half-adopted mode would
    /// scan out garbage.
    pub fn set_mode(&mut self, mode: DisplayMode) -> bool {
        if mode == self.mode {
            return true;
        }
        let Some(order) = ChannelOrder::for_format(mode.format) else {
            return false;
        };
        let screen = (mode.width_px, mode.height_px);
        let Some(back) = Surface::filled(screen.0, screen.1, self.background.premultiply()) else {
            return false;
        };
        let Some(frame) = scanout_frame(&mode) else {
            return false;
        };
        let Some((frost_plane, blur_scratch)) = frost_reserve(screen, self.runner) else {
            return false;
        };
        if screen != self.screen {
            self.capture = None;
        }
        self.mode = mode;
        self.screen = screen;
        self.scaled = None;
        self.order = order;
        self.back = back;
        self.frame = frame;
        // The whole screen is marked below, into whichever frame it goes.
        self.heap_behind = false;
        self.frost_plane = frost_plane;
        self.blur_scratch = blur_scratch;
        // The display's buffers belonged to its configuration for the old
        // mode, and went with it.
        self.layers = None;
        self.refused = layers::Refusals::NONE;
        self.plane = None;
        // Retained frosts belong to the old screen and are dropped by the
        // epoch this mode is part of.
        self.damage.clear();
        // A rectangle of the old screen cannot name one of the new, and the
        // whole-screen composite below re-encodes every pixel anyway.
        self.scanout.clear();
        self.direct_hidden.clear();
        let screen = self.screen_rect();
        self.mark(screen);
        true
    }

    /// Compose the desktop at `width`×`height` and resample it onto the
    /// output, or compose it at the output's own size when that is what is
    /// asked for.
    ///
    /// A side of zero or one larger than the output's is refused, as is a
    /// size whose buffers cannot be allocated, and a refusal leaves the
    /// compositor exactly as it was. Windows keep their positions and are
    /// clipped to the new screen, as across a mode change: refitting what
    /// must fit is the embedder's. An armed capture is disarmed, since its
    /// area names the old desktop's pixels.
    pub fn set_desktop_size(&mut self, width: u32, height: u32) -> bool {
        if (width, height) == self.screen {
            return true;
        }
        let (output_width, output_height) = (self.mode.width_px, self.mode.height_px);
        if width == 0 || height == 0 || width > output_width || height > output_height {
            return false;
        }
        let Some(back) = Surface::filled(width, height, self.background.premultiply()) else {
            return false;
        };
        let Some((frost_plane, blur_scratch)) = frost_reserve((width, height), self.runner) else {
            return false;
        };
        let scaled = if (width, height) == (output_width, output_height) {
            None
        } else if self.scaled.is_some() {
            self.scaled.take()
        } else {
            let Some(scaled) = Scaled::reserve(output_width, output_height, self.runner) else {
                return false;
            };
            Some(scaled)
        };
        self.screen = (width, height);
        self.scaled = scaled;
        self.capture = None;
        self.back = back;
        self.frost_plane = frost_plane;
        self.blur_scratch = blur_scratch;
        self.damage.clear();
        self.scanout.clear();
        self.undelivered.clear();
        self.direct_hidden.clear();
        let screen = self.screen_rect();
        self.mark(screen);
        true
    }

    /// Hold the window furniture and the frosted backdrops to what an output
    /// of `fb_bytes` in a machine of `memory_bytes` allows, the output having
    /// changed size: the budgets [`crate::chrome_cache`] and
    /// [`crate::frost_cache`] build them under.
    pub fn rescale_caches(&mut self, fb_bytes: usize, memory_bytes: usize) {
        let _ = self.chrome.rebudget(screenful_ui_budget(fb_bytes));
        let _ = self
            .frost
            .rebudget(stacked_ui_budget(fb_bytes, memory_bytes));
    }

    /// Owe the display the whole output again, recomposing nothing: a sink
    /// that arrived since the last frame has seen none of what was presented
    /// before it (`plans/DISPLAY.md` D12). The next present sends all of it.
    pub fn owe_output(&mut self) {
        self.undelivered.add(self.output_rect());
        // The new sink may hold frames of its own to draw into.
        self.refused.drawn = false;
        self.unpresent_layers();
    }

    /// The whole-screen rectangle: the desktop as windows, the pointer and
    /// applications see it.
    #[must_use]
    pub fn screen_rect(&self) -> Rect {
        Rect::new(0, 0, self.screen.0, self.screen.1)
    }

    /// The output's own rectangle, which the scan-out frame and everything
    /// presented to the display are measured in.
    fn output_rect(&self) -> Rect {
        Rect::new(0, 0, self.mode.width_px, self.mode.height_px)
    }

    /// Mark `rect` for recomposition, and drop the retained frost of every
    /// backdrop-blurred window whose backdrop the change may have altered.
    ///
    /// This is the conservative mark, for a change that is not confined to
    /// one layer: the root fill, the desktop layer, the density or the theme
    /// every window is drawn with, and any restacking, which changes *which*
    /// layers a frost sees rather than what one of them holds. A frost blurs
    /// whatever the layers beneath it composed, so a change under one
    /// invalidates it; losing a frost costs a re-blur and never a wrong
    /// pixel, so marking too widely is the safe direction.
    fn mark(&mut self, rect: Rect) {
        self.mark_from(rect, 0);
    }

    /// Mark `rect` for recomposition after a change confined to the window
    /// `id` names: its content, its position, its size, its shape, or its
    /// furniture.
    ///
    /// A frosted window's pixels are blended over a blur of the layers
    /// **below** it, so anything one window draws belongs to the frost of
    /// every window stacked above it, and to neither its own nor any below.
    /// That is what leaves the dominant interactions — the pointer moving
    /// inside a frosted terminal, a window dragged across one, and a frosted
    /// window dragged inside its field — costing no re-blur at all.
    ///
    /// A window that is no longer in the stack cannot be placed in it, so an
    /// unknown `id` marks conservatively.
    fn mark_layer(&mut self, id: WindowId, rect: Rect) {
        if self.route_to_layer(id, Change::Pixels(rect), [rect, Rect::EMPTY]) {
            return;
        }
        self.mark_from(rect, self.above(id));
    }

    /// [`mark_layer`](Self::mark_layer) for every pixel of `region`, in one
    /// merge rather than one a rectangle.
    fn mark_layer_region(&mut self, id: WindowId, region: &Region) {
        if region.is_empty() || self.route_to_layer(id, Change::Region(region), [Rect::EMPTY; 2]) {
            return;
        }
        self.mark_region_from(region, self.above(id));
    }

    /// The z-index just above window `id`, where the frosts its change can
    /// reach begin: every window's for an unknown `id`.
    fn above(&self, id: WindowId) -> usize {
        self.index_of(id).map_or(0, |index| index.saturating_add(1))
    }

    /// Mark `rect` for recomposition for a change no frost can read: the
    /// pointer overlay, composed after every window.
    ///
    /// It does not alter the back buffer beneath a frosted window, so a
    /// pointer sample keeps every retained frost. It is still a *composite*:
    /// the overlay is blended into the back buffer like any other layer. A
    /// capture follows the overlay itself, whatever carries it, so this owes
    /// it nothing.
    fn mark_overlay(&mut self, rect: Rect) {
        self.damage.add(rect);
    }

    /// Mark `rect` for re-encoding: the composed pixels there are current, and
    /// only the scan-out bytes derived from them are stale.
    ///
    /// The screen reveal is the whole of this channel. It is applied as a
    /// composed pixel is encoded for scan-out and the back buffer keeps the
    /// true composed colour, so a fade step changes what every pixel *presents*
    /// without changing any pixel — recompositing the scene to arrive at the
    /// back buffer it already holds is work the fade cannot use, and it grows
    /// with the scene the fade did not touch.
    ///
    /// Nothing composes, so no frost is consulted or dropped, and no layer is
    /// read: [`recompose_damage`](Self::recompose_damage) re-encodes these
    /// rectangles from the back buffer as it stands. What that is worth is
    /// measured in `docs/src/desktop/wm.md`.
    fn mark_scanout(&mut self, rect: Rect) {
        self.scanout.add(rect);
    }

    /// Mark `rect`, and the frost of every window from z-index `from` upwards
    /// that a change there reaches, owing both to an armed capture.
    ///
    /// Windows below `from` are not consulted at all: a frost reads only the
    /// windows beneath it.
    fn mark_from(&mut self, rect: Rect, from: usize) {
        self.damage.add(rect);
        self.tap_changed(rect);
        self.stale_frosts_from(rect, from);
    }

    /// [`mark_from`](Self::mark_from) for every pixel of `region`.
    fn mark_region_from(&mut self, region: &Region, from: usize) {
        self.damage.add_region(region);
        self.tap_changed_region(region);
        for &rect in region.rects() {
            self.stale_frosts_from(rect, from);
        }
    }

    /// Where the window `id` names sits in the stack, back to front.
    fn index_of(&self, id: WindowId) -> Option<usize> {
        self.windows.iter().position(|window| window.id() == id)
    }

    /// Record that the windows beneath every blurred window from z-index
    /// `from` upwards changed within `rect`: its frost on screen is marked and
    /// owed to an armed capture, and its retained blur staled, within the
    /// frost's reach of the change.
    ///
    /// A frost reads the windows beneath it as though none were frosted, so
    /// one frost recomputed changes no other: nothing here spreads further.
    fn stale_frosts_from(&mut self, rect: Rect, from: usize) {
        if rect.is_empty() {
            return;
        }
        let screen = self.screen_rect();
        let epoch = self.frost_epoch();
        for index in from..self.windows.len() {
            let Some(window) = self.windows.get(index) else {
                continue;
            };
            if window.blur_radius() == 0 {
                continue;
            }
            let reach = rect.outset(self.frost_reach_px(window));
            let reached = reach.intersection(&window.bounds());
            if reached.is_empty() {
                continue;
            }
            let (id, visible) = (window.id(), window.is_visible());
            if visible {
                self.damage.add(reached.intersection(&screen));
                self.tap_changed(reached);
            }
            let _ = self.frost.renew(&epoch, &id, |field| {
                field.stale(reach);
                true
            });
        }
    }

    /// This output's display density.
    ///
    /// The compositor owns the scale for the monitor it scans out to; the
    /// cursor controller, the taskbar presenter, and apps read it here rather
    /// than holding their own copy, so the desktop has exactly one place a
    /// monitor's density lives.
    #[must_use]
    pub const fn scale(&self) -> Scale {
        self.scale
    }

    /// Set this output's display density, returning whether it changed.
    ///
    /// A runtime DPI change is one call here: the whole screen is marked dirty
    /// so the next composite re-rasterises every window at the new density,
    /// and the embedder refreshes the scale-dependent overlays it owns (the
    /// cursor, via [`CursorController::refresh`](crate::CursorController::refresh),
    /// and the taskbar, by re-presenting it). Setting the scale already in
    /// effect changes nothing and returns `false`, so the caller can skip the
    /// refresh.
    pub fn set_scale(&mut self, scale: Scale) -> bool {
        if scale == self.scale {
            return false;
        }
        self.scale = scale;
        self.refresh_frame_bands();
        self.shadow = ShadowKit::new(self.scale, &self.theme);
        self.mark(self.screen_rect());
        self.restyle_free_layers();
        true
    }

    /// The seat's double-click interval.
    #[must_use]
    pub const fn double_click(&self) -> Duration64 {
        self.double_click
    }

    /// Set the seat's double-click interval. Nothing on screen moves, so
    /// nothing is marked.
    pub fn set_double_click(&mut self, interval: Duration64) {
        self.double_click = interval;
    }

    /// The rate the output is composed for, which every animation on it
    /// paces its frames by.
    #[must_use]
    pub const fn refresh_rate(&self) -> RefreshRate {
        self.refresh_rate
    }

    /// Compose for an output refreshing at `rate`, or at
    /// [`RefreshRate::ASSUMED`] for one that states none, answering whether
    /// the rate changed. Nothing on screen moves, so nothing is marked.
    pub fn set_refresh_rate(&mut self, rate: Option<RefreshRate>) -> bool {
        let rate = RefreshRate::or_assumed(rate);
        let changed = rate != self.refresh_rate;
        self.refresh_rate = rate;
        changed
    }

    /// The active desktop theme this output decorates windows with.
    ///
    /// The window manager draws decoration frames (title bar, borders, resize
    /// edges) from this theme's palette and metrics; it is the single theme the
    /// output owns, read here rather than copied.
    #[must_use]
    pub const fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Switch the active desktop theme, returning whether it changed.
    ///
    /// A runtime light/dark switch is one call here: the desktop background
    /// is re-derived from the new palette (the same derivation
    /// [`new`](Self::new) performs, so the two cannot disagree), every
    /// decorated window re-resolves its reserved furniture band (a theme may
    /// change the border, inset, or title-bar metrics), and the whole screen
    /// is marked dirty so the next composite repaints every window and its
    /// decorations under the new palette. A theme that
    /// [draws like](Theme::draws_like) the one in effect — the same one, or
    /// one differing only in its motion — is taken without marking anything
    /// and returns `false`.
    pub fn set_theme(&mut self, theme: Theme) -> bool {
        if theme.draws_like(&self.theme) {
            self.theme = theme;
            return false;
        }
        self.theme = theme;
        self.background = Color {
            a: 255,
            ..Color::from(self.theme.palette().desktop)
        };
        self.theme_generation = self.theme_generation.saturating_add(1);
        self.refresh_frame_bands();
        self.shadow = ShadowKit::new(self.scale, &self.theme);
        self.mark(self.screen_rect());
        self.restyle_free_layers();
        true
    }

    /// Draw every window's title again, now that text drawn provisionally has
    /// landed (`tairix_font::text_generation`): each decorated window's
    /// furniture is rendered afresh and only its title band is marked.
    pub fn refresh_titles(&mut self) {
        let titled: Vec<(WindowId, Rect)> = self
            .windows
            .iter()
            .filter(|window| window.is_decorated())
            .map(|window| (window.id(), window.title_band()))
            .collect();
        for (id, band) in titled {
            self.chrome.invalidate(&id);
            self.mark_layer(id, band);
        }
    }

    /// Re-resolve every decorated window's furniture band for the current
    /// output scale and theme (after a DPI or theme change), so each window's
    /// outer bounds reflect the new band thickness.
    ///
    /// No window's retained furniture is released here. Both changes that
    /// reach this point move the chrome epoch on, which drops the whole
    /// cache at the next lookup — the one case where every window's
    /// furniture really is stale at once.
    fn refresh_frame_bands(&mut self) {
        let scale = self.scale;
        for window in &mut self.windows {
            window.refresh_band(scale, &self.theme);
        }
        self.follow_attachments();
    }

    /// The mode everything drawn on this output is valid for: its scale and
    /// the generation of the theme it was painted under.
    ///
    /// Retained furniture keys on it, and so does anything else the desktop
    /// placed against the mode rather than re-derived per frame — a menu
    /// chain dismisses when it moves on, because re-placing a plate the user
    /// has dragged is not defined.
    #[must_use]
    pub fn chrome_epoch(&self) -> ChromeEpoch {
        (self.scale.percent(), self.theme_generation)
    }

    /// Window furniture currently retained, one entry per decorated window
    /// whose frame has been composited and not since invalidated.
    #[must_use]
    pub fn chrome_cache_len(&self) -> usize {
        self.chrome.len()
    }

    /// Whether the window named by `id` has furniture retained at the
    /// current epoch — which entry survived, not merely how many did.
    #[cfg(test)]
    pub(crate) fn chrome_resident(&self, id: WindowId) -> bool {
        self.chrome.peek(&self.chrome_epoch(), &id).is_some()
    }

    /// Bytes the window-furniture cache currently has charged: retained
    /// strip pixels plus its own per-entry bookkeeping.
    #[must_use]
    pub fn chrome_cache_bytes(&self) -> usize {
        self.chrome.charged_bytes()
    }

    /// The window-furniture cache's byte ledger and event counters, for
    /// diagnostics.
    #[must_use]
    pub fn chrome_cache_stats(&self) -> &CacheAccounting {
        self.chrome.accounting()
    }

    /// Give back whatever the current memory-pressure band says retained
    /// window furniture may keep, returning the bytes released.
    ///
    /// The session calls this when the kernel wakes it with a deepened
    /// band, so the desktop releases its furniture at the moment pressure
    /// rises rather than at whatever later frame happens to compose. Every
    /// window stays correct throughout: a released strip is simply rendered
    /// again on demand, so this costs rendering work and never a wrong
    /// pixel. A band that demands nothing releases nothing.
    pub fn trim_chrome(&mut self) -> usize {
        self.chrome.enforce_pressure()
    }

    /// Release and wipe every retained strip, because the seat this output
    /// belongs to is going away.
    ///
    /// Furniture carries window titles, so the strips are overwritten
    /// rather than merely dropped: an ended session leaves no readable
    /// rendered title behind in reusable heap. The cache stays usable — a
    /// later composite rebuilds what it needs.
    pub fn teardown_chrome(&mut self) {
        self.chrome.teardown();
    }

    /// The generation every retained [`FrostField`] is valid for: this
    /// output's scale and the screen extent fields are blurred within.
    fn frost_epoch(&self) -> FrostEpoch {
        (self.scale.percent(), self.screen.0, self.screen.1)
    }

    /// The physical radius `window`'s backdrop is blurred by: its logical
    /// radius through this output's scale, resolved here alone so the blur,
    /// the staling of its field and the field's own radius cannot disagree.
    fn blur_radius_px(&self, window: &Window) -> u32 {
        self.scale.scale_length(u32::from(window.blur_radius()))
    }

    /// How far past its pixels `window`'s frost reads the windows beneath it,
    /// and so how far a change beneath reaches into it.
    fn frost_reach_px(&self, window: &Window) -> u32 {
        halved_reach(self.blur_radius_px(window))
    }

    /// The rectangle the field of `window` covers this frame, given the one
    /// it has now, and the bytes a field that size charges.
    fn wanted_field(&self, window: &Window) -> Rect {
        let radius = self.blur_radius_px(window);
        let held = self
            .frost
            .peek(&self.frost_epoch(), &window.id())
            .filter(|field| field.radius_px() == radius)
            .map(FrostField::rect);
        FrostField::wanted(held, window.bounds(), radius)
    }

    /// Settle which windows this frame frosts and which of them keep their
    /// blur, giving back the bytes of the ones that do not.
    ///
    /// Every visible blurred window is frosted: the cache is an accelerator,
    /// never a condition of drawing a blur. What is rationed is retention.
    /// Stacked windows all want a field over the same pixels, and granting
    /// each in turn — "does one more fit?" — blurs, evicts and re-blurs them
    /// all every frame, so the live ceiling is spent from the **front** and
    /// stops, a [tier](FrostTier) at a time so desktop chrome is served before
    /// the applications in front of it. No answer changes a pixel, so none
    /// marks damage.
    fn grant_backdrops(&mut self) {
        let screen = self.screen_rect();
        let (mut granted, mut payload) = (0usize, 0usize);
        // Tier by tier, front to back within each, so every window is settled
        // exactly once.
        for tier in FrostTier::ORDER {
            for index in (0..self.windows.len()).rev() {
                let Some(window) = self.windows.get(index) else {
                    continue;
                };
                if FrostTier::of(window) != tier {
                    continue;
                }
                let blurs = window.is_visible()
                    && window.blur_radius() > 0
                    && !window.bounds().intersection(&screen).is_empty();
                let wanted = blurs
                    .then(|| payload.saturating_add(field_bytes(self.wanted_field(window))))
                    .filter(|&wanted| self.frost.holds(granted.saturating_add(1), wanted));
                if let Some(wanted) = wanted {
                    (granted, payload) = (granted.saturating_add(1), wanted);
                }
                self.settle_backdrop(index, blurs, wanted.is_some());
            }
        }
    }

    /// Record what this frame settled about the backdrop of the window at
    /// z-index `index`, releasing a retained blur the ration withdrew.
    ///
    /// A window that has stopped retaining is never looked up again, so
    /// nothing else would notice its field had become dead weight; giving the
    /// bytes back here is also what leaves them to the windows still retained.
    fn settle_backdrop(&mut self, index: usize, frosted: bool, retained: bool) {
        let Some(window) = self.windows.get_mut(index) else {
            return;
        };
        if window.settle_frost(frosted, retained) {
            let id = window.id();
            self.frost.invalidate(&id);
        }
    }

    /// Give every retained window whose frost `plan` shows a field over the
    /// rectangle it wants this frame, keeping what its field already holds —
    /// shifted in place across a margin, regrown around a resized window, or
    /// made afresh where it had none — and gather where those fields will
    /// compose their backdrops.
    ///
    /// Taken before the pass, once the ration is settled, so the pass only
    /// ever writes into a field in place and no admission can evict one it
    /// is using. This is the one counted lookup of a frost the frame shows; a
    /// frost the frame does not show — untouched, or touched only where the
    /// frosts above replace it — costs none, and is given no field until it
    /// does.
    fn prepare_fields(&mut self, plan: &[Rect]) {
        let screen = self.screen_rect();
        let epoch = self.frost_epoch();
        let mut reach = core::mem::take(&mut self.backdrop_reach);
        reach.clear();
        for index in 0..self.windows.len() {
            let retained = self
                .windows
                .get(index)
                .is_some_and(|window| window.is_frosted() && window.is_retained());
            if !retained || !self.shown_in(index, plan) {
                continue;
            }
            let Some(window) = self.windows.get(index) else {
                continue;
            };
            let (id, bounds, radius) = (window.id(), window.bounds(), self.blur_radius_px(window));
            let reaches = self.frost_reach_px(window);
            let found = self
                .frost
                .find(&epoch, &id)
                .filter(|field| field.radius_px() == radius)
                .map(|field| (field.rect(), field.stale_on(screen)));
            let held = found.map(|(rect, _)| rect);
            let wanted = FrostField::wanted(held, bounds, radius);
            let stale = match found {
                Some((rect, stale)) if rect == wanted => stale,
                _ => {
                    self.fit_field(id, radius, held, wanted);
                    self.frost
                        .peek(&epoch, &id)
                        .map_or(Rect::EMPTY, |field| field.stale_on(screen))
                }
            };
            if !stale.is_empty() {
                reach.push(stale.outset(reaches));
            }
        }
        self.backdrop_reach = reach;
    }

    /// Bring the field the window `id` names, `held` where one is, to
    /// `wanted`, keeping whatever of it is current.
    fn fit_field(&mut self, id: WindowId, radius: u32, held: Option<Rect>, wanted: Rect) {
        let epoch = self.frost_epoch();
        let shifts =
            held.is_some_and(|held| (held.width, held.height) == (wanted.width, wanted.height));
        if shifts
            && self
                .frost
                .renew(&epoch, &id, |field| field.shift_to(wanted))
        {
            return;
        }
        let fitted = match self.frost.peek(&epoch, &id) {
            Some(field) if field.radius_px() == radius => field.regrown(wanted),
            _ => FrostField::new(wanted, radius),
        };
        match fitted {
            Some(field) => self.frost.retain(&epoch, id, field),
            None => self.frost.invalidate(&id),
        }
    }

    /// Whether any of the window at `index` on screen inside `plan` shows past
    /// the frosts stacked above it.
    fn shown_in(&mut self, index: usize, plan: &[Rect]) -> bool {
        let screen = self.screen_rect();
        let Some(bounds) = self
            .windows
            .get(index)
            .map(|window| window.bounds().intersection(&screen))
        else {
            return false;
        };
        let mut seen = core::mem::take(&mut self.frost_bands);
        seen.clear();
        for &dirty in plan {
            seen.add(dirty.intersection(&bounds));
        }
        self.hide_beneath_frosts(
            &mut seen,
            (index.saturating_add(1)..self.windows.len()).rev(),
        );
        let shown = !seen.is_empty();
        self.frost_bands = seen;
        shown
    }

    /// Frosted backdrops currently retained, one entry per backdrop-blurred
    /// window that has been composited and not since invalidated.
    #[must_use]
    pub fn frost_cache_len(&self) -> usize {
        self.frost.len()
    }

    /// Whether the window named by `id` has a frost retained at the current
    /// epoch — which entry survived, not merely how many did.
    #[cfg(test)]
    pub(crate) fn frost_resident(&self, id: WindowId) -> bool {
        self.frost_retained(id)
    }

    /// Whether the window named by `id` keeps a field holding the current blur
    /// over every pixel of `area`.
    #[cfg(test)]
    pub(crate) fn frost_holds(&self, id: WindowId, area: Rect) -> bool {
        self.frost
            .peek(&self.frost_epoch(), &id)
            .is_some_and(|field| field.holds(area))
    }

    /// Bytes the frost cache currently has charged: retained blurred pixels
    /// plus its own per-entry bookkeeping.
    #[must_use]
    pub fn frost_cache_bytes(&self) -> usize {
        self.frost.charged_bytes()
    }

    /// The frost cache's byte ledger and event counters, for diagnostics.
    #[must_use]
    pub fn frost_cache_stats(&self) -> &CacheAccounting {
        self.frost.accounting()
    }

    /// Settle which frosts the window stack still earns, then give back
    /// whatever the current memory-pressure band says retained frosts may
    /// keep, returning the bytes released.
    ///
    /// A released frost is blurred again on demand, so this costs blur work
    /// and never a wrong pixel. A band that demands nothing releases only the
    /// frosts the stack no longer earns, which the next frame would withdraw.
    pub fn trim_frost(&mut self) -> usize {
        self.ration_frost()
    }

    /// Settle the frost ration and then the band, returning the bytes
    /// released.
    ///
    /// In that order so the band takes the frosts the ration withdraws: evicting
    /// first takes the least recently looked at, which can be the one frost the
    /// ration then grants, beside one it then releases.
    fn ration_frost(&mut self) -> usize {
        let before = self.frost.charged_bytes();
        self.grant_backdrops();
        self.frost.enforce_pressure();
        before.saturating_sub(self.frost.charged_bytes())
    }

    /// Release and wipe every retained frost, and wipe what the last frosts
    /// worked in, because the seat this output belongs to is going away.
    ///
    /// A frost is a blurred image of whatever the user had on screen, and the
    /// frost plane and scratch hold its backdrop and its averages, so the
    /// pixels are overwritten rather than merely dropped. The cache stays
    /// usable and the working memory reserved — a later composite blurs what it
    /// needs again.
    pub fn teardown_frost(&mut self) {
        self.frost.teardown();
        tairix_util::secret::wipe_with(self.frost_plane.pixels_mut(), Pixel::TRANSPARENT);
        self.blur_scratch.wipe();
    }

    /// The surface every frost reads its backdrop from.
    #[cfg(test)]
    pub(crate) const fn frost_plane(&self) -> &Surface {
        &self.frost_plane
    }

    /// Release and wipe every window's content pixels, because the seat
    /// this output belongs to is going away.
    ///
    /// A window's content is whatever the user was looking at, so it is
    /// overwritten rather than merely dropped: an ended session leaves no
    /// readable frame behind in reusable heap. No redraw is requested —
    /// the seat is gone, so there is nobody left to present to — which is
    /// what separates this from the pressure ladder
    /// ([`release_content_under_pressure`](Self::release_content_under_pressure)).
    pub fn teardown_content(&mut self) {
        for window in &mut self.windows {
            window.release_content();
        }
        self.pending_redraws.clear();
        self.released_notices.clear();
    }

    /// Release window *content* pixels according to the machine's current
    /// memory-pressure band, returning the bytes given back.
    ///
    /// # Why this is a policy and not a cache
    ///
    /// Window furniture is a keyed LRU cache ([`crate::chrome`]) because
    /// losing a strip costs only a re-render. Content is different: the
    /// compositor holds the *only* copy of a window's pixels, so evicting
    /// a visible window's content is a visible defect, not a slowdown, and
    /// no recency ordering can make it safe. Content is therefore released
    /// by an explicit ladder over the *same* [`PressureGauge`] and the same
    /// [`tairix_reclaim::shrink_target`] ordering the caches obey — one
    /// memory model, two mechanisms suited to two different kinds of
    /// memory. Do not turn this into a cache.
    ///
    /// # What may be released at all
    ///
    /// Only an *app-presented* window ([`Window::is_app_presented`]) is
    /// ever a candidate, whatever the band: a window the embedder paints
    /// itself — the taskbar, a session dialog, the lock screen — has no
    /// client to ask, so releasing it would blank it with no way back.
    ///
    /// # The ladder
    ///
    /// * [`PressureBand::Normal`] — nothing is released. Memory is
    ///   plentiful, and every release costs the owning app a repaint.
    /// * [`PressureBand::Mild`] and deeper — every hidden or minimised
    ///   window's content goes. Nobody is looking at it, so the release is
    ///   invisible until the window is shown again, and a few minimised
    ///   full-screen windows are the largest easily-recovered block the
    ///   desktop holds.
    ///
    /// A **visible** window is never released, at any band. The screen is
    /// composited from its pixels, so a release would have to ask its app to
    /// present at once, and the present establishes the same buffer again:
    /// the memory comes straight back, and the repaint is spent for nothing.
    ///
    /// A released window is not asked to present either, for the same
    /// reason: the pixels would be nobody's to see. It is asked by
    /// [`set_visible`](Self::set_visible) when it is next shown, and meanwhile
    /// it is queued in [`take_released_notices`](Self::take_released_notices)
    /// so the embedder can tell its client to let go of its own copies.
    ///
    /// # Two triggers, one decision
    ///
    /// The ladder reads two things — the band and each window's visibility —
    /// so it runs when *either* moves: here on the band's wake, and in
    /// [`set_visible`](Self::set_visible) on the hide. Running only on the
    /// band's wake would miss the ordinary case, since that wake is
    /// edge-triggered and a user minimising a window on an already-tight
    /// machine produces no edge.
    pub fn release_content_under_pressure(&mut self) -> usize {
        let band = self.pressure.sample();
        if band == PressureBand::Normal {
            return 0;
        }
        let mut released = 0usize;
        for index in 0..self.windows.len() {
            released = released.saturating_add(self.take_content_under_pressure(index, band));
        }
        released
    }

    /// Apply the ladder to the single window at `index` and record what the
    /// release owes: the bytes given back, or zero if the band, the window's
    /// visibility, or its lack of a client spares it.
    ///
    /// The one place the ladder's decision and its consequences live, so the
    /// band's own wake and the visibility edge ([`set_visible`](Self::set_visible))
    /// cannot come to differ about what a release means.
    fn take_content_under_pressure(&mut self, index: usize, band: PressureBand) -> usize {
        if band == PressureBand::Normal {
            return 0;
        }
        let Some(window) = self.windows.get_mut(index) else {
            return 0;
        };
        if window.is_visible() || !window.is_app_presented() {
            return 0;
        }
        let bytes = window.release_content();
        let id = window.id();
        self.forget_direct(id);
        if bytes > 0 && !self.released_notices.contains(&id) {
            self.released_notices.push(id);
        }
        bytes
    }

    /// Take every window whose content was released while hidden, leaving the
    /// queue empty.
    ///
    /// The embedder tells each one's client that the session let go of its
    /// frames ([`tairix_abi::window_ipc::WindowEvent::ContentReleased`]) and
    /// unmaps its side, which is what turns a release into pages the machine
    /// gets back: the compositor's own copy is one of three, and the other two
    /// are the client's.
    pub fn take_released_notices(&mut self) -> Vec<WindowId> {
        core::mem::take(&mut self.released_notices)
    }

    /// Take every window whose client the window manager resized when its
    /// frame re-banded — bars an owner moved beside or over the client while
    /// a press held them, taken up when the press ended — with its state and
    /// client now, leaving the queue empty.
    pub fn take_rebanded(&mut self) -> Vec<(WindowId, tairix_controls::WindowSizeState, Rect)> {
        core::mem::take(&mut self.rebanded)
    }

    /// Heap bytes every window's retained content pixels currently
    /// occupy — what [`release_content_under_pressure`] has to give back.
    ///
    /// [`release_content_under_pressure`]: Self::release_content_under_pressure
    #[must_use]
    pub fn content_bytes(&self) -> usize {
        self.windows
            .iter()
            .fold(0, |sum, w| sum.saturating_add(w.content_bytes()))
    }

    /// Take every window awaiting a redraw request, leaving the queue
    /// empty.
    ///
    /// The compositor knows *which* windows lost their pixels but nothing
    /// about the window protocol or which app owns which window — keeping
    /// it that way is what stops the window manager from depending on the
    /// window-server side. The embedder drains this after a release (and
    /// after showing a window again) and delivers the protocol's redraw
    /// event to each owner.
    #[must_use]
    pub fn pending_redraws(&mut self) -> Vec<WindowId> {
        core::mem::take(&mut self.pending_redraws)
    }

    /// Queue `id` for a redraw request, at most once per drain: a window
    /// released twice before the embedder drains still needs exactly one
    /// present back.
    fn request_redraw(&mut self, id: WindowId) {
        if !self.pending_redraws.contains(&id) {
            self.pending_redraws.push(id);
        }
    }

    /// Apply `change` to the window named by `id` under the active scale
    /// and theme, marking exactly the rectangles it reported repainting, and
    /// return what `change` produced (`None` for an unknown id).
    ///
    /// Every mutation that can alter how a frame is drawn runs through here,
    /// so what it reported decides both halves of the repaint rather than each
    /// caller remembering them: the reported rectangles are marked over this
    /// window's layer, and the retained furniture is released only when
    /// something was reported at all. A mutation that changed no drawn pixel —
    /// a title set to the label already there, a pointer sample crossing a
    /// title bar without entering a control — keeps that window's rendered
    /// furniture and marks nothing.
    ///
    /// The release is one key, never the whole cache: a title edit or a focus
    /// flip leaves every *other* window's furniture perfectly valid.
    fn mutate_frame<R>(
        &mut self,
        id: WindowId,
        change: impl FnOnce(&mut Window, Scale, &Theme, &mut Region) -> R,
    ) -> Option<R> {
        let scale = self.scale;
        let mut damage = damage::sink();
        let (out, moved) = {
            let Self { theme, windows, .. } = self;
            let window = windows.iter_mut().find(|w| w.id() == id)?;
            let spot = placed(window);
            let out = change(window, scale, theme, &mut damage);
            (out, placed(window) != spot)
        };
        if !damage.is_empty() {
            self.chrome.invalidate(&id);
            self.mark_layer_region(id, &damage);
        }
        if moved {
            self.follow_attachments();
        }
        Some(out)
    }

    /// The desktop background colour behind every window (always opaque).
    #[must_use]
    pub const fn background(&self) -> Color {
        self.background
    }

    /// Set the desktop background colour on its own, returning whether it
    /// changed.
    ///
    /// The whole screen is marked dirty so the next composite repaints every
    /// pixel over the new background — windows and the cursor are re-blended
    /// on top unchanged. The alpha is forced to opaque exactly as at
    /// [`new`](Self::new): the root surface has nothing behind it. Setting
    /// the colour already in effect changes nothing and returns `false`, so
    /// the caller can skip a redundant present.
    ///
    /// A *session* never calls this: the background belongs to the active
    /// theme, and [`set_theme`](Self::set_theme) re-derives it. This is for a
    /// caller that wants the screen re-composited against a colour of its own
    /// — the compositor benchmark, which must dirty every pixel per frame
    /// without paying a theme switch's cache invalidation each time.
    pub fn set_background(&mut self, background: Color) -> bool {
        let background = Color {
            a: 255,
            ..background
        };
        if background == self.background {
            return false;
        }
        self.background = background;
        self.mark(self.screen_rect());
        true
    }

    /// How much of the composed screen currently reaches scan-out:
    /// [`u8::MAX`] for all of it, `0` for a black screen.
    #[must_use]
    pub const fn reveal(&self) -> u8 {
        self.reveal
    }

    /// Scale every presented pixel towards black by `strength`, returning
    /// whether it changed.
    ///
    /// [`u8::MAX`] presents the composed screen exactly as it is and costs
    /// nothing; `0` presents black; between the two the screen appears
    /// through it. This is how a session reveals its desktop from black
    /// instead of snapping it on, and it is applied once, where a composed
    /// pixel is encoded into the scan-out frame — the back buffer keeps the
    /// true composed colour, so a frosted window's backdrop and a
    /// multi-segment rectangle cannot be dimmed twice.
    ///
    /// A change re-encodes the whole screen because every pixel's presented
    /// value changed — and *only* re-encodes it, because no composed pixel
    /// moved: the next [`composite`](Self::composite) writes the scan-out bytes
    /// afresh from the back buffer it already holds, laying no layer. Setting
    /// the strength already in force damages nothing.
    pub fn set_reveal(&mut self, strength: u8) -> bool {
        if strength == self.reveal {
            return false;
        }
        self.reveal = strength;
        self.mark_scanout(self.screen_rect());
        true
    }

    /// The display density of the output the window named by `id` is on, or
    /// `None` for an unknown id.
    ///
    /// This is the read-only query an app uses when it must size something in
    /// physical pixels: picking the desktop density is the compositor's job,
    /// not the app's, so an app observes its window's scale here but never sets
    /// it. With a single output it is this compositor's
    /// [`scale`](Self::scale); a multi-monitor compositor returns the scale of
    /// the output the window currently sits on.
    #[must_use]
    pub fn window_scale(&self, id: WindowId) -> Option<Scale> {
        self.window(id).map(|_| self.scale)
    }

    /// Install `surface` as the desktop layer, replacing any previous one,
    /// and mark both footprints dirty.
    ///
    /// The desktop layer is anchored at the screen origin and composited over
    /// the opaque root fill but beneath every window, so nothing in the
    /// ordinary z-order can cover it by accident: it carries no
    /// [`WindowId`], which is precisely why it cannot be raised, focused,
    /// moved, or restacked. A surface smaller than the screen simply leaves
    /// the root fill showing where it does not reach, and one larger is
    /// clipped — the layer is never a reason to fail a frame.
    pub fn set_desktop(&mut self, surface: Surface) {
        if let Some(previous) = self.desktop_bounds() {
            self.mark(previous);
        }
        self.desktop = Some(surface);
        if let Some(current) = self.desktop_bounds() {
            self.mark(current);
        }
    }

    /// Repaint the parts of the desktop layer covered by `area` through
    /// `paint`, keeping the screen-sized buffer it is already drawn into, and
    /// mark exactly those parts dirty.
    ///
    /// The desktop is repainted whenever its owner's model changes — an icon
    /// takes the hover, a selection moves, the folder re-lists — which is
    /// often, and the layer is a whole screen of pixels. Two things follow,
    /// and this method is where both are paid:
    ///
    /// * Handing the existing buffer back to the painter means a repaint
    ///   costs a paint, not a paint plus a multi-megabyte allocation the heap
    ///   may refuse.
    /// * Painting and marking only `area` means an icon taking the hover
    ///   costs that icon. Marking the whole layer would not merely repaint a
    ///   screen: the desktop is the bottom layer, so every window above it
    ///   would recomposite and every frosted backdrop over the marked pixels
    ///   would be thrown away and blurred again — a screenful of work to
    ///   redraw one label.
    ///
    /// `paint` receives the surface and the rectangles to paint, already
    /// clipped to the layer and disjoint; it must write inside them and
    /// nowhere else, since nothing outside them is marked. It sees the
    /// surface exactly as the previous frame left it, so it lays down its own
    /// background over each rectangle rather than relying on a clear this
    /// method cannot know is redundant.
    ///
    /// A layer that is absent, or sized for a screen this output no longer
    /// has, is allocated fresh at the current screen size and painted whole
    /// however little `area` asked for — a buffer with no pixels worth keeping
    /// has nothing for a partial paint to preserve.
    ///
    /// Returns `false` — having changed and damaged nothing — when no such
    /// surface could be allocated, so a heap that will not give back a screen
    /// of pixels leaves the desktop exactly as it was rather than blanking it.
    pub fn repaint_desktop(
        &mut self,
        area: &Region,
        paint: impl FnOnce(&mut Surface, &[Rect]),
    ) -> bool {
        let screen = self.screen_rect();
        let fits = self
            .desktop
            .as_ref()
            .is_some_and(|s| s.width() == screen.width && s.height() == screen.height);
        if !fits {
            let Some(fresh) = Surface::new(screen.width, screen.height) else {
                return false;
            };
            self.set_desktop(fresh);
        }
        let Some(layer) = self.desktop_bounds() else {
            return false;
        };
        let mut painted = core::mem::take(&mut self.repaint_scratch);
        if fits {
            painted.clone_from(area);
            painted.clip(layer);
        } else {
            painted.clear();
            painted.add(layer);
        }
        let repainted = self.paint_desktop(&painted, paint);
        self.repaint_scratch = painted;
        repainted
    }

    /// Paint `painted`, already clipped to the desktop layer, into it and mark
    /// it on screen.
    fn paint_desktop(
        &mut self,
        painted: &Region,
        paint: impl FnOnce(&mut Surface, &[Rect]),
    ) -> bool {
        if painted.is_empty() {
            return true;
        }
        let Some(surface) = self.desktop.as_mut() else {
            return false;
        };
        paint(surface, painted.rects());
        self.mark_region_from(painted, 0);
        true
    }

    /// Take the desktop layer down, marking what it covered dirty. Returns
    /// `false` when none was installed (nothing to do, nothing damaged).
    pub fn clear_desktop(&mut self) -> bool {
        let Some(covered) = self.desktop_bounds() else {
            return false;
        };
        self.desktop = None;
        self.mark(covered);
        true
    }

    /// The screen rectangle the desktop layer covers, or `None` when none is
    /// installed.
    #[must_use]
    pub fn desktop_bounds(&self) -> Option<Rect> {
        self.desktop
            .as_ref()
            .map(|surface| Rect::new(0, 0, surface.width(), surface.height()))
    }

    /// Add `surface` as the top-most window at `origin`, returning its
    /// identifier. The new window's bounds are marked dirty.
    pub fn add_window(&mut self, origin: Point, surface: Surface) -> WindowId {
        self.push(|id| Window::new(id, origin, surface))
    }

    /// Add a solid window of `size` at `origin`, top-most, showing `colour`
    /// across it and holding no pixels, returning its identifier: a cover of
    /// the whole screen costs a fill, or nothing where the display shows the
    /// colour by itself. The new window's bounds are marked dirty.
    pub fn add_solid_window(&mut self, origin: Point, size: (u32, u32), colour: Color) -> WindowId {
        let colour = colour.premultiply();
        self.push(|id| Window::solid(id, origin, size, colour))
    }

    /// Show `colour` across window `id` in place of its pixels, which are
    /// overwritten and given back; one already solid in `colour` repaints
    /// nothing. Returns `false` for an unknown id.
    pub fn make_solid(&mut self, id: WindowId, colour: Color) -> bool {
        let colour = colour.premultiply();
        self.mutate(id, |window| {
            let changed = window.solid_colour() != Some(colour);
            let _wiped = window.make_solid(colour);
            changed
        })
    }

    /// Add the top-most window a client is *about* to present into: client
    /// extent `width`×`height` at `origin`, holding no pixels and **not
    /// shown** until [`set_visible`](Self::set_visible) maps it.
    ///
    /// This is what a served window is between its create and its first
    /// present, and opening it in that state rather than mapping it over a
    /// stand-in fill is what stops an application that is slow to render —
    /// one still waiting on a file, or on the user — showing an empty window
    /// meanwhile. The window is client-presented by construction, so a map
    /// that arrives before the first present asks its client to redraw
    /// instead of showing the desktop through it.
    ///
    /// No allocation, so no refusal: the buffer is established by the first
    /// present ([`present_window_content`](Self::present_window_content)),
    /// which is also what marks the whole client area.
    pub fn add_unpresented_window(&mut self, origin: Point, width: u32, height: u32) -> WindowId {
        self.push(|id| Window::unpresented(id, origin, (width, height)))
    }

    /// Mint the next window id, stack `build`'s window top-most, and mark its
    /// footprint dirty.
    fn push(&mut self, build: impl FnOnce(WindowId) -> Window) -> WindowId {
        self.insert(self.windows.len(), build)
    }

    /// Mint the next window id, stand `build`'s window at stack index `at`,
    /// and mark its footprint dirty.
    fn insert(&mut self, at: usize, build: impl FnOnce(WindowId) -> Window) -> WindowId {
        let id = WindowId(self.next_id);
        self.next_id += 1;
        let mut window = build(id);
        window.set_restacked(self.stack_changed());
        let footprint = window.footprint(self.shadow.reach());
        self.windows.insert(at, window);
        self.mark_layer(id, footprint);
        id
    }

    /// Transient `window` of an owner, which waits hidden with the owner when
    /// the owner is hidden.
    fn transient(mut window: Window, owner: WindowId, owner_hidden: bool) -> Window {
        window.set_parent(Some(owner));
        if owner_hidden {
            window.set_visible(false);
            window.set_hidden_with_owner(true);
        }
        window
    }

    /// Add `surface` as a window `parent` owns — a *transient*: the menu or
    /// sheet that window opened — at `origin`, stacked directly above its
    /// owner and any transient already there. Returns its identifier, or
    /// `None` for an unknown `parent`.
    ///
    /// A transient is not a window in its own right. It is composed above its
    /// owner and restacked with it ([`raise`](Self::raise),
    /// [`lower`](Self::lower)), so nothing can be raised between the two and
    /// no caller has to re-assert the arrangement afterwards. Refusing an
    /// unknown owner is the fail-closed half of that: a transient whose owner
    /// does not exist would have no place in the stack to hold.
    ///
    /// Only the new window's own bounds are marked dirty when its owner
    /// already holds the front — which is the ordinary case, a menu opening on
    /// the focused window — so opening one costs its own rectangle rather than
    /// its owner's whole frame.
    pub fn add_transient_window(
        &mut self,
        parent: WindowId,
        origin: Point,
        surface: Surface,
    ) -> Option<WindowId> {
        self.add_transient(parent, origin, surface, false, true)
    }

    /// Add `surface` as a transient of `parent` at `origin`, stacked directly
    /// above its family **where that family stands**: an alert raised by a
    /// window the user is not working in waits with it rather than lifting it
    /// over the work they are doing. `None` for an unknown `parent`.
    pub fn add_transient_window_in_place(
        &mut self,
        parent: WindowId,
        origin: Point,
        surface: Surface,
    ) -> Option<WindowId> {
        self.add_transient(parent, origin, surface, false, false)
    }

    /// Add `surface` as a *floating* transient of `parent` — a tool window —
    /// at `origin`: stacked, restacked, hidden and closed with its owner as
    /// any transient is, but never handed the keyboard because its family was
    /// raised ([`family_front`](Self::family_front)), and brought above its
    /// floating siblings when it is itself raised. `None` for an unknown
    /// `parent`.
    pub fn add_floating_window(
        &mut self,
        parent: WindowId,
        origin: Point,
        surface: Surface,
    ) -> Option<WindowId> {
        self.add_transient(parent, origin, surface, true, true)
    }

    /// Add `surface` as a floating transient of `parent` at `origin`, stacked
    /// above its family **where that family stands**, as
    /// [`add_transient_window_in_place`](Self::add_transient_window_in_place)
    /// stacks a held one. `None` for an unknown `parent`.
    pub fn add_floating_window_in_place(
        &mut self,
        parent: WindowId,
        origin: Point,
        surface: Surface,
    ) -> Option<WindowId> {
        self.add_transient(parent, origin, surface, true, false)
    }

    /// Add `surface` as a window attached to `parent` — a window of its own or
    /// another attached window — its client at `offset` from `parent`'s client
    /// origin and kept there whatever `parent` does.
    ///
    /// It stands in front of `parent` and anything attached to it already,
    /// opens where its family stands rather than raising it, is hidden and
    /// shown with its family, and takes the keyboard only when pressed. `None`
    /// for an unknown `parent`, or one that is a transient of another kind.
    pub fn add_attached_window(
        &mut self,
        parent: WindowId,
        offset: Point,
        surface: Surface,
    ) -> Option<WindowId> {
        let host = self.window(parent)?;
        if host.parent().is_some() && !host.is_attached() {
            return None;
        }
        let root = host.family_root();
        let client = host.client_rect().origin;
        let owner_hidden = !self.window(root)?.is_visible();
        let at = self.attached_front_index(parent)?.saturating_add(1);
        let origin = Point::new(
            client.x.saturating_add(offset.x),
            client.y.saturating_add(offset.y),
        );
        Some(self.insert(at, |id| {
            let mut window = Self::transient(Window::new(id, origin, surface), root, owner_hidden);
            window.set_floating(true);
            window.set_attachment(Some(Attachment { to: parent, offset }));
            window
        }))
    }

    /// Put attached window `id`'s client at `offset` from the client origin of
    /// the window it is attached to. `false` for an unknown window or one not
    /// attached.
    pub fn place_attached(&mut self, id: WindowId, offset: Point) -> bool {
        let Some(window) = self.windows.iter_mut().find(|w| w.id() == id) else {
            return false;
        };
        let Some(attachment) = window.attachment() else {
            return false;
        };
        window.set_attachment(Some(Attachment {
            offset,
            ..attachment
        }));
        self.follow_attachments();
        true
    }

    /// The stack index of the front-most window attached, directly or
    /// through another, to `parent`, or `parent`'s own when none is: what is
    /// attached to a window stands in one run directly in front of it.
    fn attached_front_index(&self, parent: WindowId) -> Option<usize> {
        let at = self.index_of(parent)?;
        let mut under = Vec::from([parent]);
        let mut front = at;
        for (index, window) in self.windows.iter().enumerate().skip(at.saturating_add(1)) {
            match window.attachment() {
                Some(attachment) if under.contains(&attachment.to) => {
                    under.push(window.id());
                    front = index;
                }
                _ => break,
            }
        }
        Some(front)
    }

    /// Put every attached window where its attachment says, marking where
    /// each one left and where it went.
    ///
    /// An attached window stands in front of the window it is attached to, so
    /// one pass up the stack places a parent before anything attached to it,
    /// and the parent is found a few steps down rather than by a search of
    /// the whole stack.
    fn follow_attachments(&mut self) {
        let reach = self.shadow.reach();
        for index in 0..self.windows.len() {
            let Some(attachment) = self.windows[index].attachment() else {
                continue;
            };
            let (below, above) = self.windows.split_at(index);
            let Some(client) = below
                .iter()
                .rev()
                .chain(above.iter().skip(1))
                .find(|to| to.id() == attachment.to)
                .map(|to| to.client_rect().origin)
            else {
                continue;
            };
            let window = &self.windows[index];
            let inset = window.client_offset();
            let wanted = Point::new(
                client
                    .x
                    .saturating_add(attachment.offset.x)
                    .saturating_sub(inset.x),
                client
                    .y
                    .saturating_add(attachment.offset.y)
                    .saturating_sub(inset.y),
            );
            if wanted == window.origin() {
                continue;
            }
            let id = window.id();
            let before = window.footprint(reach);
            self.windows[index].set_origin(wanted);
            let after = self.windows[index].footprint(reach);
            self.mark_layer(id, before);
            self.mark_layer(id, after);
        }
    }

    /// Add a transient of `parent`, floating beside it when `floating`, and
    /// bring the family to the front when `raise`.
    ///
    /// A transient of a transient — a tooltip or a menu over a tool window —
    /// joins its owner's family, so every family stays one level deep and
    /// moves, hides and closes as one.
    fn add_transient(
        &mut self,
        parent: WindowId,
        origin: Point,
        surface: Surface,
        floating: bool,
        raise: bool,
    ) -> Option<WindowId> {
        let parent = self.family_root(parent);
        let above = self.family_top(parent)?;
        let owner_hidden = !self.window(parent)?.is_visible();
        let id = self.insert(above, |id| {
            let mut window =
                Self::transient(Window::new(id, origin, surface), parent, owner_hidden);
            window.set_floating(floating);
            window
        });
        if raise {
            self.restack_family(parent, StackTarget::Front);
        }
        Some(id)
    }

    /// The stack index directly above `parent` and every transient it already
    /// owns — where the next one belongs — or `None` when `parent` is not a
    /// window here.
    fn family_top(&self, parent: WindowId) -> Option<usize> {
        Some(self.family_front_index(parent)?.saturating_add(1))
    }

    /// The stack index of the front-most member of `parent`'s family: the
    /// top-most transient it owns, or `parent` itself when it owns none.
    fn family_front_index(&self, parent: WindowId) -> Option<usize> {
        let mut front = self.index_of(parent)?;
        for (index, window) in self.windows.iter().enumerate() {
            if window.parent() == Some(parent) {
                front = front.max(index);
            }
        }
        Some(front)
    }

    /// Borrow a window by id.
    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<&Window> {
        self.windows.iter().find(|w| w.id() == id)
    }

    /// The top-most visible window whose bounds contain `point`, or
    /// `None` when the point lands on the desktop background.
    ///
    /// Hit-testing walks the z-order from the top down and uses each
    /// window's rectangular [`bounds`](Window::bounds); rounded corners
    /// are a cosmetic compositing effect and do not
    /// carve holes out of a window's input region.
    #[must_use]
    pub fn window_at(&self, point: Point) -> Option<WindowId> {
        self.topmost_at(point, None)
    }

    /// The top-most visible window whose bounds contain `point` other than
    /// `except`: what a window being moved is over, looking past itself.
    #[must_use]
    pub fn window_at_except(&self, point: Point, except: WindowId) -> Option<WindowId> {
        self.topmost_at(point, Some(except))
    }

    fn topmost_at(&self, point: Point, except: Option<WindowId>) -> Option<WindowId> {
        self.windows
            .iter()
            .rev()
            .find(|w| Some(w.id()) != except && w.catches_pointer() && w.claims_pointer(point))
            .map(Window::id)
    }

    /// Move a window to a new screen position; both the old and new
    /// covered rectangles are marked dirty. A move to the window's current
    /// origin marks no damage and still returns `true` (only an unknown
    /// `id` returns `false`).
    pub fn move_window(&mut self, id: WindowId, origin: Point) -> bool {
        self.mutate_as(id, Change::Moved, |w| w.set_origin(origin))
    }

    /// Choose which of a window's pixels claim the pointer.
    ///
    /// A [`PointerCatch::None`] window is composited exactly as before but
    /// is never resolved to by [`pointer_target`](Self::pointer_target) or
    /// [`window_at`](Self::window_at), so it neither takes the pointer nor
    /// shadows the window beneath it. That is what a non-interactive overlay
    /// is: a tooltip plate appears *under* the pointer by construction, and
    /// one that became the target would fight the hover it explains.
    ///
    /// A [`PointerCatch::Shape`] window claims only the pixels it drew
    /// opaquely, so a surface with a transparent margin does not swallow
    /// clicks meant for what is behind it.
    ///
    /// Its pixels do not change, so no damage is marked. Returns `false` for
    /// an unknown `id`; setting the state it already has returns `true`.
    pub fn set_pointer_catch(&mut self, id: WindowId, catch: PointerCatch) -> bool {
        // The closure's answer is "did the pixels change", and they did not:
        // a hit-testing property is invisible, so nothing is marked dirty.
        self.mutate(id, |window| {
            window.set_pointer_catch(catch);
            false
        })
    }

    /// Allow or refuse a window the keyboard and a press-raise.
    ///
    /// A window that refuses both is still pressable — the press reaches its
    /// owner — but never becomes the focused window and never leaves the
    /// stacking position it was placed in. That is what a desktop layer
    /// surface needs: it is pinned to a layer, and it must be structurally
    /// unable to receive a keystroke.
    ///
    /// Its pixels do not change, so no damage is marked. Returns `false` for
    /// an unknown `id`.
    pub fn set_focusable(&mut self, id: WindowId, focusable: bool) -> bool {
        self.mutate(id, |window| {
            window.set_focusable(focusable);
            false
        })
    }

    /// Whether a press may give the window named by `id` the keyboard and
    /// raise it. An unknown window answers `false`.
    #[must_use]
    pub fn is_focusable(&self, id: WindowId) -> bool {
        self.window(id).is_some_and(Window::is_focusable)
    }

    /// Set a window's opacity (`255` opaque); its bounds are marked dirty.
    /// Setting the opacity it already has marks no damage and still
    /// returns `true` (only an unknown `id` returns `false`).
    pub fn set_opacity(&mut self, id: WindowId, opacity: u8) -> bool {
        self.mutate(id, |w| w.set_opacity(opacity))
    }

    /// Set a window's backdrop-blur radius in *logical* pixels (`0`
    /// disables it); its bounds are marked dirty. Setting the radius it
    /// already has marks no damage and still returns `true` (only an
    /// unknown `id` returns `false`).
    ///
    /// A blurred window's pixels blend over a blurred copy of everything
    /// composited behind its rectangle, so a translucent window reads like
    /// frosted glass. The radius is a desktop length: the compositor
    /// resolves it to physical pixels through this output's
    /// [`scale`](Self::scale), so the frosting looks the same at every
    /// display density.
    pub fn set_backdrop_blur(&mut self, id: WindowId, radius_px: u16) -> bool {
        let known = self.mutate(id, |w| w.set_backdrop_blur(radius_px));
        if known && radius_px == 0 {
            // A window that no longer frosts is never asked about again, so
            // nothing would ever notice its retained backdrop had become dead
            // weight. Give the bytes back at the moment it stops needing them.
            self.frost.invalidate(&id);
        }
        known
    }

    /// Set a window's corner style; its footprint is marked dirty. Setting
    /// the corners it already has marks no damage and still returns `true`
    /// (only an unknown `id` returns `false`).
    pub fn set_corners(&mut self, id: WindowId, corners: Corners) -> bool {
        self.mutate(id, |w| w.set_corners(corners))
    }

    /// Ask an undecorated window to cast a shadow, or stop it; the footprint
    /// it had and the one it now has are marked dirty. Returns `false` only
    /// for an unknown `id`.
    ///
    /// A decorated window casts one by virtue of its frame, as it wears its rim
    /// by it; an undecorated surface — a menu plate, a popover, a tooltip, an
    /// application's popup — casts only when its embedder says it floats. The
    /// shadow is cut to the window's corner style ([`set_corners`]), so a
    /// surface shaping its own corners states them with [`Corners::painted`].
    ///
    /// [`set_corners`]: Self::set_corners
    pub fn set_casts_shadow(&mut self, id: WindowId, casts: bool) -> bool {
        self.mutate(id, |w| w.set_casts_shadow(casts))
    }

    /// Show or hide a window; its bounds are marked dirty. Setting the
    /// visibility it already has marks no damage and still returns `true`
    /// (only an unknown `id` returns `false`).
    ///
    /// Hiding is the other input to the content-release ladder
    /// ([`release_content_under_pressure`](Self::release_content_under_pressure)),
    /// so the decision is remade here for this window. The band's own wake is
    /// edge-triggered — it fires when the band *moves* — and a user minimising
    /// a window on a machine whose pressure has already settled produces no
    /// such edge, so without this the largest easily-recovered block the
    /// desktop holds would be released only if the band happened to move again.
    ///
    /// Showing is the reverse: a window shown again after its content was
    /// released has nothing to draw until its app presents, so the redraw is
    /// asked for now rather than leaving it blank until something else
    /// happens to it.
    ///
    /// A window's transients go with it: hiding an owner hides those of its
    /// menus, sheets and palettes that were showing, and showing it again
    /// shows exactly those, so a minimised window leaves nothing of its own
    /// floating over the desktop and one hidden for its own reasons stays
    /// hidden.
    pub fn set_visible(&mut self, id: WindowId, visible: bool) -> bool {
        let known = self.mutate(id, |w| w.set_visible(visible));
        if !known {
            return false;
        }
        if self.window(id).is_some_and(|w| w.parent().is_none()) {
            self.carry_family_visibility(id, visible);
        }
        if visible {
            // A notice not yet drained is one the embedder has not acted on,
            // so both sides still hold the region: withdrawing it spares a
            // quick minimise-then-restore an unmap and a re-attach that would
            // change nothing.
            self.released_notices.retain(|&queued| queued != id);
            if self
                .window(id)
                .is_some_and(|w| w.is_app_presented() && !w.has_content())
            {
                self.request_redraw(id);
            }
        } else if let Some(index) = self.windows.iter().position(|w| w.id() == id) {
            let _ = self.take_content_under_pressure(index, self.pressure.sample());
        }
        true
    }

    /// Hide `root`'s showing transients with it, or show again those that
    /// were hidden with it.
    fn carry_family_visibility(&mut self, root: WindowId, visible: bool) {
        let family: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|w| w.parent() == Some(root))
            .filter(|w| {
                if visible {
                    w.hidden_with_owner()
                } else {
                    w.is_visible()
                }
            })
            .map(Window::id)
            .collect();
        for id in family {
            self.mutate(id, |w| {
                w.set_hidden_with_owner(!visible);
                false
            });
            self.set_visible(id, visible);
        }
    }

    /// Declare that a client presents the window named by `id` and can be
    /// asked to present it again, or that the embedder paints it itself.
    /// Returns `false` for an unknown id.
    ///
    /// This is what makes a window's content releasable under memory
    /// pressure ([`release_content_under_pressure`](Self::release_content_under_pressure)).
    /// A window starts un-declared, so an embedder that never calls this
    /// keeps every pixel it hands over: releasing content nobody can
    /// redraw would blank the window permanently, so the default fails
    /// closed rather than guessing there is a client behind it.
    pub fn set_app_presented(&mut self, id: WindowId, app_presented: bool) -> bool {
        self.windows
            .iter_mut()
            .find(|w| w.id() == id)
            .map(|w| w.set_app_presented(app_presented))
            .is_some()
    }

    /// Replace a window's content surface; the union of the old and new
    /// bounds is marked dirty. A replacement surface is always assumed to
    /// change the window's appearance, so this never skips damage the way
    /// [`move_window`](Self::move_window) and its siblings do for a
    /// genuine no-op.
    pub fn set_surface(&mut self, id: WindowId, surface: Surface) -> bool {
        self.mutate(id, |w| {
            let _wiped = w.replace_surface(surface);
            true
        })
    }

    /// Convert a client's presented frame of `width` × `height` pixels
    /// **into** a window's own content buffer, marking dirty only the
    /// content-local rectangle the conversion reports it changed, and
    /// return the conversion's own value — or `None` for an unknown `id`,
    /// or a buffer of that size that cannot be allocated.
    ///
    /// Unlike [`set_surface`](Self::set_surface), the caller writes into
    /// the window's existing buffer rather than handing over a fresh one,
    /// so a presenter applying a per-frame damage region into the
    /// window's persistent content needs no second copy of the surface to
    /// convert into and clone from. The conversion reports its own damage
    /// rather than the caller declaring one up front, because only the
    /// conversion itself — by comparing each converted pixel against the
    /// one already there — learns which pixels genuinely changed; a
    /// rectangle handed down before it runs would have to be conservative
    /// and repaint pixels that never moved.
    ///
    /// **The presented extent is the buffer's.** The pixels are the
    /// client's, so the client's frame is what its buffer is sized from — a
    /// window-manager resize of the frame *around* the client
    /// ([`resize_window`](Self::resize_window),
    /// [`resize_window_client`](Self::resize_window_client)) never reshapes
    /// them, and a client that has re-rendered at a new size, or whose
    /// pixels were released under memory pressure, gets a buffer to present
    /// into rather than a refusal. Where the buffer was established afresh,
    /// the whole client area is marked dirty, because every pixel of it now
    /// comes from a buffer that carried nothing over.
    ///
    /// The conversion adds what it changed to the region it is handed, in
    /// content-surface-local pixels (origin at the content's top-left): one
    /// rectangle per changed part, so two far-apart edits recompose as two
    /// rather than as the box between them. Each is translated by the window's
    /// content origin and intersected with its client rectangle
    /// ([`Window::client_rect`]), so an empty rectangle marks nothing and an
    /// over-large one is clipped rather than ever reaching into a neighbouring
    /// window. What it reports is marked even when it then refuses, because
    /// those pixels are in the content now.
    pub fn present_window_content<T>(
        &mut self,
        id: WindowId,
        width: u32,
        height: u32,
        convert: impl FnOnce(&mut Surface, &mut Region) -> T,
    ) -> Option<T> {
        self.end_direct(id);
        let index = self.index_of(id)?;
        let window = self.windows.get_mut(index)?;
        let (content, established) = window.content_for_present(width, height)?;
        let mut changed = core::mem::take(&mut self.present_changes);
        changed.clear();
        let out = convert(content, &mut changed);
        for local in changed.rects() {
            window.content_changed(*local);
        }
        // A present over the view's placement leaves the view to draw there
        // again.
        if let Some(view) = window.view_mut() {
            let placement = view.placement();
            if changed
                .rects()
                .iter()
                .any(|rect| !rect.intersection(&placement).is_empty())
            {
                view.invalidate();
            }
        }
        let client = window.client_rect();
        if established {
            self.mark_layer(id, client);
        } else {
            changed.translate(client.left(), client.top());
            changed.clip(client);
            self.mark_layer_region(id, &changed);
        }
        self.present_changes = changed;
        if !self.view_layered(id) {
            self.overlay_view(id);
        }
        Some(out)
    }

    /// Window `id`'s frames carry `view` from now on, or none.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a window not in the stack, and
    /// [`Errno::OutOfMemory`] where its picture cannot be held: the window
    /// keeps the view it had.
    pub fn set_window_view(&mut self, id: WindowId, view: Option<WindowView>) -> Result<(), Errno> {
        self.end_direct(id);
        let index = self.index_of(id).ok_or(Errno::NotFound)?;
        let window = self.windows.get_mut(index).ok_or(Errno::NotFound)?;
        if window.view().map(View::spec) == view.as_ref() {
            return Ok(());
        }
        window.set_view(view)?;
        let client = window.client_rect();
        self.mark_layer(id, client);
        Ok(())
    }

    /// Show `damage` of window `id`'s view from `frame`, the view's rows
    /// shaped as `surface`: on the view's own layer where it rides one, and
    /// enlarged into the window's content otherwise.
    ///
    /// # Errors
    ///
    /// [`Errno::NotFound`] for a window not in the stack or carrying no view,
    /// [`Errno::OutOfRange`] for a surface not of the picture's size, and
    /// [`Errno::LengthOutOfRange`] for damage past the picture or rows past the
    /// frame; a refused present leaves the picture as it was.
    pub fn present_window_view(
        &mut self,
        id: WindowId,
        surface: &DisplayMode,
        frame: &[u8],
        damage: &DamageList,
    ) -> Result<(), Errno> {
        let layered = self.view_layered(id);
        let index = self.index_of(id).ok_or(Errno::NotFound)?;
        let view = self
            .windows
            .get_mut(index)
            .and_then(Window::view_mut)
            .ok_or(Errno::NotFound)?;
        view.take(surface, frame, damage.rects())?;
        if layered {
            self.mark_view_layer(id, damage.rects());
        } else {
            self.overlay_view(id);
        }
        Ok(())
    }

    /// Window `id`'s content as the window shows it, its view enlarged in:
    /// for a reader of the picture itself, as a thumbnail is.
    pub fn window_picture(&mut self, id: WindowId) -> Option<&Surface> {
        self.settle_window(id);
        self.overlay_view(id);
        self.window(id)?.content()
    }

    /// Enlarge window `id`'s view into its content where the content lacks
    /// it, marking what that changed.
    fn overlay_view(&mut self, id: WindowId) {
        if let Some(index) = self.index_of(id) {
            self.overlay_view_at(index);
        }
    }

    /// [`overlay_view`](Self::overlay_view) for the window at `index` of the
    /// stack.
    fn overlay_view_at(&mut self, index: usize) {
        let Some(window) = self.windows.get_mut(index) else {
            return;
        };
        let Some(local) = window.overlay_view() else {
            return;
        };
        let (id, client) = (window.id(), window.client_rect());
        let drawn = Rect::new(
            client.left().saturating_add(local.left()),
            client.top().saturating_add(local.top()),
            local.width,
            local.height,
        )
        .intersection(&client);
        self.mark_layer(id, drawn);
    }

    /// Whether window `id` holds a content buffer of `size`: what a
    /// [`repaint_window`](Self::repaint_window) of part of it keeps. Without
    /// one, that repaint starts from a fresh buffer and paints it whole.
    #[must_use]
    pub fn keeps_content(&self, id: WindowId, size: (u32, u32)) -> bool {
        self.index_of(id)
            .and_then(|index| self.windows.get(index))
            .and_then(Window::content)
            .is_some_and(|held| (held.width(), held.height()) == size)
    }

    /// Give back the pixels of hidden window `id`, one the embedder paints
    /// itself, answering the bytes freed: none for a visible window, one a
    /// client presents — whose release is the pressure ladder's — or an
    /// unknown `id`. Nothing shows them meanwhile, and once it is shown again
    /// [`keeps_content`](Self::keeps_content) answers `false`, so the
    /// embedder's next [`repaint_window`](Self::repaint_window) paints it
    /// whole.
    pub fn release_hidden_content(&mut self, id: WindowId) -> usize {
        let Some(window) = self
            .index_of(id)
            .and_then(|index| self.windows.get_mut(index))
        else {
            return 0;
        };
        if window.is_visible() || window.is_app_presented() {
            return 0;
        }
        window.release_content()
    }

    /// Repaint part of a window the **embedder** paints itself — a menu
    /// plate, a session panel — keeping the pixels already there and marking
    /// only what `paint` was given to write.
    ///
    /// The window-content mirror of
    /// [`repaint_desktop`](Self::repaint_desktop), and it exists for the same
    /// two reasons: handing the retained buffer back means a repaint costs a
    /// paint rather than a paint plus an allocation the heap may refuse, and
    /// marking only `area` means a menu row taking the highlight costs that
    /// row instead of the plate — which on a frosted surface is the
    /// difference between re-blending two rows and re-blending, then
    /// re-blurring behind, all of it.
    ///
    /// The embedder declares the damage here where a client
    /// ([`present_window_content`](Self::present_window_content)) has it
    /// discovered by the conversion: an embedder painting its own model knows
    /// what changed before it paints, and a client does not.
    ///
    /// `paint` receives the content surface and the rectangles to paint,
    /// already clipped to it and disjoint, in the surface's own local
    /// coordinates; it must write inside them and nowhere else, since nothing
    /// outside them is marked. It sees the surface exactly as the last paint
    /// left it, so it lays its own background over each rectangle rather than
    /// relying on a clear this method cannot know is redundant.
    ///
    /// A window whose content is absent or is not `size` is repainted whole
    /// into a fresh buffer of that size, however little `area` asked for: a
    /// buffer with no pixels worth keeping has nothing for a partial paint to
    /// preserve, and its size is what the window's geometry then follows.
    ///
    /// Returns `false` — having changed and damaged nothing — for an unknown
    /// `id` or a buffer the heap will not give back, so an exhausted machine
    /// leaves the window exactly as it was rather than blanking it.
    pub fn repaint_window(
        &mut self,
        id: WindowId,
        size: (u32, u32),
        area: &Region,
        paint: impl FnOnce(&mut Surface, &[Rect]),
    ) -> bool {
        let (width, height) = size;
        let Some(index) = self.index_of(id) else {
            return false;
        };
        let local = Rect::new(0, 0, width, height);
        if !self.keeps_content(id, size) {
            let Some(mut fresh) = Surface::new(width, height) else {
                return false;
            };
            paint(&mut fresh, &[local]);
            return self.set_surface(id, fresh);
        }
        let mut painted = core::mem::take(&mut self.repaint_scratch);
        painted.clone_from(area);
        painted.clip(local);
        let repainted = self.paint_kept(index, id, &mut painted, paint);
        self.repaint_scratch = painted;
        repainted
    }

    /// Paint `painted`, already clipped to the window's content, into the
    /// content of the window at `index` and mark it on screen.
    fn paint_kept(
        &mut self,
        index: usize,
        id: WindowId,
        painted: &mut Region,
        paint: impl FnOnce(&mut Surface, &[Rect]),
    ) -> bool {
        if painted.is_empty() {
            return true;
        }
        let Some(window) = self.windows.get_mut(index) else {
            return false;
        };
        let Some(content) = window.content_mut() else {
            return false;
        };
        paint(content, painted.rects());
        for local in painted.rects() {
            window.content_changed(*local);
        }
        let client = window.client_rect();
        painted.translate(client.left(), client.top());
        painted.clip(client);
        self.mark_layer_region(id, painted);
        true
    }

    /// Raise a window to the top of the z-order; its bounds are marked
    /// dirty. Raising a window whose family already holds the front marks no
    /// damage and still returns `true` (only an unknown `id` returns
    /// `false`).
    ///
    /// A window and its transients ([`add_transient_window`]) rise together
    /// and keep their order, so raising either the owner or its menu brings
    /// the pair, and neither can be left stranded under a window that was
    /// raised between them.
    ///
    /// [`add_transient_window`]: Self::add_transient_window
    pub fn raise(&mut self, id: WindowId) -> bool {
        if self.index_of(id).is_none() {
            return false;
        }
        self.restack_family(self.family_root(id), StackTarget::Front);
        // An attached window keeps its place in front of what it is attached to.
        if self
            .window(id)
            .is_some_and(|window| window.is_floating() && !window.is_attached())
        {
            self.front_of_family(id);
        }
        true
    }

    /// Bring transient `id` above every other member of its family — what a
    /// press on one of two overlapping palettes asks for — marking where it
    /// and the members it crossed overlap.
    fn front_of_family(&mut self, id: WindowId) {
        let Some(at) = self.index_of(id) else {
            return;
        };
        let Some(front) = self.windows[at]
            .parent()
            .and_then(|root| self.family_front_index(root))
        else {
            return;
        };
        if at >= front {
            return;
        }
        let reach = self.shadow.reach();
        let crossed: Vec<Rect> = self.windows[at + 1..=front]
            .iter()
            .filter(|window| window.is_visible())
            .map(|window| window.footprint(reach))
            .collect();
        let window = self.windows.remove(at);
        let bounds = window.footprint(reach);
        self.windows.insert(front, window);
        self.stack_changed();
        for over in crossed {
            self.mark_from(bounds.intersection(&over), at);
        }
    }

    /// Send a window to the bottom of the z-order (put-to-back), keeping it
    /// visible; its bounds are marked dirty so whatever it was covering
    /// recomposites. Returns `false` for an unknown id.
    ///
    /// The family goes as a unit, exactly as [`raise`](Self::raise) brings
    /// it: a window sent to the back takes the menu it owns with it, rather
    /// than leaving it floating over windows it does not belong to.
    pub fn lower(&mut self, id: WindowId) -> bool {
        if self.index_of(id).is_none() {
            return false;
        }
        self.restack_family(self.family_root(id), StackTarget::Back);
        true
    }

    /// Place `id`'s family directly behind or in front of `anchor`'s,
    /// marking what the move changed: an owner's arrangement of its own
    /// windows, and a desktop layer surface's "above the applications, below
    /// the icon bar", which neither [`raise`](Self::raise) nor
    /// [`lower`](Self::lower) can express. A menu or tooltip opening later
    /// still raises over it.
    ///
    /// Returns `false` for an unknown `id` or `anchor`, or when `anchor`
    /// belongs to `id`'s own family: a family cannot be stacked against its
    /// own member, and picking some nearby slot instead would be a guess.
    pub fn stack_against(&mut self, id: WindowId, anchor: WindowId, place: StackPlace) -> bool {
        if self.index_of(id).is_none() || self.index_of(anchor).is_none() {
            return false;
        }
        let root = self.family_root(id);
        if self.family_root(anchor) == root {
            return false;
        }
        self.restack_family(root, StackTarget::against(anchor, place));
        true
    }

    /// The visible windows [`stack_against`](Self::stack_against) would newly
    /// put `id`'s family in front of: each now above the family's own window
    /// that the restack would leave below the family. `None` where
    /// `stack_against` would refuse.
    #[must_use]
    pub fn lifted_over(
        &self,
        id: WindowId,
        anchor: WindowId,
        place: StackPlace,
    ) -> Option<impl Iterator<Item = WindowId> + '_> {
        self.index_of(anchor)?;
        let root = self.family_root(id);
        let root_at = self.index_of(root)?;
        let first = self.destination_index(
            root,
            self.transients(root),
            StackTarget::against(anchor, place),
        )?;
        let mut members = 0usize;
        Some(
            self.windows
                .iter()
                .enumerate()
                .filter_map(move |(at, window)| {
                    if window.family_root() == root {
                        members += 1;
                        return None;
                    }
                    // Where it stands once the family is lifted out of the stack.
                    let after = at.saturating_sub(members);
                    (window.is_visible() && at > root_at && after < first).then_some(window.id())
                }),
        )
    }

    /// Every window, back to front, with the
    /// [`stack_generation`](Self::stack_generation) at which its family was
    /// last put somewhere in the stack.
    #[must_use]
    pub fn stacking(&self) -> impl DoubleEndedIterator<Item = (WindowId, u64)> + '_ {
        self.windows
            .iter()
            .map(|window| (window.id(), window.restacked()))
    }

    /// Moves on whenever a window joins or leaves the stack or the stack's
    /// order changes, so a reader holding an earlier value knows to look
    /// again.
    #[must_use]
    pub const fn stack_generation(&self) -> u64 {
        self.stack_generation
    }

    /// The stack's order or membership changed: its new generation.
    const fn stack_changed(&mut self) -> u64 {
        self.stack_generation = self.stack_generation.wrapping_add(1);
        self.stack_generation
    }

    /// Every visible window's outer rectangle, back-to-front — the desktop
    /// as a surface placed in a layer sees it.
    ///
    /// Rectangles and order only: no identity, no title, no owner, no
    /// pixels. Everything it reports is already drawn on the screen, so it
    /// tells a reader nothing the desktop does not already show. Windows
    /// belonging to `exclude`'s own family are left out, since a layer
    /// surface is not terrain for itself.
    pub fn terrain(&self, exclude: WindowId) -> impl Iterator<Item = Rect> + '_ {
        let excluded = self.family_root(exclude);
        self.windows
            .iter()
            .filter(move |window| window.is_visible() && window.family_root() != excluded)
            .map(Window::bounds)
    }

    /// The window every restack moves as one with `id`: the window it is a
    /// transient of, or `id` itself when it owns its place in the stack.
    fn family_root(&self, id: WindowId) -> WindowId {
        self.window(id).map_or(id, Window::family_root)
    }

    /// The window of `id`'s family a raised family gives the keyboard to: the
    /// top-most transient its owner has open that hangs from it, or `id`'s own
    /// family root when it has none. `None` for a window this compositor does
    /// not know.
    ///
    /// Anything choosing a window to *focus* must ask for it rather than focus
    /// the owner: a sheet or menu its owner opened sits above that owner, so
    /// focusing the owner would put the keyboard behind a surface the user can
    /// see and the owner cannot dismiss. A floating tool window is passed
    /// over: it takes the keyboard only when it is pressed.
    #[must_use]
    pub fn family_front(&self, id: WindowId) -> Option<WindowId> {
        let root = self.family_root(id);
        self.index_of(root)?;
        Some(
            self.windows
                .iter()
                .rev()
                .find(|window| window.parent() == Some(root) && !window.is_floating())
                .map_or(root, Window::id),
        )
    }

    /// How many windows `id` owns as transients.
    ///
    /// A transient owns none: a transient of a transient — a window attached
    /// to another — joins its owner's family, so every family is one level
    /// deep and this stacking rule is never applied twice.
    fn transients(&self, id: WindowId) -> usize {
        self.windows
            .iter()
            .filter(|window| window.parent() == Some(id))
            .count()
    }

    /// Move `root`'s family to one end of the z-order, owner first, and mark
    /// what the move changed. Reports whether anything actually moved.
    ///
    /// A family already sitting at that end is left completely alone — no
    /// restack, no damage, no dropped backdrop, and not so much as an
    /// allocation. That is the common case, not a rare one: an owner and its
    /// menu spend their whole life at the front, and re-deriving an
    /// arrangement that already holds must not cost a window's worth of blur
    /// to be told nothing changed.
    ///
    /// **A move marks where the family and the windows it crossed overlap,
    /// and nothing else.** Reordering two windows that do not overlap changes
    /// no pixel: nothing is drawn differently, and no frost sees a different
    /// backdrop. What overlaps is what each draws, so a shadow counts: two
    /// windows whose rectangles never meet still trade places under the
    /// shadow one casts on the other. Marking the whole family instead would drop the owner's own
    /// retained frost every time — a menu opening on a window with anything at
    /// all above it would re-blur the entire window, which is the expensive
    /// case, not the rare one, because the taskbar sits above app windows.
    fn restack_family(&mut self, root: WindowId, target: StackTarget) -> bool {
        let Some(root_at) = self.index_of(root) else {
            return false;
        };
        let owned = self.transients(root);
        let Some(first) = self.destination_index(root, owned, target) else {
            return false;
        };
        if root_at == first && self.family_is_placed(root, first, owned) {
            return false;
        }
        // The lowest window the move disturbs: everything below it sees the
        // same stack it always did, so its retained backdrop still holds.
        let low = root_at.min(first);
        let mut order = Vec::with_capacity(owned.saturating_add(1));
        order.push(root);
        order.extend(
            self.windows
                .iter()
                .filter(|window| window.parent() == Some(root))
                .map(Window::id),
        );
        let crossed = self.crossed_footprints(&order, first);
        let mut taken = Vec::with_capacity(order.len());
        // Top-down, so each removal leaves the indices below it untouched.
        for id in order.iter().rev() {
            if let Some(index) = self.index_of(*id) {
                taken.push(self.windows.remove(index));
            }
        }
        let reach = self.shadow.reach();
        let generation = self.stack_changed();
        let mut moved = Vec::with_capacity(taken.len());
        for (offset, mut window) in taken.into_iter().rev().enumerate() {
            moved.push(window.footprint(reach));
            if window.id() == root {
                window.set_restacked(generation);
            }
            let at = first.saturating_add(offset).min(self.windows.len());
            self.windows.insert(at, window);
        }
        // Restacked first: a window's own frosted backdrop is a function of
        // its place in the stack, and marking is what drops it.
        for bounds in moved {
            for over in &crossed {
                self.mark_from(bounds.intersection(over), low);
            }
        }
        true
    }

    /// Where `root`'s family lands, as an index into the array with the
    /// family's own windows already removed — which is what the insertion
    /// loop indexes and what [`family_is_placed`](Self::family_is_placed)
    /// probes, since a family already sitting contiguously at `k` has no
    /// member below `k` to shift it.
    ///
    /// `None` only for a [`StackTarget::Below`] or [`StackTarget::Above`]
    /// naming a window this compositor does not know, or one inside the
    /// moving family itself —
    /// a family cannot be stacked below its own member, and answering with
    /// some nearby index would be a guess.
    fn destination_index(
        &self,
        root: WindowId,
        owned: usize,
        target: StackTarget,
    ) -> Option<usize> {
        match target {
            StackTarget::Front => Some(self.windows.len().saturating_sub(owned.saturating_add(1))),
            StackTarget::Back => Some(0),
            StackTarget::Below(anchor) | StackTarget::Above(anchor) => {
                let anchor_root = self.family_root(anchor);
                if anchor_root == root {
                    return None;
                }
                let at = match target {
                    StackTarget::Above(_) => {
                        self.family_front_index(anchor_root)?.saturating_add(1)
                    }
                    _ => self.index_of(anchor_root)?,
                };
                // Members of the moving family that currently sit below the
                // slot vacate theirs, so the slot slides down by exactly that
                // many.
                let vacated = self
                    .windows
                    .iter()
                    .take(at)
                    .filter(|window| window.family_root() == root)
                    .count();
                Some(at.saturating_sub(vacated))
            }
        }
    }

    /// The footprint of every window `family` swaps places with when it lands
    /// at post-removal index `first` — the only windows the move can put on the
    /// other side of it.
    ///
    /// A window that was below every family member and stays below it, or
    /// above every member and stays above, sees exactly the stack it always
    /// did and keeps its retained backdrop. Everything else crossed the
    /// family, including anything that was interleaved between its members
    /// and so was above one and below another. An invisible window
    /// contributes no pixel to any composite, so crossing one changes
    /// nothing.
    fn crossed_footprints(&self, family: &[WindowId], first: usize) -> Vec<Rect> {
        let reach = self.shadow.reach();
        let indices = family.iter().filter_map(|id| self.index_of(*id));
        let (lowest, highest) = indices.fold((usize::MAX, 0), |(low, high), at| {
            (low.min(at), high.max(at))
        });
        let mut below_family = 0usize;
        self.windows
            .iter()
            .enumerate()
            .filter(|(at, window)| {
                let mine = family.contains(&window.id());
                // Post-removal index of this window: its own index less the
                // family members below it.
                let after = at.saturating_sub(below_family);
                if mine {
                    below_family += 1;
                    return false;
                }
                if !window.is_visible() {
                    return false;
                }
                let was_below = *at < lowest;
                let was_above = *at > highest;
                let ends_below = after < first;
                !((was_below && ends_below) || (was_above && !ends_below))
            })
            .map(|(_, window)| window.footprint(reach))
            .collect()
    }

    /// Whether `root`'s family already occupies the stack from `first`
    /// upwards: the owner there, and each of the `owned` windows above it one
    /// of its transients.
    ///
    /// Their order among themselves is not examined, because it cannot be
    /// wrong: a restack preserves it, so any arrangement of a family's own
    /// transients above their owner is the one a restack would produce.
    fn family_is_placed(&self, root: WindowId, first: usize, owned: usize) -> bool {
        self.windows.get(first).map(Window::id) == Some(root)
            && self
                .windows
                .get(first.saturating_add(1)..first.saturating_add(1).saturating_add(owned))
                .is_some_and(|above| above.iter().all(|w| w.parent() == Some(root)))
    }

    /// Toggle the decorated, resizable window named by `id` between restored
    /// and maximized, sizing it to `work_area` on maximize and back to its
    /// pre-maximize geometry on restore. Returns the new size state and the
    /// resulting client rectangle (so the session can tell the app its new
    /// content size), or `None` for an unknown, undecorated, or non-resizable
    /// window, or a resize that failed closed. The union of the old and new
    /// outer bounds is marked dirty.
    pub fn toggle_window_size(
        &mut self,
        id: WindowId,
        work_area: Rect,
    ) -> Option<(tairix_controls::WindowSizeState, Rect)> {
        let screen = self.screen_rect();
        let reach = self.shadow.reach();
        self.mutate_frame(id, |window, scale, theme, damage| {
            let before = window.footprint(reach);
            let result = window.toggle_size(screen, work_area, scale, theme);
            if result.is_some() {
                damage.add(before);
                damage.add(window.footprint(reach));
            }
            result
        })
        .flatten()
    }

    /// Put the decorated, resizable window named by `id` into `state`,
    /// sizing it to the whole scan-out for fullscreen and to `work_area`
    /// for maximize. Returns the new size state and the resulting client
    /// rectangle (so the session can tell the app its new content size),
    /// or `None` for an unknown, undecorated, or non-resizable window, a
    /// state already in force, or a resize that failed closed. The union
    /// of the old and new outer bounds is marked dirty.
    ///
    /// A window entering fullscreen is raised: nothing may be over it, or
    /// it is not exclusive and cannot be promoted to one layer. Leaving
    /// does not lower it — it still holds the focus the user gave it.
    pub fn set_window_size_state(
        &mut self,
        id: WindowId,
        state: tairix_controls::WindowSizeState,
        work_area: Rect,
    ) -> Option<(tairix_controls::WindowSizeState, Rect)> {
        let screen = self.screen_rect();
        let reach = self.shadow.reach();
        let applied = self
            .mutate_frame(id, |window, scale, theme, damage| {
                let before = window.footprint(reach);
                let result = window.set_size_state(state, screen, work_area, scale, theme);
                if result.is_some() {
                    damage.add(before);
                    damage.add(window.footprint(reach));
                }
                result
            })
            .flatten()?;
        if applied.0.is_fullscreen() {
            self.raise(id);
        }
        Some(applied)
    }

    /// Advance every shadow easing between its levels to `now_ns`, marking the
    /// strips each one that changed darkens.
    pub fn step_elevations(&mut self, now_ns: u64) {
        let duration = self
            .theme
            .motion()
            .duration(MotionInteraction::WindowActivate);
        let reach = self.shadow.reach();
        for index in 0..self.windows.len() {
            let Some(window) = self.windows.get_mut(index) else {
                break;
            };
            if window.step_shadow(now_ns, duration) {
                let id = window.id();
                let strips = window.shadow_strips(reach);
                for strip in strips.into_iter().filter(|strip| !strip.is_empty()) {
                    self.mark_layer(id, strip);
                }
            }
        }
    }

    /// Nanoseconds until a shadow easing between its levels owes its next
    /// step, or `None` while every one stands still.
    #[must_use]
    pub fn next_elevation_frame_in(&self, now_ns: u64) -> Option<u64> {
        self.windows
            .iter()
            .filter_map(|window| window.shadow_frame_in(now_ns, self.refresh_rate))
            .min()
    }

    /// Take the maximized window named by `id` out of maximization where it
    /// stands, answering its client rectangle, or `None`, changing nothing,
    /// for a window that is not maximized.
    ///
    /// The first step of moving or resizing a maximized window. It begins
    /// casting a shadow and its size toggle offers Maximize again, so its
    /// footprint and furniture repaint.
    pub fn unmaximize_in_place(&mut self, id: WindowId) -> Option<Rect> {
        let reach = self.shadow.reach();
        self.mutate_frame(id, |window, _, _, damage| {
            if !window.unmaximize_in_place() {
                return None;
            }
            damage.add(window.footprint(reach));
            Some(window.client_rect())
        })
        .flatten()
    }

    /// Put the window `placement` names back exactly as it recorded: its size
    /// state, its rectangle to restore to, and its outer rectangle. Answers
    /// whether it is there; an unknown window, or a geometry that fails
    /// closed, changes nothing.
    pub fn reinstate_placement(&mut self, placement: &Placement) -> bool {
        let reach = self.shadow.reach();
        self.mutate_frame(placement.id(), |window, scale, theme, damage| {
            let before = (window.footprint(reach), window.size_state());
            if !window.reinstate(placement, scale, theme) {
                return false;
            }
            if (window.footprint(reach), window.size_state()) != before {
                damage.add(before.0);
                damage.add(window.footprint(reach));
            }
            true
        })
        .unwrap_or(false)
    }

    /// Fit every top-level window to the screen as it now is
    /// ([`set_desktop_size`](Self::set_desktop_size), a mode change): a
    /// fullscreen window covers it, a maximized one fills `work_area`, and a
    /// restored one is brought inside `work_area` so none is left out of
    /// reach. Answers each window whose client size changed, with its size
    /// state and new client rectangle, for the embedder to tell its
    /// application. A transient is placed by its application and keeps its
    /// size; it is only moved back within reach.
    pub fn refit_windows(
        &mut self,
        work_area: Rect,
    ) -> Vec<(WindowId, tairix_controls::WindowSizeState, Rect)> {
        let screen = self.screen_rect();
        let reach = self.shadow.reach();
        let ids: Vec<WindowId> = self.windows.iter().map(Window::id).collect();
        let mut resized = Vec::new();
        for id in ids {
            let refit = self
                .mutate_frame(id, |window, scale, theme, damage| {
                    let before = window.footprint(reach);
                    let refit = window.refit(screen, work_area, scale, theme);
                    let after = window.footprint(reach);
                    if after != before {
                        damage.add(before);
                        damage.add(after);
                    }
                    refit
                })
                .flatten();
            if let Some((state, client)) = refit {
                resized.push((id, state, client));
            }
        }
        resized
    }

    /// Where every window sits now, for
    /// [`restore_placements`](Self::restore_placements) to put back.
    #[must_use]
    pub fn placements(&self) -> Vec<Placement> {
        self.windows.iter().map(Window::placement).collect()
    }

    /// Put back where `before` says each window a change of desktop size
    /// moved and nothing has moved since — each still where `after` says the
    /// change left it — and fit it to `work_area`. A window the user moved or
    /// resized meanwhile, or one opened since, stays where it is. Answers
    /// each window whose client size changed, as
    /// [`refit_windows`](Self::refit_windows) does.
    pub fn restore_placements(
        &mut self,
        before: &[Placement],
        after: &[Placement],
        work_area: Rect,
    ) -> Vec<(WindowId, tairix_controls::WindowSizeState, Rect)> {
        let screen = self.screen_rect();
        let reach = self.shadow.reach();
        let mut resized = Vec::new();
        for was in before {
            let Some(left) = after.iter().find(|placed| placed.id() == was.id()) else {
                continue;
            };
            if left == was {
                continue;
            }
            let restored = self
                .mutate_frame(was.id(), |window, scale, theme, damage| {
                    if !window.placement().rests_as(left) {
                        return None;
                    }
                    let before = window.footprint(reach);
                    let client = window.client_rect();
                    let _ = window.restore_placement(was, scale, theme);
                    let _ = window.refit(screen, work_area, scale, theme);
                    let after = window.footprint(reach);
                    if after != before {
                        damage.add(before);
                        damage.add(after);
                    }
                    let now = window.client_rect();
                    ((now.width, now.height) != (client.width, client.height))
                        .then_some((window.size_state(), now))
                })
                .flatten();
            if let Some((state, client)) = restored {
                resized.push((was.id(), state, client));
            }
        }
        resized
    }

    /// Bring the window named by `id` inside the size range its application
    /// last declared ([`set_window_client_size_range`](Self::set_window_client_size_range)),
    /// maximizing against `work_area` where it is maximized.
    ///
    /// Returns its size state and new client rectangle where it had to
    /// change size, so the session can tell the app; `None` where it already
    /// fit, is unknown, or is not bound by a range. The union of the old and
    /// new outer bounds is marked dirty.
    pub fn hold_window_in_size_range(
        &mut self,
        id: WindowId,
        work_area: Rect,
    ) -> Option<(tairix_controls::WindowSizeState, Rect)> {
        let reach = self.shadow.reach();
        self.mutate_frame(id, |window, scale, theme, damage| {
            let before = window.footprint(reach);
            let client = window.hold_in_size_range(work_area, scale, theme)?;
            damage.add(before);
            damage.add(window.footprint(reach));
            Some((window.size_state(), client))
        })
        .flatten()
    }

    /// The front-most window that covers the whole scan-out opaquely as a
    /// fullscreen surface, or `None` when the scene is an ordinary one.
    ///
    /// Everything behind such a window is invisible by construction, so
    /// the scene *is* that one surface: the hardware encode emits it as
    /// the single layer, with neither the background fill nor any window
    /// under it, which is where exclusive fullscreen's tear-free flip
    /// comes from. The software path needs nothing here — an opaque run
    /// covering a row already skips every layer below it, and a second
    /// occlusion mechanism beside that one is forbidden.
    ///
    /// Every condition is read from the compositor's own state, never
    /// claimed by the client: visible, fullscreen, exactly the scan-out
    /// rectangle, wholly opaque, cut to no shape, and holding presented
    /// pixels for all of it.
    ///
    /// That last one is what makes dropping the background sound. A
    /// window is resized before its app presents at the new extent, and
    /// until it does, the margin samples transparent — harmless composited
    /// over the desktop, but promoted with nothing beneath it would show
    /// whatever the scan-out last held. So the promotion waits for the
    /// frame that genuinely covers.
    fn fullscreen_cover(&self) -> Option<&Window> {
        let window = self
            .windows
            .iter()
            .rev()
            .find(|window| window.is_visible())?;
        let bounds = window.bounds();
        let covered = window.content().is_some_and(|content| {
            content.width() >= bounds.width && content.height() >= bounds.height
        });
        (window.size_state().is_fullscreen()
            && bounds == self.screen_rect()
            && window.opacity() == u8::MAX
            && window.shape().is_none()
            && covered)
            .then_some(window)
    }

    /// Remove a window; its last bounds are marked dirty.
    ///
    /// Its retained furniture and its content pixels both go with it,
    /// wiped rather than merely dropped: a closed window's rendered title
    /// and its last frame are user data and must not sit in reusable heap
    /// waiting for something else to overwrite them.
    pub fn remove(&mut self, id: WindowId) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        let mut window = self.windows.remove(index);
        self.stack_changed();
        self.forget_direct(id);
        self.chrome.invalidate(&id);
        self.frost.invalidate(&id);
        self.pending_redraws.retain(|pending| *pending != id);
        // A transient outliving its owner stands on its own: the window engine
        // tears a window's popups down with it, and until each arrives the
        // link must not name a window that has gone.
        for other in &mut self.windows {
            if other.parent() == Some(id) {
                other.set_parent(None);
            } else if other
                .attachment()
                .is_some_and(|attachment| attachment.to == id)
            {
                other.set_attachment(None);
            }
        }
        window.release_content();
        // The windows that were above the removed one start at its index now,
        // and they are the only ones whose backdrop lost anything.
        self.mark_from(window.footprint(self.shadow.reach()), index);
        true
    }

    /// Number of windows in the stack.
    #[must_use]
    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// Set the pointer-cursor hint for the window named by `id` — the
    /// [`CursorKind`](tairix_theme::CursorKind) shown while the pointer rests
    /// over the window, or none
    /// (`crate::select`). Returns `false` for an unknown id.
    ///
    /// The hint is window state, not pixels: changing it does not redraw
    /// the window (the cursor is the separate top overlay), so no damage
    /// is marked. The displayed pointer updates when the selection policy
    /// next runs over this window.
    pub fn set_window_cursor(&mut self, id: WindowId, hint: CursorHint) -> bool {
        let Some(window) = self.windows.iter_mut().find(|w| w.id() == id) else {
            return false;
        };
        window.set_cursor_hint(hint);
        true
    }

    /// The pointer-cursor hint of the window named by `id`, or `None` for
    /// an unknown id.
    #[must_use]
    pub fn window_cursor(&self, id: WindowId) -> Option<CursorHint> {
        self.window(id).map(Window::cursor_hint)
    }

    /// Have the window named by `id` read the keyboard raw (`raw`) or as
    /// text. Returns `false` for an unknown id.
    pub fn set_window_raw_keys(&mut self, id: WindowId, raw: bool) -> bool {
        let Some(window) = self.windows.iter_mut().find(|w| w.id() == id) else {
            return false;
        };
        window.set_raw_keys(raw);
        true
    }

    /// Give decorated window `id` the scroll bars `bars` declares, or take
    /// its away where it declares neither axis; bars beside the client widen
    /// its frame. `None` for an unknown or undecorated window, whose frame has
    /// nowhere to hold them.
    pub fn declare_scroll_bars(&mut self, id: WindowId, bars: &ScrollBars) -> Option<Reframed> {
        if let Some(restated) = self.restate_bars_in_place(id, bars) {
            return Some(restated);
        }
        self.reframe(id, |window, scale, theme| {
            let client = window.client_size();
            let viewport = match (
                window.viewport().cloned(),
                bars.vertical.or(bars.horizontal),
            ) {
                (_, None) => None,
                (Some(mut viewport), Some(_)) => {
                    viewport.restate(bars, client);
                    Some(viewport)
                }
                (None, Some(_)) => Some(RootViewport::new(bars, client, (scale, theme))),
            };
            window.set_viewport(viewport, scale, theme)
        })
    }

    /// Restate window `id`'s bars where the restatement leaves them standing
    /// as they stood — the offsets a scroll moved — repainting the bars alone
    /// rather than the window and its furniture: `None` when the bars move,
    /// come or go, which re-frames the window.
    fn restate_bars_in_place(&mut self, id: WindowId, bars: &ScrollBars) -> Option<Reframed> {
        bars.vertical.or(bars.horizontal)?;
        let mut damage = Region::new();
        {
            let window = self.windows.iter_mut().find(|w| w.id() == id)?;
            window.declared_resizable()?;
            let client = window.client_rect();
            let size = window.client_size();
            let bounds = window.bounds();
            let viewport = window.viewport_mut()?;
            let stood = viewport.layout(client);
            let mut restated = viewport.clone();
            restated.restate(bars, size);
            if restated.beside() != viewport.beside() || restated.layout(client) != stood {
                return None;
            }
            if restated == *viewport {
                return Some(Reframed::Framed);
            }
            *viewport = restated;
            for rect in [stood.vertical, stood.horizontal, stood.corner]
                .into_iter()
                .flatten()
            {
                damage.add(rect);
            }
            window.bars_changed();
            damage.clip(bounds);
        }
        self.mark_layer_region(id, &damage);
        Some(Reframed::Framed)
    }

    /// Tell decorated window `id`'s frame what its application supports:
    /// a command it does not is disabled in its slot, and a frame with no
    /// title band is its rim alone. `None` for an unknown or undecorated
    /// window.
    pub fn declare_furniture(
        &mut self,
        id: WindowId,
        furniture: WindowFurniture,
    ) -> Option<Reframed> {
        self.reframe(id, |window, scale, theme| {
            window.declare_furniture(furniture, scale, theme)
        })
    }

    /// Run `change` over decorated window `id`'s frame, which reports
    /// whether it changed: a restored window's client keeps its size while
    /// its frame grows or shrinks around it, and a maximized one keeps the
    /// place it fills, its client resized instead.
    fn reframe(
        &mut self,
        id: WindowId,
        change: impl FnOnce(&mut Window, Scale, &Theme) -> bool,
    ) -> Option<Reframed> {
        let scale = self.scale;
        let reach = self.shadow.reach();
        let (before, after, reframed) = {
            let Self { theme, windows, .. } = self;
            let window = windows.iter_mut().find(|w| w.id() == id)?;
            window.declared_resizable()?;
            let before = window.footprint(reach);
            let outer = window.bounds();
            if !change(window, scale, theme) {
                return Some(Reframed::Framed);
            }
            let reframed = if window.size_state() != tairix_controls::WindowSizeState::Restored
                && window.resize_to_outer(outer, scale, theme)
            {
                Reframed::Resized(window.client_rect())
            } else {
                Reframed::Framed
            };
            (before, window.footprint(reach), reframed)
        };
        self.chrome.invalidate(&id);
        self.mark_layer(id, before);
        self.mark_layer(id, after);
        self.follow_attachments();
        Some(reframed)
    }

    /// What of window `id`'s scroll bars the screen `point` falls on, or
    /// `None` when it has none. A point on a bar or their junction never
    /// reads as client.
    #[must_use]
    pub fn scroll_bar_hit(&self, id: WindowId, point: Point) -> Option<FurnitureHit> {
        let window = self.window(id)?;
        let viewport = window.viewport()?;
        Some(viewport.hit(window.client_rect(), point, self.scale, &self.theme))
    }

    /// Feed pointer `event` to window `id`'s scroll bars, which are drawn
    /// again where it changed how they look: what it asks of the window's
    /// owner, if anything.
    pub fn scroll_bar_pointer(
        &mut self,
        id: WindowId,
        event: &InputEvent,
    ) -> Option<(ScrollAxis, ScrollRequest)> {
        self.change_bars(id, |viewport, client, looks, damage| {
            viewport.on_pointer(client, event, looks, damage)
        })
        .flatten()
    }

    /// Wheel `dx`/`dy` scroll units over window `id`, its bars each taking
    /// their own axis: what that asks of its owner, up and down then across.
    pub fn scroll_bar_wheel(
        &mut self,
        id: WindowId,
        dx: i32,
        dy: i32,
    ) -> [Option<ScrollRequest>; 2] {
        self.change_bars(id, |viewport, client, (scale, _), damage| {
            viewport.wheel(client, (dx, dy), scale, damage)
        })
        .unwrap_or_default()
    }

    /// When a press held on any window's scroll bar next steps, as a
    /// monotonic instant, if one would: the one deadline an embedder folds
    /// into its wait.
    pub fn scroll_bar_deadline(&mut self, now_ns: u64) -> Option<u64> {
        self.windows
            .iter_mut()
            .filter_map(|window| window.viewport_held()?.repeat_deadline(now_ns))
            .min()
    }

    /// Every press held on a scroll bar stepped once where it is due at
    /// `now_ns`: the window, and what the step asks of its owner.
    pub fn scroll_bar_repeat(
        &mut self,
        now_ns: u64,
    ) -> Option<(WindowId, ScrollAxis, ScrollRequest)> {
        let held = self
            .windows
            .iter()
            .find(|window| window.viewport().is_some_and(RootViewport::held))
            .map(Window::id)?;
        self.change_bars(held, |viewport, client, looks, damage| {
            viewport.repeat(now_ns, client, looks, damage)
        })
        .flatten()
        .map(|(axis, request)| (held, axis, request))
    }

    /// End any press window `id`'s scroll bars hold, as for a gesture taken
    /// from it.
    pub fn let_go_scroll_bars(&mut self, id: WindowId) {
        let _ = self.change_bars(id, |viewport, client, _, damage| {
            viewport.let_go(client, damage);
        });
    }

    /// Run `change` over window `id`'s scroll bars, laid out against its
    /// client, marking what it reports changed: `None` for a window with
    /// none.
    fn change_bars<T>(
        &mut self,
        id: WindowId,
        change: impl FnOnce(&mut RootViewport, Rect, (Scale, &Theme), &mut Region) -> T,
    ) -> Option<T> {
        let scale = self.scale;
        let mut damage = Region::new();
        let (out, rebanded) = {
            let Self { theme, windows, .. } = self;
            let window = windows.iter_mut().find(|w| w.id() == id)?;
            let client = window.client_rect();
            let bounds = window.bounds();
            let viewport = window.viewport_mut()?;
            let beside = viewport.beside();
            let out = change(viewport, client, (scale, theme), &mut damage);
            let rebanded = viewport.beside() != beside;
            if !damage.is_empty() {
                window.bars_changed();
            }
            damage.clip(bounds);
            (out, rebanded)
        };
        self.mark_layer_region(id, &damage);
        if rebanded {
            self.reband(id);
        }
        Some(out)
    }

    /// Lay window `id`'s frame band out again for bars that now stand
    /// elsewhere, owing its owner the client a filled place left it.
    fn reband(&mut self, id: WindowId) {
        let reframed = self.reframe(id, |window, scale, theme| {
            window.refresh_band(scale, theme);
            true
        });
        let Some(Reframed::Resized(client)) = reframed else {
            return;
        };
        let Some(state) = self.window(id).map(Window::size_state) else {
            return;
        };
        self.rebanded.retain(|&(owed, _, _)| owed != id);
        self.rebanded.push((id, state, client));
    }

    /// Decorate the window named by `id` with the window-manager-owned frame
    /// `frame` (title bar, borders, resize edges). Returns `false` for an
    /// unknown id.
    ///
    /// The frame band is reserved *around* the client at the active
    /// scale/theme, so the window's outer [`bounds`](Window::bounds) grow to
    /// hold the decoration and its content surface is presented inset at the
    /// [`client_rect`](Window::client_rect); the client never overlaps the
    /// furniture. The union of the old and new outer bounds is marked dirty.
    pub fn set_window_frame(&mut self, id: WindowId, frame: WindowFrame) -> bool {
        let reach = self.shadow.reach();
        self.mutate_frame(id, |window, scale, theme, damage| {
            damage.add(window.footprint(reach));
            window.set_frame(Some(frame), scale, theme);
            damage.add(window.footprint(reach));
        })
        .is_some()
    }

    /// Remove the decoration frame from the window named by `id`, so the window
    /// manager stops reserving and drawing furniture and the window's outer
    /// bounds collapse back to the bare content surface. Returns `false` for an
    /// unknown id. The union of the old and new bounds is marked dirty.
    pub fn clear_window_frame(&mut self, id: WindowId) -> bool {
        let reach = self.shadow.reach();
        self.mutate_frame(id, |window, scale, theme, damage| {
            damage.add(window.footprint(reach));
            window.set_frame(None, scale, theme);
            damage.add(window.footprint(reach));
        })
        .is_some()
    }

    /// The decoration frame of the window named by `id`, or `None` when the id
    /// is unknown or the window is undecorated — which a fullscreen window is.
    #[must_use]
    pub fn window_frame(&self, id: WindowId) -> Option<&WindowFrame> {
        self.window(id).and_then(Window::frame)
    }

    /// Whether the application declared the window named by `id` resizable,
    /// or `None` for an unknown or never-decorated window.
    ///
    /// Distinct from reading [`window_frame`](Self::window_frame): the
    /// declaration outlives the furniture, so this answers the same while
    /// the window is fullscreen and its decoration withdrawn.
    #[must_use]
    pub fn window_declared_resizable(&self, id: WindowId) -> Option<bool> {
        self.window(id).and_then(Window::declared_resizable)
    }

    /// The screen rectangle the application content of the window named by `id`
    /// occupies — the inset client viewport for a decorated window, or the full
    /// bounds for a plain one — or `None` for an unknown id.
    #[must_use]
    pub fn window_client_rect(&self, id: WindowId) -> Option<Rect> {
        self.window(id).map(Window::client_rect)
    }

    /// Each window whose client may have moved since this was last asked, and
    /// the top left of its client area now, back to front: a window that has
    /// not moved costs whoever follows the desktop's geometry nothing.
    pub fn take_client_moves(&mut self) -> impl Iterator<Item = (WindowId, Point)> + '_ {
        self.windows
            .iter_mut()
            .filter_map(|window| Some((window.id(), window.take_client_move()?)))
    }

    /// Bring every window's look in step with `focus`, the window the
    /// [`InputRouter`](crate::InputRouter) gives the keyboard to — `None` for
    /// the desktop:
    ///
    /// - the frame of the window holding the focus is active, and so is a
    ///   palette's while its family is in front; every other frame is
    ///   inactive, so a window opened behind another never wears the look of
    ///   the one being worked in;
    /// - the family holding the focus stands lifted, and every other window's
    ///   shadow rests, each change eased over the theme's window-activation
    ///   timing from the next [`step_elevations`](Self::step_elevations).
    ///
    /// A family is an owner and its transients, so a window keeps its height
    /// while a menu or a dialog of its own holds the keyboard. Only a decorated
    /// window's shadow rests: every other floating surface stands lifted
    /// whatever holds the focus.
    ///
    /// An activation change repaints that frame's furniture bands alone, never
    /// its client, and a shadow is marked only when a step moves it, so
    /// asserting the look already shown costs one walk of the stack.
    pub fn follow_focus(&mut self, focus: Option<WindowId>) {
        let focused = focus.and_then(|id| self.window(id));
        let front = focused.map(|window| window.parent().unwrap_or(window.id()));
        // A family whose attached window holds the keyboard shows its own
        // window as the one in use, as a hosted desktop's pane does.
        let carried = focused
            .filter(|window| window.is_attached())
            .map(Window::family_root);
        for index in 0..self.windows.len() {
            let Some(window) = self.windows.get_mut(index) else {
                break;
            };
            let id = window.id();
            let in_front = Some(window.parent().unwrap_or(id)) == front;
            window.aim_shadow(in_front);
            let palette = window.frame().is_some_and(|frame| {
                matches!(
                    frame.title_bar().commands(),
                    TitleBarCommands::Tool | TitleBarCommands::Pane
                )
            });
            let active = focus == Some(id) || (palette && in_front) || carried == Some(id);
            if window.frame_activation_changes(active) == Some(true)
                && window.set_frame_active(active)
            {
                let bands = window.furniture_bands();
                self.chrome.invalidate(&id);
                for band in bands.into_iter().filter(|band| !band.is_empty()) {
                    self.mark_layer(id, band);
                }
            }
        }
    }

    /// Set the decorated window named by `id`'s title, repainting the title
    /// bar. Returns `false` for an unknown or undecorated window.
    ///
    /// The title is the untrusted string the window channel already carries
    /// (`WindowTitle`); the title bar sanitises and truncates it. Only the top
    /// (title) furniture band is marked dirty — a title edit never touches the
    /// client or the other frame edges. Setting the label the bar already
    /// reads marks no damage and keeps that window's rendered furniture.
    pub fn set_window_title(&mut self, id: WindowId, title: &str) -> bool {
        let Some(frame) = self.window(id).and_then(Window::frame) else {
            return false;
        };
        if frame.title_bar().title() == title {
            // Sanitising is idempotent, so a title equal to the stored one
            // sanitises to it: there is nothing to relabel or re-render.
            return true;
        }
        self.mutate_frame(id, |window, _, _, damage| {
            if !window.set_frame_title(title) {
                return false;
            }
            damage.add(window.title_band());
            true
        })
        .unwrap_or(false)
    }

    /// Give the decorated window named by `id` the owning application's
    /// identity: `identity` is the icon class its title bar reserves a slot
    /// for, and `artwork` is the picture to draw there. Returns `false` for an
    /// unknown or undecorated window.
    ///
    /// `artwork` must already be rasterised at
    /// [`TitleBar::icon_side`](tairix_controls::TitleBar::icon_side) of this
    /// window's laid-out *title band*, which is what
    /// [`window_title_icon_side`](Self::window_title_icon_side) reports;
    /// `None` draws the built-in glyph for `identity`, so an identified window
    /// is never a blank slot. The identity is the embedder's attestation of
    /// who owns the window, never a string the application supplied.
    ///
    /// Only the top (title) furniture band is marked dirty and only this
    /// window's chrome-cache entry is dropped — an identity is no more
    /// expensive than a retitle.
    pub fn set_window_identity(
        &mut self,
        id: WindowId,
        identity: IconKind,
        artwork: Option<Surface>,
    ) -> bool {
        self.mutate_frame(id, |window, _, _, damage| {
            if !window.set_frame_identity(identity, artwork) {
                return false;
            }
            damage.add(window.title_band());
            true
        })
        .unwrap_or(false)
    }

    /// The pixel side the identity icon of the decorated window named by `id`
    /// paints at, or `None` for an unknown or undecorated window.
    ///
    /// This is the size an owner rasterises artwork at before handing it to
    /// [`set_window_identity`](Self::set_window_identity): the frame states it
    /// from the active scale and theme, so a caller never has to reconstruct
    /// that geometry. Every decorated window shares the side — the title band's
    /// height is the theme's, not any one window's — so `id` decides only
    /// *whether* there is an identity slot, never how big it is.
    #[must_use]
    pub fn window_title_icon_side(&self, id: WindowId) -> Option<u32> {
        self.window(id)?.frame()?;
        Some(self.title_identity_icon_side())
    }

    /// The pixel side every decorated window's title-bar identity icon draws
    /// at, at this compositor's scale and theme.
    ///
    /// The side is the theme's, not any one window's, so an embedder can have an
    /// application's artwork decoded before the window that will wear it exists
    /// — which is the difference between a window appearing with its own icon
    /// and appearing with a glyph it replaces a decode later.
    #[must_use]
    pub fn title_identity_icon_side(&self) -> u32 {
        WindowFrame::identity_icon_side(self.scale, &self.theme)
    }

    /// Classify the screen `point` against the decoration frame of the window
    /// named by `id`, or `None` when the id is unknown or the window is
    /// undecorated. This is the outer-frame furniture hit map: the title bar,
    /// the command controls, the resize edges, and the inert rim each classify
    /// distinctly, and the inset client viewport reads as
    /// [`FurniturePart::Client`] — the client can never receive a point the
    /// frame owns.
    #[must_use]
    pub fn frame_hit(&self, id: WindowId, point: Point) -> Option<FurniturePart> {
        let window = self.window(id)?;
        let frame = window.frame()?;
        Some(frame.hit(window.bounds(), self.scale, &self.theme, point))
    }

    /// What the window stack claims the screen `point` for, resolved in one
    /// pass from the topmost window down.
    ///
    /// A resizable frame's grab band straddles its outer edge
    /// ([`GrabReach`](tairix_controls::GrabReach)), so half of it lies
    /// outside the window and has to be reached through the stack rather
    /// than through the window's own rectangle. Asking both questions —
    /// "do your pixels cover this?" and "does your band reach it?" — of each
    /// window in turn is what makes stacking order decide between them: a
    /// front window's band beats a window *behind* it, and no window's band
    /// can take a press from pixels drawn in front of it. Resolving the two
    /// in separate passes gets the second half of that wrong, which leaves a
    /// window's edge dead wherever it overlaps another.
    #[must_use]
    pub fn pointer_target(&self, point: Point) -> Option<PointerTarget> {
        self.windows.iter().rev().find_map(|window| {
            if !window.catches_pointer() {
                return None;
            }
            if window.claims_pointer(point) {
                return Some(PointerTarget::Window(window.id()));
            }
            let FurniturePart::ResizeEdge(edge) =
                window
                    .frame()?
                    .hit(window.bounds(), self.scale, &self.theme, point)
            else {
                return None;
            };
            Some(PointerTarget::ResizeBand(window.id(), edge))
        })
    }

    /// Feed a pointer `event` to the decoration furniture of the window named
    /// by `id`, repainting only what the furniture reported changing, and
    /// return the typed [`TitleBarEvent`] it produced (a completed
    /// command-control click, or a title-bar activation/drag gesture). Returns
    /// `None` for an unknown or undecorated window.
    ///
    /// The window manager owns this furniture, so the event is never delivered
    /// to the client. The furniture reports its own repainted rectangles, so a
    /// hover that enters one command control costs that control — not the band
    /// it sits in, and never the client area — and a sample that merely crosses
    /// the drag region costs nothing at all and keeps the window's rendered
    /// chrome.
    pub fn frame_pointer(&mut self, id: WindowId, event: &InputEvent) -> Option<TitleBarEvent> {
        self.mutate_frame(id, |window, scale, theme, damage| {
            window.on_frame_pointer(event, scale, theme, damage)
        })
        .flatten()
    }

    /// Tell the decoration furniture of the window named by `id` that the
    /// pointer has left it, repainting only the control that was lit. Returns
    /// `false` for an unknown window (an undecorated one has no furniture to
    /// tell and reports `true`, having nothing to do).
    ///
    /// The counterpart of [`frame_pointer`](Self::frame_pointer) for the end of
    /// a hover that no pointer sample marks: the pointer is still inside the
    /// frame's own rectangle when a window is raised over it, so the hover has
    /// to be ended by the party that can see the stack rather than by
    /// re-testing a position that has not changed.
    pub fn frame_pointer_left(&mut self, id: WindowId) -> bool {
        self.mutate_frame(id, |window, scale, theme, damage| {
            window.on_frame_pointer_left(scale, theme, damage);
        })
        .is_some()
    }

    /// Feed a key `key` to the decoration furniture of the window named by
    /// `id` (the title bar's command controls), repainting only what the
    /// furniture reported changing, and return the typed [`TitleBarEvent`] it
    /// produced. Returns `None` for an unknown or undecorated window.
    pub fn frame_key(&mut self, id: WindowId, key: Key) -> Option<TitleBarEvent> {
        self.mutate_frame(id, |window, scale, theme, damage| {
            window.on_frame_key(key, scale, theme, damage)
        })
        .flatten()
    }

    /// Adopt the client-extent range the application owning `id` declared
    /// when it created its window, in physical pixels; either half `(0, 0)`
    /// declares none. Returns `false` for an unknown id (fail closed).
    ///
    /// It bounds what a *user* may drag the window to
    /// ([`window_resize_bounds`](Self::window_resize_bounds)), not what the
    /// application may ask for itself: an application sizing its own window
    /// is choosing that size, and one already outside the range is left
    /// where it is. Bringing a window inside a range its application
    /// *restated* is [`hold_window_in_size_range`](Self::hold_window_in_size_range),
    /// which the session applies.
    pub fn set_window_client_size_range(
        &mut self,
        id: WindowId,
        min: (u32, u32),
        max: (u32, u32),
    ) -> bool {
        let Some(window) = self.windows.iter_mut().find(|w| w.id() == id) else {
            return false;
        };
        window.set_client_size_range(min, max);
        true
    }

    /// The screen rectangle of the move surface of the window named by `id`:
    /// the span of its title band between the two command clusters. `None`
    /// for an unknown or undecorated window.
    ///
    /// This is what a move-grab keeps reachable on screen, so it is the span
    /// the title bar itself lays out rather than a second idea of where a
    /// window may be dragged from.
    #[must_use]
    pub fn window_drag_surface(&self, id: WindowId) -> Option<Rect> {
        self.window(id)?.drag_surface(self.scale, &self.theme)
    }

    /// The outer extents an interactive resize may take the window named by
    /// `id` between, at the active scale and theme — `None` for an unknown
    /// id.
    ///
    /// The floor is the greater of the window furniture's own (the title
    /// bar's commands and a drag surface between them) and the owning
    /// application's declared minimum client extent grown by the band; the
    /// ceiling is the application's declared maximum, where it declared one,
    /// grown by the same band.
    #[must_use]
    pub fn window_resize_bounds(&self, id: WindowId) -> Option<ResizeBounds> {
        let window = self.window(id)?;
        Some(window.resize_bounds(self.scale, &self.theme))
    }

    /// The region an interactive resize of the window named by `id` may be
    /// grabbed in, at the active scale and theme — `None` for an unknown,
    /// undecorated, or non-resizable window.
    ///
    /// A resize band straddles the outer edge, so half of every grab lands
    /// outside the window: this is the region the gesture is armed against,
    /// and arming against the window rectangle instead leaves that outward
    /// half showing a resize cursor over an edge that cannot be dragged.
    #[must_use]
    pub fn window_grab_region(&self, id: WindowId) -> Option<Rect> {
        let window = self.window(id)?;
        window
            .frame()?
            .grab_region(window.bounds(), self.scale, &self.theme)
    }

    /// Resize the window named by `id` so its outer rectangle becomes
    /// `new_outer`: the client size becomes the implied one, and the origin
    /// and decoration follow. Returns `false` for an unknown window or when
    /// the implied client size is empty. The union of the old and new outer
    /// bounds is marked dirty.
    ///
    /// A resize to the geometry the window already has is accepted and
    /// repaints nothing, exactly as a move to the current origin does
    /// ([`move_window`](Self::move_window)). An interactive drag asks for a
    /// rectangle per pointer sample and most samples do not move the grabbed
    /// edge — the pointer wanders along the axis the edge does not follow, or
    /// the drag is already at the window's minimum — so repainting on the
    /// request rather than on the change would re-render a whole window's
    /// furniture for a geometry nobody can see change.
    ///
    /// The client's pixels are not reallocated — that is the client's own
    /// next present. A decorated window fills whatever of the new client
    /// area they do not cover with its plate, so an interactive resize
    /// tracks the pointer as one solid window rather than opening a hole
    /// inside its own frame.
    pub fn resize_window(&mut self, id: WindowId, new_outer: Rect) -> bool {
        self.end_direct(id);
        let reach = self.shadow.reach();
        self.mutate_frame(id, |window, scale, theme, damage| {
            let before = window.footprint(reach);
            if !window.resize_to_outer(new_outer, scale, theme) {
                return false;
            }
            let after = window.footprint(reach);
            if after != before {
                damage.add(before);
                damage.add(after);
            }
            true
        })
        .unwrap_or(false)
    }

    /// Resize the window named by `id` to the new client size `client_w` ×
    /// `client_h`, keeping its origin and repainting the decoration at the
    /// new size. Returns `false` for an unknown window or an empty client
    /// size (fail closed). The union of the old and new outer bounds is
    /// marked dirty, and a resize to the size already in force repaints
    /// nothing.
    ///
    /// This is the window-channel `Resize` path: the app hands the session a
    /// new *client* content size, so the compositor sizes the content directly
    /// (unlike [`resize_window`](Self::resize_window), which sizes from an
    /// outer rectangle and moves the origin for an interactive edge drag).
    pub fn resize_window_client(&mut self, id: WindowId, client_w: u32, client_h: u32) -> bool {
        self.end_direct(id);
        let reach = self.shadow.reach();
        self.mutate_frame(id, |window, scale, theme, damage| {
            let before = window.footprint(reach);
            if !window.resize_client(client_w, client_h, scale, theme) {
                return false;
            }
            let after = window.footprint(reach);
            if after != before {
                damage.add(before);
                damage.add(after);
            }
            true
        })
        .unwrap_or(false)
    }

    /// Show `image` as the pointer cursor with its hotspot at `pointer`,
    /// replacing any current cursor, and hand back the image it replaced so a
    /// caller redrawing the cursor every frame can reuse its buffer.
    ///
    /// The artwork comes from `lib/cursor` (a scalable, colourful, vector
    /// cursor rasterised at the display scale); the compositor only places
    /// and blends it. This does not mark damage itself:
    /// [`composite`](Self::composite) derives it from the footprint
    /// recorded at the *previous* composite, so any mix of `set_cursor`,
    /// [`move_cursor`](Self::move_cursor), and
    /// [`set_cursor_hidden`](Self::set_cursor_hidden) calls pumped before
    /// the next composite recomposites only the rectangle the cursor is
    /// leaving and the one it ends up in — never an intermediate position
    /// nothing was ever drawn to.
    ///
    /// Replacement artwork always repaints, even when it covers exactly the
    /// rectangle already on screen: the pointer picks up a text or resize
    /// shape without moving, and those pixels differ however identical the
    /// rectangle is.
    pub fn set_cursor(&mut self, image: CursorImage, pointer: Point) -> Option<CursorImage> {
        self.pointer.set_cursor(image, pointer)
    }

    /// Move the pointer cursor so its hotspot sits at `pointer`, drawn or
    /// hidden. Returns `false` when no cursor is installed; a
    /// [halo](Self::set_pointer_halo) follows the pointer either way.
    ///
    /// See [`set_cursor`](Self::set_cursor) for how the eventual damage is
    /// derived.
    pub fn move_cursor(&mut self, pointer: Point) -> bool {
        self.pointer.move_to(pointer)
    }

    /// Withhold the pointer cursor — and its trail and halo — from the
    /// screen, or show it again, answering whether that changed anything.
    ///
    /// The artwork and hotspot are kept while hidden, and
    /// [`set_cursor`](Self::set_cursor) and [`move_cursor`](Self::move_cursor)
    /// still apply, so the cursor reappears with the shape it would have had
    /// wherever the pointer went meanwhile. Hiding outranks every shape a
    /// window asks for: it is for a surface that owns the whole screen, such
    /// as the screensaver, where no pointer should be seen at all.
    ///
    /// See [`set_cursor`](Self::set_cursor) for how the eventual damage is
    /// derived.
    pub fn set_cursor_hidden(&mut self, hidden: bool) -> bool {
        self.pointer.set_hidden(hidden)
    }

    /// Draw no cursor image (`blank`) or draw it again, answering whether
    /// that changed anything: what content that wants no pointer, and a
    /// pointer lock, ask for. Unlike [`set_cursor_hidden`](Self::set_cursor_hidden)
    /// it leaves the aids drawn, so a pointer the user asks to be shown is
    /// shown where it is.
    pub fn set_cursor_blank(&mut self, blank: bool) -> bool {
        self.pointer.set_blank(blank)
    }

    /// Whether the pointer cursor is withheld from the screen.
    #[must_use]
    pub const fn cursor_hidden(&self) -> bool {
        self.pointer.hidden()
    }

    /// Whether cursor artwork is installed, drawn or hidden.
    #[must_use]
    pub const fn has_cursor(&self) -> bool {
        self.pointer.has_cursor()
    }

    /// The screen rectangle the cursor currently covers, if one is shown.
    #[must_use]
    pub fn cursor_bounds(&self) -> Option<Rect> {
        self.pointer.cursor_bounds()
    }

    /// Draw `ghosts` — copies of the cursor where the pointer recently was,
    /// oldest first — beneath the cursor, answering whether the trail changed.
    ///
    /// Each is the cursor's own current artwork at its ghost's opacity, so a
    /// trail costs no image of its own. Past
    /// [`MAX_GHOSTS`](crate::pointer::MAX_GHOSTS) the newest are drawn. The
    /// damage is derived as the cursor's is.
    pub fn set_pointer_trail(&mut self, ghosts: &[Ghost]) -> bool {
        self.pointer.set_trail(ghosts)
    }

    /// Draw `halo` centred on the pointer, beneath the cursor and above its
    /// trail, answering whether it changed. An empty halo removes it.
    ///
    /// Only the rings' bands are recomposed as the halo changes, never the
    /// square around them.
    pub fn set_pointer_halo(&mut self, halo: &Halo) -> bool {
        self.pointer.set_halo(halo)
    }

    /// Whether the next frame would change a pixel the display shows — an
    /// explicitly marked rectangle, a pending re-encode
    /// ([`set_reveal`](Self::set_reveal)), a cursor
    /// move/show/hide/replacement whose damage has not yet been derived by a
    /// [`composite`](Self::composite), or a frame the display refused, which
    /// the next [`present`](Self::present) sends again.
    ///
    /// This answers exactly the question the next [`present`](Self::present)
    /// does: it is `true` if and only if that present would send at least one
    /// pixel — one its composite changes, by recomposing it or by encoding it
    /// afresh, or one a refused frame still owes the display. A caller driving
    /// a wake loop can therefore skip the frame entirely when it is `false`,
    /// and never miss one when it is `true`. Damage marked wholly off screen
    /// is no pending work: composite clips every rectangle to the screen, so
    /// this clips them too rather than promising a frame that would change
    /// nothing.
    #[must_use]
    pub fn has_damage(&self) -> bool {
        let screen = self.screen_rect();
        self.damage.intersects(screen)
            || self.scanout.intersects(screen)
            || self.undelivered.intersects(self.output_rect())
            || self.pointer.has_damage(screen)
            || self
                .scaled
                .as_ref()
                .is_some_and(|scaled| !scaled.owed.is_empty())
            || self.layers_owe()
    }

    /// Whether `point` lies within a currently-dirty rectangle. Test-only: it
    /// lets the decoration tests assert that a furniture-only change (a focus
    /// flip, a title edit) confines its damage to the furniture and never
    /// marks the client area dirty.
    #[cfg(test)]
    pub(crate) fn damage_covers(&self, point: Point) -> bool {
        self.damage.contains(point)
    }

    /// Recompose every damaged pixel into the back buffer and the
    /// scan-out frame, then clear the damage. Pixels outside the damage
    /// region keep their previous value (the point of damage tracking).
    ///
    /// Returns the [`Region`] actually recomposited — the
    /// screen-clipped rectangles every mutation marked dirty since the
    /// last composite, plus the cursor's own damage (see below) — empty
    /// when nothing was dirty. Naming each of its rectangles in the present
    /// ([`Presenter::present`]'s damage) moves bytes proportional to what
    /// changed rather than their bounding box, which can span far more of
    /// the screen than the union of the pixels that actually moved (a
    /// dirty taskbar strip plus a cursor near the opposite edge, say). While
    /// the desktop is drawn smaller than its output
    /// ([`set_desktop_size`](Self::set_desktop_size)) the rectangles are the
    /// output pixels the present moves: each composed rectangle's
    /// [`output_reach`].
    ///
    /// The pointer overlay is not damaged as it moves; instead this method
    /// diffs each of its parts' current footprint (and artwork identity)
    /// against what was recorded at the *previous* composite
    /// ([`set_cursor`](Self::set_cursor)'s docs) and damages just where each
    /// changed part was and where it is now, so a whole batch of pointer
    /// samples pumped between two composites costs the cursor exactly two
    /// rectangles, not one per sample.
    pub fn composite(&mut self) -> Region {
        self.stats.begin_frame(self.screen_px());
        let _ = self.ration_frost();
        let mut composited = Region::new();
        self.recompose_damage(&mut composited);
        composited
    }

    /// [`composite`](Self::composite) into `composited`, without opening a new
    /// frame's counters, so a present path that already opened one attributes
    /// the composite it drives to that frame rather than starting a second.
    /// The frame is encoded into the compositor's own.
    fn recompose_damage(&mut self, composited: &mut Region) {
        let planned = self.plan_composite(composited);
        self.compose_zones(&planned, None);
        self.compose_heap(&planned);
    }

    /// Plan the frame a composite draws, leaving `encoded` naming every output
    /// pixel it encodes: a promoted window's owed content settled and what was
    /// laid straight past the back buffer owed to it, the pointer's own damage
    /// marked, the damage clipped and taken as the plan, the frosts' fields
    /// fitted to it, the furniture it reaches made resident, and the whole
    /// screen set aside to encode again wherever the strength its frames hold
    /// changed.
    fn plan_composite(&mut self, encoded: &mut Region) -> Planned {
        let scale = self.scale;
        for window in &mut self.windows {
            window.draw_bars(scale, &self.theme);
        }
        self.replay_direct_hidden();
        self.settle_content();
        encoded.clear();
        let screen = self.screen_rect();
        let mut owed: ArrayVec<Rect, MAX_OWED> = ArrayVec::new();
        self.pointer.settle(|rect| {
            let _ = owed.try_push(rect);
        });
        for rect in owed {
            self.mark_overlay(rect);
        }
        let mut damage = core::mem::take(&mut self.damage);
        // Clipping once here is what lets the passes trust every rectangle
        // they are handed: damage marked wholly off screen composites nothing,
        // which is what `has_damage` promises.
        damage.clip(screen);
        let mut plan = core::mem::take(&mut self.plan);
        plan.clear();
        plan.extend_from_slice(damage.rects());
        // Handed back emptied, so the next frame's marks reuse its storage.
        damage.clear();
        self.damage = damage;
        self.prepare_fields(&plan);
        self.ensure_shadow_tiles();
        // The passes hold several windows' furniture borrowed at once, which
        // the exclusive borrow a build needs cannot express, so all of it is
        // made resident first, once for the whole composite. A frost reads its
        // backdrop past the damage's edge, and a stale field past the window's,
        // so the furniture of whatever lies within that reach is wanted too.
        let frost_reach = self.frost_reach(Window::is_frosted);
        let backdrops = core::mem::take(&mut self.backdrop_reach);
        let fallback = self.ensure_chrome(|window| {
            plan.iter()
                .any(|&dirty| covers(window, dirty.outset(frost_reach)))
                || backdrops.iter().any(|&reach| covers(window, reach))
        });
        self.backdrop_reach = backdrops;
        for &area in &plan {
            encoded.add(area);
            self.stats.add_damaged(area_px(area.width, area.height));
        }
        self.plan = plan;
        let (split, zones) = self.layer_depths();
        let strength = self.frame_reveal();
        if strength == self.encoded_reveal {
            // What only the engine's opacity shows moved nothing in the frames.
            self.scanout.clear();
        } else {
            self.scanout.add(screen);
            self.encoded_reveal = strength;
        }
        if self.scaled_in_hardware() {
            self.scanout.clear();
        } else if self.scaled.is_some() {
            self.plan_scale_out(encoded, screen);
        } else {
            self.plan_rescan(encoded, screen);
        }
        Planned {
            base: self.background.premultiply(),
            fallback,
            split,
            zones,
        }
    }

    /// Compose what of the plan each composite layer shows, to the depth it
    /// shows it at, `engine` holding the buffers a flattened layer's pixels
    /// are encoded straight into.
    fn compose_zones(
        &mut self,
        planned: &Planned,
        mut engine: Option<&mut (dyn LayerPresenter + '_)>,
    ) {
        if planned.zones.is_empty() {
            return;
        }
        let plan = core::mem::take(&mut self.plan);
        let mut hits = core::mem::take(&mut self.hits);
        for &area in &plan {
            for &(zone, depth, layer) in &planned.zones {
                let piece = area.intersection(&zone);
                if !piece.is_empty() {
                    self.compose_zone_piece(
                        (piece, depth, layer),
                        planned,
                        &mut hits,
                        engine.as_deref_mut(),
                    );
                }
            }
        }
        self.hits = hits;
        self.plan = plan;
    }

    /// Compose what of the plan the base shows into the back buffer, encoding
    /// it into `scanout`, then encode into it what only the reveal moved — or,
    /// for a desktop drawn smaller than its output, resample the plan onto the
    /// output and encode that.
    ///
    /// With no scan-out the frame is composed for none: it is owed, and caught
    /// up from the back buffer when a frame next reaches the display, so what
    /// only the reveal moved is left to that, and the compositor's own frame
    /// falls behind.
    fn compose_frame(&mut self, planned: &Planned, mut scanout: Option<&mut Scanout<'_>>) {
        let plan = core::mem::take(&mut self.plan);
        let mut hits = core::mem::take(&mut self.hits);
        let mut rest = core::mem::take(&mut self.zone_rest);
        // A desktop drawn smaller than its output has no frame row to pair
        // with: the scale stage encodes the frame from the resampled picture.
        let encodes = self.scaled.is_none();
        let shown_by = ShownBy::Frame(Depth::Below(planned.split));
        for &area in &plan {
            outside_zones(&mut rest, area, &planned.zones);
            for &piece in rest.rects() {
                let sink = scanout.as_deref_mut().filter(|_| encodes);
                self.recompose_piece(piece, shown_by, planned, &mut hits, sink);
            }
        }
        self.hits = hits;
        self.plan = plan;
        if scanout.is_none() {
            self.heap_behind = true;
        }
        if self.scaled_in_hardware() {
            self.zone_rest = rest;
            return;
        }
        if self.scaled.is_some() {
            self.zone_rest = rest;
            self.scale_into(scanout);
            return;
        }
        let mut rescan = core::mem::take(&mut self.scanout);
        if let Some(scanout) = scanout {
            for &area in rescan.rects() {
                outside_zones(&mut rest, area, &planned.zones);
                for &piece in rest.rects() {
                    self.encode_rect(piece, Pass::Rescan, scanout);
                }
            }
        }
        self.zone_rest = rest;
        // Handed back emptied so the next frame reuses the buffer it grew.
        rescan.clear();
        self.scanout = rescan;
    }

    /// The strength a frame is encoded at: full while a layered stack shows
    /// the reveal as its one layer's opacity, the reveal itself otherwise.
    fn frame_reveal(&self) -> u8 {
        if self.layers.is_some() {
            u8::MAX
        } else {
            self.reveal
        }
    }

    /// Compose the base `planned` plans and encode it into the compositor's
    /// own frame, bringing that frame level first wherever a frame drawn into
    /// a display's own memory left it behind.
    fn compose_heap(&mut self, planned: &Planned) {
        let mut frame = core::mem::take(&mut self.frame);
        let mut scanout = Scanout {
            bytes: &mut frame,
            stride: self.mode.stride_bytes as usize,
            origin: Point::ORIGIN,
            reveal: self.frame_reveal(),
        };
        if self.heap_behind && !self.scaled_in_hardware() {
            self.heap_behind = false;
            self.encode_picture(self.output_rect(), &mut scanout);
        }
        self.compose_frame(planned, Some(&mut scanout));
        self.frame = frame;
    }

    /// Draw the frame `planned` plans into a display's own back frame `bytes`,
    /// `stride` bytes a row: what the composite encodes, then whatever else of
    /// `refresh` that frame lacks, from the picture a frame is encoded from.
    /// What a composite layer covers is never drawn, since the base beneath it
    /// cannot be seen.
    fn draw_frame(
        &mut self,
        planned: &Planned,
        encoded: &Region,
        (bytes, stride, refresh): (&mut [u8], u32, &Region),
    ) {
        let mut scanout = Scanout {
            bytes,
            stride: usize::try_from(stride).unwrap_or(usize::MAX),
            origin: Point::ORIGIN,
            reveal: self.frame_reveal(),
        };
        self.compose_frame(planned, Some(&mut scanout));
        let mut missed = core::mem::take(&mut self.missed);
        missed.clear();
        missed.add_region(refresh);
        missed.subtract_region(encoded);
        for &(zone, ..) in &planned.zones {
            missed.subtract(zone);
        }
        for &rect in missed.rects() {
            self.encode_picture(rect, &mut scanout);
        }
        missed.clear();
        self.missed = missed;
    }

    /// Encode output rectangle `rect` into `scanout` from the picture a frame
    /// is encoded from — the back buffer, or the resampled desktop where it is
    /// drawn smaller than its output — as the frame's upkeep, which counts
    /// nothing.
    fn encode_picture(&mut self, rect: Rect, scanout: &mut Scanout<'_>) {
        if self.scaled_in_hardware() {
            return;
        }
        let output = self.output_rect();
        if let Some(scaled) = self.scaled.as_ref() {
            encode_output(
                scanout.bytes,
                &scaled.output,
                rect.intersection(&output),
                scanout.stride,
                (self.order, scanout.reveal),
                self.runner,
            );
        } else {
            let area = rect.intersection(&self.screen_rect());
            if !area.is_empty() {
                self.encode_rect(area, Pass::Refresh, scanout);
            }
        }
    }

    /// Recompose `piece` to the depth `shown_by` names, for whatever shows it,
    /// encoding it into `scanout` where one is handed.
    fn recompose_piece(
        &mut self,
        piece: Rect,
        shown_by: ShownBy,
        planned: &Planned,
        hits: &mut Vec<usize>,
        scanout: Option<&mut Scanout<'_>>,
    ) {
        let below = match shown_by.depth() {
            Depth::Below(below) => below,
            Depth::Frost(index) => index.saturating_add(1),
        };
        self.gather_hits(piece, below, |_| true, hits);
        self.recompose_rect(piece, planned, hits, shown_by, scanout);
    }

    /// Fill `hits` with the z-index of every window beneath z-index `below`
    /// that `keep` admits and that can contribute a pixel inside `area`, its
    /// shadow included.
    ///
    /// Every other window's sample there is `None`, so leaving it out is exact
    /// and turns a per-pixel scan of every window into one of the few that
    /// overlap.
    fn gather_hits(
        &self,
        area: Rect,
        below: usize,
        keep: impl Fn(&Window) -> bool,
        hits: &mut Vec<usize>,
    ) {
        let reach = self.shadow.reach();
        hits.clear();
        hits.extend(
            self.windows
                .iter()
                .enumerate()
                .take(below)
                .filter(|(_, window)| casts_into(window, area, reach) && keep(window))
                .map(|(index, _)| index),
        );
    }

    /// Set aside the re-encode of everything
    /// [`mark_scanout`](Self::mark_scanout) marked that `changed`, the frame's
    /// plan, does not already cover, and add it to `changed`.
    ///
    /// Everything the composite touches it also encodes, at the current reveal,
    /// so those rectangles are left out rather than encoded twice — a fade
    /// step that lands in the same frame as a real repaint pays for the repaint
    /// and the rest of the screen, never for the overlap twice.
    fn plan_rescan(&mut self, changed: &mut Region, screen: Rect) {
        let mut rescan = core::mem::take(&mut self.scanout);
        rescan.clip(screen);
        rescan.subtract_region(changed);
        for &area in rescan.rects() {
            self.stats.add_damaged(area_px(area.width, area.height));
        }
        changed.add_region(&rescan);
        self.scanout = rescan;
    }

    /// Plan bringing a desktop composed smaller than its output to the output:
    /// the plan's rectangles of `changed` resampled onto the output's picture
    /// of it, those and whatever only the reveal moved encoded from that
    /// picture, and `changed` left naming the output pixels encoded.
    ///
    /// The frame's counts stay in desktop pixels, as an unscaled frame's are:
    /// a reveal-only rectangle is damage the frame redrew, and every damaged
    /// desktop pixel is one the frame brought to the scan-out.
    fn plan_scale_out(&mut self, changed: &mut Region, screen: Rect) {
        let mut rescan = core::mem::take(&mut self.scanout);
        rescan.clip(screen);
        rescan.subtract_region(changed);
        let output = (self.mode.width_px, self.mode.height_px);
        let Self {
            screen: desktop,
            scaled,
            stats,
            ..
        } = self;
        if let Some(scaled) = scaled.as_mut() {
            scaled.resample.clear();
            scaled.encode.clear();
            for &area in changed.rects() {
                stats.add_encoded(area_px(area.width, area.height));
                scaled.resample.add(output_reach(area, *desktop, output));
            }
            for &area in rescan.rects() {
                stats.add_damaged(area_px(area.width, area.height));
                stats.add_encoded(area_px(area.width, area.height));
                scaled.encode.add(output_reach(area, *desktop, output));
            }
            scaled.resample.add_region(&scaled.owed);
            scaled.owed.clear();
            scaled.encode.add_region(&scaled.resample);
            changed.clear();
            changed.add_region(&scaled.encode);
        }
        rescan.clear();
        self.scanout = rescan;
    }

    /// Resample what [`plan_scale_out`](Self::plan_scale_out) planned onto the
    /// output's picture of the desktop, and encode the output pixels it
    /// planned into `scanout` where there is one. A resample the scratch
    /// cannot grow for leaves just its output pixels owed to the next frame,
    /// never the desktop recomposed.
    fn scale_into(&mut self, scanout: Option<&mut Scanout<'_>>) {
        let Self {
            back,
            scaled,
            order,
            runner,
            ..
        } = self;
        let Some(scaled) = scaled.as_mut() else {
            return;
        };
        for &rect in scaled.resample.rects() {
            let Some(window) = image_region(rect) else {
                continue;
            };
            if back
                .resample_window_into(&mut scaled.output, window, &mut scaled.scratch, *runner)
                .is_err()
            {
                scaled.owed.add(rect);
            }
        }
        if let Some(scanout) = scanout {
            for &rect in scaled.encode.rects() {
                encode_output(
                    scanout.bytes,
                    &scaled.output,
                    rect,
                    scanout.stride,
                    (*order, scanout.reveal),
                    *runner,
                );
            }
        }
        scaled.resample.clear();
        scaled.encode.clear();
    }

    /// Take out of `seen` what the frosts of the windows `above` replace
    /// without reading: each one's interior, where its shape covers fully.
    ///
    /// A frost reads the windows beneath it as composed without their frosts,
    /// so whatever of one beneath it covers is never shown and never read.
    /// `above` runs front first, so the walk stops once nothing is left seen.
    fn hide_beneath_frosts(&self, seen: &mut Region, above: impl Iterator<Item = usize>) {
        let screen = self.screen_rect();
        for upper in above {
            if seen.is_empty() {
                break;
            }
            let Some(over) = self.windows.get(upper) else {
                continue;
            };
            if over.is_frosted() && seen.intersects(over.bounds()) {
                for interior in frost_interior(over) {
                    seen.subtract(interior.intersection(&screen));
                }
            }
        }
    }

    /// How far past a rectangle the frosts of the windows `frosts` selects
    /// compose their backdrops, in physical pixels: the farthest any of them
    /// reads.
    fn frost_reach(&self, frosts: impl Fn(&Window) -> bool) -> u32 {
        self.windows
            .iter()
            .filter(|window| frosts(window))
            .map(|window| self.frost_reach_px(window))
            .max()
            .unwrap_or(0)
    }

    /// Make the corner tile every visible caster needs available for the
    /// immutable pass that follows, keeping none for a radius nothing on
    /// screen rounds by.
    ///
    /// The theme's own radii are built with the kit; this is for a window too
    /// small for its corners, which rounds by less. A tile the allocator
    /// refuses leaves that shadow without its corner notches rather than
    /// failing the frame.
    fn ensure_shadow_tiles(&mut self) {
        if self.shadow.reach() == 0 {
            return;
        }
        let Self {
            windows, shadow, ..
        } = self;
        shadow.retain_tiles(|radius| {
            windows
                .iter()
                .any(|window| caster_radius(window) == Some(radius))
        });
        for radius in windows.iter().filter_map(caster_radius) {
            shadow.ensure_tile(radius);
        }
    }

    /// Make the rendered furniture of every window `wanted` selects
    /// available for the immutable pass that follows, returning whatever
    /// the cache would not retain.
    ///
    /// Residency is established here, under the exclusive borrow a build
    /// needs, so the pass itself can read several windows' strips at once
    /// through [`ReclaimCache::peek`]. Touching each key here is also what
    /// keeps eviction honest: the least-recently-*composited* window is the
    /// one that goes first, so a minimised or fully-covered window's
    /// furniture is given back before a visible window's.
    ///
    /// A refusal is not a failure. The cache is an accelerator, so anything
    /// it declines — because the budget is exhausted, pressure forbids
    /// growth, or it is poisoned — is built for this pass alone and
    /// returned to the caller, which draws from it exactly as it would from
    /// a retained entry. An entry admitted and then evicted by a later
    /// window in the same pass is caught the same way.
    fn ensure_chrome(&mut self, wanted: impl Fn(&Window) -> bool) -> ChromeFallback {
        let epoch = self.chrome_epoch();
        let scale = self.scale;
        let Self {
            theme,
            windows,
            chrome,
            stats,
            ..
        } = self;
        // The cache already counts its own hits and misses, so the frame's
        // share of them is the difference across this pass rather than a
        // second tally kept here.
        let before = (chrome.accounting().hits(), chrome.accounting().misses());
        let mut fallback = ChromeFallback::new();
        for window in windows.iter().filter(|w| w.is_decorated() && wanted(w)) {
            let id = window.id();
            if let Some(Served::Uncached(built)) =
                chrome.get_or_build(&epoch, id, || window.render_chrome(scale, theme))
            {
                fallback.push((id, built));
            }
        }
        let after = (chrome.accounting().hits(), chrome.accounting().misses());
        stats.add_chrome(
            frame_share(before.0, after.0),
            frame_share(before.1, after.1),
        );
        self.render_unresident(&wanted, &mut fallback);
        fallback
    }

    /// Render into `fallback` the furniture of every decorated window `wanted`
    /// selects that neither the cache nor `fallback` holds: one a later window
    /// evicted, or one a capture reads the cache for without filling it.
    fn render_unresident(&self, wanted: &impl Fn(&Window) -> bool, fallback: &mut ChromeFallback) {
        let epoch = self.chrome_epoch();
        for window in self
            .windows
            .iter()
            .filter(|w| w.is_decorated() && wanted(w))
        {
            let id = window.id();
            if self.chrome.peek(&epoch, &id).is_some() || fallback.iter().any(|(key, _)| *key == id)
            {
                continue;
            }
            if let Some(built) = window.render_chrome(self.scale, &self.theme) {
                fallback.push((id, built));
            }
        }
    }

    /// What the most recent frame cost: pixels damaged, blended, copied,
    /// frosted and encoded, the rectangles it recomposed, the driver calls
    /// that published it, and the furniture cache's hits and misses.
    ///
    /// The counts are reset by each [`composite`](Self::composite) and a
    /// present adds to the frame that composite produced, so a caller that
    /// snapshots after [`present`](Self::present) reads one whole frame. A
    /// wake that composited nothing leaves every count at zero
    /// ([`FrameStats::is_idle`]).
    #[must_use]
    pub const fn frame_stats(&self) -> FrameStats {
        self.stats.snapshot()
    }

    /// What every frame composed against the current screen has cost, the
    /// frame in progress included.
    ///
    /// The pull-side reading, for a monitor or a regression gate outside this
    /// process: cumulative work plus the worst single frame, so a hover that
    /// repaints one control is distinguishable from one that repaints the
    /// screen — an average hides exactly that. A display-mode change starts a
    /// fresh epoch, because the counts are read against the screen as their
    /// denominator.
    #[must_use]
    pub fn frame_totals(&self) -> DesktopFrameTotals {
        self.stats.totals()
    }

    /// The current screen's pixel count.
    fn screen_px(&self) -> u64 {
        area_px(self.screen.0, self.screen.1)
    }

    /// Allow or forbid the opaque-run copy path, so a test can compose one
    /// scene both ways and compare the results.
    #[cfg(test)]
    pub(crate) fn set_opaque_runs(&mut self, allowed: bool) {
        self.fast_paths.opaque_runs = allowed;
        self.mark(self.screen_rect());
    }

    /// Allow or forbid reusing a retained frost, so a test can compose one
    /// scene both ways and compare the results.
    ///
    /// Forbidding it also empties the cache, so the scene composed the slow way
    /// cannot be reading a frost the fast way left behind.
    #[cfg(test)]
    pub(crate) fn set_frost_reuse(&mut self, allowed: bool) {
        self.fast_paths.frost_reuse = allowed;
        if !allowed {
            self.frost.teardown();
        }
        self.mark(self.screen_rect());
    }

    /// The current scan-out frame, laid out for [`Compositor::mode`].
    #[must_use]
    pub fn frame(&self) -> &[u8] {
        &self.frame
    }

    /// Borrow the composited back buffer (premultiplied pixels).
    #[must_use]
    pub fn back_buffer(&self) -> &Surface {
        &self.back
    }

    /// Composite any pending damage and present it to `presenter`.
    ///
    /// No damage means nothing changed since the last present, so this does
    /// nothing at all: no scan-out copy, no driver blit, and no frame in the
    /// accounting ([`frame_totals`](Self::frame_totals)). A run loop may
    /// therefore call this on every wake, and a reader watching those totals
    /// for change still settles while the screen is idle. Nor does a present
    /// the display is not [ready](Presenter::ready) for: the damage waits for
    /// it, and the frame that goes then carries all of it.
    ///
    /// Where the display composites layers, the windows at the top of the
    /// stack go on layers of their own (see `layers`), and the pointer rides
    /// the cursor plane wherever it can. Otherwise **a frame is presented
    /// once, naming everything it changed**: the frame's disjoint dirty
    /// rectangles, degrading to the bounding box past [`MAX_DAMAGE_RECTS`],
    /// so the bytes moved are proportional to what changed rather than to the
    /// box around it.
    ///
    /// The cursor plane goes to the pointer once the frame is handed over, so
    /// a pointer carrying what the frame moves reaches the screen with it; a
    /// present with nothing to draw moves it at once.
    ///
    /// # Errors
    ///
    /// Propagates any [`DriverError`] the display returns.
    pub fn present(&mut self, presenter: &mut dyn Presenter) -> Result<(), DriverError> {
        if !presenter.ready() {
            return Ok(());
        }
        // Only a promoted window, which is fullscreen, must be known opaque.
        for window in &mut self.windows {
            if window.size_state().is_fullscreen() {
                window.track_transparency();
            } else {
                window.forget_transparency();
            }
        }
        self.drop_layers_of_another(presenter);
        let wanted = self.layers_wanted(presenter);
        self.route_pointer(presenter, wanted);
        let layered = wanted && self.pointer_allows_layers();
        if !layered {
            self.leave_layers(presenter.layers());
            self.settle_views();
        }
        // A wake with nothing pending is not a frame, and must not open one:
        // the counters are what a reader watches for change, so counting the
        // wakes themselves would make the totals move for ever on an idle
        // desktop and never let such a reader settle.
        if !self.has_damage() {
            self.move_plane(presenter);
            return Ok(());
        }
        self.stats.begin_frame(self.screen_px());
        // Before the layers are planned, which lay a frost only where its blur
        // is retained, and before any pass, so none can evict a field it uses.
        let _ = self.ration_frost();
        let shown = self.present_shown(presenter, layered);
        self.retire_direct();
        shown
    }

    /// Present the frame [`present`](Self::present) found damaged: through
    /// the layers where `layered`, else laid straight from a promoted window's
    /// frame where it may be, else composed.
    fn present_shown(
        &mut self,
        presenter: &mut dyn Presenter,
        layered: bool,
    ) -> Result<(), DriverError> {
        if (layered && self.present_layered(presenter)?) || self.present_direct_frame(presenter)? {
            self.move_plane(presenter);
            return Ok(());
        }
        let mut encoded = core::mem::take(&mut self.composed);
        let planned = self.plan_composite(&mut encoded);
        let mut changed = core::mem::take(&mut self.undelivered);
        changed.clip(self.output_rect());
        changed.add_region(&encoded);
        let sent = self.present_frame(presenter, &planned, (&encoded, &changed));
        self.composed = encoded;
        if sent.is_ok() {
            changed.clear();
            self.move_plane(presenter);
        }
        self.undelivered = changed;
        sent
    }

    /// Present the frame `planned` plans, of which `changed` changed and its
    /// composite encodes `encoded`: drawn straight into the display's own back
    /// frame unless it holds none, and otherwise into the compositor's own
    /// frame and sent. Whatever the display does, the plan is composed, so the
    /// back buffer every frost and catch-up reads never falls behind it.
    fn present_frame(
        &mut self,
        presenter: &mut dyn Presenter,
        planned: &Planned,
        (encoded, changed): (&Region, &Region),
    ) -> Result<(), DriverError> {
        if !self.refused.drawn {
            let mut handed = false;
            let drawn = presenter.present_drawn(changed, &mut |bytes, stride, refresh| {
                handed = true;
                self.draw_frame(planned, encoded, (bytes, stride, refresh));
                Ok(())
            });
            if handed {
                self.heap_behind = true;
                self.stats.bump_present();
            }
            match (drawn, handed) {
                (Ok(()), true) => {
                    self.presented = Some(self.drawn_presentation());
                    return Ok(());
                }
                (Err(err), true) => return Err(err),
                (Err(DriverError::Unsupported), false) => self.refused.drawn = true,
                (result, false) => {
                    self.compose_frame(planned, None);
                    return result;
                }
            }
        }
        self.compose_heap(planned);
        self.send(presenter, changed)
    }

    /// Bring the cursor plane to the pointer, between frames: what a seat
    /// does once per batch of pointer input, since moving a pointer on the
    /// plane presents no frame — unless the pointer carries what the next
    /// frame moves, which [`present`](Self::present) then moves it with.
    pub fn place_pointer(&mut self, presenter: &mut dyn Presenter) {
        let layered = self.layers.is_some();
        self.route_pointer(presenter, layered);
        self.move_plane(presenter);
    }

    /// Present the frame's `region` to `presenter`, recording how the frame
    /// got there; an empty region sends nothing.
    fn send(&mut self, presenter: &mut dyn Presenter, region: &Region) -> Result<(), DriverError> {
        if region.is_empty() {
            return Ok(());
        }
        self.stats.bump_present();
        let whole = [DamageRect::full(&self.mode)];
        let mut list = [whole[0]; MAX_DAMAGE_RECTS];
        let damage = damage_list(region, &self.mode, &mut list).unwrap_or(&whole);
        presenter.present(&self.frame, damage)?;
        self.presented = Some(Presentation::Composited);
        Ok(())
    }

    /// How the frame now on the display was produced, or `None` before any
    /// frame reached it.
    ///
    /// The compositor's own decision, recorded only once the display took the
    /// frame, so a witness naming it cannot claim a path no frame took.
    #[must_use]
    pub const fn presentation(&self) -> Option<Presentation> {
        self.presented
    }

    /// Whether the frame now on the display was produced from `id`'s pixels:
    /// a visible window of a composited or layered frame, or the one window
    /// a promoted or blanked frame is. Nothing is on the display before a
    /// frame reached it, and a promoted or blanked frame carries no window
    /// but its own.
    #[must_use]
    pub fn on_display(&self, id: WindowId) -> bool {
        match self.presented {
            None => false,
            Some(Presentation::Promoted(cover) | Presentation::Blanked(cover)) => cover == id,
            Some(Presentation::Composited | Presentation::Layered) => {
                self.window(id).is_some_and(Window::is_visible)
            }
        }
    }

    /// Apply `change` to the window named by `id` and mark the union of
    /// its footprint before and after dirty, but only when `change` reports
    /// it actually changed the window — an unknown `id` still returns
    /// `false`. A no-op update (a move to the same origin, corners set to
    /// what they already were, a visibility flip to the current value)
    /// therefore repaints nothing: the caller learns the true outcome
    /// only by attempting the change, exactly as
    /// [`present_window_content`] learns a present's true damage only by
    /// converting it.
    ///
    /// [`present_window_content`]: Self::present_window_content
    fn mutate(&mut self, id: WindowId, change: impl FnOnce(&mut Window) -> bool) -> bool {
        self.mutate_as(id, Change::Whole, change)
    }

    /// [`mutate`](Self::mutate), telling a window on a free layer how the
    /// change reached it.
    fn mutate_as(
        &mut self,
        id: WindowId,
        kind: Change<'_>,
        change: impl FnOnce(&mut Window) -> bool,
    ) -> bool {
        let reach = self.shadow.reach();
        let Some(window) = self.windows.iter_mut().find(|w| w.id() == id) else {
            return false;
        };
        let before = window.footprint(reach);
        let spot = placed(window);
        if !change(window) {
            return true;
        }
        let after = window.footprint(reach);
        let moved = placed(window) != spot;
        if !self.route_to_layer(id, kind, [before, after]) {
            self.mark_layer(id, before);
            self.mark_layer(id, after);
        }
        if moved {
            self.follow_attachments();
        }
        true
    }

    /// Recompute every pixel of screen rectangle `area` (already clipped
    /// to the screen) and write it to the back buffer and the encoded
    /// frame. `hits` is the index, into `self.windows`, of every window
    /// whose footprint overlaps `area` — the only windows that can contribute
    /// a pixel here.
    ///
    /// With no backdrop blur in play this is one [`compose_span`] over the
    /// whole layer stack. A blurred window needs the pixels behind it
    /// *before* its own are blended, so the stack is composed in segments
    /// instead: everything below the blurred window is composed first, its
    /// frosted backdrop is put into the back buffer, and the composition
    /// resumes from the blurred window itself over that frosting.
    /// Only the last segment encodes the scan-out frame, so the
    /// intermediate stages cost no wasted encoding.
    ///
    /// The layers below a frost are composed only where the frost will not
    /// write over them: its corners and what lies past its edges. A frost's
    /// interior replaces whatever is there, so composing the stack underneath
    /// it first is work the frost throws away.
    ///
    /// `frost_of`, when it names the top of `hits`, stops the composition at
    /// that window's frost: what its frost layer shows beneath its own pixels.
    ///
    /// [`compose_span`]: Self::compose_span
    fn recompose_rect(
        &mut self,
        area: Rect,
        planned: &Planned,
        hits: &[usize],
        shown_by: ShownBy,
        scanout: Option<&mut Scanout<'_>>,
    ) {
        let (base, fallback) = (planned.base, &planned.fallback);
        let frost_of = shown_by.frost_layer();
        let mut start = 0;
        let mut under = Some(base);
        for split in 0..hits.len() {
            let Some(index) = hits.get(split).copied() else {
                continue;
            };
            // A frosted window this rectangle reaches only through its shadow
            // composes as a plain layer: its frost covers its own bounds, which
            // this rectangle does not.
            let frosted = self.windows.get(index).filter(|window| {
                window.is_frosted() && !window.bounds().intersection(&area).is_empty()
            });
            let Some(interior) = frosted.map(frost_interior) else {
                continue;
            };
            // A frost hidden here by the frosts above it is left out, and its
            // window composes as a plain layer beneath them: what they hide is
            // never shown, and they read nothing beneath them.
            if !self.seen_through(
                index,
                area,
                hits.get(split.saturating_add(1)..).unwrap_or_default(),
            ) {
                continue;
            }
            self.compose_plane(area, interior, under, hits.get(start..split), fallback);
            self.frost_segment(index, base, fallback, frost_of == Some(index));
            start = split;
            under = None;
        }
        let end = match hits.last() {
            Some(&top) if frost_of == Some(top) => hits.len().saturating_sub(1),
            _ => hits.len(),
        };
        let rest = hits.get(start..end);
        let pass = match (shown_by, scanout.is_some()) {
            (ShownBy::Frame(_), _) => Pass::Finish,
            (ShownBy::Layer(_), true) => Pass::Bake,
            (ShownBy::Layer(_), false) => Pass::Compose,
        };
        if pass == Pass::Compose && under.is_none() && rest.is_none_or(<[usize]>::is_empty) {
            return;
        }
        self.compose_span(area, under, rest, fallback, pass, Target::Back(scanout));
    }

    /// Encode `area`'s scan-out bytes into `scanout` from the back buffer as it
    /// stands, at the scan-out's reveal strength, as `pass`: a
    /// [`Rescan`](Pass::Rescan) or a [`Refresh`](Pass::Refresh).
    ///
    /// The same row and band plumbing every composite runs, with no layer to
    /// lay: no root fill, no desktop layer, no window, no cursor, and so no
    /// furniture — which is why the fallback it is handed is empty rather than
    /// built. What a fade step costs is then one encode of what is already
    /// composed.
    fn encode_rect(&mut self, area: Rect, pass: Pass, scanout: &mut Scanout<'_>) {
        let unread = ChromeFallback::new();
        self.compose_span(area, None, None, &unread, pass, Target::Back(Some(scanout)));
    }

    /// Compose the layers `span` names over `area` except `spared`, which the
    /// frost above them is about to write over.
    ///
    /// The remainder is composed as the disjoint rectangles it is, never as the
    /// box around them: beneath a frosted window that is the ring outside its
    /// interior — its corners and what lies past its edges. The same
    /// [`compose_span`](Self::compose_span) writes the same pixels, over fewer
    /// columns.
    fn compose_plane(
        &mut self,
        area: Rect,
        spared: [Rect; 3],
        under: Option<Pixel>,
        span: Option<&[usize]>,
        fallback: &ChromeFallback,
    ) {
        if spared
            .iter()
            .all(|rect| rect.intersection(&area).is_empty())
        {
            self.compose_span(
                area,
                under,
                span,
                fallback,
                Pass::Compose,
                Target::Back(None),
            );
            return;
        }
        // Taken out and put back so the region keeps the buffers it grew;
        // composing borrows the compositor mutably.
        let mut uncovered = core::mem::take(&mut self.uncovered);
        uncovered.clear();
        uncovered.add(area);
        for rect in spared {
            uncovered.subtract(rect);
        }
        for rect in uncovered.rects() {
            self.compose_span(
                *rect,
                under,
                span,
                fallback,
                Pass::Compose,
                Target::Back(None),
            );
        }
        self.uncovered = uncovered;
    }

    /// Whether the cache holds a field for the window `id` names at the
    /// current epoch, without counting a lookup or touching its recency.
    #[cfg(test)]
    fn frost_retained(&self, id: WindowId) -> bool {
        self.frost.peek(&self.frost_epoch(), &id).is_some()
    }

    /// Put the frost of the window at `index` into the back buffer over the
    /// bands [`seen_through`](Self::seen_through) left in `frost_bands`: laid
    /// from its retained field, which is blurred first wherever it is stale, or
    /// blurred where it is drawn. `corners` lays the corners alone, for the
    /// window's own frost layer, which takes the rest from its field.
    fn frost_segment(
        &mut self,
        index: usize,
        base: Pixel,
        fallback: &ChromeFallback,
        corners: bool,
    ) {
        if self.lay_retained(index, base, fallback, !corners) {
            return;
        }
        if !self.frost_seen(index, base, fallback) {
            // The scratch is reserved for every frost this output draws, so
            // this is never reached; were it, the window shows its backdrop
            // unblurred rather than whatever its interior last held.
            self.compose_bands_beneath(index, base, fallback);
        }
    }

    /// Lay the retained field of the window at `index` over `frost_bands`,
    /// blurring first whatever of it on screen is stale; `false`, laying
    /// nothing, where the window keeps no field covering them. Its lookup was
    /// counted when the frame prepared it.
    fn lay_retained(
        &mut self,
        index: usize,
        base: Pixel,
        fallback: &ChromeFallback,
        interior: bool,
    ) -> bool {
        #[cfg(test)]
        if !self.fast_paths.frost_reuse {
            return false;
        }
        let screen = self.screen_rect();
        let epoch = self.frost_epoch();
        let Some(window) = self
            .windows
            .get(index)
            .filter(|window| window.is_retained())
        else {
            return false;
        };
        let (id, shape, bounds) = (window.id(), window.shape(), window.bounds());
        let radius = self.blur_radius_px(window);
        let Self {
            frost,
            frost_bands,
            frost_spans,
            ..
        } = self;
        let Some(field) = frost
            .peek(&epoch, &id)
            .filter(|field| field.radius_px() == radius)
        else {
            return false;
        };
        if !frost_bands
            .rects()
            .iter()
            .all(|&band| field.rect().intersection(&band) == band)
        {
            return false;
        }
        let stale = frost_bands.rects().iter().any(|&band| !field.holds(band));
        if stale {
            field.stale_spans(screen, frost_spans);
            if !self.refresh_field(index, base, fallback) {
                return false;
            }
        }
        let Self {
            frost,
            frost_bands,
            back,
            ..
        } = self;
        let Some(field) = frost.peek(&epoch, &id) else {
            return false;
        };
        for &band in frost_bands.rects() {
            field.lay(back, band, (bounds, shape), interior);
        }
        true
    }

    /// Blur the spans `frost_spans` holds of the retained field of the window
    /// at `index`, their backdrop composed into the frost plane first,
    /// reporting whether the field took them.
    fn refresh_field(&mut self, index: usize, base: Pixel, fallback: &ChromeFallback) -> bool {
        let screen = self.screen_rect();
        let epoch = self.frost_epoch();
        let Some(window) = self.windows.get(index) else {
            return false;
        };
        let (id, reach) = (window.id(), self.frost_reach_px(window));
        let mut backdrop = core::mem::take(&mut self.frost_backdrop);
        backdrop.clear();
        let mut blurred = 0u64;
        for (cols, rows) in &self.frost_spans {
            let span = span_rect(cols, rows);
            blurred = blurred.saturating_add(area_px(span.width, span.height));
            backdrop.add(span.outset(reach).intersection(&screen));
        }
        self.compose_backdrop(index, &backdrop, base, fallback, Target::Plane);
        self.frost_backdrop = backdrop;
        self.stats.add_blur(blurred);
        let runner = self.runner;
        let Self {
            frost,
            frost_plane,
            blur_scratch,
            frost_spans,
            ..
        } = self;
        let refreshed = frost.renew(&epoch, &id, |field| {
            field.refresh(frost_plane, screen, frost_spans, blur_scratch, runner)
        });
        if refreshed {
            let spans = core::mem::take(&mut self.frost_spans);
            for (cols, rows) in &spans {
                self.dirty_frost_layer(id, span_rect(cols, rows));
            }
            self.frost_spans = spans;
        }
        refreshed
    }

    /// Fill `frost_bands` with the part of the window at `index` inside `area`
    /// that shows past the frosts of the windows in `above`, reporting whether
    /// any is left.
    fn seen_through(&mut self, index: usize, area: Rect, above: &[usize]) -> bool {
        let screen = self.screen_rect();
        let Some(window) = self.windows.get(index) else {
            return false;
        };
        let mut seen = core::mem::take(&mut self.frost_bands);
        seen.clear();
        seen.add(window.bounds().intersection(&screen).intersection(&area));
        self.hide_beneath_frosts(&mut seen, above.iter().rev().copied());
        let any = !seen.is_empty();
        self.frost_bands = seen;
        any
    }

    /// Frost `frost_bands` of the window at `index` where it is drawn: its
    /// backdrop composed into the frost plane over the frost's reach, blurred
    /// at half resolution, and mixed into the back buffer at its shape's
    /// coverage, reporting whether the frost was written.
    fn frost_seen(&mut self, index: usize, base: Pixel, fallback: &ChromeFallback) -> bool {
        let screen = self.screen_rect();
        let Some(window) = self.windows.get(index) else {
            return false;
        };
        let (bounds, shape) = (window.bounds(), window.shape());
        let (radius, reach) = (self.blur_radius_px(window), self.frost_reach_px(window));
        let mut backdrop = core::mem::take(&mut self.frost_backdrop);
        backdrop.clear();
        self.frost_spans.clear();
        let mut blurred = 0u64;
        for &band in self.frost_bands.rects() {
            if let Some(span) = surface_span(band) {
                blurred = blurred.saturating_add(area_px(band.width, band.height));
                backdrop.add(band.outset(reach).intersection(&screen));
                self.frost_spans.push(span);
            }
        }
        self.compose_backdrop(index, &backdrop, base, fallback, Target::Plane);
        self.frost_backdrop = backdrop;
        self.stats.add_blur(blurred);
        let runner = self.runner;
        let Self {
            back,
            frost_plane,
            blur_scratch,
            frost_spans,
            ..
        } = self;
        let blurring = Blurring {
            rect: (0, 0, screen.width, screen.height),
            bands: frost_spans,
            radius,
        };
        back.frost_halved_from(frost_plane, &blurring, blur_scratch, runner, |x, y| {
            shape_coverage(shape, bounds, x, y)
        })
    }

    /// Compose every window beneath the one at `index` over `frost_bands` into
    /// the back buffer, unblurred: what a frost the scratch could not hold
    /// leaves its window over.
    fn compose_bands_beneath(&mut self, index: usize, base: Pixel, fallback: &ChromeFallback) {
        let bands = core::mem::take(&mut self.frost_bands);
        self.compose_backdrop(index, &bands, base, fallback, Target::Back(None));
        self.frost_bands = bands;
    }

    /// Compose every window beneath the one at z-index `index` over `region`
    /// into `target`, none of them frosted: the backdrop a frost blurs.
    fn compose_backdrop(
        &mut self,
        index: usize,
        region: &Region,
        base: Pixel,
        fallback: &ChromeFallback,
        mut target: Target<'_, '_>,
    ) {
        let mut hits = core::mem::take(&mut self.backdrop_hits);
        for &area in region.rects() {
            self.gather_hits(area, index, |_| true, &mut hits);
            self.compose_span(
                area,
                Some(base),
                Some(hits.as_slice()),
                fallback,
                Pass::Compose,
                target.reborrow(),
            );
        }
        self.backdrop_hits = hits;
    }

    /// Compose the layers `span` names over screen rectangle `area` into
    /// `target`, and encode the result into the target's scan-out on a pass
    /// that finishes, bakes or rescans it.
    ///
    /// Encoding is the one point a composed pixel becomes a scan-out byte,
    /// so it is also the one point the screen reveal
    /// ([`set_reveal`](Self::set_reveal)) is applied. The back buffer keeps
    /// the composed colour undimmed, which is what a continuing segment and
    /// a frosted backdrop read.
    ///
    /// `under` is what the layers are composed over: `Some(base)` starts
    /// from the root fill with the desktop layer beneath the windows, while
    /// `None` starts from whatever `target` already holds, which is
    /// how a later segment of the same rectangle continues over an earlier
    /// one's (possibly blurred) result. `span` is a sub-slice of the
    /// rectangle's covering-window indices, or `None` for a range that does
    /// not exist, which composes no window at all. The pointer overlay is
    /// drawn only by the segment that finishes a rectangle, so it always lands
    /// on top.
    ///
    /// The front-most window of the segment is asked for its **opaque runs**
    /// first ([`WindowRow::opaque_run`]): a run of fully opaque client pixels
    /// replaces whatever is beneath it exactly, so it is copied into the back
    /// buffer and encoded in one pass and every layer below it — the windows
    /// under it, the desktop layer, and the root fill — is skipped for those
    /// columns. That is the whole of the compositor's occlusion handling: it
    /// culls per *run* rather than per window, so a window that covers only
    /// part of a dirty rectangle, or whose own pixels are opaque only in
    /// places, still saves exactly the blending it can. Columns no run covers
    /// take the same [`compose_segment`] path they always did, over the same
    /// [`Pixel::over`], so this is a loop specialisation and never a second
    /// blend.
    ///
    /// Everything that is constant across a row is resolved before the
    /// column loop: each covering layer's source row ([`Window::row`]),
    /// the destination row of the back buffer, and the destination row of
    /// the encoded frame. A column is then a slice index and a blend,
    /// rather than a coordinate conversion, a layer decision, and a
    /// `y * stride + x * 4` offset recomputed for every pixel — which is
    /// what made the previous per-pixel dispatch cost several times the
    /// arithmetic it actually needed. The one allocation is the row-view
    /// list, made once per damaged rectangle and refilled per row, never
    /// per pixel.
    ///
    /// Answers whether every row was composed: a span or a band the heap
    /// cannot hold composes nothing, which a capture reports as a failure.
    fn compose_span(
        &mut self,
        area: Rect,
        under: Option<Pixel>,
        span: Option<&[usize]>,
        fallback: &ChromeFallback,
        pass: Pass,
        target: Target<'_, '_>,
    ) -> bool {
        let epoch = self.chrome_epoch();
        #[cfg(test)]
        let opaque_runs = self.fast_paths.opaque_runs;
        #[cfg(not(test))]
        let opaque_runs = true;
        let runner = self.runner;
        let Self {
            order,
            desktop,
            windows,
            pointer,
            chrome,
            shadow,
            back,
            frost_plane,
            stats,
            ..
        } = self;
        let (onto, scanout) = match target {
            Target::Back(scanout) => (back, scanout),
            Target::Plane => (frost_plane, None),
            Target::Capture(picture) => (picture, None),
        };
        let shadow: &ShadowKit = shadow;
        let sprites = pass.sprites_over(pointer, area);
        let (stride, origin_x, reveal) = scanout.as_ref().map_or((0, 0, u8::MAX), |scanout| {
            (scanout.stride, scanout.origin.x, scanout.reveal)
        });
        let order = *order;
        let windows: &[Window] = windows;
        // The desktop sits directly under the windows, so it belongs to
        // the segment that starts from the root fill; a continuing segment
        // finds it already in the back buffer.
        let desktop = under.and(desktop.as_ref());
        let span = span.unwrap_or(&[]);
        let (Ok(first_col), Ok(cols)) = (
            usize::try_from(area.left().saturating_sub(origin_x)),
            usize::try_from(area.width),
        ) else {
            return false;
        };
        let (Some(first_byte), Some(row_bytes)) = (first_col.checked_mul(4), cols.checked_mul(4))
        else {
            return false;
        };
        // A span the heap cannot hold composes nothing this frame, as a
        // rectangle that cannot reach its scan-out bytes does.
        let Some(sources) = covering_sources(windows, span, chrome, &epoch, fallback) else {
            return false;
        };
        let shared = SpanShared {
            area,
            under,
            desktop,
            sources: &sources,
            shadow,
            pointer: &sprites,
            order,
            reveal,
            opaque_runs,
            pass,
            stride,
            first_byte,
            row_bytes,
        };
        // The rectangle is screen-clipped before it gets here, so its rows are
        // exactly the back buffer's and the conversion cannot lose one.
        let (Ok(top), Ok(bottom)) = (u32::try_from(area.top()), u32::try_from(area.bottom()))
        else {
            return false;
        };
        let rows = usize::try_from(bottom.saturating_sub(top)).unwrap_or(0);
        if rows == 0 {
            return true;
        }
        // A band is worth handing off only once it carries enough pixels to
        // dwarf the dispatch, so the grain is a pixel budget expressed in this
        // rectangle's own rows: a narrow rectangle needs many rows to reach it,
        // a full-width one needs few.
        let count =
            tairix_parallel::bands(runner, rows, MIN_PARALLEL_BAND_PX.div_ceil(cols.max(1)));
        let per_band = tairix_raster::band_rows(rows, count);
        // Resolved once for the whole rectangle rather than per row, and the
        // band split below divides exactly this region: a segment that cannot
        // reach its scan-out bytes composes nothing, so the back buffer can
        // never drift from what it encodes. A pass handed no scan-out has
        // nothing to drift from.
        let frames = match scanout {
            Some(scanout) => frame_chunks(scanout, &(top..bottom), per_band),
            None => Some(FrameChunks::Absent),
        };
        let Some(frames) = frames else {
            return false;
        };
        // Both splits step the same number of rows over the same row span, so
        // band *i* owns the scan-out bytes of exactly the rows it composes.
        let bands = onto
            .row_bands_mut(top..bottom, per_band)
            .zip(frames)
            .map(|(back, frame)| SpanBand {
                back,
                frame,
                work: BandWork::default(),
            });
        let work = tairix_parallel::fold_drawn(
            runner,
            bands,
            BandWork::default(),
            &|mut band| {
                compose_band(&shared, &mut band);
                band.work
            },
            &BandWork::join,
        );
        work.record(stats, pass);
        !work.refused
    }

    /// Spread each composite's per-pixel work across `runner`'s participants.
    ///
    /// A composite is a stack of passes over rectangles whose rows are
    /// independent by construction — each writes one row of the back buffer and
    /// the scan-out bytes of that row, and reads only immutable window content —
    /// so handing bands of them to other cores changes the wall-clock cost and
    /// nothing else: the composed pixels are bit-for-bit what one thread
    /// produces, whatever order the bands run in.
    ///
    /// The default is [`tairix_parallel::SERIAL`], which composes on the calling
    /// thread. A single-CPU machine, a headless build, and a process the kernel
    /// would grant no thread all keep exactly that, and pay nothing for the
    /// machinery they do not use.
    pub fn set_job_runner(&mut self, runner: &'static dyn JobRunner) {
        self.runner = runner;
        // A frost runs within whatever the scratch holds, spreading less widely
        // where it holds less, so a refusal here costs parallelism and never a
        // frost.
        let _ = self
            .blur_scratch
            .reserve_halved(self.screen.0, self.screen.1, FROST_BANDS, runner);
        if let Some(scaled) = self.scaled.as_mut() {
            let _ = scaled.spread_over(runner);
        }
    }

    /// The runner installed by [`set_job_runner`](Self::set_job_runner).
    ///
    /// A session converts an application's presented frame into that window's
    /// own content surface — a whole-window pass it cannot bound, since the app
    /// declares the damage — and spreads it across the very same participants
    /// the composite uses. Reading the installed runner back is what keeps one
    /// answer to "how wide is this machine" rather than two installations that
    /// could drift.
    #[must_use]
    pub fn job_runner(&self) -> &'static dyn JobRunner {
        self.runner
    }
}

/// `area` less every composite layer's zone in `zones`, into `rest`: what of
/// it the base shows.
fn outside_zones(rest: &mut Region, area: Rect, zones: &[(Rect, Depth, usize)]) {
    rest.clear();
    rest.add(area);
    for &(zone, ..) in zones {
        rest.subtract(zone);
    }
}

/// What of `window`'s rectangle its frost covers fully, and so writes over
/// whatever is beneath without reading it.
fn frost_interior(window: &Window) -> [Rect; 3] {
    frost::interior(window.bounds(), window.shape())
}

/// The coverage of `shape`, the shape of a window at `bounds`, at screen
/// pixel `(x, y)`: full for a window with no shape.
fn shape_coverage(shape: Option<RoundRect>, bounds: Rect, x: u32, y: u32) -> u8 {
    let local = |at: u32, from: i32| u32::try_from(i64::from(at) - i64::from(from));
    match (shape, local(x, bounds.left()), local(y, bounds.top())) {
        (None, _, _) => u8::MAX,
        (Some(shape), Ok(lx), Ok(ly)) => shape.coverage(lx, ly),
        _ => 0,
    }
}

/// One screen row's resolved layers, bottom to top.
struct RowLayers<'a> {
    /// What the layers compose over: the root fill, or `None` to continue
    /// from whatever the back buffer already holds.
    under: Option<Pixel>,
    desktop: Option<&'a [Pixel]>,
    windows: &'a [RowLayer<'a>],
    /// The pointer overlay's runs on this row, bottom to top.
    pointer: &'a [SpriteRun<'a>],
    /// The front-most window with a body on this row, whose opaque runs may be
    /// copied, or `None` where no run can be: a fade is encoding, or the
    /// pointer overlay draws on this row.
    front: Option<&'a WindowRow<'a>>,
    /// The layers stacked above `front`, each of them a shadow, which a copied
    /// run is darkened by before it is encoded.
    overlays: &'a [RowLayer<'a>],
}

/// Where a composed row is written: a row of pixels for these columns and,
/// when this segment finishes the rectangle, the scan-out bytes for the same
/// ones.
struct RowTargets<'a> {
    back: &'a mut [Pixel],
    /// `back` is read again once the row is encoded, as the back buffer is and
    /// the row a layer is blended in is not.
    kept: bool,
    frame: Option<&'a mut [u8]>,
}

/// How a composed row rounds into its 8-bit targets: the screen reveal the
/// scan-out byte is dimmed by, and the ordered dither every blend on the row
/// varies its rounding with.
#[derive(Copy, Clone)]
struct RowRound {
    reveal: u8,
    dither: DitherRow,
}

/// Everything a band of one segment reads. Identical for every band of it, so it
/// is resolved once per rectangle and shared.
struct SpanShared<'a> {
    area: Rect,
    /// What the layers compose over, or `None` to continue from the back buffer.
    under: Option<Pixel>,
    desktop: Option<&'a Surface>,
    /// Each covering window with the furniture it draws from.
    sources: &'a [(&'a Window, Option<&'a WindowChrome>)],
    /// What the windows' shadows are drawn from.
    shadow: &'a ShadowKit,
    /// What of the pointer overlay reaches the rectangle, bottom to top.
    pointer: &'a [Sprite<'a>],
    order: ChannelOrder,
    reveal: u8,
    opaque_runs: bool,
    pass: Pass,
    /// Scan-out bytes per screen row.
    stride: usize,
    /// Byte offset of the rectangle's first column within a scan-out row.
    first_byte: usize,
    /// Bytes one row of the rectangle occupies.
    row_bytes: usize,
}

/// What one pass over a rectangle's rows is for.
///
/// A rectangle whose layers must be composed is walked in *segments* — one per
/// frosted window that reads the backdrop — and only the last of them draws the
/// cursor and encodes, so the scan-out sees each pixel once, finished.
#[derive(Copy, Clone, Eq, PartialEq)]
enum Pass {
    /// Compose the layers into the back buffer and leave the scan-out to the
    /// segment that finishes the rectangle.
    Compose,
    /// Compose the layers, the pointer overlay over them — it is the top-most
    /// layer, so only the segment that finishes a rectangle draws it — and
    /// encode the result.
    Finish,
    /// Compose the layers and encode them with no pointer overlay: a composite
    /// layer's own pixels, which the engine shows the pointer above.
    Bake,
    /// Encode the back buffer as it already stands: no layer is read and no
    /// composed pixel is written. What a screen fade needs, and all it needs.
    Rescan,
    /// Encode the back buffer as it already stands into a frame that lacks it,
    /// having missed it while another was shown or fallen behind: the frame's
    /// upkeep rather than the composite's work, so it counts nothing.
    Refresh,
    /// Compose the layers for a capture, which nothing encodes and no frame
    /// counts.
    Capture {
        /// Whether the whole pointer overlay is drawn over them: only by the
        /// segment that finishes a rectangle of a capture showing it.
        pointer: bool,
    },
}

impl Pass {
    /// What of the pointer overlay this pass draws over `area`, above every
    /// layer: what the frame carries of it on a pass that finishes the frame,
    /// all of it on a capture's pass that shows it, and nothing otherwise.
    fn sprites_over(
        self,
        overlay: &PointerOverlay,
        area: Rect,
    ) -> ArrayVec<Sprite<'_>, MAX_SPRITES> {
        match self {
            Self::Finish => overlay.frame_sprites_over(area),
            Self::Capture { pointer: true } => overlay.sprites_over(area),
            _ => ArrayVec::new(),
        }
    }
}

/// One band of a segment: the rows it owns of the surface it writes, the
/// scan-out bytes of exactly those rows where that surface is the back buffer,
/// and what composing them cost.
struct SpanBand<'a> {
    back: tairix_raster::RowBand<'a>,
    frame: Option<&'a mut [u8]>,
    work: BandWork,
}

/// The scan-out bytes a segment's bands pair with: the frame's, a band's
/// worth at a time, or none for each of a segment's bands written to the frost
/// plane — as many as there are bands, since the bands are what it is zipped
/// with.
enum FrameChunks<'a> {
    Frame(core::slice::ChunksMut<'a, u8>),
    Absent,
}

impl<'a> Iterator for FrameChunks<'a> {
    type Item = Option<&'a mut [u8]>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Frame(chunks) => chunks.next().map(Some),
            Self::Absent => Some(None),
        }
    }
}

/// What a composite settled before composing a pixel, which every pass over
/// its frame shares.
struct Planned {
    /// The root fill, premultiplied once for the whole composite.
    base: Pixel,
    /// Furniture the cache could not hold, rendered for this composite.
    fallback: ChromeFallback,
    /// The z-index the base is composed beneath: its lowest layer's.
    split: usize,
    /// Each composite layer's zone, the depth its pixels are composed to, and
    /// the layer's place in the stack.
    zones: ArrayVec<(Rect, Depth, usize), MAX_ACCEL_LAYERS>,
}

/// What shows a recomposed piece of the screen, and the depth it is composed to
/// for it.
#[derive(Copy, Clone)]
enum ShownBy {
    /// The frame the base presents, which the piece is encoded into.
    Frame(Depth),
    /// A composite layer, which the base never presents, so it is not encoded.
    Layer(Depth),
}

impl ShownBy {
    const fn depth(self) -> Depth {
        match self {
            Self::Frame(depth) | Self::Layer(depth) => depth,
        }
    }

    /// The frosted window whose own frost layer shows the piece, which takes
    /// all but its corners from the window's field.
    const fn frost_layer(self) -> Option<usize> {
        match self {
            Self::Layer(Depth::Frost(index)) => Some(index),
            Self::Frame(_) | Self::Layer(Depth::Below(_)) => None,
        }
    }
}

/// The surface a composite writes.
enum Target<'s, 'a> {
    /// The back buffer, and the scan-out a pass that encodes writes.
    Back(Option<&'s mut Scanout<'a>>),
    /// The frost plane: a backdrop a frost reads, never encoded.
    Plane,
    /// A capture's picture, addressed in desktop pixels, never encoded.
    Capture(&'s mut Surface),
}

impl<'a> Target<'_, 'a> {
    /// This target for one more pass, its scan-out lent to it.
    fn reborrow(&mut self) -> Target<'_, 'a> {
        match self {
            Self::Back(scanout) => Target::Back(scanout.as_deref_mut()),
            Self::Plane => Target::Plane,
            Self::Capture(picture) => Target::Capture(picture),
        }
    }
}

/// Where a composite's scan-out bytes go: rows `stride` bytes apart whose
/// first pixel lies at screen point `origin`, encoded at `reveal`.
///
/// The compositor's own frame, the display's own back frame drawn in place,
/// or the buffer a composite layer shows next.
struct Scanout<'a> {
    bytes: &'a mut [u8],
    stride: usize,
    origin: Point,
    reveal: u8,
}

/// What composing one band cost, tallied in the band and folded into the frame's
/// counters once it is done — so a band never touches shared state while it runs.
#[derive(Copy, Clone, Default)]
struct BandWork {
    blended: u64,
    copied: u64,
    encoded: u64,
    /// Whether the heap refused a band the room for its layers, leaving its
    /// rows uncomposed.
    refused: bool,
}

impl BandWork {
    /// What two bands cost between them.
    fn join(self, other: Self) -> Self {
        Self {
            blended: self.blended.saturating_add(other.blended),
            copied: self.copied.saturating_add(other.copied),
            encoded: self.encoded.saturating_add(other.encoded),
            refused: self.refused || other.refused,
        }
    }

    /// Fold the cost of `pass` into the frame's counters: a refresh's encodes
    /// are upkeep, not the frame's work, and a capture is no frame's work.
    fn record(&self, stats: &mut FrameCounters, pass: Pass) {
        if matches!(pass, Pass::Capture { .. }) {
            return;
        }
        stats.add_blended(self.blended);
        stats.add_opaque(self.copied);
        if pass != Pass::Refresh {
            stats.add_encoded(self.encoded);
        }
    }
}

/// Where `window` stands: its top left and its client's, which a window
/// attached to it follows.
fn placed(window: &Window) -> (Point, Point) {
    (window.origin(), window.client_rect().origin)
}

/// The output pixels a change to `area` of a `desktop`-sized screen reaches
/// once resampled onto an `output`-sized one: every pixel whose filter reads
/// the part of it on the desktop.
#[must_use]
pub fn output_reach(area: Rect, desktop: (u32, u32), output: (u32, u32)) -> Rect {
    let span = |start: i32, end: i32, extent: u32| {
        let on_desktop = |at: i32| u32::try_from(at).unwrap_or(0).min(extent);
        on_desktop(start)..on_desktop(end)
    };
    let columns = resample_reach(
        desktop.0,
        output.0,
        span(area.left(), area.right(), desktop.0),
    );
    let rows = resample_reach(
        desktop.1,
        output.1,
        span(area.top(), area.bottom(), desktop.1),
    );
    Rect::new(
        tairix_geometry::to_i32(columns.start),
        tairix_geometry::to_i32(rows.start),
        columns.end.saturating_sub(columns.start),
        rows.end.saturating_sub(rows.start),
    )
}

/// `rect` as the image rectangle the resampler takes, or `None` for an empty
/// one or one that begins off the image.
fn image_region(rect: Rect) -> Option<tairix_raster::Region> {
    (!rect.is_empty()).then_some(tairix_raster::Region {
        x: u32::try_from(rect.left()).ok()?,
        y: u32::try_from(rect.top()).ok()?,
        width: rect.width,
        height: rect.height,
    })
}

/// Encode `rect` of the resampled desktop `output` into `frame`, `stride`
/// bytes a row, through `encoding`'s channel order at its reveal, in bands
/// spread across `runner`.
fn encode_output(
    frame: &mut [u8],
    output: &Surface,
    rect: Rect,
    stride: usize,
    encoding: (ChannelOrder, u8),
    runner: &dyn JobRunner,
) {
    let (order, reveal) = encoding;
    let (Ok(left), Ok(top), Ok(bottom)) = (
        u32::try_from(rect.left()),
        u32::try_from(rect.top()),
        u32::try_from(rect.bottom()),
    ) else {
        return;
    };
    let Some(region) = frame_region(frame, top, bottom, stride) else {
        return;
    };
    let rows = usize::try_from(rect.height).unwrap_or(0);
    let cols = usize::try_from(rect.width).unwrap_or(0);
    let count = tairix_parallel::bands(runner, rows, MIN_PARALLEL_BAND_PX.div_ceil(cols.max(1)));
    let per_band = tairix_raster::band_rows(rows, count).max(1);
    let (Some(first_byte), Some(row_bytes), Some(band_bytes)) = (
        usize::try_from(left)
            .ok()
            .and_then(|left| left.checked_mul(4)),
        cols.checked_mul(4),
        (per_band as usize).checked_mul(stride),
    ) else {
        return;
    };
    let pieces = region.chunks_mut(band_bytes.max(1)).enumerate();
    tairix_parallel::for_each_drawn(runner, pieces, &|(index, chunk): (usize, &mut [u8])| {
        let band_top =
            top.saturating_add(per_band.saturating_mul(u32::try_from(index).unwrap_or(u32::MAX)));
        for (local, row) in chunk.chunks_mut(stride.max(1)).enumerate() {
            let y = band_top.saturating_add(u32::try_from(local).unwrap_or(u32::MAX));
            let (Some((_, pixels)), Some(bytes)) = (
                output.row_span(y, left, rect.width),
                row.get_mut(first_byte..first_byte.saturating_add(row_bytes)),
            ) else {
                continue;
            };
            encode_segment(bytes, pixels, order, reveal);
        }
    });
}

/// The bytes of `scanout`'s rows that screen rows `rows` lie in, a band of
/// `per_band` rows at a time, or `None` when it does not hold them.
fn frame_chunks<'b>(
    scanout: &'b mut Scanout<'_>,
    rows: &Range<u32>,
    per_band: u32,
) -> Option<FrameChunks<'b>> {
    let first = u32::try_from(scanout.origin.y).ok()?;
    let band_bytes = usize::try_from(per_band)
        .ok()?
        .checked_mul(scanout.stride)?;
    let region = frame_region(
        scanout.bytes,
        rows.start.checked_sub(first)?,
        rows.end.checked_sub(first)?,
        scanout.stride,
    )?;
    Some(FrameChunks::Frame(region.chunks_mut(band_bytes)))
}

/// A row the frame does not hold the scan-out bytes of, which every segment
/// over the rectangle skips alike.
struct MissingRow;

/// The scan-out bytes of the row `local` rows into a band, or `None` for a
/// band of the frost plane, which pairs with no frame.
fn band_frame_row(
    frame: Option<&mut [u8]>,
    local: u32,
    stride: usize,
    first_byte: usize,
    row_bytes: usize,
) -> Result<Option<&mut [u8]>, MissingRow> {
    let Some(frame) = frame else {
        return Ok(None);
    };
    usize::try_from(local)
        .ok()
        .and_then(|local| local.checked_mul(stride))
        .and_then(|row_start| row_start.checked_add(first_byte))
        .and_then(|start| frame.get_mut(start..start.checked_add(row_bytes)?))
        .map(Some)
        .ok_or(MissingRow)
}

/// The scan-out bytes of rows `[top, bottom)`, or `None` when the frame does not
/// hold them.
fn frame_region(frame: &mut [u8], top: u32, bottom: u32, stride: usize) -> Option<&mut [u8]> {
    let start = usize::try_from(top).ok()?.checked_mul(stride)?;
    let end = usize::try_from(bottom).ok()?.checked_mul(stride)?;
    frame.get_mut(start..end)
}

/// The layers one row of a band lays, inline for the windows a rectangle
/// usually reaches: four casters, each a shadow and a body.
type RowStack<'a> = SmallVec<RowLayer<'a>, 8>;

/// Hand `lay` what a window contributes to screen row `y`, bottom first: its
/// shadow, then itself.
fn window_layers<'a>(
    (window, chrome): (&'a Window, Option<&'a WindowChrome>),
    shadow: &'a ShadowKit,
    y: i32,
    mut lay: impl FnMut(RowLayer<'a>),
) {
    if let Some(cast) = window.shadow_row(y, shadow) {
        lay(RowLayer::Shadow(cast));
    }
    if let Some(body) = window.row(y, chrome) {
        lay(RowLayer::Body(body));
    }
}

/// Compose one band's rows of a segment.
///
/// This is the whole of a segment's per-row work, whichever way the rectangle was
/// split: a rectangle composed on the calling thread is one band through here, and
/// a rectangle spread across cores is several. There is no second row loop.
fn compose_band(shared: &SpanShared<'_>, band: &mut SpanBand<'_>) {
    let SpanShared {
        area,
        under,
        desktop,
        sources,
        shadow,
        pointer,
        order,
        reveal,
        opaque_runs,
        pass,
        stride,
        first_byte,
        row_bytes,
    } = *shared;
    let Ok(left) = u32::try_from(area.left()) else {
        return;
    };
    let rows = band.back.rows();
    let base = rows.start;
    // A caster lays two layers on a row: its shadow, then itself. A band the
    // heap cannot lay them for composes nothing and says so, as a span it
    // cannot hold does.
    let Ok(mut window_rows) = RowStack::try_with_capacity(sources.len().saturating_mul(2)) else {
        band.work.refused = true;
        return;
    };
    for py in rows {
        let Ok(y) = i32::try_from(py) else { continue };
        let Some((_, back)) = band.back.row_span_mut(py, left, area.width) else {
            continue;
        };
        // Resolved even when this segment does not encode, so every segment over
        // one rectangle keeps or skips exactly the same rows and the back buffer
        // can never drift from the frame.
        let Ok(frame_row) = band_frame_row(
            band.frame.as_deref_mut(),
            py.saturating_sub(base),
            stride,
            first_byte,
            row_bytes,
        ) else {
            continue;
        };
        if matches!(pass, Pass::Rescan | Pass::Refresh) {
            let Some(frame_row) = frame_row else {
                continue;
            };
            // The composed row is already what it should be; only its scan-out
            // bytes are owed.
            encode_segment(frame_row, back, order, reveal);
            band.work.encoded = band.work.encoded.saturating_add(u64::from(area.width));
            continue;
        }
        window_rows.clear();
        for &source in sources {
            // Reserved for two layers per source, so neither push grows it.
            window_layers(source, shadow, y, |layer| {
                let _ = window_rows.try_push(layer);
            });
        }
        let dither = DitherRow::at(py);
        let mut pointer_runs: ArrayVec<SpriteRun<'_>, MAX_SPRITES> = ArrayVec::new();
        for run in pointer.iter().filter_map(|sprite| sprite.run(y)) {
            let _ = pointer_runs.try_push(run);
        }
        let desktop_row = desktop.map(|layer| crate::surface::row(layer, py));
        // The front-most window that draws a body here is the one whose opaque
        // runs replace everything beneath them; any row above it is a shadow
        // alone, laid over each run it copies. The screen reveal is applied as
        // a pixel is encoded, so a fade in flight has no run a plain copy could
        // serve; the pointer overlay is resolved per row, so only the few rows
        // it draws on lose the fast path. A desktop drawn smaller than its
        // output has no frame row here: its scale stage encodes the frame.
        let frame = frame_row.filter(|_| pass != Pass::Compose);
        let encodes = frame.is_some();
        let front = window_rows
            .iter()
            .rposition(|layer| matches!(layer, RowLayer::Body(_)));
        let layers = RowLayers {
            under,
            desktop: desktop_row,
            windows: &window_rows,
            pointer: &pointer_runs,
            front: front
                .and_then(|at| match window_rows.get(at) {
                    Some(RowLayer::Body(row)) => Some(row),
                    _ => None,
                })
                .filter(|_| {
                    opaque_runs && pointer_runs.is_empty() && (!encodes || reveal == u8::MAX)
                }),
            overlays: front
                .and_then(|at| window_rows.get(at.saturating_add(1)..))
                .unwrap_or(&[]),
        };
        let targets = RowTargets {
            back,
            kept: true,
            frame,
        };
        let work = compose_row(
            &layers,
            targets,
            area.left(),
            order,
            RowRound { reveal, dither },
        );
        if encodes {
            band.work.encoded = band.work.encoded.saturating_add(u64::from(area.width));
        }
        band.work.blended = band.work.blended.saturating_add(work.blended);
        band.work.copied = band.work.copied.saturating_add(work.copied);
    }
}

/// Lay `run` into `dst`, which holds exactly its columns.
fn lay_opaque(run: OpaqueRun<'_>, dst: &mut [Pixel]) {
    match run {
        OpaqueRun::Pixels(src) => {
            if let Some(src) = src.get(..dst.len()) {
                dst.copy_from_slice(src);
            }
        }
        OpaqueRun::Fill(colour, _) => dst.fill(colour),
    }
}

/// Encode `run` into the frame bytes `out` in `order`, answering the whole
/// pixels written.
fn encode_opaque(order: ChannelOrder, run: OpaqueRun<'_>, out: &mut [u8]) -> usize {
    match run {
        OpaqueRun::Pixels(pixels) => order.encode_run(pixels, out),
        OpaqueRun::Fill(colour, len) => order.encode_fill(colour, len, out),
    }
}

/// What composing one row cost.
struct RowWork {
    /// Layer contributions blended.
    blended: u64,
    /// Pixels resolved by copying an opaque run.
    copied: u64,
}

/// Compose one screen row, writing the back buffer and — when `targets`
/// carries frame bytes — the scan-out frame, from screen column `first_col`.
///
/// Opaque runs of the front-most window are copied whole and everything below
/// them is skipped; the columns between two such runs are composed as one
/// **segment** ([`compose_segment`]), and a row with no copyable run at all is
/// one segment from end to end. A run whose destination slice cannot be
/// resolved encodes nothing and falls through to the general path, so the
/// frame can never be left holding stale bytes.
fn compose_row(
    layers: &RowLayers<'_>,
    targets: RowTargets<'_>,
    first_col: i32,
    order: ChannelOrder,
    round: RowRound,
) -> RowWork {
    let RowTargets {
        back,
        kept,
        mut frame,
    } = targets;
    let RowRound { reveal, dither } = round;
    let cols = back.len();
    let limit = first_col.saturating_add_unsigned(u32::try_from(cols).unwrap_or(u32::MAX));
    let mut work = RowWork {
        blended: 0,
        copied: 0,
    };
    let mut col = 0usize;
    let mut x = first_col;
    while col < cols {
        if let Some(run) = layers
            .front
            .and_then(|row| row.opaque_run(x, limit))
            .map(|run| run.within(cols - col))
        {
            let len = if layers.overlays.is_empty() {
                // The frame slice is exactly four bytes per pixel of the run,
                // so the encoder takes all of it; reading its count back keeps
                // the copy and the encode describing the same pixels.
                let len = match frame.as_deref_mut() {
                    Some(bytes) => bytes
                        .get_mut(col * 4..(col + run.len()) * 4)
                        .map_or(0, |bytes| encode_opaque(order, run, bytes)),
                    None => run.len(),
                };
                if let Some(dst) = back.get_mut(col..col + len).filter(|_| kept) {
                    lay_opaque(run.within(len), dst);
                }
                len
            } else {
                // A shadow is cast over the run, so it is laid, darkened, and
                // encoded from what that leaves. Nothing is written unless the
                // frame holds the run's bytes, so a run that cannot be encoded
                // falls through to the general path untouched.
                let encodable = frame
                    .as_deref()
                    .is_none_or(|bytes| bytes.len() >= (col + run.len()) * 4);
                match back.get_mut(col..col + run.len()).filter(|_| encodable) {
                    Some(dst) => {
                        lay_opaque(run, dst);
                        for overlay in layers.overlays {
                            work.blended = work
                                .blended
                                .saturating_add(overlay.blend_into(dst, x, dither));
                        }
                        if let Some(bytes) = frame
                            .as_deref_mut()
                            .and_then(|bytes| bytes.get_mut(col * 4..(col + run.len()) * 4))
                        {
                            let _encoded = order.encode_run(dst, bytes);
                        }
                        run.len()
                    }
                    None => 0,
                }
            };
            if len > 0 {
                work.copied = work
                    .copied
                    .saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
                col += len;
                x = x.saturating_add_unsigned(u32::try_from(len).unwrap_or(u32::MAX));
                continue;
            }
        }
        // As far as the front-most window's next copyable run, so the columns
        // between two runs are composed in one pass rather than one at a time.
        let segment = layers
            .front
            .map_or(cols - col, |row| row.blend_len(x, limit))
            .clamp(1, cols - col);
        let Some(dst) = back.get_mut(col..col + segment) else {
            break;
        };
        work.blended = work
            .blended
            .saturating_add(compose_segment(dst, layers, x, dither));
        if let Some(bytes) = frame
            .as_deref_mut()
            .and_then(|bytes| bytes.get_mut(col * 4..(col + segment) * 4))
        {
            encode_segment(bytes, dst, order, reveal);
        }
        col += segment;
        x = x.saturating_add_unsigned(u32::try_from(segment).unwrap_or(u32::MAX));
    }
    work
}

/// Compose the columns of one screen row that `dst` covers, from screen column
/// `first_x`: the root fill or whatever the back buffer already held, then the
/// desktop layer, then each window row back to front, then the pointer overlay. Returns
/// how many layer contributions were blended, which is the cost the frame
/// counters report.
///
/// The layers are laid **one at a time over the whole segment**, not one column
/// at a time through the whole stack. Each is a straight run of source pixels
/// at a screen column and a constant opacity ([`blend_run`]), so the arithmetic
/// per pixel is the same *over* at the same rounding while the layer decision,
/// the coordinate conversion, and the bounds checks around it are paid once per
/// run instead of once per pixel — which measurement showed was where a
/// translucent composite's time actually went. A pixel still sees the layers in
/// exactly the order it saw them column by column, so the result is unchanged.
///
/// A window row the shape cuts keeps the column-by-column walk inside its own
/// contribution ([`WindowRow::blend_into`]); it is a few rows of a frame, and
/// its coverage genuinely varies per column.
fn compose_segment(
    dst: &mut [Pixel],
    layers: &RowLayers<'_>,
    first_x: i32,
    dither: DitherRow,
) -> u64 {
    if let Some(base) = layers.under {
        dst.fill(base);
    }
    // The desktop layer is a whole screen row, so its first pixel is screen
    // column zero.
    let mut blended = layers.desktop.map_or(0, |desktop| {
        blend_run(dst, first_x, desktop, 0, u8::MAX, dither)
    });
    for layer in layers.windows {
        blended = blended.saturating_add(layer.blend_into(dst, first_x, dither));
    }
    for run in layers.pointer {
        blended = blended.saturating_add(blend_run(
            dst,
            first_x,
            run.pixels,
            run.left,
            run.opacity,
            dither,
        ));
    }
    blended
}

/// Encode `pixels` into `bytes` as scan-out, dimmed by the screen reveal.
///
/// A fully-revealed screen — every frame but the few of a fade — is the shared
/// run encoder over the whole segment.
fn encode_segment(bytes: &mut [u8], pixels: &[Pixel], order: ChannelOrder, reveal: u8) {
    if reveal == u8::MAX {
        // Four bytes per pixel of the segment by construction, so the shared
        // encoder takes all of them.
        let _encoded = order.encode_run(pixels, bytes);
        return;
    }
    for (slot, pixel) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
        *slot = order.encode(pixel.dimmed(reveal));
    }
}

/// Whether `window` draws its own pixels inside `area`: it is visible and its
/// outer bounds overlap — the test for needing its furniture.
fn covers(window: &Window, area: Rect) -> bool {
    window.is_visible() && !window.bounds().intersection(&area).is_empty()
}

/// Whether `window` can contribute a pixel inside `area`, its shadow of
/// `reach` included. Every other window's sample there is unconditionally
/// `None`, so skipping it is exact.
fn casts_into(window: &Window, area: Rect, reach: u32) -> bool {
    window.is_visible() && !window.footprint(reach).intersection(&area).is_empty()
}

/// The corner radius a visible caster's shadow is cut to, where it rounds at
/// all.
fn caster_radius(window: &Window) -> Option<u32> {
    if !window.is_visible() || !window.casts_shadow() {
        return None;
    }
    window
        .shape()
        .map(RoundRect::corner_reach)
        .filter(|radius| *radius > 0)
}

/// A cumulative cache counter's growth across one composite pass, as this
/// frame's own share. A count wider than `u32` saturates rather than wrapping,
/// so a diagnostic never reads as a suspiciously small frame.
fn frame_share(before: u64, after: u64) -> u32 {
    u32::try_from(after.saturating_sub(before)).unwrap_or(u32::MAX)
}

/// Windows a composited rectangle's source list holds without the heap; a
/// rectangle under more spills to it.
const INLINE_SOURCES: usize = 16;

/// A composited rectangle's windows, each with the furniture it draws from.
type Sources<'a> = SmallVec<(&'a Window, Option<&'a WindowChrome>), INLINE_SOURCES>;

/// Each window of `span` with the furniture it draws from, or [`None`] when
/// the heap refuses a span wider than [`INLINE_SOURCES`].
///
/// Both are fixed for the whole rectangle, so the cache lookups happen once
/// rather than once per scanline.
fn covering_sources<'a>(
    windows: &'a [Window],
    span: &[usize],
    chrome: &'a ReclaimCache<WindowId, WindowChrome, ChromeEpoch, BuildFastHash>,
    epoch: &ChromeEpoch,
    fallback: &'a ChromeFallback,
) -> Option<Sources<'a>> {
    let mut sources = Sources::try_with_capacity(span.len()).ok()?;
    for window in span.iter().filter_map(|&index| windows.get(index)) {
        let source = (window, resolve_chrome(chrome, epoch, window.id(), fallback));
        // Reserved for the whole span, so this never grows the list.
        sources.try_push(source).ok()?;
    }
    Some(sources)
}

/// The furniture to draw window `id` from: the retained entry, or the one
/// this pass built because the cache would not keep it.
///
/// `None` means the window has none to draw — it is undecorated, or its
/// frame could not be rendered at all — which draws the client alone rather
/// than failing the frame.
fn resolve_chrome<'a>(
    cache: &'a ReclaimCache<WindowId, WindowChrome, ChromeEpoch, BuildFastHash>,
    epoch: &ChromeEpoch,
    id: WindowId,
    fallback: &'a ChromeFallback,
) -> Option<&'a WindowChrome> {
    cache.peek(epoch, &id).or_else(|| {
        fallback
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, chrome)| chrome)
    })
}
