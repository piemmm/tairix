//! TAIRiX Bridge's VDU drivers (`plans/RISCOS-EMULATOR.md` §8): RISC OS
//! 5's screen modes and screen memory, the VDU stream, `OS_Plot`, colours
//! and palettes, the pointer, sprites, and the `ScreenModes`, `ColourTrans`,
//! `InverseTable`, `BlendTable`, `SpriteExtend`, `SpriteUtils` and
//! `Hourglass` modules, held to what genuine RISC OS 5.30 was recorded doing.
//!
//! - [`DRIVERS`]: the drivers, as the kernel reaches them.
//! - [`MODULES`]: the built-in modules this crate provides.
//! - [`desktop`]: what the Wimp reaches of a desktop of 256 colours or fewer:
//!   its pixels exchanged with a window's, and the Wimp's colours its palette
//!   where it has sixteen.
//! - [`display`]: what a front end shows of a screen.
//! - [`render`]: what a module drawing its own shapes and glyphs reaches:
//!   where output goes, pixels plotted and painted, logical colours set.
//! - [`corpus`]: the recorded screen programs and their answers.
//!
//! The drivers keep one screen's state, the session's, as a kernel
//! extension. What software reads in zero page — the colour blocks, the ECF
//! offsets and the changed box — is kept there, where it reads it.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod arc;
mod blendtable;
mod byte;
mod canvas;
mod changed;
mod colour;
mod colourtrans;
mod command;
pub mod corpus;
pub mod desktop;
pub mod display;
mod font;
mod frames;
pub mod hardware;
mod hline;
mod hourglass;
mod inverse;
mod inversetable;
mod mode;
mod modestring;
mod output;
mod palette;
mod plot;
mod pointer;
mod raster;
pub mod render;
mod saved;
mod screen;
mod screenmodes;
mod select;
mod sprite;
mod state;
mod stream;
mod swis;
mod teletext;
mod text;
mod vars;
mod word;

use tairix_riscos_kernel::module::{Builtin, VectorDefault};
use tairix_riscos_kernel::output::VduDrivers;

/// The VDU drivers, for the session's `Config::vdu`.
pub const DRIVERS: VduDrivers = VduDrivers {
    start: select::start,
    screen: select::start_screen,
    write: stream::write,
    queued: stream::queued,
    swi: Some(swis::perform),
    byte: Some(byte::reason),
    word: Some(word::reason),
    frames: frames::frames,
    latch: frames::latch,
    deadline: frames::deadline,
    next_frame: frames::next_frame,
    desktop: select::desktop,
    command_window: command::command_window,
    shown: command::shown,
    set_aside: command::set_aside,
    resumed: command::resumed,
    view_origin: command::view_origin,
    edit,
    monitor: select::monitor,
    set_monitor: select::set_monitor,
    origin,
    routines: &[
        hline::routine,
        screen::area_handler,
        sprite::system_area_handler,
    ],
    vectors: &[
        VectorDefault {
            vector: palette::PALETTE_V,
            code: palette::vector,
        },
        VectorDefault {
            vector: tairix_riscos_kernel::vectors::SPRITE,
            code: sprite::vector,
        },
    ],
};

/// The routines' places among [`VduDrivers::routines`].
mod routine {
    /// `HLineAddr`'s routine.
    pub(crate) const HLINE: u32 = 0;
    /// The screen area's handler.
    pub(crate) const SCREEN_AREA: u32 = 1;
    /// The system sprite area's handler.
    pub(crate) const SYSTEM_SPRITES: u32 = 2;
}

/// The built-in modules this crate provides, for the session's
/// `Config::modules`.
pub static MODULES: [&Builtin; 7] = [
    &screenmodes::SCREEN_MODES,
    &colourtrans::COLOUR_TRANS,
    &inversetable::INVERSE_TABLE,
    &blendtable::BLEND_TABLE,
    &sprite::extend::SPRITE_EXTEND,
    &sprite::utils::SPRITE_UTILS,
    &hourglass::HOURGLASS,
];

/// A copy-cursor editing key.
fn edit(
    os: &mut tairix_riscos_kernel::os::Os<'_>,
    key: u8,
) -> Result<Option<u8>, tairix_riscos_kernel::os::Fail> {
    state::with(os, |vdu, os| vdu.edit_key(os, key))
}

/// The graphics origin, in OS units from the screen's bottom left.
fn origin(os: &mut tairix_riscos_kernel::os::Os<'_>) -> (i32, i32) {
    state::read(os, |vdu, _| vdu.graphics.origin).unwrap_or((0, 0))
}
