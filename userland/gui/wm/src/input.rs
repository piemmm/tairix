//! Input routing: focus, click-to-activate, and interactive move-grabs.
//!
//! The [`InputRouter`] turns a stream of device-level pointer
//! [`InputEvent`]s into window-manager actions against a
//! [`Compositor`]: it tracks the pointer position and the focused
//! window, raises and focuses the window under a primary-button press
//! (*click-to-activate*), and drives an interactive *move-grab* so a
//! window can be dragged across the screen.
//!
//! The router holds no pixels and performs no compositing; it is the
//! policy layer that sits on top of the compositor's scene graph. A
//! move-grab is started explicitly through [`InputRouter::begin_move`]
//! rather than armed on every press, so a press that lands on a
//! window's *content* (reported back to the client through
//! [`InputResponse::Activated`]) never moves the window — only a grab
//! the desktop decorations choose to start, typically when the press
//! landed on a title bar, does. This keeps content interaction and
//! window dragging cleanly separated (no "drag
//! anywhere" hack).
//!
//! Keyboard input is delivered to the focused window: the router owns
//! *which* window has the keyboard ([`InputRouter::focused`]) and routes a
//! [`InputEvent::KeyPressed`] / [`InputEvent::KeyReleased`] to it as an
//! [`InputResponse::Key`], leaving the bytes-on-the-wire encoding to
//! `tairix_abi`'s `KeyInput`. A key with no focused window (focus on the
//! desktop, or the focused window since gone) is never misdelivered to some
//! other window: it is reported as an [`InputResponse::DesktopKey`] for the
//! desktop layer's owner to interpret.
//!
//! # The pointer is delivered, not assumed
//!
//! The router acts on the pointer only while it *holds* it. The desktop's seat
//! owns the window stack and resolves, per event, which surface the pointer
//! rests on — the window manager's windows and the desktop layer behind them,
//! or the desktop's own chrome (its bar and the popovers that bar opens) — and
//! delivers the event to that one router. [`set_pointer_focus`] is how the
//! seat says so: an [`Entered`] carries the position the pointer arrived at,
//! and a [`Left`] is what makes the hover this router is drawing go away —
//! a title bar's command control unlights when the pointer crosses onto the
//! bar, exactly as it unlights when the pointer crosses onto another window.
//!
//! A hover cannot be ended by inferring it from a position, because the
//! position often does not change: a window raised over a hovered title bar
//! leaves the pointer exactly where it was. Only the seat knows, so only the
//! seat can say.
//!
//! An in-flight grab holds the pointer for its whole gesture, so a drag that
//! runs off the window — or under the bar — keeps arriving here; that is the
//! seat's rule, and it is why this router never has to re-derive who owns a
//! drag.
//!
//! [`set_pointer_focus`]: InputRouter::set_pointer_focus
//! [`Entered`]: tairix_input::PointerFocus::Entered
//! [`Left`]: tairix_input::PointerFocus::Left
//!
//! Input that lands on nothing is likewise reported rather than swallowed.
//! The desktop beneath the window stack is a real surface with a real owner
//! ([`Compositor::set_desktop`](crate::Compositor::set_desktop)), so a
//! primary press, a secondary press, and a motion that resolve to no window
//! come back as [`DesktopPressed`], [`DesktopSecondaryPressed`], and
//! [`DesktopPointerMoved`]. The router still takes no action of its own for
//! them — it only names where they landed.
//!
//! [`DesktopPressed`]: InputResponse::DesktopPressed
//! [`DesktopSecondaryPressed`]: InputResponse::DesktopSecondaryPressed
//! [`DesktopPointerMoved`]: InputResponse::DesktopPointerMoved

use tairix_abi::window_ipc::{KeyboardMode, ScrollAxis, ScrollRequest};
use tairix_controls::{
    damage, FurniturePart, ResizeEdge, ResizeEvent, ResizeGrabber, TitleBarEvent,
    WindowControlKind, WindowSizeState,
};

use crate::geometry::{Point, Rect};
use crate::window::{Placement, ResizeBounds, Window, WindowId};
use crate::{Compositor, PointerTarget};
use tairix_controls::FurnitureHit;

// The device-level pointer vocabulary the router consumes is shared with the
// taskbar, which routes the same events but may not depend on the window
// manager. It therefore lives in `lib/input`; the
// compositor re-exports it so callers keep referring to
// `tairix_wm::{InputEvent, PointerButton}` (one definition).
pub use tairix_input::{
    past_drag_slop, ClickKind, DoubleClickTracker, InputEvent, Key, Modifiers, NamedKey,
    PinchPhase, PointerButton, PointerFocus,
};

/// What the [`InputRouter`] did with an [`InputEvent`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InputResponse {
    /// The event changed no window-manager state.
    Ignored,
    /// A primary press activated `window`: it was raised to the top of
    /// the z-order and given focus. `local` is the press position in
    /// that window's surface coordinates, for the client to interpret.
    Activated {
        /// The activated window.
        window: WindowId,
        /// Press position relative to the window's top-left corner.
        local: Point,
    },
    /// A secondary (right) press landed on `window`'s client area: the
    /// window was raised to the top of the z-order and given focus, and the
    /// press is delivered to the client as a secondary-button press (which a
    /// client uses to open its context menu). `local` is the press position
    /// in the window's surface coordinates. A secondary press on window
    /// furniture opens no menu (it is consumed), and one on the desktop is
    /// reported to the desktop layer's owner as
    /// [`DesktopSecondaryPressed`](Self::DesktopSecondaryPressed): the window
    /// manager never synthesises a context menu of its own — only the surface
    /// the press landed on decides what it means.
    SecondaryActivated {
        /// The window whose client received the secondary press.
        window: WindowId,
        /// Press position relative to the window's top-left corner.
        local: Point,
    },
    /// A primary press landed on the desktop background; focus, if any,
    /// was cleared.
    DesktopPressed,
    /// A secondary (right) press landed on the desktop background, so the
    /// desktop layer's owner decides what it means (it opens the desktop's
    /// own context menu). Unlike the primary press this clears no focus and
    /// changes no window-manager state: a right-click asks a question of the
    /// surface under the pointer, it does not activate anything. The press
    /// position is the router's own [`pointer`](InputRouter::pointer).
    DesktopSecondaryPressed,
    /// Pointer motion resolved to the desktop background — no window lies
    /// under it and no grab is in flight — so the desktop layer's owner
    /// interprets it (a drag a press of its own started). The
    /// position is the router's own [`pointer`](InputRouter::pointer), which
    /// this motion has already updated.
    DesktopPointerMoved,
    /// A key event while focus rests on the desktop rather than a window.
    /// The router takes no action of its own; the desktop's owner decides
    /// what the key means (moving its selection, activating, clearing it).
    DesktopKey {
        /// The key that changed state.
        key: Key,
        /// The modifiers held while the key changed state.
        modifiers: Modifiers,
        /// `true` for a press, `false` for a release.
        pressed: bool,
    },
    /// An active move-grab dragged `window` to a new `origin`.
    Moved {
        /// The window being dragged.
        window: WindowId,
        /// The window's new top-left position.
        origin: Point,
    },
    /// A move-grab that moved its window ended: its button came up, or the
    /// window vanished. A press that never travelled past the drag slop was a
    /// click on the move surface and ends no move.
    MoveEnded {
        /// The window whose move-grab ended.
        window: WindowId,
    },
    /// A move-grab's first step took a maximized `window` out of maximization
    /// where it stood, and moved it: its size is unchanged and its state is
    /// now restored, which its owner is owed.
    Unmaximized {
        /// The window the drag un-maximized.
        window: WindowId,
    },
    /// A key event was delivered to the focused `window` for the client to
    /// interpret. The router takes no action of its own on a key; it only
    /// names the recipient.
    Key {
        /// The window that holds the keyboard and received the event.
        window: WindowId,
        /// The key that changed state.
        key: Key,
        /// The modifiers held while the key changed state.
        modifiers: Modifiers,
        /// `true` for a press, `false` for a release.
        pressed: bool,
    },
    /// The user asked a window's root-viewport scroll bars to scroll: what
    /// each bar asked, which the embedder tells the window's owner. The bars
    /// follow when the owner restates them.
    ScrollRequested {
        /// The window.
        window: WindowId,
        /// What its up-and-down bar asked.
        vertical: Option<ScrollRequest>,
        /// What its across bar asked.
        horizontal: Option<ScrollRequest>,
    },
    /// A primary press landed on a window's scrollbar furniture (a track or
    /// the corner) and was consumed by the window manager. It is **not**
    /// delivered to the client: the furniture owns that region, so an
    /// application look-alike inside the client can never intercept it.
    FurniturePressed {
        /// The window whose furniture received the press.
        window: WindowId,
    },
    /// A wheel gesture landed on the client area of a window that owns its
    /// own content scrolling (it exposes no window-manager root viewport), so
    /// the window manager consumed nothing and the scroll belongs to the
    /// application. The embedder forwards it to that window's owner over the
    /// window channel, with where it landed and what was held. Both deltas
    /// are in scroll units (positive `dx` toward the logical end, positive
    /// `dy` downward).
    AppScroll {
        /// The window the pointer was over.
        window: WindowId,
        /// The pointer, in the window's client-viewport coordinates.
        local: Point,
        /// Signed horizontal scroll, in scroll units.
        dx: i32,
        /// Signed vertical scroll, in scroll units.
        dy: i32,
        /// The keyboard modifiers held.
        modifiers: Modifiers,
    },
    /// A step of a pinch that began over a window's client area, so the zoom
    /// is the application's. Every step of one pinch goes to the window it
    /// began over, as a drag's motion does.
    AppPinch {
        /// The window the pinch began over.
        window: WindowId,
        /// Where the pinch is, in the window's client-viewport coordinates.
        local: Point,
        /// Where the pinch is in its life.
        phase: PinchPhase,
        /// The fingers' spread relative to when the pinch began, 16.16.
        scale: u32,
        /// The keyboard modifiers held.
        modifiers: Modifiers,
    },
    /// A window-command control on the decorated frame (close, minimize,
    /// put-to-back, size-toggle) was activated — by a completed primary
    /// click on the button, or by Space/Enter on the keyboard-focused
    /// control. The window manager owns the frame furniture, so the
    /// activation is never delivered to the client; the embedder maps the
    /// typed command to the window lifecycle (a cooperative close request, a
    /// restack, a size-state change) over the existing window path.
    WindowControl {
        /// The decorated window whose frame control was activated.
        window: WindowId,
        /// Which window command the control represents.
        control: WindowControlKind,
    },
    /// A secondary press landed on a window-command control — the alternate
    /// gesture beside the control's own command, which the control never
    /// performs.
    ///
    /// The window manager changes nothing for it: the window is raised and
    /// focused as any secondary press raises and focuses, the control's
    /// drawn state is untouched, and no window command runs. The embedder
    /// decides what (if anything) the gesture means for that control and
    /// tells the owning client; a surface with no owning client is left
    /// alone.
    WindowControlAlternate {
        /// The decorated window whose frame control took the press.
        window: WindowId,
        /// Which window command the pressed control represents.
        control: WindowControlKind,
    },
    /// An active resize-grab dragged a decorated window's frame edge, so the
    /// window manager resized the window to a new outer geometry (its client
    /// content surface grew or shrank to match). The embedder forwards the
    /// new client size to the owning client so it re-renders at that size.
    Resized {
        /// The window being resized.
        window: WindowId,
    },
    /// An active resize-grab ended (primary released, the gesture was
    /// cancelled, or the resized window vanished).
    ResizeEnded {
        /// The window whose resize-grab ended.
        window: WindowId,
    },
    /// A client-area pointer motion the window manager consumed no furniture
    /// for, delivered to the application to interpret (a hover highlight, an
    /// in-content scrollbar-thumb drag). `local` is the position in the
    /// window's client-viewport coordinates. While the client holds the
    /// implicit pointer grab a primary press started, the motion is reported
    /// to the grabbed window even after the pointer leaves it — `local`
    /// clamped into the client — so an in-content drag tracks like every
    /// other grab; otherwise it is a plain hover over the window under the
    /// pointer.
    ClientPointerMoved {
        /// The window whose client received the motion.
        window: WindowId,
        /// Motion position in the window's client-viewport coordinates.
        local: Point,
    },
    /// A button that went down while another was held in a client pointer
    /// grab, delivered to the grabbed window: the buttons of one gesture all
    /// go to the window it began in. `local` is in the window's
    /// client-viewport coordinates, clamped into the client.
    ClientPointerPressed {
        /// The window holding the grab.
        window: WindowId,
        /// Press position in the window's client-viewport coordinates.
        local: Point,
        /// The button that went down.
        button: PointerButton,
    },
    /// The release of a button held in a client pointer grab, delivered to
    /// the grabbed window so an in-content click or drag completes (a tab or
    /// combo selection, a released scrollbar thumb, a right-drag). `local` is
    /// the release position in the window's client-viewport coordinates,
    /// clamped into the client.
    ClientPointerReleased {
        /// The window whose client received the release.
        window: WindowId,
        /// Release position in the window's client-viewport coordinates.
        local: Point,
        /// The button that came up.
        button: PointerButton,
    },
    /// A key that typed nothing — a modifier, a lock — went down or came up
    /// while `window`, which is told those keys too, holds the keyboard.
    UntypedKey {
        /// The window holding the keyboard.
        window: WindowId,
    },
    /// The pointer locked to `window` moved by the device's own counts.
    LockedMotion {
        /// The window the pointer is locked to.
        window: WindowId,
        /// Rightward displacement.
        dx: i32,
        /// Downward displacement.
        dy: i32,
    },
    /// A button went down or came up while the pointer is locked to
    /// `window`, delivered at the place the pointer was locked at.
    LockedButton {
        /// The window the pointer is locked to.
        window: WindowId,
        /// The locked pointer, in the window's client-viewport coordinates.
        local: Point,
        /// The button.
        button: PointerButton,
        /// `true` for a press, `false` for a release.
        pressed: bool,
    },
}

