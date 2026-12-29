//! `TAIRiXBridge.app`: RISC OS programs on the TAIRiX desktop
//! (`plans/RISCOS-EMULATOR.md` §15.3). The parts here are host-tested;
//! `run.rs` joins them to the live windows, workers and sessions.
//!
//! - [`bar`]: a screen window's bar and its menu.
//! - [`begin`]: what a session is started with beside its memory.
//! - [`caret`]: the Wimp's caret as a window shows it.
//! - [`carried`]: a drag its guest began, as the desktop carries it.
//! - [`debugger`]: a session's debugger window.
//! - [`error_box`]: RISC OS error boxes as the desktop's alerts.
//! - [`events`]: the diagnostic records.
//! - [`frame`]: a Wimp window's frame on the desktop: its furniture, its
//!   scroll bars, and what a scroll asks of its task.
//! - [`guestbar`]: a session's icon-bar icons as the desktop's hosted slots.
//! - [`guestmenu`]: the guest's menu as the desktop's menu chain.
//! - [`kept`]: files handed over for a session before its HostFS worker
//!   started.
//! - [`launch`]: what a launch runs in its session.
//! - [`launches`]: a session's launches as the front end follows them.
//! - [`memory`]: how a session's memory is divided between its guest and
//!   its worker.
//! - [`nested`]: a window nested in another, its furniture drawn by the front
//!   end.
//! - [`offer`]: the offer to run a program again in machine mode.
//! - [`moved`]: what the user is told of a program moved there unasked.
//! - [`opening`]: what an open hands over, gathered into launches.
//! - [`pacing`]: how a session's sound is paced, and when its speaker's
//!   notices are watched.
//! - [`panes`]: which Wimp windows are panes, and of what.
//! - [`placing`]: where a Wimp window stands as the desktop places it.
//! - [`provenance`]: which session a launch runs in.
//! - [`screen`]: a context's screen as its window shows it.
//! - [`input`]: what a screen's window gives its context, and the desktop's
//!   windows its session.
//! - [`settings`]: the application's settings and the form editing them.
//! - [`slot`]: the application's icon-bar slot, which outlives its windows.
//! - [`stacking`]: a session's Wimp windows kept in one stacking order with
//!   the desktop.
//! - [`tasks`]: a session's window, the Task Manager's view of it.
//! - [`worker`]: the worker's half of a session.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

/// Every request the unit tests make, metered per thread, so a test can
/// refuse a call the room it asks for.
#[cfg(test)]
#[global_allocator]
static ALLOC: tairix_fuzzseed::meter::Metered = tairix_fuzzseed::meter::Metered;

/// The bundle's name, its manifest's: its store path and its processes carry
/// it, and its refusals are stated under it.
pub const APP_NAME: &str = "TAIRiXBridge";

pub mod asks;
pub mod bar;
pub mod begin;
pub mod caret;
pub mod carried;
pub mod debugger;
pub mod error_box;
pub mod events;
pub mod frame;
pub mod guestbar;
pub mod guestmenu;
pub mod input;
pub mod kept;
pub mod launch;
pub mod launches;
pub mod memory;
pub mod moved;
pub mod nested;
pub mod offer;
pub mod opening;
pub mod pacing;
pub mod panes;
pub mod picks;
pub mod placing;
pub mod provenance;
pub mod screen;
pub mod settings;
pub mod slot;
pub mod stacking;
pub mod tasks;
pub mod worker;

#[cfg(test)]
mod tests {
    #[test]
    fn the_bundle_s_name_is_its_manifest_s() {
        let named = include_str!("../AppInfo.toml")
            .lines()
            .find_map(|line| line.trim().strip_prefix("name = "));
        assert_eq!(
            named.map(|name| name.trim_matches('"')),
            Some(super::APP_NAME)
        );
    }
}
