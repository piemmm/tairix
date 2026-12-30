//! Windows: a placed surface with compositing attributes.

use core::ops::Range;

use tairix_abi::driver::display::{BufferId, RefreshRate};
use tairix_abi::window_ipc::{KeyboardMode, WindowFurniture, WindowView};
use tairix_abi::Errno;
use tairix_controls::{
    FrameInsets, FrameRim, TitleBarEvent, WindowActivationState, WindowFrame, WindowSizeState,
};
use tairix_display::{ChannelOrder, ClientFrame, FrameRow, SharedFrame};
use tairix_icon::IconKind;
use tairix_input::{InputEvent, Key};
use tairix_raster::{Body, PixelRows, RoundRect, ShadowRow};
use tairix_reclaim::CachedBytes;
use tairix_theme::{CursorKind, Theme};

use crate::chrome::WindowChrome;
use crate::color::{Color, DitherRow, Pixel};
use crate::corner::Corners;
use crate::geometry::{Point, Rect, Region, Scale};
use crate::shadow::{spread, Elevation, Lift, ShadowKit};
use crate::surface::{self, blend_frame_run, blend_run, fill_run, Surface};
use crate::view::View;
use tairix_controls::{DrawnBars, RootViewport};
use tairix_geometry::to_i32;

/// An opaque, compositor-minted window identifier.
///
/// Clients never construct a [`WindowId`]; the compositor returns one
/// from [`Compositor::add_window`] and the client names its window by
/// that token thereafter.
///
/// [`Compositor::add_window`]: crate::Compositor::add_window
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct WindowId(pub(crate) u64);

/// Which pixels of a window claim the pointer.
///
/// A closed set rather than a flag, because the third case is not "more
/// transparent" than the second: a shaped window catches the pointer on
/// exactly the pixels it drew, which is neither all of its rectangle nor
/// none of it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PointerCatch {
    /// The whole rectangle claims the pointer: an ordinary window.
    Bounds,
    /// Only pixels the window drew opaquely enough claim it; the rest pass
    /// through to whatever is beneath.
    ///
    /// The silhouette *is* the window's own content alpha, so a shaped
    /// window needs no mask, no second geometry, and no extra memory, and
    /// the shape can never disagree with the pixels on screen.
    Shape,
    /// Nothing claims the pointer: the window is drawn but never a target.
    ///
    /// A non-interactive overlay — a tooltip plate, a drag hint — is drawn
    /// but must never *take* the pointer: it appears under it by
    /// construction, so a window that became the pointer target the moment it
    /// opened would fight the very hover it exists to explain.
    None,
}

/// The alpha at or above which a [`PointerCatch::Shape`] window's own pixel
/// claims the pointer.
///
/// Set at the midpoint so a shape follows the silhouette the eye sees: the
/// soft edge a rounded corner or an anti-aliased outline leaves is half
/// inside the shape and half outside it, and a threshold at either extreme
/// would make a feathered edge either wholly solid or wholly absent.
const SHAPE_ALPHA_THRESHOLD: u8 = 128;

/// How a window takes part in the seat: whether it is composited at all, and
/// which of its pixels catch the pointer.
///
/// The two are independent facts rather than a state machine — a
/// non-interactive overlay is drawn *and* transparent to the pointer — and
/// they travel together because every hit-test asks both.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Participation {
    /// Whether the window participates in composition.
    visible: bool,
    /// Which of the window's pixels claim the pointer.
    catch: PointerCatch,
    /// Whether a press may give this window the keyboard and raise it.
    ///
    /// A desktop layer surface declines both: it is pinned to a stacking
    /// layer, so raising it would take it out of that layer, and it must
    /// never be able to receive a keystroke — which is what makes a
    /// pixel-perfect lookalike of a credential prompt harmless. It is still
    /// *pressable*: the press reaches its owner as an ordinary pointer
    /// event, so a companion can be petted.
    focusable: bool,
}

impl Participation {
    /// Composited, and catching the pointer: what a window is when it opens.
    const DRAWN: Self = Self {
        visible: true,
        catch: PointerCatch::Bounds,
        focusable: true,
    };

    /// Not composited: a minimised window, or a served one whose client has
    /// yet to present anything into it.
    const HIDDEN: Self = Self {
        visible: false,
        catch: PointerCatch::Bounds,
        focusable: true,
    };

    /// Whether a pointer inside the window's bounds can resolve to it at
    /// all. A shaped window answers `true` here and is then asked about the
    /// specific pixel.
    const fn catches_pointer(self) -> bool {
        self.visible && !matches!(self.catch, PointerCatch::None)
    }
}

/// What the compositor settled about a window's backdrop for the frame in
/// flight.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct Backdrop {
    /// Composed over a frost of its backdrop rather than straight over the
    /// layers beneath it.
    frosted: bool,
    /// The blur is kept between frames — the part of the answer the
    /// compositor rations, since stacked windows all want a blur of the same
    /// pixels.
    retained: bool,
}

/// What a window's content asks the pointer to look like over it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CursorHint {
    /// This shape.
    Shape(CursorKind),
    /// No pointer at all: the content draws its own, or wants none.
    Hidden,
}

/// Where a window's content is short of opaque.
#[derive(Debug, Default)]
struct Transparent {
    /// Boxes, in the content's own pixels, holding every such pixel searched for.
    boxes: Region,
    /// Pixels its client presented since were not searched: they are judged as
    /// they are laid.
    unjudged: bool,
}

/// A window: pixels placed at a screen [`Point`] with a per-window opacity,
/// corner style, and pointer-cursor hint.
///
/// The content pixels of a hidden *app-presented* window
/// ([`is_app_presented`](Self::is_app_presented)) are **releasable**: the
/// compositor may hand them back to the machine under memory pressure and
/// ask the owning app to present again once the window is shown
/// ([`Compositor::release_content_under_pressure`]). A released window
/// keeps everything that makes it a window — its client size, origin,
/// furniture, cursor hint, viewport, focus and size state — and simply
/// composites as transparent until the next present restores its pixels.
///
/// [`Compositor::release_content_under_pressure`]: crate::Compositor::release_content_under_pressure
#[derive(Debug)]
pub struct Window {
    id: WindowId,
    origin: Point,
    /// The client content pixels, or `None` while released. Only the
    /// pixels are optional: `client_size` below keeps the geometry the
    /// rest of the window is laid out from, so nothing else about the
    /// window depends on whether they are currently held.
    ///
    /// Their own extent is the geometry the *client* last presented,
    /// which is not always `client_size`: the window manager resizes the
    /// frame it draws as a resize-grab moves, while the client learns its
    /// new size and re-renders afterwards. Whichever is larger, only the
    /// pixels inside both are drawn ([`Self::client_row`]), so the two
    /// disagreeing is an ordinary transient, never a fault.
    content: Option<Content>,
    /// The client content extent in physical pixels the window is laid out
    /// from: what the frame reserves for the client and what the client is
    /// told to render at. Retained across a release, so a window with no
    /// pixels still has a size, bounds, and furniture band.
    client_size: (u32, u32),
    opacity: u8,
    /// Backdrop-blur radius in *logical* pixels, `0` for no blur. Logical,
    /// because it is a desktop length the app asks for at the reference
    /// density; the compositor resolves it to physical pixels through the
    /// output's scale when it blurs.
    blur_radius: u16,
    /// What the compositor settled about this window's backdrop.
    backdrop: Backdrop,
    corners: Corners,
    participation: Participation,
    cursor: CursorHint,
    keyboard: KeyboardMode,
    viewport: Option<RootViewport>,
    bars: Bars,
    frame: Option<WindowFrame>,
    band: Option<FrameInsets>,
    /// The frame's own rim at the active scale and theme, resolved with
    /// `band`: the shape the window is cut to, and the plate its client is
    /// clipped to. `None` for an undecorated window.
    rim: Option<FrameRim>,
    /// The frame's body colour, resolved with `band`: what a decorated
    /// window draws across its client rectangle beneath the client's own
    /// pixels. `None` for an undecorated window, which is nothing but its
    /// client and so has no body to show.
    ///
    /// It is what keeps the window one object while a resize-grab runs
    /// ahead of the client: the frame reaches its new size on the sample
    /// the pointer moved, and the client area it encloses is this plate
    /// until the client's own pixels arrive — never a hole onto the
    /// desktop, and never short of the decoration around it.
    plate: Option<Pixel>,
    /// What a solid window shows across its client area in place of pixels:
    /// one colour held in no buffer, so covering the screen in it costs a fill
    /// rather than a screen of memory. `None` for every other window.
    fill: Option<Pixel>,
    /// The owning application's identity artwork, rasterised at the title
    /// bar's slot side for the active scale. One small square per decorated
    /// window, re-derivable from the owner's bundle at any time, so it is
    /// dropped and re-resolved on a scale or theme change rather than kept in
    /// every size. `None` means the title bar falls back to the built-in
    /// glyph for its identity class, or draws no slot at all when it has no
    /// identity.
    identity_artwork: Option<Surface>,
    /// Whether the window is restored or maximized. Meaningful only for a
    /// decorated, resizable window; a plain window is always `Restored`.
    size_state: WindowSizeState,
    /// The outer rectangle to return to when a maximized window is
    /// restored — captured at the moment it was maximized, so a
    /// maximize/restore round-trip lands back exactly where it started.
    restore_outer: Option<Rect>,
    /// Whether some client presents this window's pixels and can be asked
    /// to present them again. Off until the embedder says otherwise, so a
    /// window nobody can repaint is never released.
    app_presented: bool,
    /// What this window is to the window it is a *transient* of — the
    /// surface it belongs to and is stacked immediately above (a menu's, a
    /// sheet's or a palette's owner) — or `None` for a top-level window that
    /// stands on its own.
    ///
    /// Stacking reads it: a restack moves an owner and its transients
    /// together, which is what keeps a menu on its own window and stops
    /// anything landing between the two.
    tie: Option<Tie>,
    /// The smallest client extent the owning application declared it can lay
    /// out at, in physical pixels; `(0, 0)` for an application that declared
    /// none and is content at any size.
    ///
    /// It bounds a resize, never the size the window was created at: an
    /// application asking for a small window is choosing that size, while a
    /// *user* dragging an edge is one the application cannot refuse without
    /// fighting the drag.
    min_client: (u32, u32),
    /// The largest client extent the owning application declared its content
    /// grows to, in physical pixels; `(0, 0)` for an application that
    /// declared none and is content at any size.
    ///
    /// Bounds a resize on the same terms as
    /// [`min_client`](Self::min_client), from the other end: an application
    /// whose content stops growing gains only dead margin past it, so a drag
    /// stops there and a maximize grows the window that far and no further.
    max_client: (u32, u32),
    /// Whether the embedder asked this window to cast a shadow though it has
    /// no frame of its own: a menu plate, a popover, a tooltip. A decorated
    /// window casts by virtue of its frame, as it wears its rim by it.
    casts: bool,
    /// How high a decorated window's shadow stands, easing as the family in
    /// front changes.
    lift: Lift,
    /// Where the content is short of opaque, while the compositor keeps track.
    transparent: Option<Transparent>,
    /// The picture the client's frames carry after the window's own rows,
    /// shown enlarged over a rectangle of the content.
    view: Option<View>,
    restacked: u64,
    /// The client origin [`take_client_move`](Self::take_client_move) last
    /// answered; `None` for a window nobody has been told of yet.
    client_told: Option<Point>,
}

/// The root viewport's bars as last drawn, in window-local coordinates, and
/// whether they changed since.
#[derive(Debug, Default)]
struct Bars {
    drawn: Option<DrawnBars>,
    stale: bool,
}

/// Where a window's client pixels are.
#[derive(Debug)]
enum Content {
    /// The compositor's own, painted by its embedder.
    Own(Surface),
    /// The frame its client last presented, where the client left it.
    Client(ClientFrame),
}

impl Content {
    fn size(&self) -> (u32, u32) {
        match self {
            Self::Own(surface) => (surface.width(), surface.height()),
            Self::Client(frame) => frame.size(),
        }
    }

    /// The whole of it, in its own pixels.
    fn rect(&self) -> Rect {
        let (width, height) = self.size();
        Rect::new(0, 0, width, height)
    }

    /// Row `y`, empty where it has none.
    fn row(&self, y: u32) -> ClientRow<'_> {
        match self {
            Self::Own(surface) => ClientRow::Own(surface::row(surface, y)),
            Self::Client(frame) => ClientRow::Frame(frame.row(y)),
        }
    }

    /// Bytes its pixels take, the client's where they are its.
    fn bytes(&self) -> usize {
        match self {
            Self::Own(surface) => surface.payload_bytes(),
            Self::Client(frame) => frame.len(),
        }
    }

    /// Add to `transparent` the box around every pixel within `area` short of
    /// opaque.
    fn note_transparent(&self, area: Rect, transparent: &mut Region) {
        let area = area.intersection(&self.rect());
        let Some((left, top)) = area.surface_origin() else {
            return;
        };
        let (from, cols) = (left as usize, area.width as usize);
        let mut found: Option<Rect> = None;
        for y in top..top.saturating_add(area.height) {
            let row = self.row(y).within(from..from.saturating_add(cols));
            let Some((first, last)) = row.translucent_ends() else {
                continue;
            };
            let (Ok(first), Ok(last)) = (u32::try_from(first), u32::try_from(last)) else {
                continue;
            };
            let run = Rect::new(
                to_i32(left.saturating_add(first)),
                to_i32(y),
                last.saturating_sub(first).saturating_add(1),
                1,
            );
            found = Some(found.map_or(run, |box_| box_.union(&run)));
        }
        if let Some(found) = found {
            transparent.add(found);
        }
    }
}

