//! The protocol between the front end and a session's worker
//! (`plans/RISCOS-EMULATOR.md` §15.2), carried over a `lib/sandbox` duplex
//! session whose spawn share is the screens' damage ring ([`crate::ring`]).
//!
//! - The front end sends [`Command`]s: the session's [`Begin`] first, then
//!   run and hold, input for a context or the desktop, the ring's space
//!   released, relays answered, the boot, launches, quits and pauses, the
//!   machine's memory pressure, the desktop's text and screen, what the user
//!   asks of a Wimp window or does with its menu, and the Task Manager's quit
//!   of a task.
//! - The worker sends [`Event`]s: input taken in, launches made or refused,
//!   screens, their damage and what is drawn over them, the guest setting its
//!   pointer, the memory each context and the session hold, relays to carry,
//!   the boot's failures, the Wimp's windows shown with the windows nested in
//!   them, gone and drawn on, its menu, the tasks and command windows'
//!   titles, and contexts ended.
//!
//! Every decoder is total: a payload that is not exactly one message within
//! its bounds is a [`WireError`], and the side that reads one ends the
//! session.

use tairix_abi::font_ipc::{FamilyKey, FONT_FAMILY_KEY_LEN};
use tairix_abi::zone::{is_zone_name, ZONE_NAME_MAX};
use tairix_hash::HashSeed;
use tairix_reclaim::PressureBand;
use tairix_riscos_arm::cpu::Unmodelled;
use tairix_riscos_arm::mmu::PAGE_SIZE;
use tairix_riscos_kernel::desktop::drag::DragView;
use tairix_riscos_kernel::desktop::Under;
use tairix_riscos_kernel::desktop::{
    is_coord, Asked, Caret, Depth, DesktopFont, DesktopScreen, Furniture, NestedView, NESTED_MOST,
    RING_MOST,
};
use tairix_riscos_kernel::desktop::{
    BAR_ICONS_MOST, BAR_LABEL_MOST, BAR_PICTURE_MOST, COMMAND_TITLE_MOST, TASK_NAME_MOST,
    TITLE_MOST,
};
use tairix_riscos_kernel::input::{buttons, InputEvent};
use tairix_riscos_kernel::machine::Machine;
use tairix_riscos_kernel::memory::layout::{Layout, RISC_OS_5, SHARED};
use tairix_riscos_kernel::memory::policy::{Ceiling, MOST_PAGES};
use tairix_riscos_kernel::memory::{Bits, Shared};
use tairix_riscos_kernel::os::{Ended, Model};
use tairix_riscos_kernel::relay::Side;
use tairix_riscos_kernel::Choices;
use tairix_riscos_machine::boundary::{Kind, Refusal, Register, Why};
pub use tairix_riscos_vdu::display::Flash;
use tairix_riscos_vdu::display::{
    EIG_MOST, POINTER_COLOURS, POINTER_HEIGHT_MOST, POINTER_WIDTH_MOST,
};
use tairix_sandbox::proto::{FRAME_HEADER_LEN, MAX_FRAME};
use tairix_sandbox::wire::{Reader, Refusable, Room, WireError, Writer, BYTES_PREFIX};

/// A context as the protocol names it: the worker numbers each context it
/// makes above the one before, and never gives a number twice.
pub type Context = u32;

/// The context no launch makes: the boot's, which the session's own relays
/// are made for.
pub const BOOT: Context = 0;

/// The highest code a key typed into the desktop gives: the Wimp's key codes
/// run to &1FF.
pub const TYPED_MOST: u32 = 0x1FF;

/// Where the desktop's input goes, and what its credit is told for: the
/// pointer over the Wimp's windows and the keys typed into them, taken by the
/// Window Manager rather than any one context.
pub const DESKTOP: Context = u32::MAX;

/// The most bytes a relay's request or reply carries.
pub const RELAY_MOST: usize = 1 << 20;
/// The most bytes of zone store a [`Begin`] carries: what a relay carries,
/// so the start costs the worker no larger frame than its relays do.
pub const ZONE_STORE_MOST: usize = RELAY_MOST;
/// The most decoded pages a [`Begin`] has each processor keep.
pub const MEMO_MOST: u32 = 1 << 12;
/// The largest payload a relay or its answer takes: its tag, serial,
/// context, flag and side, and its bytes.
const RELAY_PAYLOAD: usize = RELAY_MOST + 1 + 4 + 4 + 1 + 1 + BYTES_PREFIX;
/// A desktop screen's bytes: its width, height, icon bar and eigen factor,
/// and its furniture's four sides.
const DESKTOP_SCREEN_LEN: usize = 8 * 4;
/// The largest [`Begin`]: its tag, sizes and real time, its zone's flag,
/// store and name, its keyboard, desktop font and screen, pressure and
/// platform, and its caches' key.
const BEGIN_PAYLOAD: usize = 1
    + 3 * 4
    + 8
    + 1
    + 2 * BYTES_PREFIX
    + ZONE_STORE_MOST
    + ZONE_NAME_MAX
    + 4
    + FONT_FAMILY_KEY_LEN
    + 2
    + DESKTOP_SCREEN_LEN
    + 1
    + 1
    + HashSeed::LEN;
/// The largest payload either side sends.
pub const PAYLOAD_MOST: usize = if BEGIN_PAYLOAD > RELAY_PAYLOAD {
    BEGIN_PAYLOAD
} else {
    RELAY_PAYLOAD
};
/// The largest frame either side sends, header and all.
pub const FRAME_MOST: usize = PAYLOAD_MOST + FRAME_HEADER_LEN;
/// The most launches and quits a front end has unanswered: what the worker
/// keeps while they wait for the session to let them be made.
pub const WAITING_MOST: usize = 64;
/// The most contexts a session runs at once, the room its front end keeps
/// from the start to follow them.
pub use tairix_riscos_kernel::context::CONTEXTS_MOST;
/// The slot a launch running an application's `!Boot` is given, and the
/// least any launch is: a RiscPC's default `WimpSlot`.
pub const SLOT_LEAST: u32 = 640 << 10;
/// The most debugger requests the worker keeps unapplied: a session stopped
/// in its debugger applies each as it comes, so these are what a running
/// session gathers in a turn.
pub const DEBUG_MOST: usize = 64;

/// The most window requests the worker keeps unapplied. A window's later
/// opening or scroll takes its earlier's place and a second close of it is
/// the first, so each window has three at most; and between two of the
/// worker's takings the windows the front end may ask of are those it was
/// shown, gone or not, and those shown since: twice the most shown at once.
pub const ASKED_MOST: usize = 6 * tairix_riscos_kernel::desktop::OPEN_MOST;
/// The longest command line a launch carries, its terminator apart.
pub const LINE_MOST: usize = tairix_obey::command::MOST_TEXT;
/// The most pixels across or down a screen has.
pub const SCREEN_MOST: u32 = 1 << 14;
/// The most failures the boot tells: those its report keeps.
pub const BOOT_FAILURES_MOST: usize = tairix_riscos_filing::boot::FAILURES_MOST;
/// A sound frame's bytes: signed 16-bit little-endian, left then right.
pub const SOUND_FRAME: usize = tairix_riscos_kernel::audio::FRAME_BYTES;
/// The most bytes of sound an [`Event::Sound`] carries; a buffer that comes
/// to more at the speaker's rate is carried in several.
pub const SOUND_MOST: usize = 1 << 16;
/// The fastest speaker a front end reports: the fastest rate the audio
/// service grants.
pub const SPEAKER_RATE_MOST: u32 = tairix_abi::driver::audio::Rate::MAX_HZ;
/// The longest latency a front end's speaker keeps, in frames: a second at
/// the fastest rate.
pub const SPEAKER_TARGET_MOST: u32 = SPEAKER_RATE_MOST;
/// The most a colour word holds: `&RRGGBB`.
const COLOUR_MOST: u32 = 0xFF_FFFF;

const _: () = assert!(FRAME_MOST <= MAX_FRAME);
const _: () = assert!(debug::MOST_SAID < PAYLOAD_MOST);
const _: () = assert!(
    (BAR_PICTURE_MOST * BAR_PICTURE_MOST * 4) as usize + BAR_LABEL_MOST + 64 < PAYLOAD_MOST
);

mod debug;
pub use debug::{Answer, Encoded, Line, Said};

mod drag;
mod menu;
pub use menu::{MenuAnswered, MenuPath, MenuShown, MenuText, ShownPlate, ShownRow, ShownRows};

const _: () = assert!(1 + 4 + BYTES_PREFIX + menu::MENU_BYTES_MOST < PAYLOAD_MOST);
const _: () = assert!(1 + drag::DRAG_BYTES_MOST < PAYLOAD_MOST);

/// Why a worker that ended by itself stopped, beside the ends its sandbox
/// names, carried as its exit status.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stopped {
    /// The front end sent what the protocol does not allow.
    Violation,
    /// The kernel would not start.
    Refused,
    /// The kernel faulted.
    Fault,
}

impl Stopped {
    /// The exit status it is carried as: none the sandbox's own ends use.
    #[must_use]
    pub const fn code(self) -> i32 {
        match self {
            Self::Violation => 16,
            Self::Refused => 17,
            Self::Fault => 18,
        }
    }

    /// The stop exit status `code` carries, if it is one.
    #[must_use]
    pub const fn of_code(code: i32) -> Option<Self> {
        match code {
            16 => Some(Self::Violation),
            17 => Some(Self::Refused),
            18 => Some(Self::Fault),
            _ => None,
        }
    }

    /// A terse statement of it, for the user.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Violation => "the session was sent what it could not take",
            Self::Refused => "RISC OS would not start",
            Self::Fault => "RISC OS faulted",
        }
    }
}

/// What a session starts with: the first command, sent once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Begin<'a> {
    /// The pages of RAM the guest has, at most a 32-bit physical address
    /// space's, or the machine's in machine mode.
    pub ram_pages: u32,
    /// The decoded pages each processor keeps, from one to [`MEMO_MOST`].
    pub memo_pages: u32,
    /// The bytes of the slot each launch is given: whole pages, at least
    /// one.
    pub slot_bytes: u32,
    /// The real time the session starts at, in centiseconds since 1900.
    pub real_time: u64,
    /// The session's time zone, none for UTC.
    pub zone: Option<Zoned<'a>>,
    /// The RISC OS keyboard the host's keys are laid out as: a country's
    /// number, below 128.
    pub keyboard: u32,
    /// The TAIRiX desktop's interface text.
    pub font: DesktopFont,
    /// The desktop the session's Wimp sees.
    pub screen: DesktopScreen,
    /// The machine's memory pressure.
    pub pressure: PressureBand,
    /// What the session is.
    pub platform: Platform,
    /// The key the session's caches hash what its guest chooses under. The
    /// front end draws it: a canonical sandbox can draw no random bytes.
    pub cache_key: HashSeed,
}

