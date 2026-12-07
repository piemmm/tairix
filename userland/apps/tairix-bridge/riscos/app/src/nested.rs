//! A window nested in another, its furniture drawn by the front end in the
//! TAIRiX look with the shared controls and handled as RISC OS handles it
//! (`plans/RISCOS-EMULATOR.md` §9.3): its frame's title band and rim, the
//! root-viewport bars beside its visible area, and their junction resizing it
//! where it has an adjust-size icon. What the user does with them is asked of
//! its task as RISC OS asks it, in the top-level window's picture's pixels.

use alloc::vec::Vec;

use tairix_controls::{
    FurnitureHit, RootViewport, TitleBarEvent, WindowActivationState, WindowControlKind,
    WindowFrame, WindowFurnitureState, WindowSizeState,
};
use tairix_geometry::{Point, Rect, Region, Scale};
use tairix_input::InputEvent;
use tairix_raster::{Color, Surface};
use tairix_riscos_kernel::desktop::wimp::handle;
use tairix_riscos_kernel::desktop::wimp::window::{ADJUST, CLOSE, TITLE, TOGGLE};
use tairix_riscos_kernel::desktop::{Asked, Furniture};
use tairix_riscos_session::protocol::NestedShown;
use tairix_theme::Theme;

use crate::frame::{Scroll, Scrolling};
use crate::placing;
use crate::tasks::shown;

/// One nested window's furniture.
pub struct NestedFrame {
    handle: u32,
    /// The window in front of it among its parent's nested windows.
    in_front: u32,
    /// Where its task last opened it, in OS units.
    visible: [i32; 4],
    scrolling: Scrolling,
    /// Whether it has the input focus.
    focused: bool,
    /// Its outline, its work area and where its furniture shows, in the
    /// top-level window's picture.
    outer: Rect,
    client: Rect,
    ring: Vec<Rect>,
    frame: WindowFrame,
    bars: Option<RootViewport>,
    /// Whether the bars' junction resizes it.
    resizes: bool,
    /// The press its furniture holds.
    held: Option<Held>,
    /// Where the pointer was last seen.
    pointer: Point,
    /// Where it stood before it was toggled to its full size.
    toggled: Option<[i32; 4]>,
    /// Its furniture drawn where it shows in the picture, each part of its
    /// ring with its pixels, until how it looks changes.
    drawn: Option<Vec<(Rect, Surface)>>,
}

/// What of its furniture a press holds, and where it began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    /// The title band: its controls, or a move of the window once dragged.
    Title { from: Point, visible: [i32; 4] },
    /// A bar.
    Bars,
    /// The bars' junction, resizing it from its bottom right.
    Resizing { from: Point, visible: [i32; 4] },
}

/// Where `os`, a box in OS units on the virtual screen, lies in the picture
/// of a top-level window standing at `top`, a pixel `unit` OS units across.
fn in_picture(os: [i32; 4], top: [i32; 4], unit: i32) -> Rect {
    let unit = unit.max(1);
    let across = |x: i32| x.saturating_sub(top[0]).div_euclid(unit);
    let down = |y: i32| top[3].saturating_sub(y).div_euclid(unit);
    let (left, right, upper, lower) = (across(os[0]), across(os[2]), down(os[3]), down(os[1]));
    Rect::new(
        left,
        upper,
        u32::try_from(right - left).unwrap_or(0),
        u32::try_from(lower - upper).unwrap_or(0),
    )
}

/// What of its frame a window of `furniture` offers, its title band active
/// where it has the input focus.
const fn furnished(furniture: u32, focused: bool) -> WindowFurnitureState {
    WindowFurnitureState {
        activation: if focused {
            WindowActivationState::Active
        } else {
            WindowActivationState::Inactive
        },
        size: WindowSizeState::Restored,
        movable: furniture & TITLE != 0,
        resizable: furniture & TOGGLE != 0,
        closes: furniture & CLOSE != 0,
        minimizes: false,
    }
}

