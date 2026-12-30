//! The display's hardware planes: windows on layers its engine composites,
//! and the pointer on its cursor plane.
//!
//! A layered present shows a *base* — the frame, holding the desktop and every
//! window below the lowest layer, composited in software as ever — and above
//! it the windows' layers, each in two buffers the display allocated. A layer
//! is one of three kinds:
//!
//! * **Free** — a window baked alone over nothing: content, furniture, corner
//!   coverage and shadow. The engine blends whatever of it is not opaque, and
//!   moving it is a new destination, not a composite. Where its client drew its
//!   newest frame in memory the display lent it, the layer is that frame, named
//!   where it lies.
//! * **Frost** — beneath a frosted window's free layer, opaque, what its own
//!   pixels are blended over: its retained field, the blur over a rectangle
//!   larger than the window, with the window's shape mixed at its corners, of
//!   which the engine shows the window's rectangle. It is baked from the field,
//!   so a move inside the field re-bakes only the corners.
//! * **Flattened** — a window translucent as a whole, baked as the software
//!   composite of its footprint over everything beneath it, the window
//!   included, opaque. It is re-baked wherever anything beneath it changes.
//!
//! The back buffer holds at each pixel the composite the frame or layer
//! showing it needs: every window below the lowest layer, within a flattened
//! footprint every window up to that one, and at a frost's corners every window
//! below its own and that window's frost. These composite zones never overlap
//! and never cross a frosted window of the base, so no composite is cut
//! through a frost. The base's damage excludes every zone, which hides it, so
//! the display is never handed pixels it cannot show and no zone is encoded
//! into the frame; a zone that moves off them, or a layer given back, marks
//! them first.
//!
//! A layer's two buffers alternate: the engine shows one while what changed is
//! baked into the other, so it never reads a buffer being written. A frame
//! with nothing new presents nothing.

use alloc::boxed::Box;
use alloc::vec::Vec;

use tairix_abi::driver::display::{
    AccelCaps, AccelLayer, BufferId, DamageRect, MAX_ACCEL_LAYERS, MAX_DAMAGE_RECTS,
};
use tairix_abi::DriverError;
use tairix_display::{damage_list, Base, BaseFrame, ChannelOrder, LayerPresenter, Presenter};
use tairix_inline::ArrayVec;
use tairix_parallel::JobRunner;

use super::{
    compose_row, encode_segment, resolve_chrome, window_layers, Compositor, Planned, Presentation,
    RowLayers, RowRound, RowTargets, Scanout, ShownBy, MIN_PARALLEL_BAND_PX,
};
use crate::chrome::WindowChrome;
use crate::color::{Color, DitherRow, Pixel};
use crate::frost::{self, FrostField};
use crate::geometry::{Point, Rect, Region};
use crate::pointer::{PointerRoute, Sprite, SpriteRun, MAX_OWED, MAX_SPRITES};
use crate::shadow::ShadowKit;
use crate::surface::{blend_run, Surface};
use crate::view::View;
use crate::window::{RowLayer, Window, WindowId};

/// How a window's layer is baked.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Role {
    /// The window alone over nothing.
    Free,
    /// Everything beneath the window and the window, composited and opaque.
    Flattened,
    /// Everything beneath the window's rectangle with its frost applied,
    /// opaque, beneath the window's own free layer.
    Frost,
    /// The window's view, the picture its client hands over, above its free
    /// layer: the engine enlarges it from the picture's size, which the layer
    /// holds, to the placement it shows.
    View,
    /// The window's newest frame, in memory the display lent its client: named
    /// where it lies, opaque.
    AsItLies,
}

impl Role {
    /// Whether the layer is baked from the back buffer's composite, which is
    /// opaque across it, rather than from its window alone.
    const fn is_composite(self) -> bool {
        matches!(self, Self::Flattened | Self::Frost)
    }
}

/// How deep the frame composites a part of the screen.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) enum Depth {
    /// Every window below this z-index.
    Below(usize),
    /// Every window below this z-index, and that window's frost.
    Frost(usize),
}

/// What a layer shows.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Source {
    Window(WindowId, Role),
    Pointer,
    /// The desktop composed smaller than its output, which the engine scales
    /// onto it.
    Desktop,
}

/// What a layered present shows beneath its window layers.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Shape {
    /// The frame, as the whole output.
    Based,
    /// Nothing: the one window layer covers the output.
    Promoted,
    /// The desktop's own layer, scaled onto the output.
    Desktop,
    /// No layer at all: the engine's own black is the topmost window, solid
    /// black across the output.
    Blank,
}

impl Shape {
    /// Whether nothing of the base can be seen, so its damage is held rather
    /// than composited.
    const fn hides_base(self) -> bool {
        matches!(self, Self::Promoted | Self::Blank)
    }
}

/// One of a layer's two buffers and what it lacks, in the layer's own pixels.
struct Held {
    id: BufferId,
    stale: Region,
}

/// Where the engine reads a layer's pixels.
enum Backing {
    /// Buffers of the layer's own.
    Baked(Box<Baked>),
    /// A frame its window's client drew.
    Named(BufferId),
}

/// A layer's own two buffers, baked into in turn.
struct Baked {
    held: [Held; 2],
    /// The buffer the engine shows, once one was presented.
    shown: Option<usize>,
    /// The buffer baked for the next present, while it is not yet shown.
    staged: Option<usize>,
}

impl Baked {
    /// The buffer the next present names.
    const fn current(&self) -> Option<usize> {
        match self.staged {
            Some(staged) => Some(staged),
            None => self.shown,
        }
    }

    /// The buffer to bake into before the next present; `None` when the one
    /// it names already holds everything. Never the buffer the engine shows.
    fn target(&self) -> Option<usize> {
        match self.current() {
            Some(current) if self.held[current].stale.is_empty() => None,
            _ => Some(self.shown.map_or(0, |shown| 1 - shown)),
        }
    }
}

/// The buffer a layer at `at` is baked into for the next present.
struct Baking<'l> {
    at: Rect,
    held: &'l mut Held,
    target: usize,
    staged: &'l mut Option<usize>,
}

impl Baking<'_> {
    /// Everything it lacked was drawn into it: `engine`'s display is to read it, and
    /// the next present to name it.
    ///
    /// # Errors
    ///
    /// The engine's refusal, which leaves it lacking what it did.
    fn done(self, engine: &mut dyn LayerPresenter) -> Result<(), DriverError> {
        engine.settle(self.held.id, self.held.stale.rects())?;
        self.held.stale.clear();
        *self.staged = Some(self.target);
        Ok(())
    }
}

/// The least side the pointer's layer is given: a cursor alone fits.
const POINTER_LAYER_MIN: u32 = 64;

/// The side of the pointer's buffer a length of it is cut from: a power of
/// two, so a pointer growing across a gesture is given a few buffers rather
/// than one a frame.
const fn pointer_side(length: u32) -> u32 {
    let length = if length < POINTER_LAYER_MIN {
        POINTER_LAYER_MIN
    } else {
        length
    };
    match length.checked_next_power_of_two() {
        Some(side) => side,
        None => u32::MAX,
    }
}

/// The buffers the pointer's layer at `bounds` is cut from, or `None` past
/// what `caps` lets a layer be.
fn pointer_capacity(bounds: Rect, caps: &AccelCaps) -> Option<(u32, u32)> {
    let side = |length: u32, max: u32| (length <= max).then(|| pointer_side(length).min(max));
    Some((
        side(bounds.width, caps.max_width_px)?,
        side(bounds.height, caps.max_height_px)?,
    ))
}

/// What the display refused, each kept until what was asked for changes, so
/// a refusal costs one request rather than one a frame.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Refusals {
    /// The engine refused a stack it can never take: the output stays on the
    /// composited path until its mode changes.
    stack: bool,
    /// The pointer shape the cursor plane refused.
    plane: Option<u64>,
    /// The window, at the size, the engine could not give a layer: its
    /// buffers, or room in a stack it composites at once.
    window: Option<(WindowId, (u32, u32))>,
    /// The frosted window, at its rectangle's size, the engine could not give
    /// its frost's buffers: it is flattened instead.
    frost: Option<(WindowId, (u32, u32))>,
    /// The buffers the engine could not give the pointer's layer.
    pointer: Option<(u32, u32)>,
    /// The size the engine could not give the scaled desktop's layer.
    desktop: Option<(u32, u32)>,
    /// The view the engine could not give a layer: it is enlarged in
    /// software until its picture or the size it is shown at changes.
    view: Option<RefusedView>,
    /// The display holds no frame of its own to draw a frame into: one is
    /// composed into the compositor's own and handed over instead, until a
    /// new sink arrives.
    pub(super) drawn: bool,
}

/// A view the engine could not give a layer: its window, its picture's size,
/// and the size it was shown at.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct RefusedView {
    window: WindowId,
    picture: (u32, u32),
    shown: (u32, u32),
}

impl Refusals {
    /// Nothing refused.
    pub(super) const NONE: Self = Self {
        stack: false,
        plane: None,
        window: None,
        frost: None,
        pointer: None,
        desktop: None,
        view: None,
        drawn: false,
    };
}

/// A layer the engine shows.
struct Layer {
    source: Source,
    /// Where the layer's pixels lie on screen.
    at: Rect,
    /// What of `at` the engine shows: all of it, but for a frost layer, which
    /// holds its window's whole field and shows the window's rectangle of it.
    shows: Rect,
    /// The corners a frost layer's buffers hold its window's shape mixed at,
    /// in screen coordinates.
    corners: [Rect; 4],
    /// Its buffers' size: a window's own, or what the pointer's is cut from.
    capacity: (u32, u32),
    backing: Backing,
    /// Where the layer was last presented.
    presented_at: Option<Point>,
    /// The pointer overlay's shape a pointer layer holds.
    shape: Option<u64>,
}

impl Layer {
    /// A layer of `source` at `at` showing `shows` of it, both buffers of
    /// `capacity` taken from `engine`.
    fn new(
        engine: &mut dyn LayerPresenter,
        source: Source,
        (at, shows): (Rect, Rect),
        capacity: (u32, u32),
    ) -> Result<Self, DriverError> {
        let (width, height) = capacity;
        let first = engine.alloc(width, height)?;
        let second = engine.alloc(width, height).inspect_err(|_| {
            let _ = engine.free(first);
        })?;
        let all_stale = |id| {
            let mut stale = Region::new();
            stale.add(Rect::new(0, 0, at.width, at.height));
            Held { id, stale }
        };
        let baked = Baked {
            held: [all_stale(first), all_stale(second)],
            shown: None,
            staged: None,
        };
        let backing = Backing::Baked(Box::new(baked));
        Ok(Self::backed(source, (at, shows), capacity, backing))
    }

    /// A layer of `source` at `at` showing `shows` of it: `frame`, where it lies.
    const fn named(source: Source, (at, shows): (Rect, Rect), frame: BufferId) -> Self {
        let capacity = (at.width, at.height);
        Self::backed(source, (at, shows), capacity, Backing::Named(frame))
    }

    const fn backed(
        source: Source,
        (at, shows): (Rect, Rect),
        capacity: (u32, u32),
        backing: Backing,
    ) -> Self {
        Self {
            source,
            at,
            shows,
            corners: [Rect::EMPTY; 4],
            capacity,
            backing,
            presented_at: None,
            shape: None,
        }
    }