/// What a session is: RISC OS 5 in the layout that admits 26-bit code beside
/// 32-bit, RISC OS 5 in its own layout for a 32-bit program, or a modelled
/// machine in machine mode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    /// The layout 26-bit and 32-bit programs share.
    Shared,
    /// RISC OS 5's own layout, which admits no 26-bit code.
    Bits32,
    /// Machine mode, modelling this machine in its layout.
    Machine(Machine),
}

impl Platform {
    /// The machine it models, none outside machine mode.
    #[must_use]
    pub const fn machine(self) -> Option<Machine> {
        match self {
            Self::Machine(machine) => Some(machine),
            Self::Shared | Self::Bits32 => None,
        }
    }

    /// The layout its session is made with.
    #[must_use]
    pub const fn layout(self) -> &'static Layout {
        match self {
            Self::Shared => &SHARED,
            Self::Bits32 => &RISC_OS_5,
            Self::Machine(machine) => machine.layout(),
        }
    }

    /// What its session's kernel models, with `ceiling` of RAM outside
    /// machine mode: a machine has its own.
    #[must_use]
    pub const fn model(self, ceiling: Ceiling) -> Model {
        match self {
            Self::Machine(machine) => Model::Machine(machine),
            Self::Shared | Self::Bits32 => Model::RiscOs5 {
                layout: self.layout(),
                ceiling,
            },
        }
    }
}

/// A time zone: the store its rules are in, and its name there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Zoned<'a> {
    /// The store, at most [`ZONE_STORE_MOST`] bytes, which the worker reads
    /// with the zone reader.
    pub store: &'a [u8],
    /// The zone's name, of a zone name's shape.
    pub name: &'a str,
}

/// The front end's speaker as it stands: what the worker reckons the frames
/// it still wants from, whatever crossed this report on its way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Speaker {
    /// Its rate, in hertz, from one to [`SPEAKER_RATE_MOST`].
    pub rate: u32,
    /// The frames it keeps queued to ride out a late buffer, at most
    /// [`SPEAKER_TARGET_MOST`].
    pub target: u32,
    /// The frames queued in it now.
    pub queued: u32,
    /// Every frame the front end has taken from [`Event::Sound`] since the
    /// session began.
    pub received: u64,
}

/// What the front end sends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command<'a> {
    /// The session started: the first command, and only the first.
    Begin(Begin<'a>),
    /// The session's contexts run.
    Run,
    /// Every context holds where it stands.
    Hold,
    /// An input event for `context`, within its credit
    /// ([`crate::credit`]).
    Input {
        /// The context.
        context: Context,
        /// The event.
        event: InputEvent,
    },
    /// The damage ring's oldest `bytes` copied out and given back.
    Released {
        /// The bytes.
        bytes: u32,
    },
    /// The reply to relay `serial`.
    Answer {
        /// The relay.
        serial: u32,
        /// Its reply.
        reply: &'a [u8],
    },
    /// Relay `serial` could not be carried.
    Unanswered {
        /// The relay.
        serial: u32,
    },
    /// A new context, its screen made, running the session's boot sequence:
    /// answered as a launch is, and one of the [`WAITING_MOST`] launches and
    /// quits unanswered at most.
    Boot {
        /// The launch, as its answer names it.
        serial: u32,
    },
    /// A new context, its screen made, running `line`, its programs run as
    /// the user chose: one of the [`WAITING_MOST`] launches and quits
    /// unanswered at most.
    Launch {
        /// The launch, as its answer names it.
        serial: u32,
        /// The command line, no control character in it.
        line: &'a [u8],
        /// What the user chose for its programs.
        chosen: Choices,
        /// It runs an application's `!Boot`, which is given [`SLOT_LEAST`]
        /// rather than the session's slot.
        boots: bool,
    },
    /// `context`, one launched, ended, its program with it: one of the
    /// [`WAITING_MOST`] launches and quits unanswered at most.
    Quit {
        /// The context.
        context: Context,
    },
    /// The task `context` runs asked to quit, as the Task Manager asks one
    /// alone: it may object, as it may to RISC OS's.
    QuitTask {
        /// The context.
        context: Context,
    },
    /// `context`, one launched, held where it stands while the others run,
    /// or let go on.
    Pause {
        /// The context.
        context: Context,
        /// Held rather than let go.
        paused: bool,
    },
    /// The machine's memory pressure is now `band`.
    Pressure(PressureBand),
    /// The TAIRiX desktop's interface text is now this.
    Font(DesktopFont),
    /// The desktop the session's Wimp sees is now this: the work area, its
    /// pixels' size and its windows' furniture changed.
    DesktopScreen(DesktopScreen),
    /// The front end's speaker as it now stands, or none where it has none:
    /// the latest standing is all that counts.
    Speaker(Option<Speaker>),
    /// A request of the session's debugger.
    Debug(tairix_riscos_kernel::probe::session::Request),
    /// What the user asks of a Wimp window, as RISC OS asks its task:
    /// `Open_Window_Request`, `Close_Window_Request` or `Scroll_Request`.
    Ask(Asked),
    /// What the user did with the Wimp's menu: desktop input, within the
    /// desktop's credit.
    Menu(MenuAnswered),
}

/// A Wimp window as it stands (`plans/RISCOS-EMULATOR.md` §9.3): where it
/// shows on the virtual screen, its view of its work area, its furniture and
/// title, its surface's size, and its place in the session's stack.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WindowShown<'a> {
    /// Its visible area, in OS units: left, bottom, right and top. Of a
    /// backdrop, where what is drawn on it shows.
    pub visible: [i32; 4],
    /// Its scroll offsets, in OS units.
    pub scroll: [i32; 2],
    /// Its work area's extent, in OS units: left, bottom, right and top.
    pub extent: [i32; 4],
    /// The least its visible area is made, across and down, in OS units.
    pub least: [i32; 2],
    /// Its furniture, how it scrolls and whether it is a pane, as a
    /// new-format window's flags name them: bits 24 to 30, 8, 9 and 5. Of a
    /// backdrop, bit 11 alone.
    pub furniture: u32,
    /// Whether it has a border.
    pub bordered: bool,
    /// Its title, at most [`TITLE_MOST`] bytes of RISC OS text.
    pub title: &'a [u8],
    /// Its pixels across and down, each from one to [`SCREEN_MOST`].
    pub pixels: [u32; 2],
    /// The window in front of it, -1 for none. A backdrop is behind every
    /// window and in front of none.
    pub in_front: u32,
    /// The caret drawn in it.
    pub caret: Option<Caret>,
    /// The number of the latest open asked of it its task has answered.
    pub answered: u32,
    /// The windows nested in it whose furniture the desktop draws.
    pub nested: Nested<'a>,
}

impl WindowShown<'_> {
    /// Whether the protocol carries it: its edges, scroll offsets, extent,
    /// least and caret within the desktop's coordinate bound, and its visible
    /// area no wider or taller than nothing the wrong way round.
    #[must_use]
    pub const fn is_carried(&self) -> bool {
        is_edges(self.visible)
            && are_coords(&self.scroll)
            && are_coords(&self.extent)
            && are_coords(&self.least)
            && match self.caret {
                Some(caret) => are_coords(&caret.at),
                None => true,
            }
    }
}

/// Whether `rect` is edges the protocol carries: each within the desktop's
/// coordinate bound, its left at most its right and its bottom at most its
/// top.
#[must_use]
pub const fn is_edges(rect: [i32; 4]) -> bool {
    are_coords(&rect) && rect[0] <= rect[2] && rect[1] <= rect[3]
}

/// Whether every one of `words` lies within the desktop's coordinate bound.
#[must_use]
pub const fn are_coords(words: &[i32]) -> bool {
    let mut at = 0;
    while at < words.len() {
        if !is_coord(words[at]) {
            return false;
        }
        at += 1;
    }
    true
}

/// A coordinate read from `r`, refused beyond the desktop's bound.
fn coord(r: &mut Reader<'_>) -> Result<i32, WireError> {
    let value = r.i32()?;
    if is_coord(value) {
        Ok(value)
    } else {
        Err(WireError::Malformed)
    }
}

/// `N` coordinates read from `r`, each refused beyond the desktop's bound.
fn coords<const N: usize>(r: &mut Reader<'_>) -> Result<[i32; N], WireError> {
    let mut words = [0; N];
    for word in &mut words {
        *word = coord(r)?;
    }
    Ok(words)
}

/// Edges read from `r`, refused where [`is_edges`] does not hold.
fn edges(r: &mut Reader<'_>) -> Result<[i32; 4], WireError> {
    let rect = coords(r)?;
    if is_edges(rect) {
        Ok(rect)
    } else {
        Err(WireError::Malformed)
    }
}

/// The windows nested in a window as the desktop draws their furniture, at
/// most [`NESTED_MOST`] of them: encoded once, checked whole wherever it is
/// decoded, and read a window at a time ([`Nested::iter`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Nested<'a>(&'a [u8]);

/// The most bytes one window of a [`Nested`] takes: its handle, the window
/// in front of it, fourteen words of geometry, its furniture, its focus, its
/// title and its ring.
const NESTED_ENTRY_MOST: usize =
    4 + 4 + 14 * 4 + 4 + 1 + BYTES_PREFIX + TITLE_MOST + 1 + RING_MOST * 16;

/// The most bytes a [`Nested`] takes.
const NESTED_BYTES_MOST: usize = 1 + NESTED_MOST * NESTED_ENTRY_MOST;

/// One window of a [`Nested`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NestedShown<'a> {
    /// Its handle.
    pub handle: u32,
    /// The window in front of it among those nested in its parent, -1 for
    /// none.
    pub in_front: u32,
    /// Its outline, its furniture's included, in OS units.
    pub outline: [i32; 4],
    /// Where its work area shows, in OS units.
    pub visible: [i32; 4],
    /// Its scroll offsets.
    pub scroll: [i32; 2],
    /// Its work area's extent.
    pub extent: [i32; 4],
    /// Its furniture and how it scrolls, as [`WindowShown::furniture`].
    pub furniture: u32,
    /// Whether it has the input focus.
    pub focused: bool,
    /// Its title, at most [`TITLE_MOST`] bytes of RISC OS text.
    pub title: &'a [u8],
    ring: ([[i32; 4]; RING_MOST], usize),
}

impl NestedShown<'_> {
    /// Where its border and furniture show, in OS units.
    #[must_use]
    pub fn ring(&self) -> &[[i32; 4]] {
        &self.ring.0[..self.ring.1]
    }
}

// A Nested counts its windows and each ring its rectangles in one byte.
const _: () = assert!(NESTED_MOST <= u8::MAX as usize);
const _: () = assert!(RING_MOST <= u8::MAX as usize);

