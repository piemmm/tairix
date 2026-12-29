//! A task of the drag probes' on their desktop, 640 pixels by 480: its window
//! and pointer, what it is given, and a drag as the desktop is told it.

use tairix_riscos_filing::session::Session;
use tairix_riscos_kernel::desktop::drag::DragLook;
use tairix_riscos_kernel::desktop::wimp::handle::NONE;
use tairix_riscos_kernel::desktop::wimp::reason;
use tairix_riscos_kernel::desktop::wimp::window::{NEW_FORMAT, TITLE};
use tairix_riscos_kernel::desktop::{Under, COORD_MOST};
use tairix_riscos_kernel::input::buttons::SELECT;
use tairix_riscos_kernel::input::InputEvent;
use tairix_riscos_kernel::swi::{os, wimp};

use super::{
    bar_session, input, open, poll, redraw, swi, Window, BLOCK, NOT_HERE, NULLS_MASKED, TASK,
};

pub type Spot = (i32, i32);

/// The probes' window, and where they had the pointer in it.
pub const WINDOW: [i32; 4] = [200, 200, 800, 700];
pub const AT: Spot = (400, 400);
/// The box and parent most of them dragged, and where that lets the pointer.
pub const BOX: [i32; 4] = [380, 390, 480, 450];
pub const PARENT: [i32; 4] = [200, 200, 800, 700];
pub const HELD: [i32; 4] = [220, 210, 721, 651];
/// Its flags: a title bar, and the user may move it.
pub const TITLED: u32 = NEW_FORMAT | TITLE | 1 << 1;
/// Its work area's button type, clicked.
pub const CLICK: u32 = 3;
pub const DRAG: u32 = 16;
pub const SINGLE: u32 = 256;
/// Where a test's drag block and window block lie.
pub const DRAGGED: u32 = 0x9100;
pub const DEFINITION: u32 = 0xA000;
/// `Wimp_DragBox`'s types.
pub const MOVE: u32 = 1;
pub const SIZE: u32 = 2;
pub const ACROSS: u32 = 3;
pub const DOWN: u32 = 4;
pub const FIXED: u32 = 5;
pub const PULLED: u32 = 6;
pub const POINT: u32 = 7;
pub const DRAWN: u32 = 8;
pub const DRAWN_PULLED: u32 = 9;
pub const DRAWN_ON: u32 = 10;
pub const DRAWN_PULLED_ON: u32 = 11;
pub const SCROLL: u32 = 12;
pub const TEXT: u32 = 13;

/// What a poll gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    Left(u32),
    Came(u32),
    Click(Spot, u32),
    Dragged([i32; 4]),
    /// `Open_Window_Request`: its visible area and its scroll offsets.
    Open([i32; 4], Spot),
    Key(u32),
    Caret,
    /// A message's action.
    Message(u32),
}

/// A task of the probes' on their desktop: its window, and the top left of
/// its visible area as its drag began.
pub struct Probe {
    pub s: Session,
    pub window: u32,
    pub corner: Spot,
}

impl Probe {
    pub fn new() -> Self {
        Self::of(WINDOW, TITLED, CLICK)
    }

    /// One whose window is at `visible` with `flags`, its work area of button
    /// type `kind`, the pointer over it.
    pub fn of(visible: [i32; 4], flags: u32, kind: u32) -> Self {
        let mut s = bar_session();
        let window = window(&mut s, visible, flags, kind);
        let mut probe = Self {
            s,
            window,
            corner: (visible[0], visible[3]),
        };
        probe.over(AT, 0);
        assert_eq!(probe.told(), [Told::Came(window)]);
        probe
    }

    /// Everything given before it would wait, its windows drawn and opened as
    /// asked.
    pub fn told(&mut self) -> Vec<Told> {
        let mut told = Vec::new();
        loop {
            let (reason, words) = match poll(&mut self.s, NULLS_MASKED) {
                Ok(given) => given,
                Err(NOT_HERE) => return told,
                Err(other) => panic!("polled: {other:#X}"),
            };
            let signed = words.map(u32::cast_signed);
            told.push(match reason {
                reason::REDRAW_WINDOW_REQUEST => {
                    redraw(&mut self.s, words[0]);
                    continue;
                }
                reason::OPEN_WINDOW_REQUEST => {
                    swi(&mut self.s, wimp::OPEN_WINDOW, &[0, BLOCK]).expect("opened");
                    let [_, x0, y0, x1, y1, sx, sy, _] = signed;
                    Told::Open([x0, y0, x1, y1], (sx, sy))
                }
                reason::POINTER_LEAVING => Told::Left(words[0]),
                reason::POINTER_ENTERING => Told::Came(words[0]),
                reason::MOUSE_CLICK => Told::Click((signed[0], signed[1]), words[2]),
                reason::USER_DRAG_BOX => {
                    Told::Dragged([signed[0], signed[1], signed[2], signed[3]])
                }
                reason::KEY_PRESSED => Told::Key(words[6]),
                reason::GAIN_CARET => Told::Caret,
                reason::USER_MESSAGE => Told::Message(words[4]),
                other => panic!("event {other}: {words:?}"),
            });
        }
    }