    const fn window(&self) -> Option<WindowId> {
        match self.source {
            Source::Window(id, _) => Some(id),
            Source::Pointer | Source::Desktop => None,
        }
    }

    const fn role(&self) -> Option<Role> {
        match self.source {
            Source::Window(_, role) => Some(role),
            Source::Pointer | Source::Desktop => None,
        }
    }

    /// Whether it is its window alone over nothing, baked or as it lies.
    const fn is_free(&self) -> bool {
        matches!(self.role(), Some(Role::Free | Role::AsItLies))
    }

    /// Whether the layer's buffers show `at` as they are: a window's exactly,
    /// the pointer's within them while they are not far outgrown.
    const fn fits(&self, at: Rect) -> bool {
        let (width, height) = self.capacity;
        match self.source {
            Source::Pointer => {
                at.width <= width
                    && at.height <= height
                    && width <= pointer_side(at.width).saturating_mul(4)
                    && height <= pointer_side(at.height).saturating_mul(4)
            }
            Source::Window(..) | Source::Desktop => width == at.width && height == at.height,
        }
    }

    /// Give its buffers back: a frame it named is another's to free.
    fn free(self, engine: &mut dyn LayerPresenter) {
        if let Backing::Baked(baked) = self.backing {
            for held in baked.held {
                let _ = engine.free(held.id);
            }
        }
    }

    /// Owe the engine a change to what it shows: `lacks` adds it to what each of the
    /// layer's own buffers lacks, and a frame it names is to be named again.
    fn owe(&mut self, mut lacks: impl FnMut(&mut Region)) {
        match &mut self.backing {
            Backing::Baked(baked) => {
                for held in &mut baked.held {
                    lacks(&mut held.stale);
                }
            }
            Backing::Named(_) => self.presented_at = None,
        }
    }

    /// Whether `engine` holds what the layer's pixels are read from.
    fn held_by(&self, engine: &dyn LayerPresenter) -> bool {
        match &self.backing {
            Backing::Baked(baked) => baked.held.iter().all(|held| engine.holds(held.id)),
            Backing::Named(frame) => engine.holds(*frame),
        }
    }

    /// Name `newest` from the next present on, where it names a frame.
    const fn name(&mut self, newest: BufferId) {
        if let Backing::Named(frame) = &mut self.backing {
            *frame = newest;
        }
    }

    /// The pixels the layer shows at screen rectangle `rect` changed.
    fn dirty(&mut self, rect: Rect) {
        let hit = rect.intersection(&self.at);
        if hit.is_empty() {
            return;
        }
        let local = Rect::new(
            hit.left().saturating_sub(self.at.left()),
            hit.top().saturating_sub(self.at.top()),
            hit.width,
            hit.height,
        );
        self.owe(|stale| stale.add(local));
    }

    /// [`dirty`](Self::dirty) for every pixel of `region`, worked out in
    /// `local`.
    fn dirty_region(&mut self, region: &Region, local: &mut Region) {
        local.clone_from(region);
        local.clip(self.at);
        local.translate(
            self.at.left().saturating_neg(),
            self.at.top().saturating_neg(),
        );
        if !local.is_empty() {
            self.owe(|stale| stale.add_region(local));
        }
    }

    fn dirty_all(&mut self) {
        let whole = Rect::new(0, 0, self.at.width, self.at.height);
        self.owe(|stale| {
            stale.clear();
            stale.add(whole);
        });
    }

    /// The buffer to bake into before the next present, `None` where the one it
    /// names lacks nothing.
    fn baking(&mut self) -> Option<Baking<'_>> {
        let Backing::Baked(baked) = &mut self.backing else {
            return None;
        };
        let target = baked.target()?;
        Some(Baking {
            at: self.at,
            held: &mut baked.held[target],
            target,
            staged: &mut baked.staged,
        })
    }

    /// Whether the next present is to bake it.
    fn lacks(&self) -> bool {
        matches!(&self.backing, Backing::Baked(baked) if baked.target().is_some())
    }

    /// Whether a present would change what the engine shows of this layer.
    fn owes(&self) -> bool {
        let baked = match &self.backing {
            Backing::Baked(baked) => baked.target().is_some() || baked.staged.is_some(),
            Backing::Named(_) => false,
        };
        baked || self.presented_at != Some(self.at.origin)
    }

    /// The buffer the next present names, `None` before one was baked.
    fn names(&self) -> Option<BufferId> {
        match &self.backing {
            Backing::Baked(baked) => Some(baked.held.get(baked.current()?)?.id),
            Backing::Named(frame) => Some(*frame),
        }
    }

    /// The layer as the engine is to show it at `opacity`, `output` the
    /// screen a desktop layer is scaled onto.
    fn as_accel(&self, output: (u32, u32), opacity: u8) -> Option<AccelLayer> {
        let buffer = self.names()?;
        if self.role() == Some(Role::View) {
            return Some(AccelLayer {
                buffer,
                src: DamageRect {
                    x: 0,
                    y: 0,
                    width_px: self.at.width,
                    height_px: self.at.height,
                },
                dst_x: self.shows.left(),
                dst_y: self.shows.top(),
                dst_width_px: self.shows.width,
                dst_height_px: self.shows.height,
                opacity,
                opaque: false,
            });
        }
        let shows = self.shows.intersection(&self.at);
        let (dst_width_px, dst_height_px) = match self.source {
            Source::Desktop => output,
            Source::Window(..) | Source::Pointer => (shows.width, shows.height),
        };
        let offset = |from: i32, to: i32| u32::try_from(to.saturating_sub(from)).ok();
        // Its client may write any alpha into a frame no CPU reads. Short of full
        // opacity it is a fade's lone layer, over nothing but the engine's black,
        // where alpha shows nothing.
        let opaque = self.role() == Some(Role::AsItLies) && opacity == u8::MAX;
        Some(AccelLayer {
            buffer,
            src: DamageRect {
                x: offset(self.at.left(), shows.left())?,
                y: offset(self.at.top(), shows.top())?,
                width_px: shows.width,
                height_px: shows.height,
            },
            dst_x: shows.left(),
            dst_y: shows.top(),
            dst_width_px,
            dst_height_px,
            opacity,
            opaque,
        })
    }

    /// The present naming this layer reached the display.
    fn presented(&mut self) {
        if let Backing::Baked(baked) = &mut self.backing {
            baked.shown = baked.current();
            baked.staged = None;
        }
        self.presented_at = Some(self.at.origin);
    }
}

/// A window's layer in a plan: how it is baked, what of the screen it shows,
/// and the rectangle its buffers hold — the same, but for a frost layer, which
/// holds its window's whole field.
#[derive(Copy, Clone)]
struct Laid {
    role: Role,
    shows: Rect,
    holds: Rect,
}

impl Laid {
    /// A layer holding exactly what it shows.
    const fn showing(role: Role, rect: Rect) -> Self {
        Self {
            role,
            shows: rect,
            holds: rect,
        }
    }
}

/// Which windows a present puts on layers, and what lies beneath them.
struct Plan {
    /// The z-index of the lowest window on a layer, below which every window
    /// is the base's.
    split: usize,
    /// The windows on layers, bottom to top, each with how it is laid.
    windows: ArrayVec<(WindowId, Laid), MAX_ACCEL_LAYERS>,
    shape: Shape,
}

/// The layers the last layered present left on the display.
pub(super) struct Stack {
    /// The window layers bottom to top, then the pointer's; or the desktop's
    /// alone.
    layers: Vec<Layer>,
    split: usize,
    shape: Shape,
    /// Damage the base owes while a promoted window covers it.
    hidden: Region,
    /// What of a frame's composed region the base shows, held for its buffer.
    shown: Region,
    /// The layers' other vector, which each reconcile builds the next stack
    /// in, so a layered frame allocates none.
    spare: Vec<Layer>,
    /// The reveal the display was last shown the stack at as it stands, or
    /// `None` once its make-up changed or a sink arrived that has seen none of
    /// it.
    presented_at: Option<u8>,
}

impl Stack {
    const fn new(split: usize) -> Self {
        Self {
            layers: Vec::new(),
            split,
            shape: Shape::Based,
            hidden: Region::new(),
            shown: Region::new(),
            spare: Vec::new(),
            presented_at: None,
        }
    }

    /// `composed` less every composite layer's rectangle: a composite layer is
    /// opaque across all of it, so the base beneath can never be seen there.
    /// A free layer hides nothing, since its content may be fully transparent
    /// anywhere.
    fn shown_of(&mut self, composed: &Region) -> &Region {
        let Self { layers, shown, .. } = self;
        shown.clone_from(composed);
        for layer in layers.iter() {
            if layer.role().is_some_and(Role::is_composite) {
                shown.subtract(layer.shows);
            }
        }
        shown
    }

    /// Whether `engine` holds every buffer, which a display since replaced
    /// does not.
    fn held_by(&self, engine: &dyn LayerPresenter) -> bool {
        self.layers.iter().all(|layer| layer.held_by(engine))
    }

    fn free(self, engine: &mut dyn LayerPresenter) {
        for layer in self.layers {
            layer.free(engine);
        }
    }
}

/// What the cursor plane was last given: the pointer's shape, where its hot
/// spot is, and where it is to go once [moved](Compositor::move_plane).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(super) struct PlaneShown {
    shape: u64,
    at: Point,
    due: Point,
}

/// What changed about a window a free layer shows.
#[derive(Copy, Clone)]
pub(super) enum Change<'a> {
    /// Its pixels, within a screen rectangle.
    Pixels(Rect),
    /// Its pixels, within a screen region.
    Region(&'a Region),
    /// Anything that may reach all of them.
    Whole,
    /// Its place, and nothing else.
    Moved,
}

impl Compositor {
    /// Take a change to window `id` as its free layer's own, damaging only the
    /// composite zones above it, which read it, and its own frost where a move
    /// or a whole change shifts it, and owing the change itself to an armed
    /// capture, which no damage of the base carries. Answers whether `id` has
    /// a free layer; any other window's change is the caller's to mark.
    pub(super) fn route_to_layer(
        &mut self,
        id: WindowId,
        change: Change<'_>,
        footprints: [Rect; 2],
    ) -> bool {
        let screen = self.screen_rect();
        let Some(stack) = self.layers.as_mut() else {
            return false;
        };
        let Some(at) = stack
            .layers
            .iter()
            .position(|layer| layer.window() == Some(id) && layer.is_free())
        else {
            return false;
        };
        let reach = self.shadow.reach();
        let placed = self
            .windows
            .iter()
            .find(|window| window.id() == id)
            .map(|window| {
                (
                    window.footprint(reach),
                    window.bounds().intersection(&screen),
                )
            });
        let footprint = placed.map(|(footprint, _)| footprint);
        let mut flattened: ArrayVec<Rect, MAX_ACCEL_LAYERS> = ArrayVec::new();
        for above in stack.layers.iter().skip(at.saturating_add(1)) {
            if above.role() == Some(Role::Flattened) {
                let _ = flattened.try_push(above.shows);
            }
        }
        let frost = stack
            .layers
            .iter()
            .find(|layer| layer.source == Source::Window(id, Role::Frost))
            .map(|layer| layer.shows);
        if let Some(layer) = stack.layers.get_mut(at) {
            match change {
                Change::Pixels(rect) => layer.dirty(rect),
                Change::Region(region) => layer.dirty_region(region, &mut self.routed),
                Change::Whole => layer.dirty_all(),
                Change::Moved => {}
            }
            // A layer of the wrong size is replaced by the next plan.
            if let Some(footprint) = footprint.filter(|footprint| layer.fits(*footprint)) {
                layer.at.origin = footprint.origin;
            }
        }
        if let Change::Region(region) = change {
            self.tap_changed_region(region);
        } else {
            for rect in footprints {
                self.tap_changed(rect);
            }
        }
        // Every frost above reads this window's pixels, whatever layer it
        // rides, and a flattened footprint above composes them in.
        let from = self.index_of(id).map_or(0, |index| index.saturating_add(1));
        if let Change::Region(region) = change {
            let mut hit = core::mem::take(&mut self.routed);
            for &rect in region.rects() {
                self.stale_frosts_from(rect, from);
            }
            for zone in flattened {
                hit.clone_from(region);
                hit.clip(zone);
                self.damage.add_region(&hit);
            }
            self.routed = hit;
            return true;
        }
        for rect in footprints {
            self.stale_frosts_from(rect, from);
            for zone in &flattened {
                self.damage.add(rect.intersection(zone));
            }
        }
        // The frost's layer shows where its window now lies, its corners
        // composed there, and leaves the base beneath where it lay.
        if let (Some(was), Some((_, now)), Change::Moved | Change::Whole) = (frost, placed, change)
        {
            self.damage.add(was);
            self.damage.add(now);
        }
        true
    }