/// Part of a row of a window's client pixels, wherever they are.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum ClientRow<'a> {
    /// The compositor's own.
    Own(&'a [Pixel]),
    /// Its client's, which may change as they are read.
    Frame(FrameRow<'a>),
}

impl ClientRow<'_> {
    const EMPTY: Self = Self::Own(&[]);

    pub(crate) const fn len(&self) -> usize {
        match self {
            Self::Own(pixels) => pixels.len(),
            Self::Frame(row) => row.len(),
        }
    }

    const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The pixels `range` names of it, as many as it has.
    pub(crate) fn within(self, range: Range<usize>) -> Self {
        match self {
            Self::Own(pixels) => {
                let end = range.end.min(pixels.len());
                Self::Own(pixels.get(range.start..end).unwrap_or_default())
            }
            Self::Frame(row) => Self::Frame(row.within(range)),
        }
    }

    fn pixel(&self, at: usize) -> Option<Pixel> {
        match self {
            Self::Own(pixels) => pixels.get(at).copied(),
            Self::Frame(row) => row.pixel(at),
        }
    }

    fn leading_opaque(&self) -> usize {
        match self {
            Self::Own(pixels) => tairix_raster::leading_opaque(pixels),
            Self::Frame(row) => row.leading_opaque(),
        }
    }

    fn leading_translucent(&self) -> usize {
        match self {
            Self::Own(pixels) => tairix_raster::leading_translucent(pixels),
            Self::Frame(row) => row.leading_translucent(),
        }
    }

    /// The first and last pixel short of opaque, where one is.
    fn translucent_ends(&self) -> Option<(usize, usize)> {
        match self {
            Self::Own(pixels) => {
                let first = tairix_raster::leading_opaque(pixels);
                let short = |pixel: &Pixel| pixel.a != u8::MAX;
                let last = pixels.get(first..)?.iter().rposition(short)?;
                Some((first, first.saturating_add(last)))
            }
            Self::Frame(row) => row.translucent_ends(),
        }
    }

    /// Read its leading pixels into `out`, answering how many.
    fn read(&self, out: &mut [Pixel]) -> usize {
        match self {
            Self::Own(pixels) => {
                let count = pixels.len().min(out.len());
                if let (Some(out), Some(pixels)) = (out.get_mut(..count), pixels.get(..count)) {
                    out.copy_from_slice(pixels);
                }
                count
            }
            Self::Frame(row) => row.read(out),
        }
    }

    /// Lay its leading pixels, all of them opaque, into `dst`.
    pub(crate) fn lay_opaque(&self, dst: &mut [Pixel]) {
        let _ = match self {
            Self::Own(_) => self.read(dst),
            Self::Frame(row) => row.read_opaque(dst),
        };
    }

    /// Encode its leading pixels, all of them opaque, into `out` in `order`,
    /// answering how many.
    pub(crate) fn encode_opaque(&self, order: ChannelOrder, out: &mut [u8]) -> usize {
        match self {
            Self::Own(pixels) => order.encode_run(pixels, out),
            Self::Frame(row) => row.relay_opaque(order, out),
        }
    }

    /// Blend it, its first pixel screen column `at`, over what of `dst` it
    /// reaches, whose first pixel is column `first_x`, answering how many
    /// columns that is.
    fn blend_into(
        &self,
        dst: &mut [Pixel],
        first_x: i32,
        at: i32,
        opacity: u8,
        dither: DitherRow,
    ) -> u64 {
        match *self {
            Self::Own(pixels) => blend_run(dst, first_x, pixels, at, opacity, dither),
            Self::Frame(row) => blend_frame_run(dst, first_x, row, at, opacity, dither),
        }
    }
}

/// A window's picture as it shows it, its view over its client's own pixels.
pub(crate) struct WindowPicture<'a>(pub(crate) &'a Window);

impl PixelRows for WindowPicture<'_> {
    fn size(&self) -> (u32, u32) {
        self.0.content_size().unwrap_or_default()
    }

    fn read_row(&self, y: u32, row: &mut [Pixel]) {
        let read = self
            .0
            .content
            .as_ref()
            .map_or(0, |content| content.row(y).read(row));
        if let Some(rest) = row.get_mut(read..) {
            rest.fill(Pixel::TRANSPARENT);
        }
        if let Some((from, pixels)) = self.0.view_row(y) {
            for (slot, pixel) in row.iter_mut().skip(from).zip(pixels) {
                *slot = *pixel;
            }
        }
    }
}

/// What a transient is to the window it belongs to.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Tie {
    /// The window it belongs to.
    owner: WindowId,
    /// It floats beside its owner — a tool window — rather than hanging from
    /// it as a menu or a sheet does: it takes the keyboard only when pressed,
    /// never because its family was raised.
    floating: bool,
    /// It was hidden because its owner was, so showing the owner shows it
    /// again and nothing else does.
    hidden_with_owner: bool,
    /// Where it is attached, for a window kept at an offset from another
    /// rather than placed by its embedder.
    attachment: Option<Attachment>,
}

/// Where an attached window stands: its client at `offset` from the client
/// origin of window `to`, its family's own window or another attached one.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct Attachment {
    pub(crate) to: WindowId,
    pub(crate) offset: Point,
}

/// The outer extents an interactive resize of one window is held between,
/// in physical pixels.
///
/// One value rather than a floor read from one call and a ceiling from
/// another: the two are one window's answer, and a drag that took them from
/// two reads could clamp against a floor and a ceiling resolved at different
/// scales or themes.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ResizeBounds {
    /// The smallest outer width a drag may reach; never zero.
    pub min_width: u32,
    /// The smallest outer height a drag may reach; never zero.
    pub min_height: u32,
    /// The largest outer width a drag may reach, or `None` where the owning
    /// application declared no ceiling on that axis.
    pub max_width: Option<u32>,
    /// The largest outer height a drag may reach, on the same terms as
    /// [`max_width`](Self::max_width).
    pub max_height: Option<u32>,
}

impl ResizeBounds {
    /// `outer` with each axis held inside these bounds.
    ///
    /// The floor wins a crossing, because a window below its floor cannot be
    /// laid out at all while one below a ceiling merely has margin to spare.
    #[must_use]
    pub fn clamp(&self, outer: (u32, u32)) -> (u32, u32) {
        let held = |extent: u32, min: u32, max: Option<u32>| match max {
            Some(max) => extent.min(max).max(min),
            None => extent.max(min),
        };
        (
            held(outer.0, self.min_width, self.max_width),
            held(outer.1, self.min_height, self.max_height),
        )
    }
}

impl Window {
    /// Build a fully-opaque, square-cornered, visible window from a
    /// surface placed at `origin`. The pointer-cursor hint defaults to the
    /// plain [`CursorKind::Arrow`]; a window whose content wants a
    /// different pointer (an editor's text I-beam, a control's hand) or none
    /// sets it through [`Compositor::set_window_cursor`].
    ///
    /// [`Compositor::set_window_cursor`]: crate::Compositor::set_window_cursor
    pub(crate) fn new(id: WindowId, origin: Point, surface: Surface) -> Self {
        Self {
            client_size: (surface.width(), surface.height()),
            content: Some(Content::Own(surface)),
            participation: Participation::DRAWN,
            ..Self::placed(id, origin)
        }
    }

    /// Build a hidden, client-presented window of client extent `client` at
    /// `origin`, holding no pixels until its client first presents into one.
    ///
    /// What a served window *is* between its create and its first present.
    /// Hidden, because nothing of the application is on screen yet and the
    /// embedder has no pixels of its own to stand in: a window shown there
    /// shows either a fill the client never drew or the desktop straight
    /// through it. Client-presented by construction rather than by a later
    /// declaration, because a window holding no content that nobody can be
    /// asked to present is blank for ever.
    pub(crate) fn unpresented(id: WindowId, origin: Point, client: (u32, u32)) -> Self {
        Self {
            client_size: client,
            app_presented: true,
            ..Self::placed(id, origin)
        }
    }

    /// Build a solid window of client extent `size` at `origin`: `colour`
    /// across it, and no pixels held.
    pub(crate) fn solid(id: WindowId, origin: Point, size: (u32, u32), colour: Pixel) -> Self {
        Self {
            client_size: size,
            fill: Some(colour),
            participation: Participation::DRAWN,
            ..Self::placed(id, origin)
        }
    }

    /// The window every constructor above starts from: at `origin`, holding
    /// no content, hidden, undecorated, and drawn by nobody.
    fn placed(id: WindowId, origin: Point) -> Self {
        Self {
            id,
            origin,
            client_size: (0, 0),
            content: None,
            opacity: 255,
            blur_radius: 0,
            backdrop: Backdrop::default(),
            corners: Corners::Square,
            participation: Participation::HIDDEN,
            cursor: CursorHint::Shape(CursorKind::Arrow),
            keyboard: KeyboardMode::Text,
            viewport: None,
            bars: Bars::default(),
            frame: None,
            band: None,
            rim: None,
            plate: None,
            fill: None,
            identity_artwork: None,
            size_state: WindowSizeState::Restored,
            restore_outer: None,
            app_presented: false,
            tie: None,
            min_client: (0, 0),
            max_client: (0, 0),
            casts: false,
            lift: Lift::at(Elevation::LIFTED),
            transparent: None,
            view: None,
            restacked: 0,
            client_told: None,
        }
    }

    /// This window's identifier.
    #[must_use]
    pub const fn id(&self) -> WindowId {
        self.id
    }

    /// Top-left screen position.
    #[must_use]
    pub const fn origin(&self) -> Point {
        self.origin
    }

    /// The compositor's stack generation when this window's family was last
    /// put somewhere in the stack, its opening included.
    #[must_use]
    pub const fn restacked(&self) -> u64 {
        self.restacked
    }

    pub(crate) const fn set_restacked(&mut self, generation: u64) {
        self.restacked = generation;
    }

    /// The window every restack moves as one with this one: the window it
    /// is a transient of, or itself.
    #[must_use]
    pub const fn family_root(&self) -> WindowId {
        match self.parent() {
            Some(parent) => parent,
            None => self.id,
        }
    }

    /// The window this one is a transient of, or `None` when it stands on
    /// its own.
    #[must_use]
    pub const fn parent(&self) -> Option<WindowId> {
        match self.tie {
            Some(tie) => Some(tie.owner),
            None => None,
        }
    }

    /// Make this window a transient of `parent`, or a top-level window again
    /// when `parent` is `None`.
    ///
    /// Only the compositor calls this, and only where it restacks the family
    /// in the same breath: the link and the stacking it implies are
    /// established together, so no frame can see one without the other.
    pub(crate) fn set_parent(&mut self, parent: Option<WindowId>) {
        self.tie = parent.map(|owner| Tie {
            owner,
            floating: false,
            hidden_with_owner: false,
            attachment: None,
        });
    }

    /// Where this window is attached, if it is.
    #[must_use]
    pub(crate) const fn attachment(&self) -> Option<Attachment> {
        match self.tie {
            Some(Tie { attachment, .. }) => attachment,
            None => None,
        }
    }

    /// Whether this window is kept at an offset from another.
    #[must_use]
    pub const fn is_attached(&self) -> bool {
        matches!(
            self.tie,
            Some(Tie {
                attachment: Some(_),
                ..
            })
        )
    }

    /// Attach this transient where `attachment` says, or let it stand where
    /// it is with `None`; a window of its own is attached to nothing.
    pub(crate) fn set_attachment(&mut self, attachment: Option<Attachment>) {
        if let Some(tie) = &mut self.tie {
            tie.attachment = attachment;
        }
    }

    /// Where this window's client stands from its own top left.
    #[must_use]
    pub(crate) fn client_offset(&self) -> Point {
        let client = self.client_rect().origin;
        Point::new(
            client.x.saturating_sub(self.origin.x),
            client.y.saturating_sub(self.origin.y),
        )
    }

    /// Whether this is a transient that floats beside its owner, a tool
    /// window, rather than one that hangs from it.
    #[must_use]
    pub const fn is_floating(&self) -> bool {
        matches!(self.tie, Some(Tie { floating: true, .. }))
    }

    /// Mark this transient as floating beside its owner; a window of its own
    /// floats beside nothing.
    pub(crate) fn set_floating(&mut self, floating: bool) {
        if let Some(tie) = &mut self.tie {
            tie.floating = floating;
        }
    }

    /// Whether this transient is hidden only because its owner is.
    #[must_use]
    pub(crate) const fn hidden_with_owner(&self) -> bool {
        matches!(
            self.tie,
            Some(Tie {
                hidden_with_owner: true,
                ..
            })
        )
    }

    /// Note whether this transient is hidden only because its owner is.
    pub(crate) fn set_hidden_with_owner(&mut self, hidden: bool) {
        if let Some(tie) = &mut self.tie {
            tie.hidden_with_owner = hidden;
        }
    }

    /// Per-window opacity (`255` opaque).
    #[must_use]
    pub const fn opacity(&self) -> u8 {
        self.opacity
    }

    /// Whether this window's look depends on what is composed beneath its
    /// rectangle as a whole rather than pixel by pixel: a backdrop blur, which
    /// blurs it, or a whole-window opacity below full, which shows it
    /// everywhere. A display engine is then given what lies beneath with the
    /// window — its frost, or its footprint flattened — not the window alone.
    ///
    /// Deliberately *not* here: an antialiased corner, whose backdrop is a few
    /// pixels of arc, and a client that paints alpha into its own content,
    /// which cannot be known without reading every pixel of it. Both are
    /// blended pixel by pixel, in software or by the engine.
    #[must_use]
    pub const fn reads_backdrop(&self) -> bool {
        self.blur_radius > 0 || self.opacity < u8::MAX
    }

    /// Backdrop-blur radius in *logical* pixels (`0` for no blur): how far
    /// the compositor spreads the already-composited content behind this
    /// window's rectangle before blending the window's own pixels over it.
    #[must_use]
    pub const fn blur_radius(&self) -> u16 {
        self.blur_radius
    }

    /// Whether the compositor composes this window over a frost of its
    /// backdrop: every visible blurred window on screen is.
    pub(crate) const fn is_frosted(&self) -> bool {
        self.backdrop.frosted
    }

    /// Whether the compositor keeps this window's blur between frames.
    ///
    /// Retention is rationed, because stacked windows all want a blur of the
    /// same pixels; a frost is not. A blurred window refused retention is
    /// frosted all the same, blurring what each frame needs of its frost.
    pub(crate) const fn is_retained(&self) -> bool {
        self.backdrop.retained
    }