/// Whether the protocol carries nested window `view`: its geometry as
/// [`WindowShown::is_carried`] holds a window's, its ring's carried
/// rectangles edges too.
fn nested_carried(view: &NestedView<'_>) -> bool {
    is_edges(view.outline)
        && is_edges(view.visible)
        && are_coords(&view.scroll)
        && are_coords(&view.extent)
        && view.ring.iter().take(RING_MOST).all(|&rect| is_edges(rect))
}

impl<'a> Nested<'a> {
    /// The windows `bytes` encodes, checked whole.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] past a bound, or for anything but exactly
    /// the windows it counts.
    pub fn of(bytes: &'a [u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes);
        if bytes.is_empty() {
            return Ok(Self(bytes));
        }
        let count = usize::from(r.u8()?);
        if count == 0 || count > NESTED_MOST {
            return Err(WireError::Malformed);
        }
        for _ in 0..count {
            nested_shown(&mut r)?;
        }
        if !r.is_exhausted() {
            return Err(WireError::Malformed);
        }
        Ok(Self(bytes))
    }

    /// The windows `views` describes encoded, the first [`NESTED_MOST`] of
    /// those the protocol carries, each ring to [`RING_MOST`] rectangles and
    /// each title to [`TITLE_MOST`] bytes: none where there is no memory.
    #[must_use]
    pub fn encode(views: &[NestedView<'_>]) -> Option<alloc::vec::Vec<u8>> {
        let carried = || {
            views
                .iter()
                .filter(|view| nested_carried(view))
                .take(NESTED_MOST)
        };
        let mut w: Writer<Refusable> = Writer::refusable();
        if let Ok(count) = u8::try_from(carried().count()) {
            if count > 0 {
                w.u8(count);
            }
        }
        for view in carried() {
            w.u32(view.handle);
            w.u32(view.in_front);
            for word in view
                .outline
                .into_iter()
                .chain(view.visible)
                .chain(view.scroll)
                .chain(view.extent)
            {
                w.i32(word);
            }
            w.u32(view.furniture);
            put_flag(&mut w, view.focused);
            w.bytes(&view.title[..view.title.len().min(TITLE_MOST)]);
            let ring = &view.ring[..view.ring.len().min(RING_MOST)];
            w.u8(u8::try_from(ring.len()).unwrap_or(0));
            for rect in ring {
                for word in rect {
                    w.i32(*word);
                }
            }
        }
        w.finish()
    }

    /// The windows [`Nested::encode`] gave as `bytes`, which need no check.
    pub(crate) const fn encoded(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    /// Its windows, in the order encoded.
    pub fn iter(self) -> impl Iterator<Item = NestedShown<'a>> {
        let mut r = Reader::new(self.0);
        let count = if self.0.is_empty() {
            0
        } else {
            r.u8().map_or(0, usize::from)
        };
        (0..count).map_while(move |_| nested_shown(&mut r).ok())
    }

    /// The bytes it is encoded in.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.0
    }
}

/// One window of a [`Nested`], read from `r`.
fn nested_shown<'a>(r: &mut Reader<'a>) -> Result<NestedShown<'a>, WireError> {
    let handle = r.u32()?;
    let in_front = r.u32()?;
    let (outline, visible, scroll, extent) = (edges(r)?, edges(r)?, coords(r)?, coords(r)?);
    let furniture = r.u32()?;
    let focused = flag(r)?;
    let title = r.bytes(TITLE_MOST)?;
    let count = usize::from(r.u8()?);
    if count > RING_MOST {
        return Err(WireError::Malformed);
    }
    let mut ring = [[0; 4]; RING_MOST];
    for rect in ring.iter_mut().take(count) {
        *rect = edges(r)?;
    }
    Ok(NestedShown {
        handle,
        in_front,
        outline,
        visible,
        scroll,
        extent,
        furniture,
        focused,
        title,
        ring: (ring, count),
    })
}

/// A context's screen as it stands: what its damage is drawn on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Screen {
    /// Pixels across, from one to [`SCREEN_MOST`].
    pub width: u32,
    /// Pixels down, likewise.
    pub height: u32,
    /// A pixel is `1 << x_eig` OS units across, the aspect it is scaled to
    /// with `y_eig`.
    pub x_eig: u32,
    /// And `1 << y_eig` up.
    pub y_eig: u32,
    /// The border's colour, as `&RRGGBB`.
    pub border: u32,
    /// The screen is blanked: shown black.
    pub blanked: bool,
}

/// The text cursor drawn over a screen: the lines `top` to `bottom` of the
/// cell at `x`, `y`, `width` pixels across.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cursor {
    /// Its cell's left pixel, from the screen's left.
    pub x: u32,
    /// Its cell's top line, from the screen's top.
    pub y: u32,
    /// The pixels across it covers, at least one.
    pub width: u32,
    /// The first line of the cell it covers.
    pub top: u32,
    /// The last, no higher than the first.
    pub bottom: u32,
    /// How it flashes.
    pub flash: Flash,
}

/// A pointer's shape: `width` × `height` pixels, each a colour 0 to 3, nought
/// clear.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Shape<'a> {
    /// Its pixels across, from one to the most a pointer has.
    pub width: u32,
    /// Its lines down, likewise.
    pub height: u32,
    /// The pixel within it the pointer's place names, as the guest set it.
    pub active: (u8, u8),
    /// Its colours 1 to 3, as `&RRGGBB`.
    pub colours: [u32; POINTER_COLOURS as usize],
    /// Its pixels a row at a time, the top first.
    pub pixels: &'a [u8],
}

/// An error as the guest gave it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Error<'a> {
    /// Its number.
    pub number: u32,
    /// Its text, at most an error block's, no zero in it.
    pub text: &'a [u8],
}

/// How a context ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ending<'a> {
    /// Its program exited with this return code.
    Exit {
        /// The code.
        code: u32,
    },
    /// An error reached the default error handler.
    Error(Error<'a>),
    /// The kernel could not carry it on.
    Fault,
    /// Its program reset the machine.
    Reset {
        /// A hard reset.
        hard: bool,
    },
    /// It reached something the processor does not model.
    Unmodelled(Unmodelled),
    /// It stopped at machine mode's boundary.
    Boundary {
        /// What it reached, and why it stopped.
        refusal: Refusal,
        /// It ran on the 26-bit profile, which machine mode's machine has.
        bits26: bool,
    },
    /// The front end quit it.
    Quit,
}

impl Ending<'_> {
    /// The ending a program's `ended` is, its error's `text` read from
    /// guest memory.
    #[must_use]
    pub const fn of(ended: Ended, text: &[u8]) -> Ending<'_> {
        match ended {
            Ended::Exit { code } => Ending::Exit { code },
            Ended::Error { number, .. } => Ending::Error(Error { number, text }),
            Ended::Fault => Ending::Fault,
            Ended::Reset { hard, .. } => Ending::Reset { hard },
        }
    }
}