impl NestedFrame {
    /// The furniture of `child`, nested in a top-level window standing at
    /// `top`, a pixel `unit` OS units across: none where there is no memory.
    #[must_use]
    pub fn new(
        child: &NestedShown<'_>,
        top: [i32; 4],
        unit: i32,
        looks: (Scale, &Theme),
    ) -> Option<Self> {
        let mut nested = Self {
            handle: child.handle,
            in_front: child.in_front,
            visible: child.visible,
            scrolling: Scrolling {
                extent: child.extent,
                scroll: child.scroll,
                furniture: child.furniture,
                unit,
            },
            focused: child.focused,
            outer: Rect::new(0, 0, 0, 0),
            client: Rect::new(0, 0, 0, 0),
            ring: Vec::new(),
            frame: WindowFrame::new(furnished(child.furniture, child.focused)),
            bars: None,
            resizes: false,
            held: None,
            pointer: Point::ORIGIN,
            toggled: None,
            drawn: None,
        };
        nested.restate(child, top, unit, looks)?;
        Some(nested)
    }

    /// It as its task now opens it, a press it holds kept: whether it is to
    /// be drawn again, none where there is no memory for where its furniture
    /// shows.
    pub fn restate(
        &mut self,
        child: &NestedShown<'_>,
        top: [i32; 4],
        unit: i32,
        (scale, theme): (Scale, &Theme),
    ) -> Option<bool> {
        let mut ring = Vec::new();
        ring.try_reserve_exact(child.ring().len()).ok()?;
        ring.extend(child.ring().iter().map(|&os| in_picture(os, top, unit)));
        let outer = in_picture(child.outline, top, unit);
        let client = in_picture(child.visible, top, unit);
        let scrolling = Scrolling {
            extent: child.extent,
            scroll: child.scroll,
            furniture: child.furniture,
            unit,
        };
        let title = shown(child.title);
        let declared = scrolling.bars();
        let inset = |outer: Rect, client: Rect| {
            (
                (outer.width, outer.height),
                Rect::new(
                    client.left() - outer.left(),
                    client.top() - outer.top(),
                    client.width,
                    client.height,
                ),
            )
        };
        let restyled = self.drawn.is_none()
            || inset(outer, client) != inset(self.outer, self.client)
            || (child.furniture, child.focused) != (self.scrolling.furniture, self.focused)
            || title != self.frame.title_bar().title()
            || declared != self.scrolling.bars();
        let changed = restyled || outer != self.outer || ring != self.ring;
        self.ring = ring;
        self.handle = child.handle;
        self.in_front = child.in_front;
        self.visible = child.visible;
        self.outer = outer;
        self.client = client;
        self.scrolling = scrolling;
        self.focused = child.focused;
        self.resizes = child.furniture & ADJUST != 0;
        if !restyled {
            return Some(changed);
        }
        self.frame
            .set_furniture(furnished(child.furniture, child.focused));
        self.frame.set_titled(child.furniture & TITLE != 0);
        self.frame.title_bar_mut().set_title(&title);
        let size = (self.client.width, self.client.height);
        self.bars = match (self.bars.take(), declared.vertical.or(declared.horizontal)) {
            (_, None) => None,
            (Some(mut bars), Some(_)) => {
                bars.restate(&declared, size);
                Some(bars)
            }
            (None, Some(_)) => Some(RootViewport::new(&declared, size, (scale, theme))),
        };
        self.drawn = None;
        Some(changed)
    }

    /// Its handle.
    #[must_use]
    pub const fn handle(&self) -> u32 {
        self.handle
    }

    /// Whether its furniture shows at `point` in the picture.
    #[must_use]
    pub fn shows(&self, point: Point) -> bool {
        self.ring.iter().any(|rect| rect.contains(point))
    }

    /// Whether its furniture holds a press, so every pointer event is its.
    #[must_use]
    pub const fn holds(&self) -> bool {
        self.held.is_some()
    }

