//! Daymark: the desktop's default wallpaper brought to life, a lighthouse over a cove from
//! one evening to the next, drawn by a GPU while every core works out its sea.

#![no_std]
#![forbid(unsafe_code)]
// `Box::try_new`, so the images of a size are an answer where there is no memory for them
// and not an abort.
#![feature(allocator_api)]
#![deny(missing_docs)]
#![allow(
    clippy::float_arithmetic,
    reason = "a scene is worked out in reals, and nothing here is held to its bits"
)]

extern crate alloc;

pub mod asked;
mod cast;
pub mod cli;
mod crag;
mod far;
pub mod fitting;
mod frame;
pub mod gpu;
mod grade;
pub mod grain;
mod halved;
pub mod journey;
mod land;
mod lit;
mod mesh;
pub mod pace;
pub mod readout;
pub mod record;
pub mod scene;
mod sea;
pub mod shaders;
pub mod sky;
mod solid;
mod stars;
pub mod timing;
mod turf;
pub mod watch;

pub use frame::TALL;

use alloc::collections::TryReserveError;

use tairix_abi::window_ipc::WindowSizing;
use tairix_inline::CapacityError;

/// The demo's window: the size it opens at, in logical pixels, and those it may be given.
pub const OPENS: (u32, u32) = (1280, 720);
/// The same.
pub const SIZING: WindowSizing = WindowSizing::Resizable {
    min_width_px: 320,
    min_height_px: 180,
    max_width_px: 0,
    max_height_px: 0,
};

/// Why the scene cannot be shown.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Refused {
    /// There is no memory for it.
    Memory,
    /// It is asked for at a size it is not worked out at.
    Shape,
}

impl From<TryReserveError> for Refused {
    fn from(_: TryReserveError) -> Self {
        Self::Memory
    }
}

/// A shape of more parts than any of the scene's has.
impl<T> From<CapacityError<T>> for Refused {
    fn from(_: CapacityError<T>) -> Self {
        Self::Shape
    }
}

impl core::fmt::Display for Refused {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Memory => "there is no memory for the scene",
            Self::Shape => "the scene cannot be worked out at that size",
        })
    }
}