/// What the worker sends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event<'a> {
    /// `context` has taken in `applied` of the input events it was sent,
    /// counted from its making, modulo 2³².
    Credit {
        /// The context.
        context: Context,
        /// The events taken in.
        applied: u32,
    },
    /// Launch `serial` made `context`, before its command line or the boot
    /// runs: every event of the context follows this, and its
    /// [`Event::Ended`] comes last.
    Launched {
        /// The launch.
        serial: u32,
        /// Its context.
        context: Context,
    },
    /// `context`, which the session's guest started, runs `line`: as for
    /// [`Event::Launched`], every event of the context follows this, and its
    /// [`Event::Ended`] comes last.
    Started {
        /// Its context.
        context: Context,
        /// The command line, as much of it as a launch carries
        /// ([`carried`]).
        line: &'a [u8],
    },
    /// Launch `serial` made no context: the error that refused it, none
    /// where the session had no room.
    Refused {
        /// The launch.
        serial: u32,
        /// The error.
        error: Option<Error<'a>>,
    },
    /// `context`'s screen as it now stands.
    Screen {
        /// The context.
        context: Context,
        /// The screen.
        screen: Screen,
    },
    /// `lines` lines of `context`'s screen from line `first`, each its
    /// pixels as `&RRGGBB` words, in the damage ring at `offset`.
    Damage {
        /// The context.
        context: Context,
        /// The first line, from the top.
        first: u32,
        /// The lines, at least one.
        lines: u32,
        /// Where they are in the ring.
        offset: u32,
    },
    /// `context`'s text cursor as it now stands, none where none is drawn:
    /// told after its screen.
    Cursor {
        /// The context.
        context: Context,
        /// The cursor.
        cursor: Option<Cursor>,
    },
    /// `context`'s pointer shape as it now stands, none where none is shown:
    /// told after its screen.
    Pointer {
        /// The context.
        context: Context,
        /// The shape.
        shape: Option<Shape<'a>>,
    },
    /// `context`'s pointer's active point is now on screen pixel `x`, `y`,
    /// from the screen's top left, which may lie beyond it.
    PointerAt {
        /// The context.
        context: Context,
        /// Across.
        x: i32,
        /// Down.
        y: i32,
    },
    /// `context`'s guest has set the mouse or the pointer itself since it
    /// was last told, so the front end's pointer no longer stands where the
    /// guest's does.
    PointerSet {
        /// The context.
        context: Context,
    },
    /// `context`'s hourglass now shows, or no longer does: its program says
    /// it is busy.
    Hourglass {
        /// The context.
        context: Context,
        /// Whether it shows.
        shown: bool,
    },
    /// `context`'s screen, told before, is out of sight: its command window
    /// closed, or its program a Wimp task. Its next [`Event::Screen`] shows
    /// it afresh.
    Unshown {
        /// The context.
        context: Context,
    },
    /// `context`'s command window titled `title`, or, for an empty one, by
    /// its command line again.
    Titled {
        /// The context.
        context: Context,
        /// The title, at most [`COMMAND_TITLE_MOST`] bytes, none of them below a
        /// space.
        title: &'a [u8],
    },
    /// What `context` holds of its own as it now stands, in bytes.
    Own {
        /// The context.
        context: Context,
        /// Its application slot.
        slot: u32,
        /// Its screen.
        screen: u32,
    },
    /// What the areas every context shares hold as they now stand.
    Shared(Shared),
    /// A relay for the front end to carry to `side`, answered as `serial`.
    /// One the worker waits for in place is the only one of its kind
    /// unanswered, as the worker does nothing else until it is answered; a
    /// context has one at most unanswered that it is parked on.
    Relay {
        /// The relay.
        serial: u32,
        /// The context it is made for: the boot's, `0`, for the session's
        /// own.
        context: Context,
        /// Whether its context is parked on it, the session's other contexts
        /// running meanwhile, rather than the worker waiting for it.
        parked: bool,
        /// Where it goes.
        side: Side,
        /// Its request.
        request: &'a [u8],
    },
    /// A line the boot `context` ran could not run: one of at most
    /// [`BOOT_FAILURES_MOST`], in the order met, told before its end.
    BootFailed {
        /// The context.
        context: Context,
        /// The line, at most [`LINE_MOST`] bytes.
        line: &'a [u8],
        /// The error it gave.
        error: Error<'a>,
    },
    /// The boot `context` met `count` failures more than it told, told once
    /// before its end.
    BootOmitted {
        /// The context.
        context: Context,
        /// How many.
        count: u32,
    },
    /// `context` ended.
    Ended {
        /// The context.
        context: Context,
        /// How.
        ending: Ending<'a>,
    },
    /// Sound for the speaker, after what came before: whole
    /// [`SOUND_FRAME`]s at the rate it last reported, at most
    /// [`SOUND_MOST`] bytes.
    Sound {
        /// The frames.
        frames: &'a [u8],
    },
    /// The session's sound has fallen silent: none follows until the next
    /// [`Event::Sound`].
    Silent,
    /// A report of the session's debugger.
    Debug(Said<'a>),
    /// Wimp window `window` of `context`'s task as it now stands: opened,
    /// or moved, scrolled, restacked, retitled or refurnished. Its damage
    /// follows.
    Window {
        /// The task's context.
        context: Context,
        /// The window.
        window: u32,
        /// How it stands.
        shown: WindowShown<'a>,
    },
    /// Wimp window `window` closed or deleted: nothing of it shows.
    WindowGone {
        /// The window.
        window: u32,
    },
    /// `context` now runs the Wimp task named `name`, or, for none, no task.
    Task {
        /// The context.
        context: Context,
        /// The task's name, at most [`TASK_NAME_MOST`] bytes, none of them below a
        /// space.
        name: Option<&'a [u8]>,
    },
    /// `lines` lines of Wimp window `window` from line `first`, each its
    /// pixels as `&RRGGBB` words, or as a backdrop's `&AARRGGBB`, none where
    /// nothing is drawn, in the damage ring at `offset`.
    WindowDamage {
        /// The window.
        window: u32,
        /// The first line, from the top.
        first: u32,
        /// The lines, at least one.
        lines: u32,
        /// Where they are in the ring.
        offset: u32,
    },
    /// Icon-bar icon `icon` of `context`'s task as it is now drawn: come
    /// onto the bar, or drawn again. Where it stands along the bar follows.
    BarIcon {
        /// The task's context.
        context: Context,
        /// The icon.
        icon: u32,
        /// How it stands.
        shown: BarIconShown<'a>,
    },
    /// Icon-bar icon `icon` gone from the bar.
    BarIconGone {
        /// The icon.
        icon: u32,
    },
    /// The icon-bar icons shown, as they now stand along the bar: told
    /// whenever that changes.
    BarOrder(BarOrder<'a>),
    /// The Wimp's menu tree, `context`'s task's, as it now stands: opened,
    /// or a plate shown or let go, or made again.
    Menu {
        /// The task's context.
        context: Context,
        /// The tree.
        shown: MenuShown<'a>,
    },
    /// The menu tree told closed.
    MenuGone,
    /// A drag begun, for the desktop to show: in place of any told before.
    Drag(DragView<'a>),
    /// The drag told ended.
    DragGone,
}

/// The icon-bar icons shown, left to right along the bar, at most
/// [`BAR_ICONS_MOST`] of them: encoded once, and read an icon at a time
/// ([`BarOrder::icons`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct BarOrder<'a>(&'a [u8]);

impl<'a> BarOrder<'a> {
    /// The order [`Self::encode`] made of its icons.
    #[must_use]
    pub const fn encoded(encoded: &'a [u8]) -> Self {
        Self(encoded)
    }

    /// `icons` encoded, at most [`BAR_ICONS_MOST`] of them: none for more,
    /// or where there is no room.
    #[must_use]
    pub fn encode(icons: &[u32]) -> Option<alloc::vec::Vec<u8>> {
        if icons.len() > BAR_ICONS_MOST {
            return None;
        }
        let mut encoded = alloc::vec::Vec::new();
        encoded.try_reserve_exact(icons.len() * 4).ok()?;
        encoded.extend(icons.iter().flat_map(|icon| icon.to_le_bytes()));
        Some(encoded)
    }

    /// The icons, left to right.
    pub fn icons(self) -> impl Iterator<Item = u32> + 'a {
        self.0
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
    }

    /// How many there are.
    #[must_use]
    pub const fn len(self) -> usize {
        self.0.len() / 4
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0.is_empty()
    }
}

/// An icon-bar icon as drawn (`plans/RISCOS-EMULATOR.md` §9.8): its text
/// and its picture.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BarIconShown<'a> {
    /// Its text, at most [`BAR_LABEL_MOST`] bytes, none of them below a
    /// space.
    pub label: &'a [u8],
    /// Its picture's pixels across and down, each at most
    /// [`BAR_PICTURE_MOST`]; none, both nought.
    pub size: [u32; 2],
    /// The pixels, `&AARRGGBB` words, little-endian, each colour
    /// premultiplied by its alpha, the top row first.
    pub pixels: &'a [u8],
}

mod tag {
    pub(super) const RUN: u8 = 1;
    pub(super) const HOLD: u8 = 2;
    pub(super) const INPUT: u8 = 3;
    pub(super) const RELEASED: u8 = 4;
    pub(super) const ANSWER: u8 = 5;
    pub(super) const UNANSWERED: u8 = 6;
    pub(super) const LAUNCH: u8 = 7;
    pub(super) const QUIT: u8 = 8;
    pub(super) const BEGIN: u8 = 9;
    pub(super) const BOOT: u8 = 10;
    pub(super) const PAUSE: u8 = 11;
    pub(super) const PRESSURE: u8 = 12;
    pub(super) const FONT: u8 = 13;
    pub(super) const SPEAKER: u8 = 14;
    pub(super) const DEBUG: u8 = 15;
    pub(super) const OPEN_WINDOW: u8 = 16;
    pub(super) const CLOSE_WINDOW: u8 = 17;
    pub(super) const QUIT_TASK: u8 = 18;
    pub(super) const DESKTOP_SCREEN: u8 = 19;
    pub(super) const SCROLL_WINDOW: u8 = 20;
    pub(super) const MENU_ANSWERED: u8 = 21;

    pub(super) const CREDIT: u8 = 1;
    pub(super) const LAUNCHED: u8 = 2;
    pub(super) const REFUSED: u8 = 3;
    pub(super) const SCREEN: u8 = 4;
    pub(super) const DAMAGE: u8 = 5;
    pub(super) const RELAY: u8 = 6;
    pub(super) const ENDED: u8 = 7;
    pub(super) const CURSOR: u8 = 8;
    pub(super) const POINTER: u8 = 9;
    pub(super) const POINTER_AT: u8 = 10;
    pub(super) const POINTER_SET: u8 = 11;
    pub(super) const OWN: u8 = 12;
    pub(super) const SHARED: u8 = 13;
    pub(super) const BOOT_FAILED: u8 = 14;
    pub(super) const BOOT_OMITTED: u8 = 15;
    pub(super) const HOURGLASS: u8 = 16;
    pub(super) const SOUND: u8 = 17;
    pub(super) const SILENT: u8 = 18;
    pub(super) const DEBUG_SAID: u8 = 19;
    pub(super) const WINDOW: u8 = 20;
    pub(super) const WINDOW_GONE: u8 = 21;
    pub(super) const WINDOW_DAMAGE: u8 = 22;
    pub(super) const BAR_ICON: u8 = 27;
    pub(super) const BAR_ICON_GONE: u8 = 28;
    pub(super) const BAR_ORDER: u8 = 29;
    pub(super) const STARTED: u8 = 23;
    pub(super) const TASK: u8 = 24;
    pub(super) const UNSHOWN: u8 = 25;
    pub(super) const TITLED: u8 = 26;
    pub(super) const MENU: u8 = 30;
    pub(super) const MENU_GONE: u8 = 31;
    pub(super) const DRAG: u8 = 32;
    pub(super) const DRAG_GONE: u8 = 33;

    pub(super) const KEY: u8 = 1;
    pub(super) const TRANSITION: u8 = 2;
    pub(super) const POINTER_EVENT: u8 = 3;
    pub(super) const MOTION: u8 = 4;
    pub(super) const OVER: u8 = 5;
    pub(super) const TYPED: u8 = 6;
    pub(super) const FOCUS: u8 = 7;
    pub(super) const LEFT: u8 = 8;
    pub(super) const BAR_CLICK: u8 = 9;
    pub(super) const DRAGGED: u8 = 10;

    pub(super) const OVER_NOTHING: u8 = 0;
    pub(super) const OVER_WINDOW: u8 = 1;
    pub(super) const OVER_BAR_ICON: u8 = 2;

    pub(super) const FILES: u8 = 0;
    pub(super) const FONTS: u8 = 1;
    pub(super) const DESKTOP: u8 = 2;

    pub(super) const EXIT: u8 = 1;
    pub(super) const ERROR: u8 = 2;
    pub(super) const FAULT: u8 = 3;
    pub(super) const RESET: u8 = 4;
    pub(super) const UNMODELLED: u8 = 5;
    pub(super) const QUITTED: u8 = 6;
    pub(super) const UNMODELLED_ACCESS: u8 = 7;
    pub(super) const BOUNDARY: u8 = 8;

    pub(super) const PLATFORM_SHARED: u8 = 0;
    pub(super) const ARCHIMEDES: u8 = 1;
    pub(super) const PLATFORM_32BIT: u8 = 2;

    pub(super) const DECLARED: u8 = 0;
    pub(super) const BITS_26: u8 = 1;
    pub(super) const BITS_32: u8 = 2;

    pub(super) const BY_AGE: u8 = 0;
    pub(super) const COLOURS_16: u8 = 1;
    pub(super) const COLOURS_256: u8 = 2;
    pub(super) const ALL_COLOURS: u8 = 3;

    pub(super) const NOT_MODELLED: u8 = 0;
    pub(super) const RASTER_EFFECT: u8 = 1;
    pub(super) const NOT_MACHINE_MODE: u8 = 2;
    pub(super) const DESKTOP_PLACED: u8 = 3;
}

fn flag(r: &mut Reader<'_>) -> Result<bool, WireError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(WireError::Malformed),
    }
}

/// What the user chose for a launch's programs.
fn choices(r: &mut Reader<'_>) -> Result<Choices, WireError> {
    let profile = match r.u8()? {
        tag::DECLARED => None,
        tag::BITS_26 => Some(Bits::Bit26),
        tag::BITS_32 => Some(Bits::Bit32),
        _ => return Err(WireError::Malformed),
    };
    let depth = match r.u8()? {
        tag::BY_AGE => None,
        tag::COLOURS_16 => Some(Depth::Bits4),
        tag::COLOURS_256 => Some(Depth::Bits8),
        tag::ALL_COLOURS => Some(Depth::Bits32),
        _ => return Err(WireError::Malformed),
    };
    Ok(Choices { profile, depth })
}

