//! Drags (`plans/RISCOS-EMULATOR.md` §9.6): `Wimp_DragBox`, as genuine RISC
//! OS 5.30 was probed giving it. A drag begins where the Wimp last had the
//! pointer, which is then taken to stay where the box lies in its parent. It
//! ends as the last button comes up, or, of the kinds that outlive that, as it
//! is cancelled, and its task is told the box behind what was sent before.
//! While it lasts no window is told of the pointer coming, going or clicking.
//!
//! The desktop shows the box where the Wimp would, following the pointer
//! itself, and says what of the session's the pointer is over beyond the
//! window it was pressed in. A box its task draws is drawn by the task's
//! routines straight onto the screen, in the task's own poll, and shows where
//! what a task draws so does.

use alloc::vec::Vec;

use tairix_riscos_kernel::desktop::drag::{DragLook, DragView};
use tairix_riscos_kernel::desktop::wimp::reason::{
    OPEN_WINDOW_REQUEST, POINTER_ENTERING, POINTER_LEAVING, USER_DRAG_BOX,
};
use tairix_riscos_kernel::desktop::wimp::TASK;
use tairix_riscos_kernel::desktop::{held, DesktopScreen, Furniture, Place, Under, COORD_MOST};
use tairix_riscos_kernel::os::{Fail, Os, Regs};

use crate::filter::Routine;
use crate::input::Act;
use crate::rect::Rect;
use crate::window::{Edges, Keep, Window, Windows};

/// `Wimp_DragBox`'s types: the rest move a box of its own size.
mod number {
    pub(super) const MOVE: u32 = 1;
    pub(super) const SIZE: u32 = 2;
    pub(super) const SCROLL_ACROSS: u32 = 3;
    pub(super) const SCROLL_DOWN: u32 = 4;
    pub(super) const PULLED: u32 = 6;
    pub(super) const POINT: u32 = 7;
    pub(super) const DRAWN: u32 = 8;
    pub(super) const DRAWN_PULLED: u32 = 9;
    pub(super) const DRAWN_ON: u32 = 10;
    pub(super) const DRAWN_PULLED_ON: u32 = 11;
    pub(super) const SCROLL: u32 = 12;
    pub(super) const TEXT: u32 = 13;
}

/// R3's bits, where R2 is `TASK`: a box pulled out keeps its first corner to
/// its window's work area, and the box shows within its window alone.
const WITH_WORK_AREA: u32 = 1 << 0;
const CLIPPED: u32 = 1 << 1;

/// The most often a box that has not moved is drawn again, in centiseconds, so
/// its dashes march.
const REDRAWN_EVERY: u64 = 2;
/// The dashes a box is first drawn with, a bit a dot.
const DASHES: u8 = 0b1111_1100;

/// What a drag moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Move,
    Size,
    Scroll {
        across: bool,
        down: bool,
    },
    /// A box, `pulled` out from its top left rather than moved.
    Box {
        pulled: bool,
    },
    /// The pointer alone.
    Point,
    /// A box its task draws, ending with the last button where `held`.
    Drawn {
        pulled: bool,
        held: bool,
    },
}

impl Kind {
    /// What `Wimp_DragBox` type `number` moves, none for the two that move
    /// nothing.
    const fn of(number: u32) -> Option<Self> {
        Some(match number {
            0 | number::TEXT => return None,
            number::MOVE => Self::Move,
            number::SIZE => Self::Size,
            number::SCROLL_ACROSS | number::SCROLL_DOWN | number::SCROLL => Self::Scroll {
                across: number != number::SCROLL_DOWN,
                down: number != number::SCROLL_ACROSS,
            },
            number::POINT => Self::Point,
            number::DRAWN | number::DRAWN_PULLED | number::DRAWN_ON | number::DRAWN_PULLED_ON => {
                Self::Drawn {
                    pulled: matches!(number, number::DRAWN_PULLED | number::DRAWN_PULLED_ON),
                    held: matches!(number, number::DRAWN | number::DRAWN_PULLED),
                }
            }
            _ => Self::Box {
                pulled: number == number::PULLED,
            },
        })
    }

    /// Whether it moves a window or what shows in one, its task asked to open
    /// that as it goes.
    const fn of_window(self) -> bool {
        matches!(self, Self::Move | Self::Size | Self::Scroll { .. })
    }

    /// Whether it ends as the last button comes up.
    const fn held(self) -> bool {
        !matches!(self, Self::Drawn { held: false, .. })
    }

    /// Whether its box is pulled out from its first corner.
    const fn pulled(self) -> bool {
        matches!(
            self,
            Self::Box { pulled: true } | Self::Drawn { pulled: true, .. }
        )
    }
}