    /// Its furniture drawn into `picture` where it shows and within `rows`,
    /// the frame's plate beneath what the frame leaves clear: the part of
    /// its outline in those rows.
    pub fn draw(
        &mut self,
        picture: &mut Surface,
        rows: core::ops::Range<i32>,
        (scale, theme): (Scale, &Theme),
    ) -> Option<Rect> {
        let band = Rect::new(
            self.outer.left(),
            rows.start,
            self.outer.width,
            u32::try_from(rows.end.saturating_sub(rows.start)).unwrap_or(0),
        );
        let reach = self.outer.intersection(&band);
        if reach.is_empty() {
            return None;
        }
        if self.drawn.is_none() {
            let within = Rect::new(0, 0, picture.width(), picture.height());
            self.drawn = self.render(within, (scale, theme));
        }
        for (rect, pixels) in self.drawn.as_ref()? {
            copy(pixels, picture, rect.intersection(&band), rect.origin);
        }
        Some(reach)
    }

    /// Its outline in the picture.
    #[must_use]
    pub const fn outer(&self) -> Rect {
        self.outer
    }

    /// Its frame and bars drawn on its plate, kept where its ring shows in a
    /// picture of `within`; none where its outline reaches further past the
    /// picture than any furniture does, or there is no memory.
    fn render(
        &self,
        within: Rect,
        (scale, theme): (Scale, &Theme),
    ) -> Option<Vec<(Rect, Surface)>> {
        let reach = Furniture::MOST.saturating_mul(2);
        if self.outer.width > within.width.saturating_add(reach)
            || self.outer.height > within.height.saturating_add(reach)
        {
            return None;
        }
        let plate = Color::from(theme.palette().surface).premultiply();
        let mut surface = Surface::filled(self.outer.width, self.outer.height, plate)?;
        let local = Rect::new(0, 0, self.outer.width, self.outer.height);
        self.frame.render(&mut surface, local, scale, theme, None);
        if let Some(bars) = &self.bars {
            let client = Rect::new(
                self.client.left() - self.outer.left(),
                self.client.top() - self.outer.top(),
                self.client.width,
                self.client.height,
            );
            let mut drawn = tairix_controls::DrawnBars::default();
            bars.draw(client, (plate, self.resizes), (scale, theme), &mut drawn);
            for (rect, piece) in drawn.pieces() {
                surface.overwrite(rect.left(), rect.top(), piece);
            }
        }
        let mut kept = Vec::new();
        kept.try_reserve_exact(self.ring.len()).ok()?;
        for rect in &self.ring {
            let shown = rect.intersection(&within);
            if shown.is_empty() {
                continue;
            }
            let mut pixels = Surface::filled(shown.width, shown.height, plate)?;
            let origin = Point::new(
                self.outer.left().saturating_sub(shown.left()),
                self.outer.top().saturating_sub(shown.top()),
            );
            copy(
                &surface,
                &mut pixels,
                Rect::new(0, 0, shown.width, shown.height),
                origin,
            );
            kept.push((shown, pixels));
        }
        Some(kept)
    }

    /// It drawn again in the look `looks` gives: its bars' breadth and its
    /// frame's colours.
    pub fn relook(&mut self, (scale, theme): (Scale, &Theme)) {
        if let Some(bars) = self.bars.as_mut() {
            bars.restyle(scale, theme);
        }
        self.drawn = None;
    }