fn put_choices<R: Room>(w: &mut Writer<R>, chosen: Choices) {
    w.u8(match chosen.profile {
        None => tag::DECLARED,
        Some(Bits::Bit26) => tag::BITS_26,
        Some(Bits::Bit32) => tag::BITS_32,
    });
    w.u8(match chosen.depth {
        None => tag::BY_AGE,
        Some(Depth::Bits4) => tag::COLOURS_16,
        Some(Depth::Bits8) => tag::COLOURS_256,
        Some(Depth::Bits32) => tag::ALL_COLOURS,
    });
}

fn put_flag<R: Room>(w: &mut Writer<R>, on: bool) {
    w.u8(u8::from(on));
}

fn buttons(r: &mut Reader<'_>) -> Result<u32, WireError> {
    let held = r.u32()?;
    if held & !buttons::ALL != 0 {
        return Err(WireError::Malformed);
    }
    Ok(held)
}

/// A colour word: `&RRGGBB`.
fn colour(r: &mut Reader<'_>) -> Result<u32, WireError> {
    let colour = r.u32()?;
    if colour > COLOUR_MOST {
        return Err(WireError::Malformed);
    }
    Ok(colour)
}

fn put_event<R: Room>(w: &mut Writer<R>, event: InputEvent) {
    match event {
        InputEvent::Key(code) => w.raw(&[tag::KEY, code]),
        InputEvent::Transition { key, down } => {
            w.u8(tag::TRANSITION);
            w.u32(key);
            put_flag(w, down);
        }
        InputEvent::Pointer { x, y, buttons } => {
            w.u8(tag::POINTER_EVENT);
            w.i32(x);
            w.i32(y);
            w.u32(buttons);
        }
        InputEvent::Motion { dx, dy, buttons } => {
            w.u8(tag::MOTION);
            w.i32(dx);
            w.i32(dy);
            w.u32(buttons);
        }
        InputEvent::Over {
            window,
            x,
            y,
            buttons,
        } => {
            w.u8(tag::OVER);
            w.u32(window);
            w.i32(x);
            w.i32(y);
            w.u32(buttons);
        }
        InputEvent::Dragged {
            x,
            y,
            over,
            buttons,
        } => {
            w.u8(tag::DRAGGED);
            w.i32(x);
            w.i32(y);
            match over {
                Under::Nothing => w.u8(tag::OVER_NOTHING),
                Under::Window(window) => {
                    w.u8(tag::OVER_WINDOW);
                    w.u32(window);
                }
                Under::BarIcon(icon) => {
                    w.u8(tag::OVER_BAR_ICON);
                    w.u32(icon);
                }
            }
            w.u32(buttons);
        }
        InputEvent::Typed { code } => {
            w.u8(tag::TYPED);
            w.u32(code);
        }
        InputEvent::Focus { window } => {
            w.u8(tag::FOCUS);
            w.u32(window);
        }
        InputEvent::Left { window } => {
            w.u8(tag::LEFT);
            w.u32(window);
        }
        InputEvent::BarClick { icon, button } => {
            w.u8(tag::BAR_CLICK);
            w.u32(icon);
            w.u32(button);
        }
    }
}

fn event(r: &mut Reader<'_>) -> Result<InputEvent, WireError> {
    Ok(match r.u8()? {
        tag::KEY => InputEvent::Key(r.u8()?),
        tag::TRANSITION => InputEvent::Transition {
            key: r.u32()?,
            down: flag(r)?,
        },
        tag::POINTER_EVENT => InputEvent::Pointer {
            x: r.i32()?,
            y: r.i32()?,
            buttons: buttons(r)?,
        },
        tag::MOTION => InputEvent::Motion {
            dx: r.i32()?,
            dy: r.i32()?,
            buttons: buttons(r)?,
        },
        tag::OVER => InputEvent::Over {
            window: r.u32()?,
            x: coord(r)?,
            y: coord(r)?,
            buttons: buttons(r)?,
        },
        tag::DRAGGED => InputEvent::Dragged {
            x: coord(r)?,
            y: coord(r)?,
            over: match r.u8()? {
                tag::OVER_NOTHING => Under::Nothing,
                tag::OVER_WINDOW => Under::Window(r.u32()?),
                tag::OVER_BAR_ICON => Under::BarIcon(r.u32()?),
                _ => return Err(WireError::Malformed),
            },
            buttons: buttons(r)?,
        },
        tag::TYPED => {
            let code = r.u32()?;
            if code > TYPED_MOST {
                return Err(WireError::Malformed);
            }
            InputEvent::Typed { code }
        }
        tag::FOCUS => InputEvent::Focus { window: r.u32()? },
        tag::LEFT => InputEvent::Left { window: r.u32()? },
        tag::BAR_CLICK => {
            let icon = r.u32()?;
            let button = r.u32()?;
            if !matches!(button, buttons::SELECT | buttons::MENU | buttons::ADJUST) {
                return Err(WireError::Malformed);
            }
            InputEvent::BarClick { icon, button }
        }
        _ => return Err(WireError::Malformed),
    })
}

/// An icon-bar icon as drawn: its text printable, its picture within its
/// bound and every pixel's colour within its alpha.
fn bar_icon_shown<'a>(r: &mut Reader<'a>) -> Result<BarIconShown<'a>, WireError> {
    let label = printable(r, BAR_LABEL_MOST)?;
    let size = [r.u32()?, r.u32()?];
    let pictured = size
        .iter()
        .all(|&side| (1..=BAR_PICTURE_MOST).contains(&side));
    if !pictured && size != [0, 0] {
        return Err(WireError::Malformed);
    }
    let pixels = premultiplied(r, size)?;
    Ok(BarIconShown {
        label,
        size,
        pixels,
    })
}

/// A picture's pixels, `size` across and down, `&AARRGGBB` words: every one's
/// colour within its alpha.
fn premultiplied<'a>(r: &mut Reader<'a>, size: [u32; 2]) -> Result<&'a [u8], WireError> {
    let pixels = r.take((size[0] * size[1] * 4) as usize)?;
    let held = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|&[blue, green, red, alpha]| blue <= alpha && green <= alpha && red <= alpha);
    if held {
        Ok(pixels)
    } else {
        Err(WireError::Malformed)
    }
}

/// The icons along the bar: at most [`BAR_ICONS_MOST`] of them.
fn bar_order<'a>(r: &mut Reader<'a>) -> Result<BarOrder<'a>, WireError> {
    let count = r.u32()? as usize;
    if count > BAR_ICONS_MOST {
        return Err(WireError::Malformed);
    }
    Ok(BarOrder(r.take(count * 4)?))
}

/// Whether a launch carries `line`: at most [`LINE_MOST`] bytes, none of
/// them a control character, which would end it part way.
#[must_use]
pub fn carries(line: &[u8]) -> bool {
    line.len() <= LINE_MOST && !line.iter().any(u8::is_ascii_control)
}

/// As much of `line` as a launch carries: up to its first control
/// character, and at most [`LINE_MOST`] bytes.
#[must_use]
pub fn carried(line: &[u8]) -> &[u8] {
    printed(line, LINE_MOST)
}

/// As much of `text` as the protocol carries where it carries at most
/// `most` bytes of text: up to its first control character.
#[must_use]
pub fn printed(text: &[u8], most: usize) -> &[u8] {
    let text = &text[..text.len().min(most)];
    let end = text
        .iter()
        .position(u8::is_ascii_control)
        .unwrap_or(text.len());
    &text[..end]
}

/// A task's name: at most [`TASK_NAME_MOST`] bytes, none below a space.
fn task_name<'a>(r: &mut Reader<'a>) -> Result<&'a [u8], WireError> {
    printable(r, TASK_NAME_MOST)
}

/// RISC OS text at most `most` bytes, none below a space: as the Wimp reads
/// it, ending at the first control character, every other byte one of RISC
/// OS's characters, which the front end draws or stands in for.
fn printable<'a>(r: &mut Reader<'a>, most: usize) -> Result<&'a [u8], WireError> {
    let text = r.bytes(most)?;
    if text.iter().any(|&byte| byte < b' ') {
        return Err(WireError::Malformed);
    }
    Ok(text)
}

/// A command line a launch carries.
fn line<'a>(r: &mut Reader<'a>) -> Result<&'a [u8], WireError> {
    let line = r.bytes(LINE_MOST)?;
    if !carries(line) {
        return Err(WireError::Malformed);
    }
    Ok(line)
}

fn put_font<R: Room>(w: &mut Writer<R>, font: DesktopFont) {
    w.raw(&font.family.to_wire());
    w.u16(font.size.unwrap_or(0));
}

/// A desktop font: its family's key, and its size in sixteenths of a point,
/// nought for none of its own.
fn font(r: &mut Reader<'_>) -> Result<DesktopFont, WireError> {
    let mut key = [0; FONT_FAMILY_KEY_LEN];
    key.copy_from_slice(r.take(FONT_FAMILY_KEY_LEN)?);
    let family = FamilyKey::from_wire(key).map_err(|_| WireError::Malformed)?;
    let size = r.u16()?;
    Ok(DesktopFont {
        family,
        size: (size != 0).then_some(size),
    })
}

fn put_desktop_screen<R: Room>(w: &mut Writer<R>, screen: DesktopScreen) {
    w.u32(screen.width);
    w.u32(screen.height);
    w.u32(screen.bar);
    w.u32(screen.eig);
    let furniture = screen.furniture;
    for word in [
        furniture.title,
        furniture.vertical_bar,
        furniture.horizontal_bar,
        furniture.border,
    ] {
        w.u32(word);
    }
}

/// A desktop screen: its pixels across and down, each from one to
/// [`SCREEN_MOST`], those of them down its icon bar takes, fewer than all, its
/// eigen factor and its windows' furniture.
fn desktop_screen(r: &mut Reader<'_>) -> Result<DesktopScreen, WireError> {
    let (width, height, bar, eig) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    let sides = [r.u32()?, r.u32()?, r.u32()?, r.u32()?];
    let shown = |pixels: u32| (1..=SCREEN_MOST).contains(&pixels);
    if !shown(width)
        || !shown(height)
        || bar >= height
        || eig > DesktopScreen::EIG_MOST
        || sides.iter().any(|&side| side > Furniture::MOST)
    {
        return Err(WireError::Malformed);
    }
    let [title, vertical_bar, horizontal_bar, border] = sides;
    Ok(DesktopScreen {
        width,
        height,
        bar,
        eig,
        furniture: Furniture {
            title,
            vertical_bar,
            horizontal_bar,
            border,
        },
    })
}

