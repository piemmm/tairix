//! Root-viewport scroll bars: the furniture a window's client area wears — a
//! decorated top-level window's declared bars, or those of a window a hosted
//! desktop nests in another (`plans/GUI-CONTROLS-DESIGN.md` §11.17,
//! §11.28–§11.31) — drawn and worked by the one shared [`ScrollBar`] control.
//!
//! A [`RootViewport`] holds a bar for each axis its window declares, laid out
//! against the client rectangle: beside it, where the frame grows by the
//! bars' breadth so they cover none of the client's pixels, or over its
//! trailing and bottom edges. A junction of two bars is a [`ResizeGrabber`]
//! on a resizable window and an inert [`ScrollCorner`] on any other. The bars
//! scroll nothing themselves: each scroll the user asks for is a
//! [`ScrollRequest`] for the window's owner, and they follow the content only
//! when the owner restates them.

use tairix_abi::window_ipc::{ScrollAxis, ScrollBarPlace, ScrollBars, ScrollRequest, ScrollSpan};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_input::InputEvent;
use tairix_raster::{Pixel, Surface};
use tairix_theme::Theme;

use crate::scroll::{ScrollModel, ScrollOrientation, ScrollRange};
use crate::scrollbar::{ScrollAction, ScrollBar, ScrollPart};
use crate::window::{ResizeGrabber, ScrollCorner};

/// What of a window's root viewport a point falls on.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FurnitureHit {
    /// None of it.
    Client,
    /// A bar, and which part of it.
    Bar(ScrollAxis, ScrollPart),
    /// The junction of the two bars.
    Corner,
}

/// Where a root viewport's bars stand, in the same coordinates as the client
/// rectangle they were laid out against.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FurnitureLayout {
    /// The up-and-down bar.
    pub vertical: Option<Rect>,
    /// The across bar.
    pub horizontal: Option<Rect>,
    /// The junction of the two.
    pub corner: Option<Rect>,
}

/// A window's root-viewport scroll bars.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RootViewport {
    place: ScrollBarPlace,
    /// Where the owner last declared they stand: taken up only while no press
    /// is held, so the bars never move under an interaction.
    declared: ScrollBarPlace,
    vertical: Option<ScrollBar>,
    horizontal: Option<ScrollBar>,
    breadth: u32,
    /// The bar a press began on, which every pointer event reaches until the
    /// press ends.
    pressed: Option<ScrollAxis>,
    /// Where the pointer was last seen, which a press lands at.
    pointer: Point,
    /// A step held down repeats.
    repeats: bool,
    /// Where the owner was last asked to scroll each axis, up and down then
    /// across, since it last restated it: a wheel turn adds to it, while the
    /// bars are drawn where the owner says.
    asked: [Option<u64>; 2],
}

impl RootViewport {
    /// The bars `bars` declares over a client `client` pixels across and
    /// down, as broad as a bar is in `theme` at `scale`.
    #[must_use]
    pub fn new(bars: &ScrollBars, client: (u32, u32), (scale, theme): (Scale, &Theme)) -> Self {
        let mut viewport = Self {
            place: bars.place,
            declared: bars.place,
            vertical: None,
            horizontal: None,
            breadth: ScrollBar::breadth(scale, theme),
            pressed: None,
            pointer: Point::ORIGIN,
            repeats: bars.repeats,
            asked: [None; 2],
        };
        viewport.restate(bars, client);
        viewport
    }

    /// The bars as `bars` restates them over a client `client` pixels across
    /// and down: an axis it keeps keeps its bar's look, one it drops goes.
    pub fn restate(&mut self, bars: &ScrollBars, client: (u32, u32)) {
        self.declared = bars.place;
        self.repeats = bars.repeats;
        self.asked = [None; 2];
        for axis in [ScrollAxis::Vertical, ScrollAxis::Horizontal] {
            let span = match axis {
                ScrollAxis::Vertical => bars.vertical,
                ScrollAxis::Horizontal => bars.horizontal,
            };
            let slot = self.slot(axis);
            match (span, slot.as_mut()) {
                (Some(span), Some(bar)) => bar.set_model(model(span, along(axis, client))),
                (Some(span), None) => {
                    *slot = Some(ScrollBar::new(
                        orientation(axis),
                        model(span, along(axis, client)),
                    ));
                }
                (None, _) => *slot = None,
            }
        }
        if self.pressed.is_some_and(|axis| self.bar(axis).is_none()) {
            self.pressed = None;
        }
        if self.pressed.is_none() {
            self.place = self.declared;
        }
    }

    /// The bars as broad as a bar is in `theme` at `scale`, for a change of
    /// either.
    pub fn restyle(&mut self, scale: Scale, theme: &Theme) {
        self.breadth = ScrollBar::breadth(scale, theme);
    }

