//! `WinterSun`'s client shell: the window a player looks through, and the
//! frame they see in it.
#![no_std]
#![forbid(unsafe_code)]
// `Box::try_new`, so the images of a size are an answer where there is no memory for them
// and not an abort.
#![cfg_attr(feature = "gpu", feature(allocator_api))]
#![deny(missing_docs)]
#![deny(clippy::float_arithmetic)]

extern crate alloc;

#[cfg(feature = "settings")]
pub mod appbar;
pub mod budget;
pub mod camera;
pub mod cli;
pub mod digest;
pub mod error;
pub mod figures;
pub mod frame;
#[cfg(feature = "gpu")]
pub mod gpu;
#[cfg(feature = "settings")]
pub mod graphics;
pub mod input;
pub mod landfall;
pub mod light;
pub mod likeness;
pub mod mesh;
pub mod pacing;
pub mod presets;
pub mod quality;
pub mod raster;
#[cfg(feature = "gpu")]
pub mod record;
pub mod reference;
#[cfg(feature = "settings")]
pub mod settings;
pub mod shell;
pub mod terrain;
#[cfg(test)]
mod testing;
#[cfg(feature = "gpu")]
pub mod timing;
pub mod view;
