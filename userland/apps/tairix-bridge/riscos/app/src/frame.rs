//! A Wimp window's frame as the desktop draws it (`plans/RISCOS-EMULATOR.md`
//! §9.3): the furniture its flags give it, its scroll bars, and what a scroll
//! the user asks of one asks of its task, as RISC OS 5.30 asks it: a window
//! that scrolls itself is sent `Scroll_Request`, a line or a page either way;
//! any other is opened again scrolled an arrow's 32 OS units for a line and
//! its visible extent for a page, within its work area.

use tairix_abi::window_ipc::{
    ScrollAxis, ScrollBarPlace, ScrollBars, ScrollRequest, ScrollSpan, WindowFurniture,
};
use tairix_riscos_kernel::desktop::wimp::window::{
    CLOSE, HSCROLL, SCROLL_DEBOUNCED, SCROLL_REPEAT, TITLE, VSCROLL,
};

/// What of the desktop's frame a window of `furniture`, its flags' bits 24 to
/// 30, has: a close icon and a title bar where it has them. Minimising is the
/// desktop's to do to any window.
#[must_use]
pub const fn furniture(furniture: u32) -> WindowFurniture {
    WindowFurniture {
        closes: furniture & CLOSE != 0,
        minimizes: true,
        titled: furniture & TITLE != 0,
    }
}

/// How far a scroll bar's arrow scrolls a window that scrolls itself, in OS
/// units.
const ARROW_STEP: i32 = 32;

/// A Wimp window's scrolling as its task last opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrolling {
    /// Its work area's extent, in OS units: left, bottom, right and top.
    pub extent: [i32; 4],
    /// Its scroll offsets, in OS units.
    pub scroll: [i32; 2],
    /// Its furniture and how it scrolls, as a new-format window's flags name
    /// them.
    pub furniture: u32,
    /// The OS units a pixel is across.
    pub unit: i32,
}

/// What a scroll asks of a window's task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    /// `Scroll_Request`: `x` across and `y` up, a line (1) or a page (2)
    /// either way.
    Request {
        /// Rightwards.
        x: i32,
        /// Upwards.
        y: i32,
    },
    /// `Open_Window_Request`, scrolled to these offsets.
    Open([i32; 2]),
}

impl Scrolling {
    /// The bars its furniture gives it, beside its visible area as RISC OS
    /// draws them, in the desktop's pixels.
    #[must_use]
    pub fn bars(&self) -> ScrollBars {
        let unit = self.unit.max(1);
        let pixels = |os: i32| u64::try_from(os / unit).unwrap_or(0);
        let line = u32::try_from(ARROW_STEP / unit).unwrap_or(1).max(1);
        let span = |content: i32, from: i32| {
            let content = pixels(content);
            ScrollSpan {
                content,
                offset: pixels(from).min(content),
                line,
            }
        };
        let [x0, y0, x1, y1] = self.extent;
        let [sx, sy] = self.scroll;
        ScrollBars {
            place: ScrollBarPlace::Beside,
            vertical: (self.furniture & VSCROLL != 0).then(|| span(y1 - y0, y1 - sy)),
            horizontal: (self.furniture & HSCROLL != 0).then(|| span(x1 - x0, sx - x0)),
            repeats: self.furniture & SCROLL_DEBOUNCED == 0,
        }
    }

    /// What `request` of its bar along `axis` asks of its task, the window
    /// standing at `visible`.
    #[must_use]
    pub fn asked(&self, visible: [i32; 4], axis: ScrollAxis, request: ScrollRequest) -> Scroll {
        let step = match request {
            ScrollRequest::Line { forward } => Some((1, forward)),
            ScrollRequest::Page { forward } => Some((2, forward)),
            ScrollRequest::To(_) => None,
        };
        let itself = self.furniture & (SCROLL_REPEAT | SCROLL_DEBOUNCED) != 0;
        if let (true, Some((by, forward))) = (itself, step) {
            let along = if forward { by } else { -by };
            return match axis {
                ScrollAxis::Horizontal => Scroll::Request { x: along, y: 0 },
                ScrollAxis::Vertical => Scroll::Request { x: 0, y: -along },
            };
        }
        Scroll::Open(self.scrolled(visible, axis, request))
    }

