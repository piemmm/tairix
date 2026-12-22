//! The desktop **Settings** application's host-tested model
//! (`plans/NEW-DESKTOP-SETTINGS.md`).
//!
//! This is the composition the `settings.app` bundle's `Run` binary drives.
//! It configures nothing itself: it holds no capability beyond the console
//! and its own window frame, and every change a pane will make is a request
//! to the process that already owns that domain. The whole surface is
//! generated from one closed registry table ([`CATEGORIES`]), so a
//! category cannot exist without a row and a row cannot exist without a pane.
//!
//! Every pixel is a shared [`tairix_controls`] control; this crate adds no
//! control implementation and no second theming or rasterisation path. What it
//! adds is the navigation — the strip, the search, the location trail, the
//! frame that sheds what a narrow window cannot seat — and the one renderer
//! for a pane that states how the machine actually stands rather than drawing
//! a control that would change nothing.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

mod accounts;
mod asks;
mod body;
mod civil;
mod effects;
mod facts;
mod files;
mod fileshare;
mod footer;
mod form;
mod frame;
mod machine;
mod network;
mod notices;
mod pi;
mod pictures;
mod registry;
mod renders;
mod round;
mod saver;
mod services;
pub use services::CLASS as SERVICES_CLASS;
mod sharing;
mod shell;
mod sound;
mod statement;
mod volumes;
mod wifi;
mod witness;

pub use accounts::{AccountFacts, Derived, OwnAccount, PasswordJob, Roster};
pub use asks::{notified, DesktopAnswer, DesktopAsk, DesktopAsks, MOST_OUTSTANDING};
pub use effects::{EffectFile, EffectsAsk, EffectsAsks, EffectsReading, EffectsTrip};
pub use facts::MachineFacts;
pub use fileshare::{Verification, Verified, VerifyJob};
pub use form::{Composition, Form, FormOutcome, Offered, Setting};
pub use frame::{
    resolve_frame, win_sizing, Actions, Overflow, ShellFrame, CONTENT_FLOOR, SIDEBAR_WIDTH,
    WINDOW_GROUND, WIN_HEIGHT, WIN_RESIZABLE, WIN_WIDTH,
};
pub use machine::{ConfigReads, Reask};
pub use network::{Addressing, NetworkFacts};
pub use pi::Cooling;
pub use pictures::{Chooser, PictureWanted, NONE_LABEL};
pub use registry::{
    strip_rows, Board, Category, CategoryRow, Group, Location, Pane, PaneBacking, PaneContent,
    PaneRow, StripRow, CATEGORIES,
};
pub use renders::Renders;
pub use round::Round;
pub use saver::{SaverEntry, SaverRow};
pub use shell::{Authorised, Shell, ShellOutcome};
pub use sound::SoundReading;
pub use volumes::{Readings, VolumeReading};
pub use wifi::WifiAsk;
pub use witness::{pane_name, SettledWitness, PANE_SETTLED, PANE_SETTLED_MESSAGE};

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod accounts_tests;
#[cfg(test)]
mod general_tests;
#[cfg(test)]
mod networking_tests;
#[cfg(test)]
mod registry_tests;
#[cfg(test)]
mod sharing_tests;
#[cfg(test)]
mod shell_tests;
#[cfg(test)]
mod volumes_tests;
