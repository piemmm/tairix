//! The window-channel protocol engine (`plans/APPWIN.md` AW2).
//!
//! One crate hosts **both halves** of the `WINDOW_ENDPOINT` protocol
//! over injected seams, so the semantics — what a request means, what is
//! validated, what is refused — have exactly one definition:
//!
//! * [`server::WindowServer`] — the engine the desktop session composes:
//!   decode → caller attestation ([`server::CallerIdentity`]) →
//!   owner/bounds validation → the [`server::WindowHost`] compositor
//!   bridge, plus [`deliver_event`](server::WindowServer::deliver_event)
//!   for the session's app-ward input routing.
//! * [`client::WindowClient`] / [`client::WindowEvents`] — the app-side
//!   half over a [`client::WindowTransport`] and the mailbox seam
//!   ([`client::EventDrain`], plus [`client::EventSource`] where the source
//!   parks), so an app creates, presents, closes, and reads events without
//!   ever polling, plus
//!   [`pointer_input_events`], [`scroll_input_events`],
//!   [`pinch_input_events`] and [`key_input_event`] — the one translation
//!   from a delivered wire pointer, wheel, pinch or key event into the input
//!   vocabulary the shared controls consume, so no app carries a private
//!   copy of it.
//!
//! * [`document`] — a window's document file: the save in flight, the saves
//!   chained behind it, and the file chooser open for it, sequenced apart
//!   from the syscalls that carry them out, for every application that saves
//!   what it edits.
//!
//! * [`menu`] — an application's own menu built a row at a time, a row the
//!   bounded menu cannot hold left out rather than the whole menu.
//!
//! * [`standing`] — how a window stands with the desktop: the size state it was answered
//!   with, its extent, and whether anybody can see it.
//!
//! * [`docapp`] — a document application: a window per document in one
//!   process on the icon bar. The contract its engine is driven through is
//!   host-tested here; the host that drives it — the windows, their saves and
//!   choosers, the save queue, the exit that sees every save out — builds on
//!   the `app` shell, so it too compiles only on the bare-metal targets.
//!
//! * `app` — the app-side *shell* the windowed `Run` binaries share: the
//!   `ipc_call` transport, the bound event mailbox and its wait-set (with the
//!   machine's memory-pressure band on it), the desktop query, one window's
//!   pane (its id, region, and layout, with the present/resize pair whose
//!   fail-closed ordering leaves the old geometry standing when a resize is
//!   refused), and the single-window pairing of a pane with the retained
//!   surface it is painted from. It links the production pressure seam, which
//!   exists only on the bare-metal targets, so it compiles only there — and is
//!   named here in prose rather than linked, because on a host documentation
//!   build there is no such item to link to.
//!
//! The wire format itself lives in `tairix_abi::window_ipc`; this crate
//! adds the behaviour. Window frames travel through one `shm_grant`ed
//! region mapped once at create time — presents carry a frame index and
//! a damage rectangle, never pixels — and every window is keyed to the
//! kernel-attested `ProcId` of the task that created it, so one app can
//! never touch another's window.

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

#[cfg(all(freestanding, feature = "rt"))]
pub mod app;
pub mod appbar;
pub mod client;
pub mod clipboard;
pub mod desktop;
pub mod docapp;
pub mod document;
#[cfg(feature = "rt")]
pub mod frames;
#[cfg(all(feature = "gpu", any(test, freestanding)))]
pub mod gpu;
#[cfg(feature = "rt")]
pub mod mailbox;
pub mod menu;
pub mod notices;
pub mod park;
pub mod server;
pub mod standing;
#[cfg(all(feature = "gpu", any(test, freestanding)))]
pub mod swapchain;

pub use appbar::{
    declaration, declaration_of, declare_app_bar, info_and_quit, is_quit, AppBarRefused,
    DESKTOP_ROLE_SWITCH, QUIT_LABEL, QUIT_ROW,
};
pub use client::{
    pinch_input_events, pointer_input_events, pointer_point, present_damage_list,
    scroll_input_events, Answer, DeclaredTip, Dropped, EventDrain, EventError, EventSource,
    OfferedMedia, OfferedPath, Owed, Parked, PayloadRegion, Picked, PostedRequest, PresentState,
    Refused, Repaint, Target, WindowClient, WindowEvents, WindowTransport, EVENT_MAILBOX_CAPACITY,
};
pub use desktop::Desktop;
#[cfg(feature = "rt")]
pub use frames::WindowFrames;
#[cfg(feature = "rt")]
pub use mailbox::EventMailbox;
pub use server::{
    client_frame_budget_bytes, Activation, AlertOpen, AttachedSpec, AuthoriseFor, CallerIdentity,
    ClientRegion, CursorSetName, DialogSpec, DragConclusion, DragReport, EventSink, FrameHost,
    FramesAsked, HandOverDesk, HostedAsk, LayerSpec, OpenEntry, PickedFile, PlacedFile, Placement,
    PopupSpec, PreviewSize, ReleasedFrames, Served, ToolSpec, TransientSpec, UnderDrag,
    WallpaperName, WindowHost, WindowServer, WindowSizing, CLIENT_WINDOWS_MAX, WINDOW_REPLY_MAX,
};
pub use tairix_display::winframe::damage_in;
pub use tairix_input::wire::{held_modifiers, key_input_event};

#[cfg(test)]
mod tests;
