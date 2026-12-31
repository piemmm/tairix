//! TAIRiX desktop **session glue** (`userland/gui/session`).
//!
//! The taskbar models the desktop's controls but, by design, owns no theme
//! registry, no filesystem reach, and no spawn capability: its buttons and
//! its program-library popup only *report* typed
//! [`TaskbarResponse`](tairix_taskbar::TaskbarResponse)s, leaving the actual
//! work to the session glue. This crate is that glue.
//!
//! [`DesktopSession`] owns the one shared [`ThemeRegistry`] and the
//! [`Taskbar`] model; [`DesktopSession::set_theme`] switches the registry
//! and re-themes the taskbar in place (its interactive home is the
//! Switchboard's System menu, `plans/NEW-TASKBAR.md` T13). Taskbar responses
//! flow to the embedder — which holds the window-manager, filesystem, and
//! process capabilities — as [`ShellOutcome::Taskbar`] values.
//!
//! # The program library
//!
//! The popup lists the resolved program-library catalog
//! (`plans/NEW-TASKBAR.md`): the [`library`] module's [`load_library`] reads
//! the machine store and the logged-in user's overlay through the
//! [`SessionFileReader`] seam, merges them with `tairix_proglib::merge`, and
//! reports any unusable store as a ready-to-print warning — the desktop
//! degrades to a calm empty library and says why, never guessing at a
//! half-parsed store. The embedder hands the merged catalog to the popup
//! with [`set_library_catalog`](tairix_taskbar::Taskbar::set_library_catalog)
//! and resolves its
//! [`LibraryLaunch`](tairix_taskbar::TaskbarResponse::LibraryLaunch)
//! responses back through the catalog to spawn the chosen bundle.
//!
//! # The icon bar
//!
//! The bar's middle is one slot per *running application*
//! (`plans/NEW-TASKBAR.md`): the [`apps`] module's [`AppBarService`] holds
//! every application's icon-bar declaration as the window engine attested
//! it, groups each live served window under the process that owns it, and
//! resolves the label, icon, and information-panel identity of each slot
//! from the **signed** `AppInfo` of the bundle the desktop launched that
//! process from — so an application cannot state an identity that is not
//! its own inside system-drawn chrome. A declaring application keeps its
//! slot for the life of its process; one that declared nothing but owns a
//! window gets a slot with no menu, so no window is unreachable. Hovering a
//! slot whose application owns more than one window opens the bar's window
//! picker, whose cells are each window's picture scaled to them
//! ([`Compositor::window_thumbnail`](tairix_wm::Compositor::window_thumbnail)).
//!
//! # Presenting the taskbar through the window manager
//!
//! [`TaskbarPresenter`] (the [`presenter`] module) is the session's glue to
//! the compositor: it paints the taskbar's bar — and, while open, its
//! program-library popup — with the taskbar's own
//! [`TaskbarRenderer`](tairix_taskbar::TaskbarRenderer) and presents each as a
//! window in the [`Compositor`](tairix_wm::Compositor), placed at its computed
//! origin and rounded through the compositor's single anti-aliased
//! rounded-corner path. Composing the taskbar and window
//! manager is the permitted `userland/gui/*` edge.
//!
//! # Fading the desktop in and out
//!
//! The login screen fades to black before it exits, so a session starts on a
//! dark screen. [`ScreenFade`] (the [`fade`] module) fades the desktop up
//! over it through the compositor's screen reveal, over the theme's own
//! session-fade span, and folds its next frame into the embedder's park —
//! settled, it asks for no wake at all. Logging out, stepping aside for
//! another account, and being resumed all run that same fade, so a session
//! dissolves into the black the login screen appears out of instead of
//! cutting to it. Reaching full strength is announced, once an arrival, as
//! [`DESKTOP_REVEALED`], the witness that the desktop is visible rather than
//! merely presented.
//!
//! # Routing live input to the taskbar and window manager
//!
//! A real input source produces one stream of pointer events, but the desktop
//! has two routers — the window manager's
//! [`InputRouter`](tairix_wm::InputRouter) and the taskbar's
//! [`TaskbarInput`](tairix_taskbar::TaskbarInput). [`SessionInputRouter`] (the
//! [`input`] module) is the glue that fans that one stream to the right one:
//! while the program-library popup is open it is modal and the whole stream
//! (presses, releases, scroll, keys) routes to the taskbar; otherwise the
//! taskbar claims a primary press over the bar — unless a window is stacked
//! over the bar there, which makes the press that window's — the window
//! manager handles everything else, motion is fanned to both so their
//! pointers stay in step,
//! and a release ends a window move-grab. Composing the
//! two GUI crates this way is the permitted `userland/gui/*` edge.
//!
//! # On-disk graphics assets
//!
//! The session also loads the desktop's SVG graphics assets from
//! `/System/Graphics`: the [`assets`] module's
//! [`SessionFileReader`] seam reads the bytes (a filesystem capability the
//! `no_std` `lib/cursor` / `lib/icon` crates must not hold),
//! and [`load_cursor_theme`] / [`DesktopSession::load_icons`]
//! assemble a [`CursorTheme`](tairix_cursor::CursorTheme) /
//! [`IconSet`](tairix_icon::IconSet), failing closed per kind to the built-in
//! artwork. The same seam feeds the program-library loader above — one
//! file-reading seam, one production implementation.
//!
//! # Where it sits
//!
//! As a `userland/gui/*` crate it composes the other GUI crates and `lib/*`
//! only: it owns the [`Taskbar`] and reads the shared
//! [`tairix_theme`] definition. Nothing outside `userland/gui/*` depends on
//! it — the desktop is an optional, one-way-dependent frontend.
//!
//! # Driving the desktop from a live input stream
//!
//! [`DesktopShell`] (the [`shell`] module) composes all of the above — the
//! session, the input router, the taskbar presenter, and the taskbar renderer
//! — into one event-driven frontend. It [`pump`](DesktopShell::pump)s the
//! pending pointer events from an injected [`InputSource`] seam (a real
//! device channel on a running system, an in-memory queue in tests), routes
//! each to the window manager or taskbar, applies the light/dark toggle
//! itself, re-presents the bar, and surfaces every other effect as a
//! [`ShellOutcome`] for the embedder (which holds the framebuffer, power, and
//! spawn capabilities) to act on. Which holder — the shell, the menu chain or
//! the lock — takes each event of a wake is [`SeatDrain`]'s (the [`drain`]
//! module).
//!
//! The live backing for that [`InputSource`] is [`DeviceInputSource`] (the
//! [`device`] module): it reads framed
//! [`PointerInput`](tairix_abi::input::PointerInput) records from an injected
//! [`PointerInputChannel`] (the kernel input channel) and decodes each into
//! the `lib/input` [`InputEvent`](tairix_wm::InputEvent) the shell routes,
//! failing closed on a malformed record. The
//! keyboard's live backing is its counterpart [`KeyboardInputSource`] (the
//! [`keyboard`] module): it decodes framed
//! [`KeyInput`](tairix_abi::input::KeyInput) records from an injected
//! [`KeyInputChannel`] into the same [`InputEvent`](tairix_wm::InputEvent)
//! stream, which the window manager delivers to the focused window.
//!
//! Both of those channels are, in turn, backed by the kernel seat registry:
//! [`SeatInputChannel`] (the [`seat`] module) drains each fixed-width input
//! record from the per-seat, owner-gated channel the kernel routed the
//! desktop's input to, through an injected [`SeatEventReader`] seam (the
//! seat-addressed [`POINTER_READ`](tairix_abi::SyscallNumber::POINTER_READ) /
//! [`KEYBOARD_READ`](tairix_abi::SyscallNumber::KEYBOARD_READ) syscalls on a
//! running system, an in-memory queue in tests). Only the task holding the
//! seat lease may drain — the kernel owner-gates every read — and the
//! channel implements both [`PointerInputChannel`] and [`KeyInputChannel`]
//! through one shared, fail-closed validation path: a drain of anything
//! other than exactly one whole record surfaces an error, so a truncated
//! read can never be decoded as a spurious event.
//!
//! # Window-owner responsiveness ("not responding")
//!
//! The session's app-ward window events go out as non-blocking mailbox
//! sends, so an app that stops draining its mailbox surfaces as refused
//! deliveries. [`HangTracker`] (the [`vigil`] module) folds those
//! per-delivery outcomes into per-owner verdicts — backpressure refusals
//! spanning [`UNRESPONSIVE_AFTER_NS`] flag the owner unresponsive, one
//! accepted delivery clears it — and the count feeds the taskbar's
//! Switchboard tray capsule (`plans/NEW-TASKBAR.md` T9/T10) so a wedged
//! app is visible without any fabricated heartbeat.
//!
//! # Window registry ↔ window stack
//!
//! The taskbar models the window registry its picker and Switchboard capsule
//! read, but owns no window manager, and the window manager owns no registry.
//! [`TaskBridge`] (the
//! [`tasks`] module) is the glue between them: it owns the correspondence
//! between compositor windows and registry entries, [`open`](TaskBridge::open)s
//! and [`close`](TaskBridge::close)s top-level windows, raises a chosen one
//! ([`raise`](TaskBridge::raise)), and mirrors a window-manager focus
//! change back into the bar's highlight ([`sync_focus`](TaskBridge::sync_focus)).
//! [`DesktopShell`] drives it: [`open_window`](DesktopShell::open_window) /
//! [`close_window`](DesktopShell::close_window) manage the lifecycle, and
//! [`pump`](DesktopShell::pump) keeps the bar and the window stack in step as
//! input arrives.
//!
//! [`ThemeRegistry`]: tairix_theme::ThemeRegistry
//! [`Taskbar`]: tairix_taskbar::Taskbar