    /// Record what the compositor settled about this window's backdrop for
    /// the frame in flight, reporting whether that withdrew a retention the
    /// window held.
    pub(crate) const fn settle_frost(&mut self, frosted: bool, retained: bool) -> bool {
        let withdrawn = self.backdrop.retained && !retained;
        self.backdrop.frosted = frosted;
        self.backdrop.retained = retained;
        withdrawn
    }

    /// Corner style.
    #[must_use]
    pub const fn corners(&self) -> Corners {
        self.corners
    }

    /// The pointer-cursor hint for this window's content: what the
    /// compositor shows while the pointer rests over the window and no
    /// higher-priority interaction (such as a window move-grab) is in
    /// progress.
    #[must_use]
    pub const fn cursor_hint(&self) -> CursorHint {
        self.cursor
    }

    /// How the window reads the keyboard while it holds it.
    #[must_use]
    pub const fn keyboard(&self) -> KeyboardMode {
        self.keyboard
    }

    /// `true` if the window participates in composition.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.participation.visible
    }

    /// Which of this window's pixels claim the pointer.
    #[must_use]
    pub const fn pointer_catch(&self) -> PointerCatch {
        self.participation.catch
    }

    /// Whether a press may give this window the keyboard and raise it.
    #[must_use]
    pub const fn is_focusable(&self) -> bool {
        self.participation.focusable
    }

    /// `true` if a pointer inside this window's bounds resolves to it.
    ///
    /// The one answer to that question, so the two hit-test paths — the
    /// window under a point and the pointer target that also weighs resize
    /// bands — cannot disagree about which windows are reachable.
    #[must_use]
    pub const fn catches_pointer(&self) -> bool {
        self.participation.catches_pointer()
    }

    /// Whether the window is restored or maximized.
    #[must_use]
    pub const fn size_state(&self) -> WindowSizeState {
        self.size_state
    }

    /// Whether this window casts a shadow: a restored window that is decorated
    /// or that its embedder asked to cast one
    /// ([`Compositor::set_casts_shadow`]).
    ///
    /// A maximized window is tiled against the work area and a fullscreen one
    /// is the screen, so neither floats over anything to cast one on; an
    /// attached window is part of its parent's picture.
    ///
    /// [`Compositor::set_casts_shadow`]: crate::Compositor::set_casts_shadow
    #[must_use]
    pub const fn casts_shadow(&self) -> bool {
        matches!(self.size_state, WindowSizeState::Restored)
            && (self.is_decorated() || self.casts)
            && !self.is_attached()
    }

    /// Ask an undecorated window to cast a shadow, or stop it, reporting
    /// whether that changed.
    pub(crate) fn set_casts_shadow(&mut self, casts: bool) -> bool {
        let changed = self.casts != casts;
        self.casts = casts;
        changed
    }

    /// How high this window's shadow stands: a decorated window's follows the
    /// family in front, and every other floating surface stands lifted.
    fn elevation(&self) -> Elevation {
        if self.is_decorated() {
            self.lift.drawn()
        } else {
            Elevation::LIFTED
        }
    }

    /// Send this window's shadow toward the lifted or the resting level:
    /// eased only where it is drawn, so a hidden, maximised, fullscreen or
    /// undecorated window costs no frames for an ease nobody sees.
    pub(crate) fn aim_shadow(&mut self, lifted: bool) {
        let elevation = if lifted {
            Elevation::LIFTED
        } else {
            Elevation::RESTING
        };
        self.lift.aim(elevation, !self.shows_shadow());
    }

    /// Advance this window's shadow to `now_ns` along an ease of
    /// `duration_ms`, answering whether a shadow on screen changed.
    pub(crate) fn step_shadow(&mut self, now_ns: u64, duration_ms: u16) -> bool {
        self.lift.step(now_ns, duration_ms) && self.shows_shadow()
    }

    /// Whether a shadow following this window's lift is on screen.
    const fn shows_shadow(&self) -> bool {
        self.participation.visible && self.is_decorated() && self.casts_shadow()
    }

    /// Nanoseconds until this window's shadow owes its next step on a display
    /// refreshing at `refresh`, or `None` while it stands still.
    pub(crate) fn shadow_frame_in(&self, now_ns: u64, refresh: RefreshRate) -> Option<u64> {
        self.lift.next_frame_in(now_ns, refresh)
    }

    /// The parts of the screen a shadow of `reach` changes when this window's
    /// own level changes: the strips beside and below it, and the corners its
    /// silhouette rounds off, where the shadow shows inside its bounds.
    pub(crate) fn shadow_strips(&self, reach: u32) -> [Rect; 7] {
        let bounds = self.bounds();
        let corner = self.shape().map_or(0, RoundRect::corner_reach);
        let (corner_i, reach_i) = (to_i32(corner), to_i32(reach));
        let deep = bounds.height.saturating_add(reach.saturating_mul(2));
        let (right, bottom) = (bounds.right(), bounds.bottom());
        [
            Rect::new(
                bounds.left().saturating_sub(reach_i),
                bounds.top(),
                reach,
                deep,
            ),
            Rect::new(right, bounds.top(), reach, deep),
            Rect::new(bounds.left(), bottom, bounds.width, reach.saturating_mul(2)),
            Rect::new(bounds.left(), bounds.top(), corner, corner),
            Rect::new(right.saturating_sub(corner_i), bounds.top(), corner, corner),
            Rect::new(
                bounds.left(),
                bottom.saturating_sub(corner_i),
                corner,
                corner,
            ),
            Rect::new(
                right.saturating_sub(corner_i),
                bottom.saturating_sub(corner_i),
                corner,
                corner,
            ),
        ]
    }

    /// Everything this window can change on screen: its bounds, grown by the
    /// shadow of `reach` it casts.
    pub(crate) fn footprint(&self, reach: u32) -> Rect {
        if self.casts_shadow() {
            spread(self.bounds(), reach)
        } else {
            self.bounds()
        }
    }

    /// Adopt the owning application's declared client-extent range, each
    /// half `(0, 0)` where it declared none.
    pub(crate) fn set_client_size_range(&mut self, min: (u32, u32), max: (u32, u32)) {
        self.min_client = min;
        self.max_client = max;
    }

    /// The screen rectangle of this window's move surface: the span of title
    /// band between its two command clusters. `None` for an undecorated
    /// window, which has no title bar to be dragged by.
    pub(crate) fn drag_surface(&self, scale: Scale, theme: &Theme) -> Option<Rect> {
        let frame = self.frame()?;
        let band = frame.layout(self.bounds(), scale, theme).title_bar;
        Some(frame.title_bar().layout(band, scale, theme).drag)
    }

    /// The outer extents an interactive resize may take this window
    /// between, in physical pixels.
    ///
    /// The floor is the greater of this window's own furniture floor and the
    /// owning application's declared minimum client extent grown by the
    /// furniture band. Both are real: the furniture's is what keeps the
    /// title bar's commands seated with a drag surface between them, so it
    /// holds even for an application that declared nothing; the
    /// application's is what keeps its content laying out, so it holds even
    /// where the furniture would fit in less. Never zero on either axis.
    ///
    /// The ceiling is the application's alone, grown by the same band — the
    /// furniture has no maximum — and absent on an axis it declared none
    /// for. It never falls below the floor: a window that cannot be laid out
    /// smaller is not made smaller to honour a ceiling.
    pub(crate) fn resize_bounds(&self, scale: Scale, theme: &Theme) -> ResizeBounds {
        let (band_w, band_h) = match self.band {
            Some(insets) => (
                insets.left.saturating_add(insets.right),
                insets.top.saturating_add(insets.bottom),
            ),
            None => (0, 0),
        };
        let (floor_w, floor_h) = self
            .frame
            .as_ref()
            .map_or((1, 1), |frame| frame.min_outer_size(scale, theme));
        let min_width = floor_w.max(self.min_client.0.saturating_add(band_w)).max(1);
        let min_height = floor_h.max(self.min_client.1.saturating_add(band_h)).max(1);
        let ceiling = |declared: u32, band: u32, floor: u32| match declared {
            0 => None,
            client => Some(client.saturating_add(band).max(floor)),
        };
        ResizeBounds {
            min_width,
            min_height,
            max_width: ceiling(self.max_client.0, band_w, min_width),
            max_height: ceiling(self.max_client.1, band_h, min_height),
        }
    }

    /// This window's root-viewport scroll bars, while it is decorated and
    /// declared some: the furniture is the frame's, so a fullscreen window
    /// has none to find.
    #[must_use]
    pub fn viewport(&self) -> Option<&RootViewport> {
        self.viewport.as_ref().filter(|_| self.is_decorated())
    }

    /// Borrow the content pixels the embedder painted, or `None` for a window
    /// holding none: one released, or whose client's frame is its content.
    #[must_use]
    pub const fn content(&self) -> Option<&Surface> {
        match &self.content {
            Some(Content::Own(surface)) => Some(surface),
            _ => None,
        }
    }

    /// Borrow the content pixels the embedder painted, to repaint part of
    /// them in place.
    pub(crate) const fn content_mut(&mut self) -> Option<&mut Surface> {
        match &mut self.content {
            Some(Content::Own(surface)) => Some(surface),
            _ => None,
        }
    }

    /// The frame its client last presented, where that is its content.
    pub(crate) const fn client_frame(&self) -> Option<&ClientFrame> {
        match &self.content {
            Some(Content::Client(frame)) => Some(frame),
            _ => None,
        }
    }

    /// Its client's newest frame, where that lies in memory the display lent.
    pub(crate) fn lent_frame(&self) -> Option<&SharedFrame> {
        self.client_frame()
            .map(ClientFrame::frame)
            .filter(|frame| frame.is_lent())
    }

    /// The display's buffer its client's newest frame is, where the display may
    /// show it as it lies.
    pub(crate) fn lies_in(&self) -> Option<BufferId> {
        self.lent_frame().and_then(SharedFrame::lies_in)
    }

    /// The display shows its client's newest frame where it lies no more.
    pub(crate) const fn take_lent_back(&mut self) {
        if let Some(Content::Client(frame)) = &mut self.content {
            frame.take_back();
        }
    }

    /// Show `copy` in place of `of`, its client's newest frame and the same
    /// picture: nothing where it shows another since.
    pub(crate) fn replace_lent(&mut self, of: &SharedFrame, copy: SharedFrame) {
        let same = self.lent_frame().is_some_and(|frame| frame.is_same(of));
        let Some(Content::Client(frame)) = self.content.as_mut().filter(|_| same) else {
            return;
        };
        if let Ok(moved) = frame.moved_to(copy) {
            *frame = moved;
        }
    }

    /// The content pixel at `(x, y)`, or `None` past them or while they are
    /// released.
    #[must_use]
    pub fn content_pixel(&self, x: u32, y: u32) -> Option<Pixel> {
        self.content
            .as_ref()?
            .row(y)
            .pixel(usize::try_from(x).ok()?)
    }

    /// The extent of the content pixels, or `None` while they are released.
    pub(crate) fn content_size(&self) -> Option<(u32, u32)> {
        self.content.as_ref().map(Content::size)
    }

    /// The client content extent in physical pixels.
    ///
    /// This is retained independently of the pixels, so it answers the
    /// same value whether the content is held or released — every layout
    /// question (bounds, client rectangle, furniture bands) reads it here
    /// rather than measuring a buffer that may not exist.
    #[must_use]
    pub const fn client_size(&self) -> (u32, u32) {
        self.client_size
    }

    /// Whether the window is currently holding its content pixels.
    #[must_use]
    pub const fn has_content(&self) -> bool {
        self.content.is_some()
    }

    /// Whether a client presents this window's pixels and can therefore be
    /// asked to present them again.
    ///
    /// Only such a window's content may be released under memory pressure:
    /// releasing pixels nobody can redraw would blank the window with no
    /// way back, which is the same reason the focused window is spared.
    /// The embedder declares it
    /// ([`Compositor::set_app_presented`]); a window it paints itself —
    /// the taskbar, a session dialog, the lock screen — leaves it off.
    ///
    /// [`Compositor::set_app_presented`]: crate::Compositor::set_app_presented
    #[must_use]
    pub const fn is_app_presented(&self) -> bool {
        self.app_presented
    }

    /// Declare whether a client presents this window's pixels, reporting
    /// whether the answer changed.
    pub(crate) fn set_app_presented(&mut self, app_presented: bool) -> bool {
        let changed = self.app_presented != app_presented;
        self.app_presented = app_presented;
        changed
    }

    /// Bytes this window's pixels occupy, its client's where they are its and
    /// its view's enlargement among them; zero while released.
    pub(crate) fn content_bytes(&self) -> usize {
        let view = self.view.as_ref().map_or(0, View::enlarged_bytes);
        let content = self.content.as_ref().map_or(0, Content::bytes);
        content.saturating_add(view)
    }

    /// Show `colour` across the client area in place of the pixels held, which
    /// are handed back overwritten for the caller to drop.
    pub(crate) fn make_solid(&mut self, colour: Pixel) -> Option<Surface> {
        self.fill = Some(colour);
        self.take_content_wiped()
    }

    /// The one colour a solid window shows across its whole client area: one
    /// with a fill and no pixels of its own.
    #[must_use]
    pub(crate) fn solid_colour(&self) -> Option<Pixel> {
        self.fill.filter(|_| self.content.is_none())
    }

    /// Whether it is one plain rectangle of one colour: moved or resized, it
    /// shows the same wherever it still covers.
    pub(crate) fn is_plain(&self) -> bool {
        self.solid_colour().is_some()
            && !self.is_decorated()
            && !self.is_frosted()
            && !self.casts_shadow()
            && self.shape().is_none()
    }

    /// Take the content pixels out of the window, overwritten, and hand
    /// the spent buffer to the caller to drop; a client's frame is let go, its
    /// memory the client's to clear.
    ///
    /// The overwrite happens here, before ownership leaves the window: a
    /// window's content is whatever the user was looking at, so its heap
    /// must not become reusable still carrying it. Handing the buffer back
    /// rather than dropping it in place is what lets the wipe be observed
    /// — otherwise the only witness to it is freed memory.
    pub(crate) fn take_content_wiped(&mut self) -> Option<Surface> {
        let content = self.content.take();
        if let Some(transparent) = &mut self.transparent {
            transparent.boxes.clear();
            transparent.unjudged = false;
        }
        match content {
            Some(Content::Own(mut surface)) => {
                surface.wipe();
                Some(surface)
            }
            _ => None,
        }
    }

    /// Keep track of where the content is not opaque.
    pub(crate) fn track_transparency(&mut self) {
        if self.transparent.is_some() {
            return;
        }
        self.transparent = Some(Transparent::default());
        if let Some(whole) = self.content.as_ref().map(Content::rect) {
            self.content_changed(whole);
        }
    }

    /// Search the whole content again for where it is not opaque, while that is
    /// tracked: what a frame laid as opaque and found short of it owes, and one
    /// never laid so.
    pub(crate) fn retrack_transparency(&mut self) {
        if self.transparent.take().is_some() {
            self.track_transparency();
        }
    }

    /// Its client's newest pixels are not searched, as they are judged as they are
    /// laid.
    pub(crate) fn leave_unjudged(&mut self) {
        self.judge(false);
    }

    /// Every pixel left unjudged was laid and found opaque.
    pub(crate) fn found_opaque(&mut self) {
        self.judge(true);
    }

    fn judge(&mut self, judged: bool) {
        if let Some(transparent) = &mut self.transparent {
            transparent.unjudged = !judged;
        }
    }

    /// Whether pixels its client presented were neither searched nor laid since.
    pub(crate) fn is_unjudged(&self) -> bool {
        let transparent = self.transparent.as_ref();
        transparent.is_some_and(|transparent| transparent.unjudged)
    }

    /// Stop keeping track of where the content is not opaque.
    pub(crate) fn forget_transparency(&mut self) {
        self.transparent = None;
    }

    /// Whether every content pixel is opaque, or `None` while that is not
    /// tracked. A window with no content yet is not.
    pub(crate) fn is_opaque(&self) -> Option<bool> {
        self.transparent
            .as_ref()
            .map(|transparent| self.content.is_some() && transparent.boxes.is_empty())
    }

    /// The content pixels within `local`, in the content's own pixels, were
    /// rewritten.
    pub(crate) fn content_changed(&mut self, local: Rect) {
        let (Some(transparent), Some(content)) = (&mut self.transparent, &self.content) else {
            return;
        };
        transparent.boxes.subtract(local);
        content.note_transparent(local, &mut transparent.boxes);
        // A view covers its placement opaque, whatever lies beneath it there.
        if let Some(view) = &self.view {
            transparent.boxes.subtract(view.placement());
        }
    }

    /// The view the window's frames carry, if they carry one.
    pub(crate) const fn view(&self) -> Option<&View> {
        self.view.as_ref()
    }

    /// The view the window's frames carry, to take a present into.
    pub(crate) fn view_mut(&mut self) -> Option<&mut View> {
        self.view.as_mut()
    }

    /// Carry `spec` from now on, or no view.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] where its picture cannot be held: the window
    /// keeps the view it had.
    pub(crate) fn set_view(&mut self, spec: Option<WindowView>) -> Result<(), Errno> {
        match (spec, self.view.as_mut()) {
            (None, _) => self.view = None,
            (Some(spec), Some(view)) => view.respec(spec)?,
            (Some(spec), None) => self.view = Some(View::new(spec)?),
        }
        // Where the content is opaque depends on where a view covers it.
        self.retrack_transparency();
        Ok(())
    }

    /// What the view shows of content row `sy`, enlarged: the content column it
    /// begins at and its pixels.
    fn view_row(&self, sy: u32) -> Option<(usize, &[Pixel])> {
        self.view.as_ref()?.enlarged_row(sy)
    }

    /// Whether the window's shape cuts any pixel of `local`, a rectangle of
    /// its client area: a layer over it would square off a rounded corner.
    pub(crate) fn cuts_client(&self, local: Rect) -> bool {
        let (Ok(top), Ok(left)) = (u32::try_from(local.top()), u32::try_from(local.left())) else {
            return true;
        };
        let right = left.saturating_add(local.width).saturating_sub(1);
        (top..top.saturating_add(local.height)).any(|sy| {
            self.row_cut(sy)
                .is_some_and(|cut| cut.coverage(left) < u8::MAX || cut.coverage(right) < u8::MAX)
        })
    }

    /// Give the content pixels back to the machine, returning the bytes
    /// released (zero when there were none). The embedder's are overwritten
    /// before they are dropped.
    pub(crate) fn release_content(&mut self) -> usize {
        let bytes = self.content_bytes();
        self.take_content_wiped();
        if let Some(view) = &mut self.view {
            view.let_enlarged_go();
        }
        bytes
    }

    /// Show `frame`, what its client last presented and `damage` of which
    /// changed, from now on: whether nothing of what it showed before carries
    /// over, the frame's extent being another or the pixels before it none of
    /// the client's.
    ///
    /// A window that catches the pointer by its pixels takes a copy, so what it
    /// shows and what it catches are one picture, whatever its client writes
    /// after.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfMemory`] where that copy cannot be held: the window keeps
    /// the pixels it had.
    pub(crate) fn show_frame(
        &mut self,
        frame: ClientFrame,
        damage: &Region,
    ) -> Result<bool, Errno> {
        let size = Some(frame.size());
        if self.participation.catch == PointerCatch::Shape {
            let carried = self.content().map(|held| (held.width(), held.height())) == size;
            return self
                .copy_frame(&frame, (!carried, damage))
                .map(|()| !carried);
        }
        let carried = self.client_frame().map(ClientFrame::size) == size;
        if !carried {
            self.take_content_wiped();
        }
        self.content = Some(Content::Client(frame));
        Ok(!carried)
    }

    /// Copy `damage` of `frame` into the content, or all of it into one made
    /// `afresh`.
    fn copy_frame(
        &mut self,
        frame: &ClientFrame,
        (afresh, damage): (bool, &Region),
    ) -> Result<(), Errno> {
        let (width, height) = frame.size();
        let whole = Region::from(Rect::new(0, 0, width, height));
        if afresh {
            let made = Surface::new(width, height).ok_or(Errno::OutOfMemory)?;
            self.take_content_wiped();
            self.content = Some(Content::Own(made));
        }
        let Some(content) = self.content_mut() else {
            return Ok(());
        };
        for rect in if afresh { &whole } else { damage }.rects() {
            let Some((left, top)) = rect.surface_origin() else {
                continue;
            };
            for y in top..top.saturating_add(rect.height) {
                if let Some((x, row)) = content.row_span_mut(y, left, rect.width) {
                    let from = x as usize;
                    let _ = frame.row(y).within(from..from + row.len()).read(row);
                }
            }
        }
        Ok(())
    }

    /// The window's screen rectangle.
    ///
    /// For a plain window this is the origin plus the content surface size. For
    /// a *decorated* window it is the **outer** rectangle: the content surface
    /// grown by the frame band ([`FrameInsets`]) the window manager reserves
    /// for the title bar, borders, and resize edges, so the decoration lives
    /// around the client rather than over it.
    #[must_use]
    pub fn bounds(&self) -> Rect {
        let (w, h) = self.outer_size();
        Rect::new(self.origin.x, self.origin.y, w, h)
    }

    /// The window's outer size in physical pixels: the content surface grown by
    /// the reserved frame band when decorated, else the bare surface size.
    fn outer_size(&self) -> (u32, u32) {
        let (client_w, client_h) = self.client_size;
        match self.band {
            Some(insets) => (
                client_w
                    .saturating_add(insets.left)
                    .saturating_add(insets.right),
                client_h
                    .saturating_add(insets.top)
                    .saturating_add(insets.bottom),
            ),
            None => (client_w, client_h),
        }
    }

    /// The screen rectangle the application content occupies: the inset client
    /// viewport for a decorated window, or the whole bounds for a plain one.
    ///
    /// The content surface is presented here and never overlaps the furniture
    /// band, so a decorated window's client never receives frame input.
    #[must_use]
    pub fn client_rect(&self) -> Rect {
        match self.band {
            Some(insets) => Rect::new(
                self.origin.x.saturating_add_unsigned(insets.left),
                self.origin.y.saturating_add_unsigned(insets.top),
                self.client_size.0,
                self.client_size.1,
            ),
            None => self.bounds(),
        }
    }

    /// This window's window-manager-owned decoration frame, if it is
    /// decorated — the *live* furniture, so a fullscreen window has none.
    ///
    /// Everything that lays furniture out, hit-tests it, or reports it to
    /// the seat reads it here, which is what makes the withdrawal total:
    /// a fullscreen window cannot be found to have a title bar to press,
    /// a resize edge to grab, or an icon slot to fill. The retained value
    /// is still updated in place — a retitle, an identity, an activation
    /// all reach the field directly — so it is exact on return.
    #[must_use]
    pub fn frame(&self) -> Option<&WindowFrame> {
        self.frame.as_ref().filter(|_| self.is_decorated())
    }

    /// Whether the owning application declared this window resizable —
    /// read from the retained frame, so it answers the same while
    /// fullscreen, where the furniture is withdrawn but the declaration
    /// stands. `None` for a window that was never decorated.
    #[must_use]
    pub fn declared_resizable(&self) -> Option<bool> {
        self.frame.as_ref().map(|f| f.furniture().resizable)
    }

    /// This window's contribution to screen row `y`, resolved once for the
    /// whole row, or `None` when the row draws nothing at all (the window
    /// is hidden, the row falls outside its outer bounds, or nothing of the
    /// window covers it).
    ///
    /// `chrome` is this window's rendered furniture, which the compositor
    /// holds in its shared reclaimable cache rather than the window holding
    /// its own copy; `None` draws the content alone, exactly as an
    /// undecorated window does.
    ///
    /// Which layer a column comes from, where its source row sits in the
    /// buffer, and what alpha applies are all fixed for a row. Answering
    /// them here leaves the per-column path a single slice index, instead
    /// of re-deriving the coordinate conversion, the layer choice, and two
    /// bounds checks for every pixel of a repainted window.
    ///
    /// The window's shadow is not part of it: [`shadow_row`](Self::shadow_row)
    /// resolves that as a layer of its own.
    #[must_use]
    pub(crate) fn row<'a>(
        &'a self,
        y: i32,
        chrome: Option<&'a WindowChrome>,
    ) -> Option<WindowRow<'a>> {
        if !self.participation.visible {
            return None;
        }
        let ly = u32::try_from(i64::from(y) - i64::from(self.origin.y)).ok()?;
        if ly >= self.outer_size().1 {
            return None;
        }
        let (inset_x, inset_y) = match self.band {
            Some(insets) => (insets.left, insets.top),
            None => (0, 0),
        };
        let content_row = ly
            .checked_sub(inset_y)
            .filter(|sy| *sy < self.client_size.1);
        let (content, client_cols) = match content_row {
            Some(sy) => (self.client_row(sy), self.client_size.0),
            None => (ClientRow::EMPTY, 0),
        };
        let client_x = self.origin.x.saturating_add_unsigned(inset_x);
        let view = content_row
            .and_then(|sy| self.view_span(sy, client_x))
            .unwrap_or(DecorationSpan::EMPTY);
        let decoration = self.decoration_spans(ly, chrome);
        let bars = self.bar_spans(ly);
        let backdrop = content_row
            .and(self.plate.or(self.fill))
            .filter(|_| client_cols > 0);
        if content.is_empty()
            && backdrop.is_none()
            && [&view]
                .into_iter()
                .chain(&decoration)
                .chain(&bars)
                .all(|span| span.pixels.is_empty())
        {
            return None;
        }
        Some(WindowRow {
            content,
            view,
            backdrop,
            decoration,
            bars,
            client_x,
            client_cols,
            opacity: self.opacity,
            cut: content_row.and_then(|sy| self.row_cut(sy)),
        })
    }

    /// The shadow this window casts across screen row `y` from `kit`, or
    /// `None` where it casts none there.
    ///
    /// A layer of its own, laid directly beneath the window's
    /// [`row`](Self::row), so a window that casts nothing pays nothing for
    /// shadows on any row it composes.
    #[must_use]
    pub(crate) fn shadow_row<'a>(&self, y: i32, kit: &'a ShadowKit) -> Option<ShadowRow<'a>> {
        if !self.participation.visible || !self.casts_shadow() {
            return None;
        }
        kit.row(
            self.bounds(),
            self.shape(),
            self.opacity,
            self.elevation(),
            y,
        )
    }

    /// This window's decoration spans for outer-local row `ly` (`0` at the
    /// outer top edge): the top strip's row while `ly` is in the top band,
    /// the bottom strip's row while it is in the bottom band, or — for a row
    /// between them — the left strip's row at the outer left edge together
    /// with the right strip's row at the client's right edge. Both spans are
    /// empty for an undecorated window, and a row is never in more than one of
    /// these cases, so at most one side of the pair is ever non-empty outside
    /// the middle case.
    ///
    /// The bands are the ones [`local_furniture_bands`](Self::local_furniture_bands)
    /// rendered, so a corner arc's rows take the full-width top or bottom strip
    /// even where the client also has pixels on them: what is drawn there is
    /// the rim's curve, and the client is clipped out of it
    /// ([`client_cut`](Self::client_cut)).
    fn decoration_spans<'a>(
        &'a self,
        ly: u32,
        chrome: Option<&'a WindowChrome>,
    ) -> [DecorationSpan<'a>; 2] {
        let (Some(chrome), Some(_)) = (chrome, self.band) else {
            return [DecorationSpan::EMPTY; 2];
        };
        let (top_depth, bottom_depth) = self.corner_depths();
        if ly < top_depth {
            return [
                DecorationSpan::new(chrome.top_row(ly), self.origin.x),
                DecorationSpan::EMPTY,
            ];
        }
        let (_, oh) = self.outer_size();
        let bottom_start = oh.saturating_sub(bottom_depth);
        if ly >= bottom_start {
            return [
                DecorationSpan::new(chrome.bottom_row(ly - bottom_start), self.origin.x),
                DecorationSpan::EMPTY,
            ];
        }
        let side_row = ly - top_depth;
        let right_x = self.client_rect().right();
        [
            DecorationSpan::new(chrome.left_row(side_row), self.origin.x),
            DecorationSpan::new(chrome.right_row(side_row), right_x),
        ]
    }

    /// The root viewport's bars on outer-local row `ly`: the up-and-down bar's
    /// row, or the across bar's and the junction's.
    fn bar_spans(&self, ly: u32) -> [DecorationSpan<'_>; 2] {
        let mut spans = [DecorationSpan::EMPTY; 2];
        let Some(drawn) = self
            .bars
            .drawn
            .as_ref()
            .filter(|_| self.viewport().is_some())
        else {
            return spans;
        };
        let ly = to_i32(ly);
        let crossing = drawn
            .pieces()
            .filter(|(rect, _)| (rect.top()..rect.bottom()).contains(&ly));
        for (span, (rect, surface)) in spans.iter_mut().zip(crossing) {
            let row = u32::try_from(ly - rect.top()).unwrap_or(0);
            *span = DecorationSpan::new(
                surface::row(surface, row),
                self.origin.x.saturating_add(rect.left()),
            );
        }
        spans
    }

    /// The drawable client pixels of content row `sy`: the content's row cut
    /// to the client's extent, and empty when the client has yet to present a
    /// frame that tall or when the content has been released.
    /// A decorated window draws its own plate wherever this stops short; an
    /// undecorated one draws nothing there.
    fn client_row(&self, sy: u32) -> ClientRow<'_> {
        let (cols, rows) = self.client_size;
        match &self.content {
            Some(content) if sy < rows => content
                .row(sy)
                .within(0..usize::try_from(cols).unwrap_or(usize::MAX)),
            _ => ClientRow::EMPTY,
        }
    }

    /// What the view shows of content row `sy`, cut to the client's extent, the
    /// client's leftmost column being screen column `client_x`.
    fn view_span(&self, sy: u32, client_x: i32) -> Option<DecorationSpan<'_>> {
        let (from, pixels) = self.view_row(sy)?;
        let cols = usize::try_from(self.client_size.0).unwrap_or(usize::MAX);
        let shown = cols.checked_sub(from)?.min(pixels.len());
        let at = client_x.checked_add_unsigned(u32::try_from(from).ok()?)?;
        Some(DecorationSpan::new(pixels.get(..shown)?, at))
    }

    /// The rounded shape this window's outer rectangle is cut to, or `None`
    /// where every pixel of it is fully covered.
    ///
    /// A decorated window takes its frame's rim radius and an undecorated one
    /// its own corner selection; either way the extent is its outer
    /// [`bounds`](Self::bounds), so a caller weights by it in window-local
    /// coordinates without knowing which kind it holds.
    ///
    /// This is the single definition of the window's *silhouette*: the
    /// decoration bakes it into its own pixels as partial alpha, and any
    /// effect confined to the window's rectangle (the compositor's frosted
    /// backdrop) weights itself by it, so a frosted corner cannot square off
    /// what the rim curves around.
    pub(crate) fn shape(&self) -> Option<RoundRect> {
        let (ow, oh) = self.outer_size();
        // A fullscreen window is cut to nothing: a rounded corner at the
        // scan-out's own corner would notch the display onto the desktop
        // behind it, and leave the surface short of the full cover a
        // single-layer promotion needs.
        if self.size_state.is_fullscreen() {
            return None;
        }
        let corners = match self.rim {
            Some(rim) => Corners::from_radius(rim.radius),
            None => self.corners,
        };
        match corners {
            Corners::Rounded { radius } | Corners::Painted { radius } => Some(RoundRect {
                width: ow,
                height: oh,
                radius,
            }),
            Corners::Square => None,
        }
    }

    /// The shape this window's *client* pixels are clipped to, or `None` where
    /// none of them is clipped.
    ///
    /// An undecorated window's client is the window, so the shape is its own
    /// [`silhouette`](Self::shape) and its coverage anti-aliases the edge the
    /// client itself presents — unless the client painted that edge itself
    /// ([`Corners::Painted`]), which a second cut would only weaken. A
    /// decorated window's client is clipped to the *plate* the frame fills
    /// inside its rim: content that reached the rim would draw over the very
    /// curve the rim traces, and content past it would square off the window's
    /// corner altogether.
    fn client_cut(&self) -> Option<ClientCut> {
        let shape = self.shape()?;
        let Some(rim) = self.rim else {
            return self.corners.cuts_content().then_some(ClientCut {
                shape,
                offset: (0, 0),
            });
        };
        let (inset, radius) = rim.plate();
        let (ow, oh) = self.outer_size();
        let insets = self.band?;
        Some(ClientCut {
            shape: RoundRect {
                width: ow.saturating_sub(inset.saturating_mul(2)),
                height: oh.saturating_sub(inset.saturating_mul(2)),
                radius,
            },
            offset: (
                insets.left.saturating_sub(inset),
                insets.top.saturating_sub(inset),
            ),
        })
    }

    /// The [`client_cut`](Self::client_cut) across content row `sy`, or `None`
    /// where every client pixel of that row is fully inside it.
    ///
    /// Resolved once for a whole row, so a column costs a coverage lookup
    /// rather than a fresh shape decision — and a row no arc reaches keeps the
    /// unclipped path, which is what lets an opaque run be copied
    /// ([`WindowRow::opaque_run`]) everywhere but the corners.
    fn row_cut(&self, sy: u32) -> Option<RowCut> {
        let cut = self.client_cut()?;
        let (lx0, ly) = (cut.offset.0, sy.saturating_add(cut.offset.1));
        cut.shape.clips_row(ly).then_some(RowCut {
            shape: cut.shape,
            ly,
            lx0,
        })
    }

    /// Move the window to `origin`, returning whether it actually changed
    /// (`false` when it was already there, so the caller marks no damage
    /// for a no-op move).
    pub(crate) fn set_origin(&mut self, origin: Point) -> bool {
        if origin == self.origin {
            return false;
        }
        self.origin = origin;
        true
    }

    /// The client origin, when it is not the one this last answered, taken
    /// as answered: so each move is told once, whichever change made it.
    pub(crate) fn take_client_move(&mut self) -> Option<Point> {
        let now = self.client_rect().origin;
        (self.client_told.replace(now) != Some(now)).then_some(now)
    }

    /// Set the window's opacity, returning whether it actually changed.
    pub(crate) fn set_opacity(&mut self, opacity: u8) -> bool {
        if opacity == self.opacity {
            return false;
        }
        self.opacity = opacity;
        true
    }

    /// Set the window's backdrop-blur radius in logical pixels (`0`
    /// disables the effect), returning whether it actually changed.
    ///
    /// The radius is not clipped to any window extent here: it is a
    /// spread distance, not a coordinate, and a window that is resized
    /// keeps the frosting the app asked for.
    pub(crate) fn set_backdrop_blur(&mut self, radius_px: u16) -> bool {
        if radius_px == self.blur_radius {
            return false;
        }
        self.blur_radius = radius_px;
        true
    }

    /// Set the window's corner style, returning whether it actually changed.
    pub(crate) fn set_corners(&mut self, corners: Corners) -> bool {
        if corners == self.corners {
            return false;
        }
        self.corners = corners;
        true
    }

    /// Show or hide the window, returning whether it actually changed.
    pub(crate) fn set_visible(&mut self, visible: bool) -> bool {
        if visible == self.participation.visible {
            return false;
        }
        self.participation.visible = visible;
        true
    }

    /// Change which of this window's pixels claim the pointer, returning
    /// whether it actually changed.
    ///
    /// Nothing about the window's *pixels* changes, so this marks no damage.
    /// Allow or refuse this window the keyboard and a press-raise. Changes
    /// no pixels, so it marks no damage.
    pub(crate) fn set_focusable(&mut self, focusable: bool) {
        self.participation.focusable = focusable;
    }

    pub(crate) fn set_pointer_catch(&mut self, catch: PointerCatch) -> bool {
        if catch == self.participation.catch {
            return false;
        }
        self.participation.catch = catch;
        true
    }

    /// Whether the window claims the pointer at screen `point`.
    ///
    /// The one answer both hit-test paths ask, so the rectangle test and
    /// the shape test cannot diverge. A [`PointerCatch::Shape`] window is
    /// measured against its *client* rectangle, because its content surface
    /// is what the silhouette is made of; a shaped window whose content is
    /// released claims nothing at all, since it draws nothing and an
    /// invisible window must not swallow clicks.
    #[must_use]
    pub fn claims_pointer(&self, point: Point) -> bool {
        match self.participation.catch {
            PointerCatch::None => false,
            PointerCatch::Bounds => self.bounds().contains(point),
            PointerCatch::Shape => {
                let client = self.client_rect();
                if !client.contains(point) {
                    return false;
                }
                let x = point.x.saturating_sub(client.left());
                let y = point.y.saturating_sub(client.top());
                let (Ok(x), Ok(y)) = (u32::try_from(x), u32::try_from(y)) else {
                    return false;
                };
                self.content_pixel(x, y)
                    .is_some_and(|pixel| pixel.a >= SHAPE_ALPHA_THRESHOLD)
            }
        }
    }

    pub(crate) fn set_cursor_hint(&mut self, cursor: CursorHint) {
        self.cursor = cursor;
    }

    pub(crate) fn set_keyboard(&mut self, mode: KeyboardMode) {
        self.keyboard = mode;
    }

    /// Replace the content pixels with `surface`, adopting its extent as
    /// the window's client size (a replacement may be a different shape),
    /// and hand back the pixels replaced, overwritten, for the caller to drop.
    pub(crate) fn replace_surface(&mut self, surface: Surface) -> Option<Surface> {
        let replaced = self.take_content_wiped();
        self.client_size = (surface.width(), surface.height());
        self.client_resized();
        self.content = Some(Content::Own(surface));
        self.retrack_transparency();
        replaced
    }

    /// Attach, replace, or clear the window's root viewport, re-resolving
    /// the band its bars widen, and answer whether it changed.
    pub(crate) fn set_viewport(
        &mut self,
        viewport: Option<RootViewport>,
        scale: Scale,
        theme: &Theme,
    ) -> bool {
        if viewport == self.viewport {
            return false;
        }
        self.viewport = viewport;
        self.bars.stale = true;
        self.refresh_band(scale, theme);
        true
    }

    /// The window's root viewport, to change.
    pub(crate) fn viewport_mut(&mut self) -> Option<&mut RootViewport> {
        let decorated = self.is_decorated();
        self.viewport.as_mut().filter(|_| decorated)
    }

    /// The window's root viewport while one of its bars holds a press.
    pub(crate) fn viewport_held(&mut self) -> Option<&mut RootViewport> {
        self.viewport_mut().filter(|viewport| viewport.held())
    }

    /// The bars look different: they are drawn again before the next frame.
    pub(crate) const fn bars_changed(&mut self) {
        self.bars.stale = true;
    }

    /// Whether the junction of the bars resizes the window from its corner:
    /// only a resizable window the user can still drag to another size, which
    /// is the one the junction is drawn as a grabber for.
    #[must_use]
    pub fn corner_resizes(&self) -> bool {
        self.declared_resizable() == Some(true) && self.size_state == WindowSizeState::Restored
    }

    /// The root viewport's bars drawn again if they changed since last drawn.
    pub(crate) fn draw_bars(&mut self, scale: Scale, theme: &Theme) {
        if !core::mem::take(&mut self.bars.stale) {
            return;
        }
        let resizable = self.corner_resizes();
        let client = self.local_client();
        match (self.viewport.as_ref(), self.plate) {
            (Some(viewport), Some(plate)) => viewport.draw(
                client,
                (plate, resizable),
                (scale, theme),
                self.bars.drawn.get_or_insert_with(DrawnBars::default),
            ),
            _ => self.bars.drawn = None,
        }
    }

    /// The client rectangle from the window's own top-left.
    fn local_client(&self) -> Rect {
        let (left, top) = self.band.map_or((0, 0), |insets| (insets.left, insets.top));
        Rect::new(
            to_i32(left),
            to_i32(top),
            self.client_size.0,
            self.client_size.1,
        )
    }

    /// The client's extent changed: the bars span it anew.
    fn client_resized(&mut self) {
        if let Some(viewport) = self.viewport.as_mut() {
            viewport.resize(self.client_size);
            self.bars.stale = true;
        }
    }

    /// Attach or replace this window's decoration frame, resolving its band for
    /// the given output `scale`/`theme` so [`Self::bounds`] reflects the outer
    /// rectangle immediately. Passing `None` removes the decoration.
    pub(crate) fn set_frame(&mut self, frame: Option<WindowFrame>, scale: Scale, theme: &Theme) {
        self.frame = frame;
        self.refresh_band(scale, theme);
    }

    /// Re-resolve the decoration band for a new output `scale`/`theme`, so a
    /// runtime DPI or theme change re-sizes the reserved band.
    pub(crate) fn refresh_band(&mut self, scale: Scale, theme: &Theme) {
        if let Some(viewport) = self.viewport.as_mut() {
            viewport.restyle(scale, theme);
        }
        let drawn = self.frame.as_ref().filter(|_| self.is_decorated());
        let (across, down) = self.viewport.as_ref().map_or((0, 0), RootViewport::beside);
        self.band = drawn.map(|f| {
            let insets = f.insets(scale, theme);
            FrameInsets {
                right: insets.right.saturating_add(across),
                bottom: insets.bottom.saturating_add(down),
                ..insets
            }
        });
        self.bars.stale |= self.viewport.is_some();
        self.rim = drawn.map(|f| f.rim(scale, theme));
        // The window's body, the ground a client draws its own content on, so
        // a residue reads as more of the client rather than as frame.
        self.plate = drawn.map(|_| Color::from(theme.palette().surface).premultiply());
    }

    /// Tell its frame what its application supports, the band re-resolved:
    /// whether anything changed.
    pub(crate) fn declare_furniture(
        &mut self,
        declared: WindowFurniture,
        scale: Scale,
        theme: &Theme,
    ) -> bool {
        let Some(frame) = self.frame.as_mut() else {
            return false;
        };
        let mut furniture = frame.furniture();
        if (furniture.closes, furniture.minimizes, frame.titled())
            == (declared.closes, declared.minimizes, declared.titled)
        {
            return false;
        }
        furniture.closes = declared.closes;
        furniture.minimizes = declared.minimizes;
        frame.set_furniture(furniture);
        frame.set_titled(declared.titled);
        self.refresh_band(scale, theme);
        true
    }

    /// Set the decorated window's activation, so the frame rim, title, and
    /// controls redraw under the new state. Returns `false` for an
    /// undecorated window (nothing to activate).
    pub(crate) fn set_frame_active(&mut self, active: bool) -> bool {
        let Some(frame) = self.frame.as_mut() else {
            return false;
        };
        let mut furniture = frame.furniture();
        furniture.activation = activation_for(furniture.activation, active);
        frame.set_furniture(furniture);
        true
    }

    /// Whether marking this window's frame `active` would change what it
    /// draws, or `None` for an undecorated window (nothing to activate).
    pub(crate) fn frame_activation_changes(&self, active: bool) -> Option<bool> {
        let current = self.frame.as_ref()?.furniture().activation;
        Some(activation_for(current, active) != current)
    }

    /// Set the decorated window's title. Returns `false` for an undecorated
    /// window (there is no title bar to label).
    pub(crate) fn set_frame_title(&mut self, title: &str) -> bool {
        let Some(frame) = self.frame.as_mut() else {
            return false;
        };
        frame.title_bar_mut().set_title(title);
        true
    }

    /// The owning application's identity artwork, rasterised at the title
    /// bar's identity-slot side, or `None` when this window has none — an
    /// unidentified window, or an identified one whose picture would not
    /// resolve and so draws its built-in glyph.
    #[must_use]
    pub fn identity_artwork(&self) -> Option<&Surface> {
        self.identity_artwork.as_ref()
    }

    /// Set the decorated window's owning-application identity: the icon class
    /// its title bar reserves a slot for, and the `artwork` to draw there.
    ///
    /// `artwork` must already be rasterised at
    /// [`TitleBar::icon_side`](tairix_controls::TitleBar::icon_side) of the
    /// laid-out title band; `None` leaves the built-in glyph for `identity`.
    /// The identity is the embedder's attestation of who owns the window,
    /// never anything the application claimed. Returns `false` for an
    /// undecorated window (there is no title bar to identify).
    ///
    /// The artwork's dominant colour is resolved here, once, and handed to the
    /// title bar as the hue it washes its band with. This is the only place an
    /// icon's pixels change, so it is the only place that question has a new
    /// answer — re-reading them on a repaint (a hover over a command
    /// re-renders the chrome) would be work whose result cannot have moved.
    /// Greyscale artwork has no hue to lend and leaves the band plain.
    pub(crate) fn set_frame_identity(
        &mut self,
        identity: IconKind,
        artwork: Option<Surface>,
    ) -> bool {
        let Some(frame) = self.frame.as_mut() else {
            return false;
        };
        let bar = frame.title_bar_mut();
        bar.set_identity(Some(identity));
        bar.set_identity_hue(artwork.as_ref().and_then(Surface::dominant_color));
        self.identity_artwork = artwork;
        true
    }

    /// Feed a pointer `event` to this window's decoration furniture (the title
    /// bar and its command controls) so hover and press states advance, and
    /// return the typed [`TitleBarEvent`] it produced. Returns `None` for an
    /// undecorated window — it has no furniture to receive the event.
    pub(crate) fn on_frame_pointer(
        &mut self,
        event: &InputEvent,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) -> Option<TitleBarEvent> {
        let bounds = self.bounds();
        let decorated = self.is_decorated();
        let frame = self.frame.as_mut().filter(|_| decorated)?;
        let title_rect = frame.layout(bounds, scale, theme).title_bar;
        frame
            .title_bar_mut()
            .on_pointer(event, title_rect, scale, theme, damage)
    }

    /// Tell this window's decoration furniture that the pointer has left it,
    /// dropping the hover highlight its title bar was drawing. A no-op for an
    /// undecorated window.
    ///
    /// See [`TitleBar::pointer_left`] for why a leave cannot be expressed as a
    /// pointer sample somewhere else: the pointer is usually still inside the
    /// frame when it stops resting on it, because something was drawn over it.
    ///
    /// [`TitleBar::pointer_left`]: tairix_controls::TitleBar::pointer_left
    pub(crate) fn on_frame_pointer_left(
        &mut self,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) {
        let bounds = self.bounds();
        let decorated = self.is_decorated();
        let Some(frame) = self.frame.as_mut().filter(|_| decorated) else {
            return;
        };
        let title_rect = frame.layout(bounds, scale, theme).title_bar;
        frame
            .title_bar_mut()
            .pointer_left(title_rect, scale, theme, damage);
    }

    /// Feed a key `key` to this window's decoration furniture (the title bar's
    /// command controls: Space/Enter activate the focused control, the arrows
    /// move focus between them) and return the typed [`TitleBarEvent`] it
    /// produced. Returns `None` for an undecorated window.
    pub(crate) fn on_frame_key(
        &mut self,
        key: Key,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) -> Option<TitleBarEvent> {
        let bounds = self.bounds();
        let decorated = self.is_decorated();
        let frame = self.frame.as_mut().filter(|_| decorated)?;
        let title_rect = frame.layout(bounds, scale, theme).title_bar;
        frame
            .title_bar_mut()
            .on_key(key, title_rect, scale, theme, damage)
    }

    /// Toggle a decorated, resizable window between restored and maximized.
    ///
    /// The size toggle is a two-way control and never reaches fullscreen,
    /// so a fullscreen window — which draws no control to press — is left
    /// alone. Everything else is
    /// [`set_size_state`](Self::set_size_state)'s.
    pub(crate) fn toggle_size(
        &mut self,
        screen: Rect,
        work_area: Rect,
        scale: Scale,
        theme: &Theme,
    ) -> Option<(WindowSizeState, Rect)> {
        let target = match self.size_state {
            WindowSizeState::Restored => WindowSizeState::Maximized,
            WindowSizeState::Maximized => WindowSizeState::Restored,
            WindowSizeState::Fullscreen => return None,
        };
        self.set_size_state(target, screen, work_area, scale, theme)
    }

    /// Put a decorated, resizable window into `target`, resizing it to
    /// `screen` for fullscreen and to as much of `work_area` as its
    /// declared resize range allows for maximize, and back to the geometry
    /// it had before it left restored, held inside that range. Returns the new size state and the
    /// resulting client rectangle, or `None` (changing nothing) for an
    /// undecorated window, a non-resizable one or a tool window, a state
    /// already in force, or a resize that fails closed.
    ///
    /// An application whose content stops growing declares a ceiling, and
    /// maximize honours it: "as large as this window is useful" is a better
    /// answer than a screen filled with its dead margin. The window still
    /// takes the work area's origin, exactly as an unconstrained maximize
    /// does, so where a maximized window appears does not depend on whether
    /// it has a ceiling. **Fullscreen does not honour that ceiling**: the
    /// app asked for this state by name rather than for "as large as
    /// useful", and a fullscreen surface short of the scan-out would leave
    /// the desktop showing around it and could not be promoted to one
    /// layer.
    ///
    /// The frame is kept rather than removed while fullscreen, so its
    /// title, identity and activation are exact when it comes back;
    /// [`is_decorated`](Self::is_decorated) is what withdraws it, and the
    /// band, rim, plate and silhouette all follow from that.
    ///
    /// The frame's furniture size is updated in step, so the size-toggle
    /// control shows the *next* action (Restore while maximized, Maximize
    /// while restored) and the decoration is repainted.
    pub(crate) fn set_size_state(
        &mut self,
        target: WindowSizeState,
        screen: Rect,
        work_area: Rect,
        scale: Scale,
        theme: &Theme,
    ) -> Option<(WindowSizeState, Rect)> {
        // The frame's declaration, not the live furniture: a fullscreen
        // window has none, and it still has to be able to leave.
        if !self.frame.as_ref()?.maximizes() || target == self.size_state {
            return None;
        }
        let was = self.size_state;
        let held_restore = self.restore_outer;
        // Read before the state moves: the outer rectangle includes the
        // decoration band, and a window entering fullscreen is about to
        // lose it.
        let outer_before = self.bounds();
        // The target's geometry is measured against the band the window
        // will have *in* that state, so the state moves first: one leaving
        // fullscreen sizes its client inside the band it is about to
        // regain.
        self.size_state = target;
        self.refresh_band(scale, theme);
        if was == WindowSizeState::Restored {
            self.restore_outer = Some(outer_before);
        }
        let outer = match target {
            WindowSizeState::Restored => {
                self.in_range(held_restore.unwrap_or(outer_before), scale, theme)
            }
            WindowSizeState::Maximized => self.in_range(work_area, scale, theme),
            WindowSizeState::Fullscreen => screen,
        };
        if !self.resize_to_outer(outer, scale, theme) {
            // Fail closed: nothing moved, so do not record a state change or
            // strand the saved restore geometry.
            self.size_state = was;
            self.restore_outer = held_restore;
            self.refresh_band(scale, theme);
            return None;
        }
        if target == WindowSizeState::Restored {
            self.restore_outer = None;
        }
        self.show_size_state(target);
        Some((target, self.client_rect()))
    }

    /// Take a maximized window out of maximization where it stands: restored
    /// at the rectangle it has now, holding nothing to restore to. Answers
    /// whether it was maximized.
    ///
    /// What a move or resize of a maximized window does first, so the gesture
    /// works from the geometry on screen and nothing snaps back when it ends.
    pub(crate) fn unmaximize_in_place(&mut self) -> bool {
        if self.size_state != WindowSizeState::Maximized {
            return false;
        }
        self.size_state = WindowSizeState::Restored;
        self.restore_outer = None;
        self.show_size_state(WindowSizeState::Restored);
        true
    }

    /// Put this window back exactly as `placement` recorded it — its size
    /// state, the rectangle it holds to restore to, and its outer rectangle —
    /// answering whether it is there. What cancelling a gesture does.
    pub(crate) fn reinstate(&mut self, placement: &Placement, scale: Scale, theme: &Theme) -> bool {
        if placement.id != self.id() {
            return false;
        }
        let was = (self.size_state, self.restore_outer);
        self.size_state = placement.state;
        self.restore_outer = placement.restore;
        self.refresh_band(scale, theme);
        if self.bounds() != placement.outer && !self.resize_to_outer(placement.outer, scale, theme)
        {
            (self.size_state, self.restore_outer) = was;
            self.refresh_band(scale, theme);
            return false;
        }
        self.show_size_state(placement.state);
        true
    }

    /// Have the frame's size toggle offer the action that leaves `state`.
    fn show_size_state(&mut self, state: WindowSizeState) {
        if let Some(frame) = self.frame.as_mut() {
            let mut furniture = frame.furniture();
            furniture.size = state;
            frame.set_furniture(furniture);
        }
    }

    /// Whether this is a window to its user, which a change of screen keeps in
    /// reach: one with a frame, or whose pixels a client presents. Any other is
    /// a surface the embedder paints and places for itself — a bar, a popover, a
    /// cover over the screen — and stands where it was put.
    pub(crate) const fn is_kept_in_reach(&self) -> bool {
        self.frame.is_some() || self.app_presented
    }

    /// Fit this window to a screen that changed size: a fullscreen window
    /// covers `screen`, a maximized one fills `work_area`, and a restored one
    /// is brought inside `work_area`, shrunk only where it no longer fits. A
    /// geometry held to restore to is brought inside too, so restoring later
    /// cannot strand the window. Answers the size state and new client
    /// rectangle where the client's size changed.
    pub(crate) fn refit(
        &mut self,
        screen: Rect,
        work_area: Rect,
        scale: Scale,
        theme: &Theme,
    ) -> Option<(WindowSizeState, Rect)> {
        if self.is_attached() {
            return None;
        }
        if self.parent().is_some() {
            // A transient is placed by its application and keeps its size;
            // it is only brought back within reach.
            let _ = self.set_origin(self.bounds().clamped_onto(work_area).origin);
            return None;
        }
        if let Some(held) = self.restore_outer {
            self.restore_outer = Some(fit_inside(held, work_area));
        }
        let outer = self.bounds();
        let target = match self.size_state {
            WindowSizeState::Fullscreen => screen,
            WindowSizeState::Maximized => self.in_range(work_area, scale, theme),
            WindowSizeState::Restored if self.declared_resizable() == Some(true) => self
                .in_range(fit_inside(outer, work_area), scale, theme)
                .clamped_onto(work_area),
            WindowSizeState::Restored => outer.clamped_onto(work_area),
        };
        if target == outer {
            return None;
        }
        if (target.width, target.height) == (outer.width, outer.height) {
            let _ = self.set_origin(target.origin);
            return None;
        }
        let client = self.client_rect();
        if !self.resize_to_outer(target, scale, theme) {
            return None;
        }
        let refit = self.client_rect();
        ((refit.width, refit.height) != (client.width, client.height))
            .then_some((self.size_state, refit))
    }

    /// Bring this resizable window inside the size range its application
    /// last declared, reporting the new client rectangle when it had to
    /// change size.
    ///
    /// A restored window keeps its top-left corner, and a floor grows it no
    /// further than the work area or its own extent, whichever is larger: the
    /// range is the application's to state, not a way to spread its window
    /// past the screen unasked. A maximized window is maximized afresh. A
    /// fullscreen window covers the display whatever the range says, and a
    /// fixed one has only its create geometry, so neither is touched.
    pub(crate) fn hold_in_size_range(
        &mut self,
        work_area: Rect,
        scale: Scale,
        theme: &Theme,
    ) -> Option<Rect> {
        if !self.declared_resizable()? {
            return None;
        }
        let outer = self.bounds();
        let target = match self.size_state {
            WindowSizeState::Restored => {
                let held = self.in_range(outer, scale, theme);
                Rect::new(
                    held.left(),
                    held.top(),
                    held.width.min(outer.width.max(work_area.width)),
                    held.height.min(outer.height.max(work_area.height)),
                )
            }
            WindowSizeState::Maximized => self.in_range(work_area, scale, theme),
            WindowSizeState::Fullscreen => return None,
        };
        (target != outer && self.resize_to_outer(target, scale, theme)).then(|| self.client_rect())
    }

    /// `rect` at its own top-left corner, its extent brought inside
    /// [`resize_bounds`](Self::resize_bounds).
    fn in_range(&self, rect: Rect, scale: Scale, theme: &Theme) -> Rect {
        let (width, height) = self
            .resize_bounds(scale, theme)
            .clamp((rect.width, rect.height));
        Rect::new(rect.left(), rect.top(), width, height)
    }

    /// Resize this window so its outer rectangle becomes `new_outer`: the
    /// client size becomes the implied one (the outer extent minus the
    /// reserved frame band), the origin follows the new top-left, and the
    /// decoration is repainted at the new size. Returns `false` (changing
    /// nothing) when the implied client size is empty (fail closed).
    ///
    /// The client's own pixels are left alone: they are the client's to
    /// resize, and it does so by presenting at its new size once the resize
    /// reaches it. Until then the window draws the pixels it has and fills
    /// the rest of the new client area with its own plate, which is what
    /// makes a live resize-grab track the pointer, with no seam against the
    /// decoration, without the client in the loop.
    pub(crate) fn resize_to_outer(&mut self, new_outer: Rect, scale: Scale, theme: &Theme) -> bool {
        let (band_w, band_h) = match self.band {
            Some(insets) => (
                insets.left.saturating_add(insets.right),
                insets.top.saturating_add(insets.bottom),
            ),
            None => (0, 0),
        };
        if !self.set_client_size(
            new_outer.width.saturating_sub(band_w),
            new_outer.height.saturating_sub(band_h),
        ) {
            return false;
        }
        self.origin = new_outer.origin;
        self.refresh_band(scale, theme);
        true
    }

    /// Set this window's client size in place — the origin unchanged —
    /// repainting the decoration at the new size. This is the client-driven
    /// counterpart to [`resize_to_outer`](Self::resize_to_outer) (which
    /// sizes from an outer rectangle and moves the origin): the window
    /// channel's `Resize` hands the session a new *client* content size, so
    /// the compositor takes it directly. Returns `false` (changing nothing)
    /// when the size is empty.
    pub(crate) fn resize_client(
        &mut self,
        client_w: u32,
        client_h: u32,
        scale: Scale,
        theme: &Theme,
    ) -> bool {
        if !self.set_client_size(client_w, client_h) {
            return false;
        }
        self.refresh_band(scale, theme);
        true
    }

    /// Adopt `client_w` × `client_h` as the client extent the window is laid
    /// out from, refusing an empty one — the one definition both
    /// [`resize_to_outer`](Self::resize_to_outer) and
    /// [`resize_client`](Self::resize_client) share.
    fn set_client_size(&mut self, client_w: u32, client_h: u32) -> bool {
        if client_w == 0 || client_h == 0 {
            return false;
        }
        self.client_size = (client_w, client_h);
        self.client_resized();
        true
    }

    /// Render this window's furniture chrome: the [`WindowFrame`] rim, body,
    /// title bar, and command controls, plus a corner resize grabber on a
    /// resizable window, as only the four furniture strips
    /// [`local_furniture_bands`](Self::local_furniture_bands) describes
    /// rather than a surface the size of the whole outer window (see
    /// [`WindowChrome`] for why). The client region between the strips is
    /// never sampled — the compositor draws the content there — and the
    /// rounded rim corners stay transparent so the desktop shows through.
    ///
    /// Returns `None` for an undecorated window, or when the render cannot
    /// allocate: the window then draws its content over the background band
    /// rather than the caller retaining a half-painted frame.
    ///
    /// The result is not stored here. Furniture is derived pixels the
    /// compositor keeps in the shared reclaimable cache every window's
    /// chrome competes for, so the desktop's total is bounded and released
    /// under memory pressure instead of each window pinning its own copy
    /// for as long as it exists.
    pub(crate) fn render_chrome(&self, scale: Scale, theme: &Theme) -> Option<WindowChrome> {
        let frame = self.frame.as_ref()?;
        let bands = self.local_furniture_bands();
        WindowChrome::render(
            frame,
            bands,
            self.outer_size(),
            scale,
            theme,
            self.identity_artwork.as_ref(),
        )
    }

    /// Whether this window has furniture to render at all — the test the
    /// compositor's residency pass uses to skip every undecorated window
    /// before it reaches the cache, so a plain window neither counts as a
    /// miss nor costs a lookup.
    ///
    /// A fullscreen window is not decorated. It keeps its frame value so
    /// the title, identity and activation are exact when it returns, but
    /// nothing draws it, nothing reserves a band for it, and nothing can
    /// press it — this is the one predicate all of that follows from, so
    /// an invisible title bar can never still be hit.
    pub(crate) const fn is_decorated(&self) -> bool {
        self.frame.is_some() && !self.size_state.is_fullscreen()
    }

    /// The reserved furniture bands relative to the window's own outer
    /// top-left (local coordinates: the outer rectangle's corner is
    /// `(0, 0)`) — the top (title), bottom, left, and right strips around
    /// the client — for a decorated window, or four empty rectangles for an
    /// undecorated one.
    ///
    /// This is the single definition of the band geometry: the screen-space
    /// [`furniture_bands`](Self::furniture_bands) translates it by the
    /// window's origin, and [`render_chrome`](Self::render_chrome) paints
    /// directly in this local space, so the four rectangles are derived
    /// once rather than separately in each caller.
    ///
    /// The top and bottom strips reach at least the rim's corner radius, even
    /// where the reserved inset is thinner: a corner arc's rows must be drawn
    /// as *furniture* over their whole width, or the client's square row would
    /// be the only pixels there and the curve the rim traces could not be seen
    /// at all. The side strips take only the rows between them, so no strip
    /// retains a pixel another already holds.
    fn local_furniture_bands(&self) -> [Rect; 4] {
        let Some(insets) = self.band else {
            return [Rect::EMPTY; 4];
        };
        let (ow, oh) = self.outer_size();
        let outer = Rect::new(0, 0, ow, oh);
        let (top_depth, bottom_depth) = self.corner_depths();
        let middle = oh.saturating_sub(top_depth).saturating_sub(bottom_depth);
        let side_top = outer.top().saturating_add_unsigned(top_depth);
        let top = Rect::new(outer.left(), outer.top(), outer.width, top_depth);
        let bottom = Rect::new(
            outer.left(),
            outer.bottom().saturating_sub_unsigned(bottom_depth),
            outer.width,
            bottom_depth,
        );
        let left = Rect::new(outer.left(), side_top, insets.left, middle);
        let right = Rect::new(
            outer.right().saturating_sub_unsigned(insets.right),
            side_top,
            insets.right,
            middle,
        );
        [top, bottom, left, right]
    }

    /// How deep the top and bottom furniture strips are: the reserved inset,
    /// grown to the rim's corner radius where the arc reaches further in than
    /// the inset does, and never past the rows the window has.
    ///
    /// [`decoration_spans`](Self::decoration_spans) maps rows to strips by
    /// exactly these depths, so the pixels rendered and the pixels sampled
    /// cannot disagree.
    fn corner_depths(&self) -> (u32, u32) {
        let Some(insets) = self.band else {
            return (0, 0);
        };
        let (_, oh) = self.outer_size();
        let arc = self.rim.map_or(0, |rim| rim.radius);
        let top = insets.top.max(arc).min(oh);
        let bottom = insets.bottom.max(arc).min(oh.saturating_sub(top));
        (top, bottom)
    }

    /// The reserved furniture bands in screen coordinates — the top (title),
    /// bottom, left, and right strips around the client — for a decorated
    /// window, or four empty rectangles for an undecorated one.
    ///
    /// A furniture-only change (focus flip, title edit, control state) marks
    /// just these bands dirty, so the client area is never needlessly
    /// recomposited (damage stays confined to the furniture).
    pub(crate) fn furniture_bands(&self) -> [Rect; 4] {
        if self.band.is_none() {
            return [Rect::EMPTY; 4];
        }
        self.local_furniture_bands().map(|band| {
            Rect::new(
                self.origin.x.saturating_add(band.left()),
                self.origin.y.saturating_add(band.top()),
                band.width,
                band.height,
            )
        })
    }

    /// The top (title-bar) furniture band in screen coordinates for a decorated
    /// window, or [`Rect::EMPTY`] for an undecorated one — the region a title
    /// change repaints.
    pub(crate) fn title_band(&self) -> Rect {
        match self.band {
            Some(insets) => {
                let outer = self.bounds();
                Rect::new(outer.left(), outer.top(), outer.width, insets.top)
            }
            None => Rect::EMPTY,
        }
    }
}