    /// Stale every free layer whole: the theme or density its window's
    /// furniture and shadow are baked from changed, which no window's own
    /// damage reports.
    pub(super) fn restyle_free_layers(&mut self) {
        for layer in self.layers.iter_mut().flat_map(|stack| &mut stack.layers) {
            if layer.role() == Some(Role::Free) {
                layer.dirty_all();
            }
        }
    }

    /// Whether the layers owe the display a present that the base's damage
    /// does not already ask for.
    pub(super) fn layers_owe(&self) -> bool {
        let Some(stack) = &self.layers else {
            return false;
        };
        let shape = self.pointer.shape();
        let bounds = self.pointer.sprite_bounds();
        let wants_pointer = self.pointer.route() == PointerRoute::Layer && bounds.is_some();
        let has_pointer = stack
            .layers
            .iter()
            .any(|layer| layer.source == Source::Pointer);
        wants_pointer != has_pointer
            || stack.layers.iter().any(|layer| match layer.source {
                Source::Pointer => {
                    layer.owes()
                        || layer.shape != Some(shape)
                        || bounds.is_none_or(|bounds| bounds != layer.at)
                }
                Source::Window(..) | Source::Desktop => layer.owes(),
            })
    }

    /// The depth each pixel is composited to this frame: below `.0` on the
    /// base, and each composite zone's own depth within it.
    pub(super) fn layer_depths(&self) -> (usize, ArrayVec<(Rect, Depth, usize), MAX_ACCEL_LAYERS>) {
        let mut zones = ArrayVec::new();
        let Some(stack) = self
            .layers
            .as_ref()
            .filter(|stack| stack.shape == Shape::Based)
        else {
            return (usize::MAX, zones);
        };
        for (at, layer) in stack.layers.iter().enumerate() {
            let Source::Window(id, role) = layer.source else {
                continue;
            };
            let Some(index) = self.index_of(id) else {
                continue;
            };
            let depth = match role {
                Role::Free | Role::View | Role::AsItLies => continue,
                Role::Flattened => Depth::Below(index.saturating_add(1)),
                Role::Frost => Depth::Frost(index),
            };
            let _ = zones.try_push((layer.shows, depth, at));
        }
        (stack.split, zones)
    }

    /// Owe the display the stack as it stands: a sink arrived that has seen
    /// none of it.
    pub(super) fn unpresent_layers(&mut self) {
        if let Some(stack) = self.layers.as_mut() {
            stack.presented_at = None;
        }
    }

    /// Whether the engine scales the desktop onto the output, so the frame
    /// is not resampled.
    pub(super) fn scaled_in_hardware(&self) -> bool {
        self.layers
            .as_ref()
            .is_some_and(|stack| stack.shape == Shape::Desktop)
    }

    /// Give the layers back, owing the frame everything they showed: the next
    /// composite draws those windows and the pointer into it again. `engine`
    /// is the display that allocated them, or `None` where it is gone.
    pub(super) fn leave_layers(&mut self, engine: Option<&mut dyn LayerPresenter>) {
        // No layer carries the pointer from here, whether or not one did.
        if self.pointer.route() == PointerRoute::Layer {
            self.pointer.set_route(PointerRoute::Frame);
        }
        let Some(mut stack) = self.layers.take() else {
            return;
        };
        let screen = self.screen_rect();
        let scaled = stack.shape == Shape::Desktop;
        for layer in &stack.layers {
            self.mark_left(layer, screen);
        }
        self.damage.add_region(&stack.hidden);
        stack.hidden.clear();
        if scaled {
            // The frame was never resampled while the engine scaled.
            self.damage.add(screen);
        }
        if let Some(engine) = engine {
            stack.free(engine);
        }
    }

    /// Owe the frame what `layer` showed now that it is the frame's again:
    /// where the layer lay, and where its window now lies, which a resize
    /// the layer never followed may have moved.
    fn mark_left(&mut self, layer: &Layer, screen: Rect) {
        self.damage.add(layer.shows.intersection(&screen));
        if let Some(id) = layer.window() {
            let reach = self.shadow.reach();
            if let Some(window) = self.windows.iter().find(|window| window.id() == id) {
                self.damage
                    .add(window.footprint(reach).intersection(&screen));
            }
        }
    }

    /// Forget layers `presenter` does not hold: the display was replaced, and
    /// the buffers died with the configuration that allocated them, so the
    /// new one is owed everything they showed.
    pub(super) fn drop_layers_of_another(&mut self, presenter: &mut dyn Presenter) {
        let held = match (self.layers.as_ref(), presenter.layers()) {
            (None, _) => true,
            (Some(stack), Some(engine)) => stack.held_by(engine),
            (Some(stack), None) => stack.layers.is_empty(),
        };
        if !held {
            self.leave_layers(None);
            self.owe_output();
        }
    }

    /// Whether this frame may go to `presenter`'s layer engine at all: a fade
    /// only where the engine shows it as its one layer's opacity, and a blank
    /// screen wherever there is an engine, since it needs no layer.
    pub(super) fn layers_wanted(&self, presenter: &mut dyn Presenter) -> bool {
        if self.refused.stack {
            return false;
        }
        presenter.layers().is_some_and(|engine| {
            if self.blank_cover().is_some() {
                return true;
            }
            let caps = engine.caps();
            let room = if self.fades() {
                caps.per_layer_opacity && caps.max_layers >= 1
            } else {
                caps.max_layers >= 2
            };
            room && (self.scaled.is_none() || caps.hw_scaling)
        })
    }

    /// Whether the screen is shown at less than full strength.
    pub(super) const fn fades(&self) -> bool {
        self.reveal != u8::MAX
    }

    /// Present through the display's layer engine, answering whether it did.
    /// `false` leaves the frame for the caller to present, the layers given
    /// back.
    ///
    /// A stack the engine cannot composite at once loses its lowest window to
    /// the base, which is remembered as that window's refusal, and the frame
    /// is planned again with the layers still held: one fewer each pass.
    ///
    /// # Errors
    ///
    /// The engine's refusal, other than of a stack it can never take: that
    /// keeps the output on the composited path instead.
    pub(super) fn present_layered(
        &mut self,
        presenter: &mut dyn Presenter,
    ) -> Result<bool, DriverError> {
        let Some(engine) = presenter.layers() else {
            self.leave_layers(None);
            self.settle_views();
            return Ok(false);
        };
        let caps = engine.caps();
        let pointer_layer =
            self.pointer.route() == PointerRoute::Layer && self.pointer.sprite_bounds().is_some();
        for _ in 0..=MAX_ACCEL_LAYERS {
            let Some(plan) = self.plan_layers(&caps, pointer_layer) else {
                break;
            };
            // A frost layer is baked from its field, so a window whose field
            // cannot be had where the plan lays it is flattened instead.
            if let Some(refused) = self.fit_frost_fields(&plan) {
                self.refused.frost = Some(refused);
                continue;
            }
            if !self.reconcile(engine, &caps, &plan, pointer_layer) {
                break;
            }
            self.settle_views();
            match self.present_plan(engine, &plan) {
                Ok(()) => return Ok(true),
                // What could not be had for this frame may be had for the
                // next: the frame carries the scene this once.
                Err(DriverError::OutOfMemory) => break,
                Err(DriverError::OutOfRange) if plan.shape != Shape::Desktop => {
                    // An enlargement is what fills the engine's line buffer.
                    if let Some(view) = self.layered_view() {
                        self.refused.view = Some(view);
                        continue;
                    }
                    let Some((id, at)) = self.lowest_layered_window() else {
                        self.refused.stack = true;
                        break;
                    };
                    self.refused.window = Some((id, (at.width, at.height)));
                }
                Err(
                    DriverError::LengthOutOfRange
                    | DriverError::Unsupported
                    | DriverError::OutOfRange,
                ) => {
                    // A stack this engine will never take: the frame carries
                    // the scene from now on.
                    self.refused.stack = true;
                    break;
                }
                Err(err) => return Err(err),
            }
        }
        self.leave_layers(Some(engine));
        self.settle_views();
        Ok(false)
    }

    /// Owe the display a frame naming none of window `id`'s, where it shows one.
    pub(super) fn owe_named(&mut self, id: WindowId) {
        let layers = self.layers.iter_mut().flat_map(|stack| &mut stack.layers);
        for layer in layers.filter(|layer| layer.source == Source::Window(id, Role::AsItLies)) {
            layer.presented_at = None;
        }
    }

    /// A view on a layer of its own, as its refusal records it.
    fn layered_view(&self) -> Option<RefusedView> {
        self.layers
            .as_ref()?
            .layers
            .iter()
            .find_map(|layer| match layer.source {
                Source::Window(window, Role::View) => Some(RefusedView {
                    window,
                    picture: (layer.at.width, layer.at.height),
                    shown: (layer.shows.width, layer.shows.height),
                }),
                _ => None,
            })
    }

    /// Whether window `id`'s view rides a layer of its own.
    pub(super) fn view_layered(&self, id: WindowId) -> bool {
        self.layers.as_ref().is_some_and(|stack| {
            stack
                .layers
                .iter()
                .any(|layer| layer.source == Source::Window(id, Role::View))
        })
    }

    /// Stale what of `rects`, in window `id`'s picture, its view's layer
    /// holds.
    pub(super) fn mark_view_layer(&mut self, id: WindowId, rects: &[DamageRect]) {
        let at = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
        for layer in self.layers.iter_mut().flat_map(|stack| &mut stack.layers) {
            if layer.source == Source::Window(id, Role::View) {
                for rect in rects {
                    layer.dirty(Rect::new(
                        layer.at.left().saturating_add(at(rect.x)),
                        layer.at.top().saturating_add(at(rect.y)),
                        rect.width_px,
                        rect.height_px,
                    ));
                }
            }
        }
    }

    /// Whether `window` shows a view software is still to enlarge: none of a
    /// hidden window's is.
    pub(super) fn lacks_view(&self, window: &Window) -> bool {
        window.is_visible()
            && window.view().is_some_and(|view| !view.current())
            && !self.view_layered(window.id())
    }

