//! A session's desktop: the face the TAIRiX desktop sets its interface text
//! in, which the guest's desktop font is (`plans/RISCOS-EMULATOR.md` §8);
//! the desktop its Wimp sees, and its windows; and the error boxes it asks
//! the desktop to show.

use alloc::vec::Vec;

use tairix_abi::font_ipc::FamilyKey;

use crate::context::ContextId;
use crate::os::{BootError, Fail, Os};
use devices::Devices;
pub use devices::{Given, Place, Under};

mod devices;
pub mod drag;
pub mod error_box;
pub mod menu;
mod screen;
pub mod wimp;

pub(crate) use screen::ScreenUse;
pub use screen::Shows;

/// A Wimp message's bounds, which a module making messages for the Wimp
/// builds to: its header — size, sender, references and action — and the
/// most bytes it holds.
pub mod message {
    /// Its header's bytes, where what it carries begins.
    pub const HEADER: usize = 20;
    /// The most bytes it holds.
    pub const MOST: usize = 256;
}

/// The TAIRiX desktop's interface text as a session's desktop font: the font
/// service's family it is set in, and its size in sixteenths of a point
/// where the host knows it, RISC OS's own desktop size standing otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopFont {
    /// The font service's family.
    pub family: FamilyKey,
    /// The size, in sixteenths of a point.
    pub size: Option<u16>,
}

impl DesktopFont {
    /// The shipped themes' interface family, at no size of its own: a
    /// session whose host has no desktop.
    pub const SHIPPED: Self = Self {
        family: tairix_theme::UI_FAMILY,
        size: None,
    };
}

/// The bits a pixel of the desktop takes as a context's programs see it
/// (`plans/RISCOS-EMULATOR.md` decision 13).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Depth {
    /// The Wimp's sixteen colours: the desktop most software from before
    /// RISC OS 3.5 was made on.
    Bits4,
    /// 256 colours, the most RISC OS showed before 3.5.
    Bits8,
    /// Every colour TAIRiX shows, which a window's surface always holds.
    #[default]
    Bits32,
}

impl Depth {
    /// Each there is.
    pub const ALL: [Self; 3] = [Self::Bits4, Self::Bits8, Self::Bits32];

    /// Its bits, as a power of two.
    #[must_use]
    pub const fn log2_bpp(self) -> u32 {
        match self {
            Self::Bits4 => 2,
            Self::Bits8 => 3,
            Self::Bits32 => 5,
        }
    }
}

/// The desktop a session's Wimp sees (`plans/RISCOS-EMULATOR.md` decision
/// 13): the TAIRiX work area in pixels with the room of RISC OS's icon bar
/// below it, each context's programs shown it at a [`Depth`]; the eigen
/// factor that brings an OS unit nearest its nominal size at the desktop's
/// scale; and what the furniture of the look in use takes around a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopScreen {
    /// Pixels across.
    pub width: u32,
    /// Pixels down.
    pub height: u32,
    /// Of those down, the pixels along its foot where RISC OS's icon bar
    /// stands: below the work area, so no window is kept there.
    pub bar: u32,
    /// A pixel is `1 << eig` OS units each way.
    pub eig: u32,
    /// The furniture around a window's visible area.
    pub furniture: Furniture,
}

/// What a window's furniture takes around its visible area, in OS units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Furniture {
    /// Above it, where it has a title bar.
    pub title: u32,
    /// To its right, where it has a vertical scroll bar.
    pub vertical_bar: u32,
    /// Below it, where it has a horizontal scroll bar.
    pub horizontal_bar: u32,
    /// On each side with none of those.
    pub border: u32,
}

impl Furniture {
    /// The most OS units it takes on a side: a containment bound on what a
    /// front end can have the Wimp lay out.
    pub const MOST: u32 = 1024;
}

impl DesktopScreen {
    /// The coarsest eigen factor a desktop is given: a pixel four OS units
    /// each way.
    pub const EIG_MOST: u32 = 2;

    /// The desktop of a session whose host gives none: a 1920 by 1080 work
    /// area at the reference scale, with RISC OS 5.30's own furniture.
    pub const REFERENCE: Self = Self {
        width: 1920,
        height: 1080,
        bar: 0,
        eig: 1,
        furniture: Furniture {
            title: 40,
            vertical_bar: 40,
            horizontal_bar: 40,
            border: 2,
        },
    };
}