/// A picture the desktop shows a box as, its top left the box's.
#[derive(Debug)]
pub(crate) struct Picture {
    /// Its pixels across and down.
    pub(crate) size: [u32; 2],
    /// The pixels, `&AARRGGBB` words, little-endian, each colour
    /// premultiplied, the top row first.
    pub(crate) pixels: Vec<u8>,
}

/// What of a drag stays within what.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Keeps {
    /// This box within that, corner by corner in the order given.
    Box { rect: [i32; 4], within: [i32; 4] },
    /// The pointer within this, its far edges among it.
    Pointer([i32; 4]),
    /// The pointer as far each way as its window can change, or anywhere on
    /// the screen as it moves.
    Window,
}

/// What the window the pointer is over has been told of a drag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Left {
    /// Nothing yet: no poll has seen the drag.
    #[default]
    Unseen,
    /// Nothing, but it is to be told the pointer left and came back once the
    /// drag is over, as RISC OS tells it of a drag of a window.
    Owed,
    /// That the pointer left.
    Told,
}

/// The routines a task draws its box with.
#[derive(Clone, Copy, Debug)]
struct Routines {
    draw: Routine,
    remove: Routine,
    /// Moves it at once, and marches its dashes; none for it removed and drawn.
    moved: Option<Routine>,
}

/// The drag in progress.
#[derive(Debug)]
struct Drag {
    /// The task it is for.
    task: u32,
    kind: Kind,
    /// The window it names.
    window: u32,
    flags: u32,
    /// Where the pointer was as it began, and where it is taken to stay: its
    /// left, bottom, right and top, each within it.
    from: (i32, i32),
    bounds: Option<[i32; 4]>,
    /// The box as it began, in the order given: what its task is told moved.
    began: [i32; 4],
    /// The box the desktop shows, as it began.
    shown: [i32; 4],
    /// Where its window stood as it began, and what it was scrolled to.
    stood: Option<(Rect, (i32, i32))>,
    routines: Option<Routines>,
    picture: Option<Picture>,
    /// The box as its routines last drew it.
    drawn: Option<[i32; 4]>,
    /// When they are next to draw it though it has not moved.
    due: u64,
    left: Left,
}

/// The drag in progress and what is kept from one to the next.
#[derive(Debug, Default)]
pub(crate) struct Drags {
    drag: Option<Drag>,
    /// What changes as one begins or ends.
    generation: u64,
    /// The top-level window the press of the last one was held in, and where
    /// the top left of what shows of it was then: what the desktop measures
    /// by.
    measured: Option<(u32, (i32, i32))>,
    /// The dashes a box is next drawn with, less [`DASHES`]' own.
    marched: u32,
}

/// A box as one of its task's routines draws or removes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Removal {
    pub(crate) task: u32,
    routine: Routine,
    at: [i32; 4],
    /// The window it shows within.
    within: Option<u32>,
}

impl Drags {
    fn holding(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.kind.held())
    }

    /// The dashes as they now stand.
    const fn dashes(&self) -> u8 {
        DASHES.rotate_right(self.marched)
    }
}

/// Whether the pointer is a drag's, which no window is told of.
pub(crate) fn holds_pointer(wimp: &crate::WindowManager) -> bool {
    wimp.drags.holding()
}

/// The `N` words of the block at `at`.
pub(crate) fn words<const N: usize>(os: &mut Os<'_>, at: u32) -> Result<[u32; N], Fail> {
    let mut words = [0; N];
    os.read_words(at, &mut words)?;
    Ok(words)
}

/// `words` as coordinates, each held within the desktop's.
pub(crate) fn coords(words: [u32; 4]) -> [i32; 4] {
    words.map(tairix_riscos_kernel::desktop::coord)
}

/// `Wimp_DragBox`: the drag R1's block describes begun, with R3's flags where
/// R2 is `TASK`, or the one in progress cancelled for R1 nought or less.
pub(crate) fn drag_box(os: &mut Os<'_>, regs: &mut Regs) -> Result<(), Fail> {
    let at = regs.r[1];
    if at.cast_signed() <= 0 {
        return cancel(os);
    }
    let Some(task) = crate::caller_task(os)? else {
        return Err(crate::not_here(os));
    };
    let [window, number, rect @ ..] = words::<6>(os, at)?;
    let rect = coords(rect);
    let flags = if regs.r[2] == TASK { regs.r[3] } else { 0 };
    let Some(kind) = Kind::of(number) else {
        if number == number::TEXT {
            return crate::input::select_text(os);
        }
        return cancel(os);
    };
    let keeps = match kind {
        Kind::Box { .. } | Kind::Drawn { .. } => Keeps::Box {
            rect,
            within: coords(words(os, at + 24)?),
        },
        Kind::Point => Keeps::Pointer(coords(words(os, at + 24)?)),
        Kind::Move | Kind::Size | Kind::Scroll { .. } => Keeps::Window,
    };
    let routines = if matches!(kind, Kind::Drawn { .. }) {
        let named = words(os, at + 40)?;
        Some(routines(os, named))
    } else {
        None
    };
    let asked = Asked {
        task,
        kind,
        window,
        flags,
        rect,
        shown: rect,
        keeps,
        routines,
        picture: None,
    };
    begin(os, asked)
}