    /// Enlarge every view shown that no layer of its own shows, before anything
    /// composites them, and give back the enlargement of one a layer does.
    pub(super) fn settle_views(&mut self) {
        for index in 0..self.windows.len() {
            let Some((id, lacks)) = self
                .windows
                .get(index)
                .filter(|window| window.view().is_some())
                .map(|window| (window.id(), self.lacks_view(window)))
            else {
                continue;
            };
            if lacks {
                self.enlarge_view_at(index);
            } else if self.view_layered(id) {
                if let Some(view) = self.windows.get_mut(index).and_then(Window::view_mut) {
                    view.let_enlarged_go();
                }
            }
        }
    }

    /// Enlarge the view of each window `read` picks that is not, for a reader of
    /// the windows' own pixels: one a layer shows changes nothing on the screen.
    pub(super) fn enlarge_views(&mut self, read: impl Fn(&Window) -> bool) {
        for index in 0..self.windows.len() {
            let Some(id) = self
                .windows
                .get(index)
                .filter(|window| read(window) && window.view().is_some_and(|view| !view.current()))
                .map(Window::id)
            else {
                continue;
            };
            if !self.view_layered(id) {
                self.enlarge_view_at(index);
            } else if let Some(view) = self.windows.get_mut(index).and_then(Window::view_mut) {
                let _ = view.enlarge();
            }
        }
    }

    /// The lowest window on a layer, and where its layer lies.
    fn lowest_layered_window(&self) -> Option<(WindowId, Rect)> {
        self.layers
            .as_ref()?
            .layers
            .iter()
            .find_map(|layer| Some((layer.window()?, layer.at)))
    }

    /// Compose what this frame changed, bake it into the layers `plan` was
    /// reconciled to and present them, over the base where the plan has one.
    /// A refused present leaves what it composited owed to the next.
    ///
    /// # Errors
    ///
    /// The engine's refusal, or [`DriverError::OutOfMemory`] where a new
    /// layer could not be baked, which would leave its window out of the
    /// frame.
    fn present_plan(
        &mut self,
        engine: &mut dyn LayerPresenter,
        plan: &Plan,
    ) -> Result<(), DriverError> {
        // Black over the engine's black is black at any reveal.
        let unchanged = || {
            !self.layers_owe()
                && self.layers.as_ref().is_some_and(|stack| {
                    stack
                        .presented_at
                        .is_some_and(|reveal| plan.shape == Shape::Blank || reveal == self.reveal)
                })
        };
        if plan.shape.hides_base() && unchanged() {
            // Nothing that can be seen changed: what did is held until it can.
            self.hide_base_damage();
            self.presented = Some(self.presentation_of(plan));
            return Ok(());
        }
        let mut encoded = core::mem::take(&mut self.composed);
        encoded.clear();
        let planned = if plan.shape.hides_base() {
            self.hide_base_damage();
            None
        } else {
            Some(self.plan_composite(&mut encoded))
        };
        let mut changed = core::mem::take(&mut self.undelivered);
        changed.clip(self.output_rect());
        // What was owed is in the back buffer already; what the plan composes
        // reaches a flattened layer as it is composed.
        self.dirty_flattened(&changed);
        changed.add_region(&encoded);
        if let Some(planned) = &planned {
            self.compose_zones(planned, Some(&mut *engine));
            // Beneath no base, the desktop's layer is baked from the back
            // buffer, which must hold the whole plan first.
            if plan.shape != Shape::Based {
                self.compose_heap(planned);
            }
        }
        let shown = self.bake_and_show(engine, plan, planned.as_ref(), (&encoded, &changed));
        self.composed = encoded;
        if shown.is_ok() {
            changed.clear();
        }
        self.undelivered = changed;
        shown
    }

    /// Bake every layer's changed pixels and show the stack, over the base
    /// `planned` plans where the plan has one.
    fn bake_and_show(
        &mut self,
        engine: &mut dyn LayerPresenter,
        plan: &Plan,
        planned: Option<&Planned>,
        (encoded, changed): (&Region, &Region),
    ) -> Result<(), DriverError> {
        let based = planned.filter(|_| plan.shape == Shape::Based);
        let layers = self.bake_composited(engine, changed).and_then(|()| {
            self.lay_promoted_layer(engine)?;
            self.bake_free(engine)?;
            self.bake_views(engine)?;
            self.bake_pointer(engine)?;
            self.accel_layers()
        });
        let layers = match layers {
            Ok(layers) => layers,
            Err(err) => {
                // Composed all the same, for the frame that carries the scene
                // instead.
                if let Some(planned) = based {
                    self.compose_frame(planned, None);
                }
                return Err(err);
            }
        };
        self.stats.bump_present();
        match based {
            Some(planned) => self.present_based(engine, planned, (encoded, changed), &layers)?,
            None => engine.present_layers(None, &layers)?,
        }
        self.stats
            .set_layers(layers.len().saturating_add(usize::from(based.is_some())));
        let reveal = self.reveal;
        if let Some(stack) = self.layers.as_mut() {
            for layer in &mut stack.layers {
                layer.presented();
            }
            stack.presented_at = Some(reveal);
        }
        self.presented = Some(self.presentation_of(plan));
        Ok(())
    }

    /// How a present of `plan` reached the display.
    fn presentation_of(&self, plan: &Plan) -> Presentation {
        match (plan.shape, plan.windows.last()) {
            (Shape::Promoted, Some(&(id, _))) => Presentation::Promoted(id),
            (Shape::Blank, _) => self
                .windows
                .get(plan.split)
                .map_or(Presentation::Layered, |cover| {
                    Presentation::Blanked(cover.id())
                }),
            _ => Presentation::Layered,
        }
    }

    /// The layers as the engine is to show them — at the reveal's opacity,
    /// which only a fade's lone layer is shown at short of opaque — or
    /// [`DriverError::OutOfMemory`] where one has no buffer baked, which would
    /// leave its window out of the frame.
    fn accel_layers(&self) -> Result<ArrayVec<AccelLayer, MAX_ACCEL_LAYERS>, DriverError> {
        let output = (self.mode.width_px, self.mode.height_px);
        let mut layers = ArrayVec::new();
        for layer in self.layers.iter().flat_map(|stack| &stack.layers) {
            let accel = layer
                .as_accel(output, self.reveal)
                .ok_or(DriverError::OutOfMemory)?;
            let _ = layers.try_push(accel);
        }
        Ok(layers)
    }

    /// Show `layers` over the base `planned` plans, of which `changed` changed
    /// and its composite encodes `encoded`: drawn straight into the display's
    /// own back frame where it holds one, and otherwise composed into the
    /// compositor's own frame and handed over. Whatever the engine does, the
    /// base is composed.
    fn present_based(
        &mut self,
        engine: &mut dyn LayerPresenter,
        planned: &Planned,
        (encoded, changed): (&Region, &Region),
        layers: &[AccelLayer],
    ) -> Result<(), DriverError> {
        let mut shown = self.layers.as_mut().map_or_else(Region::new, |stack| {
            stack.shown_of(changed);
            core::mem::take(&mut stack.shown)
        });
        let result = self.draw_base(engine, planned, (encoded, &shown), layers);
        shown.clear();
        if let Some(stack) = self.layers.as_mut() {
            stack.shown = shown;
        }
        result
    }

    /// Show `layers` over the base `planned` plans, of which `shown` is what
    /// the base shows of what changed: drawn into the display's own back
    /// frame unless it holds none, and otherwise composed into the
    /// compositor's own frame and handed over.
    fn draw_base(
        &mut self,
        engine: &mut dyn LayerPresenter,
        planned: &Planned,
        (encoded, shown): (&Region, &Region),
        layers: &[AccelLayer],
    ) -> Result<(), DriverError> {
        let opacity = self.reveal;
        if !self.refused.drawn {
            let mut handed = false;
            let drawn = {
                let mut lay = |bytes: &mut [u8], stride: u32, refresh: &Region| {
                    handed = true;
                    self.draw_frame(planned, encoded, (bytes, stride, refresh));
                    Ok(())
                };
                let base = Base {
                    frame: BaseFrame::Drawn {
                        damage: shown,
                        draw: &mut lay,
                    },
                    opacity,
                };
                engine.present_layers(Some(base), layers)
            };
            match (drawn, handed) {
                (result, true) => {
                    self.heap_behind = true;
                    return result;
                }
                // At an opacity, the refusal may be of the opacity.
                (Err(DriverError::Unsupported), false) if opacity == u8::MAX => {
                    self.refused.drawn = true;
                }
                (result, false) => {
                    self.compose_frame(planned, None);
                    return result;
                }
            }
        }
        self.compose_heap(planned);
        let whole = [DamageRect::full(&self.mode)];
        let mut list = [whole[0]; MAX_DAMAGE_RECTS];
        let damage = if shown.is_empty() {
            &[][..]
        } else {
            damage_list(shown, &self.mode, &mut list).unwrap_or(&whole)
        };
        let base = Base {
            frame: BaseFrame::Copied {
                frame: &self.frame,
                damage,
            },
            opacity,
        };
        engine.present_layers(Some(base), layers)
    }