    /// The visible area of window `handle`.
    pub fn visible(&mut self, handle: u32) -> [i32; 4] {
        self.s.kernel.os().write_word(BLOCK, handle).expect("it");
        swi(&mut self.s, wimp::GET_WINDOW_STATE, &[0, BLOCK]).expect("its state");
        let mut words = [0; 5];
        let mut os = self.s.kernel.os();
        os.read_words(BLOCK, &mut words).expect("its state");
        [words[1], words[2], words[3], words[4]].map(u32::cast_signed)
    }

    /// The pointer at `at` over its window, `buttons` held.
    pub fn over(&mut self, at: Spot, buttons: u32) {
        let window = self.window;
        self.over_window(window, at, buttons);
    }

    pub fn over_window(&mut self, window: u32, at: Spot, buttons: u32) {
        let [x0, _, _, y1] = self.visible(window);
        let (x, y) = pixel(at, (x0, y1));
        input(
            &mut self.s,
            InputEvent::Over {
                window,
                x,
                y,
                buttons,
            },
        );
    }

    /// The pointer of its drag at `at`, over its window where that shows
    /// there, `buttons` held.
    pub fn drags(&mut self, at: Spot, buttons: u32) {
        let window = self.window;
        let [x0, y0, x1, y1] = self.visible(window);
        let over = if at.0 >= x0 && at.0 < x1 && at.1 >= y0 && at.1 < y1 {
            Under::Window(window)
        } else {
            Under::Nothing
        };
        self.drags_over(at, over, buttons);
    }

    pub fn drags_over(&mut self, at: Spot, over: Under, buttons: u32) {
        let (x, y) = pixel(at, self.corner);
        input(
            &mut self.s,
            InputEvent::Dragged {
                x,
                y,
                over,
                buttons,
            },
        );
    }

    /// Select pressed at [`AT`], and what that gave taken.
    pub fn press(&mut self) -> Vec<Told> {
        self.over(AT, SELECT);
        self.told()
    }

    /// `Wimp_DragBox` type `kind` of `rect` within `parent`, of its window.
    pub fn drag(&mut self, kind: u32, rect: [i32; 4], parent: [i32; 4]) {
        let window = self.window;
        let [x0, _, _, y1] = self.visible(window);
        self.corner = (x0, y1);
        self.asks(&block(window, kind, rect, parent), None)
            .expect("begun");
    }

    /// `Wimp_DragBox` of `words`, with `flags` where there are any.
    pub fn asks(&mut self, words: &[u32], flags: Option<u32>) -> Result<(), u32> {
        self.s
            .kernel
            .os()
            .write_words(DRAGGED, words)
            .expect("the block");
        let low = flags.map_or([0, DRAGGED, 0, 0], |flags| [0, DRAGGED, TASK, flags]);
        swi(&mut self.s, wimp::DRAG_BOX, &low)
            .map(drop)
            .map_err(|(number, _)| number)
    }

    pub fn cancel(&mut self) {
        swi(&mut self.s, wimp::DRAG_BOX, &[0, u32::MAX]).expect("cancelled");
    }

    /// Its window opened again, `change` made of its visible area and scroll
    /// offsets.
    pub fn reopened(&mut self, change: impl FnOnce(&mut [i32; 6])) {
        let window = self.window;
        self.visible(window);
        let mut words = [0; 6];
        let mut os = self.s.kernel.os();
        os.read_words(BLOCK + 4, &mut words).expect("its state");
        let mut placed = words.map(u32::cast_signed);
        change(&mut placed);
        os.write_words(BLOCK + 4, &placed.map(i32::cast_unsigned))
            .expect("the block");
        swi(&mut self.s, wimp::OPEN_WINDOW, &[0, BLOCK]).expect("opened");
    }