fn pressure(r: &mut Reader<'_>) -> Result<PressureBand, WireError> {
    PressureBand::from_known_depth(r.u8()?).ok_or(WireError::Malformed)
}

fn put_begin<R: Room>(w: &mut Writer<R>, begin: &Begin<'_>) {
    w.u8(tag::BEGIN);
    for word in [begin.ram_pages, begin.memo_pages, begin.slot_bytes] {
        w.u32(word);
    }
    w.u64(begin.real_time);
    put_flag(w, begin.zone.is_some());
    if let Some(zone) = begin.zone {
        w.bytes(zone.store);
        w.bytes(zone.name.as_bytes());
    }
    w.u32(begin.keyboard);
    put_font(w, begin.font);
    put_desktop_screen(w, begin.screen);
    w.u8(begin.pressure.depth());
    w.u8(match begin.platform {
        Platform::Shared => tag::PLATFORM_SHARED,
        Platform::Bits32 => tag::PLATFORM_32BIT,
        Platform::Machine(Machine::Archimedes) => tag::ARCHIMEDES,
    });
    let (k0, k1) = begin.cache_key.words();
    w.u64(k0);
    w.u64(k1);
}

fn platform(r: &mut Reader<'_>) -> Result<Platform, WireError> {
    match r.u8()? {
        tag::PLATFORM_SHARED => Ok(Platform::Shared),
        tag::PLATFORM_32BIT => Ok(Platform::Bits32),
        tag::ARCHIMEDES => Ok(Platform::Machine(Machine::Archimedes)),
        _ => Err(WireError::Malformed),
    }
}

fn begin<'a>(r: &mut Reader<'a>) -> Result<Begin<'a>, WireError> {
    let (ram_pages, memo_pages, slot_bytes) = (r.u32()?, r.u32()?, r.u32()?);
    let real_time = r.u64()?;
    let zone = if flag(r)? {
        let store = r.bytes(ZONE_STORE_MOST)?;
        let name = core::str::from_utf8(r.bytes(ZONE_NAME_MAX)?)
            .ok()
            .filter(|name| is_zone_name(name))
            .ok_or(WireError::Malformed)?;
        Some(Zoned { store, name })
    } else {
        None
    };
    let keyboard = r.u32()?;
    let begin = Begin {
        ram_pages,
        memo_pages,
        slot_bytes,
        real_time,
        zone,
        keyboard,
        font: font(r)?,
        screen: desktop_screen(r)?,
        pressure: pressure(r)?,
        platform: platform(r)?,
        cache_key: HashSeed::from_words(r.u64()?, r.u64()?),
    };
    let whole_pages = slot_bytes != 0 && slot_bytes % PAGE_SIZE == 0;
    let ram_most = begin
        .platform
        .machine()
        .map_or(MOST_PAGES, |machine| u64::from(machine.ram_pages()));
    if u64::from(ram_pages) > ram_most
        || !(1..=MEMO_MOST).contains(&memo_pages)
        || !whole_pages
        || keyboard >= 0x80
    {
        return Err(WireError::Malformed);
    }
    Ok(begin)
}

impl Command<'_> {
    /// The command appended to `w`.
    pub fn encode<R: Room>(&self, w: &mut Writer<R>) {
        match *self {
            Self::Begin(ref begin) => put_begin(w, begin),
            Self::Run => w.u8(tag::RUN),
            Self::Hold => w.u8(tag::HOLD),
            Self::Input { context, event } => {
                w.u8(tag::INPUT);
                w.u32(context);
                put_event(w, event);
            }
            Self::Released { bytes } => {
                w.u8(tag::RELEASED);
                w.u32(bytes);
            }
            Self::Answer { serial, reply } => {
                w.u8(tag::ANSWER);
                w.u32(serial);
                w.bytes(reply);
            }
            Self::Unanswered { serial } => {
                w.u8(tag::UNANSWERED);
                w.u32(serial);
            }
            Self::Boot { serial } => {
                w.u8(tag::BOOT);
                w.u32(serial);
            }
            Self::Launch {
                serial,
                line,
                chosen,
                boots,
            } => {
                w.u8(tag::LAUNCH);
                w.u32(serial);
                put_flag(w, boots);
                put_choices(w, chosen);
                w.bytes(line);
            }
            Self::Quit { context } => {
                w.u8(tag::QUIT);
                w.u32(context);
            }
            Self::QuitTask { context } => {
                w.u8(tag::QUIT_TASK);
                w.u32(context);
            }
            Self::Pause { context, paused } => {
                w.u8(tag::PAUSE);
                w.u32(context);
                put_flag(w, paused);
            }
            Self::Pressure(band) => w.raw(&[tag::PRESSURE, band.depth()]),
            Self::Font(desktop) => {
                w.u8(tag::FONT);
                put_font(w, desktop);
            }
            Self::DesktopScreen(screen) => {
                w.u8(tag::DESKTOP_SCREEN);
                put_desktop_screen(w, screen);
            }
            Self::Speaker(speaker) => {
                w.u8(tag::SPEAKER);
                put_flag(w, speaker.is_some());
                if let Some(speaker) = speaker {
                    for word in [speaker.rate, speaker.target, speaker.queued] {
                        w.u32(word);
                    }
                    w.u64(speaker.received);
                }
            }
            Self::Debug(request) => {
                w.u8(tag::DEBUG);
                debug::put_request(w, request);
            }
            Self::Ask(asked) => put_asked(w, asked),
            Self::Menu(ref answered) => {
                w.u8(tag::MENU_ANSWERED);
                answered.put(w);
            }
        }
    }
}

fn put_asked<R: Room>(w: &mut Writer<R>, asked: Asked) {
    match asked {
        Asked::Open {
            window,
            visible,
            scroll,
            behind,
            serial,
        } => {
            w.u8(tag::OPEN_WINDOW);
            w.u32(window);
            for word in visible.into_iter().chain(scroll) {
                w.i32(word);
            }
            w.u32(behind);
            w.u32(serial);
        }
        Asked::Close { window } => {
            w.u8(tag::CLOSE_WINDOW);
            w.u32(window);
        }
        Asked::Scroll { window, x, y } => {
            w.u8(tag::SCROLL_WINDOW);
            w.u32(window);
            w.i32(x);
            w.i32(y);
        }
    }
}

fn speaker(r: &mut Reader<'_>) -> Result<Option<Speaker>, WireError> {
    if !flag(r)? {
        return Ok(None);
    }
    let speaker = Speaker {
        rate: r.u32()?,
        target: r.u32()?,
        queued: r.u32()?,
        received: r.u64()?,
    };
    if !(1..=SPEAKER_RATE_MOST).contains(&speaker.rate) || speaker.target > SPEAKER_TARGET_MOST {
        return Err(WireError::Malformed);
    }
    Ok(Some(speaker))
}

impl<'a> Command<'a> {
    /// The command `payload` is, whole.
    ///
    /// # Errors
    ///
    /// [`WireError`] for a payload that is not exactly one command within
    /// its bounds.
    pub fn decode(payload: &'a [u8]) -> Result<Self, WireError> {
        Reader::new(payload).whole(|r| {
            Ok(match r.u8()? {
                tag::BEGIN => Self::Begin(begin(r)?),
                tag::RUN => Self::Run,
                tag::HOLD => Self::Hold,
                tag::INPUT => Self::Input {
                    context: r.u32()?,
                    event: event(r)?,
                },
                tag::RELEASED => Self::Released { bytes: r.u32()? },
                tag::ANSWER => Self::Answer {
                    serial: r.u32()?,
                    reply: r.bytes(RELAY_MOST)?,
                },
                tag::UNANSWERED => Self::Unanswered { serial: r.u32()? },
                tag::BOOT => Self::Boot { serial: r.u32()? },
                tag::LAUNCH => Self::Launch {
                    serial: r.u32()?,
                    boots: flag(r)?,
                    chosen: choices(r)?,
                    line: line(r)?,
                },
                tag::QUIT => Self::Quit { context: r.u32()? },
                tag::QUIT_TASK => Self::QuitTask { context: r.u32()? },
                tag::PAUSE => Self::Pause {
                    context: r.u32()?,
                    paused: flag(r)?,
                },
                tag::PRESSURE => Self::Pressure(pressure(r)?),
                tag::FONT => Self::Font(font(r)?),
                tag::DESKTOP_SCREEN => Self::DesktopScreen(desktop_screen(r)?),
                tag::SPEAKER => Self::Speaker(speaker(r)?),
                tag::DEBUG => Self::Debug(debug::request(r)?),
                tag::OPEN_WINDOW => Self::Ask(Asked::Open {
                    window: r.u32()?,
                    visible: [r.i32()?, r.i32()?, r.i32()?, r.i32()?],
                    scroll: [r.i32()?, r.i32()?],
                    behind: r.u32()?,
                    serial: r.u32()?,
                }),
                tag::CLOSE_WINDOW => Self::Ask(Asked::Close { window: r.u32()? }),
                tag::SCROLL_WINDOW => {
                    let window = r.u32()?;
                    let (x, y) = (r.i32()?, r.i32()?);
                    if !(-2..=2).contains(&x) || !(-2..=2).contains(&y) {
                        return Err(WireError::Malformed);
                    }
                    Self::Ask(Asked::Scroll { window, x, y })
                }
                tag::MENU_ANSWERED => Self::Menu(MenuAnswered::read(r)?),
                _ => return Err(WireError::Malformed),
            })
        })
    }
}

fn put_side<R: Room>(w: &mut Writer<R>, side: Side) {
    w.u8(match side {
        Side::Files => tag::FILES,
        Side::Fonts => tag::FONTS,
        Side::Desktop => tag::DESKTOP,
    });
}

fn side(r: &mut Reader<'_>) -> Result<Side, WireError> {
    match r.u8()? {
        tag::FILES => Ok(Side::Files),
        tag::FONTS => Ok(Side::Fonts),
        tag::DESKTOP => Ok(Side::Desktop),
        _ => Err(WireError::Malformed),
    }
}

fn put_window_shown<R: Room>(w: &mut Writer<R>, shown: &WindowShown<'_>) {
    for word in shown
        .visible
        .into_iter()
        .chain(shown.scroll)
        .chain(shown.extent)
        .chain(shown.least)
    {
        w.i32(word);
    }
    w.u32(shown.furniture);
    put_flag(w, shown.bordered);
    w.bytes(shown.title);
    for word in shown.pixels {
        w.u32(word);
    }
    w.u32(shown.in_front);
    w.u32(shown.answered);
    w.bytes(shown.nested.bytes());
    put_flag(w, shown.caret.is_some());
    if let Some(caret) = shown.caret {
        for word in caret.at {
            w.i32(word);
        }
        w.u32(caret.ink);
    }
}