    /// Compose `piece` of the composite layer at `layer` in the stack to
    /// `depth`. A flattened layer's piece is staled in both its buffers and
    /// encoded straight into the one it shows next, which `engine` holds; a
    /// frost layer's is left in the back buffer, which its corners are baked
    /// from.
    pub(super) fn compose_zone_piece(
        &mut self,
        (piece, depth, layer): (Rect, Depth, usize),
        planned: &Planned,
        hits: &mut Vec<usize>,
        engine: Option<&mut (dyn LayerPresenter + '_)>,
    ) {
        let shown_by = ShownBy::Layer(depth);
        let laid = match depth {
            Depth::Below(_) => self
                .layers
                .as_mut()
                .and_then(|stack| stack.layers.get_mut(layer))
                .and_then(|laid| {
                    laid.dirty(piece);
                    laid.baking().map(|baking| (baking.held.id, baking.at))
                }),
            Depth::Frost(_) => None,
        };
        let mut into = laid.zip(engine);
        let mut scanout = into.as_mut().and_then(|((id, at), engine)| {
            let (bytes, stride) = engine.pixels(*id)?;
            Some(Scanout {
                bytes,
                stride: usize::try_from(stride).unwrap_or(usize::MAX),
                origin: at.origin,
                reveal: u8::MAX,
            })
        });
        self.recompose_piece(piece, shown_by, planned, hits, scanout.as_mut());
        let Some(((id, at), engine)) = into else {
            return;
        };
        let local = Rect::new(
            piece.left().saturating_sub(at.left()),
            piece.top().saturating_sub(at.top()),
            piece.width,
            piece.height,
        );
        let baking = self
            .layers
            .as_mut()
            .and_then(|stack| stack.layers.get_mut(layer))
            .and_then(Layer::baking);
        // Unsettled, as one with nothing to draw in is, it is lacking still, and
        // baked with the rest.
        if let Some(baking) = baking.filter(|_| engine.settle(id, &[local]).is_ok()) {
            baking.held.stale.subtract(local);
        }
    }

    /// Stale what of `region` each flattened layer holds, for its bake to
    /// encode from the back buffer.
    fn dirty_flattened(&mut self, region: &Region) {
        let Self { layers, routed, .. } = self;
        for layer in layers.iter_mut().flat_map(|stack| &mut stack.layers) {
            if layer.role() == Some(Role::Flattened) {
                layer.dirty_region(region, routed);
            }
        }
    }

    /// Which windows this frame puts on layers, or `None` when the scene is
    /// not one the engine can take.
    fn plan_layers(&self, caps: &AccelCaps, pointer_layer: bool) -> Option<Plan> {
        // Black over black is black at any scale or reveal.
        if let Some(cover) = self.blank_cover() {
            return Some(Plan {
                split: self.index_of(cover.id())?,
                windows: ArrayVec::new(),
                shape: Shape::Blank,
            });
        }
        let fits = |rect: Rect| {
            !rect.is_empty() && rect.width <= caps.max_width_px && rect.height <= caps.max_height_px
        };
        if self.scaled.is_some() {
            let screen = self.screen_rect();
            let refused = self.refused.desktop == Some((screen.width, screen.height));
            return (fits(screen) && fits(self.output_rect()) && !refused).then(|| Plan {
                split: self.windows.len(),
                windows: ArrayVec::new(),
                shape: Shape::Desktop,
            });
        }
        if self.fades() {
            return Some(self.fade_plan(fits));
        }
        if pointer_layer {
            let capacity = self
                .pointer
                .sprite_bounds()
                .and_then(|bounds| pointer_capacity(bounds, caps))?;
            if self.refused.pointer == Some(capacity) {
                return None;
            }
        }
        let room = usize::try_from(caps.max_layers)
            .unwrap_or(usize::MAX)
            .min(MAX_ACCEL_LAYERS)
            .checked_sub(1 + usize::from(pointer_layer))
            .filter(|room| *room > 0)?;
        if let Some(plan) = self.promoted_plan(fits, caps.hw_scaling && room >= 2) {
            return Some(plan);
        }
        let refused = |window: &Window, at: Rect| self.window_refused(window, at);
        let reach = self.shadow.reach();
        let screen = self.screen_rect();
        let mut chosen: ArrayVec<(usize, Laid), MAX_ACCEL_LAYERS> = ArrayVec::new();
        'windows: for (index, window) in self.windows.iter().enumerate().rev() {
            if !window.is_visible() {
                continue;
            }
            let left = room.saturating_sub(chosen.len());
            let mut laid = self.laid(window, (reach, screen), (left, caps.hw_scaling));
            // A composited layer above reads the window's view in software, so
            // it is not taken off the window's content.
            let read = laid
                .first()
                .filter(|laid| laid.role == Role::View)
                .is_some_and(|view| {
                    chosen.iter().any(|(_, other)| {
                        other.role.is_composite()
                            && !other.shows.intersection(&view.shows).is_empty()
                    })
                });
            if read {
                laid = self.laid(window, (reach, screen), (left, false));
            }
            // Planes the display could not give buffers, or a field larger than
            // a layer may be, leave the window flattened, as one layer.
            let frost_refused = self.refused.frost.is_some()
                && self.refused.frost == self.frost_refusal(window.id());
            if laid.len() > 1
                && laid.iter().any(|laid| {
                    refused(window, laid.holds)
                        || (laid.role == Role::Frost && (frost_refused || !fits(laid.holds)))
                })
            {
                laid = self.laid(window, (reach, screen), (1, false));
            }
            if laid.len() > left {
                break;
            }
            for laid in &laid {
                let overlaps_zone = laid.role.is_composite()
                    && chosen.iter().any(|(_, other)| {
                        other.role.is_composite()
                            && !other.shows.intersection(&laid.shows).is_empty()
                    });
                if !fits(laid.holds) || overlaps_zone || refused(window, laid.holds) {
                    break 'windows;
                }
            }
            for laid in laid {
                let _ = chosen.try_push((index, laid));
            }
        }
        self.trim_crossings(&mut chosen, screen);
        let split = chosen.last().map(|&(index, _)| index)?;
        let mut windows = ArrayVec::new();
        for &(index, laid) in chosen.iter().rev() {
            let _ = windows.try_push((self.windows.get(index)?.id(), laid));
        }
        Some(Plan {
            split,
            windows,
            shape: Shape::Based,
        })
    }

    /// The one layer a fade is shown through at the reveal's opacity: a
    /// promoted window the pointer draws nothing over, or the base, holding
    /// every window.
    fn fade_plan(&self, fits: impl Fn(Rect) -> bool) -> Plan {
        // Every layer is shown at the reveal, so a view would let its window's
        // own pixels show through it.
        self.promoted_plan(fits, false)
            .filter(|_| self.pointer.sprite_bounds().is_none())
            .unwrap_or_else(|| Plan {
                split: self.windows.len(),
                windows: ArrayVec::new(),
                shape: Shape::Based,
            })
    }

    /// A fullscreen window covering the output alone on the one layer, where
    /// it may be.
    fn promoted_plan(&self, fits: impl Fn(Rect) -> bool, scales: bool) -> Option<Plan> {
        let cover = self.fullscreen_cover()?;
        let footprint = cover.footprint(self.shadow.reach());
        if !Self::promotable(cover) || !fits(footprint) || self.window_refused(cover, footprint) {
            return None;
        }
        let mut windows = ArrayVec::new();
        let alone = Self::alone_as(cover, footprint);
        let _ = windows.try_push((cover.id(), Laid::showing(alone, footprint)));
        if let Some(view) = self
            .view_laid(cover, self.screen_rect())
            .filter(|view| scales && fits(view.holds))
        {
            let _ = windows.try_push((cover.id(), view));
        }
        Some(Plan {
            split: self.index_of(cover.id())?,
            windows,
            shape: Shape::Promoted,
        })
    }

    /// The topmost window where it is solid black across the whole screen with
    /// nothing of the pointer drawn over it: what the engine shows with no
    /// layer at all.
    fn blank_cover(&self) -> Option<&Window> {
        let cover = self
            .windows
            .iter()
            .rev()
            .find(|window| window.is_visible())?;
        let screen = self.screen_rect();
        let pointer_drawn =
            self.pointer.route() != PointerRoute::Plane && self.pointer.sprite_bounds().is_some();
        (cover.solid_colour() == Some(Color::BLACK.premultiply())
            && cover.opacity() == u8::MAX
            && cover.shape().is_none()
            && !cover.is_decorated()
            && cover.client_rect().intersection(&screen) == screen
            && !pointer_drawn)
            .then_some(cover)
    }

    /// Whether the engine refused `window` buffers the size of `at`.
    fn window_refused(&self, window: &Window, at: Rect) -> bool {
        self.refused.window == Some((window.id(), (at.width, at.height)))
    }

    /// Leave out of `chosen` every window whose composite zone crosses a
    /// blurred window of the base, and everything beneath it: that blur's
    /// composite would otherwise be cut through. A window's layers go
    /// together, so its pixels never go on a layer without their frost.
    fn trim_crossings(&self, chosen: &mut ArrayVec<(usize, Laid), MAX_ACCEL_LAYERS>, screen: Rect) {
        while let Some(crossing) = {
            let split = chosen.last().map_or(0, |&(index, _)| index);
            chosen.iter().position(|(_, laid)| {
                laid.role.is_composite()
                    && self.windows.iter().take(split).any(|below| {
                        let blurred = below.bounds().intersection(&screen);
                        let inside = blurred.intersection(&laid.shows);
                        below.is_visible()
                            && below.blur_radius() > 0
                            && !inside.is_empty()
                            && inside != blurred
                    })
            })
        } {
            let window = chosen.get(crossing).map(|&(index, _)| index);
            let first = chosen
                .iter()
                .position(|&(index, _)| Some(index) == window)
                .unwrap_or(crossing);
            chosen.truncate(first);
        }
    }

    /// The layers `window` would be laid on, top first, where `left` remain;
    /// `reach` is the shadow's and `screen` the output's rectangle.
    ///
    /// A window that reads no backdrop is alone over nothing, its translucency
    /// the engine's to blend whether or not that blend dithers (`plans/GPU.md`
    /// GD3). A frosted one whose blur is retained is its own pixels over its
    /// frost where two layers remain, the frost's buffers holding its whole
    /// field, so a move inside the field rewrites only its corners (GD9); a
    /// window translucent as a whole, a frosted one given a single layer, and
    /// one whose blur is not retained are composited with what lies beneath.
    fn laid(
        &self,
        window: &Window,
        (reach, screen): (u32, Rect),
        (left, scales): (usize, bool),
    ) -> ArrayVec<Laid, 3> {
        let footprint = window.footprint(reach);
        let shows = window.bounds().intersection(&screen);
        let whole = window.opacity() == u8::MAX;
        let mut laid = ArrayVec::new();
        // Wholly off screen, a frosted window has no frost to show.
        if !window.reads_backdrop() || (whole && shows.is_empty()) {
            if let Some(view) = self
                .view_laid(window, screen)
                .filter(|_| scales && whole && !window.reads_backdrop() && left >= 2)
            {
                let _ = laid.try_push(view);
            }
            let _ = laid.try_push(Laid::showing(Self::alone_as(window, footprint), footprint));
        } else if whole && window.is_retained() && left >= 2 {
            let _ = laid.try_push(Laid::showing(Role::Free, footprint));
            let _ = laid.try_push(Laid {
                role: Role::Frost,
                shows,
                holds: self.wanted_field(window),
            });
        } else {
            let _ = laid.try_push(Laid::showing(
                Role::Flattened,
                footprint.intersection(&screen),
            ));
        }
        laid
    }

    /// How a window alone over nothing, laid over `footprint`, reaches its layer:
    /// its client's newest frame named where it lies, where the display lent it
    /// that memory and the frame is all the window shows, else baked.
    fn alone_as(window: &Window, footprint: Rect) -> Role {
        let named = window.lies_in().is_some()
            && window.client_rect() == footprint
            && window.content_size() == Some((footprint.width, footprint.height))
            && window.shape().is_none()
            && window.view().is_none()
            && !window.is_decorated();
        if named {
            Role::AsItLies
        } else {
            Role::Free
        }
    }

    /// The layer `window`'s view would ride, where the engine may enlarge it:
    /// a view clear of the window's rounded corners, on the screen, that no
    /// armed capture reads in software, and that was not refused at this size.
    fn view_laid(&self, window: &Window, screen: Rect) -> Option<Laid> {
        let view = window.view()?;
        let placement = view.placement();
        if window.cuts_client(placement) {
            return None;
        }
        let client = window.client_rect();
        let shows = Rect::new(
            client.left().saturating_add(placement.left()),
            client.top().saturating_add(placement.top()),
            placement.width,
            placement.height,
        );
        let captured = self
            .capture
            .as_ref()
            .is_some_and(|armed| !armed.area().intersection(&shows).is_empty());
        let (width, height) = view.size();
        let refused = self.refused.view
            == Some(RefusedView {
                window: window.id(),
                picture: (width, height),
                shown: (shows.width, shows.height),
            });
        (!captured && !refused && !shows.intersection(&screen).is_empty()).then(|| Laid {
            role: Role::View,
            holds: Rect::new(shows.left(), shows.top(), width, height),
            shows,
        })
    }

    /// Whether `window` may be the one layer of a promoted present, which has
    /// nothing beneath it: only where every pixel it shows is opaque.
    pub(super) fn promotable(window: &Window) -> bool {
        !window.reads_backdrop() && window.is_opaque() == Some(true)
    }