#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

extern crate alloc;

pub mod about;
pub mod aids;
pub mod alert;
pub mod apps;
pub mod assets;
pub mod capture;
mod choice;
pub mod cli;
pub mod clipboard;
pub mod clock;
pub mod config;
pub mod confirm;
pub mod depart;
pub mod desktop;
pub mod device;
pub mod documents;
pub mod drag;
pub mod drain;
pub mod effects;
pub mod elevate;
pub mod fade;
pub mod frames;
pub mod held;
pub mod hold;
pub mod holdback;
pub mod idle;
pub mod input;
pub mod keep;
pub mod keyboard;
pub mod launch;
pub mod launcher;
pub mod layer;
pub mod lend;
pub mod library;
pub mod lock;
pub mod menu;
pub mod notify;
pub mod output;
pub mod pace;
pub mod picker;
pub mod pinboard;
pub mod presenter;
pub mod resolution;
pub mod riscos;
mod savepanel;
pub mod saver;
pub mod seat;
pub mod session;
pub mod settings;
pub mod shell;
mod shown;
pub mod sound;
pub mod switchboard;
pub mod switchuser;
pub mod systask;
pub mod tasks;
pub mod thumbs;
pub mod tip;
pub mod vigil;
pub mod wallpaper;
pub mod wifi;
pub mod wifijoin;
pub mod windows;