/// What ending a gesture early, or the pointer leaving a window, leaves its
/// embedder to tell ([`InputRouter::abandon_gesture`],
/// [`InputRouter::take_client_left`]).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Abandoned {
    /// The window whose client held the press, with where in its client the
    /// pointer last was: its owner is owed word that the press is over.
    pub client: Option<(WindowId, Point)>,
    /// The window whose client the pointer has left, with where in it the
    /// pointer last was: its owner is owed word that nothing in it is under
    /// the pointer any more, so nothing stays lit for a pointer elsewhere.
    pub left: Option<(WindowId, Point)>,
    /// The window an interactive resize was dragging, which stays where the
    /// drag left it: its owner is owed the size it settled at.
    pub resized: Option<WindowId>,
    /// The window a move was dragging, which stays where the drag left it: a
    /// tool window's owner is owed word that the move is over, let go over
    /// nothing.
    pub moved: Option<WindowId>,
}

/// The implicit pointer grab a press on a window's client content holds:
/// every motion, press and release goes to that window until the last of its
/// buttons comes up.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct ClientGrab {
    window: WindowId,
    /// One bit for each [`PointerButton`] held.
    buttons: u8,
}

impl ClientGrab {
    const fn of(window: WindowId, button: PointerButton) -> Self {
        Self {
            window,
            buttons: button_bit(button),
        }
    }

    const fn holds(self, button: PointerButton) -> bool {
        self.buttons & button_bit(button) != 0
    }
}

const fn button_bit(button: PointerButton) -> u8 {
    match button {
        PointerButton::Primary => 1,
        PointerButton::Secondary => 2,
        PointerButton::Middle => 4,
    }
}

/// An in-flight interactive move: the grabbed window and the offset
/// from the pointer to the window's top-left corner, held constant for
/// the duration of the drag so the window tracks the pointer without
/// jumping.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct MoveGrab {
    window: WindowId,
    offset: Point,
    /// The title bar's drag surface in window-local coordinates, captured at
    /// grab start so a motion sample never re-lays the furniture out.
    /// [`Rect::EMPTY`] for an undecorated window, which is not clamped at all
    /// — it has no move surface of its own to keep reachable.
    drag: Rect,
    /// The button whose press started the drag. Only *its* release ends the
    /// gesture, so a stray click of the other button mid-drag cannot drop the
    /// window somewhere the user did not let go.
    button: PointerButton,
    /// Where the press landed, on screen: the window stays put until the
    /// pointer travels past the drag slop from here, so a click — the first
    /// of a double-click above all — never moves it.
    pressed_at: Point,
    /// Whether the pointer has travelled past the slop, after which every
    /// sample moves the window.
    travelling: bool,
}

/// An in-flight interactive resize: the decorated window, which frame edge is
/// being dragged, the shared [`ResizeGrabber`] driving the gesture lifecycle,
/// and the outer geometry and pointer position captured when the drag began —
/// held constant so each motion recomputes the new geometry from the original
/// (no drift) and an Escape restores the pre-drag rectangle exactly.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ResizeGrab {
    window: WindowId,
    edge: ResizeEdge,
    grabber: ResizeGrabber,
    /// The window as the press found it: the geometry each sample is taken
    /// from, and what Escape puts back — a maximized window maximized again.
    start: Placement,
    start_pointer: Point,
    /// Whether the pointer has travelled past the drag slop, after which the
    /// window follows it: a press that never does changes nothing.
    travelling: bool,
    /// Whether the window is still maximized: the first change of geometry
    /// takes it out where it stands.
    maximized: bool,
    /// The region the gesture is armed against — the frame's grab region, not
    /// its outer rectangle. A band straddles the outer edge, so a press that
    /// the frame's hit map accepted routinely lands outside the window, and
    /// arming against the window would refuse the whole outward half.
    grab_region: Rect,
}

impl ResizeGrab {
    /// Advance the gesture with pointer `event` over the captured grab
    /// region, returning what the grabber made of it.
    fn gesture(&mut self, event: &InputEvent) -> Option<ResizeEvent> {
        self.grabber
            .on_pointer(event, self.grab_region, &mut damage::sink())
    }

    /// Offer `key` to the gesture (Escape cancels), returning what the grabber
    /// made of it.
    fn gesture_key(&mut self, key: Key) -> Option<ResizeEvent> {
        self.grabber
            .on_key(key, self.grab_region, &mut damage::sink())
    }
}