    /// Bring the stack to `plan`, damaging the base wherever a window joined
    /// or left it or a footprint's depth changed.
    ///
    /// Buffers are taken from the top down — the pointer's, then each window
    /// from the highest — so a window the display cannot give buffers joins
    /// the base with everything beneath it, the layers above it are kept, and
    /// the refusal is remembered until that window's size changes. `false`
    /// when not one window's layer, or the pointer's, could be had, but for a
    /// fade, whose base needs none.
    fn reconcile(
        &mut self,
        engine: &mut dyn LayerPresenter,
        caps: &AccelCaps,
        plan: &Plan,
        pointer_layer: bool,
    ) -> bool {
        let screen = self.screen_rect();
        let mut stack = self
            .layers
            .take()
            .unwrap_or_else(|| Stack::new(self.windows.len()));
        let mut kept = core::mem::take(&mut stack.spare);
        kept.clear();
        let pointer = pointer_layer
            .then(|| self.pointer.sprite_bounds())
            .flatten()
            .and_then(|bounds| {
                let capacity = pointer_capacity(bounds, caps)?;
                Some((Source::Pointer, Laid::showing(Role::Free, bounds), capacity))
            });
        let desktop = (plan.shape == Shape::Desktop).then(|| {
            let at = self.screen_rect();
            (
                Source::Desktop,
                Laid::showing(Role::Free, at),
                (at.width, at.height),
            )
        });
        let windows = plan.windows.iter().rev().map(|&(id, laid)| {
            let capacity = (laid.holds.width, laid.holds.height);
            (Source::Window(id, laid.role), laid, capacity)
        });
        let mut placed = false;
        let mut whole = kept
            .try_reserve(plan.windows.len().saturating_add(1))
            .is_ok();
        for (source, laid, capacity) in pointer.into_iter().chain(desktop).chain(windows) {
            if !whole {
                break;
            }
            let Laid {
                holds: at, shows, ..
            } = laid;
            let held = stack
                .layers
                .iter()
                .position(|layer| layer.source == source && layer.fits(at));
            let layer = if let Some(position) = held {
                let mut layer = stack.layers.swap_remove(position);
                if layer.at.origin != at.origin
                    && matches!(source, Source::Window(_, role) if role.is_composite())
                {
                    layer.dirty_all();
                }
                layer.at = at;
                layer.shows = shows;
                if let Some(frame) = self.named_by(source) {
                    layer.name(frame);
                }
                layer
            } else if let Ok(layer) = self.layer_of(engine, source, (at, shows), capacity) {
                stack.presented_at = None;
                if let Source::Window(..) = source {
                    // The window leaves the base, or its footprint starts to
                    // be composited to another depth.
                    self.damage.add(shows.intersection(&screen));
                }
                layer
            } else {
                if let Source::Window(id, _) = source {
                    // A window's layers are had together or not at all, so its
                    // pixels never go on a layer without their frost.
                    while let Some(at) = kept.iter().position(|layer| layer.window() == Some(id)) {
                        stack.layers.push(kept.remove(at));
                    }
                    placed = kept
                        .iter()
                        .any(|layer| matches!(layer.source, Source::Window(..) | Source::Desktop));
                }
                self.refuse(source, capacity, shows);
                // A window refused buffers takes everything beneath it into
                // the base; anything else leaves no stack to show.
                whole =
                    placed && matches!(source, Source::Window(..)) && plan.shape == Shape::Based;
                break;
            };
            placed |= matches!(layer.source, Source::Window(..) | Source::Desktop);
            kept.push(layer);
        }
        if !whole || !(placed || self.fades() || plan.shape == Shape::Blank) {
            stack.layers.append(&mut kept);
            stack.spare = kept;
            self.layers = Some(stack);
            return false;
        }
        self.adopt(engine, stack, kept, plan);
        true
    }

    /// The frame a layer of `source` names, where it names one its window's client
    /// drew.
    fn named_by(&self, source: Source) -> Option<BufferId> {
        match source {
            Source::Window(id, Role::AsItLies) => self.window(id)?.lies_in(),
            _ => None,
        }
    }

    /// A new layer of `source` at `at` showing `shows` of it, its buffers of
    /// `capacity` taken from `engine` unless it names a frame.
    fn layer_of(
        &self,
        engine: &mut dyn LayerPresenter,
        source: Source,
        (at, shows): (Rect, Rect),
        capacity: (u32, u32),
    ) -> Result<Layer, DriverError> {
        match self.named_by(source) {
            Some(frame) => Ok(Layer::named(source, (at, shows), frame)),
            None => Layer::new(engine, source, (at, shows), capacity),
        }
    }

    /// Make `kept`, the layers taken top down, the stack `plan` shows: what no
    /// longer has a layer of its own joins the base, and a base no longer
    /// hidden is owed what changed while it was.
    fn adopt(
        &mut self,
        engine: &mut dyn LayerPresenter,
        mut stack: Stack,
        mut kept: Vec<Layer>,
        plan: &Plan,
    ) {
        let screen = self.screen_rect();
        if !stack.layers.is_empty() || stack.shape != plan.shape {
            stack.presented_at = None;
        }
        for layer in stack.layers.drain(..) {
            self.mark_left(&layer, screen);
            layer.free(engine);
        }
        if stack.shape.hides_base() && !plan.shape.hides_base() {
            self.damage.add_region(&stack.hidden);
            stack.hidden.clear();
        }
        // The stack holds them bottom up, the pointer's last.
        kept.reverse();
        stack.split = match plan.shape {
            Shape::Based => kept
                .iter()
                .find_map(Layer::window)
                .and_then(|id| self.index_of(id))
                .unwrap_or(plan.split),
            Shape::Promoted | Shape::Desktop | Shape::Blank => plan.split,
        };
        stack.spare = core::mem::replace(&mut stack.layers, kept);
        stack.shape = plan.shape;
        self.layers = Some(stack);
    }

    /// Remember that the engine could not give `source` buffers of
    /// `capacity`, so it is not asked again until what is asked for changes.
    fn refuse(&mut self, source: Source, capacity: (u32, u32), shows: Rect) {
        match source {
            Source::Window(id, Role::Frost) => self.refused.frost = self.frost_refusal(id),
            Source::Window(id, Role::View) => {
                self.refused.view = Some(RefusedView {
                    window: id,
                    picture: capacity,
                    shown: (shows.width, shows.height),
                });
            }
            Source::Window(id, _) => self.refused.window = Some((id, capacity)),
            Source::Pointer => self.refused.pointer = Some(capacity),
            Source::Desktop => self.refused.desktop = Some(capacity),
        }
    }

    /// The refusal of a frost layer to the window `id`, kept until the
    /// window's rectangle changes size: its field's, which a move can change,
    /// would have it asked again every time.
    fn frost_refusal(&self, id: WindowId) -> Option<(WindowId, (u32, u32))> {
        let window = self.windows.iter().find(|window| window.id() == id)?;
        let bounds = window.bounds();
        Some((id, (bounds.width, bounds.height)))
    }

    /// Hold the base's damage while nothing of it can be seen, so a frame
    /// nothing can see composites nothing and the desktop settles.
    fn hide_base_damage(&mut self) {
        let screen = self.screen_rect();
        let mut settled: ArrayVec<Rect, MAX_OWED> = ArrayVec::new();
        self.pointer.settle(|rect| {
            let _ = settled.try_push(rect);
        });
        let mut owed = core::mem::take(&mut self.damage);
        let mut undelivered = core::mem::take(&mut self.undelivered);
        let mut rescan = core::mem::take(&mut self.scanout);
        // Output pixels name desktop ones only where the desktop is not
        // scaled; a scaled one owes the whole of itself for them.
        let resampled = self.scaled.as_mut().is_some_and(|scaled| {
            let stale = !scaled.owed.is_empty() || !undelivered.is_empty();
            scaled.owed.clear();
            undelivered.clear();
            stale
        });
        if let Some(stack) = self.layers.as_mut() {
            for owing in [&mut owed, &mut undelivered, &mut rescan] {
                owing.clip(screen);
                stack.hidden.add_region(owing);
            }
            if resampled {
                stack.hidden.add(screen);
            }
            for rect in &settled {
                stack.hidden.add(rect.intersection(&screen));
            }
        }
        owed.clear();
        undelivered.clear();
        rescan.clear();
        self.damage = owed;
        self.undelivered = undelivered;
        self.scanout = rescan;
    }

    /// Bake every composite layer's changed pixels: a flattened footprint and
    /// the scaled desktop from the back buffer `composed` was composed into,
    /// and a frost layer from its window's field, its corners from the back
    /// buffer.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfMemory`] where a frost layer's field is no longer
    /// retained, which leaves nothing to bake it from: the frame carries the
    /// scene instead. Otherwise the engine's refusal to settle one.
    fn bake_composited(
        &mut self,
        engine: &mut dyn LayerPresenter,
        composed: &Region,
    ) -> Result<(), DriverError> {
        let epoch = self.frost_epoch();
        let Self {
            layers,
            back,
            order,
            runner,
            routed,
            frost,
            windows,
            ..
        } = self;
        for layer in layers.iter_mut().flat_map(|stack| &mut stack.layers) {
            match layer.source {
                Source::Window(id, Role::Frost) => {
                    let Some(window) = windows.iter().find(|window| window.id() == id) else {
                        continue;
                    };
                    let field = frost
                        .peek(&epoch, &id)
                        .filter(|field| field.rect() == layer.at)
                        .ok_or(DriverError::OutOfMemory)?;
                    bake_frost(
                        layer,
                        window,
                        field,
                        back,
                        composed,
                        engine,
                        (*order, *runner),
                    )?;
                }
                Source::Desktop => {
                    layer.dirty_region(composed, routed);
                    bake_stale(layer, back, engine, (*order, *runner))?;
                }
                // Staled, and its composed pixels encoded, as its zone was
                // composed.
                Source::Window(_, Role::Flattened) => {
                    bake_stale(layer, back, engine, (*order, *runner))?;
                }
                Source::Window(_, Role::Free | Role::View | Role::AsItLies) | Source::Pointer => {}
            }
        }
        Ok(())
    }

    /// Stale what a frost layer of the window `id` holds of `rect`, which its
    /// field has just blurred again.
    pub(super) fn dirty_frost_layer(&mut self, id: WindowId, rect: Rect) {
        for layer in self.layers.iter_mut().flat_map(|stack| &mut stack.layers) {
            if layer.source == Source::Window(id, Role::Frost) {
                layer.dirty(rect);
            }
        }
    }

    /// Bring the field of every window `plan` lays on a frost layer to the
    /// rectangle the layer holds, answering the first window, and the size,
    /// whose field could not be had there.
    fn fit_frost_fields(&mut self, plan: &Plan) -> Option<(WindowId, (u32, u32))> {
        let epoch = self.frost_epoch();
        for &(id, laid) in &plan.windows {
            if laid.role != Role::Frost {
                continue;
            }
            let Some(radius) = self
                .windows
                .iter()
                .find(|window| window.id() == id)
                .map(|window| self.blur_radius_px(window))
            else {
                continue;
            };
            let held = self
                .frost
                .peek(&epoch, &id)
                .filter(|field| field.radius_px() == radius)
                .map(FrostField::rect);
            if held != Some(laid.holds) {
                self.fit_field(id, radius, held, laid.holds);
            }
            let fitted = self
                .frost
                .peek(&epoch, &id)
                .is_some_and(|field| field.radius_px() == radius && field.rect() == laid.holds);
            if !fitted {
                return self.frost_refusal(id);
            }
        }
        None
    }