/// What a session holds of the desktop: its interface text, the screen its
/// Wimp sees, the Wimp's colours, the Window Manager's windows while it is
/// live, the desktop's screen memory while no context holding it runs,
/// whether the current context holds it, and the desktop's mouse and
/// keyboard.
pub(crate) struct Desktop {
    pub(crate) font: DesktopFont,
    pub(crate) screen: DesktopScreen,
    pub(crate) colours: Option<[u32; WIMP_COLOURS]>,
    pub(crate) wimp: Option<WimpDesktop>,
    pub(crate) parked_screen: Option<crate::memory::ParkedArea>,
    pub(crate) screen_held: bool,
    pub(crate) devices: Devices,
}

impl Desktop {
    /// A session's, its text set in `font` and its Wimp seeing `screen`,
    /// before any Wimp is live.
    pub(crate) fn new(font: DesktopFont, screen: DesktopScreen) -> Result<Self, BootError> {
        Ok(Self {
            font,
            screen,
            colours: None,
            wimp: None,
            parked_screen: None,
            screen_held: false,
            devices: Devices::new()?,
        })
    }
}

/// How many colours the Wimp has.
pub const WIMP_COLOURS: usize = 16;

/// The most Wimp windows a session's desktop shows open at once: a
/// containment bound on what one session may put on the screen.
pub const OPEN_MOST: usize = 256;

/// The farthest from the origin, in OS units, any coordinate on a session's
/// desktop is held: beyond any screen, extent or scroll offset a program
/// sets, and near enough that the sums and differences of a few such
/// coordinates never overflow.
pub const COORD_MOST: i32 = 1 << 28;

/// A program's `word` as a coordinate on the desktop, held within
/// [`COORD_MOST`] of the origin.
#[must_use]
pub const fn coord(word: u32) -> i32 {
    held(word.cast_signed())
}

/// `value` held within [`COORD_MOST`] of the origin.
#[must_use]
pub const fn held(value: i32) -> i32 {
    if value > COORD_MOST {
        COORD_MOST
    } else if value < -COORD_MOST {
        -COORD_MOST
    } else {
        value
    }
}

/// Whether `value` lies within [`COORD_MOST`] of the origin.
#[must_use]
pub const fn is_coord(value: i32) -> bool {
    value.unsigned_abs() <= COORD_MOST.unsigned_abs()
}

/// What the user asks of a Wimp window, as its task is asked it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// `Open_Window_Request`: opened where `visible` is, scrolled to
    /// `scroll`, behind window `behind` or, for -1, frontmost.
    Open {
        /// The window.
        window: u32,
        /// Its visible area, in OS units: left, bottom, right and top.
        visible: [i32; 4],
        /// Its scroll offsets.
        scroll: [i32; 2],
        /// The window it is to lie behind.
        behind: u32,
        /// The asker's number for it, which the window's view gives back
        /// once its task has answered it.
        serial: u32,
    },
    /// `Close_Window_Request`.
    Close {
        /// The window.
        window: u32,
    },
    /// `Scroll_Request`: scrolled `x` across and `y` up, each a line (1) or
    /// a page (2) either way, as RISC OS asks a window that scrolls itself.
    Scroll {
        /// The window.
        window: u32,
        /// Rightwards.
        x: i32,
        /// Upwards.
        y: i32,
    },
}

impl Asked {
    /// The window it is asked of.
    #[must_use]
    pub const fn window(self) -> u32 {
        match self {
            Self::Open { window, .. } | Self::Close { window } | Self::Scroll { window, .. } => {
                window
            }
        }
    }
}

/// A Wimp window as the desktop shows it (`plans/RISCOS-EMULATOR.md` §9.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowView<'a> {
    /// Its handle.
    pub handle: u32,
    /// The context of the task it is the window of.
    pub task: ContextId,
    /// Where it shows on the virtual screen, in OS units: its left, bottom,
    /// right and top. Of a backdrop, where what is drawn on it does.
    pub visible: [i32; 4],
    /// Its scroll offsets, in OS units.
    pub scroll: [i32; 2],
    /// Its work area's extent: its left, bottom, right and top.
    pub extent: [i32; 4],
    /// The least its visible area is made, across and down, in OS units.
    pub least: [i32; 2],
    /// Its furniture, how it scrolls and whether it is a pane, as a
    /// new-format window's flags name them: bits 24 to 30, 8, 9 and 5. Of a
    /// backdrop, bit 11 alone.
    pub furniture: u32,
    /// Whether it has a border.
    pub bordered: bool,
    /// Its title's text.
    pub title: &'a [u8],
    /// The pixels across and down of its surface, or of what of a backdrop's
    /// shows.
    pub pixels: [u32; 2],
    /// The caret drawn in it.
    pub caret: Option<Caret>,
    /// The number of the latest [`Asked::Open`] its task has answered.
    pub answered: u32,
    /// Whether any of its outline lies on the virtual screen.
    pub on_screen: bool,
    /// The windows nested in it, whose furniture the desktop draws: at most
    /// [`NESTED_MOST`].
    pub nested: &'a [NestedView<'a>],
}