    /// What pointer `event` on its furniture asks of its task: `damage`
    /// told where it now looks different.
    pub fn pointer(
        &mut self,
        event: &InputEvent,
        (scale, theme): (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Asked> {
        if let InputEvent::PointerMoved { to } = event {
            self.pointer = *to;
        }
        let mut looks = Region::new();
        if self.held.is_none() {
            match event {
                InputEvent::PointerMoved { .. } => self.hover(event, (scale, theme), &mut looks),
                InputEvent::PointerPressed { .. } => self.held = self.claim(scale, theme),
                _ => {}
            }
        }
        let Some(held) = self.held else {
            self.restyle(&looks, damage);
            return None;
        };
        let asked = match held {
            Held::Bars => self.bars_pointer(event, (scale, theme), &mut looks),
            Held::Title { from, visible } => {
                self.title_pointer(event, (from, visible), (scale, theme), &mut looks)
            }
            Held::Resizing { from, visible } => self.resized(event, from, visible),
        };
        if matches!(
            event,
            InputEvent::PointerReleased { .. } | InputEvent::PointerCancelled
        ) {
            self.held = None;
        }
        self.restyle(&looks, damage);
        asked
    }

    /// Where `looks` says its furniture now looks different, drawn again,
    /// its outline told `damage`.
    fn restyle(&mut self, looks: &Region, damage: &mut Region) {
        if !looks.is_empty() {
            self.drawn = None;
            damage.add(self.outer);
        }
    }

    /// The pointer moved over the top-level window with nothing held: its
    /// title band's and bars' look follows it.
    fn hover(&mut self, event: &InputEvent, (scale, theme): (Scale, &Theme), looks: &mut Region) {
        let band = self.frame.layout(self.outer, scale, theme).title_bar;
        let _ = self
            .frame
            .title_bar_mut()
            .on_pointer(event, band, scale, theme, looks);
        if let Some(bars) = self.bars.as_mut() {
            let _ = bars.on_pointer(self.client, event, (scale, theme), looks);
        }
    }

    /// What a press at the pointer holds: a bar, the junction where it
    /// resizes, or the title band; nothing on the rim.
    fn claim(&self, scale: Scale, theme: &Theme) -> Option<Held> {
        let at = self.pointer;
        let on_bars = self.bars.as_ref().map_or(FurnitureHit::Client, |bars| {
            bars.hit(self.client, at, scale, theme)
        });
        match on_bars {
            FurnitureHit::Corner if self.resizes => Some(Held::Resizing {
                from: at,
                visible: self.visible,
            }),
            FurnitureHit::Corner | FurnitureHit::Client => self
                .frame
                .layout(self.outer, scale, theme)
                .title_bar
                .contains(at)
                .then_some(Held::Title {
                    from: at,
                    visible: self.visible,
                }),
            FurnitureHit::Bar(..) => Some(Held::Bars),
        }
    }

    /// What `event` on its bars asks.
    fn bars_pointer(
        &mut self,
        event: &InputEvent,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Asked> {
        let (axis, request) = self
            .bars
            .as_mut()?
            .on_pointer(self.client, event, looks, damage)?;
        Some(self.scroll_asked(self.scrolling.asked(self.visible, axis, request)))
    }

    /// What `scroll` asks of its task, as RISC OS asks it.
    const fn scroll_asked(&self, scroll: Scroll) -> Asked {
        match scroll {
            Scroll::Request { x, y } => Asked::Scroll {
                window: self.handle,
                x,
                y,
            },
            Scroll::Open(scroll) => self.open(self.visible, scroll, self.in_front),
        }
    }

    /// `Open_Window_Request` for it at `visible`, scrolled to `scroll`,
    /// behind `behind`.
    const fn open(&self, visible: [i32; 4], scroll: [i32; 2], behind: u32) -> Asked {
        Asked::Open {
            window: self.handle,
            visible,
            scroll,
            behind,
            serial: 0,
        }
    }

    /// What `event` on its title band asks, a press there having begun at
    /// `from` with the window at `visible`.
    fn title_pointer(
        &mut self,
        event: &InputEvent,
        (from, visible): (Point, [i32; 4]),
        (scale, theme): (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Asked> {
        let band = self.frame.layout(self.outer, scale, theme).title_bar;
        let unit = self.scrolling.unit;
        let scroll = self.scrolling.scroll;
        match self
            .frame
            .title_bar_mut()
            .on_pointer(event, band, scale, theme, damage)?
        {
            TitleBarEvent::Activate => Some(self.open(self.visible, scroll, handle::NONE)),
            TitleBarEvent::DragBegin => {
                let to = self.pointer;
                let by = (to.x.saturating_sub(from.x), to.y.saturating_sub(from.y));
                Some(self.open(placing::moved(visible, by, unit), scroll, handle::NONE))
            }
            TitleBarEvent::DragMoved { to } => {
                let by = (to.x.saturating_sub(from.x), to.y.saturating_sub(from.y));
                Some(self.open(placing::moved(visible, by, unit), scroll, handle::NONE))
            }
            TitleBarEvent::Control(WindowControlKind::Close) => Some(Asked::Close {
                window: self.handle,
            }),
            TitleBarEvent::Control(WindowControlKind::PutToBack) => {
                Some(self.open(self.visible, scroll, handle::BACKMOST))
            }
            TitleBarEvent::Control(WindowControlKind::SizeToggle) => {
                let to = self.toggle();
                Some(self.open(to, scroll, handle::NONE))
            }
            TitleBarEvent::Control(WindowControlKind::Minimize)
            | TitleBarEvent::AlternateControl(_)
            | TitleBarEvent::DragEnd => None,
        }
    }

    /// Where a toggle of its size puts it: its full size, its work area's
    /// extent from its top left, remembering where it stood; or back there
    /// from its full size.
    fn toggle(&mut self) -> [i32; 4] {
        let [x0, y0, x1, y1] = self.scrolling.extent;
        let [left, _, _, top] = self.visible;
        let full = [
            left,
            top.saturating_sub(y1 - y0),
            left.saturating_add(x1 - x0),
            top,
        ];
        match self.toggled.take() {
            Some(before) if self.visible == full => before,
            _ => {
                self.toggled = Some(self.visible);
                full
            }
        }
    }

    /// What a drag of the bars' junction asks: the window opened with its
    /// bottom right where the pointer took it, at least a pixel each way.
    fn resized(&self, event: &InputEvent, from: Point, visible: [i32; 4]) -> Option<Asked> {
        let InputEvent::PointerMoved { to } = event else {
            return None;
        };
        let unit = self.scrolling.unit.max(1);
        let [x0, y0, x1, y1] = visible;
        let right = x1
            .saturating_add(to.x.saturating_sub(from.x).saturating_mul(unit))
            .max(x0.saturating_add(unit));
        let bottom = y0
            .saturating_sub(to.y.saturating_sub(from.y).saturating_mul(unit))
            .min(y1.saturating_sub(unit));
        Some(self.open(
            [x0, bottom, right, y1],
            self.scrolling.scroll,
            self.in_front,
        ))
    }

    /// When a held step of its bars repeats next, if one would.
    pub fn repeat_deadline(&mut self, now_ns: u64) -> Option<u64> {
        self.bars.as_mut()?.repeat_deadline(now_ns)
    }

    /// A held step of its bars repeated if one is due at `now_ns`: what it
    /// asks of its task, `damage` told where it now looks different.
    pub fn repeat(
        &mut self,
        now_ns: u64,
        looks: (Scale, &Theme),
        damage: &mut Region,
    ) -> Option<Asked> {
        let mut changed = Region::new();
        let stepped = self
            .bars
            .as_mut()?
            .repeat(now_ns, self.client, looks, &mut changed)?;
        if !changed.is_empty() {
            self.drawn = None;
            damage.add(self.outer);
        }
        let (axis, request) = stepped;
        Some(self.scroll_asked(self.scrolling.asked(self.visible, axis, request)))
    }
}

/// `rect` of the picture, at `origin` in `from`'s frame, copied from `from`.
fn copy(from: &Surface, to: &mut Surface, rect: Rect, origin: Point) {
    let height = rect.height;
    let Ok(top) = u32::try_from(rect.top()) else {
        return;
    };
    let (Ok(left), Ok(source_left)) = (
        u32::try_from(rect.left()),
        u32::try_from(rect.left().saturating_sub(origin.x)),
    ) else {
        return;
    };
    for row in top..top.saturating_add(height) {
        let Ok(source_row) = u32::try_from(i64::from(row) - i64::from(origin.y)) else {
            continue;
        };
        let Some((_, source)) = from.row_span(source_row, source_left, rect.width) else {
            continue;
        };
        let Some((_, target)) = to.row_span_mut(row, left, rect.width) else {
            continue;
        };
        let across = source.len().min(target.len());
        target[..across].copy_from_slice(&source[..across]);
    }
}

/// A pixel of the picture, for the tests to compare.
#[cfg(test)]
fn at(picture: &Surface, x: u32, y: u32) -> Option<tairix_raster::Pixel> {
    picture.row_span(y, x, 1).map(|(_, pixels)| pixels[0])
}

#[cfg(test)]
#[path = "nested_tests.rs"]
mod tests;
