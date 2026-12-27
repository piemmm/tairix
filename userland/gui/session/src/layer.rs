//! Desktop layer surfaces: the session's policy for a surface placed on the
//! desktop outside any window of its own.
//!
//! The window engine has already checked the caller's kernel-attested
//! `CAP_DESKTOP_LAYER`, the geometry against the wire bound, and the
//! per-client and per-seat counts. What lives here is everything only the
//! session knows: the live UI scale the extent is re-checked against, the
//! work area the surface is clamped onto, which stacking anchor each depth
//! resolves to, and when both feeds must stop.
//!
//! # Why a layer surface is safe to hand out
//!
//! It is a user-interface spoofing primitive, so it is bounded structurally
//! rather than by trusting its holder, and each control below closes a
//! distinct attack:
//!
//! * **It cannot reproduce a surface the user is meant to trust.** Its sides
//!   are bounded below the narrowest surface the session draws for a trusted
//!   decision ([`LAYER_FITS_UNDER_TRUSTED_SURFACES`] proves that at compile
//!   time against each of them).
//! * **It cannot capture a keystroke.** It never enters the focus rotation,
//!   so even a pixel-perfect lookalike of a password field is typed past.
//! * **It cannot trap clicks.** It catches the pointer only where its own
//!   content is opaque, so its transparent margin is not an invisible
//!   screen-wide button.
//! * **It cannot cover the surfaces the user acts through.** Its highest
//!   depth sits below the icon bar, and a menu or tooltip raises over it.
//! * **It cannot watch a credential being entered.** Both feeds stop while a
//!   trusted surface is up, and the surface itself is hidden.

use alloc::vec::Vec;
use tairix_abi::window_ipc::{
    LayerDepth, StackPlace, TerrainPlate, DESKTOP_LAYER_MAX_PER_SEAT, DESKTOP_LAYER_MAX_PLATES,
    DESKTOP_LAYER_MAX_SIDE_LOGICAL,
};
use tairix_inline::ArrayVec;

use tairix_abi::Errno;
use tairix_geometry::Scale;
use tairix_log::EventId;
use tairix_wm::{Compositor, Point, PointerCatch, Rect, WindowId};

/// That a layer surface is too small to reproduce any surface the session
/// draws for a trusted decision: the authorisation sheet, or any alert.
///
/// The bound is the defence; this is the proof it still holds. Shrinking a
/// trusted prompt below the bound would let a holder render it at its own
/// size, so that change must fail the build rather than quietly open the
/// hole. The screen-filling surfaces — the lock screen, the greeter, the
/// trusted picker — are larger than any prompt and so are covered a
/// fortiori.
pub const LAYER_FITS_UNDER_TRUSTED_SURFACES: () = {
    assert!(DESKTOP_LAYER_MAX_SIDE_LOGICAL < crate::elevate::WIN_WIDTH);
    assert!(DESKTOP_LAYER_MAX_SIDE_LOGICAL < tairix_controls::ALERT_MIN_WIDTH);
};

/// Event id of a desktop layer surface opening, in the desktop session's
/// reserved range.
///
/// Opening one is a security decision: the holder gains presence on the
/// desktop outside any window of its own **and** a feed of the pointer's
/// position across the whole screen. The record names that plainly, so an
/// audit of who could watch the pointer does not have to be inferred from
/// the capability grant alone.
pub const LAYER_OPENED: EventId = EventId(20_010);

/// The exact message [`LAYER_OPENED`] is emitted with.
pub const LAYER_OPENED_MESSAGE: &str =
    "desktop layer surface opened; holder receives pointer position";

/// Event id of a refused desktop layer surface.
pub const LAYER_REFUSED: EventId = EventId(20_011);

/// The exact message [`LAYER_REFUSED`] is emitted with.
pub const LAYER_REFUSED_MESSAGE: &str = "desktop layer surface refused";

/// Event id of a desktop layer surface being retired.
pub const LAYER_RETIRED: EventId = EventId(20_012);

/// The exact message [`LAYER_RETIRED`] is emitted with.
pub const LAYER_RETIRED_MESSAGE: &str = "desktop layer surface retired";

/// Event id of the layer feeds starting or stopping as a trusted surface
/// comes and goes.
pub const LAYER_FEEDS: EventId = EventId(20_013);

/// The exact message [`LAYER_FEEDS`] is emitted with when a trusted surface
/// stops the feeds.
pub const LAYER_FEEDS_STOPPED_MESSAGE: &str =
    "desktop layer surface hidden and its feeds stopped for a trusted surface";

/// The exact message [`LAYER_FEEDS`] is emitted with when they resume.
pub const LAYER_FEEDS_RESUMED_MESSAGE: &str = "desktop layer surface feeds resumed";