/// The drag in progress cancelled by the caller.
pub(crate) fn cancel(os: &mut Os<'_>) -> Result<(), Fail> {
    let by = crate::caller_task(os)?;
    let left = taken(os, by)?.map_or(Left::Unseen, |(drag, _)| drag.left);
    returned(os, left)
}

/// The routines of a box its task draws, from the words that end its block:
/// their R12, then what draws it, removes it and, above nought, moves it.
fn routines(os: &mut Os<'_>, [workspace, draw, remove, moved]: [u32; 4]) -> Routines {
    let bits = os.caller_bits();
    let routine = |address| Routine {
        address,
        workspace,
        bits,
    };
    Routines {
        draw: routine(draw),
        remove: routine(remove),
        moved: (moved.cast_signed() > 0).then(|| routine(moved)),
    }
}

/// A drag asked for.
struct Asked {
    task: u32,
    kind: Kind,
    window: u32,
    flags: u32,
    rect: [i32; 4],
    shown: [i32; 4],
    keeps: Keeps,
    routines: Option<Routines>,
    picture: Option<Picture>,
}

/// Box `rect` moved by task `task`, box `shown` shown in its place, as
/// `picture` where there is one: what the modules that drag pictures begin.
pub(crate) fn begin_pictured(
    os: &mut Os<'_>,
    task: u32,
    (rect, shown): ([i32; 4], [i32; 4]),
    keeps: Keeps,
    picture: Option<Picture>,
) -> Result<(), Fail> {
    let asked = Asked {
        task,
        kind: Kind::Box { pulled: false },
        window: 0,
        flags: 0,
        rect,
        shown,
        keeps,
        routines: None,
        picture,
    };
    begin(os, asked)
}

/// `asked` begun in the place of any drag in progress.
fn begin(os: &mut Os<'_>, asked: Asked) -> Result<(), Fail> {
    let screen = os.desktop_screen();
    let unit = 1_i32 << screen.eig;
    let stood = crate::with(os, |wimp| {
        let window = wimp.windows.get(asked.window)?;
        let keep = wimp.windows.keep(window.parent, Edges::ALL, &screen)?;
        Some((
            (window.visible, window.scroll),
            limits(window, asked.kind, keep, &screen),
        ))
    })?;
    if asked.kind.of_window() && stood.is_none() {
        return Err(crate::window::bad_window(os));
    }
    let left = replaced(os, asked.kind)?;
    let due = os.now() + REDRAWN_EVERY;
    let whole = crate::canvas::whole(&screen);
    let mut drag = Drag {
        task: asked.task,
        kind: asked.kind,
        window: asked.window,
        flags: asked.flags,
        from: (0, 0),
        bounds: None,
        began: asked.rect,
        shown: asked.shown,
        stood: stood.map(|(stood, _)| stood),
        routines: asked.routines,
        picture: asked.picture,
        drawn: None,
        due,
        left,
    };
    crate::with(os, |wimp| {
        let (x, y) = wimp.input.at();
        let (x, y) = (x & !(unit - 1), y & !(unit - 1));
        drag.from = (x, y);
        let to = |[x0, y0, x1, y1]: [i32; 4]| [x0 - x, y0 - y, x1 - x, y1 - y];
        let travel = match (asked.keeps, stood) {
            (Keeps::Pointer(within), _) => to(within),
            (Keeps::Box { rect, within }, _) => {
                let ([x0, y0, x1, y1], [px0, py0, px1, py1]) = (rect, within);
                [px0 - x0, py0 - y0, px1 - x1, py1 - y1]
            }
            (Keeps::Window, Some((_, Some(limits)))) => limits,
            (Keeps::Window, _) => to([whole.x0, whole.y0, whole.x1 - unit, whole.y1 - unit]),
        };
        drag.bounds = within(drag.from, travel, unit);
        let pressed = wimp.input.hold_for_drag();
        let top = pressed.and_then(|pressed| wimp.windows.top_of(pressed));
        wimp.drags.measured = top.and_then(|top| {
            let corner = wimp.windows.get(top)?.shown_corner(screen.eig);
            Some((top, corner))
        });
        let drags = &mut wimp.drags;
        drags.drag = Some(drag);
        drags.generation = drags.generation.wrapping_add(1);
    })?;
    let place = os.desktop_place();
    let held = confined(os, place)?;
    if held != place {
        os.move_desktop_pointer(held);
    }
    draw(os, asked.task)
}