    /// Bake every view layer's changed pixels from its window's picture.
    ///
    /// # Errors
    ///
    /// The engine's refusal to settle one.
    fn bake_views(&mut self, engine: &mut dyn LayerPresenter) -> Result<(), DriverError> {
        let Self {
            layers,
            windows,
            order,
            ..
        } = self;
        for layer in layers.iter_mut().flat_map(|stack| &mut stack.layers) {
            let Source::Window(id, Role::View) = layer.source else {
                continue;
            };
            let view = windows
                .iter()
                .find(|window| window.id() == id)
                .and_then(Window::view);
            if let Some(view) = view {
                bake_view(layer, view, engine, *order)?;
            }
        }
        Ok(())
    }

    /// Lay the promoted window's layer straight from its client's frame: what the
    /// buffer lacks, every pixel opaque and judged as it is laid. A window no
    /// client draws, or whose layer is not its client's pixels alone, is left to
    /// be baked, what of it was never judged searched first.
    ///
    /// # Errors
    ///
    /// [`DriverError::OutOfMemory`] for a window short of opaque: the frame
    /// carries the scene this once, and the next is planned knowing it.
    /// Otherwise the engine's refusal to settle it.
    fn lay_promoted_layer(&mut self, engine: &mut dyn LayerPresenter) -> Result<(), DriverError> {
        let promoted = self
            .layers
            .as_ref()
            .filter(|stack| stack.shape == Shape::Promoted)
            .and_then(|stack| {
                stack.layers.iter().find_map(|layer| match layer.source {
                    Source::Window(id, Role::Free) => Some((id, layer.at)),
                    _ => None,
                })
            });
        let Some((id, at)) = promoted else {
            return Ok(());
        };
        let viewed = self.view_layered(id);
        let Some(window) = self.window(id) else {
            return Ok(());
        };
        let covered = window.view().map(View::placement);
        // A view with no layer of its own is part of what the window's shows.
        let straight = window.client_frame().is_some()
            && window.client_rect() == at
            && (viewed || covered.is_none());
        let opaque = if straight {
            let mut regions = (
                core::mem::take(&mut self.direct_changed),
                core::mem::take(&mut self.present_changes),
            );
            let laid = self.lay_straight(engine, (id, covered), (&mut regions.0, &mut regions.1));
            (self.direct_changed, self.present_changes) = regions;
            match laid.transpose()? {
                None => return Ok(()),
                Some(true) => {
                    self.found_opaque(id);
                    true
                }
                Some(false) => {
                    let _ = self.search_opacity(id);
                    false
                }
            }
        } else {
            !window.is_unjudged() || self.search_opacity(id)
        };
        if opaque {
            Ok(())
        } else {
            Err(DriverError::OutOfMemory)
        }
    }

    /// Lay what window `id`'s free layer lacks of its client's frame into it,
    /// answering whether every pixel was opaque but those its view, on a layer
    /// above, has `covered`, or the engine's refusal to settle it: [`None`] where
    /// nothing was laid.
    fn lay_straight(
        &mut self,
        engine: &mut dyn LayerPresenter,
        (id, covered): (WindowId, Option<Rect>),
        (seen, beneath): (&mut Region, &mut Region),
    ) -> Option<Result<bool, DriverError>> {
        let Self {
            layers,
            windows,
            order,
            runner,
            ..
        } = self;
        let frame = windows
            .iter()
            .find(|window| window.id() == id)?
            .client_frame()?;
        let layer = layers
            .as_mut()?
            .layers
            .iter_mut()
            .find(|layer| layer.source == Source::Window(id, Role::Free))?;
        let baking = layer.baking()?;
        let (bytes, stride) = engine.pixels(baking.held.id)?;
        seen.clone_from(&baking.held.stale);
        beneath.clear();
        if let Some(covered) = covered {
            beneath.clone_from(&baking.held.stale);
            beneath.clip(covered);
            seen.subtract(covered);
        }
        let mut lay = |region: &Region| {
            let into = (&mut *bytes, stride as usize, *order);
            frame.lay_judged_into(into, region, *runner).ok()
        };
        let _ = lay(beneath)?;
        let opaque = lay(seen)?;
        let settled = if opaque { baking.done(engine) } else { Ok(()) };
        Some(settled.map(|()| opaque))
    }