/// One live desktop layer surface.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LayerSurface {
    /// The window-channel id the owning application names it by.
    pub ipc: u64,
    /// The compositor window showing it.
    pub wm: WindowId,
}

/// One live surface and what its feeds have told its holder.
struct Layer {
    surface: LayerSurface,
    /// Bumped whenever the desktop's shape this surface sees changes, so its
    /// holder can tell a stale pull from a fresh one.
    generation: u64,
    /// Whether the holder has been told about the current generation.
    generation_sent: bool,
    /// The last pointer position delivered, so an unmoved pointer costs
    /// nothing.
    delivered_pointer: Option<Point>,
    /// Whether it is on the screen, which is when its holder is fed.
    shown: bool,
    /// The terrain last observed, so a change is detected by comparing the
    /// desktop's actual shape rather than by hooking every mutation that
    /// could alter it — one of which would eventually be missed.
    seen: TerrainSnapshot,
}

impl Layer {
    /// A surface, `shown` or not, that has seen no terrain, so it is owed the current
    /// generation at once rather than nothing until the next window moves.
    fn fresh(surface: LayerSurface, shown: bool) -> Self {
        Self {
            surface,
            generation: 0,
            generation_sent: false,
            delivered_pointer: None,
            shown,
            seen: TerrainSnapshot::default(),
        }
    }

    fn terrain_changed(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.generation_sent = false;
    }
}

/// The session's layer-surface state: every live surface, the pointer sample
/// not yet delivered, and whether a trusted surface has stopped the feeds.
#[derive(Default)]
pub struct LayerState {
    /// Held to the engine's own per-seat bound, so a surface the engine
    /// admitted always has a place and none past it can.
    layers: ArrayVec<Layer, DESKTOP_LAYER_MAX_PER_SEAT>,
    /// The pointer position seen since the last frame, awaiting delivery.
    pending_pointer: Option<Point>,
    /// Whether a trusted surface is up, which hides every surface and stops
    /// all their feeds.
    suppressed: bool,
    /// Security decisions awaiting the session's log.
    ///
    /// Bounded, and deliberately: a client that hammers a refused request
    /// must not be able to grow this without limit. Beyond the bound the
    /// *count* still rises, so a flood is visible in the record as a flood
    /// rather than silently dropped.
    decisions: Vec<LayerDecision>,
    /// Decisions dropped because the queue was full, reported with the next
    /// drain so a flood is never invisible.
    decisions_lost: u32,
}

/// How many unlogged layer decisions the session holds before it starts
/// counting them instead.
///
/// A validation bound on a queue an untrusted client drives, not a capacity:
/// a refused request is cheap to issue, so the queue must not be a way to
/// make the session allocate.
const DECISION_QUEUE_MAX: usize = 16;

/// The terrain last observed, held so the next observation can be compared
/// against it exactly.
///
/// Bounded by the reply's own plate bound, so the snapshot costs what one
/// answer costs and never grows with the desktop.
struct TerrainSnapshot {
    plates: [TerrainPlate; DESKTOP_LAYER_MAX_PLATES as usize],
    len: usize,
}

impl Default for TerrainSnapshot {
    fn default() -> Self {
        Self {
            plates: [TerrainPlate {
                x: 0,
                y: 0,
                width_px: 1,
                height_px: 1,
            }; DESKTOP_LAYER_MAX_PLATES as usize],
            len: 0,
        }
    }
}

/// One security decision about a layer surface, awaiting the session's log.
///
/// Recorded here and drained by the session rather than written from the
/// policy, so this module stays host-testable and free of a log sink — the
/// same shape every other session surface's first-showing notice uses.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LayerDecision {
    /// A surface was opened; its holder now receives pointer position.
    Opened,
    /// A request was refused, with the reason.
    Refused(Errno),
    /// A surface was retired.
    Retired,
}

/// One feed message the session owes a holder after a frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LayerFeed {
    /// The desktop's shape changed; the holder pulls the answer when ready.
    Terrain {
        /// The surface to address.
        ipc: u64,
        /// The generation a pull will answer at or after.
        generation: u64,
    },
    /// Where the pointer is now, in physical screen pixels.
    Pointer {
        /// The surface to address.
        ipc: u64,
        /// Screen position.
        x: i32,
        /// Screen position.
        y: i32,
    },
}

impl LayerState {
    /// Whether any surface is open.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// Whether another surface has a place.
    #[must_use]
    pub const fn has_room(&self) -> bool {
        !self.layers.is_full()
    }

    /// Adopt a newly opened surface.
    ///
    /// # Errors
    ///
    /// [`Errno::LimitExceeded`] when the seat already holds as many surfaces
    /// as it admits.
    pub fn opened(&mut self, surface: LayerSurface) -> Result<(), Errno> {
        self.layers
            .try_push(Layer::fresh(surface, !self.suppressed))
            .map_err(|_| Errno::LimitExceeded)
    }