/// Where the pointer may go, its left, bottom, right and top within it, from
/// `from` by no more than `travel` each way: none where that leaves it
/// nowhere, as RISC OS leaves a pointer whose box is turned about.
fn within((x, y): (i32, i32), travel: [i32; 4], unit: i32) -> Option<[i32; 4]> {
    let [left, down, right, up] = travel;
    let bounds = [
        held(x.saturating_add(left)),
        held(y.saturating_add(down)),
        held(x.saturating_add(right).saturating_add(unit - 1)),
        held(y.saturating_add(up).saturating_add(unit - 1)),
    ];
    (bounds[0] <= bounds[2] && bounds[1] <= bounds[3]).then_some(bounds)
}

/// How far the pointer may go left, down, right and up as `kind` of drag
/// changes `window`'s size or what shows in it on `screen`: until it is as
/// small or as large as it is made where `keep` keeps it, or its bars'
/// sliders are at their ends.
fn limits(window: &Window, kind: Kind, keep: Keep, screen: &DesktopScreen) -> Option<[i32; 4]> {
    let furniture = screen.furniture;
    Some(match kind {
        Kind::Size => {
            let within = window.kept(keep, furniture);
            let within = within.map(|(sides, bounds, _)| (sides, bounds));
            let size = |asked| window.sized((asked, asked), (furniture, 1 << screen.eig), within);
            let (least, most) = (size(0), size(COORD_MOST));
            let (width, height) = (window.visible.width(), window.visible.height());
            [
                least.0 - width,
                height - most.1,
                most.0 - width,
                height - least.1,
            ]
        }
        Kind::Scroll { across, down } => {
            let (x, y) = (
                Slider::across(window, window.scroll.0, furniture).filter(|_| across),
                Slider::down(window, window.scroll.1, furniture).filter(|_| down),
            );
            let (left, right) = x.map_or((0, 0), Slider::room);
            let (up, below) = y.map_or((0, 0), Slider::room);
            [-left, -below, right, up]
        }
        _ => return None,
    })
}

/// A scroll bar's slider: how far it has to go in its well, and how far
/// through what is scrolled it stands, from its left or its top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slider {
    travel: i32,
    hidden: i32,
    scrolled: i32,
}

impl Slider {
    /// One whose well shows `shown` of `whole`, `scrolled` through it, an
    /// arrow of `arrow` at each end: none where all of it shows.
    fn new((shown, whole): (i32, i32), scrolled: i32, arrow: u32) -> Option<Self> {
        let hidden = whole.saturating_sub(shown);
        let arrows = i32::try_from(arrow).unwrap_or(i32::MAX).saturating_mul(2);
        let well = i64::from(shown.saturating_sub(arrows).max(0));
        let travel = well * i64::from(hidden) / i64::from(whole.max(1));
        let travel = i32::try_from(travel).unwrap_or(i32::MAX);
        (hidden > 0 && travel > 0).then_some(Self {
            travel,
            hidden,
            scrolled,
        })
    }

    fn across(window: &Window, scroll: i32, furniture: Furniture) -> Option<Self> {
        Self::new(
            (window.visible.width(), window.extent.width()),
            scroll.saturating_sub(window.extent.x0),
            furniture.horizontal_bar,
        )
    }

    fn down(window: &Window, scroll: i32, furniture: Furniture) -> Option<Self> {
        Self::new(
            (window.visible.height(), window.extent.height()),
            window.extent.y1.saturating_sub(scroll),
            furniture.vertical_bar,
        )
    }

    /// How far it stands into its well.
    fn at(self) -> i32 {
        scaled(self.scrolled, self.travel, self.hidden)
    }

    /// How far it may go back and on.
    fn room(self) -> (i32, i32) {
        let at = self.at();
        (at, self.travel - at)
    }

    /// How far through what is scrolled it stands moved on by `by`.
    fn moved(self, by: i32) -> i32 {
        let at = self.at().saturating_add(by).clamp(0, self.travel);
        if by == 0 {
            return self.scrolled;
        }
        scaled(at, self.hidden, self.travel)
    }
}

/// `value` times `by` over `over`, which is above nought, to the nearest.
fn scaled(value: i32, by: i32, over: i32) -> i32 {
    let over = i64::from(over.max(1));
    let product = i64::from(value) * i64::from(by);
    i32::try_from((2 * product + over).div_euclid(2 * over)).unwrap_or(0)
}

/// `place`, the pointer taken to stay where the drag in progress has it: over
/// the window that shows there of the session's own where it is held back from
/// where the user has it.
pub(crate) fn confined(os: &mut Os<'_>, place: Place) -> Result<Place, Fail> {
    let furniture = os.desktop_screen().furniture;
    crate::with(os, |wimp| {
        let drag = wimp.drags.drag.as_ref();
        let Some([x0, y0, x1, y1]) = drag.and_then(|drag| drag.bounds) else {
            return place;
        };
        let at = (place.at.0.clamp(x0, x1), place.at.1.clamp(y0, y1));
        if at == place.at {
            return place;
        }
        Place {
            at,
            under: under(&wimp.windows, at, furniture),
            ..place
        }
    })
}