    /// The bars over a client now `client` pixels across and down, their
    /// content and offsets as they were.
    pub fn resize(&mut self, client: (u32, u32)) {
        for axis in [ScrollAxis::Vertical, ScrollAxis::Horizontal] {
            if let Some(bar) = self.slot(axis) {
                let range = bar.model().range();
                let shown = range.resize(range.content_extent(), u64::from(along(axis, client)));
                bar.set_model(ScrollModel::in_pixels(shown, bar.model().line_step()));
            }
        }
    }

    /// Where the bars stand.
    #[must_use]
    pub const fn place(&self) -> ScrollBarPlace {
        self.place
    }

    /// How far the bars widen the frame beside the client: across on its
    /// trailing edge and down on its bottom one.
    #[must_use]
    pub const fn beside(&self) -> (u32, u32) {
        match self.place {
            ScrollBarPlace::Beside => (
                if self.vertical.is_some() {
                    self.breadth
                } else {
                    0
                },
                if self.horizontal.is_some() {
                    self.breadth
                } else {
                    0
                },
            ),
            ScrollBarPlace::Over => (0, 0),
        }
    }

    /// The bars' rectangles against the client rectangle `client`.
    #[must_use]
    pub fn layout(&self, client: Rect) -> FurnitureLayout {
        let b = self.breadth;
        let both = self.vertical.is_some() && self.horizontal.is_some();
        let short = if both { b } else { 0 };
        let (right, bottom) = match self.place {
            ScrollBarPlace::Beside => (client.right(), client.bottom()),
            ScrollBarPlace::Over => (
                client.right().saturating_sub_unsigned(b),
                client.bottom().saturating_sub_unsigned(b),
            ),
        };
        let (down, across) = match self.place {
            ScrollBarPlace::Beside => (client.height, client.width),
            ScrollBarPlace::Over => (
                client.height.saturating_sub(short),
                client.width.saturating_sub(short),
            ),
        };
        FurnitureLayout {
            vertical: self
                .vertical
                .as_ref()
                .map(|_| Rect::new(right, client.top(), b, down)),
            horizontal: self
                .horizontal
                .as_ref()
                .map(|_| Rect::new(client.left(), bottom, across, b)),
            corner: both.then(|| Rect::new(right, bottom, b, b)),
        }
    }

    /// What of the bars laid out against `client` the point `point` falls
    /// on.
    #[must_use]
    pub fn hit(&self, client: Rect, point: Point, scale: Scale, theme: &Theme) -> FurnitureHit {
        let layout = self.layout(client);
        if layout.corner.is_some_and(|corner| corner.contains(point)) {
            return FurnitureHit::Corner;
        }
        for (axis, bounds) in bounds_of(&layout) {
            if let (Some(bar), Some(bounds)) = (self.bar(axis), bounds) {
                if bounds.contains(point) {
                    return FurnitureHit::Bar(axis, bar.part_at(bounds, point, scale, theme));
                }
            }
        }
        FurnitureHit::Client
    }