impl Window {
    /// Where this window sits, as [`Placement`].
    pub(crate) fn placement(&self) -> Placement {
        Placement {
            id: self.id(),
            state: self.size_state,
            outer: self.bounds(),
            restore: self.restore_outer,
        }
    }

    /// Put this window back where `placement` says, in the same size state:
    /// a restored or transient window at its rectangle, a maximized or
    /// fullscreen one holding its rectangle to restore to. Answers whether
    /// its outer rectangle changed.
    pub(crate) fn restore_placement(
        &mut self,
        placement: &Placement,
        scale: Scale,
        theme: &Theme,
    ) -> bool {
        self.restore_outer = placement.restore;
        if self.size_state != WindowSizeState::Restored || self.is_attached() {
            return false;
        }
        let outer = self.bounds();
        if placement.outer == outer {
            return false;
        }
        if (placement.outer.width, placement.outer.height) == (outer.width, outer.height) {
            return self.set_origin(placement.outer.origin);
        }
        self.resize_to_outer(placement.outer, scale, theme)
    }
}

/// Where a window sat, for
/// [`Compositor::restore_placements`](crate::Compositor::restore_placements)
/// to put back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Placement {
    id: WindowId,
    state: WindowSizeState,
    outer: Rect,
    restore: Option<Rect>,
}