/// The session's own frontmost window showing at `at`.
fn under(windows: &Windows, at: (i32, i32), furniture: Furniture) -> Under {
    let shows = |top: &&u32| {
        windows.get(**top).is_some_and(|window| {
            let Rect { x0, y0, x1, y1 } = window.outline(furniture);
            at.0 >= x0 && at.0 < x1 && at.1 >= y0 && at.1 < y1
        })
    };
    let top = windows.stack().iter().find(shows);
    top.map_or(Under::Nothing, |&top| Under::Window(top))
}

/// Where the pointer is on the virtual screen, `x` and `y` pixels from where
/// the desktop measures the last drag by: none before any.
pub(crate) fn measured(os: &mut Os<'_>, (x, y): (i32, i32)) -> Result<Option<(i32, i32)>, Fail> {
    let eig = os.desktop_screen().eig;
    crate::with(os, |wimp| {
        let (_, corner) = wimp.drags.measured?;
        Some(crate::input::pixel_at(corner, (x, y), eig))
    })
}

/// The box as it stands with the pointer where the Wimp has it, and the drag's
/// own place for it: none for no drag, or one of a window.
fn boxed(wimp: &crate::WindowManager, unit: i32) -> Option<[i32; 4]> {
    let drag = wimp.drags.drag.as_ref()?;
    let (x, y) = wimp.input.at();
    let (x, y) = (x & !(unit - 1), y & !(unit - 1));
    let (dx, dy) = (x - drag.from.0, y - drag.from.1);
    let [x0, y0, x1, y1] = drag.began;
    Some(match drag.kind {
        Kind::Point => [x, y, x, y],
        kind if kind.pulled() => {
            let (sx, sy) = work_area_moved(wimp, drag);
            [x0 + sx, y0 + dy, x1 + dx, y1 + sy]
        }
        _ => [x0 + dx, y0 + dy, x1 + dx, y1 + dy],
    })
}

/// How far the work area of `drag`'s window has gone since it began, where its
/// box keeps to it.
fn work_area_moved(wimp: &crate::WindowManager, drag: &Drag) -> (i32, i32) {
    if drag.flags & WITH_WORK_AREA == 0 {
        return (0, 0);
    }
    let now = wimp.windows.get(drag.window).map(Window::work_to_screen);
    let began = drag
        .stood
        .map(|(visible, scroll)| crate::window::work_origin(visible, scroll));
    now.zip(began)
        .map_or((0, 0), |(now, was)| (now.0 - was.0, now.1 - was.1))
}

/// What following the pointer asks for.
enum Next {
    /// `Open_Window_Request`, of this task.
    Open(u32, [u32; 8]),
    /// The box drawn by this task.
    Draw(u32),
}

/// The pointer has moved, or a button changed, in the drag: its window's task
/// asked to open it so, or its box drawn there by its task in its next poll.
pub(crate) fn follow(os: &mut Os<'_>) -> Result<(), Fail> {
    let screen = os.desktop_screen();
    let (unit, furniture) = (1_i32 << screen.eig, screen.furniture);
    let next = crate::with(os, |wimp| {
        let drag = wimp.drags.drag.as_ref()?;
        if drag.kind.of_window() {
            let (x, y) = wimp.input.at();
            let by = (
                (x & !(unit - 1)) - drag.from.0,
                (y & !(unit - 1)) - drag.from.1,
            );
            let window = wimp.windows.get(drag.window)?;
            let block = opened(window, drag, by, furniture)?;
            let behind = wimp.windows.in_front_of(drag.window);
            return Some(Next::Open(
                window.owner,
                with_handle(block, drag.window, behind),
            ));
        }
        let moved = drag.drawn.is_some() && drag.drawn != boxed(wimp, unit);
        moved.then_some(Next::Draw(drag.task))
    })?;
    match next {
        Some(Next::Open(owner, words)) => {
            crate::input::tell_task(os, owner, OPEN_WINDOW_REQUEST, &words)
        }
        Some(Next::Draw(task)) => crate::input::queue(os, Act::DragDrawn { task }),
        None => Ok(()),
    }
}

/// `Open_Window_Request`'s block for window `window`, behind `behind`.
const fn with_handle(block: [u32; 6], window: u32, behind: u32) -> [u32; 8] {
    let [x0, y0, x1, y1, sx, sy] = block;
    [window, x0, y0, x1, y1, sx, sy, behind]
}