    /// Forget the surface named by window-channel id `ipc`, answering
    /// whether it was a live one.
    ///
    /// Retiring a layer surface is an ordinary window close, so this is
    /// driven from the same teardown every window takes.
    pub fn closed(&mut self, ipc: u64) -> bool {
        let Some(at) = self
            .layers
            .iter()
            .position(|layer| layer.surface.ipc == ipc)
        else {
            return false;
        };
        self.layers.remove(at);
        self.note(LayerDecision::Retired);
        true
    }

    /// Note that the desktop's shape changed for every surface.
    ///
    /// A burst of window movement bumps this many times and costs each
    /// holder one event, because the event carries a generation rather than
    /// the terrain itself.
    pub fn terrain_changed(&mut self) {
        for layer in &mut self.layers {
            layer.terrain_changed();
        }
    }

    /// Compare the desktop each surface sees against what it last saw,
    /// bumping that surface's generation when it differs.
    ///
    /// Asked once a frame rather than hooked onto every move, resize, open,
    /// close, raise, and hide that could change it: an exact comparison
    /// against a bounded snapshot cannot miss a change, where a hook on each
    /// mutation site eventually would. It costs one pass over the visible
    /// windows per surface, and both are a handful.
    pub fn observe_terrain(&mut self, compositor: &Compositor) {
        for layer in &mut self.layers {
            let mut plates = [TerrainPlate {
                x: 0,
                y: 0,
                width_px: 1,
                height_px: 1,
            }; DESKTOP_LAYER_MAX_PLATES as usize];
            let len = terrain_into(compositor, layer.surface.wm, &mut plates);
            if len == layer.seen.len && plates[..len] == layer.seen.plates[..len] {
                continue;
            }
            layer.seen.plates = plates;
            layer.seen.len = len;
            layer.terrain_changed();
        }
    }

    /// Note where the pointer is, without delivering anything yet.
    ///
    /// Samples arrive far faster than frames, so they are coalesced here and
    /// at most one survives to [`take_feeds`](Self::take_feeds).
    pub fn pointer_moved(&mut self, at: Point) {
        self.pending_pointer = Some(at);
    }

    /// Hide or show every surface and stop or restart all their feeds as
    /// `suppressed` says, answering whether that changed.
    ///
    /// Suppression is what keeps a holder from watching the pointer over a
    /// password field: while a trusted surface is up no surface is composited
    /// and nothing at all is delivered. Nothing is *queued* either — a
    /// suppressed sample is dropped, not held back to be replayed the moment
    /// the prompt goes away.
    ///
    /// A surface past the bound, as a smaller scale leaves one drawn for a
    /// larger, is hidden and unfed too until its holder resizes it within it.
    pub fn set_suppressed(&mut self, suppressed: bool, compositor: &mut Compositor) -> bool {
        let changed = core::mem::replace(&mut self.suppressed, suppressed) != suppressed;
        if suppressed {
            self.pending_pointer = None;
        }
        let scale = compositor.scale();
        for layer in &mut self.layers {
            let window = compositor.window(layer.surface.wm);
            let fits = window.is_some_and(|window| fits_layer_bound(window.client_size(), scale));
            let shown = fits && !suppressed;
            if shown == layer.shown {
                continue;
            }
            layer.shown = shown;
            layer.delivered_pointer = None;
            compositor.set_visible(layer.surface.wm, shown);
        }
        changed
    }

    /// Whether a trusted surface is currently suppressing the feeds.
    #[must_use]
    pub const fn is_suppressed(&self) -> bool {
        self.suppressed
    }

    /// Record a security decision for the session to log.
    pub fn note(&mut self, decision: LayerDecision) {
        if self.decisions.len() >= DECISION_QUEUE_MAX {
            self.decisions_lost = self.decisions_lost.saturating_add(1);
            return;
        }
        self.decisions.push(decision);
    }

    /// Hand every recorded decision to `report`, and the number that were
    /// dropped since the last drain, clearing both.
    pub fn report_decisions(
        &mut self,
        mut report: impl FnMut(LayerDecision),
        lost: impl FnOnce(u32),
    ) {
        for decision in self.decisions.drain(..) {
            report(decision);
        }
        let dropped = core::mem::take(&mut self.decisions_lost);
        if dropped != 0 {
            lost(dropped);
        }
    }