impl Placement {
    /// The window this is the placement of.
    #[must_use]
    pub const fn id(&self) -> WindowId {
        self.id
    }

    /// The outer rectangle the window had.
    pub(crate) const fn outer(&self) -> Rect {
        self.outer
    }

    /// Whether a window placed as `self` still rests as `since` left it: in
    /// the same state and holding the same rectangle to restore to, and a
    /// restored one at the same rectangle — a maximized or fullscreen one's
    /// own rectangle follows the screen.
    pub(crate) fn rests_as(&self, since: &Self) -> bool {
        self.id == since.id
            && self.state == since.state
            && self.restore == since.restore
            && (self.state != WindowSizeState::Restored || self.outer == since.outer)
    }
}

/// `rect` no larger than `area` on either axis, moved inside it.
fn fit_inside(rect: Rect, area: Rect) -> Rect {
    Rect::new(
        rect.left(),
        rect.top(),
        rect.width.min(area.width),
        rect.height.min(area.height),
    )
    .clamped_onto(area)
}

/// The activation a frame currently in `current` takes when the window
/// manager marks it `active`.
///
/// Attention requests are a separate client-driven state, so a window that has
/// raised one keeps it while inactive rather than being forced quiet.
fn activation_for(current: WindowActivationState, active: bool) -> WindowActivationState {
    if active {
        WindowActivationState::Active
    } else if current == WindowActivationState::AttentionRequested {
        current
    } else {
        WindowActivationState::Inactive
    }
}