#[cfg(test)]
mod desktop_tests;
#[cfg(test)]
mod drain_tests;
#[cfg(test)]
mod holdback_tests;
#[cfg(test)]
mod menu_tests;
#[cfg(test)]
mod switchuser_tests;
#[cfg(test)]
mod tests;

pub use aids::{AidPolicy, PointerAids};
pub use apps::{
    picker_cells, prefetch_bar_icons, resolve_library_icons, AppBarBridge, AppBarService, AppGroup,
    ArtworkFileReader, BundleIndex, Declaration, SlotKey, APP_BAR_RELAYED, APP_BAR_SETTLED,
    APP_BAR_SETTLED_MESSAGE, APP_BAR_SLOT_SHOWN, APP_BAR_SLOT_SHOWN_MESSAGE, LIBRARY_SHOWN,
    LIBRARY_SHOWN_MESSAGE, MAX_BAR_APPS,
};
pub use assets::{load_cursor_theme, load_icon_set, SessionFileReader};
pub use cli::{parse, CliError, Command, USAGE};
pub use clock::{
    machine_zone_place, moves_machine_zone, read_machine_zone, CivilAdoption, HeldZones,
    SessionClock,
};
pub use config::{DATETIME_LABEL, FILES_LABEL, SETTINGS_LABEL, SWITCHBOARD_LABEL};
pub use confirm::{Answer, ConfirmPrompt};
pub use depart::{serve_park_ns, Departure};
pub use desktop::{
    AppearanceWork, BackdropWork, ChangeEffect, Desktop, DesktopAction, DesktopActivation,
    DesktopOutcome, GestureRefusal, LaunchDocument, PinboardChange, SettingsEdit, DESKTOP_MARGIN,
    PINBOARD_SETTLED, PINBOARD_SETTLED_MESSAGE,
};
pub use device::{DeviceInputSource, PointerInputChannel};
pub use drag::{
    DesktopCargo, DesktopDrop, DesktopEnd, DesktopItem, DesktopReport, DragEnd, DragPlace,
    DragStep, DragSurface, DropRefusal, FileOffer, FileReport, ItemsEnd, ItemsOffer, ItemsOfferEnd,
    ItemsReport, OfferEnd, OwedReport, PictureGrab, PlacedItem, SaveDrop, SaveEnd, SaveOffer,
    SaveReport, SavedDocument, SlotAnswer, WindowUnder,
};
pub use drain::{
    adopt_unlocks, drain_authorising, drain_away, drain_locked, Routed, Seat, SeatDrain,
    SeatRouter, SeatWake,
};
pub use elevate::{
    Answer as AuthoriseAnswer, Asker as AuthoriseAsker, AuthoriseDesk, AuthorisePrompt,
    Concluded as AuthoriseConcluded, Done as AuthoriseDone, ElevateAsk, Elevation, Elevator,
    Listing, PromptOutcome, Refusal as AuthoriseRefusal, Request as AuthoriseRequest,
    ELEVATE_PROMPT_SHOWN, ELEVATE_PROMPT_SHOWN_MESSAGE,
};
pub use fade::{
    fade_to_black, BackdropFade, Ground, ScreenFade, DESKTOP_REVEALED, DESKTOP_REVEALED_MESSAGE,
    DESKTOP_SESSION_RANGE_END, DESKTOP_SESSION_RANGE_START,
};
pub use frames::{FrameStatsPublisher, FrameStatsSink, MIN_FRAME_PUBLISH_INTERVAL_NS};
pub use holdback::{Delivery, Flushed, HoldBack, HOLD_BACK_CAPACITY};
pub use idle::{IdleAction, IdleClock, IdlePolicy};
pub use input::{SessionInputResponse, SessionInputRouter};
pub use keyboard::{KeyInputChannel, KeyRepeat, KeyboardInputSource, ModifierTap, TapKey};
pub use launch::{
    admitted_pid, hand_file_manager, launch_argv, launch_failure_report, open_entry, reap_launched,
    resolve_launch, DocumentAuthority, DocumentRelay, FileManagerFound, FileManagerHand,
    FileManagerKeeper, Handover, HeldTarget, Launch, LaunchHost, LaunchTable, LaunchTarget,
    LaunchedApp, APP_ATTACH,
};
pub use layer::{
    LayerDecision, LayerFeed, LayerState, LayerSurface, LAYER_FEEDS, LAYER_FEEDS_RESUMED_MESSAGE,
    LAYER_FEEDS_STOPPED_MESSAGE, LAYER_OPENED, LAYER_OPENED_MESSAGE, LAYER_REFUSED,
    LAYER_REFUSED_MESSAGE, LAYER_RETIRED, LAYER_RETIRED_MESSAGE,
};
pub use lend::{FrameCopy, FrameLender, LendingHost};
pub use library::{
    catalogued, is_installed, load_installed, load_library, InstalledPrograms, LoadedLibrary,
    Programs,
};
pub use lock::{LockOutcome, ScreenLock, UnlockAnswer, UnlockAsk};
pub use notify::{
    is_own_component, producer_of, NotifySources, NOTICES_LEFT, NOTICES_LEFT_MESSAGE,
};
pub use pace::FramePacer;
pub use picker::{
    picker_origin, OwnPick, PickAccess, PickAsk, PickEnd, PickId, PickSources, PickStep,
    PickerSlot, Requester, SessionPicker, Typing, PICKER_ORIGIN, PICKER_SHOWN,
    PICKER_SHOWN_MESSAGE, PICKER_TITLE, PICKER_TOOLBAR, PICKS_MAX, SAVE_TITLE,
};
pub use pinboard::PinboardCommand;
pub use presenter::TaskbarPresenter;
pub use resolution::{
    resolution_ask, ResizedRecord, ResolutionAsk, ResolutionPrompt, Trial, TrialEnd, TrialOutcome,
    DESKTOP_RESIZED, DESKTOP_RESIZED_MESSAGE, TRIAL_CONCLUDED, TRIAL_CONCLUDED_MESSAGE,
    TRIAL_SECONDS, TRIAL_SHOWN, TRIAL_SHOWN_MESSAGE,
};
pub use saver::{
    SaverContext, SaverEnd, SaverLaunch, SaverLauncher, SaverSetup, Screensaver, Waking,
    PREVIEW_STEADY_NS, SAVER_CATALOGUE_SHOWN, SAVER_CATALOGUE_SHOWN_MESSAGE, SAVER_DISMISSED,
    SAVER_DISMISSED_MESSAGE, SAVER_ENDED, SAVER_ENDED_MESSAGE, SAVER_REFUSED,
    SAVER_REFUSED_MESSAGE, SAVER_SHOWN, SAVER_SHOWN_MESSAGE,
};
pub use seat::{SeatEventReader, SeatInputChannel};
pub use session::DesktopSession;
pub use settings::{
    load_pinboard, publish_asked, serve_pinboard, AskedSettings, InputPolicy, LoadedPinboard,
    PinboardApplied, PinboardCall, PinboardRefusal, Publication, SoundCall, PINBOARD_UNATTESTED,
    PINBOARD_UNATTESTED_MESSAGE,
};
pub use shell::{
    DesktopShell, InputSource, ScreensaverPreview, ShellOutcome, Stopped, Timed,
    COMPONENT_REQUEST_REFUSED, COMPONENT_REQUEST_REFUSED_MESSAGE, DESKTOP_RESTYLED,
    DESKTOP_RESTYLED_MESSAGE, UNATTESTED_REQUEST_REFUSED, UNATTESTED_REQUEST_REFUSED_MESSAGE,
};
pub use switchboard::{
    deliver_pending_open, drop_is_noteworthy, encode_switchboard_reply, maybe_send_seat_report,
    open_tray, relay_power, serve_switchboard_request, FrameContent, FrameReportGate, MachineWatch,
    OwnerBundleGate, OwnerWindow, PresentedOwners, SwitchboardMailbox, SwitchboardOutcome,
    SwitchboardRefusal, SwitchboardServe, MIN_FRAME_REPORT_INTERVAL_NS, SWITCHBOARD_CALL_REFUSED,
};
pub use switchuser::{
    park_within, ResumeFailure, SeatDeparture, SeatReturn, SessionAuthority, SwitchRefusal,
    SwitchUser, WakeRefusal,
};
pub use systask::SET_TIME_PURPOSE;
pub use tasks::TaskBridge;
pub use thumbs::WindowThumbnails;
pub use vigil::{HangTracker, UNRESPONSIVE_AFTER_NS};
pub use wallpaper::{
    land_preview, preview_source, slide_positions, slide_source, Acquisition, Paper, Prepared,
    PreviewBudget, PreviewDone, PreviewJob, PreviewRequest, PreviewRun, PreviewTarget, SlideWant,
    WallpaperDesk, WallpaperJob, WallpaperService, WallpaperSource,
};
pub use windows::{
    chain_geometry, desktop_info, focus_reports, resize_drag_event, resolve_window_identities,
    seat_held, seat_menu_refusal, seat_modal, settled_size_event, size_state_name,
    tool_move_abandoned_event, tool_move_event, trusted_up, window_control_alternate_event,
    window_control_event, FrameOutcome, FrameShow, ScreensaverServe, SessionWindows,
    ShellWindowHost, SizedRecord, CONTENT_RELEASED, CONTENT_RELEASED_MESSAGE, FRAME_REFUSED,
    FRAME_REFUSED_MESSAGE, HAND_OVER_WITHHELD, HAND_OVER_WITHHELD_MESSAGE, MENU_SHOWN,
    MENU_SHOWN_MESSAGE, RAISE_REFUSED, RAISE_REFUSED_MESSAGE, REVEAL_REFUSED,
    REVEAL_REFUSED_MESSAGE, WINDOW_CLOSED, WINDOW_CLOSED_MESSAGE, WINDOW_RAISED,
    WINDOW_RAISED_MESSAGE, WINDOW_RETITLED, WINDOW_RETITLED_MESSAGE, WINDOW_SHOWN,
    WINDOW_SHOWN_MESSAGE, WINDOW_SIZED, WINDOW_SIZED_MESSAGE,
};