    /// Feed a pointer `event` to the bars laid out against `client`, which
    /// report into `damage` where they now draw differently: what a press, a
    /// hold or a drag asks of the window's owner, if anything.
    ///
    /// A move reaches both bars, so each knows whether the pointer is over
    /// it; a press reaches the bar under the pointer and every event after
    /// it that bar alone, until the press ends.
    pub fn on_pointer(
        &mut self,
        client: Rect,
        event: &InputEvent,
        (scale, theme): (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<(ScrollAxis, ScrollRequest)> {
        if let InputEvent::PointerMoved { to } = event {
            self.pointer = *to;
        }
        let layout = self.layout(client);
        let ends = matches!(
            event,
            InputEvent::PointerReleased { .. } | InputEvent::PointerCancelled
        );
        let mut asked = None;
        for (axis, bounds) in bounds_of(&layout) {
            let Some(bounds) = bounds else {
                continue;
            };
            let reaches = match (self.pressed, event) {
                (Some(pressed), _) => pressed == axis,
                (None, InputEvent::PointerPressed { .. }) => bounds.contains(self.pointer),
                (None, _) => true,
            };
            if !reaches {
                continue;
            }
            let Some((action, took)) = self.asking(axis, |bar| {
                let action = bar.on_pointer(event, bounds, scale, theme, damage);
                let took = matches!(event, InputEvent::PointerPressed { .. })
                    && (bar.is_pressing() || bar.held().is_some());
                (action.map(|action| request(bar, action)), took)
            }) else {
                continue;
            };
            asked = asked.or_else(|| action.map(|request| (axis, request)));
            if took {
                self.pressed = Some(axis);
            }
        }
        if ends {
            self.pressed = None;
            self.place = self.declared;
        }
        asked
    }

    /// Wheel `dx`/`dy` scroll units over the window, each bar taking its own
    /// axis: what it asks of the owner, up and down then across.
    pub fn wheel(
        &mut self,
        client: Rect,
        (dx, dy): (i32, i32),
        scale: Scale,
        damage: &mut Region,
    ) -> [Option<ScrollRequest>; 2] {
        let layout = self.layout(client);
        let mut asked = [None; 2];
        for (index, (axis, bounds)) in bounds_of(&layout).into_iter().enumerate() {
            let Some(bounds) = bounds else {
                continue;
            };
            // A turn adds to the last one asked even when the owner has not
            // caught up with it yet, so a quick spin is not cut short.
            let from = self.asked[axis_index(axis)];
            asked[index] = self
                .asking(axis, |bar| {
                    if let Some(offset) = from {
                        bar.set_model(bar.model().scroll_to(offset));
                    }
                    let action = bar.wheel(dx, dy, scale, bounds, damage);
                    (action.map(|action| request(bar, action)), ())
                })
                .and_then(|(request, ())| request);
        }
        asked
    }

    /// When the held press steps next, as a monotonic instant, if one would.
    pub fn repeat_deadline(&mut self, now_ns: u64) -> Option<u64> {
        let axis = self.pressed.filter(|_| self.repeats)?;
        self.slot(axis).as_mut()?.repeat_deadline(now_ns)
    }

    /// The held press stepped once if it is due at `now_ns`, for bars laid
    /// out against `client`: what that asks of the owner.
    pub fn repeat(
        &mut self,
        now_ns: u64,
        client: Rect,
        (scale, theme): (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<(ScrollAxis, ScrollRequest)> {
        let axis = self.pressed.filter(|_| self.repeats)?;
        let layout = self.layout(client);
        let bounds = match axis {
            ScrollAxis::Vertical => layout.vertical,
            ScrollAxis::Horizontal => layout.horizontal,
        }?;
        let (request, ()) = self.asking(axis, |bar| {
            let action = bar.repeat(now_ns, bounds, scale, theme, damage);
            (action.map(|action| request(bar, action)), ())
        })?;
        Some((axis, request?))
    }

    /// Run `event` over the bar along `axis`, then draw it again where its
    /// owner says, noting where a request asked it to: the bars scroll
    /// nothing themselves, so a scroll the owner declines leaves the thumb
    /// with the content. `None` for an axis with no bar.
    fn asking<T>(
        &mut self,
        axis: ScrollAxis,
        event: impl FnOnce(&mut ScrollBar) -> (Option<ScrollRequest>, T),
    ) -> Option<(Option<ScrollRequest>, T)> {
        let index = axis_index(axis);
        let bar = self.slot(axis).as_mut()?;
        let shown = bar.model();
        let (request, out) = event(bar);
        let worked = bar.model().offset();
        bar.set_model(shown);
        if request.is_some() {
            self.asked[index] = Some(worked);
        }
        Some((request, out))
    }

    /// Any press the bars laid out against `client` hold ended, as for a
    /// gesture taken from them, reporting the bar it was on into `damage`.
    pub fn let_go(&mut self, client: Rect, damage: &mut Region) {
        let layout = self.layout(client);
        for (axis, bounds) in bounds_of(&layout) {
            if let (Some(bar), Some(bounds)) = (self.slot(axis).as_mut(), bounds) {
                if bar.is_pressing() || bar.held().is_some() {
                    damage.add(bounds);
                }
                bar.let_go();
            }
        }
        self.pressed = None;
        self.place = self.declared;
    }

    /// Whether one of the bars holds a press.
    #[must_use]
    pub const fn held(&self) -> bool {
        self.pressed.is_some()
    }

    /// The bars and their junction laid out against `client`, drawn on the
    /// frame's `plate` into `drawn`, each in a surface the size of its own
    /// rectangle; `resizable` draws the junction as a grabber. A piece whose
    /// rectangle kept its size is drawn again in the surface it already has.
    pub fn draw(
        &self,
        client: Rect,
        (plate, resizable): (Pixel, bool),
        (scale, theme): (Scale, &Theme),
        drawn: &mut DrawnBars,
    ) {
        let layout = self.layout(client);
        let bar = |axis: ScrollAxis| {
            move |surface: &mut Surface, at: Rect| {
                if let Some(bar) = self.bar(axis) {
                    bar.render(surface, at, scale, theme);
                }
            }
        };
        redraw(
            &mut drawn.vertical,
            layout.vertical,
            plate,
            bar(ScrollAxis::Vertical),
        );
        redraw(
            &mut drawn.horizontal,
            layout.horizontal,
            plate,
            bar(ScrollAxis::Horizontal),
        );
        redraw(&mut drawn.corner, layout.corner, plate, |surface, at| {
            if resizable {
                ResizeGrabber::new().render(surface, at, scale, theme);
            } else {
                ScrollCorner::new().render(surface, at, scale, theme);
            }
        });
    }

    /// The bar along `axis`, if declared.
    const fn bar(&self, axis: ScrollAxis) -> Option<&ScrollBar> {
        match axis {
            ScrollAxis::Vertical => self.vertical.as_ref(),
            ScrollAxis::Horizontal => self.horizontal.as_ref(),
        }
    }

    const fn slot(&mut self, axis: ScrollAxis) -> &mut Option<ScrollBar> {
        match axis {
            ScrollAxis::Vertical => &mut self.vertical,
            ScrollAxis::Horizontal => &mut self.horizontal,
        }
    }
}

/// A root viewport's bars and their junction drawn, each with the rectangle
/// it was drawn for.
#[derive(Debug, Default)]
pub struct DrawnBars {
    /// The up-and-down bar.
    pub vertical: Option<(Rect, Surface)>,
    /// The across bar.
    pub horizontal: Option<(Rect, Surface)>,
    /// The junction of the two.
    pub corner: Option<(Rect, Surface)>,
}

impl DrawnBars {
    /// Each drawn piece and its rectangle.
    pub fn pieces(&self) -> impl Iterator<Item = &(Rect, Surface)> {
        [&self.vertical, &self.horizontal, &self.corner]
            .into_iter()
            .flatten()
    }
}

/// Draw `piece` again for `bounds` on `plate` through `paint`, in the
/// surface it already has when that is the size `bounds` needs.
fn redraw(
    piece: &mut Option<(Rect, Surface)>,
    bounds: Option<Rect>,
    plate: Pixel,
    paint: impl FnOnce(&mut Surface, Rect),
) {
    let Some(bounds) = bounds else {
        *piece = None;
        return;
    };
    let kept = piece
        .take()
        .map(|(_, surface)| surface)
        .filter(|surface| (surface.width(), surface.height()) == (bounds.width, bounds.height));
    let surface = match kept {
        Some(mut surface) => {
            surface.pixels_mut().fill(plate);
            Some(surface)
        }
        None => Surface::filled(bounds.width, bounds.height, plate),
    };
    *piece = surface.map(|mut surface| {
        paint(&mut surface, Rect::new(0, 0, bounds.width, bounds.height));
        (bounds, surface)
    });
}

/// Where `axis` sits in a per-axis array, up and down first.
const fn axis_index(axis: ScrollAxis) -> usize {
    match axis {
        ScrollAxis::Vertical => 0,
        ScrollAxis::Horizontal => 1,
    }
}

/// Each axis and the rectangle its bar stands in, up and down first.
const fn bounds_of(layout: &FurnitureLayout) -> [(ScrollAxis, Option<Rect>); 2] {
    [
        (ScrollAxis::Vertical, layout.vertical),
        (ScrollAxis::Horizontal, layout.horizontal),
    ]
}

/// The owner's request a bar's `action` stands for: a step for the part a
/// press holds, else a scroll to where the bar was dragged.
fn request(bar: &ScrollBar, action: ScrollAction) -> ScrollRequest {
    let ScrollAction::ScrollTo { offset } = action;
    match bar.held() {
        Some(ScrollPart::Decrement) => ScrollRequest::Line { forward: false },
        Some(ScrollPart::Increment) => ScrollRequest::Line { forward: true },
        Some(ScrollPart::TrackBefore) => ScrollRequest::Page { forward: false },
        Some(ScrollPart::TrackAfter) => ScrollRequest::Page { forward: true },
        _ => ScrollRequest::To(offset),
    }
}

/// The pixel model of `span` over a viewport `viewport` pixels long.
fn model(span: ScrollSpan, viewport: u32) -> ScrollModel {
    ScrollModel::in_pixels(
        ScrollRange::new(span.content, u64::from(viewport), span.offset),
        u64::from(span.line),
    )
}

const fn orientation(axis: ScrollAxis) -> ScrollOrientation {
    match axis {
        ScrollAxis::Vertical => ScrollOrientation::Vertical,
        ScrollAxis::Horizontal => ScrollOrientation::Horizontal,
    }
}

/// A client's extent along `axis`.
const fn along(axis: ScrollAxis, (across, down): (u32, u32)) -> u32 {
    match axis {
        ScrollAxis::Vertical => down,
        ScrollAxis::Horizontal => across,
    }
}

#[cfg(test)]
#[path = "viewport_tests.rs"]
mod tests;