    /// The offsets `request` along `axis` scrolls it to, kept within its
    /// work area.
    fn scrolled(&self, visible: [i32; 4], axis: ScrollAxis, request: ScrollRequest) -> [i32; 2] {
        let [x0, y0, x1, y1] = self.extent;
        let [left, bottom, right, top] = visible;
        let (across, down) = (right - left, top - bottom);
        let [sx, sy] = self.scroll;
        let towards = |forward: bool, by: i32| if forward { by } else { -by };
        let to = |offset: u64| {
            i32::try_from(offset)
                .unwrap_or(i32::MAX)
                .saturating_mul(self.unit.max(1))
        };
        match axis {
            ScrollAxis::Vertical => {
                let wanted = match request {
                    ScrollRequest::Line { forward } => {
                        sy.saturating_sub(towards(forward, ARROW_STEP))
                    }
                    ScrollRequest::Page { forward } => sy.saturating_sub(towards(forward, down)),
                    ScrollRequest::To(offset) => y1.saturating_sub(to(offset)),
                };
                [sx, wanted.max(y0.saturating_add(down)).min(y1)]
            }
            ScrollAxis::Horizontal => {
                let wanted = match request {
                    ScrollRequest::Line { forward } => {
                        sx.saturating_add(towards(forward, ARROW_STEP))
                    }
                    ScrollRequest::Page { forward } => sx.saturating_add(towards(forward, across)),
                    ScrollRequest::To(offset) => x0.saturating_add(to(offset)),
                };
                [wanted.min(x1.saturating_sub(across)).max(x0), sy]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Probe 154's window A: 1600 × 4000 OS units of work area, a visible
    /// area of 400 × 300, every furniture icon, at two OS units a pixel.
    const VISIBLE: [i32; 4] = [100, 300, 500, 600];

    fn window(scroll: [i32; 2], scrolls_itself: u32) -> Scrolling {
        Scrolling {
            extent: [0, -4000, 1600, 0],
            scroll,
            furniture: 0x7F00_0000 | scrolls_itself,
            unit: 2,
        }
    }

    #[test]
    fn its_close_icon_and_title_bar_are_the_desktop_s_close_and_title_band() {
        assert_eq!(furniture(0x7F00_0000), WindowFurniture::ALL);
        assert_eq!(
            furniture(0x7F00_0000 & !CLOSE & !TITLE),
            WindowFurniture {
                closes: false,
                minimizes: true,
                titled: false,
            }
        );
    }

    #[test]
    fn its_bars_span_its_work_area_in_pixels_from_where_it_is_scrolled() {
        let bars = window([32, -332], 0).bars();
        assert_eq!(
            bars.vertical,
            Some(ScrollSpan {
                content: 2000,
                offset: 166,
                line: 16,
            })
        );
        assert_eq!(
            bars.horizontal,
            Some(ScrollSpan {
                content: 800,
                offset: 16,
                line: 16,
            })
        );
        assert!(bars.repeats);
        assert!(
            !window([0, 0], SCROLL_DEBOUNCED).bars().repeats,
            "debounced"
        );
        let plain = Scrolling {
            furniture: 0,
            ..window([0, 0], 0)
        };
        assert_eq!(plain.bars().vertical.or(plain.bars().horizontal), None);
    }

    /// The offsets probe 154 saw genuine RISC OS 5.30 ask of window A: an
    /// arrow 32 OS units, a well its visible extent, either way.
    #[test]
    fn a_window_that_does_not_scroll_itself_is_opened_scrolled_as_risc_os_scrolls_it() {
        let at = |scroll, axis, request| window(scroll, 0).asked(VISIBLE, axis, request);
        let down = |forward| ScrollRequest::Line { forward };
        assert_eq!(
            at([0, 0], ScrollAxis::Vertical, down(true)),
            Scroll::Open([0, -32])
        );
        assert_eq!(
            at(
                [0, -64],
                ScrollAxis::Vertical,
                ScrollRequest::Page { forward: true }
            ),
            Scroll::Open([0, -364])
        );
        assert_eq!(
            at([0, -364], ScrollAxis::Vertical, down(false)),
            Scroll::Open([0, -332])
        );
        assert_eq!(
            at([0, -332], ScrollAxis::Horizontal, down(true)),
            Scroll::Open([32, -332])
        );
        assert_eq!(
            at([32, -332], ScrollAxis::Horizontal, down(false)),
            Scroll::Open([0, -332])
        );
        assert_eq!(
            at([0, 0], ScrollAxis::Vertical, ScrollRequest::To(150)),
            Scroll::Open([0, -300]),
            "a drag to a pixel offset"
        );
    }

    #[test]
    fn a_scroll_never_leaves_the_work_area() {
        let at = |scroll, axis, request| window(scroll, 0).asked(VISIBLE, axis, request);
        assert_eq!(
            at(
                [0, 0],
                ScrollAxis::Vertical,
                ScrollRequest::Line { forward: false }
            ),
            Scroll::Open([0, 0])
        );
        assert_eq!(
            at(
                [0, -3690],
                ScrollAxis::Vertical,
                ScrollRequest::Page { forward: true }
            ),
            Scroll::Open([0, -3700]),
            "its bottom shows at the visible area's"
        );
        assert_eq!(
            at(
                [1190, 0],
                ScrollAxis::Horizontal,
                ScrollRequest::Line { forward: true }
            ),
            Scroll::Open([1200, 0])
        );
        assert_eq!(
            at([0, 0], ScrollAxis::Horizontal, ScrollRequest::To(u64::MAX)),
            Scroll::Open([1200, 0])
        );
    }

    /// The directions probe 153 saw genuine RISC OS 5.30 send window B.
    #[test]
    fn a_window_that_scrolls_itself_is_asked_by_scroll_request() {
        for flags in [SCROLL_REPEAT, SCROLL_DEBOUNCED] {
            let at = |axis, request| window([0, 0], flags).asked(VISIBLE, axis, request);
            assert_eq!(
                at(ScrollAxis::Vertical, ScrollRequest::Line { forward: true }),
                Scroll::Request { x: 0, y: -1 },
                "the down arrow"
            );
            assert_eq!(
                at(ScrollAxis::Vertical, ScrollRequest::Page { forward: true }),
                Scroll::Request { x: 0, y: -2 }
            );
            assert_eq!(
                at(ScrollAxis::Vertical, ScrollRequest::Line { forward: false }),
                Scroll::Request { x: 0, y: 1 },
                "the up arrow"
            );
            assert_eq!(
                at(
                    ScrollAxis::Horizontal,
                    ScrollRequest::Line { forward: true }
                ),
                Scroll::Request { x: 1, y: 0 }
            );
            assert_eq!(
                at(
                    ScrollAxis::Horizontal,
                    ScrollRequest::Page { forward: true }
                ),
                Scroll::Request { x: 2, y: 0 }
            );
            assert_eq!(
                at(ScrollAxis::Vertical, ScrollRequest::To(10)),
                Scroll::Open([0, -20]),
                "a drag is an open even so"
            );
        }
    }
}