/// Routes pointer input into [`Compositor`] actions.
///
/// The router is the desktop's input-policy state: the current pointer
/// position, the focused window, and any in-flight move-grab. It is
/// driven entirely through [`InputRouter::handle`] and
/// [`InputRouter::begin_move`]; it never panics and never grants
/// itself authority over a window it was not handed by the compositor.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InputRouter {
    pointer: Point,
    focused: Option<WindowId>,
    grab: Option<MoveGrab>,
    /// The window whose scroll bar holds the current primary press, which
    /// every pointer event reaches until it ends.
    scroll_grab: Option<WindowId>,
    /// The window whose scroll bars the pointer was last over.
    bar_hover: Option<WindowId>,
    /// The decorated window whose title-bar command controls have captured
    /// the current primary press, so the release completes the click on the
    /// same frame (and can never leak to the client).
    control_grab: Option<WindowId>,
    /// The in-flight interactive resize, if any.
    resize_grab: Option<ResizeGrab>,
    /// Whether the focused decorated window's frame furniture holds the
    /// keyboard. A press on a title-bar command control claims it (so Space,
    /// Enter, and the arrow keys drive the controls); a press on the client
    /// returns it, so a decorated window's content keeps its keys until the
    /// user reaches for the furniture. It goes with the keyboard: the next
    /// window to hold that has its keys in its content.
    furniture_key_focus: bool,
    /// The window the pinch in progress began over: every step of it is that
    /// window's, and a second surface's pinch joins it rather than taking it.
    pinch_grab: Option<WindowId>,
    /// The client window holding the implicit pointer grab a press on its
    /// content started, and the buttons held in it, so the motion, the other
    /// buttons and the releases complete on that same window — an in-content
    /// drag (a scrollbar thumb) or click (a tab, a combo item) never leaks to
    /// a window the pointer later crosses. Cleared once its last button comes
    /// up, and on any press that starts a furniture, move, or desktop
    /// interaction instead.
    client_grab: Option<ClientGrab>,
    /// The window the pointer is locked to: every pointer event is that
    /// window's, and the pointer stays where it was locked.
    lock: Option<WindowId>,
    /// A lock this router ended itself, the keyboard having left its window
    /// or the window having gone, which the embedder is to tell.
    lock_ended: Option<WindowId>,
    /// The decorated window whose furniture last received a hover sample, so
    /// the pointer leaving it can be told to drop the highlight. Only the
    /// window manager sees a pointer over its own decorations, so nothing
    /// else can clear one.
    frame_hover: Option<WindowId>,
    /// The window whose client content the pointer was last over, and where:
    /// only the window manager sees the pointer go to another window, to the
    /// window's own frame or to the desktop, so it is what tells the owner.
    client_hover: Option<(WindowId, Point)>,
    /// A window the pointer has left since the embedder last asked
    /// ([`take_client_left`](Self::take_client_left)), with where it last was.
    client_left: Option<(WindowId, Point)>,
    /// The modifiers the seat currently holds, from the key and
    /// modifier-edge events routed through here. A modifier key produces no
    /// key a surface can see, so this is the only place the state exists on
    /// the desktop side — and it is what qualifies a *pointer* gesture as a
    /// shift-click.
    modifiers: Modifiers,
    /// The double-click pairing state for presses on window *title bars*,
    /// keyed on the window so two windows never pair with each other. The
    /// rule is the shared one every other surface pairs presses under.
    title_clicks: DoubleClickTracker,
}

impl InputRouter {
    /// Create a router with the pointer at the screen origin, no focus,
    /// and no active grab.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current pointer position in screen coordinates.
    #[must_use]
    pub const fn pointer(&self) -> Point {
        self.pointer
    }

    /// The focused window, the one that receives keyboard input, or
    /// `None` when focus rests on the desktop.
    #[must_use]
    pub const fn focused(&self) -> Option<WindowId> {
        self.focused
    }

    /// The client window a press on its content is still held in, if one
    /// is.
    #[must_use]
    pub const fn client_grab(&self) -> Option<WindowId> {
        match self.client_grab {
            Some(grab) => Some(grab.window),
            None => None,
        }
    }

    /// The window holding the keyboard when it reads it raw, its own content
    /// rather than its frame's controls taking the keys.
    #[must_use]
    pub fn raw_key_window(&self, compositor: &Compositor) -> Option<WindowId> {
        self.key_window(compositor, |mode| mode == KeyboardMode::Raw)
    }

    /// The window holding the keyboard, its own content rather than its
    /// frame's controls taking the keys, where `reads` accepts how it reads
    /// it.
    fn key_window(
        &self,
        compositor: &Compositor,
        reads: impl FnOnce(KeyboardMode) -> bool,
    ) -> Option<WindowId> {
        let window = self.focused.filter(|_| !self.furniture_key_focus)?;
        reads(compositor.window(window)?.keyboard()).then_some(window)
    }

    /// The window the pointer is locked to, if any.
    #[must_use]
    pub const fn pointer_lock(&self) -> Option<WindowId> {
        self.lock
    }

    /// Lock the pointer to `window`, answering whether it was: only while
    /// `window` holds the keyboard, the pointer is over its client content
    /// and no gesture holds the pointer.
    ///
    /// While locked every pointer event is `window`'s, at the place the
    /// pointer was locked at, and a motion is its displacement alone
    /// ([`InputEvent::PointerMotion`]). The lock ends with
    /// [`unlock_pointer`](Self::unlock_pointer), or when the keyboard leaves
    /// the window or the window goes ([`take_lock_ended`](Self::take_lock_ended)).
    pub fn lock_pointer(&mut self, window: WindowId, compositor: &Compositor) -> bool {
        let granted = self.focused == Some(window)
            && !self.furniture_key_focus
            && !self.holds_pointer()
            && self.pinch_grab.is_none()
            && compositor.window(window).is_some_and(Window::is_visible)
            && client_under(self.pointer, compositor).is_some_and(|(under, _)| under == window);
        if granted {
            self.lock = Some(window);
        }
        granted
    }

    /// End the pointer lock, naming the window it was of.
    pub fn unlock_pointer(&mut self) -> Option<WindowId> {
        self.lock.take()
    }

    /// The window whose lock this router ended itself since this was last
    /// asked: the keyboard left it, or it went.
    pub fn take_lock_ended(&mut self) -> Option<WindowId> {
        self.lock_ended.take()
    }

    /// Give the keyboard to `focus`; a lock of the window it leaves ends, and
    /// its furniture's hold on the keys.
    fn set_focus(&mut self, focus: Option<WindowId>) {
        if self.lock.is_some() && self.lock != focus {
            self.lock_ended = self.lock.take();
        }
        if self.focused != focus {
            self.furniture_key_focus = false;
        }
        self.focused = focus;
    }

    /// The modifiers the seat currently holds.
    ///
    /// The desktop stamps this onto the pointer events it delivers, so an
    /// application can qualify a click by a modifier without shadowing the
    /// seat's state from key events it may never be sent (a modifier key
    /// reaches no surface as a key).
    #[must_use]
    pub const fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// `true` while an interactive move-grab is in progress.
    #[must_use]
    pub const fn is_moving(&self) -> bool {
        self.grab.is_some()
    }

    /// The window an interactive move-grab is carrying, or `None` when no
    /// move is in progress.
    #[must_use]
    pub const fn moving(&self) -> Option<WindowId> {
        match &self.grab {
            Some(grab) => Some(grab.window),
            None => None,
        }
    }

    /// `true` while a scrollbar thumb is captured for dragging.
    #[must_use]
    pub const fn is_scrolling(&self) -> bool {
        self.scroll_grab.is_some()
    }

    /// Whether a press this router routed is still down and holds the
    /// pointer: a move, resize, window-command, scrollbar or client grab.
    const fn holds_pointer(&self) -> bool {
        self.grab.is_some()
            || self.resize_grab.is_some()
            || self.control_grab.is_some()
            || self.scroll_grab.is_some()
            || self.client_grab.is_some()
    }

    /// The frame edge an interactive window resize-grab is dragging, or `None`
    /// when no resize is in progress.
    ///
    /// The edge is what the pointer shape is chosen from, so the cursor states
    /// which way the window is being dragged for as long as the grab lasts —
    /// including while the pointer has run past the edge it started on.
    #[must_use]
    pub const fn resizing_edge(&self) -> Option<ResizeEdge> {
        match &self.resize_grab {
            Some(grab) => Some(grab.edge),
            None => None,
        }
    }

    /// The window an interactive resize-grab is dragging, or `None` when no
    /// resize is in progress.
    ///
    /// The grab owns that window's geometry for its whole duration: it
    /// recomputes the outer rectangle from the captured start on every
    /// pointer sample, so an owner told its new size mid-drag must re-render
    /// at it rather than ask for a geometry of its own.
    #[must_use]
    pub const fn resizing(&self) -> Option<WindowId> {
        match &self.resize_grab {
            Some(grab) => Some(grab.window),
            None => None,
        }
    }

    /// The window the user has hold of, moving or resizing it, or `None` when
    /// they have none.
    #[must_use]
    pub const fn grabbed(&self) -> Option<WindowId> {
        match self.moving() {
            None => self.resizing(),
            moving => moving,
        }
    }

    /// Give keyboard focus to `window`, validated against `compositor`.
    ///
    /// This is the programmatic counterpart of focusing by a pointer press:
    /// the taskbar's running-task list activates a window by id rather than by
    /// position, so the session glue moves focus here to keep the window
    /// manager's focus in step with the bar. Unlike a press it does not raise
    /// the window — the caller raises it (and shows it) so the policy stays in
    /// one place.
    ///
    /// Returns `false`, changing nothing, when `compositor` does not know
    /// `window` (fail closed; the router never grants itself
    /// focus over a window it was not handed).
    pub fn focus(&mut self, window: WindowId, compositor: &Compositor) -> bool {
        // A window that refuses focus refuses it however the request
        // arrives, so there is no second route into the focus rotation for
        // a surface that must never hold the keyboard.
        if !compositor.is_focusable(window) {
            return false;
        }
        self.set_focus(Some(window));
        true
    }

    /// Drop keyboard focus, leaving it on the desktop.
    ///
    /// The session glue calls this when the focused window is minimised from
    /// the taskbar: the window is hidden, so nothing should hold the keyboard.
    pub fn unfocus(&mut self) {
        self.set_focus(None);
    }