    /// Bake every free layer's changed pixels from its window alone.
    ///
    /// # Errors
    ///
    /// The engine's refusal to settle one.
    fn bake_free(&mut self, engine: &mut dyn LayerPresenter) -> Result<(), DriverError> {
        let mut wanted: ArrayVec<WindowId, MAX_ACCEL_LAYERS> = ArrayVec::new();
        for layer in self.layers.iter().flat_map(|stack| &stack.layers) {
            if let (Some(id), Some(Role::Free), true) =
                (layer.window(), layer.role(), layer.lacks())
            {
                let _ = wanted.try_push(id);
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let fallback = self.ensure_chrome(|window| wanted.contains(&window.id()));
        self.ensure_shadow_tiles();
        let epoch = self.chrome_epoch();
        let Self {
            layers,
            windows,
            chrome,
            shadow,
            order,
            runner,
            ..
        } = self;
        for layer in layers.iter_mut().flat_map(|stack| &mut stack.layers) {
            let (Some(id), Some(Role::Free)) = (layer.window(), layer.role()) else {
                continue;
            };
            let Some(window) = windows.iter().find(|window| window.id() == id) else {
                continue;
            };
            let Some(baking) = layer.baking() else {
                continue;
            };
            let Some((bytes, stride)) = engine.pixels(baking.held.id) else {
                continue;
            };
            let source = (window, resolve_chrome(chrome, &epoch, id, &fallback));
            for &local in baking.held.stale.rects() {
                let target = (&mut *bytes, stride);
                bake_window(source, shadow, (baking.at, local), target, *order, *runner);
            }
            baking.done(engine)?;
        }
        Ok(())
    }

    /// Follow the pointer with its layer, baking the layer again only where
    /// the pointer's shape changed.
    ///
    /// # Errors
    ///
    /// The engine's refusal to settle it.
    fn bake_pointer(&mut self, engine: &mut dyn LayerPresenter) -> Result<(), DriverError> {
        let shape = self.pointer.shape();
        let Some(bounds) = self.pointer.sprite_bounds() else {
            return Ok(());
        };
        let sprites = self.pointer.sprites();
        let (order, runner) = (self.order, self.runner);
        let Some(layer) = self
            .layers
            .iter_mut()
            .flat_map(|stack| &mut stack.layers)
            .find(|layer| layer.source == Source::Pointer && layer.fits(bounds))
        else {
            return Ok(());
        };
        layer.at = bounds;
        if layer.shape != Some(shape) {
            layer.dirty_all();
            layer.shape = Some(shape);
        }
        let Some(baking) = layer.baking() else {
            return Ok(());
        };
        let Some((bytes, stride)) = engine.pixels(baking.held.id) else {
            return Ok(());
        };
        bake_sprites(&sprites, bounds, (bytes, stride), order, runner);
        baking.done(engine)
    }

    /// Give the pointer to the display's cursor plane where it can ride it,
    /// and take it back where it cannot. `layered` says whether the frame
    /// goes to a layer engine, where a pointer off the plane has a layer of
    /// its own when a plan can carry one.
    ///
    /// The plane is only told where the pointer is due, and goes there on
    /// [`move_plane`](Self::move_plane), so a frame carrying what the pointer
    /// drags can be handed over first; a new shape is shown where the old one
    /// stood, or where the pointer is when the plane showed nothing.
    ///
    /// A plane that refuses keeps the pointer off it until the pointer's
    /// shape changes: the frame shows it instead, and a lost seat is the
    /// present's to report. Nor does the plane or a layer of its own carry it
    /// through a screen fade, which only the frame follows.
    pub(super) fn route_pointer(&mut self, presenter: &mut dyn Presenter, layered: bool) {
        let scaled = self.scaled.is_some();
        let faded = self.fades();
        let own_layer = layered
            && !scaled
            && !faded
            && self.pointer.sprite_bounds().is_some()
            && presenter
                .layers()
                .is_some_and(|engine| self.plan_layers(&engine.caps(), true).is_some());
        let off_plane = if own_layer {
            PointerRoute::Layer
        } else {
            PointerRoute::Frame
        };
        let Some(plane) = presenter.cursor() else {
            self.plane = None;
            self.pointer.set_route(off_plane);
            return;
        };
        let caps = plane.caps();
        let shape = self.pointer.shape();
        let cursor = (!scaled && !faded && self.refused.plane != Some(shape))
            .then(|| {
                self.pointer
                    .plane_cursor((caps.max_width_px, caps.max_height_px))
            })
            .flatten();
        let Some((image, at)) = cursor else {
            self.pointer.set_route(off_plane);
            if self.plane.take().is_some() {
                let _ = plane.hide();
            }
            return;
        };
        let stands = self.plane.map_or(at, |shown| shown.at);
        let fresh = self.plane.is_none_or(|shown| shown.shape != shape) || !plane.showing();
        let given = if fresh {
            let (width, height, hot) = (image.width(), image.height(), image.hotspot());
            encode_cursor(image.surface(), self.order, &mut self.plane_bytes)
                .ok_or(DriverError::OutOfMemory)
                .and_then(|stride| {
                    plane.show(
                        &self.plane_bytes,
                        width,
                        height,
                        stride,
                        u32::try_from(hot.x).unwrap_or(0),
                        u32::try_from(hot.y).unwrap_or(0),
                    )
                })
                .and_then(|()| plane.move_to(stands.x, stands.y))
        } else {
            Ok(())
        };
        if given.is_ok() {
            self.plane = Some(PlaneShown {
                shape,
                at: stands,
                due: at,
            });
            self.pointer.set_route(PointerRoute::Plane);
        } else {
            self.refused.plane = Some(shape);
            self.plane = None;
            self.pointer.set_route(off_plane);
            let _ = plane.hide();
        }
    }

    /// Bring the cursor plane to where the pointer was last routed. A plane
    /// that refuses the move gives the pointer back to the frame, which the
    /// next composite draws it into.
    pub(super) fn move_plane(&mut self, presenter: &mut dyn Presenter) {
        let Some(shown) = self.plane.filter(|shown| shown.at != shown.due) else {
            return;
        };
        let Some(plane) = presenter.cursor() else {
            self.plane = None;
            self.pointer.set_route(PointerRoute::Frame);
            return;
        };
        if plane.move_to(shown.due.x, shown.due.y).is_ok() {
            self.plane = Some(PlaneShown {
                at: shown.due,
                ..shown
            });
        } else {
            self.refused.plane = Some(shown.shape);
            self.plane = None;
            self.pointer.set_route(PointerRoute::Frame);
            let _ = plane.hide();
        }
    }

    /// Whether windows may go on layers with the pointer where it is: on the
    /// plane or a layer of its own, inside a desktop the engine scales, or
    /// not drawn at all — never in the frame beneath them. A fade lays no
    /// window above the frame.
    pub(super) fn pointer_allows_layers(&self) -> bool {
        self.fades()
            || self.scaled.is_some()
            || self.pointer.route() != PointerRoute::Frame
            || self.pointer.sprite_bounds().is_none()
    }
}

/// Encode a cursor image into `bytes` in the output's order, answering the
/// row stride, or `None` when the heap refuses the room.
fn encode_cursor(image: &Surface, order: ChannelOrder, bytes: &mut Vec<u8>) -> Option<u32> {
    let stride = image.width().checked_mul(4).filter(|stride| *stride != 0)?;
    let len = usize::try_from(u64::from(stride) * u64::from(image.height())).ok()?;
    bytes.clear();
    bytes.try_reserve(len).ok()?;
    bytes.resize(len, 0);
    for (y, row) in bytes.chunks_exact_mut(stride as usize).enumerate() {
        let Some((_, pixels)) = image.row_span(u32::try_from(y).ok()?, 0, image.width()) else {
            continue;
        };
        encode_segment(row, pixels, order, u8::MAX);
    }
    Some(stride)
}

/// Encode what the buffer `layer` shows next lacks from the back buffer
/// `back`, and stage it.
///
/// # Errors
///
/// The engine's refusal to settle it.
fn bake_stale(
    layer: &mut Layer,
    back: &Surface,
    engine: &mut dyn LayerPresenter,
    (order, runner): (ChannelOrder, &dyn JobRunner),
) -> Result<(), DriverError> {
    let Some(baking) = layer.baking() else {
        return Ok(());
    };
    let Some((bytes, stride)) = engine.pixels(baking.held.id) else {
        return Ok(());
    };
    for &local in baking.held.stale.rects() {
        encode_from(
            (back, Point::ORIGIN),
            baking.at,
            local,
            (&mut *bytes, stride),
            order,
            runner,
        );
    }
    baking.done(engine)
}

/// Bake what `layer`'s buffer lacks of `view`'s picture, opaque RGBA8 written
/// in the engine's channel `order`.
///
/// # Errors
///
/// The engine's refusal to settle it.
fn bake_view(
    layer: &mut Layer,
    view: &View,
    engine: &mut dyn LayerPresenter,
    order: ChannelOrder,
) -> Result<(), DriverError> {
    let Some(baking) = layer.baking() else {
        return Ok(());
    };
    let Some((bytes, stride)) = engine.pixels(baking.held.id) else {
        return Ok(());
    };
    let (Ok(stride), Ok(width)) = (usize::try_from(stride), usize::try_from(view.size().0)) else {
        return Ok(());
    };
    let pitch = width.saturating_mul(4);
    let picture = view.pixels();
    for local in baking.held.stale.rects() {
        let (Ok(x), Ok(y)) = (usize::try_from(local.left()), usize::try_from(local.top())) else {
            continue;
        };
        let (columns, rows) = (
            x * 4..(x + local.width as usize) * 4,
            y..y + local.height as usize,
        );
        for row in rows {
            let (Some(from), Some(into)) = (
                picture.get(row * pitch + columns.start..row * pitch + columns.end),
                bytes.get_mut(row * stride + columns.start..row * stride + columns.end),
            ) else {
                continue;
            };
            match order {
                ChannelOrder::Rgba => into.copy_from_slice(from),
                ChannelOrder::Bgra => {
                    for (out, dot) in into
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(from.as_chunks::<4>().0)
                    {
                        let [red, green, blue, alpha] = *dot;
                        *out = [blue, green, red, alpha];
                    }
                }
            }
        }
    }
    baking.done(engine)
}

/// Hand `visit` each row of the `local` part of a layer's `bytes`, `stride`
/// bytes a row, in bands spread across `runner`: how far down `local` it is,
/// and its bytes there.
fn each_row(
    local: Rect,
    (bytes, stride): (&mut [u8], u32),
    runner: &dyn JobRunner,
    visit: &(dyn Fn(u32, &mut [u8]) + Sync),
) {
    let Some((left, top)) = local.surface_origin() else {
        return;
    };
    let (stride, rows, cols) = (stride as usize, local.height as usize, local.width as usize);
    let per_band = tairix_raster::band_rows(
        rows,
        tairix_parallel::bands(runner, rows, MIN_PARALLEL_BAND_PX.div_ceil(cols.max(1))),
    )
    .max(1) as usize;
    let (Some(region), Some(band_bytes)) = (
        bytes.get_mut(top as usize * stride..),
        per_band.checked_mul(stride),
    ) else {
        return;
    };
    let (first_byte, row_bytes) = (left as usize * 4, cols * 4);
    let pieces = region
        .chunks_mut(band_bytes.max(1))
        .take(rows.div_ceil(per_band))
        .enumerate();
    tairix_parallel::for_each_drawn(runner, pieces, &|(band, chunk): (usize, &mut [u8])| {
        for (step, row) in chunk.chunks_mut(stride.max(1)).enumerate() {
            let line = band * per_band + step;
            if line >= rows {
                break;
            }
            if let (Ok(line), Some(row)) = (
                u32::try_from(line),
                row.get_mut(first_byte..first_byte + row_bytes),
            ) {
                visit(line, row);
            }
        }
    });
}

/// Encode the `local` part of a layer at `at` into its `target` bytes, read
/// from `source`, whose top-left lies at `origin` on screen.
fn encode_from(
    (source, origin): (&Surface, Point),
    at: Rect,
    local: Rect,
    target: (&mut [u8], u32),
    order: ChannelOrder,
    runner: &dyn JobRunner,
) {
    let read = Point::new(
        at.left()
            .saturating_add(local.left())
            .saturating_sub(origin.x),
        at.top()
            .saturating_add(local.top())
            .saturating_sub(origin.y),
    );
    let (Ok(left), Ok(top)) = (u32::try_from(read.x), u32::try_from(read.y)) else {
        return;
    };
    each_row(local, target, runner, &|line, row| {
        if let Some((_, pixels)) = source.row_span(top.saturating_add(line), left, local.width) {
            encode_segment(row, pixels, order, u8::MAX);
        }
    });
}

/// Bake what a frost `layer` of `window` lacks into the buffer it shows next:
/// the field everywhere, then the corners over it from the back buffer, where
/// the frame mixed the window's shape over what lies beneath them.
///
/// The corners the layer holds follow the window: where they left and where
/// they arrived are staled, and so is what `composed` changed beneath them.
///
/// # Errors
///
/// The engine's refusal to settle it.
fn bake_frost(
    layer: &mut Layer,
    window: &Window,
    field: &FrostField,
    back: &Surface,
    composed: &Region,
    engine: &mut dyn LayerPresenter,
    (order, runner): (ChannelOrder, &dyn JobRunner),
) -> Result<(), DriverError> {
    let corners = frost::corners(window.bounds(), window.shape())
        .map(|corner| corner.intersection(&layer.shows));
    if layer.corners != corners {
        for corner in layer.corners.into_iter().chain(corners) {
            layer.dirty(corner);
        }
        layer.corners = corners;
    }
    for &rect in composed.rects() {
        for corner in corners {
            layer.dirty(rect.intersection(&corner));
        }
    }
    let Some(baking) = layer.baking() else {
        return Ok(());
    };
    let Some((bytes, stride)) = engine.pixels(baking.held.id) else {
        return Ok(());
    };
    let at = baking.at;
    for &local in baking.held.stale.rects() {
        encode_from(
            (field.pixels(), at.origin),
            at,
            local,
            (&mut *bytes, stride),
            order,
            runner,
        );
        let screen = Rect::new(
            at.left().saturating_add(local.left()),
            at.top().saturating_add(local.top()),
            local.width,
            local.height,
        );
        for corner in corners {
            let piece = screen.intersection(&corner);
            if piece.is_empty() {
                continue;
            }
            let mixed = Rect::new(
                piece.left().saturating_sub(at.left()),
                piece.top().saturating_sub(at.top()),
                piece.width,
                piece.height,
            );
            encode_from(
                (back, Point::ORIGIN),
                at,
                mixed,
                (&mut *bytes, stride),
                order,
                runner,
            );
        }
    }
    baking.done(engine)
}

/// Columns a bake blends at a time, in a row of its own on the stack: enough
/// that a wide row is not slowed by its pieces.
const BAKE_COLS: usize = 1024;

/// Compose `source`, a window with its furniture, alone over nothing for the
/// `local` part of its layer at `at`, and encode it into the layer's `target`
/// bytes.
fn bake_window(
    source: (&Window, Option<&WindowChrome>),
    shadow: &ShadowKit,
    (at, local): (Rect, Rect),
    target: (&mut [u8], u32),
    order: ChannelOrder,
    runner: &dyn JobRunner,
) {
    let left = at.left().saturating_add(local.left());
    let top = at.top().saturating_add(local.top());
    each_row(local, target, runner, &|line, row| {
        let y = top.saturating_add_unsigned(line);
        let mut laid: ArrayVec<RowLayer<'_>, 2> = ArrayVec::new();
        window_layers(source, shadow, y, |layer| {
            let _ = laid.try_push(layer);
        });
        let front = match laid.last() {
            Some(RowLayer::Body(body)) => Some(body),
            _ => None,
        };
        let layers = RowLayers {
            under: Some(Pixel::TRANSPARENT),
            desktop: None,
            windows: &laid,
            pointer: &[],
            front,
            overlays: &[],
        };
        let round = RowRound {
            reveal: u8::MAX,
            dither: DitherRow::at(y.cast_unsigned()),
        };
        each_piece(row, left, |back, frame, first_x| {
            let targets = RowTargets {
                back,
                kept: false,
                frame: Some(frame),
            };
            let _work = compose_row(&layers, targets, first_x, order, round);
        });
    });
}

/// Lay the pointer overlay's `sprites` over nothing into its layer at `at`.
fn bake_sprites(
    sprites: &[Sprite<'_>],
    at: Rect,
    target: (&mut [u8], u32),
    order: ChannelOrder,
    runner: &dyn JobRunner,
) {
    let whole = Rect::new(0, 0, at.width, at.height);
    each_row(whole, target, runner, &|line, row| {
        let y = at.top().saturating_add_unsigned(line);
        let dither = DitherRow::at(y.cast_unsigned());
        let mut runs: ArrayVec<SpriteRun<'_>, MAX_SPRITES> = ArrayVec::new();
        for run in sprites.iter().filter_map(|sprite| sprite.run(y)) {
            let _ = runs.try_push(run);
        }
        each_piece(row, at.left(), |back, frame, first_x| {
            back.fill(Pixel::TRANSPARENT);
            for run in &runs {
                let _blended = blend_run(back, first_x, run.pixels, run.left, run.opacity, dither);
            }
            encode_segment(frame, back, order, u8::MAX);
        });
    });
}

/// Hand `bake` a layer's `row` from screen column `left`, [`BAKE_COLS`] at a
/// time: pixels to blend in, whatever they last held, the row's bytes for
/// them, and the column they begin at.
fn each_piece(row: &mut [u8], left: i32, mut bake: impl FnMut(&mut [Pixel], &mut [u8], i32)) {
    let mut back = [Pixel::TRANSPARENT; BAKE_COLS];
    let mut first_x = left;
    for frame in row.chunks_mut(BAKE_COLS * 4) {
        let Some(back) = back.get_mut(..frame.len() / 4) else {
            return;
        };
        bake(back, frame, first_x);
        first_x = first_x.saturating_add_unsigned(u32::try_from(back.len()).unwrap_or(u32::MAX));
    }
}

#[cfg(test)]
#[path = "layers_tests.rs"]
pub(super) mod tests;