/// One screen row of a window's composited contribution, resolved by
/// [`Window::row`].
///
/// Holds the source row slices this window draws from and the row-constant
/// factors that apply to them, so [`body`](Self::body) is a slice index
/// rather than a fresh layer decision per column.
pub(crate) struct WindowRow<'a> {
    /// Drawable client pixels, the first at screen column `client_x`.
    /// Shorter than `client_cols` where the client has yet to present at the
    /// window's size, and empty where nothing of it is drawable.
    content: ClientRow<'a>,
    /// The view's pixels, opaque, shown in place of the client's.
    view: DecorationSpan<'a>,
    /// The colour the client columns `content` does not reach take — the
    /// frame's plate, or a solid window's fill — or `None` for a row with no
    /// client columns or a window with neither.
    backdrop: Option<Pixel>,
    /// Decoration pixels, from at most two furniture strips (a row is
    /// either in the top or bottom band — one strip, the other span empty —
    /// or crosses the client's own vertical range, where the left and right
    /// side strips each contribute one span). Empty for an undecorated
    /// window.
    decoration: [DecorationSpan<'a>; 2],
    /// The root viewport's bars, over everything else the row draws.
    bars: [DecorationSpan<'a>; 2],
    /// Screen column of `content`'s first pixel.
    client_x: i32,
    /// Columns from `client_x` the client owns: one `content` does not reach
    /// takes `backdrop`, never the decoration behind it.
    client_cols: u32,
    /// Alpha applied to every pixel this row draws.
    opacity: u8,
    /// The clip the client's own pixels meet on this row, or `None` where
    /// every one of them is fully inside it.
    cut: Option<RowCut>,
}

/// One layer of a composited screen row, back to front: a window's own pixels,
/// or the shadow it casts directly beneath them.
pub(crate) enum RowLayer<'a> {
    /// The window's own pixels.
    Body(WindowRow<'a>),
    /// The shadow it casts beneath them.
    Shadow(ShadowRow<'a>),
}

impl RowLayer<'_> {
    /// Blend this layer over `dst`, whose first pixel is screen column
    /// `first_x`, reporting how many pixels it contributed to.
    pub(crate) fn blend_into(&self, dst: &mut [Pixel], first_x: i32, dither: DitherRow) -> u64 {
        match self {
            Self::Body(row) => row.blend_into(dst, first_x, dither),
            Self::Shadow(shadow) => shadow.blend_into(dst, first_x, dither),
        }
    }
}

impl<'a> WindowRow<'a> {
    /// What this row holds at screen column `x`, before it is laid at its
    /// opacity: the client's pixel and the clip's coverage there where `x` is
    /// one of the client's columns, and the decoration's pixel.
    fn body(&self, x: i32) -> Body {
        if let Some(bar) = self.bar_sample(x) {
            return Body {
                client: None,
                furniture: Some(bar),
            };
        }
        let client = x
            .checked_sub(self.client_x)
            .and_then(|d| u32::try_from(d).ok())
            .filter(|&lx| lx < self.client_cols)
            .map(|lx| {
                let coverage = self.cut.map_or(u8::MAX, |cut| cut.coverage(lx));
                let pixel = self.view.sample(x).or_else(|| self.client_pixel(lx));
                (pixel, coverage)
            });
        Body {
            client,
            furniture: self.decoration_sample(x),
        }
    }

    /// This row's client pixel at client column `lx`: the client's own where
    /// it has presented one, else the window's backdrop plate.
    fn client_pixel(&self, lx: u32) -> Option<Pixel> {
        self.content
            .pixel(usize::try_from(lx).ok()?)
            .or(self.backdrop)
    }

    /// The bars' pixel at screen column `x`, where a bar stands there.
    fn bar_sample(&self, x: i32) -> Option<Pixel> {
        self.bars.iter().find_map(|span| span.sample(x))
    }

    /// How many columns from screen column `x` a bar holds, where one does.
    fn bar_rest(&self, x: i32) -> Option<usize> {
        self.bars.iter().find_map(|span| {
            let into = usize::try_from(x.checked_sub(span.x)?).ok()?;
            span.pixels.len().checked_sub(into).filter(|&rest| rest > 0)
        })
    }

    /// The first screen column after `x` at which the view or a bar covers the
    /// client's pixels, if one does.
    fn next_cover(&self, x: i32) -> Option<i32> {
        self.bars
            .iter()
            .chain([&self.view])
            .filter(|span| !span.pixels.is_empty() && span.x > x)
            .map(|span| span.x)
            .min()
    }

    /// The decoration pixel at screen column `x`, from whichever of the row's
    /// two furniture spans holds it.
    fn decoration_sample(&self, x: i32) -> Option<Pixel> {
        self.decoration[0]
            .sample(x)
            .or_else(|| self.decoration[1].sample(x))
    }

    /// Blend this row's contribution over `dst`, whose first pixel is screen
    /// column `first_x`, and report how many columns it contributed to — the
    /// blend count the frame counters read, which counts a contribution
    /// whatever its alpha, exactly as sampling column by column did.
    ///
    /// Outside its rounded corners a window's contribution to a row is three
    /// straight runs — the two furniture strips and the client's own drawable
    /// pixels — laid at a single opacity, so the row is composited a *run* at
    /// a time through the shared span blend rather than a column at a time
    /// through [`body`](Self::body). The arithmetic is the same operator at
    /// the same rounding, a transparent source skipped on either path; what
    /// goes is the per-column layer decision, which is what the composite was
    /// actually spending its time on.
    ///
    /// Two rows keep the column-by-column path, because on them the three runs
    /// are not the whole truth: a row the shape cuts, where coverage varies
    /// across the arc and the frame's own rim takes precedence over the client
    /// beneath it, and the row of a window whose furniture somehow reaches
    /// into its client columns, where that same precedence decides. The second
    /// cannot arise from the furniture bands this window manager lays out — a
    /// strip that overlaps the client is a corner row, and those are cut — so
    /// it is a guard against a layout that has changed rather than a case in
    /// use, and it fails onto the slower path rather than into the wrong
    /// pixels.
    pub(crate) fn blend_into(&self, dst: &mut [Pixel], first_x: i32, dither: DitherRow) -> u64 {
        // Laid one over another, runs at less than full opacity would let
        // what is under a bar or the view show through it.
        let covered = self
            .bars
            .iter()
            .chain([&self.view])
            .any(|span| !span.pixels.is_empty());
        if self.cut.is_some()
            || (covered && self.opacity != u8::MAX)
            || self.decoration.iter().any(|s| self.overlaps_client(s))
        {
            let mut blended = 0;
            for (dst, x) in dst.iter_mut().zip(first_x..) {
                if let Some((src, factor)) = self.body(x).laid(self.opacity) {
                    *dst = src.laid_over(*dst, factor, dither.bias(x.cast_unsigned()));
                    blended += 1;
                }
            }
            return blended;
        }
        let mut blended = 0;
        for (run, at) in self.client_runs() {
            blended += run.blend_into(dst, first_x, at, self.opacity, dither);
        }
        if let Some((backdrop, from, cols)) = self.backdrop_run(self.drawable().len()) {
            blended += fill_run(dst, first_x, backdrop, from, cols, self.opacity, dither);
        }
        let spans = [&self.view].into_iter().chain(&self.decoration);
        for span in spans.chain(&self.bars) {
            blended += blend_run(dst, first_x, span.pixels, span.x, self.opacity, dither);
        }
        blended
    }

    /// The client pixels this row draws, either side of the view over them, each
    /// with the screen column it begins at.
    fn client_runs(&self) -> [(ClientRow<'a>, i32); 2] {
        let content = self.drawable();
        let (from, to) = self.view_columns().unwrap_or((usize::MAX, usize::MAX));
        let at = |column: usize| {
            u32::try_from(column).map_or(i32::MAX, |c| self.client_x.saturating_add_unsigned(c))
        };
        [
            (content.within(0..from), self.client_x),
            (content.within(to..usize::MAX), at(to)),
        ]
    }

    /// The client columns the view covers, where it covers any.
    fn view_columns(&self) -> Option<(usize, usize)> {
        if self.view.pixels.is_empty() {
            return None;
        }
        let from = usize::try_from(self.view.x.checked_sub(self.client_x)?).ok()?;
        Some((from, from.saturating_add(self.view.pixels.len())))
    }

    /// The backdrop plate this row lays after `drawn` client pixels, as
    /// `(colour, screen column it starts at, columns)` — `None` where the
    /// client's own pixels already reach every column it owns, or the window
    /// has no plate.
    fn backdrop_run(&self, drawn: usize) -> Option<(Pixel, i32, usize)> {
        let backdrop = self.backdrop?;
        let cols = usize::try_from(self.client_cols)
            .unwrap_or(usize::MAX)
            .checked_sub(drawn)
            .filter(|rest| *rest > 0)?;
        let from = self
            .client_x
            .saturating_add_unsigned(u32::try_from(drawn).ok()?);
        Some((backdrop, from, cols))
    }

    /// The client pixels this row actually draws: the content row, never
    /// longer than the columns the client owns, so content wider than the
    /// window draws nothing past its client.
    fn drawable(&self) -> ClientRow<'a> {
        self.content
            .within(0..usize::try_from(self.client_cols).unwrap_or(usize::MAX))
    }

    /// Whether `span` reaches any column the client owns, where
    /// [`body`](Self::body) decides between the two by coverage rather than
    /// by position.
    fn overlaps_client(&self, span: &DecorationSpan<'_>) -> bool {
        let Ok(len) = i64::try_from(span.pixels.len()) else {
            return true;
        };
        if len == 0 || self.client_cols == 0 {
            return false;
        }
        let client = i64::from(self.client_x);
        i64::from(span.x) < client + i64::from(self.client_cols) && i64::from(span.x) + len > client
    }

    /// How many columns from screen column `x` towards `limit` cannot begin an
    /// [`opaque_run`](Self::opaque_run), so a caller that has just been
    /// refused one knows how far to compose before asking again.
    ///
    /// Always at least one column, so a caller stepping by it makes progress
    /// whatever it was refused for.
    #[must_use]
    pub(crate) fn blend_len(&self, x: i32, limit: i32) -> usize {
        let all = usize::try_from(i64::from(limit) - i64::from(x)).unwrap_or(0);
        if self.opacity != u8::MAX || self.cut.is_some() {
            return all;
        }
        if let Some(rest) = self.bar_rest(x) {
            return rest.clamp(1, all.max(1));
        }
        let Ok(lx) = usize::try_from(i64::from(x) - i64::from(self.client_x)) else {
            // Before the client's own pixels, where no run can start.
            return usize::try_from(i64::from(self.client_x) - i64::from(x))
                .unwrap_or(all)
                .clamp(1, all.max(1));
        };
        // What covers the client's pixels further along can begin one.
        let covered = self
            .next_cover(x)
            .and_then(|cover| usize::try_from(i64::from(cover) - i64::from(x)).ok())
            .map_or(all, |cover| cover.min(all));
        // Past the client's own pixels only the plate or fill can begin one,
        // and where it does not, nothing further along the row can.
        let span = self.drawable().within(lx..usize::MAX);
        let short = if span.is_empty() {
            all
        } else {
            span.leading_translucent()
        };
        short.min(covered).clamp(1, all.max(1))
    }

    /// The longest run this row lays from screen column `x` towards `limit`
    /// whose every pixel replaces whatever is beneath it exactly, or `None`
    /// when the pixel at `x` is not one.
    ///
    /// A caller may lay such a run and skip every layer below it without
    /// changing one byte of the result, because *over* with a fully opaque
    /// source is the source. Three things must hold, and they are the only
    /// three: full window opacity and no clip on the row (either would scale
    /// or drop the pixel), and a source alpha of 255. The client's own pixels
    /// and the view's qualify, and past them the plate or fill the rest of its
    /// columns take, where none of the window's furniture reaches into them —
    /// furniture is left to the general blend, which keeps this a loop
    /// specialisation rather than a second blend.
    #[must_use]
    pub(crate) fn opaque_run(&self, x: i32, limit: i32) -> Option<OpaqueRun<'a>> {
        if self.opacity != u8::MAX || self.cut.is_some() || self.bar_rest(x).is_some() {
            return None;
        }
        // A run stops where a bar or the view over it begins.
        let limit = self.next_cover(x).map_or(limit, |cover| cover.min(limit));
        let start = usize::try_from(x.checked_sub(self.client_x)?).ok()?;
        let end = usize::try_from(limit.checked_sub(self.client_x)?).ok()?;
        let opaque = |span: ClientRow<'a>| {
            let run = span.within(0..span.leading_opaque());
            (!run.is_empty()).then_some(OpaqueRun::Pixels(run))
        };
        if let Some((from, to)) = self
            .view_columns()
            .filter(|(from, to)| (*from..*to).contains(&start))
        {
            let shown = ClientRow::Own(self.view.pixels);
            return opaque(shown.within(start - from..end.min(to).saturating_sub(from)));
        }
        let cols = usize::try_from(self.client_cols).unwrap_or(usize::MAX);
        let drawable = cols.min(self.content.len());
        if start < drawable {
            return opaque(self.content.within(start..end.min(drawable)));
        }
        let colour = self.backdrop.filter(|colour| colour.a == u8::MAX)?;
        if self
            .decoration
            .iter()
            .any(|span| self.overlaps_client(span))
        {
            return None;
        }
        let len = end.min(cols).checked_sub(start).filter(|&len| len > 0)?;
        Some(OpaqueRun::Fill(colour, len))
    }
}