    /// Take the seat's answer to "does the pointer rest on one of the windows
    /// this router routes?", applying what changes when it does.
    ///
    /// The seat resolves this from the window stack — which only it can see —
    /// before it delivers any pointer event, so the two facts a router needs
    /// arrive together: it is handed the events it owns, and it is told the
    /// moment it stops owning them.
    ///
    /// * [`Entered`](PointerFocus::Entered) adopts the position the pointer
    ///   arrived at and lights the decoration under it. The pointer can arrive
    ///   without moving — a window above it closed, a grab ended, a modal
    ///   surface shut — and no motion event exists for those, which is why the
    ///   position travels with the answer.
    /// * [`Left`](PointerFocus::Left) drops the hover the frame under the
    ///   pointer was drawing. It cannot be inferred from a position: when a
    ///   window is raised over a hovered title bar the pointer has not moved at
    ///   all, and hit-testing it would answer "still on the control" and leave
    ///   it lit under the window now in front of it.
    ///
    /// Nothing else is touched: no focus moves, no window raises, no grab
    /// starts or ends. A grab holds the pointer for its whole gesture, so the
    /// seat never reports a leave while one is in flight.
    pub fn set_pointer_focus(&mut self, focus: PointerFocus, compositor: &mut Compositor) {
        match focus {
            PointerFocus::Entered { at } => {
                self.pointer = at;
                let over = Self::hover_target(at, compositor);
                self.hover_furniture(over, compositor);
            }
            PointerFocus::Left => {
                if let Some(left) = self.frame_hover.take() {
                    compositor.frame_pointer_left(left);
                }
                self.hover_client(None);
            }
        }
    }

    /// The window the pointer has left since this was last asked, with where
    /// in its client it last was, which its owner is to be told.
    pub fn take_client_left(&mut self) -> Option<(WindowId, Point)> {
        self.client_left.take()
    }

    /// Take `now` as the client content the pointer is over, owing the window
    /// it was over before word of the leave when that is another.
    fn hover_client(&mut self, now: Option<(WindowId, Point)>) {
        if let Some((was, at)) = self.client_hover {
            if now.map(|(window, _)| window) != Some(was) {
                self.client_left = Some((was, at));
            }
        }
        self.client_hover = now;
    }

    /// End the gesture in flight, because the embedder has taken the rest of
    /// it — a screen lock, a modal plate, a drag the desktop carries — so this
    /// router will never see the release that would have ended it.
    ///
    /// Every grab ends where it stands: a moved or resized window stays where
    /// it was dragged, a scrollbar thumb where it was left, and a pressed
    /// window control is released without firing. What the embedder still
    /// owes is answered: the client whose press is over, and the window a
    /// resize settled.
    pub fn abandon_gesture(&mut self, compositor: &mut Compositor) -> Abandoned {
        let client = self.client_grab.take().and_then(|grab| {
            let rect = compositor.window_client_rect(grab.window)?;
            Some((grab.window, client_local(self.pointer, rect)))
        });
        let resized = self.resize_grab.take().map(|grab| grab.window);
        if let Some(window) = self.control_grab.take() {
            compositor.frame_pointer(window, &InputEvent::PointerCancelled);
        }
        let moved = self
            .grab
            .take()
            .filter(|grab| grab.travelling)
            .map(|grab| grab.window);
        if let Some(window) = self.scroll_grab.take() {
            compositor.let_go_scroll_bars(window);
        }
        Abandoned {
            client,
            resized,
            moved,
            ..Abandoned::default()
        }
    }

    /// The window whose *decorations* lie under `at`, or `None` when the
    /// pointer is over a client area, over the desktop, or over a window with
    /// no frame.
    ///
    /// The one definition of "which furniture is under the pointer", shared by
    /// the motion path and by the seat's enter, so a decoration lights up the
    /// same way whether the pointer moved onto it or the window above it went
    /// away.
    fn hover_target(at: Point, compositor: &Compositor) -> Option<WindowId> {
        let over = compositor.window_at(at);
        let on_client = over.is_some_and(|window| over_client(window, at, compositor));
        over.filter(|_| !on_client)
    }

    /// Process one input `event` against `compositor`, returning what
    /// changed.
    ///
    /// `now_ns` is the seat's monotonic clock reading for the event, which the
    /// double-click rule on a title bar pairs presses within. It is the
    /// caller's because only the seat knows when the device reported the
    /// event; the router never reads a clock of its own.
    ///
    /// Repainting is the compositor's: every furniture control this event
    /// reaches reports its own repainted bounds where the frame is mutated, so
    /// the router carries no damage of its own.
    pub fn handle(
        &mut self,
        event: InputEvent,
        compositor: &mut Compositor,
        now_ns: u64,
    ) -> InputResponse {
        if let Some(window) = self.lock {
            if compositor.window(window).is_some_and(Window::is_visible) {
                if let Some(response) = self.locked_pointer(window, event, compositor) {
                    return response;
                }
            } else {
                self.lock_ended = self.lock.take();
            }
        }
        match event {
            InputEvent::PointerMoved { to } => {
                self.pointer = to;
                if let Some(window) = self.scroll_grab {
                    let request = compositor.scroll_bar_pointer(window, &event);
                    scroll_requested(window, request)
                } else if self.resize_grab.is_some() {
                    self.resize_drag_to(to, compositor)
                } else if self.control_grab.is_some() {
                    self.control_drag_to(&event, compositor)
                } else if self.grab.is_some() {
                    self.drag_to(to, compositor)
                } else {
                    self.client_pointer_moved(to, compositor)
                }
            }
            InputEvent::PointerScrolled { dx, dy } => self.wheel(dx, dy, compositor),
            InputEvent::Pinch { phase, scale, at } => self.pinch(phase, scale, at, compositor),
            InputEvent::PointerPressed {
                button: PointerButton::Primary,
            } => self.press_primary(compositor, now_ns),
            InputEvent::PointerReleased {
                button: PointerButton::Primary,
            } => self.release_primary(compositor),
            InputEvent::PointerPressed {
                button: PointerButton::Secondary,
            } => self.press_secondary(compositor),
            InputEvent::PointerReleased {
                button: PointerButton::Secondary,
            } => self.release_secondary(compositor),
            // The seat never reports a cancel: it is what the embedder hands a
            // client whose press it took, through `abandon_gesture`. Relative
            // motion moves no pointer: only a lock has a use for it.
            InputEvent::PointerPressed { .. }
            | InputEvent::PointerReleased { .. }
            | InputEvent::PointerCancelled
            | InputEvent::PointerMotion { .. } => InputResponse::Ignored,
            InputEvent::KeyPressed { key, modifiers } => {
                self.modifiers = modifiers;
                self.deliver_key(key, modifiers, true, compositor)
            }
            InputEvent::KeyReleased { key, modifiers } => {
                self.modifiers = modifiers;
                self.deliver_key(key, modifiers, false, compositor)
            }
            // A key that typed nothing reaches only a window that asked for
            // such keys; it updates the state the desktop stamps onto what it
            // routes.
            InputEvent::ModifiersChanged { modifiers } => {
                self.modifiers = modifiers;
                self.key_window(compositor, |mode| mode != KeyboardMode::Text)
                    .map_or(InputResponse::Ignored, |window| InputResponse::UntypedKey {
                        window,
                    })
            }
        }
    }

    /// Route `event` to `window`, which the pointer is locked to, or `None`
    /// for an event the lock does not take: a key goes where the keyboard is.
    fn locked_pointer(
        &mut self,
        window: WindowId,
        event: InputEvent,
        compositor: &Compositor,
    ) -> Option<InputResponse> {
        let local = || {
            compositor
                .window_client_rect(window)
                .map_or(Point::ORIGIN, |client| client_local(self.pointer, client))
        };
        Some(match event {
            InputEvent::PointerMotion { dx, dy } => InputResponse::LockedMotion { window, dx, dy },
            InputEvent::PointerPressed { button } | InputEvent::PointerReleased { button } => {
                InputResponse::LockedButton {
                    window,
                    local: local(),
                    button,
                    pressed: matches!(event, InputEvent::PointerPressed { .. }),
                }
            }
            InputEvent::PointerScrolled { dx, dy } => InputResponse::AppScroll {
                window,
                local: local(),
                dx,
                dy,
                modifiers: self.modifiers,
            },
            InputEvent::Pinch { phase, scale, .. } => InputResponse::AppPinch {
                window,
                local: local(),
                phase,
                scale,
                modifiers: self.modifiers,
            },
            // The pointer stays where it was locked.
            InputEvent::PointerMoved { .. } | InputEvent::PointerCancelled => {
                InputResponse::Ignored
            }
            InputEvent::KeyPressed { .. }
            | InputEvent::KeyReleased { .. }
            | InputEvent::ModifiersChanged { .. } => return None,
        })
    }

    /// Let `button`, pressed while a client grab holds another, join that
    /// grab: the buttons of one gesture all go to the window it began in.
    /// `None` when no grab is held, when it already holds `button` — a press
    /// whose release never came, which a fresh press supersedes — or when its
    /// window has gone.
    fn join_client_grab(
        &mut self,
        button: PointerButton,
        compositor: &Compositor,
    ) -> Option<InputResponse> {
        let grab = self.client_grab.as_mut()?;
        let client = compositor
            .window_client_rect(grab.window)
            .filter(|_| !grab.holds(button));
        let Some(client) = client else {
            self.client_grab = None;
            return None;
        };
        grab.buttons |= button_bit(button);
        Some(InputResponse::ClientPointerPressed {
            window: grab.window,
            local: client_local(self.pointer, client),
            button,
        })
    }

    /// End `button`'s part in the client grab, delivering its release to the
    /// grabbed window; the grab ends with the last button. `None` when the
    /// grab holds no such button.
    fn release_client(
        &mut self,
        button: PointerButton,
        compositor: &mut Compositor,
    ) -> Option<InputResponse> {
        let mut grab = self.client_grab.filter(|grab| grab.holds(button))?;
        grab.buttons &= !button_bit(button);
        self.client_grab = (grab.buttons != 0).then_some(grab);
        if self.client_grab.is_none() {
            let under = client_under(self.pointer, compositor);
            self.hover_client(under);
        }
        let Some(client) = compositor.window_client_rect(grab.window) else {
            return Some(InputResponse::Ignored);
        };
        Some(InputResponse::ClientPointerReleased {
            window: grab.window,
            local: client_local(self.pointer, client),
            button,
        })
    }