fn window_shown<'a>(r: &mut Reader<'a>) -> Result<WindowShown<'a>, WireError> {
    let (visible, scroll, extent) = (edges(r)?, coords(r)?, coords(r)?);
    let least = coords(r)?;
    let furniture = r.u32()?;
    let bordered = flag(r)?;
    let title = r.bytes(TITLE_MOST)?;
    let pixels = [r.u32()?, r.u32()?];
    if pixels
        .iter()
        .any(|&count| count == 0 || count > SCREEN_MOST)
    {
        return Err(WireError::Malformed);
    }
    Ok(WindowShown {
        visible,
        scroll,
        extent,
        least,
        furniture,
        bordered,
        title,
        pixels,
        in_front: r.u32()?,
        answered: r.u32()?,
        nested: Nested::of(r.bytes(NESTED_BYTES_MOST)?)?,
        caret: if flag(r)? {
            Some(Caret {
                at: coords(r)?,
                ink: colour(r)?,
            })
        } else {
            None
        },
    })
}

fn put_screen<R: Room>(w: &mut Writer<R>, screen: &Screen) {
    for word in [
        screen.width,
        screen.height,
        screen.x_eig,
        screen.y_eig,
        screen.border,
    ] {
        w.u32(word);
    }
    put_flag(w, screen.blanked);
}

fn screen(r: &mut Reader<'_>) -> Result<Screen, WireError> {
    let screen = Screen {
        width: r.u32()?,
        height: r.u32()?,
        x_eig: r.u32()?,
        y_eig: r.u32()?,
        border: colour(r)?,
        blanked: flag(r)?,
    };
    let sized = |side: u32| (1..=SCREEN_MOST).contains(&side);
    if !sized(screen.width)
        || !sized(screen.height)
        || screen.x_eig > EIG_MOST
        || screen.y_eig > EIG_MOST
    {
        return Err(WireError::Malformed);
    }
    Ok(screen)
}

fn put_cursor<R: Room>(w: &mut Writer<R>, cursor: Option<Cursor>) {
    put_flag(w, cursor.is_some());
    if let Some(c) = cursor {
        for word in [c.x, c.y, c.width, c.top, c.bottom] {
            w.u32(word);
        }
        w.u8(match c.flash {
            Flash::Steady => 0,
            Flash::Fast => 1,
            Flash::Slow => 2,
        });
    }
}

fn flash(r: &mut Reader<'_>) -> Result<Flash, WireError> {
    match r.u8()? {
        0 => Ok(Flash::Steady),
        1 => Ok(Flash::Fast),
        2 => Ok(Flash::Slow),
        _ => Err(WireError::Malformed),
    }
}

fn cursor(r: &mut Reader<'_>) -> Result<Option<Cursor>, WireError> {
    if !flag(r)? {
        return Ok(None);
    }
    let cursor = Cursor {
        x: r.u32()?,
        y: r.u32()?,
        width: r.u32()?,
        top: r.u32()?,
        bottom: r.u32()?,
        flash: flash(r)?,
    };
    let within = |at: u32| at < SCREEN_MOST;
    if !within(cursor.x)
        || !within(cursor.y)
        || !(1..=SCREEN_MOST).contains(&cursor.width)
        || cursor.top > cursor.bottom
        || !within(cursor.bottom)
    {
        return Err(WireError::Malformed);
    }
    Ok(Some(cursor))
}

fn put_shape<R: Room>(w: &mut Writer<R>, shape: Option<Shape<'_>>) {
    put_flag(w, shape.is_some());
    if let Some(s) = shape {
        w.u32(s.width);
        w.u32(s.height);
        w.raw(&[s.active.0, s.active.1]);
        for colour in s.colours {
            w.u32(colour);
        }
        w.bytes(s.pixels);
    }
}

fn shape<'a>(r: &mut Reader<'a>) -> Result<Option<Shape<'a>>, WireError> {
    if !flag(r)? {
        return Ok(None);
    }
    let (width, height) = (r.u32()?, r.u32()?);
    let active = (r.u8()?, r.u8()?);
    let colours = [colour(r)?, colour(r)?, colour(r)?];
    let most = (POINTER_WIDTH_MOST * POINTER_HEIGHT_MOST) as usize;
    let pixels = r.bytes(most)?;
    if !(1..=POINTER_WIDTH_MOST).contains(&width)
        || !(1..=POINTER_HEIGHT_MOST).contains(&height)
        || pixels.len() != (width * height) as usize
        || pixels.iter().any(|&pixel| pixel > POINTER_COLOURS)
    {
        return Err(WireError::Malformed);
    }
    Ok(Some(Shape {
        width,
        height,
        active,
        colours,
        pixels,
    }))
}

fn put_shared<R: Room>(w: &mut Writer<R>, shared: &Shared) {
    for word in [
        shared.system_heap,
        shared.rma,
        shared.sprites,
        shared.font_cache,
        shared.ram_disc,
        shared.made,
        shared.free,
    ] {
        w.u32(word);
    }
}

fn shared(r: &mut Reader<'_>) -> Result<Shared, WireError> {
    Ok(Shared {
        system_heap: r.u32()?,
        rma: r.u32()?,
        sprites: r.u32()?,
        font_cache: r.u32()?,
        ram_disc: r.u32()?,
        made: r.u32()?,
        free: r.u32()?,
    })
}

fn put_error<R: Room>(w: &mut Writer<R>, error: &Error<'_>) {
    w.u32(error.number);
    w.bytes(error.text);
}

fn error<'a>(r: &mut Reader<'a>) -> Result<Error<'a>, WireError> {
    let number = r.u32()?;
    let text = r.bytes(tairix_riscos_kernel::error::TEXT)?;
    if text.contains(&0) {
        return Err(WireError::Malformed);
    }
    Ok(Error { number, text })
}

fn put_ending<R: Room>(w: &mut Writer<R>, ending: &Ending<'_>) {
    match *ending {
        Ending::Exit { code } => {
            w.u8(tag::EXIT);
            w.u32(code);
        }
        Ending::Error(ref error) => {
            w.u8(tag::ERROR);
            put_error(w, error);
        }
        Ending::Fault => w.u8(tag::FAULT),
        Ending::Reset { hard } => {
            w.u8(tag::RESET);
            put_flag(w, hard);
        }
        Ending::Unmodelled(Unmodelled::System { register, write }) => {
            w.u8(tag::UNMODELLED);
            w.raw(&register);
            put_flag(w, write);
        }
        Ending::Unmodelled(Unmodelled::Access { address, write }) => {
            w.u8(tag::UNMODELLED_ACCESS);
            w.u32(address);
            put_flag(w, write);
        }
        Ending::Boundary { refusal, bits26 } => {
            w.u8(tag::BOUNDARY);
            w.u8(refusal.register.kind().index());
            w.u8(refusal.register.number());
            w.u32(refusal.address);
            put_flag(w, refusal.write);
            w.u8(match refusal.why {
                Why::NotModelled => tag::NOT_MODELLED,
                Why::RasterEffect => tag::RASTER_EFFECT,
                Why::NotMachineMode => tag::NOT_MACHINE_MODE,
                Why::DesktopPlaced => tag::DESKTOP_PLACED,
            });
            put_flag(w, bits26);
        }
        Ending::Quit => w.u8(tag::QUITTED),
    }
}

/// A refusal, its register one of its kind's.
fn refusal(r: &mut Reader<'_>) -> Result<Refusal, WireError> {
    let kind = Kind::from_index(r.u8()?).ok_or(WireError::Malformed)?;
    let register = Register::checked(kind, r.u8()?).ok_or(WireError::Malformed)?;
    let address = r.u32()?;
    let write = flag(r)?;
    let why = match r.u8()? {
        tag::NOT_MODELLED => Why::NotModelled,
        tag::RASTER_EFFECT => Why::RasterEffect,
        tag::NOT_MACHINE_MODE => Why::NotMachineMode,
        tag::DESKTOP_PLACED => Why::DesktopPlaced,
        _ => return Err(WireError::Malformed),
    };
    Ok(Refusal {
        register,
        address,
        write,
        why,
    })
}

fn ending<'a>(r: &mut Reader<'a>) -> Result<Ending<'a>, WireError> {
    Ok(match r.u8()? {
        tag::EXIT => Ending::Exit { code: r.u32()? },
        tag::ERROR => Ending::Error(error(r)?),
        tag::FAULT => Ending::Fault,
        tag::RESET => Ending::Reset { hard: flag(r)? },
        tag::UNMODELLED => {
            let mut register = [0; 4];
            register.copy_from_slice(r.take(4)?);
            Ending::Unmodelled(Unmodelled::System {
                register,
                write: flag(r)?,
            })
        }
        tag::UNMODELLED_ACCESS => Ending::Unmodelled(Unmodelled::Access {
            address: r.u32()?,
            write: flag(r)?,
        }),
        tag::BOUNDARY => Ending::Boundary {
            refusal: refusal(r)?,
            bits26: flag(r)?,
        },
        tag::QUITTED => Ending::Quit,
        _ => return Err(WireError::Malformed),
    })
}