/// A run of a row that replaces everything beneath it exactly
/// ([`WindowRow::opaque_run`]).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum OpaqueRun<'a> {
    /// The client's own opaque pixels, or its view's, copied.
    Pixels(ClientRow<'a>),
    /// Columns of one opaque colour: the plate or fill the client's pixels
    /// stop short of, laid as a fill.
    Fill(Pixel, usize),
}

impl OpaqueRun<'_> {
    /// How many columns it lays.
    #[must_use]
    pub(crate) const fn len(&self) -> usize {
        match self {
            Self::Pixels(run) => run.len(),
            Self::Fill(_, len) => *len,
        }
    }

    /// The run cut to no more than `cols` columns.
    #[must_use]
    pub(crate) fn within(self, cols: usize) -> Self {
        match self {
            Self::Pixels(run) => Self::Pixels(run.within(0..cols)),
            Self::Fill(colour, len) => Self::Fill(colour, len.min(cols)),
        }
    }
}

/// One furniture strip's contribution to a screen row: its pixels, the
/// first at screen column `x`. Empty when the row draws nothing from that
/// strip.
#[derive(Copy, Clone)]
struct DecorationSpan<'a> {
    pixels: &'a [Pixel],
    x: i32,
}

impl<'a> DecorationSpan<'a> {
    /// The span that contributes nothing.
    const EMPTY: Self = Self { pixels: &[], x: 0 };

