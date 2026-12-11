//! The `widgets.app` bundle's `Run` entry point: the windowed Reactive Alloy
//! widget gallery (`plans/GUI-CONTROLS-DESIGN.md`).
//!
//! Everything with behaviour worth testing lives in the host-tested gallery
//! model (`tairix_widgets`); this binary only composes it over the live window
//! channel, exactly as `userland/apps/files` composes `lib/browse`:
//!
//! * one `shm_create`d frame region granted to the reserved window endpoint
//!   (the zero-copy surface the session maps once at create);
//! * one `port_bind`-bound event mailbox the app **parks** on through its
//!   wait-set — never a poll loop. Every received event carries its sender's
//!   kernel-attested origin, and the app accepts only events from the session
//!   identity the create reply named, so no other process can feed it forged
//!   input (fail closed);
//! * the `WindowClient` calls (create / present / close) and the
//!   `WindowEvents` typed wait over the parked source.
//!
//! Delivered pointer and key events are mapped onto the shared desktop input
//! vocabulary and routed into the gallery, which draws the tab strip and the
//! selected family's panel of demo widgets and reflects each control's own
//! action back into it. A `CloseRequested` from the desktop closes the
//! window and leaves the gallery on the icon bar, where a click on its slot
//! opens the next one and *Quit* ends the program; every bring-up refusal
//! exits fail-loud with a reserved code and a stated reason on `stderr`.
//!
//! On the host it is an inert stub so `cargo build --workspace`, clippy, and
//! fmt still cover the file.

#![cfg_attr(freestanding, no_std)]
#![cfg_attr(freestanding, no_main)]
#![deny(missing_docs)]

// --- Pure-Rust program --------------------------------------------------
#[cfg(freestanding)]
mod program {
    use core::cell::Cell;

    use tairix_abi::driver::display::{DamageRect, DisplayMode};
    use tairix_abi::input::KeyInput;
    use tairix_abi::latency::DEFAULT_FRAME_BUDGET_NS;
    use tairix_abi::window_ipc::{AppBarClick, WindowEvent, WindowSizing};
    use tairix_abi::Errno;
    use tairix_controls::Keystroke;
    use tairix_font::BitmapFont;
    use tairix_geometry::{Rect, Region, Scale};
    use tairix_input::InputEvent;
    use tairix_theme::{TextRole, Theme, ThemeRegistry};
    use tairix_widgets::Gallery;
    use tairix_window::app::{self, AppWindow, Wake, EXIT_CHANNEL_LOST};
    use tairix_window::{
        key_input_event, pointer_input_events, pointer_point, present_damage, scroll_input_events,
        Desktop, EventDrain, EventError, EventMailbox, EventSource, Parked, Repaint, WindowClient,
        WindowEvents,
    };

    /// The gallery window's logical width in physical pixels.
    const WIN_WIDTH: u32 = 820;
    /// The gallery window's logical height in physical pixels.
    const WIN_HEIGHT: u32 = 620;

    /// Declare this application's presence on the desktop's icon bar: the
    /// shared convention's two rows — the session-drawn information row and
    /// *Quit* — with the session raising the window when there is one and
    /// asking the gallery for one when there is not.
    ///
    /// A refused declaration is an answer, not a death: the application says
    /// so and carries on with no slot of its own — its window is still
    /// reachable through the one the session derives from it, though closing
    /// that one then leaves nothing to click.
    fn declare_app_bar(client: &mut WindowClient<app::RtWindowTransport>, endpoint: u64) {
        match tairix_window::info_and_quit(endpoint, AppBarClick::RaiseOrOpen) {
            Ok(bar) => {
                if let Err(err) = client.set_app_bar(&bar) {
                    app::report(
                        APP_NAME,
                        format_args!(
                            "the desktop refused this application's icon-bar presence \
                         ({err}); carrying on without one"
                        ),
                    );
                }
            }
            Err(err) => {
                app::report(
                    APP_NAME,
                    format_args!(
                        "this application's icon-bar menu is invalid ({err:?}); carrying \
                     on without one"
                    ),
                );
            }
        }
    }