/// Where `drag`, moved `by`, has `window` opened, and what it is scrolled to:
/// none where that is where it stands.
fn opened(
    window: &Window,
    drag: &Drag,
    (dx, dy): (i32, i32),
    furniture: Furniture,
) -> Option<[u32; 6]> {
    let (stood, scroll) = drag.stood?;
    let (visible, scroll) = match drag.kind {
        Kind::Move => (stood.moved(dx, dy), scroll),
        Kind::Size => (
            Rect::new(stood.x0, stood.y0 + dy, stood.x1 + dx, stood.y1),
            scroll,
        ),
        Kind::Scroll { across, down } => {
            let x = Slider::across(window, scroll.0, furniture).filter(|_| across);
            let y = Slider::down(window, scroll.1, furniture).filter(|_| down);
            let to = (
                x.map_or(scroll.0, |slider| window.extent.x0 + slider.moved(dx)),
                y.map_or(scroll.1, |slider| window.extent.y1 - slider.moved(-dy)),
            );
            (window.visible, to)
        }
        _ => return None,
    };
    if (visible, scroll) == (window.visible, window.scroll) {
        return None;
    }
    let [x0, y0, x1, y1] = visible.words();
    let [sx, sy] = [scroll.0, scroll.1].map(i32::cast_unsigned);
    Some([x0, y0, x1, y1, sx, sy])
}

/// A poll has seen the drag, a button still held: the window the pointer is
/// over told it has left, or, for a drag of a window, owed that once it ends.
pub(crate) fn seen(os: &mut Os<'_>) -> Result<(), Fail> {
    let over = crate::with(os, |wimp| {
        let drag = wimp.drags.drag.as_mut()?;
        if drag.left != Left::Unseen || !drag.kind.held() {
            return None;
        }
        if drag.kind.of_window() {
            drag.left = Left::Owed;
            return None;
        }
        drag.left = Left::Told;
        wimp.input.over()
    })?;
    match over {
        Some(window) => crate::input::tell(os, window, POINTER_LEAVING, &[window]),
        None => Ok(()),
    }
}

/// The window the pointer is now over told it came, told first that it left
/// where a drag of a window owed it that.
fn returned(os: &mut Os<'_>, left: Left) -> Result<(), Fail> {
    let Some(window) = crate::with(os, |wimp| wimp.input.over())? else {
        return Ok(());
    };
    if left == Left::Owed {
        crate::input::tell(os, window, POINTER_LEAVING, &[window])?;
    }
    if left == Left::Unseen {
        return Ok(());
    }
    crate::input::tell(os, window, POINTER_ENTERING, &[window])
}

/// The last button let go: the drag ends where it stands, its task told, the
/// window the pointer is over then told it came.
pub(crate) fn let_go(os: &mut Os<'_>) -> Result<(), Fail> {
    let Some((drag, at)) = taken(os, None)? else {
        return Ok(());
    };
    if !drag.kind.of_window() {
        let words = at.map(i32::cast_unsigned);
        crate::input::tell_task(os, drag.task, USER_DRAG_BOX, &words)?;
    }
    returned(os, drag.left)
}

/// The drag in progress gone for one of `kind` to begin: what is left to tell
/// of the pointer, which stays gone from the window it is over while drags
/// follow one another.
fn replaced(os: &mut Os<'_>, kind: Kind) -> Result<Left, Fail> {
    let by = crate::caller_task(os)?;
    let left = taken(os, by)?.map_or(Left::Unseen, |(drag, _)| drag.left);
    match left {
        Left::Told if kind.held() => Ok(Left::Told),
        Left::Told => returned(os, left).map(|()| Left::Unseen),
        Left::Owed | Left::Unseen => Ok(Left::Unseen),
    }
}

/// The drag in progress over, by a call of task `by`'s where there is one,
/// with where its box stood: what its task drew of it is removed.
fn taken(os: &mut Os<'_>, by: Option<u32>) -> Result<Option<(Drag, [i32; 4])>, Fail> {
    let unit = 1_i32 << os.desktop_screen().eig;
    let ended = crate::with(os, |wimp| {
        let at = boxed(wimp, unit)?;
        let drags = &mut wimp.drags;
        let drag = drags.drag.take()?;
        drags.generation = drags.generation.wrapping_add(1);
        Some((drag, at))
    })?;
    if let Some((drag, _)) = &ended {
        undraw(os, drag, by)?;
    }
    Ok(ended)
}

/// The box `drag`'s task drew removed by its routine: at once where a call of
/// that task's ended it, else in its next poll.
fn undraw(os: &mut Os<'_>, drag: &Drag, by: Option<u32>) -> Result<(), Fail> {
    let (Some(routines), Some(at)) = (drag.routines, drag.drawn) else {
        return Ok(());
    };
    let removal = Removal {
        task: drag.task,
        routine: routines.remove,
        at,
        within: drag.within(),
    };
    if by == Some(drag.task) {
        remove(os, removal)
    } else {
        crate::input::queue(os, Act::DragRemoved(removal))
    }
}

impl Drag {
    /// The window its box shows within, where its flags keep it to one.
    const fn within(&self) -> Option<u32> {
        if self.flags & CLIPPED == 0 {
            None
        } else {
            Some(self.window)
        }
    }
}

