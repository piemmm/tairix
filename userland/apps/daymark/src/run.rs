//! The `daymark.app` bundle's `Run` entry point.
//!
//! What the demo shows, and how fast, is the host-tested library's (`tairix_daymark`); this
//! binary gives it a window a GPU draws, on one thread that serves the window and hands the
//! scene's making, and that of the images its frames are drawn in, to a worker.
//!
//! On the host it is an inert stub, so the workspace's builds and lints still cover the file.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![cfg_attr(freestanding, feature(allocator_api))]
#![deny(missing_docs)]

#[cfg(freestanding)]
extern crate alloc;

#[cfg(freestanding)]
#[path = "run/app.rs"]
mod app;

#[cfg(freestanding)]
#[path = "run/maker.rs"]
mod maker;

#[cfg(freestanding)]
#[path = "run/timed.rs"]
mod timed;

#[cfg(freestanding)]
mod program {
    use core::cell::Cell;

    use tairix_abi::window_ipc::WindowEvent;
    use tairix_abi::Errno;
    use tairix_daymark::cli::{self, Launch, USAGE};
    use tairix_window::app::{self, Wake};
    use tairix_window::{EventDrain, EventMailbox, EventSource, Parked};

    use crate::app::demonstrate;
    use crate::timed::time;

    /// The name the demo states its refusals under.
    pub(crate) const APP_NAME: &str = "daymark";

    /// The tokens its worker's answers arrive under, how far along the scene's making is,
    /// and its window's frames once filled.
    pub(crate) const MAKER_TOKEN: u64 = app::FIRST_APP_TOKEN;
    pub(crate) const ALONG_TOKEN: u64 = app::FIRST_APP_TOKEN + 1;
    pub(crate) const FILL_TOKEN: u64 = app::FIRST_APP_TOKEN + 2;

    /// Exit code for a command line outside the grammar.
    const EXIT_USAGE: i32 = 2;
    /// Exit code for a machine whose drivers serve no GPU, or none that draws the demo.
    pub(crate) const EXIT_NO_GPU: i32 = 85;
    /// Exit code for a scene that could not be made.
    pub(crate) const EXIT_NO_SCENE: i32 = 86;
    /// Exit code for a GPU that draws the demo no more.
    pub(crate) const EXIT_NOT_DRAWN: i32 = 87;
    /// Exit code for times that could not be printed.
    pub(crate) const EXIT_UNPRINTED: i32 = 88;

    /// What the loop waits on: its events, its workers, and the next frame it owes.
    pub(crate) struct Park<'a> {
        pub(crate) mailbox: EventMailbox,
        pub(crate) set: u64,
        pub(crate) signals: &'a Signals,
    }

    /// What the loop and its park tell each other.
    #[derive(Default)]
    pub(crate) struct Signals {
        /// When the next frame is due, or `None` where none is until something happens.
        pub(crate) due_ns: Cell<Option<u64>>,
        /// Woken for the worker's answers, for how far along it is, for a frame filled, for
        /// the desktop's scale or colours, and for how short of memory the machine is: each
        /// cleared as the loop takes it in.
        pub(crate) made: Cell<bool>,
        pub(crate) along: Cell<bool>,
        pub(crate) filled: Cell<bool>,
        pub(crate) desktop: Cell<bool>,
        pub(crate) memory: Cell<bool>,
    }

    impl EventDrain for Park<'_> {
        fn try_next(&mut self, event: &mut [u8; WindowEvent::WIRE_LEN]) -> Result<bool, Errno> {
            self.mailbox.try_next(event)
        }
    }

    impl EventSource for Park<'_> {
        fn park(&mut self) -> Result<Parked, Errno> {
            let Some(woken) = app::park_until_due(self.set, self.signals.due_ns.get())? else {
                return Ok(Parked::Interrupted);
            };
            let told = match woken {
                Wake::App(MAKER_TOKEN) => &self.signals.made,
                Wake::App(ALONG_TOKEN) => &self.signals.along,
                Wake::App(FILL_TOKEN) => &self.signals.filled,
                Wake::DesktopChanged => &self.signals.desktop,
                Wake::PressureChanged => {
                    tairix_font::trim_glyph_cache();
                    &self.signals.memory
                }
                _ => return Ok(Parked::Served),
            };
            told.set(true);
            Ok(Parked::Interrupted)
        }
    }

    /// The demo's whole life.
    ///
    /// Exit codes: `0` once it is asked to quit, has been timed, or has served its short
    /// help; `2` for a command line outside the grammar; and otherwise the reason it could
    /// not go on, stated on `stderr`.
    fn main() -> i32 {
        match tairix_rt::args().as_deref().map(cli::parse) {
            Some(Ok(Launch::Help)) => tairix_help::print_own_short_help(APP_NAME, Some(USAGE)),
            Some(Ok(Launch::Time)) => time(),
            Some(Ok(Launch::Journey)) => demonstrate(None),
            Some(Ok(Launch::Held(at))) => demonstrate(Some(at)),
            Some(Err(_)) | None => app::fail(APP_NAME, EXIT_USAGE, USAGE),
        }
    }

    tairix_rt::entry!(main);
}

#[cfg(not(freestanding))]
fn main() {}