impl Event<'_> {
    /// The event appended to `w`.
    pub fn encode<R: Room>(&self, w: &mut Writer<R>) {
        match *self {
            Self::Credit { context, applied } => {
                w.u8(tag::CREDIT);
                w.u32(context);
                w.u32(applied);
            }
            Self::Launched { .. }
            | Self::Started { .. }
            | Self::Refused { .. }
            | Self::BootFailed { .. }
            | Self::BootOmitted { .. }
            | Self::Ended { .. } => self.encode_launch(w),
            Self::Screen { .. }
            | Self::Damage { .. }
            | Self::Cursor { .. }
            | Self::Pointer { .. }
            | Self::PointerAt { .. }
            | Self::PointerSet { .. }
            | Self::Hourglass { .. }
            | Self::Unshown { .. }
            | Self::Titled { .. } => self.encode_shown(w),
            Self::Own {
                context,
                slot,
                screen,
            } => {
                w.u8(tag::OWN);
                for word in [context, slot, screen] {
                    w.u32(word);
                }
            }
            Self::Shared(ref shared) => {
                w.u8(tag::SHARED);
                put_shared(w, shared);
            }
            Self::Relay {
                serial,
                context,
                parked,
                side,
                request,
            } => {
                w.u8(tag::RELAY);
                w.u32(serial);
                w.u32(context);
                put_flag(w, parked);
                put_side(w, side);
                w.bytes(request);
            }
            Self::Sound { frames } => {
                w.u8(tag::SOUND);
                w.bytes(frames);
            }
            Self::Silent => w.u8(tag::SILENT),
            Self::Debug(ref said) => {
                w.u8(tag::DEBUG_SAID);
                debug::put_said(w, said);
            }
            Self::Window { .. }
            | Self::WindowGone { .. }
            | Self::WindowDamage { .. }
            | Self::Task { .. }
            | Self::BarIcon { .. }
            | Self::BarIconGone { .. }
            | Self::BarOrder(_)
            | Self::Menu { .. }
            | Self::MenuGone
            | Self::Drag(_)
            | Self::DragGone => self.encode_desktop(w),
        }
    }

    /// A launch's event appended to `w`: its context, what it started, why
    /// it did not, or how what it ran ended.
    fn encode_launch<R: Room>(&self, w: &mut Writer<R>) {
        match *self {
            Self::Launched { serial, context } => {
                w.u8(tag::LAUNCHED);
                w.u32(serial);
                w.u32(context);
            }
            Self::Started { context, line } => {
                w.u8(tag::STARTED);
                w.u32(context);
                w.bytes(line);
            }
            Self::Refused { serial, error } => {
                w.u8(tag::REFUSED);
                w.u32(serial);
                put_flag(w, error.is_some());
                if let Some(error) = error {
                    put_error(w, &error);
                }
            }
            Self::BootFailed {
                context,
                line,
                ref error,
            } => {
                w.u8(tag::BOOT_FAILED);
                w.u32(context);
                w.bytes(line);
                put_error(w, error);
            }
            Self::BootOmitted { context, count } => {
                w.u8(tag::BOOT_OMITTED);
                w.u32(context);
                w.u32(count);
            }
            Self::Ended { context, ending } => {
                w.u8(tag::ENDED);
                w.u32(context);
                put_ending(w, &ending);
            }
            _ => {}
        }
    }

    /// The desktop's event appended to `w`: a Wimp window shown, gone or
    /// drawn on, the icon bar, the menu, a drag, or a context's task.
    fn encode_desktop<R: Room>(&self, w: &mut Writer<R>) {
        match *self {
            Self::Window {
                context,
                window,
                ref shown,
            } => {
                w.u8(tag::WINDOW);
                w.u32(context);
                w.u32(window);
                put_window_shown(w, shown);
            }
            Self::WindowGone { window } => {
                w.u8(tag::WINDOW_GONE);
                w.u32(window);
            }
            Self::Task { context, name } => {
                w.u8(tag::TASK);
                w.u32(context);
                put_flag(w, name.is_some());
                if let Some(name) = name {
                    w.bytes(name);
                }
            }
            Self::WindowDamage {
                window,
                first,
                lines,
                offset,
            } => {
                w.u8(tag::WINDOW_DAMAGE);
                for word in [window, first, lines, offset] {
                    w.u32(word);
                }
            }
            Self::BarIcon {
                context,
                icon,
                ref shown,
            } => {
                w.u8(tag::BAR_ICON);
                w.u32(context);
                w.u32(icon);
                w.bytes(shown.label);
                w.u32(shown.size[0]);
                w.u32(shown.size[1]);
                w.raw(shown.pixels);
            }
            Self::BarIconGone { icon } => {
                w.u8(tag::BAR_ICON_GONE);
                w.u32(icon);
            }
            Self::BarOrder(order) => {
                w.u8(tag::BAR_ORDER);
                w.u32(u32::try_from(order.len()).unwrap_or(u32::MAX));
                w.raw(order.0);
            }
            Self::Menu { context, shown } => {
                w.u8(tag::MENU);
                w.u32(context);
                w.bytes(shown.bytes());
            }
            Self::MenuGone => w.u8(tag::MENU_GONE),
            Self::Drag(ref shown) => {
                w.u8(tag::DRAG);
                drag::put(w, shown);
            }
            Self::DragGone => w.u8(tag::DRAG_GONE),
            _ => {}
        }
    }

    /// A screen's event appended to `w`: its geometry, damage, cursor or
    /// pointer.
    fn encode_shown<R: Room>(&self, w: &mut Writer<R>) {
        match *self {
            Self::Screen { context, screen } => {
                w.u8(tag::SCREEN);
                w.u32(context);
                put_screen(w, &screen);
            }
            Self::Damage {
                context,
                first,
                lines,
                offset,
            } => {
                w.u8(tag::DAMAGE);
                for word in [context, first, lines, offset] {
                    w.u32(word);
                }
            }
            Self::Cursor { context, cursor } => {
                w.u8(tag::CURSOR);
                w.u32(context);
                put_cursor(w, cursor);
            }
            Self::Pointer { context, shape } => {
                w.u8(tag::POINTER);
                w.u32(context);
                put_shape(w, shape);
            }
            Self::PointerAt { context, x, y } => {
                w.u8(tag::POINTER_AT);
                w.u32(context);
                w.i32(x);
                w.i32(y);
            }
            Self::PointerSet { context } => {
                w.u8(tag::POINTER_SET);
                w.u32(context);
            }
            Self::Hourglass { context, shown } => {
                w.u8(tag::HOURGLASS);
                w.u32(context);
                put_flag(w, shown);
            }
            Self::Unshown { context } => {
                w.u8(tag::UNSHOWN);
                w.u32(context);
            }
            Self::Titled { context, title } => {
                w.u8(tag::TITLED);
                w.u32(context);
                w.bytes(title);
            }
            _ => {}
        }
    }
}

impl<'a> Event<'a> {
    /// The event `payload` is, whole.
    ///
    /// # Errors
    ///
    /// [`WireError`] for a payload that is not exactly one event within its
    /// bounds.
    pub fn decode(payload: &'a [u8]) -> Result<Self, WireError> {
        Reader::new(payload).whole(|r| {
            Ok(match r.u8()? {
                tag::CREDIT => Self::Credit {
                    context: r.u32()?,
                    applied: r.u32()?,
                },
                tag::LAUNCHED => Self::Launched {
                    serial: r.u32()?,
                    context: r.u32()?,
                },
                tag::STARTED => Self::Started {
                    context: r.u32()?,
                    line: line(r)?,
                },
                tag::REFUSED => {
                    let serial = r.u32()?;
                    let error = if flag(r)? { Some(error(r)?) } else { None };
                    Self::Refused { serial, error }
                }
                shown @ (tag::SCREEN
                | tag::DAMAGE
                | tag::CURSOR
                | tag::POINTER
                | tag::POINTER_AT
                | tag::POINTER_SET
                | tag::HOURGLASS
                | tag::UNSHOWN
                | tag::TITLED) => Self::decode_shown(r, shown)?,
                tag::OWN => Self::Own {
                    context: r.u32()?,
                    slot: r.u32()?,
                    screen: r.u32()?,
                },
                tag::SHARED => Self::Shared(shared(r)?),
                tag::RELAY => Self::Relay {
                    serial: r.u32()?,
                    context: r.u32()?,
                    parked: flag(r)?,
                    side: side(r)?,
                    request: r.bytes(RELAY_MOST)?,
                },
                tag::BOOT_FAILED => Self::BootFailed {
                    context: r.u32()?,
                    line: r.bytes(LINE_MOST)?,
                    error: error(r)?,
                },
                tag::BOOT_OMITTED => Self::BootOmitted {
                    context: r.u32()?,
                    count: r.u32()?,
                },
                tag::ENDED => Self::Ended {
                    context: r.u32()?,
                    ending: ending(r)?,
                },
                tag::SOUND => {
                    let frames = r.bytes(SOUND_MOST)?;
                    if frames.is_empty() || frames.len() % SOUND_FRAME != 0 {
                        return Err(WireError::Malformed);
                    }
                    Self::Sound { frames }
                }
                tag::SILENT => Self::Silent,
                tag::DEBUG_SAID => Self::Debug(debug::said(r)?),
                tag::WINDOW => Self::Window {
                    context: r.u32()?,
                    window: r.u32()?,
                    shown: window_shown(r)?,
                },
                tag::WINDOW_GONE => Self::WindowGone { window: r.u32()? },
                tag::TASK => {
                    let context = r.u32()?;
                    let name = if flag(r)? { Some(task_name(r)?) } else { None };
                    Self::Task { context, name }
                }
                tag::WINDOW_DAMAGE => {
                    let [window, first, lines, offset] = drawn_rows(r)?;
                    Self::WindowDamage {
                        window,
                        first,
                        lines,
                        offset,
                    }
                }
                tag::BAR_ICON => Self::BarIcon {
                    context: r.u32()?,
                    icon: r.u32()?,
                    shown: bar_icon_shown(r)?,
                },
                tag::BAR_ICON_GONE => Self::BarIconGone { icon: r.u32()? },
                tag::BAR_ORDER => Self::BarOrder(bar_order(r)?),
                tag::MENU => Self::Menu {
                    context: r.u32()?,
                    shown: MenuShown::of(r.bytes(menu::MENU_BYTES_MOST)?)?,
                },
                tag::MENU_GONE => Self::MenuGone,
                tag::DRAG => Self::Drag(drag::drag(r)?),
                tag::DRAG_GONE => Self::DragGone,
                _ => return Err(WireError::Malformed),
            })
        })
    }

    /// A screen's event of tag `shown`: its geometry, damage, cursor or
    /// pointer.
    fn decode_shown(r: &mut Reader<'a>, shown: u8) -> Result<Self, WireError> {
        Ok(match shown {
            tag::SCREEN => Self::Screen {
                context: r.u32()?,
                screen: screen(r)?,
            },
            tag::DAMAGE => {
                let [context, first, lines, offset] = drawn_rows(r)?;
                Self::Damage {
                    context,
                    first,
                    lines,
                    offset,
                }
            }
            tag::CURSOR => Self::Cursor {
                context: r.u32()?,
                cursor: cursor(r)?,
            },
            tag::POINTER => Self::Pointer {
                context: r.u32()?,
                shape: shape(r)?,
            },
            tag::POINTER_AT => Self::PointerAt {
                context: r.u32()?,
                x: r.i32()?,
                y: r.i32()?,
            },
            tag::POINTER_SET => Self::PointerSet { context: r.u32()? },
            tag::HOURGLASS => Self::Hourglass {
                context: r.u32()?,
                shown: flag(r)?,
            },
            tag::UNSHOWN => Self::Unshown { context: r.u32()? },
            tag::TITLED => Self::Titled {
                context: r.u32()?,
                title: printable(r, COMMAND_TITLE_MOST)?,
            },
            _ => return Err(WireError::Malformed),
        })
    }
}

/// Rows drawn on: what they are of, the first, how many, and where in the
/// share their pixels lie; none outside a screen's bounds.
fn drawn_rows(r: &mut Reader<'_>) -> Result<[u32; 4], WireError> {
    let rows = [r.u32()?, r.u32()?, r.u32()?, r.u32()?];
    let [_, first, lines, _] = rows;
    if lines == 0 || first.checked_add(lines).is_none_or(|end| end > SCREEN_MOST) {
        return Err(WireError::Malformed);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests;