/// `removal` done, in its task's own context.
pub(crate) fn remove(os: &mut Os<'_>, removal: Removal) -> Result<(), Fail> {
    let dashes = crate::with(os, |wimp| wimp.drags.dashes())?;
    let Removal {
        routine,
        at,
        within,
        ..
    } = removal;
    drawing(os, within, |os| {
        entered(os, routine, (at, at), dashes).map(drop)
    })
}

/// The box task `task` draws of a drag of its own drawn where the pointer has
/// it, in that task's own context: moved from where it was last drawn, or,
/// there still, its dashes marched on.
pub(crate) fn draw(os: &mut Os<'_>, task: u32) -> Result<(), Fail> {
    let unit = 1_i32 << os.desktop_screen().eig;
    let asked = crate::with(os, |wimp| {
        let at = boxed(wimp, unit)?;
        let drag = wimp.drags.drag.as_ref().filter(|drag| drag.task == task)?;
        let routines = drag.routines?;
        Some((routines, drag.drawn, at, drag.within(), wimp.drags.dashes()))
    })?;
    let Some((routines, was, at, within, dashes)) = asked else {
        return Ok(());
    };
    let marched = dashes.rotate_right(1);
    let (mut drawn, mut march) = (at, false);
    drawing(os, within, |os| {
        drawn = match (was, routines.moved) {
            (None, _) => entered(os, routines.draw, (at, at), dashes)?,
            // The two sets of dashes drawn at once: exclusive-ored, the box
            // goes from one to the other.
            (Some(was), Some(moved)) if was == at => {
                march = true;
                entered(os, moved, (at, was), dashes ^ marched)?
            }
            (Some(was), Some(moved)) => entered(os, moved, (at, was), dashes)?,
            (Some(was), None) if was == at => was,
            (Some(was), None) => {
                entered(os, routines.remove, (was, was), dashes)?;
                entered(os, routines.draw, (at, was), dashes)?
            }
        };
        Ok(())
    })?;
    let now = os.now();
    crate::with(os, |wimp| {
        let drags = &mut wimp.drags;
        if march {
            drags.marched = (drags.marched + 1) % u8::BITS;
        }
        if let Some(drag) = &mut drags.drag {
            drag.drawn = Some(drawn);
            drag.due = now + REDRAWN_EVERY;
        }
    })
}