    /// Take the feed messages owed after this frame: for each surface, at
    /// most one terrain notice and at most one pointer position.
    ///
    /// A pointer that has not moved since a surface's last delivery produces
    /// nothing for it, so an idle desktop costs no messages at all.
    pub fn take_feeds(&mut self) -> impl Iterator<Item = LayerFeed> {
        let mut feeds = [[None; 2]; DESKTOP_LAYER_MAX_PER_SEAT];
        let pointer = self.pending_pointer.take();
        if !self.suppressed {
            for (layer, owed) in self.layers.iter_mut().zip(&mut feeds) {
                if !layer.shown {
                    continue;
                }
                let ipc = layer.surface.ipc;
                if !layer.generation_sent {
                    layer.generation_sent = true;
                    owed[0] = Some(LayerFeed::Terrain {
                        ipc,
                        generation: layer.generation,
                    });
                }
                if let Some(at) = pointer.filter(|&at| layer.delivered_pointer != Some(at)) {
                    layer.delivered_pointer = Some(at);
                    owed[1] = Some(LayerFeed::Pointer {
                        ipc,
                        x: at.x,
                        y: at.y,
                    });
                }
            }
        }
        feeds.into_iter().flatten().flatten()
    }
}

/// Where a layer surface of `size` physical pixels asking for `at` actually
/// goes: clamped whole onto `work_area`.
///
/// An application never learns the screen's geometry from this — it asks for
/// a point and the session decides — so an off-screen ask is an ordinary
/// request, not an error.
#[must_use]
pub fn clamped_origin(at: (i32, i32), size: (u32, u32), work_area: Rect) -> Point {
    Rect::new(at.0, at.1, size.0, size.1)
        .clamped_onto(work_area)
        .origin
}

/// Whether a surface of `size` physical pixels is within the layer bound at
/// the live `scale`.
///
/// The wire bound is the ceiling at a UI scale of one; this is the same bound
/// in the physical pixels the desktop is actually drawn in, so a surface
/// cannot grow past it by asking on a high-density screen.
#[must_use]
pub fn fits_layer_bound(size: (u32, u32), scale: Scale) -> bool {
    let max = scale.scale_length(DESKTOP_LAYER_MAX_SIDE_LOGICAL);
    size.0 <= max && size.1 <= max
}

/// Stack, shape, and pin a freshly opened layer surface `wm`.
///
/// One place for the four properties that make a layer surface containable,
/// so an open and a later move cannot disagree about any of them.
pub fn apply_participation(
    compositor: &mut Compositor,
    wm: WindowId,
    anchor: Option<WindowId>,
    depth: LayerDepth,
) {
    // Only the pixels it drew catch the pointer, so a transparent margin is
    // not an invisible screen-wide button.
    compositor.set_pointer_catch(wm, PointerCatch::Shape);
    // Never the focused window: a lookalike that cannot be typed into
    // captures nothing.
    compositor.set_focusable(wm, false);
    stack_at_depth(compositor, wm, anchor, depth);
}

/// Put `wm` in the stacking position `depth` names.
///
/// `Above` goes under the icon bar rather than to the front, so a layer
/// surface can never cover the session's own chrome; with no bar on the seat
/// there is nothing to sit under and the front is the honest answer.
pub fn stack_at_depth(
    compositor: &mut Compositor,
    wm: WindowId,
    anchor: Option<WindowId>,
    depth: LayerDepth,
) {
    match depth {
        LayerDepth::Below => {
            compositor.lower(wm);
        }
        LayerDepth::Above => match anchor {
            Some(bar) => {
                compositor.stack_against(wm, bar, StackPlace::Behind);
            }
            None => {
                compositor.raise(wm);
            }
        },
    }
}

/// The terrain `wm` sees, written into `out` and answered as the count.
///
/// Rectangles and back-to-front order only: no identity, no title, no owner,
/// no pixels. A desktop with more visible windows than `out` holds is
/// reported truncated to the frontmost, which are the ones a surface can
/// actually meet.
pub fn terrain_into(compositor: &Compositor, wm: WindowId, out: &mut [TerrainPlate]) -> usize {
    if out.is_empty() {
        return 0;
    }
    // A rectangle with no area names nothing a surface could walk on, so it
    // is not terrain and is not counted against the reply either.
    let plates = || {
        compositor
            .terrain(wm)
            .filter(|rect| rect.width != 0 && rect.height != 0)
    };
    // Keep the frontmost when the desktop is deeper than the reply: those are
    // the windows a surface can actually meet.
    let drop_first = plates().count().saturating_sub(out.len());
    let mut written = 0usize;
    for rect in plates().skip(drop_first) {
        out[written] = TerrainPlate {
            x: rect.left(),
            y: rect.top(),
            width_px: rect.width,
            height_px: rect.height,
        };
        written += 1;
    }
    written
}

/// The refusal a layer request gets when the session cannot serve one.
///
/// Named so the open path and the place path answer the same way, and so the
/// reason a surface was refused is a value rather than a scattering of
/// literals.
#[must_use]
pub const fn no_display() -> Errno {
    Errno::NotFound
}

#[cfg(test)]
#[path = "layer_tests.rs"]
mod tests;