/// The most windows nested in one window whose furniture the desktop draws.
pub const NESTED_MOST: usize = 32;

/// The most rectangles a nested window's furniture shows in.
pub const RING_MOST: usize = 16;

/// A window nested in another as the desktop draws its furniture
/// (`plans/RISCOS-EMULATOR.md` §9.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NestedView<'a> {
    /// Its handle.
    pub handle: u32,
    /// The window in front of it among those nested in its parent, -1 for
    /// none.
    pub in_front: u32,
    /// Its outline on the virtual screen, its furniture's included, in OS
    /// units: left, bottom, right and top.
    pub outline: [i32; 4],
    /// Where its work area shows, in OS units.
    pub visible: [i32; 4],
    /// Its scroll offsets.
    pub scroll: [i32; 2],
    /// Its work area's extent.
    pub extent: [i32; 4],
    /// Its furniture and how it scrolls, as [`WindowView::furniture`] names
    /// them.
    pub furniture: u32,
    /// Whether it has the input focus.
    pub focused: bool,
    /// Its title's text.
    pub title: &'a [u8],
    /// Where its border and furniture show — its outline less its visible
    /// area, what the windows it is nested in hide and what windows in front
    /// cover — at most [`RING_MOST`] rectangles in OS units.
    pub ring: &'a [[i32; 4]],
}

/// The caret as a window shows it: an I-beam exclusive-ored onto what is
/// under it, as genuine RISC OS 5.30 draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    /// Its x, its bottom and its height, on the virtual screen in OS units.
    pub at: [i32; 3],
    /// What it is exclusive-ored with, `&RRGGBB`.
    pub ink: u32,
}

/// The open windows, each handed in turn to what is given, the frontmost
/// first.
pub type EachWindow = for<'a, 'b, 'c> fn(&'a mut Os<'b>, &'c mut dyn FnMut(&WindowView<'_>));

/// The most bytes of a task's name the desktop is told.
pub const TASK_NAME_MOST: usize = 64;

/// The tasks, each handed in turn to what is given, as the context it runs in
/// and its name, at most [`TASK_NAME_MOST`] bytes of it.
pub type EachTask =
    for<'a, 'b, 'c> fn(&'a mut Os<'b>, &'c mut dyn FnMut(ContextId, &[u8])) -> Result<(), Fail>;