    /// Where `OS_Mouse` has the pointer, and its buttons.
    pub fn mouse(&mut self) -> (Spot, u32) {
        let regs = swi(&mut self.s, os::MOUSE, &[]).expect("read");
        (
            (regs.r[0].cast_signed(), regs.r[1].cast_signed()),
            regs.r[2],
        )
    }

    /// `Wimp_GetPointerInfo`: where it is, its buttons, and what it is over.
    pub fn info(&mut self) -> (Spot, u32, u32, u32) {
        swi(&mut self.s, wimp::GET_POINTER_INFO, &[0, BLOCK]).expect("read");
        let mut words = [0; 5];
        let mut os = self.s.kernel.os();
        os.read_words(BLOCK, &mut words).expect("read");
        let at = (words[0].cast_signed(), words[1].cast_signed());
        (at, words[2], words[3], words[4])
    }

    /// The picture the desktop is told a drag shows as: its pixels across and
    /// down, and each, `&AARRGGBB`; none for any other look.
    pub fn picture(&mut self) -> Option<([u32; 2], Vec<u32>)> {
        let mut os = self.s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Wimp's");
        let mut picture = None;
        (desktop.drag)(&mut os, &mut |view| {
            if let DragLook::Picture { size, pixels } = view.look {
                let (words, rest) = pixels.as_chunks::<4>();
                assert!(rest.is_empty(), "whole words");
                let words = words.iter().map(|&word| u32::from_le_bytes(word));
                picture = Some((size, words.collect()));
            }
        });
        picture
    }

    /// What the desktop is told of a drag: what its bounds let the pointer
    /// reach on the screen, its box's corners there, whether it is pulled out
    /// and its look; none for no drag.
    pub fn shown(&mut self) -> Option<Shown> {
        let (x0, y1) = self.corner;
        let mut os = self.s.kernel.os();
        let desktop = os.wimp_desktop().expect("the Wimp's");
        let mut shown = None;
        (desktop.drag)(&mut os, &mut |view| {
            assert_eq!(view.window, self.window, "the window pressed");
            let on = |[x, y]: [i32; 2]| (x0 + 2 * x, y1 - 2 * y);
            let [left, top, right, bottom] = view.bounds;
            let (low, high) = (on([left, bottom + 1]), on([right + 1, top]));
            let corners = view.corners.map(on);
            shown = Some(Shown {
                bounds: (left > -COORD_MOST).then_some([low.0, low.1, high.0 - 1, high.1 - 1]),
                corners,
                pulled: view.pulled,
                look: match view.look {
                    DragLook::Unseen => Look::Unseen,
                    DragLook::Band { within: None } => Look::Band,
                    DragLook::Band {
                        within: Some([left, top, right, bottom]),
                    } => {
                        let (low, high) = (on([left, bottom + 1]), on([right + 1, top]));
                        Look::BandWithin([low.0, low.1, high.0, high.1])
                    }
                    DragLook::Picture { size, .. } => Look::Picture(size),
                },
            });
        });
        shown
    }
}

/// Where a program assembled in a test leaves its routines' addresses.
pub const NOTED: u32 = 0x9F00;

/// A drag as the desktop is told it, on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    pub bounds: Option<[i32; 4]>,
    /// Its box's corners as the pixels' edges they lie on.
    pub corners: [Spot; 2],
    pub pulled: bool,
    pub look: Look,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Unseen,
    Band,
    BandWithin([i32; 4]),
    Picture([u32; 2]),
}

/// The pixel `at` lies in, right and down of `corner`.
pub const fn pixel(at: Spot, corner: Spot) -> (i32, i32) {
    ((at.0 - corner.0) >> 1, (corner.1 - 1 - at.1) >> 1)
}

/// A drag block of the first ten words.
pub fn block(window: u32, kind: u32, rect: [i32; 4], parent: [i32; 4]) -> Vec<u32> {
    let mut words = vec![window, kind];
    words.extend(rect.iter().chain(&parent).map(|edge| edge.cast_unsigned()));
    words
}

/// A window open at `visible` in front of every other, with `flags`, its work
/// area 1000 each way, white, and of button type `kind`.
pub fn window(s: &mut Session, visible: [i32; 4], flags: u32, kind: u32) -> u32 {
    let made = Window {
        visible,
        extent: [0, -1000, 1000, 0],
        flags,
        kind,
        ground: 0,
    };
    let handle = made.create(s);
    open(s, handle, visible, NONE);
    handle
}