    /// Deliver a key event to the focused window, naming it as the recipient.
    ///
    /// Returns [`InputResponse::DesktopKey`] when focus rests on the desktop
    /// or the focused window is no longer known to `compositor` — in the
    /// latter case focus is dropped first, so a stale window never keeps the
    /// keyboard (fail closed) and the key goes to the desktop rather than to
    /// whichever window happens to be there now.
    fn deliver_key(
        &mut self,
        key: Key,
        modifiers: Modifiers,
        pressed: bool,
        compositor: &mut Compositor,
    ) -> InputResponse {
        // Escape cancels an in-flight resize, putting the window back exactly
        // as the press found it — the shared grabber owns that cancel
        // semantics.
        if pressed {
            if let Some(grab) = self.resize_grab.as_mut() {
                if let Some(ResizeEvent::Cancel) = grab.gesture_key(key) {
                    let window = grab.window;
                    let start = grab.start;
                    self.resize_grab = None;
                    compositor.reinstate_placement(&start);
                    return InputResponse::ResizeEnded { window };
                }
            }
        }
        let desktop_key = InputResponse::DesktopKey {
            key,
            modifiers,
            pressed,
        };
        let Some(window) = self.focused else {
            return desktop_key;
        };
        if compositor.window(window).is_none() {
            self.set_focus(None);
            return desktop_key;
        }
        // When the focused decorated window's frame furniture holds the
        // keyboard, keys drive its command controls (Space/Enter activate the
        // focused control; the arrows move focus between them) and never reach
        // the client — the furniture owns those keys.
        if self.furniture_key_focus && compositor.window_frame(window).is_some() {
            if pressed {
                if let Some(TitleBarEvent::Control(control)) = compositor.frame_key(window, key) {
                    return InputResponse::WindowControl { window, control };
                }
            }
            return InputResponse::Ignored;
        }
        InputResponse::Key {
            window,
            key,
            modifiers,
            pressed,
        }
    }

    /// Start an interactive move-grab on the focused window, anchored at
    /// the current pointer position. Returns `false` when there is no
    /// focused window or it is no longer known to the compositor, in
    /// which case no grab is started (fail closed).
    ///
    /// Decorations call this when a press lands on a window's move
    /// handle (e.g. its title bar); the subsequent pointer motion then
    /// drags the window through [`InputResponse::Moved`].
    ///
    /// The drag is a primary-button gesture, so the primary release ends it.
    pub fn begin_move(&mut self, compositor: &Compositor) -> bool {
        self.begin_move_with(PointerButton::Primary, compositor)
    }

    /// [`begin_move`](Self::begin_move) for a drag started by `button`: only
    /// that button's release ends the gesture.
    fn begin_move_with(&mut self, button: PointerButton, compositor: &Compositor) -> bool {
        let Some(window) = self.focused else {
            return false;
        };
        let Some(origin) = compositor.window(window).map(Window::origin) else {
            return false;
        };
        // Starting a move supersedes the implicit client pointer grab: this
        // press moves the window, so its motion and release drive the move,
        // never leak to the client as an in-content drag.
        self.client_grab = None;
        self.grab = Some(MoveGrab {
            window,
            offset: Point::new(
                self.pointer.x.saturating_sub(origin.x),
                self.pointer.y.saturating_sub(origin.y),
            ),
            drag: local_drag_surface(window, origin, compositor),
            button,
            pressed_at: self.pointer,
            travelling: false,
        });
        true
    }

    /// Carry the primary press `parent`'s client holds on as a move of
    /// `window`, held at `offset` from its top-left and placed there under
    /// the pointer now: a palette torn out of a window follows the press that
    /// tore it out. The client's grab ends without a release reaching it, and
    /// the keyboard stays where it was.
    ///
    /// Answers `false`, changing nothing, unless `parent` holds that press
    /// and `window` is known — so a carry never moves a window the user is
    /// not holding.
    pub fn carry(
        &mut self,
        parent: WindowId,
        window: WindowId,
        offset: Point,
        compositor: &mut Compositor,
    ) -> bool {
        let holds_primary = self
            .client_grab
            .is_some_and(|grab| grab.window == parent && grab.holds(PointerButton::Primary));
        if !holds_primary || self.grab.is_some() {
            return false;
        }
        let Some(origin) = compositor.window(window).map(Window::origin) else {
            return false;
        };
        let drag = local_drag_surface(window, origin, compositor);
        self.client_grab = None;
        // The press that tore the window out has already travelled: the
        // carry is the middle of a drag, never the start of one.
        self.grab = Some(MoveGrab {
            window,
            offset,
            drag,
            button: PointerButton::Primary,
            pressed_at: self.pointer,
            travelling: true,
        });
        let placed = clamp_move_origin(
            Point::new(
                self.pointer.x.saturating_sub(offset.x),
                self.pointer.y.saturating_sub(offset.y),
            ),
            drag,
            compositor.screen_rect(),
        );
        compositor.move_window(window, placed);
        true
    }

    /// End a move-grab that `button` started, naming the window it moved, or
    /// none when the press never travelled and so moved nothing.
    ///
    /// A grab another button started is left running: the gesture belongs to
    /// the button still held down.
    fn end_move(&mut self, button: PointerButton) -> Option<WindowId> {
        let grab = self.grab.filter(|grab| grab.button == button)?;
        self.grab = None;
        grab.travelling.then_some(grab.window)
    }

    /// Handle a primary-button press at the current pointer position.
    ///
    /// A press arriving while a move-grab of the *other* button is in flight
    /// changes nothing: that gesture holds the pointer until its own button is
    /// released, so this press must not restack, refocus, or start a second
    /// interaction under the window being dragged.
    fn press_primary(&mut self, compositor: &mut Compositor, now_ns: u64) -> InputResponse {
        if self.grab.is_some() {
            return InputResponse::Ignored;
        }
        if let Some(joined) = self.join_client_grab(PointerButton::Primary, compositor) {
            return joined;
        }
        // A press no grab took supersedes any prior one; it is re-armed below
        // only when this press lands on client content.
        self.client_grab = None;
        // Only a press on a title bar can pair into a double-click, so every
        // other press breaks a pending pair: a click through the client and
        // back onto the bar is never one gesture. The pending state is taken
        // here and restored by that one arm alone.
        let pending_title_click = self.title_clicks;
        self.title_clicks.reset();
        // One resolution in stacking order: a window's own pixels and the
        // outward half of its invisible resize border compete as equals, so
        // the front window's edge stays grabbable where it overlaps the one
        // behind.
        let window = match compositor.pointer_target(self.pointer) {
            Some(PointerTarget::Window(window)) => window,
            Some(PointerTarget::ResizeBand(window, edge)) => {
                compositor.raise(window);
                self.set_focus(Some(window));
                return self.begin_resize_grab(window, edge, compositor);
            }
            None => {
                self.set_focus(None);
                return InputResponse::DesktopPressed;
            }
        };
        // A window that refuses focus keeps neither the keyboard nor a new
        // stacking position: a desktop layer surface is pinned to its layer
        // and must be structurally unable to receive a keystroke. The press
        // still reaches its owner below, so it stays pressable.
        if compositor.is_focusable(window) {
            compositor.raise(window);
            self.set_focus(Some(window));
        }

        // A press on the outer decoration frame is the window manager's, kept
        // off the client by the frame's furniture hit map: the title bar
        // begins a cooperative move, a command control latches for its click,
        // a resize edge begins a resize, and the inert rim is consumed. Only a
        // press classified as the client falls through to the client paths.
        if let Some(part) = compositor.frame_hit(window, self.pointer) {
            match part {
                FurniturePart::TitleBar => {
                    self.title_clicks = pending_title_click;
                    if self.title_clicks.register(
                        now_ns,
                        window.0,
                        PointerButton::Primary,
                        compositor.double_click(),
                    ) == ClickKind::Double
                    {
                        // The second press of a pair asks to toggle the size
                        // rather than to move: it starts no move-grab, so the
                        // window cannot drift under the gesture.
                        return InputResponse::WindowControl {
                            window,
                            control: WindowControlKind::SizeToggle,
                        };
                    }
                    self.begin_move(compositor);
                    return InputResponse::FurniturePressed { window };
                }
                FurniturePart::WindowControl(_) => {
                    return self.begin_control_grab(window, compositor);
                }
                FurniturePart::ResizeEdge(edge) => {
                    return self.begin_resize_grab(window, edge, compositor);
                }
                FurniturePart::Frame => {
                    return InputResponse::FurniturePressed { window };
                }
                FurniturePart::Client | FurniturePart::Outside => {}
            }
        }

        // A press on the root-viewport furniture is the window manager's, not
        // the client's: the furniture hit map keeps it away from the surface.
        if let Some(hit) = compositor.scroll_bar_hit(window, self.pointer) {
            if !matches!(hit, FurnitureHit::Client) {
                return self.press_bars(window, hit, compositor);
            }
        }

        // A client press returns the keyboard to the client (a decorated
        // window's furniture no longer holds it) and activates the window. The
        // press position is reported relative to the client viewport, so a
        // decorated window's client sees content-local coordinates.
        self.furniture_key_focus = false;
        // The client content holds the implicit pointer grab until release, so
        // its motion and the release complete on this window (an in-content
        // drag/click) rather than leaking to a window the pointer crosses.
        self.client_grab = Some(ClientGrab::of(window, PointerButton::Primary));
        let client = compositor
            .window_client_rect(window)
            .map_or(Point::ORIGIN, |rect| rect.origin);
        InputResponse::Activated {
            window,
            local: Point::new(
                self.pointer.x.saturating_sub(client.x),
                self.pointer.y.saturating_sub(client.y),
            ),
        }
    }