    /// The name this program states its refusals under.
    const APP_NAME: &str = "widgets";

    /// The production [`EventSource`]: drain the app's own event mailbox,
    /// parking on the wait-set whenever it is empty, and accept only events
    /// whose kernel-attested sender is the desktop session named by the create
    /// reply — anything else is dropped (fail closed).
    struct RtEventSource<'a> {
        /// The app's own event mailbox, which authenticates every frame it
        /// hands over.
        mailbox: EventMailbox,
        set: u64,
        /// Set when the park woke for a desktop change, cleared when the loop
        /// adopts it. Shared through a cell because the park sets it and the
        /// loop reads it, on the one thread both run on.
        desktop_moved: &'a Cell<bool>,
        /// When a held control next steps, or `None` with nothing held, so
        /// the park sleeps outright. The loop writes it just before each wait.
        deadline_ns: &'a Cell<Option<u64>>,
    }

    impl EventDrain for RtEventSource<'_> {
        fn try_next(&mut self, event: &mut [u8; WindowEvent::WIRE_LEN]) -> Result<bool, Errno> {
            self.mailbox.try_next(event)
        }
    }

    impl EventSource for RtEventSource<'_> {
        fn park(&mut self) -> Result<Parked, Errno> {
            let Some(woken) = app::park_until_due(self.set, self.deadline_ns.get())? else {
                return Ok(Parked::Interrupted);
            };
            match woken {
                Wake::PressureChanged => {
                    tairix_font::trim_glyph_cache();
                    Ok(Parked::Served)
                }
                // The theme and density everything is drawn from moved, so
                // the wait ends and the loop re-themes before the next frame.
                Wake::DesktopChanged => {
                    self.desktop_moved.set(true);
                    Ok(Parked::Interrupted)
                }
                Wake::Event | Wake::PressureUnchanged | Wake::App(_) => Ok(Parked::Served),
            }
        }
    }

    /// The app's channel to the desktop and the window it may or may not
    /// have open.
    ///
    /// The gallery is on the icon bar whether or not a window is open:
    /// closing one puts the app away and a click on its slot opens the next,
    /// so the channel outlives every window that crosses it.
    struct GalleryWindow {
        /// The shared app shell: the channel, the open window, its retained
        /// surface, and the frame region behind it.
        window: AppWindow,
    }

    impl GalleryWindow {
        /// Open a `mode`-shaped window and present the gallery's first frame,
        /// answering the window's id or the reserved exit code for a window
        /// that could not be asked for. The desktop's own refusal arrives
        /// later, as the create's.
        ///
        /// Every refusal is stated on `stderr`, so a caller that carries on
        /// with no window has already reported it — the slot is still there
        /// to try again from.
        fn open(
            &mut self,
            event_endpoint: u64,
            mode: &DisplayMode,
            gallery: &Gallery,
            theme: &Theme,
            scale: Scale,
        ) -> Result<u64, i32> {
            // Fixed size: the gallery is never resized, so it declares no
            // floor.
            self.window
                .open(event_endpoint, mode, "widgets", WindowSizing::default())
                .map_err(|err| app::fail(APP_NAME, err.code(), err))?;
            if self
                .present(gallery, theme, scale, mode, DamageRect::full(mode))
                .is_err()
            {
                self.close();
                return Err(app::fail(APP_NAME, EXIT_CHANNEL_LOST, "present refused"));
            }
            self.window
                .window_id()
                .ok_or_else(|| app::fail(APP_NAME, EXIT_CHANNEL_LOST, "no window was opened"))
        }

        /// Close the open window, if any, leaving the app on the icon bar.
        fn close(&mut self) {
            let _ = self.window.close();
        }

        /// Draw the gallery, convert `damage` into the shared window region
        /// (shaped as `mode`) and present that rectangle. With no window
        /// open there is nothing to draw and nothing to report.
        ///
        /// The draw is clipped to `damage` too: everything outside it is
        /// already in the surface from the last frame, and neither the
        /// conversion nor the present would carry it.
        fn present(
            &mut self,
            gallery: &Gallery,
            theme: &Theme,
            scale: Scale,
            mode: &DisplayMode,
            damage: DamageRect,
        ) -> Result<(), Errno> {
            let viewport = Rect::new(0, 0, mode.width_px, mode.height_px);
            let font = BitmapFont::for_role(theme.fonts(), TextRole::Body, scale);
            self.window.present(damage, |surface| {
                gallery.render(surface, viewport, scale, theme, font);
            })
        }
    }

    /// Apply one delivered event to the gallery, reporting whether the view
    /// changed (and must re-present) and whether the app should end.
    ///
    /// Every control the event reaches, and the gallery for what it changes
    /// itself, reports its own repainted bounds into `damage` — the round's one
    /// sink, which is what the present is then clipped to.
    fn apply_event(
        gallery: &mut Gallery,
        theme: &Theme,
        scale: Scale,
        mode: &DisplayMode,
        event: &WindowEvent,
        damage: &mut Region,
    ) -> Acted {
        let viewport = Rect::new(0, 0, mode.width_px, mode.height_px);
        let changed = |acted: bool| {
            if acted {
                Acted::Changed
            } else {
                Acted::Idle
            }
        };
        match event {
            // The desktop asked, or *Quit* was chosen on the gallery's own
            // icon-bar slot. A row the declaration never carried names no
            // command and is ignored (fail closed).
            WindowEvent::CloseRequested { .. } => Acted::Close,
            WindowEvent::AppBarMenu { item, .. } if tairix_window::is_quit(*item) => Acted::Quit,
            // The slot was clicked with no window open: the way back to one.
            WindowEvent::AppBarDefault => Acted::Open,
            WindowEvent::Key {
                key: pressed @ KeyInput::Pressed { .. },
                ..
            } => Keystroke::pressed(key_input_event(*pressed), tairix_rt::clock_get())
                .map_or(Acted::Idle, |stroke| {
                    changed(gallery.on_key(stroke, viewport, scale, theme, damage))
                }),
            WindowEvent::Pointer { x, y, action, .. } => changed(apply_pointer(
                gallery,
                pointer_input_events(*action, pointer_point(*x, *y)),
                viewport,
                scale,
                theme,
                damage,
            )),
            WindowEvent::Scrolled { x, y, dx, dy, .. } => changed(apply_pointer(
                gallery,
                scroll_input_events(pointer_point(*x, *y), *dx, *dy),
                viewport,
                scale,
                theme,
                damage,
            )),
            // A redraw request needs nothing here: the client library
            // re-presents the last frame, and the gallery it drew has not
            // changed. The rest are events the gallery does not act on: a
            // secondary press on Close asks to leave what the window is
            // showing, and the gallery has nothing to leave but itself. An
            // `AppBarMenu` naming any other row names no command of the
            // gallery's. The gallery draws a `Menu` as a sample, never
            // asking the desktop to open a chain, so no outcome can arrive.
            // `ContentReleased` is handled by the caller, which owns the
            // region it lets go of.
            WindowEvent::AlternateCloseRequested { .. }
            | WindowEvent::AppBarMenu { .. }
            | WindowEvent::AppBarEntered { .. }
            | WindowEvent::HostedSlotPressed { .. }
            | WindowEvent::MenuChildWanted { .. }
            | WindowEvent::MenuChildLeft { .. }
            | WindowEvent::MenuClosed { .. }
            | WindowEvent::MenuChosen { .. }
            // The layer-surface feeds and a tool window's moves address
            // surfaces this application never opens, so none can arrive here.
            | WindowEvent::TerrainChanged { .. }
            | WindowEvent::AlertClosed { .. }
            | WindowEvent::Authorised { .. }
            | WindowEvent::LayerPointer { .. }
            | WindowEvent::PointerMotion { .. }
            | WindowEvent::Moved { .. }
            | WindowEvent::Restacked { .. }
            | WindowEvent::ScrollRequested { .. }
            | WindowEvent::PointerLock { .. }
            | WindowEvent::ToolMoved { .. }
            | WindowEvent::Key { .. }
            | WindowEvent::Focus { .. }
            | WindowEvent::Minimized { .. }
            | WindowEvent::Shown { .. }
            | WindowEvent::FramePresented { .. }
            | WindowEvent::Resized { .. }
            | WindowEvent::RedrawRequested { .. }
            | WindowEvent::ContentReleased { .. }
            | WindowEvent::FilePicked { .. }
            | WindowEvent::PickCancelled { .. }
            | WindowEvent::FolderPicked { .. }
            | WindowEvent::SubtreePicked { .. }
            | WindowEvent::PathPicked { .. }
            | WindowEvent::DocumentsFolder { .. }
            | WindowEvent::DocumentsFolderRefused { .. }
            | WindowEvent::DragOver { .. }
            | WindowEvent::DragEnded { .. }
            | WindowEvent::SaveOffered { .. }
            | WindowEvent::SaveOfferEnded { .. }
            | WindowEvent::ItemsOffered { .. }
            | WindowEvent::ItemsOfferEnded { .. }
            | WindowEvent::FileOffered { .. }
            | WindowEvent::PreviewRendered { .. }
            | WindowEvent::Pinch { .. }
            // The gallery shows its own controls, so it declares no file
            // association and has no document an open target could name.
            | WindowEvent::OpenRequested => Acted::Idle,
        }
    }

    /// What one delivered event concluded.
    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    enum Acted {
        /// Nothing on screen changed.
        Idle,
        /// The gallery changed and must be re-presented.
        Changed,
        /// Close the window, leaving the gallery on the icon bar.
        Close,
        /// Open a window, the gallery having none.
        Open,
        /// End the program.
        Quit,
    }

    /// Route one wire pointer event: a move to `at` to sync the pointer, then
    /// the press/release the action names. Returns whether the view changed.
    fn apply_pointer(
        gallery: &mut Gallery,
        inputs: impl Iterator<Item = InputEvent>,
        viewport: Rect,
        scale: Scale,
        theme: &Theme,
        damage: &mut Region,
    ) -> bool {
        let mut acted = false;
        for input in inputs {
            acted |= gallery.on_pointer(&input, viewport, scale, theme, damage);
        }
        acted
    }

    /// Adopt the desktop the session published, if the park said it moved,
    /// answering whether anything the gallery draws from actually changed.
    ///
    /// A refused state is reported and the last good desktop stands, so the
    /// window keeps drawing correctly rather than at a nonsense density.
    fn adopt_desktop(
        desktop: &mut Desktop,
        themes: &mut ThemeRegistry,
        moved: &Cell<bool>,
    ) -> bool {
        if !moved.replace(false) {
            return false;
        }
        match app::adopt_desktop(desktop, themes) {
            Ok(changed) => changed,
            Err(err) => {
                app::report(APP_NAME, format_args!("desktop change refused: {err}"));
                false
            }
        }
    }

    /// Whether the desktop holds the window's pixels, and whether the window is
    /// on show: a released one is painted nothing until the redraw that shows
    /// it again, which owes it whole, and a minimised one is still repainted
    /// for what changes while nothing moves on the clock.
    #[derive(Copy, Clone)]
    struct Shown {
        released: bool,
        owed_whole: bool,
        on_show: bool,
    }

    impl Shown {
        /// A window just opened.
        const OPEN: Self = Self {
            released: false,
            owed_whole: false,
            on_show: true,
        };

        /// Take what `event` says of the window, letting this side's pixels go
        /// where the desktop let go of its own: the pages go only when both do.
        fn observe(&mut self, event: &WindowEvent, surface: &mut GalleryWindow) {
            match event {
                WindowEvent::ContentReleased { .. } => {
                    surface.window.release_frames();
                    self.released = true;
                }
                WindowEvent::RedrawRequested { .. } => {
                    self.owed_whole |= core::mem::take(&mut self.released);
                }
                _ => {}
            }
            self.on_show = event.on_show().unwrap_or(self.on_show);
        }
    }

    /// State `refused`, answering whether it refused the create of the
    /// gallery's first window: started to be looked at, it has nothing to be
    /// without one.
    fn first_window_refused(
        surface: &mut GalleryWindow,
        refused: &tairix_window::Refused,
        first_window: u64,
    ) -> bool {
        app::report(APP_NAME, refused);
        surface.window.refused(refused) && refused.window_id == first_window
    }

    /// The event loop: park for the first event or a deadline, drain what
    /// else is queued, step held controls and moving traces, then present once.
    /// A dead channel ends the app fail-loud; a clean close ends it at zero.
    #[allow(clippy::too_many_arguments)] // The loop's whole mutable state, threaded explicitly.
    fn run_event_loop(
        surface: &mut GalleryWindow,
        (desktop, themes): (&mut Desktop, &mut ThemeRegistry),
        gallery: &mut Gallery,
        (event_endpoint, first_window): (u64, u64),
        mode: &DisplayMode,
        desktop_moved: &Cell<bool>,
        deadline_ns: &Cell<Option<u64>>,
        mut events: WindowEvents<RtEventSource<'_>>,
    ) -> i32 {
        let viewport = Rect::new(0, 0, mode.width_px, mode.height_px);
        let mut shown = Shown::OPEN;
        let mut damage = tairix_controls::damage::sink();
        let mut next_frame = gallery.animate(
            tairix_rt::clock_get(),
            viewport,
            (desktop.scale(), desktop.refresh()),
            themes.active(),
            &mut damage,
        );
        loop {
            let now_ns = tairix_rt::clock_get();
            let (theme, scale) = (themes.active(), desktop.scale());
            let held = gallery.repeat_deadline(now_ns, viewport, scale, theme);
            let moves = shown.on_show && !shown.released && surface.window.window_id().is_some();
            let moving = next_frame.filter(|_| moves);
            deadline_ns.set(held.into_iter().chain(moving).min());
            let mut first = true;
            loop {
                let next = if first {
                    events.wait(surface.window.client())
                } else {
                    events.try_wait(surface.window.client())
                };
                first = false;
                let event = match next {
                    Ok(Some(event)) => event,
                    // A wait that ended without an event — a deadline or the
                    // desktop notice — or a drained queue; a malformed frame
                    // from the authenticated session is refused rather than
                    // guessed at. Either way there is nothing to route.
                    Ok(None) | Err(EventError::Undecodable(_)) => break,
                    Err(EventError::Refused(refused)) => {
                        if first_window_refused(surface, &refused, first_window) {
                            let reason = "no window could be opened";
                            return app::fail(APP_NAME, EXIT_CHANNEL_LOST, reason);
                        }
                        continue;
                    }
                    Err(EventError::Mailbox(_)) => {
                        return app::fail(APP_NAME, EXIT_CHANNEL_LOST, "event channel lost")
                    }
                };
                // Every control the event reaches, and the gallery for what it
                // changes itself, reports into the round's one sink.
                let acted = apply_event(
                    gallery,
                    themes.active(),
                    desktop.scale(),
                    mode,
                    &event,
                    &mut damage,
                );
                match acted {
                    Acted::Quit => {
                        surface.close();
                        return 0;
                    }
                    Acted::Close => surface.close(),
                    Acted::Open => {
                        shown = Shown::OPEN;
                        // A refusal is already stated; the slot is still
                        // there to try again from.
                        let _ = surface.open(
                            event_endpoint,
                            mode,
                            gallery,
                            themes.active(),
                            desktop.scale(),
                        );
                    }
                    Acted::Idle | Acted::Changed => {}
                }
                shown.observe(&event, surface);
            }
            // A frame given back is presented by the shell itself, and the
            // gallery asks for nothing else.
            while surface.window.take_answer().is_some() {}
            // A desktop change re-themes and re-densifies every pixel, so no
            // report could describe it.
            let whole = adopt_desktop(desktop, themes, desktop_moved);
            let (theme, scale) = (themes.active(), desktop.scale());
            let now_ns = tairix_rt::clock_get();
            gallery.repeat(now_ns, viewport, scale, theme, &mut damage);
            if shown.released || surface.window.window_id().is_none() {
                damage.clear();
                continue;
            }
            let pace = (scale, desktop.refresh());
            next_frame = shown
                .on_show
                .then(|| gallery.animate(now_ns, viewport, pace, theme, &mut damage))
                .flatten();
            let repaint = if whole || core::mem::take(&mut shown.owed_whole) {
                Repaint::Whole
            } else if damage.is_empty() {
                Repaint::Nothing
            } else {
                Repaint::Reported
            };
            let presented = present_damage(mode, repaint, &damage);
            damage.clear();
            let Some(rect) = presented else {
                continue;
            };
            if surface.present(gallery, theme, scale, mode, rect).is_err() {
                return app::fail(APP_NAME, EXIT_CHANNEL_LOST, "present refused");
            }
        }
    }

    /// Program entry point. `tairix-rt`'s `_start` calls it once the runtime is
    /// set up and routes its return value through the `exit` syscall.
    fn main() -> i32 {
        // From here this task drives a user-facing loop, so declare the
        // frame it owes. A debug image then reports any span that overruns,
        // naming the call that spent it; a shippable one arms nothing and
        // answers zero, which is why the result is not examined.
        let _ = tairix_rt::latency_watch(DEFAULT_FRAME_BUDGET_NS);
        let mut surface = GalleryWindow {
            window: AppWindow::new(),
        };

        // --- The desktop this window will be shown on, established before
        // anything is sized or painted so the first frame is right rather
        // than a guess corrected once the user has seen it.
        let (mut desktop, mut themes) = match app::bring_up_desktop(surface.window.client()) {
            Ok(pair) => pair,
            Err(err) => return app::fail(APP_NAME, err.code(), err),
        };

        let (initial_w, initial_h) = desktop.window_size(WIN_WIDTH, WIN_HEIGHT);
        let mode = app::mode_for(initial_w, initial_h);

        let binding = match app::bind_event_mailbox() {
            Ok(binding) => binding,
            Err(err) => return app::fail(APP_NAME, err.code(), err),
        };
        let event_endpoint = binding.endpoint();

        // The icon-bar presence first: a declared presence belongs to the
        // process, so declaring it before this process owns a window is what
        // makes its slot carry this menu from the moment it appears rather
        // than being a slot the session derived from a window, which opens
        // nothing.
        declare_app_bar(surface.window.client(), event_endpoint);
        let mut gallery = Gallery::new();
        // The gallery was started to be looked at, so a first window that
        // will not open leaves it nothing to be and it ends fail-loud; every
        // later one is a click on its slot, which reports and carries on.
        let first_window = match surface.open(
            event_endpoint,
            &mode,
            &gallery,
            themes.active(),
            desktop.scale(),
        ) {
            Ok(window) => window,
            Err(code) => return code,
        };
        let Some(server) = surface.window.client().session() else {
            return app::fail(
                APP_NAME,
                EXIT_CHANNEL_LOST,
                "the desktop did not identify itself",
            );
        };

        let desktop_moved = Cell::new(false);
        let deadline_ns = Cell::new(None);
        let events = WindowEvents::new(RtEventSource {
            mailbox: EventMailbox::new(event_endpoint, server),
            set: binding.set(),
            desktop_moved: &desktop_moved,
            deadline_ns: &deadline_ns,
        });
        run_event_loop(
            &mut surface,
            (&mut desktop, &mut themes),
            &mut gallery,
            (event_endpoint, first_window),
            &mode,
            &desktop_moved,
            &deadline_ns,
            events,
        )
    }

    tairix_rt::entry!(main);
}

// --- Host stub ----------------------------------------------------------
//
// On the host (`cargo build --workspace`, clippy, fmt) the program's real
// entry — the freestanding `tairix-rt` `_start` path — is not compiled, so
// this inert `main` keeps the crate building under the host tooling. It
// performs no I/O.
#[cfg(not(freestanding))]
fn main() {}