    const fn new(pixels: &'a [Pixel], x: i32) -> Self {
        Self { pixels, x }
    }

    /// The pixel at screen column `x`, or `None` outside this span.
    fn sample(&self, x: i32) -> Option<Pixel> {
        let lx = x
            .checked_sub(self.x)
            .and_then(|d| usize::try_from(d).ok())?;
        self.pixels.get(lx).copied()
    }
}

/// The shape a window's client pixels are clipped to, and where the client
/// sits inside it: `offset` is the client's top-left in the shape's own
/// coordinates, which is the rim thickness in from the outer rectangle for a
/// decorated window and nothing at all for a plain one.
#[derive(Copy, Clone)]
struct ClientCut {
    shape: RoundRect,
    offset: (u32, u32),
}

/// One content row of a window's [`ClientCut`], addressed in client columns:
/// both `ly` and `lx0` are already in the shape's own coordinates, so a column
/// costs one addition and one coverage lookup.
#[derive(Copy, Clone)]
pub(crate) struct RowCut {
    shape: RoundRect,
    /// This row in the shape's own coordinates.
    ly: u32,
    /// The shape column the client's first pixel sits at.
    lx0: u32,
}

impl RowCut {
    /// Coverage in `0..=255` for client column `lx` of this row.
    pub(crate) fn coverage(self, lx: u32) -> u8 {
        self.shape.coverage(lx.saturating_add(self.lx0), self.ly)
    }
}

#[cfg(test)]
#[path = "window_tests.rs"]
mod tests;
