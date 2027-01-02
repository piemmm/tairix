//! The window the game is looked at through: its title, and the sizes it opens at and may
//! be given.

use tairix_abi::window_ipc::WindowSizing;

use crate::budget::{BASELINE_HEIGHT, BASELINE_WIDTH};

/// The width the game's window opens at, in logical pixels: the resolution
/// the frame budget is stated for.
pub const OPEN_WIDTH: u32 = BASELINE_WIDTH;

/// The height the game's window opens at, in logical pixels.
pub const OPEN_HEIGHT: u32 = BASELINE_HEIGHT;

/// The game's window's title.
pub const TITLE: &str = "WinterSun";

/// The range a user may resize the game's window within: down to a client
/// that still shows a stretch of the world, and with no ceiling, since a
/// larger window simply shows more of it.
pub const SIZING: WindowSizing = WindowSizing::Resizable {
    min_width_px: 320,
    min_height_px: 240,
    max_width_px: 0,
    max_height_px: 0,
};