/// The Window Manager's windows, as the session's worker reads them after
/// each turn to show them: registered by the Window Manager while it is
/// live.
#[derive(Clone, Copy)]
pub struct WimpDesktop {
    /// What changes whenever anything a [`WindowView`] carries changes.
    pub generation: for<'a, 'b> fn(&'a mut Os<'b>) -> u64,
    /// Each open window, the frontmost first.
    pub windows: EachWindow,
    /// The rows of the windows' pixels drawn on since last asked: each
    /// window's handle and run of rows, its first and its last, taken.
    pub damage: for<'a, 'b, 'c> fn(&'a mut Os<'b>, &'c mut dyn FnMut(u32, u32, u32)),
    /// Row `row` of window `handle`'s pixels, each `&RRGGBB`; of a backdrop's
    /// `&AARRGGBB`, nothing where nothing is drawn.
    pub line: for<'a, 'b, 'c> fn(&'a mut Os<'b>, u32, u32, &'c mut Vec<u32>) -> Result<(), Fail>,
    /// What the user asks of a window put to its task.
    pub ask: for<'a, 'b> fn(&'a mut Os<'b>, Asked) -> Result<(), Fail>,
    /// The desktop's input: the pointer over its windows, and the keys
    /// typed into them.
    pub input: for<'a, 'b> fn(&'a mut Os<'b>, crate::input::InputEvent) -> Result<(), Fail>,
    /// What changes whenever a task starts or closes down.
    pub task_generation: for<'a, 'b> fn(&'a mut Os<'b>) -> u64,
    /// Each task.
    pub tasks: EachTask,
    /// The task in a context asked to quit as the Task Manager asks one
    /// alone: false where the context runs none, or a quit is in progress.
    pub quit: for<'a, 'b> fn(&'a mut Os<'b>, ContextId) -> bool,
    /// The current context, a program the desktop starts, given its command
    /// window, as `Wimp_StartTask` gives one: out of sight until the
    /// program writes to its screen, and, for `true`, held with a prompt at
    /// its end where it was used.
    pub command_window: for<'a, 'b> fn(&'a mut Os<'b>, bool) -> Result<(), Fail>,
    /// The current context's open command window's title, at most
    /// [`COMMAND_TITLE_MOST`] bytes, and the number it took, which no other
    /// title of the session takes, handed to what is given: empty where the
    /// program's line titles it, nothing where none is open.
    pub command_title: EachTitle,
    /// What changes whenever an icon-bar icon comes, goes, moves along the
    /// bar or is drawn again.
    pub bar_generation: for<'a, 'b> fn(&'a mut Os<'b>) -> u64,
    /// Each icon-bar icon drawn, left to right along the bar.
    pub bar: EachBarIcon,
    /// What changes whenever a menu opens, closes, is made again or shows
    /// another plate.
    pub menu_generation: for<'a, 'b> fn(&'a mut Os<'b>) -> u64,
    /// The menu open.
    pub menu: menu::EachMenu,
    /// What the user did with it.
    pub answer_menu: menu::AnswerMenu,
    /// What changes whenever a drag begins or ends.
    pub drag_generation: for<'a, 'b> fn(&'a mut Os<'b>) -> u64,
    /// The drag in progress that follows the pointer.
    pub drag: drag::EachDrag,
}

/// An icon-bar icon as the desktop shows it (`plans/RISCOS-EMULATOR.md`
/// §9.8): a slot of its own on the desktop's bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarIconView<'a> {
    /// Its number.
    pub icon: u32,
    /// The context of the task it is the icon of.
    pub task: ContextId,
    /// Its text, at most [`BAR_LABEL_MOST`] bytes, none of them below a
    /// space: none for an icon that shows none.
    pub label: &'a [u8],
    /// Its picture's pixels across and down, each at most
    /// [`BAR_PICTURE_MOST`].
    pub size: [u32; 2],
    /// Its picture, as the Wimp draws it, the top row first: each pixel
    /// `&AARRGGBB`, its colour premultiplied by its alpha.
    pub pixels: &'a [u32],
    /// What changes whenever it is drawn again.
    pub version: u64,
}

/// The most icons a session's icon bar holds: a bound on what its tasks may
/// make it keep and show.
pub const BAR_ICONS_MOST: usize = 1024;

/// The most pixels across or down an icon-bar icon's picture holds: a
/// bound on what one icon may have the session draw and send, and the most
/// the desktop's slot for it shows.
pub const BAR_PICTURE_MOST: u32 = tairix_abi::window_ipc::HOSTED_SLOT_PICTURE_MAX_SIDE;

/// The most bytes of an icon-bar icon's text the desktop is told.
pub const BAR_LABEL_MOST: usize = 64;

/// The icon-bar icons drawn, each handed in turn to what is given, left to
/// right along the bar.
pub type EachBarIcon = for<'a, 'b, 'c> fn(&'a mut Os<'b>, &'c mut dyn FnMut(&BarIconView<'_>));

/// A context's command window's own title and the number it took, handed to
/// what is given.
pub type EachTitle = for<'a, 'b, 'c> fn(&'a mut Os<'b>, &'c mut dyn FnMut(u32, &[u8]));

/// The most bytes of a Wimp window's title the desktop is told.
pub const TITLE_MOST: usize = 255;

/// The most bytes of a command window's own title the desktop is told: a
/// command line's.
pub const COMMAND_TITLE_MOST: usize = tairix_obey::command::MOST_TEXT;

impl Os<'_> {
    /// The Window Manager's windows, while it is live.
    #[must_use]
    pub const fn wimp_desktop(&self) -> Option<WimpDesktop> {
        self.world.desktop.wimp
    }

    /// The Window Manager's windows registered, or, for none, its going.
    pub fn set_wimp_desktop(&mut self, desktop: Option<WimpDesktop>) {
        self.world.desktop.wimp = desktop;
    }
}
