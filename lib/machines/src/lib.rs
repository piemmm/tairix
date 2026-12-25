//! The machine library the emulators keep their machines in: the record of
//! every machine, the state each leaves behind, the library window that shows
//! them, how each stands, the suspends that hold a window open until its
//! machine is kept, the new-machine assistant, a card's menu, the view a
//! machine's window asks for and the
//! debugger window's frame (`plans/BEEB.md` §6, `plans/PCEMU.md` §3,
//! `plans/RISCOS-EMULATOR.md` §15.4).
//!
//! An application gives what is its own: a machine's fields beyond its
//! number and name, its blob names, its models and the bounds of its store.
//! With the `rt` feature, `store` carries out the library's blob work on a
//! worker, `window` puts the library window and its dialogs on the desktop,
//! and `paint` owes a window what each paint of it drew.
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod assistant;
pub mod debugger;
pub mod input;
pub mod keeping;
pub mod menu;
#[cfg(any(test, feature = "rt"))]
pub mod paint;
pub mod record;
pub mod shelf;
pub mod standing;
pub mod state;
#[cfg(all(freestanding, feature = "rt"))]
pub mod store;
pub mod title;
pub mod view;
#[cfg(all(freestanding, feature = "rt"))]
pub mod window;

pub use record::{Found, Kept, Landed, Library, LibraryError, Loaded, Record, Writes};
pub use standing::Standing;