/// `work` done with the screen as a box's routine is given it: its graphics
/// window the whole of it, or no more than what shows of window `within`, and
/// what is drawn exclusive-ored in white. What it draws is taken into the
/// caller's windows as whatever the caller draws there is.
fn drawing(
    os: &mut Os<'_>,
    within: Option<u32>,
    work: impl FnOnce(&mut Os<'_>) -> Result<(), Fail>,
) -> Result<(), Fail> {
    let clip = crate::with(os, |wimp| {
        within.map(|window| crate::nest::clip_of(&wimp.windows, window).unwrap_or_default())
    })?;
    let clip = match clip {
        Some(clip) if clip.is_empty() => return Ok(()),
        Some(clip) => clip,
        None => crate::canvas::bounds(os),
    };
    crate::outside::hold_back(os);
    crate::render::graphics_window(os, clip)?;
    crate::colour::set_rgb_with(os, crate::colour::WHITE, EXCLUSIVE_OR)?;
    let worked = work(os);
    let cleared = os.write_text(&dashed(None));
    let whole = crate::commandwindow::whole_screen(os);
    crate::outside::settle(os);
    worked.and(cleared).and(whole)
}

/// GCOL's action that exclusive-ors.
const EXCLUSIVE_OR: u32 = 3;

/// `VDU 23,6` setting dotted lines to `dashes`, a bit a dot, or to what they
/// are at first.
const fn dashed(dashes: Option<u8>) -> [u8; 10] {
    let dots = match dashes {
        Some(dots) => dots,
        None => 0xAA,
    };
    [23, 6, dots, dots, dots, dots, dots, dots, dots, dots]
}

/// `routine` entered with R0 to R3 the box's corners now and R4 to R7 what
/// they were, dotted lines drawn as `dashes`: the box it says it drew.
fn entered(
    os: &mut Os<'_>,
    routine: Routine,
    (now, was): ([i32; 4], [i32; 4]),
    dashes: u8,
) -> Result<[i32; 4], Fail> {
    os.write_text(&dashed(Some(dashes)))?;
    let mut regs = Regs::default();
    regs.r[..4].copy_from_slice(&now.map(i32::cast_unsigned));
    regs.r[4..8].copy_from_slice(&was.map(i32::cast_unsigned));
    routine.enter(os, &mut regs)?;
    let [x0, y0, x1, y1, ..] = regs.r;
    Ok(coords([x0, y0, x1, y1]))
}

/// What is due of the drag: its end where no button is held any longer, and a
/// box its task draws drawn again though it has not moved. The task it is due
/// for and when it next falls due, if it does.
pub(crate) fn tick(os: &mut Os<'_>) -> Result<Option<(u32, u64)>, Fail> {
    let state = crate::with(os, |wimp| {
        let drag = wimp.drags.drag.as_ref()?;
        let ended = drag.kind.held() && wimp.input.buttons() == 0;
        let marches = drag
            .routines
            .is_some_and(|routines| routines.moved.is_some());
        Some((drag.task, ended, marches.then_some(drag.due)))
    })?;
    let Some((task, ended, due)) = state else {
        return Ok(None);
    };
    if ended {
        let_go(os)?;
        return Ok(None);
    }
    seen(os)?;
    let Some(due) = due else {
        return Ok(None);
    };
    let now = os.now();
    if now < due {
        return Ok(Some((task, due)));
    }
    crate::input::queue(os, Act::DragDrawn { task })?;
    let due = now + REDRAWN_EVERY;
    crate::with(os, |wimp| {
        if let Some(drag) = &mut wimp.drags.drag {
            drag.due = due;
        }
    })?;
    Ok(Some((task, due)))
}

/// Window `handle` closed or gone: a drag of it is over, and one whose press
/// it held has no button left to end by.
pub(crate) fn window_gone(os: &mut Os<'_>, handle: u32) -> Result<(), Fail> {
    let (of_it, pressed) = crate::with(os, |wimp| {
        let drag = wimp.drags.drag.as_ref();
        let of_it = drag.is_some_and(|drag| drag.kind.of_window() && drag.window == handle);
        let measured = wimp.drags.measured.map(|(window, _)| window);
        (of_it, drag.is_some() && measured == Some(handle))
    })?;
    if of_it {
        crate::with(os, |wimp| {
            let drags = &mut wimp.drags;
            drags.drag = None;
            drags.generation = drags.generation.wrapping_add(1);
        })?;
    }
    if pressed {
        let mut place = os.desktop_place();
        place.buttons = 0;
        if place.under == Under::Window(handle) {
            place.under = Under::Nothing;
        }
        os.move_desktop_pointer(place);
    }
    Ok(())
}

/// Task `task` gone, and its routines with it: a drag of its is over.
pub(crate) fn task_gone(os: &mut Os<'_>, task: u32) -> Result<(), Fail> {
    crate::with(os, |wimp| {
        let drags = &mut wimp.drags;
        if drags.drag.take_if(|drag| drag.task == task).is_some() {
            drags.generation = drags.generation.wrapping_add(1);
        }
    })
}

/// What changes as a drag begins or ends.
pub(crate) fn generation(os: &mut Os<'_>) -> u64 {
    crate::with(os, |wimp| wimp.drags.generation).unwrap_or(0)
}

/// The drag in progress as the desktop shows it, from the press it began with.
pub(crate) fn each(os: &mut Os<'_>, each: &mut dyn FnMut(&DragView<'_>)) {
    let eig = os.desktop_screen().eig;
    let _ = crate::with(os, |wimp| {
        let (window, corner) = wimp.drags.measured?;
        let drag = wimp.drags.drag.as_ref()?;
        // The pixel a point lies in, and the one an edge comes before.
        let pixel =
            |(x, y): (i32, i32)| [held((x - corner.0) >> eig), held((corner.1 - 1 - y) >> eig)];
        let edge = |(x, y): (i32, i32)| pixel((x, y - 1));
        let area = |[x0, y0, x1, y1]: [i32; 4]| {
            let ([left, bottom], [right, top]) = (pixel((x0, y0)), pixel((x1, y1)));
            [left, top, right, bottom]
        };
        let [x0, y0, x1, y1] = drag.shown;
        let within = drag.within().map(|window| {
            let shows = crate::nest::clip_of(&wimp.windows, window).filter(|clip| !clip.is_empty());
            // One that shows nowhere has its box show nowhere either.
            shows.map_or([COORD_MOST; 4], |Rect { x0, y0, x1, y1 }| {
                area([x0, y0, x1 - 1, y1 - 1])
            })
        });
        each(&DragView {
            window,
            from: pixel(drag.from),
            corners: [edge((x0, y1)), edge((x1, y0))],
            pulled: drag.kind.pulled(),
            bounds: drag
                .bounds
                .map_or([-COORD_MOST, -COORD_MOST, COORD_MOST, COORD_MOST], area),
            look: match (&drag.picture, drag.kind) {
                (Some(Picture { size, pixels }), _) => DragLook::Picture {
                    size: *size,
                    pixels,
                },
                (None, Kind::Box { .. }) => DragLook::Band { within },
                (None, _) => DragLook::Unseen,
            },
        });
        Some(())
    });
}

#[cfg(test)]
mod tests;