    /// Route a pointer motion no window-manager grab claimed: during a client
    /// pointer grab it is an in-content drag reported to the grabbed window
    /// (even once the pointer leaves it, `local` clamped into the client);
    /// otherwise it is a hover over the client content under the pointer. A
    /// motion over the desktop, over window furniture, or over a window that
    /// has vanished is [`InputResponse::Ignored`] (no client owns it) — but a
    /// motion over furniture still reaches that furniture, so a decoration
    /// highlights under the pointer like any other control.
    fn client_pointer_moved(&mut self, to: Point, compositor: &mut Compositor) -> InputResponse {
        if let Some(ClientGrab { window, .. }) = self.client_grab {
            let Some(client) = compositor.window_client_rect(window) else {
                self.client_grab = None;
                return InputResponse::Ignored;
            };
            let local = client_local(to, client);
            self.client_hover = Some((window, local));
            return InputResponse::ClientPointerMoved { window, local };
        }
        self.hover_furniture(Self::hover_target(to, compositor), compositor);
        self.hover_bars(to, compositor);
        let under = client_under(to, compositor);
        self.hover_client(under);
        match under {
            Some((window, local)) => InputResponse::ClientPointerMoved { window, local },
            None if compositor.window_at(to).is_none() => InputResponse::DesktopPointerMoved,
            None => InputResponse::Ignored,
        }
    }

    /// Hand the current pointer position to the furniture of `over` — the
    /// window whose decorations lie under it, `None` for none — and to the
    /// window the pointer has just left, so its highlight is dropped.
    ///
    /// A frame is never told the pointer is on it while the pointer is on a
    /// client, and never left believing the pointer is still on it once it is
    /// not: a decoration lights up under the pointer and goes out behind it,
    /// exactly as a control in a window does. Nothing is delivered while a
    /// grab is in flight, because the grab already owns the motion.
    ///
    /// The frame repaints only what it reports changing, so a sample that
    /// stays within one control, or merely crosses the drag region, costs a
    /// hit test and nothing else.
    fn hover_furniture(&mut self, over: Option<WindowId>, compositor: &mut Compositor) {
        if self.frame_hover.is_none() && over.is_none() {
            return;
        }
        let moved = InputEvent::PointerMoved { to: self.pointer };
        if let Some(left) = self.frame_hover.filter(|&id| Some(id) != over) {
            compositor.frame_pointer(left, &moved);
        }
        self.frame_hover = over.filter(|&id| compositor.window_frame(id).is_some());
        if let Some(id) = self.frame_hover {
            compositor.frame_pointer(id, &moved);
        }
    }

    /// Handle a secondary (right) press at the current pointer position.
    ///
    /// Like [`press_primary`](Self::press_primary) it raises and focuses the
    /// window under the pointer, but it starts no move/resize/control grab and
    /// pages no scrollbar: a right-click's only meaning is "open the context
    /// menu of the surface under the pointer". A press on the client area is
    /// delivered as [`InputResponse::SecondaryActivated`] for the client to
    /// interpret; one on the desktop background is reported as
    /// [`InputResponse::DesktopSecondaryPressed`] for the desktop layer's
    /// owner; one on window furniture opens no menu (the window manager
    /// consumes it). The WM never synthesises a menu of its own — only the
    /// surface pressed decides what a right-click means.
    ///
    /// One furniture region answers more than "consumed": a press on a
    /// window-command control is reported as
    /// [`InputResponse::WindowControlAlternate`] so the embedder can offer
    /// the control's alternate gesture. The control itself neither arms nor
    /// changes appearance, and no window command runs.
    ///
    /// The title-bar drag region is the one exception to the raise: a
    /// secondary press there drags the window **in place**, leaving the
    /// z-order exactly as it was, so a window can be repositioned without
    /// being brought over whatever is in front of it. Everything else about
    /// the drag — the clamp, the motion, the [`InputResponse::Moved`] ticks —
    /// is the primary drag's one path.
    ///
    /// While a gesture holds the pointer the press changes nothing: that
    /// gesture's own button has not come up, and the client holding a press
    /// would otherwise lose it without ever being told it ended.
    fn press_secondary(&mut self, compositor: &mut Compositor) -> InputResponse {
        if let Some(joined) = self.join_client_grab(PointerButton::Secondary, compositor) {
            return joined;
        }
        if self.holds_pointer() {
            return InputResponse::Ignored;
        }
        let Some(window) = compositor.window_at(self.pointer) else {
            return InputResponse::DesktopSecondaryPressed;
        };
        // Hit-tested before the raise below, which is what this gesture opts
        // out of. Raising changes stacking only, so the answer is the same
        // either side of it.
        if matches!(
            compositor.frame_hit(window, self.pointer),
            Some(FurniturePart::TitleBar)
        ) {
            self.client_grab = None;
            self.set_focus(Some(window));
            self.begin_move_with(PointerButton::Secondary, compositor);
            return InputResponse::FurniturePressed { window };
        }
        compositor.raise(window);
        self.set_focus(Some(window));
        // Route the press through the frame furniture, which owns the one
        // definition of which control lies under a point. A synthetic move
        // first, so the control knows the pointer is over it.
        let moved = InputEvent::PointerMoved { to: self.pointer };
        compositor.frame_pointer(window, &moved);
        let press = InputEvent::PointerPressed {
            button: PointerButton::Secondary,
        };
        if let Some(TitleBarEvent::AlternateControl(control)) =
            compositor.frame_pointer(window, &press)
        {
            return InputResponse::WindowControlAlternate { window, control };
        }
        // A right-click on the outer decoration frame or the root-viewport
        // furniture is not a client press: the window manager owns those
        // regions and offers no context menu there, so consume it.
        if let Some(part) = compositor.frame_hit(window, self.pointer) {
            if !matches!(part, FurniturePart::Client | FurniturePart::Outside) {
                return InputResponse::FurniturePressed { window };
            }
        }
        if let Some(hit) = compositor.scroll_bar_hit(window, self.pointer) {
            if !matches!(hit, FurnitureHit::Client) {
                return InputResponse::FurniturePressed { window };
            }
        }
        // A client right-press returns the keyboard to the client, takes the
        // client grab and is delivered in content-local coordinates, exactly
        // as the primary client press is, so the client's context-menu
        // hit-test sees the same coordinate space its listing does and its
        // release comes back to it.
        self.furniture_key_focus = false;
        self.client_grab = Some(ClientGrab::of(window, PointerButton::Secondary));
        let client = compositor
            .window_client_rect(window)
            .map_or(Point::ORIGIN, |rect| rect.origin);
        InputResponse::SecondaryActivated {
            window,
            local: Point::new(
                self.pointer.x.saturating_sub(client.x),
                self.pointer.y.saturating_sub(client.y),
            ),
        }
    }

    /// Handle a primary press that landed on a window's scroll bars: the bar
    /// takes it, and every pointer event after it until it ends; the
    /// junction resizes a resizable window from its corner and is inert on
    /// any other. The window manager consumes the press either way.
    fn press_bars(
        &mut self,
        window: WindowId,
        hit: FurnitureHit,
        compositor: &mut Compositor,
    ) -> InputResponse {
        if hit == FurnitureHit::Corner {
            if compositor
                .window(window)
                .is_some_and(Window::corner_resizes)
            {
                return self.begin_resize_grab(window, ResizeEdge::BottomRight, compositor);
            }
            return InputResponse::FurniturePressed { window };
        }
        // The bars learn where the pointer is from motion, and a window can
        // come under a resting pointer with none reaching them.
        let _ =
            compositor.scroll_bar_pointer(window, &InputEvent::PointerMoved { to: self.pointer });
        self.bar_hover = Some(window);
        let pressed = InputEvent::PointerPressed {
            button: PointerButton::Primary,
        };
        let request = compositor.scroll_bar_pointer(window, &pressed);
        self.scroll_grab = Some(window);
        match scroll_requested(window, request) {
            InputResponse::Ignored => InputResponse::FurniturePressed { window },
            asked => asked,
        }
    }

    /// Tell the scroll bars of the window under `to`, and of the one the
    /// pointer was over before, where it now is, so each looks as it should.
    fn hover_bars(&mut self, to: Point, compositor: &mut Compositor) {
        let under = compositor
            .window_at(to)
            .filter(|&window| compositor.scroll_bar_hit(window, to).is_some());
        let moved = InputEvent::PointerMoved { to };
        if let Some(left) = self.bar_hover.filter(|&was| Some(was) != under) {
            let _ = compositor.scroll_bar_pointer(left, &moved);
        }
        if let Some(window) = under {
            let _ = compositor.scroll_bar_pointer(window, &moved);
        }
        self.bar_hover = under;
    }

    /// Route a scroll-wheel gesture to the window under the pointer; the
    /// pointer does not move. A vertical-only turn made with Shift held
    /// arrives sideways ([`sideways_with_shift`]).
    ///
    /// A window with root-viewport scroll bars gives the gesture to them,
    /// each bar its own axis at
    /// [`WHEEL_STEP`](tairix_controls::WHEEL_STEP) logical pixels a detent:
    /// [`InputResponse::ScrollRequested`] with what they ask of the window's
    /// owner, or [`InputResponse::Ignored`] where neither moves. Without
    /// them, a scroll over the client area is the application's —
    /// [`InputResponse::AppScroll`] names the recipient, the place and the
    /// modifiers so the embedder can forward it over the window channel —
    /// and one over the frame is [`InputResponse::Ignored`], as is one over
    /// no window.
    fn wheel(&mut self, dx: i32, dy: i32, compositor: &mut Compositor) -> InputResponse {
        let Some(window) = compositor.window_at(self.pointer) else {
            return InputResponse::Ignored;
        };
        let (dx, dy) = sideways_with_shift(dx, dy, self.modifiers);
        match compositor
            .scroll_bar_hit(window, self.pointer)
            .map(|_| compositor.scroll_bar_wheel(window, dx, dy))
        {
            Some([None, None]) => InputResponse::Ignored,
            Some([vertical, horizontal]) => InputResponse::ScrollRequested {
                window,
                vertical,
                horizontal,
            },
            None => {
                let client = compositor.window_client_rect(window);
                match client {
                    Some(client) if over_client(window, self.pointer, compositor) => {
                        InputResponse::AppScroll {
                            window,
                            local: client_local(self.pointer, client),
                            dx,
                            dy,
                            modifiers: self.modifiers,
                        }
                    }
                    _ => InputResponse::Ignored,
                }
            }
        }
    }

    /// Route a step of a pinch: a pinch that begins over a window's client
    /// area belongs to that window until it ends; one that begins anywhere
    /// else, or whose window has gone, is [`InputResponse::Ignored`].
    fn pinch(
        &mut self,
        phase: PinchPhase,
        scale: u32,
        at: Point,
        compositor: &Compositor,
    ) -> InputResponse {
        if phase == PinchPhase::Begin && self.pinch_grab.is_none() {
            self.pinch_grab = compositor
                .window_at(at)
                .filter(|&window| over_client(window, at, compositor));
        } else if phase == PinchPhase::Begin {
            return InputResponse::Ignored;
        }
        let held = self.pinch_grab;
        if phase.ends() {
            self.pinch_grab = None;
        }
        let Some(window) = held else {
            return InputResponse::Ignored;
        };
        let Some(client) = compositor.window_client_rect(window) else {
            self.pinch_grab = None;
            return InputResponse::Ignored;
        };
        InputResponse::AppPinch {
            window,
            local: client_local(at, client),
            phase,
            scale,
            modifiers: self.modifiers,
        }
    }

    /// Begin a command-control interaction: the press latched a title-bar
    /// button, so the release must complete the click on the same frame. The
    /// control's own press-state is set by feeding the press to the frame (a
    /// synthetic move first, so the control knows the pointer is over it), and
    /// the furniture takes keyboard focus so Space/Enter can also drive it.
    /// The press itself is consumed by the window manager, never the client.
    fn begin_control_grab(
        &mut self,
        window: WindowId,
        compositor: &mut Compositor,
    ) -> InputResponse {
        self.control_grab = Some(window);
        self.furniture_key_focus = true;
        let moved = InputEvent::PointerMoved { to: self.pointer };
        compositor.frame_pointer(window, &moved);
        let press = InputEvent::PointerPressed {
            button: PointerButton::Primary,
        };
        // A control that fired on the press itself (not the usual click, which
        // completes on release) is dispatched immediately and ends the grab.
        if let Some(TitleBarEvent::Control(control)) = compositor.frame_pointer(window, &press) {
            self.control_grab = None;
            return InputResponse::WindowControl { window, control };
        }
        InputResponse::FurniturePressed { window }
    }

    /// Continue a command-control interaction: feed the motion to the frame so
    /// the latched control tracks hover, and keep the press consumed. The
    /// window vanishing mid-interaction ends the grab (fail closed).
    fn control_drag_to(
        &mut self,
        event: &InputEvent,
        compositor: &mut Compositor,
    ) -> InputResponse {
        let Some(window) = self.control_grab else {
            return InputResponse::Ignored;
        };
        if compositor.window_frame(window).is_none() {
            self.control_grab = None;
            return InputResponse::Ignored;
        }
        compositor.frame_pointer(window, event);
        InputResponse::FurniturePressed { window }
    }

    /// Begin an interactive resize on `window` at frame `edge`, capturing the
    /// outer geometry and pointer so each motion recomputes the new rectangle
    /// from the original. Falls back to consuming the press when the window is
    /// not a resizable decorated window (fail closed — no grab is started).
    fn begin_resize_grab(
        &mut self,
        window: WindowId,
        edge: ResizeEdge,
        compositor: &Compositor,
    ) -> InputResponse {
        let (Some(found), Some(grab_region)) = (
            compositor.window(window),
            compositor.window_grab_region(window),
        ) else {
            return InputResponse::FurniturePressed { window };
        };
        let mut grab = ResizeGrab {
            window,
            edge,
            grabber: ResizeGrabber::new(),
            start: found.placement(),
            start_pointer: self.pointer,
            travelling: false,
            maximized: found.size_state() == WindowSizeState::Maximized,
            grab_region,
        };
        // Prime the grabber's pointer, then begin its gesture over the frame's
        // grab region, which the press is inside by construction: the shared
        // control owns the gesture lifecycle and the Escape cancel.
        grab.gesture(&InputEvent::PointerMoved { to: self.pointer });
        grab.gesture(&InputEvent::PointerPressed {
            button: PointerButton::Primary,
        });
        self.resize_grab = Some(grab);
        InputResponse::FurniturePressed { window }
    }

    /// Apply pointer motion to an active resize-grab: drive the shared grabber,
    /// recompute the clamped outer rectangle for the grabbed edge, and resize
    /// the window to it. The window vanishing ends the grab (fail closed).
    fn resize_drag_to(&mut self, to: Point, compositor: &mut Compositor) -> InputResponse {
        let Some(grab) = self.resize_grab.as_mut() else {
            return InputResponse::Ignored;
        };
        let moved = InputEvent::PointerMoved { to };
        let window = grab.window;
        if !matches!(grab.gesture(&moved), Some(ResizeEvent::Moved { .. })) {
            return InputResponse::FurniturePressed { window };
        }
        grab.travelling |= past_drag_slop(grab.start_pointer, to, compositor.scale());
        if !grab.travelling {
            return InputResponse::FurniturePressed { window };
        }
        match self.resized_outer(compositor) {
            Some(outer) if self.apply_resize(outer, compositor) => {
                InputResponse::Resized { window }
            }
            _ => {
                self.resize_grab = None;
                InputResponse::ResizeEnded { window }
            }
        }
    }

    /// Resize the window the in-flight resize drags to `outer`. A maximized
    /// window leaves maximization where it stands first, so the drag works
    /// from the geometry on screen and nothing snaps back once it ends.
    fn apply_resize(&mut self, outer: Rect, compositor: &mut Compositor) -> bool {
        let Some(grab) = self.resize_grab.as_mut() else {
            return false;
        };
        if grab.maximized && outer != grab.start.outer() {
            compositor.unmaximize_in_place(grab.window);
            grab.maximized = false;
        }
        compositor.resize_window(grab.window, outer)
    }

    /// Hold an in-flight resize to the size range its window declares *now*,
    /// from where the pointer rests: a range its application restates mid-drag
    /// binds the drag at once rather than when it lets go, so a window whose
    /// content grows taller as it is narrowed can be dragged taller in the same
    /// gesture, and one whose content shrinks leaves no blank band under it.
    ///
    /// Answers [`InputResponse::Resized`] when the window's geometry moved,
    /// [`InputResponse::ResizeEnded`] — dropping the grab — when the window can
    /// no longer be resized, and [`InputResponse::Ignored`] when no resize is
    /// in flight or the range leaves the window where it is.
    pub fn restate_resize(&mut self, compositor: &mut Compositor) -> InputResponse {
        let Some(window) = self.resizing() else {
            return InputResponse::Ignored;
        };
        // A press that has not yet travelled has changed nothing; the
        // release holds the window to whatever range is in force then.
        if !self
            .resize_grab
            .as_ref()
            .is_some_and(|grab| grab.travelling)
        {
            return InputResponse::Ignored;
        }
        let Some(outer) = self.resized_outer(compositor) else {
            self.resize_grab = None;
            return InputResponse::ResizeEnded { window };
        };
        if compositor.window(window).map(Window::bounds) == Some(outer) {
            return InputResponse::Ignored;
        }
        if self.apply_resize(outer, compositor) {
            InputResponse::Resized { window }
        } else {
            self.resize_grab = None;
            InputResponse::ResizeEnded { window }
        }
    }

    /// The outer rectangle the in-flight resize asks for with the pointer where
    /// it is now, held to the range its window declares now — `None` with no
    /// resize in flight or a window that is no longer there to bound.
    fn resized_outer(&self, compositor: &Compositor) -> Option<Rect> {
        let grab = self.resize_grab.as_ref()?;
        let bounds = compositor.window_resize_bounds(grab.window)?;
        let pointer = if grab.travelling {
            self.pointer
        } else {
            grab.start_pointer
        };
        Some(compute_resized_outer(
            grab,
            pointer,
            bounds,
            compositor.screen_rect(),
        ))
    }

    /// Handle a primary-button release: end any active scrollbar thumb drag,
    /// resize-grab, command-control interaction, or move-grab. A released
    /// thumb or resized window has already committed its geometry, and a
    /// completed control click is dispatched here (the release is what
    /// activates a button).
    fn release_primary(&mut self, compositor: &mut Compositor) -> InputResponse {
        if let Some(window) = self.scroll_grab.take() {
            let released = InputEvent::PointerReleased {
                button: PointerButton::Primary,
            };
            let request = compositor.scroll_bar_pointer(window, &released);
            return scroll_requested(window, request);
        }
        if let Some(mut grab) = self.resize_grab.take() {
            grab.gesture(&InputEvent::PointerReleased {
                button: PointerButton::Primary,
            });
            return InputResponse::ResizeEnded {
                window: grab.window,
            };
        }
        if let Some(window) = self.control_grab.take() {
            let released = InputEvent::PointerReleased {
                button: PointerButton::Primary,
            };
            if let Some(TitleBarEvent::Control(control)) =
                compositor.frame_pointer(window, &released)
            {
                return InputResponse::WindowControl { window, control };
            }
            return InputResponse::FurniturePressed { window };
        }
        if let Some(released) = self.release_client(PointerButton::Primary, compositor) {
            return released;
        }
        match self.end_move(PointerButton::Primary) {
            Some(window) => InputResponse::MoveEnded { window },
            None => InputResponse::Ignored,
        }
    }

    /// Handle a secondary-button release: deliver it to the client grab
    /// holding it, or end a move-grab a secondary press on a title bar
    /// started.
    fn release_secondary(&mut self, compositor: &mut Compositor) -> InputResponse {
        if let Some(released) = self.release_client(PointerButton::Secondary, compositor) {
            return released;
        }
        match self.end_move(PointerButton::Secondary) {
            Some(window) => InputResponse::MoveEnded { window },
            None => InputResponse::Ignored,
        }
    }

    /// Apply pointer motion to an active move-grab, if any, keeping a
    /// grabbable patch of the window's move surface on screen.
    ///
    /// Nothing moves until the pointer travels past the drag slop. The first
    /// step past it takes a maximized window out of maximization where it
    /// stands, so it is dragged at the size it has.
    fn drag_to(&mut self, to: Point, compositor: &mut Compositor) -> InputResponse {
        let Some(grab) = self.grab.as_mut() else {
            return InputResponse::Ignored;
        };
        let window = grab.window;
        let mut unmaximized = false;
        if !grab.travelling {
            if !past_drag_slop(grab.pressed_at, to, compositor.scale()) {
                return InputResponse::Ignored;
            }
            grab.travelling = true;
            unmaximized = compositor.unmaximize_in_place(window).is_some();
        }
        let origin = clamp_move_origin(
            Point::new(
                to.x.saturating_sub(grab.offset.x),
                to.y.saturating_sub(grab.offset.y),
            ),
            grab.drag,
            compositor.screen_rect(),
        );
        if !compositor.move_window(window, origin) {
            self.grab = None;
            return InputResponse::MoveEnded { window };
        }
        if unmaximized {
            InputResponse::Unmaximized { window }
        } else {
            InputResponse::Moved { window, origin }
        }
    }
}

/// The new outer rectangle a resize-grab produces when the pointer is at `to`:
/// the grabbed edge(s) of the captured start rectangle move by the pointer
/// delta, the un-grabbed edges stay put, and the resulting extent is held
/// inside `bounds`, the window's resize range as it stands — no smaller than
/// what its title bar needs to seat its commands with a drag surface between
/// them or what its application declared it can lay out at, and no larger
/// than a ceiling the application declared its content grows to.
///
/// A dragged top edge rises no higher than `screen`'s top, or the window's
/// own if that is higher still, so the title bar it carries stays where the
/// pointer can reach it.
///
/// The clamp is applied to the *extent* and the un-grabbed edge then anchors
/// the result, so a drag on the left edge holds the right one still whether
/// it is the floor or the ceiling that stops it.
fn compute_resized_outer(grab: &ResizeGrab, to: Point, bounds: ResizeBounds, screen: Rect) -> Rect {
    let start = grab.start.outer();
    let dx = to.x - grab.start_pointer.x;
    let dy = to.y - grab.start_pointer.y;
    let (left_edge, right_edge, top_edge, bottom_edge) = match grab.edge {
        ResizeEdge::Left => (true, false, false, false),
        ResizeEdge::Right => (false, true, false, false),
        ResizeEdge::Top => (false, false, true, false),
        ResizeEdge::Bottom => (false, false, false, true),
        ResizeEdge::TopLeft => (true, false, true, false),
        ResizeEdge::TopRight => (false, true, true, false),
        ResizeEdge::BottomLeft => (true, false, false, true),
        ResizeEdge::BottomRight => (false, true, false, true),
    };
    // A drag past the opposite edge asks for a negative extent, which is no
    // size at all: the bounds' floor is what it becomes.
    let extent = |span: i32| u32::try_from(span).unwrap_or(0);
    let wanted_width = if left_edge {
        extent(start.right() - (start.left() + dx))
    } else if right_edge {
        extent(start.right() + dx - start.left())
    } else {
        start.width
    };
    let wanted_height = if top_edge {
        let top = (start.top() + dy).max(screen.top().min(start.top()));
        extent(start.bottom() - top)
    } else if bottom_edge {
        extent(start.bottom() + dy - start.top())
    } else {
        start.height
    };
    let held = bounds.clamp((wanted_width, wanted_height));
    // Only a dragged axis is held to the bounds. A window its application
    // created outside them is its application's choice, and a drag sideways
    // is not the moment to snap its height to a floor it never asked for.
    let width = if left_edge || right_edge {
        held.0
    } else {
        start.width
    };
    let height = if top_edge || bottom_edge {
        held.1
    } else {
        start.height
    };
    let left = if left_edge {
        start.right() - i32::try_from(width).unwrap_or(i32::MAX)
    } else {
        start.left()
    };
    let top = if top_edge {
        start.bottom() - i32::try_from(height).unwrap_or(i32::MAX)
    } else {
        start.top()
    };
    Rect::new(left, top, width, height)
}

/// `window`'s title-bar drag surface in window-local coordinates, whose
/// top-left is `origin` on screen: what a move keeps reachable on screen.
/// [`Rect::EMPTY`] for an undecorated window, which is not clamped at all.
fn local_drag_surface(window: WindowId, origin: Point, compositor: &Compositor) -> Rect {
    compositor
        .window_drag_surface(window)
        .map_or(Rect::EMPTY, |rect| {
            Rect::new(
                rect.left().saturating_sub(origin.x),
                rect.top().saturating_sub(origin.y),
                rect.width,
                rect.height,
            )
        })
}

/// Where decorated `window` would stand with its top left corner asked for at
/// `origin`: there, or as near as leaves enough of its title bar on screen to
/// drag it by, as a window the user moves is held.
#[must_use]
pub fn reachable_origin(window: WindowId, origin: Point, compositor: &Compositor) -> Point {
    let drag = compositor
        .window(window)
        .map(Window::origin)
        .map_or(Rect::EMPTY, |stands| {
            local_drag_surface(window, stands, compositor)
        });
    clamp_move_origin(origin, drag, compositor.screen_rect())
}

/// `origin` clamped so `drag` — the title bar's move surface in window-local
/// coordinates — keeps a grabbable patch inside `screen`.
///
/// A window may hang off any edge, which is what a desktop expects, but never
/// so far that nothing is left to drag it back by. The whole band stays on
/// screen vertically, because a title bar half above the top edge is one the
/// pointer cannot reach along its length; sideways a square of the band's own
/// height is enough, which is the smallest patch that is still a comfortable
/// pointer target. `screen` is the whole framebuffer, so a single big desktop
/// spanning several monitors is one region and a window may straddle two of
/// them.
///
/// An empty `drag` — an undecorated window, or a band with no span between its
/// clusters — leaves `origin` alone: there is nothing to keep reachable, and
/// clamping against a rectangle with no area would pin the window to an edge
/// for no gain.
fn clamp_move_origin(origin: Point, drag: Rect, screen: Rect) -> Point {
    if drag.width == 0 || drag.height == 0 || screen.width == 0 || screen.height == 0 {
        return origin;
    }
    let reach = i32::try_from(drag.width.min(drag.height)).unwrap_or(i32::MAX);
    let min_x = screen
        .left()
        .saturating_add(reach)
        .saturating_sub(drag.right());
    let max_x = screen
        .right()
        .saturating_sub(reach)
        .saturating_sub(drag.left());
    let min_y = screen.top().saturating_sub(drag.top());
    let max_y = screen.bottom().saturating_sub(drag.bottom());
    Point::new(
        origin.x.clamp(min_x, max_x.max(min_x)),
        origin.y.clamp(min_y, max_y.max(min_y)),
    )
}

/// A wheel turn as the seat delivers it: a vertical-only turn made with Shift
/// held scrolls sideways, as a mouse with no tilt wheel has no other way to.
/// A turn already carrying a horizontal part is a two-axis device's own and is
/// left as it came.
const fn sideways_with_shift(dx: i32, dy: i32, modifiers: Modifiers) -> (i32, i32) {
    if modifiers.shift && dx == 0 {
        (dy, 0)
    } else {
        (dx, dy)
    }
}

/// Whether `point` over `window` falls on the client content rather than
/// window furniture (the outer frame, title bar, or a root-viewport
/// scrollbar). An undecorated window with no root viewport is all client.
fn over_client(window: WindowId, point: Point, compositor: &Compositor) -> bool {
    if let Some(part) = compositor.frame_hit(window, point) {
        if !matches!(part, FurniturePart::Client) {
            return false;
        }
    }
    if let Some(hit) = compositor.scroll_bar_hit(window, point) {
        if !matches!(hit, FurnitureHit::Client) {
            return false;
        }
    }
    true
}

/// What a scroll bar of `window` asked, as the router answers it.
const fn scroll_requested(
    window: WindowId,
    request: Option<(ScrollAxis, ScrollRequest)>,
) -> InputResponse {
    match request {
        Some((ScrollAxis::Vertical, request)) => InputResponse::ScrollRequested {
            window,
            vertical: Some(request),
            horizontal: None,
        },
        Some((ScrollAxis::Horizontal, request)) => InputResponse::ScrollRequested {
            window,
            vertical: None,
            horizontal: Some(request),
        },
        None => InputResponse::Ignored,
    }
}

/// The client-local position of screen `point`, clamped into `client`.
///
/// A hover already lands inside the client, so the clamp is a no-op there; it
/// matters during a client pointer grab, where the pointer may leave the
/// window and the delivered position must stay a valid in-content coordinate
/// (so an in-content drag keeps tracking the grabbed edge rather than jumping
/// or wrapping). The result is always non-negative, so the session can encode
/// it as the unsigned window-local pixels the pointer event carries.
/// The window whose client content lies under `point`, and where in it: no
/// window, furniture, or a window whose client has gone is none.
fn client_under(point: Point, compositor: &Compositor) -> Option<(WindowId, Point)> {
    let window = compositor.window_at(point)?;
    if !over_client(window, point, compositor) {
        return None;
    }
    let client = compositor.window_client_rect(window)?;
    Some((window, client_local(point, client)))
}

fn client_local(point: Point, client: Rect) -> Point {
    let max_x = client.right().saturating_sub(1).max(client.left());
    let max_y = client.bottom().saturating_sub(1).max(client.top());
    let x = point.x.clamp(client.left(), max_x) - client.left();
    let y = point.y.clamp(client.top(), max_y) - client.top();
    Point::new(x, y)
}
